//! `*.kiri.local`: a tiny DNS server on loopback that answers every name
//! under `kiri.local` with 127.0.0.1, where the domain router (domains.rs)
//! picks the container from the Host header. macOS sends these lookups here
//! because of `/etc/resolver/kiri.local`, which `kiri setup` installs once
//! (it needs an administrator). Anything else is refused.
//!
//! Also the relay for container lookups the VM's gateway resolver fails
//! (`serve_relay`): the guest agent sends them here over vsock, and they're
//! asked of the Mac's own resolvers.

use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// The resolver file's port; unprivileged, so the daemon needs no root.
pub const PORT: u16 = 53535;
pub const RESOLVER: &str = "/etc/resolver/kiri.local";
pub const SUFFIX: &str = "kiri.local";

pub fn start() -> io::Result<()> {
    let sock = UdpSocket::bind(("127.0.0.1", PORT))?;
    std::thread::Builder::new().name("kiri-dns".into()).spawn(move || {
        let mut buf = [0u8; 512];
        loop {
            let Ok((n, from)) = sock.recv_from(&mut buf) else { continue };
            if let Some(reply) = answer(&buf[..n]) {
                let _ = sock.send_to(&reply, from);
            }
        }
    })?;
    Ok(())
}

/// True when macOS will send `*.kiri.local` lookups to Kiri.
pub fn installed() -> bool {
    std::fs::read_to_string(RESOLVER).is_ok_and(|s| s.contains(&format!("port {PORT}")))
}

/// One reply for one query: A → 127.0.0.1 under kiri.local, an empty answer
/// for other types there (so AAAA falls back to A), REFUSED elsewhere.
fn answer(q: &[u8]) -> Option<Vec<u8>> {
    if q.len() < 12 || q[2] & 0x80 != 0 || u16::from_be_bytes([q[4], q[5]]) != 1 {
        return None;
    }
    // The question name, as labels.
    let mut i = 12;
    let mut name = String::new();
    loop {
        let len = *q.get(i)? as usize;
        i += 1;
        if len == 0 {
            break;
        }
        if len > 63 {
            return None;
        }
        let label = q.get(i..i + len)?;
        if !name.is_empty() {
            name.push('.');
        }
        name.push_str(&String::from_utf8_lossy(label).to_ascii_lowercase());
        i += len;
    }
    let qtype = u16::from_be_bytes([*q.get(i)?, *q.get(i + 1)?]);
    let question = q.get(12..i + 4)?;
    let ours = name == SUFFIX || name.ends_with(&format!(".{SUFFIX}"));
    let a = ours && qtype == 1;
    let mut r = Vec::with_capacity(question.len() + 28);
    r.extend_from_slice(&q[..2]);
    // QR, AA, RD copied; RCODE 5 (REFUSED) when the name is not ours.
    r.extend_from_slice(&[0x84 | (q[2] & 0x01), if ours { 0 } else { 5 }]);
    r.extend_from_slice(&[0, 1, 0, a as u8, 0, 0, 0, 0]);
    r.extend_from_slice(question);
    if a {
        // A pointer to the question name, class IN, TTL 60, 127.0.0.1.
        r.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 127, 0, 0, 1]);
    }
    Some(r)
}

/// How long one resolver gets to answer a relayed lookup.
const RELAY_TRY: Duration = Duration::from_millis(1500);
/// All the resolvers together: the agent stops waiting at five seconds.
const RELAY_BUDGET: Duration = Duration::from_millis(3500);
/// How long the agent gets to send its query, and to take the reply.
const RELAY_IO: Duration = Duration::from_secs(5);
/// Relayed lookups at once, as many as the agent itself keeps in flight;
/// more are dropped (the client asks again).
const MAX_RELAYS: usize = 256;
static RELAYS: AtomicUsize = AtomicUsize::new(0);

/// One lookup from the guest agent: `u16 len | query` in, `u16 len | reply`
/// out (kiri_proto::DNS_RELAY_PORT). The agent sends here only what the
/// VM's gateway resolver refused or left unanswered, so this is the path
/// while macOS's resolver for the VM network is down.
pub fn serve_relay(stream: kiri_vmm::VsockStream) {
    if RELAYS.fetch_add(1, Ordering::Relaxed) >= MAX_RELAYS {
        RELAYS.fetch_sub(1, Ordering::Relaxed);
        return;
    }
    let spawned = std::thread::Builder::new().name("kiri-dns-relay".into()).spawn(move || {
        relay_one(&stream);
        RELAYS.fetch_sub(1, Ordering::Relaxed);
    });
    if spawned.is_err() {
        RELAYS.fetch_sub(1, Ordering::Relaxed);
    }
}

