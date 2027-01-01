//! The Machines page backend shared by macOS, Linux (`crates/kiri/src/ui/mod.rs`)
//! and Windows (`crates/kiri-win/src/engine.rs` via `#[path]`).
//!
//! Handles host metadata (`machineinfo`), creating a machine with live download
//! progress and clear failure reporting (`machinecreate`), live settings updates
//! and rename (`machineupdate`), and native folder/file picker callbacks
//! (`picked_folder`, `picked_file`).

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::client;

const LABEL: &str = "dev.kiri.machine";
const LABEL_DISTRO: &str = "dev.kiri.machine.distro";
const LABEL_HOME: &str = "dev.kiri.machine.home";
const LABEL_FOLDER: &str = "dev.kiri.machine.folder";
const LABEL_SYSTEMD: &str = "dev.kiri.machine.systemd";
const LABEL_ARCH: &str = "dev.kiri.machine.arch";
const LABEL_AUTOPORTS: &str = "dev.kiri.machine.autoports";
const LABEL_STORAGE: &str = "dev.kiri.machine.storage";
const LABEL_MOUNTS: &str = "dev.kiri.machine.mounts";
const LABEL_DOCKER: &str = "dev.kiri.machine.docker";
const LABEL_SSH_AGENT: &str = "dev.kiri.machine.ssh_agent";
const LABEL_HOST_BRIDGE: &str = "dev.kiri.machine.host_bridge";
const LABEL_SNAP: &str = "dev.kiri.machine.snapshot";
const LABEL_SNAP_MACHINE: &str = "dev.kiri.machine.snapshot.machine";
const DOCKER_SOCK: &str = "/var/run/docker.sock";
const SSH_AGENT_SOCK: &str = "/run/host-services/ssh-auth.sock";
const HOST_BRIDGE_SOCK: &str = "/run/host-services/host-bridge.sock";
const SSH_MARKER: &str = "# Added by Kiri";
const SNAP_REPO_PREFIX: &str = "kiri-machine-snap/";
const BASE_REPO_PREFIX: &str = "kiri-machine-base/";
const DISTRO_REPO_PREFIX: &str = "kiri-machine-distro/";

const DISTROS: [(&str, &str); 7] = [
    ("ubuntu", "ubuntu:24.04"),
    ("debian", "debian:trixie"),
    ("alpine", "alpine:3.22"),
    ("fedora", "fedora:44"),
    ("arch", "archlinux:latest"),
    ("rocky", "rockylinux:9"),
    ("opensuse", "opensuse/tumbleweed:latest"),
];

const WAIT_USER_CMD: &str = "for i in $(seq 1800); do [ -f /run/kiri-ready ] && [ -s /etc/sudoers.d/kiri ] && id -u \"$(cut -d' ' -f1 /etc/sudoers.d/kiri)\" >/dev/null 2>&1 && exit 0; sleep 0.1; done; exit 1";

pub(crate) fn is_machine_cmd(cmd: &str) -> bool {
    matches!(
        cmd,
        "machineinfo"
            | "machinecreate"
            | "machineupdate"
            | "machinedelete"
            | "machineports"
            | "machinessh"
            | "machinesetup"
            | "machineclone"
            | "machinesnapshots"
            | "machineexport"
    )
}

pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && !name.starts_with('-') && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn valid_snapshot_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn machine_repo_slug(name: &str) -> String {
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

/// Sanitizes an IPC-supplied default filename for native Save dialogs across
/// macOS, GTK (Linux), and Windows so path separators, NUL bytes, control
/// characters, or reserved Windows filename characters can never panic or fail.
pub(crate) fn sanitize_export_filename(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("").trim();
    let cleaned: String = base
        .chars()
        .filter(|&c| !c.is_control() && !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() || trimmed.len() > 128 {
        return "machine.tar.gz".to_owned();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") || lower.ends_with(".tar") {
        trimmed.to_owned()
    } else {
        format!("{trimmed}.tar.gz")
    }
}

fn snapshot_repo(machine: &str) -> String {
    format!("{SNAP_REPO_PREFIX}{}", machine_repo_slug(machine))
}

fn base_repo(machine: &str) -> String {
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

fn distro_cache_ref(from_image: &str, tag: &str, arch: Option<&str>) -> Option<(String, String)> {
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

fn image_arch_matches(r: &client::Response, from_image: &str, arch: Option<&str>) -> bool {
    let want = effective_want_arch(from_image, arch);
    let got = r.json()["Architecture"].as_str().map(str::to_owned);
    !matches!((want, got.as_deref()), (Some(w), Some(g)) if !g.is_empty() && w != g)
}

fn pull_image_lock(key: &str) -> std::sync::Arc<std::sync::Mutex<()>> {
    use std::sync::{Arc, Mutex, OnceLock};
    static LOCKS: OnceLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map.lock().unwrap_or_else(|e| e.into_inner());
    guard.entry(key.to_owned()).or_insert_with(|| Arc::new(Mutex::new(()))).clone()
}

fn pin_orig_image_backup_with<F>(old_id: &str, req: &mut F) -> io::Result<String>
where
    F: FnMut(&str, &str, Option<&Value>) -> io::Result<client::Response>,
{
    let backup_tag = unique_tag_suffix();
    let backup_ref = format!("{DISTRO_BACKUP_REPO}:{backup_tag}");
    let pin_path = format!(
        "/images/{}/tag?repo={}&tag={}",
        urlish(old_id),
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

fn restore_orig_image_backup_with<F>(
    source: &str,
    from_image: &str,
    source_tag: &str,
    old_id: &str,
    backup_ref: &str,
    cur_id: Option<&str>,
    req: &mut F,
) -> io::Result<()>
where
    F: FnMut(&str, &str, Option<&Value>) -> io::Result<client::Response>,
{
    if cur_id == Some(old_id) {
        let _ = req("DELETE", &format!("/images/{}", urlish(backup_ref)), None);
        return Ok(());
    }
    let restore_path = format!(
        "/images/{}/tag?repo={}&tag={}",
        urlish(backup_ref),
        urlish(from_image),
        urlish(source_tag)
    );
    match req("POST", &restore_path, None) {
        Ok(r) if r.ok() => {
            let _ = req("DELETE", &format!("/images/{}", urlish(backup_ref)), None);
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

fn tag_into_machine_cache_with<F>(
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
    F: FnMut(&str, &str, Option<&Value>) -> io::Result<client::Response>,
{
    let cache_full = format!("{cache_repo}:{cache_tag}");
    let pulled_id = if untag_if_new || backup_ref.is_some() {
        req("GET", &format!("/images/{}/json", urlish(source)), None)
            .ok()
            .filter(|r| r.status == 200)
            .and_then(|r| r.json()["Id"].as_str().map(str::to_owned))
    } else {
        None
    };
    let tag_source = pulled_id.as_deref().unwrap_or(source);
    let tag_path = format!(
        "/images/{}/tag?repo={}&tag={}",
        urlish(tag_source),
        urlish(cache_repo),
        urlish(cache_tag)
    );
    let tag_ok = req("POST", &tag_path, None).is_ok_and(|r| r.ok());
    let cache_ready = if tag_ok {
        true
    } else {
        req("GET", &format!("/images/{}/json", urlish(&cache_full)), None)
            .is_ok_and(|r| r.status == 200 && image_arch_matches(&r, from_image, arch))
    };

    if let (Some(old_id), Some(bref)) = (orig_raw_id, backup_ref) {
        restore_orig_image_backup_with(source, from_image, source_tag, old_id, bref, pulled_id.as_deref(), req)?;
    } else if untag_if_new && cache_ready {
        let still_ours = match pulled_id.as_deref() {
            Some(pid) => req("GET", &format!("/images/{}/json", urlish(source)), None)
                .ok()
                .filter(|r| r.status == 200)
                .and_then(|r| r.json()["Id"].as_str().map(|id| id == pid))
                .unwrap_or(false),
            None => false,
        };
        if still_ours {
            let _ = req("DELETE", &format!("/images/{}", urlish(source)), None);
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

fn pin_orig_image_backup(old_id: &str) -> io::Result<String> {
    pin_orig_image_backup_with(old_id, &mut |m, p, b| client::request(m, p, b))
}

fn restore_orig_image_backup(source: &str, from_image: &str, source_tag: &str, old_id: &str, backup_ref: &str, cur_id: Option<&str>) -> io::Result<()> {
    restore_orig_image_backup_with(source, from_image, source_tag, old_id, backup_ref, cur_id, &mut |m, p, b| {
        client::request(m, p, b)
    })
}

fn tag_into_machine_cache(
    source: &str,
    from_image: &str,
    source_tag: &str,
    cache_repo: &str,
    cache_tag: &str,
    arch: Option<&str>,
    orig_raw_id: Option<&str>,
    backup_ref: Option<&str>,
    untag_if_new: bool,
) -> io::Result<String> {
    tag_into_machine_cache_with(
        source,
        from_image,
        source_tag,
        cache_repo,
        cache_tag,
        arch,
        orig_raw_id,
        backup_ref,
        untag_if_new,
        &mut |m, p, b| client::request(m, p, b),
    )
}

fn snapshot_ref(machine: &str, snap: &str) -> String {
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

fn wait_user_cmd(boot_token: Option<&str>) -> String {
    match boot_token {
        Some(tok) if !tok.is_empty() && tok.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) => format!(
            "for i in $(seq 1800); do [ \"$(cat /run/kiri-ready 2>/dev/null)\" = \"{tok}\" ] && [ -s /etc/sudoers.d/kiri ] && id -u \"$(cut -d' ' -f1 /etc/sudoers.d/kiri)\" >/dev/null 2>&1 && exit 0; sleep 0.1; done; exit 1"
        ),
        _ => WAIT_USER_CMD.to_owned(),
    }
}

pub(crate) fn container_name(name: &str) -> String {
    format!("machine-{name}")
}

fn urlish(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

fn homes_dir() -> &'static str {
    if cfg!(target_os = "macos") {
        "/Users"
    } else if cfg!(target_os = "linux") {
        "/home"
    } else {
        ""
    }
}

#[cfg(unix)]
fn host_user() -> (String, u32, u32) {
    // SAFETY: getuid/getgid have no preconditions.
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

#[cfg(not(unix))]
fn host_user() -> (String, u32, u32) {
    ("root".to_owned(), 0, 0)
}

fn host_home_for(user: &str) -> String {
    if user == "root" || cfg!(windows) {
        "/root".to_owned()
    } else {
        format!("{}/{user}", homes_dir())
    }
}

fn own_home_for(user: &str) -> String {
    if user == "root" || cfg!(windows) {
        "/root".to_owned()
    } else if cfg!(target_os = "linux") {
        format!("/var/home/{user}")
    } else {
        format!("/home/{user}")
    }
}

/// True when `path` is on a FAT/exFAT filesystem that cannot keep Linux
/// permissions or symlinks.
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

#[cfg(target_os = "linux")]
pub(crate) fn is_fat_fs(path: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else { return false };
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(cpath.as_ptr(), &mut stat) } != 0 {
        return false;
    }
    matches!(stat.f_type as u64, 0x4d44 | 0x2011_bab0)
}

#[cfg(windows)]
pub(crate) fn is_fat_fs(path: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{GetVolumeInformationW, GetVolumePathNameW};
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let mut vol = [0u16; 260];
    if unsafe { GetVolumePathNameW(wide.as_ptr(), vol.as_mut_ptr(), vol.len() as u32) } == 0 {
        return false;
    }
    let mut fs = [0u16; 64];
    let ok = unsafe {
        GetVolumeInformationW(
            vol.as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fs.as_mut_ptr(),
            fs.len() as u32,
        )
    };
    if ok == 0 {
        return false;
    }
    let len = fs.iter().position(|&c| c == 0).unwrap_or(fs.len());
    let name = String::from_utf16_lossy(&fs[..len]).to_ascii_lowercase();
    matches!(name.as_str(), "exfat" | "fat" | "fat32" | "fat16")
}

/// Pass native paths directly to the daemon so `daemon/binds.rs` applies
/// the real WSL automount root on Windows (never hardcoding `/mnt/<drive>`).
fn to_engine_bind_path(path: &str) -> String {
    path.to_owned()
}

pub(crate) fn picked_folder(path: Option<PathBuf>, emit: fn(String)) {
    let ev = match path {
        Some(p) => {
            let fat = is_fat_fs(&p);
            json!({"type": "machinepicked", "kind": "dir", "path": p.to_string_lossy(), "fat": fat})
        }
        None => json!({"type": "machinepicked", "kind": "dir", "path": ""}),
    };
    emit(ev.to_string());
}

pub(crate) fn picked_file(path: Option<PathBuf>, emit: fn(String)) {
    let ev = match path {
        Some(p) => json!({"type": "machinepicked", "kind": "file", "path": p.to_string_lossy()}),
        None => json!({"type": "machinepicked", "kind": "file", "path": ""}),
    };
    emit(ev.to_string());
}

pub(crate) fn picked_script(path: Option<PathBuf>, emit: fn(String)) {
    let ev = match path {
        Some(p) => json!({"type": "machinepicked", "kind": "script", "path": p.to_string_lossy()}),
        None => json!({"type": "machinepicked", "kind": "script", "path": ""}),
    };
    emit(ev.to_string());
}

pub(crate) fn picked_save(path: Option<PathBuf>, emit: fn(String)) {
    let ev = match path {
        Some(p) => json!({"type": "machinepicked", "kind": "save", "path": p.to_string_lossy()}),
        None => json!({"type": "machinepicked", "kind": "save", "path": ""}),
    };
    emit(ev.to_string());
}

pub(crate) fn picked_config(path: Option<PathBuf>, emit: fn(String)) {
    let Some(p) = path else {
        emit(json!({"type": "machineconfigloaded", "cancelled": true}).to_string());
        return;
    };
    let file_name = p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "machine.yaml".to_owned());
    let path_str = p.to_string_lossy().into_owned();
    let ev = match crate::machine_config::load_config_file(&p) {
        Ok(cfg) => json!({
            "type": "machineconfigloaded",
            "path": path_str,
            "fileName": file_name,
            "config": crate::machine_config::config_to_ui_json(&cfg),
        }),
        Err(e) => json!({
            "type": "machineconfigloaded",
            "path": path_str,
            "fileName": file_name,
            "error": e.to_string(),
        }),
    };
    emit(ev.to_string());
}

pub(crate) fn handle(cmd: &str, value: &Value, emit: fn(String), refresh: impl FnOnce() + Send + 'static) {
    match cmd {
        "machineinfo" => {
            std::thread::spawn(move || {
                emit_info(emit);
                emit_ssh_status(emit);
            });
        }
        "machinecreate" => {
            let v = value.clone();
            std::thread::spawn(move || create_machine(v, emit, refresh));
        }
        "machineupdate" => {
            let v = value.clone();
            std::thread::spawn(move || update_machine(v, emit, refresh));
        }
        "machinedelete" => {
            let v = value.clone();
            std::thread::spawn(move || delete_machine(v, emit, refresh));
        }
        "machineports" => {
            let id = value["id"].as_str().unwrap_or("").trim().to_owned();
            if !id.is_empty() {
                std::thread::spawn(move || fetch_machine_ports(&id, emit));
            }
        }
        "machinessh" => {
            let v = value.clone();
            std::thread::spawn(move || handle_ssh(v, emit));
        }
        "machinesetup" => {
            let v = value.clone();
            std::thread::spawn(move || retry_setup(v, emit, refresh));
        }
        "machineclone" => {
            let v = value.clone();
            std::thread::spawn(move || clone_machine(v, emit, refresh));
        }
        "machinesnapshots" => {
            let v = value.clone();
            std::thread::spawn(move || handle_snapshots(v, emit, refresh));
        }
        "machineexport" => {
            let v = value.clone();
            std::thread::spawn(move || export_machine(v, emit));
        }
        _ => {}
    }
}

fn fetch_machine_ports(id: &str, emit: fn(String)) {
    let Ok(r) = client::request("GET", &format!("/kiri/machines/{}/ports", urlish(id)), None) else { return };
    if !r.ok() {
        return;
    }
    let v = r.json();
    emit(
        json!({
            "type": "machineports",
            "id": id,
            "auto": v["auto"].as_bool().unwrap_or(true),
            "ports": v["ports"],
        })
        .to_string(),
    );
}

static SSH_CONFIG_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static SSH_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn user_home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE").map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}

fn kiri_ssh_dir() -> Option<PathBuf> {
    Some(user_home_dir()?.join(crate::flavor::STATE.get()).join("ssh"))
}

fn user_ssh_config() -> Option<PathBuf> {
    Some(user_home_dir()?.join(".ssh").join("config"))
}

fn ssh_include_line(cfg: &Path) -> String {
    format!("Include \"{}\" {SSH_MARKER}", cfg.display())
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

impl Drop for SshConfigFileLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            unsafe { libc::flock(self._file.as_raw_fd(), libc::LOCK_UN) };
        }
    }
}

fn lock_ssh_config_file(dir: &Path) -> io::Result<SshConfigFileLock> {
    std::fs::create_dir_all(dir)?;
    let lock_path = dir.join(".config.lock");
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        use std::os::unix::io::AsRawFd;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
        let f = std::fs::OpenOptions::new().create(true).read(true).write(true).mode(0o600).open(&lock_path)?;
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(SshConfigFileLock { _file: f })
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        for _ in 0..80 {
            match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .share_mode(0)
                .open(&lock_path)
            {
                Ok(f) => return Ok(SshConfigFileLock { _file: f }),
                Err(e) if e.raw_os_error() == Some(32) || e.kind() == io::ErrorKind::PermissionDenied => {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::other("another Kiri process is updating SSH config; try again in a moment"))
    }
}

fn write_atomic_0600(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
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
    let seq = SSH_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = parent.join(format!(".kiri-ssh-config-{}-{seq}.tmp", std::process::id()));
    #[cfg(unix)]
    let mut f = {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        if path == target {
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
        std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?
    };
    #[cfg(not(unix))]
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

/// Resolves a machine name to `(container_id, ssh_agent_enabled)` after
/// validating the name syntax and confirming `dev.kiri.machine == name`.
fn resolve_machine_target(name: &str) -> io::Result<(String, bool)> {
    if !valid_name(name) {
        return Err(io::Error::other("a machine name is letters, digits and dashes"));
    }
    let r = client::request("GET", &format!("/containers/{}/json", urlish(&container_name(name))), None)?;
    if !r.ok() {
        return Err(io::Error::other(r.error()));
    }
    let v = r.json();
    if v["Config"]["Labels"][LABEL].as_str() != Some(name) {
        return Err(io::Error::other(format!("{name} is not a Kiri machine")));
    }
    let id = v["Id"].as_str().unwrap_or_default().trim();
    if id.is_empty() {
        return Err(io::Error::other(format!("could not resolve container ID for machine {name}")));
    }
    let ssh_agent = v["Config"]["Labels"][LABEL_SSH_AGENT].as_str() == Some("1");
    Ok((id.to_owned(), ssh_agent))
}

fn resolve_machine_id(name: &str) -> io::Result<String> {
    resolve_machine_target(name).map(|(id, _)| id)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SshMachineEntry {
    name: String,
    user: String,
    forward_agent: bool,
}

/// Formats a per-machine OpenSSH config with literal `Host <name>.kiri-machine`
/// blocks (no `%n` wildcard expansion, closing CVE-2023-51385), shell-safe
/// `ProxyCommand` quoting, opt-in per-machine `ForwardAgent`, `ForwardX11 no`,
/// and per-machine guest user.
fn render_ssh_config_for(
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
        let fa = if entry.forward_agent { "yes" } else { "no" };
        body.push_str(&format!(
            "\nHost {name}.kiri-machine\n\
             \x20   User {u}\n\
             \x20   ProxyCommand {quoted_exe} machine ssh-proxy {name}.kiri-machine\n\
             \x20   IdentityFile \"{key_escaped}\"\n\
             \x20   IdentitiesOnly yes\n\
             \x20   ForwardAgent {fa}\n\
             \x20   ForwardX11 no\n\
             \x20   StrictHostKeyChecking no\n\
             \x20   UserKnownHostsFile {known_hosts}\n\
             \x20   LogLevel ERROR\n"
        ));
    }
    Ok(body)
}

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

fn list_machine_ssh_entries(
    default_user: &str,
    host_uid: u32,
    existing: &std::collections::BTreeMap<String, String>,
) -> io::Result<Vec<SshMachineEntry>> {
    let filters = format!("{{\"label\":[\"{LABEL}\"]}}");
    let rows = client::get(&format!("/containers/json?all=1&filters={}", urlish(&filters)))?;
    let mut out = Vec::new();
    for c in rows.as_array().into_iter().flatten() {
        let Some(name) = c["Labels"][LABEL].as_str().filter(|n| valid_name(n)) else { continue };
        let expected = format!("/{}", container_name(name));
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
                    &host_uid.to_string(),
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

pub(crate) fn sync_ssh_config_if_enabled() {
    if ssh_is_enabled() {
        let _ = set_ssh_enabled(true);
    }
}

fn ssh_is_enabled() -> bool {
    let Some(cfg) = kiri_ssh_dir().map(|d| d.join("config")) else { return false };
    let Some(user_cfg) = user_ssh_config() else { return false };
    let Ok(Some(bytes)) = read_ssh_config_strict(&user_cfg) else { return false };
    let Ok(content) = std::str::from_utf8(&bytes) else { return false };
    let exact = ssh_include_line(&cfg);
    content.lines().any(|l| l.trim() == exact)
}

fn find_editor_cli(editor: &str) -> Option<PathBuf> {
    let mut candidates: Vec<PathBuf> = Vec::new();
    match editor {
        "code" => {
            if cfg!(target_os = "macos") {
                candidates.extend(
                    [
                        "/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code",
                        "/usr/local/bin/code",
                        "/opt/homebrew/bin/code",
                        "code",
                    ]
                    .into_iter()
                    .map(PathBuf::from),
                );
            } else if cfg!(windows) {
                if let Some(d) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
                    candidates.push(d.join(r"Programs\Microsoft VS Code\bin\code.cmd"));
                }
                if let Some(d) = std::env::var_os("ProgramFiles").map(PathBuf::from) {
                    candidates.push(d.join(r"Microsoft VS Code\bin\code.cmd"));
                }
                candidates.extend(["code.cmd", "code"].into_iter().map(PathBuf::from));
            } else {
                candidates.extend(["/usr/bin/code", "/usr/local/bin/code", "/snap/bin/code", "code"].into_iter().map(PathBuf::from));
            }
        }
        "cursor" => {
            if cfg!(target_os = "macos") {
                candidates.extend(
                    [
                        "/Applications/Cursor.app/Contents/Resources/app/bin/cursor",
                        "/usr/local/bin/cursor",
                        "/opt/homebrew/bin/cursor",
                        "cursor",
                    ]
                    .into_iter()
                    .map(PathBuf::from),
                );
            } else if cfg!(windows) {
                if let Some(d) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
                    candidates.push(d.join(r"Programs\cursor\resources\app\bin\cursor.cmd"));
                }
                candidates.extend(["cursor.cmd", "cursor"].into_iter().map(PathBuf::from));
            } else {
                candidates.extend(["/usr/bin/cursor", "/usr/local/bin/cursor", "cursor"].into_iter().map(PathBuf::from));
            }
        }
        "windsurf" => {
            if cfg!(target_os = "macos") {
                candidates.extend(
                    [
                        "/Applications/Windsurf.app/Contents/Resources/app/bin/windsurf",
                        "/usr/local/bin/windsurf",
                        "/opt/homebrew/bin/windsurf",
                        "windsurf",
                    ]
                    .into_iter()
                    .map(PathBuf::from),
                );
            } else if cfg!(windows) {
                if let Some(d) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
                    candidates.push(d.join(r"Programs\Windsurf\bin\windsurf.cmd"));
                }
                candidates.extend(["windsurf.cmd", "windsurf"].into_iter().map(PathBuf::from));
            } else {
                candidates.extend(["/usr/bin/windsurf", "/usr/local/bin/windsurf", "windsurf"].into_iter().map(PathBuf::from));
            }
        }
        "zed" => {
            if cfg!(target_os = "macos") {
                candidates.extend(
                    [
                        "/Applications/Zed.app/Contents/MacOS/cli",
                        "/usr/local/bin/zed",
                        "/opt/homebrew/bin/zed",
                        "zed",
                    ]
                    .into_iter()
                    .map(PathBuf::from),
                );
            } else if cfg!(windows) {
                if let Some(d) = std::env::var_os("LOCALAPPDATA").map(PathBuf::from) {
                    candidates.push(d.join(r"Programs\Zed\bin\zed.exe"));
                    candidates.push(d.join(r"Programs\Zed\Zed.exe"));
                }
                candidates.extend(["zed.exe", "zed"].into_iter().map(PathBuf::from));
            } else {
                candidates.extend(["/usr/bin/zed", "/usr/local/bin/zed", "/usr/bin/zeditor", "zed", "zeditor"].into_iter().map(PathBuf::from));
            }
        }
        _ => return None,
    }
    for cand in candidates {
        if cand.is_absolute() {
            if cand.is_file() {
                return Some(cand);
            }
        } else {
            let mut cmd = std::process::Command::new(&cand);
            cmd.arg("--version")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                cmd.creation_flags(0x08000000);
            }
            if cmd.status().is_ok_and(|s| s.success()) {
                return Some(cand);
            }
        }
    }
    None
}

fn editor_display_name(editor: &str) -> &'static str {
    match editor {
        "cursor" => "Cursor",
        "windsurf" => "Windsurf",
        "zed" => "Zed",
        _ => "VS Code",
    }
}

fn detected_editors() -> Vec<&'static str> {
    ["code", "cursor", "windsurf", "zed"]
        .into_iter()
        .filter(|ed| find_editor_cli(ed).is_some())
        .collect()
}

fn emit_ssh_status(emit: fn(String)) {
    let editors = detected_editors();
    let has_code = editors.contains(&"code");
    emit(json!({"type": "machinessh", "enabled": ssh_is_enabled(), "hasCode": has_code, "editors": editors}).to_string());
}

fn set_ssh_enabled(enable: bool) -> io::Result<()> {
    let _guard = SSH_CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = kiri_ssh_dir().ok_or_else(|| io::Error::other("home folder not found"))?;
    let _flock = lock_ssh_config_file(&dir)?;
    let user_cfg = user_ssh_config().ok_or_else(|| io::Error::other("home folder not found"))?;
    let cfg = dir.join("config");
    let existing_bytes = read_ssh_config_strict(&user_cfg)?;
    let existing_str = match existing_bytes {
        Some(ref b) => Some(std::str::from_utf8(b).map_err(|_| io::Error::other("~/.ssh/config is not valid UTF-8; refusing to modify it"))?),
        None => None,
    };
    let exact = ssh_include_line(&cfg);
    if enable {
        std::fs::create_dir_all(&dir)?;
        let key = dir.join("id_ed25519");
        if !key.exists() {
            let mut kg = std::process::Command::new("ssh-keygen");
            kg.args(["-q", "-t", "ed25519", "-N", "", "-C", "kiri-machine", "-f"]).arg(&key);
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                kg.creation_flags(0x08000000);
            }
            let st = kg.status()?;
            if !st.success() {
                return Err(io::Error::other("ssh-keygen failed to create Kiri's SSH key"));
            }
        }
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("kiri"));
        let (guest_user, host_uid, _) = host_user();
        let existing_users = std::fs::read_to_string(&cfg)
            .map(|s| parse_existing_ssh_users(&s))
            .unwrap_or_default();
        match list_machine_ssh_entries(&guest_user, host_uid, &existing_users) {
            Ok(entries) => {
                let body = render_ssh_config_for(&entries, &exe, &key, cfg!(windows))?;
                write_atomic_0600(&cfg, body.as_bytes())?;
            }
            Err(_) if cfg.exists() => {
                // Engine stopped or unreachable: keep existing host entries.
            }
            Err(_) => {
                let body = render_ssh_config_for(&[], &exe, &key, cfg!(windows))?;
                write_atomic_0600(&cfg, body.as_bytes())?;
            }
        }
        let cur = existing_str.unwrap_or("");
        if !cur.lines().any(|l| l.trim() == exact) {
            let updated = if cur.is_empty() { format!("{exact}\n") } else { format!("{exact}\n{cur}") };
            write_atomic_0600(&user_cfg, updated.as_bytes())?;
        }
    } else if let Some(cur) = existing_str {
        let mut updated = String::with_capacity(cur.len());
        for line in cur.split_inclusive('\n') {
            if line.trim_end_matches(&['\r', '\n'][..]).trim() == exact {
                continue;
            }
            updated.push_str(line);
        }
        write_atomic_0600(&user_cfg, updated.as_bytes())?;
    }
    Ok(())
}

/// Native Windows SSH ProxyCommand handler invoked by `kiri-win.exe machine ssh-proxy <host>`.
#[cfg(windows)]
pub(crate) fn run_windows_ssh_proxy(raw_host: &str, pipe: &str) -> io::Result<()> {
    let name = raw_host.strip_suffix(".kiri-machine").unwrap_or(raw_host);
    let (cid, ssh_agent) = resolve_machine_target(name)?;
    let dir = kiri_ssh_dir().ok_or_else(|| io::Error::other("USERPROFILE is not set"))?;
    let pub_path = dir.join("id_ed25519.pub");
    let pub_key = std::fs::read_to_string(&pub_path)
        .map_err(|_| io::Error::other("Kiri SSH key not found; enable SSH integration in Machines Settings first"))?
        .trim()
        .to_owned();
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
    let host = format!("npipe://{}", pipe.replace('\\', "/"));
    let mut cmd = std::process::Command::new(docker);
    crate::dockerctx::ensure_cred_helper_path(&mut cmd, crate::flavor::STATE.get());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    let status = cmd
        .args([
            "--host",
            &host,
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
        ])
        .status()?;
    if !status.success() {
        return Err(io::Error::other(format!("ssh proxy exited with status {:?}", status.code())));
    }
    Ok(())
}

fn emit_missing_editor(editor: &str, name: &str, emit: fn(String)) {
    let label = editor_display_name(editor);
    emit(
        json!({
            "type": "machinessh",
            "enabled": ssh_is_enabled(),
            "hasCode": if editor == "code" { false } else { find_editor_cli("code").is_some() },
            "error": format!("{label}'s `{editor}` command was not found. Install {label} and add `{editor}` to PATH, or connect to SSH host {name}.kiri-machine.")
        })
        .to_string(),
    );
}

fn handle_ssh(v: Value, emit: fn(String)) {
    let action = v["action"].as_str().unwrap_or("status");
    match action {
        "status" => emit_ssh_status(emit),
        "enable" | "disable" => {
            let on = action == "enable";
            let open_after = on
                .then(|| v["openAfter"].as_str().filter(|s| valid_name(s)))
                .flatten();
            let editor = match v["editor"].as_str().unwrap_or("code") {
                ed @ ("code" | "cursor" | "windsurf" | "zed") => ed,
                _ => "code",
            };
            // Check editor availability BEFORE modifying ~/.ssh/config when enabling to open an editor.
            let prechecked_bin = if let Some(name) = open_after {
                match find_editor_cli(editor) {
                    Some(bin) => Some(bin),
                    None => {
                        emit_missing_editor(editor, name, emit);
                        return;
                    }
                }
            } else {
                None
            };
            match set_ssh_enabled(on) {
                Ok(()) => {
                    emit_ssh_status(emit);
                    if let (Some(name), Some(bin)) = (open_after, prechecked_bin) {
                        let home = v["home"].as_str().unwrap_or("/");
                        open_editor_with_bin(bin, editor, name, home, emit);
                    }
                }
                Err(e) => emit(json!({"type": "machinessh", "enabled": ssh_is_enabled(), "error": e.to_string()}).to_string()),
            }
        }
        "vscode" | "editor" => {
            let name = v["name"].as_str().unwrap_or("").trim();
            let home = v["home"].as_str().unwrap_or("/");
            let editor = match v["editor"].as_str().unwrap_or("code") {
                ed @ ("code" | "cursor" | "windsurf" | "zed") => ed,
                _ => "code",
            };
            if !valid_name(name) {
                return;
            }
            // Verify editor exists before prompting to modify ~/.ssh/config.
            let Some(bin) = find_editor_cli(editor) else {
                emit_missing_editor(editor, name, emit);
                return;
            };
            if !ssh_is_enabled() {
                emit(json!({"type": "machinesshask", "name": name, "home": home, "editor": editor}).to_string());
                return;
            }
            sync_ssh_config_if_enabled();
            open_editor_with_bin(bin, editor, name, home, emit);
        }
        _ => {}
    }
}

fn valid_ssh_user(u: &str) -> bool {
    !u.is_empty()
        && !u.starts_with('-')
        && u.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn is_wsl_env() -> bool {
    std::env::var_os("WSL_DISTRO_NAME").is_some() || Path::new("/proc/sys/fs/binfmt_misc/WSLInterop").exists()
}

fn is_forbidden_host_source_for(raw: &str, wsl: bool) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return true;
    }
    let slash_trimmed = trimmed.trim_end_matches('/');
    if slash_trimmed.is_empty() || slash_trimmed == "/." {
        return true;
    }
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

fn is_forbidden_host_source(raw: &str) -> bool {
    is_forbidden_host_source_for(raw, is_wsl_env())
}

fn docker_sock_source() -> String {
    #[cfg(target_os = "linux")]
    {
        if let Ok(p) = client::socket() {
            return p.to_string_lossy().into_owned();
        }
    }
    DOCKER_SOCK.to_owned()
}

fn editor_launch_args_for(editor: &str, name: &str, guest_user: &str, target: &str) -> Result<Vec<String>, String> {
    if !valid_name(name) {
        return Err("Invalid machine name.".to_owned());
    }
    if target.is_empty() || !target.starts_with('/') || target.bytes().any(|b| b.is_ascii_control() || b == 0) {
        return Err("Invalid guest path.".to_owned());
    }
    #[cfg(windows)]
    if target.contains(['"', '%', '&', '|', '<', '>', '^', '!']) {
        return Err("Guest path contains characters unsupported by Windows editor launchers.".to_owned());
    }
    if editor == "zed" {
        if !valid_ssh_user(guest_user) {
            return Err("Invalid guest SSH username.".to_owned());
        }
        let encoded: String = target
            .bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
                    (b as char).to_string()
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect();
        Ok(vec![format!("ssh://{guest_user}@{name}.kiri-machine{encoded}")])
    } else {
        Ok(vec!["--remote".to_owned(), format!("ssh-remote+{name}.kiri-machine"), target.to_owned()])
    }
}

fn probe_machine_guest_user(name: &str, default_user: &str, host_uid: u32) -> String {
    let Ok((cid, _)) = resolve_machine_target(name) else {
        return default_user.to_owned();
    };
    client::exec(
        &cid,
        &[
            "sh",
            "-c",
            r#"if [ -s /etc/sudoers.d/kiri ]; then cut -d' ' -f1 /etc/sudoers.d/kiri; else getent passwd "$1" | cut -d: -f1; fi"#,
            "--",
            &host_uid.to_string(),
        ],
    )
    .ok()
    .filter(|(code, _)| *code == 0)
    .and_then(|(_, s)| {
        let u = s.lines().next().unwrap_or("").trim().to_owned();
        valid_ssh_user(&u).then_some(u)
    })
    .unwrap_or_else(|| default_user.to_owned())
}

fn open_editor_with_bin(bin: PathBuf, editor: &str, name: &str, home: &str, emit: fn(String)) {
    let label = editor_display_name(editor);
    let target = if home.starts_with('/') && !home.bytes().any(|b| b.is_ascii_control() || b == 0) { home } else { "/" };
    let (default_user, host_uid, _) = host_user();
    let guest_user = if editor == "zed" {
        probe_machine_guest_user(name, &default_user, host_uid)
    } else {
        default_user
    };
    let launch_args = match editor_launch_args_for(editor, name, &guest_user, target) {
        Ok(args) => args,
        Err(msg) => {
            emit(json!({"type": "machinessh", "enabled": ssh_is_enabled(), "error": msg}).to_string());
            return;
        }
    };
    let mut cmd = std::process::Command::new(bin);
    cmd.args(&launch_args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    if let Err(e) = cmd.spawn() {
        emit(json!({"type": "machinessh", "enabled": ssh_is_enabled(), "error": format!("Couldn't open {label}: {e}")}).to_string());
    } else {
        emit(json!({"type": "machinessh", "enabled": true, "opened": name, "editor": label}).to_string());
    }
}

fn setup_recipe(recipe: &str, user: &str) -> Option<(&'static str, String)> {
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

fn emit_info(emit: fn(String)) {
    let (user, uid, _) = host_user();
    let fallback_cpus = std::thread::available_parallelism().map(|n| n.get() as u64).unwrap_or(4);
    let info = client::get_background("/info").ok();
    let cpus = info.as_ref().and_then(|i| i["NCPU"].as_u64()).filter(|&n| n > 0).unwrap_or(fallback_cpus);
    let mem_mb = info
        .as_ref()
        .and_then(|i| i["MemTotal"].as_u64())
        .map(|b| b / (1024 * 1024))
        .filter(|&m| m >= 256)
        .unwrap_or(8192);
    let storage = client::get_background("/kiri/storage").ok();
    let disk_mb = storage
        .as_ref()
        .and_then(|s| s["disk_limit"].as_u64().or_else(|| s["fs_capacity"].as_u64()))
        .map(|b| b / (1024 * 1024))
        .filter(|&m| m >= 1024)
        .unwrap_or(65536);
    #[cfg(windows)]
    let disk_path = crate::storage::current_vhdx().to_string_lossy().into_owned();
    #[cfg(not(windows))]
    let disk_path = storage
        .as_ref()
        .and_then(|s| s["path"].as_str())
        .filter(|p| !p.is_empty())
        .map(|p| {
            if cfg!(target_os = "macos") {
                format!("{}/vm/data.img", p.trim_end_matches('/'))
            } else {
                p.to_owned()
            }
        })
        .unwrap_or_default();
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "amd64",
        other => other,
    };
    emit(
        json!({
            "type": "machineinfo",
            "user": user,
            "uid": uid,
            "hostHome": host_home_for(&user),
            "ownHome": own_home_for(&user),
            "hostDir": homes_dir(),
            "diskPath": disk_path,
            "wsl": is_wsl_env(),
            "arch": arch,
            "cpus": cpus,
            "memMb": mem_mb,
            "diskMb": disk_mb,
        })
        .to_string(),
    );
}

fn emit_progress(emit: fn(String), name: &str, busy: &str, pull: Option<u32>) {
    emit(json!({"type": "machineprogress", "name": name, "busy": busy, "pull": pull}).to_string());
}

fn emit_fail(emit: fn(String), name: &str, status: &str, what: &str, why: &str, kind: &str) {
    emit(
        json!({
            "type": "machinefail",
            "name": name,
            "s": status,
            "what": what,
            "why": why,
            "kind": kind,
        })
        .to_string(),
    );
}

fn parse_image_ref(pick: &str) -> (String, String, String) {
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
        let from = match repo.rsplit_once(':') {
            Some((r, t)) if !t.contains('/') && !t.is_empty() => r,
            _ => repo,
        };
        return (image.to_owned(), from.to_owned(), digest.to_owned());
    }
    let (repo, tag) = match image.rsplit_once(':') {
        Some((r, t)) if !t.contains('/') && !t.is_empty() => (r, t),
        _ => (image, "latest"),
    };
    (format!("{repo}:{tag}"), repo.to_owned(), tag.to_owned())
}

fn looks_like_file(pick: &str) -> bool {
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
        || lower.ends_with(".tar.xz")
}

fn parse_loaded_image(body: &[u8]) -> Option<String> {
    for line in String::from_utf8_lossy(body).lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let Some(stream) = v["stream"].as_str() else { continue };
        if let Some(name) = stream.trim().strip_prefix("Loaded image: ")
            && !name.is_empty()
        {
            return Some(name.to_owned());
        }
        if let Some(id) = stream.trim().strip_prefix("Loaded image ID: ")
            && !id.is_empty()
        {
            return Some(id.to_owned());
        }
    }
    None
}

fn load_local_image(path: &Path, machine_name: &str, arch: Option<&str>) -> io::Result<String> {
    if !path.is_file() {
        return Err(io::Error::other(format!("File not found: {}", path.display())));
    }
    let lower = path.to_string_lossy().to_ascii_lowercase();
    if lower.ends_with(".tar.xz") || lower.ends_with(".txz") {
        return Err(io::Error::other("xz-compressed archives (.tar.xz) are not supported; decompress to .tar, .tar.gz, or .tar.zst first"));
    }
    let load_path = match arch.filter(|a| !a.is_empty()) {
        Some(a) => format!("/images/load?platform={}", urlish(&format!("linux/{a}"))),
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
        return Err(io::Error::other("Image archive loaded without reporting an image name or ID."));
    }
    let load_err = loaded.error();
    if !load_err.contains("not an image archive: no manifest.json or index.json") {
        return Err(io::Error::other(format!("Couldn't load image archive: {load_err}")));
    }
    let repo = base_repo(machine_name);
    let tag = format!("imported-{}", unique_tag_suffix());
    let mut import_path = format!("/images/create?fromSrc=-&repo={}&tag={}", urlish(&repo), urlish(&tag));
    if let Some(a) = arch.filter(|a| !a.is_empty()) {
        import_path.push_str(&format!("&platform={}", urlish(&format!("linux/{a}"))));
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

#[cfg(windows)]
fn pull_stream(path: &str, on_line: impl FnMut(Value)) -> io::Result<u16> {
    client::post_lines(path, on_line)
}

#[cfg(not(windows))]
fn pull_stream(path: &str, on_line: impl FnMut(Value)) -> io::Result<u16> {
    client::post_lines_unbounded(path, on_line)
}

fn extra_mount_target(host_dir: &str) -> String {
    let leaf = Path::new(host_dir).file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let clean: String = leaf.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')).collect();
    if clean.is_empty() || clean == "." || clean == ".." {
        "/mnt/extra".to_owned()
    } else {
        format!("/mnt/{clean}")
    }
}

fn classify_error(err: &str, name: &str, image: &str) -> (&'static str, String, String, &'static str) {
    let lower = err.to_ascii_lowercase();
    if lower.contains("no space left") || lower.contains("disk full") || lower.contains("enospc") {
        return (
            "Disk full",
            format!("{name} could not start because Kiri's disk is full"),
            err.to_owned(),
            "space",
        );
    }
    if lower.contains("not available") || lower.contains("not connected") || lower.contains("no such file or directory") && lower.contains("drive") {
        return ("Drive not connected", "The chosen folder isn't available".to_owned(), err.to_owned(), "drive");
    }
    if lower.contains("pull") || lower.contains("download") || lower.contains("connection") || lower.contains("dns") || lower.contains("eof") || lower.contains("timed out") {
        return (
            "Download stopped",
            format!("The image {image} didn't finish downloading"),
            err.to_owned(),
            "download",
        );
    }
    ("Create failed", format!("Couldn't create {name}"), err.to_owned(), "other")
}

fn normalize_mount_target(raw: &str, systemd: bool) -> Result<String, String> {
    if raw.is_empty() || raw.bytes().any(|b| b.is_ascii_control() || b == 0) {
        return Err("Mount target path is empty or contains invalid characters.".to_owned());
    }
    if raw.contains(':') {
        return Err(format!("Mount target must not contain ':': {raw}"));
    }
    if !raw.starts_with('/') {
        return Err(format!("Mount target must be an absolute path inside the machine: {raw}"));
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(format!("Mount target must not contain '..': {raw}"));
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
        return Err(format!("Mount target {norm} is reserved by the machine."));
    }
    if systemd && norm == "/tmp" {
        return Err("Mount target /tmp conflicts with systemd tmpfs.".to_owned());
    }
    Ok(norm)
}

fn create_machine(v: Value, emit: fn(String), refresh: impl FnOnce()) {
    let name = v["name"].as_str().unwrap_or("").trim().to_owned();
    let distro = v["distro"].as_str().unwrap_or("ubuntu").trim().to_owned();
    let raw_image = v["image"].as_str().unwrap_or("").trim().to_owned();
    let home_kind = v["home"].as_str().unwrap_or("host").trim().to_owned();
    let mut folder = v["folder"].as_str().unwrap_or("").trim().to_owned();
    let mut drive = v["drive"].as_str().unwrap_or("").trim().to_owned();
    let systemd = v["systemd"] == true && distro != "alpine";
    let docker = v["docker"] == true;
    let ssh_agent = v["sshAgent"] == true;
    let host_bridge = v["hostBridge"] == true;
    let intel = v["intel"] == true;
    let cpus = v["cpus"].as_f64();
    let mem_mb = v["memmb"].as_u64();
    let auto_start = v["auto"].as_bool().unwrap_or(true);
    let autoports = v["autoports"].as_bool().unwrap_or(true);
    let recipe = v["recipe"].as_str().unwrap_or("").trim().to_owned();
    let setup_script = v["setupScript"].as_str().unwrap_or("").trim().to_owned();
    let raw_mounts = v["mounts"].as_array().cloned().unwrap_or_default();
    let provision = match v.get("provision") {
        Some(pv) if !pv.is_null() => match crate::machine_config::provision_from_ui_json(pv) {
            Ok(spec) => spec,
            Err(e) => {
                emit_fail(emit, &name, "Create failed", "Invalid machine config", &e.to_string(), "other");
                return;
            }
        },
        _ => crate::machine_config::ProvisionSpec::default(),
    };

    if !valid_name(&name) {
        emit_fail(emit, &name, "Create failed", "Invalid machine name", "Use letters, numbers and dashes only.", "other");
        return;
    }
    if !matches!(home_kind.as_str(), "host" | "local" | "folder") {
        emit_fail(emit, &name, "Create failed", "Invalid home folder mode", "Home mode must be host, local, or folder.", "other");
        return;
    }
    if !provision.ssh_authorized_keys.is_empty() && home_kind != "local" {
        emit_fail(
            emit,
            &name,
            "Create failed",
            "SSH authorized keys require a local home",
            "ssh_authorized_keys cannot be used with a host-shared home folder because it would modify your host ~/.ssh/authorized_keys. Choose \"Its own home folder\" (home: local).",
            "other",
        );
        return;
    }
    if let Some(c) = cpus
        && (!c.is_finite() || !(0.1..=1024.0).contains(&c))
    {
        emit_fail(emit, &name, "Create failed", "Invalid CPU limit", "CPU limit must be between 0.1 and 1024.", "other");
        return;
    }
    let mem_bytes = match mem_mb {
        Some(m) => match m.checked_mul(1024 * 1024).filter(|&b| m >= 128 && b <= i64::MAX as u64) {
            Some(b) => Some(b),
            None => {
                emit_fail(emit, &name, "Create failed", "Invalid memory limit", "Memory limit must be at least 128 MB and within representable bounds.", "other");
                return;
            }
        },
        None => None,
    };
    let storage_mb = match v["storagemb"].as_u64().filter(|&s| s > 0) {
        Some(s) => match s.checked_mul(1024 * 1024).filter(|&b| s >= 64 && b <= (16u64 << 40)) {
            Some(_) => Some(s),
            None => {
                emit_fail(emit, &name, "Create failed", "Invalid storage limit", "Storage limit must be between 64 MB and 16 TB.", "other");
                return;
            }
        },
        None => None,
    };

    if home_kind == "folder" {
        if folder.is_empty() {
            emit_fail(emit, &name, "Drive not connected", "Choose a home folder first", "Pick a folder on this computer or an external drive.", "drive");
            return;
        }
        let p = Path::new(&folder);
        if !p.is_dir() {
            emit_fail(
                emit,
                &name,
                "Drive not connected",
                &format!("{} isn't connected", p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| folder.clone())),
                &format!("This machine's home folder is {folder}. Connect the drive and start it again. Nothing was changed."),
                "drive",
            );
            return;
        }
        if is_fat_fs(p) {
            emit_fail(
                emit,
                &name,
                "Unsupported drive",
                "This drive is exFAT or FAT",
                "It can't keep Linux permissions or links, so it can't be the home folder. Keep home in the machine and add this folder instead.",
                "other",
            );
            return;
        }
        if let Ok(abs) = std::fs::canonicalize(p) {
            folder = abs.to_string_lossy().into_owned();
        }
    }
    if !drive.is_empty() {
        let p = Path::new(&drive);
        if !p.is_dir() {
            emit_fail(
                emit,
                &name,
                "Drive not connected",
                "Extra folder isn't connected",
                &format!("The folder {drive} isn't available. Connect the drive and try again."),
                "drive",
            );
            return;
        }
        if let Ok(abs) = std::fs::canonicalize(p) {
            drive = abs.to_string_lossy().into_owned();
        }
    }

    let (user_preview, _, _) = host_user();
    let preview_home = if home_kind == "host" && !cfg!(windows) {
        host_home_for(&user_preview)
    } else {
        own_home_for(&user_preview)
    };
    let implicit_host_bind = if matches!(home_kind.as_str(), "host" | "local") && !homes_dir().is_empty() {
        Some(if user_preview == "root" { homes_dir().to_owned() } else { host_home_for(&user_preview) })
    } else {
        None
    };
    let drive_target = (!drive.is_empty()).then(|| extra_mount_target(&drive));
    let mut extra_mounts: Vec<(String, String, bool)> = Vec::new();
    let mut seen_targets = std::collections::BTreeSet::new();
    for item in &raw_mounts {
        let src_raw = item["source"].as_str().unwrap_or("").trim();
        let tgt_raw = item["target"].as_str().unwrap_or("").trim();
        let ro = item["ro"] == true;
        if src_raw.is_empty() || src_raw.bytes().any(|b| b.is_ascii_control() || b == 0) || is_forbidden_host_source(src_raw) {
            emit_fail(emit, &name, "Create failed", "Invalid mount source", &format!("Invalid mount path: {src_raw}"), "other");
            return;
        }
        let target = match normalize_mount_target(tgt_raw, systemd) {
            Ok(t) => t,
            Err(msg) => {
                emit_fail(emit, &name, "Create failed", "Invalid mount target", &msg, "other");
                return;
            }
        };
        if target == preview_home
            || implicit_host_bind.as_deref() == Some(target.as_str())
            || drive_target.as_deref() == Some(target.as_str())
        {
            emit_fail(emit, &name, "Create failed", "Mount path conflict", &format!("Mount target {target} collides with an existing folder in the machine."), "other");
            return;
        }
        if !provision.ssh_authorized_keys.is_empty() && mount_conflicts_with_ssh_keys(&target, &preview_home) {
            emit_fail(emit, &name, "Create failed", "Mount path conflict", &format!("Cannot mount a host folder onto {target} while ssh_authorized_keys is configured."), "other");
            return;
        }
        if !seen_targets.insert(target.clone()) {
            emit_fail(emit, &name, "Create failed", "Duplicate mount target", &format!("Mount target {target} is listed more than once."), "other");
            return;
        }
        let p = Path::new(src_raw);
        if !p.exists() {
            emit_fail(emit, &name, "Drive not connected", "Mounted folder isn't available", &format!("The path {src_raw} isn't available. Check the path and try again."), "drive");
            return;
        }
        let resolved_src = match std::fs::canonicalize(p) {
            Ok(abs) => {
                let s = abs.to_string_lossy().into_owned();
                if is_forbidden_host_source(&s) {
                    emit_fail(emit, &name, "Create failed", "Invalid mount source", "Refusing to mount a host or drive root into a machine.", "other");
                    return;
                }
                s
            }
            Err(e) => {
                emit_fail(emit, &name, "Create failed", "Invalid mount source", &format!("Could not resolve {src_raw}: {e}"), "other");
                return;
            }
        };
        extra_mounts.push((resolved_src, target, ro));
    }

    let arch = if intel { Some("amd64") } else { None };
    let pick = if !raw_image.is_empty() { raw_image.clone() } else { distro.clone() };

    let is_local_file = !raw_image.is_empty() && looks_like_file(&raw_image);
    let resolved_image = if is_local_file {
        emit_progress(emit, &name, "Loading image…", None);
        match load_local_image(Path::new(&raw_image), &name, arch) {
            Ok(img) => img,
            Err(e) => {
                emit_fail(emit, &name, "Couldn't open file", "Couldn't load the image file", &e.to_string(), "other");
                return;
            }
        }
    } else {
        let (full, from_image, tag) = parse_image_ref(&pick);
        let cache = distro_cache_ref(&from_image, &tag, arch);
        let cache_full = cache.as_ref().map(|(r, t)| format!("{r}:{t}"));
        let builtin = is_builtin_distro_repo(&from_image);
        let img_lock = pull_image_lock(&full);
        let _img_guard = img_lock.lock().unwrap_or_else(|e| e.into_inner());

        let mut cached_hit: Option<String> = None;
        if (builtin || arch.is_some()) && let Some(ref cf) = cache_full {
            match client::request("GET", &format!("/images/{}/json", urlish(cf)), None) {
                Ok(r) if r.status == 200 && image_arch_matches(&r, &from_image, arch) => cached_hit = Some(cf.clone()),
                Ok(r) if r.status == 200 || r.status == 404 => {}
                Ok(r) => {
                    let msg = r.error();
                    let (s, what, why, kind) = classify_error(&msg, &name, &full);
                    emit_fail(emit, &name, s, &what, &why, kind);
                    return;
                }
                Err(e) => {
                    let msg = e.to_string();
                    let (s, what, why, kind) = classify_error(&msg, &name, &full);
                    emit_fail(emit, &name, s, &what, &why, kind);
                    return;
                }
            }
        }

        if let Some(hit) = cached_hit {
            hit
        } else {
            let inspect_path = format!("/images/{}/json", urlish(&full));
            let (had_raw, orig_raw_id, needs_pull) = match client::request("GET", &inspect_path, None) {
                Ok(r) if r.status == 200 => {
                    let orig_id = r.json()["Id"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
                    (true, orig_id, !image_arch_matches(&r, &from_image, arch))
                }
                Ok(r) if r.status == 404 => (false, None, true),
                Ok(r) => {
                    let msg = r.error();
                    let (s, what, why, kind) = classify_error(&msg, &name, &full);
                    emit_fail(emit, &name, s, &what, &why, kind);
                    return;
                }
                Err(e) => {
                    let msg = e.to_string();
                    let (s, what, why, kind) = classify_error(&msg, &name, &full);
                    emit_fail(emit, &name, s, &what, &why, kind);
                    return;
                }
            };
            if !needs_pull {
                if builtin && let Some((ref c_repo, ref c_tag)) = cache {
                    match tag_into_machine_cache(&full, &from_image, &tag, c_repo, c_tag, arch, None, None, false) {
                        Ok(r) => r,
                        Err(e) => {
                            let msg = e.to_string();
                            let (s, what, why, kind) = classify_error(&msg, &name, &full);
                            emit_fail(emit, &name, s, &what, &why, kind);
                            return;
                        }
                    }
                } else {
                    full
                }
            } else if is_internal_machine_repo(&from_image) {
                emit_fail(emit, &name, "Image not found", "Machine image not found", &format!("The local machine image {full} is no longer present."), "other");
                return;
            } else {
                let mut custom_cache_hit: Option<String> = None;
                if !(builtin || arch.is_some()) && let Some(ref cf) = cache_full {
                    if let Ok(r) = client::request("GET", &format!("/images/{}/json", urlish(cf)), None)
                        && r.status == 200
                        && image_arch_matches(&r, &from_image, arch)
                    {
                        custom_cache_hit = Some(cf.clone());
                    }
                }
                if let Some(hit) = custom_cache_hit {
                    hit
                } else {
                    if cache.is_none() && orig_raw_id.is_some() {
                        emit_fail(
                            emit,
                            &name,
                            "Image conflict",
                            "Refused to overwrite existing local image",
                            &format!("Refusing to pull {full} over an existing local image without a separate cache tag."),
                            "other",
                        );
                        return;
                    }
                    let backup_ref = if cache.is_some()
                        && let Some(ref old_id) = orig_raw_id
                    {
                        match pin_orig_image_backup(old_id) {
                            Ok(bref) => Some(bref),
                            Err(e) => {
                                let msg = e.to_string();
                                let (s, what, why, kind) = classify_error(&msg, &name, &full);
                                emit_fail(emit, &name, s, &what, &why, kind);
                                return;
                            }
                        }
                    } else {
                        None
                    };
                    emit_progress(emit, &name, "Downloading 0%", Some(0));
                    let mut pull_path = format!("/images/create?fromImage={}&tag={}", urlish(&from_image), urlish(&tag));
                    if let Some(a) = arch {
                        pull_path.push_str(&format!("&platform={}", urlish(&format!("linux/{a}"))));
                    }
                    let mut layers: HashMap<String, (u64, u64)> = HashMap::new();
                    let mut last_pct: u32 = 0;
                    let mut pull_err: Option<String> = None;
                    let res = pull_stream(&pull_path, |ev| {
                        if let Some(e) = ev["error"].as_str() {
                            pull_err = Some(e.to_owned());
                            return;
                        }
                        let id = ev["id"].as_str().unwrap_or("");
                        if !id.is_empty()
                            && let Some(detail) = ev["progressDetail"].as_object()
                        {
                            let cur = detail.get("current").and_then(Value::as_u64).unwrap_or(0);
                            let tot = detail.get("total").and_then(Value::as_u64).unwrap_or(0);
                            if tot > 0 {
                                layers.insert(id.to_owned(), (cur.min(tot), tot));
                                let (sum_cur, sum_tot) = layers.values().fold((0u64, 0u64), |(c, t), (a, b)| (c + a, t + b));
                                if sum_tot > 0 {
                                    let pct = ((sum_cur * 100) / sum_tot).min(99) as u32;
                                    if pct > last_pct {
                                        last_pct = pct;
                                        emit_progress(emit, &name, &format!("Downloading {pct}%"), Some(pct));
                                    }
                                }
                            }
                        }
                    });
                    match res {
                        Ok(code) if (200..300).contains(&code) && pull_err.is_none() => {
                            if let Some((ref c_repo, ref c_tag)) = cache {
                                match tag_into_machine_cache(
                                    &full,
                                    &from_image,
                                    &tag,
                                    c_repo,
                                    c_tag,
                                    arch,
                                    orig_raw_id.as_deref(),
                                    backup_ref.as_deref(),
                                    !had_raw,
                                ) {
                                    Ok(r) => r,
                                    Err(e) => {
                                        let msg = e.to_string();
                                        let (s, what, why, kind) = classify_error(&msg, &name, &full);
                                        emit_fail(emit, &name, s, &what, &why, kind);
                                        return;
                                    }
                                }
                            } else {
                                full
                            }
                        }
                        Ok(_) => {
                            let mut msg = pull_err.unwrap_or_else(|| format!("Failed to download {full}"));
                            if let (Some(old_id), Some(bref)) = (orig_raw_id.as_deref(), backup_ref.as_deref()) {
                                let cur_id = client::request("GET", &inspect_path, None)
                                    .ok()
                                    .filter(|r| r.status == 200)
                                    .and_then(|r| r.json()["Id"].as_str().map(str::to_owned));
                                if let Err(re) = restore_orig_image_backup(&full, &from_image, &tag, old_id, bref, cur_id.as_deref()) {
                                    msg = format!("{msg}; {re}");
                                }
                            }
                            let (s, what, why, kind) = classify_error(&msg, &name, &full);
                            emit_fail(emit, &name, s, &what, &why, kind);
                            return;
                        }
                        Err(e) => {
                            let mut msg = e.to_string();
                            if let (Some(old_id), Some(bref)) = (orig_raw_id.as_deref(), backup_ref.as_deref()) {
                                let cur_id = client::request("GET", &inspect_path, None)
                                    .ok()
                                    .filter(|r| r.status == 200)
                                    .and_then(|r| r.json()["Id"].as_str().map(str::to_owned));
                                if let Err(re) = restore_orig_image_backup(&full, &from_image, &tag, old_id, bref, cur_id.as_deref()) {
                                    msg = format!("{msg}; {re}");
                                }
                            }
                            let (s, what, why, kind) = classify_error(&msg, &name, &full);
                            emit_fail(emit, &name, s, &what, &why, kind);
                            return;
                        }
                    }
                }
            }
        }
    };

    emit_progress(emit, &name, "Setting up…", None);
    let (user, uid, gid) = host_user();
    let homes = homes_dir();
    let target_home = if home_kind == "host" && !cfg!(windows) {
        host_home_for(&user)
    } else {
        own_home_for(&user)
    };
    let make_local = if home_kind == "local" { "1" } else { "0" };
    let force_home = if home_kind == "host" && !cfg!(windows) { "0" } else { "1" };
    let want_systemd = if systemd { "1" } else { "0" };
    let want_docker = if docker { "1" } else { "0" };
    let want_ssh_agent = if ssh_agent { "1" } else { "0" };
    let want_host_bridge = if host_bridge { "1" } else { "0" };
    let init_head = r#"set -e
u="$1"; uid="$2"; gid="$3"; thome="$4"; homes="$5"; mklocal="$6"; wantsys="$7"; forcehome="$8"; wantdocker="$9"; wantsshagent="${10}"; wanthostbridge="${11}""#;
    let init_mid = r#"
if ! id -u "$u" >/dev/null 2>&1; then
  old=$(getent passwd "$uid" | cut -d: -f1 || true)
  oldhome=$(getent passwd "$uid" | cut -d: -f6 || true)
  if [ -n "$homes" ]; then
    case "$oldhome" in /|"$homes"|"$homes"/*) oldhome= ;; esac
  else
    case "$oldhome" in /) oldhome= ;; esac
  fi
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
  mkdir -p "$thome"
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

    // For host and local home modes on Unix, bind only the current user's host
    // home directory (never all of `/Users` or `/home` for non-root users) so
    // host folders remain reachable beside a local home (#976) without exposing
    // other local users' homes. Custom home folders and extra folders use strict
    // HostConfig.Mounts so missing drives fail instead of creating empty replacements.
    let mut binds: Vec<String> = Vec::new();
    let mut mounts: Vec<Value> = Vec::new();
    if matches!(home_kind.as_str(), "host" | "local") && !homes.is_empty() {
        if user == "root" {
            binds.push(format!("{homes}:{homes}"));
        } else {
            let hh = host_home_for(&user);
            binds.push(format!("{hh}:{hh}"));
        }
    }
    if docker {
        let docker_src = docker_sock_source();
        binds.push(format!("{docker_src}:{DOCKER_SOCK}"));
    }
    if ssh_agent {
        binds.push(format!("{SSH_AGENT_SOCK}:{SSH_AGENT_SOCK}"));
    }
    if host_bridge {
        binds.push(format!("{HOST_BRIDGE_SOCK}:{HOST_BRIDGE_SOCK}"));
    }
    if home_kind == "folder" && !folder.is_empty() {
        mounts.push(json!({"Type": "bind", "Source": to_engine_bind_path(&folder), "Target": target_home}));
    }
    if !drive.is_empty() {
        mounts.push(json!({"Type": "bind", "Source": to_engine_bind_path(&drive), "Target": extra_mount_target(&drive)}));
    }
    for (src, tgt, ro) in &extra_mounts {
        if *ro {
            mounts.push(json!({"Type": "bind", "Source": to_engine_bind_path(src), "Target": tgt, "ReadOnly": true}));
        } else {
            mounts.push(json!({"Type": "bind", "Source": to_engine_bind_path(src), "Target": tgt}));
        }
    }

    let mut labels = serde_json::Map::new();
    labels.insert(LABEL.to_owned(), name.as_str().into());
    labels.insert(LABEL_DISTRO.to_owned(), distro.as_str().into());
    labels.insert(
        LABEL_HOME.to_owned(),
        match home_kind.as_str() {
            "folder" => folder.as_str().into(),
            "local" => "local".into(),
            _ => "host".into(),
        },
    );
    if !drive.is_empty() {
        labels.insert(LABEL_FOLDER.to_owned(), drive.as_str().into());
    }
    if !extra_mounts.is_empty() {
        let serialized: Vec<Value> = extra_mounts
            .iter()
            .map(|(s, t, ro)| json!({"source": s, "target": t, "ro": ro}))
            .collect();
        labels.insert(LABEL_MOUNTS.to_owned(), Value::String(json!(serialized).to_string()));
    }
    if docker {
        labels.insert(LABEL_DOCKER.to_owned(), "1".into());
    }
    if ssh_agent {
        labels.insert(LABEL_SSH_AGENT.to_owned(), "1".into());
    }
    if host_bridge {
        labels.insert(LABEL_HOST_BRIDGE.to_owned(), "1".into());
    }
    if systemd {
        labels.insert(LABEL_SYSTEMD.to_owned(), "1".into());
    }
    if let Some(a) = arch {
        labels.insert(LABEL_ARCH.to_owned(), a.into());
    }
    labels.insert(LABEL_AUTOPORTS.to_owned(), if autoports { "on" } else { "off" }.into());
    if let Some(mb) = storage_mb {
        labels.insert(LABEL_STORAGE.to_owned(), mb.to_string().into());
    }

    let mut host_config = json!({
        "Binds": binds,
        "RestartPolicy": {"Name": if auto_start { "unless-stopped" } else { "no" }},
        "CapAdd": ["NET_ADMIN", "SYS_PTRACE"],
    });
    if !mounts.is_empty() {
        host_config["Mounts"] = json!(mounts);
    }
    if let Some(c) = cpus {
        host_config["NanoCpus"] = json!((c * 1_000_000_000.0).round() as i64);
    }
    if let Some(bytes) = mem_bytes {
        host_config["Memory"] = json!(bytes);
    }
    if let Some(mb) = storage_mb {
        host_config["StorageOpt"] = json!({"size": format!("{mb}m")});
    }
    let owns_base = is_local_file && resolved_image.starts_with(&format!("{}:", base_repo(&name)));
    let boot_token = is_local_file.then(|| format!("kiri-boot-{}", unique_tag_suffix()));
    let mut cmd_vec = vec![
        "/bin/sh".to_owned(),
        "-c".to_owned(),
        init.to_owned(),
        "--".to_owned(),
        user.clone(),
        uid.to_string(),
        gid.to_string(),
        target_home,
        homes.to_owned(),
        make_local.to_owned(),
        want_systemd.to_owned(),
        force_home.to_owned(),
        want_docker.to_owned(),
        want_ssh_agent.to_owned(),
        want_host_bridge.to_owned(),
    ];
    if let Some(ref tok) = boot_token {
        cmd_vec.push(tok.clone());
    }
    let mut body = json!({
        "Image": resolved_image,
        "Entrypoint": [],
        "User": "0:0",
        "Cmd": cmd_vec,
        "Hostname": name,
        "Labels": labels,
        "HostConfig": host_config,
    });
    if systemd {
        body["StopSignal"] = "SIGRTMIN+3".into();
        body["Env"] = json!(["container=docker"]);
        body["HostConfig"]["Privileged"] = true.into();
        body["HostConfig"]["Tmpfs"] = json!({"/run": "exec", "/run/lock": "", "/tmp": "exec"});
    }

    let cname = container_name(&name);
    let mut create_path = format!("/containers/create?name={}", urlish(&cname));
    if let Some(a) = arch {
        create_path.push_str(&format!("&platform={}", urlish(&format!("linux/{a}"))));
    }
    let cleanup_imported = || {
        if owns_base {
            let _ = client::request("DELETE", &format!("/images/{}?force=1", urlish(&resolved_image)), None);
        }
    };
    let cid = match client::request("POST", &create_path, Some(&body)) {
        Ok(r) if r.ok() => {
            let id = r.json()["Id"].as_str().unwrap_or("").trim().to_owned();
            if id.is_empty() || id.len() > 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
                cleanup_imported();
                emit_fail(emit, &name, "Create failed", &format!("Couldn't create {name}"), "daemon returned invalid container ID", "create");
                return;
            }
            id
        }
        Ok(r) => {
            cleanup_imported();
            let msg = r.error();
            let (s, what, why, kind) = classify_error(&msg, &name, &resolved_image);
            emit_fail(emit, &name, s, &what, &why, kind);
            return;
        }
        Err(e) => {
            cleanup_imported();
            let msg = e.to_string();
            let (s, what, why, kind) = classify_error(&msg, &name, &resolved_image);
            emit_fail(emit, &name, s, &what, &why, kind);
            return;
        }
    };
    match client::request("POST", &format!("/containers/{}/start", urlish(&cid)), None) {
        Ok(r) if r.ok() || r.status == 304 => {}
        Ok(r) => {
            let msg = r.error();
            let (s, what, why, kind) = classify_error(&msg, &name, &resolved_image);
            emit_fail(emit, &name, s, &what, &why, kind);
            refresh();
            return;
        }
        Err(e) => {
            let msg = e.to_string();
            let (s, what, why, kind) = classify_error(&msg, &name, &resolved_image);
            emit_fail(emit, &name, s, &what, &why, kind);
            refresh();
            return;
        }
    }
    let wait_cmd = wait_user_cmd(boot_token.as_deref());
    match client::exec(&cid, &["sh", "-c", &wait_cmd]) {
        Ok((0, _)) => {}
        Ok((code, out)) => {
            let why = if out.trim().is_empty() {
                format!("Machine initialization did not finish (exit {code}). Check logs for details.")
            } else {
                out.trim().to_owned()
            };
            emit_fail(emit, &name, "Setup failed", &format!("{name} didn't finish setting up"), &why, "setup");
            refresh();
            return;
        }
        Err(e) => {
            emit_fail(emit, &name, "Setup failed", &format!("{name} didn't finish setting up"), &e.to_string(), "setup");
            refresh();
            return;
        }
    }
    if !provision.is_empty()
        && let Err(e) = crate::machine_config::apply_provision_with(&cid, &provision, uid, home_kind == "local", client::exec, |step| {
            emit_progress(emit, &name, step, None);
        })
    {
        emit_fail(emit, &name, "Provisioning failed", &format!("{name} started, but provisioning failed"), &e.to_string(), "setup");
        sync_ssh_config_if_enabled();
        refresh();
        return;
    }
    if !run_machine_setup(&cid, &name, &recipe, &setup_script, &user, emit) {
        sync_ssh_config_if_enabled();
        refresh();
        return;
    }
    sync_ssh_config_if_enabled();
    refresh();
    emit(json!({"type": "machineready", "name": name}).to_string());
}

fn run_machine_setup(cname: &str, name: &str, recipe: &str, setup_script: &str, user: &str, emit: fn(String)) -> bool {
    let setup_work: Option<(String, String, bool)> = if recipe == "file" && !setup_script.is_empty() {
        match std::fs::read_to_string(setup_script) {
            Ok(body) => {
                let leaf = Path::new(setup_script).file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "setup.sh".to_owned());
                Some((format!("Running {leaf}…"), body.replace("\r\n", "\n").replace('\r', "\n"), true))
            }
            Err(e) => {
                emit_fail(emit, name, "Setup failed", "Couldn't read setup script", &e.to_string(), "setup");
                return false;
            }
        }
    } else if !recipe.is_empty() {
        setup_recipe(recipe, user).map(|(l, s)| (l.to_owned(), s, false))
    } else {
        None
    };
    if let Some((label, script, is_user_script)) = setup_work {
        emit_progress(emit, name, &label, None);
        let res = if is_user_script {
            let runner = r#"set -e
f=$(mktemp /tmp/kiri-setup.XXXXXX)
trap 'rm -f "$f"' EXIT
chmod 700 "$f"
printf '%s\n' "$1" > "$f"
if head -n1 "$f" | grep -q '^#!'; then "$f"; else sh "$f"; fi"#;
            client::exec(cname, &["sh", "-c", runner, "--", &script])
        } else {
            client::exec(cname, &["sh", "-c", &script])
        };
        match res {
            Ok((0, _)) => {}
            Ok((code, out)) => {
                let why = if out.trim().is_empty() { format!("Setup exited with code {code}.") } else { out.trim().to_owned() };
                emit_fail(emit, name, "Setup failed", &format!("{name} started, but setup failed"), &why, "setup");
                return false;
            }
            Err(e) => {
                emit_fail(emit, name, "Setup failed", &format!("{name} started, but setup failed"), &e.to_string(), "setup");
                return false;
            }
        }
    }
    true
}

fn retry_setup(v: Value, emit: fn(String), refresh: impl FnOnce()) {
    let name = v["name"].as_str().unwrap_or("").trim().to_owned();
    let recipe = v["recipe"].as_str().unwrap_or("").trim().to_owned();
    let setup_script = v["setupScript"].as_str().unwrap_or("").trim().to_owned();
    if !valid_name(&name) {
        return;
    }
    let provision = match v.get("provision") {
        Some(pv) if !pv.is_null() => match crate::machine_config::provision_from_ui_json(pv) {
            Ok(spec) => spec,
            Err(e) => {
                emit_fail(emit, &name, "Setup failed", "Invalid machine config", &e.to_string(), "setup");
                return;
            }
        },
        _ => crate::machine_config::ProvisionSpec::default(),
    };
    let cid = match resolve_machine_id(&name) {
        Ok(id) => id,
        Err(e) => {
            emit_fail(emit, &name, "Setup failed", &format!("{name} is not a Kiri machine"), &e.to_string(), "setup");
            return;
        }
    };
    let allow_ssh_keys = client::request("GET", &format!("/containers/{}/json", urlish(&cid)), None)
        .ok()
        .filter(|r| r.ok())
        .is_some_and(|r| r.json()["Config"]["Labels"][LABEL_HOME].as_str() == Some("local"));
    let (user, uid, _) = host_user();
    match client::request("POST", &format!("/containers/{}/start", urlish(&cid)), None) {
        Ok(r) if r.ok() || r.status == 304 => {}
        Ok(r) => {
            emit_fail(emit, &name, "Setup failed", &format!("{name} could not be started"), &r.error(), "setup");
            refresh();
            return;
        }
        Err(e) => {
            emit_fail(emit, &name, "Setup failed", &format!("{name} could not be started"), &e.to_string(), "setup");
            refresh();
            return;
        }
    }
    match client::exec(&cid, &["sh", "-c", WAIT_USER_CMD]) {
        Ok((0, _)) => {}
        Ok((code, out)) => {
            let why = if out.trim().is_empty() {
                format!("Machine initialization did not finish (exit {code}).")
            } else {
                out.trim().to_owned()
            };
            emit_fail(emit, &name, "Setup failed", &format!("{name} didn't finish setting up"), &why, "setup");
            refresh();
            return;
        }
        Err(e) => {
            emit_fail(emit, &name, "Setup failed", &format!("{name} didn't finish setting up"), &e.to_string(), "setup");
            refresh();
            return;
        }
    }
    if !provision.is_empty()
        && let Err(e) = crate::machine_config::apply_provision_with(&cid, &provision, uid, allow_ssh_keys, client::exec, |step| {
            emit_progress(emit, &name, step, None);
        })
    {
        emit_fail(emit, &name, "Provisioning failed", &format!("{name} started, but provisioning failed"), &e.to_string(), "setup");
        sync_ssh_config_if_enabled();
        refresh();
        return;
    }
    if run_machine_setup(&cid, &name, &recipe, &setup_script, &user, emit) {
        sync_ssh_config_if_enabled();
        refresh();
        emit(json!({"type": "machineready", "name": name}).to_string());
    } else {
        refresh();
    }
}

fn update_machine(v: Value, emit: fn(String), refresh: impl FnOnce()) {
    let id = v["id"].as_str().unwrap_or("").trim().to_owned();
    let old_name = v["oldName"].as_str().unwrap_or("").trim().to_owned();
    let new_name = v["name"].as_str().unwrap_or(&old_name).trim().to_owned();
    if id.is_empty() || !valid_name(&old_name) || !valid_name(&new_name) {
        emit(json!({"type": "machineupdated", "oldName": old_name, "error": "Use letters, numbers and dashes only."}).to_string());
        return;
    }

    let has_structural = v.get("mounts").is_some()
        || v.get("systemd").is_some()
        || v.get("docker").is_some()
        || v.get("sshAgent").is_some()
        || v.get("hostBridge").is_some();

    if has_structural {
        let old_info = match client::request("GET", &format!("/containers/{}/json", urlish(&id)), None) {
            Ok(r) if r.ok() => r.json(),
            Ok(r) => {
                emit(json!({"type": "machineupdated", "oldName": old_name, "error": r.error()}).to_string());
                return;
            }
            Err(e) => {
                emit(json!({"type": "machineupdated", "oldName": old_name, "error": e.to_string()}).to_string());
                return;
            }
        };
        let Some(inspected_name) = old_info["Config"]["Labels"][LABEL].as_str().filter(|s| valid_name(s)).map(str::to_owned) else {
            emit(json!({"type": "machineupdated", "oldName": old_name, "error": "not a Kiri machine"}).to_string());
            return;
        };
        let cur_spec = spec_from_inspect(&old_info);
        let mut next_spec = cur_spec.clone();
        if let Some(arr) = v.get("mounts").and_then(Value::as_array) {
            let mut parsed = Vec::with_capacity(arr.len());
            for item in arr {
                let src = item["source"].as_str().unwrap_or("").trim().to_owned();
                let tgt = item["target"].as_str().unwrap_or("").trim().to_owned();
                let ro = item["ro"] == true || item["readonly"] == true;
                parsed.push((src, tgt, ro));
            }
            next_spec.extra_mounts = parsed;
        }
        if let Some(s) = v.get("systemd").and_then(Value::as_bool) {
            next_spec.systemd = s;
        }
        if let Some(d) = v.get("docker").and_then(Value::as_bool) {
            next_spec.docker = d;
        }
        if let Some(a) = v.get("sshAgent").and_then(Value::as_bool) {
            next_spec.ssh_agent = a;
        }
        if let Some(b) = v.get("hostBridge").and_then(Value::as_bool) {
            next_spec.host_bridge = b;
        }

        let structural_changed = next_spec.extra_mounts != cur_spec.extra_mounts
            || next_spec.systemd != cur_spec.systemd
            || next_spec.docker != cur_spec.docker
            || next_spec.ssh_agent != cur_spec.ssh_agent
            || next_spec.host_bridge != cur_spec.host_bridge;

        if structural_changed {
            if next_spec.systemd && next_spec.distro == "alpine" {
                emit(json!({"type": "machineupdated", "oldName": old_name, "error": "Alpine does not support systemd."}).to_string());
                return;
            }
            if let Some(c) = v.get("cpus") {
                next_spec.cpus = if c.is_null() { None } else { c.as_f64() };
                if let Some(cv) = next_spec.cpus
                    && (!cv.is_finite() || !(0.1..=1024.0).contains(&cv))
                {
                    emit(json!({"type": "machineupdated", "oldName": old_name, "error": "CPU limit must be between 0.1 and 1024."}).to_string());
                    return;
                }
            }
            if let Some(m) = v.get("memmb") {
                if m.is_null() {
                    next_spec.mem_bytes = None;
                } else {
                    match m.as_u64().and_then(|mv| mv.checked_mul(1024 * 1024).filter(|&b| mv >= 128 && b <= i64::MAX as u64)) {
                        Some(bytes) => next_spec.mem_bytes = Some(bytes),
                        None => {
                            emit(json!({"type": "machineupdated", "oldName": old_name, "error": "Memory limit must be at least 128 MB."}).to_string());
                            return;
                        }
                    }
                }
            }
            if let Some(req_mb) = v.get("storagemb").and_then(Value::as_u64) {
                match cur_spec.storage_mb {
                    None => {
                        emit(json!({"type": "machineupdated", "oldName": old_name, "error": "Storage limits are set when a machine is created."}).to_string());
                        return;
                    }
                    Some(cur_mb) if req_mb < cur_mb => {
                        emit(json!({"type": "machineupdated", "oldName": old_name, "error": "Storage limit can only be increased."}).to_string());
                        return;
                    }
                    Some(_) => next_spec.storage_mb = Some(req_mb),
                }
            }
            if let Some(auto) = v.get("auto").and_then(Value::as_bool) {
                next_spec.auto_start = auto;
            }
            if let Some(ap) = v.get("autoports").and_then(Value::as_bool) {
                next_spec.autoports_off = !ap;
            }
            if let Err(msg) = validate_spec_mounts(&mut next_spec) {
                emit(json!({"type": "machineupdated", "oldName": old_name, "error": msg}).to_string());
                return;
            }
            if new_name != inspected_name {
                match client::request("GET", &format!("/containers/{}/json", urlish(&container_name(&new_name))), None) {
                    Ok(r) if r.status == 404 => {}
                    Ok(r) if r.ok() => {
                        emit(json!({"type": "machineupdated", "oldName": old_name, "error": format!("A machine named {new_name} already exists.")}).to_string());
                        return;
                    }
                    Ok(r) => {
                        emit(json!({"type": "machineupdated", "oldName": old_name, "error": r.error()}).to_string());
                        return;
                    }
                    Err(e) => {
                        emit(json!({"type": "machineupdated", "oldName": old_name, "error": e.to_string()}).to_string());
                        return;
                    }
                }
            }
            let b_repo = base_repo(&inspected_name);
            let b_tag = format!("update-{}", unique_tag_suffix());
            let new_base_ref = format!("{b_repo}:{b_tag}");

            // Stop the running machine BEFORE committing so services flush all
            // in-memory state cleanly to disk and no shutdown writes are lost.
            let was_running = old_info["State"]["Running"].as_bool() == Some(true);
            let restart_old_note = || -> String {
                if !was_running {
                    return String::new();
                }
                match client::request("POST", &format!("/containers/{}/start", urlish(&id)), None) {
                    Ok(sr) if sr.ok() || sr.status == 304 => " (previous machine kept running)".to_owned(),
                    Ok(sr) => format!(" (previous machine could not be restarted: {})", sr.error()),
                    Err(se) => format!(" (previous machine could not be restarted: {se})"),
                }
            };
            if was_running {
                match client::request("POST", &format!("/containers/{}/stop", urlish(&id)), None) {
                    Ok(r) if r.ok() || r.status == 304 => {}
                    Ok(r) => {
                        let note = restart_old_note();
                        emit(json!({"type": "machineupdated", "oldName": old_name, "error": format!("{}{note}", r.error())}).to_string());
                        refresh();
                        return;
                    }
                    Err(e) => {
                        let note = restart_old_note();
                        emit(json!({"type": "machineupdated", "oldName": old_name, "error": format!("{e}{note}")}).to_string());
                        refresh();
                        return;
                    }
                }
            }
            let commit_path = format!(
                "/commit?container={}&repo={}&tag={}&pause=0",
                urlish(&id),
                urlish(&b_repo),
                urlish(&b_tag),
            );
            match client::request("POST", &commit_path, Some(&json!({}))) {
                Ok(r) if r.ok() => {}
                Ok(r) => {
                    let note = restart_old_note();
                    emit(json!({"type": "machineupdated", "oldName": old_name, "error": format!("{}{note}", r.error())}).to_string());
                    refresh();
                    return;
                }
                Err(e) => {
                    let note = restart_old_note();
                    emit(json!({"type": "machineupdated", "oldName": old_name, "error": format!("{e}{note}")}).to_string());
                    refresh();
                    return;
                }
            }
            let new_cid = match swap_machine_from_spec(&inspected_name, &id, &old_info, &new_base_ref, &next_spec, true) {
                Ok(cid) => cid,
                Err(msg) => {
                    emit(json!({"type": "machineupdated", "oldName": old_name, "error": msg}).to_string());
                    refresh();
                    return;
                }
            };
            if new_name != inspected_name {
                match client::request("POST", &format!("/containers/{}/rename?name={}", urlish(&new_cid), urlish(&container_name(&new_name))), None) {
                    Ok(r) if r.ok() => {
                        transfer_machine_images(&inspected_name, &new_name);
                    }
                    Ok(r) => {
                        sync_ssh_config_if_enabled();
                        // Emit newId BEFORE refresh so the UI pins the open panel and clears the lock cleanly.
                        emit(json!({"type": "machineupdated", "oldName": old_name, "name": inspected_name, "newId": new_cid, "error": format!("Updated machine settings, but rename failed: {}", r.error())}).to_string());
                        refresh();
                        return;
                    }
                    Err(e) => {
                        sync_ssh_config_if_enabled();
                        emit(json!({"type": "machineupdated", "oldName": old_name, "name": inspected_name, "newId": new_cid, "error": format!("Updated machine settings, but rename failed: {e}")}).to_string());
                        refresh();
                        return;
                    }
                }
            }
            sync_ssh_config_if_enabled();
            // Emit newId BEFORE refresh so the UI pins the open panel and clears the lock before `lists` arrives.
            emit(json!({"type": "machineupdated", "oldName": old_name, "name": new_name, "newId": new_cid}).to_string());
            refresh();
            return;
        }
    }

    let mut body = serde_json::Map::new();
    if let Some(c) = v.get("cpus") {
        body.insert("cpus".to_owned(), c.clone());
    }
    if let Some(m) = v.get("memmb") {
        body.insert("memory_mb".to_owned(), m.clone());
    }
    if let Some(s) = v.get("storagemb").and_then(Value::as_u64) {
        body.insert("storage_mb".to_owned(), json!(s));
    }
    if let Some(auto) = v.get("auto").and_then(Value::as_bool) {
        body.insert("auto_start".to_owned(), json!(auto));
    }
    if let Some(autoports) = v.get("autoports").and_then(Value::as_bool) {
        body.insert("autoports".to_owned(), json!(autoports));
    }

    let had_settings = !body.is_empty();
    if had_settings {
        match client::request("POST", &format!("/kiri/machines/{}/settings", urlish(&id)), Some(&Value::Object(body))) {
            Ok(r) if r.ok() => {}
            Ok(r) => {
                emit(json!({"type": "machineupdated", "oldName": old_name, "error": r.error()}).to_string());
                return;
            }
            Err(e) => {
                emit(json!({"type": "machineupdated", "oldName": old_name, "error": e.to_string()}).to_string());
                return;
            }
        }
    }

    if new_name != old_name {
        // Always inspect container `id` before renaming so snapshot/base tag
        // transfers use the verified live `dev.kiri.machine` label, never a
        // stale client-supplied `oldName`.
        let inspected_name = match client::request("GET", &format!("/containers/{}/json", urlish(&id)), None) {
            Ok(r) if r.ok() => match r.json()["Config"]["Labels"][LABEL].as_str().filter(|s| valid_name(s)) {
                Some(n) => n.to_owned(),
                None => {
                    emit(json!({"type": "machineupdated", "oldName": old_name, "error": "not a Kiri machine"}).to_string());
                    return;
                }
            },
            Ok(r) => {
                emit(json!({"type": "machineupdated", "oldName": old_name, "error": r.error()}).to_string());
                return;
            }
            Err(e) => {
                emit(json!({"type": "machineupdated", "oldName": old_name, "error": e.to_string()}).to_string());
                return;
            }
        };
        let next_cname = container_name(&new_name);
        match client::request("POST", &format!("/containers/{}/rename?name={}", urlish(&id), urlish(&next_cname)), None) {
            Ok(r) if r.ok() => {
                if inspected_name != new_name {
                    transfer_machine_images(&inspected_name, &new_name);
                }
                sync_ssh_config_if_enabled();
            }
            Ok(r) => {
                emit(json!({"type": "machineupdated", "oldName": old_name, "error": r.error()}).to_string());
                return;
            }
            Err(e) => {
                emit(json!({"type": "machineupdated", "oldName": old_name, "error": e.to_string()}).to_string());
                return;
            }
        }
    }

    refresh();
    emit(json!({"type": "machineupdated", "oldName": old_name, "name": new_name}).to_string());
}

fn mount_conflicts_with_ssh_keys(target: &str, home: &str) -> bool {
    let home_norm = home.trim_end_matches('/');
    let ssh_dir = format!("{home_norm}/.ssh");
    let ssh_prefix = format!("{ssh_dir}/");
    let ancestor_prefix = format!("{}/", target.trim_end_matches('/'));
    target == ssh_dir || target.starts_with(&ssh_prefix) || home_norm.starts_with(&ancestor_prefix)
}

fn user_networks_from_inspect(old_info: &Value, old_id: &str) -> Vec<(String, Vec<String>)> {
    let short_old = &old_id[..old_id.len().min(12)];
    let mut user_nets: Vec<(String, Vec<String>)> = Vec::new();
    if let Some(nets) = old_info["NetworkSettings"]["Networks"].as_object() {
        for (net_name, ep) in nets {
            if net_name.is_empty() || matches!(net_name.as_str(), "bridge" | "host" | "none") {
                continue;
            }
            let aliases = ep["Aliases"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str())
                .filter(|a| !a.is_empty() && *a != old_id && *a != short_old)
                .map(str::to_owned)
                .collect();
            user_nets.push((net_name.clone(), aliases));
        }
    }
    user_nets.sort_by(|a, b| a.0.cmp(&b.0));
    user_nets
}

fn swap_machine_from_spec(
    name: &str,
    old_id: &str,
    old_info: &Value,
    new_base_ref: &str,
    spec: &MachineSpecFromInspect,
    already_stopped: bool,
) -> Result<String, String> {
    let was_running = old_info["State"]["Running"].as_bool() == Some(true);
    let old_image = old_info["Config"]["Image"].as_str().unwrap_or_default().to_owned();
    let user_nets = user_networks_from_inspect(old_info, old_id);

    let b_repo = base_repo(name);
    let restart_note = || -> String {
        if !was_running {
            return String::new();
        }
        match client::request("POST", &format!("/containers/{}/start", urlish(old_id)), None) {
            Ok(sr) if sr.ok() || sr.status == 304 => " (previous machine kept running)".to_owned(),
            Ok(sr) => format!(" (previous machine could not be restarted: {})", sr.error()),
            Err(se) => format!(" (previous machine could not be restarted: {se})"),
        }
    };
    if !already_stopped {
        match client::request("POST", &format!("/containers/{}/stop", urlish(old_id)), None) {
            Ok(r) if r.ok() || r.status == 304 => {}
            Ok(r) => {
                let note = restart_note();
                let _ = client::request("DELETE", &format!("/images/{}?force=1", urlish(new_base_ref)), None);
                return Err(format!("{}{note}", r.error()));
            }
            Err(e) => {
                let note = restart_note();
                let _ = client::request("DELETE", &format!("/images/{}?force=1", urlish(new_base_ref)), None);
                return Err(format!("{e}{note}"));
            }
        }
    }
    let rb_name = format!("rb-{}", unique_tag_suffix());
    match client::request("POST", &format!("/containers/{}/rename?name={}", urlish(old_id), urlish(&container_name(&rb_name))), None) {
        Ok(r) if r.ok() => {}
        Ok(r) => {
            let note = restart_note();
            let _ = client::request("DELETE", &format!("/images/{}?force=1", urlish(new_base_ref)), None);
            return Err(format!("{}{note}", r.error()));
        }
        Err(e) => {
            let note = restart_note();
            let _ = client::request("DELETE", &format!("/images/{}?force=1", urlish(new_base_ref)), None);
            return Err(format!("{e}{note}"));
        }
    }
    let do_rollback = || -> String {
        let ren = client::request("POST", &format!("/containers/{}/rename?name={}", urlish(old_id), urlish(&container_name(name))), None);
        let _ = client::request("DELETE", &format!("/images/{}?force=1", urlish(new_base_ref)), None);
        match ren {
            Ok(r) if r.ok() => {
                if !was_running {
                    return " (restored previous machine state)".to_owned();
                }
                match client::request("POST", &format!("/containers/{}/start", urlish(old_id)), None) {
                    Ok(sr) if sr.ok() || sr.status == 304 => " (restored previous machine state)".to_owned(),
                    Ok(sr) => format!(" (restored previous machine name, but restart failed: {})", sr.error()),
                    Err(se) => format!(" (restored previous machine name, but restart failed: {se})"),
                }
            }
            Ok(r) => format!(" (rollback rename failed: {}; previous machine is preserved as {})", r.error(), container_name(&rb_name)),
            Err(e) => format!(" (rollback rename failed: {e}; previous machine is preserved as {})", container_name(&rb_name)),
        }
    };
    let new_cid = match create_and_start_from_spec(name, new_base_ref, spec) {
        Ok(cid) => cid,
        Err(msg) => {
            let note = do_rollback();
            return Err(format!("{msg}{note}"));
        }
    };
    for (net_name, aliases) in &user_nets {
        let mut payload = json!({"Container": new_cid});
        if !aliases.is_empty() {
            payload["EndpointConfig"] = json!({"Aliases": aliases});
        }
        let conn_err = match client::request("POST", &format!("/networks/{}/connect", urlish(net_name)), Some(&payload)) {
            Ok(r) if r.ok() => None,
            Ok(r) => Some(r.error()),
            Err(e) => Some(e.to_string()),
        };
        if let Some(err_msg) = conn_err {
            let _ = client::request("DELETE", &format!("/containers/{}?force=1", urlish(&new_cid)), None);
            let note = do_rollback();
            return Err(format!("Couldn't reconnect network {net_name}: {err_msg}{note}"));
        }
    }
    if !was_running {
        match client::request("POST", &format!("/containers/{}/stop", urlish(&new_cid)), None) {
            Ok(r) if r.ok() || r.status == 304 => {}
            Ok(r) => {
                let _ = client::request("DELETE", &format!("/containers/{}?force=1", urlish(&new_cid)), None);
                let note = do_rollback();
                return Err(format!("Couldn't stop replaced machine: {}{note}", r.error()));
            }
            Err(e) => {
                let _ = client::request("DELETE", &format!("/containers/{}?force=1", urlish(&new_cid)), None);
                let note = do_rollback();
                return Err(format!("Couldn't stop replaced machine: {e}{note}"));
            }
        }
    }
    let _ = client::request("DELETE", &format!("/containers/{}", urlish(old_id)), None);
    if old_image.starts_with(BASE_REPO_PREFIX) && old_image != new_base_ref {
        let _ = client::request("DELETE", &format!("/images/{}", urlish(&old_image)), None);
    }
    let old_base_prefix = format!("{b_repo}:");
    if let Ok(r) = client::request("GET", "/images/json", None)
        && r.ok()
    {
        for img in r.json().as_array().into_iter().flatten() {
            for rtag in img["RepoTags"].as_array().into_iter().flatten().filter_map(|v| v.as_str()) {
                if rtag.starts_with(&old_base_prefix) && rtag != new_base_ref {
                    let _ = client::request("DELETE", &format!("/images/{}", urlish(rtag)), None);
                }
            }
        }
    }
    Ok(new_cid)
}

fn delete_machine_with<Req>(id: &str, mut req: Req) -> Result<Option<String>, String>
where
    Req: FnMut(&str, &str, Option<&Value>) -> io::Result<client::Response>,
{
    let id = id.trim();
    if id.is_empty() || id.contains(['/', '?', '#', '\\', '\r', '\n', '\0']) {
        return Err("invalid machine id".to_owned());
    }
    let escaped = urlish(id);
    let info = req("GET", &format!("/containers/{escaped}/json"), None).map_err(|e| e.to_string())?;
    if info.status == 404 {
        return Ok(None);
    }
    if !info.ok() {
        return Err(info.error());
    }
    let info_json = info.json();
    let Some(machine_name) = info_json["Config"]["Labels"][LABEL].as_str().filter(|s| valid_name(s)).map(str::to_owned) else {
        return Err("not a Kiri machine".to_owned());
    };
    let inspected_id = info_json["Id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains(['/', '?', '#', '\\', '\r', '\n', '\0']));
    if inspected_id != Some(id) {
        return Err("machine id mismatch".to_owned());
    }
    // Always stop cleanly before deleting so systemd, services, and open host
    // writes flush cleanly. Already-stopped machines return 304 immediately
    // without waking a sleeping VM.
    let stop = req("POST", &format!("/containers/{escaped}/stop"), None).map_err(|e| e.to_string())?;
    if stop.status == 404 {
        return Ok(None);
    }
    if !stop.ok() && stop.status != 304 {
        return Err(stop.error());
    }
    let rm = req("DELETE", &format!("/containers/{escaped}?v=1"), None).map_err(|e| e.to_string())?;
    if rm.status == 404 {
        Ok(None)
    } else if rm.ok() {
        Ok(Some(machine_name))
    } else {
        Err(rm.error())
    }
}

fn delete_machine(v: Value, emit: fn(String), refresh: impl FnOnce()) {
    let id = v["id"].as_str().unwrap_or("").trim().to_owned();
    match delete_machine_with(&id, client::request) {
        Ok(deleted_name) => {
            if let Some(real_name) = deleted_name {
                cleanup_machine_images(&real_name);
            }
            sync_ssh_config_if_enabled();
            refresh();
        }
        Err(msg) => {
            emit(json!({"type": "removefailed", "id": id, "error": msg}).to_string());
            emit(json!({"type": "notice", "kind": "error", "text": msg}).to_string());
            refresh();
        }
    }
}

fn transfer_machine_images(old_name: &str, new_name: &str) {
    let old_snap_prefix = format!("{}:", snapshot_repo(old_name));
    let new_snap_repo = snapshot_repo(new_name);
    let old_base_prefix = format!("{}:", base_repo(old_name));
    let new_base_repo = base_repo(new_name);
    let Ok(r) = client::request("GET", "/images/json", None) else { return };
    if !r.ok() {
        return;
    }
    for img in r.json().as_array().into_iter().flatten() {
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
            if client::request("POST", &format!("/images/{}/tag?repo={}&tag={}", urlish(rtag), urlish(new_repo), urlish(tag)), None)
                .is_ok_and(|res| res.ok())
            {
                let _ = client::request("DELETE", &format!("/images/{}", urlish(rtag)), None);
            }
        }
    }
}

fn cleanup_machine_images(name: &str) {
    let snap_prefix = format!("{}:", snapshot_repo(name));
    let base_prefix = format!("{}:", base_repo(name));
    let Ok(r) = client::request("GET", "/images/json", None) else { return };
    if !r.ok() {
        return;
    }
    for img in r.json().as_array().into_iter().flatten() {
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
            let path = if force {
                format!("/images/{}?force=1", urlish(rtag))
            } else {
                format!("/images/{}", urlish(rtag))
            };
            let _ = client::request("DELETE", &path, None);
        }
    }
}

fn inspect_machine(name: &str) -> Result<(String, Value), String> {
    if !valid_name(name) {
        return Err("Invalid machine name.".to_owned());
    }
    let cname = container_name(name);
    let r = client::request("GET", &format!("/containers/{}/json", urlish(&cname)), None).map_err(|e| e.to_string())?;
    if r.status == 404 {
        return Err(format!("Machine {name} not found."));
    }
    if !r.ok() {
        return Err(r.error());
    }
    let info = r.json();
    if info["Config"]["Labels"][LABEL].as_str() != Some(name) {
        return Err(format!("{name} is not a Kiri machine."));
    }
    let id = info["Id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 64 && !s.contains(['/', '?', '#', '\\', '\r', '\n', '\0']))
        .ok_or_else(|| format!("Machine {name} returned an invalid container ID."))?
        .to_owned();
    Ok((id, info))
}

#[derive(Clone)]
struct MachineSpecFromInspect {
    distro: String,
    home_kind: String,
    folder: String,
    drive: String,
    extra_mounts: Vec<(String, String, bool)>,
    docker: bool,
    ssh_agent: bool,
    host_bridge: bool,
    systemd: bool,
    arch: Option<String>,
    cpus: Option<f64>,
    mem_bytes: Option<u64>,
    storage_mb: Option<u64>,
    auto_start: bool,
    autoports_off: bool,
}

fn spec_from_inspect(info: &Value) -> MachineSpecFromInspect {
    let labels = &info["Config"]["Labels"];
    let hc = &info["HostConfig"];
    let distro = labels[LABEL_DISTRO].as_str().unwrap_or("custom").to_owned();
    let home_lbl = labels[LABEL_HOME].as_str().unwrap_or(if cfg!(windows) { "local" } else { "host" });
    let (home_kind, folder) = match home_lbl {
        "host" => ("host".to_owned(), String::new()),
        "local" => ("local".to_owned(), String::new()),
        other => ("folder".to_owned(), other.to_owned()),
    };
    let drive = labels[LABEL_FOLDER].as_str().unwrap_or("").to_owned();
    let extra_mounts = labels[LABEL_MOUNTS]
        .as_str()
        .and_then(|s| serde_json::from_str::<Vec<Value>>(s).ok())
        .map(|arr| {
            arr.into_iter()
                .filter_map(|v| Some((v["source"].as_str()?.to_owned(), v["target"].as_str()?.to_owned(), v["ro"] == true)))
                .collect()
        })
        .unwrap_or_default();
    let cpus = hc["NanoCpus"].as_i64().filter(|&n| n > 0).map(|n| ((n as f64 / 1_000_000_000.0) * 100.0).round() / 100.0);
    let mem_bytes = hc["Memory"].as_u64().filter(|&b| b >= 128 * 1024 * 1024);
    let storage_mb = labels[LABEL_STORAGE].as_str().and_then(|s| s.parse::<u64>().ok()).filter(|&m| m >= 64);
    let auto_start = hc["RestartPolicy"]["Name"].as_str().is_none_or(|n| n != "no");
    MachineSpecFromInspect {
        distro,
        home_kind,
        folder,
        drive,
        extra_mounts,
        docker: labels[LABEL_DOCKER].as_str() == Some("1"),
        ssh_agent: labels[LABEL_SSH_AGENT].as_str() == Some("1"),
        host_bridge: labels[LABEL_HOST_BRIDGE].as_str() == Some("1"),
        systemd: labels[LABEL_SYSTEMD].as_str() == Some("1"),
        arch: labels[LABEL_ARCH].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
        cpus,
        mem_bytes,
        storage_mb,
        auto_start,
        autoports_off: labels[LABEL_AUTOPORTS].as_str() == Some("off"),
    }
}

/// Converts a WSL `/mnt/<drive>/...` path stored by the Windows CLI back into
/// a Windows `C:\...` path when the Windows desktop UI clones or restores it.
fn maybe_wsl_path_to_host(raw: &str) -> String {
    if cfg!(windows)
        && let Some(rest) = raw.strip_prefix("/mnt/")
    {
        let mut parts = rest.splitn(2, '/');
        if let Some(drive) = parts.next()
            && drive.len() == 1
            && drive.as_bytes()[0].is_ascii_alphabetic()
        {
            let d = drive.to_ascii_uppercase();
            return match parts.next() {
                Some(tail) if !tail.is_empty() => format!("{d}:\\{}", tail.replace('/', "\\")),
                _ => format!("{d}:\\"),
            };
        }
    }
    raw.to_owned()
}

fn validate_spec_mounts(spec: &mut MachineSpecFromInspect) -> Result<(), String> {
    if spec.home_kind == "folder" {
        if spec.folder.is_empty() {
            return Err("Choose a home folder first.".to_owned());
        }
        let mapped = maybe_wsl_path_to_host(&spec.folder);
        let p = Path::new(&mapped);
        if !p.is_dir() {
            return Err(format!("Home folder {} is not available.", spec.folder));
        }
        if is_fat_fs(p) {
            return Err("exFAT and FAT drives cannot be used as a Linux home folder.".to_owned());
        }
        if let Ok(abs) = std::fs::canonicalize(p) {
            spec.folder = abs.to_string_lossy().into_owned();
        } else {
            spec.folder = mapped;
        }
    }
    if !spec.drive.is_empty() {
        let mapped = maybe_wsl_path_to_host(&spec.drive);
        let p = Path::new(&mapped);
        if !p.is_dir() {
            return Err(format!("Extra folder {} is not available.", spec.drive));
        }
        if let Ok(abs) = std::fs::canonicalize(p) {
            spec.drive = abs.to_string_lossy().into_owned();
        } else {
            spec.drive = mapped;
        }
    }
    let (user, _, _) = host_user();
    let target_home = if spec.home_kind == "host" && !cfg!(windows) { host_home_for(&user) } else { own_home_for(&user) };
    let implicit_host = if matches!(spec.home_kind.as_str(), "host" | "local") && !homes_dir().is_empty() {
        Some(if user == "root" { homes_dir().to_owned() } else { host_home_for(&user) })
    } else {
        None
    };
    let drive_target = (!spec.drive.is_empty()).then(|| extra_mount_target(&spec.drive));
    let mut seen = std::collections::BTreeSet::new();
    for (src, tgt, _) in &mut spec.extra_mounts {
        let mapped_src = maybe_wsl_path_to_host(src);
        if mapped_src.is_empty() || mapped_src.bytes().any(|b| b.is_ascii_control() || b == 0) || is_forbidden_host_source(&mapped_src) {
            return Err(format!("Invalid mount source: {src}"));
        }
        let norm = normalize_mount_target(tgt, spec.systemd)?;
        if norm == target_home || implicit_host.as_deref() == Some(norm.as_str()) || drive_target.as_deref() == Some(norm.as_str()) {
            return Err(format!("Mount target {norm} collides with an existing machine folder."));
        }
        if !seen.insert(norm.clone()) {
            return Err(format!("Duplicate mount target: {norm}"));
        }
        let p = Path::new(mapped_src.as_str());
        if !p.exists() {
            return Err(format!("Mounted folder {src} is not available."));
        }
        let abs = std::fs::canonicalize(p).map_err(|e| format!("Could not resolve {src}: {e}"))?;
        let abs_s = abs.to_string_lossy().into_owned();
        if is_forbidden_host_source(&abs_s) {
            return Err("Refusing to mount a host or drive root into a machine.".to_owned());
        }
        *src = abs_s;
        *tgt = norm;
    }
    Ok(())
}

fn build_container_body_from_spec(name: &str, image: &str, spec: &MachineSpecFromInspect, boot_token: &str) -> Value {
    let (user, uid, gid) = host_user();
    let homes = homes_dir();
    let target_home = if spec.home_kind == "host" && !cfg!(windows) { host_home_for(&user) } else { own_home_for(&user) };
    let make_local = if spec.home_kind == "local" && !cfg!(windows) { "1" } else { "0" };
    let force_home = if spec.home_kind == "host" || cfg!(windows) { "0" } else { "1" };
    let want_systemd = if spec.systemd { "1" } else { "0" };
    let want_docker = if spec.docker { "1" } else { "0" };
    let want_ssh_agent = if spec.ssh_agent { "1" } else { "0" };
    let want_host_bridge = if spec.host_bridge { "1" } else { "0" };
    let init_head = r#"set -e
u="$1"; uid="$2"; gid="$3"; thome="$4"; homes="$5"; mklocal="$6"; wantsys="$7"; forcehome="$8"; wantdocker="$9"; wantsshagent="${10}"; wanthostbridge="${11}""#;
    let init_mid = r#"
if [ "$u" != "root" ] && ! id -u "$u" >/dev/null 2>&1; then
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
elif [ "$u" != "root" ] && [ "$forcehome" = "1" ]; then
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
if [ "$u" != "root" ] && [ "$forcehome" = "1" ]; then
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

    let mut binds: Vec<String> = Vec::new();
    let mut mounts: Vec<Value> = Vec::new();
    if matches!(spec.home_kind.as_str(), "host" | "local") && !homes.is_empty() {
        if user == "root" {
            binds.push(format!("{homes}:{homes}"));
        } else {
            let hh = host_home_for(&user);
            binds.push(format!("{hh}:{hh}"));
        }
    }
    if spec.docker {
        binds.push(format!("{}:{DOCKER_SOCK}", docker_sock_source()));
    }
    if spec.ssh_agent {
        binds.push(format!("{SSH_AGENT_SOCK}:{SSH_AGENT_SOCK}"));
    }
    if spec.host_bridge {
        binds.push(format!("{HOST_BRIDGE_SOCK}:{HOST_BRIDGE_SOCK}"));
    }
    if spec.home_kind == "folder" && !spec.folder.is_empty() {
        mounts.push(json!({"Type": "bind", "Source": to_engine_bind_path(&spec.folder), "Target": target_home}));
    }
    if !spec.drive.is_empty() {
        mounts.push(json!({"Type": "bind", "Source": to_engine_bind_path(&spec.drive), "Target": extra_mount_target(&spec.drive)}));
    }
    for (src, tgt, ro) in &spec.extra_mounts {
        if *ro {
            mounts.push(json!({"Type": "bind", "Source": to_engine_bind_path(src), "Target": tgt, "ReadOnly": true}));
        } else {
            mounts.push(json!({"Type": "bind", "Source": to_engine_bind_path(src), "Target": tgt}));
        }
    }
    let mut labels = serde_json::Map::new();
    labels.insert(LABEL.to_owned(), name.into());
    labels.insert(LABEL_DISTRO.to_owned(), spec.distro.as_str().into());
    labels.insert(
        LABEL_HOME.to_owned(),
        match spec.home_kind.as_str() {
            "folder" => spec.folder.as_str().into(),
            "local" => "local".into(),
            _ => "host".into(),
        },
    );
    if !spec.drive.is_empty() {
        labels.insert(LABEL_FOLDER.to_owned(), spec.drive.as_str().into());
    }
    if !spec.extra_mounts.is_empty() {
        let serialized: Vec<Value> = spec
            .extra_mounts
            .iter()
            .map(|(s, t, ro)| json!({"source": s, "target": t, "ro": ro}))
            .collect();
        labels.insert(LABEL_MOUNTS.to_owned(), Value::String(json!(serialized).to_string()));
    }
    if spec.docker {
        labels.insert(LABEL_DOCKER.to_owned(), "1".into());
    }
    if spec.ssh_agent {
        labels.insert(LABEL_SSH_AGENT.to_owned(), "1".into());
    }
    if spec.host_bridge {
        labels.insert(LABEL_HOST_BRIDGE.to_owned(), "1".into());
    }
    if spec.systemd {
        labels.insert(LABEL_SYSTEMD.to_owned(), "1".into());
    }
    if let Some(ref a) = spec.arch {
        labels.insert(LABEL_ARCH.to_owned(), a.as_str().into());
    }
    labels.insert(LABEL_AUTOPORTS.to_owned(), if spec.autoports_off { "off" } else { "on" }.into());
    if let Some(mb) = spec.storage_mb {
        labels.insert(LABEL_STORAGE.to_owned(), mb.to_string().into());
    }
    let mut host_config = json!({
        "Binds": binds,
        "RestartPolicy": {"Name": if spec.auto_start { "unless-stopped" } else { "no" }},
        "CapAdd": ["NET_ADMIN", "SYS_PTRACE"],
    });
    if !mounts.is_empty() {
        host_config["Mounts"] = json!(mounts);
    }
    if let Some(c) = spec.cpus {
        host_config["NanoCpus"] = json!((c * 1_000_000_000.0).round() as i64);
    }
    if let Some(bytes) = spec.mem_bytes {
        host_config["Memory"] = json!(bytes);
    }
    if let Some(mb) = spec.storage_mb {
        host_config["StorageOpt"] = json!({"size": format!("{mb}m")});
    }
    let mut body = json!({
        "Image": image,
        "Entrypoint": [],
        "User": "0:0",
        "Cmd": ["/bin/sh", "-c", init, "--", user, uid.to_string(), gid.to_string(), target_home, homes, make_local, want_systemd, force_home, want_docker, want_ssh_agent, want_host_bridge, boot_token],
        "Hostname": name,
        "Labels": labels,
        "HostConfig": host_config,
    });
    if spec.systemd {
        body["StopSignal"] = "SIGRTMIN+3".into();
        body["Env"] = json!(["container=docker"]);
        body["HostConfig"]["Privileged"] = true.into();
        body["HostConfig"]["Tmpfs"] = json!({"/run": "exec", "/run/lock": "", "/tmp": "exec"});
    }
    body
}

fn create_and_start_from_spec(name: &str, image: &str, spec: &MachineSpecFromInspect) -> Result<String, String> {
    let boot_token = format!("kiri-boot-{}", unique_tag_suffix());
    let body = build_container_body_from_spec(name, image, spec, &boot_token);
    let cname = container_name(name);
    let mut create_path = format!("/containers/create?name={}", urlish(&cname));
    if let Some(ref a) = spec.arch {
        let plat = if a.contains('/') { a.clone() } else { format!("linux/{a}") };
        create_path.push_str(&format!("&platform={}", urlish(&plat)));
    }
    let created = client::request("POST", &create_path, Some(&body)).map_err(|e| e.to_string())?;
    if !created.ok() {
        return Err(created.error());
    }
    let cid = created.json()["Id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| "Daemon returned invalid container ID.".to_owned())?
        .to_owned();
    let cleanup = |cid: &str| {
        let _ = client::request("DELETE", &format!("/containers/{}?force=1&v=1", urlish(cid)), None);
    };
    match client::request("POST", &format!("/containers/{}/start", urlish(&cid)), None) {
        Ok(r) if r.ok() || r.status == 304 => {}
        Ok(r) => {
            cleanup(&cid);
            return Err(r.error());
        }
        Err(e) => {
            cleanup(&cid);
            return Err(e.to_string());
        }
    }
    let wait = wait_user_cmd(Some(&boot_token));
    match client::exec(&cid, &["sh", "-c", &wait]) {
        Ok((0, _)) => Ok(cid),
        Ok((code, out)) => {
            cleanup(&cid);
            Err(if out.trim().is_empty() {
                format!("Machine initialization did not finish (exit {code}).")
            } else {
                out.trim().to_owned()
            })
        }
        Err(e) => {
            cleanup(&cid);
            Err(e.to_string())
        }
    }
}

fn clone_machine(v: Value, emit: fn(String), refresh: impl FnOnce()) {
    let src = v["src"].as_str().unwrap_or("").trim().to_owned();
    let dst = v["name"].as_str().unwrap_or("").trim().to_owned();
    if !valid_name(&src) || !valid_name(&dst) {
        emit_fail(emit, &dst, "Clone failed", "Invalid machine name", "Use letters, numbers and dashes only.", "other");
        return;
    }
    if src == dst {
        emit_fail(emit, &dst, "Clone failed", "Choose a different name", "Source and destination machine names must be different.", "other");
        return;
    }
    match client::request("GET", &format!("/containers/{}/json", urlish(&container_name(&dst))), None) {
        Ok(probe) if probe.status == 404 => {}
        Ok(probe) if probe.status == 200 => {
            emit_fail(emit, &dst, "Clone failed", &format!("{dst} already exists"), "Choose a different name for the clone.", "other");
            return;
        }
        Ok(probe) => {
            emit_fail(emit, &dst, "Clone failed", &format!("Couldn't check {dst}"), &probe.error(), "other");
            return;
        }
        Err(e) => {
            emit_fail(emit, &dst, "Clone failed", &format!("Couldn't check {dst}"), &e.to_string(), "other");
            return;
        }
    }
    let (src_id, src_info) = match inspect_machine(&src) {
        Ok(x) => x,
        Err(msg) => {
            emit_fail(emit, &dst, "Clone failed", &format!("Couldn't find {src}"), &msg, "other");
            return;
        }
    };
    let mut spec = spec_from_inspect(&src_info);
    if let Some(h) = v["home"].as_str().filter(|s| matches!(*s, "host" | "local" | "folder")) {
        spec.home_kind = h.to_owned();
        if h == "folder" {
            spec.folder = v["folder"].as_str().unwrap_or("").trim().to_owned();
        } else {
            spec.folder.clear();
        }
    }
    if let Err(msg) = validate_spec_mounts(&mut spec) {
        emit_fail(emit, &dst, "Clone failed", "Invalid mount or folder", &msg, "other");
        return;
    }
    emit_progress(emit, &dst, &format!("Cloning {src}…"), None);
    let b_repo = base_repo(&dst);
    let b_tag = format!("clone-{}", unique_tag_suffix());
    let base_ref = format!("{b_repo}:{b_tag}");
    let commit_path = format!(
        "/commit?container={}&repo={}&tag={}&pause=1",
        urlish(&src_id),
        urlish(&b_repo),
        urlish(&b_tag),
    );
    match client::request("POST", &commit_path, Some(&json!({}))) {
        Ok(r) if r.ok() => {}
        Ok(r) => {
            emit_fail(emit, &dst, "Clone failed", &format!("Couldn't clone {src}"), &r.error(), "other");
            return;
        }
        Err(e) => {
            emit_fail(emit, &dst, "Clone failed", &format!("Couldn't clone {src}"), &e.to_string(), "other");
            return;
        }
    }
    emit_progress(emit, &dst, "Starting clone…", None);
    if let Err(msg) = create_and_start_from_spec(&dst, &base_ref, &spec) {
        let _ = client::request("DELETE", &format!("/images/{}?force=1", urlish(&base_ref)), None);
        emit_fail(emit, &dst, "Clone failed", &format!("Couldn't start {dst}"), &msg, "other");
        refresh();
        return;
    }
    sync_ssh_config_if_enabled();
    refresh();
    emit(json!({"type": "machineready", "name": dst}).to_string());
}

fn list_snapshots_for(name: &str) -> Result<Vec<Value>, String> {
    let _ = inspect_machine(name)?;
    let prefix = format!("{}:", snapshot_repo(name));
    let r = client::request("GET", "/images/json", None).map_err(|e| e.to_string())?;
    if !r.ok() {
        return Err(r.error());
    }
    let mut rows: Vec<(i64, String, u64, String)> = Vec::new();
    for img in r.json().as_array().into_iter().flatten() {
        let Some(tags) = img["RepoTags"].as_array() else { continue };
        let created = img["Created"].as_i64().unwrap_or(0);
        let size = img["Size"].as_u64().unwrap_or(0);
        let id = img["Id"].as_str().unwrap_or("").to_owned();
        let has_snap_label = img["Labels"][LABEL_SNAP].as_str().is_some_and(valid_snapshot_name);
        for t in tags.iter().filter_map(|v| v.as_str()) {
            let Some(snap) = t.strip_prefix(&prefix) else { continue };
            if !valid_snapshot_name(snap) || !has_snap_label {
                continue;
            }
            rows.push((created, snap.to_owned(), size, id.clone()));
        }
    }
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    Ok(rows
        .into_iter()
        .map(|(created, snap, size, id)| json!({"name": snap, "created": created, "size": size, "id": id}))
        .collect())
}

fn handle_snapshots(v: Value, emit: fn(String), refresh: impl FnOnce()) {
    let action = v["action"].as_str().unwrap_or("list");
    let name = v["name"].as_str().unwrap_or("").trim().to_owned();
    let snap = v["snap"].as_str().unwrap_or("").trim().to_owned();
    let force = v["force"] == true;
    let emit_err = |msg: String| {
        emit(json!({"type": "machinesnapshots", "name": name, "action": action, "snap": snap, "error": msg}).to_string());
    };
    if !valid_name(&name) {
        emit_err("Invalid machine name.".to_owned());
        return;
    }
    match action {
        "list" => match list_snapshots_for(&name) {
            Ok(snaps) => emit(json!({"type": "machinesnapshots", "name": name, "action": "list", "snapshots": snaps}).to_string()),
            Err(msg) => emit_err(msg),
        },
        "create" => {
            if !valid_snapshot_name(&snap) {
                emit_err("Snapshot name must start with a letter or digit and use only letters, digits, dots, underscores and dashes.".to_owned());
                return;
            }
            let (cid, _) = match inspect_machine(&name) {
                Ok(x) => x,
                Err(msg) => {
                    emit_err(msg);
                    return;
                }
            };
            let repo = snapshot_repo(&name);
            let reference = format!("{repo}:{snap}");
            if !force {
                match client::request("GET", &format!("/images/{}/json", urlish(&reference)), None) {
                    Ok(probe) if probe.status == 404 => {}
                    Ok(probe) if probe.status == 200 => {
                        emit_err(format!("Snapshot {snap:?} already exists for {name}."));
                        return;
                    }
                    Ok(probe) => {
                        emit_err(probe.error());
                        return;
                    }
                    Err(e) => {
                        emit_err(e.to_string());
                        return;
                    }
                }
            }
            let ch1 = format!("LABEL {LABEL_SNAP}={snap}");
            let ch2 = format!("LABEL {LABEL_SNAP_MACHINE}={name}");
            let commit_path = format!(
                "/commit?container={}&repo={}&tag={}&pause=1&changes={}&changes={}",
                urlish(&cid),
                urlish(&repo),
                urlish(&snap),
                urlish(&ch1),
                urlish(&ch2),
            );
            match client::request("POST", &commit_path, Some(&json!({}))) {
                Ok(r) if r.ok() => {
                    let snaps = list_snapshots_for(&name).unwrap_or_default();
                    refresh();
                    emit(json!({"type": "machinesnapshots", "name": name, "action": "create", "snap": snap, "snapshots": snaps}).to_string());
                }
                Ok(r) => emit_err(r.error()),
                Err(e) => emit_err(e.to_string()),
            }
        }
        "delete" => {
            if !valid_snapshot_name(&snap) {
                emit_err("Invalid snapshot name.".to_owned());
                return;
            }
            if let Err(msg) = inspect_machine(&name) {
                emit_err(msg);
                return;
            }
            let reference = snapshot_ref(&name, &snap);
            match client::request("GET", &format!("/images/{}/json", urlish(&reference)), None) {
                Ok(r) if r.ok() && r.json()["Config"]["Labels"][LABEL_SNAP].as_str() == Some(snap.as_str()) => {}
                Ok(r) if r.status == 404 => {
                    emit_err(format!("Snapshot {snap:?} not found."));
                    return;
                }
                Ok(r) => {
                    emit_err(if r.ok() { format!("Snapshot {snap:?} not found.") } else { r.error() });
                    return;
                }
                Err(e) => {
                    emit_err(e.to_string());
                    return;
                }
            }
            // Explicit snapshot delete: force bypasses any stale damaged-container-list
            // refusal while image_remove still enforces the in-use container check.
            match client::request("DELETE", &format!("/images/{}?force=1", urlish(&reference)), None) {
                Ok(r) if r.ok() => {
                    let snaps = list_snapshots_for(&name).unwrap_or_default();
                    refresh();
                    emit(json!({"type": "machinesnapshots", "name": name, "action": "delete", "snap": snap, "snapshots": snaps}).to_string());
                }
                Ok(r) => emit_err(r.error()),
                Err(e) => emit_err(e.to_string()),
            }
        }
        "restore" => {
            if !valid_snapshot_name(&snap) {
                emit_err("Invalid snapshot name.".to_owned());
                return;
            }
            let (old_id, old_info) = match inspect_machine(&name) {
                Ok(x) => x,
                Err(msg) => {
                    emit_err(msg);
                    return;
                }
            };
            let mut spec = spec_from_inspect(&old_info);
            if let Err(msg) = validate_spec_mounts(&mut spec) {
                emit_err(msg);
                return;
            }
            let sref = snapshot_ref(&name, &snap);
            match client::request("GET", &format!("/images/{}/json", urlish(&sref)), None) {
                Ok(r) if r.ok() && r.json()["Config"]["Labels"][LABEL_SNAP].as_str() == Some(snap.as_str()) => {}
                Ok(r) if r.status == 404 => {
                    emit_err(format!("Snapshot {snap:?} not found."));
                    return;
                }
                Ok(r) => {
                    emit_err(if r.ok() { format!("Snapshot {snap:?} not found.") } else { r.error() });
                    return;
                }
                Err(e) => {
                    emit_err(e.to_string());
                    return;
                }
            }
            let b_repo = base_repo(&name);
            let b_tag = format!("restore-{}", unique_tag_suffix());
            let new_base_ref = format!("{b_repo}:{b_tag}");
            match client::request("POST", &format!("/images/{}/tag?repo={}&tag={}", urlish(&sref), urlish(&b_repo), urlish(&b_tag)), None) {
                Ok(r) if r.ok() => {}
                Ok(r) => {
                    emit_err(r.error());
                    return;
                }
                Err(e) => {
                    emit_err(e.to_string());
                    return;
                }
            }
            let new_cid = match swap_machine_from_spec(&name, &old_id, &old_info, &new_base_ref, &spec, false) {
                Ok(cid) => cid,
                Err(msg) => {
                    emit_err(msg);
                    refresh();
                    return;
                }
            };
            sync_ssh_config_if_enabled();
            let snaps = list_snapshots_for(&name).unwrap_or_default();
            // Emit newId BEFORE refresh so the UI pins the open panel to the new container ID.
            emit(json!({"type": "machinesnapshots", "name": name, "action": "restore", "snap": snap, "newId": new_cid, "snapshots": snaps}).to_string());
            refresh();
        }
        _ => emit_err(format!("Unknown snapshot action: {action}")),
    }
}

fn export_is_gzip(path: &Path) -> Result<bool, String> {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        Ok(true)
    } else if lower.ends_with(".tar") {
        Ok(false)
    } else {
        Err("Export filename must end with .tar, .tar.gz, or .tgz.".to_owned())
    }
}

fn export_machine(v: Value, emit: fn(String)) {
    let name = v["name"].as_str().unwrap_or("").trim().to_owned();
    let out_str = v["path"].as_str().unwrap_or("").trim().to_owned();
    let emit_err = |msg: String| {
        emit(json!({"type": "machineexported", "name": name, "path": out_str, "error": msg}).to_string());
    };
    if !valid_name(&name) {
        emit_err("Invalid machine name.".to_owned());
        return;
    }
    if out_str.is_empty() {
        emit_err("Choose an export file path.".to_owned());
        return;
    }
    let out = Path::new(&out_str);
    let gzip = match export_is_gzip(out) {
        Ok(g) => g,
        Err(msg) => {
            emit_err(msg);
            return;
        }
    };
    if out.is_dir() {
        emit_err(format!("{} is a directory.", out.display()));
        return;
    }
    let parent = match out.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    if !parent.is_dir() {
        emit_err(format!("Output folder {} does not exist.", parent.display()));
        return;
    }
    let (cid, _) = match inspect_machine(&name) {
        Ok(x) => x,
        Err(msg) => {
            emit_err(msg);
            return;
        }
    };
    let tmp = parent.join(format!(".kiri-export-{}.tmp", unique_tag_suffix()));
    let export_path = format!("/containers/{}/export", urlish(&cid));
    let res: io::Result<u64> = (|| {
        let mut oo = std::fs::OpenOptions::new();
        oo.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            oo.mode(0o600);
        }
        let mut f = oo.open(&tmp)?;
        client::get_stream(&export_path, |r| {
            if gzip {
                let mut gz = flate2::write::GzEncoder::new(&mut f, flate2::Compression::default());
                io::copy(r, &mut gz)?;
                gz.finish()?;
            } else {
                io::copy(r, &mut f)?;
            }
            f.sync_all()
        })?;
        let size = f.metadata()?.len();
        drop(f);
        std::fs::rename(&tmp, out)?;
        Ok(size)
    })();
    match res {
        Ok(size) => {
            emit(json!({"type": "machineexported", "name": name, "path": out_str, "size": size}).to_string());
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            emit_err(e.to_string());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_image_ref_resolves_distros_and_versions() {
        assert_eq!(parse_image_ref("ubuntu"), ("ubuntu:24.04".into(), "ubuntu".into(), "24.04".into()));
        assert_eq!(parse_image_ref("ubuntu:26.04"), ("ubuntu:26.04".into(), "ubuntu".into(), "26.04".into()));
        assert_eq!(parse_image_ref("fedora"), ("fedora:44".into(), "fedora".into(), "44".into()));
        assert_eq!(parse_image_ref("rocky:10"), ("rockylinux:10".into(), "rockylinux".into(), "10".into()));
        assert_eq!(parse_image_ref("node:22"), ("node:22".into(), "node".into(), "22".into()));
    }

    #[test]
    fn looks_like_file_recognizes_paths_and_archives() {
        assert!(looks_like_file("./box.tar"));
        assert!(looks_like_file("/tmp/rootfs.tar.gz"));
        assert!(looks_like_file("C:\\Users\\ada\\box.tgz"));
        assert!(!looks_like_file("ubuntu:24.04"));
        assert!(!looks_like_file("ghcr.io/org/box:latest"));
    }

    #[test]
    fn classify_error_maps_disk_full_and_download() {
        assert_eq!(classify_error("no space left on device", "db", "alpine:3.22").3, "space");
        assert_eq!(classify_error("connection reset during pull", "dev", "ubuntu:24.04").3, "download");
    }

    #[test]
    fn valid_name_rejects_bad_machine_names() {
        assert!(valid_name("dev"));
        assert!(valid_name("kernel-build-2"));
        assert!(!valid_name(""));
        assert!(!valid_name("-bad"));
        assert!(!valid_name("bad_name"));
        assert!(valid_name(&"A".repeat(64)));
        assert!(!valid_name(&"A".repeat(65)));
    }

    #[test]
    fn rust_recipe_passes_env_to_cargo_check_and_ssh_parser_preserves_users() {
        let (_, rust) = setup_recipe("rust", "alice").expect("rust recipe");
        assert!(
            rust.contains("CARGO_HOME=/opt/kiri-rust/cargo RUSTUP_HOME=/opt/kiri-rust/rustup /opt/kiri-rust/cargo/bin/cargo --version >/dev/null"),
            "{rust}"
        );
        let parsed = parse_existing_ssh_users(
            "# Managed by Kiri\n\nHost box1.kiri-machine\n    User ubuntu\n",
        );
        assert_eq!(parsed.get("box1").map(String::as_str), Some("ubuntu"));
    }

    #[test]
    fn delete_machine_stops_before_deleting_and_aborts_on_stop_error() {
        let resp = |status: u16, body: &[u8]| client::Response { status, body: body.to_vec() };
        let machine_json = br#"{"Id":"m1","Config":{"Labels":{"dev.kiri.machine":"ubuntu"}}}"#;
        let non_machine_json = br#"{"Id":"c1","Config":{"Labels":{}}}"#;

        // 1. Running machine: inspect -> stop -> delete without force=1.
        let mut calls = Vec::new();
        let deleted = delete_machine_with("m1", |m, p, _| {
            calls.push((m.to_owned(), p.to_owned()));
            match (m, p) {
                ("GET", "/containers/m1/json") => Ok(resp(200, machine_json)),
                ("POST", "/containers/m1/stop") => Ok(resp(204, b"")),
                ("DELETE", "/containers/m1?v=1") => Ok(resp(204, b"")),
                other => panic!("unexpected call: {other:?}"),
            }
        })
        .unwrap();
        assert_eq!(deleted.as_deref(), Some("ubuntu"));
        assert_eq!(
            calls,
            vec![
                ("GET".to_owned(), "/containers/m1/json".to_owned()),
                ("POST".to_owned(), "/containers/m1/stop".to_owned()),
                ("DELETE".to_owned(), "/containers/m1?v=1".to_owned()),
            ]
        );

        // 2. Already-stopped machine (304) still deletes cleanly.
        let mut calls = Vec::new();
        delete_machine_with("m1", |m, p, _| {
            calls.push((m.to_owned(), p.to_owned()));
            match (m, p) {
                ("GET", "/containers/m1/json") => Ok(resp(200, machine_json)),
                ("POST", "/containers/m1/stop") => Ok(resp(304, b"")),
                ("DELETE", "/containers/m1?v=1") => Ok(resp(204, b"")),
                other => panic!("unexpected call: {other:?}"),
            }
        })
        .unwrap();
        assert_eq!(calls.len(), 3, "{calls:?}");

        // 3. Stop failure aborts delete without calling DELETE.
        let err = delete_machine_with("m1", |m, p, _| match (m, p) {
            ("GET", "/containers/m1/json") => Ok(resp(200, machine_json)),
            ("POST", "/containers/m1/stop") => Ok(resp(500, br#"{"message":"stop failed"}"#)),
            other => panic!("must not delete after stop failure: {other:?}"),
        })
        .unwrap_err();
        assert_eq!(err, "stop failed");

        // 4. Non-machine container is refused before stop or delete.
        let err = delete_machine_with("c1", |m, p, _| match (m, p) {
            ("GET", "/containers/c1/json") => Ok(resp(200, non_machine_json)),
            other => panic!("must not stop or delete non-machine: {other:?}"),
        })
        .unwrap_err();
        assert_eq!(err, "not a Kiri machine");

        // 4b. Name, short prefix, or missing inspect Id is refused before stop or delete.
        let err = delete_machine_with("machine-ubuntu", |m, p, _| match (m, p) {
            ("GET", "/containers/machine-ubuntu/json") => Ok(resp(200, machine_json)),
            other => panic!("must not stop or delete when inspect Id mismatches: {other:?}"),
        })
        .unwrap_err();
        assert_eq!(err, "machine id mismatch");
        let missing_id_json = br#"{"Config":{"Labels":{"dev.kiri.machine":"ubuntu"}}}"#;
        let err = delete_machine_with("m1", |m, p, _| match (m, p) {
            ("GET", "/containers/m1/json") => Ok(resp(200, missing_id_json)),
            other => panic!("must not stop or delete when inspect Id is missing: {other:?}"),
        })
        .unwrap_err();
        assert_eq!(err, "machine id mismatch");

        // 5. Already-removed container (404 on inspect, stop, or delete) succeeds idempotently
        // and returns Ok(None) so callers never delete a live machine's snapshots.
        assert_eq!(delete_machine_with("gone", |_, _, _| Ok(resp(404, b""))).unwrap(), None);
        assert_eq!(
            delete_machine_with("m1", |m, _, _| match m {
                "GET" => Ok(resp(200, machine_json)),
                "POST" => Ok(resp(404, b"")),
                other => panic!("unexpected after 404 stop: {other}"),
            })
            .unwrap(),
            None
        );
        assert_eq!(
            delete_machine_with("m1", |m, _, _| match m {
                "GET" => Ok(resp(200, machine_json)),
                "POST" => Ok(resp(204, b"")),
                "DELETE" => Ok(resp(404, b"")),
                other => panic!("unexpected: {other}"),
            })
            .unwrap(),
            None
        );
    }

    #[test]
    fn render_ssh_config_and_editor_launch_respect_per_machine_agent_forwarding() {
        let cfg = render_ssh_config_for(
            &[
                SshMachineEntry { name: "plain".into(), user: "ada".into(), forward_agent: false },
                SshMachineEntry { name: "gitbox".into(), user: "ada".into(), forward_agent: true },
            ],
            Path::new("/usr/local/bin/kiri"),
            Path::new("/Users/ada/.kiri/ssh/id_ed25519"),
            false,
        )
        .unwrap();
        let plain_block = cfg.split("Host gitbox.kiri-machine").next().unwrap();
        let git_block = cfg.split("Host gitbox.kiri-machine").nth(1).unwrap();
        assert!(plain_block.contains("ForwardAgent no\n"), "{plain_block}");
        assert!(git_block.contains("ForwardAgent yes\n"), "{git_block}");

        assert_eq!(
            editor_launch_args_for("cursor", "gitbox", "ada", "/workspace").unwrap(),
            vec!["--remote", "ssh-remote+gitbox.kiri-machine", "/workspace"]
        );
        assert_eq!(
            editor_launch_args_for("zed", "gitbox", "ada", "/home/ada/my app").unwrap(),
            vec!["ssh://ada@gitbox.kiri-machine/home/ada/my%20app"]
        );
        assert!(editor_launch_args_for("zed", "gitbox", "evil@attacker.com#", "/workspace").is_err());
        assert_eq!(normalize_mount_target("/workspace/app/", false).unwrap(), "/workspace/app");
        assert!(normalize_mount_target("/proc/1", false).is_err());
        assert!(normalize_mount_target("/var/run", false).is_err());
        assert!(normalize_mount_target("/var/run/docker.sock", false).is_err());
        assert!(normalize_mount_target("/run/kiri-ssh", false).is_err());
        assert!(normalize_mount_target("/tmp", true).is_err());
        assert!(normalize_mount_target("/tmp", false).is_ok());
        assert!(is_forbidden_host_source_for("/", false));
        assert!(is_forbidden_host_source_for("//", false));
        assert!(is_forbidden_host_source_for("/.", false));
        assert!(is_forbidden_host_source_for(r"C:\", false));
        assert!(is_forbidden_host_source_for(r"\\?\C:\", false));
        assert!(is_forbidden_host_source_for(r"C:\Users", false));
        assert!(is_forbidden_host_source_for(r"\\?\C:\Users", false));
        assert!(is_forbidden_host_source_for("/mnt", true));
        assert!(is_forbidden_host_source_for("/mnt/", true));
        assert!(is_forbidden_host_source_for("/mnt/c", true));
        assert!(is_forbidden_host_source_for("/mnt/c/Users", true));
        assert!(!is_forbidden_host_source_for("/mnt/c/Users/ada/work", true));
        assert!(!is_forbidden_host_source_for("/mnt/d", false));

        assert!(valid_snapshot_name("before-upgrade"));
        assert!(!valid_snapshot_name("-bad"));
        assert!(!valid_snapshot_name("../escape"));
        assert_eq!(snapshot_repo("dev"), "kiri-machine-snap/dev");
        assert_ne!(snapshot_repo("dev"), snapshot_repo("Dev"));
        assert_ne!(snapshot_repo("Dev"), snapshot_repo("dev-3a5e985c"));
        assert!(!snapshot_repo("dev-").ends_with('-'));
        assert_eq!(sanitize_export_filename("dev.tar.gz"), "dev.tar.gz");
        assert_eq!(sanitize_export_filename("../../evil\0name?.tar"), "evilname.tar");
        assert_eq!(sanitize_export_filename(".."), "machine.tar.gz");
        assert_eq!(export_is_gzip(Path::new("/tmp/a.tar.gz")).unwrap(), true);
        assert_eq!(export_is_gzip(Path::new("/tmp/a.tar")).unwrap(), false);
        assert!(export_is_gzip(Path::new("/tmp/a.zip")).is_err());

        let inspect = json!({
            "Config": {
                "Labels": {
                    LABEL: "dev",
                    LABEL_DISTRO: "ubuntu",
                    LABEL_HOME: "local",
                    LABEL_DOCKER: "1",
                    LABEL_SSH_AGENT: "1",
                    LABEL_HOST_BRIDGE: "1",
                    LABEL_AUTOPORTS: "off",
                    LABEL_STORAGE: "10240",
                }
            },
            "HostConfig": {
                "NanoCpus": 2_000_000_000i64,
                "Memory": 2_147_483_648u64,
                "RestartPolicy": {"Name": "no"}
            }
        });
        let spec = spec_from_inspect(&inspect);
        assert_eq!(spec.home_kind, "local");
        assert!(spec.docker);
        assert!(spec.ssh_agent);
        assert!(spec.host_bridge);
        assert!(spec.autoports_off);
        assert!(!spec.auto_start);
        assert_eq!(spec.storage_mb, Some(10240));
        assert_eq!(spec.cpus, Some(2.0));
        let body = build_container_body_from_spec("dev", "kiri-machine-base/dev:clone-1", &spec, "kiri-boot-1");
        assert_eq!(body["Labels"][LABEL_AUTOPORTS], "off");
        assert_eq!(body["Labels"][LABEL_HOST_BRIDGE], "1");
        assert!(
            body["HostConfig"]["Binds"]
                .as_array()
                .unwrap()
                .iter()
                .any(|b| b.as_str() == Some("/run/host-services/host-bridge.sock:/run/host-services/host-bridge.sock"))
        );
        assert_eq!(body["Cmd"].as_array().unwrap().last().and_then(Value::as_str), Some("kiri-boot-1"));

        // Verify user_networks_from_inspect preserves short hex aliases like "db" or "a"
        // while still stripping exact full and 12-char container ID aliases.
        let full_id = "db4f1234567890abcdef1234567890abcdef1234567890abcdef1234567890ab";
        let net_info = json!({
            "NetworkSettings": {
                "Networks": {
                    "bridge": { "Aliases": ["ignored"] },
                    "": { "Aliases": ["ignored2"] },
                    "appnet": { "Aliases": ["db", "d", "web", "db4f12345678", full_id] }
                }
            }
        });
        let nets = user_networks_from_inspect(&net_info, full_id);
        assert_eq!(nets, vec![("appnet".to_owned(), vec!["db".to_owned(), "d".to_owned(), "web".to_owned()])]);

        // Verify mount_conflicts_with_ssh_keys rejects ~/.ssh, subpaths, and home ancestors.
        assert!(mount_conflicts_with_ssh_keys("/home", "/home/ada"));
        assert!(mount_conflicts_with_ssh_keys("/var", "/var/home/ada"));
        assert!(mount_conflicts_with_ssh_keys("/var/home", "/var/home/ada"));
        assert!(mount_conflicts_with_ssh_keys("/home/ada/.ssh", "/home/ada"));
        assert!(mount_conflicts_with_ssh_keys("/home/ada/.ssh/authorized_keys", "/home/ada"));
        assert!(!mount_conflicts_with_ssh_keys("/workspace", "/home/ada"));
        assert!(!mount_conflicts_with_ssh_keys("/home2", "/home/ada"));

        // Verify UI machine image arch matching & backup/restore safety mirrors CLI.
        assert_eq!(effective_want_arch("ubuntu", None), Some(host_linux_arch()));
        assert_eq!(effective_want_arch("archlinux", None), None);
        assert_eq!(effective_want_arch("my-local-foreign", None), None);
        assert_eq!(effective_want_arch("kiri-machine-base/dev", None), None);
        assert_eq!(effective_want_arch("my-local-foreign", Some("amd64")), Some("amd64"));
        assert!(is_internal_machine_repo("kiri-machine-base/dev"));
        assert!(is_internal_machine_repo("kiri-machine-snap/dev"));
        assert!(is_internal_machine_repo("kiri-machine-distro/native/r/ubuntu"));
        assert!(!is_internal_machine_repo("ubuntu"));
        let v6_cache = distro_cache_ref("[::1]:5000/team/dev", "1", Some("amd64")).unwrap();
        assert_eq!(v6_cache.0, "kiri-machine-distro/arch/amd64/p6/5000/3a3a31/team/dev");
        assert_eq!(v6_cache.1, "1");
        assert_ne!(v6_cache, distro_cache_ref("[::1]/team/dev", "1", Some("amd64")).unwrap());

        let mk_resp = |status: u16, body: &[u8]| client::Response {
            status,
            body: body.to_vec(),
        };
        // Failed post-pull inspect must not untag `source`.
        let mut del_seen = false;
        let resolved = tag_into_machine_cache_with(
            "ghcr.io/org/devbox:1",
            "ghcr.io/org/devbox",
            "1",
            "kiri-machine-distro/native/r/ghcr.io/org/devbox",
            "1",
            None,
            None,
            None,
            true,
            &mut |m, p, _| match (m, p) {
                ("GET", "/images/ghcr.io%2Forg%2Fdevbox%3A1/json") => Ok(mk_resp(500, br#"{"message":"fail"}"#)),
                ("POST", p) if p.contains("/tag?") => Ok(mk_resp(201, b"")),
                ("DELETE", _) => {
                    del_seen = true;
                    Ok(mk_resp(200, b"[]"))
                }
                other => panic!("unexpected UI call: {other:?}"),
            },
        )
        .unwrap();
        assert_eq!(resolved, "kiri-machine-distro/native/r/ghcr.io/org/devbox:1");
        assert!(!del_seen, "UI helper must never untag when post-pull inspect fails");

        // Cache-tag failure must still restore original tag from backup pin and error.
        let mut restored = false;
        let mut cleaned = false;
        let err = tag_into_machine_cache_with(
            "ubuntu:24.04",
            "ubuntu",
            "24.04",
            "kiri-machine-distro/arch/amd64/r/ubuntu",
            "24.04",
            Some("amd64"),
            Some("sha256:orig"),
            Some("kiri-machine-distro/backup:b1"),
            false,
            &mut |m, p, _| match (m, p) {
                ("GET", "/images/ubuntu%3A24.04/json") => Ok(mk_resp(200, br#"{"Id":"sha256:pulled"}"#)),
                ("GET", "/images/kiri-machine-distro%2Farch%2Famd64%2Fr%2Fubuntu%3A24.04/json") => Ok(mk_resp(404, br#"{"message":"No such image"}"#)),
                ("POST", "/images/sha256%3Apulled/tag?repo=kiri-machine-distro%2Farch%2Famd64%2Fr%2Fubuntu&tag=24.04") => {
                    Ok(mk_resp(500, br#"{"message":"disk full"}"#))
                }
                ("POST", "/images/kiri-machine-distro%2Fbackup%3Ab1/tag?repo=ubuntu&tag=24.04") => {
                    restored = true;
                    Ok(mk_resp(201, b""))
                }
                ("DELETE", "/images/kiri-machine-distro%2Fbackup%3Ab1") => {
                    cleaned = true;
                    Ok(mk_resp(200, b"[]"))
                }
                other => panic!("unexpected UI restore call: {other:?}"),
            },
        )
        .unwrap_err();
        assert!(restored && cleaned);
        assert!(err.to_string().contains("failed to cache machine image"), "{err}");
    }
}
