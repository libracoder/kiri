//! The window and `kiri` subcommands talk to `kiri daemon` the way the docker CLI does: HTTP over
//! the daemon's unix socket (or `\\.\pipe\kiri` on Windows). One short connection per request,
//! and one long-lived one for `/events`.

// Parts of this serve only the Mac (the window, boot timings).
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

#[cfg(any(unix, test))]
use std::ffi::OsStr;
use std::io::{self, BufRead, BufReader, Read, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(any(unix, test))]
use std::path::Component;
use std::path::PathBuf;
#[cfg(any(unix, test))]
use std::path::Path;
#[cfg(unix)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;

#[cfg(windows)]
pub const DEFAULT_PIPE: &str = r"\\.\pipe\kiri";

/// The Windows named pipe `kiri-win` serves the Docker API on.
#[cfg(windows)]
pub fn pipe() -> String {
    std::env::var("KIRI_PIPE")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_PIPE.to_owned())
}

#[cfg(all(unix, test))]
static TEST_SOCKET: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

#[cfg(all(unix, test))]
pub(crate) fn set_test_socket(sock: Option<PathBuf>) {
    *TEST_SOCKET.lock().unwrap_or_else(|e| e.into_inner()) = sock;
}

#[cfg(unix)]
pub fn socket() -> io::Result<PathBuf> {
    #[cfg(test)]
    if let Some(p) = TEST_SOCKET.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        return Ok(p);
    }
    let kiri_socket = std::env::var_os("KIRI_SOCKET");
    let home = std::env::var_os("HOME");
    #[cfg(target_os = "linux")]
    {
        let wsl_distro = std::env::var_os("WSL_DISTRO_NAME");
        let wsl_sockets_dir = PathBuf::from(crate::daemon::binds::wsl_kiri_dir()).join("sockets");
        socket_for(
            kiri_socket.as_deref(),
            Some(Path::new(SERVICE_SOCKET)),
            wsl_distro.as_deref(),
            Some(wsl_sockets_dir.as_path()),
            &[Path::new("/var/run/docker.sock"), Path::new("/run/docker.sock")],
            home.as_deref(),
        )
    }
    #[cfg(not(target_os = "linux"))]
    {
        socket_for(kiri_socket.as_deref(), None, None, None, &[], home.as_deref())
    }
}

#[cfg(any(unix, test))]
fn safe_wsl_distro(name: &str) -> bool {
    #[cfg(unix)]
    {
        crate::daemon::binds::valid_distro_name(name) && !name.contains("..")
    }
    #[cfg(not(unix))]
    {
        !name.is_empty()
            && !name.contains("..")
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    }
}

#[cfg(any(unix, test))]
fn is_wsl_socket_path(target: &Path, wsl_sockets_dir: &Path) -> bool {
    let Ok(rel) = target.strip_prefix(wsl_sockets_dir) else {
        return false;
    };
    let mut comps = rel.components();
    match (comps.next(), comps.next(), comps.next()) {
        (Some(Component::Normal(distro)), Some(Component::Normal(file)), None) => {
            distro.to_str().is_some_and(safe_wsl_distro) && file == "docker.sock"
        }
        _ => false,
    }
}

/// Whether a socket path is present on disk, treating `EACCES` on a parent
/// directory (such as a `0750` WSL integration socket directory) as present so
/// `check_alive` surfaces a clear permission-denied error instead of falling
/// back to a missing home socket.
#[cfg(any(unix, test))]
fn socket_present(path: &Path) -> bool {
    match std::fs::metadata(path) {
        Ok(_) => true,
        Err(e) => e.kind() == io::ErrorKind::PermissionDenied,
    }
}

#[cfg(any(unix, test))]
fn socket_for(
    kiri_socket: Option<&OsStr>,
    service_socket: Option<&Path>,
    wsl_distro: Option<&OsStr>,
    wsl_sockets_dir: Option<&Path>,
    docker_sock_links: &[&Path],
    home: Option<&OsStr>,
) -> io::Result<PathBuf> {
    if let Some(s) = kiri_socket {
        return Ok(PathBuf::from(s));
    }
    // Linux: the engine is the `kiri` system service (contrib/linux/kiri.service)
    // or a root-run `sudo kiri daemon` at `/run/kiri/docker.sock`.
    if let Some(service) = service_socket
        && socket_present(service)
    {
        return Ok(service.to_path_buf());
    }
    // WSL 2 integration: Kiri for Windows exposes per-distro sockets under
    // `/mnt/wsl/kiri/sockets/<distro>/docker.sock` and symlinks
    // `/var/run/docker.sock` to them.
    if let Some(wsl_dir) = wsl_sockets_dir {
        if let Some(distro) = wsl_distro.and_then(|d| d.to_str()).filter(|d| safe_wsl_distro(d)) {
            let candidate = wsl_dir.join(distro).join("docker.sock");
            if socket_present(&candidate) {
                return Ok(candidate);
            }
        }
        for link in docker_sock_links {
            if let Ok(target) = std::fs::read_link(link)
                && is_wsl_socket_path(&target, wsl_dir)
                && socket_present(&target)
            {
                return Ok(target);
            }
        }
    }
    let home = home.map(PathBuf::from).ok_or_else(|| io::Error::other("HOME is not set"))?;
    Ok(home.join(crate::flavor::STATE.get()).join("run/docker.sock"))
}

/// Where the Linux service's engine listens, for members of the `kiri` group.
#[cfg(target_os = "linux")]
pub const SERVICE_SOCKET: &str = "/run/kiri/docker.sock";

/// An answer: status and body.
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

impl Response {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    /// The daemon's `{"message": …}` on failure, the body as text, or `HTTP <status>`.
    pub fn error(&self) -> String {
        let json = self.json();
        if let Some(msg) = json["message"].as_str() {
            if !msg.trim().is_empty() {
                return msg.to_owned();
            }
            return format!("HTTP {}", self.status);
        }
        let text = String::from_utf8_lossy(&self.body);
        if !text.trim().is_empty() {
            return text.into_owned();
        }
        format!("HTTP {}", self.status)
    }

    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

#[cfg(unix)]
fn op_header() -> String {
    crate::diag::op_header()
}

#[cfg(windows)]
fn op_header() -> String {
    String::new()
}

#[cfg(unix)]
fn connect_to(sock: &Path, timeout: Option<Duration>) -> io::Result<UnixStream> {
    let s = UnixStream::connect(sock)?;
    s.set_read_timeout(timeout)?;
    Ok(s)
}

#[cfg(unix)]
fn connect(timeout: Option<Duration>) -> io::Result<UnixStream> {
    connect_to(&socket()?, timeout)
}

#[cfg(windows)]
struct WinPipe(std::fs::File);

#[cfg(windows)]
impl WinPipe {
    fn open(name: &str) -> io::Result<Self> {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        const ERROR_PIPE_BUSY: i32 = 231;
        const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;
        const PIPE_READMODE_MESSAGE: u32 = 0x0000_0002;
        unsafe extern "system" {
            fn SetNamedPipeHandleState(
                hNamedPipe: *mut core::ffi::c_void,
                lpMode: *const u32,
                lpMaxCollectionCount: *const u32,
                lpCollectDataTimeout: *const u32,
            ) -> i32;
        }
        for _ in 0..20 {
            match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .security_qos_flags(SECURITY_IDENTIFICATION)
                .open(name)
            {
                Ok(file) => {
                    // `kiri-win` serves `\\.\pipe\kiri` in message mode and ends
                    // unframed HTTP responses with a 0-byte message.
                    let mode = PIPE_READMODE_MESSAGE;
                    // SAFETY: `file` owns a valid handle for the duration of the call.
                    unsafe {
                        SetNamedPipeHandleState(
                            file.as_raw_handle(),
                            &mode,
                            std::ptr::null(),
                            std::ptr::null(),
                        );
                    }
                    return Ok(Self(file));
                }
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(io::ErrorKind::TimedOut, format!("pipe {name} stayed busy")))
    }
}

#[cfg(windows)]
impl Read for WinPipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        const ERROR_BROKEN_PIPE: i32 = 109;
        const ERROR_PIPE_NOT_CONNECTED: i32 = 233;
        const ERROR_MORE_DATA: i32 = 234;
        match self.0.read(buf) {
            Ok(n) => Ok(n),
            Err(e) if e.raw_os_error() == Some(ERROR_MORE_DATA) => Ok(buf.len()),
            Err(e) if matches!(e.raw_os_error(), Some(ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED)) => Ok(0),
            Err(e) => Err(e),
        }
    }
}

#[cfg(windows)]
impl Write for WinPipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

fn head(r: &mut impl BufRead) -> io::Result<(u16, Option<usize>, bool)> {
    let mut line = String::new();
    r.read_line(&mut line)?;
    let status = line.split_whitespace().nth(1).and_then(|s| s.parse().ok()).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "bad status line"))?;
    let (mut len, mut chunked) = (None, false);
    loop {
        line.clear();
        if r.read_line(&mut line)? == 0 {
            break;
        }
        let l = line.trim_end();
        if l.is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            match k.to_ascii_lowercase().as_str() {
                "content-length" => len = v.trim().parse().ok(),
                "transfer-encoding" => chunked = v.trim().eq_ignore_ascii_case("chunked"),
                _ => {}
            }
        }
    }
    Ok((status, len, chunked))
}