fn relay_one(stream: &kiri_vmm::VsockStream) {
    let Ok(fd) = stream.fd.try_clone() else { return };
    // A peer that connects and then says nothing doesn't keep a thread.
    // Best effort: without the timeouts the lookup still works.
    if let Err(e) = set_timeouts(fd.as_raw_fd(), RELAY_IO) {
        crate::diag::debug!("DNS relay: no socket timeouts", error = e);
    }
    let mut conn = std::fs::File::from(fd);
    let mut len = [0u8; 2];
    if conn.read_exact(&mut len).is_err() {
        return;
    }
    let qlen = usize::from(u16::from_be_bytes(len));
    if !(12..=4096).contains(&qlen) {
        return;
    }
    let mut qbuf = [0u8; 4096];
    let query = &mut qbuf[..qlen];
    if conn.read_exact(query).is_err() || !is_query(query) {
        return;
    }
    static SAID: AtomicBool = AtomicBool::new(false);
    if should_warn_gateway_dns(super::ports::shared_nat_active(), &SAID) {
        crate::diag::warn!("the VM's DNS at its gateway did not answer; container lookups go through the Mac");
    }
    let scutil = cached_scutil_dns();
    let reply = resolve_relayed_query(
        query,
        Path::new("/etc/resolv.conf"),
        Path::new("/etc/resolver"),
        &scutil,
        super::ports::host_port_53_published(),
        Some(&SELF_LOOP_WARNED),
    );
    let rlen = reply.len().min(usize::from(u16::MAX));
    let hdr = (rlen as u16).to_be_bytes();
    let _ = conn.write_all(&hdr).and_then(|()| conn.write_all(&reply[..rlen]));
}

fn should_warn_gateway_dns(shared_nat_active: bool, said: &AtomicBool) -> bool {
    shared_nat_active && !said.swap(true, Ordering::Relaxed)
}

/// Whether `q` is a standard DNS query with one well-formed question: the
/// only thing the agent sends, and so all that's passed to the Mac's
/// resolvers (some of which listen on the Mac's loopback).
fn is_query(q: &[u8]) -> bool {
    q.len() >= 12
        && q[2] & 0x80 == 0 // QR: a query
        && (q[2] >> 3) & 0x0f == 0 // OPCODE: QUERY
        && u16::from_be_bytes([q[4], q[5]]) == 1
        && q[6..8] == [0, 0] // no answers
        && question_end(q).is_some()
}

fn set_timeouts(fd: std::os::fd::RawFd, t: Duration) -> io::Result<()> {
    let tv = libc::timeval { tv_sec: t.as_secs() as _, tv_usec: t.subsec_micros() as _ };
    let len = std::mem::size_of::<libc::timeval>() as libc::socklen_t;
    for opt in [libc::SO_RCVTIMEO, libc::SO_SNDTIMEO] {
        // SAFETY: a valid timeval for a socket option on a descriptor we hold.
        if unsafe { libc::setsockopt(fd, libc::SOL_SOCKET, opt, (&tv as *const libc::timeval).cast(), len) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// The first answer to `query` from `servers`, tried in order.
fn relay_query(query: &[u8], servers: &[SocketAddr]) -> Option<Vec<u8>> {
    let start = Instant::now();
    let mut buf = vec![0u8; 65_535];
    for server in servers {
        let left = RELAY_BUDGET.checked_sub(start.elapsed())?;
        let bind: SocketAddr = if server.is_ipv4() { ([0, 0, 0, 0], 0).into() } else { (std::net::Ipv6Addr::UNSPECIFIED, 0).into() };
        let Ok(sock) = UdpSocket::bind(bind) else { continue };
        if sock.connect(server).is_err() || sock.send(query).is_err() {
            continue;
        }
        let until = Instant::now() + RELAY_TRY.min(left);
        // Read past stray datagrams until this query's answer or the deadline.
        while let Some(wait) = until.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) {
            if sock.set_read_timeout(Some(wait)).is_err() {
                break;
            }
            let Ok(n) = sock.recv(&mut buf) else { break };
            let r = &buf[..n];
            if n >= 12 && r[..2] == query[..2] && r[2] & 0x80 != 0 {
                if r[2] & 0x02 != 0
                    && let Some(full) = relay_tcp(query, *server, until.saturating_duration_since(Instant::now()))
                {
                    return Some(full);
                }
                return Some(r.to_vec());
            }
        }
    }
    None
}

/// Retries a truncated (`TC=1`) UDP reply over TCP so large responses arrive whole.
fn relay_tcp(query: &[u8], server: SocketAddr, wait: Duration) -> Option<Vec<u8>> {
    if wait.is_zero() {
        return None;
    }
    let mut stream = std::net::TcpStream::connect_timeout(&server, wait).ok()?;
    let _ = stream.set_read_timeout(Some(wait));
    let _ = stream.set_write_timeout(Some(wait));
    let len = u16::try_from(query.len()).ok()?.to_be_bytes();
    stream.write_all(&len).ok()?;
    stream.write_all(query).ok()?;
    let mut rlen = [0u8; 2];
    stream.read_exact(&mut rlen).ok()?;
    let n = usize::from(u16::from_be_bytes(rlen));
    if !(12..=65_535).contains(&n) {
        return None;
    }
    let mut buf = vec![0u8; 65_535];
    stream.read_exact(&mut buf[..n]).ok()?;
    buf.truncate(n);
    (buf[..2] == query[..2] && buf[2] & 0x80 != 0).then_some(buf)
}

/// SERVFAIL for `query`: no resolver on the Mac answered either.
fn servfail(query: &[u8]) -> Vec<u8> {
    let end = question_end(query).unwrap_or(12).min(query.len());
    let mut r = query[..end].to_vec();
    r[2] = 0x80 | (query[2] & 0x79); // QR, opcode and RD kept
    r[3] = 0x80 | 2; // RA, SERVFAIL
    r[6..12].fill(0);
    if end > 12 {
        r[5] = 1;
    } else {
        r[4..6].fill(0);
    }
    r
}

/// Offset just past the first question, if there is one.
fn question_end(q: &[u8]) -> Option<usize> {
    if q.len() < 12 || u16::from_be_bytes([q[4], q[5]]) == 0 {
        return None;
    }
    let mut i = 12;
    loop {
        let len = *q.get(i)? as usize;
        if len == 0 {
            break;
        }
        if len > 63 {
            return None;
        }
        i += 1 + len;
    }
    (i + 5 <= q.len()).then_some(i + 5)
}

/// The first question's name, lowercase, without the trailing dot.
fn question_name(q: &[u8]) -> Option<String> {
    question_end(q)?;
    let mut i = 12;
    let mut name = String::new();
    loop {
        let len = q[i] as usize;
        if len == 0 {
            return Some(name);
        }
        if !name.is_empty() {
            name.push('.');
        }
        name.push_str(&String::from_utf8_lossy(&q[i + 1..i + 1 + len]).to_ascii_lowercase());
        i += 1 + len;
    }
}

static SELF_LOOP_WARNED: AtomicBool = AtomicBool::new(false);

/// How long parsed `scutil --dns` state stays cached before refreshing on the
/// next relayed query; route changes via `PF_ROUTE` also invalidate it at once.
#[cfg_attr(any(not(target_os = "macos"), test), allow(dead_code))]
const SCUTIL_DNS_TTL: Duration = Duration::from_secs(5);
static SCUTIL_DNS_CACHE: Mutex<Option<(Instant, ScutilDns)>> = Mutex::new(None);

/// Invalidates the cached `scutil --dns` resolver snapshot when host routes
/// change (for example, a VPN connecting or disconnecting).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn invalidate_scutil_cache() {
    *SCUTIL_DNS_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Domain-scoped and primary DNS configuration parsed from `scutil --dns` (#1067).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ScutilDns {
    primary: Vec<SocketAddr>,
    domains: Vec<ScutilDomain>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ScutilDomain {
    domain: String,
    servers: Vec<SocketAddr>,
    order: u32,
    supplemental: bool,
}

#[cfg(all(target_os = "macos", not(test)))]
fn cached_scutil_dns() -> ScutilDns {
    {
        let guard = SCUTIL_DNS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, ref parsed)) = *guard
            && at.elapsed() < SCUTIL_DNS_TTL
        {
            return parsed.clone();
        }
    }
    let mut cmd = std::process::Command::new("/usr/sbin/scutil");
    cmd.arg("--dns")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    crate::fdclean::close_extra_fds(&mut cmd);
    let parsed = cmd
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| parse_scutil_dns(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default();
    *SCUTIL_DNS_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), parsed.clone()));
    parsed
}

