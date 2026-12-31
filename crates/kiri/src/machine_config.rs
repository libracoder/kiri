//! Declarative machine configuration (`kiri-machine.yaml` / cloud-init subset).
//!
//! Self-contained so both `kiri` (CLI + macOS/Linux UI) and `kiri-win`
//! (Windows UI) compile the exact same parser, validator, and provisioner.
//! Parsed strictly via `saphyr_parser` with YAML aliases, multi-document
//! streams, duplicate mapping keys, unknown keys, and deep nesting rejected up
//! front before talking to the daemon.

use std::io;
use std::path::Path;

use saphyr_parser::{Event, Parser, ScalarStyle};
use serde_json::{Map, Number, Value};

const MAX_CONFIG_BYTES: u64 = 1024 * 1024; // 1 MiB
const MAX_YAML_DEPTH: usize = 32;
const MAX_PACKAGES: usize = 256;
const MAX_WRITE_FILES: usize = 64;
const MAX_WRITE_FILES_TOTAL_BYTES: usize = 1024 * 1024; // 1 MiB
const MAX_SSH_KEYS: usize = 64;
const MAX_SSH_KEY_BYTES: usize = 8192;
const MAX_RUNCMD: usize = 64;

const KNOWN_DISTROS: &[&str] = &["ubuntu", "debian", "alpine", "fedora", "arch", "rocky", "opensuse"];

/// Where a machine's user home directory lives (config representation).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ConfigHome {
    Host,
    Local,
    Folder(String),
}

/// A bind mount parsed from a machine config file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ConfigMount {
    pub source: String,
    pub target: String,
    pub read_only: bool,
}

/// A single file to write inside the machine during provisioning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WriteFileSpec {
    pub path: String,
    pub bytes: Vec<u8>,
    pub permissions: String,
    pub owner: Option<String>,
}

/// A provisioning command to run inside the machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RunCmdSpec {
    /// Run via `sh -c <cmd>` inside the machine.
    Shell(String),
    /// Run directly via `exec` with exact `argv` inside the machine.
    Argv(Vec<String>),
}

/// Post-boot provisioning actions executed inside the machine after readiness.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ProvisionSpec {
    pub packages: Vec<String>,
    pub write_files: Vec<WriteFileSpec>,
    pub ssh_authorized_keys: Vec<String>,
    pub runcmd: Vec<RunCmdSpec>,
}

impl ProvisionSpec {
    pub(crate) fn is_empty(&self) -> bool {
        self.packages.is_empty()
            && self.write_files.is_empty()
            && self.ssh_authorized_keys.is_empty()
            && self.runcmd.is_empty()
    }
}

/// Parsed declarative machine configuration file.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct MachineConfigFile {
    pub distro: Option<String>,
    pub image: Option<String>,
    pub arch: Option<String>,
    pub home: Option<ConfigHome>,
    pub folder: Option<String>,
    pub mounts: Vec<ConfigMount>,
    pub cpus: Option<f64>,
    pub memory_mb: Option<u64>,
    pub storage_mb: Option<u64>,
    pub auto_start: Option<bool>,
    pub autoports: Option<bool>,
    pub systemd: Option<bool>,
    pub docker: Option<bool>,
    pub ssh_agent: Option<bool>,
    pub host_bridge: Option<bool>,
    pub provision: ProvisionSpec,
}

/// Shared POSIX shell snippet embedded into machine init scripts to install or
/// cleanly remove opt-in host-integration helpers (`kiri-open`, `pbcopy`,
/// `pbpaste`, `xdg-open`, and `/etc/profile.d/kiri-host-bridge.sh`). Expects
/// `wanthostbridge` to be `"1"` when `--host-bridge` is enabled.
pub(crate) const HOST_BRIDGE_INIT_SNIPPET: &str = r#"if [ "$wanthostbridge" = "1" ]; then
  mkdir -p /etc/profile.d /usr/local/bin
  if [ ! -L /etc/profile.d/kiri-host-bridge.sh ] && { [ ! -e /etc/profile.d/kiri-host-bridge.sh ] || grep -q '^# kiri-host-bridge$' /etc/profile.d/kiri-host-bridge.sh 2>/dev/null; }; then
    printf '# kiri-host-bridge\nif [ -S /run/host-services/host-bridge.sock ]; then export BROWSER=/usr/local/bin/kiri-open; fi\n' > /etc/profile.d/kiri-host-bridge.sh
    chmod 644 /etc/profile.d/kiri-host-bridge.sh
  fi
  if [ ! -L /usr/local/bin/kiri-open ] && { [ ! -e /usr/local/bin/kiri-open ] || grep -q '^# kiri-host-bridge$' /usr/local/bin/kiri-open 2>/dev/null; }; then
    cat <<'KIRI_HB_OPEN' > /usr/local/bin/kiri-open
#!/bin/sh
# kiri-host-bridge
set -e
if [ "$#" -ne 1 ] || [ -z "$1" ]; then
  echo "usage: kiri-open <http(s)://url>" >&2
  exit 2
fi
sock="/run/host-services/host-bridge.sock"
if [ ! -S "$sock" ]; then
  echo "kiri-open: host bridge is not enabled for this machine" >&2
  exit 1
