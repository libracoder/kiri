//! CRI `Localhost` seccomp profiles (M7): the kubelet names a file on the
//! node (`localhost_ref`, or the legacy `localhost/<path>`), and the
//! container runs under what it holds, or is not created.
//!
//! containerd reads that file as it is named. Kiri reads it only:
//! - below `seccomp_root` in `/etc/kiri/cri.toml`, by default the kubelet's
//!   `/var/lib/kubelet/seccomp` (set it where the kubelet's `--root-dir` is
//!   elsewhere);
//! - through `openat2(RESOLVE_BENEATH|RESOLVE_NO_SYMLINKS)` from that root, so
//!   neither `..` nor a symbolic link leads out of it;
//! - when it is a regular file owned by root, of at most [`MAX_PROFILE`]
//!   bytes, holding one JSON object with the keys of a profile: the OCI
//!   spec's, Docker's `archMap`, and the Security Profiles Operator's own
//!   `state`, `disabled` and `baseProfileName` (it writes its whole spec,
//!   with the base profile's rules already merged in). Those last four
//!   filter nothing and are dropped, as containerd drops them; any other key
//!   is refused.
//!
//! The profile is compiled by [`super::compile`] when the container's spec
//! is lowered, so one Kiri cannot apply fails the create too. Anything wrong
//! is an error: Kiri's default filter never stands in for the file.

/// The kubelet's own seccomp root, under its default `--root-dir`.
pub const DEFAULT_ROOT: &str = "/var/lib/kubelet/seccomp";

/// The node's CRI settings.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub const CONFIG: &str = "/etc/kiri/cri.toml";

/// Far above any real profile (Docker's default is about 20 KiB), and far
/// below the 1 MiB a container's spec may take.
pub const MAX_PROFILE: u64 = 256 << 10;

/// The top-level keys of the OCI runtime spec's `linux.seccomp`.
const KEYS: [&str; 7] = ["defaultAction", "defaultErrnoRet", "architectures", "flags", "listenerPath", "listenerMetadata", "syscalls"];

/// Keys that filter nothing: Docker's `archMap` (Kiri filters the native
/// architecture only), and what the Security Profiles Operator writes of its
/// own spec.
const DROPPED: [&str; 4] = ["archMap", "state", "disabled", "baseProfileName"];