#[cfg(any(not(target_os = "macos"), test))]
fn cached_scutil_dns() -> ScutilDns {
    ScutilDns::default()
}

fn usable_nameserver_ip(s: &str) -> Option<IpAddr> {
    let ip = s.trim().parse::<IpAddr>().ok()?;
    if ip.is_unspecified() {
        return None;
    }
    if let IpAddr::V6(v6) = ip
        && v6.is_unicast_link_local()
    {
        return None;
    }
    Some(ip)
}

/// Parses `scutil --dns` output, extracting primary nameservers and domain-scoped
/// (`Supplemental` VPN split-DNS) resolvers from the `DNS configuration` section
/// while ignoring `mDNS`, `kiri.local`, and `DNS configuration (for scoped queries)` (#1067).
fn parse_scutil_dns(text: &str) -> ScutilDns {
    #[derive(Default)]
    struct Stanza {
        active: bool,
        domain: Option<String>,
        ips: Vec<IpAddr>,
        port: Option<u16>,
        order: Option<u32>,
        supplemental: bool,
        scoped: bool,
        mdns: bool,
    }

    let mut out = ScutilDns::default();
    let mut cur = Stanza::default();
    let flush = |s: Stanza, out: &mut ScutilDns| {
        if !s.active || s.mdns || (s.scoped && !s.supplemental) {
            return;
        }
        let port = s.port.unwrap_or(53);
        let mut servers = Vec::with_capacity(s.ips.len());
        for ip in s.ips {
            let sa = SocketAddr::new(ip, port);
            if !servers.contains(&sa) {
                servers.push(sa);
            }
        }
        if let Some(domain) = s.domain.filter(|d| !d.is_empty() && d != SUFFIX) {
            if !servers.is_empty() || s.supplemental {
                out.domains.push(ScutilDomain {
                    domain,
                    servers,
                    order: s.order.unwrap_or(200_000),
                    supplemental: s.supplemental,
                });
            }
        } else if out.primary.is_empty() && !servers.is_empty() {
            out.primary = servers;
        }
    };

    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("DNS configuration (") {
            break;
        }
        if trimmed.starts_with("resolver #") {
            flush(std::mem::take(&mut cur), &mut out);
            cur.active = true;
            continue;
        }
        if !cur.active {
            continue;
        }
        let Some((k, v)) = trimmed.split_once(':') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        if key == "domain" {
            let norm = val.trim_matches('.').to_ascii_lowercase();
            if !norm.is_empty() {
                cur.domain = Some(norm);
            }
        } else if key == "nameserver" || key.starts_with("nameserver[") {
            if let Some(ip) = usable_nameserver_ip(val) {
                cur.ips.push(ip);
            }
        } else if key == "port" {
            cur.port = val.parse::<u16>().ok().filter(|&p| p != 0);
        } else if key == "order" {
            cur.order = val.parse::<u32>().ok();
        } else if key == "flags" {
            for flag in val.split(',').map(str::trim) {
                if flag.eq_ignore_ascii_case("Supplemental") {
                    cur.supplemental = true;
                } else if flag.eq_ignore_ascii_case("Scoped") {
                    cur.scoped = true;
                }
            }
        } else if key == "options" && val.split_whitespace().any(|o| o.eq_ignore_ascii_case("mdns")) {
            cur.mdns = true;
        }
    }
    flush(cur, &mut out);
    out
}