fi
if command -v curl >/dev/null 2>&1; then
  umask 077
  tmp=$(mktemp /tmp/kiri-open.XXXXXX)
  trap 'rm -f "$tmp"' EXIT INT TERM
  code=$(printf '%s' "$1" | curl -q -sS --noproxy '*' --unix-socket "$sock" -H 'Expect:' -H 'Content-Type: text/plain; charset=utf-8' --data-binary @- -o "$tmp" -w '%{http_code}' http://localhost/open)
  if [ "$code" != "200" ]; then
    msg=$(cat "$tmp" 2>/dev/null || true)
    echo "kiri-open: ${msg:-HTTP $code}" >&2
    exit 1
  fi
elif command -v python3 >/dev/null 2>&1; then
  python3 -c '
import socket, sys
sock_path, url = sys.argv[1], sys.argv[2].encode("utf-8")
req = b"POST /open HTTP/1.1\r\nHost: localhost\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: " + str(len(url)).encode() + b"\r\nConnection: close\r\n\r\n" + url
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.settimeout(10)
s.connect(sock_path)
s.sendall(req)
resp = b""
while True:
    chunk = s.recv(4096)
    if not chunk:
        break
    resp += chunk
s.close()
head, _, body = resp.partition(b"\r\n\r\n")
status = head.split(b"\r\n", 1)[0].split(b" ")
if len(status) < 2 or status[1] != b"200":
    sys.stderr.write("kiri-open: " + (body.decode("utf-8", "replace").strip() or "HTTP error") + "\n")
    sys.exit(1)
' "$sock" "$1"
else
  echo "kiri-open: install curl or python3 inside this machine to use the host bridge" >&2
  exit 1
fi
KIRI_HB_OPEN
    chmod 755 /usr/local/bin/kiri-open
  fi
  if [ ! -L /usr/local/bin/pbcopy ] && { [ ! -e /usr/local/bin/pbcopy ] || grep -q '^# kiri-host-bridge$' /usr/local/bin/pbcopy 2>/dev/null; }; then
    cat <<'KIRI_HB_COPY' > /usr/local/bin/pbcopy
#!/bin/sh
# kiri-host-bridge
set -e
sock="/run/host-services/host-bridge.sock"
if [ ! -S "$sock" ]; then
  echo "pbcopy: host bridge is not enabled for this machine" >&2
  exit 1
fi
if command -v curl >/dev/null 2>&1; then
  umask 077
  tmp=$(mktemp /tmp/kiri-pbcopy.XXXXXX)
  trap 'rm -f "$tmp"' EXIT INT TERM
  code=$(curl -q -sS --noproxy '*' --unix-socket "$sock" -H 'Expect:' -H 'Content-Type: text/plain; charset=utf-8' --data-binary @- -o "$tmp" -w '%{http_code}' http://localhost/clipboard)
  if [ "$code" != "200" ]; then
    msg=$(cat "$tmp" 2>/dev/null || true)
    echo "pbcopy: ${msg:-HTTP $code}" >&2
    exit 1
  fi
elif command -v python3 >/dev/null 2>&1; then
  python3 -c '
import socket, sys
sock_path = sys.argv[1]
data = sys.stdin.buffer.read(1048577)
req = b"POST /clipboard HTTP/1.1\r\nHost: localhost\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: " + str(len(data)).encode() + b"\r\nConnection: close\r\n\r\n" + data
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.settimeout(10)
s.connect(sock_path)
s.sendall(req)
resp = b""
while True:
    chunk = s.recv(4096)
    if not chunk:
        break
    resp += chunk
s.close()
head, _, body = resp.partition(b"\r\n\r\n")
status = head.split(b"\r\n", 1)[0].split(b" ")
if len(status) < 2 or status[1] != b"200":
    sys.stderr.write("pbcopy: " + (body.decode("utf-8", "replace").strip() or "HTTP error") + "\n")
    sys.exit(1)
' "$sock"
else
  echo "pbcopy: install curl or python3 inside this machine to use the host bridge" >&2
  exit 1
fi
KIRI_HB_COPY
    chmod 755 /usr/local/bin/pbcopy
  fi
  if [ ! -L /usr/local/bin/pbpaste ] && { [ ! -e /usr/local/bin/pbpaste ] || grep -q '^# kiri-host-bridge$' /usr/local/bin/pbpaste 2>/dev/null; }; then
    cat <<'KIRI_HB_PASTE' > /usr/local/bin/pbpaste
#!/bin/sh
# kiri-host-bridge
set -e
sock="/run/host-services/host-bridge.sock"
if [ ! -S "$sock" ]; then
  echo "pbpaste: host bridge is not enabled for this machine" >&2
  exit 1
fi
if command -v curl >/dev/null 2>&1; then
  umask 077
  tmp=$(mktemp /tmp/kiri-pbpaste.XXXXXX)
  trap 'rm -f "$tmp"' EXIT INT TERM
  code=$(curl -q -sS --noproxy '*' --unix-socket "$sock" -H 'Expect:' -o "$tmp" -w '%{http_code}' http://localhost/clipboard)
  if [ "$code" != "200" ]; then
    msg=$(cat "$tmp" 2>/dev/null || true)
    echo "pbpaste: ${msg:-HTTP $code}" >&2
    exit 1
  fi
  cat "$tmp"
elif command -v python3 >/dev/null 2>&1; then
  python3 -c '
import socket, sys
sock_path = sys.argv[1]
req = b"GET /clipboard HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
s.settimeout(10)
s.connect(sock_path)
s.sendall(req)
resp = b""
while True:
    chunk = s.recv(8192)
    if not chunk:
        break
    resp += chunk
s.close()
head, _, body = resp.partition(b"\r\n\r\n")
status = head.split(b"\r\n", 1)[0].split(b" ")
if len(status) < 2 or status[1] != b"200":
    sys.stderr.write("pbpaste: " + (body.decode("utf-8", "replace").strip() or "HTTP error") + "\n")
    sys.exit(1)
sys.stdout.buffer.write(body)
' "$sock"
else
  echo "pbpaste: install curl or python3 inside this machine to use the host bridge" >&2
  exit 1
fi
KIRI_HB_PASTE
    chmod 755 /usr/local/bin/pbpaste
  fi
  if [ ! -L /usr/local/bin/xdg-open ] && { { [ ! -e /usr/local/bin/xdg-open ] && ! command -v xdg-open >/dev/null 2>&1; } || grep -q '^# kiri-host-bridge$' /usr/local/bin/xdg-open 2>/dev/null; }; then
    cat <<'KIRI_HB_XDG' > /usr/local/bin/xdg-open
#!/bin/sh
# kiri-host-bridge
exec /usr/local/bin/kiri-open "$@"
KIRI_HB_XDG
    chmod 755 /usr/local/bin/xdg-open
  fi
else
  if [ ! -L /etc/profile.d/kiri-host-bridge.sh ] && [ -f /etc/profile.d/kiri-host-bridge.sh ] && grep -q '^# kiri-host-bridge$' /etc/profile.d/kiri-host-bridge.sh 2>/dev/null; then
    rm -f /etc/profile.d/kiri-host-bridge.sh
  fi
  for hb in /usr/local/bin/kiri-open /usr/local/bin/pbcopy /usr/local/bin/pbpaste /usr/local/bin/xdg-open; do
    if [ ! -L "$hb" ] && [ -f "$hb" ] && grep -q '^# kiri-host-bridge$' "$hb" 2>/dev/null; then
      rm -f "$hb"
    fi
  done
fi"#;

fn is_wsl_env() -> bool {
    std::env::var_os("WSL_DISTRO_NAME").is_some() || Path::new("/proc/sys/fs/binfmt_misc/WSLInterop").exists()
}

fn maybe_win_path_to_wsl(raw: &str, wsl: bool) -> String {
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

fn is_forbidden_host_source(raw: &str, wsl: bool) -> bool {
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

fn normalize_mount_target(raw: &str, systemd: bool) -> io::Result<String> {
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

fn parse_mount_spec(raw: &str, wsl: bool) -> io::Result<ConfigMount> {
    if raw.is_empty() || raw.bytes().any(|b| b.is_ascii_control() || b == 0) {
        return Err(io::Error::other(format!("invalid mount value {raw:?} (expected HOST:GUEST[:ro|rw])")));
    }
    let Some(last_colon) = raw.rfind(':') else {
        return Err(io::Error::other(format!("mount requires HOST:GUEST[:ro|rw], got {raw:?}")));
    };
    let tail = &raw[last_colon + 1..];
    let (rest, read_only) = if tail.starts_with('/') {
        (raw, false)
    } else {
        let ro = match tail {
            "ro" => true,
            "rw" => false,
            other => return Err(io::Error::other(format!("invalid mount option {other:?} (use ro or rw)"))),
        };
        (&raw[..last_colon], ro)
    };
    let Some(split_at) = rest.rfind(":/") else {
        return Err(io::Error::other(format!(
            "mount requires HOST:GUEST[:ro|rw] with an absolute guest path, got {raw:?}"
        )));
    };
    let source_raw = &rest[..split_at];
    let target_raw = &rest[split_at + 1..];
    if source_raw.is_empty() {
        return Err(io::Error::other(format!("mount host path cannot be empty: {raw:?}")));
    }
    let source = maybe_win_path_to_wsl(source_raw, wsl);
    if is_forbidden_host_source(&source, wsl) || is_forbidden_host_source(source_raw, wsl) {
        return Err(io::Error::other(format!("refusing to mount host root {source_raw:?} into a machine")));
    }
    let target = normalize_mount_target(target_raw, false)?;
    Ok(ConfigMount { source, target, read_only })
}

fn parse_cpus(raw: &str) -> io::Result<f64> {
    let v: f64 = raw.trim().parse().map_err(|_| io::Error::other(format!("invalid CPU count: {raw}")))?;
    if !v.is_finite() || !(0.1..=1024.0).contains(&v) {
        return Err(io::Error::other("CPU limit must be between 0.1 and 1024"));
    }
    Ok(v)
}

fn parse_memory_mb(raw: &str) -> io::Result<u64> {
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
    Ok(mb_f as u64)
}

fn parse_storage_mb(raw: &str) -> io::Result<u64> {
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
        (s.as_str(), 1024.0)
    };
    let v: f64 = num.trim().parse().map_err(|_| io::Error::other(format!("invalid storage limit: {raw}")))?;
    if !v.is_finite() || v <= 0.0 {
        return Err(io::Error::other(format!("storage limit must be positive: {raw}")));
    }
    let mb_f = (v * mult).round();
    if !mb_f.is_finite() || mb_f < 64.0 || mb_f > (16.0 * 1024.0 * 1024.0) {
        return Err(io::Error::other("storage limit must be between 64m and 16t"));
    }
    Ok(mb_f as u64)
}

/// Loads and validates a declarative machine YAML config from disk.
pub(crate) fn load_config_file(path: &Path) -> io::Result<MachineConfigFile> {
    let meta = std::fs::metadata(path).map_err(|e| io::Error::other(format!("could not read config {}: {e}", path.display())))?;
    if !meta.is_file() {
        return Err(io::Error::other(format!("config path is not a regular file: {}", path.display())));
    }
    if meta.len() > MAX_CONFIG_BYTES {
        return Err(io::Error::other(format!(
            "config file {} exceeds {} byte limit",
            path.display(),
            MAX_CONFIG_BYTES
        )));
    }
    let text = std::fs::read_to_string(path).map_err(|e| io::Error::other(format!("could not read config {}: {e}", path.display())))?;
    parse_machine_config(&text, is_wsl_env())
}

/// Parses and validates a single-document YAML machine config string.
pub(crate) fn parse_machine_config(text: &str, wsl_env: bool) -> io::Result<MachineConfigFile> {
    let val = parse_yaml_strict(text)?;
    let Some(map) = val.as_object() else {
        return Err(io::Error::other("machine config must be a YAML mapping"));
    };

    const ALLOWED_KEYS: &[&str] = &[
        "distro",
        "image",
        "arch",
        "home",
        "folder",
        "mounts",
        "cpus",
        "memory",
        "storage",
        "auto_start",
        "autoports",
        "systemd",
        "docker",
        "ssh_agent",
        "host_bridge",
        "ssh_authorized_keys",
        "packages",
        "write_files",
        "runcmd",
    ];
    for key in map.keys() {
        if !ALLOWED_KEYS.contains(&key.as_str()) {
            return Err(io::Error::other(format!(
                "unknown config key {key:?} (supported keys: {})",
                ALLOWED_KEYS.join(", ")
            )));
        }
    }

    let mut cfg = MachineConfigFile::default();

    if let Some(v) = map.get("distro")
        && !v.is_null()
    {
        let s = req_non_empty_string(v, "distro")?;
        let (base, tag) = match s.split_once(':') {
            Some((b, t)) => (b, Some(t)),
            None => (s.as_str(), None),
        };
        if !KNOWN_DISTROS.contains(&base) {
            return Err(io::Error::other(format!(
                "unknown distro {s:?} (choose {}, or use image)",
                KNOWN_DISTROS.join("|")
            )));
        }
        if let Some(t) = tag {
            let valid_tag = !t.is_empty()
                && t.len() <= 128
                && (t.as_bytes()[0].is_ascii_alphanumeric() || t.as_bytes()[0] == b'_')
                && t.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'));
            if !valid_tag {
                return Err(io::Error::other(format!("invalid distro tag in {s:?}")));
            }
        }
        cfg.distro = Some(s);
    }

    if let Some(v) = map.get("image")
        && !v.is_null()
    {
        let s = req_non_empty_string(v, "image")?;
        if s.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace()) {
            return Err(io::Error::other(format!("invalid image reference {s:?}")));
        }
        cfg.image = Some(s);
    }

    if cfg.distro.is_some() && cfg.image.is_some() {
        return Err(io::Error::other("config must specify either distro or image, not both"));
    }

    if let Some(v) = map.get("arch")
        && !v.is_null()
    {
        let s = req_non_empty_string(v, "arch")?;
        if !s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'/' | b'_' | b'-')) {
            return Err(io::Error::other(format!("invalid arch {s:?}")));
        }
        cfg.arch = Some(s);
    }

    if let Some(v) = map.get("home")
        && !v.is_null()
    {
        let raw = req_non_empty_string(v, "home")?;
        cfg.home = Some(match raw.as_str() {
            "host" => ConfigHome::Host,
            "local" => ConfigHome::Local,
            other => {
                let mapped = maybe_win_path_to_wsl(other, wsl_env);
                if is_forbidden_host_source(&mapped, wsl_env) || is_forbidden_host_source(other, wsl_env) {
                    return Err(io::Error::other(format!("refusing to mount host root {other:?} as home")));
                }
                ConfigHome::Folder(mapped)
            }
        });
    }

    if let Some(v) = map.get("folder")
        && !v.is_null()
    {
        let raw = req_non_empty_string(v, "folder")?;
        let mapped = maybe_win_path_to_wsl(&raw, wsl_env);
        if is_forbidden_host_source(&mapped, wsl_env) || is_forbidden_host_source(&raw, wsl_env) {
            return Err(io::Error::other(format!("refusing to mount host root {raw:?} as folder")));
        }
        cfg.folder = Some(mapped);
    }

    if let Some(v) = map.get("mounts")
        && !v.is_null()
    {
        let arr = v.as_array().ok_or_else(|| io::Error::other("config key \"mounts\" must be a list"))?;
        for item in arr {
            cfg.mounts.push(parse_config_mount(item, wsl_env)?);
        }
    }

    if let Some(v) = map.get("cpus")
        && !v.is_null()
    {
        let raw = match v {
            Value::Number(n) => n.to_string(),
            Value::String(s) => s.clone(),
            _ => return Err(io::Error::other("config key \"cpus\" must be a number or string")),
        };
        cfg.cpus = Some(parse_cpus(&raw)?);
    }

    if let Some(v) = map.get("memory")
        && !v.is_null()
    {
        let raw = match v {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => return Err(io::Error::other("config key \"memory\" must be a size string like \"4g\"")),
        };
        cfg.memory_mb = Some(parse_memory_mb(&raw)?);
    }

    if let Some(v) = map.get("storage")
        && !v.is_null()
    {
        let raw = match v {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => return Err(io::Error::other("config key \"storage\" must be a size string like \"20g\"")),
        };
        cfg.storage_mb = Some(parse_storage_mb(&raw)?);
    }

    cfg.auto_start = opt_bool(map, "auto_start")?;
    cfg.autoports = opt_bool(map, "autoports")?;
    cfg.systemd = opt_bool(map, "systemd")?;
    cfg.docker = opt_bool(map, "docker")?;
    cfg.ssh_agent = opt_bool(map, "ssh_agent")?;
    cfg.host_bridge = opt_bool(map, "host_bridge")?;

    if let Some(v) = map.get("packages")
        && !v.is_null()
    {
        let arr = v.as_array().ok_or_else(|| io::Error::other("config key \"packages\" must be a list"))?;
        if arr.len() > MAX_PACKAGES {
            return Err(io::Error::other(format!("too many packages (max {MAX_PACKAGES})")));
        }
        for item in arr {
            let pkg = req_non_empty_string(item, "packages[]")?;
            validate_package_name(&pkg)?;
            cfg.provision.packages.push(pkg);
        }
    }

    if let Some(v) = map.get("write_files")
        && !v.is_null()
    {
        let arr = v.as_array().ok_or_else(|| io::Error::other("config key \"write_files\" must be a list"))?;
        if arr.len() > MAX_WRITE_FILES {
            return Err(io::Error::other(format!("too many write_files entries (max {MAX_WRITE_FILES})")));
        }
        let mut total_bytes = 0usize;
        for item in arr {
            let wf = parse_write_file(item)?;
            total_bytes = total_bytes.saturating_add(wf.bytes.len());
            if total_bytes > MAX_WRITE_FILES_TOTAL_BYTES {
                return Err(io::Error::other(format!(
                    "total write_files content exceeds {} byte limit",
                    MAX_WRITE_FILES_TOTAL_BYTES
                )));
            }
            cfg.provision.write_files.push(wf);
        }
    }

    if let Some(v) = map.get("ssh_authorized_keys")
        && !v.is_null()
    {
        let arr = v
            .as_array()
            .ok_or_else(|| io::Error::other("config key \"ssh_authorized_keys\" must be a list"))?;
        if arr.len() > MAX_SSH_KEYS {
            return Err(io::Error::other(format!("too many ssh_authorized_keys (max {MAX_SSH_KEYS})")));
        }
        for item in arr {
            let key = req_non_empty_string(item, "ssh_authorized_keys[]")?;
            validate_ssh_authorized_key(&key)?;
            cfg.provision.ssh_authorized_keys.push(key);
        }
    }

    if let Some(v) = map.get("runcmd")
        && !v.is_null()
    {
        let arr = v.as_array().ok_or_else(|| io::Error::other("config key \"runcmd\" must be a list"))?;
        if arr.len() > MAX_RUNCMD {
            return Err(io::Error::other(format!("too many runcmd entries (max {MAX_RUNCMD})")));
        }
        for item in arr {
            cfg.provision.runcmd.push(parse_runcmd(item)?);
        }
    }

    Ok(cfg)
}

/// Converts a parsed `MachineConfigFile` into a JSON object for the desktop UI
/// Create dialog pre-fill flow.
#[allow(dead_code)]
pub(crate) fn config_to_ui_json(cfg: &MachineConfigFile) -> Value {
    let home = match &cfg.home {
        Some(ConfigHome::Host) => Some(Value::String("host".to_owned())),
        Some(ConfigHome::Local) => Some(Value::String("local".to_owned())),
        Some(ConfigHome::Folder(p)) => Some(Value::String(p.clone())),
        None => None,
    };
    let mounts: Vec<Value> = cfg
        .mounts
        .iter()
        .map(|m| {
            serde_json::json!({
                "source": m.source,
                "target": m.target,
                "ro": m.read_only,
            })
        })
        .collect();
    let write_files: Vec<Value> = cfg
        .provision
        .write_files
        .iter()
        .map(|f| {
            serde_json::json!({
                "path": f.path,
                "content_b64": base64_encode(&f.bytes),
                "permissions": f.permissions,
                "owner": f.owner,
            })
        })
        .collect();
    let runcmd: Vec<Value> = cfg
        .provision
        .runcmd
        .iter()
        .map(|c| match c {
            RunCmdSpec::Shell(s) => Value::String(s.clone()),
            RunCmdSpec::Argv(a) => Value::Array(a.iter().map(|s| Value::String(s.clone())).collect()),
        })
        .collect();
    serde_json::json!({
        "distro": cfg.distro,
        "image": cfg.image,
        "arch": cfg.arch,
        "home": home,
        "folder": cfg.folder,
        "mounts": mounts,
        "cpus": cfg.cpus,
        "memory_mb": cfg.memory_mb,
        "storage_mb": cfg.storage_mb,
        "auto_start": cfg.auto_start,
        "autoports": cfg.autoports,
        "systemd": cfg.systemd,
        "docker": cfg.docker,
        "ssh_agent": cfg.ssh_agent,
        "host_bridge": cfg.host_bridge,
        "provision": {
            "packages": cfg.provision.packages,
            "write_files": write_files,
            "ssh_authorized_keys": cfg.provision.ssh_authorized_keys,
            "runcmd": runcmd,
        }
    })
}

/// Parses a `provision` JSON payload sent from the desktop UI back into a
/// validated `ProvisionSpec`.
#[allow(dead_code)]
pub(crate) fn provision_from_ui_json(v: &Value) -> io::Result<ProvisionSpec> {
    if v.is_null() {
        return Ok(ProvisionSpec::default());
    }
    let Some(obj) = v.as_object() else {
        return Err(io::Error::other("provision payload must be an object"));
    };
    let mut spec = ProvisionSpec::default();
    if let Some(arr) = obj.get("packages").and_then(Value::as_array) {
        if arr.len() > MAX_PACKAGES {
            return Err(io::Error::other(format!("too many packages (max {MAX_PACKAGES})")));
        }
        for item in arr {
            let pkg = req_non_empty_string(item, "provision.packages[]")?;
            validate_package_name(&pkg)?;
            spec.packages.push(pkg);
        }
    }
    if let Some(arr) = obj.get("write_files").and_then(Value::as_array) {
        if arr.len() > MAX_WRITE_FILES {
            return Err(io::Error::other(format!("too many write_files entries (max {MAX_WRITE_FILES})")));
        }
        let mut total_bytes = 0usize;
        for item in arr {
            let Some(m) = item.as_object() else {
                return Err(io::Error::other("provision.write_files[] must be an object"));
            };
            let path = req_non_empty_string(m.get("path").unwrap_or(&Value::Null), "write_files[].path")?;
            let path = validate_write_file_path(&path)?;
            let b64 = m
                .get("content_b64")
                .and_then(Value::as_str)
                .ok_or_else(|| io::Error::other("write_files[].content_b64 must be a string"))?;
            let bytes = base64_decode_strict(b64)?;
            total_bytes = total_bytes.saturating_add(bytes.len());
            if total_bytes > MAX_WRITE_FILES_TOTAL_BYTES {
                return Err(io::Error::other("total write_files content exceeds limit"));
            }
            let permissions = match m.get("permissions").and_then(Value::as_str) {
                Some(p) if !p.is_empty() => {
                    validate_permissions(p)?;
                    p.to_owned()
                }
                _ => "0644".to_owned(),
            };
            let owner = match m.get("owner") {
                Some(Value::String(s)) if !s.is_empty() => {
                    validate_owner(s)?;
                    Some(s.clone())
                }
                _ => None,
            };
            spec.write_files.push(WriteFileSpec { path, bytes, permissions, owner });
        }
    }
    if let Some(arr) = obj.get("ssh_authorized_keys").and_then(Value::as_array) {
        if arr.len() > MAX_SSH_KEYS {
            return Err(io::Error::other(format!("too many ssh_authorized_keys (max {MAX_SSH_KEYS})")));
        }
        for item in arr {
            let key = req_non_empty_string(item, "provision.ssh_authorized_keys[]")?;
            validate_ssh_authorized_key(&key)?;
            spec.ssh_authorized_keys.push(key);
        }
    }
    if let Some(arr) = obj.get("runcmd").and_then(Value::as_array) {
        if arr.len() > MAX_RUNCMD {
            return Err(io::Error::other(format!("too many runcmd entries (max {MAX_RUNCMD})")));
        }
        for item in arr {
            spec.runcmd.push(parse_runcmd(item)?);
        }
    }
    Ok(spec)
}

/// Applies declarative provisioning inside a booted machine via `exec`.
/// All user-supplied values (packages, paths, file contents, keys, owners) are
/// passed as positional arguments rather than interpolated into shell code.
/// `allow_ssh_authorized_keys` must be true only when the machine uses a private
/// local home (`home: local`) so host-shared `~/.ssh/authorized_keys` is never modified.
pub(crate) fn apply_provision_with<Exec, OnStep>(
    cname: &str,
    spec: &ProvisionSpec,
    uid: u32,
    allow_ssh_authorized_keys: bool,
    mut exec: Exec,
    mut on_step: OnStep,
) -> io::Result<()>
where
    Exec: FnMut(&str, &[&str]) -> io::Result<(i64, String)>,
    OnStep: FnMut(&str),
{
    if spec.is_empty() {
        return Ok(());
    }

    if !spec.ssh_authorized_keys.is_empty() && !allow_ssh_authorized_keys {
        return Err(io::Error::other(
            "ssh_authorized_keys requires home: local (writing to a host-shared home would modify your host ~/.ssh/authorized_keys)",
        ));
    }

    if !spec.packages.is_empty() {
        on_step("Installing packages…");
        let script = r#"set -e
if command -v apt-get >/dev/null 2>&1; then
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -qq
  apt-get install -y -qq --no-install-recommends "$@"
elif command -v apk >/dev/null 2>&1; then
  apk add --no-cache "$@"
elif command -v dnf >/dev/null 2>&1; then
  dnf install -y -q "$@"
elif command -v pacman >/dev/null 2>&1; then
  pacman -Sy --noconfirm --needed "$@"
elif command -v zypper >/dev/null 2>&1; then
  zypper --non-interactive install --no-recommends "$@"
else
  echo "no supported package manager found" >&2
  exit 1
fi"#;
        let mut argv: Vec<&str> = Vec::with_capacity(4 + spec.packages.len());
        argv.extend_from_slice(&["sh", "-c", script, "--"]);
        for pkg in &spec.packages {
            argv.push(pkg.as_str());
        }
        let (code, out) = exec(cname, &argv)?;
        if code != 0 {
            return Err(io::Error::other(format!("package install failed (exit {code}): {}", out.trim())));
        }
    }

    if !spec.write_files.is_empty() {
        on_step("Writing config files…");
        // Keep every exec argv well below kiri-proto's 1 MiB MAX_FRAME:
        // 96 KiB raw encodes to 128 KiB base64 per exec call.
        const EXEC_CHUNK_RAW: usize = 96 * 1024;
        const ARG_CHUNK_RAW: usize = 24 * 1024;
        let single_script = r#"set -e
dest="$1"
mode="$2"
owner="$3"
shift 3
if [ -d "$dest" ]; then
  echo "write_files target is a directory: $dest" >&2
  exit 1
fi
dir=$(dirname -- "$dest")
mkdir -p -- "$dir"
tmp=$(mktemp "$dir/.kiri-wf.XXXXXX")
trap 'rm -f -- "$tmp"' EXIT
for chunk in "$@"; do
  printf '%s' "$chunk" | base64 -d >> "$tmp"
done
if [ -n "$owner" ]; then
  chown -- "$owner" "$tmp"
fi
chmod -- "$mode" "$tmp"
if [ -d "$dest" ]; then
  echo "write_files target is a directory: $dest" >&2
  exit 1
fi
mv -f -- "$tmp" "$dest"
trap - EXIT"#;
        let stage_init_script = r#"set -e
dest="$1"
shift
if [ -d "$dest" ]; then
  echo "write_files target is a directory: $dest" >&2
  exit 1
fi
dir=$(dirname -- "$dest")
mkdir -p -- "$dir"
tmp=$(mktemp "$dir/.kiri-wf.XXXXXX")
trap 'rm -f -- "$tmp"' EXIT
for chunk in "$@"; do
  printf '%s' "$chunk" | base64 -d >> "$tmp"
done
trap - EXIT
printf '%s' "$tmp""#;
        let stage_append_script = r#"set -e
tmp="$1"
shift
for chunk in "$@"; do
  printf '%s' "$chunk" | base64 -d >> "$tmp"
done"#;
        let stage_finish_script = r#"set -e
tmp="$1"
dest="$2"
mode="$3"
owner="$4"
trap 'rm -f -- "$tmp"' EXIT
if [ -n "$owner" ]; then
  chown -- "$owner" "$tmp"
fi
chmod -- "$mode" "$tmp"
if [ -d "$dest" ]; then
  echo "write_files target is a directory: $dest" >&2
  exit 1
fi
mv -f -- "$tmp" "$dest"
trap - EXIT"#;
        let stage_cleanup_script = r#"rm -f -- "$1""#;

        for wf in &spec.write_files {
            let owner = wf.owner.as_deref().unwrap_or("");
            if wf.bytes.len() <= EXEC_CHUNK_RAW {
                let chunks: Vec<String> = if wf.bytes.is_empty() {
                    Vec::new()
                } else {
                    wf.bytes.chunks(ARG_CHUNK_RAW).map(base64_encode).collect()
                };
                let mut argv: Vec<&str> = Vec::with_capacity(7 + chunks.len());
                argv.extend_from_slice(&["sh", "-c", single_script, "--", &wf.path, &wf.permissions, owner]);
                for c in &chunks {
                    argv.push(c.as_str());
                }
                let (code, out) = exec(cname, &argv)?;
                if code != 0 {
                    return Err(io::Error::other(format!("write_files {} failed (exit {code}): {}", wf.path, out.trim())));
                }
            } else {
                let mut exec_chunks = wf.bytes.chunks(EXEC_CHUNK_RAW);
                let first_raw = exec_chunks.next().unwrap_or(&[]);
                let first_args: Vec<String> = first_raw.chunks(ARG_CHUNK_RAW).map(base64_encode).collect();
                let mut argv: Vec<&str> = Vec::with_capacity(5 + first_args.len());
                argv.extend_from_slice(&["sh", "-c", stage_init_script, "--", &wf.path]);
                for c in &first_args {
                    argv.push(c.as_str());
                }
                let (code, out) = exec(cname, &argv)?;
                if code != 0 {
                    return Err(io::Error::other(format!("write_files {} failed (exit {code}): {}", wf.path, out.trim())));
                }
                let tmp_path = out.trim().to_owned();
                if tmp_path.is_empty() || !tmp_path.starts_with('/') {
                    return Err(io::Error::other(format!("write_files {} failed: invalid staging path", wf.path)));
                }
                for next_raw in exec_chunks {
                    let next_args: Vec<String> = next_raw.chunks(ARG_CHUNK_RAW).map(base64_encode).collect();
                    let mut append_argv: Vec<&str> = Vec::with_capacity(5 + next_args.len());
                    append_argv.extend_from_slice(&["sh", "-c", stage_append_script, "--", &tmp_path]);
                    for c in &next_args {
                        append_argv.push(c.as_str());
                    }
                    let res = exec(cname, &append_argv);
                    match res {
                        Ok((0, _)) => {}
                        Ok((c, o)) => {
                            let _ = exec(cname, &["sh", "-c", stage_cleanup_script, "--", &tmp_path]);
                            return Err(io::Error::other(format!("write_files {} failed (exit {c}): {}", wf.path, o.trim())));
                        }
                        Err(e) => {
                            let _ = exec(cname, &["sh", "-c", stage_cleanup_script, "--", &tmp_path]);
                            return Err(e);
                        }
                    }
                }
                let finish_res = exec(cname, &["sh", "-c", stage_finish_script, "--", &tmp_path, &wf.path, &wf.permissions, owner]);
                match finish_res {
                    Ok((0, _)) => {}
                    Ok((c, o)) => {
                        let _ = exec(cname, &["sh", "-c", stage_cleanup_script, "--", &tmp_path]);
                        return Err(io::Error::other(format!("write_files {} failed (exit {c}): {}", wf.path, o.trim())));
                    }
                    Err(e) => {
                        let _ = exec(cname, &["sh", "-c", stage_cleanup_script, "--", &tmp_path]);
                        return Err(e);
                    }
                }
            }
        }
    }

    if !spec.ssh_authorized_keys.is_empty() {
        on_step("Installing SSH authorized keys…");
        let script = r#"set -e
uid="$1"
shift
line=$(awk -F: -v u="$uid" '$3 == u { print $1 ":" $3 ":" $4 ":" $6; exit }' /etc/passwd)
if [ -n "$line" ]; then
  u_uid=$(printf '%s' "$line" | cut -d: -f2)
  u_gid=$(printf '%s' "$line" | cut -d: -f3)
  u_home=$(printf '%s' "$line" | cut -d: -f4)
else
  u_uid=0
  u_gid=0
  u_home=/root
fi
if [ -L "$u_home" ] || [ -L "$u_home/.ssh" ]; then
  echo "refusing to write ssh_authorized_keys through a symlink" >&2
  exit 1
fi
root_dev=$(stat -c '%d' -- / 2>/dev/null || true)
home_dev=$(stat -c '%d' -- "$u_home" 2>/dev/null || true)
if [ -n "$root_dev" ] && [ -n "$home_dev" ] && [ "$root_dev" != "$home_dev" ]; then
  echo "refusing to write ssh_authorized_keys onto a separately mounted home folder" >&2
  exit 1
fi
mkdir -p -- "$u_home/.ssh"
ssh_dev=$(stat -c '%d' -- "$u_home/.ssh" 2>/dev/null || true)
if [ -n "$home_dev" ] && [ -n "$ssh_dev" ] && [ "$home_dev" != "$ssh_dev" ]; then
  echo "refusing to write ssh_authorized_keys onto a separately mounted .ssh folder" >&2
  exit 1
fi
chmod -- 700 "$u_home/.ssh"
ak="$u_home/.ssh/authorized_keys"
if [ -L "$ak" ] || [ -d "$ak" ]; then
  echo "refusing to write ssh_authorized_keys to symlink or directory" >&2
  exit 1
fi
touch -- "$ak"
chmod -- 600 "$ak"
for key in "$@"; do
  if ! grep -Fqx -- "$key" "$ak"; then
    printf '%s\n' "$key" >> "$ak"
  fi
done
chown -R -- "${u_uid}:${u_gid}" "$u_home/.ssh""#;
        let uid_s = uid.to_string();
        let mut argv: Vec<&str> = Vec::with_capacity(5 + spec.ssh_authorized_keys.len());
        argv.extend_from_slice(&["sh", "-c", script, "--", &uid_s]);
        for key in &spec.ssh_authorized_keys {
            argv.push(key.as_str());
        }
        let (code, out) = exec(cname, &argv)?;
        if code != 0 {
            return Err(io::Error::other(format!("ssh_authorized_keys failed (exit {code}): {}", out.trim())));
        }
    }

    if !spec.runcmd.is_empty() {
        on_step("Running provisioning commands…");
        for (idx, cmd) in spec.runcmd.iter().enumerate() {
            let (code, out) = match cmd {
                RunCmdSpec::Shell(s) => exec(cname, &["sh", "-c", s.as_str()])?,
                RunCmdSpec::Argv(args) => {
                    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                    exec(cname, &refs)?
                }
            };
            if code != 0 {
                return Err(io::Error::other(format!(
                    "runcmd[{}] failed (exit {code}): {}",
                    idx,
                    out.trim()
                )));
            }
        }
    }

    Ok(())
}

fn parse_config_mount(v: &Value, wsl_env: bool) -> io::Result<ConfigMount> {
    match v {
        Value::String(raw) => parse_mount_spec(raw, wsl_env),
        Value::Object(map) => {
            for k in map.keys() {
                if !matches!(k.as_str(), "source" | "target" | "readonly") {
                    return Err(io::Error::other(format!(
                        "unknown mount key {k:?} (supported: source, target, readonly)"
                    )));
                }
            }
            let src = req_non_empty_string(map.get("source").unwrap_or(&Value::Null), "mounts[].source")?;
            let dst = req_non_empty_string(map.get("target").unwrap_or(&Value::Null), "mounts[].target")?;
            let ro = match map.get("readonly") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(b)) => *b,
                _ => return Err(io::Error::other("mounts[].readonly must be a boolean")),
            };
            if src.bytes().any(|b| b.is_ascii_control() || b == 0) {
                return Err(io::Error::other(format!("invalid mount source {src:?}")));
            }
            let source = maybe_win_path_to_wsl(&src, wsl_env);
            if is_forbidden_host_source(&source, wsl_env) || is_forbidden_host_source(&src, wsl_env) {
                return Err(io::Error::other(format!("refusing to mount host root {src:?} into a machine")));
            }
            let target = normalize_mount_target(&dst, false)?;
            Ok(ConfigMount { source, target, read_only: ro })
        }
        _ => Err(io::Error::other(
            "each mount must be a \"HOST:GUEST[:ro|rw]\" string or { source, target, readonly } mapping",
        )),
    }
}