/// `seccomp_root` from the text of `cri.toml` (`None`: there is no file),
/// or [`DEFAULT_ROOT`]. Only that top-level key is read here, as a TOML
/// string without escapes; anything else about it is an error.
pub fn root_from(toml: Option<&str>) -> Result<String, String> {
    let mut found = None;
    for line in toml.unwrap_or_default().lines() {
        let line = line.trim();
        if line.starts_with('[') {
            break; // a table: top-level keys come first
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        if key.trim() != "seccomp_root" {
            continue;
        }
        if found.is_some() {
            return Err(format!("{CONFIG}: seccomp_root is set twice"));
        }
        found = Some(string(value.trim()).ok_or_else(|| format!("{CONFIG}: seccomp_root must be a quoted path without escapes"))?);
    }
    let root = found.unwrap_or(DEFAULT_ROOT);
    let ok = root.starts_with('/') && !root.contains('\0') && !root.split('/').any(|c| c == "." || c == "..");
    if !ok {
        return Err(format!("{CONFIG}: seccomp_root {root:?} must be an absolute path without . or .."));
    }
    let trimmed = root.trim_end_matches('/');
    Ok(if trimmed.is_empty() { "/".to_owned() } else { trimmed.to_owned() })
}

/// A TOML basic ("...") or literal ('...') string with nothing after it
/// but a comment.
fn string(v: &str) -> Option<&str> {
    let q = v.chars().next().filter(|c| *c == '"' || *c == '\'')?;
    let end = v[1..].find(q)? + 1;
    let s = &v[1..end];
    let rest = v[end + 1..].trim();
    (!(q == '"' && s.contains('\\')) && (rest.is_empty() || rest.starts_with('#'))).then_some(s)
}

/// The configured root, read once.
#[cfg(target_os = "linux")]
pub fn root() -> Result<&'static str, String> {
    static ROOT: std::sync::OnceLock<Result<String, String>> = std::sync::OnceLock::new();
    let r = ROOT.get_or_init(|| match std::fs::read_to_string(CONFIG) {
        Ok(text) => root_from(Some(&text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => root_from(None),
        Err(e) => Err(format!("{CONFIG}: {e}")),
    });
    r.as_deref().map_err(Clone::clone)
}

/// The path below `root` that `reference` names, checked by its text: it
/// must be absolute, without `.` or `..`, and under the root.
pub fn below(root: &str, reference: &str) -> Result<String, String> {
    let name = || format!("seccomp profile {reference:?}");
    if !reference.starts_with('/') || reference.contains('\0') {
        return Err(format!("{}: the path must be absolute", name()));
    }
    let parts: Vec<&str> = reference.split('/').filter(|c| !c.is_empty()).collect();
    if parts.iter().any(|c| *c == "." || *c == "..") {
        return Err(format!("{}: . and .. are refused", name()));
    }
    let base: Vec<&str> = root.split('/').filter(|c| !c.is_empty()).collect();
    if parts.len() <= base.len() || parts[..base.len()] != base[..] {
        return Err(format!("{} is outside the seccomp root {root} (seccomp_root in {CONFIG})", name()));
    }
    Ok(parts[base.len()..].join("/"))
}

/// The profile `reference` names, read below `root` and checked; `owner` is
/// the uid the file must belong to (root's, but for the tests).
#[cfg(target_os = "linux")]
pub fn load(root: &str, reference: &str, owner: u32) -> Result<serde_json::Value, String> {
    use std::io::Read;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};

    #[repr(C)]
    struct OpenHow {
        flags: u64,
        mode: u64,
        resolve: u64,
    }
    const RESOLVE_NO_MAGICLINKS: u64 = 0x02;
    const RESOLVE_NO_SYMLINKS: u64 = 0x04;
    const RESOLVE_BENEATH: u64 = 0x08;

    let rel = below(root, reference)?;
    let name = || format!("seccomp profile {reference:?}");
    // The root itself may be reached through links (a moved --root-dir).
    let dir = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_PATH | libc::O_DIRECTORY).open(root).map_err(|e| format!("seccomp root {root}: {e}"))?;
    let path = std::ffi::CString::new(rel).map_err(|_| format!("{}: the path must be absolute", name()))?;
    // O_NONBLOCK: a FIFO planted there opens at once and is refused below.
    let how = OpenHow { flags: (libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOCTTY | libc::O_CLOEXEC) as u64, mode: 0, resolve: RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS };
    // SAFETY: openat2 with a valid dirfd, a NUL-terminated path and an
    // open_how of the stated size; the result is owned right away.
    let fd = unsafe { libc::syscall(libc::SYS_openat2, dir.as_raw_fd(), path.as_ptr(), &how as *const OpenHow, std::mem::size_of::<OpenHow>()) };
    if fd < 0 {
        let e = std::io::Error::last_os_error();
        return Err(match e.raw_os_error() {
            Some(libc::ENOENT) => format!("{}: no such file", name()),
            Some(libc::ELOOP) => format!("{}: a symbolic link on its path is refused", name()),
            Some(libc::EXDEV) => format!("{} leads outside the seccomp root {root}", name()),
            Some(libc::ENOSYS) => format!("{}: reading it needs openat2 (Linux 5.6 or later)", name()),
            _ => format!("{}: {e}", name()),
        });
    }
    // SAFETY: a fresh descriptor nothing else owns.
    let file = unsafe { std::fs::File::from_raw_fd(fd as libc::c_int) };
    let meta = file.metadata().map_err(|e| format!("{}: {e}", name()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", name()));
    }
    if meta.uid() != owner {
        return Err(format!("{} is owned by uid {}: only root's profiles are read", name(), meta.uid()));
    }
    let mut text = String::new();
    file.take(MAX_PROFILE + 1).read_to_string(&mut text).map_err(|e| format!("{}: {e}", name()))?;
    if text.len() as u64 > MAX_PROFILE {
        return Err(format!("{} is larger than {MAX_PROFILE} bytes", name()));
    }
    profile(&text).map_err(|e| format!("{}: {e}", name()))
}

/// A profile file's text as the spec's `linux.seccomp`: one JSON object
/// with the OCI keys, the [`DROPPED`] ones taken out.
pub fn profile(text: &str) -> Result<serde_json::Value, String> {
    let mut v: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("invalid JSON: {e}"))?;
    let o = v.as_object_mut().ok_or("not a JSON object")?;
    if let Some(k) = o.keys().find(|k| !KEYS.contains(&k.as_str()) && !DROPPED.contains(&k.as_str())) {
        return Err(format!("unknown key {k:?}"));
    }
    o.retain(|k, _| KEYS.contains(&k.as_str()));
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_root_comes_from_cri_toml() {
        assert_eq!(root_from(None).unwrap(), DEFAULT_ROOT);
        assert_eq!(root_from(Some("node = true\n")).unwrap(), DEFAULT_ROOT);
        assert_eq!(root_from(Some("# c\nnode = true\nseccomp_root = \"/data/kubelet/seccomp/\"  # moved\n")).unwrap(), "/data/kubelet/seccomp");
        assert_eq!(root_from(Some("seccomp_root='/srv/k'\n")).unwrap(), "/srv/k");
        assert_eq!(root_from(Some("seccomp_root = \"/\"")).unwrap(), "/");
        // A key in a table is not the top-level one.
        assert_eq!(root_from(Some("[cni]\nseccomp_root = \"/x\"\n")).unwrap(), DEFAULT_ROOT);
        for bad in ["seccomp_root = /x", "seccomp_root = \"x/y\"", "seccomp_root = \"/a/../b\"", "seccomp_root = \"/a\\\\b\"", "seccomp_root = \"/a\" b", "seccomp_root = \"/a\nseccomp_root = \"/b\""] {
            assert!(root_from(Some(bad)).is_err(), "{bad:?} was taken");
        }
    }

    #[test]
    fn references_must_lie_below_the_root() {
        let r = "/var/lib/kubelet/seccomp";
        assert_eq!(below(r, "/var/lib/kubelet/seccomp/operator/ns/p.json").unwrap(), "operator/ns/p.json");
        assert_eq!(below(r, "/var/lib/kubelet/seccomp//a.json").unwrap(), "a.json");
        assert_eq!(below("/", "/tmp/a.json").unwrap(), "tmp/a.json");
        for bad in ["a.json", "/var/lib/kubelet/seccomp", "/var/lib/kubelet/seccomp/", "/var/lib/kubelet/seccomp/../x.json", "/var/lib/kubelet/seccomp/./a.json", "/var/lib/kubelet/seccompx/a.json", "/etc/passwd", "/var/lib/kubelet/seccomp/a\0"] {
            assert!(below(r, bad).is_err(), "{bad:?} was taken");
        }
        assert!(below(r, "/etc/a.json").unwrap_err().contains("outside the seccomp root"));
    }

    #[test]
    fn profile_files_hold_a_profile() {
        assert_eq!(profile(r#"{"defaultAction":"SCMP_ACT_ALLOW","archMap":[]}"#).unwrap(), serde_json::json!({"defaultAction": "SCMP_ACT_ALLOW"}));
        // What the Security Profiles Operator writes: its whole spec.
        let spo = r#"{"state":"Enabled","baseProfileName":"runc-v1.2.0","defaultAction":"SCMP_ACT_ERRNO","architectures":["SCMP_ARCH_X86_64"],"syscalls":[{"names":["read"],"action":"SCMP_ACT_ALLOW"}]}"#;
        assert_eq!(profile(spo).unwrap(), serde_json::json!({"defaultAction": "SCMP_ACT_ERRNO", "architectures": ["SCMP_ARCH_X86_64"], "syscalls": [{"names": ["read"], "action": "SCMP_ACT_ALLOW"}]}));
        assert!(profile("[]").is_err());
        assert!(profile("not json").is_err());
        assert!(profile(r#"{"defaultAction":"SCMP_ACT_ALLOW","comment":"x"}"#).unwrap_err().contains("comment"));
    }

    /// The checks on the file itself, in a root of the test's own (owned by
    /// the user running it, which stands for root here).
    #[cfg(target_os = "linux")]
    #[test]
    fn only_a_plain_file_below_the_root_is_read() {
        use std::os::unix::fs::symlink;
        let dir = std::env::temp_dir().join(format!("kiri-seccomp-root-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("root");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(dir.join("outside.json"), r#"{"defaultAction":"SCMP_ACT_ALLOW"}"#).unwrap();
        std::fs::write(root.join("sub/p.json"), r#"{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[{"names":["sethostname"],"action":"SCMP_ACT_ERRNO"}]}"#).unwrap();
        symlink(dir.join("outside.json"), root.join("link.json")).unwrap();
        symlink(&dir, root.join("up")).unwrap();
        let fifo = std::ffi::CString::new(root.join("fifo.json").to_str().unwrap()).unwrap();
        // SAFETY: a plain mkfifo on a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        std::fs::write(root.join("big.json"), vec![b' '; MAX_PROFILE as usize + 1]).unwrap();
        // SAFETY: geteuid cannot fail.
        let me = unsafe { libc::geteuid() };
        let r = root.to_str().unwrap();
        let at = |p: &str| format!("{r}/{p}");

        let p = load(r, &at("sub/p.json"), me).unwrap();
        assert_eq!(p["syscalls"][0]["names"][0], "sethostname");
        assert!(load(r, &at("missing.json"), me).unwrap_err().contains("no such file"));
        assert!(load(r, &at("link.json"), me).unwrap_err().contains("symbolic link"));
        assert!(load(r, &at("up/outside.json"), me).unwrap_err().contains("symbolic link"));
        assert!(load(r, &at("../outside.json"), me).is_err());
        assert!(load(r, dir.join("outside.json").to_str().unwrap(), me).unwrap_err().contains("outside the seccomp root"));
        assert!(load(r, &at("fifo.json"), me).unwrap_err().contains("not a regular file"));
        assert!(load(r, &at("sub"), me).unwrap_err().contains("not a regular file"));
        assert!(load(r, &at("big.json"), me).unwrap_err().contains("larger"));
        assert!(load(r, &at("sub/p.json"), me + 1).unwrap_err().contains("only root's"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