fn resolve_relayed_query(
    query: &[u8],
    resolv_conf: &Path,
    resolver_dir: &Path,
    scutil: &ScutilDns,
    skip_loopback_53: bool,
    warn_once: Option<&AtomicBool>,
) -> Vec<u8> {
    let name = question_name(query).unwrap_or_default();
    let (servers, system_supplemental) =
        select_mac_resolvers(&name, resolv_conf, resolver_dir, scutil, skip_loopback_53, warn_once);
    if !servers.is_empty()
        && let Some(reply) = relay_query(query, &servers)
    {
        return reply;
    }
    if servers.is_empty()
        && system_supplemental
        && !skip_loopback_53
        && let Some(reply) = system_resolve_reply(query, &name)
    {
        return reply;
    }
    servfail(query)
}

/// Synthesizes an `A` or `AAAA` response via macOS's system resolver when a
/// `Supplemental` domain in `scutil --dns` carries no direct `nameserver` IP
/// (such as an Apple `NEDNSSettings` DoH/DoT or `NEDNSProxyProvider` profile).
fn system_resolve_reply(query: &[u8], name: &str) -> Option<Vec<u8>> {
    if name.is_empty() || name == SUFFIX || name.ends_with(&format!(".{SUFFIX}")) {
        return None;
    }
    let end = question_end(query)?;
    let qtype = u16::from_be_bytes([query[end - 4], query[end - 3]]);
    let qclass = u16::from_be_bytes([query[end - 2], query[end - 1]]);
    if qclass != 1 || !matches!(qtype, 1 | 28) {
        return None;
    }
    let addrs: Vec<SocketAddr> = (name, 0u16).to_socket_addrs().ok()?.collect();
    if addrs.is_empty() {
        return None;
    }
    let mut v4s = Vec::new();
    let mut v6s = Vec::new();
    for sa in addrs {
        match sa.ip() {
            IpAddr::V4(v4) if !v4.is_unspecified() && !v4.is_loopback() && !v4s.contains(&v4) => v4s.push(v4),
            IpAddr::V6(v6)
                if !v6.is_unspecified() && !v6.is_loopback() && !v6.is_unicast_link_local() && !v6s.contains(&v6) =>
            {
                v6s.push(v6);
            }
            _ => {}
        }
    }
    if v4s.is_empty() && v6s.is_empty() {
        return None;
    }
    let count = if qtype == 1 { v4s.len().min(32) } else { v6s.len().min(32) };
    let mut r = Vec::with_capacity(end + count * 28);
    r.extend_from_slice(&query[..2]);
    r.push(0x80 | (query[2] & 0x01));
    r.push(0x80); // RA=1, NOERROR (ancount=0 is NODATA when only the other family exists)
    r.extend_from_slice(&1u16.to_be_bytes());
    r.extend_from_slice(&(count as u16).to_be_bytes());
    r.extend_from_slice(&[0, 0, 0, 0]);
    r.extend_from_slice(&query[12..end]);
    if qtype == 1 {
        for v4 in v4s.into_iter().take(count) {
            r.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4]);
            r.extend_from_slice(&v4.octets());
        }
    } else {
        for v6 in v6s.into_iter().take(count) {
            r.extend_from_slice(&[0xc0, 0x0c, 0, 28, 0, 1, 0, 0, 0, 60, 0, 16]);
            r.extend_from_slice(&v6.octets());
        }
    }
    Some(r)
}

/// Where the Mac would send a lookup for `name`: the servers of the
/// `/etc/resolver/<domain>` file or `scutil --dns` supplemental domain with the
/// longest domain that `name` is in (VPNs such as NetBird, Tailscale, WireGuard
/// and AnyConnect register split-DNS in `scutil --dns`, #1067), else
/// `/etc/resolv.conf`'s (falling back to `scutil --dns`'s primary resolver).
/// Kiri's own `kiri.local` resolver is skipped: its server answers 127.0.0.1,
/// the Mac's loopback, which means nothing in a container.
#[cfg_attr(not(test), allow(dead_code))]
fn mac_resolvers(name: &str, resolv_conf: &Path, resolver_dir: &Path) -> Vec<SocketAddr> {
    let scutil = cached_scutil_dns();
    select_mac_resolvers(
        name,
        resolv_conf,
        resolver_dir,
        &scutil,
        super::ports::host_port_53_published(),
        Some(&SELF_LOOP_WARNED),
    )
    .0
}

#[cfg(test)]
fn mac_resolvers_with(
    name: &str,
    resolv_conf: &Path,
    resolver_dir: &Path,
    skip_loopback_53: bool,
    warn_once: Option<&AtomicBool>,
) -> Vec<SocketAddr> {
    select_mac_resolvers(name, resolv_conf, resolver_dir, &ScutilDns::default(), skip_loopback_53, warn_once).0
}