fn parse_write_file(v: &Value) -> io::Result<WriteFileSpec> {
    let Some(map) = v.as_object() else {
        return Err(io::Error::other("each write_files entry must be a mapping"));
    };
    for k in map.keys() {
        if !matches!(k.as_str(), "path" | "content" | "permissions" | "owner" | "encoding") {
            return Err(io::Error::other(format!(
                "unknown write_files key {k:?} (supported: path, content, permissions, owner, encoding)"
            )));
        }
    }
    let path = req_non_empty_string(map.get("path").unwrap_or(&Value::Null), "write_files[].path")?;
    let path = validate_write_file_path(&path)?;
    let content = map
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| io::Error::other("write_files[].content must be a string"))?;
    let encoding = match map.get("encoding") {
        None | Some(Value::Null) => "",
        Some(Value::String(s)) => s.as_str(),
        _ => return Err(io::Error::other("write_files[].encoding must be a string")),
    };
    let bytes = match encoding.trim().to_ascii_lowercase().as_str() {
        "" | "plain" | "text/plain" => content.as_bytes().to_vec(),
        "b64" | "base64" => base64_decode_strict(content)?,
        other => {
            return Err(io::Error::other(format!(
                "unsupported write_files encoding {other:?} (use plain or b64)"
            )));
        }
    };
    let permissions = match map.get("permissions") {
        None | Some(Value::Null) => "0644".to_owned(),
        Some(Value::String(s)) => {
            validate_permissions(s)?;
            s.clone()
        }
        _ => return Err(io::Error::other("write_files[].permissions must be an octal string like \"0644\"")),
    };
    let owner = match map.get("owner") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            validate_owner(s)?;
            Some(s.clone())
        }
        _ => return Err(io::Error::other("write_files[].owner must be a string like \"root:root\"")),
    };
    Ok(WriteFileSpec { path, bytes, permissions, owner })
}

