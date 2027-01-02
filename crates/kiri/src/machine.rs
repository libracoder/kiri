//! `kiri machine`: long-lived Linux machines, as OrbStack has. A machine is
//! a container that keeps running, from a distro image, with the host user's
//! uid inside (and passwordless sudo), and the homes folder (`/Users` on a
//! Mac, `/home` on Linux) at the same path as on the host. The user is named
//! as on the host, unless the image already has a user with that uid and a
//! home of its own outside the homes folder: that user is kept, as it is.
//! With `--home local` the user's home is a folder on the machine's own disk
//! instead (`local_home`), and the homes folder is still there beside it.
//! `kiri machine shell` opens a login shell in it. On Windows the commands
//! run as root in Kiri's WSL distro (crates/kiri/src/wsl.rs), so the
//! machine's user is root there.

use std::io;
use std::path::Path;
use std::process::Command;

use serde_json::json;

use crate::client;

pub(crate) const LABEL: &str = "dev.kiri.machine";
pub(crate) const LABEL_DISTRO: &str = "dev.kiri.machine.distro";
pub(crate) const LABEL_HOME: &str = "dev.kiri.machine.home";
pub(crate) const HOME_LABEL: &str = LABEL_HOME;
pub(crate) const LABEL_FOLDER: &str = "dev.kiri.machine.folder";
pub(crate) const LABEL_SYSTEMD: &str = "dev.kiri.machine.systemd";
pub(crate) const LABEL_ARCH: &str = "dev.kiri.machine.arch";
pub(crate) const LABEL_AUTOPORTS: &str = "dev.kiri.machine.autoports";
pub(crate) const LABEL_STORAGE: &str = "dev.kiri.machine.storage";
pub(crate) const LABEL_MOUNTS: &str = "dev.kiri.machine.mounts";
pub(crate) const LABEL_DOCKER: &str = "dev.kiri.machine.docker";
pub(crate) const LABEL_SSH_AGENT: &str = "dev.kiri.machine.ssh_agent";
pub(crate) const LABEL_HOST_BRIDGE: &str = "dev.kiri.machine.host_bridge";
pub(crate) const LABEL_SNAP: &str = "dev.kiri.machine.snapshot";
pub(crate) const LABEL_SNAP_MACHINE: &str = "dev.kiri.machine.snapshot.machine";

const DOCKER_SOCK: &str = "/var/run/docker.sock";
const SSH_AGENT_SOCK: &str = "/run/host-services/ssh-auth.sock";
const HOST_BRIDGE_SOCK: &str = "/run/host-services/host-bridge.sock";
const SNAP_REPO_PREFIX: &str = "kiri-machine-snap/";
const BASE_REPO_PREFIX: &str = "kiri-machine-base/";
const DISTRO_REPO_PREFIX: &str = "kiri-machine-distro/";

/// `kiri machine create NAME --distro ubuntu` picks one of these.
pub(crate) const DISTROS: [(&str, &str); 7] = [
    ("ubuntu", "ubuntu:24.04"),
    ("debian", "debian:trixie"),
    ("alpine", "alpine:3.22"),
    ("fedora", "fedora:44"),
    ("arch", "archlinux:latest"),
    ("rocky", "rockylinux:9"),
    ("opensuse", "opensuse/tumbleweed:latest"),
];

pub(crate) fn container(name: &str) -> String {
    format!("machine-{name}")
}

pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && !name.starts_with('-') && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

pub(crate) fn valid_snapshot_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Lowercase, mathematically injective, OCI-valid image repository slug for a
/// machine name. Plain lowercase names not ending in `-` map 1:1; names with
/// uppercase letters or trailing `-` use `x_<hex>` (where `_` is forbidden by
/// `valid_name` and valid in OCI repo names), guaranteeing zero collisions for
/// any two distinct machine names and a valid `[a-z0-9]` final character.
pub(crate) fn machine_repo_slug(name: &str) -> String {
    if name.bytes().any(|b| b.is_ascii_uppercase()) || name.ends_with('-') {
        let mut out = String::with_capacity(2 + name.len() * 2);
        out.push_str("x_");
        for b in name.bytes() {
            const HEX: &[u8; 16] = b"0123456789abcdef";
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0f) as usize] as char);
        }
        out
    } else {
        name.to_owned()
    }
}

pub(crate) fn snapshot_repo(machine: &str) -> String {
    format!("{SNAP_REPO_PREFIX}{}", machine_repo_slug(machine))
}

pub(crate) fn base_repo(machine: &str) -> String {
    format!("{BASE_REPO_PREFIX}{}", machine_repo_slug(machine))
}

const DISTRO_BACKUP_REPO: &str = "kiri-machine-distro/backup";

fn is_internal_machine_repo(from_image: &str) -> bool {
    from_image.starts_with(DISTRO_REPO_PREFIX)
        || from_image.starts_with(BASE_REPO_PREFIX)
        || from_image.starts_with(SNAP_REPO_PREFIX)
}

fn is_builtin_distro_repo(from_image: &str) -> bool {
    let bare = from_image.strip_prefix("docker.io/library/").unwrap_or(from_image);
    DISTROS
        .iter()
        .any(|(_, img)| img.rsplit_once(':').map_or(*img, |(r, _)| r) == bare)
}

fn is_intel_only_repo(from_image: &str) -> bool {
    matches!(from_image, "archlinux" | "docker.io/library/archlinux")
}

fn host_linux_arch() -> &'static str {
    if cfg!(target_arch = "aarch64") { "arm64" } else { "amd64" }
}

fn effective_want_arch<'a>(from_image: &str, arch: Option<&'a str>) -> Option<&'a str> {
    if let Some(a) = arch.filter(|a| !a.is_empty()) {
        return Some(a.strip_prefix("linux/").unwrap_or(a));
    }
    if is_builtin_distro_repo(from_image) && !is_intel_only_repo(from_image) {
        Some(host_linux_arch())
    } else {
        None
    }
}

fn valid_cache_path_seg(s: &str) -> bool {
    let alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    let valid_sep = |sep: &str| matches!(sep, "." | "_" | "__") || (!sep.is_empty() && sep.bytes().all(|b| b == b'-'));
    !s.is_empty()
        && s.as_bytes().first().is_some_and(|&b| alnum(b))
        && s.as_bytes().last().is_some_and(|&b| alnum(b))
        && s.split(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
            .filter(|sep| !sep.is_empty())
            .all(valid_sep)
}

fn encode_ipv6_hex(ip: &str) -> String {
    let mut out = String::with_capacity(ip.len() * 2);
    for b in ip.bytes() {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn decode_ipv6_hex(hex: &str) -> Option<String> {
    if hex.is_empty() || !hex.len().is_multiple_of(2) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut bytes = Vec::with_capacity(hex.len() / 2);
    let raw = hex.as_bytes();
    for pair in raw.chunks_exact(2) {
        let s = std::str::from_utf8(pair).ok()?;
        bytes.push(u8::from_str_radix(s, 16).ok()?);
    }
    let ip = String::from_utf8(bytes).ok()?;
    ip.parse::<std::net::Ipv6Addr>().ok()?;
    Some(ip)
}

/// Internal collision-free cache `(repo, tag)` under `kiri-machine-distro/` so
/// machine base images do not clutter the user's Docker Images tab.
///
/// Layout:
/// - `kiri-machine-distro/{native|arch/<arch>}/r/<repo>:<tag>` (no registry port)
/// - `kiri-machine-distro/{native|arch/<arch>}/p/<port>/<host>/<rest>:<tag>` (registry host with `:port`)
/// - `kiri-machine-distro/{native|arch/<arch>}/v6/<hex_ip>/<rest>:<tag>` (IPv6 registry without port)
/// - `kiri-machine-distro/{native|arch/<arch>}/p6/<port>/<hex_ip>/<rest>:<tag>` (IPv6 registry with `:port`)
///
/// Because `native/` and `arch/<arch>/` are disjoint and `r/`, `p/`, `v6/`, `p6/`
/// are disjoint, distinct image references and architectures never collide.
pub(crate) fn distro_cache_ref(from_image: &str, tag: &str, arch: Option<&str>) -> Option<(String, String)> {
    if from_image.is_empty()
        || tag.is_empty()
        || tag.starts_with("sha256:")
        || from_image.starts_with("sha256:")
        || from_image.starts_with(DISTRO_REPO_PREFIX)
        || from_image.starts_with(BASE_REPO_PREFIX)
        || from_image.starts_with(SNAP_REPO_PREFIX)
        || from_image.chars().any(|c| c.is_ascii_uppercase() || c.is_whitespace())
    {
        return None;
    }
    let scope = match arch.filter(|a| !a.is_empty()) {
        Some(raw) => {
            let norm = raw.strip_prefix("linux/").unwrap_or(raw).to_ascii_lowercase();
            if !valid_cache_path_seg(&norm) {
                return None;
            }
            format!("arch/{norm}")
        }
        None => "native".to_owned(),
    };
    let mut parts = from_image.split('/');
    let first = parts.next()?;
    let rest: Vec<&str> = parts.collect();
    if !rest.iter().all(|seg| valid_cache_path_seg(seg)) {
        return None;
    }
    let encoded_repo = if let Some(after_open) = first.strip_prefix('[') {
        let (ip, after) = after_open.split_once(']')?;
        if rest.is_empty() || ip.parse::<std::net::Ipv6Addr>().is_err() {
            return None;
        }
        let hex = encode_ipv6_hex(ip);
        if after.is_empty() {
            format!("v6/{hex}/{}", rest.join("/"))
        } else if let Some(port) = after.strip_prefix(':') {
            if port.is_empty() || port.len() > 5 || !port.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            format!("p6/{port}/{hex}/{}", rest.join("/"))
        } else {
            return None;
        }
    } else if let Some((host, port)) = first.split_once(':') {
        if rest.is_empty()
            || !valid_cache_path_seg(host)
            || port.is_empty()
            || port.len() > 5
            || !port.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        format!("p/{port}/{host}/{}", rest.join("/"))
    } else {
        if !valid_cache_path_seg(first) {
            return None;
        }
        if rest.is_empty() {
            format!("r/{first}")
        } else {
            format!("r/{first}/{}", rest.join("/"))
        }
    };
    Some((format!("{DISTRO_REPO_PREFIX}{scope}/{encoded_repo}"), tag.to_owned()))
}

/// Restores the human-readable image reference from an internal
/// `kiri-machine-distro/` cache tag (handling both the current injective layout
/// and legacy `kiri-machine-distro/[arch-<arch>/]` tags).
pub(crate) fn display_machine_image(image: &str) -> String {
    let Some(rest) = image.strip_prefix(DISTRO_REPO_PREFIX) else {
        return image.to_owned();
    };
    let after_scope = if let Some(s) = rest.strip_prefix("native/") {
        Some(s)
    } else if let Some(s) = rest.strip_prefix("arch/") {
        s.split_once('/').map(|(_, tail)| tail)
    } else {
        None
    };
    if let Some(body) = after_scope {
        if let Some(plain) = body.strip_prefix("r/") {
            return plain.to_owned();
        }
        if let Some(p) = body.strip_prefix("p/")
            && let Some((port, tail)) = p.split_once('/')
            && let Some((host, repo_and_tag)) = tail.split_once('/')
        {
            return format!("{host}:{port}/{repo_and_tag}");
        }
        if let Some(v6) = body.strip_prefix("v6/")
            && let Some((hex, repo_and_tag)) = v6.split_once('/')
            && let Some(ip) = decode_ipv6_hex(hex)
        {
            return format!("[{ip}]/{repo_and_tag}");
        }
        if let Some(p6) = body.strip_prefix("p6/")
            && let Some((port, tail)) = p6.split_once('/')
            && let Some((hex, repo_and_tag)) = tail.split_once('/')
            && let Some(ip) = decode_ipv6_hex(hex)
        {
            return format!("[{ip}]:{port}/{repo_and_tag}");
        }
    }
    // Legacy format fallback (`kiri-machine-distro/[arch-<arch>/]<repo>:<tag>`).
    if let Some(after_arch) = rest.strip_prefix("arch-")
        && let Some((_, tail)) = after_arch.split_once('/')
    {
        return tail.to_owned();
    }
    rest.to_owned()
}

pub(crate) fn snapshot_ref(machine: &str, snap: &str) -> String {
    format!("{}:{snap}", snapshot_repo(machine))
}

fn unique_tag_suffix() -> String {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{:x}-{:x}-{}", std::process::id(), nanos, n)
}

fn ok(r: io::Result<client::Response>) -> io::Result<client::Response> {
    let r = r?;
    if r.ok() { Ok(r) } else { Err(io::Error::other(r.error())) }
}

pub(crate) const USAGE: &str = "usage: kiri machine create NAME [--distro ubuntu|debian|alpine|fedora|arch|rocky|opensuse[:VER] | --image IMAGE|FILE] [--config|--cloud-init FILE] [--home host|local|DIR] [--folder DIR] [--mount HOST:GUEST[:ro|rw]]... [--cpus N] [--memory SIZE] [--storage SIZE] [--arch amd64|arm64] [--setup node|python|rust|SCRIPT] [--docker] [--ssh-agent] [--host-bridge] [--systemd (elevated privileges)]\n       kiri machine list [--json] | shell NAME [-- CMD...] | code NAME [PATH] [--editor code|cursor|windsurf|zed] | start NAME | stop NAME | restart NAME | update NAME [--cpus N] [--memory SIZE] [--storage SIZE] [--auto on|off] [--autoports on|off] [--mount HOST:GUEST[:ro|rw]]... [--unmount GUEST]... [--systemd on|off] [--docker on|off] [--ssh-agent on|off] [--host-bridge on|off] [--rename NEW] | clone SRC DST [--home host|local|DIR] [--cpus N] [--memory SIZE] [--storage SIZE] | snapshot <create NAME SNAP [--force]|list NAME [--json]|restore NAME SNAP|rm NAME SNAP> | export NAME OUT.tar[.gz] | import NAME IN.tar[.gz|.zst] [--home host|local|DIR] [--folder DIR] [--mount HOST:GUEST[:ro|rw]]... [--cpus N] [--memory SIZE] [--storage SIZE] [--arch amd64|arm64] [--setup node|python|rust|SCRIPT] [--docker] [--ssh-agent] [--host-bridge] [--systemd (elevated privileges)] | ssh-config [--enable|--disable|--status] | delete NAME";

/// Where a machine's user home directory lives.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) enum HomeMode {
    /// Host user's home folder, shared at the same path.
    #[default]
    Host,
    /// Machine's own home folder on Kiri's disk (case-sensitive, fast).
    Local,
    /// A specific folder chosen by the user (e.g. an external drive).
    Folder(String),
}

/// An explicit host-to-guest bind mount (`--mount HOST:GUEST[:ro|rw]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExtraMount {
    pub source: String,
    pub target: String,
    pub read_only: bool,
}

/// Supported external editors for `kiri machine code`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum EditorKind {
    #[default]
    Code,
    Cursor,
    Windsurf,
    Zed,
}

impl EditorKind {
    pub(crate) fn parse(raw: &str) -> io::Result<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "code" | "vscode" => Ok(Self::Code),
            "cursor" => Ok(Self::Cursor),
            "windsurf" => Ok(Self::Windsurf),
            "zed" => Ok(Self::Zed),
            _ => Err(io::Error::other(format!("unknown editor {raw:?} (choose code, cursor, windsurf, or zed)"))),
        }
    }

    pub(crate) fn display_name(self) -> &'static str {
        match self {
            Self::Code => "VS Code",
            Self::Cursor => "Cursor",
            Self::Windsurf => "Windsurf",
            Self::Zed => "Zed",
        }
    }

    pub(crate) fn cli_name(self) -> &'static str {
        match self {
            Self::Code => "code",
            Self::Cursor => "cursor",
            Self::Windsurf => "windsurf",
            Self::Zed => "zed",
        }
    }
}

/// Per-machine entry rendered into `~/.kiri/ssh/config`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SshMachineEntry {
    pub name: String,
    pub user: String,
    pub forward_agent: bool,
}

/// Options for creating a machine (CLI and UI share this struct).
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct CreateOptions {
    pub distro: Option<String>,
    pub systemd: bool,
    pub docker: bool,
    pub ssh_agent: bool,
    pub host_bridge: bool,
    pub home: HomeMode,
    pub folder: Option<String>,
    pub mounts: Vec<ExtraMount>,
    pub cpus: Option<f64>,
    pub memory_mb: Option<u64>,
    pub storage_mb: Option<u64>,
    pub arch: Option<String>,
    pub setup: Option<String>,
    pub auto_start: bool,
    pub autoports_off: bool,
    pub explicit_image: bool,
    pub provision: Option<crate::machine_config::ProvisionSpec>,
}

/// Optional overrides for `kiri machine clone SRC DST`.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct CloneOverrides {
    pub home: Option<HomeMode>,
    pub cpus: Option<f64>,
    pub memory_mb: Option<u64>,
    pub storage_mb: Option<u64>,
}

/// Parsed subcommand for `kiri machine snapshot ...`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SnapshotCmd {
    Create { name: String, snap: String, force: bool },
    List { name: String, json: bool },
    Restore { name: String, snap: String },
    Remove { name: String, snap: String },
}

/// One listed snapshot of a machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SnapshotInfo {
    pub name: String,
    pub created: i64,
    pub size: u64,
    pub id: String,
    pub reference: String,
}

/// Options for updating a machine (live when only limits/auto/rename change,
/// or rootfs-preserving recreate-in-place when mounts or toggles change).
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct UpdateOptions {
    pub rename: Option<String>,
    /// `Some(Some(n))` sets a CPU limit, `Some(None)` removes it, `None` leaves unchanged.
    pub cpus: Option<Option<f64>>,
    /// `Some(Some(mb))` sets a memory limit in MiB, `Some(None)` removes it, `None` leaves unchanged.
    pub memory_mb: Option<Option<u64>>,
    /// `Some(mb)` grows an existing storage-limited machine to `mb` MiB.
    pub storage_mb: Option<u64>,
    pub auto_start: Option<bool>,
    pub autoports: Option<bool>,
    pub mounts_add: Vec<ExtraMount>,
    pub mounts_remove: Vec<String>,
    pub systemd: Option<bool>,
    pub docker: Option<bool>,
    pub ssh_agent: Option<bool>,
    pub host_bridge: Option<bool>,
}

impl UpdateOptions {
    pub(crate) fn has_structural_request(&self) -> bool {
        !self.mounts_add.is_empty()
            || !self.mounts_remove.is_empty()
            || self.systemd.is_some()
            || self.docker.is_some()
            || self.ssh_agent.is_some()
            || self.host_bridge.is_some()
    }
}

/// True when `args` asks for `kiri machine`'s own help rather than passing
/// `--help` to a command inside `kiri machine shell NAME -- <cmd> --help`.
pub(crate) fn wants_help(args: &[String]) -> bool {
    if matches!(args.first().map(String::as_str), Some("help")) {
        return true;
    }
    let scan_end = if args.first().map(String::as_str) == Some("shell") {
        args.iter().position(|a| a == "--").unwrap_or(args.len())
    } else {
        args.len()
    };
    args[..scan_end].iter().any(|a| matches!(a.as_str(), "-h" | "--help"))
}

/// Parses a memory size string such as `512m`, `4g`, `2048mb`, `2.5gb`, or plain MiB into MiB.
pub(crate) fn parse_memory_mb(raw: &str) -> io::Result<u64> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return Err(io::Error::other("memory limit cannot be empty"));
    }
    let (num, mult) = if let Some(n) = s.strip_suffix("gb").or_else(|| s.strip_suffix("gib")).or_else(|| s.strip_suffix('g')) {
        (n, 1024.0)
    } else if let Some(n) = s.strip_suffix("mb").or_else(|| s.strip_suffix("mib")).or_else(|| s.strip_suffix('m')) {
        (n, 1.0)
    } else {
        (s.as_str(), 1.0)
    };
    let v: f64 = num.trim().parse().map_err(|_| io::Error::other(format!("invalid memory limit: {raw}")))?;
    if !v.is_finite() || v <= 0.0 {
        return Err(io::Error::other(format!("memory limit must be positive: {raw}")));
    }
    let mb_f = (v * mult).round();
    if !mb_f.is_finite() || mb_f < 128.0 || mb_f > (i64::MAX as f64) / (1024.0 * 1024.0) {
        return Err(io::Error::other("memory limit must be at least 128m and within representable bounds"));
    }
    let mb = mb_f as u64;
    checked_memory_bytes(mb)?;
    Ok(mb)
}

/// Checked conversion of MiB -> bytes shared by create and update paths.
pub(crate) fn checked_memory_bytes(mb: u64) -> io::Result<u64> {
    if mb < 128 {
        return Err(io::Error::other("memory limit must be at least 128m"));
    }
    mb.checked_mul(1024 * 1024)
        .filter(|&b| b <= i64::MAX as u64)
        .ok_or_else(|| io::Error::other("memory limit is too large"))
}

/// Parses a storage size string such as `64m`, `512m`, `20g`, `50gb`, `1t`, or plain MiB into MiB.
pub(crate) fn parse_storage_mb(raw: &str) -> io::Result<u64> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() {
        return Err(io::Error::other("storage limit cannot be empty"));
    }
    let (num, mult) = if let Some(n) = s.strip_suffix("tb").or_else(|| s.strip_suffix("tib")).or_else(|| s.strip_suffix('t')) {
        (n, 1024.0 * 1024.0)
    } else if let Some(n) = s.strip_suffix("gb").or_else(|| s.strip_suffix("gib")).or_else(|| s.strip_suffix('g')) {
        (n, 1024.0)
    } else if let Some(n) = s.strip_suffix("mb").or_else(|| s.strip_suffix("mib")).or_else(|| s.strip_suffix('m')) {
        (n, 1.0)
    } else {
        (s.as_str(), 1.0)
    };
    let v: f64 = num.trim().parse().map_err(|_| io::Error::other(format!("invalid storage limit: {raw}")))?;
    if !v.is_finite() || v <= 0.0 {
        return Err(io::Error::other(format!("storage limit must be positive: {raw}")));
    }
    let mb_f = (v * mult).round();
    if !mb_f.is_finite() || mb_f < 64.0 || mb_f > (16u64 << 20) as f64 {
        return Err(io::Error::other("storage limit must be between 64m and 16t"));
    }
    let mb = mb_f as u64;
    checked_storage_bytes(mb)?;
    Ok(mb)
}

/// Checked conversion of storage MiB -> bytes shared by create and update paths.
pub(crate) fn checked_storage_bytes(mb: u64) -> io::Result<u64> {
    if mb < 64 {
        return Err(io::Error::other("storage limit must be at least 64m"));
    }
    mb.checked_mul(1024 * 1024)
        .filter(|&b| b <= (16u64 << 40))
        .ok_or_else(|| io::Error::other("storage limit is too large"))
}

/// Checked conversion of CPU count -> NanoCpus shared by create and update paths.
pub(crate) fn checked_nano_cpus(cpus: f64) -> io::Result<i64> {
    if !cpus.is_finite() || !(0.1..=1024.0).contains(&cpus) {
        return Err(io::Error::other("CPU limit must be between 0.1 and 1024"));
    }
    Ok((cpus * 1_000_000_000.0).round() as i64)
}

/// Parses a positive CPU count (e.g. `0.5`, `2`, `4.5`).
pub(crate) fn parse_cpus(raw: &str) -> io::Result<f64> {
    let v: f64 = raw.trim().parse().map_err(|_| io::Error::other(format!("invalid CPU limit: {raw}")))?;
    if !v.is_finite() || !(0.1..=1024.0).contains(&v) {
        return Err(io::Error::other("CPU limit must be between 0.1 and 1024"));
    }
    Ok((v * 100.0).round() / 100.0)
}

pub(crate) fn parse_home_mode(raw: &str) -> io::Result<HomeMode> {
    let s = raw.trim();
    if s.is_empty() || s.starts_with('-') {
        return Err(io::Error::other(format!("--home needs host, local, or a folder path\n{USAGE}")));
    }
    match s {
        "host" => Ok(HomeMode::Host),
        "local" => Ok(HomeMode::Local),
        other => Ok(HomeMode::Folder(other.to_owned())),
    }
}

/// True when `path` is on a FAT/exFAT filesystem that cannot store Linux permissions or symlinks.
#[cfg(target_os = "macos")]
pub(crate) fn is_fat_fs(path: &Path) -> bool {
    use std::ffi::{CStr, CString};
    use std::os::unix::ffi::OsStrExt;
    let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else { return false };
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(cpath.as_ptr(), &mut stat) } != 0 {
        return false;
    }
    let fstype = unsafe { CStr::from_ptr(stat.f_fstypename.as_ptr()) }.to_string_lossy().to_ascii_lowercase();
    matches!(fstype.as_str(), "exfat" | "msdos" | "vfat" | "fat32" | "fat16" | "fat")
}

/// True when `path` is on a FAT/exFAT filesystem (Linux `statfs` magic check).
#[cfg(target_os = "linux")]
pub(crate) fn is_fat_fs(path: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else { return false };
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(cpath.as_ptr(), &mut stat) } != 0 {
        return false;
    }
    // MSDOS_SUPER_MAGIC (0x4d44), EXFAT_SUPER_MAGIC (0x2011bab0)
    matches!(stat.f_type as u64, 0x4d44 | 0x2011_bab0)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub(crate) fn is_fat_fs(_path: &Path) -> bool {
    false
}

fn valid_ssh_user(u: &str) -> bool {
    !u.is_empty()
        && !u.starts_with('-')
        && u.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

pub(crate) fn is_wsl_env() -> bool {
    std::env::var_os("WSL_DISTRO_NAME").is_some() || Path::new("/proc/sys/fs/binfmt_misc/WSLInterop").exists()
}

/// Rejects host root `/` and Windows drive roots (`C:\`, `\\?\C:\`, `C:\Users`,
/// and `/mnt/<c>` / `/mnt/<c>/Users` under WSL).
pub(crate) fn is_forbidden_host_source(raw: &str, wsl: bool) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return true;
    }
    let slash_trimmed = trimmed.trim_end_matches('/');
    if slash_trimmed.is_empty() || slash_trimmed == "/." {
        return true;
    }
    // Windows drive roots (e.g. `C:`, `C:\`, `C:/`, `\\?\C:\`, `C:\Users`).
    let win_body = trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed);
    let bytes = win_body.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let rest = win_body[2..].trim_matches(['\\', '/']);
        if rest.is_empty() || rest.eq_ignore_ascii_case("users") {
            return true;
        }
    }
    if wsl {
        if slash_trimmed == "/mnt" {
            return true;
        }
        if let Some(rest) = slash_trimmed.strip_prefix("/mnt/") {
            let mut parts = rest.split('/');
            if let Some(drive) = parts.next()
                && drive.len() == 1
                && drive.as_bytes()[0].is_ascii_alphabetic()
            {
                match (parts.next(), parts.next()) {
                    (None, _) => return true,
                    (Some(u), None) if u.eq_ignore_ascii_case("users") => return true,
                    _ => {}
                }
            }
        }
    }
    false
}

/// Normalizes and validates an absolute guest mount target path.
pub(crate) fn normalize_mount_target(raw: &str, systemd: bool) -> io::Result<String> {
    if raw.is_empty() || raw.bytes().any(|b| b.is_ascii_control() || b == 0) {
        return Err(io::Error::other("mount target path is empty or contains invalid characters"));
    }
    if raw.contains(':') {
        return Err(io::Error::other(format!("mount target must not contain ':': {raw:?}")));
    }
    if !raw.starts_with('/') {
        return Err(io::Error::other(format!("mount target must be an absolute path inside the machine: {raw:?}")));
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(io::Error::other(format!("mount target must not contain '..': {raw:?}")));
        }
        parts.push(seg);
    }
    let norm = format!("/{}", parts.join("/"));
    if matches!(norm.as_str(), "/" | "/proc" | "/sys" | "/dev" | "/run" | "/var/run" | "/etc")
        || norm.starts_with("/proc/")
        || norm.starts_with("/sys/")
        || norm.starts_with("/dev/")
        || norm.starts_with("/run/")
        || norm.starts_with("/var/run/")
    {
        return Err(io::Error::other(format!("mount target {norm:?} is reserved by the machine")));
    }
    if systemd && norm == "/tmp" {
        return Err(io::Error::other("mount target \"/tmp\" conflicts with --systemd tmpfs"));
    }
    Ok(norm)
}

/// Parses `--mount HOST:GUEST[:ro|rw]` right-to-left so colons in host paths
/// (`/tmp/proj:2026:/workspace:ro`), relative folders (`p:/workspace:ro`),
/// Windows drive paths (`C:\work:/workspace:ro`), and extended-length paths
/// (`\\?\C:\work:/workspace:ro`) all round-trip cleanly.
pub(crate) fn parse_mount_spec(raw: &str) -> io::Result<ExtraMount> {
    if raw.is_empty() || raw.bytes().any(|b| b.is_ascii_control() || b == 0) {
        return Err(io::Error::other(format!("invalid --mount value {raw:?} (expected HOST:GUEST[:ro|rw])")));
    }
    let Some(last_colon) = raw.rfind(':') else {
        return Err(io::Error::other(format!("--mount requires HOST:GUEST[:ro|rw], got {raw:?}")));
    };
    let tail = &raw[last_colon + 1..];
    let (rest, read_only) = if tail.starts_with('/') {
        (raw, false)
    } else {
        let ro = match tail {
            "ro" => true,
            "rw" => false,
            other => return Err(io::Error::other(format!("invalid --mount option {other:?} (use ro or rw)"))),
        };
        (&raw[..last_colon], ro)
    };
    let Some(split_at) = rest.rfind(":/") else {
        return Err(io::Error::other(format!("--mount requires HOST:GUEST[:ro|rw] with an absolute guest path, got {raw:?}")));
    };
    let source = &rest[..split_at];
    let target_raw = &rest[split_at + 1..];
    if source.is_empty() {
        return Err(io::Error::other(format!("--mount host path cannot be empty: {raw:?}")));
    }
    if is_forbidden_host_source(source, is_wsl_env()) {
        return Err(io::Error::other(format!("refusing to mount host root {source:?} into a machine")));
    }
    let target = normalize_mount_target(target_raw, false)?;
    Ok(ExtraMount {
        source: source.to_owned(),
        target,
        read_only,
    })
}

/// Validates extra mounts against reserved machine paths, implicit home and
/// host-home binds, `--folder` targets, `--systemd` tmpfs mounts, and
/// duplicate guest mount points.
pub(crate) fn validate_extra_mounts(
    mounts: &[ExtraMount],
    occupied_targets: &[&str],
    systemd: bool,
) -> io::Result<()> {
    let mut seen = std::collections::BTreeSet::new();
    for m in mounts {
        if m.source.is_empty()
            || m.source.bytes().any(|b| b.is_ascii_control() || b == 0)
            || is_forbidden_host_source(&m.source, is_wsl_env())
        {
            return Err(io::Error::other(format!("invalid mount source: {:?}", m.source)));
        }
        let target = normalize_mount_target(&m.target, systemd)?;
        for &occ in occupied_targets {
            if !occ.is_empty() && target == occ {
                return Err(io::Error::other(format!("mount target {target:?} collides with an existing machine mount")));
            }
        }
        if !seen.insert(target.clone()) {
            return Err(io::Error::other(format!("duplicate mount target: {target:?}")));
        }
    }
    Ok(())
}

/// Validates an absolute path inside a machine (e.g. for `kiri machine code`).
pub(crate) fn validate_guest_path(path: &str) -> io::Result<()> {
    if path.is_empty() || !path.starts_with('/') || path.bytes().any(|b| b.is_ascii_control() || b == 0) {
        return Err(io::Error::other(format!("guest path must be an absolute path without control characters: {path:?}")));
    }
    Ok(())
}

/// Parses `kiri machine create` CLI args into `(name, pick, CreateOptions)`.
fn parse_create_args(args: &[String]) -> io::Result<(String, String, CreateOptions)> {
    let mut name: Option<String> = None;
    let mut distro: Option<String> = None;
    let mut image: Option<String> = None;
    let mut config_path: Option<String> = None;
    let mut cli_home: Option<HomeMode> = None;
    let mut cli_folder: Option<String> = None;
    let mut cli_mounts: Vec<ExtraMount> = Vec::new();
    let mut cli_cpus: Option<f64> = None;
    let mut cli_memory_mb: Option<u64> = None;
    let mut cli_storage_mb: Option<u64> = None;
    let mut cli_arch: Option<String> = None;
    let mut cli_setup: Option<String> = None;
    let mut cli_systemd = false;
    let mut cli_docker = false;
    let mut cli_ssh_agent = false;
    let mut cli_host_bridge = false;
    let mut i = 1;
    while i < args.len() {
        let a = args[i].as_str();
        let next_val = |flag: &str, idx: &mut usize| -> io::Result<String> {
            *idx += 1;
            args.get(*idx)
                .filter(|v| !v.is_empty() && !v.starts_with('-'))
                .cloned()
                .ok_or_else(|| io::Error::other(format!("{flag} needs a value\n{USAGE}")))
        };
        let eq_val = |flag: &str, v: &str| -> io::Result<String> {
            if v.is_empty() || v.starts_with('-') {
                return Err(io::Error::other(format!("{flag} needs a value\n{USAGE}")));
            }
            Ok(v.to_owned())
        };
        if a == "--systemd" {
            cli_systemd = true;
        } else if a == "--docker" {
            cli_docker = true;
        } else if a == "--ssh-agent" {
            cli_ssh_agent = true;
        } else if a == "--host-bridge" {
            cli_host_bridge = true;
        } else if a == "--config" || a == "--cloud-init" {
            config_path = Some(next_val(a, &mut i)?);
        } else if let Some(v) = a.strip_prefix("--config=").or_else(|| a.strip_prefix("--cloud-init=")) {
            config_path = Some(eq_val("--config", v)?);
        } else if a == "--distro" {
            distro = Some(next_val("--distro", &mut i)?);
        } else if let Some(v) = a.strip_prefix("--distro=") {
            distro = Some(eq_val("--distro", v)?);
        } else if a == "--image" {
            image = Some(next_val("--image", &mut i)?);
        } else if let Some(v) = a.strip_prefix("--image=") {
            image = Some(eq_val("--image", v)?);
        } else if a == "--home" {
            cli_home = Some(parse_home_mode(&next_val("--home", &mut i)?)?);
        } else if let Some(v) = a.strip_prefix("--home=") {
            cli_home = Some(parse_home_mode(&eq_val("--home", v)?)?);
        } else if a == "--folder" {
            cli_folder = Some(next_val("--folder", &mut i)?);
        } else if let Some(v) = a.strip_prefix("--folder=") {
            cli_folder = Some(eq_val("--folder", v)?);
        } else if a == "--mount" {
            cli_mounts.push(parse_mount_spec(&next_val("--mount", &mut i)?)?);
        } else if let Some(v) = a.strip_prefix("--mount=") {
            cli_mounts.push(parse_mount_spec(&eq_val("--mount", v)?)?);
        } else if a == "--cpus" {
            cli_cpus = Some(parse_cpus(&next_val("--cpus", &mut i)?)?);
        } else if let Some(v) = a.strip_prefix("--cpus=") {
            cli_cpus = Some(parse_cpus(&eq_val("--cpus", v)?)?);
        } else if a == "--memory" {
            cli_memory_mb = Some(parse_memory_mb(&next_val("--memory", &mut i)?)?);
        } else if let Some(v) = a.strip_prefix("--memory=") {
            cli_memory_mb = Some(parse_memory_mb(&eq_val("--memory", v)?)?);
        } else if a == "--storage" {
            cli_storage_mb = Some(parse_storage_mb(&next_val("--storage", &mut i)?)?);
        } else if let Some(v) = a.strip_prefix("--storage=") {
            cli_storage_mb = Some(parse_storage_mb(&eq_val("--storage", v)?)?);
        } else if a == "--arch" {
            cli_arch = Some(next_val("--arch", &mut i)?);
        } else if let Some(v) = a.strip_prefix("--arch=") {
            cli_arch = Some(eq_val("--arch", v)?);
        } else if a == "--setup" {
            cli_setup = Some(next_val("--setup", &mut i)?);
        } else if let Some(v) = a.strip_prefix("--setup=") {
            cli_setup = Some(eq_val("--setup", v)?);
        } else if a.starts_with('-') {
            return Err(io::Error::other(format!("unknown option {a:?}\n{USAGE}")));
        } else if name.is_none() {
            name = Some(a.to_owned());
        } else {
            return Err(io::Error::other(format!("unexpected argument {a:?}\n{USAGE}")));
        }
        i += 1;
    }
    if distro.is_some() && image.is_some() {
        return Err(io::Error::other(format!("use either --distro or --image, not both\n{USAGE}")));
    }
    let name = name.ok_or_else(|| io::Error::other("name a machine"))?;
    let mut opts = CreateOptions { auto_start: true, ..CreateOptions::default() };
    let mut cfg_distro: Option<String> = None;
    let mut cfg_image: Option<String> = None;
    if let Some(ref cp) = config_path {
        let cfg = crate::machine_config::load_config_file(Path::new(cp))?;
        cfg_distro = cfg.distro;
        cfg_image = cfg.image;
        if let Some(h) = cfg.home {
            opts.home = match h {
                crate::machine_config::ConfigHome::Host => HomeMode::Host,
                crate::machine_config::ConfigHome::Local => HomeMode::Local,
                crate::machine_config::ConfigHome::Folder(p) => HomeMode::Folder(p),
            };
        }
        opts.folder = cfg.folder;
        opts.mounts = cfg
            .mounts
            .into_iter()
            .map(|m| ExtraMount { source: m.source, target: m.target, read_only: m.read_only })
            .collect();
        opts.cpus = cfg.cpus;
        opts.memory_mb = cfg.memory_mb;
        opts.storage_mb = cfg.storage_mb;
        opts.arch = cfg.arch;
        if let Some(auto) = cfg.auto_start {
            opts.auto_start = auto;
        }
        if let Some(ap) = cfg.autoports {
            opts.autoports_off = !ap;
        }
        opts.systemd = cfg.systemd.unwrap_or(false);
        opts.docker = cfg.docker.unwrap_or(false);
        opts.ssh_agent = cfg.ssh_agent.unwrap_or(false);
        opts.host_bridge = cfg.host_bridge.unwrap_or(false);
        if !cfg.provision.is_empty() {
            opts.provision = Some(cfg.provision);
        }
    }
    // Explicit CLI flags override config file defaults; CLI --mount overrides
    // matching config targets and appends new ones (duplicate CLI targets still error).
    if let Some(h) = cli_home {
        opts.home = h;
    }
    if let Some(f) = cli_folder {
        opts.folder = Some(f);
    }
    let mut cli_targets = std::collections::BTreeSet::new();
    for cm in cli_mounts {
        let norm = normalize_mount_target(&cm.target, false)?;
        if !cli_targets.insert(norm.clone()) {
            return Err(io::Error::other(format!("duplicate mount target: {norm:?}")));
        }
        if let Some(existing) = opts
            .mounts
            .iter_mut()
            .find(|m| normalize_mount_target(&m.target, false).ok().as_deref() == Some(norm.as_str()))
        {
            *existing = cm;
        } else {
            opts.mounts.push(cm);
        }
    }
    if let Some(c) = cli_cpus {
        opts.cpus = Some(c);
    }
    if let Some(m) = cli_memory_mb {
        opts.memory_mb = Some(m);
    }
    if let Some(s) = cli_storage_mb {
        opts.storage_mb = Some(s);
    }
    if let Some(a) = cli_arch {
        opts.arch = Some(a);
    }
    if let Some(s) = cli_setup {
        opts.setup = Some(s);
    }
    if cli_systemd {
        opts.systemd = true;
    }
    if cli_docker {
        opts.docker = true;
    }
    if cli_ssh_agent {
        opts.ssh_agent = true;
    }
    if cli_host_bridge {
        opts.host_bridge = true;
    }
    let eff_distro = if distro.is_some() {
        distro
    } else if image.is_some() {
        None
    } else {
        cfg_distro
    };
    let eff_image = if image.is_some() {
        image
    } else if eff_distro.is_some() {
        None
    } else {
        cfg_image
    };
    let pick = if let Some(ref d) = eff_distro {
        let base = d.split(':').next().unwrap_or(d);
        if !DISTROS.iter().any(|(k, _)| *k == base) {
            let choices = DISTROS.iter().map(|(k, _)| *k).collect::<Vec<_>>().join("|");
            return Err(io::Error::other(format!("unknown distro {d:?} (choose {choices}, or use --image)\n{USAGE}")));
        }
        opts.distro = Some(base.to_owned());
        d.clone()
    } else if let Some(ref img) = eff_image {
        opts.distro = Some("custom".to_owned());
        opts.explicit_image = true;
        img.clone()
    } else {
        opts.distro = Some("ubuntu".to_owned());
        "ubuntu".to_owned()
    };
    Ok((name, pick, opts))
}

fn parse_update_args(args: &[String]) -> io::Result<(String, UpdateOptions)> {
    let mut name: Option<String> = None;
    let mut opts = UpdateOptions::default();
    let mut i = 1;
    while i < args.len() {
        let a = args[i].as_str();
        let next_val = |flag: &str, idx: &mut usize| -> io::Result<String> {
            *idx += 1;
            args.get(*idx).cloned().ok_or_else(|| io::Error::other(format!("{flag} needs a value")))
        };
        if a == "--cpus" {
            let v = next_val("--cpus", &mut i)?;
            opts.cpus = Some(if matches!(v.as_str(), "0" | "none" | "all") { None } else { Some(parse_cpus(&v)?) });
        } else if let Some(v) = a.strip_prefix("--cpus=") {
            opts.cpus = Some(if matches!(v, "0" | "none" | "all") { None } else { Some(parse_cpus(v)?) });
        } else if a == "--memory" {
            let v = next_val("--memory", &mut i)?;
            opts.memory_mb = Some(if matches!(v.as_str(), "0" | "none" | "all") { None } else { Some(parse_memory_mb(&v)?) });
        } else if let Some(v) = a.strip_prefix("--memory=") {
            opts.memory_mb = Some(if matches!(v, "0" | "none" | "all") { None } else { Some(parse_memory_mb(v)?) });
        } else if a == "--storage" {
            let v = next_val("--storage", &mut i)?;
            opts.storage_mb = Some(parse_storage_mb(&v)?);
        } else if let Some(v) = a.strip_prefix("--storage=") {
            opts.storage_mb = Some(parse_storage_mb(v)?);
        } else if a == "--auto" {
            let v = next_val("--auto", &mut i)?;
            opts.auto_start = Some(parse_bool_flag(&v)?);
        } else if let Some(v) = a.strip_prefix("--auto=") {
            opts.auto_start = Some(parse_bool_flag(v)?);
        } else if a == "--autoports" {
            let v = next_val("--autoports", &mut i)?;
            opts.autoports = Some(parse_bool_flag(&v)?);
        } else if let Some(v) = a.strip_prefix("--autoports=") {
            opts.autoports = Some(parse_bool_flag(v)?);
        } else if a == "--rename" {
            opts.rename = Some(next_val("--rename", &mut i)?);
        } else if let Some(v) = a.strip_prefix("--rename=") {
            opts.rename = Some(v.to_owned());
        } else if a == "--mount" {
            opts.mounts_add.push(parse_mount_spec(&next_val("--mount", &mut i)?)?);
        } else if let Some(v) = a.strip_prefix("--mount=") {
            opts.mounts_add.push(parse_mount_spec(v)?);
        } else if a == "--unmount" {
            opts.mounts_remove.push(normalize_mount_target(&next_val("--unmount", &mut i)?, false)?);
        } else if let Some(v) = a.strip_prefix("--unmount=") {
            opts.mounts_remove.push(normalize_mount_target(v, false)?);
        } else if a == "--systemd" {
            let v = next_val("--systemd", &mut i)?;
            opts.systemd = Some(parse_bool_flag(&v)?);
        } else if let Some(v) = a.strip_prefix("--systemd=") {
            opts.systemd = Some(parse_bool_flag(v)?);
        } else if a == "--docker" {
            let v = next_val("--docker", &mut i)?;
            opts.docker = Some(parse_bool_flag(&v)?);
        } else if let Some(v) = a.strip_prefix("--docker=") {
            opts.docker = Some(parse_bool_flag(v)?);
        } else if a == "--ssh-agent" {
            let v = next_val("--ssh-agent", &mut i)?;
            opts.ssh_agent = Some(parse_bool_flag(&v)?);
        } else if let Some(v) = a.strip_prefix("--ssh-agent=") {
            opts.ssh_agent = Some(parse_bool_flag(v)?);
        } else if a == "--host-bridge" {
            let v = next_val("--host-bridge", &mut i)?;
            opts.host_bridge = Some(parse_bool_flag(&v)?);
        } else if let Some(v) = a.strip_prefix("--host-bridge=") {
            opts.host_bridge = Some(parse_bool_flag(v)?);
        } else if a.starts_with('-') {
            return Err(io::Error::other(format!("unknown flag {a}\n{USAGE}")));
        } else if name.is_none() {
            name = Some(a.to_owned());
        } else {
            return Err(io::Error::other(format!("unexpected argument {a}\n{USAGE}")));
        }
        i += 1;
    }
    let name = name.ok_or_else(|| io::Error::other("name a machine"))?;
    Ok((name, opts))
}

fn parse_code_args(args: &[String]) -> io::Result<(String, Option<String>, EditorKind)> {
    let mut name: Option<String> = None;
    let mut path: Option<String> = None;
    let mut editor = EditorKind::Code;
    let mut i = 1;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--editor" {
            i += 1;
            let val = args.get(i).ok_or_else(|| io::Error::other(format!("--editor needs a value\n{USAGE}")))?;
            editor = EditorKind::parse(val)?;
        } else if let Some(v) = a.strip_prefix("--editor=") {
            editor = EditorKind::parse(v)?;
        } else if a.starts_with('-') {
            return Err(io::Error::other(format!("unknown option {a:?}\n{USAGE}")));
        } else if name.is_none() {
            name = Some(a.to_owned());
        } else if path.is_none() {
            validate_guest_path(a)?;
            path = Some(a.to_owned());
        } else {
            return Err(io::Error::other(format!("unexpected argument {a:?}\n{USAGE}")));
        }
        i += 1;
    }
    let name = name.ok_or_else(|| io::Error::other("name a machine"))?;
    validate_machine_name(&name)?;
    Ok((name, path, editor))
}

fn parse_bool_flag(raw: &str) -> io::Result<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "on" | "yes" => Ok(true),
        "0" | "false" | "off" | "no" => Ok(false),
        _ => Err(io::Error::other(format!("expected on or off, got {raw:?}"))),
    }
}

fn validate_machine_name(name: &str) -> io::Result<()> {
    if !valid_name(name) {
        return Err(io::Error::other("a machine name is letters, digits and dashes"));
    }
    Ok(())
}

fn validate_snapshot_name(snap: &str) -> io::Result<()> {
    if !valid_snapshot_name(snap) {
        return Err(io::Error::other(
            "a snapshot name must start with a letter or digit and use only letters, digits, dots, underscores and dashes (max 64 chars)",
        ));
    }
    Ok(())
}

fn parse_clone_args(args: &[String]) -> io::Result<(String, String, CloneOverrides)> {
    let mut src: Option<String> = None;
    let mut dst: Option<String> = None;
    let mut ov = CloneOverrides::default();
    let mut i = 1;
    while i < args.len() {
        let a = args[i].as_str();
        let next_val = |flag: &str, idx: &mut usize| -> io::Result<String> {
            *idx += 1;
            args.get(*idx)
                .filter(|v| !v.is_empty() && !v.starts_with('-'))
                .cloned()
                .ok_or_else(|| io::Error::other(format!("{flag} needs a value\n{USAGE}")))
        };
        let eq_val = |flag: &str, v: &str| -> io::Result<String> {
            if v.is_empty() || v.starts_with('-') {
                return Err(io::Error::other(format!("{flag} needs a value\n{USAGE}")));
            }
            Ok(v.to_owned())
        };
        if a == "--home" {
            ov.home = Some(parse_home_mode(&next_val("--home", &mut i)?)?);
        } else if let Some(v) = a.strip_prefix("--home=") {
            ov.home = Some(parse_home_mode(&eq_val("--home", v)?)?);
        } else if a == "--cpus" {
            ov.cpus = Some(parse_cpus(&next_val("--cpus", &mut i)?)?);
        } else if let Some(v) = a.strip_prefix("--cpus=") {
            ov.cpus = Some(parse_cpus(&eq_val("--cpus", v)?)?);
        } else if a == "--memory" {
            ov.memory_mb = Some(parse_memory_mb(&next_val("--memory", &mut i)?)?);
        } else if let Some(v) = a.strip_prefix("--memory=") {
            ov.memory_mb = Some(parse_memory_mb(&eq_val("--memory", v)?)?);
        } else if a == "--storage" {
            ov.storage_mb = Some(parse_storage_mb(&next_val("--storage", &mut i)?)?);
        } else if let Some(v) = a.strip_prefix("--storage=") {
            ov.storage_mb = Some(parse_storage_mb(&eq_val("--storage", v)?)?);
        } else if a.starts_with('-') {
            return Err(io::Error::other(format!("unknown option {a:?}\n{USAGE}")));
        } else if src.is_none() {
            src = Some(a.to_owned());
        } else if dst.is_none() {
            dst = Some(a.to_owned());
        } else {
            return Err(io::Error::other(format!("unexpected argument {a:?}\n{USAGE}")));
        }
        i += 1;
    }
    let src = src.ok_or_else(|| io::Error::other(format!("usage: kiri machine clone SRC DST\n{USAGE}")))?;
    let dst = dst.ok_or_else(|| io::Error::other(format!("usage: kiri machine clone SRC DST\n{USAGE}")))?;
    validate_machine_name(&src)?;
    validate_machine_name(&dst)?;
    if src == dst {
        return Err(io::Error::other("source and destination machine names must be different"));
    }
    Ok((src, dst, ov))
}

fn parse_snapshot_args(args: &[String]) -> io::Result<SnapshotCmd> {
    let sub = args.get(1).map(String::as_str).unwrap_or_default();
    match sub {
        "create" => {
            let mut name: Option<String> = None;
            let mut snap: Option<String> = None;
            let mut force = false;
            for a in &args[2..] {
                if a == "--force" || a == "-f" {
                    force = true;
                } else if a.starts_with('-') {
                    return Err(io::Error::other(format!("unknown option {a:?}\n{USAGE}")));
                } else if name.is_none() {
                    name = Some(a.clone());
                } else if snap.is_none() {
                    snap = Some(a.clone());
                } else {
                    return Err(io::Error::other(format!("unexpected argument {a:?}\n{USAGE}")));
                }
            }
            let name = name.ok_or_else(|| io::Error::other("usage: kiri machine snapshot create NAME SNAP [--force]"))?;
            let snap = snap.ok_or_else(|| io::Error::other("usage: kiri machine snapshot create NAME SNAP [--force]"))?;
            validate_machine_name(&name)?;
            validate_snapshot_name(&snap)?;
            Ok(SnapshotCmd::Create { name, snap, force })
        }
        "list" | "ls" => {
            let mut name: Option<String> = None;
            let mut json = false;
            for a in &args[2..] {
                if a == "--json" {
                    json = true;
                } else if a.starts_with('-') {
                    return Err(io::Error::other(format!("unknown option {a:?}\n{USAGE}")));
                } else if name.is_none() {
                    name = Some(a.clone());
                } else {
                    return Err(io::Error::other(format!("unexpected argument {a:?}\n{USAGE}")));
                }
            }
            let name = name.ok_or_else(|| io::Error::other("usage: kiri machine snapshot list NAME [--json]"))?;
            validate_machine_name(&name)?;
            Ok(SnapshotCmd::List { name, json })
        }
        "restore" => {
            let mut name: Option<String> = None;
            let mut snap: Option<String> = None;
            for a in &args[2..] {
                if a.starts_with('-') {
                    return Err(io::Error::other(format!("unknown option {a:?}\n{USAGE}")));
                } else if name.is_none() {
                    name = Some(a.clone());
                } else if snap.is_none() {
                    snap = Some(a.clone());
                } else {
                    return Err(io::Error::other(format!("unexpected argument {a:?}\n{USAGE}")));
                }
            }
            let name = name.ok_or_else(|| io::Error::other("usage: kiri machine snapshot restore NAME SNAP"))?;
            let snap = snap.ok_or_else(|| io::Error::other("usage: kiri machine snapshot restore NAME SNAP"))?;
            validate_machine_name(&name)?;
            validate_snapshot_name(&snap)?;
            Ok(SnapshotCmd::Restore { name, snap })
        }
        "rm" | "delete" => {
            let mut name: Option<String> = None;
            let mut snap: Option<String> = None;
            for a in &args[2..] {
                if a.starts_with('-') {
                    return Err(io::Error::other(format!("unknown option {a:?}\n{USAGE}")));
                } else if name.is_none() {
                    name = Some(a.clone());
                } else if snap.is_none() {
                    snap = Some(a.clone());
                } else {
                    return Err(io::Error::other(format!("unexpected argument {a:?}\n{USAGE}")));
                }
            }
            let name = name.ok_or_else(|| io::Error::other("usage: kiri machine snapshot rm NAME SNAP"))?;
            let snap = snap.ok_or_else(|| io::Error::other("usage: kiri machine snapshot rm NAME SNAP"))?;
            validate_machine_name(&name)?;
            validate_snapshot_name(&snap)?;
            Ok(SnapshotCmd::Remove { name, snap })
        }
        _ => Err(io::Error::other(format!(
            "usage: kiri machine snapshot create NAME SNAP [--force] | list NAME [--json] | restore NAME SNAP | rm NAME SNAP\n{USAGE}"
        ))),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExportFormat {
    Tar,
    TarGz,
}

pub(crate) fn export_format_for(path: &Path) -> io::Result<ExportFormat> {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        Ok(ExportFormat::TarGz)
    } else if lower.ends_with(".tar") {
        Ok(ExportFormat::Tar)
    } else {
        Err(io::Error::other("export path must end with .tar, .tar.gz, or .tgz"))
    }
}

fn parse_export_args(args: &[String]) -> io::Result<(String, std::path::PathBuf, ExportFormat)> {
    let mut name: Option<String> = None;
    let mut out: Option<String> = None;
    for a in &args[1..] {
        if a.starts_with('-') {
            return Err(io::Error::other(format!("unknown option {a:?}\n{USAGE}")));
        } else if name.is_none() {
            name = Some(a.clone());
        } else if out.is_none() {
            out = Some(a.clone());
        } else {
            return Err(io::Error::other(format!("unexpected argument {a:?}\n{USAGE}")));
        }
    }
    let name = name.ok_or_else(|| io::Error::other("usage: kiri machine export NAME OUT.tar[.gz]"))?;
    let out = out.ok_or_else(|| io::Error::other("usage: kiri machine export NAME OUT.tar[.gz]"))?;
    validate_machine_name(&name)?;
    if out.trim().is_empty() {
        return Err(io::Error::other("export path cannot be empty"));
    }
    let path = std::path::PathBuf::from(&out);
    let fmt = export_format_for(&path)?;
    Ok((name, path, fmt))
}

fn parse_import_args(args: &[String]) -> io::Result<(String, std::path::PathBuf, CreateOptions)> {
    let mut name: Option<String> = None;
    let mut file: Option<String> = None;
    let mut opts = CreateOptions { auto_start: true, distro: Some("custom".to_owned()), explicit_image: true, ..CreateOptions::default() };
    let mut i = 1;
    while i < args.len() {
        let a = args[i].as_str();
        let next_val = |flag: &str, idx: &mut usize| -> io::Result<String> {
            *idx += 1;
            args.get(*idx)
                .filter(|v| !v.is_empty() && !v.starts_with('-'))
                .cloned()
                .ok_or_else(|| io::Error::other(format!("{flag} needs a value\n{USAGE}")))
        };
        let eq_val = |flag: &str, v: &str| -> io::Result<String> {
            if v.is_empty() || v.starts_with('-') {
                return Err(io::Error::other(format!("{flag} needs a value\n{USAGE}")));
            }
            Ok(v.to_owned())
        };
        if a == "--systemd" {
            opts.systemd = true;
        } else if a == "--docker" {
            opts.docker = true;
        } else if a == "--ssh-agent" {
            opts.ssh_agent = true;
        } else if a == "--host-bridge" {
            opts.host_bridge = true;
        } else if a == "--home" {
            opts.home = parse_home_mode(&next_val("--home", &mut i)?)?;
        } else if let Some(v) = a.strip_prefix("--home=") {
            opts.home = parse_home_mode(&eq_val("--home", v)?)?;
        } else if a == "--folder" {
            opts.folder = Some(next_val("--folder", &mut i)?);
        } else if let Some(v) = a.strip_prefix("--folder=") {
            opts.folder = Some(eq_val("--folder", v)?);
        } else if a == "--mount" {
            opts.mounts.push(parse_mount_spec(&next_val("--mount", &mut i)?)?);
        } else if let Some(v) = a.strip_prefix("--mount=") {
            opts.mounts.push(parse_mount_spec(&eq_val("--mount", v)?)?);
        } else if a == "--cpus" {
            opts.cpus = Some(parse_cpus(&next_val("--cpus", &mut i)?)?);
        } else if let Some(v) = a.strip_prefix("--cpus=") {
            opts.cpus = Some(parse_cpus(&eq_val("--cpus", v)?)?);
        } else if a == "--memory" {
            opts.memory_mb = Some(parse_memory_mb(&next_val("--memory", &mut i)?)?);
        } else if let Some(v) = a.strip_prefix("--memory=") {
            opts.memory_mb = Some(parse_memory_mb(&eq_val("--memory", v)?)?);
        } else if a == "--storage" {
            opts.storage_mb = Some(parse_storage_mb(&next_val("--storage", &mut i)?)?);
        } else if let Some(v) = a.strip_prefix("--storage=") {
            opts.storage_mb = Some(parse_storage_mb(&eq_val("--storage", v)?)?);
        } else if a == "--arch" {
            opts.arch = Some(next_val("--arch", &mut i)?);
        } else if let Some(v) = a.strip_prefix("--arch=") {
            opts.arch = Some(eq_val("--arch", v)?);
        } else if a == "--setup" {
            opts.setup = Some(next_val("--setup", &mut i)?);
        } else if let Some(v) = a.strip_prefix("--setup=") {
            opts.setup = Some(eq_val("--setup", v)?);
        } else if a.starts_with('-') {
            return Err(io::Error::other(format!("unknown option {a:?}\n{USAGE}")));
        } else if name.is_none() {
            name = Some(a.to_owned());
        } else if file.is_none() {
            file = Some(a.to_owned());
        } else {
            return Err(io::Error::other(format!("unexpected argument {a:?}\n{USAGE}")));
        }
        i += 1;
    }
    let name = name.ok_or_else(|| io::Error::other("usage: kiri machine import NAME IN.tar[.gz|.zst]"))?;
    let file = file.ok_or_else(|| io::Error::other("usage: kiri machine import NAME IN.tar[.gz|.zst]"))?;
    validate_machine_name(&name)?;
    Ok((name, std::path::PathBuf::from(file), opts))
}

fn validate_username(user: &str) -> io::Result<()> {
    if user.is_empty()
        || user == "."
        || user == ".."
        || user.starts_with('-')
        || user.contains(['/', ':', '\0'])
        || user.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(io::Error::other(format!("invalid machine user name: {user:?}")));
    }
    Ok(())
}

/// Checks that `machine-{name}` exists and is labeled as a Kiri machine with
/// matching label `dev.kiri.machine == name`, returning its immutable container
/// ID and inspect payload.
fn inspect_machine_with<Req>(name: &str, mut req: Req) -> io::Result<(String, serde_json::Value)>
where
    Req: FnMut(&str, &str, Option<&serde_json::Value>) -> io::Result<client::Response>,
{
    validate_machine_name(name)?;
    let r = req("GET", &format!("/containers/{}/json", container(name)), None)?;
    if r.status == 404 {
        return Err(io::Error::other(format!("no such machine: {name}")));
    }
    if !r.ok() {
        return Err(io::Error::other(r.error()));
    }
    let info: serde_json::Value = serde_json::from_slice(&r.body).unwrap_or_default();
    if info["Config"]["Labels"][LABEL].as_str() != Some(name) {
        return Err(io::Error::other(format!("no such machine: {name}")));
    }
    let id = info["Id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains(['/', '?', '#', '\\', '\r', '\n', '\0']))
        .ok_or_else(|| io::Error::other(format!("machine {name} inspect response missing container id")))?
        .to_owned();
    Ok((id, info))
}

pub fn run(args: &[String]) -> io::Result<()> {
    if wants_help(args) {
        println!("{USAGE}");
        return Ok(());
    }
    if args.is_empty() {
        return Err(io::Error::other(USAGE));
    }
    if args[0] == "ssh-config" {
        return ssh_config_cli(&args[1..]);
    }
    // Validate create/update/code/clone/snapshot/export/import flags before checking daemon connectivity.
    let parsed_create = if args[0] == "create" { Some(parse_create_args(args)?) } else { None };
    let parsed_update = if args[0] == "update" { Some(parse_update_args(args)?) } else { None };
    let parsed_code = if args[0] == "code" { Some(parse_code_args(args)?) } else { None };
    let parsed_clone = if args[0] == "clone" { Some(parse_clone_args(args)?) } else { None };
    let parsed_snapshot = if args[0] == "snapshot" { Some(parse_snapshot_args(args)?) } else { None };
    let parsed_export = if args[0] == "export" { Some(parse_export_args(args)?) } else { None };
    let parsed_import = if args[0] == "import" { Some(parse_import_args(args)?) } else { None };
    let name = args.get(1).map(String::as_str).unwrap_or_default();
    let need_name = || {
        if name.is_empty() || name.starts_with('-') {
            Err(io::Error::other("name a machine"))
        } else {
            validate_machine_name(name)
        }
    };
    if matches!(args.first().map(String::as_str), Some("shell" | "start" | "stop" | "restart" | "delete" | "rm")) {
        need_name()?;
    }
    if matches!(args.first().map(String::as_str), Some("start" | "stop" | "restart" | "delete" | "rm")) && args.len() > 2 {
        let extra = &args[2];
        if matches!(args[0].as_str(), "delete" | "rm") {
            return Err(io::Error::other(format!(
                "unexpected argument {extra:?} (to delete a snapshot, use: kiri machine snapshot rm NAME SNAP)"
            )));
        }
        return Err(io::Error::other(format!("unexpected argument {extra:?}\n{USAGE}")));
    }
    if matches!(args[0].as_str(), "list" | "ls")
        && let Some(extra) = args[1..].iter().find(|a| *a != "--json")
    {
        return Err(io::Error::other(format!("unexpected argument {extra:?}\n{USAGE}")));
    }
    if !client::alive() {
        return Err(io::Error::other("kiri daemon is not running: open Kiri.app or run `kiri daemon`"));
    }
    match args.first().map(String::as_str) {
        Some("create") => {
            let (name, pick, opts) = parsed_create.expect("parsed above");
            create(&name, &pick, &opts)
        }
        Some("update") => {
            let (name, opts) = parsed_update.expect("parsed above");
            update(&name, &opts)
        }
        Some("code") => {
            let (name, path, editor) = parsed_code.expect("parsed above");
            code_open(&name, path.as_deref(), editor)
        }
        Some("clone") => {
            let (src, dst, ov) = parsed_clone.expect("parsed above");
            clone_cli(&src, &dst, &ov)
        }
        Some("snapshot") => {
            let cmd = parsed_snapshot.expect("parsed above");
            snapshot_cli(cmd)
        }
        Some("export") => {
            let (name, out, fmt) = parsed_export.expect("parsed above");
            export_cli(&name, &out, fmt)
        }
        Some("import") => {
            let (name, file, opts) = parsed_import.expect("parsed above");
            import_cli(&name, &file, &opts)
        }
        Some("list" | "ls") => list(args.iter().any(|a| a == "--json")),
        Some("shell") => {
            let cmd: Vec<&str> = args.iter().position(|a| a == "--").map(|i| args[i + 1..].iter().map(String::as_str).collect()).unwrap_or_default();
            shell(name, &cmd)
        }
        Some("ssh-proxy") => {
            if name.is_empty() || name.starts_with('-') {
                return Err(io::Error::other("name a machine"));
            }
            ssh_proxy(name)
        }
        Some(verb @ ("start" | "stop" | "restart")) => {
            lifecycle_with(verb, name, client::request)?;
            if matches!(verb, "start" | "restart") {
                let _ = sync_ssh_config_if_enabled();
            }
            Ok(())
        }
        Some("delete" | "rm") => {
            delete_with(name, client::request)?;
            let _ = cleanup_machine_images_with(name, client::request);
            let _ = sync_ssh_config_if_enabled();
            println!("deleted machine {name}");
            Ok(())
        }
        _ => Err(io::Error::other(USAGE)),
    }
}

fn lifecycle_with<Req>(verb: &str, name: &str, mut req: Req) -> io::Result<()>
where
    Req: FnMut(&str, &str, Option<&serde_json::Value>) -> io::Result<client::Response>,
{
    let (id, _) = inspect_machine_with(name, &mut req)?;
    // Already running, or already stopped: Docker's 304, with no body, is done
    // (it printed an empty `kiri: ` and failed).
    let r = req("POST", &format!("/containers/{}/{verb}", urlish(&id)), None)?;
    if r.status == 404 {
        return Err(io::Error::other(format!("no such machine: {name}")));
    }
    if !r.ok() && r.status != 304 {
        return Err(io::Error::other(r.error()));
    }
    Ok(())
}

fn delete_with<Req>(name: &str, mut req: Req) -> io::Result<()>
where
    Req: FnMut(&str, &str, Option<&serde_json::Value>) -> io::Result<client::Response>,
{
    let (id, _) = inspect_machine_with(name, &mut req)?;
    // Stop cleanly before deleting so systemd, services, and open host-home
    // writes flush before the container is removed. Already-stopped machines
    // answer 304 immediately without waking a sleeping VM.
    let stop = req("POST", &format!("/containers/{}/stop", urlish(&id)), None)?;
    if stop.status == 404 {
        return Err(io::Error::other(format!("no such machine: {name}")));
    }
    if !stop.ok() && stop.status != 304 {
        return Err(io::Error::other(stop.error()));
    }
    let r = req("DELETE", &format!("/containers/{}?v=1", urlish(&id)), None)?;
    if r.status == 404 {
        return Err(io::Error::other(format!("no such machine: {name}")));
    }
    if !r.ok() {
        return Err(io::Error::other(r.error()));
    }
    Ok(())
}

/// Checks that `machine-{name}` exists, is a Kiri machine, and is running,
/// returning its immutable container ID, configured home mode, and whether
/// opt-in SSH agent forwarding and host bridge integration are enabled.
fn ensure_machine_running_with<Req>(name: &str, mut req: Req) -> io::Result<(String, HomeMode, bool, bool)>
where
    Req: FnMut(&str, &str, Option<&serde_json::Value>) -> io::Result<client::Response>,
{
    let (id, info) = inspect_machine_with(name, &mut req)?;
    if info["State"]["Running"].as_bool() != Some(true) {
        return Err(io::Error::other(format!("machine {name} is stopped: run `kiri machine start {name}`")));
    }
    let home_mode = match info["Config"]["Labels"][LABEL_HOME].as_str() {
        Some("local") => HomeMode::Local,
        Some("host") | None => HomeMode::Host,
        Some(dir) if !dir.is_empty() => HomeMode::Folder(dir.to_owned()),
        _ => HomeMode::Host,
    };
    let ssh_agent = info["Config"]["Labels"][LABEL_SSH_AGENT].as_str() == Some("1");
    let host_bridge = info["Config"]["Labels"][LABEL_HOST_BRIDGE].as_str() == Some("1");
    Ok((id, home_mode, ssh_agent, host_bridge))
}

/// Quotes `s` as one POSIX shell word. Safe identifier/path words stay
/// unquoted so generated scripts stay readable; anything with spaces,
/// quotes, or shell metacharacters is single-quoted.
fn sh_quote(s: &str) -> String {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/')) {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// The host's homes folder, mounted at the same path in every machine.
pub(crate) const HOMES: &str = if cfg!(target_os = "macos") { "/Users" } else { "/home" };

/// The host user's name, uid and gid. Resolves from the OS passwd database
/// first so a forged `$USER` env var cannot inject into shell scripts; falls
/// back to a validated `$USER` or `"user"`. root is always `root`.
pub(crate) fn user() -> (String, u32, u32) {
    // SAFETY: getuid/getgid cannot fail.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    if uid == 0 {
        return ("root".to_owned(), 0, 0);
    }
    let valid_user = |s: &str| {
        !s.is_empty()
            && s.len() <= 32
            && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
            && !s.starts_with('-')
    };
    let from_pw = unsafe {
        let mut pwd: libc::passwd = std::mem::zeroed();
        let mut res: *mut libc::passwd = std::ptr::null_mut();
        let mut buf = vec![0u8; 4096];
        let rc = libc::getpwuid_r(uid, &mut pwd, buf.as_mut_ptr().cast::<libc::c_char>(), buf.len(), &mut res);
        if rc == 0 && !res.is_null() && !pwd.pw_name.is_null() {
            std::ffi::CStr::from_ptr(pwd.pw_name).to_str().ok().map(str::to_owned)
        } else {
            None
        }
    };
    let name = from_pw
        .filter(|u| valid_user(u))
        .or_else(|| std::env::var("USER").ok().filter(|u| valid_user(u)))
        .unwrap_or_else(|| "user".to_owned());
    (name, uid, gid)
}

/// The user's home in the machine when shared with the host: under HOMES, as on the host; root's is /root.
pub(crate) fn home(user: &str) -> String {
    if user == "root" { "/root".to_owned() } else { format!("{HOMES}/{user}") }
}

/// The user's home in the machine when kept on the machine's own disk (`--home local`)
/// or mounted from a chosen folder (`--home DIR`). Avoids colliding with the host's HOMES mount.
pub(crate) fn local_home(user: &str) -> String {
    if user == "root" {
        "/root".to_owned()
    } else if HOMES == "/home" {
        format!("/var/home/{user}")
    } else {
        format!("/home/{user}")
    }
}
/// A parsed image reference for `kiri machine create`: the full reference
/// passed to `/images/{ref}/json` and `POST /containers/create`, plus the
/// `fromImage` and `tag` query values for `POST /images/create` when pulling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MachineImage {
    pub full: String,
    pub from_image: String,
    pub tag: String,
}

impl MachineImage {
    pub fn inspect_path(&self) -> String {
        format!("/images/{}/json", percent_encode_image_ref(&self.full))
    }

    pub fn pull_path(&self, arch: Option<&str>) -> String {
        let mut p = format!("/images/create?fromImage={}&tag={}", urlish(&self.from_image), urlish(&self.tag));
        if let Some(a) = arch.filter(|a| !a.is_empty()) {
            let plat = if a.contains('/') { a.to_owned() } else { format!("linux/{a}") };
            p.push_str(&format!("&platform={}", urlish(&plat)));
        }
        p
    }
}

fn percent_encode_image_ref(reference: &str) -> String {
    urlish(reference)
}

pub(crate) fn parse_machine_image(pick: &str) -> MachineImage {
    // Support `--distro ubuntu:26.04` as well as bare `--distro ubuntu`.
    let resolved: String = if let Some((_, img)) = DISTROS.iter().find(|(d, _)| *d == pick) {
        (*img).to_owned()
    } else if let Some((d, ver)) = pick.split_once(':')
        && !ver.is_empty()
        && !ver.contains('/')
        && let Some((_, default_img)) = DISTROS.iter().find(|(name, _)| *name == d)
    {
        let repo = default_img.rsplit_once(':').map_or(*default_img, |(r, _)| r);
        format!("{repo}:{ver}")
    } else {
        pick.to_owned()
    };
    let image = resolved.as_str();
    if let Some((repo, digest)) = image.split_once('@').filter(|(_, d)| d.starts_with("sha256:")) {
        // Strip an optional `:tag` label before `@sha256:...` for `fromImage`,
        // keeping any registry `:port` before the last `/`.
        let from_image = match repo.rsplit_once(':') {
            Some((r, t)) if !t.contains('/') && !t.is_empty() => r,
            _ => repo,
        };
        return MachineImage {
            full: image.to_owned(),
            from_image: from_image.to_owned(),
            tag: digest.to_owned(),
        };
    }
    let (repo, tag) = match image.rsplit_once(':') {
        Some((r, t)) if !t.contains('/') && !t.is_empty() => (r, t),
        _ => (image, "latest"),
    };
    MachineImage {
        full: format!("{repo}:{tag}"),
        from_image: repo.to_owned(),
        tag: tag.to_owned(),
    }
}

/// True when `pick` looks like an explicit local archive file path rather than
/// a registry reference. Never probes bare names against the current working
/// directory so an untrusted file named e.g. `./ubuntu` cannot hijack a distro.
pub(crate) fn looks_like_file(pick: &str) -> bool {
    let lower = pick.to_ascii_lowercase();
    let drive_prefix = pick.as_bytes().get(1) == Some(&b':') && pick.as_bytes()[0].is_ascii_alphabetic();
    pick.starts_with("./")
        || pick.starts_with("../")
        || pick.starts_with('/')
        || pick.starts_with("~/")
        || pick.contains('\\')
        || drive_prefix
        || lower.ends_with(".tar")
        || lower.ends_with(".tar.gz")
        || lower.ends_with(".tgz")
        || lower.ends_with(".tar.zst")
}

/// Loads a saved Docker/OCI image archive or imports an exported rootfs tarball from disk.
pub(crate) fn load_image_file(path: &Path, machine_name: &str, arch: Option<&str>) -> io::Result<String> {
    if !path.is_file() {
        return Err(io::Error::other(format!("file not found: {}", path.display())));
    }
    let lower = path.to_string_lossy().to_ascii_lowercase();
    if lower.ends_with(".tar.xz") || lower.ends_with(".txz") {
        return Err(io::Error::other("xz-compressed archives (.tar.xz) are not supported; decompress to .tar, .tar.gz, or .tar.zst first"));
    }
    let load_path = match arch.filter(|a| !a.is_empty()) {
        Some(a) => {
            let plat = if a.contains('/') { a.to_owned() } else { format!("linux/{a}") };
            format!("/images/load?platform={}", urlish(&plat))
        }
        None => "/images/load".to_owned(),
    };
    let loaded = client::post_stream(&load_path, "application/x-tar", |w| {
        let mut f = std::fs::File::open(path)?;
        io::copy(&mut f, w)?;
        Ok(())
    })?;
    if loaded.ok() {
        if let Some(img) = parse_loaded_image(&loaded.body) {
            return Ok(img);
        }
        return Err(io::Error::other("image archive loaded without reporting an image name or ID"));
    }
    let load_err = loaded.error();
    // Only fall back to rootfs import when `/images/load` specifically reports
    // the archive is not a saved Docker/OCI image (no manifest.json or index.json).
    // Preserve genuine image-load errors such as platform mismatches or corrupt metadata.
    if !load_err.contains("not an image archive: no manifest.json or index.json") {
        return Err(io::Error::other(format!("could not load image archive: {load_err}")));
    }
    // Not a docker-save archive: import as an exported rootfs tarball under the
    // machine's managed base repo so deleting the machine cleans it up cleanly.
    let repo = base_repo(machine_name);
    let tag = format!("imported-{}", unique_tag_suffix());
    let mut import_path = format!("/images/create?fromSrc=-&repo={}&tag={}", urlish(&repo), urlish(&tag));
    if let Some(a) = arch.filter(|a| !a.is_empty()) {
        let plat = if a.contains('/') { a.to_owned() } else { format!("linux/{a}") };
        import_path.push_str(&format!("&platform={}", urlish(&plat)));
    }
    let imported = client::post_stream(&import_path, "application/x-tar", |w| {
        let mut f = std::fs::File::open(path)?;
        io::copy(&mut f, w)?;
        Ok(())
    })?;
    if imported.ok() {
        return Ok(format!("{repo}:{tag}"));
    }
    Err(io::Error::other(format!(
        "{} could not be imported as a root filesystem: {}",
        path.file_name().unwrap_or(path.as_os_str()).to_string_lossy(),
        imported.error()
    )))
}

pub(crate) fn parse_loaded_image(body: &[u8]) -> Option<String> {
    for line in String::from_utf8_lossy(body).lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        let Some(stream) = v["stream"].as_str() else { continue };
        if let Some(name) = stream.trim().strip_prefix("Loaded image: ") {
            if !name.is_empty() {
                return Some(name.to_owned());
            }
        }
        if let Some(id) = stream.trim().strip_prefix("Loaded image ID: ") {
            if !id.is_empty() {
                return Some(id.to_owned());
            }
        }
    }
    None
}

fn image_arch_matches(probe: &client::Response, from_image: &str, arch: Option<&str>) -> bool {
    let want_arch = effective_want_arch(from_image, arch);
    let got_arch = probe.json()["Architecture"].as_str().map(str::to_owned);
    !matches!((want_arch, got_arch.as_deref()), (Some(want), Some(got)) if !got.is_empty() && want != got)
}

fn pin_orig_image_backup<F>(old_id: &str, req: &mut F) -> io::Result<String>
where
    F: FnMut(&str, &str, Option<&serde_json::Value>) -> io::Result<client::Response>,
{
    let backup_tag = unique_tag_suffix();
    let backup_ref = format!("{DISTRO_BACKUP_REPO}:{backup_tag}");
    let pin_path = format!(
        "/images/{}/tag?repo={}&tag={}",
        percent_encode_image_ref(old_id),
        urlish(DISTRO_BACKUP_REPO),
        urlish(&backup_tag)
    );
    let r = req("POST", &pin_path, None)?;
    if r.ok() {
        Ok(backup_ref)
    } else {
        Err(io::Error::other(format!(
            "failed to preserve existing image before pull: {}",
            r.error()
        )))
    }
}

fn restore_orig_image_backup<F>(
    source: &str,
    from_image: &str,
    source_tag: &str,
    old_id: &str,
    backup_ref: &str,
    cur_id: Option<&str>,
    req: &mut F,
) -> io::Result<()>
where
    F: FnMut(&str, &str, Option<&serde_json::Value>) -> io::Result<client::Response>,
{
    if cur_id == Some(old_id) {
        let _ = req("DELETE", &format!("/images/{}", percent_encode_image_ref(backup_ref)), None);
        return Ok(());
    }
    let restore_path = format!(
        "/images/{}/tag?repo={}&tag={}",
        percent_encode_image_ref(backup_ref),
        urlish(from_image),
        urlish(source_tag)
    );
    match req("POST", &restore_path, None) {
        Ok(r) if r.ok() => {
            let _ = req("DELETE", &format!("/images/{}", percent_encode_image_ref(backup_ref)), None);
            Ok(())
        }
        Ok(r) => Err(io::Error::other(format!(
            "failed to restore existing image {source} (backup kept at {backup_ref}): {}",
            r.error()
        ))),
        Err(e) => Err(io::Error::other(format!(
            "failed to restore existing image {source} (backup kept at {backup_ref}): {e}"
        ))),
    }
}

fn tag_into_machine_cache<F>(
    source: &str,
    from_image: &str,
    source_tag: &str,
    cache_repo: &str,
    cache_tag: &str,
    arch: Option<&str>,
    orig_raw_id: Option<&str>,
    backup_ref: Option<&str>,
    untag_if_new: bool,
    req: &mut F,
) -> io::Result<String>
where
    F: FnMut(&str, &str, Option<&serde_json::Value>) -> io::Result<client::Response>,
{
    let cache_full = format!("{cache_repo}:{cache_tag}");
    let pulled_id = if untag_if_new || backup_ref.is_some() {
        req("GET", &format!("/images/{}/json", percent_encode_image_ref(source)), None)
            .ok()
            .filter(|r| r.status == 200)
            .and_then(|r| r.json()["Id"].as_str().map(str::to_owned))
    } else {
        None
    };
    let tag_source = pulled_id.as_deref().unwrap_or(source);
    let tag_path = format!(
        "/images/{}/tag?repo={}&tag={}",
        percent_encode_image_ref(tag_source),
        urlish(cache_repo),
        urlish(cache_tag)
    );
    let tag_ok = req("POST", &tag_path, None).is_ok_and(|r| r.ok());
    let cache_ready = if tag_ok {
        true
    } else {
        // A concurrent machine create may have already tagged `cache_full` and
        // untagged `source`; reuse `cache_full` if it is now present and matches.
        req("GET", &format!("/images/{}/json", percent_encode_image_ref(&cache_full)), None)
            .is_ok_and(|r| r.status == 200 && image_arch_matches(&r, from_image, arch))
    };

    if let (Some(old_id), Some(bref)) = (orig_raw_id, backup_ref) {
        // Always restore the user's pre-existing tag from the temporary backup pin,
        // even if tagging the pulled image into the machine cache failed.
        restore_orig_image_backup(source, from_image, source_tag, old_id, bref, pulled_id.as_deref(), req)?;
    } else if untag_if_new && cache_ready {
        // Only remove the temporary raw tag if post-pull inspection confirmed its ID
        // and it still points to that same image (never untag without verified ownership).
        let still_ours = match pulled_id.as_deref() {
            Some(pid) => req("GET", &format!("/images/{}/json", percent_encode_image_ref(source)), None)
                .ok()
                .filter(|r| r.status == 200)
                .and_then(|r| r.json()["Id"].as_str().map(|id| id == pid))
                .unwrap_or(false),
            None => false,
        };
        if still_ours {
            let _ = req("DELETE", &format!("/images/{}", percent_encode_image_ref(source)), None);
        }
    }

    if cache_ready {
        Ok(cache_full)
    } else if backup_ref.is_some() {
        Err(io::Error::other(format!("failed to cache machine image {cache_full}")))
    } else {
        Ok(source.to_owned())
    }
}

/// Ensures `image` is present in the daemon's image store for the requested
/// architecture, storing machine-pulled images under `kiri-machine-distro/` so
/// they do not clutter the user's Docker Images list. Returns `(resolved_ref, pulled)`.
fn ensure_machine_image_with<F, P>(image: &MachineImage, arch: Option<&str>, mut req: F, mut on_pull: P) -> io::Result<(String, bool)>
where
    F: FnMut(&str, &str, Option<&serde_json::Value>) -> io::Result<client::Response>,
    P: FnMut(&str),
{
    let cache = distro_cache_ref(&image.from_image, &image.tag, arch);
    let cache_full = cache.as_ref().map(|(r, t)| format!("{r}:{t}"));
    let builtin = is_builtin_distro_repo(&image.from_image);

    // Check internal machine cache first for built-in distros and explicit-arch requests
    // so repeated creates never touch or overwrite the user's own Docker tags.
    if (builtin || arch.is_some()) && let Some(ref cf) = cache_full {
        let probe = req("GET", &format!("/images/{}/json", percent_encode_image_ref(cf)), None)?;
        if probe.status == 200 && image_arch_matches(&probe, &image.from_image, arch) {
            return Ok((cf.clone(), false));
        } else if probe.status != 200 && probe.status != 404 {
            return Err(io::Error::other(probe.error()));
        }
    }

    let probe = req("GET", &image.inspect_path(), None)?;
    let orig_raw_id = if probe.status == 200 {
        probe.json()["Id"].as_str().filter(|s| !s.is_empty()).map(str::to_owned)
    } else {
        None
    };
    let had_raw = probe.status == 200;
    if probe.status == 200 {
        if image_arch_matches(&probe, &image.from_image, arch) {
            if builtin && let Some((ref c_repo, ref c_tag)) = cache {
                return Ok((
                    tag_into_machine_cache(&image.full, &image.from_image, &image.tag, c_repo, c_tag, arch, None, None, false, &mut req)?,
                    false,
                ));
            }
            return Ok((image.full.clone(), false));
        }
    } else if probe.status != 404 {
        return Err(io::Error::other(probe.error()));
    }

    // Internal machine images (snapshots, restored/cloned bases, distro cache) only
    // exist locally and must never be pulled from a remote registry.
    if is_internal_machine_repo(&image.from_image) {
        return Err(io::Error::other(format!("machine image {} not found locally", image.full)));
    }

    // For custom images without explicit arch (or arch mismatch against raw tag),
    // also check the internal cache before pulling from a registry.
    if !(builtin || arch.is_some()) && let Some(ref cf) = cache_full {
        let cprobe = req("GET", &format!("/images/{}/json", percent_encode_image_ref(cf)), None)?;
        if cprobe.status == 200 && image_arch_matches(&cprobe, &image.from_image, arch) {
            return Ok((cf.clone(), false));
        } else if cprobe.status != 200 && cprobe.status != 404 {
            return Err(io::Error::other(cprobe.error()));
        }
    }

    // Never overwrite a pre-existing user image if we cannot store the pulled
    // foreign-architecture image under a separate internal cache tag.
    if cache.is_none() && orig_raw_id.is_some() {
        return Err(io::Error::other(format!(
            "refusing to pull {} over existing local image without a separate cache tag",
            image.full
        )));
    }

    // When pulling a foreign architecture over a pre-existing user tag, pin the
    // original image under a temporary internal tag first so the image store does
    // not garbage-collect its blobs when the pull overwrites the tag.
    let backup_ref = if cache.is_some()
        && let Some(ref old_id) = orig_raw_id
    {
        Some(pin_orig_image_backup(old_id, &mut req)?)
    } else {
        None
    };

    on_pull(&image.full);
    let pull_res = ok(req("POST", &image.pull_path(arch), None)).and_then(|pulled| {
        if let Some(e) = String::from_utf8_lossy(&pulled.body)
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .find_map(|v| v["error"].as_str().map(str::to_owned))
        {
            Err(io::Error::other(e))
        } else {
            Ok(())
        }
    });
    if let Err(pull_err) = pull_res {
        if let (Some(old_id), Some(bref)) = (orig_raw_id.as_deref(), backup_ref.as_deref()) {
            let cur_id = req("GET", &image.inspect_path(), None)
                .ok()
                .filter(|r| r.status == 200)
                .and_then(|r| r.json()["Id"].as_str().map(str::to_owned));
            if let Err(restore_err) = restore_orig_image_backup(
                &image.full,
                &image.from_image,
                &image.tag,
                old_id,
                bref,
                cur_id.as_deref(),
                &mut req,
            ) {
                return Err(io::Error::other(format!("{pull_err}; {restore_err}")));
            }
        }
        return Err(pull_err);
    }
    let resolved = if let Some((ref c_repo, ref c_tag)) = cache {
        tag_into_machine_cache(
            &image.full,
            &image.from_image,
            &image.tag,
            c_repo,
            c_tag,
            arch,
            orig_raw_id.as_deref(),
            backup_ref.as_deref(),
            !had_raw,
            &mut req,
        )?
    } else {
        image.full.clone()
    };
    Ok((resolved, true))
}

fn extra_mount_target(host_dir: &str) -> String {
    let leaf = Path::new(host_dir)
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let clean: String = leaf.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')).collect();
    if clean.is_empty() || clean == "." || clean == ".." {
        "/mnt/extra".to_owned()
    } else {
        format!("/mnt/{clean}")
    }
}

pub(crate) fn create_body_for(name: &str, image: &str, user: &str, uid: u32, gid: u32, opts: &CreateOptions) -> serde_json::Value {
    let target_home = match opts.home {
        HomeMode::Host => home(user),
        HomeMode::Local | HomeMode::Folder(_) => local_home(user),
    };
    let make_local = if matches!(opts.home, HomeMode::Local) { "1" } else { "0" };
    let force_home = if matches!(opts.home, HomeMode::Host) { "0" } else { "1" };
    let want_systemd = if opts.systemd { "1" } else { "0" };
    let want_docker = if opts.docker { "1" } else { "0" };
    let want_ssh_agent = if opts.ssh_agent { "1" } else { "0" };
    let want_host_bridge = if opts.host_bridge { "1" } else { "0" };
    // Dynamic values are passed as positional parameters ($1..$11), never interpolated
    // into shell source. sudo and systemd are installed synchronously before the
    // readiness marker is written so recipes never race the package manager lock.
    let init_head = r#"set -e
u="$1"; uid="$2"; gid="$3"; thome="$4"; homes="$5"; mklocal="$6"; wantsys="$7"; forcehome="$8"; wantdocker="$9"; wantsshagent="${10}"; wanthostbridge="${11}""#;
    let init_mid = r#"
if ! id -u "$u" >/dev/null 2>&1; then
  old=$(getent passwd "$uid" | cut -d: -f1 || true)
  oldhome=$(getent passwd "$uid" | cut -d: -f6 || true)
  case "$oldhome" in /|"$homes"|"$homes"/*) oldhome= ;; esac
  if [ "$forcehome" = "1" ] || [ -z "$old" ] || [ -z "$oldhome" ] || [ ! -d "$oldhome" ]; then
    getent group "$gid" >/dev/null 2>&1 || groupadd -g "$gid" "$u" 2>/dev/null || addgroup -g "$gid" "$u" 2>/dev/null || true
    g=$(getent group "$gid" | cut -d: -f1 || true)
    if [ -n "$old" ]; then
      if command -v usermod >/dev/null 2>&1; then
        usermod -l "$u" -d "$thome" "$old" 2>/dev/null || { [ "$forcehome" = "1" ] && { echo "could not rename user $old to $u" >&2; exit 1; } || true; }
      elif [ -f /etc/passwd ]; then
        tmp=$(mktemp /etc/passwd.kiri.XXXXXX) && chmod 644 "$tmp" && awk -F: -v old="$old" -v u="$u" -v h="$thome" 'BEGIN{OFS=":"} $1==old {$1=u; if (h!="") $6=h} {print}' /etc/passwd > "$tmp" && mv -f "$tmp" /etc/passwd || { rm -f "$tmp"; exit 1; }
        if [ -f /etc/shadow ]; then
          tmps=$(mktemp /etc/shadow.kiri.XXXXXX) && chmod 640 "$tmps" 2>/dev/null && awk -F: -v old="$old" -v u="$u" 'BEGIN{OFS=":"} $1==old {$1=u} {print}' /etc/shadow > "$tmps" && mv -f "$tmps" /etc/shadow || { rm -f "$tmps"; exit 1; }
        fi
      elif [ "$forcehome" = "1" ]; then
        echo "could not rename user $old to $u" >&2; exit 1
      fi
    else
      useradd -M -u "$uid" -g "${g:-$gid}" -d "$thome" -s /bin/sh "$u" 2>/dev/null || adduser -D -H -u "$uid" -G "${g:-$u}" -h "$thome" "$u" 2>/dev/null || {
        [ "$forcehome" = "1" ] && { echo "could not create user $u for forced home" >&2; exit 1; } || true
      }
    fi
  fi
elif [ "$forcehome" = "1" ]; then
  curuid=$(id -u "$u" 2>/dev/null || true)
  curhome=$(getent passwd "$u" | cut -d: -f6 || true)
  if [ "$curuid" != "$uid" ] || { [ -n "$thome" ] && [ "$curhome" != "$thome" ]; }; then
    if [ "$curuid" != "$uid" ]; then
      if [ -f /etc/passwd ]; then
        awk -F: -v u="$u" -v uid="$uid" '$3==uid && $1!=u {exit 1}' /etc/passwd || { echo "uid $uid is already owned" >&2; exit 1; }
      else
        echo "/etc/passwd not found; cannot verify uid $uid ownership" >&2; exit 1
      fi
    fi
    if command -v usermod >/dev/null 2>&1; then
      usermod -u "$uid" -d "$thome" "$u"
    elif [ -f /etc/passwd ]; then
      tmp=$(mktemp /etc/passwd.kiri.XXXXXX) && chmod 644 "$tmp" && awk -F: -v u="$u" -v uid="$uid" -v h="$thome" 'BEGIN{OFS=":"} $1==u {$3=uid; if (h!="") $6=h} {print}' /etc/passwd > "$tmp" && mv -f "$tmp" /etc/passwd || { rm -f "$tmp"; exit 1; }
    else
      echo "could not update user $u home/uid" >&2; exit 1
    fi
  fi
fi
if [ "$forcehome" = "1" ]; then
  curuid=$(id -u "$u" 2>/dev/null || true)
  curhome=$(getent passwd "$u" | cut -d: -f6 || true)
  [ "$curuid" = "$uid" ] && { [ -z "$thome" ] || [ "$curhome" = "$thome" ]; } || { echo "could not configure user $u (uid=$uid home=$thome)" >&2; exit 1; }
fi
if [ "$mklocal" = "1" ]; then
  pdir=$(dirname "$thome")
  if [ -L "$pdir" ] || [ -L "$thome" ]; then
    echo 'refusing symlink local home destination' >&2
    exit 1
  fi
  if [ ! -d "$thome" ]; then
    mkdir -p "$pdir"
    stage=$(mktemp -d "$pdir/.kiri-home.XXXXXX")
    chmod 700 "$stage"
    if [ -d /etc/skel ]; then cp -a /etc/skel/. "$stage"/; fi
    chown -R "$uid:$gid" "$stage"
    mv "$stage" "$thome"
    touch /etc/.kiri-local-home-seeded 2>/dev/null || true
  else
    chown "$uid:$gid" "$thome"
    if [ ! -f /etc/.kiri-local-home-seeded ] && [ -d /etc/skel ]; then
      for sf in /etc/skel/.[!.]* /etc/skel/*; do
        [ -e "$sf" ] || continue
        sb=$(basename "$sf")
        [ -e "$thome/$sb" ] || { cp -a "$sf" "$thome/$sb" && chown -R "$uid:$gid" "$thome/$sb"; } || true
      done
      touch /etc/.kiri-local-home-seeded 2>/dev/null || true
    fi
  fi
fi
final="$u"
id -u "$u" >/dev/null 2>&1 || final=$(getent passwd "$uid" | cut -d: -f1 || true)
final="${final:-$u}"
if [ -f /etc/shadow ] && awk -F: -v u="$final" '$1==u && ($2=="!" || $2=="!!") {found=1} END{exit !found}' /etc/shadow 2>/dev/null; then
  usermod -p '*' "$final" 2>/dev/null || {
    tmp=$(mktemp /etc/shadow.kiri.XXXXXX) && chmod 640 "$tmp" 2>/dev/null && awk -F: -v u="$final" 'BEGIN{OFS=":"} $1==u && ($2=="!" || $2=="!!") {$2="*"} {print}' /etc/shadow > "$tmp" && mv -f "$tmp" /etc/shadow || rm -f "$tmp"
  } 2>/dev/null || true
fi
mkdir -p /etc/sudoers.d && printf '%s ALL=(ALL) NOPASSWD:ALL\n' "$final" > /etc/sudoers.d/kiri && chmod 440 /etc/sudoers.d/kiri
if [ "$wantdocker" = "1" ] && [ -S /var/run/docker.sock ] && [ "$uid" != "0" ]; then
  sock_uid=$(stat -c '%u' /var/run/docker.sock 2>/dev/null || true)
  sock_gid=$(stat -c '%g' /var/run/docker.sock 2>/dev/null || true)
  cur_gid=$(id -g "$final" 2>/dev/null || printf '%s' "$gid")
  if [ -n "$sock_gid" ] && [ "$uid" != "$sock_uid" ] && [ "$cur_gid" != "$sock_gid" ]; then
    dg=$(getent group "$sock_gid" | head -n1 | cut -d: -f1 || true)
    if [ -z "$dg" ]; then
      dg=docker
      groupadd -g "$sock_gid" "$dg" 2>/dev/null || addgroup -g "$sock_gid" "$dg" 2>/dev/null || {
        dg=kiri-docker
        groupadd -g "$sock_gid" "$dg" 2>/dev/null || addgroup -g "$sock_gid" "$dg" 2>/dev/null || dg=
      }
    fi
    if [ -n "$dg" ]; then
      usermod -aG "$dg" "$final" 2>/dev/null || addgroup "$final" "$dg" 2>/dev/null || true
    fi
  fi
fi
if [ "$wantsshagent" = "1" ]; then
  mkdir -p /etc/profile.d
  printf 'if [ -z "${SSH_AUTH_SOCK:-}" ] && [ -S /run/host-services/ssh-auth.sock ]; then export SSH_AUTH_SOCK=/run/host-services/ssh-auth.sock; fi\n' > /etc/profile.d/kiri-ssh-agent.sh
  chmod 644 /etc/profile.d/kiri-ssh-agent.sh
else
  rm -f /etc/profile.d/kiri-ssh-agent.sh
fi
"#;
    let init_tail = r#"
if ! command -v sudo >/dev/null 2>&1; then
  (apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq sudo || apk add -q sudo || dnf -y -q install sudo || pacman -Sy --noconfirm sudo || zypper -n -q in sudo) >/dev/null 2>&1 || true
fi
command -v sudo >/dev/null 2>&1 || echo 'warning: could not install sudo in machine' >&2
if [ "$wantsys" = "1" ]; then
  if [ ! -x /lib/systemd/systemd ] && [ ! -x /usr/lib/systemd/systemd ]; then
    (apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq systemd systemd-sysv dbus || dnf -y -q install systemd || pacman -Sy --noconfirm systemd || zypper -n -q in systemd) >/dev/null 2>&1 || true
  fi
  for i in /lib/systemd/systemd /usr/lib/systemd/systemd; do
    if [ -x "$i" ]; then
      printf '%s\n' "${12:-ready}" > /run/kiri-ready
      exec "$i"
    fi
  done
  echo 'no systemd for this distro' >&2
  exit 1
fi
printf '%s\n' "${12:-ready}" > /run/kiri-ready
trap 'exit 0' TERM INT
while :; do sleep 3600 & wait $!; done"#;
    let init = format!("{init_head}{init_mid}{}{init_tail}", crate::machine_config::HOST_BRIDGE_INIT_SNIPPET);
    // For Host and Local home modes, bind only the current user's host home
    // directory (never all of `/Users` or `/home` for non-root users, so other
    // local users' homes on multi-user hosts are never exposed). In `--home local`,
    // the machine's `$HOME` is `local_home(user)` on Kiri's own disk while the
    // user's host home stays reachable at its path beside it (#976). When run as
    // `root` (uid 0, e.g. Linux host root), bind `HOMES:HOMES`. Custom home
    // folders and extra folders use strict HostConfig.Mounts so missing drives
    // refuse to start.
    let mut binds: Vec<String> = Vec::new();
    let mut mounts: Vec<serde_json::Value> = Vec::new();
    if matches!(opts.home, HomeMode::Host | HomeMode::Local) {
        if user == "root" {
            binds.push(format!("{HOMES}:{HOMES}"));
        } else {
            let host_home = home(user);
            binds.push(format!("{host_home}:{host_home}"));
        }
    }
    if opts.docker {
        let docker_src = docker_sock_source();
        binds.push(format!("{docker_src}:{DOCKER_SOCK}"));
    }
    if opts.ssh_agent {
        binds.push(format!("{SSH_AGENT_SOCK}:{SSH_AGENT_SOCK}"));
    }
    if opts.host_bridge {
        binds.push(format!("{HOST_BRIDGE_SOCK}:{HOST_BRIDGE_SOCK}"));
    }
    if let HomeMode::Folder(ref dir) = opts.home {
        mounts.push(json!({"Type": "bind", "Source": dir, "Target": target_home}));
    }
    if let Some(ref extra) = opts.folder
        && !extra.trim().is_empty()
    {
        mounts.push(json!({"Type": "bind", "Source": extra.trim(), "Target": extra_mount_target(extra.trim())}));
    }
    for m in &opts.mounts {
        if m.read_only {
            mounts.push(json!({"Type": "bind", "Source": m.source, "Target": m.target, "ReadOnly": true}));
        } else {
            mounts.push(json!({"Type": "bind", "Source": m.source, "Target": m.target}));
        }
    }
    let mut labels = serde_json::Map::new();
    labels.insert(LABEL.to_owned(), name.into());
    if let Some(ref d) = opts.distro {
        labels.insert(LABEL_DISTRO.to_owned(), d.as_str().into());
    }
    labels.insert(
        LABEL_HOME.to_owned(),
        match opts.home {
            HomeMode::Host => "host".into(),
            HomeMode::Local => "local".into(),
            HomeMode::Folder(ref dir) => dir.as_str().into(),
        },
    );
    if let Some(ref extra) = opts.folder
        && !extra.trim().is_empty()
    {
        labels.insert(LABEL_FOLDER.to_owned(), extra.trim().into());
    }
    if !opts.mounts.is_empty() {
        let serialized: Vec<serde_json::Value> = opts
            .mounts
            .iter()
            .map(|m| json!({"source": m.source, "target": m.target, "ro": m.read_only}))
            .collect();
        labels.insert(LABEL_MOUNTS.to_owned(), serde_json::Value::String(json!(serialized).to_string()));
    }
    if opts.docker {
        labels.insert(LABEL_DOCKER.to_owned(), "1".into());
    }
    if opts.ssh_agent {
        labels.insert(LABEL_SSH_AGENT.to_owned(), "1".into());
    }
    if opts.host_bridge {
        labels.insert(LABEL_HOST_BRIDGE.to_owned(), "1".into());
    }
    if opts.systemd {
        labels.insert(LABEL_SYSTEMD.to_owned(), "1".into());
    }
    if let Some(ref arch) = opts.arch
        && !arch.trim().is_empty()
    {
        labels.insert(LABEL_ARCH.to_owned(), arch.trim().into());
    }
    labels.insert(LABEL_AUTOPORTS.to_owned(), if opts.autoports_off { "off" } else { "on" }.into());
    if let Some(mb) = opts.storage_mb
        && checked_storage_bytes(mb).is_ok()
    {
        labels.insert(LABEL_STORAGE.to_owned(), mb.to_string().into());
    }

    let restart_name = if opts.auto_start { "unless-stopped" } else { "no" };
    let mut host_config = json!({
        "Binds": binds,
        "RestartPolicy": {"Name": restart_name},
        "CapAdd": ["NET_ADMIN", "SYS_PTRACE"],
    });
    if !mounts.is_empty() {
        host_config["Mounts"] = json!(mounts);
    }
    if let Some(cpus) = opts.cpus
        && let Ok(nano) = checked_nano_cpus(cpus)
    {
        host_config["NanoCpus"] = json!(nano);
    }
    if let Some(mb) = opts.memory_mb
        && let Ok(bytes) = checked_memory_bytes(mb)
    {
        host_config["Memory"] = json!(bytes);
    }
    if let Some(mb) = opts.storage_mb
        && checked_storage_bytes(mb).is_ok()
    {
        host_config["StorageOpt"] = json!({"size": format!("{mb}m")});
    }
    let mut body = json!({
        "Image": image,
        "Entrypoint": [],
        "User": "0:0",
        "Cmd": ["/bin/sh", "-c", init, "--", user, uid.to_string(), gid.to_string(), target_home, HOMES, make_local, want_systemd, force_home, want_docker, want_ssh_agent, want_host_bridge],
        "Hostname": name,
        "Labels": labels,
        "HostConfig": host_config,
    });
    if opts.systemd {
        body["StopSignal"] = "SIGRTMIN+3".into();
        body["Env"] = json!(["container=docker"]);
        body["HostConfig"]["Privileged"] = true.into();
        body["HostConfig"]["Tmpfs"] = json!({"/run": "exec", "/run/lock": "", "/tmp": "exec"});
    }
    body
}

fn docker_sock_source() -> String {
    // On Linux, point explicitly at Kiri's own socket so a co-installed Docker CE
    // daemon at `/var/run/docker.sock` is never accidentally handed to the machine.
    #[cfg(target_os = "linux")]
    {
        if let Ok(p) = client::socket() {
            return p.to_string_lossy().into_owned();
        }
    }
    DOCKER_SOCK.to_owned()
}

pub(crate) fn create_container_path(name: &str, arch: Option<&str>) -> String {
    let mut p = format!("/containers/create?name={}", container(name));
    if let Some(a) = arch.filter(|a| !a.is_empty()) {
        let plat = if a.contains('/') { a.to_owned() } else { format!("linux/{a}") };
        p.push_str(&format!("&platform={}", urlish(&plat)));
    }
    p
}

pub(crate) const WAIT_USER_CMD: &str = "for i in $(seq 1800); do [ -f /run/kiri-ready ] && [ -s /etc/sudoers.d/kiri ] && id -u \"$(cut -d' ' -f1 /etc/sudoers.d/kiri)\" >/dev/null 2>&1 && exit 0; sleep 0.1; done; exit 1";

fn wait_user_cmd(boot_token: Option<&str>) -> String {
    match boot_token {
        Some(tok) if !tok.is_empty() && tok.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) => format!(
            "for i in $(seq 1800); do [ \"$(cat /run/kiri-ready 2>/dev/null)\" = \"{tok}\" ] && [ -s /etc/sudoers.d/kiri ] && id -u \"$(cut -d' ' -f1 /etc/sudoers.d/kiri)\" >/dev/null 2>&1 && exit 0; sleep 0.1; done; exit 1"
        ),
        _ => WAIT_USER_CMD.to_owned(),
    }
}

/// Reconstructs `CreateOptions` from a container inspect JSON payload so
/// `clone` and `snapshot restore` faithfully preserve all machine settings.
pub(crate) fn opts_from_inspect(info: &serde_json::Value) -> CreateOptions {
    let labels = &info["Config"]["Labels"];
    let hc = &info["HostConfig"];
    let distro = labels[LABEL_DISTRO].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    let home = match labels[LABEL_HOME].as_str() {
        Some("local") => HomeMode::Local,
        Some("host") | None => HomeMode::Host,
        Some(dir) if !dir.is_empty() => HomeMode::Folder(dir.to_owned()),
        _ => HomeMode::Host,
    };
    let folder = labels[LABEL_FOLDER].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    let mounts: Vec<ExtraMount> = labels[LABEL_MOUNTS]
        .as_str()
        .and_then(|s| serde_json::from_str::<Vec<serde_json::Value>>(s).ok())
        .map(|arr| {
            arr.into_iter()
                .filter_map(|v| {
                    let source = v["source"].as_str()?.to_owned();
                    let target = v["target"].as_str()?.to_owned();
                    let read_only = v["ro"] == true;
                    Some(ExtraMount { source, target, read_only })
                })
                .collect()
        })
        .unwrap_or_default();
    let cpus = hc["NanoCpus"].as_i64().filter(|&n| n > 0).map(|n| ((n as f64 / 1_000_000_000.0) * 100.0).round() / 100.0);
    let memory_mb = hc["Memory"].as_u64().filter(|&b| b > 0).map(|b| b / (1024 * 1024));
    let storage_mb = labels[LABEL_STORAGE].as_str().and_then(|s| s.parse::<u64>().ok()).filter(|&m| m >= 64);
    let auto_start = hc["RestartPolicy"]["Name"].as_str().is_none_or(|n| n != "no");
    CreateOptions {
        distro,
        systemd: labels[LABEL_SYSTEMD].as_str() == Some("1"),
        docker: labels[LABEL_DOCKER].as_str() == Some("1"),
        ssh_agent: labels[LABEL_SSH_AGENT].as_str() == Some("1"),
        host_bridge: labels[LABEL_HOST_BRIDGE].as_str() == Some("1"),
        home,
        folder,
        mounts,
        cpus,
        memory_mb,
        storage_mb,
        arch: labels[LABEL_ARCH].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
        setup: None,
        auto_start,
        autoports_off: labels[LABEL_AUTOPORTS].as_str() == Some("off"),
        explicit_image: false,
        provision: None,
    }
}

/// Decodes Docker's multiplexed container log frames (or plain text) into a
/// compact tail snippet for diagnostics when machine setup fails.
fn decode_log_tail(raw: &[u8]) -> String {
    let mut text = String::new();
    let mut i = 0;
    let mut framed = false;
    while i + 8 <= raw.len() && matches!(raw[i], 0 | 1 | 2) && raw[i + 1..i + 4] == [0, 0, 0] {
        let n = u32::from_be_bytes([raw[i + 4], raw[i + 5], raw[i + 6], raw[i + 7]]) as usize;
        if i + 8 + n > raw.len() {
            break;
        }
        framed = true;
        text.push_str(&String::from_utf8_lossy(&raw[i + 8..i + 8 + n]));
        i += 8 + n;
    }
    let raw_s = if framed { text } else { String::from_utf8_lossy(raw).into_owned() };
    let lines: Vec<&str> = raw_s.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    let tail_start = lines.len().saturating_sub(5);
    lines[tail_start..].join(" | ")
}

fn create_with<Req, Exec, OnPull>(
    name: &str,
    pick: &str,
    opts: &CreateOptions,
    user_info: (&str, u32, u32),
    req: Req,
    exec: Exec,
    on_pull: OnPull,
) -> io::Result<(String, String)>
where
    Req: FnMut(&str, &str, Option<&serde_json::Value>) -> io::Result<client::Response>,
    Exec: FnMut(&str, &[&str]) -> io::Result<(i64, String)>,
    OnPull: FnMut(&str),
{
    create_with_boot_token(name, pick, opts, user_info, None, req, exec, on_pull)
}

/// Converts a Windows drive path (`C:\Users\ada` or `\\?\C:\Users\ada`) to a
/// WSL `/mnt/<drive>/...` path when running inside WSL so machines created from
/// the Windows desktop UI can be cloned or restored from the Windows CLI.
pub(crate) fn maybe_win_path_to_wsl(raw: &str, wsl: bool) -> String {
    if !wsl {
        return raw.to_owned();
    }
    let body = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    let b = body.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        let drive = (b[0] as char).to_ascii_lowercase();
        let rest = body[2..].replace('\\', "/");
        let rest = rest.trim_start_matches('/');
        if rest.is_empty() {
            return format!("/mnt/{drive}");
        }
        return format!("/mnt/{drive}/{rest}");
    }
    raw.to_owned()
}

fn validate_and_resolve_create_opts(opts: &CreateOptions, user: &str, pick: &str) -> io::Result<CreateOptions> {
    let mut resolved_opts = opts.clone();
    let wsl = is_wsl_env();
    let image = parse_machine_image(pick);
    if resolved_opts.systemd && (resolved_opts.distro.as_deref() == Some("alpine") || image.from_image == "alpine") {
        return Err(io::Error::other("Alpine does not support systemd; create without --systemd or choose another distro"));
    }
    if resolved_opts
        .provision
        .as_ref()
        .is_some_and(|p| !p.ssh_authorized_keys.is_empty())
        && resolved_opts.home != HomeMode::Local
    {
        return Err(io::Error::other(
            "ssh_authorized_keys requires --home local (or home: local in config) so host ~/.ssh/authorized_keys is not modified",
        ));
    }
    if let HomeMode::Folder(ref dir) = opts.home {
        let mapped = maybe_win_path_to_wsl(dir, wsl);
        let p = Path::new(&mapped);
        if !p.is_dir() {
            return Err(io::Error::other(format!("home folder {dir} is not available; connect its drive and try again")));
        }
        if is_fat_fs(p) {
            return Err(io::Error::other(format!("{dir} is on an exFAT or FAT drive, which cannot store Linux permissions or symlinks; use --home local --folder \"{dir}\" instead")));
        }
        if let Ok(abs) = std::fs::canonicalize(p) {
            resolved_opts.home = HomeMode::Folder(abs.to_string_lossy().into_owned());
        } else {
            resolved_opts.home = HomeMode::Folder(mapped);
        }
    }
    if let Some(ref extra) = opts.folder
        && !extra.trim().is_empty()
    {
        let mapped = maybe_win_path_to_wsl(extra.trim(), wsl);
        let p = Path::new(&mapped);
        if !p.is_dir() {
            return Err(io::Error::other(format!("extra folder {} is not available; connect its drive and try again", extra.trim())));
        }
        if let Ok(abs) = std::fs::canonicalize(p) {
            resolved_opts.folder = Some(abs.to_string_lossy().into_owned());
        } else {
            resolved_opts.folder = Some(mapped);
        }
    }
    let target_home = match resolved_opts.home {
        HomeMode::Host => home(user),
        HomeMode::Local | HomeMode::Folder(_) => local_home(user),
    };
    let host_home_bind = if matches!(resolved_opts.home, HomeMode::Host | HomeMode::Local) {
        Some(if user == "root" { HOMES.to_owned() } else { home(user) })
    } else {
        None
    };
    let folder_target = resolved_opts.folder.as_deref().filter(|s| !s.trim().is_empty()).map(extra_mount_target);
    let mut occupied: Vec<&str> = vec![target_home.as_str()];
    if let Some(ref hh) = host_home_bind {
        occupied.push(hh.as_str());
    }
    if let Some(ref ft) = folder_target {
        occupied.push(ft.as_str());
    }
    if !resolved_opts.mounts.is_empty() {
        for m in &mut resolved_opts.mounts {
            m.source = maybe_win_path_to_wsl(&m.source, wsl);
        }
        validate_extra_mounts(&resolved_opts.mounts, &occupied, resolved_opts.systemd)?;
        if resolved_opts
            .provision
            .as_ref()
            .is_some_and(|p| !p.ssh_authorized_keys.is_empty())
        {
            let home_norm = target_home.trim_end_matches('/');
            let ssh_dir = format!("{home_norm}/.ssh");
            let ssh_prefix = format!("{ssh_dir}/");
            for m in &resolved_opts.mounts {
                let norm = normalize_mount_target(&m.target, resolved_opts.systemd)?;
                let ancestor_prefix = format!("{norm}/");
                if norm == ssh_dir
                    || norm.starts_with(&ssh_prefix)
                    || home_norm.starts_with(&ancestor_prefix)
                {
                    return Err(io::Error::other(format!(
                        "cannot mount host path onto {norm:?} while ssh_authorized_keys is configured"
                    )));
                }
            }
        }
        for m in &mut resolved_opts.mounts {
            let p = Path::new(&m.source);
            if !p.exists() {
                return Err(io::Error::other(format!("mount source {} is not available; check the path and try again", m.source)));
            }
            let abs = std::fs::canonicalize(p)
                .map_err(|e| io::Error::other(format!("could not resolve mount source {}: {e}", m.source)))?;
            let abs_str = abs.to_string_lossy().into_owned();
            if is_forbidden_host_source(&abs_str, wsl) {
                return Err(io::Error::other(format!("refusing to mount host root {abs_str:?} into a machine")));
            }
            m.source = abs_str;
        }
    }
    Ok(resolved_opts)
}

#[allow(clippy::too_many_arguments)]
fn create_with_boot_token<Req, Exec, OnPull>(
    name: &str,
    pick: &str,
    opts: &CreateOptions,
    (user, uid, gid): (&str, u32, u32),
    boot_token: Option<&str>,
    mut req: Req,
    mut exec: Exec,
    on_pull: OnPull,
) -> io::Result<(String, String)>
where
    Req: FnMut(&str, &str, Option<&serde_json::Value>) -> io::Result<client::Response>,
    Exec: FnMut(&str, &[&str]) -> io::Result<(i64, String)>,
    OnPull: FnMut(&str),
{
    validate_machine_name(name)?;
    validate_username(user)?;
    let resolved_opts = validate_and_resolve_create_opts(opts, user, pick)?;
    let image = parse_machine_image(pick);
    let (resolved_image, _) = ensure_machine_image_with(&image, resolved_opts.arch.as_deref(), &mut req, on_pull)?;
    let mut body = create_body_for(name, &resolved_image, user, uid, gid, &resolved_opts);
    if let Some(tok) = boot_token
        && let Some(arr) = body["Cmd"].as_array_mut()
    {
        arr.push(serde_json::Value::String(tok.to_owned()));
    }
    let created = ok(req("POST", &create_container_path(name, resolved_opts.arch.as_deref()), Some(&body)))?;
    // Retain the immutable container ID from create so start, exec, log
    // collection, and cleanup on failure never act on a different container.
    let cid = created
        .json()["Id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 64 && !s.contains(['/', '?', '#', '\\', '\r', '\n', '\0']))
        .ok_or_else(|| io::Error::other(format!("daemon returned invalid container ID when creating machine {name}")))?
        .to_owned();
    let cleanup = |req: &mut Req, fetch_logs: bool| -> (String, String) {
        let log_note = if fetch_logs {
            req("GET", &format!("/containers/{}/logs?stdout=1&stderr=1&tail=20", urlish(&cid)), None)
                .ok()
                .filter(|r| r.ok())
                .map(|r| decode_log_tail(&r.body))
                .filter(|s| !s.is_empty())
                .map(|s| format!(" (container log: {s})"))
                .unwrap_or_default()
        } else {
            String::new()
        };
        let cleanup_note = match req("DELETE", &format!("/containers/{}?force=1&v=1", urlish(&cid)), None) {
            Ok(r) if r.ok() || r.status == 404 => " (removed incomplete machine)".to_owned(),
            Ok(r) => format!(" (failed to remove incomplete machine: {})", r.error()),
            Err(e) => format!(" (failed to remove incomplete machine: {e})"),
        };
        (log_note, cleanup_note)
    };
    if let Err(e) = ok(req("POST", &format!("/containers/{}/start", urlish(&cid)), None)) {
        let (_, cleanup_note) = cleanup(&mut req, false);
        return Err(io::Error::new(e.kind(), format!("{e}{cleanup_note}")));
    }
    // The user is made by the machine's own first command: wait for it, or
    // a `machine shell` straight after was "unknown user" (seen on Fedora).
    // Its sudoers line is written once the user is settled, and names it:
    // the host user, or the image's own user with the uid (create_body_for).
    let wait_cmd = wait_user_cmd(boot_token);
    let (code, said) = match exec(&cid, &["sh", "-c", &wait_cmd]) {
        Ok(res) => res,
        Err(e) => {
            let (log_note, cleanup_note) = cleanup(&mut req, true);
            return Err(io::Error::new(e.kind(), format!("machine {name} failed setup: no command could run in it: {e}{log_note}{cleanup_note}")));
        }
    };
    if code != 0 {
        let (log_note, cleanup_note) = cleanup(&mut req, true);
        let why = match said.trim() {
            "" => String::new(),
            s => format!(": {s}"),
        };
        return Err(io::Error::other(format!("machine {name} failed setup: the user {user} could not be added to it{why}{log_note}{cleanup_note}")));
    }
    Ok((image.full, cid))
}

fn create(name: &str, pick: &str, opts: &CreateOptions) -> io::Result<()> {
    let (user, uid, gid) = user();
    let is_file = opts.explicit_image && looks_like_file(pick);
    let effective_pick = if is_file {
        load_image_file(Path::new(pick), name, opts.arch.as_deref())?
    } else {
        pick.to_owned()
    };
    let owns_base = is_file && effective_pick.starts_with(&format!("{}:", base_repo(name)));
    let boot_token = is_file.then(|| format!("kiri-boot-{}", unique_tag_suffix()));
    let (image, cid) = match create_with_boot_token(
        name,
        &effective_pick,
        opts,
        (&user, uid, gid),
        boot_token.as_deref(),
        client::request,
        client::exec,
        |img| println!("pulling {img}…"),
    ) {
        Ok(res) => res,
        Err(e) => {
            if owns_base {
                let _ = client::request("DELETE", &format!("/images/{}?force=1", urlish(&effective_pick)), None);
            }
            return Err(e);
        }
    };
    if let Some(ref prov) = opts.provision
        && !prov.is_empty()
    {
        let allow_ssh_keys = matches!(opts.home, HomeMode::Local);
        crate::machine_config::apply_provision_with(&cid, prov, uid, allow_ssh_keys, client::exec, |step| println!("{step}"))?;
    }
    if let Some(ref setup) = opts.setup
        && !setup.trim().is_empty()
    {
        run_setup(&cid, setup.trim(), &user)?;
    }
    let _ = sync_ssh_config_if_enabled();
    println!("machine {name} ({image}) is running: kiri machine shell {name}");
    Ok(())
}

/// Built-in setup recipe shell commands (`node`, `python`, `rust`).
pub(crate) fn recipe_script(recipe: &str, user: &str) -> Option<(&'static str, String)> {
    let safe_user = if !user.is_empty()
        && !user.starts_with('-')
        && user.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        user
    } else {
        "root"
    };
    match recipe {
        "node" => Some((
            "Installing Node.js…",
            format!(
                "set -e; u=$(cut -d' ' -f1 /etc/sudoers.d/kiri 2>/dev/null || printf '%s' '{safe_user}'); \
                 if command -v apt-get >/dev/null 2>&1; then apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq nodejs npm; \
                 elif command -v apk >/dev/null 2>&1; then apk add -q nodejs npm; \
                 elif command -v dnf >/dev/null 2>&1; then dnf -y -q install nodejs npm; \
                 elif command -v pacman >/dev/null 2>&1; then pacman -Sy --noconfirm nodejs npm; \
                 elif command -v zypper >/dev/null 2>&1; then zypper -n -q in nodejs npm; \
                 else echo 'no supported package manager found' >&2; exit 1; fi; \
                 mkdir -p /opt/kiri-cache/npm && chown -R \"$u\" /opt/kiri-cache/npm; \
                 mkdir -p /etc/profile.d && printf 'export NPM_CONFIG_CACHE=/opt/kiri-cache/npm\\n' > /etc/profile.d/kiri-node.sh"
            ),
        )),
        "python" => Some((
            "Installing Python…",
            format!(
                "set -e; u=$(cut -d' ' -f1 /etc/sudoers.d/kiri 2>/dev/null || printf '%s' '{safe_user}'); \
                 if command -v apt-get >/dev/null 2>&1; then apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq python3 python3-pip python3-venv; \
                 elif command -v apk >/dev/null 2>&1; then apk add -q python3 py3-pip; \
                 elif command -v dnf >/dev/null 2>&1; then dnf -y -q install python3 python3-pip; \
                 elif command -v pacman >/dev/null 2>&1; then pacman -Sy --noconfirm python python-pip; \
                 elif command -v zypper >/dev/null 2>&1; then zypper -n -q in python3 python3-pip; \
                 else echo 'no supported package manager found' >&2; exit 1; fi; \
                 mkdir -p /opt/kiri-cache/pip /opt/kiri-cache/python && chown -R \"$u\" /opt/kiri-cache/pip /opt/kiri-cache/python; \
                 mkdir -p /etc/profile.d && printf 'export PIP_CACHE_DIR=/opt/kiri-cache/pip PYTHONUSERBASE=/opt/kiri-cache/python\\nexport PATH=\"/opt/kiri-cache/python/bin:$PATH\"\\n' > /etc/profile.d/kiri-python.sh"
            ),
        )),
        "rust" => Some((
            "Installing Rust…",
            // Install into machine-local `/opt/kiri-rust` (never host `~/.cargo`),
            // download rustup installer to a checked temp file (never `curl | sh`
            // which masks download errors), verify `cargo --version`, install
            // `/usr/local/bin/{cargo,rustc,rustup}` wrappers so non-login shells
            // find Linux Rust without touching host `~/.cargo`, and append
            // `$HOME/.cargo/bin` last in `/etc/profile.d/kiri-rust.sh`.
            format!(
                "set -e; u=$(cut -d' ' -f1 /etc/sudoers.d/kiri 2>/dev/null || printf '%s' '{safe_user}'); \
                 if command -v apt-get >/dev/null 2>&1; then apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq curl build-essential ca-certificates; \
                 elif command -v apk >/dev/null 2>&1; then apk add -q curl build-base ca-certificates; \
                 elif command -v dnf >/dev/null 2>&1; then pkgs='gcc ca-certificates'; command -v curl >/dev/null 2>&1 || pkgs=\"$pkgs curl\"; dnf -y -q install $pkgs; \
                 elif command -v pacman >/dev/null 2>&1; then pacman -Sy --noconfirm curl base-devel ca-certificates; \
                 elif command -v zypper >/dev/null 2>&1; then zypper -n -q in curl gcc ca-certificates; fi; \
                 mkdir -p /opt/kiri-rust/cargo /opt/kiri-rust/rustup && chown -R \"$u\" /opt/kiri-rust; \
                 sudo -u \"$u\" -H env CARGO_HOME=/opt/kiri-rust/cargo RUSTUP_HOME=/opt/kiri-rust/rustup sh -c 'set -e; inst=$(mktemp /tmp/kiri-rustup.XXXXXX); trap \"rm -f \\\"\\$inst\\\"\" EXIT; chmod 700 \"$inst\"; curl --proto =https --tlsv1.2 -fsSL https://sh.rustup.rs -o \"$inst\"; sh \"$inst\" -y --no-modify-path'; \
                 CARGO_HOME=/opt/kiri-rust/cargo RUSTUP_HOME=/opt/kiri-rust/rustup /opt/kiri-rust/cargo/bin/cargo --version >/dev/null; \
                 mkdir -p /usr/local/bin; \
                 for tool in cargo rustc rustup; do \
                   printf '#!/bin/sh\\nexport CARGO_HOME=/opt/kiri-rust/cargo RUSTUP_HOME=/opt/kiri-rust/rustup\\nexec /opt/kiri-rust/cargo/bin/%s \"$@\"\\n' \"$tool\" > \"/usr/local/bin/$tool\" && chmod 755 \"/usr/local/bin/$tool\"; \
                 done; \
                 mkdir -p /etc/profile.d && printf 'export CARGO_HOME=/opt/kiri-rust/cargo RUSTUP_HOME=/opt/kiri-rust/rustup\\nexport PATH=\"/opt/kiri-rust/cargo/bin:$PATH:$HOME/.cargo/bin\"\\n' > /etc/profile.d/kiri-rust.sh"
            ),
        )),
        _ => None,
    }
}

fn run_setup(cname: &str, setup: &str, user: &str) -> io::Result<()> {
    let (label, script, is_user_script) = if let Some((l, s)) = recipe_script(setup, user) {
        (l.to_owned(), s, false)
    } else {
        let p = Path::new(setup);
        if !p.is_file() {
            return Err(io::Error::other(format!("setup script not found: {setup}")));
        }
        let body = std::fs::read_to_string(p)?.replace("\r\n", "\n").replace('\r', "\n");
        (format!("Running {}…", p.file_name().unwrap_or(p.as_os_str()).to_string_lossy()), body, true)
    };
    println!("{label}");
    let (code, out) = if is_user_script {
        let runner = r#"set -e
f=$(mktemp /tmp/kiri-setup.XXXXXX)
trap 'rm -f "$f"' EXIT
chmod 700 "$f"
printf '%s\n' "$1" > "$f"
if head -n1 "$f" | grep -q '^#!'; then "$f"; else sh "$f"; fi"#;
        client::exec(cname, &["sh", "-c", runner, "--", &script])?
    } else {
        client::exec(cname, &["sh", "-c", &script])?
    };
    if code != 0 {
        return Err(io::Error::other(format!("setup failed (exit {code}): {}", out.trim())));
    }
    Ok(())
}

/// Resolves a machine name to its immutable container ID after validating the
/// name syntax and confirming the container carries `dev.kiri.machine == name`.
#[cfg(test)]
pub(crate) fn resolve_machine_id_with<Req>(name: &str, mut req: Req) -> io::Result<String>
where
    Req: FnMut(&str, &str, Option<&serde_json::Value>) -> io::Result<client::Response>,
{
    if !valid_name(name) {
        return Err(io::Error::other("a machine name is letters, digits and dashes"));
    }
    let inspect = ok(req("GET", &format!("/containers/{}/json", urlish(&container(name))), None))?;
    let v = inspect.json();
    if v["Config"]["Labels"][LABEL].as_str() != Some(name) {
        return Err(io::Error::other(format!("{name} is not a Kiri machine")));
    }
    let id = v["Id"].as_str().unwrap_or_default().trim();
    if id.is_empty() {
        return Err(io::Error::other(format!("could not resolve container ID for machine {name}")));
    }
    Ok(id.to_owned())
}

pub(crate) fn update_body_for(opts: &UpdateOptions) -> serde_json::Value {
    let mut body = serde_json::Map::new();
    if let Some(cpus) = opts.cpus {
        body.insert("cpus".to_owned(), match cpus { Some(n) => json!(n), None => serde_json::Value::Null });
    }
    if let Some(mem) = opts.memory_mb {
        body.insert("memory_mb".to_owned(), match mem { Some(m) => json!(m), None => serde_json::Value::Null });
    }
    if let Some(storage) = opts.storage_mb {
        body.insert("storage_mb".to_owned(), json!(storage));
    }
    if let Some(auto) = opts.auto_start {
        body.insert("auto_start".to_owned(), json!(auto));
    }
    if let Some(autoports) = opts.autoports {
        body.insert("autoports".to_owned(), json!(autoports));
    }
    serde_json::Value::Object(body)
}

fn update(name: &str, opts: &UpdateOptions) -> io::Result<()> {
    let (u, uid, gid) = user();
    let res = update_machine_with(name, opts, (&u, uid, gid), client::request, client::exec);
    let _ = sync_ssh_config_if_enabled();
    let (_cid, recreated) = res?;
    if recreated {
        let final_name = opts.rename.as_deref().unwrap_or(name);
        println!("updated machine {final_name} (recreated in place, keeping root filesystem)");
    }
    Ok(())
}

/// Applies `UpdateOptions` to `name`. Uses the live `/kiri/machines/{id}/settings`
/// fast path when only limits/auto/rename change; commits and swaps in place with
/// verified rollback when mounts or systemd/docker/ssh-agent toggles change.
/// Returns `(container_id, recreated)`.
pub(crate) fn update_machine_with<Req, Exec>(
    name: &str,
    opts: &UpdateOptions,
    (user, uid, gid): (&str, u32, u32),
    mut req: Req,
    exec: Exec,
) -> io::Result<(String, bool)>
where
    Req: FnMut(&str, &str, Option<&serde_json::Value>) -> io::Result<client::Response>,
    Exec: FnMut(&str, &[&str]) -> io::Result<(i64, String)>,
{
    validate_machine_name(name)?;
    if let Some(ref new_name) = opts.rename
        && !valid_name(new_name)
    {
        return Err(io::Error::other("a machine name is letters, digits and dashes"));
    }
    let (old_id, old_info) = inspect_machine_with(name, &mut req)?;

    if opts.has_structural_request() {
        let cur_opts = opts_from_inspect(&old_info);
        let mut next_opts = cur_opts.clone();
        for raw_target in &opts.mounts_remove {
            let norm = normalize_mount_target(raw_target, false)?;
            let before = next_opts.mounts.len();
            next_opts.mounts.retain(|m| normalize_mount_target(&m.target, false).ok().as_deref() != Some(norm.as_str()));
            if next_opts.mounts.len() == before {
                return Err(io::Error::other(format!("mount target {norm:?} is not configured on machine {name}")));
            }
        }
        for add in &opts.mounts_add {
            let norm = normalize_mount_target(&add.target, false)?;
            if let Some(existing) = next_opts
                .mounts
                .iter_mut()
                .find(|m| normalize_mount_target(&m.target, false).ok().as_deref() == Some(norm.as_str()))
            {
                *existing = add.clone();
            } else {
                next_opts.mounts.push(add.clone());
            }
        }
        if let Some(v) = opts.systemd {
            next_opts.systemd = v;
        }
        if let Some(v) = opts.docker {
            next_opts.docker = v;
        }
        if let Some(v) = opts.ssh_agent {
            next_opts.ssh_agent = v;
        }
        if let Some(v) = opts.host_bridge {
            next_opts.host_bridge = v;
        }

        let structural_changed = next_opts.mounts != cur_opts.mounts
            || next_opts.systemd != cur_opts.systemd
            || next_opts.docker != cur_opts.docker
            || next_opts.ssh_agent != cur_opts.ssh_agent
            || next_opts.host_bridge != cur_opts.host_bridge;

        if structural_changed {
            if let Some(c) = opts.cpus {
                next_opts.cpus = c;
            }
            if let Some(m) = opts.memory_mb {
                next_opts.memory_mb = m;
            }
            if let Some(req_mb) = opts.storage_mb {
                match cur_opts.storage_mb {
                    None => {
                        return Err(io::Error::other(
                            "cannot add a storage limit to a shared-disk machine; storage limits are set when the machine is created",
                        ));
                    }
                    Some(cur_mb) if req_mb < cur_mb => {
                        return Err(io::Error::other(format!(
                            "storage limit can only be increased (currently {cur_mb} MiB)"
                        )));
                    }
                    Some(_) => next_opts.storage_mb = Some(req_mb),
                }
            }
            if let Some(a) = opts.auto_start {
                next_opts.auto_start = a;
            }
            if let Some(ap) = opts.autoports {
                next_opts.autoports_off = !ap;
            }
            if let Some(ref new_name) = opts.rename
                && new_name != name
            {
                ensure_machine_not_exists(new_name, &mut req)?;
            }

            let b_repo = base_repo(name);
            let b_tag = format!("update-{}", unique_tag_suffix());
            let new_base_ref = format!("{b_repo}:{b_tag}");
            let _ = validate_and_resolve_create_opts(&next_opts, user, &new_base_ref)?;

            // Stop the running machine BEFORE committing so services flush all
            // in-memory state cleanly to disk and no shutdown writes are lost.
            let was_running = old_info["State"]["Running"].as_bool() == Some(true);
            let restart_old_note = |req: &mut Req| -> String {
                if !was_running {
                    return String::new();
                }
                match req("POST", &format!("/containers/{}/start", urlish(&old_id)), None) {
                    Ok(sr) if sr.ok() || sr.status == 304 => " (previous machine kept running)".to_owned(),
                    Ok(sr) => format!(" (previous machine could not be restarted: {}; run `kiri machine start {name}`)", sr.error()),
                    Err(se) => format!(" (previous machine could not be restarted: {se}; run `kiri machine start {name}`)"),
                }
            };
            if was_running {
                match req("POST", &format!("/containers/{}/stop", urlish(&old_id)), None) {
                    Ok(r) if r.ok() || r.status == 304 => {}
                    Ok(r) => {
                        let note = restart_old_note(&mut req);
                        return Err(io::Error::other(format!("{}{note}", r.error())));
                    }
                    Err(e) => {
                        let note = restart_old_note(&mut req);
                        return Err(io::Error::other(format!("{e}{note}")));
                    }
                }
            }
            let commit_path = format!(
                "/commit?container={}&repo={}&tag={}&pause=0",
                urlish(&old_id),
                urlish(&b_repo),
                urlish(&b_tag),
            );
            if let Err(e) = ok(req("POST", &commit_path, Some(&json!({})))) {
                let note = restart_old_note(&mut req);
                return Err(io::Error::other(format!("{e}{note}")));
            }
            let new_cid = swap_machine_in_place_with(
                name,
                &old_id,
                &old_info,
                &new_base_ref,
                &next_opts,
                (user, uid, gid),
                true,
                &mut req,
                exec,
            )?;
            if let Some(ref new_name) = opts.rename
                && new_name != name
            {
                ok(req("POST", &format!("/containers/{}/rename?name={}", urlish(&new_cid), urlish(&container(new_name))), None))?;
                let _ = transfer_machine_images_with(name, new_name, &mut req);
            }
            return Ok((new_cid, true));
        }
    }

    let body = update_body_for(opts);
    if !body.as_object().is_none_or(|m| m.is_empty()) {
        ok(req("POST", &format!("/kiri/machines/{}/settings", urlish(&old_id)), Some(&body)))?;
    }
    if let Some(ref new_name) = opts.rename
        && new_name != name
    {
        ok(req("POST", &format!("/containers/{}/rename?name={}", urlish(&old_id), urlish(&container(new_name))), None))?;
        let _ = transfer_machine_images_with(name, new_name, &mut req);
    }
    Ok((old_id, false))
}

/// Transfers snapshot and managed base image tags when a machine is renamed
/// so existing snapshots remain attached to the renamed machine.
pub(crate) fn transfer_machine_images_with<Req>(old_name: &str, new_name: &str, mut req: Req) -> io::Result<()>
where
    Req: FnMut(&str, &str, Option<&serde_json::Value>) -> io::Result<client::Response>,
{
    let old_snap_prefix = format!("{}:", snapshot_repo(old_name));
    let new_snap_repo = snapshot_repo(new_name);
    let old_base_prefix = format!("{}:", base_repo(old_name));
    let new_base_repo = base_repo(new_name);
    let imgs = ok(req("GET", "/images/json", None))?.json();
    for img in imgs.as_array().into_iter().flatten() {
        for rtag in img["RepoTags"].as_array().into_iter().flatten().filter_map(|v| v.as_str()) {
            let (new_repo, tag) = if let Some(t) = rtag.strip_prefix(&old_snap_prefix) {
                (new_snap_repo.as_str(), t)
            } else if let Some(t) = rtag.strip_prefix(&old_base_prefix) {
                (new_base_repo.as_str(), t)
            } else {
                continue;
            };
            if tag.is_empty() {
                continue;
            }
            if req("POST", &format!("/images/{}/tag?repo={}&tag={}", urlish(rtag), urlish(new_repo), urlish(tag)), None)
                .is_ok_and(|r| r.ok())
            {
                let _ = req("DELETE", &format!("/images/{}", urlish(rtag)), None);
            }
        }
    }
    Ok(())
}

/// Best-effort removes a deleted machine's managed base images and snapshots
/// (ignoring 404/409 so shared tags used by another container stay safe).
pub(crate) fn cleanup_machine_images_with<Req>(name: &str, mut req: Req) -> io::Result<()>
where
    Req: FnMut(&str, &str, Option<&serde_json::Value>) -> io::Result<client::Response>,
{
    let snap_prefix = format!("{}:", snapshot_repo(name));
    let base_prefix = format!("{}:", base_repo(name));
    let imgs = ok(req("GET", "/images/json", None))?.json();
    for img in imgs.as_array().into_iter().flatten() {
        let has_snap_label = img["Labels"][LABEL_SNAP].as_str().is_some_and(valid_snapshot_name);
        let has_machine_label = img["Labels"][LABEL].as_str().is_some_and(valid_name);
        for rtag in img["RepoTags"].as_array().into_iter().flatten().filter_map(|v| v.as_str()) {
            let force = if let Some(snap) = rtag.strip_prefix(&snap_prefix) {
                valid_snapshot_name(snap) && has_snap_label
            } else if let Some(tag) = rtag.strip_prefix(&base_prefix) {
                has_machine_label || tag.starts_with("imported-")
            } else {
                continue;
            };
            // Explicit machine delete: force only on Kiri-owned snapshots and
            // bases so unrelated user tags under the prefix stay protected by
            // the damaged-container-list check, while image_remove always
            // enforces active in-use container checks.
            let path = if force {
                format!("/images/{}?force=1", urlish(rtag))
            } else {
                format!("/images/{}", urlish(rtag))
            };
            let _ = req("DELETE", &path, None);
        }
    }
    Ok(())
}

fn ensure_machine_not_exists<Req>(name: &str, mut req: Req) -> io::Result<()>
where
    Req: FnMut(&str, &str, Option<&serde_json::Value>) -> io::Result<client::Response>,
{
    let probe = req("GET", &format!("/containers/{}/json", urlish(&container(name))), None)?;
    if probe.status == 200 {
        return Err(io::Error::other(format!("machine {name} already exists")));
    }
    if probe.status != 404 {
        return Err(io::Error::other(probe.error()));
    }
    Ok(())
}

fn clone_with<Req, Exec>(
    src: &str,
    dst: &str,
    ov: &CloneOverrides,
    (user, uid, gid): (&str, u32, u32),
    mut req: Req,
    exec: Exec,
) -> io::Result<String>
where
    Req: FnMut(&str, &str, Option<&serde_json::Value>) -> io::Result<client::Response>,
    Exec: FnMut(&str, &[&str]) -> io::Result<(i64, String)>,
{
    validate_machine_name(src)?;
    validate_machine_name(dst)?;
    if src == dst {
        return Err(io::Error::other("source and destination machine names must be different"));
    }
    ensure_machine_not_exists(dst, &mut req)?;
    let (src_id, src_info) = inspect_machine_with(src, &mut req)?;
    let mut opts = opts_from_inspect(&src_info);
    if let Some(ref h) = ov.home {
        opts.home = h.clone();
    }
    if let Some(c) = ov.cpus {
        opts.cpus = Some(c);
    }
    if let Some(m) = ov.memory_mb {
        opts.memory_mb = Some(m);
    }
    if let Some(s) = ov.storage_mb {
        opts.storage_mb = Some(s);
    }
    // Validate mounts and home mode before spending time committing the rootfs.
    let base_repo_name = base_repo(dst);
    let base_tag = format!("clone-{}", unique_tag_suffix());
    let base_ref = format!("{base_repo_name}:{base_tag}");
    let _ = validate_and_resolve_create_opts(&opts, user, &base_ref)?;
    let commit_path = format!(
        "/commit?container={}&repo={}&tag={}&pause=1",
        urlish(&src_id),
        urlish(&base_repo_name),
        urlish(&base_tag),
    );
    ok(req("POST", &commit_path, Some(&json!({}))))?;
    let boot_token = format!("kiri-boot-{}", unique_tag_suffix());
    match create_with_boot_token(dst, &base_ref, &opts, (user, uid, gid), Some(&boot_token), &mut req, exec, |_| {}) {
        Ok((_, cid)) => Ok(cid),
        Err(e) => {
            let _ = req("DELETE", &format!("/images/{}?force=1", urlish(&base_ref)), None);
            Err(e)
        }
    }
}

fn clone_cli(src: &str, dst: &str, ov: &CloneOverrides) -> io::Result<()> {
    let (u, uid, gid) = user();
    println!("cloning machine {src} to {dst}…");
    clone_with(src, dst, ov, (&u, uid, gid), client::request, client::exec)?;
    let _ = sync_ssh_config_if_enabled();
    println!("cloned machine {src} to {dst}: kiri machine shell {dst}");
    Ok(())
}

pub(crate) fn snapshot_create_with<Req>(name: &str, snap: &str, force: bool, mut req: Req) -> io::Result<bool>
where
    Req: FnMut(&str, &str, Option<&serde_json::Value>) -> io::Result<client::Response>,
{
    validate_machine_name(name)?;
    validate_snapshot_name(snap)?;
    let (cid, info) = inspect_machine_with(name, &mut req)?;
    let repo = snapshot_repo(name);
    let reference = format!("{repo}:{snap}");
    if !force {
        let probe = req("GET", &format!("/images/{}/json", urlish(&reference)), None)?;
        if probe.status == 200 {
            return Err(io::Error::other(format!(
                "snapshot {snap:?} already exists for machine {name} (use --force to overwrite)"
            )));
        }
        if probe.status != 404 {
            return Err(io::Error::other(probe.error()));
        }
    }
    let ch1 = format!("LABEL {LABEL_SNAP}={snap}");
    let ch2 = format!("LABEL {LABEL_SNAP_MACHINE}={name}");
    let commit_path = format!(
        "/commit?container={}&repo={}&tag={}&pause=1&changes={}&changes={}",
        urlish(&cid),
        urlish(&repo),
        urlish(snap),
        urlish(&ch1),
        urlish(&ch2),
    );
    ok(req("POST", &commit_path, Some(&json!({}))))?;
    let external_home = info["Config"]["Labels"][LABEL_HOME].as_str().is_none_or(|h| h != "local");
    Ok(external_home)
}

pub(crate) fn snapshot_list_with<Req>(name: &str, mut req: Req) -> io::Result<Vec<SnapshotInfo>>
where
    Req: FnMut(&str, &str, Option<&serde_json::Value>) -> io::Result<client::Response>,
{
    let _ = inspect_machine_with(name, &mut req)?;
    let prefix = format!("{}:", snapshot_repo(name));
    let imgs = ok(req("GET", "/images/json", None))?.json();
    let mut out = Vec::new();
    for img in imgs.as_array().into_iter().flatten() {
        let Some(tags) = img["RepoTags"].as_array() else { continue };
        let created = img["Created"].as_i64().unwrap_or(0);
        let size = img["Size"].as_u64().unwrap_or(0);
        let id = img["Id"].as_str().unwrap_or_default().to_owned();
        let has_snap_label = img["Labels"][LABEL_SNAP].as_str().is_some_and(valid_snapshot_name);
        for t in tags.iter().filter_map(|v| v.as_str()) {
            let Some(snap) = t.strip_prefix(&prefix) else { continue };
            if !valid_snapshot_name(snap) || !has_snap_label {
                continue;
            }
            out.push(SnapshotInfo {
                name: snap.to_owned(),
                created,
                size,
                id: id.clone(),
                reference: t.to_owned(),
            });
        }
    }
    out.sort_by(|a, b| b.created.cmp(&a.created).then_with(|| a.name.cmp(&b.name)));
    Ok(out)
}

pub(crate) fn snapshot_rm_with<Req>(name: &str, snap: &str, mut req: Req) -> io::Result<()>
where
    Req: FnMut(&str, &str, Option<&serde_json::Value>) -> io::Result<client::Response>,
{
    validate_machine_name(name)?;
    validate_snapshot_name(snap)?;
    let _ = inspect_machine_with(name, &mut req)?;
    let reference = snapshot_ref(name, snap);
    let probe = req("GET", &format!("/images/{}/json", urlish(&reference)), None)?;
    if probe.status == 404 {
        return Err(io::Error::other(format!("no such snapshot {snap:?} for machine {name}")));
    }
    if !probe.ok() {
        return Err(io::Error::other(probe.error()));
    }
    if probe.json()["Config"]["Labels"][LABEL_SNAP].as_str() != Some(snap) {
        return Err(io::Error::other(format!("no such snapshot {snap:?} for machine {name}")));
    }
    // Explicit snapshot delete: force bypasses any stale damaged-container-list
    // refusal while image_remove still enforces the in-use container check.
    ok(req("DELETE", &format!("/images/{}?force=1", urlish(&reference)), None))?;
    Ok(())
}

fn user_networks_from_inspect(info: &serde_json::Value, old_id: &str) -> Vec<(String, Vec<String>)> {
    let short_id = &old_id[..old_id.len().min(12)];
    let mut out = Vec::new();
    if let Some(nets) = info["NetworkSettings"]["Networks"].as_object() {
        for (net_name, cfg) in nets {
            if matches!(net_name.as_str(), "bridge" | "host" | "none") || net_name.is_empty() {
                continue;
            }
            let aliases: Vec<String> = cfg["Aliases"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str())
                .filter(|a| !a.is_empty() && *a != old_id && *a != short_id)
                .map(str::to_owned)
                .collect();
            out.push((net_name.clone(), aliases));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

fn rollback_restore_note<Req>(
    old_id: &str,
    name: &str,
    rb_name: &str,
    was_running: bool,
    new_base_ref: &str,
    req: &mut Req,
) -> String
where
    Req: FnMut(&str, &str, Option<&serde_json::Value>) -> io::Result<client::Response>,
{
    let rename_res = req("POST", &format!("/containers/{}/rename?name={}", urlish(old_id), urlish(&container(name))), None);
    let _ = req("DELETE", &format!("/images/{}?force=1", urlish(new_base_ref)), None);
    match rename_res {
        Ok(r) if r.ok() => {
            if !was_running {
                return " (restored previous machine state)".to_owned();
            }
            match req("POST", &format!("/containers/{}/start", urlish(old_id)), None) {
                Ok(sr) if sr.ok() || sr.status == 304 => " (restored previous machine state)".to_owned(),
                Ok(sr) => format!(" (restored previous machine name, but restart failed: {}; run `kiri machine start {name}`)", sr.error()),
                Err(se) => format!(" (restored previous machine name, but restart failed: {se}; run `kiri machine start {name}`)"),
            }
        }
        Ok(r) => format!(
            " (rollback rename failed: {}; previous machine is still preserved as container {})",
            r.error(),
            container(rb_name)
        ),
        Err(e) => format!(
            " (rollback rename failed: {e}; previous machine is still preserved as container {})",
            container(rb_name)
        ),
    }
}

/// Safely swaps an existing machine container for a newly created replacement
/// backed by `new_base_ref`, preserving user-defined networks and running/stopped
/// state, and attempting verified rollback on any failure.
#[allow(clippy::too_many_arguments)]
pub(crate) fn swap_machine_in_place_with<Req, Exec>(
    name: &str,
    old_id: &str,
    old_info: &serde_json::Value,
    new_base_ref: &str,
    next_opts: &CreateOptions,
    (user, uid, gid): (&str, u32, u32),
    already_stopped: bool,
    req: &mut Req,
    exec: Exec,
) -> io::Result<String>
where
    Req: FnMut(&str, &str, Option<&serde_json::Value>) -> io::Result<client::Response>,
    Exec: FnMut(&str, &[&str]) -> io::Result<(i64, String)>,
{
    let was_running = old_info["State"]["Running"].as_bool() == Some(true);
    let old_image = old_info["Config"]["Image"].as_str().unwrap_or_default().to_owned();
    let user_nets = user_networks_from_inspect(old_info, old_id);
    let b_repo = base_repo(name);

    // Stop the existing machine cleanly before swapping it out (if not already stopped).
    let restart_note = |old_id: &str, name: &str, req: &mut Req| -> String {
        if !was_running {
            return String::new();
        }
        match req("POST", &format!("/containers/{}/start", urlish(old_id)), None) {
            Ok(sr) if sr.ok() || sr.status == 304 => " (previous machine kept running)".to_owned(),
            Ok(sr) => format!(" (previous machine could not be restarted: {}; run `kiri machine start {name}`)", sr.error()),
            Err(se) => format!(" (previous machine could not be restarted: {se}; run `kiri machine start {name}`)"),
        }
    };
    if !already_stopped {
        let stop = req("POST", &format!("/containers/{}/stop", urlish(old_id)), None);
        match stop {
            Ok(r) if r.ok() || r.status == 304 => {}
            Ok(r) => {
                let note = restart_note(old_id, name, req);
                let _ = req("DELETE", &format!("/images/{}?force=1", urlish(new_base_ref)), None);
                return Err(io::Error::other(format!("{}{note}", r.error())));
            }
            Err(e) => {
                let note = restart_note(old_id, name, req);
                let _ = req("DELETE", &format!("/images/{}?force=1", urlish(new_base_ref)), None);
                return Err(io::Error::other(format!("{e}{note}")));
            }
        }
    }

    // Rename old container into a temporary valid machine-* name so `dev.kiri.machine`
    // stays intact if we need to roll back.
    let rb_name = format!("rb-{}", unique_tag_suffix());
    if let Err(e) = ok(req("POST", &format!("/containers/{}/rename?name={}", urlish(old_id), urlish(&container(&rb_name))), None)) {
        let note = restart_note(old_id, name, req);
        let _ = req("DELETE", &format!("/images/{}?force=1", urlish(new_base_ref)), None);
        return Err(io::Error::other(format!("{e}{note}")));
    }

    let boot_token = format!("kiri-boot-{}", unique_tag_suffix());
    let new_cid = match create_with_boot_token(name, new_base_ref, next_opts, (user, uid, gid), Some(&boot_token), &mut *req, exec, |_| {}) {
        Ok((_, cid)) => cid,
        Err(e) => {
            let note = rollback_restore_note(old_id, name, &rb_name, was_running, new_base_ref, req);
            return Err(io::Error::other(format!("{e}{note}")));
        }
    };

    // Reattach any user-defined networks the machine belonged to before swap;
    // fail and roll back rather than silently dropping network connectivity.
    for (net_name, aliases) in &user_nets {
        let mut payload = json!({"Container": new_cid});
        if !aliases.is_empty() {
            payload["EndpointConfig"] = json!({"Aliases": aliases});
        }
        let conn = req("POST", &format!("/networks/{}/connect", urlish(net_name)), Some(&payload));
        let conn_err = match conn {
            Ok(r) if r.ok() => None,
            Ok(r) => Some(r.error()),
            Err(e) => Some(e.to_string()),
        };
        if let Some(err_msg) = conn_err {
            let _ = req("DELETE", &format!("/containers/{}?force=1", urlish(&new_cid)), None);
            let note = rollback_restore_note(old_id, name, &rb_name, was_running, new_base_ref, req);
            return Err(io::Error::other(format!("could not reconnect network {net_name}: {err_msg}{note}")));
        }
    }

    // Preserve previous stopped state once init/readiness succeeded; fail and
    // roll back if the replacement cannot be stopped cleanly.
    if !was_running {
        match req("POST", &format!("/containers/{}/stop", urlish(&new_cid)), None) {
            Ok(r) if r.ok() || r.status == 304 => {}
            Ok(r) => {
                let _ = req("DELETE", &format!("/containers/{}?force=1", urlish(&new_cid)), None);
                let note = rollback_restore_note(old_id, name, &rb_name, was_running, new_base_ref, req);
                return Err(io::Error::other(format!("could not stop replaced machine: {}{note}", r.error())));
            }
            Err(e) => {
                let _ = req("DELETE", &format!("/containers/{}?force=1", urlish(&new_cid)), None);
                let note = rollback_restore_note(old_id, name, &rb_name, was_running, new_base_ref, req);
                return Err(io::Error::other(format!("could not stop replaced machine: {e}{note}")));
            }
        }
    }

    // Delete the replaced container without `?v=1` so anonymous volumes stay intact,
    // then clean up old managed base tags (unforced so a damaged container list
    // still protects any unlisted container's base image).
    let _ = req("DELETE", &format!("/containers/{}", urlish(old_id)), None);
    if old_image.starts_with(BASE_REPO_PREFIX) && old_image != new_base_ref {
        let _ = req("DELETE", &format!("/images/{}", urlish(&old_image)), None);
    }
    let cur_base_prefix = format!("{b_repo}:");
    if let Ok(r) = req("GET", "/images/json", None)
        && r.ok()
    {
        for img in r.json().as_array().into_iter().flatten() {
            for rtag in img["RepoTags"].as_array().into_iter().flatten().filter_map(|v| v.as_str()) {
                if rtag.starts_with(&cur_base_prefix) && rtag != new_base_ref {
                    let _ = req("DELETE", &format!("/images/{}", urlish(rtag)), None);
                }
            }
        }
    }
    Ok(new_cid)
}

pub(crate) fn snapshot_restore_with<Req, Exec>(
    name: &str,
    snap: &str,
    (user, uid, gid): (&str, u32, u32),
    mut req: Req,
    exec: Exec,
) -> io::Result<String>
where
    Req: FnMut(&str, &str, Option<&serde_json::Value>) -> io::Result<client::Response>,
    Exec: FnMut(&str, &[&str]) -> io::Result<(i64, String)>,
{
    validate_machine_name(name)?;
    validate_snapshot_name(snap)?;
    let (old_id, old_info) = inspect_machine_with(name, &mut req)?;
    let opts = opts_from_inspect(&old_info);

    // Verify snapshot exists and belongs to this machine before touching the container.
    let snap_ref = snapshot_ref(name, snap);
    let probe = req("GET", &format!("/images/{}/json", urlish(&snap_ref)), None)?;
    if probe.status == 404 {
        return Err(io::Error::other(format!("no such snapshot {snap:?} for machine {name}")));
    }
    if !probe.ok() {
        return Err(io::Error::other(probe.error()));
    }
    if probe.json()["Config"]["Labels"][LABEL_SNAP].as_str() != Some(snap) {
        return Err(io::Error::other(format!("no such snapshot {snap:?} for machine {name}")));
    }

    // Tag snapshot under a dedicated per-machine base tag so the user can still
    // delete or overwrite the snapshot later without breaking future commits.
    let b_repo = base_repo(name);
    let b_tag = format!("restore-{}", unique_tag_suffix());
    let new_base_ref = format!("{b_repo}:{b_tag}");
    let _ = validate_and_resolve_create_opts(&opts, user, &new_base_ref)?;
    ok(req("POST", &format!("/images/{}/tag?repo={}&tag={}", urlish(&snap_ref), urlish(&b_repo), urlish(&b_tag)), None))?;

    swap_machine_in_place_with(name, &old_id, &old_info, &new_base_ref, &opts, (user, uid, gid), false, &mut req, exec)
}

fn format_human_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn format_unix_age(created: i64) -> String {
    if created <= 0 {
        return "-".to_owned();
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let diff = now.saturating_sub(created);
    if diff < 60 {
        "just now".to_owned()
    } else if diff < 3600 {
        format!("{}m ago", diff / 60)
    } else if diff < 86400 {
        format!("{}h ago", diff / 3600)
    } else {
        format!("{}d ago", diff / 86400)
    }
}

fn snapshot_cli(cmd: SnapshotCmd) -> io::Result<()> {
    match cmd {
        SnapshotCmd::Create { name, snap, force } => {
            println!("creating snapshot {snap} for machine {name}…");
            let external_home = snapshot_create_with(&name, &snap, force, client::request)?;
            if external_home {
                println!("created snapshot {snap} for machine {name} (host-shared or custom bind-mounted home folders are not included in snapshots)");
            } else {
                println!("created snapshot {snap} for machine {name}");
            }
            Ok(())
        }
        SnapshotCmd::List { name, json: as_json } => {
            let list = snapshot_list_with(&name, client::request)?;
            if as_json {
                let rows: Vec<serde_json::Value> = list
                    .iter()
                    .map(|s| json!({"name": s.name, "created": s.created, "size": s.size, "id": s.id}))
                    .collect();
                println!("{}", serde_json::to_string_pretty(&rows).unwrap_or_else(|_| "[]".into()));
                return Ok(());
            }
            if list.is_empty() {
                println!("no snapshots for machine {name}");
                return Ok(());
            }
            println!("{:<24} {:<16} {}", "SNAPSHOT", "CREATED", "SIZE");
            for s in list {
                println!("{:<24} {:<16} {}", s.name, format_unix_age(s.created), format_human_size(s.size));
            }
            Ok(())
        }
        SnapshotCmd::Restore { name, snap } => {
            let (u, uid, gid) = user();
            println!("restoring machine {name} to snapshot {snap}…");
            snapshot_restore_with(&name, &snap, (&u, uid, gid), client::request, client::exec)?;
            let _ = sync_ssh_config_if_enabled();
            println!("restored machine {name} to snapshot {snap}");
            Ok(())
        }
        SnapshotCmd::Remove { name, snap } => {
            snapshot_rm_with(&name, &snap, client::request)?;
            println!("removed snapshot {snap} from machine {name}");
            Ok(())
        }
    }
}

pub(crate) fn export_stream_to_path(
    out: &Path,
    fmt: ExportFormat,
    stream: impl FnOnce(&mut dyn FnMut(&mut dyn io::Read) -> io::Result<()>) -> io::Result<()>,
) -> io::Result<u64> {
    if out.is_dir() {
        return Err(io::Error::other(format!("{} is a directory", out.display())));
    }
    let parent = match out.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    if !parent.is_dir() {
        return Err(io::Error::other(format!("output directory does not exist: {}", parent.display())));
    }
    let tmp = parent.join(format!(".kiri-export-{}.tmp", unique_tag_suffix()));
    let write_res: io::Result<u64> = (|| {
        let mut oo = std::fs::OpenOptions::new();
        oo.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            oo.mode(0o600);
        }
        let mut f = oo.open(&tmp)?;
        let mut inner_err: Option<io::Error> = None;
        let mut cb = |r: &mut dyn io::Read| -> io::Result<()> {
            match fmt {
                ExportFormat::Tar => {
                    io::copy(r, &mut f)?;
                    f.sync_all()?;
                }
                ExportFormat::TarGz => {
                    let mut gz = flate2::write::GzEncoder::new(&mut f, flate2::Compression::default());
                    io::copy(r, &mut gz)?;
                    gz.finish()?;
                    f.sync_all()?;
                }
            }
            Ok(())
        };
        if let Err(e) = stream(&mut |r| {
            let res = cb(r);
            if let Err(ref err) = res {
                inner_err = Some(io::Error::new(err.kind(), err.to_string()));
            }
            res
        }) {
            return Err(inner_err.unwrap_or(e));
        }
        let len = f.metadata()?.len();
        drop(f);
        if let Err(e) = std::fs::rename(&tmp, out) {
            return Err(e);
        }
        Ok(len)
    })();
    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    write_res
}

fn export_cli(name: &str, out: &Path, fmt: ExportFormat) -> io::Result<()> {
    let (cid, info) = inspect_machine_with(name, client::request)?;
    println!("exporting machine {name} to {}…", out.display());
    let export_path = format!("/containers/{}/export", urlish(&cid));
    let bytes = export_stream_to_path(out, fmt, |on_body| client::get_stream(&export_path, |r| on_body(r)))?;
    let external_home = info["Config"]["Labels"][LABEL_HOME].as_str().is_none_or(|h| h != "local");
    if external_home {
        println!(
            "exported machine {name} to {} ({}; host-shared or custom bind-mounted home folders are not included)",
            out.display(),
            format_human_size(bytes)
        );
    } else {
        println!("exported machine {name} to {} ({})", out.display(), format_human_size(bytes));
    }
    Ok(())
}

fn import_cli(name: &str, file: &Path, opts: &CreateOptions) -> io::Result<()> {
    validate_machine_name(name)?;
    if !file.is_file() {
        return Err(io::Error::other(format!("file not found: {}", file.display())));
    }
    ensure_machine_not_exists(name, client::request)?;
    let (u, uid, gid) = user();
    let _ = validate_and_resolve_create_opts(opts, &u, "custom:latest")?;
    println!("importing {} into machine {name}…", file.display());
    let loaded = load_image_file(file, name, opts.arch.as_deref())?;
    let owns_base = loaded.starts_with(&format!("{}:", base_repo(name)));
    let boot_token = format!("kiri-boot-{}", unique_tag_suffix());
    let (image, cid) = match create_with_boot_token(name, &loaded, opts, (&u, uid, gid), Some(&boot_token), client::request, client::exec, |_| {}) {
        Ok(res) => res,
        Err(e) => {
            if owns_base {
                let _ = client::request("DELETE", &format!("/images/{}?force=1", urlish(&loaded)), None);
            }
            return Err(e);
        }
    };
    if let Some(ref setup) = opts.setup
        && !setup.trim().is_empty()
    {
        run_setup(&cid, setup.trim(), &u)?;
    }
    let _ = sync_ssh_config_if_enabled();
    println!("imported machine {name} ({image}) from {}: kiri machine shell {name}", file.display());
    Ok(())
}

const SSH_MARKER: &str = "# Added by Kiri";
static SSH_CONFIG_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static SSH_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn home_dir() -> io::Result<std::path::PathBuf> {
    std::env::var_os("HOME").map(std::path::PathBuf::from).ok_or_else(|| io::Error::other("HOME is not set"))
}

fn kiri_ssh_dir() -> io::Result<std::path::PathBuf> {
    Ok(home_dir()?.join(crate::flavor::STATE.get()).join("ssh"))
}

fn user_ssh_config() -> io::Result<std::path::PathBuf> {
    Ok(home_dir()?.join(".ssh").join("config"))
}

fn ssh_include_line(cfg: &Path) -> String {
    format!("Include \"{}\" {SSH_MARKER}", cfg.display())
}

pub(crate) fn is_ssh_enabled_in(content: &str, cfg: &Path) -> bool {
    let exact = ssh_include_line(cfg);
    content.lines().any(|l| l.trim() == exact)
}

pub(crate) fn enable_ssh_in(content: &str, cfg: &Path) -> String {
    if is_ssh_enabled_in(content, cfg) {
        return content.to_owned();
    }
    let line = ssh_include_line(cfg);
    if content.is_empty() {
        format!("{line}\n")
    } else {
        format!("{line}\n{content}")
    }
}

pub(crate) fn disable_ssh_in(content: &str, cfg: &Path) -> String {
    let exact = ssh_include_line(cfg);
    let mut out = String::with_capacity(content.len());
    for line in content.split_inclusive('\n') {
        if line.trim_end_matches(&['\r', '\n'][..]).trim() == exact {
            continue;
        }
        out.push_str(line);
    }
    out
}

fn read_ssh_config_strict(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

struct SshConfigFileLock {
    _file: std::fs::File,
}

#[cfg(unix)]
impl Drop for SshConfigFileLock {
    fn drop(&mut self) {
        use std::os::unix::io::AsRawFd;
        unsafe { libc::flock(self._file.as_raw_fd(), libc::LOCK_UN) };
    }
}

fn lock_ssh_config_file() -> io::Result<SshConfigFileLock> {
    let dir = kiri_ssh_dir()?;
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        use std::os::unix::io::AsRawFd;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        let f = std::fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(dir.join(".config.lock"))?;
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(SshConfigFileLock { _file: f })
    }
    #[cfg(not(unix))]
    {
        let f = std::fs::OpenOptions::new().create(true).write(true).open(dir.join(".config.lock"))?;
        Ok(SshConfigFileLock { _file: f })
    }
}

fn write_atomic_0600(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    // Preserve symlink-managed ~/.ssh/config dotfiles (including dangling symlinks)
    // by writing atomically to the symlink's target path.
    let target = match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => std::fs::canonicalize(path).unwrap_or_else(|_| {
            std::fs::read_link(path).map_or_else(
                |_| path.to_path_buf(),
                |rel| if rel.is_absolute() { rel } else { path.parent().map_or(rel.clone(), |p| p.join(rel)) },
            )
        }),
        Ok(_) => std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf()),
        Err(_) => path.to_path_buf(),
    };
    let parent = target.parent().ok_or_else(|| io::Error::other("invalid ssh config path"))?;
    std::fs::create_dir_all(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        if path == target {
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
        let seq = SSH_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = parent.join(format!(".kiri-ssh-config-{}-{seq}.tmp", std::process::id()));
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
        if let Err(e) = f.write_all(bytes).and_then(|()| f.sync_all()) {
            drop(f);
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        drop(f);
        if let Err(e) = std::fs::rename(&tmp, &target) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let seq = SSH_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = parent.join(format!(".kiri-ssh-config-{}-{seq}.tmp", std::process::id()));
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?;
        if let Err(e) = f.write_all(bytes).and_then(|()| f.sync_all()) {
            drop(f);
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        drop(f);
        if let Err(e) = std::fs::rename(&tmp, &target) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(())
    }
}

/// Formats a per-machine OpenSSH config with literal `Host <name>.kiri-machine`
/// blocks (never `Host *.kiri-machine` with `%n`, closing CVE-2023-51385 on
/// older OpenSSH clients), shell-safe `ProxyCommand` quoting, opt-in per-machine
/// `ForwardAgent`, `ForwardX11 no`, and each machine's effective guest user.
pub(crate) fn render_ssh_config_for(
    entries: &[SshMachineEntry],
    exe: &Path,
    key: &Path,
    is_windows: bool,
) -> io::Result<String> {
    let exe_s = exe.to_string_lossy();
    let key_s = key.to_string_lossy();
    for p in [exe_s.as_ref(), key_s.as_ref()] {
        if p.bytes().any(|b| matches!(b, b'\0' | b'\r' | b'\n')) {
            return Err(io::Error::other("SSH config path contains invalid control characters"));
        }
    }
    let quoted_exe = if is_windows {
        if exe_s.contains('"') || exe_s.contains('%') {
            return Err(io::Error::other("Windows executable path contains unsupported characters for OpenSSH ProxyCommand"));
        }
        format!("\"{exe_s}\"")
    } else {
        // Escape `%` for OpenSSH token expansion and single-quote for `/bin/sh -c`
        // so `$()`, backticks, or spaces in the binary path cannot be expanded.
        let pct_safe = exe_s.replace('%', "%%");
        format!("'{}'", pct_safe.replace('\'', "'\\''"))
    };
    if key_s.contains('"') {
        return Err(io::Error::other("SSH key path contains quotes"));
    }
    let key_escaped = key_s.replace('%', "%%");
    let known_hosts = if is_windows { "NUL" } else { "/dev/null" };

    let mut body = String::from(
        "# Managed by Kiri. Connections pass through `kiri machine ssh-proxy`; no SSH port is opened.\n",
    );
    for entry in entries {
        let name = entry.name.as_str();
        let guest_user = entry.user.as_str();
        if !valid_name(name) {
            continue;
        }
        let u = if !guest_user.is_empty()
            && !guest_user.starts_with('-')
            && guest_user.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        {
            guest_user
        } else {
            continue;
        };
        let forward_agent = if entry.forward_agent { "yes" } else { "no" };
        body.push_str(&format!(
            "\nHost {name}.kiri-machine\n\
             \x20   User {u}\n\
             \x20   ProxyCommand {quoted_exe} machine ssh-proxy {name}.kiri-machine\n\
             \x20   IdentityFile \"{key_escaped}\"\n\
             \x20   IdentitiesOnly yes\n\
             \x20   ForwardAgent {forward_agent}\n\
             \x20   ForwardX11 no\n\
             \x20   StrictHostKeyChecking no\n\
             \x20   UserKnownHostsFile {known_hosts}\n\
             \x20   LogLevel ERROR\n"
        ));
    }
    Ok(body)
}

/// Parses existing `Host <name>.kiri-machine` -> `User <u>` pairs from a Kiri
/// managed SSH config so stopped machines retain their previously resolved
/// guest username across regenerations.
fn parse_existing_ssh_users(content: &str) -> std::collections::BTreeMap<String, String> {
    let mut map = std::collections::BTreeMap::new();
    let mut cur_host: Option<String> = None;
    for raw in content.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("Host ") {
            let h = rest.trim();
            cur_host = h.strip_suffix(".kiri-machine").filter(|n| valid_name(n)).map(str::to_owned);
        } else if let Some(rest) = line.strip_prefix("User ")
            && let Some(ref host) = cur_host
        {
            let u = rest.trim();
            if !u.is_empty()
                && !u.starts_with('-')
                && u.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
            {
                map.insert(host.clone(), u.to_owned());
            }
        }
    }
    map
}

/// Lists all genuine Kiri machines and their effective guest SSH usernames and
/// opt-in agent forwarding settings.
fn list_machine_ssh_entries(
    default_user: &str,
    existing: &std::collections::BTreeMap<String, String>,
) -> io::Result<Vec<SshMachineEntry>> {
    let filters = format!("{{\"label\":[\"{LABEL}\"]}}");
    let rows = client::get(&format!("/containers/json?all=1&filters={}", urlish(&filters)))?;
    let (_, uid, _) = user();
    let mut out = Vec::new();
    for c in rows.as_array().into_iter().flatten() {
        let Some(name) = c["Labels"][LABEL].as_str().filter(|n| valid_name(n)) else { continue };
        let expected = format!("/{}", container(name));
        let name_matches = c["Names"].as_array().is_some_and(|arr| arr.iter().any(|n| n.as_str() == Some(expected.as_str())));
        if !name_matches {
            continue;
        }
        let id = c["Id"].as_str().unwrap_or_default();
        let forward_agent = c["Labels"][LABEL_SSH_AGENT].as_str() == Some("1");
        let fallback = existing.get(name).map(String::as_str).unwrap_or(default_user);
        let guest_user = if !id.is_empty() && c["State"].as_str() == Some("running") {
            client::exec(
                id,
                &[
                    "sh",
                    "-c",
                    r#"if [ -s /etc/sudoers.d/kiri ]; then cut -d' ' -f1 /etc/sudoers.d/kiri; else getent passwd "$1" | cut -d: -f1; fi"#,
                    "--",
                    &uid.to_string(),
                ],
            )
            .ok()
            .filter(|(code, _)| *code == 0)
            .and_then(|(_, s)| {
                let u = s.lines().next().unwrap_or("").trim().to_owned();
                (!u.is_empty() && u.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))).then_some(u)
            })
            .unwrap_or_else(|| fallback.to_owned())
        } else {
            fallback.to_owned()
        };
        out.push(SshMachineEntry {
            name: name.to_owned(),
            user: guest_user,
            forward_agent,
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

fn ensure_ssh_files() -> io::Result<(std::path::PathBuf, std::path::PathBuf)> {
    let dir = kiri_ssh_dir()?;
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    }
    let key = dir.join("id_ed25519");
    if !key.exists() {
        let status = Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "kiri-machine", "-f"])
            .arg(&key)
            .status()?;
        if !status.success() {
            return Err(io::Error::other("ssh-keygen failed to create Kiri's SSH key"));
        }
    }
    let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("kiri"));
    let (host_user, _, _) = user();
    let cfg = dir.join("config");
    let existing_users = std::fs::read_to_string(&cfg)
        .map(|s| parse_existing_ssh_users(&s))
        .unwrap_or_default();
    match list_machine_ssh_entries(&host_user, &existing_users) {
        Ok(entries) => {
            let body = render_ssh_config_for(&entries, &exe, &key, false)?;
            write_atomic_0600(&cfg, body.as_bytes())?;
        }
        Err(_) if cfg.exists() => {
            // Engine is stopped or unreachable: preserve the existing host list
            // instead of wiping configured machines.
        }
        Err(_) => {
            let body = render_ssh_config_for(&[], &exe, &key, false)?;
            write_atomic_0600(&cfg, body.as_bytes())?;
        }
    }
    Ok((key, cfg))
}

/// Refreshes `~/.kiri/ssh/config` with current per-machine entries whenever the
/// user has SSH integration enabled.
pub(crate) fn sync_ssh_config_if_enabled() -> io::Result<()> {
    let _guard = SSH_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let cfg_path = kiri_ssh_dir()?.join("config");
    let user_cfg = user_ssh_config()?;
    let Some(bytes) = read_ssh_config_strict(&user_cfg)? else { return Ok(()) };
    let Ok(s) = std::str::from_utf8(&bytes) else { return Ok(()) };
    if !is_ssh_enabled_in(s, &cfg_path) {
        return Ok(());
    }
    let _flock = lock_ssh_config_file()?;
    let _ = ensure_ssh_files()?;
    Ok(())
}

fn ssh_config_cli(args: &[String]) -> io::Result<()> {
    let _guard = SSH_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _flock = lock_ssh_config_file()?;
    let enable = args.iter().any(|a| a == "--enable");
    let disable = args.iter().any(|a| a == "--disable");
    let cfg_path = kiri_ssh_dir()?.join("config");
    let user_cfg = user_ssh_config()?;
    let existing_bytes = read_ssh_config_strict(&user_cfg)?;
    let existing_str = match existing_bytes {
        Some(ref b) => Some(std::str::from_utf8(b).map_err(|_| io::Error::other("~/.ssh/config is not valid UTF-8; refusing to modify it"))?),
        None => None,
    };
    if enable {
        let (_, cfg) = ensure_ssh_files()?;
        let updated = enable_ssh_in(existing_str.unwrap_or(""), &cfg);
        write_atomic_0600(&user_cfg, updated.as_bytes())?;
        println!("SSH enabled for *.kiri-machine (using Kiri's own key, no port opened)");
        return Ok(());
    }
    if disable {
        if let Some(s) = existing_str {
            let updated = disable_ssh_in(s, &cfg_path);
            write_atomic_0600(&user_cfg, updated.as_bytes())?;
        }
        println!("SSH disabled for *.kiri-machine");
        return Ok(());
    }
    let on = existing_str.is_some_and(|s| is_ssh_enabled_in(s, &cfg_path));
    println!("{}", if on { "enabled" } else { "disabled" });
    Ok(())
}

/// Ensures `~/.ssh/config` includes Kiri's managed SSH config (enabling it on
/// first use) and refreshes per-machine entries. Returns `true` if SSH config
/// was newly enabled.
fn ensure_ssh_config_enabled() -> io::Result<bool> {
    let _guard = SSH_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _flock = lock_ssh_config_file()?;
    let user_cfg = user_ssh_config()?;
    let existing_bytes = read_ssh_config_strict(&user_cfg)?;
    let existing_str = match existing_bytes {
        Some(ref b) => Some(std::str::from_utf8(b).map_err(|_| io::Error::other("~/.ssh/config is not valid UTF-8; refusing to modify it"))?),
        None => None,
    };
    let (_, cfg) = ensure_ssh_files()?;
    let was_enabled = existing_str.is_some_and(|s| is_ssh_enabled_in(s, &cfg));
    if !was_enabled {
        let updated = enable_ssh_in(existing_str.unwrap_or(""), &cfg);
        write_atomic_0600(&user_cfg, updated.as_bytes())?;
    }
    Ok(!was_enabled)
}

fn percent_encode_uri_path(path: &str) -> String {
    path.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

pub(crate) fn editor_launch_args(editor: EditorKind, name: &str, guest_user: &str, target_path: &str) -> io::Result<Vec<String>> {
    validate_machine_name(name)?;
    validate_guest_path(target_path)?;
    match editor {
        EditorKind::Code | EditorKind::Cursor | EditorKind::Windsurf => {
            Ok(vec!["--remote".to_owned(), format!("ssh-remote+{name}.kiri-machine"), target_path.to_owned()])
        }
        EditorKind::Zed => {
            if !valid_ssh_user(guest_user) {
                return Err(io::Error::other(format!("invalid guest SSH username: {guest_user:?}")));
            }
            let encoded = percent_encode_uri_path(target_path);
            Ok(vec![format!("ssh://{guest_user}@{name}.kiri-machine{encoded}")])
        }
    }
}

fn find_editor_cli(editor: EditorKind) -> Option<std::path::PathBuf> {
    let candidates: &[&str] = match editor {
        EditorKind::Code => {
            if cfg!(target_os = "macos") {
                &[
                    "/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code",
                    "/usr/local/bin/code",
                    "/opt/homebrew/bin/code",
                    "code",
                ]
            } else {
                &["/usr/bin/code", "/usr/local/bin/code", "/snap/bin/code", "code"]
            }
        }
        EditorKind::Cursor => {
            if cfg!(target_os = "macos") {
                &[
                    "/Applications/Cursor.app/Contents/Resources/app/bin/cursor",
                    "/usr/local/bin/cursor",
                    "/opt/homebrew/bin/cursor",
                    "cursor",
                ]
            } else {
                &["/usr/bin/cursor", "/usr/local/bin/cursor", "cursor"]
            }
        }
        EditorKind::Windsurf => {
            if cfg!(target_os = "macos") {
                &[
                    "/Applications/Windsurf.app/Contents/Resources/app/bin/windsurf",
                    "/usr/local/bin/windsurf",
                    "/opt/homebrew/bin/windsurf",
                    "windsurf",
                ]
            } else {
                &["/usr/bin/windsurf", "/usr/local/bin/windsurf", "windsurf"]
            }
        }
        EditorKind::Zed => {
            if cfg!(target_os = "macos") {
                &[
                    "/Applications/Zed.app/Contents/MacOS/cli",
                    "/usr/local/bin/zed",
                    "/opt/homebrew/bin/zed",
                    "zed",
                ]
            } else {
                &["/usr/bin/zed", "/usr/local/bin/zed", "/usr/bin/zeditor", "zed", "zeditor"]
            }
        }
    };
    for c in candidates {
        let p = Path::new(c);
        if p.is_absolute() {
            if p.is_file() {
                return Some(p.to_path_buf());
            }
        } else if Command::new(c)
            .arg("--version")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
        {
            return Some(std::path::PathBuf::from(c));
        }
    }
    None
}

fn code_open(name: &str, requested_path: Option<&str>, editor: EditorKind) -> io::Result<()> {
    let (id, home_mode, _, _) = ensure_machine_running_with(name, client::request)?;
    let (host_user, uid, _) = user();
    let probe_script = shell_probe_script(&host_user, uid, None);
    let probe = client::exec(&id, &["sh", "-c", &probe_script])
        .ok()
        .filter(|(code, _)| *code == 0)
        .map(|(_, out)| out)
        .unwrap_or_default();
    let (probed_user, guest_home, _) = shell_user_from_probe_for(&probe, &host_user, None, &home_mode);
    let guest_user = if valid_ssh_user(&probed_user) { probed_user } else { host_user };
    let target_path = requested_path.unwrap_or(&guest_home);
    validate_guest_path(target_path)?;
    // Verify editor availability and build launch args BEFORE touching ~/.ssh/config.
    let bin = find_editor_cli(editor).ok_or_else(|| {
        io::Error::other(format!(
            "{} CLI (`{}`) was not found in PATH or standard install locations. Install {} or connect to SSH host {name}.kiri-machine.",
            editor.display_name(),
            editor.cli_name(),
            editor.display_name()
        ))
    })?;
    let launch_args = editor_launch_args(editor, name, &guest_user, target_path)?;
    if ensure_ssh_config_enabled()? {
        println!("Enabled SSH config for *.kiri-machine (using Kiri's own key, no port opened)");
    }
    Command::new(&bin)
        .args(&launch_args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| io::Error::other(format!("could not launch {}: {e}", editor.display_name())))?;
    println!("Opening {name}:{target_path} in {}", editor.display_name());
    Ok(())
}

/// OpenSSH `ProxyCommand` bridge for `*.kiri-machine`: stores Kiri's public key
/// inside guest-only `/run/kiri-ssh/authorized_keys` (never modifying the user's
/// host `~/.ssh/authorized_keys`) and runs `sshd -i` over `docker exec -i` with
/// zero network ports opened.
fn ssh_proxy(raw_host: &str) -> io::Result<()> {
    let name = raw_host.strip_suffix(".kiri-machine").unwrap_or(raw_host);
    let (cid, info) = inspect_machine_with(name, client::request)?;
    let ssh_agent = info["Config"]["Labels"][LABEL_SSH_AGENT].as_str() == Some("1");
    let pub_path = kiri_ssh_dir()?.join("id_ed25519.pub");
    let pub_key = match std::fs::read_to_string(&pub_path) {
        Ok(k) => k.trim().to_owned(),
        Err(_) => {
            let _guard = SSH_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let _flock = lock_ssh_config_file()?;
            let (key, _) = ensure_ssh_files()?;
            std::fs::read_to_string(key.with_extension("pub"))?.trim().to_owned()
        }
    };
    // Pass pubkey via positional parameter $1; write only to guest tmpfs `/run/kiri-ssh`.
    // When openssh-server is not yet installed, mask ssh systemd units BEFORE installing
    // so package postinst never starts port 22, while leaving any pre-installed sshd alone.
    let prep = r#"set -e
pub="$1"
if [ ! -x /usr/sbin/sshd ]; then
  mkdir -p /etc/systemd/system
  for unit in ssh.service ssh.socket sshd.service sshd.socket; do
    ln -sf /dev/null "/etc/systemd/system/$unit" 2>/dev/null || true
    rm -f "/etc/systemd/system/multi-user.target.wants/$unit" "/etc/systemd/system/sockets.target.wants/$unit" 2>/dev/null || true
  done
  (apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq openssh-server || apk add -q openssh-server || dnf -y -q install openssh-server || pacman -Sy --noconfirm openssh || zypper -n -q in openssh) >/dev/null 2>&1
  for unit in ssh.service ssh.socket sshd.service sshd.socket; do
    systemctl disable --now "$unit" >/dev/null 2>&1 || true
    systemctl mask "$unit" >/dev/null 2>&1 || true
  done
fi
mkdir -p /run/sshd /run/kiri-ssh
chmod 755 /run/kiri-ssh
[ -f /etc/ssh/ssh_host_ed25519_key ] || ssh-keygen -A >/dev/null 2>&1
if [ -s /etc/sudoers.d/kiri ]; then
  u=$(cut -d' ' -f1 /etc/sudoers.d/kiri)
  if [ -n "$u" ] && [ -f /etc/shadow ] && awk -F: -v u="$u" '$1==u && ($2=="!" || $2=="!!") {found=1} END{exit !found}' /etc/shadow 2>/dev/null; then
    usermod -p '*' "$u" 2>/dev/null || {
      tmp=$(mktemp /etc/shadow.kiri.XXXXXX) && chmod 640 "$tmp" 2>/dev/null && awk -F: -v u="$u" 'BEGIN{OFS=":"} $1==u && ($2=="!" || $2=="!!") {$2="*"} {print}' /etc/shadow > "$tmp" && mv -f "$tmp" /etc/shadow || rm -f "$tmp"
    } 2>/dev/null || true
  fi
fi
printf '%s\n' "$pub" > /run/kiri-ssh/authorized_keys
chmod 644 /run/kiri-ssh/authorized_keys"#;
    let (code, out) = client::exec(&cid, &["sh", "-c", prep, "--", &pub_key])?;
    if code != 0 {
        return Err(io::Error::other(format!("could not prepare ssh in {name}: {}", out.trim())));
    }
    let docker = client::docker_cli().ok_or_else(|| io::Error::other("no docker CLI found"))?;
    let mut c = Command::new(docker);
    c.env("DOCKER_HOST", format!("unix://{}", client::socket()?.display())).env_remove("DOCKER_CONTEXT");
    crate::dockerctx::ensure_cred_helper_path(&mut c, crate::flavor::STATE.get());
    c.args([
        "exec",
        "-i",
        &cid,
        "/usr/sbin/sshd",
        "-i",
        "-o",
        "LogLevel=ERROR",
        "-o",
        "PidFile=none",
        "-o",
        "StrictModes=no",
        "-o",
        "PasswordAuthentication=no",
        "-o",
        "PubkeyAuthentication=yes",
        "-o",
        if ssh_agent { "AllowAgentForwarding=yes" } else { "AllowAgentForwarding=no" },
        "-o",
        "AuthorizedKeysFile=/run/kiri-ssh/authorized_keys",
    ]);
    let status = c.status()?;
    if !status.success() {
        std::process::exit(status.code().unwrap_or(1));
    }
    Ok(())
}

fn list(json: bool) -> io::Result<()> {
    let filters = format!("{{\"label\":[\"{LABEL}\"]}}");
    let rows = client::get(&format!("/containers/json?all=1&filters={}", urlish(&filters)))?;
    if json {
        println!("{}", list_json(&rows));
        return Ok(());
    }
    println!("{:<16} {:<28} {}", "NAME", "IMAGE", "STATE");
    for c in rows.as_array().into_iter().flatten() {
        println!("{:<16} {:<28} {}", c["Labels"][LABEL].as_str().unwrap_or("?"), display_machine_image(c["Image"].as_str().unwrap_or("")), c["Status"].as_str().unwrap_or(""));
    }
    Ok(())
}

/// `kiri machine list --json`: each machine's name, image, state (Docker's
/// `running`, `exited`…) and status (`Up 2 hours`…).
fn list_json(rows: &serde_json::Value) -> serde_json::Value {
    rows.as_array()
        .into_iter()
        .flatten()
        .map(|c| {
            let img = c["Image"].as_str().map(display_machine_image).unwrap_or_default();
            json!({"name": c["Labels"][LABEL], "image": img, "state": c["State"], "status": c["Status"]})
        })
        .collect()
}

pub(crate) fn urlish(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// Who `kiri machine shell` runs as, with which HOME, and where: the host
/// user, or the image's own user with the host uid that the machine kept
/// (create_body_for), from the passwd line `getent` gave in the machine
/// (empty when it could not be read: then the host user, as made). It starts
/// in the same directory as on the host when that is under HOMES, else in
/// the user's home; the host home itself is the machine user's home when
/// that is elsewhere.
fn shell_user(passwd: &str, host_user: &str, cwd: Option<&std::path::Path>) -> (String, String, String) {
    shell_user_for(passwd, host_user, cwd, &HomeMode::Host)
}

fn shell_user_for(passwd: &str, host_user: &str, cwd: Option<&std::path::Path>, mode: &HomeMode) -> (String, String, String) {
    let host_home = home(host_user);
    let fallback_home = match mode {
        HomeMode::Host => host_home.clone(),
        HomeMode::Local | HomeMode::Folder(_) => local_home(host_user),
    };
    let f: Vec<&str> = passwd.lines().next().unwrap_or_default().trim().split(':').collect();
    let (user, home) = match f.as_slice() {
        [name, _, _, _, _, dir, ..] if !name.is_empty() && dir.starts_with('/') => ((*name).to_owned(), (*dir).to_owned()),
        _ => (host_user.to_owned(), fallback_home),
    };
    let cwd = match cwd.filter(|d| d.starts_with(HOMES)) {
        Some(d) if d != std::path::Path::new(&host_home) || home == host_home => d.display().to_string(),
        _ => home.clone(),
    };
    (user, home, cwd)
}

const CWD_OK_MARKER: &str = "__KIRI_CWD_OK__";

/// One-shot shell probe inside a running machine: reads the passwd entry for
/// `host_user` (or `uid`) and checks whether `candidate_cwd` exists inside the
/// machine's mount namespace so `docker exec -w` never fails on an unmounted
/// or symlinked host directory.
fn shell_probe_script(host_user: &str, uid: u32, candidate_cwd: Option<&std::path::Path>) -> String {
    let q_user = sh_quote(host_user);
    let mut s = format!("getent passwd {q_user} || getent passwd {uid}");
    if let Some(dir) = candidate_cwd.and_then(|d| d.to_str()) {
        let q_dir = sh_quote(dir);
        s.push_str(&format!("; [ -d {q_dir} ] && echo {CWD_OK_MARKER} || true"));
    }
    s
}

/// Splits `shell_probe_script`'s output into `(passwd_line, cwd_exists)`.
fn parse_shell_probe(output: &str) -> (&str, bool) {
    let mut passwd = "";
    let mut cwd_ok = false;
    for line in output.lines().map(str::trim) {
        if line == CWD_OK_MARKER {
            cwd_ok = true;
        } else if let Some(rest) = line.strip_prefix("__KIRI_CWD__=") {
            cwd_ok = rest.trim().starts_with('1');
        } else if passwd.is_empty() && !line.is_empty() {
            passwd = line;
        }
    }
    (passwd, cwd_ok)
}

/// Like `shell_user`, but falls back to `home` when `cwd` did not exist inside
/// the machine (for example, a host symlink pointing outside `HOMES`), and
/// honors the persisted `HomeMode` when the probe fails so `--home local`
/// never silently falls back to the host's shared home.
fn shell_user_from_probe_for(probe_output: &str, host_user: &str, cwd: Option<&std::path::Path>, mode: &HomeMode) -> (String, String, String) {
    let (passwd, cwd_ok) = parse_shell_probe(probe_output);
    shell_user_for(passwd, host_user, if cwd_ok { cwd } else { None }, mode)
}

#[cfg(test)]
fn shell_user_from_probe(probe_output: &str, host_user: &str, cwd: Option<&std::path::Path>) -> (String, String, String) {
    shell_user_from_probe_for(probe_output, host_user, cwd, &HomeMode::Host)
}

fn shell_exec_args(tty: bool, user: &str, home: &str, cwd: &str, ssh_agent: bool, host_bridge: bool, target: &str, cmd: &[&str]) -> Vec<String> {
    let mut args = vec![
        "exec".to_owned(),
        if tty { "-it" } else { "-i" }.to_owned(),
        "-u".to_owned(),
        user.to_owned(),
        "-w".to_owned(),
        cwd.to_owned(),
        "-e".to_owned(),
        format!("HOME={home}"),
        "-e".to_owned(),
        format!("USER={user}"),
        "-e".to_owned(),
        format!("LOGNAME={user}"),
    ];
    if ssh_agent {
        args.push("-e".to_owned());
        args.push(format!("SSH_AUTH_SOCK={SSH_AGENT_SOCK}"));
    }
    if host_bridge {
        args.push("-e".to_owned());
        args.push("BROWSER=/usr/local/bin/kiri-open".to_owned());
    }
    args.push(target.to_owned());
    if cmd.is_empty() {
        // bash when the distro has it, else its sh.
        args.extend(["sh", "-c", "exec $(command -v bash || command -v sh) -l"].into_iter().map(str::to_owned));
    } else {
        args.extend(cmd.iter().map(|s| (*s).to_owned()));
    }
    args
}

/// A login shell as the machine's user (shell_user). The docker CLI handles
/// the terminal.
fn shell(name: &str, cmd: &[&str]) -> io::Result<()> {
    let (id, home_mode, ssh_agent, host_bridge) = ensure_machine_running_with(name, client::request)?;
    let docker = client::docker_cli().ok_or_else(|| io::Error::other("no docker CLI found (Kiri.app bundles one)"))?;
    let (host_user, uid, _) = user();
    let host_cwd = std::env::current_dir().ok();
    let candidate_cwd = host_cwd.as_deref().filter(|d| d.starts_with(HOMES));
    let probe_script = shell_probe_script(&host_user, uid, candidate_cwd);
    let probe = client::exec(&id, &["sh", "-c", &probe_script])
        .ok()
        .filter(|(code, _)| *code == 0)
        .map(|(_, out)| out)
        .unwrap_or_default();
    let (user, home, cwd) = shell_user_from_probe_for(&probe, &host_user, host_cwd.as_deref(), &home_mode);
    let mut c = Command::new(docker);
    // The engine the other machine commands use (client::socket(), so
    // KIRI_SOCKET too), as `kiri exec` does, not a docker context: with
    // `--context kiri`, a second Kiri's machines (or any, once that context
    // was removed or pointed elsewhere) were "No such container".
    c.env("DOCKER_HOST", format!("unix://{}", client::socket()?.display())).env_remove("DOCKER_CONTEXT");
    crate::dockerctx::ensure_cred_helper_path(&mut c, crate::flavor::STATE.get());
    #[cfg(target_os = "linux")]
    let _session_bridge = if host_bridge {
        crate::daemon::hostbridge::LinuxSessionBridge::start()
    } else {
        None
    };
    // SAFETY: isatty has no preconditions.
    let tty = unsafe { libc::isatty(0) } == 1;
    c.args(shell_exec_args(tty, &user, &home, &cwd, ssh_agent, host_bridge, &id, cmd));
    let status = c.status()?;
    #[cfg(target_os = "linux")]
    drop(_session_bridge);
    if !status.success() {
        std::process::exit(status.code().unwrap_or(1));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resp(status: u16, body: &[u8]) -> client::Response {
        client::Response { status, body: body.to_vec() }
    }

    fn default_opts(systemd: bool) -> CreateOptions {
        CreateOptions { systemd, auto_start: true, ..CreateOptions::default() }
    }

    fn local_opts() -> CreateOptions {
        CreateOptions { home: HomeMode::Local, auto_start: true, ..CreateOptions::default() }
    }

    #[test]
    fn parse_machine_image_handles_distros_versions_tags_ports_and_digests() {
        let digest = format!("sha256:{}", "a".repeat(64));
        let cases = [
            ("ubuntu", "ubuntu:24.04", "ubuntu", "24.04", "/images/ubuntu%3A24.04/json", "/images/create?fromImage=ubuntu&tag=24.04"),
            ("ubuntu:26.04", "ubuntu:26.04", "ubuntu", "26.04", "/images/ubuntu%3A26.04/json", "/images/create?fromImage=ubuntu&tag=26.04"),
            ("fedora", "fedora:44", "fedora", "44", "/images/fedora%3A44/json", "/images/create?fromImage=fedora&tag=44"),
            ("rocky:10", "rockylinux:10", "rockylinux", "10", "/images/rockylinux%3A10/json", "/images/create?fromImage=rockylinux&tag=10"),
            (
                "opensuse",
                "opensuse/tumbleweed:latest",
                "opensuse/tumbleweed",
                "latest",
                "/images/opensuse%2Ftumbleweed%3Alatest/json",
                "/images/create?fromImage=opensuse%2Ftumbleweed&tag=latest",
            ),
            ("pmb-copy", "pmb-copy:latest", "pmb-copy", "latest", "/images/pmb-copy%3Alatest/json", "/images/create?fromImage=pmb-copy&tag=latest"),
            ("pmb-copy:latest", "pmb-copy:latest", "pmb-copy", "latest", "/images/pmb-copy%3Alatest/json", "/images/create?fromImage=pmb-copy&tag=latest"),
            (
                "ghcr.io/org/devbox:1",
                "ghcr.io/org/devbox:1",
                "ghcr.io/org/devbox",
                "1",
                "/images/ghcr.io%2Forg%2Fdevbox%3A1/json",
                "/images/create?fromImage=ghcr.io%2Forg%2Fdevbox&tag=1",
            ),
            (
                "localhost:5000/pmb:latest",
                "localhost:5000/pmb:latest",
                "localhost:5000/pmb",
                "latest",
                "/images/localhost%3A5000%2Fpmb%3Alatest/json",
                "/images/create?fromImage=localhost%3A5000%2Fpmb&tag=latest",
            ),
            (
                "localhost:5000/pmb",
                "localhost:5000/pmb:latest",
                "localhost:5000/pmb",
                "latest",
                "/images/localhost%3A5000%2Fpmb%3Alatest/json",
                "/images/create?fromImage=localhost%3A5000%2Fpmb&tag=latest",
            ),
        ];
        for (pick, full, from, tag, inspect, pull) in cases {
            let parsed = parse_machine_image(pick);
            assert_eq!(parsed.full, full, "{pick}");
            assert_eq!(parsed.from_image, from, "{pick}");
            assert_eq!(parsed.tag, tag, "{pick}");
            assert_eq!(parsed.inspect_path(), inspect, "{pick}");
            assert_eq!(parsed.pull_path(None), pull, "{pick}");
            assert!(kiri_image::Reference::parse(&parsed.full).is_ok(), "{pick}");
        }
        assert_eq!(
            parse_machine_image("ubuntu").pull_path(Some("amd64")),
            "/images/create?fromImage=ubuntu&tag=24.04&platform=linux%2Famd64"
        );

        // Digest references: bare repo@sha256:..., tag+digest, and registry:port@sha256:...
        let digest_cases = [
            (format!("org/box@{digest}"), "org/box"),
            (format!("ghcr.io/org/box:v1@{digest}"), "ghcr.io/org/box"),
            (format!("localhost:5000/org/box@{digest}"), "localhost:5000/org/box"),
        ];
        for (pick, expected_from) in digest_cases {
            let parsed = parse_machine_image(&pick);
            assert_eq!(parsed.full, pick);
            assert_eq!(parsed.from_image, expected_from);
            assert_eq!(parsed.tag, digest);
            assert_eq!(parsed.inspect_path(), format!("/images/{}/json", urlish(&pick)));
            assert_eq!(parsed.pull_path(None), format!("/images/create?fromImage={}&tag={}", urlish(expected_from), urlish(&digest)));
            assert!(kiri_image::Reference::parse(&parsed.full).is_ok(), "{pick}");
            let daemon_pull_name = format!("{}@{}", parsed.from_image, parsed.tag);
            assert!(kiri_image::Reference::parse(&daemon_pull_name).is_ok(), "{daemon_pull_name}");
        }
    }

    #[test]
    fn parse_create_and_update_flags() {
        let s = |v: &[&str]| v.iter().map(|x| (*x).to_owned()).collect::<Vec<String>>();
        let (name, pick, opts) = parse_create_args(&s(&[
            "create",
            "dev",
            "--distro",
            "ubuntu:26.04",
            "--home",
            "local",
            "--folder",
            "/Volumes/T7/work",
            "--cpus",
            "2.5",
            "--memory",
            "4g",
            "--storage",
            "20g",
            "--arch",
            "amd64",
            "--systemd",
        ]))
        .unwrap();
        assert_eq!(name, "dev");
        assert_eq!(pick, "ubuntu:26.04");
        assert_eq!(opts.distro.as_deref(), Some("ubuntu"));
        assert_eq!(opts.home, HomeMode::Local);
        assert_eq!(opts.folder.as_deref(), Some("/Volumes/T7/work"));
        assert_eq!(opts.cpus, Some(2.5));
        assert_eq!(opts.memory_mb, Some(4096));
        assert_eq!(opts.storage_mb, Some(20 * 1024));
        assert_eq!(opts.arch.as_deref(), Some("amd64"));
        assert!(opts.systemd);

        let body = create_body_for("dev", "ubuntu:26.04", "ada", 501, 20, &opts);
        assert_eq!(body["Labels"][LABEL_STORAGE], "20480");
        assert_eq!(body["HostConfig"]["StorageOpt"]["size"], "20480m");

        // Storage flag bounds and update parsing.
        assert!(parse_create_args(&s(&["create", "dev", "--storage", "32m"])).is_err());
        assert!(parse_create_args(&s(&["create", "dev", "--storage", "0"])).is_err());
        let (_, _, small_opts) = parse_create_args(&s(&["create", "dev", "--storage", "64m"])).unwrap();
        assert_eq!(small_opts.storage_mb, Some(64));
        let (_, supd) = parse_update_args(&s(&["update", "dev", "--storage", "40g"])).unwrap();
        assert_eq!(supd.storage_mb, Some(40 * 1024));
        assert_eq!(update_body_for(&supd)["storage_mb"], 40 * 1024);

        let (_, _, setup_opts) = parse_create_args(&s(&["create", "dev", "--setup", "node"])).unwrap();
        assert_eq!(setup_opts.setup.as_deref(), Some("node"));
        assert!(recipe_script("node", "ada").is_some());
        assert!(recipe_script("python", "ada").is_some());
        assert!(recipe_script("rust", "ada").is_some());
        assert!(recipe_script("unknown", "ada").is_none());

        assert!(parse_create_args(&s(&["create", "dev", "--distro", "ubuntu", "--image", "alpine"])).is_err());
        assert!(parse_create_args(&s(&["create", "dev", "--cpus", "0.01"])).is_err());
        assert!(parse_create_args(&s(&["create", "dev", "--memory", "64m"])).is_err());

        let (uname, uopts) = parse_update_args(&s(&["update", "dev", "--cpus", "1.5", "--memory", "2g", "--auto", "off", "--autoports", "off", "--rename", "dev2"])).unwrap();
        assert_eq!(uname, "dev");
        assert_eq!(uopts.cpus, Some(Some(1.5)));
        assert_eq!(uopts.memory_mb, Some(Some(2048)));
        assert_eq!(uopts.auto_start, Some(false));
        assert_eq!(uopts.autoports, Some(false));
        assert_eq!(uopts.rename.as_deref(), Some("dev2"));

        // SSH config enable/disable is idempotent and preserves existing entries.
        let cfg = Path::new("/Users/ada/.kiri/ssh/config");
        let orig = "Host work\n    HostName 10.0.0.5\n";
        assert!(!is_ssh_enabled_in(orig, cfg));
        let on = enable_ssh_in(orig, cfg);
        assert!(is_ssh_enabled_in(&on, cfg));
        assert_eq!(enable_ssh_in(&on, cfg), on);
        assert_eq!(disable_ssh_in(&on, cfg), orig);
        let body = update_body_for(&uopts);
        assert_eq!(body["cpus"], 1.5);
        assert_eq!(body["memory_mb"], 2048);
        assert_eq!(body["auto_start"], false);
        assert_eq!(body["autoports"], false);

        let (_, clear_opts) = parse_update_args(&s(&["update", "dev", "--cpus=all", "--memory=none"])).unwrap();
        let clear_body = update_body_for(&clear_opts);
        assert!(clear_body["cpus"].is_null());
        assert!(clear_body["memory_mb"].is_null());
    }

    #[test]
    fn local_image_skips_pull_and_creates_container_immediately() {
        let digest = format!("sha256:{}", "b".repeat(64));
        let digest_ref = format!("org/box@{digest}");
        let digest_inspect = format!("/images/{}/json", urlish(&digest_ref));
        for (pick, expected_image, expected_inspect) in [
            ("pmb-copy:latest", "pmb-copy:latest", "/images/pmb-copy%3Alatest/json"),
            ("pmb-copy", "pmb-copy:latest", "/images/pmb-copy%3Alatest/json"),
            ("ghcr.io/org/devbox:1", "ghcr.io/org/devbox:1", "/images/ghcr.io%2Forg%2Fdevbox%3A1/json"),
            ("localhost:5000/pmb:latest", "localhost:5000/pmb:latest", "/images/localhost%3A5000%2Fpmb%3Alatest/json"),
            (digest_ref.as_str(), digest_ref.as_str(), digest_inspect.as_str()),
        ] {
            let mut calls: Vec<(String, String, Option<serde_json::Value>)> = Vec::new();
            let mut pulled_notices: Vec<String> = Vec::new();
            let (created_image, created_id) = create_with(
                "devbox",
                pick,
                &default_opts(true),
                ("alice", 1000, 1000),
                |method, path, body| {
                    calls.push((method.to_owned(), path.to_owned(), body.cloned()));
                    match (method, path) {
                        ("GET", p) if p == expected_inspect => Ok(resp(200, br#"{"Id":"sha256:local"}"#)),
                        ("POST", "/containers/create?name=machine-devbox") => Ok(resp(201, br#"{"Id":"c1"}"#)),
                        ("POST", "/containers/c1/start") => Ok(resp(204, b"")),
                        other => panic!("unexpected daemon call for {pick}: {other:?}"),
                    }
                },
                |cid, _| {
                    assert_eq!(cid, "c1");
                    Ok((0, String::new()))
                },
                |img| pulled_notices.push(img.to_owned()),
            )
            .unwrap();

            assert_eq!(created_image, expected_image);
            assert_eq!(created_id, "c1");
            assert!(pulled_notices.is_empty(), "must not announce pulling when image is local: {pick}");
            assert!(!calls.iter().any(|(m, p, _)| m == "POST" && p.starts_with("/images/create")), "must skip /images/create: {calls:?}");
            assert_eq!(calls.len(), 3, "{calls:?}");
            assert_eq!((calls[0].0.as_str(), calls[0].1.as_str()), ("GET", expected_inspect));
            assert_eq!((calls[1].0.as_str(), calls[1].1.as_str()), ("POST", "/containers/create?name=machine-devbox"));
            let create_body = calls[1].2.as_ref().unwrap();
            assert_eq!(create_body["Image"], expected_image);
            assert_eq!(create_body["HostConfig"]["Tmpfs"], json!({"/run": "exec", "/run/lock": "", "/tmp": "exec"}));
            assert_eq!((calls[2].0.as_str(), calls[2].1.as_str()), ("POST", "/containers/c1/start"));
        }
    }

    #[test]
    fn missing_image_pulls_on_404_and_surfaces_errors() {
        let image = parse_machine_image("ghcr.io/org/devbox:1");
        let mut calls = Vec::new();
        let mut pulled_notices = Vec::new();
        let mut inspect_count = 0usize;
        let (resolved, pulled) = ensure_machine_image_with(
            &image,
            None,
            |method, path, _| {
                calls.push((method.to_owned(), path.to_owned()));
                match (method, path) {
                    ("GET", "/images/ghcr.io%2Forg%2Fdevbox%3A1/json") => {
                        inspect_count += 1;
                        if inspect_count == 1 {
                            Ok(resp(404, br#"{"message":"No such image"}"#))
                        } else {
                            Ok(resp(200, br#"{"Id":"sha256:pulled1"}"#))
                        }
                    }
                    ("GET", "/images/kiri-machine-distro%2Fnative%2Fr%2Fghcr.io%2Forg%2Fdevbox%3A1/json") => Ok(resp(404, br#"{"message":"No such image"}"#)),
                    ("POST", "/images/create?fromImage=ghcr.io%2Forg%2Fdevbox&tag=1") => {
                        Ok(resp(200, b"{\"status\":\"Pulling from org/devbox\"}\n{\"status\":\"Status: Downloaded newer image\"}\n"))
                    }
                    ("POST", "/images/sha256%3Apulled1/tag?repo=kiri-machine-distro%2Fnative%2Fr%2Fghcr.io%2Forg%2Fdevbox&tag=1") => Ok(resp(201, b"")),
                    ("DELETE", "/images/ghcr.io%2Forg%2Fdevbox%3A1") => Ok(resp(200, br#"[{"Untagged":"ghcr.io/org/devbox:1"}]"#)),
                    other => panic!("unexpected call: {other:?}"),
                }
            },
            |img| pulled_notices.push(img.to_owned()),
        )
        .unwrap();
        assert!(pulled);
        assert_eq!(resolved, "kiri-machine-distro/native/r/ghcr.io/org/devbox:1");
        assert_eq!(display_machine_image(&resolved), "ghcr.io/org/devbox:1");
        assert_eq!(pulled_notices, vec!["ghcr.io/org/devbox:1"]);
        assert!(calls.iter().any(|(m, p)| m == "DELETE" && p == "/images/ghcr.io%2Forg%2Fdevbox%3A1"));

        // Built-in distro reuses cached kiri-machine-distro ref without pulling or touching user Images.
        let rocky = parse_machine_image("rocky");
        let mut rocky_calls = Vec::new();
        let (rocky_ref, rocky_pulled) = ensure_machine_image_with(
            &rocky,
            Some("amd64"),
            |method, path, _| {
                rocky_calls.push((method.to_owned(), path.to_owned()));
                match (method, path) {
                    ("GET", "/images/kiri-machine-distro%2Farch%2Famd64%2Fr%2Frockylinux%3A9/json") => Ok(resp(200, br#"{"Architecture":"amd64"}"#)),
                    other => panic!("unexpected call: {other:?}"),
                }
            },
            |_| panic!("must not pull when cache hit"),
        )
        .unwrap();
        assert!(!rocky_pulled);
        assert_eq!(rocky_ref, "kiri-machine-distro/arch/amd64/r/rockylinux:9");
        assert_eq!(display_machine_image(&rocky_ref), "rockylinux:9");

        // Built-in distro with pre-existing raw Docker image tags into cache without deleting user's tag.
        let host_arch_body = format!("{{\"Id\":\"sha256:raw1\",\"Architecture\":\"{}\"}}", host_linux_arch()).into_bytes();
        let mut keep_calls = Vec::new();
        let (kept_ref, kept_pulled) = ensure_machine_image_with(
            &rocky,
            None,
            |method, path, _| {
                keep_calls.push((method.to_owned(), path.to_owned()));
                match (method, path) {
                    ("GET", "/images/kiri-machine-distro%2Fnative%2Fr%2Frockylinux%3A9/json") => Ok(resp(404, br#"{"message":"No such image"}"#)),
                    ("GET", "/images/rockylinux%3A9/json") => Ok(resp(200, &host_arch_body)),
                    ("POST", "/images/rockylinux%3A9/tag?repo=kiri-machine-distro%2Fnative%2Fr%2Frockylinux&tag=9") => Ok(resp(201, b"")),
                    other => panic!("unexpected call: {other:?}"),
                }
            },
            |_| panic!("must not pull when raw image exists"),
        )
        .unwrap();
        assert!(!kept_pulled);
        assert_eq!(kept_ref, "kiri-machine-distro/native/r/rockylinux:9");
        assert!(!keep_calls.iter().any(|(m, _)| m == "DELETE"), "must never untag pre-existing user Docker image");

        // Collision-free cache refs and lossless display round-trips.
        let c_port = distro_cache_ref("reg.example:5000/app", "1", None).unwrap();
        let c_dash = distro_cache_ref("reg.example-5000/app", "1", None).unwrap();
        assert_ne!(c_port, c_dash, "registry port and dashed host must never collide");
        assert_eq!(display_machine_image(&format!("{}:{}", c_port.0, c_port.1)), "reg.example:5000/app:1");
        assert_eq!(display_machine_image(&format!("{}:{}", c_dash.0, c_dash.1)), "reg.example-5000/app:1");
        assert!(kiri_image::Reference::parse(&format!("{}:{}", c_port.0, c_port.1)).is_ok());
        assert!(kiri_image::Reference::parse(&format!("{}:{}", c_dash.0, c_dash.1)).is_ok());

        let c_arch_repo = distro_cache_ref("arch-amd64/ubuntu", "1", None).unwrap();
        let c_arch_flag = distro_cache_ref("ubuntu", "1", Some("amd64")).unwrap();
        assert_ne!(c_arch_repo, c_arch_flag, "repo named arch-amd64/ must not collide with --arch amd64");
        assert_eq!(display_machine_image(&format!("{}:{}", c_arch_repo.0, c_arch_repo.1)), "arch-amd64/ubuntu:1");
        assert_eq!(display_machine_image(&format!("{}:{}", c_arch_flag.0, c_arch_flag.1)), "ubuntu:1");
        assert_eq!(display_machine_image("kiri-machine-distro/arch-amd64/ubuntu:24.04"), "ubuntu:24.04");

        // IPv6 registry hosts (with and without port) encode collision-free, parse as valid OCI
        // references, and round-trip losslessly through display_machine_image.
        let c_v6_port = distro_cache_ref("[::1]:5000/team/dev", "1", Some("amd64")).unwrap();
        let c_v6_noport = distro_cache_ref("[::1]/team/dev", "1", Some("amd64")).unwrap();
        assert_ne!(c_v6_port, c_v6_noport);
        let v6_port_full = format!("{}:{}", c_v6_port.0, c_v6_port.1);
        let v6_noport_full = format!("{}:{}", c_v6_noport.0, c_v6_noport.1);
        assert!(kiri_image::Reference::parse(&v6_port_full).is_ok(), "valid OCI ref: {v6_port_full}");
        assert!(kiri_image::Reference::parse(&v6_noport_full).is_ok(), "valid OCI ref: {v6_noport_full}");
        assert_eq!(display_machine_image(&v6_port_full), "[::1]:5000/team/dev:1");
        assert_eq!(display_machine_image(&v6_noport_full), "[::1]/team/dev:1");

        // Fail-safe: if a pre-existing mismatched image cannot be assigned a separate cache tag
        // (e.g. digest-pinned ref), refuse before calling POST /images/create so original blobs
        // cannot be overwritten or lost.
        {
            let uncacheable = parse_machine_image(
                "ubuntu@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            );
            let err = ensure_machine_image_with(
                &uncacheable,
                Some("amd64"),
                |method, path, _| match (method, path) {
                    ("GET", p) if p.starts_with("/images/") && p.ends_with("/json") => {
                        Ok(resp(200, br#"{"Id":"sha256:existing-arm64","Architecture":"arm64"}"#))
                    }
                    other => panic!("must refuse before pulling uncacheable mismatched image: {other:?}"),
                },
                |_| panic!("must not invoke on_pull"),
            )
            .unwrap_err();
            assert!(err.to_string().contains("without a separate cache tag"), "{err}");
        }

        // Real kiri_image::Store test for IPv6 registry `[::1]:5000/team/dev:1`: foreign-arch pull
        // pins, restores, and preserves original config and layer blobs intact.
        {
            let v6_img = parse_machine_image("[::1]:5000/team/dev:1");
            let tmp = std::env::temp_dir().join(format!("kiri-mach-v6-store-{}", unique_tag_suffix()));
            let store = kiri_image::Store::open(&tmp).unwrap();
            let orig_layer = store.put_blob(b"v6-user-arm64-layer").unwrap();
            let orig_cfg = store.put_blob(br#"{"architecture":"arm64","os":"linux"}"#).unwrap();
            store
                .put_image(kiri_image::Image {
                    name: "[::1]:5000/team/dev:1".to_owned(),
                    digest: "sha256:3333333333333333333333333333333333333333333333333333333333333333".to_owned(),
                    index_digest: None,
                    config_digest: orig_cfg.clone(),
                    layers: vec![kiri_image::Layer::new(
                        orig_layer.clone(),
                        19,
                        "application/vnd.oci.image.layer.v1.tar".to_owned(),
                    )],
                    size: 19,
                    platform: "linux/arm64".to_owned(),
                    created: String::new(),
                    pulled_at: 0,
                    config: Default::default(),
                    mirror: None,
                })
                .unwrap();

            let pct_decode = |s: &str| -> String {
                let mut out = Vec::with_capacity(s.len());
                let b = s.as_bytes();
                let mut i = 0;
                while i < b.len() {
                    if b[i] == b'%' && i + 2 < b.len() {
                        if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                            out.push(v);
                            i += 3;
                            continue;
                        }
                    }
                    out.push(b[i]);
                    i += 1;
                }
                String::from_utf8(out).unwrap()
            };

            let (resolved, pulled) = ensure_machine_image_with(
                &v6_img,
                Some("amd64"),
                |method, path, _| {
                    if method == "GET" && path.starts_with("/images/") && path.ends_with("/json") {
                        let name = pct_decode(&path["/images/".len()..path.len() - "/json".len()]);
                        let found = store
                            .images()
                            .unwrap()
                            .into_iter()
                            .find(|i| i.name == name || i.config_digest == name);
                        return match found {
                            Some(img) => {
                                let arch = img.platform.split('/').nth(1).unwrap_or("");
                                Ok(resp(
                                    200,
                                    serde_json::json!({"Id": img.config_digest, "Architecture": arch}).to_string().as_bytes(),
                                ))
                            }
                            None => Ok(resp(404, br#"{"message":"No such image"}"#)),
                        };
                    }
                    if method == "POST" && path.starts_with("/images/create?") {
                        let amd_layer = store.put_blob(b"v6-pulled-amd64-layer").unwrap();
                        let amd_cfg = store.put_blob(br#"{"architecture":"amd64","os":"linux"}"#).unwrap();
                        store
                            .put_image(kiri_image::Image {
                                name: "[::1]:5000/team/dev:1".to_owned(),
                                digest: "sha256:4444444444444444444444444444444444444444444444444444444444444444".to_owned(),
                                index_digest: None,
                                config_digest: amd_cfg,
                                layers: vec![kiri_image::Layer::new(
                                    amd_layer,
                                    21,
                                    "application/vnd.oci.image.layer.v1.tar".to_owned(),
                                )],
                                size: 21,
                                platform: "linux/amd64".to_owned(),
                                created: String::new(),
                                pulled_at: 0,
                                config: Default::default(),
                                mirror: None,
                            })
                            .unwrap();
                        return Ok(resp(200, b"{\"status\":\"ok\"}\n"));
                    }
                    if method == "POST" && path.contains("/tag?") {
                        let (prefix, query) = path.split_once("/tag?").unwrap();
                        let src = pct_decode(&prefix["/images/".len()..]);
                        let mut repo = String::new();
                        let mut tag = String::new();
                        for kv in query.split('&') {
                            if let Some((k, v)) = kv.split_once('=') {
                                match k {
                                    "repo" => repo = pct_decode(v),
                                    "tag" => tag = pct_decode(v),
                                    _ => {}
                                }
                            }
                        }
                        let found = store
                            .images()
                            .unwrap()
                            .into_iter()
                            .find(|i| i.name == src || i.config_digest == src);
                        return match found {
                            Some(img) => {
                                store.put_image(img.tagged(format!("{repo}:{tag}"))).unwrap();
                                Ok(resp(201, b""))
                            }
                            None => Ok(resp(404, br#"{"message":"No such image"}"#)),
                        };
                    }
                    if method == "DELETE" && path.starts_with("/images/") {
                        let name = pct_decode(&path["/images/".len()..]);
                        let _ = store.remove_image(&name).unwrap();
                        return Ok(resp(200, b"[]"));
                    }
                    panic!("unexpected v6 store call: {method} {path}");
                },
                |_| {},
            )
            .unwrap();
            assert!(pulled);
            assert_eq!(resolved, v6_port_full);
            assert_eq!(display_machine_image(&resolved), "[::1]:5000/team/dev:1");
            let imgs = store.images().unwrap();
            let restored = imgs.iter().find(|i| i.name == "[::1]:5000/team/dev:1").expect("user IPv6 tag must survive");
            assert_eq!(restored.config_digest, orig_cfg);
            assert!(store.blob_size(&orig_cfg).is_some());
            assert!(store.blob_size(&orig_layer).is_some());
            assert!(!imgs.iter().any(|i| i.name.starts_with("kiri-machine-distro/backup:")));
            let _ = std::fs::remove_dir_all(&tmp);
        }

        // Arch mismatch against a pre-existing user image pins a temporary backup tag before
        // pulling, restores the user's tag from that backup, and cleans up the backup tag.
        let ubuntu = parse_machine_image("ubuntu:24.04");
        let mut restore_calls = Vec::new();
        let mut raw_inspects = 0usize;
        let mut backup_tag_seen: Option<String> = None;
        let (amd_ref, amd_pulled) = ensure_machine_image_with(
            &ubuntu,
            Some("amd64"),
            |method, path, _| {
                restore_calls.push((method.to_owned(), path.to_owned()));
                if method == "POST" && path.starts_with("/images/sha256%3Auser-arm64/tag?repo=kiri-machine-distro%2Fbackup&tag=") {
                    let t = path.split("tag=").nth(1).unwrap().to_owned();
                    backup_tag_seen = Some(t);
                    return Ok(resp(201, b""));
                }
                if let Some(ref bt) = backup_tag_seen {
                    let enc_backup = percent_encode_image_ref(&format!("kiri-machine-distro/backup:{bt}"));
                    if method == "POST" && path == format!("/images/{enc_backup}/tag?repo=ubuntu&tag=24.04") {
                        return Ok(resp(201, b""));
                    }
                    if method == "DELETE" && path == format!("/images/{enc_backup}") {
                        return Ok(resp(200, b"[]"));
                    }
                }
                match (method, path) {
                    ("GET", "/images/kiri-machine-distro%2Farch%2Famd64%2Fr%2Fubuntu%3A24.04/json") => Ok(resp(404, br#"{"message":"No such image"}"#)),
                    ("GET", "/images/ubuntu%3A24.04/json") => {
                        raw_inspects += 1;
                        if raw_inspects == 1 {
                            Ok(resp(200, br#"{"Id":"sha256:user-arm64","Architecture":"arm64"}"#))
                        } else {
                            Ok(resp(200, br#"{"Id":"sha256:pulled-amd64","Architecture":"amd64"}"#))
                        }
                    }
                    ("POST", "/images/create?fromImage=ubuntu&tag=24.04&platform=linux%2Famd64") => Ok(resp(200, b"{\"status\":\"ok\"}\n")),
                    ("POST", "/images/sha256%3Apulled-amd64/tag?repo=kiri-machine-distro%2Farch%2Famd64%2Fr%2Fubuntu&tag=24.04") => Ok(resp(201, b"")),
                    other => panic!("unexpected call: {other:?}"),
                }
            },
            |_| {},
        )
        .unwrap();
        assert!(amd_pulled);
        assert_eq!(amd_ref, "kiri-machine-distro/arch/amd64/r/ubuntu:24.04");
        let bt = backup_tag_seen.expect("must pin user's original image under temporary backup tag before pull");
        let enc_bt = percent_encode_image_ref(&format!("kiri-machine-distro/backup:{bt}"));
        assert!(
            restore_calls.iter().any(|(m, p)| m == "POST" && p == &format!("/images/{enc_bt}/tag?repo=ubuntu&tag=24.04")),
            "must restore user's original tag from backup pin after foreign-arch pull: {restore_calls:?}"
        );
        assert!(
            restore_calls.iter().any(|(m, p)| m == "DELETE" && p == &format!("/images/{enc_bt}")),
            "must clean up temporary backup tag after restore: {restore_calls:?}"
        );
        assert!(
            !restore_calls.iter().any(|(m, p)| m == "DELETE" && p == "/images/ubuntu%3A24.04"),
            "must never delete user's tag: {restore_calls:?}"
        );

        // Real kiri_image::Store test: overwriting the user's only tag on a foreign-arch
        // pull must preserve the original image's config and layers without Store GC loss.
        {
            let tmp = std::env::temp_dir().join(format!("kiri-mach-store-{}", unique_tag_suffix()));
            let store = kiri_image::Store::open(&tmp).unwrap();
            let orig_layer = store.put_blob(b"user-arm64-layer-bytes").unwrap();
            let orig_cfg = store.put_blob(br#"{"architecture":"arm64","os":"linux"}"#).unwrap();
            let orig_img = kiri_image::Image {
                name: "ubuntu:24.04".to_owned(),
                digest: "sha256:1111111111111111111111111111111111111111111111111111111111111111".to_owned(),
                index_digest: None,
                config_digest: orig_cfg.clone(),
                layers: vec![kiri_image::Layer::new(
                    orig_layer.clone(),
                    22,
                    "application/vnd.oci.image.layer.v1.tar".to_owned(),
                )],
                size: 22,
                platform: "linux/arm64".to_owned(),
                created: String::new(),
                pulled_at: 0,
                config: Default::default(),
                mirror: None,
            };
            store.put_image(orig_img).unwrap();

            let pct_decode = |s: &str| -> String {
                let mut out = Vec::with_capacity(s.len());
                let b = s.as_bytes();
                let mut i = 0;
                while i < b.len() {
                    if b[i] == b'%' && i + 2 < b.len() {
                        if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                            out.push(v);
                            i += 3;
                            continue;
                        }
                    }
                    out.push(b[i]);
                    i += 1;
                }
                String::from_utf8(out).unwrap()
            };

            let (resolved, pulled) = ensure_machine_image_with(
                &ubuntu,
                Some("amd64"),
                |method, path, _| {
                    if method == "GET" && path.starts_with("/images/") && path.ends_with("/json") {
                        let name = pct_decode(&path["/images/".len()..path.len() - "/json".len()]);
                        let found = store
                            .images()
                            .unwrap()
                            .into_iter()
                            .find(|i| i.name == name || i.config_digest == name);
                        return match found {
                            Some(img) => {
                                let arch = img.platform.split('/').nth(1).unwrap_or("");
                                Ok(resp(
                                    200,
                                    serde_json::json!({"Id": img.config_digest, "Architecture": arch}).to_string().as_bytes(),
                                ))
                            }
                            None => Ok(resp(404, br#"{"message":"No such image"}"#)),
                        };
                    }
                    if method == "POST" && path == "/images/create?fromImage=ubuntu&tag=24.04&platform=linux%2Famd64" {
                        let amd_layer = store.put_blob(b"pulled-amd64-layer-bytes").unwrap();
                        let amd_cfg = store.put_blob(br#"{"architecture":"amd64","os":"linux"}"#).unwrap();
                        store
                            .put_image(kiri_image::Image {
                                name: "ubuntu:24.04".to_owned(),
                                digest: "sha256:2222222222222222222222222222222222222222222222222222222222222222".to_owned(),
                                index_digest: None,
                                config_digest: amd_cfg,
                                layers: vec![kiri_image::Layer::new(
                                    amd_layer,
                                    24,
                                    "application/vnd.oci.image.layer.v1.tar".to_owned(),
                                )],
                                size: 24,
                                platform: "linux/amd64".to_owned(),
                                created: String::new(),
                                pulled_at: 0,
                                config: Default::default(),
                                mirror: None,
                            })
                            .unwrap();
                        return Ok(resp(200, b"{\"status\":\"ok\"}\n"));
                    }
                    if method == "POST" && path.contains("/tag?") {
                        let (prefix, query) = path.split_once("/tag?").unwrap();
                        let src = pct_decode(&prefix["/images/".len()..]);
                        let mut repo = String::new();
                        let mut tag = String::new();
                        for kv in query.split('&') {
                            if let Some((k, v)) = kv.split_once('=') {
                                match k {
                                    "repo" => repo = pct_decode(v),
                                    "tag" => tag = pct_decode(v),
                                    _ => {}
                                }
                            }
                        }
                        let found = store
                            .images()
                            .unwrap()
                            .into_iter()
                            .find(|i| i.name == src || i.config_digest == src);
                        return match found {
                            Some(img) => {
                                store.put_image(img.tagged(format!("{repo}:{tag}"))).unwrap();
                                Ok(resp(201, b""))
                            }
                            None => Ok(resp(404, br#"{"message":"No such image"}"#)),
                        };
                    }
                    if method == "DELETE" && path.starts_with("/images/") {
                        let name = pct_decode(&path["/images/".len()..]);
                        let _ = store.remove_image(&name).unwrap();
                        return Ok(resp(200, b"[]"));
                    }
                    panic!("unexpected store call: {method} {path}");
                },
                |_| {},
            )
            .unwrap();
            assert!(pulled);
            assert_eq!(resolved, "kiri-machine-distro/arch/amd64/r/ubuntu:24.04");
            let imgs = store.images().unwrap();
            let restored = imgs.iter().find(|i| i.name == "ubuntu:24.04").expect("user tag must remain");
            assert_eq!(restored.config_digest, orig_cfg, "user tag must still point to original arm64 image");
            assert_eq!(restored.platform, "linux/arm64");
            assert!(store.blob_size(&orig_cfg).is_some(), "original config blob must survive pull");
            assert!(store.blob_size(&orig_layer).is_some(), "original layer blob must survive pull");
            let cached = imgs
                .iter()
                .find(|i| i.name == "kiri-machine-distro/arch/amd64/r/ubuntu:24.04")
                .expect("cached amd64 image must exist");
            assert_eq!(cached.platform, "linux/amd64");
            assert!(
                !imgs.iter().any(|i| i.name.starts_with("kiri-machine-distro/backup:")),
                "temporary backup tag must be cleaned up: {imgs:?}"
            );
            let _ = std::fs::remove_dir_all(&tmp);
        }

        // Cache-tag failure must STILL restore the user's original tag and return an error
        // instead of leaving the wrong architecture on the user's tag or booting it.
        {
            let mut backup_tag: Option<String> = None;
            let mut restored_ok = false;
            let mut backup_deleted = false;
            let mut inspects = 0usize;
            let err = ensure_machine_image_with(
                &ubuntu,
                Some("amd64"),
                |method, path, _| {
                    if method == "POST" && path.starts_with("/images/sha256%3Auser-arm64/tag?repo=kiri-machine-distro%2Fbackup&tag=") {
                        backup_tag = Some(path.split("tag=").nth(1).unwrap().to_owned());
                        return Ok(resp(201, b""));
                    }
                    if let Some(ref bt) = backup_tag {
                        let enc_b = percent_encode_image_ref(&format!("kiri-machine-distro/backup:{bt}"));
                        if method == "POST" && path == format!("/images/{enc_b}/tag?repo=ubuntu&tag=24.04") {
                            restored_ok = true;
                            return Ok(resp(201, b""));
                        }
                        if method == "DELETE" && path == format!("/images/{enc_b}") {
                            backup_deleted = true;
                            return Ok(resp(200, b"[]"));
                        }
                    }
                    match (method, path) {
                        ("GET", "/images/kiri-machine-distro%2Farch%2Famd64%2Fr%2Fubuntu%3A24.04/json") => Ok(resp(404, br#"{"message":"No such image"}"#)),
                        ("GET", "/images/ubuntu%3A24.04/json") => {
                            inspects += 1;
                            if inspects == 1 {
                                Ok(resp(200, br#"{"Id":"sha256:user-arm64","Architecture":"arm64"}"#))
                            } else {
                                Ok(resp(200, br#"{"Id":"sha256:pulled-amd64","Architecture":"amd64"}"#))
                            }
                        }
                        ("POST", "/images/create?fromImage=ubuntu&tag=24.04&platform=linux%2Famd64") => Ok(resp(200, b"{\"status\":\"ok\"}\n")),
                        ("POST", "/images/sha256%3Apulled-amd64/tag?repo=kiri-machine-distro%2Farch%2Famd64%2Fr%2Fubuntu&tag=24.04") => {
                            Ok(resp(500, br#"{"message":"disk full"}"#))
                        }
                        other => panic!("unexpected call: {other:?}"),
                    }
                },
                |_| {},
            )
            .unwrap_err();
            assert!(restored_ok, "must restore original tag even when cache tagging fails");
            assert!(backup_deleted, "must remove backup tag once restore succeeds");
            assert!(err.to_string().contains("failed to cache machine image"), "{err}");
        }

        // Failed restore must report the error and keep the temporary backup tag intact.
        {
            let mut backup_tag: Option<String> = None;
            let mut backup_deleted = false;
            let mut inspects = 0usize;
            let err = ensure_machine_image_with(
                &ubuntu,
                Some("amd64"),
                |method, path, _| {
                    if method == "POST" && path.starts_with("/images/sha256%3Auser-arm64/tag?repo=kiri-machine-distro%2Fbackup&tag=") {
                        backup_tag = Some(path.split("tag=").nth(1).unwrap().to_owned());
                        return Ok(resp(201, b""));
                    }
                    if let Some(ref bt) = backup_tag {
                        let enc_b = percent_encode_image_ref(&format!("kiri-machine-distro/backup:{bt}"));
                        if method == "POST" && path == format!("/images/{enc_b}/tag?repo=ubuntu&tag=24.04") {
                            return Ok(resp(500, br#"{"message":"restore boom"}"#));
                        }
                        if method == "DELETE" && path == format!("/images/{enc_b}") {
                            backup_deleted = true;
                            return Ok(resp(200, b"[]"));
                        }
                    }
                    match (method, path) {
                        ("GET", "/images/kiri-machine-distro%2Farch%2Famd64%2Fr%2Fubuntu%3A24.04/json") => Ok(resp(404, br#"{"message":"No such image"}"#)),
                        ("GET", "/images/ubuntu%3A24.04/json") => {
                            inspects += 1;
                            if inspects == 1 {
                                Ok(resp(200, br#"{"Id":"sha256:user-arm64","Architecture":"arm64"}"#))
                            } else {
                                Ok(resp(200, br#"{"Id":"sha256:pulled-amd64","Architecture":"amd64"}"#))
                            }
                        }
                        ("POST", "/images/create?fromImage=ubuntu&tag=24.04&platform=linux%2Famd64") => Ok(resp(200, b"{\"status\":\"ok\"}\n")),
                        ("POST", "/images/sha256%3Apulled-amd64/tag?repo=kiri-machine-distro%2Farch%2Famd64%2Fr%2Fubuntu&tag=24.04") => Ok(resp(201, b"")),
                        other => panic!("unexpected call: {other:?}"),
                    }
                },
                |_| {},
            )
            .unwrap_err();
            assert!(!backup_deleted, "must keep backup tag when restore fails");
            assert!(err.to_string().contains("backup kept at kiri-machine-distro/backup:"), "{err}");
        }

        // Failed post-pull inspection (`pulled_id = None`) must NOT blindly untag `source`.
        {
            let mut del_called = false;
            let mut inspects = 0usize;
            let (resolved, pulled) = ensure_machine_image_with(
                &image,
                None,
                |method, path, _| match (method, path) {
                    ("GET", "/images/ghcr.io%2Forg%2Fdevbox%3A1/json") => {
                        inspects += 1;
                        if inspects == 1 {
                            Ok(resp(404, br#"{"message":"No such image"}"#))
                        } else {
                            Ok(resp(500, br#"{"message":"transient inspect failure"}"#))
                        }
                    }
                    ("GET", "/images/kiri-machine-distro%2Fnative%2Fr%2Fghcr.io%2Forg%2Fdevbox%3A1/json") => Ok(resp(404, br#"{"message":"No such image"}"#)),
                    ("POST", "/images/create?fromImage=ghcr.io%2Forg%2Fdevbox&tag=1") => Ok(resp(200, b"{\"status\":\"ok\"}\n")),
                    ("POST", "/images/ghcr.io%2Forg%2Fdevbox%3A1/tag?repo=kiri-machine-distro%2Fnative%2Fr%2Fghcr.io%2Forg%2Fdevbox&tag=1") => Ok(resp(201, b"")),
                    ("DELETE", _) => {
                        del_called = true;
                        Ok(resp(200, b"[]"))
                    }
                    other => panic!("unexpected call: {other:?}"),
                },
                |_| {},
            )
            .unwrap();
            assert!(pulled);
            assert_eq!(resolved, "kiri-machine-distro/native/r/ghcr.io/org/devbox:1");
            assert!(!del_called, "must never untag source when post-pull inspect failed");
        }

        // Custom local images and internal machine-base images accept both arm64 and amd64
        // when arch is None (regardless of host CPU architecture), and missing internal
        // machine images never attempt a remote pull.
        for fixture_arch in ["arm64", "amd64"] {
            let local_custom = parse_machine_image("my-local-foreign:dev");
            let body = format!("{{\"Id\":\"sha256:local-{fixture_arch}\",\"Architecture\":\"{fixture_arch}\"}}").into_bytes();
            let (r, p) = ensure_machine_image_with(
                &local_custom,
                None,
                |method, path, _| match (method, path) {
                    ("GET", "/images/my-local-foreign%3Adev/json") => Ok(resp(200, &body)),
                    other => panic!("unexpected call for custom local {fixture_arch}: {other:?}"),
                },
                |_| panic!("must not pull local custom image"),
            )
            .unwrap();
            assert!(!p);
            assert_eq!(r, "my-local-foreign:dev");

            let internal_base = parse_machine_image("kiri-machine-base/dev:restore-1");
            let (rb, pb) = ensure_machine_image_with(
                &internal_base,
                None,
                |method, path, _| match (method, path) {
                    ("GET", "/images/kiri-machine-base%2Fdev%3Arestore-1/json") => Ok(resp(200, &body)),
                    other => panic!("unexpected call for internal base {fixture_arch}: {other:?}"),
                },
                |_| panic!("must not pull internal machine base"),
            )
            .unwrap();
            assert!(!pb);
            assert_eq!(rb, "kiri-machine-base/dev:restore-1");
        }
        let missing_internal = parse_machine_image("kiri-machine-base/dev:missing");
        let err = ensure_machine_image_with(
            &missing_internal,
            None,
            |method, path, _| match (method, path) {
                ("GET", "/images/kiri-machine-base%2Fdev%3Amissing/json") => Ok(resp(404, br#"{"message":"No such image"}"#)),
                other => panic!("must not pull missing internal machine image: {other:?}"),
            },
            |_| panic!("must not invoke on_pull for internal machine image"),
        )
        .unwrap_err();
        assert!(err.to_string().contains("not found locally"), "{err}");

        // Concurrent user retag before cleanup must prevent untagging the user's replacement image.
        let mut retag_calls = Vec::new();
        let mut retag_inspects = 0usize;
        let (retag_ref, _) = ensure_machine_image_with(
            &image,
            None,
            |method, path, _| {
                retag_calls.push((method.to_owned(), path.to_owned()));
                match (method, path) {
                    ("GET", "/images/ghcr.io%2Forg%2Fdevbox%3A1/json") => {
                        retag_inspects += 1;
                        match retag_inspects {
                            1 => Ok(resp(404, br#"{"message":"No such image"}"#)),
                            2 => Ok(resp(200, br#"{"Id":"sha256:pulled1"}"#)),
                            _ => Ok(resp(200, br#"{"Id":"sha256:user-replaced"}"#)),
                        }
                    }
                    ("GET", "/images/kiri-machine-distro%2Fnative%2Fr%2Fghcr.io%2Forg%2Fdevbox%3A1/json") => Ok(resp(404, br#"{"message":"No such image"}"#)),
                    ("POST", "/images/create?fromImage=ghcr.io%2Forg%2Fdevbox&tag=1") => Ok(resp(200, b"{\"status\":\"ok\"}\n")),
                    ("POST", "/images/sha256%3Apulled1/tag?repo=kiri-machine-distro%2Fnative%2Fr%2Fghcr.io%2Forg%2Fdevbox&tag=1") => Ok(resp(201, b"")),
                    other => panic!("unexpected call: {other:?}"),
                }
            },
            |_| {},
        )
        .unwrap();
        assert_eq!(retag_ref, "kiri-machine-distro/native/r/ghcr.io/org/devbox:1");
        assert!(!retag_calls.iter().any(|(m, _)| m == "DELETE"), "must not delete concurrently replaced user tag");

        // Concurrent machine create race: if tagging fails (404 because sibling untagged raw),
        // re-probing the cache ref succeeds cleanly instead of falling back to deleted raw tag.
        let mut race_cache_hits = 0usize;
        let (race_ref, _) = ensure_machine_image_with(
            &image,
            None,
            |method, path, _| match (method, path) {
                ("GET", "/images/ghcr.io%2Forg%2Fdevbox%3A1/json") => Ok(resp(404, br#"{"message":"No such image"}"#)),
                ("GET", "/images/kiri-machine-distro%2Fnative%2Fr%2Fghcr.io%2Forg%2Fdevbox%3A1/json") => {
                    race_cache_hits += 1;
                    if race_cache_hits == 1 {
                        Ok(resp(404, br#"{"message":"No such image"}"#))
                    } else {
                        Ok(resp(200, &host_arch_body))
                    }
                }
                ("POST", "/images/create?fromImage=ghcr.io%2Forg%2Fdevbox&tag=1") => Ok(resp(200, b"{\"status\":\"ok\"}\n")),
                ("POST", "/images/ghcr.io%2Forg%2Fdevbox%3A1/tag?repo=kiri-machine-distro%2Fnative%2Fr%2Fghcr.io%2Forg%2Fdevbox&tag=1") => {
                    Ok(resp(404, br#"{"message":"No such image"}"#))
                }
                other => panic!("unexpected call: {other:?}"),
            },
            |_| {},
        )
        .unwrap();
        assert_eq!(race_ref, "kiri-machine-distro/native/r/ghcr.io/org/devbox:1");

        let err = ensure_machine_image_with(
            &image,
            None,
            |method, _, _| match method {
                "GET" => Ok(resp(404, br#"{"message":"No such image"}"#)),
                "POST" => Ok(resp(200, b"{\"status\":\"Pulling\"}\n{\"error\":\"pull access denied for ghcr.io/org/devbox\"}\n")),
                _ => unreachable!(),
            },
            |_| {},
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "pull access denied for ghcr.io/org/devbox");

        let err = ensure_machine_image_with(
            &image,
            None,
            |method, _, _| match method {
                "GET" => Ok(resp(404, br#"{"message":"No such image"}"#)),
                "POST" => Ok(resp(400, br#"{"message":"invalid image reference"}"#)),
                _ => unreachable!(),
            },
            |_| {},
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "invalid image reference");

        let mut pull_called = false;
        let err = ensure_machine_image_with(
            &image,
            None,
            |method, _, _| {
                assert_eq!(method, "GET");
                Err(io::Error::new(io::ErrorKind::ConnectionRefused, "daemon gone"))
            },
            |_| pull_called = true,
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::ConnectionRefused);
        assert!(!pull_called);

        let err = ensure_machine_image_with(
            &image,
            None,
            |method, _, _| {
                assert_eq!(method, "GET");
                Ok(resp(500, br#"{"message":"image store unreadable"}"#))
            },
            |_| pull_called = true,
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "image store unreadable");
        assert!(!pull_called);
    }

    #[test]
    fn create_body_sets_systemd_limits_home_and_labels() {
        let mut opts = default_opts(true);
        opts.distro = Some("ubuntu".into());
        opts.home = HomeMode::Local;
        opts.folder = Some("/Volumes/T7/work".into());
        opts.cpus = Some(2.0);
        opts.memory_mb = Some(4096);
        opts.arch = Some("amd64".into());
        let sd = create_body_for("dev", "ubuntu:24.04", "alice", 1000, 1000, &opts);
        assert_eq!(sd["Image"], "ubuntu:24.04");
        assert_eq!(sd["Hostname"], "dev");
        assert_eq!(sd["Labels"][LABEL], "dev");
        assert_eq!(sd["Labels"][LABEL_DISTRO], "ubuntu");
        assert_eq!(sd["Labels"][LABEL_HOME], "local");
        assert_eq!(sd["Labels"][LABEL_FOLDER], "/Volumes/T7/work");
        assert_eq!(sd["Labels"][LABEL_SYSTEMD], "1");
        assert_eq!(sd["Labels"][LABEL_ARCH], "amd64");
        assert_eq!(sd["StopSignal"], "SIGRTMIN+3");
        assert_eq!(sd["Env"], json!(["container=docker"]));
        assert_eq!(sd["HostConfig"]["Privileged"], true);
        assert_eq!(sd["HostConfig"]["Tmpfs"], json!({"/run": "exec", "/run/lock": "", "/tmp": "exec"}));
        // Local home keeps $HOME on Kiri's disk while keeping only the current user's
        // host home reachable beside it (#976); extra folder uses strict HostConfig.Mounts.
        assert_eq!(sd["HostConfig"]["Binds"], json!([format!("{HOMES}/alice:{HOMES}/alice")]));
        assert_eq!(sd["HostConfig"]["Mounts"], json!([{"Type": "bind", "Source": "/Volumes/T7/work", "Target": "/mnt/work"}]));
        assert!(!looks_like_file("ubuntu"));
        assert!(!looks_like_file("ubuntu:24.04"));
        assert!(looks_like_file("./ubuntu.tar"));
        assert_eq!(sd["Entrypoint"], json!([]));
        assert_eq!(sd["User"], "0:0");
        assert_eq!(sd["HostConfig"]["CapAdd"], json!(["NET_ADMIN", "SYS_PTRACE"]));
        assert_eq!(sd["HostConfig"]["NanoCpus"], 2_000_000_000i64);
        assert_eq!(sd["HostConfig"]["Memory"], 4096u64 * 1024 * 1024);
        assert!(sd["Cmd"][2].as_str().unwrap().contains("/lib/systemd/systemd"));

        let plain = create_body_for("dev", "ubuntu:24.04", "alice", 1000, 1000, &default_opts(false));
        assert_eq!(plain["HostConfig"]["Binds"], json!([format!("{HOMES}/alice:{HOMES}/alice")]));
        assert!(plain["StopSignal"].is_null());
        assert!(plain["Env"].is_null());
        assert!(plain["HostConfig"]["Privileged"].is_null());
        assert!(plain["HostConfig"]["Tmpfs"].is_null());
        assert!(plain["HostConfig"]["NanoCpus"].is_null());
        assert!(plain["HostConfig"]["Memory"].is_null());
        assert!(plain["Cmd"][2].as_str().unwrap().contains("sleep 3600"));
    }

    #[test]
    fn parse_loaded_image_extracts_name_or_id() {
        assert_eq!(
            parse_loaded_image(b"{\"stream\":\"Loaded image: mybox:v1\\n\"}\n").as_deref(),
            Some("mybox:v1")
        );
        assert_eq!(
            parse_loaded_image(b"{\"stream\":\"Loaded image ID: sha256:abc\\n\"}\n").as_deref(),
            Some("sha256:abc")
        );
        assert_eq!(parse_loaded_image(b"{\"error\":\"bad tar\"}\n"), None);
    }

    #[test]
    fn init_keeps_an_image_user_with_the_uid_and_a_home_outside_homes() {
        let body = create_body_for("dev", "pmb:latest", "alice", 502, 20, &default_opts(false));
        let init = body["Cmd"][2].as_str().unwrap().to_owned();
        // Dynamic user/uid/gid/home/homes are passed as positional args, not interpolated.
        assert_eq!(body["Cmd"][3], "--");
        assert_eq!(body["Cmd"][4], "alice");
        assert_eq!(body["Cmd"][5], "502");
        assert_eq!(body["Cmd"][6], "20");
        assert!(init.contains(r#"oldhome=$(getent passwd "$uid" | cut -d: -f6 || true)"#), "{init}");
        assert!(init.contains(r#"case "$oldhome" in /|"$homes"|"$homes"/*) oldhome= ;; esac"#), "{init}");
        assert!(init.contains(r#"if [ "$forcehome" = "1" ] || [ -z "$old" ] || [ -z "$oldhome" ] || [ ! -d "$oldhome" ]; then"#), "{init}");
        assert!(init.contains(r#"printf '%s ALL=(ALL) NOPASSWD:ALL\n' "$final" > /etc/sudoers.d/kiri"#), "{init}");
        assert!(init.contains(r#"printf '%s\n' "${12:-ready}" > /run/kiri-ready"#), "{init}");
    }

    #[test]
    fn home_option_parses_host_local_and_folder_and_rejects_missing_values() {
        let s = |v: &[&str]| v.iter().map(|x| (*x).to_owned()).collect::<Vec<String>>();
        assert_eq!(parse_create_args(&s(&["create", "dev"])).unwrap().2.home, HomeMode::Host);
        assert_eq!(parse_create_args(&s(&["create", "dev", "--home", "host"])).unwrap().2.home, HomeMode::Host);
        assert_eq!(parse_create_args(&s(&["create", "dev", "--home", "local", "--systemd"])).unwrap().2.home, HomeMode::Local);
        assert_eq!(parse_create_args(&s(&["create", "dev", "--distro", "alpine", "--home=local"])).unwrap().2.home, HomeMode::Local);
        assert_eq!(parse_create_args(&s(&["create", "dev", "--home", "/srv/me"])).unwrap().2.home, HomeMode::Folder("/srv/me".into()));
        for args in [
            &["create", "dev", "--home"][..],
            &["create", "dev", "--home="],
            &["create", "dev", "--home", "--systemd"],
        ] {
            let e = parse_create_args(&s(args)).unwrap_err().to_string();
            assert!(e.contains("--home needs a value") && e.contains(USAGE), "{args:?}: {e}");
        }
    }

    #[test]
    fn init_gives_a_local_home_on_the_machines_disk() {
        let body = create_body_for("dev", "alpine:3.22", "al.ice", 1000, 1001, &local_opts());
        let init = body["Cmd"][2].as_str().unwrap();
        let home = if cfg!(target_os = "macos") { "/home/al.ice" } else { "/var/home/al.ice" };
        assert_eq!(local_home("al.ice"), home);
        assert!(!home.starts_with(&format!("{HOMES}/")), "not in the folder that is the host's");
        assert_eq!(body["Labels"][HOME_LABEL], "local");
        // Local home keeps only the current user's host home reachable beside it
        // (never all of HOMES for non-root); root binds HOMES.
        assert_eq!(body["HostConfig"]["Binds"], json!([format!("{HOMES}/al.ice:{HOMES}/al.ice")]));
        let root_local = create_body_for("dev", "alpine:3.22", "root", 0, 0, &local_opts());
        assert_eq!(root_local["HostConfig"]["Binds"], json!([format!("{HOMES}:{HOMES}")]));
        assert_eq!(body["Cmd"][7], home);
        assert_eq!(body["Cmd"][9], "1");
        // Symlink guard and atomic mktemp -d staging from /etc/skel.
        let sym_guard = init.find(r#"[ -L "$thome" ]"#).expect(init);
        let skel = init.find(r#"cp -a /etc/skel/. "$stage"/"#).expect(init);
        let owner = init.find(r#"chown -R "$uid:$gid" "$stage""#).expect(init);
        let place = init.find(r#"mv "$stage" "$thome""#).expect(init);
        assert!(sym_guard < skel && skel < owner && owner < place && place < init.find("/etc/sudoers.d").unwrap(), "{init}");
        assert_eq!(local_home("root"), "/root");
    }

    #[test]
    fn local_home_step_is_safe_to_run_again() {
        let body = create_body_for("dev", "alpine:3.22", "alice", 1000, 1000, &local_opts());
        let init = body["Cmd"][2].as_str().unwrap();
        let start = init.find("if [ \"$mklocal\" = \"1\" ]; then").expect("local home block");
        let end = init[start..].find("\nfinal=").expect("end of local home block") + start;
        let step = &init[start..end];

        let root = std::env::temp_dir().join(format!("kiri-machine-home-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("etc/skel")).unwrap();
        std::fs::write(root.join("etc/skel/.profile"), "from skel\n").unwrap();
        let at = root.to_str().unwrap();
        // SAFETY: getuid/getgid cannot fail.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        let home = root.join(local_home("alice").trim_start_matches('/'));
        let run_raw = |thome: &std::path::Path| {
            let patched = step
                .replace("/etc/skel", &format!("{at}/etc/skel"))
                .replace("/etc/.kiri-local-home-seeded", &format!("{at}/etc/.kiri-local-home-seeded"));
            let script = format!("set -e\nmklocal=1; uid={uid}; gid={gid}; thome=\"$1\"\n{patched}\necho done");
            Command::new("/bin/sh").args(["-c", &script, "--", thome.to_str().unwrap()]).output().unwrap()
        };
        let run_ok = |thome: &std::path::Path| {
            let out = run_raw(thome);
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            String::from_utf8_lossy(&out.stdout).into_owned()
        };
        // Fresh local home is created atomically from skel.
        assert_eq!(run_ok(&home), "done\n");
        assert_eq!(std::fs::read_to_string(home.join(".profile")).unwrap(), "from skel\n");
        // Next start keeps existing files untouched and does not resurrect deleted skel files.
        std::fs::remove_file(home.join(".profile")).unwrap();
        std::fs::write(home.join("work"), "kept").unwrap();
        assert_eq!(run_ok(&home), "done\n");
        assert!(!home.join(".profile").exists(), "deleted .profile must not be resurrected after initial seed");
        assert!(home.join("work").exists());
        // Pre-existing local home (e.g. from a nested extra mount) still seeds remaining skel files once.
        std::fs::remove_file(root.join("etc/.kiri-local-home-seeded")).unwrap();
        std::fs::write(root.join("etc/skel/.bashrc"), "bashrc from skel\n").unwrap();
        std::fs::write(home.join(".profile"), "mounted profile\n").unwrap();
        assert_eq!(run_ok(&home), "done\n");
        assert_eq!(std::fs::read_to_string(home.join(".profile")).unwrap(), "mounted profile\n");
        assert_eq!(std::fs::read_to_string(home.join(".bashrc")).unwrap(), "bashrc from skel\n");
        // Symlinked local home destination is refused.
        std::fs::remove_dir_all(&home).unwrap();
        let escape = root.join("escape");
        std::fs::create_dir_all(&escape).unwrap();
        std::os::unix::fs::symlink(&escape, &home).unwrap();
        let bad = run_raw(&home);
        assert!(!bad.status.success(), "symlinked local home must be refused");
        assert!(String::from_utf8_lossy(&bad.stderr).contains("refusing symlink"), "{}", String::from_utf8_lossy(&bad.stderr));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn systemd_init_survives_offline_sudo_install() {
        let init = create_body_for("dev", "ubuntu:24.04", "alice", 1000, 1000, &default_opts(true))["Cmd"][2]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(
            init.contains("zypper -n -q in sudo) >/dev/null 2>&1 || true"),
            "offline sudo install failure must not kill PID 1 under set -e: {init}"
        );
        assert!(
            !init.contains("could not install sudo in machine' >&2; exit 1"),
            "missing sudo offline must warn rather than aborting PID 1 before systemd: {init}"
        );
        assert!(
            init.contains("zypper -n -q in systemd) >/dev/null 2>&1 || true"),
            "offline systemd install failure must not short-circuit pre-installed systemd check: {init}"
        );
    }

    #[test]
    fn create_says_why_no_command_runs_in_the_machine() {
        let with = |result: fn() -> io::Result<(i64, String)>| {
            create_with(
                "devbox",
                "ubuntu",
                &default_opts(false),
                ("alice", 1000, 1000),
                |_, path, _| {
                    if path.contains("/logs?") {
                        Ok(resp(200, b""))
                    } else if path.starts_with("/containers/create") {
                        Ok(resp(200, br#"{"Id":"cid1"}"#))
                    } else {
                        Ok(resp(200, b"{}"))
                    }
                },
                |_, _| result(),
                |_| {},
            )
            .unwrap_err()
            .to_string()
        };
        assert_eq!(with(|| Ok((1, String::new()))), "machine devbox failed setup: the user alice could not be added to it (removed incomplete machine)");
        assert_eq!(
            with(|| Ok((126, "exec in c1: open the container's pid namespace: Permission denied (os error 13)\n".into()))),
            "machine devbox failed setup: the user alice could not be added to it: exec in c1: open the container's pid namespace: Permission denied (os error 13) (removed incomplete machine)"
        );
        assert_eq!(with(|| Err(io::Error::other("no such container"))), "machine devbox failed setup: no command could run in it: no such container (removed incomplete machine)");
    }

    #[test]
    fn parse_create_args_supports_equals_and_rejects_bad_flags() {
        let s = |v: &[&str]| v.iter().map(|x| (*x).to_owned()).collect::<Vec<String>>();
        let (n, pick, opts) = parse_create_args(&s(&["create", "dev", "--distro=alpine", "--home=local", "--systemd"])).unwrap();
        assert_eq!((n.as_str(), pick.as_str(), opts.systemd, opts.home), ("dev", "alpine", true, HomeMode::Local));
        let (n, pick, opts) = parse_create_args(&s(&["create", "--image=ghcr.io/org/box:1", "dev"])).unwrap();
        assert_eq!((n.as_str(), pick.as_str(), opts.home, opts.explicit_image), ("dev", "ghcr.io/org/box:1", HomeMode::Host, true));
        for (args, needle) in [
            (&["create", "dev", "--disto", "alpine"][..], "unknown option \"--disto\""),
            (&["create", "dev", "--hom", "local"], "unknown option \"--hom\""),
            (&["create", "dev", "--distro"], "--distro needs a value"),
            (&["create", "dev", "--distro="], "--distro needs a value"),
            (&["create", "dev", "--distro", "--systemd"], "--distro needs a value"),
            (&["create", "dev", "--distro", "gentoo"], "unknown distro \"gentoo\""),
            (&["create", "dev", "--image"], "--image needs a value"),
            (&["create", "dev", "--image="], "--image needs a value"),
            (&["create", "dev", "--distro", "alpine", "--image", "ubuntu:24.04"], "use either --distro or --image, not both"),
            (&["create", "dev", "extra"], "unexpected argument \"extra\""),
            (&["create", "--systemd"], "name a machine"),
        ] {
            let e = parse_create_args(&s(args)).unwrap_err().to_string();
            assert!(e.contains(needle), "{args:?}: {e}");
        }
        // Invalid flags fail before checking if the daemon is running.
        assert!(run(&s(&["create", "dev", "--disto", "alpine"])).unwrap_err().to_string().contains("unknown option \"--disto\""));
    }

    #[test]
    fn list_refuses_arguments_it_does_not_know() {
        let s = |v: &[&str]| v.iter().map(|x| (*x).to_owned()).collect::<Vec<String>>();
        for (args, extra) in [(&["list", "--jsn"][..], "--jsn"), (&["list", "dev"], "dev"), (&["ls", "--json", "dev"], "dev")] {
            let e = run(&s(args)).unwrap_err().to_string();
            assert!(e.starts_with(&format!("unexpected argument {extra:?}")), "{args:?}: {e}");
        }
    }

    #[test]
    fn create_with_cleans_up_orphan_container_on_start_or_setup_failure() {
        // 1. Start failure deletes the created container by its immutable ID.
        let mut calls = Vec::new();
        let err = create_with(
            "devbox",
            "ubuntu",
            &default_opts(false),
            ("alice", 1000, 1000),
            |method, path, _| {
                calls.push((method.to_owned(), path.to_owned()));
                match (method, path) {
                    ("GET", _) => Ok(resp(200, b"{}")),
                    ("POST", "/containers/create?name=machine-devbox") => Ok(resp(201, br#"{"Id":"immutable-c1"}"#)),
                    ("POST", "/containers/immutable-c1/start") => Ok(resp(500, br#"{"message":"start failed"}"#)),
                    ("DELETE", "/containers/immutable-c1?force=1&v=1") => Ok(resp(204, b"")),
                    other => panic!("unexpected call: {other:?}"),
                }
            },
            |_, _| panic!("exec must not be called when start fails"),
            |_| {},
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "start failed (removed incomplete machine)");
        assert!(calls.contains(&("DELETE".to_owned(), "/containers/immutable-c1?force=1&v=1".to_owned())), "{calls:?}");

        // 2. Setup wait failure collects container logs and deletes by immutable ID,
        //    reporting any cleanup failure explicitly.
        let mut calls = Vec::new();
        let err = create_with(
            "devbox",
            "ubuntu",
            &default_opts(false),
            ("alice", 1000, 1000),
            |method, path, _| {
                calls.push((method.to_owned(), path.to_owned()));
                match (method, path) {
                    ("POST", "/containers/create?name=machine-devbox") => Ok(resp(201, br#"{"Id":"immutable-c2"}"#)),
                    ("GET", p) if p.contains("/logs?") => Ok(resp(200, b"init stderr line\n")),
                    ("DELETE", "/containers/immutable-c2?force=1&v=1") => Ok(resp(500, br#"{"message":"busy"}"#)),
                    _ => Ok(resp(200, b"{}")),
                }
            },
            |cid, _| {
                assert_eq!(cid, "immutable-c2");
                Ok((1, "timed out".into()))
            },
            |_| {},
        )
        .unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err}");
        assert!(err.to_string().contains("init stderr line"), "{err}");
        assert!(err.to_string().contains("failed to remove incomplete machine: busy"), "{err}");
        assert!(calls.contains(&("DELETE".to_owned(), "/containers/immutable-c2?force=1&v=1".to_owned())), "{calls:?}");
    }

    #[test]
    fn shell_quoting_protects_special_usernames_and_paths() {
        assert_eq!(sh_quote("al.ice"), "al.ice");
        assert_eq!(sh_quote("john doe"), "'john doe'");
        assert_eq!(sh_quote("a'b;id"), r"'a'\''b;id'");
        let probe = shell_probe_script("o'neil;id", 1000, Some(std::path::Path::new("/Users/o'neil/my dir")));
        assert!(probe.contains(r"getent passwd 'o'\''neil;id' || getent passwd 1000"));
        assert!(probe.contains(r"[ -d '/Users/o'\''neil/my dir' ]"));
        // Dangerous usernames are rejected before container creation.
        assert!(validate_username("../root").is_err());
        assert!(validate_username("a:b").is_err());
        assert!(validate_username("-dash").is_err());
        assert!(validate_username("al.ice").is_ok());
    }

    #[test]
    fn shell_exec_args_passes_user_and_logname() {
        let args = shell_exec_args(false, "alice", "/home/alice", "/home/alice/src", false, false, "cid123", &["id"]);
        assert!(args.windows(2).any(|w| w == ["-u", "alice"]), "{args:?}");
        assert!(args.windows(2).any(|w| w == ["-e", "HOME=/home/alice"]), "{args:?}");
        assert!(args.windows(2).any(|w| w == ["-e", "USER=alice"]), "{args:?}");
        assert!(args.windows(2).any(|w| w == ["-e", "LOGNAME=alice"]), "{args:?}");
        assert!(args.windows(2).any(|w| w == ["-w", "/home/alice/src"]), "{args:?}");
        assert!(!args.iter().any(|a| a.starts_with("SSH_AUTH_SOCK=")), "ssh-agent must stay off by default: {args:?}");
        assert!(!args.iter().any(|a| a.starts_with("BROWSER=")), "host-bridge BROWSER must stay off by default: {args:?}");
        assert!(args.contains(&"cid123".to_owned()), "{args:?}");

        let with_agent = shell_exec_args(true, "alice", "/home/alice", "/home/alice/src", true, true, "cid123", &["ssh-add", "-l"]);
        assert!(with_agent.windows(2).any(|w| w == ["-e", "SSH_AUTH_SOCK=/run/host-services/ssh-auth.sock"]), "{with_agent:?}");
        assert!(with_agent.windows(2).any(|w| w == ["-e", "BROWSER=/usr/local/bin/kiri-open"]), "{with_agent:?}");
    }

    #[test]
    fn machine_state_and_lifecycle_return_clear_errors() {
        let labeled_running = br#"{"Id":"cid123","State":{"Running":true},"Config":{"Labels":{"dev.kiri.machine":"dev","dev.kiri.machine.home":"local"}}}"#;
        let labeled_stopped = br#"{"Id":"cid123","State":{"Running":false},"Config":{"Labels":{"dev.kiri.machine":"dev"}}}"#;
        let labeled_no_id = br#"{"State":{"Running":true},"Config":{"Labels":{"dev.kiri.machine":"dev"}}}"#;
        let unlabeled = br#"{"Id":"cid123","State":{"Running":true},"Config":{"Labels":{}}}"#;

        assert_eq!(
            ensure_machine_running_with("ghost", |_, _, _| Ok(resp(404, br#"{"message":"No such container"}"#))).unwrap_err().to_string(),
            "no such machine: ghost"
        );
        assert_eq!(
            ensure_machine_running_with("dev", |_, _, _| Ok(resp(200, unlabeled))).unwrap_err().to_string(),
            "no such machine: dev"
        );
        assert!(
            ensure_machine_running_with("dev", |_, _, _| Ok(resp(200, labeled_no_id)))
                .unwrap_err()
                .to_string()
                .contains("missing container id")
        );
        assert_eq!(
            ensure_machine_running_with("dev", |_, _, _| Ok(resp(200, labeled_stopped))).unwrap_err().to_string(),
            "machine dev is stopped: run `kiri machine start dev`"
        );
        assert_eq!(
            ensure_machine_running_with("dev", |_, _, _| Ok(resp(200, labeled_running))).unwrap(),
            ("cid123".to_owned(), HomeMode::Local, false, false)
        );
        let labeled_with_agent = br#"{"Id":"cid123","State":{"Running":true},"Config":{"Labels":{"dev.kiri.machine":"dev","dev.kiri.machine.home":"local","dev.kiri.machine.ssh_agent":"1","dev.kiri.machine.host_bridge":"1"}}}"#;
        assert_eq!(
            ensure_machine_running_with("dev", |_, _, _| Ok(resp(200, labeled_with_agent))).unwrap(),
            ("cid123".to_owned(), HomeMode::Local, true, true)
        );
        assert_eq!(
            lifecycle_with("start", "ghost", |_, _, _| Ok(resp(404, br#"{"message":"No such container"}"#))).unwrap_err().to_string(),
            "no such machine: ghost"
        );
        assert_eq!(
            lifecycle_with("stop", "../escape", |_, _, _| panic!("invalid name must fail before request")).unwrap_err().to_string(),
            "a machine name is letters, digits and dashes"
        );
        let mut stop_path = String::new();
        lifecycle_with("stop", "dev", |m, p, _| {
            if m == "GET" {
                Ok(resp(200, labeled_running))
            } else {
                stop_path = p.to_owned();
                Ok(resp(304, b""))
            }
        })
        .unwrap();
        assert_eq!(stop_path, "/containers/cid123/stop", "lifecycle must act on immutable container ID");
        let mut delete_calls = Vec::new();
        delete_with("dev", |m, p, _| {
            delete_calls.push((m.to_owned(), p.to_owned()));
            if m == "GET" {
                Ok(resp(200, labeled_running))
            } else {
                Ok(resp(204, b""))
            }
        })
        .unwrap();
        assert_eq!(
            delete_calls,
            vec![
                ("GET".to_owned(), "/containers/machine-dev/json".to_owned()),
                ("POST".to_owned(), "/containers/cid123/stop".to_owned()),
                ("DELETE".to_owned(), "/containers/cid123?v=1".to_owned()),
            ],
            "delete must stop then delete by immutable container ID"
        );
        assert_eq!(
            delete_with("dev", |_, _, _| Ok(resp(200, unlabeled))).unwrap_err().to_string(),
            "no such machine: dev"
        );
        assert_eq!(
            delete_with("ghost", |_, _, _| Ok(resp(404, br#"{"message":"No such container"}"#))).unwrap_err().to_string(),
            "no such machine: ghost"
        );
    }

    #[test]
    fn delete_with_stops_before_deleting_and_aborts_on_stop_error() {
        let labeled_running = br#"{"Id":"cid123","Config":{"Labels":{"dev.kiri.machine":"dev"}},"State":{"Running":true}}"#;
        let labeled_stopped = br#"{"Id":"cid456","Config":{"Labels":{"dev.kiri.machine":"idle"}},"State":{"Running":false}}"#;

        // 1. Already-stopped machine: 304 from stop proceeds to DELETE without force=1.
        let mut calls = Vec::new();
        delete_with("idle", |m, p, _| {
            calls.push((m.to_owned(), p.to_owned()));
            match (m, p) {
                ("GET", "/containers/machine-idle/json") => Ok(resp(200, labeled_stopped)),
                ("POST", "/containers/cid456/stop") => Ok(resp(304, b"")),
                ("DELETE", "/containers/cid456?v=1") => Ok(resp(204, b"")),
                other => panic!("unexpected call: {other:?}"),
            }
        })
        .unwrap();
        assert_eq!(calls.len(), 3, "{calls:?}");

        // 2. Stop failure aborts delete without sending DELETE.
        let mut calls = Vec::new();
        let err = delete_with("dev", |m, p, _| {
            calls.push((m.to_owned(), p.to_owned()));
            match (m, p) {
                ("GET", "/containers/machine-dev/json") => Ok(resp(200, labeled_running)),
                ("POST", "/containers/cid123/stop") => Ok(resp(500, br#"{"message":"stop timed out"}"#)),
                other => panic!("must not delete after stop error: {other:?}"),
            }
        })
        .unwrap_err();
        assert_eq!(err.to_string(), "stop timed out");
        assert_eq!(calls.len(), 2, "{calls:?}");

        // 3. Concurrent removal during stop returns machine-level 404 without DELETE.
        let err = delete_with("dev", |m, p, _| match (m, p) {
            ("GET", "/containers/machine-dev/json") => Ok(resp(200, labeled_running)),
            ("POST", "/containers/cid123/stop") => Ok(resp(404, br#"{"message":"No such container"}"#)),
            other => panic!("must not delete after 404 on stop: {other:?}"),
        })
        .unwrap_err();
        assert_eq!(err.to_string(), "no such machine: dev");
    }

    #[test]
    fn shell_probe_falls_back_to_home_when_cwd_missing_in_machine() {
        use std::path::Path;
        let host = format!("{HOMES}/alice");
        let proj = format!("{HOMES}/alice/link-to-nowhere");
        let local = local_home("alice");
        let passwd = format!("alice:x:502:20::{host}:/bin/bash");
        // Directory exists inside machine: keep cwd.
        let with_dir = format!("{passwd}\n{CWD_OK_MARKER}\n");
        assert_eq!(shell_user_from_probe(&with_dir, "alice", Some(Path::new(&proj))), ("alice".into(), host.clone(), proj.clone()));
        // Directory missing inside machine: fall back cleanly to home.
        assert_eq!(shell_user_from_probe(&passwd, "alice", Some(Path::new(&proj))), ("alice".into(), host.clone(), host.clone()));
        // Failed probe on a `--home local` machine falls back to local_home, never host home.
        assert_eq!(
            shell_user_from_probe_for("", "alice", Some(Path::new(&host)), &HomeMode::Local),
            ("alice".into(), local.clone(), local)
        );
    }

    #[test]
    fn create_with_waits_for_the_sudoers_line_and_its_user() {
        let mut waited = String::new();
        let mut exec_target = String::new();
        let (_, cid) = create_with(
            "devbox",
            "ubuntu",
            &default_opts(false),
            ("alice", 1000, 1000),
            |method, path, _| {
                if method == "POST" && path.starts_with("/containers/create") {
                    Ok(resp(201, br#"{"Id":"0123456789abcdef"}"#))
                } else {
                    Ok(resp(200, b"{}"))
                }
            },
            |target, cmd| {
                exec_target = target.to_owned();
                waited = cmd.join(" ");
                Ok((0, String::new()))
            },
            |_| {},
        )
        .unwrap();
        assert_eq!(cid, "0123456789abcdef");
        assert_eq!(exec_target, "0123456789abcdef");
        assert!(waited.contains(r#"[ -s /etc/sudoers.d/kiri ] && id -u "$(cut -d' ' -f1 /etc/sudoers.d/kiri)""#), "{waited}");
    }

    #[test]
    fn shell_user_runs_as_whoever_the_machine_has_with_its_home() {
        use std::path::Path;
        let host = format!("{HOMES}/alice");
        let proj = format!("{HOMES}/alice/src");
        let made = format!("alice:x:502:20::{host}:/bin/bash\r\n");
        assert_eq!(shell_user(&made, "alice", Some(Path::new(&proj))), ("alice".into(), host.clone(), proj.clone()));
        assert_eq!(shell_user(&made, "alice", Some(Path::new(&host))), ("alice".into(), host.clone(), host.clone()));
        assert_eq!(shell_user(&made, "alice", Some(Path::new("/opt"))), ("alice".into(), host.clone(), host.clone()));
        let kept = "dev:x:502:502::/home/dev:/bin/sh\r\n";
        assert_eq!(shell_user(kept, "alice", Some(Path::new(&host))), ("dev".into(), "/home/dev".into(), "/home/dev".into()));
        assert_eq!(shell_user(kept, "alice", Some(Path::new(&proj))), ("dev".into(), "/home/dev".into(), proj.clone()));
        assert_eq!(shell_user(kept, "alice", None), ("dev".into(), "/home/dev".into(), "/home/dev".into()));
        // A home on the machine's disk (`--home local`), the same way.
        let local = local_home("alice");
        let made = format!("alice:x:502:20::{local}:/bin/sh\r\n");
        assert_eq!(shell_user(&made, "alice", Some(Path::new(&host))), ("alice".into(), local.clone(), local.clone()));
        assert_eq!(shell_user(&made, "alice", Some(Path::new(&proj))), ("alice".into(), local.clone(), proj.clone()));
        // Nothing read (a stopped machine) or nonsense: the host user, as made.
        for bad in ["", "garbage", "x:x:1:1::relative:/bin/sh", ":x:1:1::/h:/bin/sh"] {
            assert_eq!(shell_user(bad, "alice", None), ("alice".into(), host.clone(), host.clone()), "{bad:?}");
        }
        assert_eq!(shell_user("root:x:0:0:root:/root:/bin/sh", "root", None), ("root".into(), "/root".into(), "/root".into()));
        assert_eq!(parse_shell_probe("alice:x:502:20::/home/alice:/bin/sh\n__KIRI_CWD__=1\n"), ("alice:x:502:20::/home/alice:/bin/sh", true));
        assert_eq!(parse_shell_probe("alice:x:502:20::/home/alice:/bin/sh\n__KIRI_CWD__=0\n"), ("alice:x:502:20::/home/alice:/bin/sh", false));
        assert_eq!(parse_shell_probe("__KIRI_CWD__=0\n"), ("", false));
    }

    #[test]
    fn create_with_rejects_invalid_names_before_talking_to_daemon() {
        for bad in ["", "-leading", "bad_name!", "with space"] {
            let err = create_with(
                bad,
                "ubuntu",
                &default_opts(false),
                ("alice", 1000, 1000),
                |_, _, _| panic!("daemon must not be called for invalid name {bad:?}"),
                |_, _| panic!("exec must not be called"),
                |_| panic!("pull must not be called"),
            )
            .unwrap_err();
            assert_eq!(err.to_string(), "a machine name is letters, digits and dashes");
        }
    }

    #[test]
    fn rust_recipe_avoids_host_cargo_and_rocky_curl_conflict() {
        let (_, script) = super::recipe_script("rust", "alice").expect("rust recipe");
        assert!(script.contains("CARGO_HOME=/opt/kiri-rust/cargo"), "{script}");
        assert!(script.contains(r#"export PATH="/opt/kiri-rust/cargo/bin:$PATH:$HOME/.cargo/bin""#), "{script}");
        assert!(script.contains("command -v curl >/dev/null 2>&1 || pkgs="), "{script}");
        assert!(!script.contains("su -"), "{script}");
    }

    #[test]
    fn wants_help_stops_at_double_dash_for_shell_commands() {
        let s = |v: &[&str]| v.iter().map(|x| (*x).to_owned()).collect::<Vec<String>>();
        assert!(super::wants_help(&s(&["--help"])));
        assert!(super::wants_help(&s(&["-h"])));
        assert!(super::wants_help(&s(&["help"])));
        assert!(super::wants_help(&s(&["create", "--help"])));
        assert!(super::wants_help(&s(&["shell", "--help"])));
        assert!(super::wants_help(&s(&["shell", "dev", "-h"])));
        assert!(!super::wants_help(&s(&["shell", "dev", "--", "ls", "--help"])));
        assert!(!super::wants_help(&s(&["shell", "dev", "--", "-h"])));
        assert!(!super::wants_help(&s(&[])));
    }

    #[test]
    fn list_json_has_each_machines_name_image_and_state() {
        let rows = json!([{"Labels": {(super::LABEL): "dev"}, "Image": "ubuntu:24.04", "State": "running", "Status": "Up 2 hours"}]);
        assert_eq!(super::list_json(&rows), json!([{"name": "dev", "image": "ubuntu:24.04", "state": "running", "status": "Up 2 hours"}]));
        assert_eq!(super::list_json(&json!([])), json!([]));
    }

    #[test]
    fn resolve_machine_id_requires_valid_name_and_matching_machine_label() {
        let valid_id = "a".repeat(64);
        let id = super::resolve_machine_id_with("dev", |method, path, _| {
            assert_eq!(method, "GET");
            assert_eq!(path, "/containers/machine-dev/json");
            Ok(resp(200, json!({"Id": valid_id, "Config": {"Labels": {(super::LABEL): "dev"}}}).to_string().as_bytes()))
        })
        .unwrap();
        assert_eq!(id, valid_id);

        // Ordinary container named `machine-db` without `dev.kiri.machine` label must be rejected.
        let err = super::resolve_machine_id_with("db", |_, _, _| {
            Ok(resp(200, json!({"Id": "b".repeat(64), "Config": {"Labels": {}}}).to_string().as_bytes()))
        })
        .unwrap_err();
        assert!(err.to_string().contains("not a Kiri machine"), "{err}");

        // Invalid names / path traversal must be rejected before touching daemon.
        for bad in ["", "../images/prune", "bad_name", "-flag"] {
            assert!(
                super::resolve_machine_id_with(bad, |_, _, _| panic!("daemon must not be called for {bad:?}")).is_err()
            );
        }
    }

    #[test]
    fn render_ssh_config_uses_literal_hosts_no_percent_tokens_and_hardened_options() {
        let cfg = super::render_ssh_config_for(
            &[
                SshMachineEntry { name: "dev".into(), user: "alice".into(), forward_agent: false },
                SshMachineEntry { name: "custom".into(), user: "ubuntu".into(), forward_agent: true },
            ],
            std::path::Path::new("/Applications/Kiri $(id) 100%.app/Contents/MacOS/kiri"),
            std::path::Path::new("/Users/alice/.kiri/ssh/id_ed25519"),
            false,
        )
        .unwrap();
        assert!(!cfg.contains("*.kiri-machine"), "wildcard host must not be emitted: {cfg}");
        assert!(!cfg.contains("%n"), "%n must not be passed to shell: {cfg}");
        assert!(!cfg.contains("%h") && !cfg.contains("%r"), "no ssh percent tokens: {cfg}");
        assert!(cfg.contains("Host dev.kiri-machine\n    User alice\n"), "{cfg}");
        assert!(cfg.contains("Host custom.kiri-machine\n    User ubuntu\n"), "{cfg}");
        // Only the opted-in machine gets ForwardAgent yes; sibling machines keep ForwardAgent no.
        let dev_block = cfg.split("Host custom.kiri-machine").next().unwrap();
        let custom_block = cfg.split("Host custom.kiri-machine").nth(1).unwrap();
        assert!(dev_block.contains("ForwardAgent no\n"), "{dev_block}");
        assert!(!dev_block.contains("ForwardAgent yes\n"), "{dev_block}");
        assert!(custom_block.contains("ForwardAgent yes\n"), "{custom_block}");
        assert!(!custom_block.contains("ForwardAgent no\n"), "{custom_block}");
        assert!(cfg.contains("ForwardX11 no\n"), "{cfg}");
        assert!(cfg.contains("'/Applications/Kiri $(id) 100%%.app/Contents/MacOS/kiri' machine ssh-proxy dev.kiri-machine"), "{cfg}");
    }

    #[test]
    fn mount_docker_ssh_agent_and_code_flags_enforce_opt_in_and_validation() {
        let s = |v: &[&str]| v.iter().map(|x| (*x).to_owned()).collect::<Vec<String>>();

        // 1. parse_mount_spec handles Unix paths, colons in host paths, relative dirs, Windows drives,
        // extended-length paths, ro/rw modes, and rejects unsafe sources/targets.
        let m1 = parse_mount_spec("/tmp/proj:/workspace:ro").unwrap();
        assert_eq!(m1, ExtraMount { source: "/tmp/proj".into(), target: "/workspace".into(), read_only: true });
        let m2 = parse_mount_spec(r"C:\Users\ada\repo:/work/repo:rw").unwrap();
        assert_eq!(m2, ExtraMount { source: r"C:\Users\ada\repo".into(), target: "/work/repo".into(), read_only: false });
        let m3 = parse_mount_spec("/data/cache:/cache/").unwrap();
        assert_eq!(m3, ExtraMount { source: "/data/cache".into(), target: "/cache".into(), read_only: false });
        let m4 = parse_mount_spec("/tmp/project:2026:/workspace:ro").unwrap();
        assert_eq!(m4, ExtraMount { source: "/tmp/project:2026".into(), target: "/workspace".into(), read_only: true });
        let m5 = parse_mount_spec("p:/workspace:ro").unwrap();
        assert_eq!(m5, ExtraMount { source: "p".into(), target: "/workspace".into(), read_only: true });
        let m6 = parse_mount_spec(r"\\?\C:\work:/workspace:ro").unwrap();
        assert_eq!(m6, ExtraMount { source: r"\\?\C:\work".into(), target: "/workspace".into(), read_only: true });

        for bad in [
            "",
            "/tmp/only-host",
            ":/workspace",
            "/:/mnt/root",
            "//:/mnt/root",
            "/.:/mnt/root",
            r"C:\:/workspace",
            r"\\?\C:\:/workspace",
            r"C:\Users:/workspace",
            "/tmp/a:relative/path",
            "/tmp/a:/work/../etc",
            "/tmp/a:/",
            "/tmp/a:/proc",
            "/tmp/a:/proc/1",
            "/tmp/a:/sys/fs",
            "/tmp/a:/dev/shm",
            "/tmp/a:/run",
            "/tmp/a:/run/kiri-ssh",
            "/tmp/a:/var/run",
            "/tmp/a:/var/run/docker.sock",
            "/tmp/a:/var/run/host-services/ssh-auth.sock",
            "/tmp/a:/run/host-services/ssh-auth.sock",
            "/tmp/a:/etc",
            "/tmp/a:/work:exec",
            "/x:/y:ro:ro",
        ] {
            assert!(parse_mount_spec(bad).is_err(), "must reject bad mount spec {bad:?}");
        }

        // WSL drive roots are forbidden when running under WSL.
        assert!(is_forbidden_host_source("/mnt/c", true));
        assert!(is_forbidden_host_source("/mnt/c/", true));
        assert!(is_forbidden_host_source("/mnt/c/Users", true));
        assert!(!is_forbidden_host_source("/mnt/c/Users/ada/work", true));

        // Duplicate targets, home / implicit host-home / --folder collisions, and /tmp with --systemd are refused.
        assert!(validate_extra_mounts(&[m1.clone(), m1.clone()], &["/home/ada"], false).is_err());
        assert!(validate_extra_mounts(&[ExtraMount { source: "/tmp/a".into(), target: "/home/ada".into(), read_only: false }], &["/home/ada"], false).is_err());
        assert!(validate_extra_mounts(&[ExtraMount { source: "/tmp/a".into(), target: "/Users/ada".into(), read_only: false }], &["/home/ada", "/Users/ada"], false).is_err());
        assert!(validate_extra_mounts(&[ExtraMount { source: "/tmp/a".into(), target: "/mnt/work".into(), read_only: false }], &["/home/ada", "/mnt/work"], false).is_err());
        assert!(validate_extra_mounts(&[ExtraMount { source: "/tmp/a".into(), target: "/tmp".into(), read_only: false }], &["/home/ada"], true).is_err());
        assert!(validate_extra_mounts(&[ExtraMount { source: "/tmp/a".into(), target: "/tmp".into(), read_only: false }], &["/home/ada"], false).is_ok());

        // 2. Default create does NOT mount docker.sock or ssh-auth.sock.
        let plain = create_body_for("plain", "ubuntu:24.04", "ada", 501, 20, &default_opts(false));
        let plain_binds = plain["HostConfig"]["Binds"].as_array().unwrap();
        assert!(!plain_binds.iter().any(|b| b.as_str().is_some_and(|s| s.contains("docker.sock"))), "{plain_binds:?}");
        assert!(!plain_binds.iter().any(|b| b.as_str().is_some_and(|s| s.contains("ssh-auth.sock"))), "{plain_binds:?}");
        assert!(plain["Labels"].get(LABEL_DOCKER).is_none());
        assert!(plain["Labels"].get(LABEL_SSH_AGENT).is_none());
        assert!(plain["Labels"].get(LABEL_MOUNTS).is_none());

        // 3. Opt-in --mount (repeatable), --docker, and --ssh-agent wire binds, mounts, labels, and init args.
        let (name, _, opts) = parse_create_args(&s(&[
            "create",
            "work",
            "--home",
            "local",
            "--mount",
            "/tmp/src:/workspace",
            "--mount=/tmp/ro:/data:ro",
            "--docker",
            "--ssh-agent",
        ]))
        .unwrap();
        assert_eq!(name, "work");
        assert!(opts.docker);
        assert!(opts.ssh_agent);
        assert_eq!(opts.mounts.len(), 2);

        let body = create_body_for("work", "ubuntu:24.04", "ada", 501, 20, &opts);
        let binds = body["HostConfig"]["Binds"].as_array().unwrap();
        assert!(binds.iter().any(|b| b.as_str().is_some_and(|s| s.ends_with(":/var/run/docker.sock"))), "{binds:?}");
        assert!(binds.iter().any(|b| b.as_str() == Some("/run/host-services/ssh-auth.sock:/run/host-services/ssh-auth.sock")), "{binds:?}");
        assert_eq!(body["Labels"][LABEL_DOCKER], "1");
        assert_eq!(body["Labels"][LABEL_SSH_AGENT], "1");
        let persisted_mounts: serde_json::Value = serde_json::from_str(body["Labels"][LABEL_MOUNTS].as_str().unwrap()).unwrap();
        assert_eq!(persisted_mounts.as_array().unwrap().len(), 2);
        assert_eq!(persisted_mounts[1]["ro"], true);
        let hc_mounts = body["HostConfig"]["Mounts"].as_array().unwrap();
        assert_eq!(hc_mounts.len(), 2);
        assert_eq!(hc_mounts[0]["Target"], "/workspace");
        assert!(hc_mounts[0].get("ReadOnly").is_none());
        assert_eq!(hc_mounts[1]["Target"], "/data");
        assert_eq!(hc_mounts[1]["ReadOnly"], true);
        let cmd = body["Cmd"].as_array().unwrap();
        assert_eq!(cmd[cmd.len() - 3], "1", "wantdocker positional arg");
        assert_eq!(cmd[cmd.len() - 2], "1", "wantsshagent positional arg");
        assert_eq!(cmd[cmd.len() - 1], "0", "wanthostbridge positional arg");

        // 4. `kiri machine code` arg parsing, guest path validation, editor launch args, and Zed URI safety.
        let (cn, cp, ce) = parse_code_args(&s(&["code", "dev"])).unwrap();
        assert_eq!((cn, cp, ce), ("dev".into(), None, EditorKind::Code));
        let (cn, cp, ce) = parse_code_args(&s(&["code", "dev", "/workspace/app", "--editor", "cursor"])).unwrap();
        assert_eq!((cn, cp, ce), ("dev".into(), Some("/workspace/app".into()), EditorKind::Cursor));
        let (cn, cp, ce) = parse_code_args(&s(&["code", "dev", "--editor=zed", "/home/ada/my project"])).unwrap();
        assert_eq!((cn, cp, ce), ("dev".into(), Some("/home/ada/my project".into()), EditorKind::Zed));
        assert!(parse_code_args(&s(&["code", "dev", "relative/path"])).is_err());
        assert!(parse_code_args(&s(&["code", "dev", "--editor", "vim"])).is_err());

        assert_eq!(
            editor_launch_args(EditorKind::Code, "dev", "ada", "/home/ada/app").unwrap(),
            vec!["--remote", "ssh-remote+dev.kiri-machine", "/home/ada/app"]
        );
        assert_eq!(
            editor_launch_args(EditorKind::Cursor, "dev", "ada", "/workspace").unwrap(),
            vec!["--remote", "ssh-remote+dev.kiri-machine", "/workspace"]
        );
        assert_eq!(
            editor_launch_args(EditorKind::Windsurf, "dev", "ada", "/workspace").unwrap(),
            vec!["--remote", "ssh-remote+dev.kiri-machine", "/workspace"]
        );
        assert_eq!(
            editor_launch_args(EditorKind::Zed, "dev", "ada", "/home/ada/my app").unwrap(),
            vec!["ssh://ada@dev.kiri-machine/home/ada/my%20app"]
        );
        // Malicious container /etc/passwd usernames must never inject authority into Zed ssh:// URIs.
        for bad_user in ["", "-dash", "evil@attacker.com#", "attacker.com/", "a b"] {
            assert!(editor_launch_args(EditorKind::Zed, "dev", bad_user, "/workspace").is_err(), "must reject {bad_user:?}");
        }
    }

    #[test]
    fn host_home_mounts_only_current_user_and_rust_recipe_hardens_download_and_wrappers() {
        let body = create_body_for("dev", "ubuntu:24.04", "alice", 502, 20, &default_opts(false));
        let binds = body["HostConfig"]["Binds"].as_array().unwrap();
        let expected = format!("{HOMES}/alice:{HOMES}/alice");
        assert!(binds.iter().any(|b| b.as_str() == Some(expected.as_str())), "expected {expected} in {binds:?}");
        assert!(!binds.iter().any(|b| b.as_str() == Some(&format!("{HOMES}:{HOMES}"))), "must not mount all of {HOMES}: {binds:?}");

        let (_, rust) = super::recipe_script("rust", "alice").unwrap();
        assert!(!rust.contains("| sh"), "rust recipe must not pipe curl straight to sh: {rust}");
        assert!(
            rust.contains("CARGO_HOME=/opt/kiri-rust/cargo RUSTUP_HOME=/opt/kiri-rust/rustup /opt/kiri-rust/cargo/bin/cargo --version >/dev/null"),
            "rust recipe must pass CARGO_HOME and RUSTUP_HOME when verifying cargo: {rust}"
        );
        assert!(rust.contains("/usr/local/bin/$tool"), "rust recipe must install /usr/local/bin wrappers: {rust}");

        let parsed = super::parse_existing_ssh_users(
            "# Managed by Kiri\n\nHost dev.kiri-machine\n    User ubuntu\n\nHost db.kiri-machine\n    User alice\n",
        );
        assert_eq!(parsed.get("dev").map(String::as_str), Some("ubuntu"));
        assert_eq!(parsed.get("db").map(String::as_str), Some("alice"));

        assert!(super::checked_memory_bytes(127).is_err());
        assert!(super::checked_memory_bytes(u64::MAX).is_err());
        assert_eq!(super::checked_memory_bytes(512).unwrap(), 512 * 1024 * 1024);
        assert!(super::checked_nano_cpus(0.05).is_err());
        assert!(super::checked_nano_cpus(f64::NAN).is_err());
        assert!(super::checked_nano_cpus(2000.0).is_err());
        assert_eq!(super::checked_nano_cpus(2.5).unwrap(), 2_500_000_000);
    }

    #[test]
    fn machine_clone_snapshot_export_import_parsing_and_lifecycle() {
        let s = |list: &[&str]| list.iter().map(|x| (*x).to_owned()).collect::<Vec<String>>();

        // 1. Snapshot name & collision-free repo slugs.
        assert!(valid_snapshot_name("before-upgrade"));
        assert!(valid_snapshot_name("v1.0_rc2"));
        assert!(!valid_snapshot_name(""));
        assert!(!valid_snapshot_name("-bad"));
        assert!(!valid_snapshot_name(".hidden"));
        assert!(!valid_snapshot_name("a/b"));
        assert!(!valid_snapshot_name(&"a".repeat(65)));
        assert_eq!(snapshot_repo("dev"), "kiri-machine-snap/dev");
        assert_ne!(snapshot_repo("dev"), snapshot_repo("Dev"));
        assert_ne!(snapshot_repo("Dev"), snapshot_repo("dev-3a5e985c"));
        assert_eq!(base_repo("dev"), "kiri-machine-base/dev");
        assert_ne!(base_repo("dev"), base_repo("Dev"));
        for valid_m in ["dev", "dev-", "Dev", "Dev-", "dev-3a5e985c"] {
            assert!(
                kiri_image::Reference::parse(&snapshot_ref(valid_m, "v1")).is_ok(),
                "snapshot ref must be valid OCI reference for {valid_m:?}: {}",
                snapshot_ref(valid_m, "v1")
            );
        }
        let max_upper = "A".repeat(64);
        assert!(valid_name(&max_upper));
        assert!(!valid_name(&"A".repeat(65)));
        assert!(kiri_image::Reference::parse(&snapshot_ref(&max_upper, "v1")).is_ok());
        // `kiri machine rm dev v1` must reject extra arguments instead of deleting the whole machine.
        let rm_err = run(&s(&["rm", "dev", "v1"])).unwrap_err();
        assert!(rm_err.to_string().contains("kiri machine snapshot rm"), "{rm_err}");
        assert_eq!(maybe_win_path_to_wsl(r"\\?\C:\Users\ada\work", true), "/mnt/c/Users/ada/work");
        assert_eq!(maybe_win_path_to_wsl(r"D:\data", true), "/mnt/d/data");

        // 2. CLI arg parsers.
        let (src, dst, ov) = parse_clone_args(&s(&["clone", "dev", "dev2", "--home", "local", "--cpus=2", "--memory", "4g", "--storage", "20g"])).unwrap();
        assert_eq!((src.as_str(), dst.as_str()), ("dev", "dev2"));
        assert_eq!(ov.home, Some(HomeMode::Local));
        assert_eq!(ov.cpus, Some(2.0));
        assert_eq!(ov.memory_mb, Some(4096));
        assert_eq!(ov.storage_mb, Some(20480));
        assert!(parse_clone_args(&s(&["clone", "dev", "dev"])).is_err());

        assert_eq!(
            parse_snapshot_args(&s(&["snapshot", "create", "dev", "v1", "--force"])).unwrap(),
            SnapshotCmd::Create { name: "dev".into(), snap: "v1".into(), force: true }
        );
        assert_eq!(
            parse_snapshot_args(&s(&["snapshot", "list", "dev", "--json"])).unwrap(),
            SnapshotCmd::List { name: "dev".into(), json: true }
        );
        assert_eq!(
            parse_snapshot_args(&s(&["snapshot", "restore", "dev", "v1"])).unwrap(),
            SnapshotCmd::Restore { name: "dev".into(), snap: "v1".into() }
        );
        assert_eq!(
            parse_snapshot_args(&s(&["snapshot", "rm", "dev", "v1"])).unwrap(),
            SnapshotCmd::Remove { name: "dev".into(), snap: "v1".into() }
        );
        assert!(parse_snapshot_args(&s(&["snapshot", "create", "dev", "../bad"])).is_err());

        let (en, ep, ef) = parse_export_args(&s(&["export", "dev", "/tmp/dev.tar.gz"])).unwrap();
        assert_eq!((en.as_str(), ep.to_str().unwrap(), ef), ("dev", "/tmp/dev.tar.gz", ExportFormat::TarGz));
        assert_eq!(parse_export_args(&s(&["export", "dev", "out.tar"])).unwrap().2, ExportFormat::Tar);
        assert!(parse_export_args(&s(&["export", "dev", "/tmp/dev.tar.zst"])).is_err());

        let (in_name, in_file, in_opts) = parse_import_args(&s(&[
            "import", "box1", "/tmp/box.tar.gz", "--home", "local", "--docker", "--ssh-agent", "--cpus", "2",
        ]))
        .unwrap();
        assert_eq!(in_name, "box1");
        assert_eq!(in_file, std::path::PathBuf::from("/tmp/box.tar.gz"));
        assert_eq!(in_opts.home, HomeMode::Local);
        assert!(in_opts.docker);
        assert!(in_opts.ssh_agent);
        assert_eq!(in_opts.cpus, Some(2.0));

        // 3. `opts_from_inspect` round-trips machine settings including autoports=off.
        let orig_opts = CreateOptions {
            distro: Some("ubuntu".into()),
            systemd: true,
            docker: true,
            ssh_agent: true,
            host_bridge: true,
            home: HomeMode::Local,
            folder: None,
            mounts: vec![ExtraMount { source: "/tmp/src".into(), target: "/workspace".into(), read_only: true }],
            cpus: Some(2.5),
            memory_mb: Some(2048),
            storage_mb: Some(10240),
            arch: Some("amd64".into()),
            setup: None,
            auto_start: false,
            autoports_off: true,
            explicit_image: false,
            provision: None,
        };
        let created_body = create_body_for("work", "ubuntu:24.04", "ada", 501, 20, &orig_opts);
        let inspect_json = json!({
            "Id": "abc123",
            "State": {"Running": true},
            "Config": {"Image": "ubuntu:24.04", "Labels": created_body["Labels"]},
            "HostConfig": created_body["HostConfig"],
        });
        let restored_opts = opts_from_inspect(&inspect_json);
        assert_eq!(restored_opts, orig_opts);

        // 4. Snapshot create rejects duplicate without --force, succeeds with --force.
        let resp = |status: u16, body: &[u8]| client::Response { status, body: body.to_vec() };
        let m_inspect = br#"{"Id":"cid1","State":{"Running":true},"Config":{"Image":"ubuntu:24.04","Labels":{"dev.kiri.machine":"dev","dev.kiri.machine.home":"local"}},"HostConfig":{"RestartPolicy":{"Name":"unless-stopped"}}}"#;
        let dup = snapshot_create_with("dev", "v1", false, |m, p, _| match (m, p) {
            ("GET", "/containers/machine-dev/json") => Ok(resp(200, m_inspect)),
            ("GET", p) if p.contains("kiri-machine-snap") => Ok(resp(200, b"{}")),
            other => panic!("unexpected {other:?}"),
        })
        .unwrap_err();
        assert!(dup.to_string().contains("already exists"), "{dup}");

        let mut committed = false;
        let host_home = snapshot_create_with("dev", "v1", true, |m, p, _| match (m, p) {
            ("GET", "/containers/machine-dev/json") => Ok(resp(200, m_inspect)),
            ("POST", p) if p.starts_with("/commit?container=cid1") && p.contains("tag=v1") => {
                committed = true;
                Ok(resp(201, br#"{"Id":"sha256:123"}"#))
            }
            other => panic!("unexpected {other:?}"),
        })
        .unwrap();
        assert!(committed);
        assert!(!host_home);

        // 5. Snapshot restore rolls back cleanly if new container start fails.
        let snap_inspect = br#"{"Id":"sha256:snap1","Config":{"Labels":{"dev.kiri.machine.snapshot":"v1","dev.kiri.machine.snapshot.machine":"dev"}}}"#;
        let mut calls: Vec<(String, String)> = Vec::new();
        let err = snapshot_restore_with(
            "dev",
            "v1",
            ("ada", 501, 20),
            |m, p, _| {
                calls.push((m.to_owned(), p.to_owned()));
                if m == "GET" && p == "/containers/machine-dev/json" {
                    return Ok(resp(200, m_inspect));
                }
                if m == "GET" && p.starts_with("/images/") && p.contains("kiri-machine-snap") {
                    return Ok(resp(200, snap_inspect));
                }
                if m == "GET" && p.starts_with("/images/") && p.contains("kiri-machine-base") {
                    return Ok(resp(200, br#"{"Architecture":"arm64"}"#));
                }
                if m == "POST" && p.contains("/tag?") {
                    return Ok(resp(201, b""));
                }
                if m == "POST" && p == "/containers/cid1/stop" {
                    return Ok(resp(204, b""));
                }
                if m == "POST" && p.starts_with("/containers/cid1/rename?name=machine-rb-") {
                    return Ok(resp(204, b""));
                }
                if m == "POST" && p == "/containers/create?name=machine-dev" {
                    return Ok(resp(201, br#"{"Id":"cidnew"}"#));
                }
                if m == "POST" && p == "/containers/cidnew/start" {
                    return Ok(resp(500, br#"{"message":"boom"}"#));
                }
                if m == "DELETE" && p == "/containers/cidnew?force=1&v=1" {
                    return Ok(resp(204, b""));
                }
                if m == "POST" && p == "/containers/cid1/rename?name=machine-dev" {
                    return Ok(resp(204, b""));
                }
                if m == "POST" && p == "/containers/cid1/start" {
                    return Ok(resp(204, b""));
                }
                if m == "DELETE" && p.starts_with("/images/") {
                    return Ok(resp(200, b"[]"));
                }
                panic!("unexpected call {m} {p}");
            },
            |_, _| panic!("exec must not run after failed start"),
        )
        .unwrap_err();
        assert!(err.to_string().contains("restored previous machine state"), "{err}");
        assert!(calls.iter().any(|(m, p)| m == "POST" && p == "/containers/cid1/rename?name=machine-dev"), "{calls:?}");
        assert!(calls.iter().any(|(m, p)| m == "POST" && p == "/containers/cid1/start"), "{calls:?}");
        assert!(calls.iter().any(|(m, p)| m == "DELETE" && p.starts_with("/images/")), "{calls:?}");

        // 5b. Rollback reports honestly when rename-back itself fails instead of falsely claiming recovery.
        let rb_fail = snapshot_restore_with(
            "dev",
            "v1",
            ("ada", 501, 20),
            |m, p, _| {
                if m == "GET" && p == "/containers/machine-dev/json" {
                    return Ok(resp(200, m_inspect));
                }
                if m == "GET" && p.contains("kiri-machine-snap") {
                    return Ok(resp(200, snap_inspect));
                }
                if m == "GET" && p.contains("kiri-machine-base") {
                    return Ok(resp(200, br#"{"Architecture":"arm64"}"#));
                }
                if m == "POST" && p.contains("/tag?") {
                    return Ok(resp(201, b""));
                }
                if m == "POST" && p == "/containers/cid1/stop" {
                    return Ok(resp(204, b""));
                }
                if m == "POST" && p.starts_with("/containers/cid1/rename?name=machine-rb-") {
                    return Ok(resp(204, b""));
                }
                if m == "POST" && p == "/containers/create?name=machine-dev" {
                    return Ok(resp(201, br#"{"Id":"cidnew"}"#));
                }
                if m == "POST" && p == "/containers/cidnew/start" {
                    return Ok(resp(500, br#"{"message":"boom"}"#));
                }
                if m == "DELETE" && p == "/containers/cidnew?force=1&v=1" {
                    return Ok(resp(500, br#"{"message":"vm gone"}"#));
                }
                if m == "POST" && p == "/containers/cid1/rename?name=machine-dev" {
                    return Ok(resp(409, br#"{"message":"name in use"}"#));
                }
                if m == "DELETE" && p.starts_with("/images/") {
                    return Ok(resp(200, b"[]"));
                }
                panic!("unexpected rb_fail call {m} {p}");
            },
            |_, _| panic!("exec must not run"),
        )
        .unwrap_err();
        assert!(rb_fail.to_string().contains("rollback rename failed"), "{rb_fail}");
        assert!(rb_fail.to_string().contains("machine-rb-"), "{rb_fail}");
        assert!(!rb_fail.to_string().contains("restored previous machine state"), "{rb_fail}");

        // 6. Snapshot restore happy path on a stopped machine preserves custom networks,
        // verifies boot, re-stops it, deletes old container without ?v=1, and cleans old base tags.
        let m_stopped = br#"{"Id":"cid1","State":{"Running":false},"Config":{"Image":"kiri-machine-base/dev:old1","Labels":{"dev.kiri.machine":"dev","dev.kiri.machine.home":"local"}},"HostConfig":{"RestartPolicy":{"Name":"no"}},"NetworkSettings":{"Networks":{"bridge":{},"appnet":{"Aliases":["cid1","my-alias"]}}}}"#;
        let mut happy_calls: Vec<(String, String)> = Vec::new();
        let new_id = snapshot_restore_with(
            "dev",
            "v1",
            ("ada", 501, 20),
            |m, p, _| {
                happy_calls.push((m.to_owned(), p.to_owned()));
                if m == "GET" && p == "/containers/machine-dev/json" {
                    return Ok(resp(200, m_stopped));
                }
                if m == "GET" && p.contains("kiri-machine-snap") {
                    return Ok(resp(200, snap_inspect));
                }
                if m == "GET" && p.contains("kiri-machine-base") {
                    return Ok(resp(200, br#"{"Architecture":"arm64"}"#));
                }
                if m == "POST" && p.contains("/tag?") {
                    return Ok(resp(201, b""));
                }
                if m == "POST" && p == "/containers/cid1/stop" {
                    return Ok(resp(304, b""));
                }
                if m == "POST" && p.starts_with("/containers/cid1/rename?name=machine-rb-") {
                    return Ok(resp(204, b""));
                }
                if m == "POST" && p == "/containers/create?name=machine-dev" {
                    return Ok(resp(201, br#"{"Id":"cid2"}"#));
                }
                if m == "POST" && p == "/containers/cid2/start" {
                    return Ok(resp(204, b""));
                }
                if m == "POST" && p == "/networks/appnet/connect" {
                    return Ok(resp(200, b""));
                }
                if m == "POST" && p == "/containers/cid2/stop" {
                    return Ok(resp(204, b""));
                }
                if m == "DELETE" && p == "/containers/cid1" {
                    return Ok(resp(204, b""));
                }
                if m == "DELETE" && p.contains("old1") {
                    return Ok(resp(200, b"[]"));
                }
                if m == "GET" && p == "/images/json" {
                    return Ok(resp(200, b"[]"));
                }
                panic!("unexpected happy call {m} {p}");
            },
            |cid, cmd| {
                assert_eq!(cid, "cid2");
                assert!(cmd[2].contains("kiri-boot-"), "restore must use unique boot token: {:?}", cmd);
                Ok((0, String::new()))
            },
        )
        .unwrap();
        assert_eq!(new_id, "cid2");
        assert!(happy_calls.iter().any(|(m, p)| m == "POST" && p == "/networks/appnet/connect"), "custom network must be reconnected");
        assert!(happy_calls.iter().any(|(m, p)| m == "POST" && p == "/containers/cid2/stop"), "stopped machine must be re-stopped");
        assert!(happy_calls.iter().any(|(m, p)| m == "DELETE" && p == "/containers/cid1"), "old container must be removed without ?v=1");
        assert!(happy_calls.iter().any(|(m, p)| m == "DELETE" && p.contains("old1")), "old base tag must be cleaned up");

        // 6b. Network reconnect failure rolls back instead of silently dropping network connectivity.
        let mut net_fail_calls: Vec<(String, String)> = Vec::new();
        let net_err = snapshot_restore_with(
            "dev",
            "v1",
            ("ada", 501, 20),
            |m, p, _| {
                net_fail_calls.push((m.to_owned(), p.to_owned()));
                if m == "GET" && p == "/containers/machine-dev/json" {
                    return Ok(resp(200, m_stopped));
                }
                if m == "GET" && p.contains("kiri-machine-snap") {
                    return Ok(resp(200, snap_inspect));
                }
                if m == "GET" && p.contains("kiri-machine-base") {
                    return Ok(resp(200, br#"{"Architecture":"arm64"}"#));
                }
                if m == "POST" && p.contains("/tag?") {
                    return Ok(resp(201, b""));
                }
                if m == "POST" && p == "/containers/cid1/stop" {
                    return Ok(resp(304, b""));
                }
                if m == "POST" && p.starts_with("/containers/cid1/rename?name=machine-rb-") {
                    return Ok(resp(204, b""));
                }
                if m == "POST" && p == "/containers/create?name=machine-dev" {
                    return Ok(resp(201, br#"{"Id":"cid3"}"#));
                }
                if m == "POST" && p == "/containers/cid3/start" {
                    return Ok(resp(204, b""));
                }
                if m == "POST" && p == "/networks/appnet/connect" {
                    return Ok(resp(500, br#"{"message":"network gone"}"#));
                }
                if m == "DELETE" && p == "/containers/cid3?force=1" {
                    return Ok(resp(204, b""));
                }
                if m == "POST" && p == "/containers/cid1/rename?name=machine-dev" {
                    return Ok(resp(204, b""));
                }
                if m == "DELETE" && p.starts_with("/images/") {
                    return Ok(resp(200, b"[]"));
                }
                panic!("unexpected net_fail call {m} {p}");
            },
            |_, _| Ok((0, String::new())),
        )
        .unwrap_err();
        assert!(net_err.to_string().contains("could not reconnect network appnet"), "{net_err}");
        assert!(net_fail_calls.iter().any(|(m, p)| m == "POST" && p == "/containers/cid1/rename?name=machine-dev"), "{net_fail_calls:?}");
        assert!(!net_fail_calls.iter().any(|(m, p)| m == "DELETE" && p == "/containers/cid1"), "original container must not be deleted on reconnect failure");

        // 7. Export writes atomically (.tar and .tar.gz) with 0600 permissions on Unix and cleans up temp file on error.
        let dir = std::env::temp_dir().join(format!("kiri-machine-export-test-{}", unique_tag_suffix()));
        std::fs::create_dir_all(&dir).unwrap();
        let tar_out = dir.join("m.tar");
        let n = export_stream_to_path(&tar_out, ExportFormat::Tar, |cb| {
            let mut data: &[u8] = b"tar-payload";
            cb(&mut data)
        })
        .unwrap();
        assert_eq!(n, 11);
        assert_eq!(std::fs::read(&tar_out).unwrap(), b"tar-payload");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&tar_out).unwrap().permissions().mode() & 0o777, 0o600);
        }

        let gz_out = dir.join("m.tar.gz");
        export_stream_to_path(&gz_out, ExportFormat::TarGz, |cb| {
            let mut data: &[u8] = b"hello gzip export";
            cb(&mut data)
        })
        .unwrap();
        let mut dec = flate2::read::GzDecoder::new(std::fs::File::open(&gz_out).unwrap());
        let mut plain = String::new();
        std::io::Read::read_to_string(&mut dec, &mut plain).unwrap();
        assert_eq!(plain, "hello gzip export");

        let fail_out = dir.join("failed.tar");
        let err = export_stream_to_path(&fail_out, ExportFormat::Tar, |cb| {
            let mut bad = BrokenReader;
            cb(&mut bad)
        })
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::UnexpectedEof);
        assert!(!fail_out.exists(), "failed export must not leave output file");
        let leftover: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".kiri-export-"))
            .collect();
        assert!(leftover.is_empty(), "failed export must remove temp file: {leftover:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn machine_config_flag_and_post_create_update_lifecycle() {
        let s = |xs: &[&str]| xs.iter().map(|x| (*x).to_owned()).collect::<Vec<_>>();
        let dir = std::env::temp_dir().join(format!("kiri-machine-cfg-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let src_a = dir.join("src-a");
        let src_b = dir.join("src-b");
        std::fs::create_dir_all(&src_a).unwrap();
        std::fs::create_dir_all(&src_b).unwrap();
        let cfg_path = dir.join("dev.yaml");
        std::fs::write(
            &cfg_path,
            format!(
                "distro: debian\nhome: local\ncpus: 2\nmemory: 2g\nsystemd: true\ndocker: true\nssh_agent: true\nmounts:\n  - {}:/work:ro\npackages:\n  - git\nwrite_files:\n  - path: /etc/motd\n    content: hi\n",
                src_a.display()
            ),
        )
        .unwrap();

        // 1. `--config` loads defaults and explicit CLI flags override / append cleanly.
        let (name, pick, opts) = parse_create_args(&s(&[
            "create",
            "dev",
            "--config",
            &cfg_path.to_string_lossy(),
            "--cpus",
            "4",
            "--mount",
            &format!("{}:/extra:rw", src_b.display()),
        ]))
        .unwrap();
        assert_eq!(name, "dev");
        assert_eq!(pick, "debian");
        assert_eq!(opts.home, HomeMode::Local);
        assert_eq!(opts.cpus, Some(4.0));
        assert_eq!(opts.memory_mb, Some(2048));
        assert!(opts.systemd && opts.docker && opts.ssh_agent);
        assert_eq!(opts.mounts.len(), 2);
        assert_eq!(opts.mounts[0].target, "/work");
        assert!(opts.mounts[0].read_only);
        assert_eq!(opts.mounts[1].target, "/extra");
        assert!(!opts.mounts[1].read_only);
        assert_eq!(opts.provision.as_ref().unwrap().packages, vec!["git"]);

        // `--cloud-init=` alias also works and CLI `--image` overrides config `distro`.
        let (_, pick2, opts2) = parse_create_args(&s(&[
            "create",
            "dev2",
            &format!("--cloud-init={}", cfg_path.display()),
            "--image",
            "alpine:3.22",
        ]))
        .unwrap();
        assert_eq!(pick2, "alpine:3.22");
        assert!(opts2.explicit_image);

        // 2. `parse_update_args` supports mounts + toggles.
        let (un, uo) = parse_update_args(&s(&[
            "update",
            "dev",
            "--mount",
            &format!("{}:/work:rw", src_a.display()),
            "--unmount",
            "/extra",
            "--systemd=off",
            "--docker",
            "on",
            "--ssh-agent",
            "off",
            "--cpus",
            "3",
            "--rename",
            "dev-next",
        ]))
        .unwrap();
        assert_eq!(un, "dev");
        assert!(uo.has_structural_request());
        assert_eq!(uo.mounts_add.len(), 1);
        assert_eq!(uo.mounts_remove, vec!["/extra"]);
        assert_eq!(uo.systemd, Some(false));
        assert_eq!(uo.docker, Some(true));
        assert_eq!(uo.ssh_agent, Some(false));
        assert_eq!(uo.cpus, Some(Some(3.0)));
        assert_eq!(uo.rename.as_deref(), Some("dev-next"));

        // 3. `update_machine_with` fast live path (no commit/recreate when only live or no-op structural flags).
        let base_inspect = json!({
            "Id": "cid-old",
            "Config": {
                "Image": "ubuntu:24.04",
                "Labels": {
                    LABEL: "dev",
                    LABEL_DISTRO: "ubuntu",
                    LABEL_HOME: "local",
                    LABEL_DOCKER: "1",
                    LABEL_MOUNTS: serde_json::to_string(&[json!({"source": src_a.to_string_lossy(), "target": "/work", "ro": true})]).unwrap(),
                }
            },
            "HostConfig": { "NanoCpus": 2_000_000_000i64, "RestartPolicy": { "Name": "unless-stopped" } },
            "State": { "Running": true },
            "NetworkSettings": { "Networks": { "appnet": { "Aliases": ["dev-alias", "cid-old"] } } }
        });
        let mut live_calls: Vec<String> = Vec::new();
        let (cid_live, recreated) = update_machine_with(
            "dev",
            &UpdateOptions { cpus: Some(Some(4.0)), docker: Some(true), ..UpdateOptions::default() },
            ("ada", 1000, 1000),
            |m, p, _| {
                live_calls.push(format!("{m} {p}"));
                if m == "GET" && p == "/containers/machine-dev/json" {
                    Ok(client::Response { status: 200, body: serde_json::to_vec(&base_inspect).unwrap() })
                } else {
                    Ok(client::Response { status: 200, body: b"{}".to_vec() })
                }
            },
            |_, _| Ok((0, String::new())),
        )
        .unwrap();
        assert_eq!(cid_live, "cid-old");
        assert!(!recreated, "no-op structural flag must not trigger recreate");
        assert!(live_calls.iter().any(|c| c.contains("/kiri/machines/cid-old/settings")));
        assert!(!live_calls.iter().any(|c| c.contains("/commit")));

        // 4. `update_machine_with` structural update (mount add + unmount + toggle + rename + network reconnect).
        let mut struct_calls: Vec<String> = Vec::new();
        let mut created_body: Option<serde_json::Value> = None;
        let (cid_new, recreated2) = update_machine_with(
            "dev",
            &UpdateOptions {
                mounts_add: vec![ExtraMount { source: src_b.to_string_lossy().into_owned(), target: "/data".to_owned(), read_only: false }],
                mounts_remove: vec!["/work".to_owned()],
                docker: Some(false),
                ssh_agent: Some(true),
                rename: Some("dev2".to_owned()),
                ..UpdateOptions::default()
            },
            ("ada", 1000, 1000),
            |m, p, body| {
                struct_calls.push(format!("{m} {p}"));
                if m == "GET" && p == "/containers/machine-dev/json" {
                    Ok(client::Response { status: 200, body: serde_json::to_vec(&base_inspect).unwrap() })
                } else if m == "GET" && p == "/containers/machine-dev2/json" {
                    Ok(client::Response { status: 404, body: b"{}".to_vec() })
                } else if m == "POST" && p.starts_with("/containers/create?") {
                    created_body = body.cloned();
                    Ok(client::Response { status: 201, body: br#"{"Id":"cid-new"}"#.to_vec() })
                } else if m == "GET" && p == "/images/json" {
                    Ok(client::Response { status: 200, body: b"[]".to_vec() })
                } else {
                    Ok(client::Response { status: 200, body: b"{}".to_vec() })
                }
            },
            |_, _| Ok((0, String::new())),
        )
        .unwrap();
        assert_eq!(cid_new, "cid-new");
        assert!(recreated2);
        let stop_idx = struct_calls.iter().position(|c| c == "POST /containers/cid-old/stop").expect("must stop before commit");
        let commit_idx = struct_calls.iter().position(|c| c.starts_with("POST /commit?container=cid-old")).expect("must commit");
        assert!(stop_idx < commit_idx, "stop must happen before commit so shutdown-flushed data is preserved: {struct_calls:?}");
        assert!(struct_calls.iter().any(|c| c == "POST /networks/appnet/connect"));
        assert!(struct_calls.iter().any(|c| c == "POST /containers/cid-new/rename?name=machine-dev2"));
        let cb = created_body.expect("replacement container body");
        assert_eq!(cb["Labels"][LABEL_SSH_AGENT], "1");
        assert!(cb["Labels"].get(LABEL_DOCKER).is_none());
        let saved_mounts = cb["Labels"][LABEL_MOUNTS].as_str().unwrap();
        assert!(saved_mounts.contains("/data") && !saved_mounts.contains("/work"), "{saved_mounts}");

        // 4b. Commit failure after stopping restarts the previously running machine.
        let mut fail_calls: Vec<String> = Vec::new();
        let commit_err = update_machine_with(
            "dev",
            &UpdateOptions { ssh_agent: Some(true), ..UpdateOptions::default() },
            ("ada", 1000, 1000),
            |m, p, _| {
                fail_calls.push(format!("{m} {p}"));
                if m == "GET" && p == "/containers/machine-dev/json" {
                    Ok(client::Response { status: 200, body: serde_json::to_vec(&base_inspect).unwrap() })
                } else if m == "POST" && p.starts_with("/commit?") {
                    Ok(client::Response { status: 500, body: br#"{"message":"disk full"}"#.to_vec() })
                } else {
                    Ok(client::Response { status: 200, body: b"{}".to_vec() })
                }
            },
            |_, _| Ok((0, String::new())),
        )
        .unwrap_err();
        assert!(commit_err.to_string().contains("kept running"), "{commit_err}");
        assert!(fail_calls.iter().any(|c| c == "POST /containers/cid-old/start"), "{fail_calls:?}");

        // 4c. CLI --mount overrides a matching config mount target, and ssh_authorized_keys requires home: local.
        let (_, _, opts_override) = parse_create_args(&s(&[
            "create",
            "dev",
            "--config",
            &cfg_path.to_string_lossy(),
            "--mount",
            &format!("{}:/work:rw", src_b.display()),
        ]))
        .unwrap();
        assert_eq!(opts_override.mounts.len(), 1);
        assert!(!opts_override.mounts[0].read_only);
        assert_eq!(opts_override.mounts[0].source, src_b.to_string_lossy());

        let mut ssh_host_opts = CreateOptions {
            home: HomeMode::Host,
            provision: Some(crate::machine_config::ProvisionSpec {
                ssh_authorized_keys: vec!["ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIKey ada@mac".to_owned()],
                ..Default::default()
            }),
            ..CreateOptions::default()
        };
        assert!(validate_and_resolve_create_opts(&ssh_host_opts, "ada", "ubuntu:24.04").is_err());
        ssh_host_opts.home = HomeMode::Local;
        assert!(validate_and_resolve_create_opts(&ssh_host_opts, "ada", "ubuntu:24.04").is_ok());

        // Mounting an ancestor of local home (e.g. /home or /var/home) or ~/.ssh must also be rejected when ssh_authorized_keys is set.
        let local_home_path = local_home("ada");
        let parent_dir = Path::new(&local_home_path).parent().unwrap().to_string_lossy().into_owned();
        for bad_target in [parent_dir, format!("{local_home_path}/.ssh"), format!("{local_home_path}/.ssh/authorized_keys")] {
            let mut bad_mount_opts = ssh_host_opts.clone();
            bad_mount_opts.mounts = vec![ExtraMount {
                source: src_a.to_string_lossy().into_owned(),
                target: bad_target.clone(),
                read_only: false,
            }];
            assert!(
                validate_and_resolve_create_opts(&bad_mount_opts, "ada", "ubuntu:24.04").is_err(),
                "must reject mount onto {bad_target} when ssh_authorized_keys is configured"
            );
        }

        // 5. Unknown `--unmount` target fails cleanly before touching the container.
        let unmount_err = update_machine_with(
            "dev",
            &UpdateOptions { mounts_remove: vec!["/nonexistent".to_owned()], ..UpdateOptions::default() },
            ("ada", 1000, 1000),
            |m, p, _| {
                if m == "GET" && p == "/containers/machine-dev/json" {
                    Ok(client::Response { status: 200, body: serde_json::to_vec(&base_inspect).unwrap() })
                } else {
                    panic!("unexpected request {m} {p}");
                }
            },
            |_, _| Ok((0, String::new())),
        )
        .unwrap_err();
        assert!(unmount_err.to_string().contains("not configured"), "{unmount_err}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn machine_host_bridge_is_opt_in_and_updatable_across_cli_and_config() {
        let s = |v: &[&str]| v.iter().map(|x| (*x).to_owned()).collect::<Vec<String>>();

        // 1. Default create does NOT mount host-bridge.sock or set the label.
        let plain = create_body_for("plain", "ubuntu:24.04", "ada", 501, 20, &default_opts(false));
        let plain_binds = plain["HostConfig"]["Binds"].as_array().unwrap();
        assert!(!plain_binds.iter().any(|b| b.as_str().is_some_and(|x| x.contains("host-bridge.sock"))), "{plain_binds:?}");
        assert!(plain["Labels"].get(LABEL_HOST_BRIDGE).is_none());
        let plain_cmd = plain["Cmd"].as_array().unwrap();
        assert_eq!(plain_cmd.last().and_then(|v| v.as_str()), Some("0"));

        // 2. Opt-in `--host-bridge` wires bind, label, init snippet, and positional arg.
        let (name, _, opts) = parse_create_args(&s(&["create", "work", "--host-bridge"])).unwrap();
        assert_eq!(name, "work");
        assert!(opts.host_bridge);
        let body = create_body_for("work", "ubuntu:24.04", "ada", 501, 20, &opts);
        let binds = body["HostConfig"]["Binds"].as_array().unwrap();
        assert!(
            binds.iter().any(|b| b.as_str() == Some("/run/host-services/host-bridge.sock:/run/host-services/host-bridge.sock")),
            "{binds:?}"
        );
        assert_eq!(body["Labels"][LABEL_HOST_BRIDGE], "1");
        let cmd = body["Cmd"].as_array().unwrap();
        assert_eq!(cmd.last().and_then(|v| v.as_str()), Some("1"));
        let init = cmd[2].as_str().unwrap();
        assert!(init.contains("/usr/local/bin/kiri-open"), "{init}");
        assert!(init.contains("/usr/local/bin/pbcopy"), "{init}");
        assert!(init.contains("/usr/local/bin/pbpaste"), "{init}");
        assert!(init.contains("/etc/profile.d/kiri-host-bridge.sh"), "{init}");

        // 3. `import --host-bridge` and `update --host-bridge on|off` parse cleanly.
        let (_, _, imp_opts) = parse_import_args(&s(&["import", "work", "/tmp/rootfs.tar", "--host-bridge"])).unwrap();
        assert!(imp_opts.host_bridge);
        let (_, upd_on) = parse_update_args(&s(&["update", "work", "--host-bridge", "on"])).unwrap();
        assert_eq!(upd_on.host_bridge, Some(true));
        assert!(upd_on.has_structural_request());
        let (_, upd_off) = parse_update_args(&s(&["update", "work", "--host-bridge=off"])).unwrap();
        assert_eq!(upd_off.host_bridge, Some(false));

        // 4. `opts_from_inspect` preserves `host_bridge` across clone/snapshot/update.
        let inspected = json!({
            "Config": { "Labels": { LABEL: "work", LABEL_DISTRO: "ubuntu", LABEL_HOME: "local", LABEL_HOST_BRIDGE: "1" } },
            "HostConfig": { "RestartPolicy": { "Name": "unless-stopped" } }
        });
        assert!(opts_from_inspect(&inspected).host_bridge);

        // 5. YAML config file `host_bridge: true` loads cleanly into `parse_create_args`.
        let dir = std::env::temp_dir().join(format!("kiri-hb-cfg-{}", unique_tag_suffix()));
        std::fs::create_dir_all(&dir).unwrap();
        let cfg_file = dir.join("machine.yaml");
        std::fs::write(&cfg_file, "distro: ubuntu\nhost_bridge: true\n").unwrap();
        let (_, _, cfg_opts) = parse_create_args(&s(&["create", "work", "--config", cfg_file.to_str().unwrap()])).unwrap();
        assert!(cfg_opts.host_bridge);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn snapshot_rm_and_machine_cleanup_force_remove_internal_images() {
        let m_inspect = br#"{"Id":"cid1","Config":{"Image":"kiri-machine-base/ubuntu:b1","Labels":{"dev.kiri.machine":"ubuntu","dev.kiri.machine.distro":"ubuntu","dev.kiri.machine.home":"local"}}}"#;
        let snap_inspect = br#"{"Id":"sha256:snap1","Config":{"Labels":{"dev.kiri.machine.snapshot":"refre","dev.kiri.machine.snapshot.machine":"ubuntu"}}}"#;

        let mut rm_calls: Vec<(String, String)> = Vec::new();
        snapshot_rm_with("ubuntu", "refre", |m, p, _| {
            rm_calls.push((m.to_owned(), p.to_owned()));
            match (m, p) {
                ("GET", "/containers/machine-ubuntu/json") => Ok(resp(200, m_inspect)),
                ("GET", "/images/kiri-machine-snap%2Fubuntu%3Arefre/json") => Ok(resp(200, snap_inspect)),
                ("DELETE", "/images/kiri-machine-snap%2Fubuntu%3Arefre?force=1") => Ok(resp(200, b"[]")),
                other => panic!("unexpected snapshot_rm call: {other:?}"),
            }
        })
        .unwrap();
        assert!(
            rm_calls.iter().any(|(m, p)| m == "DELETE" && p == "/images/kiri-machine-snap%2Fubuntu%3Arefre?force=1"),
            "snapshot_rm must pass ?force=1: {rm_calls:?}"
        );

        let imgs = br#"[
            {"RepoTags":["kiri-machine-snap/ubuntu:refre"],"Labels":{"dev.kiri.machine.snapshot":"refre","dev.kiri.machine.snapshot.machine":"ubuntu"}},
            {"RepoTags":["kiri-machine-base/ubuntu:b1"],"Labels":{"dev.kiri.machine":"ubuntu"}},
            {"RepoTags":["kiri-machine-base/ubuntu:imported-123"],"Labels":{}},
            {"RepoTags":["kiri-machine-snap/ubuntu:user-custom","kiri-machine-base/ubuntu:user-custom","ubuntu:24.04"],"Labels":{}}
        ]"#;
        let mut del_calls: Vec<String> = Vec::new();
        cleanup_machine_images_with("ubuntu", |m, p, _| {
            match (m, p) {
                ("GET", "/images/json") => Ok(resp(200, imgs)),
                ("DELETE", path) => {
                    del_calls.push(path.to_owned());
                    Ok(resp(200, b"[]"))
                }
                other => panic!("unexpected delete_machine_images call: {other:?}"),
            }
        })
        .unwrap();
        assert_eq!(
            del_calls,
            vec![
                "/images/kiri-machine-snap%2Fubuntu%3Arefre?force=1",
                "/images/kiri-machine-base%2Fubuntu%3Ab1?force=1",
                "/images/kiri-machine-base%2Fubuntu%3Aimported-123?force=1",
                "/images/kiri-machine-snap%2Fubuntu%3Auser-custom",
                "/images/kiri-machine-base%2Fubuntu%3Auser-custom",
            ]
        );
    }

    struct BrokenReader;
    impl std::io::Read for BrokenReader {
        fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "stream cut"))
        }
    }
}
