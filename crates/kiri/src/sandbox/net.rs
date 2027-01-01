//! A box's network: the way out and the ways in.
//!
//! A box's VM has no network card. Its only way out is `127.0.0.1:1044`,
//! which the agent relays over vsock to [`serve_egress`] here: a strict L7
//! HTTP/1.x proxy that enforces default-deny allowlists + explicit denylists
//! (deny always wins across all ports), resolves names on the host, refuses
//! every loopback, private, link-local, NAT64, 6to4, and metadata address,
//! rejects HTTP request smuggling (bare LF, control chars, conflicting framing,
//! pipelined trailing bytes), normalizes paths before matching, verifies inner
//! `Host:` against the `CONNECT` authority, inspects `3xx` redirects past any
//! `1xx` informational headers, injects upstream secrets only into approved
//! headers on the outbound leg, and scrubs reflected secret values on the
//! inbound leg.
//!
//! Active egress streams are bounded (`MAX_CONCURRENT_EGRESS`) and tracked in
//! [`EgressTracker`] so live policy tightening (`kiri box policy deny` /
//! `offline`) and teardown immediately sever open connections.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rcgen::{
    BasicConstraints, CertificateParams, CidrSubnet, DnType, ExtendedKeyUsagePurpose,
    GeneralSubtree, IsCa, Issuer, KeyPair, KeyUsagePurpose, NameConstraints,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName};
use serde::{Deserialize, Serialize};

use super::wire::{BoxInfo, now_secs, read_info};

/// The agent's port for connections into the VM (host to container, with
/// what comes back framed).
pub const RELAY_FRAMED_PORT: u32 = 1030;
/// Where the box's proxy is, inside the box.
pub const PROXY: &str = "http://127.0.0.1:1044";
/// The box's authority's certificate, inside the box.
pub const CA_IN_BOX: &str = "/usr/local/share/ca-certificates/kiri-box.crt";
/// Read-only virtiofs path where the CA cert is mounted for `--read-only-rootfs` boxes.
pub const CA_RO_MOUNT_DIR: &str = "/run/kiri-box-ca";
pub const CA_RO_MOUNT_FILE: &str = "/run/kiri-box-ca/kiri-box.crt";

/// Maximum concurrent egress proxy connections per box (bounds host threads & FDs).
pub const MAX_CONCURRENT_EGRESS: usize = 32;
/// Maximum time allowed for the initial HTTP request head / TLS handshake.
const HEADER_TIMEOUT: Duration = Duration::from_secs(15);
/// Idle timeout once a tunnel or body transfer is active.
const IDLE: Duration = Duration::from_secs(300);
const MAX_HEAD_BYTES: usize = 65536;
const MAX_HISTORY_BYTES: u64 = 16 << 20; // 16 MiB cap on host telemetry log

// --- active egress tracking & revocation ---------------------------------------------------

struct TrackedConn {
    boxside: File,
    upstream: Option<TcpStream>,
}

enum RegisterError {
    Closed,
    Full,
}

/// Tracks active egress proxy connections for one sandbox so live policy
/// tightening (`offline` / `deny`) and ordered teardown can immediately sever
/// open tunnels while bounding concurrent host threads and descriptors.
pub struct EgressTracker {
    closed: AtomicBool,
    next_id: AtomicU64,
    conns: Mutex<HashMap<u64, TrackedConn>>,
}

impl Default for EgressTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl EgressTracker {
    pub fn new() -> Self {
        Self {
            closed: AtomicBool::new(false),
            next_id: AtomicU64::new(1),
            conns: Mutex::new(HashMap::new()),
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    fn register(self: &Arc<Self>, boxside: &File) -> io::Result<Result<EgressGuard, RegisterError>> {
        let mut g = self.conns.lock().unwrap_or_else(|e| e.into_inner());
        if self.closed.load(Ordering::Acquire) {
            return Ok(Err(RegisterError::Closed));
        }
        if g.len() >= MAX_CONCURRENT_EGRESS {
            return Ok(Err(RegisterError::Full));
        }
        let dup = boxside.try_clone()?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        g.insert(id, TrackedConn { boxside: dup, upstream: None });
        Ok(Ok(EgressGuard { tracker: self.clone(), id }))
    }

    fn attach_upstream(&self, id: u64, up: &TcpStream) -> io::Result<bool> {
        let dup = up.try_clone()?;
        let mut g = self.conns.lock().unwrap_or_else(|e| e.into_inner());
        if self.closed.load(Ordering::Acquire) {
            return Ok(false);
        }
        if let Some(slot) = g.get_mut(&id) {
            slot.upstream = Some(dup);
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Immediately shuts down all currently active egress connections (used by
    /// `kiri box policy deny` and `kiri box policy offline`).
    pub fn revoke_all(&self) -> usize {
        let drained: Vec<TrackedConn> = {
            let mut g = self.conns.lock().unwrap_or_else(|e| e.into_inner());
            g.drain().map(|(_, v)| v).collect()
        };
        let count = drained.len();
        for c in drained {
            // SAFETY: `c.boxside` is an owned socket descriptor.
            unsafe { libc::shutdown(c.boxside.as_raw_fd(), libc::SHUT_RDWR) };
            if let Some(u) = c.upstream {
                let _ = u.shutdown(Shutdown::Both);
            }
        }
        count
    }

    /// Permanently closes egress for teardown: rejects all new connections and
    /// immediately severs every open tunnel.
    pub fn close_permanently(&self) -> usize {
        self.closed.store(true, Ordering::Release);
        self.revoke_all()
    }

    pub fn active_count(&self) -> usize {
        self.conns.lock().unwrap_or_else(|e| e.into_inner()).len()
    }
}

struct EgressGuard {
    tracker: Arc<EgressTracker>,
    id: u64,
}

impl EgressGuard {
    fn attach_upstream(&self, up: &TcpStream) -> io::Result<bool> {
        self.tracker.attach_upstream(self.id, up)
    }
}

impl Drop for EgressGuard {
    fn drop(&mut self) {
        self.tracker
            .conns
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}

// --- secrets & policy rules ----------------------------------------------------------------

/// One secret: `$name` in the box holds `placeholder`; outbound requests to
/// `hosts` matching optional `header`, `methods`, and `paths` scopes carry
/// `value` instead. Kept in the box's `secrets.json` (0600), never in
/// `box.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Secret {
    pub name: String,
    pub placeholder: String,
    pub value: String,
    pub hosts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub methods: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
}

/// Ensures a secret value cannot inject HTTP header delimiters or control bytes.
fn is_valid_header_secret_value(v: &str) -> bool {
    !v.bytes()
        .any(|b| b == b'\r' || b == b'\n' || b == 0 || (b < 0x20 && b != b'\t') || b == 0x7f)
}

/// `NAME=ENV@host1,host2[;header=HDR][;methods=POST,GET][;paths=/v1/*]`.
pub fn parse_secret(spec: &str) -> io::Result<Secret> {
    let bad = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "--secret takes NAME=HOST_ENV@host1,host2[;header=HDR][;methods=POST,GET][;paths=/v1/*]",
        )
    };
    let (main_part, meta_part) = match spec.split_once(';') {
        Some((m, rest)) => (m, Some(rest)),
        None => (spec, None),
    };
    let (name, rest) = main_part.split_once('=').ok_or_else(bad)?;
    let (env, hosts) = rest.split_once('@').ok_or_else(bad)?;
    let ok = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !ok(name) || !ok(env) {
        return Err(bad());
    }
    let hosts: Vec<String> = hosts
        .split(',')
        .map(|h| h.trim().to_ascii_lowercase())
        .filter(|h| !h.is_empty())
        .collect();
    if hosts.is_empty() || hosts.iter().any(|h| !valid_host_pattern(h)) {
        return Err(bad());
    }
    let mut header = None;
    let mut methods = Vec::new();
    let mut paths = Vec::new();
    if let Some(meta) = meta_part {
        for kv in meta.split(';').filter(|s| !s.is_empty()) {
            let (k, v) = kv.split_once('=').ok_or_else(bad)?;
            match k.trim().to_ascii_lowercase().as_str() {
                "header" => {
                    let h = v.trim().to_ascii_lowercase();
                    if h.is_empty() || !h.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
                        return Err(bad());
                    }
                    header = Some(h);
                }
                "methods" | "method" => {
                    for m in v.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        if !m.chars().all(|c| c.is_ascii_alphabetic()) {
                            return Err(bad());
                        }
                        methods.push(m.to_ascii_uppercase());
                    }
                }
                "paths" | "path" => {
                    for p in v.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        if parse_path_rule(p).is_none() {
                            return Err(bad());
                        }
                        paths.push(p.to_owned());
                    }
                }
                _ => return Err(bad()),
            }
        }
    }
    let value = std::env::var(env).map_err(|_| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("--secret {name}: ${env} is not set on this host"),
        )
    })?;
    if !is_valid_header_secret_value(&value) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "--secret {name}: ${env} contains CR/LF or control characters forbidden in HTTP headers"
            ),
        ));
    }
    let mut rand = [0u8; 12];
    File::open("/dev/urandom")?.read_exact(&mut rand)?;
    let placeholder = format!(
        "kiri-secret-{}-{}",
        name.to_ascii_lowercase(),
        rand.iter().map(|b| format!("{b:02x}")).collect::<String>()
    );
    Ok(Secret {
        name: name.to_owned(),
        placeholder,
        value,
        hosts,
        header,
        methods,
        paths,
    })
}

/// Parsed allow or deny L7 rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyRule {
    pub method: Option<String>,
    pub host: String,
    pub port: Option<u16>,
    pub path: Option<String>,
    pub path_is_prefix: bool,
}

impl PolicyRule {
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if s.is_empty() {
            return None;
        }
        let (method, rest) = match s.split_once(char::is_whitespace) {
            Some((m, r)) => {
                let m = m.trim();
                let r = r.trim();
                if m.is_empty() || r.is_empty() || !m.chars().all(|c| c.is_ascii_alphabetic()) {
                    return None;
                }
                (Some(m.to_ascii_uppercase()), r)
            }
            None => (None, s),
        };
        if rest == "*" {
            return Some(PolicyRule {
                method,
                host: "*".to_owned(),
                port: None,
                path: None,
                path_is_prefix: false,
            });
        }
        let (authority, path, path_is_prefix) = match rest.find('/') {
            Some(idx) => {
                let (a, p) = rest.split_at(idx);
                let (norm, is_prefix) = parse_path_rule(p)?;
                (a, Some(norm), is_prefix)
            }
            None => (rest, None, false),
        };
        let authority_lc = authority.to_ascii_lowercase();
        if !valid_host_pattern(&authority_lc) {
            return None;
        }
        let (h, p) = split_port(&authority_lc);
        let port = match p {
            Some(ps) => Some(ps.parse::<u16>().ok().filter(|&n| n > 0)?),
            None => None,
        };
        Some(PolicyRule {
            method,
            host: h.trim_end_matches('.').to_owned(),
            port,
            path,
            path_is_prefix,
        })
    }

    pub fn is_l7_scoped(&self) -> bool {
        self.method.is_some() || self.path.is_some()
    }

    fn host_matches(&self, host: &str) -> bool {
        if self.host == "*" {
            return true;
        }
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        match self.host.strip_prefix("*.") {
            Some(suffix) => {
                host.len() > suffix.len()
                    && host.ends_with(suffix)
                    && host.as_bytes()[host.len() - suffix.len() - 1] == b'.'
            }
            None => host == self.host,
        }
    }

    /// Allow matching: without an explicit port, covers standard HTTP/HTTPS (80, 443).
    pub fn matches_host_port(&self, host: &str, port: u16) -> bool {
        let port_ok = match self.port {
            Some(p) => p == port,
            None => self.host == "*" || port == 80 || port == 443,
        };
        port_ok && self.host_matches(host)
    }

    /// Deny matching: without an explicit port, a deny rule covers EVERY port
    /// so denying `bad.example.com` blocks `bad.example.com:8443` too.
    pub fn matches_host_port_for_deny(&self, host: &str, port: u16) -> bool {
        let port_ok = self.port.is_none_or(|p| p == port);
        port_ok && self.host_matches(host)
    }

    pub fn matches_l7_with_port_mode(
        &self,
        method: &str,
        host: &str,
        port: u16,
        canonical_path: &str,
        is_deny: bool,
    ) -> bool {
        let hp_ok = if is_deny {
            self.matches_host_port_for_deny(host, port)
        } else {
            self.matches_host_port(host, port)
        };
        if !hp_ok {
            return false;
        }
        if let Some(m) = &self.method
            && !m.eq_ignore_ascii_case(method)
        {
            return false;
        }
        if let Some(pat) = &self.path {
            let matched = if self.path_is_prefix {
                canonical_path.starts_with(pat.as_str())
            } else {
                canonical_path == pat
            };
            if !matched {
                return false;
            }
        }
        true
    }
}

/// Validates and canonicalizes an origin-form HTTP request target before L7
/// policy and secret-scope matching.
///
/// Rejects:
/// - non-origin-form targets (must start with `/`, rejects `https://...` smuggling)
/// - fragments (`#`), backslashes (`\`), double slashes (`//`), control chars, whitespace
/// - percent-encoded dots (`%2e`/`%2E`), slashes (`%2f`/`%2F`), backslashes (`%5c`/`%5C`), NUL (`%00`), or invalid `%` escapes
/// - any `.` or `..` path segment
///
/// Decodes unreserved ASCII (`A-Z a-z 0-9 - _ ~`) and RFC 3986 sub-delims
/// (`@ : ! $ & ' ( ) * + , ; =`) into one canonical form shared by both
/// policy rules and incoming requests, so `/%40evil/pkg` normalizes to
/// `/@evil/pkg` and `/m%3Adelete` normalizes to `/m:delete`.
pub fn normalize_and_validate_path(raw_target: &str) -> Result<String, &'static str> {
    if !raw_target.starts_with('/') {
        return Err("request target must be origin-form starting with '/'");
    }
    if raw_target
        .bytes()
        .any(|b| b < 0x21 || b >= 0x7f || b == b'\\' || b == b'#')
    {
        return Err("request target contains forbidden characters");
    }
    let path_part = raw_target.split('?').next().unwrap_or(raw_target);
    if path_part
        .bytes()
        .any(|b| matches!(b, b'[' | b']' | b'{' | b'}' | b'|' | b'^'))
    {
        return Err("request path contains forbidden characters");
    }
    if path_part.contains("//") {
        return Err("request path contains ambiguous '//' segment");
    }
    let bytes = path_part.as_bytes();
    let mut decoded = String::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return Err("malformed percent-encoding in request path");
            }
            let hi = hex_val(bytes[i + 1]).ok_or("malformed percent-encoding in request path")?;
            let lo = hex_val(bytes[i + 2]).ok_or("malformed percent-encoding in request path")?;
            let val = (hi << 4) | lo;
            if val == 0 || val == b'/' || val == b'\\' || val == b'.' || val < 0x20 || val == 0x7f {
                return Err("forbidden percent-encoded character in request path");
            }
            if val.is_ascii_alphanumeric()
                || matches!(
                    val,
                    b'-' | b'_'
                        | b'~'
                        | b'@'
                        | b':'
                        | b'!'
                        | b'$'
                        | b'&'
                        | b'\''
                        | b'('
                        | b')'
                        | b'*'
                        | b'+'
                        | b','
                        | b';'
                        | b'='
                )
            {
                decoded.push(val as char);
            } else {
                decoded.push('%');
                decoded.push((bytes[i + 1] as char).to_ascii_uppercase());
                decoded.push((bytes[i + 2] as char).to_ascii_uppercase());
            }
            i += 3;
        } else {
            decoded.push(bytes[i] as char);
            i += 1;
        }
    }
    if decoded.contains("//") {
        return Err("normalized path contains '//'");
    }
    for seg in decoded.split('/').skip(1) {
        if seg == "." || seg == ".." {
            return Err("dot segments ('.' / '..') are forbidden in request path");
        }
    }
    Ok(decoded)
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Parses and canonicalizes a policy/secret path rule (splitting an optional
/// trailing `*` wildcard before normalizing so literal `%2A` is never mistaken
/// for a wildcard; rejects `?` since path rules match the path component only).
fn parse_path_rule(raw: &str) -> Option<(String, bool)> {
    if raw.is_empty()
        || raw.contains('?')
        || raw.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    let (body, is_prefix) = match raw.strip_suffix('*') {
        Some(p) => (p, true),
        None => (raw, false),
    };
    let norm = normalize_and_validate_path(body).ok()?;
    Some((norm, is_prefix))
}

fn canonical_path_matches(pattern: &str, canonical_path: &str) -> bool {
    let Some((norm, is_prefix)) = parse_path_rule(pattern) else {
        return false;
    };
    if is_prefix {
        canonical_path.starts_with(&norm)
    } else {
        canonical_path == norm
    }
}

pub fn valid_host_pattern(p: &str) -> bool {
    let (host, port) = split_port(p);
    let host = host.strip_prefix("*.").unwrap_or(host);
    let port_ok = port.is_none_or(|p| p.parse::<u16>().is_ok_and(|p| p > 0));
    port_ok
        && !host.is_empty()
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == ':')
}

