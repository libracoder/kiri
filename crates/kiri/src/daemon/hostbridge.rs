//! Opt-in machine host-integration bridge (`--host-bridge`).
//!
//! Serves a minimal, strictly bounded HTTP/1.1 protocol over
//! `kiri_proto::HOST_BRIDGE_PORT` for machines that explicitly opt in by
//! mounting `/run/host-services/host-bridge.sock`:
//! - `POST /open`: opens a strictly validated `http://` or `https://` URL in
//!   the host browser (rate-limited so a runaway guest loop cannot flood tabs).
//! - `POST /clipboard`: copies UTF-8 text (<= 1 MiB) to the host clipboard.
//! - `GET /clipboard`: reads UTF-8 text (<= 1 MiB) from the host clipboard.
//!
//! Platform execution boundaries:
//! - macOS: runs in the user's launchd GUI session (`/usr/bin/open`,
//!   `/usr/bin/pbcopy`, `/usr/bin/pbpaste` with `LC_CTYPE=UTF-8`).
//! - Windows (WSL2): forwards over `kiri hostrelay`'s root-only
//!   `/run/kiri-hostbridge.sock` to `kiri-win` (native Win32 `ShellExecuteW`
//!   and `CF_UNICODETEXT`), preserving `[interop] enabled = false`.
//! - Linux: never executes `xdg-open` or clipboard tools as root. Either runs
//!   directly when the daemon itself is an unprivileged desktop process, or
//!   forwards to a `SO_PEERCRED`-verified unprivileged desktop session socket
//!   under `/run/user/<uid>/kiri/` registered by `kiri ui` or `kiri machine shell`.

use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
#[cfg(any(target_os = "linux", test))]
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const MAX_CONNS: usize = 16;
const MAX_HEADER_BYTES: usize = 8 * 1024;
const MAX_BODY_BYTES: usize = 1024 * 1024; // 1 MiB
const MAX_URL_BYTES: usize = 4096;
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const REQ_TIMEOUT: Duration = Duration::from_secs(10);
const CMD_TIMEOUT: Duration = Duration::from_secs(5);

const OPEN_BURST: u32 = 5;
const OPEN_REFILL: Duration = Duration::from_secs(2);

static ACTIVE_CONNS: AtomicUsize = AtomicUsize::new(0);

struct Permit;

impl Permit {
    fn try_acquire() -> Option<Self> {
        let mut cur = ACTIVE_CONNS.load(Ordering::Acquire);
        loop {
            if cur >= MAX_CONNS {
                return None;
            }
            match ACTIVE_CONNS.compare_exchange_weak(cur, cur + 1, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return Some(Self),
                Err(actual) => cur = actual,
            }
        }
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        ACTIVE_CONNS.fetch_sub(1, Ordering::Release);
    }
}

/// Token-bucket rate limiter for host browser opens.
struct RateLimiter {
    tokens: u32,
    last_refill: Instant,
}

impl RateLimiter {
    fn new(now: Instant) -> Self {
        Self { tokens: OPEN_BURST, last_refill: now }
    }

    fn try_take(&mut self, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.last_refill);
        let refill_ms = OPEN_REFILL.as_millis();
        let added = (elapsed.as_millis() / refill_ms) as u32;
        if added > 0 {
            self.tokens = self.tokens.saturating_add(added).min(OPEN_BURST);
            self.last_refill += OPEN_REFILL * added;
        }
        if self.tokens > 0 {
            self.tokens -= 1;
            true
        } else {
            false
        }
    }
}

fn open_limiter() -> &'static Mutex<RateLimiter> {
    static LIMITER: OnceLock<Mutex<RateLimiter>> = OnceLock::new();
    LIMITER.get_or_init(|| Mutex::new(RateLimiter::new(Instant::now())))
}

/// Validates a URL for `POST /open`: strictly `http://` or `https://` with a
/// non-empty authority host, bounded length, and no whitespace or control bytes.
pub(crate) fn validate_open_url(raw: &str) -> Result<&str, &'static str> {
    let url = raw.trim();
    if url.is_empty() {
        return Err("URL cannot be empty");
    }
    if url.len() > MAX_URL_BYTES {
        return Err("URL exceeds 4096 byte limit");
    }
    if url
        .bytes()
        .any(|b| b <= 0x20 || b >= 0x7f || matches!(b, b'"' | b'\'' | b'`' | b'<' | b'>' | b'\\'))
    {
        return Err("URL contains invalid or unsafe characters");
    }
    let rest = if url.len() >= 7 && url[..7].eq_ignore_ascii_case("http://") {
        &url[7..]
    } else if url.len() >= 8 && url[..8].eq_ignore_ascii_case("https://") {
        &url[8..]
    } else {
        return Err("only http:// and https:// URLs are allowed");
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return Err("URL must include a host");
    }
    if authority.contains('@') {
        return Err("URL authority must not contain userinfo");
    }
    let hostport = authority;
    if hostport.is_empty() || hostport.starts_with('-') {
        return Err("URL host is invalid");
    }
    let host = if let Some(after_open) = hostport.strip_prefix('[') {
        let Some((v6, rem)) = after_open.split_once(']') else {
            return Err("invalid IPv6 host in URL");
        };
        if v6.parse::<std::net::Ipv6Addr>().is_err() {
            return Err("invalid IPv6 host in URL");
        }
        if !rem.is_empty() {
            let Some(port) = rem.strip_prefix(':') else {
                return Err("invalid port syntax in URL");
            };
            if !port.bytes().all(|b| b.is_ascii_digit()) || port.parse::<u16>().ok().is_none_or(|n| n == 0) {
                return Err("invalid port number in URL");
            }
        }
        v6
    } else {
        let (h, p) = match hostport.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (hostport, None),
        };
        if let Some(port) = p
            && (!port.bytes().all(|b| b.is_ascii_digit()) || port.parse::<u16>().ok().is_none_or(|n| n == 0))
        {
            return Err("invalid port number in URL");
        }
        if !h.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')) {
            return Err("URL host contains invalid characters");
        }
        h
    };
    if host.is_empty() || host == "." || host == ".." || host.starts_with('.') || host.ends_with('-') {
        return Err("URL host is invalid");
    }
    Ok(url)
}

/// Handles one incoming guest-to-host bridge connection on a bounded worker thread.
pub fn serve(stream: kiri_vmm::VsockStream) {
    let Some(permit) = Permit::try_acquire() else {
        drop(stream);
        return;
    };
    let spawned = std::thread::Builder::new().name("kiri-host-bridge".into()).spawn(move || {
        let _permit = permit;
        let Ok(fd) = stream.fd.try_clone() else { return };
        let _ = set_timeouts(fd.as_raw_fd(), IO_TIMEOUT);
        let mut conn = std::fs::File::from(fd);
        let mut backend = HostBackend;
        let _ = handle_connection_with_deadline(&mut conn, &mut backend, Instant::now() + REQ_TIMEOUT);
        drop(stream);
    });
    if spawned.is_err() {
        // `permit` is dropped automatically inside the closure when spawn fails.
    }
}