fn parse_runcmd(v: &Value) -> io::Result<RunCmdSpec> {
    match v {
        Value::String(s) => {
            if s.trim().is_empty() || s.contains('\0') {
                return Err(io::Error::other("runcmd command must be non-empty and contain no NUL bytes"));
            }
            Ok(RunCmdSpec::Shell(s.clone()))
        }
        Value::Array(items) => {
            if items.is_empty() {
                return Err(io::Error::other("runcmd argv list must not be empty"));
            }
            let mut argv = Vec::with_capacity(items.len());
            for item in items {
                let s = match item {
                    Value::String(s) => s.clone(),
                    Value::Number(n) => n.to_string(),
                    Value::Bool(b) => b.to_string(),
                    _ => return Err(io::Error::other("runcmd argv entries must be scalars")),
                };
                if s.contains('\0') {
                    return Err(io::Error::other("runcmd argument must not contain NUL bytes"));
                }
                argv.push(s);
            }
            if argv[0].trim().is_empty() {
                return Err(io::Error::other("runcmd executable name must not be empty"));
            }
            Ok(RunCmdSpec::Argv(argv))
        }
        _ => Err(io::Error::other("each runcmd entry must be a shell string or argument list")),
    }
}

fn req_non_empty_string(v: &Value, field: &str) -> io::Result<String> {
    let s = v
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| io::Error::other(format!("config field {field:?} must be a non-empty string")))?;
    if s.contains('\0') {
        return Err(io::Error::other(format!("config field {field:?} must not contain NUL bytes")));
    }
    Ok(s.to_owned())
}

