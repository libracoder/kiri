//! Node mode: Kiri as the runtime of a Kubernetes node, on Linux hosts
//! (systemd or standalone init systems such as OpenRC, runit, s6, or
//! supervisord). Enabled via `node = true` in `/etc/kiri/cri.toml` (written
//! by `kiri node enable`) or `kiri daemon --node`.
//!
//! - The daemon learns the mode from [`node_mode`] alone, and passes
//!   `--node` to kiri-init, which never reads `cri.toml`.
//! - On systemd hosts, `kiri node enable` and `disable` switch `kiri.service`
//!   between its two layouts (installing/removing `node.conf` with
//!   `KillMode=process`). They stop the unit first, so nothing of one layout
//!   runs on into the other.
//! - On non-systemd Linux hosts, `kiri node enable` and `disable` update
//!   `/etc/kiri/cri.toml` directly (and `kiri daemon --node` enables node
//!   mode without needing `cri.toml`). The daemon uses `cgroupfs` under
//!   `/sys/fs/cgroup/kiri` automatically when `/run/systemd/system` is absent.
//! - Inside a systemd `*.service` unit in node mode, the unit's own cgroup
//!   gets no controllers (kiri-init puts containers under `/sys/fs/cgroup/kiri`),
//!   and `node.conf` adds `KillMode=process`. A daemon that finds controllers
//!   in its `*.service` unit cgroup anyway exits [`EX_CONFIG`].
//!
//! `cri.toml` is read here and nowhere else at startup: its top-level
//! `key = value` lines and `[[seccomp_trusted_root]]` tables, with the values
//! each known key takes. Anything else is an error, so a mistyped key never
//! leaves a setting silently unset.

use std::io;
use std::path::{Component, Path};

/// The node's CRI settings.
pub const CRI_TOML: &str = "/etc/kiri/cri.toml";

/// Built-in kubelet data roots accepted for CSI raw block devices (in addition
/// to `/dev` and any configured `kubelet_root` in `cri.toml`). Covers kubeadm,
/// AWS EKS/GKE/AKS, k0s, k3s, RKE2, and MicroK8s out of the box.
pub const BUILTIN_KUBELET_ROOTS: [&str; 5] = [
    "/var/lib/kubelet",
    "/var/lib/k0s/kubelet",
    "/var/lib/rancher/k3s/agent/kubelet",
    "/var/lib/rancher/rke2/agent/kubelet",
    "/var/snap/microk8s/common/var/lib/kubelet",
];

/// sysexits' EX_CONFIG: what the daemon exits with when only a person can
/// fix what it found. `node.conf` keeps systemd from restarting it.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub const EX_CONFIG: i32 = 78;

#[cfg(target_os = "linux")]
const NODE_CONF: &str = "/etc/systemd/system/kiri.service.d/node.conf";
#[cfg(target_os = "linux")]
const NODE_CONF_TEXT: &str = include_str!("../../../packaging/linux/kiri.service.d/node.conf");

const USAGE: &str = "usage: kiri node enable [--yes] | disable [--yes]   Kiri as a Kubernetes node's runtime (Linux hosts)";

const TRUSTED_SECCOMP_TABLE: &str = "seccomp_trusted_root";

/// Each top-level key `cri.toml` may hold, and whether it takes `true`/`false`
/// or a string.
const KEYS: [(&str, Kind); 5] = [
    ("node", Kind::Bool),
    ("kubelet_root", Kind::Str),
    ("seccomp_root", Kind::Str),
    ("cni_conf_dir", Kind::Str),
    ("cni_bin_dirs", Kind::Str),
];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Bool,
    Str,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Bool(bool),
    Str(String),
}

/// One `[[seccomp_trusted_root]]` entry in `cri.toml`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrustedSeccompRoot {
    pub path: String,
    pub owners: Vec<u32>,
}

/// What `cri.toml` holds.
#[derive(Debug, Default, PartialEq)]
pub struct CriToml {
    values: Vec<(String, Value)>,
    trusted_seccomp_roots: Vec<TrustedSeccompRoot>,
}

/// Validates a directory path in `cri.toml`: absolute, no `.`, `..`, NUL, or
/// control chars, and not `/`. Returns the path with trailing slashes stripped.
/// Preserves consecutive interior slashes (for example `/var/lib//kubelet/seccomp`)
/// for backwards compatibility with existing `seccomp_root` configs.
pub fn valid_dir_path(key: &str, p: &str) -> Result<String, String> {
    if !p.starts_with('/') || p.contains(['\0', '\t', '\n', '\r']) || p.split('/').any(|c| c == "." || c == "..") {
        return Err(format!("{key} {p:?} must be an absolute path without . or .."));
    }
    let trimmed = p.trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(format!("{key} must not be /: profiles are read only from a directory kept for them"));
    }
    Ok(trimmed.to_owned())
}

/// Validates `kubelet_root`: a clean non-`/` directory path without empty
/// interior segments (`//`) that does not overlap `/dev`, `/proc`, or `/sys`
/// (preventing unprivileged block-device root escalation).
pub fn valid_kubelet_root(p: &str) -> Result<String, String> {
    let norm = valid_dir_path("kubelet_root", p)?;
    if norm.contains("//") {
        return Err(format!("kubelet_root {p:?} must not contain empty path segments"));
    }
    for forbidden in ["/dev", "/proc", "/sys"] {
        if norm == forbidden || norm.starts_with(&format!("{forbidden}/")) {
            return Err(format!("kubelet_root must not be under {forbidden}"));
        }
    }
    Ok(norm)
}

/// Parses a one-line TOML list of numeric UIDs (`< u32::MAX`), non-empty,
/// allowing an optional trailing comma and trailing `# comment`.
pub fn parse_uid_list(v: &str) -> Option<Vec<u32>> {
    let (list, rest) = v.strip_prefix('[')?.split_once(']')?;
    let rest = rest.trim();
    if !(rest.is_empty() || rest.starts_with('#')) {
        return None;
    }
    let body = list.trim();
    if body.is_empty() {
        return None;
    }
    let body = body.strip_suffix(',').map(str::trim).unwrap_or(body);
    if body.is_empty() {
        return None;
    }
    let mut ids = Vec::new();
    for item in body.split(',') {
        let s = item.trim();
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let u = s.parse::<u32>().ok().filter(|u| *u != u32::MAX)?;
        ids.push(u);
    }
    (!ids.is_empty()).then_some(ids)
}