fn set_timeouts(fd: RawFd, dur: Duration) -> io::Result<()> {
    let dur = dur.max(Duration::from_millis(1));
    let tv = libc::timeval {
        tv_sec: dur.as_secs() as libc::time_t,
        tv_usec: dur.subsec_micros() as libc::suseconds_t,
    };
    for opt in [libc::SO_RCVTIMEO, libc::SO_SNDTIMEO] {
        // SAFETY: valid socket fd and properly sized `timeval`.
        let rc = unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                opt,
                (&raw const tv).cast(),
                std::mem::size_of::<libc::timeval>() as libc::socklen_t,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn set_sock_timeout(fd: RawFd, opt: libc::c_int, dur: Duration) {
    let dur = dur.max(Duration::from_millis(1));
    let tv = libc::timeval {
        tv_sec: dur.as_secs() as libc::time_t,
        tv_usec: dur.subsec_micros() as libc::suseconds_t,
    };
    // SAFETY: valid socket fd and properly sized `timeval`.
    unsafe {
        let _ = libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            opt,
            (&raw const tv).cast(),
            std::mem::size_of::<libc::timeval>() as libc::socklen_t,
        );
    }
}

fn set_rcv_timeout(fd: RawFd, dur: Duration) {
    set_sock_timeout(fd, libc::SO_RCVTIMEO, dur);
}

fn write_all_with_deadline<W: Write + AsRawFd>(conn: &mut W, mut buf: &[u8], deadline: Instant) -> io::Result<()> {
    while !buf.is_empty() {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "response write timed out"));
        }
        set_sock_timeout(conn.as_raw_fd(), libc::SO_SNDTIMEO, rem.min(IO_TIMEOUT));
        match conn.write(buf) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "failed to write response")),
            Ok(n) => buf = &buf[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

trait BridgeBackend {
    fn open_url(&mut self, url: &str) -> Result<(), (u16, String)>;
    fn set_clipboard(&mut self, text: &str) -> Result<(), (u16, String)>;
    fn get_clipboard(&mut self) -> Result<String, (u16, String)>;
    fn allow_open(&mut self) -> bool;
}

struct HostBackend;

impl BridgeBackend for HostBackend {
    fn allow_open(&mut self) -> bool {
        open_limiter()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .try_take(Instant::now())
    }

    fn open_url(&mut self, url: &str) -> Result<(), (u16, String)> {
        host_open_url(url)
    }

    fn set_clipboard(&mut self, text: &str) -> Result<(), (u16, String)> {
        host_set_clipboard(text)
    }

    fn get_clipboard(&mut self) -> Result<String, (u16, String)> {
        host_get_clipboard()
    }
}

struct HttpRequest {
    method: String,
    path: String,
    body: Vec<u8>,
}

fn read_with_deadline<S: Read + AsRawFd>(conn: &mut S, buf: &mut [u8], deadline: Instant) -> Result<usize, (u16, &'static str)> {
    let rem = deadline.saturating_duration_since(Instant::now());
    if rem.is_zero() {
        return Err((408, "request timed out"));
    }
    set_rcv_timeout(conn.as_raw_fd(), rem.min(IO_TIMEOUT));
    match conn.read(buf) {
        Ok(n) => Ok(n),
        Err(e) if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) => Err((408, "request timed out")),
        Err(_) => Err((400, "failed to read request")),
    }
}

fn read_http_request<S: Read + Write + AsRawFd>(conn: &mut S, deadline: Instant) -> Result<HttpRequest, (u16, &'static str)> {
    let mut buf: Vec<u8> = Vec::with_capacity(512);
    let mut tmp = [0u8; 2048];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            if pos > MAX_HEADER_BYTES {
                return Err((431, "request headers too large"));
            }
            break pos;
        }
        if buf.len() > MAX_HEADER_BYTES + 4 {
            return Err((431, "request headers too large"));
        }
        let n = read_with_deadline(conn, &mut tmp, deadline)?;
        if n == 0 {
            return Err((400, "incomplete HTTP request"));
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    let head = std::str::from_utf8(&buf[..header_end]).map_err(|_| (400, "invalid UTF-8 in HTTP headers"))?;
    let mut lines = head.split("\r\n");
    let req_line = lines.next().ok_or((400, "missing request line"))?;
    let mut parts = req_line.split(' ');
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");
    let version = parts.next().unwrap_or("");
    if method.is_empty()
        || path.is_empty()
        || parts.next().is_some()
        || !matches!(version, "HTTP/1.1" | "HTTP/1.0")
    {
        return Err((400, "malformed HTTP request line"));
    }

    let mut content_length: Option<usize> = None;
    let mut expect_100 = false;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((name, val)) = line.split_once(':') else {
            return Err((400, "malformed HTTP header"));
        };
        let name = name.trim();
        let val = val.trim();
        if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err((501, "Transfer-Encoding is not supported"));
        }
        if name.eq_ignore_ascii_case("expect") && val.eq_ignore_ascii_case("100-continue") {
            expect_100 = true;
        }
        if name.eq_ignore_ascii_case("content-length") {
            if content_length.is_some() {
                return Err((400, "duplicate Content-Length header"));
            }
            if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
                return Err((400, "invalid Content-Length header"));
            }
            let n = val.parse::<usize>().map_err(|_| (413, "Content-Length exceeds limit"))?;
            if n > MAX_BODY_BYTES {
                return Err((413, "request body exceeds 1 MiB limit"));
            }
            content_length = Some(n);
        }
    }

    if method == "POST" && content_length.is_none() {
        return Err((411, "Content-Length header is required"));
    }
    let body_len = content_length.unwrap_or(0);
    if method == "GET" && body_len > 0 {
        return Err((400, "GET request must not carry a body"));
    }
    let body_start = header_end + 4;
    let already = &buf[body_start..];
    if already.len() > body_len {
        return Err((400, "request body exceeds Content-Length"));
    }
    if expect_100 && body_len > already.len() {
        let _ = conn.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
        let _ = conn.flush();
    }
    let mut body = Vec::with_capacity(body_len);
    body.extend_from_slice(already);
    while body.len() < body_len {
        let want = (body_len - body.len()).min(tmp.len());
        let n = read_with_deadline(conn, &mut tmp[..want], deadline)?;
        if n == 0 {
            return Err((400, "unexpected EOF while reading request body"));
        }
        body.extend_from_slice(&tmp[..n]);
    }

    Ok(HttpRequest {
        method: method.to_owned(),
        path: path.to_owned(),
        body,
    })
}

fn write_http_response<W: Write + AsRawFd>(conn: &mut W, status: u16, body: &[u8], deadline: Instant) -> io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        411 => "Length Required",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    write_all_with_deadline(conn, head.as_bytes(), deadline)?;
    write_all_with_deadline(conn, body, deadline)?;
    conn.flush()
}