fn opt_bool(map: &Map<String, Value>, key: &str) -> io::Result<Option<bool>> {
    match map.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        _ => Err(io::Error::other(format!("config key {key:?} must be true or false"))),
    }
}

fn validate_package_name(pkg: &str) -> io::Result<()> {
    if pkg.is_empty()
        || pkg.len() > 128
        || !pkg.as_bytes()[0].is_ascii_alphanumeric()
        || pkg.ends_with('-')
        || !pkg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'_' | b'-' | b':' | b'=' | b'~'))
    {
        return Err(io::Error::other(format!("invalid package name {pkg:?}")));
    }
    Ok(())
}

fn validate_write_file_path(path: &str) -> io::Result<String> {
    if !path.starts_with('/') || path == "/" || path.ends_with('/') {
        return Err(io::Error::other(format!("write_files path must be an absolute file path: {path:?}")));
    }
    if path.bytes().any(|b| b.is_ascii_control() || b == 0) {
        return Err(io::Error::other(format!("write_files path contains control characters: {path:?}")));
    }
    let parts: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() || parts.iter().any(|p| *p == "." || *p == "..") {
        return Err(io::Error::other(format!("write_files path must not contain '.' or '..': {path:?}")));
    }
    let norm = format!("/{}", parts.join("/"));
    if norm == "/run/kiri-ready"
        || norm == "/var/run/kiri-ready"
        || norm.starts_with("/etc/profile.d/kiri-")
        || norm == "/etc/sudoers.d/kiri"
        || norm.starts_with("/etc/sudoers.d/kiri-")
    {
        return Err(io::Error::other(format!("write_files path {path:?} is reserved by Kiri")));
    }
    Ok(norm)
}