/// Reads a chunked HTTP body up to `max` bytes without allocating the declared
/// chunk length or an unbounded chunk-size header line up front.
fn read_chunked_capped(r: &mut impl BufRead, max: usize) -> Vec<u8> {
    const MAX_CHUNK_LINE: u64 = 128;
    let mut out = Vec::new();
    let mut line = String::new();
    while out.len() < max {
        line.clear();
        let Ok(n_read) = r.take(MAX_CHUNK_LINE).read_line(&mut line) else { break };
        if n_read == 0 || !line.ends_with('\n') {
            break;
        }
        let Ok(mut n) = usize::from_str_radix(line.trim().split(';').next().unwrap_or(""), 16) else { break };
        if n == 0 {
            break;
        }
        let take = n.min(max - out.len());
        let before = out.len();
        if r.take(take as u64).read_to_end(&mut out).is_err() {
            break;
        }
        let got = out.len() - before;
        n = n.saturating_sub(got);
        if out.len() >= max {
            break;
        }
        // Discard any unread remainder of this chunk plus its trailing CRLF.
        if n > 0 && io::copy(&mut r.take(n as u64), &mut io::sink()).is_err() {
            break;
        }
        let mut crlf = [0u8; 2];
        if r.read_exact(&mut crlf).is_err() {
            break;
        }
    }
    out
}
/// Reads one chunk of a chunked body; `None` at the end.
fn chunk(r: &mut impl BufRead) -> io::Result<Option<Vec<u8>>> {
    let mut line = String::new();
    if r.read_line(&mut line)? == 0 {
        return Ok(None);
    }
    let n = usize::from_str_radix(line.trim().split(';').next().unwrap_or(""), 16).map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad chunk"))?;
    if n == 0 {
        return Ok(None);
    }
    let mut buf = vec![0; n + 2];
    r.read_exact(&mut buf)?;
    buf.truncate(n);
    Ok(Some(buf))
}

/// One request; the whole body is read, chunked or not.
pub fn request(method: &str, path: &str, body: Option<&Value>) -> io::Result<Response> {
    send(method, path, body, "")
}

/// [`request`], waiting up to `timeout` for the answer rather than two
/// minutes: for a call the engine only answers once a download is in.
pub fn request_within(method: &str, path: &str, body: Option<&Value>, timeout: Duration) -> io::Result<Response> {
    #[cfg(unix)]
    return send_on(connect_to(&socket()?, Some(timeout))?, method, path, body, "");
    // A pipe read has no limit of its own.
    #[cfg(windows)]
    {
        let _ = timeout;
        send(method, path, body, "")
    }
}

/// A GET the window makes on its own (status, lists): it doesn't count as
/// use, so it never keeps an idle VM awake.
pub fn get_background(path: &str) -> io::Result<Value> {
    let r = request_background("GET", path, None)?;
    if !r.ok() {
        return Err(io::Error::other(r.error()));
    }
    Ok(r.json())
}

/// A request the window makes on its own: doesn't count as use or keep an idle VM awake.
pub fn request_background(method: &str, path: &str, body: Option<&Value>) -> io::Result<Response> {
    send(method, path, body, "X-Kiri-Background: 1\r\n")
}

#[cfg(unix)]
fn send(method: &str, path: &str, body: Option<&Value>, extra: &str) -> io::Result<Response> {
    send_to(&socket()?, method, path, body, extra)
}

#[cfg(unix)]
pub(crate) fn request_to(sock: &Path, method: &str, path: &str, body: Option<&Value>) -> io::Result<Response> {
    send_to(sock, method, path, body, "")
}

#[cfg(unix)]
fn send_to(sock: &Path, method: &str, path: &str, body: Option<&Value>, extra: &str) -> io::Result<Response> {
    send_on(connect_to(sock, Some(Duration::from_secs(120)))?, method, path, body, extra)
}

fn line_safe(s: &str, what: &str) -> io::Result<()> {
    if s.bytes().any(|b| matches!(b, b'\r' | b'\n' | b'\0')) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid {what} in daemon request"),
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn send_on(mut s: UnixStream, method: &str, path: &str, body: Option<&Value>, extra: &str) -> io::Result<Response> {
    line_safe(method, "method")?;
    line_safe(path, "path")?;
    let payload = body.map(Value::to_string).unwrap_or_default();
    // The window's action this is part of, for the engine's log lines.
    let op = op_header();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: kiri\r\nConnection: close\r\n{extra}{op}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
        payload.len()
    );
    s.write_all(req.as_bytes())?;
    answer(s)
}

#[cfg(windows)]
fn send(method: &str, path: &str, body: Option<&Value>, extra: &str) -> io::Result<Response> {
    send_to_pipe(&pipe(), method, path, body, extra)
}

#[cfg(windows)]
fn send_to_pipe(name: &str, method: &str, path: &str, body: Option<&Value>, extra: &str) -> io::Result<Response> {
    line_safe(method, "method")?;
    line_safe(path, "path")?;
    let mut s = WinPipe::open(name)?;
    let payload = body.map(Value::to_string).unwrap_or_default();
    let op = op_header();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: kiri\r\nConnection: close\r\n{extra}{op}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
        payload.len()
    );
    s.write_all(req.as_bytes())?;
    s.flush()?;
    answer(s)
}

/// The answer to a request just sent; the whole body is read, chunked or not.
fn answer(s: impl Read) -> io::Result<Response> {
    let mut r = BufReader::new(s);
    let (status, len, chunked) = head(&mut r)?;
    let mut body = Vec::new();
    // These never have a body, and the daemon keeps the connection open.
    if status == 204 || status == 304 {
        return Ok(Response { status, body });
    }
    if chunked {
        while let Some(c) = chunk(&mut r)? {
            body.extend_from_slice(&c);
        }
    } else if let Some(n) = len {
        body.resize(n, 0);
        r.read_exact(&mut body)?;
    } else {
        r.read_to_end(&mut body)?;
    }
    Ok(Response { status, body })
}

/// A GET whose response body is streamed directly into `on_body` without
/// buffering the entire payload in memory (used by `kiri machine export`).
/// Rejects truncated chunked or Content-Length bodies with `UnexpectedEof`.
#[cfg(unix)]
pub fn get_stream(path: &str, on_body: impl FnOnce(&mut dyn Read) -> io::Result<()>) -> io::Result<()> {
    line_safe(path, "path")?;
    let mut s = connect(None)?;
    let op = op_header();
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: kiri\r\nConnection: close\r\n{op}\r\n").as_bytes())?;
    read_stream_response(s, on_body)
}

#[cfg(windows)]
pub fn get_stream(path: &str, on_body: impl FnOnce(&mut dyn Read) -> io::Result<()>) -> io::Result<()> {
    line_safe(path, "path")?;
    let mut s = WinPipe::open(&pipe())?;
    let op = op_header();
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: kiri\r\nConnection: close\r\n{op}\r\n").as_bytes())?;
    s.flush()?;
    read_stream_response(s, on_body)
}

fn read_stream_response(s: impl Read, on_body: impl FnOnce(&mut dyn Read) -> io::Result<()>) -> io::Result<()> {
    let mut r = BufReader::with_capacity(64 << 10, s);
    let (status, len, chunked) = head(&mut r)?;
    if !(200..300).contains(&status) {
        let mut body = Vec::new();
        if status != 204 && status != 304 {
            if chunked {
                body = read_chunked_capped(&mut r, 64 << 10);
            } else if let Some(n) = len {
                let take = n.min(64 << 10);
                let _ = r.take(take as u64).read_to_end(&mut body);
            } else {
                let _ = r.take(64 << 10).read_to_end(&mut body);
            }
        }
        return Err(io::Error::other(Response { status, body }.error()));
    }
    if chunked {
        let mut cr = ChunkedReader::new(&mut r);
        on_body(&mut cr)?;
        // Drain any remaining bytes up to the terminating 0-chunk so a premature
        // EOF from the daemon is never silently accepted.
        if !cr.done {
            io::copy(&mut cr, &mut io::sink())?;
        }
        Ok(())
    } else if let Some(n) = len {
        let mut er = ExactReader { inner: &mut r, remaining: n as u64 };
        on_body(&mut er)?;
        if er.remaining > 0 {
            io::copy(&mut er, &mut io::sink())?;
        }
        Ok(())
    } else {
        on_body(&mut r)
    }
}

struct ExactReader<R> {
    inner: R,
    remaining: u64,
}

impl<R: Read> Read for ExactReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.remaining == 0 {
            return Ok(0);
        }
        let max = buf.len().min(self.remaining as usize);
        let n = self.inner.read(&mut buf[..max])?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated response body"));
        }
        self.remaining -= n as u64;
        Ok(n)
    }
}

fn is_tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

/// Validates RFC 9112 `chunk-ext = *( BWS ";" BWS chunk-ext-name [ BWS "=" BWS chunk-ext-val ] )`
/// starting right after the first `;`.
fn valid_chunk_ext(b: &[u8]) -> bool {
    let mut i = 0;
    loop {
        while i < b.len() && matches!(b[i], b' ' | b'\t') {
            i += 1;
        }
        let name_start = i;
        while i < b.len() && is_tchar(b[i]) {
            i += 1;
        }
        if i == name_start {
            return false;
        }
        let mut ws = i;
        while i < b.len() && matches!(b[i], b' ' | b'\t') {
            i += 1;
        }
        if i < b.len() && b[i] == b'=' {
            i += 1;
            while i < b.len() && matches!(b[i], b' ' | b'\t') {
                i += 1;
            }
            if i >= b.len() {
                return false;
            }
            if b[i] == b'"' {
                i += 1;
                let mut closed = false;
                while i < b.len() {
                    if b[i] == b'\\' {
                        i += 1;
                        if i >= b.len() || !(b[i] == b'\t' || (0x20..=0x7e).contains(&b[i]) || b[i] >= 0x80) {
                            return false;
                        }
                        i += 1;
                    } else if b[i] == b'"' {
                        i += 1;
                        closed = true;
                        break;
                    } else if b[i] == b'\t' || b[i] == b' ' || (0x21..=0x7e).contains(&b[i]) || b[i] >= 0x80 {
                        i += 1;
                    } else {
                        return false;
                    }
                }
                if !closed {
                    return false;
                }
            } else {
                let val_start = i;
                while i < b.len() && is_tchar(b[i]) {
                    i += 1;
                }
                if i == val_start {
                    return false;
                }
            }
            ws = i;
            while i < b.len() && matches!(b[i], b' ' | b'\t') {
                i += 1;
            }
        }
        if i == b.len() {
            // Trailing BWS without a following `;` is invalid per RFC 9112.
            return i == ws;
        }
        if b[i] != b';' {
            return false;
        }
        i += 1;
    }
}