fn handle_connection_with_deadline<S: Read + Write + AsRawFd, B: BridgeBackend>(
    conn: &mut S,
    backend: &mut B,
    deadline: Instant,
) -> io::Result<()> {
    let req = match read_http_request(conn, deadline) {
        Ok(r) => r,
        Err((code, msg)) => {
            return write_http_response(
                conn,
                code,
                msg.as_bytes(),
                deadline.max(Instant::now() + Duration::from_millis(250)),
            );
        }
    };
    match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/open") => {
            let Ok(raw_url) = std::str::from_utf8(&req.body) else {
                return write_http_response(conn, 400, b"URL must be valid UTF-8", deadline);
            };
            let url = match validate_open_url(raw_url) {
                Ok(u) => u,
                Err(msg) => return write_http_response(conn, 400, msg.as_bytes(), deadline),
            };
            if !backend.allow_open() {
                return write_http_response(conn, 429, b"rate limit exceeded for host URL opens", deadline);
            }
            match backend.open_url(url) {
                Ok(()) => write_http_response(conn, 200, b"ok\n", deadline),
                Err((code, msg)) => write_http_response(conn, code, msg.as_bytes(), deadline),
            }
        }
        ("POST", "/clipboard") => {
            let Ok(text) = std::str::from_utf8(&req.body) else {
                return write_http_response(conn, 400, b"clipboard content must be valid UTF-8", deadline);
            };
            match backend.set_clipboard(text) {
                Ok(()) => write_http_response(conn, 200, b"ok\n", deadline),
                Err((code, msg)) => write_http_response(conn, code, msg.as_bytes(), deadline),
            }
        }
        ("GET", "/clipboard") => match backend.get_clipboard() {
            Ok(text) => write_http_response(conn, 200, text.as_bytes(), deadline),
            Err((code, msg)) => write_http_response(conn, code, msg.as_bytes(), deadline),
        },
        (_, "/open" | "/clipboard") => write_http_response(conn, 405, b"method not allowed", deadline),
        _ => write_http_response(conn, 404, b"not found", deadline),
    }
}

#[cfg(target_os = "linux")]
fn is_wsl_env() -> bool {
    crate::hostrelay::is_wsl()
        || std::env::var_os("WSL_DISTRO_NAME").is_some()
        || Path::new("/proc/sys/fs/binfmt_misc/WSLInterop").exists()
}

#[cfg(target_os = "linux")]
fn has_cmd(name: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else { return false };
    std::env::split_paths(&paths).any(|dir| dir.join(name).is_file())
}

/// Runs a host command with optional stdin and strict overall timeout (`timeout`)
/// across process exit AND stderr capture, so a grandchild inheriting stderr
/// can never block a bridge permit indefinitely.
fn run_cmd_write_with_timeout(mut cmd: Command, stdin_bytes: Option<&[u8]>, timeout: Duration) -> Result<(), (u16, String)> {
    cmd.stdin(if stdin_bytes.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| (503, format!("host bridge tool unavailable: {e}")))?;
    if let Some(bytes) = stdin_bytes {
        let data = bytes.to_vec();
        if let Some(mut stdin) = child.stdin.take() {
            if std::thread::Builder::new()
                .name("kiri-hb-stdin".into())
                .spawn(move || {
                    let _ = stdin.write_all(&data);
                    let _ = stdin.flush();
                })
                .is_err()
            {
                let _ = child.kill();
                let _ = child.wait();
                return Err((502, "failed to start clipboard writer thread".to_owned()));
            }
        }
    }
    let (err_tx, err_rx) = mpsc::channel();
    if let Some(se) = child.stderr.take() {
        let _ = std::thread::Builder::new().name("kiri-hb-stderr".into()).spawn(move || {
            let mut err = String::new();
            let _ = se.take(1024).read_to_string(&mut err);
            let _ = err_tx.send(err);
        });
    }
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return Ok(());
                }
                let rem = deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(250));
                let err = err_rx.recv_timeout(rem).unwrap_or_default();
                let msg = if err.trim().is_empty() {
                    format!("host command failed ({status})")
                } else {
                    err.trim().to_owned()
                };
                return Err((502, msg));
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err((502, "host command timed out".to_owned()));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err((502, format!("host command wait failed: {e}"))),
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn run_cmd_write(cmd: Command, stdin_bytes: Option<&[u8]>) -> Result<(), (u16, String)> {
    run_cmd_write_with_timeout(cmd, stdin_bytes, CMD_TIMEOUT)
}

/// Runs a host clipboard reader command with strict overall timeout (`timeout`)
/// across process exit AND stdout/stderr pipes, checking `too_big` BEFORE exit
/// status so SIGPIPE from closing the pipe early still yields HTTP 413.
fn run_cmd_read_with_timeout(mut cmd: Command, timeout: Duration) -> Result<String, (u16, String)> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| (503, format!("host clipboard tool unavailable: {e}")))?;
    let stdout = child.stdout.take().ok_or_else(|| (502, "clipboard stdout unavailable".to_owned()))?;
    let (out_tx, out_rx) = mpsc::channel();
    if std::thread::Builder::new()
        .name("kiri-hb-stdout".into())
        .spawn(move || {
            let mut out = Vec::new();
            let mut limited = stdout.take((MAX_BODY_BYTES + 1) as u64);
            let res = limited.read_to_end(&mut out).map(|_| {
                let too_big = out.len() > MAX_BODY_BYTES;
                if too_big {
                    out.truncate(MAX_BODY_BYTES);
                }
                (out, too_big)
            });
            let _ = out_tx.send(res);
        })
        .is_err()
    {
        let _ = child.kill();
        let _ = child.wait();
        return Err((502, "failed to read clipboard".to_owned()));
    }
    let (err_tx, err_rx) = mpsc::channel();
    if let Some(se) = child.stderr.take() {
        let _ = std::thread::Builder::new().name("kiri-hb-stderr".into()).spawn(move || {
            let mut err = String::new();
            let _ = se.take(1024).read_to_string(&mut err);
            let _ = err_tx.send(err);
        });
    }

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err((502, "host clipboard read timed out".to_owned()));
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err((502, format!("host clipboard wait failed: {e}"))),
        }
    };
    let rem = deadline.saturating_duration_since(Instant::now());
    let (bytes, too_big) = out_rx
        .recv_timeout(rem)
        .map_err(|_| (502, "host clipboard read timed out".to_owned()))?
        .map_err(|e| (502, format!("clipboard read failed: {e}")))?;
    // Check oversized payload BEFORE exit status: closing stdout after reading
    // MAX_BODY_BYTES + 1 sends SIGPIPE to the producer, yielding a non-zero exit.
    if too_big {
        return Err((413, "host clipboard exceeds 1 MiB limit".to_owned()));
    }
    if !status.success() {
        let err_rem = deadline.saturating_duration_since(Instant::now()).min(Duration::from_millis(250));
        let err = err_rx.recv_timeout(err_rem).unwrap_or_default();
        let msg = if err.trim().is_empty() {
            format!("host clipboard read failed ({status})")
        } else {
            err.trim().to_owned()
        };
        return Err((502, msg));
    }
    String::from_utf8(bytes).map_err(|_| (502, "host clipboard does not contain valid UTF-8 text".to_owned()))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn run_cmd_read(cmd: Command) -> Result<String, (u16, String)> {
    run_cmd_read_with_timeout(cmd, CMD_TIMEOUT)
}