pub fn valid_pattern(p: &str) -> bool {
    PolicyRule::parse(p).is_some_and(|r| r.host != "*")
}

pub fn valid_deny_pattern(p: &str) -> bool {
    PolicyRule::parse(p).is_some()
}

fn split_port(p: &str) -> (&str, Option<&str>) {
    match p.rsplit_once(':') {
        Some((h, port)) if !h.contains(':') => (h, Some(port)),
        _ => (p, None),
    }
}

pub fn allowed(patterns: &[String], host: &str, port: u16) -> bool {
    patterns
        .iter()
        .filter_map(|p| PolicyRule::parse(p))
        .any(|r| r.matches_host_port(host, port))
}

pub fn denied_host(deny_rules: &[String], host: &str, port: u16) -> bool {
    deny_rules
        .iter()
        .filter_map(|p| PolicyRule::parse(p))
        .any(|r| !r.is_l7_scoped() && r.matches_host_port_for_deny(host, port))
}

/// Whether a host requires TLS termination even without secrets: true when
/// `info.strict_l7` is enabled, or when any allow or deny rule matching
/// `(host, port)` carries a method or path restriction.
pub fn needs_l7_inspect(info: &BoxInfo, secrets: &[Secret], host: &str, port: u16) -> bool {
    if info.strict_l7 {
        return true;
    }
    if secrets.iter().any(|s| allowed(&s.hosts, host, port)) {
        return true;
    }
    let has_scoped_allow = info
        .allow_hosts
        .iter()
        .filter_map(|p| PolicyRule::parse(p))
        .any(|r| r.is_l7_scoped() && r.matches_host_port(host, port));
    let has_scoped_deny = info
        .deny_hosts
        .iter()
        .filter_map(|p| PolicyRule::parse(p))
        .any(|r| r.is_l7_scoped() && r.matches_host_port_for_deny(host, port));
    has_scoped_allow || has_scoped_deny
}

/// Full L7 policy decision for `(method, host, port, raw_target)`.
/// Normalizes/validates `raw_target` first. Explicit deny rules ALWAYS win.
pub fn check_l7_policy(
    info: &BoxInfo,
    secrets: &[Secret],
    method: &str,
    host: &str,
    port: u16,
    raw_target: &str,
) -> Result<String, &'static str> {
    let canonical_path = normalize_and_validate_path(raw_target)?;
    // 1. Explicit deny ALWAYS wins (covering all ports when port omitted).
    if info
        .deny_hosts
        .iter()
        .filter_map(|p| PolicyRule::parse(p))
        .any(|r| r.matches_l7_with_port_mode(method, host, port, &canonical_path, true))
    {
        return Err("is explicitly denied by sandbox policy");
    }
    // 2. Allow rules (from allow_hosts or secret hosts).
    let allow_hit = info
        .allow_hosts
        .iter()
        .filter_map(|p| PolicyRule::parse(p))
        .any(|r| r.matches_l7_with_port_mode(method, host, port, &canonical_path, false));
    if allow_hit {
        return Ok(canonical_path);
    }
    let secret_hit = secrets.iter().any(|s| {
        allowed(&s.hosts, host, port)
            && (s.methods.is_empty() || s.methods.iter().any(|m| m.eq_ignore_ascii_case(method)))
            && (s.paths.is_empty()
                || s.paths
                    .iter()
                    .any(|p| canonical_path_matches(p, &canonical_path)))
    });
    if secret_hit {
        return Ok(canonical_path);
    }
    Err("is not allowed by sandbox L7 policy")
}

/// Hosts that the per-box CA should cover in its `NameConstraints` (secrets +
/// `strict_l7` allow hosts + any allow/deny host with scoped L7 rules).
pub fn ca_hosts_for(info: &BoxInfo, secrets: &[Secret]) -> Vec<String> {
    let mut hosts: Vec<String> = secrets.iter().flat_map(|s| s.hosts.clone()).collect();
    for raw in &info.allow_hosts {
        if let Some(r) = PolicyRule::parse(raw)
            && r.host != "*"
            && (info.strict_l7 || r.is_l7_scoped())
        {
            hosts.push(r.host);
        }
    }
    for raw in &info.deny_hosts {
        if let Some(r) = PolicyRule::parse(raw)
            && r.host != "*"
            && r.is_l7_scoped()
        {
            hosts.push(r.host);
        }
    }
    hosts.sort();
    hosts.dedup();
    hosts
}

/// Addresses a box never reaches, whatever name led there: loopback, private,
/// link-local/metadata (`169.254.169.254`), carrier NAT, Kiri's VM subnet,
/// IPv4-mapped/compatible IPv6, NAT64 (`64:ff9b::/96`, `64:ff9b:1::/48`),
/// 6to4 (`2002::/16`), deprecated site-local (`fec0::/10`), and multicast/reserved.
pub fn forbidden(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v) => {
            let o = v.octets();
            v.is_loopback()
                || v.is_private()
                || v.is_link_local()
                || v.is_unspecified()
                || v.is_broadcast()
                || v.is_multicast()
                || o[0] == 0
                || (o[0] == 100 && (64..128).contains(&o[1])) // carrier NAT
                || (o[0] == 198 && (18..20).contains(&o[1])) // benchmarking, Kiri VM network
                || o[0] >= 240
        }
        IpAddr::V6(v) => {
            if let Some(m) = v.to_ipv4_mapped() {
                return forbidden(IpAddr::V4(m));
            }
            let s = v.segments();
            let is_nat64_well_known = s[0] == 0x0064
                && s[1] == 0xff9b
                && s[2] == 0
                && s[3] == 0
                && s[4] == 0
                && s[5] == 0;
            let is_nat64_local = s[0] == 0x0064 && s[1] == 0xff9b && s[2] == 0x0001;
            let is_6to4 = s[0] == 0x2002;
            let is_ipv4_compat = s[0] == 0 && s[1] == 0 && s[2] == 0 && s[3] == 0 && s[4] == 0 && s[5] == 0;
            let is_site_local = (s[0] & 0xffc0) == 0xfec0;
            let is_doc = s[0] == 0x2001 && s[1] == 0x0db8;
            let is_discard = s[0] == 0x0100 && s[1] == 0 && s[2] == 0 && s[3] == 0;
            v.is_loopback()
                || v.is_unspecified()
                || v.is_multicast()
                || (s[0] & 0xfe00) == 0xfc00
                || (s[0] & 0xffc0) == 0xfe80
                || is_nat64_well_known
                || is_nat64_local
                || is_6to4
                || is_ipv4_compat
                || is_site_local
                || is_doc
                || is_discard
        }
    }
}

pub fn load_secrets(dir: &Path) -> Vec<Secret> {
    std::fs::read(dir.join("secrets.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<Vec<Secret>>(&b).ok())
        .unwrap_or_default()
        .into_iter()
        .filter(|s| is_valid_header_secret_value(&s.value))
        .collect()
}

pub fn save_secrets(dir: &Path, secrets: &[Secret]) -> io::Result<()> {
    let tmp = dir.join(format!("secrets.json.tmp.{}", std::process::id()));
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode_0600()
        .open(&tmp)?;
    f.write_all(&serde_json::to_vec(secrets).map_err(io::Error::other)?)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(tmp, dir.join("secrets.json"))
}

/// Zeroes and unlinks sensitive files (`secrets.json`, `ca-key.pem`) in `dir`
/// before directory removal so revoked credentials do not linger on disk.
pub fn wipe_secrets_on_disk(dir: &Path) {
    for name in ["secrets.json", "secrets.json.new", "ca-key.pem"] {
        let p = dir.join(name);
        if let Ok(meta) = std::fs::metadata(&p) {
            if let Ok(mut f) = OpenOptions::new().write(true).open(&p) {
                let zeros = vec![0u8; (meta.len() as usize).min(1 << 20)];
                let _ = f.write_all(&zeros);
                let _ = f.sync_all();
            }
            let _ = std::fs::remove_file(&p);
        }
    }
    // Also clean any leftover `secrets.json.tmp.*` files.
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            if e.file_name()
                .to_string_lossy()
                .starts_with("secrets.json.tmp.")
            {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

trait Mode0600 {
    fn mode_0600(&mut self) -> &mut Self;
}
impl Mode0600 for OpenOptions {
    fn mode_0600(&mut self) -> &mut Self {
        std::os::unix::fs::OpenOptionsExt::mode(self, 0o600)
    }
}

fn log_event(
    dir: &Path,
    category: &str,
    method: &str,
    host: &str,
    port: u16,
    path: &str,
    allowed: bool,
    why: &str,
) {
    let p = dir.join("history.jsonl");
    if std::fs::metadata(&p).is_ok_and(|m| m.len() >= MAX_HISTORY_BYTES) {
        return;
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&p) {
        let _ = writeln!(
            f,
            "{}",
            serde_json::json!({
                "t": now_secs(),
                "category": category,
                "method": method,
                "net": format!("{host}:{port}"),
                "path": path,
                "allowed": allowed,
                "why": why,
            })
        );
    }
}

// --- the box's authority -------------------------------------------------------------------

fn err(e: impl std::fmt::Display) -> io::Error {
    io::Error::other(e.to_string())
}

fn ca_params(hosts: &[String]) -> Result<CertificateParams, rcgen::Error> {
    let mut p = CertificateParams::new(Vec::<String>::new())?;
    p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    p.distinguished_name
        .push(DnType::CommonName, "Kiri box L7 proxy");
    p.distinguished_name.push(DnType::OrganizationName, "Kiri");
    let mut names: Vec<String> = hosts
        .iter()
        .map(|h| split_port(h).0.trim_start_matches("*.").to_owned())
        .filter(|h| !h.is_empty() && h != "*")
        .collect();
    names.sort();
    names.dedup();
    p.name_constraints = Some(NameConstraints {
        permitted_subtrees: names.into_iter().map(GeneralSubtree::DnsName).collect(),
        excluded_subtrees: vec![
            GeneralSubtree::IpAddress(CidrSubnet::V4([0; 4], [0; 4])),
            GeneralSubtree::IpAddress(CidrSubnet::V6([0; 16], [0; 16])),
        ],
    });
    p.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    p.not_before = rcgen::date_time_ymd(2026, 1, 1);
    p.not_after = rcgen::date_time_ymd(2046, 1, 1);
    Ok(p)
}

/// Makes the box's authority in its folder (key 0600) for `hosts`, also saves
/// `ca-hosts.json` + a read-only shareable `ca/kiri-box.crt`, and returns the
/// PEM certificate.
pub fn make_ca_for_hosts(dir: &Path, hosts: &[String]) -> io::Result<String> {
    let key = KeyPair::generate().map_err(err)?;
    let cert = ca_params(hosts)
        .map_err(err)?
        .self_signed(&key)
        .map_err(err)?;
    let mut f = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode_0600()
        .open(dir.join("ca-key.pem"))?;
    f.write_all(key.serialize_pem().as_bytes())?;
    let pem = cert.pem();
    std::fs::write(dir.join("ca.pem"), &pem)?;
    std::fs::set_permissions(dir.join("ca.pem"), std::fs::Permissions::from_mode(0o644))?;
    // Write read-only mountable copy under `dir/ca/kiri-box.crt` for `--read-only-rootfs`.
    let ca_dir = dir.join("ca");
    std::fs::create_dir_all(&ca_dir)?;
    std::fs::write(ca_dir.join("kiri-box.crt"), &pem)?;
    std::fs::set_permissions(ca_dir.join("kiri-box.crt"), std::fs::Permissions::from_mode(0o644))?;
    // Persist the exact host list encoded in the CA's NameConstraints so live
    // leaf signing matches the CA issuer parameters even if `box.json` changes.
    std::fs::write(
        dir.join("ca-hosts.json"),
        serde_json::to_vec(hosts).map_err(io::Error::other)?,
    )?;
    Ok(pem)
}

pub fn load_ca_hosts(dir: &Path) -> Vec<String> {
    std::fs::read(dir.join("ca-hosts.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn leaf(dir: &Path, host: &str) -> io::Result<Arc<rustls::ServerConfig>> {
    let ca_hosts = load_ca_hosts(dir);
    if !allowed(&ca_hosts, host, 443) && !ca_hosts.iter().any(|h| PolicyRule::parse(h).is_some_and(|r| r.host_matches(host))) {
        return Err(err(format!(
            "host {host} is outside this sandbox CA's NameConstraints (recreate or restart box after expanding L7 policy)"
        )));
    }
    let key = KeyPair::from_pem(&std::fs::read_to_string(dir.join("ca-key.pem"))?).map_err(err)?;
    let ca_pem = std::fs::read_to_string(dir.join("ca.pem"))?;
    let ca_der = rustls_pemfile_der(&ca_pem).ok_or_else(|| err("ca.pem is not a certificate"))?;
    let issuer = Issuer::new(ca_params(&ca_hosts).map_err(err)?, key);
    let mut p = CertificateParams::new(vec![host.to_owned()]).map_err(err)?;
    p.distinguished_name.push(DnType::CommonName, host);
    p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    p.use_authority_key_identifier_extension = true;
    let now = now_secs() as i64 / 86400;
    let ymd = |d: i64| {
        let (y, m, dd) = civil(d);
        rcgen::date_time_ymd(y, m, dd)
    };
    p.not_before = ymd(now - 1);
    p.not_after = ymd(now + 30);
    let lkey = KeyPair::generate().map_err(err)?;
    let cert = p.signed_by(&lkey, &issuer).map_err(err)?;
    let der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(lkey.serialize_der()));
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(err)?
        .with_no_client_auth()
        .with_single_cert(vec![cert.der().clone(), ca_der], der)
        .map_err(err)?;
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(cfg))
}

fn rustls_pemfile_der(pem: &str) -> Option<CertificateDer<'static>> {
    use base64_lite::decode;
    let body: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
    decode(&body).map(CertificateDer::from)
}

fn civil(days: i64) -> (i32, u8, u8) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    let y = (yoe + era * 400 + i64::from(m <= 2)) as i32;
    (y, m, d)
}

mod base64_lite {
    pub fn decode(s: &str) -> Option<Vec<u8>> {
        let val = |c: u8| match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        };
        let mut out = Vec::with_capacity(s.len() * 3 / 4);
        let (mut acc, mut bits) = (0u32, 0);
        for c in s.bytes().filter(|c| !c.is_ascii_whitespace() && *c != b'=') {
            acc = (acc << 6) | u32::from(val(c)?);
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((acc >> bits) as u8);
            }
        }
        Some(out)
    }
}