/// Returns true iff `p` is a clean path strictly beneath `root` (with no
/// control characters or `..` components).
fn clean_under_root(p: &str, root: &str) -> bool {
    let root = root.trim_end_matches('/');
    if root.is_empty() || p.contains(['\t', '\n', '\r', '\0']) {
        return false;
    }
    let Some(rest) = p.strip_prefix(root).and_then(|s| s.strip_prefix('/')) else {
        return false;
    };
    !rest.is_empty() && !Path::new(p).components().any(|c| matches!(c, Component::ParentDir))
}

/// Returns true iff a CRI/CDI device `host_path` is a clean path under `/dev`,
/// any built-in Linux Kubernetes kubelet root, or an optional configured
/// `kubelet_root`.
pub fn allowed_device_host_path(host_path: &str, extra_kubelet_root: Option<&str>) -> bool {
    if clean_under_root(host_path, "/dev") {
        return true;
    }
    if BUILTIN_KUBELET_ROOTS.iter().any(|r| clean_under_root(host_path, r)) {
        return true;
    }
    extra_kubelet_root
        .and_then(|r| valid_kubelet_root(r).ok())
        .is_some_and(|r| clean_under_root(host_path, &r))
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
impl CriToml {
    /// The text of the file, checked whole: top-level keys plus optional
    /// `[[seccomp_trusted_root]]` tables, each known and set once, `#` comments.
    pub fn parse(text: &str) -> Result<CriToml, String> {
        let mut values: Vec<(String, Value)> = Vec::new();
        let mut in_seccomp_table = false;
        let mut root_entries: Vec<(Option<String>, Option<Vec<u32>>)> = Vec::new();
        for (n, line) in text.lines().enumerate() {
            let at = |why: String| format!("{CRI_TOML} line {}: {why}", n + 1);
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if let Some(header) = line.strip_prefix('[') {
                let parsed = header.strip_prefix('[').and_then(|t| t.split_once("]]")).and_then(|(t, rest)| {
                    let rest = rest.trim();
                    (rest.is_empty() || rest.starts_with('#')).then_some(t.trim())
                });
                if parsed == Some(TRUSTED_SECCOMP_TABLE) {
                    in_seccomp_table = true;
                    root_entries.push((None, None));
                    continue;
                }
                return Err(at(format!("unknown table header {line:?} (only [[{TRUSTED_SECCOMP_TABLE}]] is read)")));
            }
            let Some((key, value)) = line.split_once('=') else { return Err(at("expected key = value".into())) };
            let key = key.trim();
            if in_seccomp_table {
                let entry = root_entries.last_mut().expect("table opened");
                match key {
                    "path" if entry.0.is_none() => {
                        let raw = string_value(value.trim()).ok_or_else(|| at("path must be a quoted string without escapes".into()))?;
                        let norm = valid_dir_path(TRUSTED_SECCOMP_TABLE, raw).map_err(at)?;
                        entry.0 = Some(norm);
                    }
                    "owners" if entry.1.is_none() => {
                        let list = parse_uid_list(value.trim()).ok_or_else(|| at("owners must be a list of uids, such as [0, 65535]".into()))?;
                        entry.1 = Some(list);
                    }
                    "path" | "owners" => return Err(at(format!("{key} is set twice in [[{TRUSTED_SECCOMP_TABLE}]]"))),
                    _ => return Err(at(format!("unknown key {key:?} in [[{TRUSTED_SECCOMP_TABLE}]]"))),
                }
                continue;
            }
            let Some(&(_, kind)) = KEYS.iter().find(|(k, _)| *k == key) else {
                let known: Vec<&str> = KEYS.iter().map(|(k, _)| *k).collect();
                return Err(at(format!("unknown key {key:?} (known: {})", known.join(", "))));
            };
            if values.iter().any(|(k, _)| k == key) {
                return Err(at(format!("{key} is set twice")));
            }
            let value = match kind {
                Kind::Bool => bool_value(value.trim()).map(Value::Bool).ok_or_else(|| at(format!("{key} must be true or false")))?,
                Kind::Str => {
                    let s = string_value(value.trim()).ok_or_else(|| at(format!("{key} must be a quoted string without escapes")))?;
                    let norm = match key {
                        "kubelet_root" => valid_kubelet_root(s).map_err(at)?,
                        "seccomp_root" => valid_dir_path("seccomp_root", s).map_err(at)?,
                        _ => s.to_owned(),
                    };
                    Value::Str(norm)
                }
            };
            values.push((key.to_owned(), value));
        }

        let explicit_seccomp = values.iter().find_map(|(k, v)| match v {
            Value::Str(s) if k == "seccomp_root" => Some(s.as_str()),
            _ => None,
        });
        let configured_kubelet = values.iter().find_map(|(k, v)| match v {
            Value::Str(s) if k == "kubelet_root" => Some(s.as_str()),
            _ => None,
        });
        let primary_seccomp = explicit_seccomp
            .map(str::to_owned)
            .or_else(|| configured_kubelet.map(|k| format!("{k}/seccomp")))
            .unwrap_or_else(|| "/var/lib/kubelet/seccomp".to_owned());

        let mut seen = vec![primary_seccomp];
        let mut trusted_seccomp_roots = Vec::with_capacity(root_entries.len());
        for (path, owners) in root_entries {
            let path = path.ok_or_else(|| format!("{CRI_TOML}: a [[{TRUSTED_SECCOMP_TABLE}]] has no path"))?;
            let owners = owners.ok_or_else(|| format!("{CRI_TOML}: [[{TRUSTED_SECCOMP_TABLE}]] {path:?} has no owners"))?;
            if seen.iter().any(|p| p == &path) {
                return Err(format!("{CRI_TOML}: {path} is listed twice"));
            }
            seen.push(path.clone());
            trusted_seccomp_roots.push(TrustedSeccompRoot { path, owners });
        }

        Ok(CriToml { values, trusted_seccomp_roots })
    }

    /// `node = true`.
    pub fn node(&self) -> bool {
        self.values.iter().any(|(k, v)| k == "node" && *v == Value::Bool(true))
    }

    /// Configured custom kubelet root (normalized without trailing slash), if set.
    #[cfg_attr(not(any(test, target_os = "linux")), allow(dead_code))]
    pub fn kubelet_root(&self) -> Option<&str> {
        self.string("kubelet_root")
    }

    /// Parsed `[[seccomp_trusted_root]]` entries.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn trusted_seccomp_roots(&self) -> &[TrustedSeccompRoot] {
        &self.trusted_seccomp_roots
    }

    /// A string key, if set: `kubelet_root`, `seccomp_root`, `cni_conf_dir`,
    /// or `cni_bin_dirs` (colon-separated).
    #[cfg_attr(not(any(test, target_os = "linux")), allow(dead_code))]
    pub fn string(&self, key: &str) -> Option<&str> {
        self.values.iter().find_map(|(k, v)| match v {
            Value::Str(s) if k == key => Some(s.as_str()),
            _ => None,
        })
    }
}

