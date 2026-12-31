//! Windows-side handler for the opt-in machine host-integration bridge
//! (`--host-bridge`), carried over `kiri hostrelay`'s `OPEN_BRIDGE` stream so
//! WSL `[interop] enabled = false` stays intact.
//!
//! Performs independent defense-in-depth HTTP/1.1, URL, and rate-limit
//! validation on Windows, then executes native Win32 APIs (`ShellExecuteW` for
//! `http://`/`https://` URLs and `CF_UNICODETEXT` clipboard APIs).

#[cfg(windows)]
use std::sync::Arc;
#[cfg(windows)]
use std::sync::atomic::{AtomicUsize, Ordering};
#[cfg(windows)]
use std::sync::mpsc::Receiver;
use std::sync::mpsc::RecvTimeoutError;
#[cfg(windows)]
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[cfg(windows)]
const MAX_CONNS: usize = 16;
const MAX_HEADER_BYTES: usize = 8 * 1024;
const MAX_BODY_BYTES: usize = 1024 * 1024; // 1 MiB
const MAX_URL_BYTES: usize = 4096;
#[cfg(windows)]
const REQ_TIMEOUT: Duration = Duration::from_secs(10);
const REPLY_CHUNK: usize = 64 * 1024;

const OPEN_BURST: u32 = 5;
const OPEN_REFILL: Duration = Duration::from_secs(2);

#[cfg(windows)]
static ACTIVE_CONNS: AtomicUsize = AtomicUsize::new(0);

#[cfg(windows)]
struct Permit;

#[cfg(windows)]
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

#[cfg(windows)]
impl Drop for Permit {
    fn drop(&mut self) {
        ACTIVE_CONNS.fetch_sub(1, Ordering::Release);
    }
}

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
        let added = (elapsed.as_millis() / OPEN_REFILL.as_millis()) as u32;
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

#[cfg(windows)]
fn open_limiter() -> &'static Mutex<RateLimiter> {
    static LIMITER: OnceLock<Mutex<RateLimiter>> = OnceLock::new();
    LIMITER.get_or_init(|| Mutex::new(RateLimiter::new(Instant::now())))
}