// --- strict HTTP/1.x parser, single-request framing & response scrubber --------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestFraming {
    Empty,
    ContentLength(u64),
    Chunked,
}

#[derive(Debug, Clone)]
struct ParsedRequest {
    method: String,
    target: String,
    version: String,
    headers: Vec<(String, String)>,
    framing: RequestFraming,
}

/// Strict HTTP/1.x request head parser.
///
/// Rejects bare `\n`, bare `\r`, NUL, all control chars, non-1.0/1.1 versions,
/// invalid header names, duplicate or conflicting `Content-Length` /
/// `Transfer-Encoding` headers, `Upgrade`, and `Expect`.
fn parse_request_head(head: &[u8]) -> Result<ParsedRequest, &'static str> {
    if !head.ends_with(b"\r\n\r\n") {
        return Err("HTTP head missing CRLFCRLF terminator");
    }
    let body = &head[..head.len() - 4];
    // Verify strictly well-formed CRLF line breaks (no bare LF or bare CR anywhere!).
    for (i, &b) in body.iter().enumerate() {
        if b == b'\r' && body.get(i + 1) != Some(&b'\n') {
            return Err("bare CR forbidden in HTTP request head");
        }
        if b == b'\n' && (i == 0 || body[i - 1] != b'\r') {
            return Err("bare LF forbidden in HTTP request head");
        }
    }
    let text = std::str::from_utf8(body).map_err(|_| "non-UTF-8 HTTP request head")?;
    let mut lines = text.split("\r\n");
    let first = lines.next().ok_or("empty HTTP request")?;
    if first.bytes().any(|b| b < 0x20 || b >= 0x7f) {
        return Err("control character in HTTP request line");
    }
    let mut parts = first.split(' ');
    let method = parts.next().ok_or("missing HTTP method")?;
    let target = parts.next().ok_or("missing HTTP target")?;
    let version = parts.next().ok_or("missing HTTP version")?;
    if parts.next().is_some()
        || method.is_empty()
        || !method.chars().all(|c| c.is_ascii_alphabetic())
        || target.is_empty()
        || !matches!(version, "HTTP/1.0" | "HTTP/1.1")
    {
        return Err("malformed HTTP request line");
    }

    let mut headers = Vec::new();
    let mut content_length: Option<u64> = None;
    let mut has_chunked = false;

    for line in lines {
        if line.is_empty() {
            return Err("unexpected blank line in HTTP headers");
        }
        let (raw_name, raw_val) = line.split_once(':').ok_or("malformed HTTP header")?;
        if raw_name.is_empty()
            || raw_name.bytes().any(|b| {
                !matches!(b, b'!' | b'#' | b'$' | b'%' | b'&' | b'\'' | b'*' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z')
            })
        {
            return Err("invalid HTTP header name");
        }
        let val = raw_val.trim();
        if val.bytes().any(|b| (b < 0x20 && b != b'\t') || b == 0x7f) {
            return Err("control character in HTTP header value");
        }
        let lower = raw_name.to_ascii_lowercase();
        match lower.as_str() {
            "content-length" => {
                if content_length.is_some() {
                    return Err("duplicate Content-Length header");
                }
                if val.is_empty() || !val.bytes().all(|b| b.is_ascii_digit()) {
                    return Err("invalid Content-Length header");
                }
                let n = val.parse::<u64>().map_err(|_| "invalid Content-Length value")?;
                content_length = Some(n);
            }
            "transfer-encoding" => {
                if has_chunked {
                    return Err("duplicate Transfer-Encoding header");
                }
                if !val.eq_ignore_ascii_case("chunked") {
                    return Err("unsupported Transfer-Encoding");
                }
                has_chunked = true;
            }
            "upgrade" => {
                return Err("HTTP Upgrade is forbidden in L7 proxy");
            }
            "expect" if !val.is_empty() => {
                return Err("HTTP Expect header is forbidden in L7 proxy");
            }
            _ => {}
        }
        headers.push((raw_name.to_owned(), val.to_owned()));
    }

    if has_chunked && content_length.is_some() {
        return Err("conflicting Content-Length and Transfer-Encoding headers");
    }
    let framing = if has_chunked {
        RequestFraming::Chunked
    } else if let Some(n) = content_length {
        if n == 0 {
            RequestFraming::Empty
        } else {
            RequestFraming::ContentLength(n)
        }
    } else {
        RequestFraming::Empty
    };

    Ok(ParsedRequest {
        method: method.to_owned(),
        target: target.to_owned(),
        version: version.to_owned(),
        headers,
        framing,
    })
}

/// Verifies the inner HTTP `Host:` header appears exactly once and matches the
/// expected `(host, port)` authority.
fn verify_host_header(
    req: &ParsedRequest,
    expected_host: &str,
    expected_port: u16,
    default_port: u16,
) -> Result<(), &'static str> {
    let mut seen: Option<&str> = None;
    for (k, v) in &req.headers {
        if k.eq_ignore_ascii_case("host") {
            if seen.is_some() {
                return Err("duplicate Host header");
            }
            seen = Some(v.as_str());
        }
    }
    let host_val = seen.ok_or("missing Host header")?;
    let (h, p) = host_port(host_val, default_port).ok_or("invalid Host header")?;
    if h != expected_host || p != expected_port {
        return Err("Host header does not match CONNECT authority");
    }
    Ok(())
}

/// Replaces secret placeholders ONLY in approved outbound HTTP headers, and
/// returns the list of `(real_value, placeholder)` pairs actually injected so
/// the inbound response scrubber can prevent credential reflection.
fn rewrite_headers_with_secrets(
    req: &ParsedRequest,
    all_secrets: &[Secret],
    host: &str,
    port: u16,
    canonical_path: &str,
) -> Result<(Vec<(String, String)>, Vec<(Vec<u8>, Vec<u8>)>), &'static str> {
    // 1. Refuse any secret placeholder in the request target (path or query).
    for s in all_secrets {
        if !s.placeholder.is_empty() && req.target.contains(&s.placeholder) {
            return Err("secret placeholder is forbidden in URL path or query");
        }
    }
    let mut out = Vec::with_capacity(req.headers.len());
    let mut injected: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();

    for (name, val) in &req.headers {
        let lower = name.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "connection" | "keep-alive" | "proxy-connection" | "proxy-authorization"
        ) {
            continue;
        }
        let mut new_val = val.clone();
        for s in all_secrets {
            if s.placeholder.is_empty() || !new_val.contains(&s.placeholder) {
                continue;
            }
            if matches!(
                lower.as_str(),
                "host" | "content-length" | "transfer-encoding" | "upgrade"
            ) {
                return Err("secret placeholder is forbidden in HTTP control headers");
            }
            if !allowed(&s.hosts, host, port) {
                return Err("secret placeholder sent to unapproved host");
            }
            if let Some(req_hdr) = &s.header
                && !req_hdr.eq_ignore_ascii_case(&lower)
            {
                return Err("secret placeholder used in unapproved header");
            }
            if !s.methods.is_empty()
                && !s.methods.iter().any(|m| m.eq_ignore_ascii_case(&req.method))
            {
                return Err("secret placeholder used with unapproved HTTP method");
            }
            if !s.paths.is_empty()
                && !s.paths
                    .iter()
                    .any(|p| canonical_path_matches(p, canonical_path))
            {
                return Err("secret placeholder used on unapproved path");
            }
            if !is_valid_header_secret_value(&s.value) {
                return Err("secret value contains forbidden HTTP control characters");
            }
            new_val = new_val.replace(&s.placeholder, &s.value);
            if !s.value.is_empty()
                && !injected.iter().any(|(v, _)| v.as_slice() == s.value.as_bytes())
            {
                injected.push((s.value.as_bytes().to_vec(), s.placeholder.as_bytes().to_vec()));
            }
        }
        out.push((name.clone(), new_val));
    }
    Ok((out, injected))
}

/// Streaming single-request HTTP/1.1 body framer: forwards AT MOST one framed
/// request body to upstream and rejects any surplus pipelined bytes.
struct SingleRequestBody {
    state: BodyState,
}

enum BodyState {
    Done,
    Fixed(u64),
    Chunked(ChunkedMachine),
}

struct ChunkedMachine {
    phase: ChunkPhase,
    line_buf: Vec<u8>,
}

enum ChunkPhase {
    SizeLine,
    Data(usize),
    DataCr,
    DataLf,
    Trailers { line_len: usize, saw_cr: bool },
    Done,
}

impl SingleRequestBody {
    fn new(framing: RequestFraming) -> Self {
        let state = match framing {
            RequestFraming::Empty => BodyState::Done,
            RequestFraming::ContentLength(n) => BodyState::Fixed(n),
            RequestFraming::Chunked => BodyState::Chunked(ChunkedMachine {
                phase: ChunkPhase::SizeLine,
                line_buf: Vec::with_capacity(64),
            }),
        };
        Self { state }
    }

    fn is_done(&self) -> bool {
        matches!(self.state, BodyState::Done)
    }

    /// Consumes `input`, writing only bytes belonging to this single framed
    /// request into `out`. Returns `Err` if surplus pipelined bytes appear
    /// after the request ends or if chunked framing is malformed.
    fn feed(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<(), &'static str> {
        if input.is_empty() {
            return Ok(());
        }
        match &mut self.state {
            BodyState::Done => Err("surplus pipelined bytes after completed HTTP request"),
            BodyState::Fixed(rem) => {
                if (input.len() as u64) > *rem {
                    return Err("surplus pipelined bytes beyond Content-Length");
                }
                out.extend_from_slice(input);
                *rem -= input.len() as u64;
                if *rem == 0 {
                    self.state = BodyState::Done;
                }
                Ok(())
            }
            BodyState::Chunked(m) => {
                let mut i = 0;
                while i < input.len() {
                    match &mut m.phase {
                        ChunkPhase::SizeLine => {
                            let b = input[i];
                            i += 1;
                            m.line_buf.push(b);
                            out.push(b);
                            if m.line_buf.len() > 1024 {
                                return Err("chunk size line too long");
                            }
                            if b == b'\n' {
                                if m.line_buf.len() < 2 || m.line_buf[m.line_buf.len() - 2] != b'\r' {
                                    return Err("bare LF in chunk size line");
                                }
                                let line = std::str::from_utf8(&m.line_buf[..m.line_buf.len() - 2])
                                    .map_err(|_| "non-UTF-8 chunk size")?;
                                let hex_part = line.split(';').next().unwrap_or("").trim();
                                if hex_part.is_empty()
                                    || !hex_part.bytes().all(|c| c.is_ascii_hexdigit())
                                {
                                    return Err("invalid chunk size");
                                }
                                let size = usize::from_str_radix(hex_part, 16)
                                    .map_err(|_| "chunk size overflow")?;
                                m.line_buf.clear();
                                m.phase = if size == 0 {
                                    ChunkPhase::Trailers { line_len: 0, saw_cr: false }
                                } else {
                                    ChunkPhase::Data(size)
                                };
                            }
                        }
                        ChunkPhase::Data(rem) => {
                            let take = (*rem).min(input.len() - i);
                            out.extend_from_slice(&input[i..i + take]);
                            i += take;
                            *rem -= take;
                            if *rem == 0 {
                                m.phase = ChunkPhase::DataCr;
                            }
                        }
                        ChunkPhase::DataCr => {
                            if input[i] != b'\r' {
                                return Err("missing CR after chunk data");
                            }
                            out.push(b'\r');
                            i += 1;
                            m.phase = ChunkPhase::DataLf;
                        }
                        ChunkPhase::DataLf => {
                            if input[i] != b'\n' {
                                return Err("missing LF after chunk data");
                            }
                            out.push(b'\n');
                            i += 1;
                            m.phase = ChunkPhase::SizeLine;
                        }
                        ChunkPhase::Trailers { line_len, saw_cr } => {
                            let b = input[i];
                            i += 1;
                            out.push(b);
                            if *saw_cr {
                                if b != b'\n' {
                                    return Err("bare CR in chunk trailers");
                                }
                                if *line_len == 0 {
                                    m.phase = ChunkPhase::Done;
                                } else {
                                    *line_len = 0;
                                    *saw_cr = false;
                                }
                            } else if b == b'\r' {
                                *saw_cr = true;
                            } else if b == b'\n' {
                                return Err("bare LF in chunk trailers");
                            } else {
                                *line_len += 1;
                                if *line_len > 8192 {
                                    return Err("chunk trailer line too long");
                                }
                            }
                        }
                        ChunkPhase::Done => {
                            return Err("surplus pipelined bytes after final chunk");
                        }
                    }
                }
                if matches!(m.phase, ChunkPhase::Done) {
                    self.state = BodyState::Done;
                }
                Ok(())
            }
        }
    }
}

/// Streaming byte scrubber that ensures any injected secret value echoed back
/// by an upstream server is replaced with its placeholder even when split
/// across chunk boundaries.
struct ResponseScrubber {
    pairs: Vec<(Vec<u8>, Vec<u8>)>,
    max_len: usize,
    pending: Vec<u8>,
}

impl ResponseScrubber {
    fn new(mut pairs: Vec<(Vec<u8>, Vec<u8>)>) -> Self {
        // Longest needle first so a shorter secret that is a substring of a
        // longer one cannot partially rewrite the longer secret.
        pairs.sort_by(|a, b| b.0.len().cmp(&a.0.len()));
        let max_len = pairs.iter().map(|(v, _)| v.len()).max().unwrap_or(0);
        Self {
            pairs,
            max_len,
            pending: Vec::new(),
        }
    }

    fn is_active(&self) -> bool {
        !self.pairs.is_empty()
    }

    /// Scrubs a complete, self-contained buffer (such as an HTTP response head
    /// or denial reason) without touching streaming body state.
    fn scrub_complete(&self, input: &[u8]) -> Vec<u8> {
        if self.pairs.is_empty() {
            return input.to_vec();
        }
        let mut buf = input.to_vec();
        Self::replace_all(&self.pairs, &mut buf);
        buf
    }

    fn scrub_str(&self, input: &str) -> String {
        if self.pairs.is_empty() {
            return input.to_owned();
        }
        String::from_utf8_lossy(&self.scrub_complete(input.as_bytes())).into_owned()
    }

    fn scrub_chunk(&mut self, chunk: &[u8]) -> Vec<u8> {
        if self.pairs.is_empty() {
            return chunk.to_vec();
        }
        self.pending.extend_from_slice(chunk);
        Self::replace_all(&self.pairs, &mut self.pending);
        let keep = self.max_len.saturating_sub(1);
        if self.pending.len() <= keep {
            return Vec::new();
        }
        let emit_len = self.pending.len() - keep;
        let tail = self.pending.split_off(emit_len);
        std::mem::replace(&mut self.pending, tail)
    }

    fn finish(&mut self) -> Vec<u8> {
        if self.pairs.is_empty() {
            return Vec::new();
        }
        Self::replace_all(&self.pairs, &mut self.pending);
        std::mem::take(&mut self.pending)
    }

    fn replace_all(pairs: &[(Vec<u8>, Vec<u8>)], buf: &mut Vec<u8>) {
        for (needle, repl) in pairs {
            if needle.is_empty() || buf.len() < needle.len() {
                continue;
            }
            let mut out = Vec::with_capacity(buf.len());
            let mut i = 0;
            while i < buf.len() {
                if i + needle.len() <= buf.len()
                    && &buf[i..i + needle.len()] == needle.as_slice()
                {
                    out.extend_from_slice(repl);
                    i += needle.len();
                } else {
                    out.push(buf[i]);
                    i += 1;
                }
            }
            *buf = out;
        }
    }
}

/// Decodes an HTTP/1.1 `Transfer-Encoding: chunked` upstream response body into
/// raw contiguous payload bytes so `ResponseScrubber` matches secrets split
/// across chunk boundaries and never corrupts chunk-size headers.
struct ChunkedBodyDecoder {
    phase: ChunkPhase,
    line_buf: Vec<u8>,
}