struct ChunkedReader<R> {
    inner: R,
    remaining: usize,
    done: bool,
}

impl<R: BufRead> ChunkedReader<R> {
    fn new(inner: R) -> Self {
        Self { inner, remaining: 0, done: false }
    }

    fn read_crlf(&mut self) -> io::Result<()> {
        let mut crlf = [0u8; 2];
        self.inner.read_exact(&mut crlf)?;
        if crlf != *b"\r\n" {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "bad chunk terminator"));
        }
        Ok(())
    }
}

impl<R: BufRead> Read for ChunkedReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        const MAX_CHUNK_LINE: u64 = 128;
        const MAX_TRAILER_LINES: usize = 64;
        if self.done || buf.is_empty() {
            return Ok(0);
        }
        while self.remaining == 0 {
            let mut line = Vec::new();
            let n_read = (&mut self.inner).take(MAX_CHUNK_LINE).read_until(b'\n', &mut line)?;
            if n_read == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated chunked stream"));
            }
            if !line.ends_with(b"\r\n") {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "bad chunk header terminator"));
            }
            let raw_head = &line[..line.len() - 2];
            let (hex_bytes, ext_bytes) = match raw_head.iter().position(|&b| b == b';') {
                Some(semi) => {
                    let mut h = &raw_head[..semi];
                    while let Some(&last) = h.last() {
                        if matches!(last, b' ' | b'\t') {
                            h = &h[..h.len() - 1];
                        } else {
                            break;
                        }
                    }
                    (h, Some(&raw_head[semi + 1..]))
                }
                None => (raw_head, None),
            };
            if hex_bytes.is_empty() || !hex_bytes.iter().all(|b| b.is_ascii_hexdigit()) {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "bad chunk size"));
            }
            if let Some(ext) = ext_bytes
                && !valid_chunk_ext(ext)
            {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "malformed chunk extension"));
            }
            let hex = std::str::from_utf8(hex_bytes)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad chunk size"))?;
            let size = usize::from_str_radix(hex, 16)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "bad chunk size"))?;
            if size == 0 {
                // Consume optional trailer lines through the required final CRLF.
                for _ in 0..=MAX_TRAILER_LINES {
                    let mut trailer = String::new();
                    let t = (&mut self.inner).take(1024).read_line(&mut trailer)?;
                    if t == 0 {
                        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated chunked trailer"));
                    }
                    if !trailer.ends_with("\r\n") {
                        return Err(io::Error::new(io::ErrorKind::InvalidData, "bad chunked trailer line"));
                    }
                    if trailer == "\r\n" {
                        self.done = true;
                        return Ok(0);
                    }
                    let header_line = &trailer[..trailer.len() - 2];
                    let Some((field_name, _)) = header_line.split_once(':') else {
                        return Err(io::Error::new(io::ErrorKind::InvalidData, "malformed chunked trailer header"));
                    };
                    if field_name.is_empty()
                        || !field_name
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
                    {
                        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid chunked trailer field name"));
                    }
                }
                return Err(io::Error::new(io::ErrorKind::InvalidData, "too many chunked trailer lines"));
            }
            self.remaining = size;
        }
        let take = buf.len().min(self.remaining);
        let n = self.inner.read(&mut buf[..take])?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "truncated chunk payload"));
        }
        self.remaining -= n;
        if self.remaining == 0 {
            self.read_crlf()?;
        }
        Ok(n)
    }
}

/// A POST whose body `write` streams, chunked, so its length need not be
/// known first: `kiri import`'s copy of a container's writable layer. A
/// body `write` gives up on is never ended, so the daemon sees it cut
/// short, not as a whole one; if the daemon stopped reading first (it
/// refused the request), its answer is returned, which says why.
#[cfg(unix)]
pub fn post_stream(path: &str, content_type: &str, write: impl FnOnce(&mut dyn Write) -> io::Result<()>) -> io::Result<Response> {
    let s = connect(Some(Duration::from_secs(300)))?;
    let op = op_header();
    (&s).write_all(format!("POST {path} HTTP/1.1\r\nHost: kiri\r\nConnection: close\r\n{op}Content-Type: {content_type}\r\nTransfer-Encoding: chunked\r\n\r\n").as_bytes())?;
    match stream_body(&s, write) {
        Ok(()) => answer(&s),
        Err(e) if refused(&e) => match answer(&s) {
            Ok(r) if !r.ok() => Ok(r),
            _ => Err(e),
        },
        Err(e) => Err(e),
    }
}

#[cfg(windows)]
pub fn post_stream(path: &str, content_type: &str, write: impl FnOnce(&mut dyn Write) -> io::Result<()>) -> io::Result<Response> {
    let mut s = WinPipe::open(&pipe())?;
    let op = op_header();
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: kiri\r\nConnection: close\r\n{op}Content-Type: {content_type}\r\nTransfer-Encoding: chunked\r\n\r\n"
    );
    s.write_all(req.as_bytes())?;
    match stream_body(&mut s, write) {
        Ok(()) => answer(s),
        Err(e) if refused(&e) => match answer(s) {
            Ok(r) if !r.ok() => Ok(r),
            _ => Err(e),
        },
        Err(e) => Err(e),
    }
}

/// Writes a body chunked, in chunks of up to 256 KiB, and ends it only when
/// `write` succeeds.
pub(crate) fn stream_body(to: impl Write, write: impl FnOnce(&mut dyn Write) -> io::Result<()>) -> io::Result<()> {
    let mut body = io::BufWriter::with_capacity(256 << 10, Chunked(to));
    write(&mut body)?;
    let mut chunked = body.into_inner().map_err(io::IntoInnerError::into_error)?;
    chunked.0.write_all(b"0\r\n\r\n")?;
    chunked.0.flush()
}

/// Whether a write failed because the other end closed: the daemon may
/// have answered before reading the whole body.
fn refused(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted)
}

/// HTTP/1.1 chunked transfer coding: each write is one chunk.
struct Chunked<W: Write>(W);

impl<W: Write> Write for Chunked<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        write!(self.0, "{:x}\r\n", buf.len())?;
        self.0.write_all(buf)?;
        self.0.write_all(b"\r\n")?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// Kiri's own version from a `/version` answer: `KiriVersion`, or `Version`
/// from an engine older than that field (it reported Kiri's version there;
/// it is now the Docker Engine version clients gate on).
pub fn kiri_version(version: &Value) -> Option<&str> {
    version["KiriVersion"].as_str().or_else(|| version["Version"].as_str())
}

pub fn get(path: &str) -> io::Result<Value> {
    let r = request("GET", path, None)?;
    if !r.ok() {
        return Err(io::Error::other(r.error()));
    }
    Ok(r.json())
}

/// Whether the daemon answers at all.
pub fn alive() -> bool {
    send("GET", "/_ping", None, "X-Kiri-Background: 1\r\n").is_ok_and(|r| r.ok())
}

#[cfg(any(target_os = "linux", test))]
fn is_wsl_env(wsl_distro: Option<&OsStr>, wsl_interop_paths: &[&Path]) -> bool {
    wsl_distro.is_some_and(|s| !s.is_empty()) || wsl_interop_paths.iter().any(|p| p.exists())
}

fn not_running_message_for(is_linux: bool, is_wsl: bool) -> &'static str {
    if !is_linux {
        "Kiri isn't running. Open Kiri, or start it with `kiri daemon`"
    } else if is_wsl {
        "Kiri isn't running. Open Kiri on Windows (and enable this distro in Settings -> Resources -> WSL integration), or run `sudo kiri host-access $USER`"
    } else {
        "Kiri isn't running. Open Kiri, or run `sudo kiri host-access $USER` (or `sudo kiri daemon`)"
    }
}

/// Actionable OS-specific error text when the engine is not running.
pub fn not_running_message() -> &'static str {
    #[cfg(windows)]
    {
        "Kiri isn't running. Open Kiri, or start it with `kiri start`"
    }
    #[cfg(not(windows))]
    {
        #[cfg(target_os = "linux")]
        let wsl = is_wsl_env(
            std::env::var_os("WSL_DISTRO_NAME").as_deref(),
            &[Path::new("/proc/sys/fs/binfmt_misc/WSLInterop"), Path::new("/proc/sys/fs/binfmt_misc/WSLInterop-late")],
        );
        #[cfg(not(target_os = "linux"))]
        let wsl = false;
        not_running_message_for(cfg!(target_os = "linux"), wsl)
    }
}

#[cfg(any(unix, test))]
fn permission_denied_error(sock: &Path, is_linux: bool) -> io::Error {
    let msg = if is_linux {
        format!(
            "cannot connect to Kiri's socket ({}): permission denied. Run `sudo kiri host-access $USER` (or open Kiri) to grant access",
            sock.display()
        )
    } else {
        format!("cannot connect to Kiri's socket ({}): permission denied", sock.display())
    };
    io::Error::new(io::ErrorKind::PermissionDenied, msg)
}

