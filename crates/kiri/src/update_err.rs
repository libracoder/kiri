//! Plain-language error formatting for update feed and artifact fetches when a
//! TLS handshake fails before a secure session starts. Shared by `crates/kiri`
//! and `crates/kiri-win` (via `#[path]`).

#![allow(dead_code)]

use std::io;

const TLS_MARKERS: &[&str] = &[
    "invalidcontenttype",
    "corrupt message",
    "corruptmessage",
    "handshake",
    "tlsv1",
    "tls1",
    "sslv2",
    "sslv3",
    "openssl",
    "libressl",
    "rustls",
    "schannel",
    "close_notify",
    "received fatal alert",
    "inappropriate message",
    "no certificates presented",
    "peer sent no certificates",
    "tls required",
    "curl: (35)",
];

fn contains_ascii_word(haystack_lower: &str, word: &str) -> bool {
    let bytes = haystack_lower.as_bytes();
    let mut start = 0;
    while let Some(rel) = haystack_lower[start..].find(word) {
        let idx = start + rel;
        let end = idx + word.len();
        let left_ok = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        start = idx + 1;
    }
    false
}

/// Extracts the hostname from a URL (stripping scheme, userinfo, port, path,
/// query, and fragment), returning `None` when no network host is present.
pub fn extract_host(url: &str) -> Option<&str> {
    let trimmed = url.trim();
    let (_, after_scheme) = trimmed.split_once("://")?;
    if after_scheme.starts_with('/') {
        return None;
    }
    let authority_end = after_scheme.find(['/', '?', '#']).unwrap_or(after_scheme.len());
    let authority = &after_scheme[..authority_end];
    let hostport = authority.rsplit('@').next().unwrap_or(authority);
    if hostport.is_empty() {
        return None;
    }
    let host = if let Some(rest) = hostport.strip_prefix('[') {
        rest.split(']').next().filter(|h| !h.is_empty())?
    } else {
        hostport.split_once(':').map_or(hostport, |(h, _)| h)
    };
    (!host.is_empty()).then_some(host)
}

/// Plain-language message shown when a TLS handshake fails before a secure
/// session can be established.
pub fn blocked_tls_message(url: &str) -> String {
    let host = extract_host(url).unwrap_or("the update server");
    format!(
        "Couldn't reach {host}: the connection was interrupted before a secure session started. A firewall, VPN or web filter may be blocking it."
    )
}

fn is_https_target(url: &str) -> bool {
    let trimmed = url.trim();
    if let Some((scheme, _)) = trimmed.split_once("://") {
        scheme.eq_ignore_ascii_case("https")
    } else {
        !trimmed.is_empty() && !trimmed.contains(':') && !trimmed.contains('/')
    }
}

/// Whether `msg` indicates a TLS handshake or pre-session security-layer
/// failure. When `before_headers` is `true` for an HTTPS target, `UnexpectedEof`
/// is also treated as a pre-session handshake failure.
pub fn is_tls_handshake_error_text(url: &str, msg: &str, before_headers: bool) -> bool {
    let lower = msg.to_ascii_lowercase();
    if TLS_MARKERS.iter().any(|m| lower.contains(m))
        || contains_ascii_word(&lower, "tls")
        || contains_ascii_word(&lower, "ssl")
    {
        return true;
    }
    before_headers
        && is_https_target(url)
        && (lower.contains("unexpectedeof")
            || lower.contains("unexpected eof")
            || lower.contains("unexpected end of file"))
}

/// Whether `err` represents a TLS handshake or pre-session failure for `url`.
pub fn is_tls_handshake_io_error(url: &str, err: &io::Error, before_headers: bool) -> bool {
    if before_headers && err.kind() == io::ErrorKind::UnexpectedEof && is_https_target(url) {
        return true;
    }
    is_tls_handshake_error_text(url, &err.to_string(), before_headers)
}

/// Translates `err` to the plain-language blocked-host message when it failed
/// at the TLS handshake layer, preserving other errors untouched.
pub fn format_io_error(url: &str, err: io::Error, before_headers: bool) -> io::Error {
    if is_tls_handshake_io_error(url, &err, before_headers) {
        io::Error::other(blocked_tls_message(url))
    } else {
        err
    }
}

/// Formats a Windows `curl.exe` failure (`exit_code` and `stderr`), turning
/// `CURLE_SSL_CONNECT_ERROR` (35) and SSL/TLS handshake errors into the shared
/// plain-language message while leaving HTTP status, DNS, and certificate
/// verification errors distinct.
pub fn format_curl_error(url: &str, exit_code: Option<i32>, stderr: &[u8], fallback: &str) -> String {
    let raw = String::from_utf8_lossy(stderr)
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or(fallback)
        .to_owned();
    // curl exit 60 is CURLE_PEER_FAILED_VERIFICATION (certificate trust),
    // distinct from exit 35 CURLE_SSL_CONNECT_ERROR (TLS handshake failure).
    if exit_code == Some(60) {
        return raw;
    }
    if exit_code == Some(35) || is_tls_handshake_error_text(url, &raw, true) {
        return blocked_tls_message(url);
    }
    raw
}