/// `true` or `false`, then nothing but a comment.
fn bool_value(v: &str) -> Option<bool> {
    let (word, rest) = v.split_once(|c: char| c.is_whitespace() || c == '#').map_or((v, ""), |(w, _)| (w, &v[w.len()..]));
    let rest = rest.trim();
    if !(rest.is_empty() || rest.starts_with('#')) {
        return None;
    }
    match word {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// A basic ("...") string without escapes, or a literal ('...') one, then
/// nothing but a comment.
fn string_value(v: &str) -> Option<&str> {
    let q = v.chars().next().filter(|c| *c == '"' || *c == '\'')?;
    let end = v[1..].find(q)? + 1;
    let s = &v[1..end];
    let rest = v[end + 1..].trim();
    (!(q == '"' && s.contains('\\')) && (rest.is_empty() || rest.starts_with('#'))).then_some(s)
}

/// The file's text with `node = true` (`on`) or without the key. The rest is
/// kept as it was; a file that does not parse is left for a person to fix.
/// `None`: nothing would be left in it.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn with_node(text: Option<&str>, on: bool) -> Result<Option<String>, String> {
    let text = text.unwrap_or_default();
    CriToml::parse(text)?;
    let mut in_table = false;
    let mut kept: Vec<&str> = Vec::new();
    for l in text.lines() {
        let trimmed = l.trim();
        if trimmed.starts_with('[') {
            in_table = true;
        }
        let is_top_node = !in_table
            && !trimmed.starts_with('#')
            && trimmed.split_once('=').is_some_and(|(k, _)| k.trim() == "node");
        if !is_top_node {
            kept.push(l);
        }
    }
    let mut out = String::new();
    if on {
        out.push_str("node = true\n");
    }
    for l in &kept {
        out.push_str(l);
        out.push('\n');
    }
    Ok((on || kept.iter().any(|l| !l.trim().is_empty())).then_some(out))
}

/// The settings, read once. No file: none set.
#[cfg(target_os = "linux")]
pub fn cri_toml() -> Result<&'static CriToml, String> {
    static READ: std::sync::OnceLock<Result<CriToml, String>> = std::sync::OnceLock::new();
    READ.get_or_init(|| match std::fs::read_to_string(CRI_TOML) {
        Ok(text) => CriToml::parse(&text),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(CriToml::default()),
        Err(e) => Err(format!("{CRI_TOML}: {e}")),
    })
    .as_ref()
    .map_err(Clone::clone)
}

/// Explicit `kiri daemon --node` override (allows non-systemd appliances and
/// init scripts to enable node mode without `/etc/kiri/cri.toml`).
#[cfg(target_os = "linux")]
static CLI_NODE_MODE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Enables or clears the CLI `--node` override before daemon startup checks.
#[cfg(target_os = "linux")]
pub fn set_cli_node_mode(on: bool) {
    CLI_NODE_MODE.store(on, std::sync::atomic::Ordering::Release);
}

/// Whether `kiri daemon` was explicitly started with `--node`.
#[cfg_attr(windows, allow(dead_code))]
pub fn cli_node_mode() -> bool {
    #[cfg(target_os = "linux")]
    {
        CLI_NODE_MODE.load(std::sync::atomic::Ordering::Acquire)
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Whether this daemon runs a node: the one place the daemon asks.
#[cfg(target_os = "linux")]
pub fn node_mode() -> bool {
    cli_node_mode() || cri_toml().is_ok_and(CriToml::node)
}

/// Configured `kubelet_root` when running in node mode, or `None`.
pub fn kubelet_root() -> Option<&'static str> {
    #[cfg(target_os = "linux")]
    if node_mode() {
        return cri_toml().ok().and_then(CriToml::kubelet_root);
    }
    None
}

/// The cgroup of the unit a process runs in, from its `/proc/<pid>/cgroup`:
/// the deepest `*.service` on its path (below it, today's layout keeps the
/// daemon in `kiri-host`), or its own cgroup outside systemd.
#[cfg(test)]
fn unit_cgroup(proc_cgroup: &str) -> String {
    let own = proc_cgroup.lines().find_map(|l| l.strip_prefix("0::")).unwrap_or("/").trim();
    let parts: Vec<&str> = own.split('/').collect();
    match parts.iter().rposition(|p| p.ends_with(".service")) {
        Some(i) => parts[..=i].join("/"),
        None => own.to_owned(),
    }
}

/// The deepest `*.service` unit cgroup on the process's cgroup v2 path, or
/// `None` when the process is not running inside a systemd service unit (for
/// example Alpine/OpenRC, runit, s6, Buildroot, or a standalone shell).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn service_unit_cgroup(proc_cgroup: &str) -> Option<String> {
    let own = proc_cgroup.lines().find_map(|l| l.strip_prefix("0::")).unwrap_or("").trim();
    let parts: Vec<&str> = own.split('/').collect();
    parts.iter().rposition(|p| p.ends_with(".service")).map(|i| parts[..=i].join("/"))
}

/// Pure startup cgroup check for node mode:
/// - Skips the systemd `219/CGROUP` check when not in node mode, when systemd
///   is not PID 1 (`/run/systemd/system` absent), or when the daemon is not
///   running inside a `*.service` unit cgroup.
/// - Inside a systemd `*.service` unit, rejects non-empty
///   `cgroup.subtree_control` so systemd can always restart the unit under
///   `KillMode=process`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn check_unit_cgroup_for_node(
    node: bool,
    systemd_running: bool,
    proc_cgroup: &str,
    read_subtree: impl FnOnce(&str) -> String,
) -> Result<(), (String, String)> {
    if !node || !systemd_running {
        return Ok(());
    }
    let Some(unit) = service_unit_cgroup(proc_cgroup) else {
        return Ok(());
    };
    let enabled = read_subtree(&unit);
    if enabled.is_empty() {
        return Ok(());
    }
    Err((unit, enabled))
}