fn select_mac_resolvers(
    raw_name: &str,
    resolv_conf: &Path,
    resolver_dir: &Path,
    scutil: &ScutilDns,
    skip_loopback_53: bool,
    warn_once: Option<&AtomicBool>,
) -> (Vec<SocketAddr>, bool) {
    let name = raw_name.trim_matches('.').to_ascii_lowercase();
    let matches_domain = |dom: &str| !name.is_empty() && (name == dom || name.ends_with(&format!(".{dom}")));

    let mut best_file: Option<(usize, Vec<SocketAddr>)> = None;
    for entry in std::fs::read_dir(resolver_dir).into_iter().flatten().flatten() {
        let Ok(text) = std::fs::read_to_string(entry.path()) else { continue };
        let file = entry.file_name().to_string_lossy().trim_matches('.').to_ascii_lowercase();
        let domain = text
            .lines()
            .find_map(|l| l.trim().strip_prefix("domain").map(|d| d.trim().trim_matches('.').to_ascii_lowercase()))
            .filter(|d| !d.is_empty())
            .unwrap_or(file);
        if domain.is_empty() || domain == SUFFIX {
            continue;
        }
        if !matches_domain(&domain) || best_file.as_ref().is_some_and(|(len, _)| *len >= domain.len()) {
            continue;
        }
        let servers = parse_servers(&text);
        if !servers.is_empty() {
            best_file = Some((domain.len(), servers));
        }
    }

    // Find the longest matching domain in `scutil --dns`, merging multiple stanzas
    // for that same domain in ascending `order`.
    let best_scutil_len = scutil
        .domains
        .iter()
        .filter(|d| matches_domain(&d.domain))
        .map(|d| d.domain.len())
        .max();
    let best_scutil = best_scutil_len.map(|max_len| {
        let mut matching: Vec<&ScutilDomain> = scutil
            .domains
            .iter()
            .filter(|d| d.domain.len() == max_len && matches_domain(&d.domain))
            .collect();
        matching.sort_by_key(|d| d.order);
        let mut servers = Vec::new();
        let mut any_supplemental = false;
        for d in matching {
            any_supplemental |= d.supplemental;
            for &sa in &d.servers {
                if !servers.contains(&sa) {
                    servers.push(sa);
                }
            }
        }
        (max_len, servers, any_supplemental)
    });

    // Longest domain suffix wins; on an exact tie `/etc/resolver/<domain>` overrides `scutil --dns`.
    let (mut servers, system_supplemental) = match (best_file, best_scutil) {
        (Some((flen, fservers)), Some((slen, sservers, ssupp))) => {
            if flen >= slen {
                (fservers, false)
            } else {
                (sservers, ssupp)
            }
        }
        (Some((_, fservers)), None) => (fservers, false),
        (None, Some((_, sservers, ssupp))) => (sservers, ssupp),
        (None, None) => {
            let from_file = parse_servers(&std::fs::read_to_string(resolv_conf).unwrap_or_default());
            let primary = if from_file.is_empty() { scutil.primary.clone() } else { from_file };
            (primary, false)
        }
    };

    if skip_loopback_53 {
        let before = servers.len();
        servers.retain(|s| !(s.port() == 53 && s.ip().to_canonical().is_loopback()));
        if servers.len() < before
            && let Some(said) = warn_once
            && !said.swap(true, Ordering::Relaxed)
        {
            crate::diag::warn!(
                "skipping Mac loopback DNS (127.0.0.1:53 / [::1]:53) while a container publishes host port 53 to prevent a DNS relay loop; pass an explicit --dns (or DoH/DoT) on the DNS container"
            );
        }
    }
    (servers, system_supplemental)
}

/// `nameserver` lines (and a `port` line) of a resolv.conf-style file.
/// Link-local IPv6 servers, which need an interface named, are skipped.
fn parse_servers(text: &str) -> Vec<SocketAddr> {
    let field = |key: &'static str| text.lines().filter_map(move |l| l.trim().strip_prefix(key).filter(|v| v.starts_with([' ', '\t'])).map(str::trim));
    let port = field("port").find_map(|p| p.parse::<u16>().ok()).unwrap_or(53);
    field("nameserver").filter_map(usable_nameserver_ip).map(|ip| SocketAddr::new(ip, port)).collect()
}

#[cfg(test)]
mod tests {
    use super::answer;
    use std::net::UdpSocket;