impl ChunkedBodyDecoder {
    fn new() -> Self {
        Self {
            phase: ChunkPhase::SizeLine,
            line_buf: Vec::with_capacity(64),
        }
    }

    fn is_done(&self) -> bool {
        matches!(self.phase, ChunkPhase::Done)
    }

    fn decode(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<(), &'static str> {
        let mut i = 0;
        while i < input.len() {
            match &mut self.phase {
                ChunkPhase::SizeLine => {
                    let b = input[i];
                    i += 1;
                    self.line_buf.push(b);
                    if self.line_buf.len() > 1024 {
                        return Err("upstream chunk size line too long");
                    }
                    if b == b'\n' {
                        if self.line_buf.len() < 2
                            || self.line_buf[self.line_buf.len() - 2] != b'\r'
                        {
                            return Err("bare LF in upstream chunk size line");
                        }
                        let line = std::str::from_utf8(&self.line_buf[..self.line_buf.len() - 2])
                            .map_err(|_| "non-UTF-8 upstream chunk size")?;
                        let hex_part = line.split(';').next().unwrap_or("").trim();
                        if hex_part.is_empty()
                            || !hex_part.bytes().all(|c| c.is_ascii_hexdigit())
                        {
                            return Err("invalid upstream chunk size");
                        }
                        let size = usize::from_str_radix(hex_part, 16)
                            .map_err(|_| "upstream chunk size overflow")?;
                        self.line_buf.clear();
                        self.phase = if size == 0 {
                            ChunkPhase::Trailers {
                                line_len: 0,
                                saw_cr: false,
                            }
                        } else {
                            ChunkPhase::Data(size)
                        };
                    }
                }
                ChunkPhase::Data(rem) => {
                    let take = (*rem).min(input.len() - i);
                    out.extend_from_slice(&input[i..i + take]);
                    i += take;
                    *rem -= take;
                    if *rem == 0 {
                        self.phase = ChunkPhase::DataCr;
                    }
                }
                ChunkPhase::DataCr => {
                    if input[i] != b'\r' {
                        return Err("missing CR after upstream chunk data");
                    }
                    i += 1;
                    self.phase = ChunkPhase::DataLf;
                }
                ChunkPhase::DataLf => {
                    if input[i] != b'\n' {
                        return Err("missing LF after upstream chunk data");
                    }
                    i += 1;
                    self.phase = ChunkPhase::SizeLine;
                }
                ChunkPhase::Trailers { line_len, saw_cr } => {
                    let b = input[i];
                    i += 1;
                    if *saw_cr {
                        if b != b'\n' {
                            return Err("bare CR in upstream chunk trailers");
                        }
                        if *line_len == 0 {
                            self.phase = ChunkPhase::Done;
                        } else {
                            *line_len = 0;
                            *saw_cr = false;
                        }
                    } else if b == b'\r' {
                        *saw_cr = true;
                    } else if b == b'\n' {
                        return Err("bare LF in upstream chunk trailers");
                    } else {
                        *line_len += 1;
                        if *line_len > 8192 {
                            return Err("upstream chunk trailer line too long");
                        }
                    }
                }
                ChunkPhase::Done => break,
            }
        }
        Ok(())
    }
}

struct ParsedResponseHead {
    status_line: String,
    code: u16,
    is_http10: bool,
    headers: Vec<(String, String)>,
    location: Option<String>,
    content_encodings: Vec<String>,
    transfer_encodings: Vec<String>,
    content_length: Option<u64>,
    invalid_content_length: bool,
}

fn parse_response_head(head: &[u8]) -> Option<ParsedResponseHead> {
    let text = std::str::from_utf8(head).ok()?;
    let mut lines = text.split("\r\n");
    let status_line = lines.next()?.to_owned();
    let mut parts = status_line.split_whitespace();
    let version = parts.next()?;
    let code: u16 = parts.next()?.parse().ok()?;
    let is_http10 = version.eq_ignore_ascii_case("HTTP/1.0");
    let mut headers = Vec::new();
    let mut location = None;
    let mut content_encodings = Vec::new();
    let mut transfer_encodings = Vec::new();
    let mut content_length: Option<u64> = None;
    let mut invalid_content_length = false;
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            if key.eq_ignore_ascii_case("location") && location.is_none() {
                location = Some(val.to_owned());
            } else if key.eq_ignore_ascii_case("content-encoding") {
                for tok in val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    content_encodings.push(tok.to_ascii_lowercase());
                }
            } else if key.eq_ignore_ascii_case("transfer-encoding") {
                for tok in val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    transfer_encodings.push(tok.to_ascii_lowercase());
                }
            } else if key.eq_ignore_ascii_case("content-length") {
                match val.parse::<u64>() {
                    Ok(n) => {
                        if let Some(prev) = content_length
                            && prev != n
                        {
                            invalid_content_length = true;
                        }
                        content_length = Some(n);
                    }
                    Err(_) => invalid_content_length = true,
                }
            }
            headers.push((key.to_owned(), val.to_owned()));
        }
    }
    Some(ParsedResponseHead {
        status_line,
        code,
        is_http10,
        headers,
        location,
        content_encodings,
        transfer_encodings,
        content_length,
        invalid_content_length,
    })
}

/// Expected upstream body framing on a secret-injected response, used to avoid
/// emitting a terminal `0\r\n\r\n` chunk if upstream truncates the response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpstreamBodyExpect {
    None,
    Chunked,
    ContentLength(u64),
    CloseDelimited,
}

fn is_scrubbed_body_complete(
    expect: UpstreamBodyExpect,
    chunk_done: bool,
    body_read: u64,
    clean_tls_eof: bool,
) -> bool {
    match expect {
        UpstreamBodyExpect::None => true,
        UpstreamBodyExpect::Chunked => chunk_done,
        UpstreamBodyExpect::ContentLength(expected) => body_read >= expected,
        UpstreamBodyExpect::CloseDelimited => clean_tls_eof,
    }
}

/// Validates response encodings for a secret-injected connection and rewrites
/// the response head so scrubbed bodies carry valid framing (`Transfer-Encoding:
/// chunked` for HTTP/1.1 body responses, EOF-delimited `Connection: close` for
/// HTTP/1.0). Returns `(rewritten_head, upstream_expect, emit_chunked, has_body)`.
fn prepare_scrubbed_response_head(
    parsed: &ParsedResponseHead,
    req_method: &str,
    req_is_http10: bool,
    scrubber: &ResponseScrubber,
) -> Result<(Vec<u8>, UpstreamBodyExpect, bool, bool), &'static str> {
    if parsed
        .content_encodings
        .iter()
        .any(|e| e != "identity")
    {
        return Err("encoded upstream response refused on secret-injected connection");
    }
    if parsed.invalid_content_length {
        return Err("invalid or conflicting Content-Length on secret-injected connection");
    }
    let upstream_chunked = match parsed.transfer_encodings.as_slice() {
        [] => false,
        [te] if te == "identity" => false,
        [te] if te == "chunked" => true,
        _ => return Err("unsupported Transfer-Encoding on secret-injected connection"),
    };
    if upstream_chunked && parsed.content_length.is_some() {
        return Err("conflicting Transfer-Encoding and Content-Length on secret-injected connection");
    }
    let has_body = !(100..200).contains(&parsed.code)
        && parsed.code != 204
        && parsed.code != 304
        && !req_method.eq_ignore_ascii_case("HEAD");
    let emit_chunked = has_body && !parsed.is_http10 && !req_is_http10;
    let expect = if !has_body {
        UpstreamBodyExpect::None
    } else if upstream_chunked {
        UpstreamBodyExpect::Chunked
    } else if let Some(n) = parsed.content_length {
        UpstreamBodyExpect::ContentLength(n)
    } else {
        UpstreamBodyExpect::CloseDelimited
    };

    let mut out = format!("{}\r\n", scrubber.scrub_str(&parsed.status_line));
    for (k, v) in &parsed.headers {
        let lower = k.to_ascii_lowercase();
        if matches!(lower.as_str(), "connection" | "keep-alive" | "transfer-encoding") {
            continue;
        }
        if has_body && lower == "content-length" {
            continue;
        }
        out.push_str(&scrubber.scrub_str(k));
        out.push_str(": ");
        out.push_str(&scrubber.scrub_str(v));
        out.push_str("\r\n");
    }
    if emit_chunked {
        out.push_str("Transfer-Encoding: chunked\r\n");
    }
    out.push_str("Connection: close\r\n\r\n");
    Ok((out.into_bytes(), expect, emit_chunked, has_body))
}

fn write_http_chunk(w: &mut impl Write, data: &[u8]) -> io::Result<()> {
    if data.is_empty() {
        return Ok(());
    }
    write!(w, "{:x}\r\n", data.len())?;
    w.write_all(data)?;
    w.write_all(b"\r\n")
}

/// Parses an HTTP response head into `(status_code, Option<Location>)`.
fn parse_response_status_and_location(head: &[u8]) -> Option<(u16, Option<String>)> {
    let parsed = parse_response_head(head)?;
    Some((parsed.code, parsed.location))
}

/// Resolves a redirect `Location` URL relative to `(cur_scheme, cur_host, cur_port, cur_path)`
/// into `(scheme, host, port, path)`.
fn resolve_redirect_url(
    location: &str,
    cur_scheme: &str,
    cur_host: &str,
    cur_port: u16,
    cur_path: &str,
) -> Result<(String, String, u16, String), &'static str> {
    let raw = location.trim();
    if raw.is_empty() {
        return Err("empty redirect Location");
    }
    // Strip any `#fragment` per RFC 3986 before resolving/validating.
    let loc = raw.split('#').next().unwrap_or(raw);
    if loc.is_empty() {
        // Fragment-only redirect (`#section`) stays on the current path.
        return Ok((
            cur_scheme.to_owned(),
            cur_host.to_owned(),
            cur_port,
            cur_path.to_owned(),
        ));
    }
    if let Some(rest) = loc.strip_prefix("//") {
        let (auth, path) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
        if auth.contains('@') {
            return Err("redirect URL contains userinfo");
        }
        let default_port = if cur_scheme == "https" { 443 } else { 80 };
        let (h, p) = host_port(auth, default_port).ok_or("invalid redirect authority")?;
        let path = if path.is_empty() {
            "/".to_owned()
        } else if path.starts_with('?') {
            format!("/{path}")
        } else {
            path.to_owned()
        };
        return Ok((cur_scheme.to_owned(), h, p, path));
    }
    if let Some((scheme, after)) = loc.split_once("://") {
        let scheme = scheme.to_ascii_lowercase();
        if scheme != "http" && scheme != "https" {
            return Err("redirect to forbidden URL scheme");
        }
        let (auth, path) = after.split_at(after.find(['/', '?']).unwrap_or(after.len()));
        if auth.contains('@') {
            return Err("redirect URL contains userinfo");
        }
        let default_port = if scheme == "https" { 443 } else { 80 };
        let (h, p) = host_port(auth, default_port).ok_or("invalid redirect authority")?;
        let path = if path.is_empty() {
            "/".to_owned()
        } else if path.starts_with('?') {
            format!("/{path}")
        } else {
            path.to_owned()
        };
        return Ok((scheme, h, p, path));
    }
    if loc.starts_with('/') {
        return Ok((cur_scheme.to_owned(), cur_host.to_owned(), cur_port, loc.to_owned()));
    }
    if loc.starts_with('?') {
        // Query-only relative reference resolves against `cur_path` itself (not its parent dir).
        let base_path = cur_path.split('?').next().unwrap_or("/");
        let base_path = if base_path.starts_with('/') {
            base_path
        } else {
            "/"
        };
        return Ok((
            cur_scheme.to_owned(),
            cur_host.to_owned(),
            cur_port,
            format!("{base_path}{loc}"),
        ));
    }
    if loc
        .split(['/', '?'])
        .next()
        .is_some_and(|first| first.contains(':'))
    {
        return Err("redirect to forbidden URL scheme");
    }
    // Relative path without leading slash resolves against `cur_path`'s directory.
    let base_dir = match cur_path.split('?').next().unwrap_or("/").rsplit_once('/') {
        Some((dir, _)) => dir,
        None => "",
    };
    let joined = if base_dir.is_empty() {
        format!("/{loc}")
    } else {
        format!("{base_dir}/{loc}")
    };
    Ok((cur_scheme.to_owned(), cur_host.to_owned(), cur_port, joined))
}

/// Re-validates a `3xx` redirect target against sandbox L7 policy AND IP
/// safety. Method-preserving redirects (`307`, `308`) check `orig_method`;
/// `301`/`302`/`303` check `GET`.
#[allow(clippy::too_many_arguments)]
fn validate_redirect_with<F>(
    info: &BoxInfo,
    secrets: &[Secret],
    status_code: u16,
    orig_method: &str,
    location: &str,
    cur_scheme: &str,
    cur_host: &str,
    cur_port: u16,
    cur_path: &str,
    resolve_ips: F,
) -> Result<(), String>
where
    F: FnOnce(&str, u16) -> io::Result<Vec<IpAddr>>,
{
    let (_scheme, host, port, path) =
        resolve_redirect_url(location, cur_scheme, cur_host, cur_port, cur_path)
            .map_err(|e| e.to_owned())?;
    let check_method = if matches!(status_code, 307 | 308) {
        orig_method
    } else {
        "GET"
    };
    if let Ok(ip) = host.parse::<IpAddr>() {
        if forbidden(ip) {
            return Err(format!("redirect to private/metadata address {host}:{port}"));
        }
        if !info
            .allow_hosts
            .iter()
            .any(|p| PolicyRule::parse(p).is_some_and(|r| r.host == host))
        {
            return Err(format!("redirect to raw IP {host}:{port} not allowlisted"));
        }
    }
    if let Err(why) = check_l7_policy(info, secrets, check_method, &host, port, &path) {
        return Err(format!("redirect to {host}:{port}{path} {why}"));
    }
    let ips = resolve_ips(&host, port)
        .map_err(|_| format!("redirect target {host}:{port} does not resolve"))?;
    if ips.is_empty() || ips.iter().any(|ip| forbidden(*ip)) {
        return Err(format!(
            "redirect target {host}:{port} resolves to private/local address"
        ));
    }
    Ok(())
}

// --- socket timeouts -----------------------------------------------------------------------

fn set_fd_timeouts(fd: i32, timeout: Duration) {
    let tv = libc::timeval {
        tv_sec: timeout.as_secs() as libc::time_t,
        tv_usec: timeout.subsec_micros() as libc::suseconds_t,
    };
    // SAFETY: valid timeval passed to setsockopt on an open socket fd.
    unsafe {
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            (&tv as *const libc::timeval).cast(),
            std::mem::size_of::<libc::timeval>() as libc::socklen_t,
        );
        libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_SNDTIMEO,
            (&tv as *const libc::timeval).cast(),
            std::mem::size_of::<libc::timeval>() as libc::socklen_t,
        );
    }
}

// --- the way out -------------------------------------------------------------------

/// One connection from the box to its proxy, on its own thread (bounded by
/// [`MAX_CONCURRENT_EGRESS`] so a hostile guest cannot exhaust host FDs/threads).
pub fn serve_egress(
    dir: std::path::PathBuf,
    tracker: Arc<EgressTracker>,
    stream: kiri_vmm::VsockStream,
) {
    let Ok(fd) = stream.fd.try_clone() else {
        drop(stream);
        return;
    };
    let mut boxside = File::from(fd);
    let guard = match tracker.register(&boxside) {
        Ok(Ok(g)) => g,
        Ok(Err(RegisterError::Closed)) => {
            let _ = write!(
                boxside,
                "HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\nkiri box: egress is closed\n"
            );
            drop(stream);
            return;
        }
        Ok(Err(RegisterError::Full)) => {
            let _ = write!(
                boxside,
                "HTTP/1.1 503 Service Unavailable\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\nkiri box: too many concurrent egress connections\n"
            );
            drop(stream);
            return;
        }
        Err(_) => {
            drop(stream);
            return;
        }
    };
    let _ = std::thread::Builder::new()
        .name("kiri-box-egress".into())
        .spawn(move || {
            set_fd_timeouts(boxside.as_raw_fd(), HEADER_TIMEOUT);
            if let Err(e) = egress(&dir, &guard, &mut boxside) {
                let _ = write!(
                    boxside,
                    "HTTP/1.1 502 Bad Gateway\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\nkiri box: {e}\n"
                );
            }
            drop(guard);
            drop(stream);
        });
}