/// The controllers enabled in a cgroup (relative to the cgroup2 root) for
/// its children; empty when it has none or is gone.
#[cfg(target_os = "linux")]
fn subtree_control(cgroup: &str) -> String {
    ["/sys/fs/cgroup", "/sys/fs/cgroup/unified"]
        .iter()
        .find_map(|root| std::fs::read_to_string(format!("{root}{cgroup}/cgroup.subtree_control")).ok())
        .unwrap_or_default()
        .trim()
        .to_owned()
}

/// What a daemon checks before anything else: that it can read `cri.toml`,
/// and, when running inside a systemd `*.service` unit in node mode, that
/// its unit's cgroup hands down no controllers. With those and
/// `KillMode=process`, systemd cannot start the next daemon in that cgroup
/// (cgroup v2's no-internal-process rule: 219/CGROUP), so the daemon stops
/// here, saying what to do. Non-systemd hosts (OpenRC, runit, s6, Buildroot)
/// and standalone `kiri daemon --node` skip the unit-cgroup guard.
#[cfg(target_os = "linux")]
pub fn check_at_start() -> Result<(), String> {
    let _ = cri_toml()?;
    if !node_mode() {
        return Ok(());
    }
    let systemd_running = std::path::Path::new("/run/systemd/system").is_dir();
    if !systemd_running {
        return Ok(());
    }
    let own = std::fs::read_to_string("/proc/self/cgroup").map_err(|e| format!("/proc/self/cgroup: {e}"))?;
    if let Err((unit, enabled)) = check_unit_cgroup_for_node(true, true, &own, subtree_control) {
        crate::diag::error!("controllers in the unit's cgroup", cgroup = &unit, controllers = &enabled);
        return Err("kiri.service has controllers enabled in its own cgroup: run `kiri node enable` again".into());
    }
    Ok(())
}

/// `kiri node enable | disable [--yes]`.
pub fn run(args: &[String]) -> io::Result<()> {
    let usage = || io::Error::new(io::ErrorKind::InvalidInput, USAGE);
    let (on, rest) = match args.first().map(String::as_str) {
        Some("enable") => (true, &args[1..]),
        Some("disable") => (false, &args[1..]),
        Some("-h" | "--help" | "help") => {
            println!("{USAGE}");
            return Ok(());
        }
        _ => return Err(usage()),
    };
    let yes = match rest {
        [] => false,
        [y] if y == "--yes" || y == "-y" => true,
        _ => return Err(usage()),
    };
    #[cfg(target_os = "linux")]
    return switch(on, yes);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (on, yes);
        Err(io::Error::other("node mode is for Linux hosts. Here Kiri's engine runs in a VM, where `kiri k8s start` runs Kubernetes"))
    }
}

/// Non-systemd `kiri node enable | disable`: updates `cri_path` without
/// `systemctl` and returns the user-facing status message.
#[cfg(any(target_os = "linux", all(unix, test)))]
fn switch_standalone_at(
    cri_path: &str,
    on: bool,
    yes: bool,
    running: usize,
    alive: bool,
    stop_pods: impl FnOnce() -> io::Result<()>,
) -> io::Result<String> {
    let verb = if on { "enable" } else { "disable" };
    let text = match std::fs::read_to_string(cri_path) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(io::Error::new(e.kind(), format!("{cri_path}: {e}"))),
    };
    let new = with_node(text.as_deref(), on).map_err(io::Error::other)?;
    if !on && alive {
        let flag = if running > 0 { " --yes" } else { "" };
        return Err(io::Error::other(format!(
            "kiri daemon is running: stop your kiri daemon service first (for example `rc-service kiri stop`), then run `kiri node disable{flag}`. If your service passes `--node` (such as KIRI_OPTS in /etc/conf.d/kiri), remove it before starting Kiri again"
        )));
    }
    if running > 0 && !yes {
        return Err(io::Error::other(format!(
            "{running} container(s) run here (pod sandboxes count): {} stops them. Run `kiri node {verb} --yes` to update {cri_path}{}",
            if on { "restarting Kiri to turn node mode on" } else { "turning node mode off" },
            if on { ", then restart your kiri daemon service" } else { " and stop live pod keepers" }
        )));
    }
    if !on {
        stop_pods()?;
    }
    write_file(cri_path, new.as_deref())?;
    Ok(if on {
        if alive {
            format!("Node mode is on in {cri_path} (non-systemd host): restart your kiri daemon service (for example `rc-service kiri restart`) so containers run under /sys/fs/cgroup/kiri, CRI pods under /sys/fs/cgroup/kiri-pods, and ports 80 and 443 stay free")
        } else {
            format!("Node mode is on in {cri_path} (non-systemd host): start kiri daemon via your init system (for example `rc-service kiri start` or `kiri daemon --node`); containers will run under /sys/fs/cgroup/kiri, CRI pods under /sys/fs/cgroup/kiri-pods, and ports 80 and 443 stay free")
        }
    } else {
        format!("Node mode is off in {cri_path} (non-systemd host). If your init script or supervisor passes `--node` (such as KIRI_OPTS=\"--node\" in /etc/conf.d/kiri), set KIRI_OPTS=\"\" or remove `--node` before starting Kiri again")
    })
}

#[cfg(target_os = "linux")]
fn switch(on: bool, yes: bool) -> io::Result<()> {
    let verb = if on { "enable" } else { "disable" };
    // SAFETY: geteuid cannot fail.
    if unsafe { libc::geteuid() } != 0 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, format!("run it as root: sudo kiri node {verb}")));
    }
    if crate::daemon::rofs::is_wsl() {
        return Err(io::Error::other("in WSL, Kiri's engine belongs to Kiri for Windows: node mode is for Linux hosts"));
    }
    if !std::path::Path::new("/run/systemd/system").is_dir() {
        let keeper_root = crate::daemon::keepers::default_root();
        let alive = crate::client::alive() || crate::daemon::keepers::daemon_lock_held(&keeper_root);
        let msg = switch_standalone_at(CRI_TOML, on, yes, running_containers(), alive, || {
            let has_keepers = !crate::daemon::keepers::list_live_keepers(&keeper_root).is_empty();
            if has_keepers || crate::keeper_cli::has_cached_cni() {
                crate::keeper_cli::stop_node_pods_offline_best_effort_cni()?;
            }
            Ok(())
        })?;
        if on {
            ensure_selinux_runtime_exec_label();
        }
        println!("{msg}");
        return Ok(());
    }
    switch_systemd(on, yes, verb)
}

