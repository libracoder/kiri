//! What `kiri box` and a box's serve process share: the box's record on
//! disk, the control socket's request and frames, and small parsers.
//!
//! The control socket speaks one JSON line (a [`Request`]), then frames of
//! `kind u8 | len u32 LE | payload` both ways. Out: `o` stdout, `e` stderr,
//! `x` exit code (i32 LE), `!` error text. In: `i` stdin (or archive bytes
//! for a copy in), `c` end of stdin, `r` terminal size (rows u16 LE, cols
//! u16 LE).

use std::collections::BTreeMap;
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

pub const DEFAULT_IMAGE: &str = "alpine";
pub const DEFAULT_CPUS: usize = 2;
pub const DEFAULT_MEMORY_MIB: u64 = 1024;
pub const DEFAULT_PIDS_MAX: u32 = 256;
pub const DEFAULT_NOFILE: u64 = 1024;
pub const DEFAULT_TMPFS_MIB: u64 = 256;

/// `box.json`: what a box is. Written by `create` (and by a claim from the
/// pool), read by the serve process whenever it needs the box's settings,
/// so a pool box picks up the settings of whoever claimed it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BoxInfo {
    pub id: String,
    pub name: String,
    pub image: String,
    pub cpus: usize,
    pub memory_mib: u64,
    /// Unix seconds: when it was created, or claimed from the pool.
    pub created: u64,
    /// Waiting in the pool, not yet anyone's box (then `name` is empty).
    #[serde(default)]
    pub pooled: bool,
    /// `KEY=VALUE`, added to the image's for every command.
    #[serde(default)]
    pub env: Vec<String>,
    /// Where commands start; the image's working directory if empty.
    #[serde(default)]
    pub workdir: String,
    /// Who commands run as; the image's user if empty.
    #[serde(default)]
    pub user: String,
    /// The box's hostname; its id if empty. Set at boot, so a box with one
    /// never comes from the pool.
    #[serde(default)]
    pub hostname: String,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    /// Seconds without a command before the box removes itself; 0 = never.
    #[serde(default)]
    pub idle_timeout: u64,
    /// Seconds after the box starts (or is claimed from the pool) before it
    /// expires; 0 = never. Cloned boxes stop preserving `workspace/`.
    #[serde(default)]
    pub max_duration: u64,
    /// Mac folders in the box. Shared at boot, so such a box never comes
    /// from the pool.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mounts: Vec<Mount>,
    /// Snapshot layers over the image, bottom first, by digest (blobs in
    /// the snapshot store). Sent at boot, so never from the pool either.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<String>,
    /// Stopped with `kiri box stop`: its changes are kept as the top layer
    /// and `kiri box start` boots it again.
    #[serde(default)]
    pub stopped: bool,
    /// Hosts or L7 rules the box may reach through its proxy (`--allow-host`);
    /// none by default. Supports `host`, `*.host`, `host:port`, and scoped L7
    /// rules such as `POST api.anthropic.com/v1/messages`. Read on each
    /// connection, so live policy updates apply immediately.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow_hosts: Vec<String>,
    /// Explicit deny rules (`--deny-host` or `kiri box policy deny`). Deny
    /// always wins over `allow_hosts` and secret hosts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deny_hosts: Vec<String>,
    /// When true, terminate TLS for all allowlisted HTTPS hosts through the
    /// per-box CA so there is no opaque `CONNECT` passthrough: inner `Host:`,
    /// method/path rules, and `3xx` redirects are inspected on every request.
    #[serde(default)]
    pub strict_l7: bool,
    /// Secret names and their hosts (values are in `secrets.json`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<SecretRule>,
    /// `HOST:BOX`: ports on this host's loopback that reach the box.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ports: Vec<String>,
    /// Guest cgroup `pids.max` limit (0 means [`DEFAULT_PIDS_MAX`]).
    #[serde(default)]
    pub pids_max: u32,
    /// Guest `RLIMIT_NOFILE` limit (0 means [`DEFAULT_NOFILE`]).
    #[serde(default)]
    pub nofile: u64,
    /// Mount container rootfs read-only (`run_flags::READONLY_ROOTFS`) with a
    /// bounded `noexec,nosuid,nodev` `/tmp` tmpfs.
    #[serde(default)]
    pub read_only_rootfs: bool,
    /// Original host directory cloned into the box's scratch workspace when
    /// created with `--clone` (empty when not cloned).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cloned_from: String,
    /// Bounded `/tmp` tmpfs size in MiB when `read_only_rootfs` is enabled
    /// (0 means [`DEFAULT_TMPFS_MIB`]).
    #[serde(default)]
    pub tmpfs_mib: u64,
    /// Active isolation backend (`"microvm"` or `"linux-namespace"`). Empty in
    /// legacy records created before this field existed.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub isolation: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct SecretRule {
    pub name: String,
    pub hosts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub methods: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Mount {
    /// A folder on this host.
    pub host: String,
    /// Where the box sees it.
    pub path: String,
    #[serde(default)]
    pub rw: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Request {
    pub op: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub argv: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub cwd: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub user: String,
    #[serde(default)]
    pub tty: bool,
    #[serde(default)]
    pub stdin: bool,
    #[serde(default)]
    pub rows: u16,
    #[serde(default)]
    pub cols: u16,
    /// Exec: kill the command after this long; 0 = no limit.
    #[serde(default)]
    pub timeout_ms: u64,
    /// Exec: run as a job in the background; answers with its id.
    #[serde(default)]
    pub detach: bool,
    /// Copy: the path inside the box.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub path: String,
    /// Kill, logs: which job.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub job: String,
    #[serde(default)]
    pub signal: u32,
}

pub fn root() -> io::Result<PathBuf> {
    Ok(crate::daemon::state_dir()?.join("sandboxes"))
}

pub fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn read_info(dir: &Path) -> io::Result<BoxInfo> {
    serde_json::from_slice(&std::fs::read(dir.join("box.json"))?).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Replaces `box.json` atomically using a unique temporary file under `dir/info.lock`.
pub fn write_info(dir: &Path, info: &BoxInfo) -> io::Result<()> {
    let _lock = lock_info(dir)?;
    write_info_unlocked(dir, info, true)
}

/// Replaces `box.json` atomically via temp-file + rename under `dir/info.lock`
/// without `fsync`, for ephemeral runtime/pool metadata that cannot survive a
/// host power loss anyway.
pub fn write_info_nosync(dir: &Path, info: &BoxInfo) -> io::Result<()> {
    let _lock = lock_info(dir)?;
    write_info_unlocked(dir, info, false)
}

/// Serialized read-modify-write of `box.json` under an exclusive `flock` on
/// `dir/info.lock` so concurrent policy changes and port publishes never
/// overwrite each other.
pub fn update_info<F, T>(dir: &Path, f: F) -> io::Result<(BoxInfo, T)>
where
    F: FnOnce(&mut BoxInfo) -> io::Result<T>,
{
    let _lock = lock_info(dir)?;
    let mut info = read_info(dir)?;
    let out = f(&mut info)?;
    write_info_unlocked(dir, &info, true)?;
    Ok((info, out))
}

fn lock_info(dir: &Path) -> io::Result<std::fs::File> {
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(dir.join("info.lock"))?;
    // SAFETY: exclusive flock on a file descriptor we own; released on Drop.
    let rc = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(lock)
}

fn write_info_unlocked(dir: &Path, info: &BoxInfo, sync: bool) -> io::Result<()> {
    static SEQ: AtomicU64 = AtomicU64::new(1);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!("box.json.tmp.{}.{seq}", std::process::id()));
    let mut f = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&tmp)?;
    f.write_all(&serde_json::to_vec_pretty(info).map_err(io::Error::other)?)?;
    if sync {
        f.sync_all()?;
    }
    drop(f);
    std::fs::rename(&tmp, dir.join("box.json"))?;
    if sync {
        std::fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}

pub fn connect(dir: &Path) -> io::Result<UnixStream> {
    UnixStream::connect(dir.join("sock"))
}

pub fn send_request(s: &mut UnixStream, r: &Request) -> io::Result<()> {
    let mut line = serde_json::to_vec(r).map_err(io::Error::other)?;
    line.push(b'\n');
    s.write_all(&line)
}

pub fn write_frame(w: &mut impl Write, kind: u8, data: &[u8]) -> io::Result<()> {
    let mut b = Vec::with_capacity(5 + data.len());
    b.push(kind);
    b.extend_from_slice(&(data.len() as u32).to_le_bytes());
    b.extend_from_slice(data);
    w.write_all(&b)
}

/// Frames are at most 4 MiB; anything bigger is a broken peer.
pub fn read_frame(r: &mut impl Read) -> io::Result<(u8, Vec<u8>)> {
    let mut h = [0u8; 5];
    r.read_exact(&mut h)?;
    let len = u32::from_le_bytes(h[1..].try_into().unwrap()) as usize;
    if len > 4 << 20 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
    }
    let mut data = vec![0u8; len];
    r.read_exact(&mut data)?;
    Ok((h[0], data))
}