#[cfg(any(target_os = "linux", test))]
enum ForwardErr {
    Unreachable(String),
    Http(u16, String),
}

#[cfg(target_os = "linux")]
impl ForwardErr {
    fn into_http(self) -> (u16, String) {
        match self {
            Self::Unreachable(msg) => (503, msg),
            Self::Http(code, msg) => (code, msg),
        }
    }
}

/// Forwards a validated HTTP/1.1 host-bridge request to a local Unix socket
/// (used on WSL2 to reach `kiri-win` via `/run/kiri-hostbridge.sock` and on
/// root Linux `kiri.service` to reach a verified unprivileged user desktop
/// session socket).
#[cfg(any(target_os = "linux", test))]
fn forward_http_unix(sock_path: &Path, expected_uid: u32, method: &str, path: &str, body: &[u8]) -> Result<Vec<u8>, ForwardErr> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
    use std::os::unix::net::UnixStream;

    let meta = std::fs::symlink_metadata(sock_path)
        .map_err(|_| ForwardErr::Unreachable("host bridge desktop endpoint is not connected".to_owned()))?;
    if !meta.file_type().is_socket() || meta.uid() != expected_uid || (meta.permissions().mode() & 0o7777) != 0o600 {
        return Err(ForwardErr::Unreachable("host bridge desktop endpoint failed ownership check".to_owned()));
    }
    let mut stream = UnixStream::connect(sock_path)
        .map_err(|_| ForwardErr::Unreachable("host bridge desktop endpoint is not reachable".to_owned()))?;
    #[cfg(target_os = "linux")]
    {
        let mut cred = libc::ucred { pid: 0, uid: u32::MAX, gid: u32::MAX };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: `stream` is a connected AF_UNIX socket descriptor.
        let rc = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&raw mut cred).cast(),
                &raw mut len,
            )
        };
        if rc != 0 || cred.uid != expected_uid {
            return Err(ForwardErr::Unreachable("host bridge desktop endpoint peer credential mismatch".to_owned()));
        }
    }
    let _ = stream.set_read_timeout(Some(REQ_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let req_head = if method == "GET" {
        format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
    } else {
        format!(
            "{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
    };
    stream
        .write_all(req_head.as_bytes())
        .and_then(|()| stream.write_all(body))
        .and_then(|()| stream.flush())
        .map_err(|e| ForwardErr::Http(502, format!("host bridge relay write failed: {e}")))?;
    let _ = stream.shutdown(std::net::Shutdown::Write);

    let mut raw = Vec::new();
    let max_resp = MAX_HEADER_BYTES + 4 + MAX_BODY_BYTES + 1;
    stream
        .take(max_resp as u64)
        .read_to_end(&mut raw)
        .map_err(|e| ForwardErr::Http(502, format!("host bridge relay read failed: {e}")))?;
    let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err(ForwardErr::Http(502, "malformed response from host bridge desktop endpoint".to_owned()));
    };
    let head = std::str::from_utf8(&raw[..pos])
        .map_err(|_| ForwardErr::Http(502, "invalid response headers from host bridge".to_owned()))?;
    let status_line = head.lines().next().unwrap_or("");
    let code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| ForwardErr::Http(502, "invalid HTTP status from host bridge".to_owned()))?;
    let resp_body = &raw[pos + 4..];
    if resp_body.len() > MAX_BODY_BYTES {
        return Err(ForwardErr::Http(413, "host clipboard exceeds 1 MiB limit".to_owned()));
    }
    if code == 200 {
        Ok(resp_body.to_vec())
    } else {
        let msg = String::from_utf8_lossy(resp_body).trim().to_owned();
        Err(ForwardErr::Http(code, if msg.is_empty() { format!("host bridge error ({code})") } else { msg }))
    }
}

/// Verified unprivileged Linux desktop session registered with a root daemon.
#[cfg(any(target_os = "linux", test))]
const MAX_REGISTERED_SESSIONS: usize = 16;

#[cfg(any(target_os = "linux", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct RegisteredSession {
    uid: u32,
    socket: PathBuf,
}

#[cfg(target_os = "linux")]
fn registered_sessions() -> &'static Mutex<Vec<RegisteredSession>> {
    static SESSIONS: OnceLock<Mutex<Vec<RegisteredSession>>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(Vec::new()))
}

#[cfg(any(target_os = "linux", test))]
fn session_registry_add(list: &mut Vec<RegisteredSession>, sess: RegisteredSession) {
    // Preserve existing position when refreshing an already-registered session
    // so periodic refreshes do not flip preferred session order.
    if list.iter().any(|s| s.uid == sess.uid && s.socket == sess.socket) {
        return;
    }
    if list.len() >= MAX_REGISTERED_SESSIONS {
        list.remove(0);
    }
    list.push(sess);
}

#[cfg(any(target_os = "linux", test))]
fn session_registry_remove(list: &mut Vec<RegisteredSession>, uid: u32, socket: &Path) {
    list.retain(|s| !(s.uid == uid && s.socket == socket));
}

#[cfg(any(target_os = "linux", test))]
fn forward_across_sessions(
    registry: &Mutex<Vec<RegisteredSession>>,
    method: &str,
    path: &str,
    body: &[u8],
) -> Result<Vec<u8>, (u16, String)> {
    let snapshot: Vec<RegisteredSession> = registry
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .rev()
        .cloned()
        .collect();
    if snapshot.is_empty() {
        return Err((
            503,
            "no Linux desktop session connected to the host bridge (open Kiri or connect with kiri machine shell)".to_owned(),
        ));
    }
    let mut last_err = None;
    for sess in snapshot {
        match forward_http_unix(&sess.socket, sess.uid, method, path, body) {
            Ok(resp) => return Ok(resp),
            Err(ForwardErr::Unreachable(msg)) => {
                // Prune unreachable, deleted, or SIGKILL'd session sockets and
                // fall through to the next live registered desktop session.
                let mut list = registry.lock().unwrap_or_else(|e| e.into_inner());
                session_registry_remove(&mut list, sess.uid, &sess.socket);
                last_err = Some((503, msg));
            }
            Err(ForwardErr::Http(503, msg)) => {
                // A live session returning HTTP 503 (for example, missing xclip/wl-copy)
                // stays registered; try any remaining session before reporting the 503.
                last_err = Some((503, msg));
            }
            Err(ForwardErr::Http(code, msg)) => return Err((code, msg)),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        (
            503,
            "no Linux desktop session connected to the host bridge (open Kiri or connect with kiri machine shell)".to_owned(),
        )
    }))
}