/// Validates an `http://` or `https://` URL before handing it to Windows.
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
    if authority.starts_with('-') {
        return Err("URL host is invalid");
    }
    let host = if let Some(after_open) = authority.strip_prefix('[') {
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
        let (h, p) = match authority.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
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

enum BridgeChunk {
    Data(Vec<u8>),
    Eof,
}

trait WinBridgeBackend {
    fn allow_open(&mut self) -> bool;
    fn open_url(&mut self, url: &str) -> Result<(), (u16, String)>;
    fn set_clipboard(&mut self, text: &str) -> Result<(), (u16, String)>;
    fn get_clipboard(&mut self) -> Result<String, (u16, String)>;
}

#[cfg(windows)]
struct NativeWinBackend;

#[cfg(windows)]
impl WinBridgeBackend for NativeWinBackend {
    fn allow_open(&mut self) -> bool {
        open_limiter()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .try_take(Instant::now())
    }

    fn open_url(&mut self, url: &str) -> Result<(), (u16, String)> {
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows::core::{HSTRING, PCWSTR, w};
        use windows_sys::Win32::System::Com::{
            COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
        };
        // SAFETY: `url` is validated http(s):// with no NUL bytes or control chars.
        // Win32 documents COM STA initialization as required on worker threads
        // calling ShellExecuteW; uninitialize only when CoInitializeEx succeeded.
        let res = unsafe {
            let com = CoInitializeEx(std::ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32);
            let out = ShellExecuteW(
                None,
                w!("open"),
                &HSTRING::from(url),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
            if com >= 0 {
                CoUninitialize();
            }
            out
        };
        if res.0 as isize > 32 {
            Ok(())
        } else {
            Err((502, format!("ShellExecuteW failed (code {})", res.0 as isize)))
        }
    }

    fn set_clipboard(&mut self, text: &str) -> Result<(), (u16, String)> {
        use windows_sys::Win32::Foundation::GlobalFree;
        use windows_sys::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
        use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
        use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE};
        const CF_UNICODETEXT: u32 = 13;

        // SAFETY: OpenClipboard with a valid non-null message-only owner HWND is
        // required by Win32 so EmptyClipboard sets a valid owner before
        // SetClipboardData; destroying the owner window afterwards leaves the
        // rendered CF_UNICODETEXT data intact in system memory. GlobalAlloc memory
        // transfers ownership to Windows iff SetClipboardData succeeds.
        unsafe {
            let class_name: Vec<u16> = "STATIC\0".encode_utf16().collect();
            let hwnd = CreateWindowExW(
                0,
                class_name.as_ptr(),
                std::ptr::null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                0,
                0,
                std::ptr::null(),
            );
            if hwnd == 0 {
                return Err((502, "could not create clipboard owner window".to_owned()));
            }
            let mut opened = false;
            for _ in 0..10 {
                if OpenClipboard(hwnd) != 0 {
                    opened = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            if !opened {
                DestroyWindow(hwnd);
                return Err((503, "could not open Windows clipboard".to_owned()));
            }
            if EmptyClipboard() == 0 {
                CloseClipboard();
                DestroyWindow(hwnd);
                return Err((502, "could not clear Windows clipboard".to_owned()));
            }
            if text.is_empty() {
                CloseClipboard();
                DestroyWindow(hwnd);
                return Ok(());
            }
            let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
            let bytes = wide.len().saturating_mul(std::mem::size_of::<u16>());
            let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
            if hmem.is_null() {
                CloseClipboard();
                DestroyWindow(hwnd);
                return Err((502, "could not allocate Windows clipboard memory".to_owned()));
            }
            let dst = GlobalLock(hmem) as *mut u16;
            if dst.is_null() {
                GlobalFree(hmem);
                CloseClipboard();
                DestroyWindow(hwnd);
                return Err((502, "could not lock Windows clipboard memory".to_owned()));
            }
            std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
            GlobalUnlock(hmem);
            let ok = SetClipboardData(CF_UNICODETEXT, hmem as isize) != 0;
            if !ok {
                GlobalFree(hmem);
            }
            CloseClipboard();
            DestroyWindow(hwnd);
            if ok {
                Ok(())
            } else {
                Err((502, "SetClipboardData failed".to_owned()))
            }
        }
    }

    fn get_clipboard(&mut self) -> Result<String, (u16, String)> {
        use windows_sys::Win32::System::DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard};
        use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
        const CF_UNICODETEXT: u32 = 13;

        // SAFETY: clipboard is opened, locked, bounded by GlobalSize, decoded, and closed.
        unsafe {
            let mut opened = false;
            for _ in 0..10 {
                if OpenClipboard(0) != 0 {
                    opened = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            if !opened {
                return Err((503, "could not open Windows clipboard".to_owned()));
            }
            let h = GetClipboardData(CF_UNICODETEXT);
            if h == 0 {
                CloseClipboard();
                return Ok(String::new());
            }
            let alloc_bytes = GlobalSize(h as _);
            let p = GlobalLock(h as _) as *const u16;
            if p.is_null() {
                CloseClipboard();
                return Err((502, "could not lock Windows clipboard memory".to_owned()));
            }
            let max_u16 = alloc_bytes / std::mem::size_of::<u16>();
            let cap_u16 = max_u16.min(MAX_BODY_BYTES + 1);
            let slice = std::slice::from_raw_parts(p, cap_u16);
            let nul_pos = slice.iter().position(|&c| c == 0);
            let text_res = match nul_pos {
                Some(len) => {
                    let s = String::from_utf16_lossy(&slice[..len]);
                    if s.len() > MAX_BODY_BYTES {
                        Err((413, "host clipboard exceeds 1 MiB limit".to_owned()))
                    } else {
                        Ok(s)
                    }
                }
                None if max_u16 > MAX_BODY_BYTES => Err((413, "host clipboard exceeds 1 MiB limit".to_owned())),
                None => {
                    let s = String::from_utf16_lossy(slice);
                    if s.len() > MAX_BODY_BYTES {
                        Err((413, "host clipboard exceeds 1 MiB limit".to_owned()))
                    } else {
                        Ok(s)
                    }
                }
            };
            GlobalUnlock(h as _);
            CloseClipboard();
            text_res
        }
    }
}

fn format_response(status: u16, body: &[u8]) -> Vec<u8> {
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
    let mut out = Vec::with_capacity(head.len() + body.len());
    out.extend_from_slice(head.as_bytes());
    out.extend_from_slice(body);
    out
}

fn handle_chunks_with<F>(
    mut recv_next: impl FnMut(Duration) -> Result<BridgeChunk, RecvTimeoutError>,
    mut write_chunk: F,
    mut finish: impl FnMut(),
    backend: &mut impl WinBridgeBackend,
    timeout: Duration,
) where
    F: FnMut(&[u8]) -> bool,
{
    let send_reply = |write_chunk: &mut F, resp: &[u8]| {
        for chunk in resp.chunks(REPLY_CHUNK) {
            if !write_chunk(chunk) {
                return;
            }
        }
    };
    let deadline = Instant::now() + timeout;
    let mut buf: Vec<u8> = Vec::with_capacity(512);
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            if pos > MAX_HEADER_BYTES {
                send_reply(&mut write_chunk, &format_response(431, b"request headers too large"));
                finish();
                return;
            }
            break pos;
        }
        if buf.len() > MAX_HEADER_BYTES + 4 {
            send_reply(&mut write_chunk, &format_response(431, b"request headers too large"));
            finish();
            return;
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            send_reply(&mut write_chunk, &format_response(408, b"request timed out"));
            finish();
            return;
        }
        match recv_next(rem) {
            Ok(BridgeChunk::Data(chunk)) => buf.extend_from_slice(&chunk),
            Ok(BridgeChunk::Eof) | Err(RecvTimeoutError::Disconnected) => {
                send_reply(&mut write_chunk, &format_response(400, b"incomplete HTTP request"));
                finish();
                return;
            }
            Err(RecvTimeoutError::Timeout) => {
                send_reply(&mut write_chunk, &format_response(408, b"request timed out"));
                finish();
                return;
            }
        }
    };

    let Ok(head) = std::str::from_utf8(&buf[..header_end]) else {
        send_reply(&mut write_chunk, &format_response(400, b"invalid UTF-8 in HTTP headers"));
        finish();
        return;
    };
    let mut lines = head.split("\r\n");
    let Some(req_line) = lines.next() else {
        send_reply(&mut write_chunk, &format_response(400, b"missing request line"));
        finish();
        return;
    };
    let mut parts = req_line.split(' ');
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");
    let version = parts.next().unwrap_or("");
    if method.is_empty() || path.is_empty() || parts.next().is_some() || !matches!(version, "HTTP/1.1" | "HTTP/1.0") {
        send_reply(&mut write_chunk, &format_response(400, b"malformed HTTP request line"));
        finish();
        return;
    }

    let mut content_length: Option<usize> = None;
    let mut expect_100 = false;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((name, val)) = line.split_once(':') else {
            send_reply(&mut write_chunk, &format_response(400, b"malformed HTTP header"));
            finish();
            return;
        };
        let name = name.trim();
        let val = val.trim();
        if name.eq_ignore_ascii_case("transfer-encoding") {
            send_reply(&mut write_chunk, &format_response(501, b"Transfer-Encoding is not supported"));
            finish();
            return;
        }
        if name.eq_ignore_ascii_case("expect") && val.eq_ignore_ascii_case("100-continue") {
            expect_100 = true;
        }
        if name.eq_ignore_ascii_case("content-length") {
            if content_length.is_some() {
                send_reply(&mut write_chunk, &format_response(400, b"duplicate Content-Length header"));
                finish();
                return;
            }
            if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
                send_reply(&mut write_chunk, &format_response(400, b"invalid Content-Length header"));
                finish();
                return;
            }
            let Ok(n) = val.parse::<usize>() else {
                send_reply(&mut write_chunk, &format_response(413, b"Content-Length exceeds limit"));
                finish();
                return;
            };
            if n > MAX_BODY_BYTES {
                send_reply(&mut write_chunk, &format_response(413, b"request body exceeds 1 MiB limit"));
                finish();
                return;
            }
            content_length = Some(n);
        }
    }

    if method == "POST" && content_length.is_none() {
        send_reply(&mut write_chunk, &format_response(411, b"Content-Length header is required"));
        finish();
        return;
    }
    let body_len = content_length.unwrap_or(0);
    if method == "GET" && body_len > 0 {
        send_reply(&mut write_chunk, &format_response(400, b"GET request must not carry a body"));
        finish();
        return;
    }
    let body_start = header_end + 4;
    let already = &buf[body_start..];
    if already.len() > body_len {
        send_reply(&mut write_chunk, &format_response(400, b"request body exceeds Content-Length"));
        finish();
        return;
    }
    if expect_100 && body_len > already.len() {
        let _ = write_chunk(b"HTTP/1.1 100 Continue\r\n\r\n");
    }
    let mut body = Vec::with_capacity(body_len);
    body.extend_from_slice(already);
    while body.len() < body_len {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            send_reply(&mut write_chunk, &format_response(408, b"request timed out"));
            finish();
            return;
        }
        match recv_next(rem) {
            Ok(BridgeChunk::Data(chunk)) => {
                if body.len() + chunk.len() > body_len {
                    send_reply(&mut write_chunk, &format_response(400, b"request body exceeds Content-Length"));
                    finish();
                    return;
                }
                body.extend_from_slice(&chunk);
            }
            Ok(BridgeChunk::Eof) | Err(RecvTimeoutError::Disconnected) => {
                send_reply(&mut write_chunk, &format_response(400, b"unexpected EOF while reading request body"));
                finish();
                return;
            }
            Err(RecvTimeoutError::Timeout) => {
                send_reply(&mut write_chunk, &format_response(408, b"request timed out"));
                finish();
                return;
            }
        }
    }

    let reply = match (method, path) {
        ("POST", "/open") => match std::str::from_utf8(&body) {
            Err(_) => format_response(400, b"URL must be valid UTF-8"),
            Ok(raw_url) => match validate_open_url(raw_url) {
                Err(msg) => format_response(400, msg.as_bytes()),
                Ok(url) => {
                    if !backend.allow_open() {
                        format_response(429, b"rate limit exceeded for host URL opens")
                    } else {
                        match backend.open_url(url) {
                            Ok(()) => format_response(200, b"ok\n"),
                            Err((code, msg)) => format_response(code, msg.as_bytes()),
                        }
                    }
                }
            },
        },
        ("POST", "/clipboard") => match std::str::from_utf8(&body) {
            Err(_) => format_response(400, b"clipboard content must be valid UTF-8"),
            Ok(text) => match backend.set_clipboard(text) {
                Ok(()) => format_response(200, b"ok\n"),
                Err((code, msg)) => format_response(code, msg.as_bytes()),
            },
        },
        ("GET", "/clipboard") => match backend.get_clipboard() {
            Ok(text) => format_response(200, text.as_bytes()),
            Err((code, msg)) => format_response(code, msg.as_bytes()),
        },
        (_, "/open" | "/clipboard") => format_response(405, b"method not allowed"),
        _ => format_response(404, b"not found"),
    };
    send_reply(&mut write_chunk, &reply);
    finish();
}