#[cfg(target_os = "linux")]
fn switch_systemd(on: bool, yes: bool, verb: &str) -> io::Result<()> {
    use crate::hostaccess::{must, tool_cmd};
    let systemctl = preflight_systemd()?;
    let sc = |args: &[&str]| must(tool_cmd(&systemctl).args(args).stdin(std::process::Stdio::null()), &format!("systemctl {}", args.join(" ")));
    let text = match std::fs::read_to_string(CRI_TOML) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(io::Error::new(e.kind(), format!("{CRI_TOML}: {e}"))),
    };
    let new = with_node(text.as_deref(), on).map_err(io::Error::other)?;
    let running = running_containers();
    if running > 0 && !yes {
        return Err(io::Error::other(format!(
            "{running} container(s) run here (pod sandboxes count): Kiri restarts to turn node mode {}, which stops them. Run `kiri node {verb} --yes` to go ahead",
            if on { "on" } else { "off" }
        )));
    }
    // Taken before the stop: an inactive unit shows none.
    let cgroup = Some(show(&systemctl, "ControlGroup")).filter(|c| c.starts_with('/')).unwrap_or_else(|| "/system.slice/kiri.service".into());
    sc(&["stop", "kiri"])?;
    // Piece 3s-2 (design.md K12): now that kiri.service is stopped (releasing
    // daemon.lock so kubelet cannot recreate pods) and BEFORE unit_empty's
    // SIGKILL fallback (since pod keepers live in kiri.service's cgroup under
    // KillMode=process), shut down surviving keepers and release cached CNI
    // leases via DEL. Keeper shutdown errors remain fatal; missing or broken
    // CNI plugins warn and preserve their cache file rather than blocking
    // `kiri node enable` / `disable`.
    let has_keepers = !crate::daemon::keepers::list_live_keepers(&crate::daemon::keepers::default_root()).is_empty();
    if has_keepers || crate::keeper_cli::has_cached_cni() {
        crate::keeper_cli::stop_node_pods_offline_best_effort_cni().map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("{e} (kiri.service is stopped; run `systemctl start kiri` after resolving)"),
            )
        })?;
    }
    // With node.conf already in place (enable run again), what the daemon
    // left keeps running after the stop: it gets a moment, then SIGKILL.
    if !unit_empty(&cgroup, 10) {
        let _ = sc(&["kill", "--kill-who=all", "--signal=SIGKILL", "kiri"]);
        if !unit_empty(&cgroup, 10) {
            return Err(io::Error::other(format!("processes still run in {cgroup} after `systemctl stop kiri`")));
        }
    }
    // node.conf only with the flag: KillMode=process with today's layout
    // breaks the next restart, the other way round is today's KillMode.
    if on {
        write_file(CRI_TOML, new.as_deref())?;
        write_file(NODE_CONF, Some(NODE_CONF_TEXT))?;
    } else {
        write_file(NODE_CONF, None)?;
        let _ = std::fs::remove_dir(std::path::Path::new(NODE_CONF).parent().unwrap_or(std::path::Path::new("/")));
        write_file(CRI_TOML, new.as_deref())?;
    }
    sc(&["daemon-reload"])?;
    let _ = sc(&["reset-failed", "kiri"]);
    if on {
        ensure_selinux_runtime_exec_label();
        // Fresh headless .deb/.rpm installs leave kiri.service disabled; enable
        // it here so a Kubernetes node starts Kiri automatically across reboots.
        sc(&["enable", "--now", "kiri"])?;
    } else {
        sc(&["start", "kiri"])?;
    }
    wait_up(&systemctl)?;
    // Off, the unit's own KillMode, whatever it is, only not node.conf's.
    let kill_mode = show(&systemctl, "KillMode");
    if on != (kill_mode == "process") {
        return Err(io::Error::other(format!("kiri.service has KillMode={kill_mode} with node mode {}: another drop-in sets it (systemctl cat kiri)", if on { "on" } else { "off" })));
    }
    let enabled = subtree_control(&show(&systemctl, "ControlGroup"));
    if on && !enabled.is_empty() {
        return Err(io::Error::other(format!("kiri.service's cgroup still hands down controllers ({enabled}): stop it and run `kiri node enable` again")));
    }
    println!(
        "{}",
        if on {
            "Node mode is on: kiri.service runs with KillMode=process, containers run under /sys/fs/cgroup/kiri, and container domains are off by default so ports 80 and 443 stay free"
        } else {
            "Node mode is off: kiri.service is back to its own settings"
        }
    );
    Ok(())
}

/// On SELinux hosts with `container-selinux`, best-effort labels `kiri` and
/// sibling `kiri-init` as `container_runtime_exec_t` so systemd launches
/// `kiri.service` in `container_runtime_t` (matching containerd/crio/runc and
/// permitting `spc_t` transitions for privileged pods). No-op when SELinux is
/// absent or `container-selinux` is not installed.
#[cfg(target_os = "linux")]
fn ensure_selinux_runtime_exec_label() {
    if !std::path::Path::new("/sys/fs/selinux/enforce").exists() {
        return;
    }
    let Some(chcon) = crate::hostaccess::find_tool("chcon") else {
        return;
    };
    let mut targets = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let init = dir.join("kiri-init");
            if init.is_file() {
                targets.push(init);
            }
        }
        targets.push(exe);
    }
    for bin in ["/usr/bin/kiri", "/usr/bin/kiri-init"] {
        let p = std::path::PathBuf::from(bin);
        if p.is_file() && !targets.contains(&p) {
            targets.push(p);
        }
    }
    if targets.is_empty() {
        return;
    }
    let mut cmd = crate::hostaccess::tool_cmd(&chcon);
    cmd.args(["-t", "container_runtime_exec_t"]);
    for t in &targets {
        cmd.arg(t);
    }
    let _ = cmd.stdin(std::process::Stdio::null()).output();
}

/// Verifies `systemctl` and `kiri.service` on a systemd host.
#[cfg(target_os = "linux")]
fn preflight_systemd() -> io::Result<std::path::PathBuf> {
    let systemctl = crate::hostaccess::find_tool("systemctl").ok_or_else(|| io::Error::other("systemctl not found in system directories"))?;
    if show(&systemctl, "LoadState") != "loaded" {
        return Err(io::Error::other("kiri.service is not installed: install the kiri package first"));
    }
    Ok(systemctl)
}