/// `90`, `90s`, `5m`, `2h`, `1d` → seconds.
pub fn parse_duration(s: &str) -> Option<u64> {
    let (num, mult) = match s.as_bytes().last()? {
        b's' => (&s[..s.len() - 1], 1),
        b'm' => (&s[..s.len() - 1], 60),
        b'h' => (&s[..s.len() - 1], 3600),
        b'd' => (&s[..s.len() - 1], 86400),
        _ => (s, 1),
    };
    num.parse::<u64>().ok().map(|n| n * mult)
}

/// `KEY=VALUE` with a non-empty key.
pub fn key_value(s: &str) -> Option<(&str, &str)> {
    s.split_once('=').filter(|(k, _)| !k.is_empty())
}

/// A signal by name (`TERM`, `SIGTERM`) or number.
pub fn parse_signal(s: &str) -> Option<u32> {
    if let Ok(n) = s.parse::<u32>() {
        return (1..=64).contains(&n).then_some(n);
    }
    let name = s.trim_start_matches("SIG").to_ascii_uppercase();
    [("HUP", 1), ("INT", 2), ("QUIT", 3), ("KILL", 9), ("USR1", 10), ("USR2", 12), ("TERM", 15), ("CONT", 18), ("STOP", 19)]
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, v)| *v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_round_trip() {
        let mut b = Vec::new();
        write_frame(&mut b, b'o', b"hello").unwrap();
        write_frame(&mut b, b'x', &7i32.to_le_bytes()).unwrap();
        let mut r = &b[..];
        assert_eq!(read_frame(&mut r).unwrap(), (b'o', b"hello".to_vec()));
        assert_eq!(read_frame(&mut r).unwrap(), (b'x', 7i32.to_le_bytes().to_vec()));
    }

    #[test]
    fn oversized_frames_are_refused() {
        let mut b = vec![b'o'];
        b.extend_from_slice(&(5u32 << 20).to_le_bytes());
        assert!(read_frame(&mut &b[..]).is_err());
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("90"), Some(90));
        assert_eq!(parse_duration("90s"), Some(90));
        assert_eq!(parse_duration("5m"), Some(300));
        assert_eq!(parse_duration("2h"), Some(7200));
        assert_eq!(parse_duration("1d"), Some(86400));
        assert_eq!(parse_duration("m"), None);
        assert_eq!(parse_duration("-5"), None);
    }

    #[test]
    fn signals() {
        assert_eq!(parse_signal("TERM"), Some(15));
        assert_eq!(parse_signal("SIGKILL"), Some(9));
        assert_eq!(parse_signal("int"), Some(2));
        assert_eq!(parse_signal("9"), Some(9));
        assert_eq!(parse_signal("0"), None);
        assert_eq!(parse_signal("NOPE"), None);
    }

    #[test]
    fn old_box_records_still_read() {
        let old = r#"{"id":"a","name":"b","image":"alpine","cpus":2,"memory_mib":1024,"created":1}"#;
        let i: BoxInfo = serde_json::from_str(old).unwrap();
        assert_eq!((i.pooled, i.idle_timeout, i.env.len()), (false, 0, 0));
    }

    #[test]
    fn requests_leave_out_empty_fields() {
        let r = Request { op: "ping".into(), ..Default::default() };
        let s = serde_json::to_string(&r).unwrap();
        assert!(!s.contains("argv") && !s.contains("path"), "{s}");
    }
}