/// Spawns a bounded worker thread to handle one `OPEN_BRIDGE` stream from WSL.
#[cfg(windows)]
pub fn serve_framed(id: u32, rx: Receiver<crate::hostrelay::Op>, out: crate::hostrelay::Out, conns: Arc<crate::hostrelay::Conns>) {
    use crate::hostrelay::{self, CLOSE, DATA, EOF, Op};
    let Some(permit) = Permit::try_acquire() else {
        conns.close(id);
        let _ = hostrelay::send(&out, CLOSE, id, &[]);
        return;
    };
    let out_err = out.clone();
    let conns_err = conns.clone();
    if std::thread::Builder::new()
        .name("kiri-win-host-bridge".into())
        .spawn(move || {
            let _permit = permit;
            let mut backend = NativeWinBackend;
            let out_w = out.clone();
            handle_chunks_with(
                |wait| {
                    rx.recv_timeout(wait).map(|op| match op {
                        Op::Data(d) => BridgeChunk::Data(d),
                        Op::Eof => BridgeChunk::Eof,
                    })
                },
                |chunk| hostrelay::send(&out_w, DATA, id, chunk).is_ok(),
                || {
                    let _ = hostrelay::send(&out, EOF, id, &[]);
                },
                &mut backend,
                REQ_TIMEOUT,
            );
            conns.close(id);
        })
        .is_err()
    {
        conns_err.close(id);
        let _ = hostrelay::send(&out_err, CLOSE, id, &[]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::sync_channel;

    struct MockWinBackend {
        opened: Vec<String>,
        clipboard: String,
        limiter: RateLimiter,
        now: Instant,
    }

    impl MockWinBackend {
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

    impl WinBridgeBackend for MockWinBackend {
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

    fn run_chunks(backend: &mut MockWinBackend, chunks: &[&[u8]], timeout: Duration) -> String {
        let (tx, rx) = sync_channel(16);
        for c in chunks {
            tx.send(BridgeChunk::Data(c.to_vec())).unwrap();
        }
        tx.send(BridgeChunk::Eof).unwrap();
        let mut resp = Vec::new();
        let mut finished = false;
        handle_chunks_with(
            |w| rx.recv_timeout(w),
            |c| {
                resp.extend_from_slice(c);
                true
            },
            || finished = true,
            backend,
            timeout,
        );
        assert!(finished);
        String::from_utf8(resp).unwrap()
    }

    #[test]
    fn windows_host_bridge_handles_framed_http_clipboard_urls_and_limits() {
        let mut b = MockWinBackend::new();
        let msg = "caf\u{00e9} \u{2713}";
        let req = format!(
            "POST /clipboard HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{}",
            msg.len(),
            msg
        );
        let r = run_chunks(&mut b, &[req.as_bytes()], Duration::from_secs(2));
        assert!(r.starts_with("HTTP/1.1 200 OK\r\n"), "{r}");
        assert_eq!(b.clipboard, msg);

        let r2 = run_chunks(&mut b, &[b"GET /clipboard HTTP/1.1\r\nHost: localhost\r\n\r\n"], Duration::from_secs(2));
        assert!(r2.ends_with(&format!("\r\n\r\n{msg}")), "{r2}");

        // Missing Content-Length on POST must return 411 Length Required.
        let r411 = run_chunks(&mut b, &[b"POST /clipboard HTTP/1.1\r\nHost: localhost\r\n\r\n"], Duration::from_secs(2));
        assert!(r411.starts_with("HTTP/1.1 411 Length Required\r\n"), "{r411}");

        // Rate limiting and URL validation on Windows side.
        assert!(validate_open_url("https://example.com/ok").is_ok());
        assert!(validate_open_url("http://[::1]:8080/ok").is_ok());
        assert!(validate_open_url("https://trusted.com@evil.com/").is_err());
        assert!(validate_open_url("http://[1234]/").is_err());
        assert!(validate_open_url("http://example.test:65536/").is_err());
        assert!(validate_open_url("http://example.test:0/").is_err());
        assert!(validate_open_url("ms-msdt:/id").is_err());
        let open_req = b"POST /open HTTP/1.1\r\nContent-Length: 22\r\n\r\nhttps://example.com/ok";
        for _ in 0..OPEN_BURST {
            assert!(run_chunks(&mut b, &[open_req], Duration::from_secs(2)).starts_with("HTTP/1.1 200 OK\r\n"));
        }
        assert!(run_chunks(&mut b, &[open_req], Duration::from_secs(2)).starts_with("HTTP/1.1 429 "));
    }
}