/// One property of `kiri.service`.
#[cfg(target_os = "linux")]
fn show(systemctl: &std::path::Path, property: &str) -> String {
    crate::hostaccess::tool_cmd(systemctl)
        .args(["show", "kiri", "-p", property, "--value"])
        .stdin(std::process::Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .unwrap_or_default()
}

/// Verifies that `cg` lies strictly beneath `cgroup_root` with only normal path
/// components and no symlink at any intermediate or final component.
#[cfg(any(target_os = "linux", all(unix, test)))]
fn is_safe_cgroup_under_root(cg: &std::path::Path, cgroup_root: &std::path::Path) -> bool {
    let Ok(rel) = cg.strip_prefix(cgroup_root) else {
        return false;
    };
    let mut cur = cgroup_root.to_path_buf();
    let mut depth = 0usize;
    for comp in rel.components() {
        let std::path::Component::Normal(part) = comp else {
            return false;
        };
        cur.push(part);
        if !std::fs::symlink_metadata(&cur).is_ok_and(|m| !m.file_type().is_symlink()) {
            return false;
        }
        depth += 1;
    }
    depth > 0
}

/// Counts populated agent container cgroups from `<data_root>/agent.cgroup`
/// (64-hex child dirs) and `<data_root>/agent.cgroups` (custom cgroup parents
/// recorded one path per line), deduplicating paths and confining reads to
/// non-symlink paths strictly beneath `cgroup_root`.
#[cfg(any(target_os = "linux", all(unix, test)))]
fn count_agent_containers_at(data_root: &std::path::Path, cgroup_root: &std::path::Path) -> usize {
    use std::collections::HashSet;
    let is_populated = |cg: &std::path::Path| -> bool {
        std::fs::read_to_string(cg.join("cgroup.events")).is_ok_and(|s| s.lines().any(|l| l == "populated 1"))
    };
    let mut seen = HashSet::new();
    if let Ok(dir_str) = std::fs::read_to_string(data_root.join("agent.cgroup")) {
        let dir = std::path::Path::new(dir_str.trim());
        if is_safe_cgroup_under_root(dir, cgroup_root)
            && let Ok(entries) = std::fs::read_dir(dir)
        {
            for entry in entries.flatten() {
                if !entry.file_name().to_str().is_some_and(|n| n.len() == 64 && n.bytes().all(|b| b.is_ascii_hexdigit())) {
                    continue;
                }
                let p = entry.path();
                if is_safe_cgroup_under_root(&p, cgroup_root) && is_populated(&p) {
                    seen.insert(p);
                }
            }
        }
    }
    if let Ok(extra) = std::fs::read_to_string(data_root.join("agent.cgroups")) {
        for line in extra.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let p = std::path::PathBuf::from(line);
            if is_safe_cgroup_under_root(&p, cgroup_root) && is_populated(&p) {
                seen.insert(p);
            }
        }
    }
    seen.len()
}

/// Containers running on this engine, pod sandboxes among them: populated
/// node-agent container cgroups (default and custom cgroup parents) plus live
/// per-pod keepers (Piece 3s-2, K12).
#[cfg(target_os = "linux")]
fn running_containers() -> usize {
    let keepers = crate::daemon::keepers::list_live_keepers(&crate::daemon::keepers::default_root()).len();
    let agent_ctrs = count_agent_containers_at(std::path::Path::new("/var/lib/kiri"), std::path::Path::new("/sys/fs/cgroup"));
    keepers + agent_ctrs
}