#[cfg(unix)]
fn check_alive_at(sock: &Path, not_running: &str) -> io::Result<()> {
    match send_to(sock, "GET", "/_ping", None, "X-Kiri-Background: 1\r\n") {
        Ok(r) if r.ok() => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Err(permission_denied_error(sock, cfg!(target_os = "linux"))),
        _ => Err(io::Error::new(io::ErrorKind::NotConnected, not_running)),
    }
}

#[cfg(unix)]
pub(crate) fn probe_socket(sock: &Path) -> io::Result<()> {
    check_alive_at(sock, not_running_message())
}

#[cfg(unix)]
pub(crate) fn get_background_at(sock: &Path, path: &str) -> io::Result<Value> {
    get_background_at_timeout(sock, path, Duration::from_secs(120))
}

#[cfg(unix)]
pub(crate) fn get_background_at_timeout(sock: &Path, path: &str, timeout: Duration) -> io::Result<Value> {
    let s = connect_to(sock, Some(timeout))?;
    s.set_write_timeout(Some(timeout))?;
    let r = send_on(s, "GET", path, None, "X-Kiri-Background: 1\r\n")?;
    if !r.ok() {
        return Err(io::Error::other(r.error()));
    }
    Ok(r.json())
}

/// Probes the engine socket, distinguishing `PermissionDenied` (`EACCES`) from
/// the daemon not running and formatting OS-appropriate guidance.
pub fn check_alive() -> io::Result<()> {
    check_alive_with(not_running_message())
}

/// Like [`check_alive`], using `not_running` when the daemon is not running.
#[cfg(unix)]
pub fn check_alive_with(not_running: &str) -> io::Result<()> {
    let sock = socket()?;
    check_alive_at(&sock, not_running)
}

#[cfg(windows)]
pub fn check_alive_with(not_running: &str) -> io::Result<()> {
    let p = pipe();
    match send_to_pipe(&p, "GET", "/_ping", None, "X-Kiri-Background: 1\r\n") {
        Ok(r) if r.ok() => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("cannot connect to Kiri's pipe ({p}): permission denied"),
        )),
        _ => Err(io::Error::new(io::ErrorKind::NotConnected, not_running)),
    }
}

/// A POST whose answer is JSON lines arriving over time (a pull's
/// progress): `on_line` sees each as it comes. Returns the HTTP status.
/// `auth` is a registry sign-in for a pull (`X-Registry-Auth`, base64url).
/// `opened` gets the connection once it is made, so another thread can
/// shut it down to stop the request (Cancel on a pull).
#[cfg(unix)]
pub fn post_lines_closable(path: &str, auth: Option<&str>, opened: impl FnOnce(&UnixStream), on_line: impl FnMut(Value)) -> io::Result<u16> {
    post_lines_inner(path, auth, Some(Duration::from_secs(120)), opened, on_line)
}

/// Like `post_lines_closable` without a read timeout, for long-running
/// streamed operations such as `/kiri/images/scan` (first-time DB download).
#[cfg(unix)]
pub fn post_lines_unbounded(path: &str, on_line: impl FnMut(Value)) -> io::Result<u16> {
    post_lines_inner(path, None, None, |_| {}, on_line)
}

#[cfg(unix)]
fn post_lines_inner(path: &str, auth: Option<&str>, timeout: Option<Duration>, opened: impl FnOnce(&UnixStream), mut on_line: impl FnMut(Value)) -> io::Result<u16> {
    if auth.is_some_and(|a| a.contains(['\r', '\n'])) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "header contains a line break"));
    }
    let auth = auth.map(|a| format!("X-Registry-Auth: {a}\r\n")).unwrap_or_default();
    let mut s = connect(timeout)?;
    opened(&s);
    let req = format!("POST {path} HTTP/1.1\r\nHost: kiri\r\nConnection: close\r\n{auth}{}Content-Type: application/json\r\nContent-Length: 0\r\n\r\n", op_header());
    s.write_all(req.as_bytes())?;
    let mut r = BufReader::new(s);
    let (status, len, chunked) = head(&mut r)?;
    let mut pending = Vec::new();
    let mut lines = |pending: &mut Vec<u8>| {
        while let Some(i) = pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = pending.drain(..=i).collect();
            if let Ok(v) = serde_json::from_slice::<Value>(&line) {
                on_line(v);
            }
        }
    };
    if chunked {
        while let Some(c) = chunk(&mut r)? {
            pending.extend_from_slice(&c);
            lines(&mut pending);
        }
    } else if let Some(n) = len {
        pending.resize(n, 0);
        r.read_exact(&mut pending)?;
    } else if status != 204 {
        r.read_to_end(&mut pending)?;
    }
    // A last line with no newline, or a plain error body.
    pending.push(b'\n');
    lines(&mut pending);
    Ok(status)
}

/// A POST of a JSON body whose answer is JSON lines arriving over time,
/// with no read timeout: a build can be quiet for as long as a step is.
/// Returns the HTTP status; a body that is not lines (an error) comes to
/// `on_line` as one value if it is JSON.
#[cfg(unix)]
pub fn post_json_lines(path: &str, body: &Value, mut on_line: impl FnMut(Value)) -> io::Result<u16> {
    let mut s = connect(None)?;
    let payload = body.to_string();
    write!(s, "POST {path} HTTP/1.1\r\nHost: kiri\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}", payload.len())?;
    let mut r = BufReader::new(s);
    let (status, len, chunked) = head(&mut r)?;
    let mut pending = Vec::new();
    let mut lines = |pending: &mut Vec<u8>| {
        while let Some(i) = pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = pending.drain(..=i).collect();
            if let Ok(v) = serde_json::from_slice::<Value>(&line) {
                on_line(v);
            }
        }
    };
    if chunked {
        while let Some(c) = chunk(&mut r)? {
            pending.extend_from_slice(&c);
            lines(&mut pending);
        }
    } else if let Some(n) = len {
        pending.resize(n, 0);
        r.read_exact(&mut pending)?;
    } else if status != 204 {
        r.read_to_end(&mut pending)?;
    }
    pending.push(b'\n');
    lines(&mut pending);
    Ok(status)
}

/// Calls `on_event` for each event until the connection ends or it returns false.
#[cfg(unix)]
pub fn events(on_event: impl FnMut(Value) -> bool) -> io::Result<()> {
    stream_json_lines("/events", on_event)
}

/// Streams newline-delimited JSON objects from a chunked GET route on Kiri's socket.
#[cfg(unix)]
pub fn stream_json_lines(path: &str, mut on_event: impl FnMut(Value) -> bool) -> io::Result<()> {
    let mut s = connect(None)?;
    s.write_all(format!("GET {path} HTTP/1.1\r\nHost: kiri\r\nX-Kiri-Background: 1\r\n\r\n").as_bytes())?;
    let mut r = BufReader::new(s);
    let (status, _, chunked) = head(&mut r)?;
    if status != 200 || !chunked {
        return Err(io::Error::other(format!("{path}: HTTP {status}")));
    }
    let mut pending = Vec::new();
    while let Some(c) = chunk(&mut r)? {
        pending.extend_from_slice(&c);
        while let Some(i) = pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = pending.drain(..=i).collect();
            if let Ok(v) = serde_json::from_slice::<Value>(&line) {
                if !on_event(v) {
                    return Ok(());
                }
            }
        }
    }
    Ok(())
}

/// A long-lived streamed response, such as `logs?follow=1`, read chunk by
/// chunk. `closer` ends it from another thread.
#[cfg(unix)]
pub struct Stream {
    reader: BufReader<UnixStream>,
}

#[cfg(unix)]
impl Stream {
    pub fn open(path: &str) -> io::Result<Stream> {
        let mut s = connect(None)?;
        s.write_all(format!("GET {path} HTTP/1.1\r\nHost: kiri\r\n\r\n").as_bytes())?;
        let mut reader = BufReader::new(s);
        let (status, _, chunked) = head(&mut reader)?;
        if status != 200 || !chunked {
            return Err(io::Error::other(format!("{path}: HTTP {status}")));
        }
        Ok(Stream { reader })
    }

    /// A handle whose `shutdown` makes `next` return `None`.
    pub fn closer(&self) -> io::Result<UnixStream> {
        self.reader.get_ref().try_clone()
    }

    pub fn next(&mut self) -> Option<Vec<u8>> {
        chunk(&mut self.reader).ok().flatten()
    }
}

/// Runs `cmd` in a running container and returns (exit code, output),
/// through the exec API with a terminal, so output arrives unframed.
#[cfg(unix)]
pub fn exec(container: &str, cmd: &[&str]) -> io::Result<(i64, String)> {
    exec_stream(container, cmd, |_| {})
}

/// Like [`exec`], calling `on_chunk` with raw bytes as they stream out of the
/// container before the command finishes.
#[cfg(unix)]
pub fn exec_stream(container: &str, cmd: &[&str], on_chunk: impl FnMut(&[u8])) -> io::Result<(i64, String)> {
    exec_stream_at(&socket()?, container, cmd, None, None, &[], on_chunk)
}