fn read_head(r: &mut File, deadline: Instant) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let fd = r.as_raw_fd();
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];
    loop {
        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "HTTP header deadline exceeded",
            ));
        };
        set_fd_timeouts(fd, rem.max(Duration::from_millis(1)));
        let n = r.read(&mut chunk)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the request ended early",
            ));
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let rest = buf.split_off(i + 4);
            return Ok((buf, rest));
        }
        if buf.len() > MAX_HEAD_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP head too long",
            ));
        }
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "HTTP header deadline exceeded",
            ));
        }
    }
}

fn deny(
    w: &mut impl Write,
    dir: &Path,
    category: &str,
    method: &str,
    host: &str,
    port: u16,
    path: &str,
    why: &str,
) -> io::Result<()> {
    log_event(dir, category, method, host, port, path, false, why);
    write!(
        w,
        "HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\nkiri box: {host}:{port} {why}\n"
    )
}

fn egress(dir: &Path, guard: &EgressGuard, boxside: &mut File) -> io::Result<()> {
    let deadline = Instant::now() + HEADER_TIMEOUT;
    let (head, rest) = read_head(boxside, deadline)?;
    let req = match parse_request_head(&head) {
        Ok(r) => r,
        Err(why) => return deny(boxside, dir, "egress_deny", "", "", 0, "", why),
    };

    let info: BoxInfo = read_info(dir)?;
    let secrets = load_secrets(dir);
    let mut patterns = info.allow_hosts.clone();
    patterns.extend(secrets.iter().flat_map(|s| s.hosts.clone()));

    let (connect, host, port, path) = if req.method.eq_ignore_ascii_case("CONNECT") {
        let (h, p) = host_port(&req.target, 443).ok_or_else(|| err("bad CONNECT target"))?;
        (true, h, p, String::new())
    } else {
        let Some(after) = req.target.strip_prefix("http://") else {
            return deny(
                boxside,
                dir,
                "egress_deny",
                &req.method,
                &req.target,
                0,
                "",
                "is not a proxy request (only http:// URLs and CONNECT)",
            );
        };
        let (authority, path) = after.split_at(after.find('/').unwrap_or(after.len()));
        if authority.contains('@') {
            return deny(
                boxside,
                dir,
                "egress_deny",
                &req.method,
                authority,
                80,
                path,
                "userinfo in proxy URL is forbidden",
            );
        }
        let (h, p) = host_port(authority, 80).ok_or_else(|| err("bad URL"))?;
        let path = if path.is_empty() { "/".to_owned() } else { path.to_owned() };
        if let Err(why) = verify_host_header(&req, &h, p, 80) {
            return deny(boxside, dir, "host_mismatch", &req.method, &h, p, &path, why);
        }
        (false, h, p, path)
    };

    if host.parse::<IpAddr>().is_ok()
        && !patterns
            .iter()
            .filter_map(|p| PolicyRule::parse(p))
            .any(|r| r.host == host)
    {
        return deny(
            boxside,
            dir,
            "egress_deny",
            &req.method,
            &host,
            port,
            &path,
            "is an address, not an allowed host name",
        );
    }
    if denied_host(&info.deny_hosts, &host, port) {
        return deny(
            boxside,
            dir,
            "egress_deny",
            &req.method,
            &host,
            port,
            &path,
            "is explicitly denied by sandbox policy",
        );
    }
    let canonical_path = if connect {
        if !allowed(&patterns, &host, port) {
            return deny(
                boxside,
                dir,
                "egress_deny",
                &req.method,
                &host,
                port,
                "",
                "is not an allowed host (kiri box --allow-host)",
            );
        }
        String::new()
    } else {
        match check_l7_policy(&info, &secrets, &req.method, &host, port, &path) {
            Ok(cp) => cp,
            Err(why) => {
                return deny(boxside, dir, "egress_deny", &req.method, &host, port, &path, why);
            }
        }
    };

    let addrs: Vec<SocketAddr> = match (host.as_str(), port).to_socket_addrs() {
        Ok(a) => a.collect(),
        Err(_) => {
            return deny(
                boxside,
                dir,
                "egress_deny",
                &req.method,
                &host,
                port,
                &path,
                "does not resolve",
            );
        }
    };
    if addrs.is_empty() || addrs.iter().any(|a| forbidden(a.ip())) {
        return deny(
            boxside,
            dir,
            "egress_deny",
            &req.method,
            &host,
            port,
            &path,
            "resolves to a private or local address",
        );
    }

    if !connect {
        for s in &secrets {
            if !s.placeholder.is_empty()
                && (req.target.contains(&s.placeholder)
                    || req.headers.iter().any(|(_, v)| v.contains(&s.placeholder)))
            {
                return deny(
                    boxside,
                    dir,
                    "secret_scope_deny",
                    &req.method,
                    &host,
                    port,
                    &path,
                    "secrets are never sent over plain HTTP",
                );
            }
        }
        // Validate early body framing BEFORE dialing upstream.
        let mut framer = SingleRequestBody::new(req.framing);
        let mut first_body = Vec::new();
        if let Err(why) = framer.feed(&rest, &mut first_body) {
            return deny(boxside, dir, "egress_deny", &req.method, &host, port, &path, why);
        }
        let addr = addrs[0];
        let up = TcpStream::connect_timeout(&addr, Duration::from_secs(10))?;
        up.set_nodelay(true)?;
        if !guard.attach_upstream(&up)? {
            let _ = up.shutdown(Shutdown::Both);
            return deny(boxside, dir, "egress_deny", &req.method, &host, port, &path, "egress revoked");
        }
        set_fd_timeouts(boxside.as_raw_fd(), IDLE);
        log_event(dir, "egress_allow", &req.method, &host, port, &canonical_path, true, "http");
        let mut out = format!("{} {} {}\r\n", req.method, path, req.version);
        for (k, v) in &req.headers {
            if !matches!(
                k.to_ascii_lowercase().as_str(),
                "proxy-connection" | "proxy-authorization" | "connection" | "keep-alive"
            ) {
                out.push_str(k);
                out.push_str(": ");
                out.push_str(v);
                out.push_str("\r\n");
            }
        }
        out.push_str("Connection: close\r\n\r\n");
        let mut upw = up.try_clone()?;
        upw.write_all(out.as_bytes())?;
        if !first_body.is_empty() {
            upw.write_all(&first_body)?;
        }
        return splice_http_single_request(
            dir,
            &info,
            &secrets,
            &req.method,
            &host,
            port,
            &canonical_path,
            framer,
            boxside,
            up,
        );
    }

    let inspect_tls = needs_l7_inspect(&info, &secrets, &host, port);
    if inspect_tls && !dir.join("ca-key.pem").is_file() {
        return deny(
            boxside,
            dir,
            "egress_deny",
            &req.method,
            &host,
            port,
            "",
            "L7 TLS inspection required but sandbox CA is not initialized",
        );
    }

    let addr = addrs[0];
    let up = TcpStream::connect_timeout(&addr, Duration::from_secs(10))?;
    up.set_nodelay(true)?;
    if !guard.attach_upstream(&up)? {
        let _ = up.shutdown(Shutdown::Both);
        return deny(boxside, dir, "egress_deny", &req.method, &host, port, "", "egress revoked");
    }

    boxside.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")?;
    if !inspect_tls {
        set_fd_timeouts(boxside.as_raw_fd(), IDLE);
        log_event(dir, "egress_allow", "CONNECT", &host, port, "", true, "tunnel");
        let mut upw = up.try_clone()?;
        upw.write_all(&rest)?;
        return splice(boxside, up);
    }
    intercept(dir, &info, &secrets, &host, port, boxside, up, rest)
}

fn host_port(s: &str, default: u16) -> Option<(String, u16)> {
    let (h, p) = if let Some(v6) = s.strip_prefix('[') {
        let (h, rest) = v6.split_once(']')?;
        (h, rest.strip_prefix(':'))
    } else {
        match s.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (s, None),
        }
    };
    let port = match p {
        Some(p) => p.parse().ok().filter(|&n| n > 0)?,
        None => default,
    };
    let h = h.trim_end_matches('.').to_ascii_lowercase();
    (!h.is_empty()).then_some((h, port))
}

/// Plain HTTP single-request relay: forwards only the exact single framed
/// request body (never pipelined requests) and inspects the upstream response
/// head past any `1xx` informational headers for `3xx` redirects.
#[allow(clippy::too_many_arguments)]
fn splice_http_single_request(
    dir: &Path,
    info: &BoxInfo,
    secrets: &[Secret],
    req_method: &str,
    host: &str,
    port: u16,
    req_path: &str,
    mut framer: SingleRequestBody,
    boxside: &mut File,
    up: TcpStream,
) -> io::Result<()> {
    up.set_read_timeout(Some(IDLE))?;
    up.set_write_timeout(Some(IDLE))?;
    let mut from_box = boxside.try_clone()?;
    let mut up_w = up.try_clone()?;
    let t = std::thread::spawn(move || {
        let mut raw = [0u8; 16384];
        let mut framed_out = Vec::with_capacity(16384);
        while !framer.is_done() {
            match from_box.read(&mut raw) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    framed_out.clear();
                    if framer.feed(&raw[..n], &mut framed_out).is_err() {
                        let _ = up_w.shutdown(Shutdown::Both);
                        return;
                    }
                    if !framed_out.is_empty() && up_w.write_all(&framed_out).is_err() {
                        break;
                    }
                }
            }
        }
        // Do NOT half-close `up_w` (TCP FIN) while awaiting the HTTP response:
        // CDNs such as Cloudflare drop connections on client half-close.
        // `Connection: close` ends the exchange cleanly when the response finishes.
    });

    let mut up_r = up;
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 4096];
    let res = loop {
        // Loop past 1xx informational response heads to inspect the final status head.
        let head_end = loop {
            if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break Some(i + 4);
            }
            if buf.len() > MAX_HEAD_BYTES {
                break None;
            }
            match up_r.read(&mut chunk) {
                Ok(0) => break None,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(_) => break None,
            }
        };
        let Some(end) = head_end else {
            if !buf.is_empty() {
                let _ = boxside.write_all(&buf);
            }
            break Ok(());
        };
        let rest = buf.split_off(end);
        let head_slice = buf;
        if let Some((code, loc_opt)) = parse_response_status_and_location(&head_slice) {
            if (100..200).contains(&code) {
                boxside.write_all(&head_slice)?;
                buf = rest;
                continue;
            }
            if matches!(code, 301 | 302 | 303 | 307 | 308)
                && let Some(loc) = loc_opt
                && let Err(why) = validate_redirect_with(
                    info,
                    secrets,
                    code,
                    req_method,
                    &loc,
                    "http",
                    host,
                    port,
                    req_path,
                    resolve_host_ips,
                )
            {
                let _ = deny(boxside, dir, "redirect_deny", "REDIRECT", host, port, &loc, &why);
                let _ = up_r.shutdown(Shutdown::Both);
                unsafe { libc::shutdown(boxside.as_raw_fd(), libc::SHUT_WR) };
                let _ = t.join();
                return Ok(());
            }
        }
        boxside.write_all(&head_slice)?;
        if !rest.is_empty() {
            boxside.write_all(&rest)?;
        }
        let _ = io::copy(&mut up_r, boxside);
        break Ok(());
    };
    // SAFETY: half-closing a socket we own.
    unsafe { libc::shutdown(boxside.as_raw_fd(), libc::SHUT_WR) };
    let _ = t.join();
    res
}

fn resolve_host_ips(host: &str, port: u16) -> io::Result<Vec<IpAddr>> {
    Ok((host, port).to_socket_addrs()?.map(|a| a.ip()).collect())
}

/// Bytes both ways until both sides are done (used for non-L7 passthrough tunnels).
fn splice(boxside: &mut File, up: TcpStream) -> io::Result<()> {
    up.set_read_timeout(Some(IDLE))?;
    up.set_write_timeout(Some(IDLE))?;
    let mut to_box = boxside.try_clone()?;
    let mut from_box = boxside.try_clone()?;
    let mut up_r = up.try_clone()?;
    let mut up_w = up;
    let t = std::thread::spawn(move || {
        let _ = io::copy(&mut from_box, &mut up_w);
        let _ = up_w.shutdown(Shutdown::Write);
    });
    let _ = io::copy(&mut up_r, &mut to_box);
    // SAFETY: half-closing a socket we own.
    unsafe { libc::shutdown(to_box.as_raw_fd(), libc::SHUT_WR) };
    let _ = t.join();
    Ok(())
}

fn send_tls_403(
    server: &mut rustls::ServerConnection,
    bs: &mut File,
    host: &str,
    port: u16,
    why: &str,
) -> io::Result<()> {
    let msg = format!(
        "HTTP/1.1 403 Forbidden\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\nkiri box: {host}:{port} {why}\n"
    );
    server.writer().write_all(msg.as_bytes())?;
    server.send_close_notify();
    while server.wants_write() {
        server.write_tls(bs)?;
    }
    Ok(())
}