fn validate_permissions(mode: &str) -> io::Result<()> {
    if !(3..=4).contains(&mode.len()) || !mode.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
        return Err(io::Error::other(format!(
            "write_files permissions must be 3 or 4 octal digits (e.g. \"0644\"), got {mode:?}"
        )));
    }
    Ok(())
}

fn validate_owner(owner: &str) -> io::Result<()> {
    let valid_part = |p: &str| {
        !p.is_empty()
            && p.len() <= 64
            && !p.starts_with('-')
            && p.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    };
    match owner.split_once(':') {
        Some((u, g)) => {
            if !valid_part(u) || !valid_part(g) {
                return Err(io::Error::other(format!("invalid write_files owner {owner:?}")));
            }
        }
        None => {
            if !valid_part(owner) {
                return Err(io::Error::other(format!("invalid write_files owner {owner:?}")));
            }
        }
    }
    Ok(())
}

fn validate_ssh_authorized_key(key: &str) -> io::Result<()> {
    if key.len() > MAX_SSH_KEY_BYTES {
        return Err(io::Error::other(format!("ssh_authorized_keys entry exceeds {MAX_SSH_KEY_BYTES} bytes")));
    }
    if key.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0 || b.is_ascii_control()) {
        return Err(io::Error::other("ssh_authorized_keys entry must be a single line without control characters"));
    }
    let mut parts = key.split_whitespace();
    let first = parts.next().unwrap_or("");
    let second = parts.next().unwrap_or("");
    if first.is_empty() || second.is_empty() {
        return Err(io::Error::other("ssh_authorized_keys entry must contain a key type and public key blob"));
    }
    Ok(())
}

fn parse_yaml_strict(text: &str) -> io::Result<Value> {
    enum Frame {
        Seq(Vec<Value>),
        Map { map: Map<String, Value>, pending_key: Option<String> },
    }

    let scalar_to_value = |s: &str, style: ScalarStyle| -> Value {
        if style != ScalarStyle::Plain {
            return Value::String(s.to_owned());
        }
        match s {
            "" | "~" | "null" | "Null" | "NULL" => Value::Null,
            "true" | "True" | "TRUE" => Value::Bool(true),
            "false" | "False" | "FALSE" => Value::Bool(false),
            _ => {
                if let Ok(u) = s.parse::<u64>() && u.to_string() == s {
                    Value::Number(Number::from(u))
                } else if let Ok(i) = s.parse::<i64>() && i.to_string() == s {
                    Value::Number(Number::from(i))
                } else if s.contains('.') && let Ok(f) = s.parse::<f64>() && let Some(n) = Number::from_f64(f).filter(|n| n.to_string() == s) {
                    Value::Number(n)
                } else {
                    Value::String(s.to_owned())
                }
            }
        }
    };

    let mut stack: Vec<Frame> = Vec::new();
    let mut root: Option<Value> = None;
    let mut docs = 0usize;

    let push_val = |val: Value, stack: &mut Vec<Frame>, root: &mut Option<Value>| -> io::Result<()> {
        match stack.last_mut() {
            None => {
                if root.is_some() {
                    return Err(io::Error::other("unexpected multiple YAML roots"));
                }
                *root = Some(val);
            }
            Some(Frame::Seq(items)) => items.push(val),
            Some(Frame::Map { map, pending_key }) => {
                if let Some(key) = pending_key.take() {
                    if map.contains_key(&key) {
                        return Err(io::Error::other(format!("duplicate YAML key {key:?}")));
                    }
                    map.insert(key, val);
                } else {
                    let key = match val {
                        Value::String(s) => s,
                        Value::Number(n) => n.to_string(),
                        Value::Bool(b) => b.to_string(),
                        _ => return Err(io::Error::other("YAML mapping keys must be scalar strings")),
                    };
                    *pending_key = Some(key);
                }
            }
        }
        Ok(())
    };

    for item in Parser::new_from_str(text.trim_start_matches('\u{feff}')) {
        let (event, _) = item.map_err(|e| io::Error::other(format!("YAML syntax error: {e}")))?;
        match event {
            Event::StreamStart | Event::StreamEnd | Event::Nothing => {}
            Event::DocumentStart(_) => {
                docs += 1;
                if docs > 1 {
                    return Err(io::Error::other("multi-document YAML machine configs are not supported"));
                }
            }
            Event::DocumentEnd => {}
            Event::Alias(_) => {
                return Err(io::Error::other("YAML aliases are not allowed in machine configs"));
            }
            Event::Scalar(s, style, _, _) => {
                push_val(scalar_to_value(&s, style), &mut stack, &mut root)?;
            }
            Event::SequenceStart(_, _) => {
                if stack.len() >= MAX_YAML_DEPTH {
                    return Err(io::Error::other("YAML nesting depth exceeds limit"));
                }
                stack.push(Frame::Seq(Vec::new()));
            }
            Event::SequenceEnd => match stack.pop() {
                Some(Frame::Seq(items)) => push_val(Value::Array(items), &mut stack, &mut root)?,
                _ => return Err(io::Error::other("mismatched YAML sequence end")),
            },
            Event::MappingStart(_, _) => {
                if stack.len() >= MAX_YAML_DEPTH {
                    return Err(io::Error::other("YAML nesting depth exceeds limit"));
                }
                stack.push(Frame::Map { map: Map::new(), pending_key: None });
            }
            Event::MappingEnd => match stack.pop() {
                Some(Frame::Map { map, pending_key: None }) => push_val(Value::Object(map), &mut stack, &mut root)?,
                _ => return Err(io::Error::other("mismatched YAML mapping end")),
            },
        }
    }

    if !stack.is_empty() {
        return Err(io::Error::other("unterminated YAML structure"));
    }
    root.ok_or_else(|| io::Error::other("empty YAML machine config"))
}

pub(crate) fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
        let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((n >> 6) & 0x3f) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(n & 0x3f) as usize] as char } else { '=' });
    }
    out
}