#[cfg(unix)]
fn exec_stream_at(
    sock: &Path,
    container: &str,
    cmd: &[&str],
    user: Option<&str>,
    workdir: Option<&str>,
    env: &[String],
    mut on_chunk: impl FnMut(&[u8]),
) -> io::Result<(i64, String)> {
    valid_api_id(container)?;
    let mut spec = serde_json::json!({"Cmd": cmd, "AttachStdout": true, "AttachStderr": true, "Tty": true});
    if let Some(u) = user.filter(|s| !s.is_empty()) {
        spec["User"] = serde_json::json!(u);
    }
    if let Some(w) = workdir.filter(|s| !s.is_empty()) {
        spec["WorkingDir"] = serde_json::json!(w);
    }
    if !env.is_empty() {
        spec["Env"] = serde_json::json!(env);
    }
    let created = send_to(sock, "POST", &format!("/containers/{container}/exec"), Some(&spec), "")?;
    if !created.ok() {
        return Err(io::Error::other(created.error()));
    }
    let id = created.json()["Id"].as_str().unwrap_or_default().to_owned();
    let mut out = Vec::new();
    {
        let mut s = connect_to(sock, Some(Duration::from_secs(600)))?;
        let body = r#"{"Detach":false,"Tty":true}"#;
        let req = format!(
            "POST /exec/{id}/start HTTP/1.1\r\nHost: kiri\r\nConnection: Upgrade\r\nUpgrade: tcp\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        s.write_all(req.as_bytes())?;
        let mut r = BufReader::new(s);
        let (status, len, chunked) = head(&mut r)?;
        if status != 101 && status != 200 {
            // The body has the reason; the status alone told nobody anything.
            const MAX_ERR_BODY: usize = 64 << 10;
            let body = if chunked {
                read_chunked_capped(&mut r, MAX_ERR_BODY)
            } else {
                let mut body = Vec::new();
                let _ = (&mut r).take(len.unwrap_or(0).min(MAX_ERR_BODY) as u64).read_to_end(&mut body);
                body
            };
            return Err(io::Error::other(format!("exec: {}", Response { status, body }.error())));
        }
        loop {
            let buf = r.fill_buf()?;
            if buf.is_empty() {
                break;
            }
            on_chunk(buf);
            out.extend_from_slice(buf);
            let n = buf.len();
            r.consume(n);
        }
    }
    let inspected = send_to(sock, "GET", &format!("/exec/{id}/json"), None, "")?;
    if !inspected.ok() {
        return Err(io::Error::other(inspected.error()));
    }
    let code = inspected.json()["ExitCode"].as_i64().unwrap_or(-1);
    Ok((code, String::from_utf8_lossy(&out).replace("\r\n", "\n")))
}

/// Validates a container or exec identifier before putting it into an HTTP request line.
#[cfg(unix)]
pub(crate) fn valid_api_id(s: &str) -> io::Result<()> {
    if s.is_empty()
        || s.len() > 256
        || s.contains("..")
        || !s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid container or exec id"));
    }
    Ok(())
}

/// An attached interactive exec session on its own upgraded Unix stream (no idle read timeout).
#[cfg(unix)]
pub struct InteractiveExec {
    id: String,
    initial: Vec<u8>,
    reader: UnixStream,
    writer: UnixStream,
}

#[cfg(unix)]
impl InteractiveExec {
    /// Splits the session into `(exec_id, initial_buffered_bytes, read_stream, write_stream)`.
    pub fn split(self) -> (String, Vec<u8>, UnixStream, UnixStream) {
        (self.id, self.initial, self.reader, self.writer)
    }
}

/// Stream wrapper enforcing one shared handshake deadline across writes and
/// reads, tightening to 2 seconds once `cancelled` becomes true so a hung
/// daemon aborts promptly while a healthy daemon still finishes upgrading.
#[cfg(unix)]
struct DeadlineStream<'a> {
    inner: UnixStream,
    deadline: Instant,
    cancelled: &'a AtomicBool,
    cancel_deadline: Option<Instant>,
}

#[cfg(unix)]
impl<'a> DeadlineStream<'a> {
    fn new(inner: UnixStream, timeout: Duration, cancelled: &'a AtomicBool) -> Self {
        Self { inner, deadline: Instant::now() + timeout, cancelled, cancel_deadline: None }
    }

    fn effective_deadline(&mut self) -> Instant {
        if self.cancelled.load(Ordering::SeqCst) && self.cancel_deadline.is_none() {
            self.cancel_deadline = Some(Instant::now() + Duration::from_secs(2));
        }
        self.cancel_deadline.map_or(self.deadline, |c| self.deadline.min(c))
    }

    fn slice(&mut self) -> io::Result<Duration> {
        let rem = self.effective_deadline().saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "exec handshake timed out"));
        }
        Ok(rem.min(Duration::from_millis(100)))
    }

    fn into_inner(self) -> UnixStream {
        self.inner
    }
}

#[cfg(unix)]
impl Read for DeadlineStream<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let slice = self.slice()?;
            let _ = self.inner.set_read_timeout(Some(slice));
            match self.inner.read(buf) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                    if Instant::now() >= self.effective_deadline() {
                        return Err(io::Error::new(io::ErrorKind::TimedOut, "exec handshake timed out"));
                    }
                }
                r => return r,
            }
        }
    }
}

#[cfg(unix)]
impl Write for DeadlineStream<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        loop {
            let slice = self.slice()?;
            let _ = self.inner.set_write_timeout(Some(slice));
            match self.inner.write(buf) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                    if Instant::now() >= self.effective_deadline() {
                        return Err(io::Error::new(io::ErrorKind::TimedOut, "exec handshake timed out"));
                    }
                }
                r => return r,
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Starts an interactive PTY exec session (`AttachStdin: true`, `Tty: true`)
/// in a running container with initial `ConsoleSize: [rows, cols]`.
/// `on_connect` receives `(exec_id, stream_handle)` before the HTTP upgrade
/// handshake begins so callers can record them before starting `/exec/{id}/start`;
/// returning `false` aborts before sending `/exec/{id}/start`.
#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
pub fn exec_interactive(
    container: &str,
    cmd: &[&str],
    user: Option<&str>,
    workdir: Option<&str>,
    env: &[String],
    cols: u16,
    rows: u16,
    cancelled: &AtomicBool,
    on_connect: impl FnOnce(&str, UnixStream) -> bool,
) -> io::Result<InteractiveExec> {
    exec_interactive_at(&socket()?, container, cmd, user, workdir, env, cols, rows, cancelled, on_connect)
}

#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
fn exec_interactive_at(
    sock: &Path,
    container: &str,
    cmd: &[&str],
    user: Option<&str>,
    workdir: Option<&str>,
    env: &[String],
    cols: u16,
    rows: u16,
    cancelled: &AtomicBool,
    on_connect: impl FnOnce(&str, UnixStream) -> bool,
) -> io::Result<InteractiveExec> {
    exec_interactive_at_with_timeout(sock, container, cmd, user, workdir, env, cols, rows, Duration::from_secs(15), cancelled, on_connect)
}