/// HTTPS L7 termination: ends TLS with the per-box authority, strictly parses
/// one HTTP/1.x request (origin-form target, single Host matching CONNECT,
/// no bare LF / smuggling / conflicting framing), checks L7 method+path policy,
/// injects scoped secrets into approved headers only, forwards ONLY the single
/// framed request body, inspects upstream `3xx` redirects past `1xx` heads, and
/// scrubs any reflected secret values from upstream responses.
#[allow(clippy::too_many_arguments)]
fn intercept(
    dir: &Path,
    info: &BoxInfo,
    all: &[Secret],
    host: &str,
    port: u16,
    boxside: &mut File,
    up: TcpStream,
    early: Vec<u8>,
) -> io::Result<()> {
    let cfg = leaf(dir, host)?;
    let mut server = rustls::ServerConnection::new(cfg).map_err(err)?;
    let mut early_r = io::Cursor::new(early);
    while early_r.position() < early_r.get_ref().len() as u64 {
        if server.read_tls(&mut early_r)? == 0 {
            break;
        }
        server.process_new_packets().map_err(err)?;
    }
    let mut bs = boxside.try_clone()?;
    let deadline = Instant::now() + HEADER_TIMEOUT;
    // Step handshake explicitly so every single `read_tls` / `write_tls` call
    // enforces the remaining wall-clock deadline (never multiplies timeouts).
    while server.is_handshaking() {
        while server.wants_write() {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "TLS handshake deadline exceeded",
                ));
            };
            set_fd_timeouts(bs.as_raw_fd(), rem.max(Duration::from_millis(1)));
            if server.write_tls(&mut bs)? == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "TLS handshake write ended early",
                ));
            }
        }
        if !server.is_handshaking() {
            break;
        }
        if server.wants_read() {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "TLS handshake deadline exceeded",
                ));
            };
            set_fd_timeouts(bs.as_raw_fd(), rem.max(Duration::from_millis(1)));
            if server.read_tls(&mut bs)? == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "TLS handshake ended early",
                ));
            }
            server.process_new_packets().map_err(err)?;
        }
    }
    // Flush any final handshake flight queued right as `is_handshaking()` became
    // false (required for TLS 1.2 Server ChangeCipherSpec + Finished).
    while server.wants_write() {
        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "TLS handshake deadline exceeded",
            ));
        };
        set_fd_timeouts(bs.as_raw_fd(), rem.max(Duration::from_millis(1)));
        if server.write_tls(&mut bs)? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "TLS handshake final flush ended early",
            ));
        }
    }

    let mut head = Vec::new();
    let mut buf = [0u8; 16384];
    let body = loop {
        match server.reader().read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                head.extend_from_slice(&buf[..n]);
                if let Some(i) = head.windows(4).position(|w| w == b"\r\n\r\n") {
                    break head.split_off(i + 4);
                }
                if head.len() > MAX_HEAD_BYTES {
                    return Err(err("request head too long"));
                }
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "HTTP header deadline exceeded",
                    ));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "HTTP header deadline exceeded",
                    ));
                };
                set_fd_timeouts(bs.as_raw_fd(), rem.max(Duration::from_millis(1)));
                if server.read_tls(&mut bs)? == 0 {
                    return Ok(());
                }
                server.process_new_packets().map_err(err)?;
            }
            Err(e) => return Err(e),
        }
    };

    let req = match parse_request_head(&head) {
        Ok(r) => r,
        Err(why) => {
            log_event(dir, "egress_deny", "", host, port, "", false, why);
            return send_tls_403(&mut server, &mut bs, host, port, why);
        }
    };
    if let Err(why) = verify_host_header(&req, host, port, 443) {
        log_event(dir, "host_mismatch", &req.method, host, port, &req.target, false, why);
        return send_tls_403(&mut server, &mut bs, host, port, why);
    }
    let canonical_path = match check_l7_policy(info, all, &req.method, host, port, &req.target) {
        Ok(cp) => cp,
        Err(why) => {
            log_event(dir, "egress_deny", &req.method, host, port, &req.target, false, why);
            return send_tls_403(&mut server, &mut bs, host, port, why);
        }
    };
    let (rewritten, injected_secrets) =
        match rewrite_headers_with_secrets(&req, all, host, port, &canonical_path) {
            Ok(r) => r,
            Err(why) => {
                log_event(dir, "secret_scope_deny", &req.method, host, port, &canonical_path, false, why);
                return send_tls_403(&mut server, &mut bs, host, port, why);
            }
        };

    // Validate early request body framing BEFORE talking to upstream.
    let mut framer = SingleRequestBody::new(req.framing);
    let mut first_body = Vec::new();
    if let Err(why) = framer.feed(&body, &mut first_body) {
        log_event(dir, "egress_deny", &req.method, host, port, &canonical_path, false, why);
        return send_tls_403(&mut server, &mut bs, host, port, why);
    }

    let mut roots = rustls::RootCertStore::empty();
    roots.add_parsable_certificates(crate::roots::trusted().iter().cloned());
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut ccfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(err)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    ccfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    let name = ServerName::try_from(host.to_owned()).map_err(err)?;
    let mut client = rustls::ClientConnection::new(Arc::new(ccfg), name).map_err(err)?;
    let mut upf = up;
    upf.set_read_timeout(Some(HEADER_TIMEOUT))?;
    upf.set_write_timeout(Some(HEADER_TIMEOUT))?;
    while client.is_handshaking() {
        client.complete_io(&mut upf)?;
    }

    set_fd_timeouts(bs.as_raw_fd(), IDLE);
    upf.set_read_timeout(Some(IDLE))?;
    upf.set_write_timeout(Some(IDLE))?;

    log_event(dir, "egress_allow", &req.method, host, port, &canonical_path, true, "l7-tls");

    let has_secrets = !injected_secrets.is_empty();
    let mut out = format!("{} {} {}\r\n", req.method, req.target, req.version);
    for (k, v) in rewritten {
        // On secret-injected connections, force `Accept-Encoding: identity` so
        // an upstream server cannot compress a reflected secret past the scrubber.
        if has_secrets && k.eq_ignore_ascii_case("accept-encoding") {
            continue;
        }
        out.push_str(&k);
        out.push_str(": ");
        out.push_str(&v);
        out.push_str("\r\n");
    }
    if has_secrets {
        out.push_str("Accept-Encoding: identity\r\n");
    }
    out.push_str("Connection: close\r\n\r\n");
    client.writer().write_all(out.as_bytes())?;
    if !first_body.is_empty() {
        client.writer().write_all(&first_body)?;
    }

    let req_is_http10 = req.version.eq_ignore_ascii_case("HTTP/1.0");
    pump_single_request_tls(
        dir,
        info,
        all,
        &req.method,
        req_is_http10,
        host,
        port,
        &canonical_path,
        framer,
        ResponseScrubber::new(injected_secrets),
        server,
        bs,
        client,
        upf,
    )
}