    fn query(name: &str, qtype: u16) -> Vec<u8> {
        let mut q = vec![0x12, 0x34, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
        for l in name.split('.') {
            q.push(l.len() as u8);
            q.extend_from_slice(l.as_bytes());
        }
        q.push(0);
        q.extend_from_slice(&qtype.to_be_bytes());
        q.extend_from_slice(&[0, 1]);
        q
    }

    #[test]
    fn answers_kiri_local_only() {
        let r = answer(&query("Web.kiri.local", 1)).unwrap();
        assert_eq!((&r[..2], r[3], r[7]), (&[0x12, 0x34][..], 0, 1));
        assert_eq!(&r[r.len() - 4..], &[127, 0, 0, 1]);
        let aaaa = answer(&query("web.kiri.local", 28)).unwrap();
        assert_eq!((aaaa[3], aaaa[7]), (0, 0));
        assert_eq!(answer(&query("example.com", 1)).unwrap()[3], 5);
        assert_eq!(answer(&query("notkiri.local", 1)).unwrap()[3], 5);
        assert!(answer(&[0; 5]).is_none());
    }

    #[test]
    fn relayed_lookups_go_where_the_mac_would_send_them() {
        let dir = std::env::temp_dir().join(format!("kiri-dns-test-{}", std::process::id()));
        let resolvers = dir.join("resolver");
        std::fs::create_dir_all(&resolvers).unwrap();
        let conf = dir.join("resolv.conf");
        std::fs::write(&conf, "# macOS\nsearch home\nnameserver 192.168.1.1\nnameserver fe80::1%en0\nnameserver 2001:db8::53\n").unwrap();
        std::fs::write(resolvers.join("corp.example"), "nameserver 10.0.0.53\n").unwrap();
        std::fs::write(resolvers.join("eu.corp.example"), "nameserver 10.1.0.53\nport 5353\n").unwrap();
        std::fs::write(resolvers.join("kiri.local"), "nameserver 127.0.0.1\nport 53535\n").unwrap();
        let r = |name: &str| super::mac_resolvers(name, &conf, &resolvers).iter().map(ToString::to_string).collect::<Vec<_>>();
        assert_eq!(r("registry-1.docker.io"), ["192.168.1.1:53", "[2001:db8::53]:53"]);
        assert_eq!(r("git.corp.example"), ["10.0.0.53:53"]);
        assert_eq!(r("corp.example"), ["10.0.0.53:53"]);
        assert_eq!(r("db.eu.corp.example"), ["10.1.0.53:5353"], "the longest domain wins");
        assert_eq!(r("notcorp.example"), ["192.168.1.1:53", "[2001:db8::53]:53"]);
        assert_eq!(r("web.kiri.local"), ["192.168.1.1:53", "[2001:db8::53]:53"], "Kiri's own resolver is the Mac's loopback");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_relayed_lookup_takes_the_first_resolver_that_answers() {
        let up = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = up.local_addr().unwrap();
        let resolver = std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            let (n, from) = up.recv_from(&mut buf).unwrap();
            // A stray datagram first, then the answer.
            up.send_to(&[9; 12], from).unwrap();
            buf[2] |= 0x80;
            up.send_to(&buf[..n], from).unwrap();
        });
        // A closed port first: refused, then the next one is asked.
        let closed = UdpSocket::bind("127.0.0.1:0").unwrap().local_addr().unwrap();
        let q = query("registry-1.docker.io", 1);
        let r = super::relay_query(&q, &[closed, addr]).expect("answered");
        resolver.join().unwrap();
        assert_eq!((&r[..2], r[2] & 0x80, &r[12..]), (&q[..2], 0x80, &q[12..]));
        assert_eq!(super::question_name(&q).as_deref(), Some("registry-1.docker.io"));
    }