#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
fn exec_interactive_at_with_timeout(
    sock: &Path,
    container: &str,
    cmd: &[&str],
    user: Option<&str>,
    workdir: Option<&str>,
    env: &[String],
    cols: u16,
    rows: u16,
    timeout: Duration,
    cancelled: &AtomicBool,
    on_connect: impl FnOnce(&str, UnixStream) -> bool,
) -> io::Result<InteractiveExec> {
    valid_api_id(container)?;
    let cols = cols.clamp(2, 1000);
    let rows = rows.clamp(1, 1000);
    let mut spec = serde_json::json!({
        "Cmd": cmd,
        "AttachStdin": true,
        "AttachStdout": true,
        "AttachStderr": true,
        "Tty": true,
        "ConsoleSize": [rows, cols],
    });
    if let Some(u) = user.filter(|s| !s.is_empty()) {
        spec["User"] = serde_json::json!(u);
    }
    if let Some(w) = workdir.filter(|s| !s.is_empty()) {
        spec["WorkingDir"] = serde_json::json!(w);
    }
    if !env.is_empty() {
        spec["Env"] = serde_json::json!(env);
    }
    let created = send_to(sock, "POST", &format!("/containers/{container}/exec"), Some(&spec), "")?;
    if !created.ok() {
        return Err(io::Error::other(created.error()));
    }
    let id = created.json()["Id"].as_str().unwrap_or_default().to_owned();
    valid_api_id(&id)?;
    let s = connect_to(sock, Some(timeout))?;
    let cancel_handle = s.try_clone()?;
    if !on_connect(&id, cancel_handle) {
        let _ = s.shutdown(std::net::Shutdown::Both);
        return Err(io::Error::new(io::ErrorKind::Interrupted, "session closed"));
    }
    let mut ds = DeadlineStream::new(s, timeout, cancelled);
    let body = format!(r#"{{"Detach":false,"Tty":true,"ConsoleSize":[{rows},{cols}]}}"#);
    let req = format!(
        "POST /exec/{id}/start HTTP/1.1\r\nHost: kiri\r\nConnection: Upgrade\r\nUpgrade: tcp\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    ds.write_all(req.as_bytes())?;
    let mut r = BufReader::new(ds);
    let (status, len, chunked) = head(&mut r)?;
    if status != 101 && status != 200 {
        const MAX_ERR_BODY: usize = 64 << 10;
        let body = if chunked {
            read_chunked_capped(&mut r, MAX_ERR_BODY)
        } else {
            let mut body = Vec::new();
            let _ = (&mut r).take(len.unwrap_or(0).min(MAX_ERR_BODY) as u64).read_to_end(&mut body);
            body
        };
        return Err(io::Error::other(format!("exec: {}", Response { status, body }.error())));
    }
    let initial = r.buffer().to_vec();
    let reader = r.into_inner().into_inner();
    let _ = reader.set_read_timeout(None);
    let _ = reader.set_write_timeout(None);
    let writer = reader.try_clone()?;
    Ok(InteractiveExec { id, initial, reader, writer })
}

/// Resizes an interactive exec session's PTY (`POST /exec/{id}/resize`).
#[cfg(unix)]
pub fn exec_resize(exec_id: &str, cols: u16, rows: u16) -> io::Result<()> {
    exec_resize_at(&socket()?, exec_id, cols, rows)
}

#[cfg(unix)]
fn exec_resize_at(sock: &Path, exec_id: &str, cols: u16, rows: u16) -> io::Result<()> {
    valid_api_id(exec_id)?;
    let cols = cols.clamp(2, 1000);
    let rows = rows.clamp(1, 1000);
    let r = send_to(sock, "POST", &format!("/exec/{exec_id}/resize?h={rows}&w={cols}"), None, "")?;
    if r.ok() { Ok(()) } else { Err(io::Error::other(r.error())) }
}

/// Returns whether an exec session is still reported as running.
#[cfg(unix)]
pub fn exec_running(exec_id: &str) -> bool {
    socket().ok().is_some_and(|sock| exec_running_at(&sock, exec_id))
}

#[cfg(unix)]
fn exec_running_at(sock: &Path, exec_id: &str) -> bool {
    if valid_api_id(exec_id).is_err() {
        return false;
    }
    send_to(sock, "GET", &format!("/exec/{exec_id}/json"), None, "")
        .ok()
        .filter(|r| r.ok())
        .is_some_and(|r| r.json()["Running"].as_bool() == Some(true))
}

/// Sends `signal` (`HUP` or `KILL`) to a container-namespace shell process group.
#[cfg(unix)]
pub fn exec_signal_pid(container: &str, pid: u32, signal: &str, user: Option<&str>) {
    if pid <= 1 || !matches!(signal, "HUP" | "KILL") || valid_api_id(container).is_err() {
        return;
    }
    let Ok(sock) = socket() else { return };
    let pid_s = pid.to_string();
    let script = format!("kill -{signal} -\"$1\" \"$1\" 2>/dev/null || kill -{signal} \"$1\" 2>/dev/null || true");
    let _ = exec_stream_at(&sock, container, &["sh", "-c", &script, "--", &pid_s], user, None, &[], |_| {});
}

/// Fallback reaper when a session closes before its PID marker arrives: signals
/// any container process whose `/proc/<pid>/environ` carries `KIRI_CTERM_SID=<token>`.
#[cfg(unix)]
pub fn exec_signal_token(container: &str, token: &str, signal: &str, user: Option<&str>) {
    if token.is_empty()
        || !token.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        || !matches!(signal, "HUP" | "KILL")
        || valid_api_id(container).is_err()
    {
        return;
    }
    let Ok(sock) = socket() else { return };
    let script = format!(
        "nl='\n'; for f in /proc/[0-9]*/environ; do p=${{f#/proc/}}; p=${{p%/environ}}; [ \"$p\" = \"$$\" ] || [ \"$p\" -le 1 ] 2>/dev/null && continue; case \"${{nl}}$(tr '\\0' '\\n' < \"$f\" 2>/dev/null)${{nl}}\" in *\"${{nl}}KIRI_CTERM_SID=$1${{nl}}\"*) kill -{signal} -\"$p\" \"$p\" 2>/dev/null || kill -{signal} \"$p\" 2>/dev/null || true ;; esac; done"
    );
    let _ = exec_stream_at(&sock, container, &["sh", "-c", &script, "--", token], user, None, &[], |_| {});
}

/// Reads an exited exec session's exit code (`GET /exec/{id}/json`), if available.
#[cfg(unix)]
pub fn exec_exit_code(exec_id: &str) -> Option<i32> {
    let sock = socket().ok()?;
    exec_exit_code_at(&sock, exec_id)
}

#[cfg(unix)]
fn exec_exit_code_at(sock: &Path, exec_id: &str) -> Option<i32> {
    valid_api_id(exec_id).ok()?;
    let r = send_to(sock, "GET", &format!("/exec/{exec_id}/json"), None, "").ok()?;
    if !r.ok() {
        return None;
    }
    let v = r.json();
    if v["Running"].as_bool() == Some(true) {
        return None;
    }
    v["ExitCode"].as_i64().and_then(|c| i32::try_from(c).ok())
}

/// A docker CLI: on PATH, else the one bundled in Kiri.app or `libexec/kiri/bin` (or Kiri's bin folder on Windows).
#[cfg(unix)]
pub fn docker_cli() -> Option<PathBuf> {
    let on_path = std::env::var_os("PATH")
        .and_then(|p| std::env::split_paths(&p).map(|d| d.join("docker")).find(|d| crate::tools::is_usable_docker_cli(d)));
    on_path
        .or_else(|| {
            let exe = std::env::current_exe().ok().map(|e| e.canonicalize().unwrap_or(e))?;
            let dir = exe.parent()?;
            [
                dir.join("../Resources/bin/docker"),
                dir.join("../libexec/kiri/bin/docker"),
                dir.join("docker"),
            ]
            .into_iter()
            .find(|d| d.is_file())
        })
        .or_else(lite_cli)
}

#[cfg(windows)]
pub fn docker_cli() -> Option<PathBuf> {
    let beside = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join("docker.exe")))
        .filter(|d| d.is_file());
    let local = || {
        let base = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
        [
            base.join("Kiri").join("bin").join("docker.exe"),
            base.join("Programs").join("Kiri").join("bin").join("docker.exe"),
            base.join("Programs").join("Kiri").join("docker.exe"),
        ]
        .into_iter()
        .find(|d| d.is_file())
    };
    let on_path = || {
        std::env::var_os("PATH")
            .and_then(|p| std::env::split_paths(&p).map(|d| d.join("docker.exe")).find(|d| d.is_file()))
    };
    beside.or_else(local).or_else(on_path)
}

/// Kiri Lite's downloaded CLI.
#[cfg(target_os = "macos")]
fn lite_cli() -> Option<PathBuf> {
    crate::tools::dir().ok().map(|d| d.join("docker")).filter(|d| d.is_file())
}