/// Validates and records an unprivileged Linux desktop user's host-bridge
/// socket (`POST /kiri/host-bridge/register`). Rejects root (`uid == 0`),
/// paths outside `/run/user/<uid>/`, symlinks, and non-exact `0700`/`0600` modes.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn validate_session_socket_in(peer_uid: u32, socket: &Path, expected_prefix: &Path) -> Result<PathBuf, String> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
    if peer_uid == 0 {
        return Err("root cannot register a desktop host-bridge session".to_owned());
    }
    if !socket.is_absolute()
        || socket
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir | std::path::Component::CurDir))
    {
        return Err("session socket path must be a clean absolute path".to_owned());
    }
    let Some(parent) = socket.parent() else {
        return Err("session socket path has no parent directory".to_owned());
    };
    if !parent.starts_with(expected_prefix) {
        return Err(format!("session socket must live under {}", expected_prefix.display()));
    }
    let pmeta = std::fs::symlink_metadata(parent).map_err(|e| format!("session directory unreadable: {e}"))?;
    if !pmeta.file_type().is_dir() || pmeta.uid() != peer_uid || (pmeta.permissions().mode() & 0o7777) != 0o700 {
        return Err("session directory must be owned by caller with 0700 permissions".to_owned());
    }
    let smeta = std::fs::symlink_metadata(socket).map_err(|e| format!("session socket unreadable: {e}"))?;
    if !smeta.file_type().is_socket() || smeta.uid() != peer_uid || (smeta.permissions().mode() & 0o7777) != 0o600 {
        return Err("session socket must be a 0600 Unix socket owned by caller".to_owned());
    }
    Ok(socket.to_path_buf())
}

#[cfg(target_os = "linux")]
pub(crate) fn register_linux_session(peer_uid: u32, raw_path: &str) -> Result<(), String> {
    let expected_prefix = PathBuf::from(format!("/run/user/{peer_uid}"));
    let verified = validate_session_socket_in(peer_uid, Path::new(raw_path), &expected_prefix)?;
    let mut list = registered_sessions().lock().unwrap_or_else(|e| e.into_inner());
    session_registry_add(&mut list, RegisteredSession { uid: peer_uid, socket: verified });
    Ok(())
}

#[cfg(target_os = "linux")]
pub(crate) fn unregister_linux_session(peer_uid: u32, raw_path: &str) {
    let mut list = registered_sessions().lock().unwrap_or_else(|e| e.into_inner());
    session_registry_remove(&mut list, peer_uid, Path::new(raw_path));
}

/// Unprivileged Linux desktop session host-bridge listener started by `kiri ui`
/// and `kiri machine shell` so a root `kiri.service` daemon can open URLs and
/// access the desktop clipboard without ever running desktop tools as root.
///
/// Registration and periodic re-registration run off the caller thread so a
/// cold-starting or restarting `kiri.service` never blocks GTK window startup
/// and automatically heals after daemon restarts.
#[cfg(target_os = "linux")]
pub(crate) struct LinuxSessionBridge {
    socket: PathBuf,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(target_os = "linux")]
impl LinuxSessionBridge {
    pub(crate) fn start() -> Option<Self> {
        use std::os::unix::fs::PermissionsExt;
        use std::os::unix::net::UnixListener;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, AtomicU64};

        // Never run as root, inside WSL, or without a desktop display session.
        // SAFETY: geteuid() cannot fail.
        let uid = unsafe { libc::geteuid() };
        if uid == 0 || is_wsl_env() {
            return None;
        }
        if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return None;
        }
        let runtime_dir = PathBuf::from(format!("/run/user/{uid}"));
        if !runtime_dir.is_dir() {
            return None;
        }
        let dir = runtime_dir.join("kiri");
        if std::fs::create_dir_all(&dir).is_err() {
            return None;
        }
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let sock = dir.join(format!(
            "host-bridge-{}-{}.sock",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_file(&sock);
        let listener = UnixListener::bind(&sock).ok()?;
        if std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600)).is_err() {
            let _ = std::fs::remove_file(&sock);
            return None;
        }
        let _ = listener.set_nonblocking(true);

        let stop = Arc::new(AtomicBool::new(false));
        let stop_reg = stop.clone();
        let sock_reg = sock.clone();
        let _ = std::thread::Builder::new().name("kiri-session-bridge-reg".into()).spawn(move || {
            let body = serde_json::json!({"socket": sock_reg.to_string_lossy()});
            // Register immediately (non-blocking for GTK startup) and refresh
            // periodically using X-Kiri-Background so idle sleep and idle
            // BuildKit pausing on Linux are never reset by the heartbeat.
            while !stop_reg.load(Ordering::Acquire) {
                let _ = crate::client::request_background("POST", "/kiri/host-bridge/register", Some(&body));
                for _ in 0..50 {
                    if stop_reg.load(Ordering::Acquire) {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        });

        let stop_bg = stop.clone();
        let _ = std::thread::Builder::new().name("kiri-session-bridge".into()).spawn(move || {
            while !stop_bg.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let mut cred = libc::ucred { pid: 0, uid: u32::MAX, gid: u32::MAX };
                        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
                        // SAFETY: `stream` is an open AF_UNIX socket descriptor.
                        let rc = unsafe {
                            libc::getsockopt(
                                stream.as_raw_fd(),
                                libc::SOL_SOCKET,
                                libc::SO_PEERCRED,
                                (&raw mut cred).cast(),
                                &raw mut len,
                            )
                        };
                        if rc != 0 || (cred.uid != 0 && cred.uid != uid) {
                            let _ = stream.shutdown(std::net::Shutdown::Both);
                            continue;
                        }
                        let Some(permit) = Permit::try_acquire() else {
                            let _ = stream.shutdown(std::net::Shutdown::Both);
                            continue;
                        };
                        let _ = std::thread::Builder::new().name("kiri-session-bridge-req".into()).spawn(move || {
                            let _permit = permit;
                            let _ = set_timeouts(stream.as_raw_fd(), IO_TIMEOUT);
                            let mut backend = LinuxDesktopLocalBackend;
                            let _ = handle_connection_with_deadline(&mut stream, &mut backend, Instant::now() + REQ_TIMEOUT);
                        });
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    Err(_) => break,
                }
            }
        });

        Some(Self { socket: sock, stop })
    }
}

#[cfg(target_os = "linux")]
impl Drop for LinuxSessionBridge {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let body = serde_json::json!({"socket": self.socket.to_string_lossy()});
        let _ = crate::client::request_background("DELETE", "/kiri/host-bridge/register", Some(&body));
        let _ = std::fs::remove_file(&self.socket);
    }
}