pub(crate) fn base64_decode_strict(input: &str) -> io::Result<Vec<u8>> {
    let clean: Vec<u8> = input.bytes().filter(|b| !matches!(b, b' ' | b'\t' | b'\r' | b'\n')).collect();
    if !clean.len().is_multiple_of(4) {
        return Err(io::Error::other("invalid base64 length in write_files content"));
    }
    let val = |b: u8| -> io::Result<u8> {
        match b {
            b'A'..=b'Z' => Ok(b - b'A'),
            b'a'..=b'z' => Ok(b - b'a' + 26),
            b'0'..=b'9' => Ok(b - b'0' + 52),
            b'+' => Ok(62),
            b'/' => Ok(63),
            _ => Err(io::Error::other("invalid base64 character in write_files content")),
        }
    };
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for (idx, chunk) in clean.chunks_exact(4).enumerate() {
        let is_last = idx + 1 == clean.len() / 4;
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        if chunk[2] == b'=' {
            if !is_last || chunk[3] != b'=' || (b & 0x0f) != 0 {
                return Err(io::Error::other("invalid base64 padding in write_files content"));
            }
            out.push((a << 2) | (b >> 4));
        } else if chunk[3] == b'=' {
            if !is_last {
                return Err(io::Error::other("invalid base64 padding in write_files content"));
            }
            let c = val(chunk[2])?;
            if (c & 0x03) != 0 {
                return Err(io::Error::other("invalid base64 trailing bits in write_files content"));
            }
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
        } else {
            let c = val(chunk[2])?;
            let d = val(chunk[3])?;
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
            out.push((c << 6) | d);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_declarative_config_and_rejects_unsafe_inputs() {
        let yaml = r#"
distro: ubuntu:24.04
home: local
cpus: 2.5
memory: 4g
storage: 20g
systemd: true
docker: true
ssh_agent: true
mounts:
  - /tmp/src:/workspace:ro
  - source: /tmp/data
    target: /data
    readonly: false
packages:
  - git
  - curl
  - build-essential
write_files:
  - path: /etc/motd
    content: "hello kiri\n"
    permissions: "0644"
    owner: root:root
  - path: /etc/bin.dat
    encoding: b64
    content: "AQID"
    permissions: "0600"
ssh_authorized_keys:
  - "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestKey user@host"
runcmd:
  - "echo ok"
  - ["touch", "/var/tmp/provisioned"]
  - [python3, -V, 3.10, 00123, +2, -0]
"#;
        let cfg = parse_machine_config(yaml, false).unwrap();
        assert_eq!(cfg.distro.as_deref(), Some("ubuntu:24.04"));
        assert_eq!(cfg.home, Some(ConfigHome::Local));
        assert_eq!(cfg.cpus, Some(2.5));
        assert_eq!(cfg.memory_mb, Some(4096));
        assert_eq!(cfg.storage_mb, Some(20480));
        assert_eq!(cfg.systemd, Some(true));
        assert_eq!(cfg.docker, Some(true));
        assert_eq!(cfg.ssh_agent, Some(true));
        assert_eq!(cfg.mounts.len(), 2);
        assert!(cfg.mounts[0].read_only);
        assert!(!cfg.mounts[1].read_only);
        assert_eq!(cfg.provision.packages, vec!["git", "curl", "build-essential"]);
        assert_eq!(cfg.provision.write_files.len(), 2);
        assert_eq!(cfg.provision.write_files[1].bytes, vec![1, 2, 3]);
        assert_eq!(cfg.provision.ssh_authorized_keys.len(), 1);
        assert_eq!(cfg.provision.runcmd.len(), 3);
        assert_eq!(
            cfg.provision.runcmd[2],
            RunCmdSpec::Argv(vec![
                "python3".to_owned(),
                "-V".to_owned(),
                "3.10".to_owned(),
                "00123".to_owned(),
                "+2".to_owned(),
                "-0".to_owned(),
            ])
        );

        // Packages ending with '+' like g++ remain allowed, while trailing '-' is rejected.
        assert!(parse_machine_config("packages: [g++]\n", false).is_ok());

        let ui_val = config_to_ui_json(&cfg);
        let round_trip = provision_from_ui_json(&ui_val["provision"]).unwrap();
        assert_eq!(round_trip, cfg.provision);

        let wsl_cfg = parse_machine_config("home: C:\\Users\\ada\\dev\nmounts:\n  - source: D:\\proj\n    target: /proj\n", true).unwrap();
        assert_eq!(wsl_cfg.home, Some(ConfigHome::Folder("/mnt/c/Users/ada/dev".to_owned())));
        assert_eq!(wsl_cfg.mounts[0].source, "/mnt/d/proj");

        for bad in [
            "a: &x\n  b: 1\nc: *x\n",
            "unknown_key: true\n",
            "distro: ubuntu\ndistro: debian\n",
            "distro: ubuntu\n---\ndistro: debian\n",
            "distro: ubuntu\nimage: alpine:3.22\n",
            "distro: \"ubuntu:24.04 bad\"\n",
            "distro: \"ubuntu:\"\n",
            "distro: \"ubuntu:22/other\"\n",
            "distro: \"ubuntu:-bad\"\n",
            "distro: \"ubuntu:.invalid\"\n",
            "home: /\n",
            "mounts:\n  - /:/host\n",
            "mounts:\n  - source: /\n    target: \"/tmp:/workspace\"\n",
            "packages:\n  - \"git; rm -rf /\"\n",
            "packages:\n  - \"sudo-\"\n",
            "write_files:\n  - path: /etc/../shadow\n    content: x\n",
            "write_files:\n  - path: /run/kiri-ready\n    content: x\n",
            "write_files:\n  - path: /var/run/kiri-ready\n    content: x\n",
            "write_files:\n  - path: /etc/sudoers.d/kiri\n    content: x\n",
            "write_files:\n  - path: /etc/profile.d/kiri-ssh-agent.sh\n    content: x\n",
            "write_files:\n  - path: /etc/x\n    content: \"!!!\"\n    encoding: b64\n",
            "write_files:\n  - path: /etc/x\n    content: hi\n    permissions: \"999\"\n",
            "ssh_authorized_keys:\n  - \"ssh-ed25519 AAAA\\necho pwned\"\n",
        ] {
            assert!(parse_machine_config(bad, false).is_err(), "must reject invalid config:\n{bad}");
        }
    }

    #[test]
    fn apply_provision_passes_all_values_as_positional_args() {
        let yaml = r#"
packages: [git, curl]
write_files:
  - path: /etc/app.conf
    content: "k=v\n"
    permissions: "4755"
    owner: "1000:1000"
ssh_authorized_keys:
  - "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIKey ada@mac"
runcmd:
  - "echo hi"
  - ["/usr/bin/env", "true"]
"#;
        let cfg = parse_machine_config(yaml, false).unwrap();

        // Refuses ssh_authorized_keys when home is shared with host.
        let refused = apply_provision_with("machine-dev", &cfg.provision, 1000, false, |_, _| Ok((0, String::new())), |_| {});
        assert!(refused.is_err(), "must refuse ssh_authorized_keys when host home is shared");

        let mut calls: Vec<Vec<String>> = Vec::new();
        let mut steps: Vec<String> = Vec::new();
        apply_provision_with(
            "machine-dev",
            &cfg.provision,
            1000,
            true,
            |cname, argv| {
                assert_eq!(cname, "machine-dev");
                calls.push(argv.iter().map(|s| (*s).to_owned()).collect());
                Ok((0, String::new()))
            },
            |step| steps.push(step.to_owned()),
        )
        .unwrap();
        assert_eq!(steps.len(), 4);
        assert_eq!(calls.len(), 5);
        assert_eq!(&calls[0][4..], &["git", "curl"]);
        assert_eq!(calls[1][4], "/etc/app.conf");
        assert_eq!(calls[1][5], "4755");
        assert_eq!(calls[1][6], "1000:1000");
        assert_eq!(calls[1][7], base64_encode(b"k=v\n"));
        // Verify POSIX `--` ordering and chown-before-chmod (preserves setuid).
        let wf_script = &calls[1][2];
        assert!(wf_script.contains("chown -- \"$owner\" \"$tmp\""), "{wf_script}");
        assert!(wf_script.contains("chmod -- \"$mode\" \"$tmp\""), "{wf_script}");
        assert!(wf_script.find("chown --").unwrap() < wf_script.find("chmod --").unwrap());
        assert!(wf_script.contains("if [ -d \"$dest\" ]"), "{wf_script}");
        let ssh_script = &calls[2][2];
        assert!(ssh_script.contains("chmod -- 700"), "{ssh_script}");
        assert!(ssh_script.contains("chmod -- 600"), "{ssh_script}");
        assert!(ssh_script.contains("chown -R --"), "{ssh_script}");
        assert_eq!(calls[2][4], "1000");
        assert_eq!(calls[2][5], "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIKey ada@mac");
        assert_eq!(calls[3], vec!["sh", "-c", "echo hi"]);
        assert_eq!(calls[4], vec!["/usr/bin/env", "true"]);

        // Large write_files (> 96 KiB) are split across multiple bounded exec calls
        // so no single exec frame approaches kiri-proto's 1 MiB MAX_FRAME limit.
        let large = ProvisionSpec {
            write_files: vec![WriteFileSpec {
                path: "/etc/large.bin".to_owned(),
                bytes: vec![0x5a; 220 * 1024],
                permissions: "0644".to_owned(),
                owner: None,
            }],
            ..ProvisionSpec::default()
        };
        let mut large_calls: Vec<Vec<String>> = Vec::new();
        apply_provision_with(
            "machine-dev",
            &large,
            1000,
            true,
            |_, argv| {
                let total_len: usize = argv.iter().map(|s| s.len()).sum();
                assert!(total_len < 200 * 1024, "exec argv too large: {total_len}");
                large_calls.push(argv.iter().map(|s| (*s).to_owned()).collect());
                if large_calls.len() == 1 {
                    Ok((0, "/etc/.kiri-wf.abc123\n".to_owned()))
                } else {
                    Ok((0, String::new()))
                }
            },
            |_| {},
        )
        .unwrap();
        // 220 KiB -> 3 raw chunks (96 + 96 + 28) -> init + 2 appends + finish = 4 exec calls.
        assert_eq!(large_calls.len(), 4);
    }

    #[cfg(unix)]
    #[test]
    fn host_bridge_guest_helpers_execute_cleanly_with_curl_and_python3() {
        use std::io::{Read, Write};
        use std::os::unix::net::UnixListener;
        use std::process::{Command, Stdio};
        use std::sync::{Arc, Mutex};

        let root = std::path::PathBuf::from(format!("/tmp/kiri-hb-h-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let etc_prof = root.join("etc/profile.d");
        let bin_dir = root.join("usr/local/bin");
        let run_dir = root.join("run/host-services");
        std::fs::create_dir_all(&etc_prof).unwrap();
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::create_dir_all(&run_dir).unwrap();
        let sock = run_dir.join("host-bridge.sock");

        // Pre-plant an unmarked profile script: installing and uninstalling must preserve it.
        let profile = etc_prof.join("kiri-host-bridge.sh");
        std::fs::write(&profile, "# custom user profile\nexport FOO=1\n").unwrap();

        let localized = HOST_BRIDGE_INIT_SNIPPET
            .replace("/etc/profile.d", etc_prof.to_str().unwrap())
            .replace("/usr/local/bin", bin_dir.to_str().unwrap())
            .replace("/run/host-services/host-bridge.sock", sock.to_str().unwrap());

        let run_snippet = |want: &str| {
            let st = Command::new("/bin/sh")
                .args(["-c", &format!("set -e; wanthostbridge={want}\n{localized}")])
                .status()
                .unwrap();
            assert!(st.success(), "snippet failed for wanthostbridge={want}");
        };

        run_snippet("1");
        assert_eq!(std::fs::read_to_string(&profile).unwrap(), "# custom user profile\nexport FOO=1\n");
        run_snippet("0");
        assert_eq!(std::fs::read_to_string(&profile).unwrap(), "# custom user profile\nexport FOO=1\n");

        // Removing custom file lets Kiri install and cleanly uninstall its marked profile script.
        std::fs::remove_file(&profile).unwrap();
        run_snippet("1");
        assert!(std::fs::read_to_string(&profile).unwrap().contains("# kiri-host-bridge"));

        // Start a mock Unix-socket HTTP server supporting /open, /clipboard, and a 302 -> 200 redirect target.
        let listener = UnixListener::bind(&sock).unwrap();
        let state = Arc::new(Mutex::new((String::new(), Vec::<String>::new(), false, 0usize)));
        let st_bg = state.clone();
        let srv = std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut s) = stream else { break };
                let mut req = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut cl = 0usize;
                loop {
                    let n = s.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    req.extend_from_slice(&tmp[..n]);
                    if header_end.is_none()
                        && let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n")
                    {
                        header_end = Some(pos);
                        let head = String::from_utf8_lossy(&req[..pos]);
                        for l in head.lines() {
                            if let Some((k, v)) = l.split_once(':')
                                && k.trim().eq_ignore_ascii_case("content-length")
                            {
                                cl = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    if let Some(pos) = header_end
                        && req.len() >= pos + 4 + cl
                    {
                        break;
                    }
                }
                let Some(pos) = header_end else { continue };
                let head = String::from_utf8_lossy(&req[..pos]).into_owned();
                let body = req[pos + 4..pos + 4 + cl].to_vec();
                let first = head.lines().next().unwrap_or("");
                let mut guard = st_bg.lock().unwrap();
                if first.starts_with("POST /quit ") {
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
                    break;
                }
                if first.contains(" /open-ok ") {
                    guard.3 += 1;
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nok\n");
                    continue;
                }
                if guard.2 {
                    let _ = s.write_all(b"HTTP/1.1 302 Found\r\nLocation: http://localhost/open-ok\r\nContent-Length: 8\r\n\r\nredirect");
                    continue;
                }
                if first.starts_with("POST /clipboard ") {
                    guard.0 = String::from_utf8_lossy(&body).into_owned();
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nok\n");
                } else if first.starts_with("GET /clipboard ") {
                    let resp_body = guard.0.as_bytes();
                    let h = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", resp_body.len());
                    let _ = s.write_all(h.as_bytes());
                    let _ = s.write_all(resp_body);
                } else if first.starts_with("POST /open ") {
                    guard.1.push(String::from_utf8_lossy(&body).into_owned());
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nok\n");
                }
            }
        });

        // Build a python3-only PATH (no curl) to verify the python3 fallback reads caller stdin!
        let py_bin = root.join("py-only-bin");
        std::fs::create_dir_all(&py_bin).unwrap();
        let py_path = Command::new("/bin/sh")
            .args(["-c", "command -v python3"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
        let mut test_paths: Vec<(&str, String)> = vec![("default", std::env::var("PATH").unwrap_or_default())];
        if let Some(py) = py_path {
            std::os::unix::fs::symlink(&py, py_bin.join("python3")).unwrap();
            test_paths.push(("python3-only", py_bin.to_string_lossy().into_owned()));
        }

        // Plant a .curlrc with `location` to prove `-q` prevents curl from following 302 redirects.
        let fake_home = root.join("home");
        std::fs::create_dir_all(&fake_home).unwrap();
        std::fs::write(fake_home.join(".curlrc"), "location\n").unwrap();

        for (label, path_env) in &test_paths {
            let sample = format!("caf\u{00e9} \u{2713} {label}\n");
            let mut copy_child = Command::new(bin_dir.join("pbcopy"))
                .env("PATH", path_env)
                .env("HOME", &fake_home)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            copy_child.stdin.take().unwrap().write_all(sample.as_bytes()).unwrap();
            let copy_out = copy_child.wait_with_output().unwrap();
            assert!(copy_out.status.success(), "{label} pbcopy failed: {}", String::from_utf8_lossy(&copy_out.stderr));

            let paste_out = Command::new(bin_dir.join("pbpaste"))
                .env("PATH", path_env)
                .env("HOME", &fake_home)
                .output()
                .unwrap();
            assert!(paste_out.status.success(), "{label} pbpaste failed: {}", String::from_utf8_lossy(&paste_out.stderr));
            assert_eq!(String::from_utf8(paste_out.stdout).unwrap(), sample, "{label} clipboard round-trip mismatch");

            let open_out = Command::new(bin_dir.join("kiri-open"))
                .env("PATH", path_env)
                .env("HOME", &fake_home)
                .arg("https://example.com/auth?code=1")
                .output()
                .unwrap();
            assert!(open_out.status.success(), "{label} kiri-open failed: {}", String::from_utf8_lossy(&open_out.stderr));

            // HTTP 302 -> 200 destination must be rejected with zero follow-up requests
            // by both curl (even with ~/.curlrc location) and python3.
            state.lock().unwrap().2 = true;
            let redir_out = Command::new(bin_dir.join("kiri-open"))
                .env("PATH", path_env)
                .env("HOME", &fake_home)
                .arg("https://example.com/redir")
                .output()
                .unwrap();
            let followed = {
                let mut g = state.lock().unwrap();
                g.2 = false;
                g.3
            };
            assert!(!redir_out.status.success(), "{label} kiri-open must reject HTTP 302");
            assert_eq!(followed, 0, "{label} kiri-open must NOT follow 302 redirect to /open-ok");
        }

        // Shutdown mock server.
        if let Ok(mut c) = std::os::unix::net::UnixStream::connect(&sock) {
            let _ = c.write_all(b"POST /quit HTTP/1.1\r\nContent-Length: 0\r\n\r\n");
        }
        srv.join().unwrap();

        run_snippet("0");
        assert!(!profile.exists(), "marked profile script must be removed when disabled");
        assert!(!bin_dir.join("kiri-open").exists());
        assert!(!bin_dir.join("pbcopy").exists());
        assert!(!bin_dir.join("pbpaste").exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