/// Waits up to `secs` for the unit's cgroup to hold no process.
#[cfg(target_os = "linux")]
fn unit_empty(cgroup: &str, secs: u64) -> bool {
    let events = format!("/sys/fs/cgroup{cgroup}/cgroup.events");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    loop {
        match std::fs::read_to_string(&events) {
            Ok(s) if s.lines().any(|l| l == "populated 1") => {}
            _ => return true,
        }
        if std::time::Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Waits for the engine to answer, or the unit to fail.
#[cfg(target_os = "linux")]
fn wait_up(systemctl: &std::path::Path) -> io::Result<()> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while std::time::Instant::now() < deadline {
        if !matches!(show(systemctl, "ActiveState").as_str(), "active" | "activating") {
            break;
        }
        if crate::client::alive() {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    Err(io::Error::other("Kiri's engine didn't start: journalctl -u kiri says why"))
}

/// Writes a root-owned 0644 file whole (temporary file, fsync, rename), or
/// removes it (`None`).
#[cfg(any(target_os = "linux", all(unix, test)))]
fn write_file(path: &str, text: Option<&str>) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    let path = std::path::Path::new(path);
    let err = |e: io::Error| io::Error::new(e.kind(), format!("{}: {e}", path.display()));
    let Some(text) = text else {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(err(e)),
            _ => Ok(()),
        };
    };
    let dir = path.parent().unwrap_or(std::path::Path::new("/"));
    std::fs::DirBuilder::new().recursive(true).mode(0o755).create(dir).map_err(err)?;
    let tmp = dir.join(format!(".{}.{}", path.file_name().and_then(|n| n.to_str()).unwrap_or("new"), std::process::id()));
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o644).open(&tmp).map_err(err)?;
    let written = f.write_all(text.as_bytes()).and_then(|()| f.sync_all()).and_then(|()| std::fs::rename(&tmp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written.map_err(err)?;
    std::fs::File::open(dir).and_then(|d| d.sync_all()).map_err(err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_node_and_the_other_known_keys() {
        let c = CriToml::parse("# a node\nnode = true # on\nseccomp_root = '/var/lib/kubelet/seccomp'\n").unwrap();
        assert!(c.node());
        assert_eq!(c.string("seccomp_root"), Some("/var/lib/kubelet/seccomp"));
        assert!(!CriToml::parse("node = false").unwrap().node());
        assert!(!CriToml::parse("").unwrap().node());
        assert_eq!(CriToml::parse("seccomp_root = \"/x\"").unwrap().string("seccomp_root"), Some("/x"));
    }

    #[test]
    fn refuses_what_it_cannot_read_rather_than_skipping_it() {
        for bad in [
            "nodes = true",
            "node = yes",
            "node = \"true\"",
            "node = true\nnode = false",
            "node = true false",
            "[cri]\nnode = true",
            "node",
            "seccomp_root = \"/a\\\\b\"",
            "seccomp_root = /x",
        ] {
            assert!(CriToml::parse(bad).is_err(), "{bad:?} parsed");
        }
        assert!(CriToml::parse("nodes = true").unwrap_err().contains("line 1: unknown key \"nodes\""));
    }

    #[test]
    fn enable_and_disable_change_only_the_node_line() {
        assert_eq!(with_node(None, true).unwrap().as_deref(), Some("node = true\n"));
        assert_eq!(with_node(Some("node = true\n"), false).unwrap(), None);
        let other = "# kubelet --root-dir=/data\nseccomp_root = \"/data/seccomp\"\n";
        let on = with_node(Some(other), true).unwrap().unwrap();
        assert_eq!(on, format!("node = true\n{other}"));
        assert_eq!(with_node(Some(&on), true).unwrap().unwrap(), on);
        assert_eq!(with_node(Some(&on), false).unwrap().as_deref(), Some(other));
        assert_eq!(with_node(Some("node = false\n# node = true\n"), true).unwrap().as_deref(), Some("node = true\n# node = true\n"));
        assert!(with_node(Some("node = maybe\n"), true).is_err());
    }

    #[test]
    fn the_unit_cgroup_is_the_service_above_the_daemon() {
        assert_eq!(unit_cgroup("0::/system.slice/kiri.service\n"), "/system.slice/kiri.service");
        assert_eq!(unit_cgroup("0::/system.slice/kiri.service/kiri-host\n"), "/system.slice/kiri.service");
        assert_eq!(unit_cgroup("12:pids:/x\n0::/user.slice/user-1000.slice/session-3.scope\n"), "/user.slice/user-1000.slice/session-3.scope");
        assert_eq!(unit_cgroup("0::/system.slice/kiri.services-x\n"), "/system.slice/kiri.services-x");
        assert_eq!(unit_cgroup(""), "/");
    }

    #[test]
    fn non_systemd_node_mode_skips_service_unit_cgroup_guard_and_updates_cri_toml() {
        // Non-systemd hosts (Alpine/OpenRC, runit, s6, Buildroot) run in `/` or
        // non-.service cgroups where root subtree_control is always populated.
        assert_eq!(service_unit_cgroup("0::/\n"), None);
        assert_eq!(service_unit_cgroup("0::/openrc.kiri\n"), None);
        assert_eq!(service_unit_cgroup("0::/user.slice/user-0.slice/session-1.scope\n"), None);
        assert_eq!(service_unit_cgroup("0::/system.slice/kiri.service/kiri-host\n").as_deref(), Some("/system.slice/kiri.service"));

        // Outside systemd or outside a *.service cgroup: check passes without touching subtree_control.
        assert_eq!(check_unit_cgroup_for_node(true, false, "0::/\n", |_| panic!("must not check outside systemd")), Ok(()));
        assert_eq!(check_unit_cgroup_for_node(true, false, "0::/system.slice/kiri.service\n", |_| panic!("must not check outside systemd")), Ok(()));
        assert_eq!(check_unit_cgroup_for_node(true, true, "0::/user.slice/user-0.slice/session-1.scope\n", |_| panic!("must not check outside *.service")), Ok(()));
        assert_eq!(check_unit_cgroup_for_node(false, true, "0::/system.slice/kiri.service\n", |_| panic!("must not check outside node mode")), Ok(()));

        // Inside a systemd *.service unit: empty subtree_control passes, populated fails.
        assert_eq!(check_unit_cgroup_for_node(true, true, "0::/system.slice/kiri.service\n", |_| String::new()), Ok(()));
        assert_eq!(
            check_unit_cgroup_for_node(true, true, "0::/system.slice/kiri.service/kiri-host\n", |_| "cpu memory pids".into()),
            Err(("/system.slice/kiri.service".into(), "cpu memory pids".into()))
        );

        #[cfg(unix)]
        {
            let dir = std::env::temp_dir().join(format!("kiri-node-standalone-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let cri = dir.join("etc/kiri/cri.toml");
            let cri_str = cri.to_str().unwrap();

            // Enable writes node = true and preserves other settings.
            let msg = switch_standalone_at(cri_str, true, false, 0, false, || Ok(())).unwrap();
            assert!(msg.contains("non-systemd host") && msg.contains("kiri daemon --node") && msg.contains("kiri-pods"), "{msg}");
            assert_eq!(std::fs::read_to_string(&cri).unwrap(), "node = true\n");

            // Disable refuses while the daemon is still running (even with --yes)
            // so kubelet cannot recreate pods before the supervisor stops Kiri.
            let err = switch_standalone_at(cri_str, false, true, 2, true, || panic!("must not stop pods while daemon is alive")).unwrap_err();
            assert!(err.to_string().contains("stop your kiri daemon service first") && err.to_string().contains("kiri node disable --yes"), "{err}");
            assert!(cri.exists(), "cri.toml must remain untouched when disable refuses");

            // Once stopped, disable still requires --yes when containers/keepers run.
            let err = switch_standalone_at(cri_str, false, false, 2, false, || panic!("must not stop without --yes")).unwrap_err();
            assert!(err.to_string().contains("kiri node disable --yes"), "{err}");

            // Disable with --yes while stopped stops keepers, removes empty cri.toml,
            // and reminds the user to drop `--node` / KIRI_OPTS if configured.
            let mut stopped = false;
            let msg = switch_standalone_at(cri_str, false, true, 2, false, || {
                stopped = true;
                Ok(())
            })
            .unwrap();
            assert!(stopped, "disable --yes must stop live keepers");
            assert!(msg.contains("Node mode is off") && msg.contains("KIRI_OPTS=\"\""), "{msg}");
            assert!(!cri.exists(), "empty cri.toml should be removed on disable");

            // count_agent_containers_at counts both default agent.cgroup containers
            // and custom cgroup parents recorded in agent.cgroups, deduplicating
            // overlaps and ignoring unpopulated, out-of-tree, or symlink paths.
            let data = dir.join("var/lib/kiri");
            let cg_root = dir.join("sys/fs/cgroup");
            let default_dir = cg_root.join("kiri");
            let id1 = "a".repeat(64);
            let id2 = "b".repeat(64);
            let c1 = default_dir.join(&id1);
            let c2 = default_dir.join(&id2);
            let custom = cg_root.join("custom.slice").join(&id2);
            let outside = dir.join("outside-cg");
            let outside_nested = outside.join("nested-ctr");
            let link_cg = cg_root.join("link-cg");
            std::fs::create_dir_all(&data).unwrap();
            for p in [&c1, &c2, &custom, &outside, &outside_nested] {
                std::fs::create_dir_all(p).unwrap();
            }
            std::fs::write(c1.join("cgroup.events"), "populated 1\n").unwrap();
            std::fs::write(c2.join("cgroup.events"), "populated 0\n").unwrap();
            std::fs::write(custom.join("cgroup.events"), "populated 1\n").unwrap();
            std::fs::write(outside.join("cgroup.events"), "populated 1\n").unwrap();
            std::fs::write(outside_nested.join("cgroup.events"), "populated 1\n").unwrap();
            std::os::unix::fs::symlink(&outside, &link_cg).unwrap();
            std::fs::write(data.join("agent.cgroup"), format!("{}\n", default_dir.display())).unwrap();
            std::fs::write(
                data.join("agent.cgroups"),
                format!(
                    "{}\n{}\n{}\n{}\n{}\n{}/../outside-cg\n",
                    c1.display(),
                    custom.display(),
                    custom.display(),
                    link_cg.display(),
                    link_cg.join("nested-ctr").display(),
                    cg_root.display(),
                ),
            )
            .unwrap();
            assert_eq!(count_agent_containers_at(&data, &cg_root), 2);

            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    #[test]
    fn node_conf_is_what_the_design_installs() {
        let conf = include_str!("../../../packaging/linux/kiri.service.d/node.conf");
        let settings: Vec<&str> = conf.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()).collect();
        assert_eq!(settings, ["[Service]", "KillMode=process", "RestartPreventExitStatus=78", "ManagedOOMPreference=omit"]);
    }

    #[test]
    fn parses_seccomp_trusted_roots_and_kubelet_root() {
        let spo = "\
node = true
kubelet_root = \"/mnt/kubelet/\"

[[seccomp_trusted_root]] # Security Profiles Operator
path = \"/var/lib/security-profiles-operator/\"
owners = [0, 65535,] # operator daemon
";
        let c = CriToml::parse(spo).unwrap();
        assert!(c.node());
        assert_eq!(c.kubelet_root(), Some("/mnt/kubelet"));
        assert_eq!(
            c.trusted_seccomp_roots(),
            &[TrustedSeccompRoot {
                path: "/var/lib/security-profiles-operator".into(),
                owners: vec![0, 65535],
            }]
        );

        // with_node preserves [[seccomp_trusted_root]] and kubelet_root intact.
        let disabled = with_node(Some(spo), false).unwrap().unwrap();
        assert!(!CriToml::parse(&disabled).unwrap().node());
        assert_eq!(CriToml::parse(&disabled).unwrap().kubelet_root(), Some("/mnt/kubelet"));
        assert_eq!(CriToml::parse(&disabled).unwrap().trusted_seccomp_roots().len(), 1);
        let reenabled = with_node(Some(&disabled), true).unwrap().unwrap();
        assert!(CriToml::parse(&reenabled).unwrap().node());
        assert_eq!(CriToml::parse(&reenabled).unwrap().trusted_seccomp_roots().len(), 1);

        // Backwards compatibility: existing seccomp_root paths with interior `//`
        // still parse cleanly (including when node = false), and error messages
        // do not duplicate the CRI_TOML path prefix.
        let compat = CriToml::parse("node = false\nseccomp_root = \"/var/lib//kubelet/seccomp\"\n").unwrap();
        assert!(!compat.node());
        assert_eq!(compat.string("seccomp_root"), Some("/var/lib//kubelet/seccomp"));
        let err = CriToml::parse("kubelet_root = \"/dev\"").unwrap_err();
        assert_eq!(err.matches(CRI_TOML).count(), 1, "error should not repeat CRI_TOML: {err}");

        // Invalid kubelet_root, invalid trusted root tables, and duplicate paths fail fast.
        for bad in [
            "kubelet_root = \"/\"",
            "kubelet_root = \"/dev\"",
            "kubelet_root = \"/dev/kubelet\"",
            "kubelet_root = \"/proc/kubelet\"",
            "kubelet_root = \"/sys/kubelet\"",
            "kubelet_root = \"/mnt/../etc\"",
            "kubelet_root = \"/mnt//kubelet\"",
            "kubelet_root = \"relative/path\"",
            "seccomp_root = \"/\"",
            "[[other_table]]\npath = \"/a\"\nowners = [0]",
            "[[seccomp_trusted_root]] trailing\npath = \"/a\"\nowners = [0]",
            "[[seccomp_trusted_root]]\npath = \"/a\"",
            "[[seccomp_trusted_root]]\nowners = [0]",
            "[[seccomp_trusted_root]]\npath = \"/a\"\nowners = []",
            "[[seccomp_trusted_root]]\npath = \"/a\"\nowners = [0,,1]",
            "[[seccomp_trusted_root]]\npath = \"/a\"\nowners = [+0]",
            "[[seccomp_trusted_root]]\npath = \"/a\"\nowners = [4294967295]",
            "[[seccomp_trusted_root]]\npath = \"/a\"\nowners = [0]\nnode = true",
            "kubelet_root = \"/mnt/kubelet\"\n[[seccomp_trusted_root]]\npath = \"/mnt/kubelet/seccomp\"\nowners = [0]",
            "[[seccomp_trusted_root]]\npath = \"/var/lib/kubelet/seccomp\"\nowners = [0]",
            "[[seccomp_trusted_root]]\npath = \"/a\"\nowners = [0]\n[[seccomp_trusted_root]]\npath = \"/a/\"\nowners = [1]",
        ] {
            assert!(CriToml::parse(bad).is_err(), "{bad:?} parsed");
        }

        // allowed_device_host_path accepts all built-in distro roots and custom kubelet_root,
        // while rejecting traversal, exact root paths, and forbidden custom roots.
        for ok in [
            "/dev/null",
            "/var/lib/kubelet/plugins/csi/vol1",
            "/var/lib/k0s/kubelet/plugins/csi/vol1",
            "/var/lib/rancher/k3s/agent/kubelet/plugins/csi/vol1",
            "/var/lib/rancher/rke2/agent/kubelet/plugins/csi/vol1",
            "/var/snap/microk8s/common/var/lib/kubelet/plugins/csi/vol1",
        ] {
            assert!(allowed_device_host_path(ok, None), "{ok} should be allowed");
        }
        assert!(allowed_device_host_path("/mnt/kubelet/plugins/csi/vol1", Some("/mnt/kubelet")));
        assert!(!allowed_device_host_path("/mnt/kubelet/plugins/csi/vol1", None));
        assert!(!allowed_device_host_path("/mnt/kubelet/", Some("/mnt/kubelet")));
        assert!(!allowed_device_host_path("/mnt/kubelet/../dev/sda", Some("/mnt/kubelet")));
        assert!(!allowed_device_host_path("/etc/passwd", Some("/")));
        assert!(!allowed_device_host_path("/proc/1/mem", Some("/proc")));
    }
}