#[cfg(target_os = "macos")]
fn host_open_url(url: &str) -> Result<(), (u16, String)> {
    let mut cmd = Command::new("/usr/bin/open");
    cmd.arg(url);
    run_cmd_write(cmd, None)
}

#[cfg(target_os = "macos")]
fn host_set_clipboard(text: &str) -> Result<(), (u16, String)> {
    // launchd daemons have no LANG/LC_* locale, and shells may set LC_ALL=C;
    // force UTF-8 so non-ASCII text is never mangled into MacRoman by pbcopy.
    let mut cmd = Command::new("/usr/bin/pbcopy");
    cmd.env_remove("LC_ALL").env("LC_CTYPE", "UTF-8");
    run_cmd_write(cmd, Some(text.as_bytes()))
}

#[cfg(target_os = "macos")]
fn host_get_clipboard() -> Result<String, (u16, String)> {
    let mut cmd = Command::new("/usr/bin/pbpaste");
    cmd.env_remove("LC_ALL").env("LC_CTYPE", "UTF-8");
    run_cmd_read(cmd)
}

#[cfg(target_os = "linux")]
struct LinuxDesktopLocalBackend;

#[cfg(target_os = "linux")]
impl BridgeBackend for LinuxDesktopLocalBackend {
    fn allow_open(&mut self) -> bool {
        open_limiter()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .try_take(Instant::now())
    }

    fn open_url(&mut self, url: &str) -> Result<(), (u16, String)> {
        linux_desktop_open_url(url)
    }

    fn set_clipboard(&mut self, text: &str) -> Result<(), (u16, String)> {
        linux_desktop_set_clipboard(text)
    }

    fn get_clipboard(&mut self) -> Result<String, (u16, String)> {
        linux_desktop_get_clipboard()
    }
}

#[cfg(target_os = "linux")]
fn linux_desktop_open_url(url: &str) -> Result<(), (u16, String)> {
    // Safety invariant: never spawn a browser or xdg-open as root.
    if unsafe { libc::geteuid() } == 0 {
        return Err((503, "refusing to open browser as root".to_owned()));
    }
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return Err((503, "no desktop display session available to open URLs".to_owned()));
    }
    // Detach stdio (matching share.rs) so foreground xdg-open implementations do
    // not hit a 5 s timeout or leave the browser holding a closed pipe.
    let mut child = Command::new("xdg-open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| (503, format!("xdg-open unavailable: {e}")))?;
    // Briefly check for immediate failure (e.g. missing helper or bad display);
    // otherwise reap asynchronously so foreground openers succeed cleanly.
    let probe_end = Instant::now() + Duration::from_millis(120);
    while Instant::now() < probe_end {
        match child.try_wait() {
            Ok(Some(st)) if st.success() => return Ok(()),
            Ok(Some(st)) => return Err((502, format!("xdg-open failed ({st})"))),
            Ok(None) => std::thread::sleep(Duration::from_millis(15)),
            Err(e) => return Err((502, format!("xdg-open wait failed: {e}"))),
        }
    }
    let _ = std::thread::Builder::new().name("kiri-hb-reap".into()).spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(target_os = "linux")]
fn linux_desktop_set_clipboard(text: &str) -> Result<(), (u16, String)> {
    if unsafe { libc::geteuid() } == 0 {
        return Err((503, "refusing to access desktop clipboard as root".to_owned()));
    }
    if std::env::var_os("WAYLAND_DISPLAY").is_some() && has_cmd("wl-copy") {
        return run_cmd_write(Command::new("wl-copy"), Some(text.as_bytes()));
    }
    if std::env::var_os("DISPLAY").is_some() {
        if has_cmd("xclip") {
            let mut cmd = Command::new("xclip");
            cmd.args(["-selection", "clipboard"]);
            return run_cmd_write(cmd, Some(text.as_bytes()));
        }
        if has_cmd("xsel") {
            let mut cmd = Command::new("xsel");
            cmd.args(["--clipboard", "--input"]);
            return run_cmd_write(cmd, Some(text.as_bytes()));
        }
    }
    Err((503, "no Linux clipboard utility (wl-copy, xclip, or xsel) or display session available".to_owned()))
}

#[cfg(target_os = "linux")]
fn linux_desktop_get_clipboard() -> Result<String, (u16, String)> {
    if unsafe { libc::geteuid() } == 0 {
        return Err((503, "refusing to access desktop clipboard as root".to_owned()));
    }
    if std::env::var_os("WAYLAND_DISPLAY").is_some() && has_cmd("wl-paste") {
        let mut cmd = Command::new("wl-paste");
        cmd.arg("--no-newline");
        return run_cmd_read(cmd);
    }
    if std::env::var_os("DISPLAY").is_some() {
        if has_cmd("xclip") {
            let mut cmd = Command::new("xclip");
            cmd.args(["-selection", "clipboard", "-o"]);
            return run_cmd_read(cmd);
        }
        if has_cmd("xsel") {
            let mut cmd = Command::new("xsel");
            cmd.args(["--clipboard", "--output"]);
            return run_cmd_read(cmd);
        }
    }
    Err((503, "no Linux clipboard utility (wl-paste, xclip, or xsel) or display session available".to_owned()))
}

#[cfg(target_os = "linux")]
fn linux_forward_session(method: &str, path: &str, body: &[u8]) -> Result<Vec<u8>, (u16, String)> {
    forward_across_sessions(registered_sessions(), method, path, body)
}

#[cfg(target_os = "linux")]
fn host_open_url(url: &str) -> Result<(), (u16, String)> {
    if is_wsl_env() {
        let sock = Path::new(crate::hostrelay::HOST_BRIDGE_RELAY_SOCK);
        forward_http_unix(sock, 0, "POST", "/open", url.as_bytes())
            .map(|_| ())
            .map_err(ForwardErr::into_http)
    } else if unsafe { libc::geteuid() } != 0
        && (std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some())
    {
        linux_desktop_open_url(url)
    } else {
        linux_forward_session("POST", "/open", url.as_bytes()).map(|_| ())
    }
}

#[cfg(target_os = "linux")]
fn host_set_clipboard(text: &str) -> Result<(), (u16, String)> {
    if is_wsl_env() {
        let sock = Path::new(crate::hostrelay::HOST_BRIDGE_RELAY_SOCK);
        forward_http_unix(sock, 0, "POST", "/clipboard", text.as_bytes())
            .map(|_| ())
            .map_err(ForwardErr::into_http)
    } else if unsafe { libc::geteuid() } != 0
        && (std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some())
    {
        linux_desktop_set_clipboard(text)
    } else {
        linux_forward_session("POST", "/clipboard", text.as_bytes()).map(|_| ())
    }
}