#[cfg(target_os = "linux")]
fn lite_cli() -> Option<PathBuf> {
    ["/usr/local/lib/kiri/cli/bin/docker", "/usr/libexec/kiri/bin/docker"]
        .into_iter()
        .map(PathBuf::from)
        .find(|d| crate::tools::is_usable_docker_cli(d))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn lite_cli() -> Option<PathBuf> {
    None
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::ffi::OsStr;
    #[cfg(unix)]
    use std::io::{Read, Write};
    use std::io;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    #[cfg(unix)]
    use std::os::unix::net::UnixListener;
    #[cfg(unix)]
    use std::path::{Path, PathBuf};
    #[cfg(unix)]
    use std::sync::atomic::{AtomicU64, Ordering};

    #[cfg(unix)]
    fn temp_dir(tag: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!("kiri-client-{tag}-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// `kiri import` streams a container's writable layer (#410): the body
    /// is chunked, and ended only when all of it was written, so the daemon
    /// never takes a copy cut short for a whole one.
    #[test]
    fn a_streamed_body_is_chunked_and_ended_only_when_whole() {
        let mut wire = Vec::new();
        super::stream_body(&mut wire, |w| {
            w.write_all(b"hello")?;
            w.write_all(b" world")
        })
        .unwrap();
        assert_eq!(wire, b"b\r\nhello world\r\n0\r\n\r\n");
        let mut wire = Vec::new();
        let e = super::stream_body(&mut wire, |w| {
            w.write_all(b"part")?;
            Err(io::Error::other("the source failed"))
        })
        .unwrap_err();
        assert_eq!(e.to_string(), "the source failed");
        assert!(!wire.ends_with(b"0\r\n\r\n"), "{:?}", String::from_utf8_lossy(&wire));
        assert!(super::refused(&io::Error::from(io::ErrorKind::BrokenPipe)) && !super::refused(&io::Error::other("x")));
    }

    #[cfg(unix)]
    #[test]
    fn socket_for_discovers_wsl_integration_sockets_and_symlinks() {
        let root = temp_dir("wsl-sock");
        let home = root.join("home/alice");
        let service = root.join("run/kiri/docker.sock");
        let wsl_sockets = root.join("mnt/wsl/kiri/sockets");
        let ubuntu_sock = wsl_sockets.join("Ubuntu/docker.sock");
        let var_run_link = root.join("var/run/docker.sock");
        let run_link = root.join("run/docker.sock");
        for d in [home.as_path(), service.parent().unwrap(), ubuntu_sock.parent().unwrap(), var_run_link.parent().unwrap(), run_link.parent().unwrap()] {
            std::fs::create_dir_all(d).unwrap();
        }
        let home_sock = home.join(crate::flavor::STATE.get()).join("run/docker.sock");

        // 1. Nothing exists yet: falls back to HOME socket.
        assert_eq!(
            super::socket_for(None, Some(&service), Some(OsStr::new("Ubuntu")), Some(&wsl_sockets), &[&var_run_link, &run_link], Some(home.as_os_str())).unwrap(),
            home_sock
        );

        // 2. WSL integration socket for WSL_DISTRO_NAME exists: discovered cleanly.
        std::fs::write(&ubuntu_sock, "").unwrap();
        assert_eq!(
            super::socket_for(None, Some(&service), Some(OsStr::new("Ubuntu")), Some(&wsl_sockets), &[&var_run_link, &run_link], Some(home.as_os_str())).unwrap(),
            ubuntu_sock
        );

        // 3. Unsafe WSL_DISTRO_NAME values are ignored (never traverse outside wsl_sockets).
        for bad in ["", ".", "..", "../Ubuntu", "Ubuntu/..", "a/b", r"a\b", "foo..bar", "Ubuntu\n"] {
            assert_eq!(
                super::socket_for(None, Some(&service), Some(OsStr::new(bad)), Some(&wsl_sockets), &[&var_run_link, &run_link], Some(home.as_os_str())).unwrap(),
                home_sock,
                "unsafe distro name must be ignored: {bad:?}"
            );
        }

        // 4. When WSL_DISTRO_NAME is stripped (sudo/ssh/cron), /var/run/docker.sock -> /mnt/wsl/kiri/sockets/<distro>/docker.sock resolves.
        std::os::unix::fs::symlink(&ubuntu_sock, &var_run_link).unwrap();
        assert_eq!(
            super::socket_for(None, Some(&service), None, Some(&wsl_sockets), &[&var_run_link, &run_link], Some(home.as_os_str())).unwrap(),
            ubuntu_sock
        );
        // Same through /run/docker.sock when /var/run/docker.sock is absent.
        std::fs::remove_file(&var_run_link).unwrap();
        std::os::unix::fs::symlink(&ubuntu_sock, &run_link).unwrap();
        assert_eq!(
            super::socket_for(None, Some(&service), None, Some(&wsl_sockets), &[&var_run_link, &run_link], Some(home.as_os_str())).unwrap(),
            ubuntu_sock
        );

        // 5. Symlinks outside wsl_sockets or with traversal are ignored.
        std::fs::remove_file(&run_link).unwrap();
        let other_sock = root.join("other.sock");
        std::fs::write(&other_sock, "").unwrap();
        std::os::unix::fs::symlink(&other_sock, &var_run_link).unwrap();
        let traversal = wsl_sockets.join("../other/docker.sock");
        std::os::unix::fs::symlink(&traversal, &run_link).unwrap();
        assert_eq!(
            super::socket_for(None, Some(&service), None, Some(&wsl_sockets), &[&var_run_link, &run_link], Some(home.as_os_str())).unwrap(),
            home_sock
        );

        // 6. Service socket (/run/kiri/docker.sock) takes precedence over WSL sockets.
        std::fs::write(&service, "").unwrap();
        assert_eq!(
            super::socket_for(None, Some(&service), Some(OsStr::new("Ubuntu")), Some(&wsl_sockets), &[&var_run_link, &run_link], Some(home.as_os_str())).unwrap(),
            service
        );

        // 7. Explicit KIRI_SOCKET takes precedence over everything.
        assert_eq!(
            super::socket_for(Some(OsStr::new("/custom/kiri.sock")), Some(&service), Some(OsStr::new("Ubuntu")), Some(&wsl_sockets), &[&var_run_link, &run_link], Some(home.as_os_str())).unwrap(),
            PathBuf::from("/custom/kiri.sock")
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn check_alive_distinguishes_alive_not_running_and_permission_denied() {
        let dir = temp_dir("alive");
        let missing = dir.join("missing.sock");
        let err = super::check_alive_at(&missing, "not running msg").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotConnected);
        assert_eq!(err.to_string(), "not running msg");

        // Live server responding 200 OK to /_ping succeeds.
        let live = dir.join("live.sock");
        let listener = UnixListener::bind(&live).unwrap();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut req = Vec::new();
            let mut buf = [0u8; 256];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                match conn.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => req.extend_from_slice(&buf[..n]),
                }
            }
            conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK").unwrap();
            let _ = conn.flush();
            let _ = conn.shutdown(std::net::Shutdown::Write);
        });
        super::check_alive_at(&live, "not running msg").unwrap();
        server.join().unwrap();

        // Linux permission-denied message guides user to host-access.
        let linux_perm = super::permission_denied_error(Path::new("/run/kiri/docker.sock"), true);
        assert_eq!(linux_perm.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(
            linux_perm.to_string(),
            "cannot connect to Kiri's socket (/run/kiri/docker.sock): permission denied. Run `sudo kiri host-access $USER` (or open Kiri) to grant access"
        );

        // Unprivileged connect to a 0000 socket surfaces PermissionDenied directly.
        // SAFETY: geteuid cannot fail.
        if unsafe { libc::geteuid() } != 0 {
            let locked = dir.join("locked.sock");
            let _listener = UnixListener::bind(&locked).unwrap();
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
            let err = super::check_alive_at(&locked, "not running msg").unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
            assert!(err.to_string().contains("permission denied"), "got: {err}");
            assert!(err.to_string().contains(&locked.display().to_string()), "got: {err}");
        }

        // OS- and WSL-specific not-running messages.
        assert_eq!(
            super::not_running_message_for(false, false),
            "Kiri isn't running. Open Kiri, or start it with `kiri daemon`"
        );
        assert_eq!(
            super::not_running_message_for(true, true),
            "Kiri isn't running. Open Kiri on Windows (and enable this distro in Settings -> Resources -> WSL integration), or run `sudo kiri host-access $USER`"
        );
        assert_eq!(
            super::not_running_message_for(true, false),
            "Kiri isn't running. Open Kiri, or run `sudo kiri host-access $USER` (or `sudo kiri daemon`)"
        );

        // WSL detection via WSL_DISTRO_NAME or binfmt_misc interop file.
        let interop = dir.join("WSLInterop");
        assert!(!super::is_wsl_env(None, &[&interop]));
        assert!(!super::is_wsl_env(Some(OsStr::new("")), &[&interop]));
        assert!(super::is_wsl_env(Some(OsStr::new("Ubuntu")), &[&interop]));
        std::fs::write(&interop, "enabled\n").unwrap();
        assert!(super::is_wsl_env(None, &[&interop]));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn exec_stream_delivers_chunks_live_before_eof() {
        let dir = temp_dir("exec-stream");
        let sock = dir.join("docker.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let (first_seen_tx, first_seen_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();

        let server = std::thread::spawn(move || {
            let read_http = |conn: &mut std::os::unix::net::UnixStream| {
                let mut req = Vec::new();
                let mut buf = [0u8; 512];
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = conn.read(&mut buf).unwrap();
                    if n == 0 {
                        break;
                    }
                    req.extend_from_slice(&buf[..n]);
                }
                req
            };
            // 1. POST /containers/c1/exec
            let (mut c1, _) = listener.accept().unwrap();
            let req1 = String::from_utf8(read_http(&mut c1)).unwrap();
            assert!(req1.starts_with("POST /containers/c1/exec HTTP/1.1\r\n"), "{req1}");
            c1.write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 13\r\n\r\n{\"Id\":\"ex42\"}").unwrap();
            drop(c1);

            // 2. POST /exec/ex42/start (upgraded raw TTY stream)
            let (mut c2, _) = listener.accept().unwrap();
            let req2 = String::from_utf8(read_http(&mut c2)).unwrap();
            assert!(req2.starts_with("POST /exec/ex42/start HTTP/1.1\r\n"), "{req2}");
            c2.write_all(b"HTTP/1.1 101 UPGRADED\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\nline1\r\n").unwrap();
            c2.flush().unwrap();
            // Wait until client confirms it received `line1\r\n` BEFORE sending `line2\r\n` and closing!
            release_rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
            c2.write_all(b"line2\r\n").unwrap();
            drop(c2);

            // 3. GET /exec/ex42/json
            let (mut c3, _) = listener.accept().unwrap();
            let req3 = String::from_utf8(read_http(&mut c3)).unwrap();
            assert!(req3.starts_with("GET /exec/ex42/json HTTP/1.1\r\n"), "{req3}");
            c3.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 14\r\n\r\n{\"ExitCode\":0}").unwrap();
        });

        let mut chunks = Vec::new();
        let (code, full) = super::exec_stream_at(&sock, "c1", &["sh", "-c", "ls"], None, None, &[], |chunk| {
            chunks.push(String::from_utf8_lossy(chunk).into_owned());
            if chunks.len() == 1 {
                first_seen_tx.send(()).unwrap();
                release_tx.send(()).unwrap();
            }
        })
        .unwrap();
        first_seen_rx.try_recv().unwrap();
        server.join().unwrap();
        assert_eq!(code, 0);
        assert_eq!(full, "line1\nline2\n");
        assert!(chunks.len() >= 2, "expected incremental chunks, got {chunks:?}");
        assert_eq!(chunks[0], "line1\r\n");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn response_error_falls_back_to_http_status_when_message_or_body_is_empty() {
        use super::Response;

        let resp = |status: u16, body: &[u8]| Response { status, body: body.to_vec() };
        assert_eq!(resp(500, b"").error(), "HTTP 500");
        assert_eq!(resp(502, b"   \r\n\t ").error(), "HTTP 502");
        assert_eq!(resp(500, br#"{"message":""}"#).error(), "HTTP 500");
        assert_eq!(resp(503, br#"{"message":"   "}"#).error(), "HTTP 503");
        assert_eq!(resp(404, br#"{"message":"No such container: web"}"#).error(), "No such container: web");
        assert_eq!(resp(400, b"plain failure").error(), "plain failure");
        assert_eq!(resp(401, br#"{"error":"unauthorized"}"#).error(), r#"{"error":"unauthorized"}"#);

        // Oversized chunk headers and huge chunk-size lines must stay bounded.
        let mut huge = std::io::BufReader::new(&b"ffffffff\r\nhello world"[..]);
        assert_eq!(super::read_chunked_capped(&mut huge, 5), b"hello");
        // A valid nonzero chunk with an oversized extension (>128 bytes) must
        // stop at the 128-byte header limit instead of reading the whole line.
        let mut long_hdr = b"5;".to_vec();
        long_hdr.extend(std::iter::repeat_n(b'x', 200));
        long_hdr.extend_from_slice(b"\r\nhello\r\n0\r\n\r\n");
        let mut cursor = std::io::Cursor::new(long_hdr);
        assert!(super::read_chunked_capped(&mut cursor, 64).is_empty());
        assert!(cursor.position() <= 128, "chunk-size line read exceeded 128 bytes: {}", cursor.position());
        let mut multi = std::io::BufReader::new(&b"3\r\nabc\r\n4\r\ndefg\r\n0\r\n\r\n"[..]);
        assert_eq!(super::read_chunked_capped(&mut multi, 5), b"abcde");
    }

    #[cfg(unix)]
    #[test]
    fn exec_interactive_streams_bidirectional_io_resizes_and_validates_ids() {
        use std::io::{Read, Write};
        use std::os::unix::net::UnixListener;

        let dir = std::env::temp_dir().join(format!("kiri-client-iterm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("docker.sock");

        let no_cancel = std::sync::atomic::AtomicBool::new(false);
        assert!(super::exec_interactive_at(&sock, "../evil", &["sh"], None, None, &[], 80, 24, &no_cancel, |_, _| true).is_err());
        assert!(super::exec_interactive_at(&sock, "a b", &["sh"], None, None, &[], 80, 24, &no_cancel, |_, _| true).is_err());
        assert!(super::exec_interactive_at(&sock, "", &["sh"], None, None, &[], 80, 24, &no_cancel, |_, _| true).is_err());
        assert!(super::exec_stream_at(&sock, "../evil", &["sh"], None, None, &[], |_| {}).is_err());

        let listener = UnixListener::bind(&sock).unwrap();
        let server = std::thread::spawn(move || {
            let read_http = |s: &mut std::os::unix::net::UnixStream| {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 512];
                loop {
                    let n = s.read(&mut tmp).unwrap();
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(hdr_end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..hdr_end]);
                        let cl = head
                            .lines()
                            .find_map(|l| l.strip_prefix("Content-Length: ").or_else(|| l.strip_prefix("content-length: ")))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if buf.len() >= hdr_end + 4 + cl {
                            break;
                        }
                    }
                }
                buf
            };

            // 1. POST /containers/c1/exec
            let (mut c1, _) = listener.accept().unwrap();
            let req1 = String::from_utf8(read_http(&mut c1)).unwrap();
            assert!(req1.starts_with("POST /containers/c1/exec HTTP/1.1\r\n"), "{req1}");
            assert!(req1.contains("\"AttachStdin\":true"), "{req1}");
            assert!(req1.contains("\"Tty\":true"), "{req1}");
            assert!(req1.contains("\"ConsoleSize\":[24,80]"), "{req1}");
            c1.write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 11\r\n\r\n{\"Id\":\"e1\"}").unwrap();

            // 2. POST /exec/e1/start (upgrade + immediate banner + echo stdin)
            let (mut c2, _) = listener.accept().unwrap();
            let req2 = String::from_utf8(read_http(&mut c2)).unwrap();
            assert!(req2.starts_with("POST /exec/e1/start HTTP/1.1\r\n"), "{req2}");
            assert!(req2.contains("\"ConsoleSize\":[24,80]"), "{req2}");
            c2.write_all(b"HTTP/1.1 101 UPGRADED\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n$ ").unwrap();
            c2.flush().unwrap();
            let mut in_buf = [0u8; 64];
            let n = c2.read(&mut in_buf).unwrap();
            assert_eq!(&in_buf[..n], b"pwd\r");
            c2.write_all(b"/app\r\n").unwrap();
            c2.flush().unwrap();

            // 3. POST /exec/e1/resize?h=40&w=120
            let (mut c3, _) = listener.accept().unwrap();
            let req3 = String::from_utf8(read_http(&mut c3)).unwrap();
            assert!(req3.starts_with("POST /exec/e1/resize?h=40&w=120 HTTP/1.1\r\n"), "{req3}");
            c3.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}").unwrap();
            drop(c2);

            // 4. GET /exec/e1/json
            let (mut c4, _) = listener.accept().unwrap();
            let req4 = String::from_utf8(read_http(&mut c4)).unwrap();
            assert!(req4.starts_with("GET /exec/e1/json HTTP/1.1\r\n"), "{req4}");
            c4.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 30\r\n\r\n{\"Running\":false,\"ExitCode\":7}").unwrap();
        });

        let sess = super::exec_interactive_at(&sock, "c1", &["sh"], None, None, &["TERM=xterm-256color".into()], 80, 24, &no_cancel, |_, _| true).unwrap();
        let (exec_id, initial, mut reader, mut writer) = sess.split();
        assert_eq!(exec_id, "e1");
        let mut got = initial;
        writer.write_all(b"pwd\r").unwrap();
        writer.flush().unwrap();
        let mut tmp = [0u8; 64];
        while !got.ends_with(b"/app\r\n") {
            let n = reader.read(&mut tmp).unwrap();
            assert!(n > 0, "unexpected EOF before echoed reply: {:?}", String::from_utf8_lossy(&got));
            got.extend_from_slice(&tmp[..n]);
        }
        assert_eq!(got, b"$ /app\r\n");
        super::exec_resize_at(&sock, &exec_id, 120, 40).unwrap();
        drop(reader);
        drop(writer);
        assert_eq!(super::exec_exit_code_at(&sock, &exec_id), Some(7));
        server.join().unwrap();

        // Shared handshake deadline rejects a slow multi-stage upgrade that
        // keeps trickling headers past the total budget.
        let sock2 = dir.join("slow.sock");
        let listener2 = UnixListener::bind(&sock2).unwrap();
        let server2 = std::thread::spawn(move || {
            let (mut c1, _) = listener2.accept().unwrap();
            let mut b = [0u8; 512];
            let _ = c1.read(&mut b);
            c1.write_all(b"HTTP/1.1 201 Created\r\nContent-Length: 11\r\n\r\n{\"Id\":\"e2\"}").unwrap();
            let (mut c2, _) = listener2.accept().unwrap();
            let _ = c2.read(&mut b);
            let _ = c2.write_all(b"HTTP/1.1 101 UPGRADED\r\n");
            let _ = c2.flush();
            std::thread::sleep(std::time::Duration::from_millis(180));
            let _ = c2.write_all(b"Connection: Upgrade\r\n");
            let _ = c2.flush();
            std::thread::sleep(std::time::Duration::from_millis(180));
            let _ = c2.write_all(b"Upgrade: tcp\r\n\r\n");
            let _ = c2.flush();
        });
        let started = std::time::Instant::now();
        let err = super::exec_interactive_at_with_timeout(
            &sock2,
            "c1",
            &["sh"],
            None,
            None,
            &[],
            80,
            24,
            std::time::Duration::from_millis(250),
            &no_cancel,
            |_, _| true,
        )
        .err()
        .expect("expected shared handshake deadline timeout");
        assert_eq!(err.kind(), std::io::ErrorKind::TimedOut, "expected TimedOut, got {err:?}");
        assert!(started.elapsed() < std::time::Duration::from_secs(1), "handshake exceeded deadline: {:?}", started.elapsed());
        server2.join().unwrap();

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stream_response_decodes_chunked_and_rejects_truncation() {
        let ok_resp = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5;ext=1\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        let mut got = Vec::new();
        super::read_stream_response(&ok_resp[..], |r| {
            r.read_to_end(&mut got)?;
            Ok(())
        })
        .unwrap();
        assert_eq!(got, b"hello world");

        let trunc = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhel";
        let err = super::read_stream_response(&trunc[..], |r| {
            let mut b = Vec::new();
            r.read_to_end(&mut b)?;
            Ok(())
        })
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::UnexpectedEof);

        let missing_zero = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n";
        let err = super::read_stream_response(&missing_zero[..], |r| {
            let mut b = Vec::new();
            r.read_to_end(&mut b)?;
            Ok(())
        })
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::UnexpectedEof);

        let exact_trunc = b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nhello";
        let err = super::read_stream_response(&exact_trunc[..], |r| {
            let mut b = Vec::new();
            r.read_to_end(&mut b)?;
            Ok(())
        })
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::UnexpectedEof);

        let err_resp = b"HTTP/1.1 404 Not Found\r\nContent-Length: 27\r\n\r\n{\"message\":\"no such thing\"}";
        let err = super::read_stream_response(&err_resp[..], |_| panic!("must not call body on error")).unwrap_err();
        assert_eq!(err.to_string(), "no such thing");

        // Strict RFC 9112 chunked parsing: reject +hex, bare LF, malformed chunk ext,
        // trailer without colon, truncated 0-chunk, and truncated trailer.
        for bad in [
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n+5\r\nhello\r\n0\r\n\r\n"[..],
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\nhello\r\n0\r\n\r\n"[..],
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5;\r\nhello\r\n0\r\n\r\n"[..],
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5;=bad\r\nhello\r\n0\r\n\r\n"[..],
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5;a=\r\nhello\r\n0\r\n\r\n"[..],
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5;a=x \r\nhello\r\n0\r\n\r\n"[..],
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5;a \r\nhello\r\n0\r\n\r\n"[..],
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5 \r\nhello\r\n0\r\n\r\n"[..],
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\nBadTrailerNoColon\r\n\r\n"[..],
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n"[..],
            &b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\nX-Check: 1"[..],
        ] {
            let res = super::read_stream_response(bad, |r| {
                let mut b = Vec::new();
                r.read_to_end(&mut b)?;
                Ok(())
            });
            assert!(res.is_err(), "must reject malformed/truncated chunked response");
        }
        for ok_ext in [
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5;a=\"x;;y\";flag\r\nhello\r\n0\r\nX-Ok: 1\r\n\r\n".as_bytes(),
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5;a=\"café\"\r\nhello\r\n0\r\n\r\n".as_bytes(),
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5;a=\"caf\xe9\"\r\nhello\r\n0\r\n\r\n",
        ] {
            let mut got2 = Vec::new();
            super::read_stream_response(ok_ext, |r| {
                r.read_to_end(&mut got2)?;
                Ok(())
            })
            .unwrap();
            assert_eq!(got2, b"hello");
        }
    }
}