    #[test]
    fn a_truncated_udp_reply_is_retried_over_tcp() {
        use std::io::{Read, Write};
        let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
        let addr = udp.local_addr().unwrap();
        let tcp = std::net::TcpListener::bind(addr).unwrap();
        let udp_srv = std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            let (n, from) = udp.recv_from(&mut buf).unwrap();
            buf[2] |= 0x82; // QR=1, TC=1
            udp.send_to(&buf[..n], from).unwrap();
        });
        let tcp_srv = std::thread::spawn(move || {
            let (mut s, _) = tcp.accept().unwrap();
            let mut len = [0u8; 2];
            s.read_exact(&mut len).unwrap();
            let mut q = vec![0u8; u16::from_be_bytes(len) as usize];
            s.read_exact(&mut q).unwrap();
            q[2] = 0x81;
            q[3] = 0x80;
            q[6..8].copy_from_slice(&1u16.to_be_bytes());
            q.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 104, 16, 1, 2]);
            s.write_all(&(q.len() as u16).to_be_bytes()).unwrap();
            s.write_all(&q).unwrap();
        });
        let q = query("registry.npmjs.org", 1);
        let r = super::relay_query(&q, &[addr]).expect("retried over TCP");
        udp_srv.join().unwrap();
        tcp_srv.join().unwrap();
        assert_eq!(r[2] & 0x02, 0, "full TCP reply has TC=0");
        assert_eq!(&r[r.len() - 4..], &[104, 16, 1, 2]);
    }

    #[test]
    fn only_standard_queries_are_relayed() {
        let q = query("registry-1.docker.io", 1);
        assert!(super::is_query(&q));
        let mut reply = q.clone();
        reply[2] |= 0x80;
        assert!(!super::is_query(&reply), "a response");
        let mut update = q.clone();
        update[2] = 5 << 3;
        assert!(!super::is_query(&update), "an UPDATE");
        let mut two = q.clone();
        two[5] = 2;
        assert!(!super::is_query(&two), "two questions");
        assert!(!super::is_query(&q[..q.len() - 1]), "cut short");
        assert!(!super::is_query(&[0x12, 0x34, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0xc0, 12, 0, 1, 0, 1]), "a compression pointer");
        assert!(!super::is_query(b"GET / HTTP/1.1\r\nHost: x\r\n\r\n"), "not DNS at all");
    }

    #[test]
    fn servfail_keeps_the_id_and_question() {
        let q = query("example.com", 1);
        let r = super::servfail(&q);
        assert_eq!((&r[..2], r[2] & 0x80, r[3] & 0x0f), (&q[..2], 0x80, 2));
        assert_eq!((&r[4..12], &r[12..]), (&[0, 1, 0, 0, 0, 0, 0, 0][..], &q[12..]));
        assert_eq!(super::servfail(&[0x12, 0x34, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0])[3], 0x82);
    }

    #[test]
    fn gateway_dns_warning_suppressed_when_shared_nat_is_disabled() {
        use std::sync::atomic::AtomicBool;
        let said = AtomicBool::new(false);
        assert!(!super::should_warn_gateway_dns(false, &said));
        assert!(!super::should_warn_gateway_dns(false, &said));
        assert!(super::should_warn_gateway_dns(true, &said), "still warns once when shared NAT is active");
        assert!(!super::should_warn_gateway_dns(true, &said), "only once per run");
    }

    #[test]
    fn mac_resolvers_skips_loopback_port_53_when_container_publishes_dns() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let dir = std::env::temp_dir().join(format!("kiri-dns-loop-guard-{}", std::process::id()));
        let resolvers = dir.join("resolver");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&resolvers).unwrap();
        let conf = dir.join("resolv.conf");

        std::fs::write(&conf, "nameserver 127.0.0.1\nnameserver ::1\nnameserver 192.168.1.1\n").unwrap();
        std::fs::write(resolvers.join("loop53.example"), "nameserver 127.0.0.1\n").unwrap();
        std::fs::write(resolvers.join("highport.example"), "nameserver 127.0.0.1\nport 5353\n").unwrap();

        let strs = |list: Vec<std::net::SocketAddr>| list.into_iter().map(|s| s.to_string()).collect::<Vec<_>>();

        // When no container publishes port 53, loopback :53 resolvers are preserved.
        assert_eq!(
            strs(super::mac_resolvers_with("example.com", &conf, &resolvers, false, None)),
            ["127.0.0.1:53", "[::1]:53", "192.168.1.1:53"]
        );
        assert_eq!(
            strs(super::mac_resolvers_with("a.loop53.example", &conf, &resolvers, false, None)),
            ["127.0.0.1:53"]
        );

        // When a container publishes port 53, 127.0.0.1:53 and [::1]:53 are skipped
        // while non-loopback :53 and loopback high-port resolvers stay usable.
        let warned = AtomicBool::new(false);
        assert_eq!(
            strs(super::mac_resolvers_with("example.com", &conf, &resolvers, true, Some(&warned))),
            ["192.168.1.1:53"]
        );
        assert!(warned.load(Ordering::Relaxed), "warns once when loopback :53 is filtered");
        assert!(super::mac_resolvers_with("a.loop53.example", &conf, &resolvers, true, Some(&warned)).is_empty());
        assert_eq!(
            strs(super::mac_resolvers_with("a.highport.example", &conf, &resolvers, true, Some(&warned))),
            ["127.0.0.1:5353"]
        );

        // With only loopback :53 in resolv.conf, filtering returns empty (SERVFAIL) instead of looping.
        std::fs::write(&conf, "nameserver 127.0.0.1\nnameserver ::1\n").unwrap();
        assert!(super::mac_resolvers_with("example.com", &conf, &resolvers, true, None).is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scutil_dns_supplemental_resolvers_route_vpn_split_dns_and_respect_precedence() {
        // #1067: when CrowdStrike Falcon (or another security NetworkExtension)
        // forces `prefer_relay` in the guest DNS agent, VPN split-DNS domains
        // registered via `scutil --dns` (`Supplemental`, without `/etc/resolver/*`
        // files) must still route to the VPN's nameservers instead of the LAN's.
        let sample = "\
DNS configuration

resolver #1
  search domain[0] : home.arpa
  nameserver[0] : 192.168.1.1
  nameserver[1] : fe80::1%en0
  nameserver[2] : fe80::1
  nameserver[3] : 2001:db8::53
  if_index : 15 (en0)
  flags    : Request A records
  reach    : 0x00020002 (Reachable,Directly Reachable Address)

resolver #2
  domain   : local
  options  : mdns
  timeout  : 5
  flags    : Request A records
  reach    : 0x00000000 (Not Reachable)
  order    : 300000

resolver #3
  domain   : 254.169.in-addr.arpa
  options  : mdns
  timeout  : 5
  flags    : Request A records
  order    : 300200

resolver #4
  domain   : kiri.local
  nameserver[0] : 127.0.0.1
  port     : 53535
  flags    : Request A records, Request AAAA records

resolver #5
  domain   : Corp.Internal.
  nameserver[0] : 10.50.0.2
  flags    : Supplemental, Request A records, Request AAAA records
  order    : 101600

resolver #6
  domain   : corp.internal
  nameserver[0] : 10.50.0.1
  nameserver[1] : 10.50.0.2
  if_index : 22 (utun3)
  flags    : Supplemental, Request A records, Request AAAA records
  order    : 101400

resolver #7
  domain   : prod.corp.internal
  nameserver[0] : 100.90.0.1
  if_index : 23 (utun4)
  flags    : Supplemental, Request A records, Request AAAA records
  order    : 101800

resolver #8
  domain   : tailnet-abc.ts.net
  nameserver[0] : 100.100.100.100
  nameserver[1] : fd7a:115c:a1e0::53
  flags    : Supplemental, Request A records, Request AAAA records
  order    : 102000

resolver #9
  domain   : consul.internal
  nameserver[0] : 127.0.0.1
  port     : 8600
  flags    : Supplemental, Request A records
  order    : 102200

resolver #10
  domain   : doh.corp.internal
  flags    : Supplemental, Request A records, Request AAAA records
  order    : 102400

DNS configuration (for scoped queries)

resolver #1
  domain   : scoped-only.internal
  nameserver[0] : 10.99.99.99
  if_index : 23 (utun4)
  flags    : Scoped, Request A records
";
        let scutil = super::parse_scutil_dns(sample);
        let strs = |list: Vec<std::net::SocketAddr>| list.into_iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(strs(scutil.primary.clone()), ["192.168.1.1:53", "[2001:db8::53]:53"]);
        assert!(scutil.domains.iter().all(|d| d.domain != "local" && d.domain != "kiri.local" && d.domain != "scoped-only.internal"));

        let dir = std::env::temp_dir().join(format!("kiri-scutil-dns-{}", std::process::id()));
        let resolvers = dir.join("resolver");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&resolvers).unwrap();
        let conf = dir.join("resolv.conf");
        std::fs::write(&conf, "nameserver 192.168.1.1\n").unwrap();

        let pick = |name: &str, skip_53: bool| {
            let (s, sys_supp) = super::select_mac_resolvers(name, &conf, &resolvers, &scutil, skip_53, None);
            (strs(s), sys_supp)
        };

        // Longest domain suffix wins (`prod.corp.internal` beats `corp.internal`).
        assert_eq!(pick("host.prod.corp.internal", false).0, ["100.90.0.1:53"]);
        assert_eq!(pick("HOST.PROD.CORP.INTERNAL.", false).0, ["100.90.0.1:53"]);
        // Multiple Supplemental stanzas for `corp.internal` merge in ascending `order` without duplicates.
        assert_eq!(pick("git.corp.internal", false).0, ["10.50.0.1:53", "10.50.0.2:53"]);
        assert_eq!(pick("corp.internal", false).0, ["10.50.0.1:53", "10.50.0.2:53"]);
        // Label boundary check: `notcorp.internal` must NOT match `corp.internal`.
        assert_eq!(pick("notcorp.internal", false).0, ["192.168.1.1:53"]);
        // Tailscale IPv4 + ULA IPv6 nameservers and custom port 8600.
        assert_eq!(pick("node.tailnet-abc.ts.net", false).0, ["100.100.100.100:53", "[fd7a:115c:a1e0::53]:53"]);
        assert_eq!(pick("api.consul.internal", true).0, ["127.0.0.1:8600"]);
        // Supplemental resolver with no nameserver flags `system_supplemental = true`.
        assert_eq!(pick("app.doh.corp.internal", false), (Vec::<String>::new(), true));
        // Scoped-only section after `DNS configuration (for scoped queries)` is ignored.
        assert_eq!(pick("a.scoped-only.internal", false).0, ["192.168.1.1:53"]);
        // `kiri.local` never loops back to Kiri's host stub.
        assert_eq!(pick("web.kiri.local", false).0, ["192.168.1.1:53"]);

        // An explicit `/etc/resolver/corp.internal` file overrides `scutil --dns` on an exact domain tie,
        // while `scutil --dns`'s more specific `prod.corp.internal` still wins for subdomains under `prod`.
        std::fs::write(resolvers.join("corp.internal"), "nameserver 172.16.0.53\n").unwrap();
        assert_eq!(pick("git.corp.internal", false).0, ["172.16.0.53:53"]);
        assert_eq!(pick("host.prod.corp.internal", false).0, ["100.90.0.1:53"]);

        // Empty `/etc/resolv.conf` falls back to `scutil --dns`'s primary resolver.
        std::fs::write(&conf, "").unwrap();
        assert_eq!(pick("registry-1.docker.io", false).0, ["192.168.1.1:53", "[2001:db8::53]:53"]);

        // End-to-end relay check: LAN resolver answers NXDOMAIN while VPN supplemental resolver
        // answers 100.64.1.42 for `host.dev.corp.internal`.
        let lan_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let lan_addr = lan_sock.local_addr().unwrap();
        let vpn_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let vpn_addr = vpn_sock.local_addr().unwrap();
        std::fs::write(&conf, format!("nameserver {}\nport {}\n", lan_addr.ip(), lan_addr.port())).unwrap();
        let live_scutil = super::parse_scutil_dns(&format!(
            "DNS configuration\n\nresolver #7\n  domain : dev.corp.internal\n  nameserver[0] : {}\n  port : {}\n  flags : Supplemental, Request A records, Request AAAA records\n",
            vpn_addr.ip(),
            vpn_addr.port()
        ));
        let vpn_srv = std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            let (n, from) = vpn_sock.recv_from(&mut buf).unwrap();
            let mut rep = buf[..n].to_vec();
            rep[2] = 0x81;
            rep[3] = 0x80;
            rep[6..8].copy_from_slice(&1u16.to_be_bytes());
            rep.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 100, 64, 1, 42]);
            vpn_sock.send_to(&rep, from).unwrap();
        });
        let q = query("host.dev.corp.internal", 1);
        let reply = super::resolve_relayed_query(&q, &conf, &resolvers, &live_scutil, false, None);
        vpn_srv.join().unwrap();
        drop(lan_sock);
        assert_eq!(reply[3] & 0x0f, 0, "must resolve via VPN supplemental server, not NXDOMAIN");
        assert_eq!(&reply[reply.len() - 4..], &[100, 64, 1, 42]);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