#[cfg(target_os = "linux")]
fn host_get_clipboard() -> Result<String, (u16, String)> {
    let bytes = if is_wsl_env() {
        let sock = Path::new(crate::hostrelay::HOST_BRIDGE_RELAY_SOCK);
        forward_http_unix(sock, 0, "GET", "/clipboard", &[]).map_err(ForwardErr::into_http)?
    } else if unsafe { libc::geteuid() } != 0
        && (std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some())
    {
        return linux_desktop_get_clipboard();
    } else {
        linux_forward_session("GET", "/clipboard", &[])?
    };
    String::from_utf8(bytes).map_err(|_| (502, "host clipboard does not contain valid UTF-8 text".to_owned()))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn host_open_url(_url: &str) -> Result<(), (u16, String)> {
    Err((503, "host bridge is not supported on this platform".to_owned()))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn host_set_clipboard(_text: &str) -> Result<(), (u16, String)> {
    Err((503, "host bridge is not supported on this platform".to_owned()))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn host_get_clipboard() -> Result<String, (u16, String)> {
    Err((503, "host bridge is not supported on this platform".to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};

    struct MockBackend {
        opened: Vec<String>,
        clipboard: String,
        limiter: RateLimiter,
        now: Instant,
    }

    impl MockBackend {
        fn new() -> Self {
            let now = Instant::now();
            Self {
                opened: Vec::new(),
                clipboard: String::new(),
                limiter: RateLimiter::new(now),
                now,
            }
        }
    }

    impl BridgeBackend for MockBackend {
        fn allow_open(&mut self) -> bool {
            self.limiter.try_take(self.now)
        }
        fn open_url(&mut self, url: &str) -> Result<(), (u16, String)> {
            self.opened.push(url.to_owned());
            Ok(())
        }
        fn set_clipboard(&mut self, text: &str) -> Result<(), (u16, String)> {
            self.clipboard = text.to_owned();
            Ok(())
        }
        fn get_clipboard(&mut self) -> Result<String, (u16, String)> {
            Ok(self.clipboard.clone())
        }
    }

    fn round_trip(backend: &mut MockBackend, raw_req: &[u8]) -> String {
        let (mut client, mut server) = UnixStream::pair().unwrap();
        let req_bytes = raw_req.to_vec();
        let writer = std::thread::spawn(move || {
            let _ = client.write_all(&req_bytes);
            let _ = client.shutdown(std::net::Shutdown::Write);
            let mut resp = String::new();
            let _ = client.read_to_string(&mut resp);
            resp
        });
        handle_connection_with_deadline(&mut server, backend, Instant::now() + REQ_TIMEOUT).unwrap();
        drop(server);
        writer.join().unwrap()
    }

    #[test]
    fn host_bridge_validates_urls_rate_limits_and_handles_clipboard_http() {
        // Valid http/https URLs (including OAuth query params, ports, and IPv6).
        for ok_url in [
            "https://github.com/login/device?user_code=ABCD-1234&next=%2Fhome#top",
            "http://localhost:3000/callback?code=xyz",
            "http://[::1]:8080/health",
            "HTTPS://Example.COM/path",
        ] {
            assert!(validate_open_url(ok_url).is_ok(), "must accept valid URL: {ok_url}");
        }
        // Reject dangerous schemes, userinfo, empty hosts, control chars, whitespace, and oversized URLs.
        let too_long = format!("https://example.com/{}", "a".repeat(MAX_URL_BYTES));
        for bad_url in [
            "",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "ssh://evil.example/cmd",
            "smb://10.0.0.1/share",
            "ms-msdt:/id",
            "https://",
            "https:///etc/passwd",
            "https://:8080/x",
            "https://-evil.com/",
            "https://trusted.com@evil.com/path",
            "http://[1234]/",
            "http://example.test:65536/",
            "http://example.test:0/",
            "https://example.com/a b",
            "https://example.com/a\nb",
            "https://example.com/a\"b",
            "https://[::1]/a`id`",
            too_long.as_str(),
        ] {
            assert!(validate_open_url(bad_url).is_err(), "must reject unsafe URL: {bad_url:?}");
        }

        let mut backend = MockBackend::new();

        // POST /clipboard + GET /clipboard round-trip with UTF-8 content.
        let msg = "hello kiri caf\u{00e9} \u{2713}\nline 2";
        let set_req = format!(
            "POST /clipboard HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{}",
            msg.len(),
            msg
        );
        let r1 = round_trip(&mut backend, set_req.as_bytes());
        assert!(r1.starts_with("HTTP/1.1 200 OK\r\n"), "{r1}");
        assert_eq!(backend.clipboard, msg);

        let r2 = round_trip(&mut backend, b"GET /clipboard HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(r2.starts_with("HTTP/1.1 200 OK\r\n"), "{r2}");
        assert!(r2.ends_with(&format!("\r\n\r\n{msg}")), "{r2}");

        // POST without Content-Length must return 411 Length Required (never silently clear clipboard).
        let r411 = round_trip(&mut backend, b"POST /clipboard HTTP/1.1\r\nHost: localhost\r\n\r\n");
        assert!(r411.starts_with("HTTP/1.1 411 Length Required\r\n"), "{r411}");
        assert_eq!(backend.clipboard, msg);

        // POST /open enforces rate-limit burst (5 opens allowed, 6th gets 429, refills after 2s).
        let open_url = "https://example.com/auth";
        let open_req = format!(
            "POST /open HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{}",
            open_url.len(),
            open_url
        );
        for i in 0..OPEN_BURST {
            let r = round_trip(&mut backend, open_req.as_bytes());
            assert!(r.starts_with("HTTP/1.1 200 OK\r\n"), "open #{i}: {r}");
        }
        let r_limited = round_trip(&mut backend, open_req.as_bytes());
        assert!(r_limited.starts_with("HTTP/1.1 429 Too Many Requests\r\n"), "{r_limited}");
        backend.now += OPEN_REFILL;
        let r_after_refill = round_trip(&mut backend, open_req.as_bytes());
        assert!(r_after_refill.starts_with("HTTP/1.1 200 OK\r\n"), "{r_after_refill}");
        assert_eq!(backend.opened.len(), (OPEN_BURST + 1) as usize);

        // Rejects unsafe schemes, oversized headers (>8 KiB), oversized body, duplicate Content-Length, chunked, and bad routes/methods.
        let bad_scheme = "POST /open HTTP/1.1\r\nContent-Length: 17\r\n\r\nfile:///etc/hosts";
        assert!(round_trip(&mut backend, bad_scheme.as_bytes()).starts_with("HTTP/1.1 400 "));
        let big_hdr = format!("GET /clipboard HTTP/1.1\r\nX-Pad: {}\r\n\r\n", "a".repeat(MAX_HEADER_BYTES));
        assert!(round_trip(&mut backend, big_hdr.as_bytes()).starts_with("HTTP/1.1 431 "));
        let too_big = format!("POST /clipboard HTTP/1.1\r\nContent-Length: {}\r\n\r\n", MAX_BODY_BYTES + 1);
        assert!(round_trip(&mut backend, too_big.as_bytes()).starts_with("HTTP/1.1 413 "));
        let dup_cl = b"POST /open HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 1\r\n\r\nx";
        assert!(round_trip(&mut backend, dup_cl).starts_with("HTTP/1.1 400 "));
        let chunked = b"POST /open HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n";
        assert!(round_trip(&mut backend, chunked).starts_with("HTTP/1.1 501 "));
        assert!(round_trip(&mut backend, b"DELETE /open HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 405 "));
        assert!(round_trip(&mut backend, b"GET /exec HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 404 "));

        // Slow-drip client cannot hold a connection past its overall request deadline.
        let (mut slow_c, mut slow_s) = UnixStream::pair().unwrap();
        let t0 = Instant::now();
        let drip = std::thread::spawn(move || {
            for _ in 0..8 {
                if slow_c.write_all(b"G").is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(80));
            }
            let mut resp = String::new();
            let _ = slow_c.read_to_string(&mut resp);
            resp
        });
        handle_connection_with_deadline(&mut slow_s, &mut backend, Instant::now() + Duration::from_millis(250)).unwrap();
        drop(slow_s);
        let slow_resp = drip.join().unwrap();
        assert!(slow_resp.starts_with("HTTP/1.1 408 Request Timeout\r\n"), "{slow_resp}");
        assert!(t0.elapsed() < Duration::from_secs(2), "slow-drip exceeded deadline: {:?}", t0.elapsed());

        // Oversized clipboard producer (>1 MiB, exiting via SIGPIPE) must still return HTTP 413.
        let mut big_cmd = Command::new("/bin/sh");
        big_cmd.args(["-c", "dd if=/dev/zero bs=65536 count=32 2>/dev/null | tr '\\0' 'a'"]);
        let err = run_cmd_read_with_timeout(big_cmd, Duration::from_secs(3)).unwrap_err();
        assert_eq!(err.0, 413, "oversized clipboard must return 413, got: {err:?}");

        // Grandchild inheriting stdout/stderr must NOT block past the command deadline.
        let t_gc = Instant::now();
        let mut gc_cmd = Command::new("/bin/sh");
        gc_cmd.args(["-c", "(sleep 10) & exit 0"]);
        let gc_err = run_cmd_read_with_timeout(gc_cmd, Duration::from_millis(350)).unwrap_err();
        assert_eq!(gc_err.0, 502, "{gc_err:?}");
        assert!(t_gc.elapsed() < Duration::from_secs(2), "grandchild blocked reader past deadline: {:?}", t_gc.elapsed());

        // Session socket validation (exact 0700 dir + 0600 socket) & multi-session fallback/pruning.
        let uid = unsafe { libc::geteuid() };
        let base = PathBuf::from(format!("/tmp/kiri-hb-sess-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let udir = base.join("kiri");
        std::fs::create_dir_all(&udir).unwrap();
        std::fs::set_permissions(&udir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let sock_ui = udir.join("ui.sock");
        let listener_ui = UnixListener::bind(&sock_ui).unwrap();
        std::fs::set_permissions(&sock_ui, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(validate_session_socket_in(0, &sock_ui, &base).is_err(), "root must be rejected");
        if uid != 0 {
            assert!(validate_session_socket_in(uid, &sock_ui, &base).is_ok());
            assert!(validate_session_socket_in(uid, &sock_ui, Path::new("/run/user/99999")).is_err());
            // Reject non-exact modes: 0700 socket or 0500 directory.
            std::fs::set_permissions(&sock_ui, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert!(validate_session_socket_in(uid, &sock_ui, &base).is_err(), "0700 socket must be rejected");
            std::fs::set_permissions(&sock_ui, std::fs::Permissions::from_mode(0o600)).unwrap();
            std::fs::set_permissions(&udir, std::fs::Permissions::from_mode(0o500)).unwrap();
            assert!(validate_session_socket_in(uid, &sock_ui, &base).is_err(), "0500 dir must be rejected");
            std::fs::set_permissions(&udir, std::fs::Permissions::from_mode(0o700)).unwrap();
        }

        // Multi-session test: GTK window (ui) + shell; shell unregisters cleanly -> GTK stays live.
        // Refreshing an existing session preserves ordering (never ping-pongs priority).
        // Plus SIGKILL'd stale socket file on disk -> pruned on ECONNREFUSED and falls back to GTK.
        // Plus a live session returning HTTP 503 (e.g. missing clipboard tool) must NOT be pruned!
        let sock_dead = udir.join("dead-shell.sock");
        let dead_listener = UnixListener::bind(&sock_dead).unwrap();
        std::fs::set_permissions(&sock_dead, std::fs::Permissions::from_mode(0o600)).unwrap();
        drop(dead_listener); // Socket file remains on disk, simulating SIGKILL.

        let registry = Mutex::new(Vec::new());
        {
            let mut list = registry.lock().unwrap();
            session_registry_add(&mut list, RegisteredSession { uid, socket: sock_ui.clone() });
            session_registry_add(&mut list, RegisteredSession { uid, socket: udir.join("shell.sock") });
            session_registry_add(&mut list, RegisteredSession { uid, socket: sock_ui.clone() });
            assert_eq!(list[0].socket, sock_ui, "refreshing an existing session must keep its position");
            session_registry_remove(&mut list, uid, &udir.join("shell.sock"));
            assert_eq!(list.len(), 1, "removing shell session must keep GTK UI session registered");
            session_registry_add(&mut list, RegisteredSession { uid, socket: sock_dead.clone() });
            assert_eq!(list.len(), 2);
        }
        let srv = std::thread::spawn(move || {
            // Request 1: returns 200 clipboard text (drop stream so client sees EOF).
            {
                let (mut s, _) = listener_ui.accept().unwrap();
                let mut b = MockBackend::new();
                b.clipboard = "from-ui-session".to_owned();
                handle_connection_with_deadline(&mut s, &mut b, Instant::now() + Duration::from_secs(3)).unwrap();
            }
            // Request 2: live session returns application HTTP 503 (e.g. missing xclip).
            {
                let (mut s2, _) = listener_ui.accept().unwrap();
                let mut tmp = [0u8; 256];
                let _ = s2.read(&mut tmp);
                let _ = s2.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 10\r\n\r\nno xclip\r\n");
            }
        });
        let fwd = forward_across_sessions(&registry, "GET", "/clipboard", &[]).unwrap();
        assert_eq!(fwd, b"from-ui-session");
        assert_eq!(registry.lock().unwrap().len(), 1, "dead SIGKILL socket must be pruned");
        let app_503 = forward_across_sessions(&registry, "GET", "/clipboard", &[]).unwrap_err();
        assert_eq!(app_503.0, 503);
        assert_eq!(registry.lock().unwrap().len(), 1, "live session returning HTTP 503 must NOT be pruned");
        srv.join().unwrap();
        let _ = std::fs::remove_dir_all(&base);
    }
}