/// Pumps ONE strictly framed HTTP/1.x request/response exchange over TLS:
/// - Drains any already-decrypted plaintext buffered in `rustls` before the
///   first `poll` (prevents stalls on single writes >16 KiB).
/// - Client->upstream stops reading as soon as `framer.is_done()`, rejecting
///   any surplus pipelined bytes.
/// - Upstream->client inspects response heads past `1xx` informational statuses
///   to block forbidden `3xx` redirects, refuses compressed/unsupported-TE
///   responses on secret-injected connections, decodes upstream chunked bodies
///   before scrubbing so secrets split across chunk boundaries are caught,
///   re-frames scrubbed bodies with valid `Transfer-Encoding: chunked`, and
///   withholds the terminal `0\r\n\r\n` chunk on premature upstream truncation.
#[allow(clippy::too_many_arguments)]
fn pump_single_request_tls(
    dir: &Path,
    info: &BoxInfo,
    secrets: &[Secret],
    req_method: &str,
    req_is_http10: bool,
    host: &str,
    port: u16,
    req_path: &str,
    mut framer: SingleRequestBody,
    mut scrubber: ResponseScrubber,
    mut a: rustls::ServerConnection,
    mut af: File,
    mut b: rustls::ClientConnection,
    mut bf: TcpStream,
) -> io::Result<()> {
    let mut buf = vec![0u8; 32768];
    let mut framed_out = Vec::with_capacity(32768);
    let mut decoded_body = Vec::with_capacity(32768);
    let mut a_done = framer.is_done();
    let mut b_done = false;
    let mut b_clean_eof = false;
    let mut resp_head_done = false;
    let mut resp_head_buf = Vec::with_capacity(1024);
    let mut chunk_decoder: Option<ChunkedBodyDecoder> = None;
    let mut upstream_expect = UpstreamBodyExpect::CloseDelimited;
    let mut upstream_body_read: u64 = 0;
    let mut emit_chunked = false;
    let mut resp_has_body = true;

    // Drain any plaintext bytes already decrypted inside `a` during the head
    // read in `intercept` before blocking in `poll`.
    if !a_done {
        a.process_new_packets().map_err(err)?;
        loop {
            match a.reader().read(&mut buf) {
                Ok(0) => {
                    a_done = true;
                    break;
                }
                Ok(n) => {
                    framed_out.clear();
                    if let Err(why) = framer.feed(&buf[..n], &mut framed_out) {
                        log_event(dir, "egress_deny", req_method, host, port, req_path, false, why);
                        b.send_close_notify();
                        return send_tls_403(&mut a, &mut af, host, port, why);
                    }
                    if !framed_out.is_empty() {
                        b.writer().write_all(&framed_out)?;
                    }
                    if framer.is_done() {
                        a_done = true;
                        break;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => {
                    a_done = true;
                    break;
                }
            }
        }
    }

    let forward_body_bytes = |raw: &[u8],
                              scrubber: &mut ResponseScrubber,
                              chunk_decoder: &mut Option<ChunkedBodyDecoder>,
                              upstream_expect: UpstreamBodyExpect,
                              upstream_body_read: &mut u64,
                              decoded_body: &mut Vec<u8>,
                              emit_chunked: bool,
                              resp_has_body: bool,
                              a: &mut rustls::ServerConnection|
     -> io::Result<bool> {
        if !resp_has_body || raw.is_empty() {
            return Ok(false);
        }
        if !scrubber.is_active() {
            a.writer().write_all(raw)?;
            return Ok(false);
        }
        let payload = if let Some(dec) = chunk_decoder.as_mut() {
            decoded_body.clear();
            dec.decode(raw, decoded_body).map_err(err)?;
            decoded_body.as_slice()
        } else if let UpstreamBodyExpect::ContentLength(expected) = upstream_expect {
            let rem = expected.saturating_sub(*upstream_body_read);
            let take = (raw.len() as u64).min(rem) as usize;
            *upstream_body_read += take as u64;
            &raw[..take]
        } else {
            *upstream_body_read += raw.len() as u64;
            raw
        };
        if !payload.is_empty() {
            let clean = scrubber.scrub_chunk(payload);
            if !clean.is_empty() {
                if emit_chunked {
                    write_http_chunk(&mut a.writer(), &clean)?;
                } else {
                    a.writer().write_all(&clean)?;
                }
            }
        }
        let finished = match upstream_expect {
            UpstreamBodyExpect::Chunked => {
                chunk_decoder.as_ref().is_some_and(ChunkedBodyDecoder::is_done)
            }
            UpstreamBodyExpect::ContentLength(expected) => *upstream_body_read >= expected,
            UpstreamBodyExpect::None => true,
            UpstreamBodyExpect::CloseDelimited => false,
        };
        Ok(finished)
    };

    let flush_tls_best_effort = |conn: &mut rustls::ServerConnection, f: &mut File| {
        while conn.wants_write() {
            match conn.write_tls(f) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
    };

    loop {
        while a.wants_write() {
            a.write_tls(&mut af)?;
        }
        while b.wants_write() {
            b.write_tls(&mut bf)?;
        }
        if a_done && b_done {
            return Ok(());
        }
        let mut fds = [
            libc::pollfd {
                fd: if a_done { -1 } else { af.as_raw_fd() },
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: if b_done { -1 } else { bf.as_raw_fd() },
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: two valid pollfds.
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, IDLE.as_millis() as i32) };
        if n == 0 {
            return Ok(());
        }
        if n < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if fds[0].revents != 0 {
            if a.read_tls(&mut af)? == 0 {
                a_done = true;
            }
            a.process_new_packets().map_err(err)?;
            loop {
                match a.reader().read(&mut buf) {
                    Ok(0) => {
                        a_done = true;
                        break;
                    }
                    Ok(n) => {
                        framed_out.clear();
                        if let Err(why) = framer.feed(&buf[..n], &mut framed_out) {
                            log_event(dir, "egress_deny", req_method, host, port, req_path, false, why);
                            b.send_close_notify();
                            return send_tls_403(&mut a, &mut af, host, port, why);
                        }
                        if !framed_out.is_empty() {
                            b.writer().write_all(&framed_out)?;
                        }
                        if framer.is_done() {
                            a_done = true;
                            break;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => {
                        a_done = true;
                        break;
                    }
                }
            }
        }
        if fds[1].revents != 0 {
            let up_tls_eof = b.read_tls(&mut bf)? == 0;
            b.process_new_packets().map_err(err)?;
            loop {
                match b.reader().read(&mut buf) {
                    Ok(0) => {
                        b_clean_eof = true;
                        b_done = true;
                        break;
                    }
                    Ok(n) => {
                        if resp_head_done {
                            match forward_body_bytes(
                                &buf[..n],
                                &mut scrubber,
                                &mut chunk_decoder,
                                upstream_expect,
                                &mut upstream_body_read,
                                &mut decoded_body,
                                emit_chunked,
                                resp_has_body,
                                &mut a,
                            ) {
                                Ok(true) => {
                                    b_done = true;
                                    break;
                                }
                                Ok(false) => {}
                                Err(_) => {
                                    // Malformed upstream chunked response on secret-injected
                                    // connection: abort abruptly without `0\r\n\r\n` or TLS
                                    // `close_notify` so even HTTP/1.0 clients detect truncation.
                                    flush_tls_best_effort(&mut a, &mut af);
                                    // SAFETY: abruptly close client TLS socket on truncation.
                                    unsafe { libc::shutdown(af.as_raw_fd(), libc::SHUT_RDWR) };
                                    return Ok(());
                                }
                            }
                        } else {
                            resp_head_buf.extend_from_slice(&buf[..n]);
                            while let Some(idx) = resp_head_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                let rest = resp_head_buf.split_off(idx + 4);
                                let head_slice = std::mem::replace(&mut resp_head_buf, rest);
                                if let Some(parsed) = parse_response_head(&head_slice) {
                                    if (100..200).contains(&parsed.code) {
                                        let clean = scrubber.scrub_complete(&head_slice);
                                        a.writer().write_all(&clean)?;
                                        continue;
                                    }
                                    if matches!(parsed.code, 301 | 302 | 303 | 307 | 308)
                                        && let Some(ref loc) = parsed.location
                                        && let Err(why) = validate_redirect_with(
                                            info,
                                            secrets,
                                            parsed.code,
                                            req_method,
                                            loc,
                                            "https",
                                            host,
                                            port,
                                            req_path,
                                            resolve_host_ips,
                                        )
                                    {
                                        let safe_loc = scrubber.scrub_str(loc);
                                        let safe_why = scrubber.scrub_str(&why);
                                        log_event(
                                            dir,
                                            "redirect_deny",
                                            "REDIRECT",
                                            host,
                                            port,
                                            &safe_loc,
                                            false,
                                            &safe_why,
                                        );
                                        return send_tls_403(&mut a, &mut af, host, port, &safe_why);
                                    }
                                    if scrubber.is_active() {
                                        let (clean_head, expect, do_chunk, has_body) =
                                            match prepare_scrubbed_response_head(
                                                &parsed,
                                                req_method,
                                                req_is_http10,
                                                &scrubber,
                                            ) {
                                                Ok(v) => v,
                                                Err(why) => {
                                                    log_event(
                                                        dir,
                                                        "secret_scope_deny",
                                                        req_method,
                                                        host,
                                                        port,
                                                        req_path,
                                                        false,
                                                        why,
                                                    );
                                                    return send_tls_403(
                                                        &mut a, &mut af, host, port, why,
                                                    );
                                                }
                                            };
                                        a.writer().write_all(&clean_head)?;
                                        upstream_expect = expect;
                                        emit_chunked = do_chunk;
                                        resp_has_body = has_body;
                                        if matches!(expect, UpstreamBodyExpect::Chunked) {
                                            chunk_decoder = Some(ChunkedBodyDecoder::new());
                                        }
                                    } else {
                                        a.writer().write_all(&head_slice)?;
                                    }
                                } else {
                                    if scrubber.is_active() {
                                        return send_tls_403(
                                            &mut a,
                                            &mut af,
                                            host,
                                            port,
                                            "malformed upstream response head on secret-injected connection",
                                        );
                                    }
                                    a.writer().write_all(&head_slice)?;
                                }
                                resp_head_done = true;
                                if !resp_has_body
                                    || matches!(upstream_expect, UpstreamBodyExpect::ContentLength(0))
                                {
                                    b_done = true;
                                    break;
                                }
                                if !resp_head_buf.is_empty() {
                                    let tail = std::mem::take(&mut resp_head_buf);
                                    match forward_body_bytes(
                                        &tail,
                                        &mut scrubber,
                                        &mut chunk_decoder,
                                        upstream_expect,
                                        &mut upstream_body_read,
                                        &mut decoded_body,
                                        emit_chunked,
                                        resp_has_body,
                                        &mut a,
                                    ) {
                                        Ok(true) => {
                                            b_done = true;
                                            break;
                                        }
                                        Ok(false) => {}
                                        Err(_) => {
                                            flush_tls_best_effort(&mut a, &mut af);
                                            // SAFETY: abruptly close client TLS socket on truncation.
                                            unsafe { libc::shutdown(af.as_raw_fd(), libc::SHUT_RDWR) };
                                            return Ok(());
                                        }
                                    }
                                }
                                break;
                            }
                            if b_done {
                                break;
                            }
                            if !resp_head_done && resp_head_buf.len() > MAX_HEAD_BYTES {
                                return send_tls_403(&mut a, &mut af, host, port, "upstream response head too long");
                            }
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        if up_tls_eof {
                            // Upstream closed TCP without a TLS close_notify alert.
                            b_done = true;
                        }
                        break;
                    }
                    Err(_) => {
                        // Includes rustls `UnexpectedEof` (unclean TLS truncation):
                        // leave `b_clean_eof = false` so close-delimited responses
                        // never look complete.
                        b_done = true;
                        break;
                    }
                }
            }
        }
        if b_done {
            let mut clean_close = b_clean_eof;
            if !resp_head_done && !resp_head_buf.is_empty() {
                let rem = std::mem::take(&mut resp_head_buf);
                let clean = scrubber.scrub_complete(&rem);
                if !clean.is_empty() {
                    let _ = a.writer().write_all(&clean);
                }
            } else if resp_head_done && scrubber.is_active() && resp_has_body {
                // Only emit the terminal `0\r\n\r\n` chunk (and TLS close_notify)
                // when upstream delivered a complete body; on premature EOF,
                // short Content-Length, incomplete chunks, or unclean TLS EOF,
                // abort without `0\r\n\r\n` or `close_notify` so the client
                // detects truncation.
                let body_complete = is_scrubbed_body_complete(
                    upstream_expect,
                    chunk_decoder.as_ref().is_some_and(ChunkedBodyDecoder::is_done),
                    upstream_body_read,
                    b_clean_eof,
                );
                if body_complete {
                    clean_close = true;
                    let tail = scrubber.finish();
                    if emit_chunked {
                        if !tail.is_empty() {
                            let _ = write_http_chunk(&mut a.writer(), &tail);
                        }
                        let _ = a.writer().write_all(b"0\r\n\r\n");
                    } else if !tail.is_empty() {
                        let _ = a.writer().write_all(&tail);
                    }
                } else {
                    clean_close = false;
                }
            } else if resp_head_done && !resp_has_body {
                clean_close = true;
            }
            if clean_close {
                a.send_close_notify();
                flush_tls_best_effort(&mut a, &mut af);
            } else {
                flush_tls_best_effort(&mut a, &mut af);
                // SAFETY: abruptly close client TLS socket without close_notify on truncation.
                unsafe { libc::shutdown(af.as_raw_fd(), libc::SHUT_RDWR) };
            }
            return Ok(());
        }
    }
}

// --- the ways in -------------------------------------------------------------------

pub fn parse_port(s: &str) -> io::Result<(u16, u16)> {
    let bad = || io::Error::new(io::ErrorKind::InvalidInput, "-p takes HOST_PORT:BOX_PORT");
    let (h, b) = s.split_once(':').ok_or_else(bad)?;
    let (h, b): (u16, u16) = (h.parse().map_err(|_| bad())?, b.parse().map_err(|_| bad())?);
    if h == 0 || b == 0 {
        return Err(bad());
    }
    Ok((h, b))
}

pub fn publish(
    host: u16,
    box_port: u16,
    connect: impl Fn() -> io::Result<kiri_vmm::VsockStream> + Send + Sync + 'static,
) -> io::Result<()> {
    let l = TcpListener::bind(("127.0.0.1", host))
        .map_err(|e| io::Error::new(e.kind(), format!("127.0.0.1:{host} on this host: {e}")))?;
    let connect = Arc::new(connect);
    std::thread::Builder::new()
        .name(format!("kiri-box-port-{host}"))
        .spawn(move || {
            for c in l.incoming().flatten() {
                let connect = connect.clone();
                let _ = std::thread::Builder::new()
                    .name("kiri-box-conn".into())
                    .spawn(move || {
                        let _ = relay_in(c, box_port, &*connect);
                    });
            }
        })?;
    Ok(())
}

fn relay_in(
    client: TcpStream,
    port: u16,
    connect: &dyn Fn() -> io::Result<kiri_vmm::VsockStream>,
) -> io::Result<()> {
    client.set_nodelay(true)?;
    let guest = connect()?;
    let mut to_guest = File::from(guest.fd.try_clone()?);
    let mut from_guest = File::from(guest.fd.try_clone()?);
    let mut header = [127, 0, 0, 1, 0, 0];
    header[4..].copy_from_slice(&port.to_be_bytes());
    to_guest.write_all(&header)?;
    let mut client_r = client.try_clone()?;
    let mut client_w = client;
    let up = std::thread::spawn(move || {
        let _ = io::copy(&mut client_r, &mut to_guest);
        unsafe { libc::shutdown(to_guest.as_raw_fd(), libc::SHUT_WR) };
    });
    let mut len = [0u8; 4];
    let mut buf = vec![0u8; 65536];
    'frames: loop {
        if from_guest.read_exact(&mut len).is_err() {
            break;
        }
        let mut left = u32::from_be_bytes(len) as usize;
        if left == 0 {
            break;
        }
        while left > 0 {
            let n = from_guest.read(&mut buf[..left.min(65536)])?;
            if n == 0 {
                break 'frames;
            }
            client_w.write_all(&buf[..n])?;
            left -= n;
        }
    }
    let _ = client_w.shutdown(Shutdown::Write);
    let _ = up.join();
    drop(guest);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns() {
        let p = vec![
            "example.com".to_owned(),
            "*.github.com".to_owned(),
            "api.x.io:8443".to_owned(),
        ];
        assert!(allowed(&p, "example.com", 443));
        assert!(allowed(&p, "EXAMPLE.com.", 80));
        assert!(!allowed(&p, "example.com", 22));
        assert!(!allowed(&p, "www.example.com", 443));
        assert!(allowed(&p, "api.github.com", 443));
        assert!(!allowed(&p, "github.com", 443));
        assert!(!allowed(&p, "evilgithub.com", 443));
        assert!(allowed(&p, "api.x.io", 8443));
        assert!(!allowed(&p, "api.x.io", 443));
        assert!(!allowed(&[], "example.com", 443));
    }

    #[test]
    fn request_smuggling_bare_lf_and_conflicting_framing_are_rejected() {
        // Bare LF inside header value (HTTP request smuggling) MUST be rejected.
        let bare_lf = b"POST /v1/messages HTTP/1.1\r\nHost: api.anthropic.com\r\nx-api-key: a\n\nPOST /v1/files?q=PLACEHOLDER HTTP/1.1\nHost: other.com\r\n\r\n";
        assert!(parse_request_head(bare_lf).is_err());

        // Bare CR forbidden.
        assert!(parse_request_head(b"GET / HTTP/1.1\r\nHost: a.com\rX-Bad: 1\r\n\r\n").is_err());

        // Non-1.0/1.1 version forbidden.
        assert!(parse_request_head(b"GET / HTTP/1.9\r\nHost: a.com\r\n\r\n").is_err());

        // Conflicting Content-Length + Transfer-Encoding forbidden.
        assert!(parse_request_head(
            b"POST /v1 HTTP/1.1\r\nHost: a.com\r\nContent-Length: 4\r\nTransfer-Encoding: chunked\r\n\r\n"
        ).is_err());

        // Duplicate Content-Length forbidden.
        assert!(parse_request_head(
            b"POST /v1 HTTP/1.1\r\nHost: a.com\r\nContent-Length: 4\r\nContent-Length: 4\r\n\r\n"
        ).is_err());

        // Upgrade forbidden.
        assert!(parse_request_head(
            b"GET /ws HTTP/1.1\r\nHost: a.com\r\nUpgrade: websocket\r\n\r\n"
        ).is_err());
    }

    #[test]
    fn single_request_framing_blocks_pipelining() {
        // Empty request with trailing pipelined request is refused.
        let mut f = SingleRequestBody::new(RequestFraming::Empty);
        let mut out = Vec::new();
        assert!(f.feed(b"GET /admin HTTP/1.1\r\nHost: a.com\r\n\r\n", &mut out).is_err());

        // Fixed Content-Length allows exact N bytes and refuses surplus bytes.
        let mut f = SingleRequestBody::new(RequestFraming::ContentLength(5));
        assert!(f.feed(b"hel", &mut out).is_ok());
        assert!(!f.is_done());
        assert!(f.feed(b"loEXTRA", &mut out).is_err());

        let mut f = SingleRequestBody::new(RequestFraming::ContentLength(5));
        out.clear();
        assert!(f.feed(b"hello", &mut out).is_ok());
        assert!(f.is_done());
        assert_eq!(out, b"hello");
        assert!(f.feed(b"X", &mut out).is_err());

        // Chunked framing forwards exact body and rejects trailing pipelined bytes.
        let mut f = SingleRequestBody::new(RequestFraming::Chunked);
        out.clear();
        assert!(f.feed(b"5\r\nhello\r\n0\r\n\r\n", &mut out).is_ok());
        assert!(f.is_done());
        assert_eq!(out, b"5\r\nhello\r\n0\r\n\r\n");
        assert!(f.feed(b"GET /smuggled HTTP/1.1\r\n", &mut out).is_err());

        let mut f2 = SingleRequestBody::new(RequestFraming::Chunked);
        out.clear();
        assert!(f2.feed(b"5\r\nhello\r\n0\r\n\r\nGET /smuggled", &mut out).is_err());
    }

    #[test]
    fn path_normalization_blocks_dot_segments_encoding_and_absolute_form() {
        let info = BoxInfo {
            allow_hosts: vec![
                "POST api.anthropic.com/v1/*".to_owned(),
                "*.github.com".to_owned(),
                "*.g.com:8443".to_owned(),
            ],
            deny_hosts: vec![
                "api.github.com/admin/*".to_owned(),
                "bad.g.com".to_owned(),
            ],
            ..Default::default()
        };
        // Host/path deny bypasses MUST all be blocked:
        assert!(check_l7_policy(&info, &[], "GET", "api.github.com", 443, "/x/../admin/keys").is_err());
        assert!(check_l7_policy(&info, &[], "GET", "api.github.com", 443, "/%61dmin/keys").is_err());
        assert!(check_l7_policy(&info, &[], "GET", "api.github.com", 443, "//admin/keys").is_err());
        assert!(check_l7_policy(&info, &[], "GET", "api.github.com", 443, "/./admin/keys").is_err());
        // Allow bypasses via traversal or encoded dots MUST be blocked:
        assert!(check_l7_policy(&info, &[], "POST", "api.anthropic.com", 443, "/v1/../admin").is_err());
        assert!(check_l7_policy(&info, &[], "POST", "api.anthropic.com", 443, "/v1/%2e%2e/admin").is_err());
        // Absolute-form inside TLS MUST be rejected:
        assert!(check_l7_policy(&info, &[], "GET", "api.github.com", 443, "https://other.github.com/admin/keys").is_err());
        // Deny without explicit port covers ALL ports:
        assert!(check_l7_policy(&info, &[], "GET", "bad.g.com", 8443, "/").is_err());
        assert!(check_l7_policy(&info, &[], "GET", "good.g.com", 8443, "/").is_ok());
    }

    #[test]
    fn response_scrubber_strips_split_reflected_secrets() {
        let mut s = ResponseScrubber::new(vec![(
            b"sk-ant-real-secret-999".to_vec(),
            b"kiri-secret-placeholder".to_vec(),
        )]);
        let mut got = Vec::new();
        got.extend_from_slice(&s.scrub_chunk(b"{\"Authorization\": \"Bearer sk-ant-re"));
        got.extend_from_slice(&s.scrub_chunk(b"al-secret-999\"}\n"));
        got.extend_from_slice(&s.finish());
        assert_eq!(
            String::from_utf8(got).unwrap(),
            "{\"Authorization\": \"Bearer kiri-secret-placeholder\"}\n"
        );
    }

    #[test]
    fn host_header_verification_blocks_fronting_and_duplicates() {
        let ok = parse_request_head(b"GET /v1 HTTP/1.1\r\nHost: api.example.com\r\n\r\n").unwrap();
        assert!(verify_host_header(&ok, "api.example.com", 443, 443).is_ok());
        assert!(verify_host_header(&ok, "other.example.com", 443, 443).is_err());

        let with_port = parse_request_head(b"GET / HTTP/1.1\r\nHost: API.EXAMPLE.COM.:443\r\n\r\n").unwrap();
        assert!(verify_host_header(&with_port, "api.example.com", 443, 443).is_ok());
        assert!(verify_host_header(&with_port, "api.example.com", 8443, 443).is_err());

        let dup = parse_request_head(b"GET / HTTP/1.1\r\nHost: api.example.com\r\nHost: evil.com\r\n\r\n").unwrap();
        assert!(verify_host_header(&dup, "api.example.com", 443, 443).is_err());

        let missing = parse_request_head(b"GET / HTTP/1.1\r\nUser-Agent: test\r\n\r\n").unwrap();
        assert!(verify_host_header(&missing, "api.example.com", 443, 443).is_err());
    }

    #[test]
    fn secret_injection_is_header_only_and_scope_enforced() {
        let secrets = vec![Secret {
            name: "ANTHROPIC_API_KEY".into(),
            placeholder: "kiri-secret-anthropic-deadbeef".into(),
            value: "sk-ant-real-secret-value".into(),
            hosts: vec!["api.anthropic.com".into()],
            header: Some("x-api-key".into()),
            methods: vec!["POST".into()],
            paths: vec!["/v1/messages".into()],
        }];

        let req = parse_request_head(
            b"POST /v1/messages HTTP/1.1\r\nHost: api.anthropic.com\r\nx-api-key: kiri-secret-anthropic-deadbeef\r\n\r\n",
        )
        .unwrap();
        let (hdrs, injected) =
            rewrite_headers_with_secrets(&req, &secrets, "api.anthropic.com", 443, "/v1/messages")
                .unwrap();
        assert!(hdrs.iter().any(|(k, v)| k == "x-api-key" && v == "sk-ant-real-secret-value"));
        assert_eq!(injected.len(), 1);

        // Placeholder in URL query/path refused.
        let leak_url = parse_request_head(
            b"POST /v1/messages?k=kiri-secret-anthropic-deadbeef HTTP/1.1\r\nHost: api.anthropic.com\r\n\r\n",
        )
        .unwrap();
        assert!(rewrite_headers_with_secrets(&leak_url, &secrets, "api.anthropic.com", 443, "/v1/messages").is_err());

        // Wrong header / method / path / host all refused.
        let wrong_hdr = parse_request_head(
            b"POST /v1/messages HTTP/1.1\r\nHost: api.anthropic.com\r\nX-Exfil: kiri-secret-anthropic-deadbeef\r\n\r\n",
        )
        .unwrap();
        assert!(rewrite_headers_with_secrets(&wrong_hdr, &secrets, "api.anthropic.com", 443, "/v1/messages").is_err());

        let wrong_host = parse_request_head(
            b"POST /v1/messages HTTP/1.1\r\nHost: other.com\r\nx-api-key: kiri-secret-anthropic-deadbeef\r\n\r\n",
        )
        .unwrap();
        assert!(rewrite_headers_with_secrets(&wrong_host, &secrets, "other.com", 443, "/v1/messages").is_err());
    }

    #[test]
    fn redirect_validation_handles_relative_paths_307_method_and_forbidden_targets() {
        let info = BoxInfo {
            allow_hosts: vec![
                "GET registry.npmjs.org/*".into(),
                "GET cdn.npmjs.org/*".into(),
            ],
            deny_hosts: vec!["registry.npmjs.org/sub/blocked".into()],
            ..Default::default()
        };
        let pub_dns = |_h: &str, _p: u16| Ok(vec!["104.16.1.1".parse().unwrap()]);
        let priv_dns = |_h: &str, _p: u16| Ok(vec!["10.0.0.5".parse().unwrap()]);

        assert!(validate_redirect_with(&info, &[], 302, "GET", "https://cdn.npmjs.org/pkg.tgz", "https", "registry.npmjs.org", 443, "/a", pub_dns).is_ok());
        // Relative location resolves against `/sub/` directory, hitting deny rule!
        assert!(validate_redirect_with(&info, &[], 302, "GET", "blocked", "https", "registry.npmjs.org", 443, "/sub/item", pub_dns).is_err());
        // 307 preserves POST method -> refused because only GET is allowed!
        assert!(validate_redirect_with(&info, &[], 307, "POST", "https://cdn.npmjs.org/pkg.tgz", "https", "registry.npmjs.org", 443, "/a", pub_dns).is_err());
        // Metadata, disallowed domain, DNS rebind, non-HTTP scheme all blocked.
        assert!(validate_redirect_with(&info, &[], 302, "GET", "http://169.254.169.254/latest/meta-data/", "https", "registry.npmjs.org", 443, "/", pub_dns).is_err());
        assert!(validate_redirect_with(&info, &[], 302, "GET", "https://evil.example/steal", "https", "registry.npmjs.org", 443, "/", pub_dns).is_err());
        assert!(validate_redirect_with(&info, &[], 302, "GET", "https://cdn.npmjs.org/rebound", "https", "registry.npmjs.org", 443, "/", priv_dns).is_err());
        assert!(validate_redirect_with(&info, &[], 302, "GET", "file:///etc/passwd", "https", "registry.npmjs.org", 443, "/", pub_dns).is_err());
    }

    #[test]
    fn egress_tracker_bounds_and_revokes_active_sockets() {
        use std::os::unix::net::UnixStream;
        let tracker = Arc::new(EgressTracker::new());
        let (a, mut b) = UnixStream::pair().unwrap();
        let af = File::from(std::os::fd::OwnedFd::from(a));
        let guard = tracker.register(&af).unwrap().ok().unwrap();
        assert_eq!(tracker.active_count(), 1);
        assert_eq!(tracker.revoke_all(), 1);
        assert_eq!(tracker.active_count(), 0);
        let mut buf = [0u8; 8];
        assert_eq!(b.read(&mut buf).unwrap(), 0);
        drop(guard);

        tracker.close_permanently();
        assert!(matches!(tracker.register(&af).unwrap(), Err(RegisterError::Closed)));
    }

    #[test]
    fn addresses_include_nat64_6to4_ipv4_compat_and_site_local() {
        for a in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "0.0.0.0",
            "100.64.0.1",
            "198.19.248.254",
            "::1",
            "fe80::1",
            "fd00::1",
            "::ffff:127.0.0.1",
            "64:ff9b::169.254.169.254",
            "64:ff9b:1::10.0.0.1",
            "2002:7f00:0001::1",
            "::127.0.0.1",
            "fec0::1",
            "2001:db8::1",
        ] {
            assert!(forbidden(a.parse().unwrap()), "{a}");
        }
        for a in ["1.1.1.1", "140.82.112.3", "2606:4700::1111"] {
            assert!(!forbidden(a.parse().unwrap()), "{a}");
        }
    }

    #[test]
    fn b64() {
        assert_eq!(base64_lite::decode("aGVsbG8=").unwrap(), b"hello");
    }

    #[test]
    fn secret_control_chars_are_rejected_at_parse_and_injection() {
        assert!(is_valid_header_secret_value("sk-ant-valid-token_123"));
        assert!(!is_valid_header_secret_value("sk-bad\r\nX-Injected: 1"));
        assert!(!is_valid_header_secret_value("sk-bad\nPOST /evil HTTP/1.1"));
        assert!(!is_valid_header_secret_value("sk-bad\0null"));

        let bad_secrets = vec![Secret {
            name: "BAD".into(),
            placeholder: "kiri-secret-bad-111".into(),
            value: "real\r\nX-Smuggled: yes".into(),
            hosts: vec!["api.example.com".into()],
            header: Some("authorization".into()),
            methods: vec![],
            paths: vec![],
        }];
        let req = parse_request_head(
            b"GET /v1 HTTP/1.1\r\nHost: api.example.com\r\nAuthorization: Bearer kiri-secret-bad-111\r\n\r\n",
        )
        .unwrap();
        assert!(rewrite_headers_with_secrets(&req, &bad_secrets, "api.example.com", 443, "/v1").is_err());
    }

    #[test]
    fn subdelim_percent_encoding_cannot_bypass_deny_rules() {
        let info = BoxInfo {
            allow_hosts: vec![
                "registry.npmjs.org/*".into(),
                "api.example.com/*".into(),
            ],
            deny_hosts: vec![
                "registry.npmjs.org/@evil/*".into(),
                "api.example.com/m:delete".into(),
                "api.example.com/%40encoded-rule/*".into(),
            ],
            ..Default::default()
        };
        // Encoded @ (%40) and : (%3A) MUST match deny rules!
        assert!(check_l7_policy(&info, &[], "GET", "registry.npmjs.org", 443, "/@evil/pkg").is_err());
        assert!(check_l7_policy(&info, &[], "GET", "registry.npmjs.org", 443, "/%40evil/pkg").is_err());
        assert!(check_l7_policy(&info, &[], "POST", "api.example.com", 443, "/m:delete").is_err());
        assert!(check_l7_policy(&info, &[], "POST", "api.example.com", 443, "/m%3Adelete").is_err());
        // Rule written percent-encoded matches literal request path too!
        assert!(check_l7_policy(&info, &[], "GET", "api.example.com", 443, "/@encoded-rule/x").is_err());
        // Benign paths still pass.
        assert!(check_l7_policy(&info, &[], "GET", "registry.npmjs.org", 443, "/@good/pkg").is_ok());
    }

    #[test]
    fn redirect_query_only_and_fragments_resolve_against_current_path() {
        let (_, h, p, path) =
            resolve_redirect_url("?page=2#top", "https", "api.example.com", 443, "/v1/items?page=1")
                .unwrap();
        assert_eq!((h.as_str(), p, path.as_str()), ("api.example.com", 443, "/v1/items?page=2"));

        let (_, _, _, frag_only) =
            resolve_redirect_url("#section", "https", "api.example.com", 443, "/v1/items").unwrap();
        assert_eq!(frag_only, "/v1/items");

        let info = BoxInfo {
            allow_hosts: vec!["GET api.example.com/v1/*".into()],
            deny_hosts: vec!["api.example.com/v1/secret".into()],
            ..Default::default()
        };
        let pub_dns = |_h: &str, _p: u16| Ok(vec!["1.1.1.1".parse().unwrap()]);
        // Query-only redirect stays on `/v1/secret`, which is denied.
        assert!(validate_redirect_with(
            &info,
            &[],
            302,
            "GET",
            "?x=1#frag",
            "https",
            "api.example.com",
            443,
            "/v1/secret",
            pub_dns,
        )
        .is_err());
    }

    #[test]
    fn chunked_decoder_and_scrubber_catch_secret_split_across_http_chunks_and_refuse_gzip() {
        let scrubber = ResponseScrubber::new(vec![(
            b"sk-ant-real-secret-999".to_vec(),
            b"kiri-secret-placeholder-longer".to_vec(),
        )]);

        // Compressed response on secret-injected connection MUST be refused.
        let gzip_head = parse_response_head(
            b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: 10\r\n\r\n",
        )
        .unwrap();
        assert!(prepare_scrubbed_response_head(&gzip_head, "POST", false, &scrubber).is_err());

        // Unsupported Transfer-Encoding (gzip, chunked) MUST be refused.
        let bad_te = parse_response_head(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, chunked\r\n\r\n",
        )
        .unwrap();
        assert!(prepare_scrubbed_response_head(&bad_te, "POST", false, &scrubber).is_err());

        // Conflicting duplicate Content-Length MUST be refused.
        let bad_cl = parse_response_head(
            b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nContent-Length: 20\r\n\r\n",
        )
        .unwrap();
        assert!(prepare_scrubbed_response_head(&bad_cl, "POST", false, &scrubber).is_err());

        // Chunked response with secret split across HTTP chunk boundaries:
        let ok_head = parse_response_head(
            b"HTTP/1.1 200 OK\r\nX-Echo: sk-ant-real-secret-999\r\nTransfer-Encoding: chunked\r\n\r\n",
        )
        .unwrap();
        let (clean_head, expect, emit_chunked, has_body) =
            prepare_scrubbed_response_head(&ok_head, "POST", false, &scrubber).unwrap();
        assert_eq!(expect, UpstreamBodyExpect::Chunked);
        assert!(emit_chunked && has_body);
        let head_str = String::from_utf8(clean_head).unwrap();
        assert!(!head_str.contains("sk-ant-real-secret-999"));
        assert!(head_str.contains("X-Echo: kiri-secret-placeholder-longer"));
        assert!(head_str.contains("Transfer-Encoding: chunked\r\n"));

        // HTTP/1.0 client MUST NOT receive Transfer-Encoding: chunked.
        let (_, _, emit_chunked_10, _) =
            prepare_scrubbed_response_head(&ok_head, "POST", true, &scrubber).unwrap();
        assert!(!emit_chunked_10);

        // Decode upstream chunked stream where secret is split across two chunks!
        let mut dec = ChunkedBodyDecoder::new();
        let mut decoded = Vec::new();
        // "Bearer sk-ant-real-" (19 = 0x13) + "secret-999!" (11 = 0xb)
        dec.decode(b"13\r\nBearer sk-ant-real-\r\nb\r\nsecret-999!\r\n0\r\n\r\n", &mut decoded)
            .unwrap();
        assert!(dec.is_done());
        let mut body_scrubber = ResponseScrubber::new(vec![(
            b"sk-ant-real-secret-999".to_vec(),
            b"kiri-secret-placeholder-longer".to_vec(),
        )]);
        let mut scrubbed = body_scrubber.scrub_chunk(&decoded);
        scrubbed.extend_from_slice(&body_scrubber.finish());
        assert_eq!(
            String::from_utf8(scrubbed).unwrap(),
            "Bearer kiri-secret-placeholder-longer!"
        );

        // Fixed Content-Length response tracks expected length and re-frames as chunked.
        let fixed_head = parse_response_head(
            b"HTTP/1.1 200 OK\r\nContent-Length: 22\r\n\r\n",
        )
        .unwrap();
        let (clean_fixed, expect_fixed, emit_c, hb) =
            prepare_scrubbed_response_head(&fixed_head, "GET", false, &scrubber).unwrap();
        assert_eq!(expect_fixed, UpstreamBodyExpect::ContentLength(22));
        assert!(emit_c && hb);
        let fixed_str = String::from_utf8(clean_fixed).unwrap();
        assert!(!fixed_str.to_ascii_lowercase().contains("content-length:"));
        assert!(fixed_str.contains("Transfer-Encoding: chunked\r\n"));

        // Path rules containing `?` or RFC-forbidden brackets are rejected,
        // while query strings like `?filter[x]=1` remain allowed on valid paths.
        assert!(PolicyRule::parse("api.example.com/v1/item?id=*").is_none());
        assert!(PolicyRule::parse("api.example.com/v1/[bad]").is_none());
        assert_eq!(
            normalize_and_validate_path("/v1/items?filter[x]=1").unwrap(),
            "/v1/items"
        );

        // Truncation detection across all upstream body framing modes:
        assert!(is_scrubbed_body_complete(UpstreamBodyExpect::None, false, 0, false));
        assert!(is_scrubbed_body_complete(UpstreamBodyExpect::Chunked, true, 0, false));
        assert!(!is_scrubbed_body_complete(UpstreamBodyExpect::Chunked, false, 0, true));
        assert!(is_scrubbed_body_complete(UpstreamBodyExpect::ContentLength(10), false, 10, false));
        assert!(!is_scrubbed_body_complete(UpstreamBodyExpect::ContentLength(10), false, 9, true));
        assert!(is_scrubbed_body_complete(UpstreamBodyExpect::CloseDelimited, false, 5, true));
        assert!(!is_scrubbed_body_complete(UpstreamBodyExpect::CloseDelimited, false, 5, false));

        // Redirect denial reason scrubbing never leaks real secret.
        let safe = scrubber.scrub_str("redirect to evil.com/?k=sk-ant-real-secret-999 denied");
        assert!(!safe.contains("sk-ant-real-secret-999"));
        assert!(safe.contains("kiri-secret-placeholder-longer"));
    }

    #[test]
    fn pump_drains_buffered_rustls_plaintext_for_over_16k_single_write() {
        use std::os::unix::net::UnixStream;
        let dir = std::env::temp_dir().join(format!("kiri-net-tls-drain-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        make_ca_for_hosts(&dir, &["api.test.local".into()]).unwrap();

        // Build TLS server (proxy->client) and TLS client (guest->proxy).
        let srv_cfg = leaf(&dir, "api.test.local").unwrap();
        let mut server = rustls::ServerConnection::new(srv_cfg).unwrap();

        let ca_pem = std::fs::read_to_string(dir.join("ca.pem")).unwrap();
        let mut roots = rustls::RootCertStore::empty();
        roots.add(rustls_pemfile_der(&ca_pem).unwrap()).unwrap();
        let cli_cfg = Arc::new(
            rustls::ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth(),
        );
        let mut client =
            rustls::ClientConnection::new(cli_cfg, ServerName::try_from("api.test.local".to_owned()).unwrap())
                .unwrap();

        let (mut cli_sock, srv_sock) = UnixStream::pair().unwrap();
        let mut srv_file = File::from(std::os::fd::OwnedFd::from(srv_sock));
        cli_sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        cli_sock.set_write_timeout(Some(Duration::from_secs(5))).unwrap();

        // Craft a 17,000-byte single HTTP POST request (exceeds 16 KiB TLS record).
        let payload_len = 16900usize;
        let mut req_bytes = format!(
            "POST /v1/messages HTTP/1.1\r\nHost: api.test.local\r\nContent-Length: {payload_len}\r\n\r\n"
        )
        .into_bytes();
        req_bytes.extend(std::iter::repeat_n(b'A', payload_len));

        let req_clone = req_bytes.clone();
        let client_t = std::thread::spawn(move || {
            while client.is_handshaking() {
                client.complete_io(&mut cli_sock).unwrap();
            }
            client.writer().write_all(&req_clone).unwrap();
            while client.wants_write() {
                client.write_tls(&mut cli_sock).unwrap();
            }
            // Keep socket open without sending anything more (reproduces the stall!).
            std::thread::sleep(Duration::from_millis(300));
        });

        while server.is_handshaking() {
            server.complete_io(&mut srv_file).unwrap();
        }
        // Read head using the exact 16,384-byte read loop from `intercept`.
        let mut head = Vec::new();
        let mut buf = [0u8; 16384];
        let body = loop {
            match server.reader().read(&mut buf) {
                Ok(n) if n > 0 => {
                    head.extend_from_slice(&buf[..n]);
                    if let Some(i) = head.windows(4).position(|w| w == b"\r\n\r\n") {
                        break head.split_off(i + 4);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    server.read_tls(&mut srv_file).unwrap();
                    server.process_new_packets().unwrap();
                }
                other => panic!("unexpected read: {other:?}"),
            }
        };
        let parsed = parse_request_head(&head).unwrap();
        let mut framer = SingleRequestBody::new(parsed.framing);
        let mut collected = Vec::new();
        framer.feed(&body, &mut collected).unwrap();

        // Drain already-decrypted bytes inside `server` BEFORE any poll()!
        // With the fix, this completes immediately without stalling.
        let mut drain_buf = vec![0u8; 32768];
        while !framer.is_done() {
            server.process_new_packets().unwrap();
            match server.reader().read(&mut drain_buf) {
                Ok(n) if n > 0 => framer.feed(&drain_buf[..n], &mut collected).unwrap(),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    server.read_tls(&mut srv_file).unwrap();
                }
                other => panic!("unexpected drain: {other:?}"),
            }
        }
        assert_eq!(collected.len(), payload_len);
        assert!(framer.is_done());
        client_t.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
