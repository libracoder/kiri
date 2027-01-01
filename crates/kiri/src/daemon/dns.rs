//! `*.kiri.local`: a tiny DNS server on loopback that answers every name
//! under `kiri.local` with 127.0.0.1, where the domain router (domains.rs)
//! picks the container from the Host header. macOS sends these lookups here
//! because of `/etc/resolver/kiri.local`, which `kiri setup` installs once
//! (it needs an administrator). Anything else is refused.
//!
//! Also the relay for container lookups the VM's gateway resolver fails
//! (`serve_relay`): the guest agent sends them here over vsock, and they're
//! asked of the Mac's own resolvers.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The resolver file's port; unprivileged, so the daemon needs no root.
pub const PORT: u16 = 53535;
pub const RESOLVER: &str = "/etc/resolver/kiri.local";
pub const SUFFIX: &str = "kiri.local";

pub fn start() -> io::Result<()> {
    static STARTED: Mutex<bool> = Mutex::new(false);
    let mut started = STARTED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if *started {
        return Ok(());
    }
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
    *started = true;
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

/// Delay before launching the next fallback UDP resolver while keeping earlier
/// sockets open in `poll`, so healthy primary resolvers cost zero extra work
/// while dead VPN/Tailscale resolvers fail over within ~400-800 ms (#1137).
const RELAY_STAGGER: Duration = Duration::from_millis(400);
/// Budget across all direct UDP/TCP resolvers; leaves headroom under the
/// guest's and container stub's 5-second lookup deadline for system fallback.
const RELAY_BUDGET: Duration = Duration::from_millis(2400);
/// Budget for the last-resort macOS system resolver (`DNSServiceGetAddrInfo`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const SYSTEM_RESOLVE_TIMEOUT: Duration = Duration::from_millis(1200);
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
    if should_warn_gateway_dns(super::ports::vm_has_uplink(), &SAID) {
        crate::diag::warn!("the VM's DNS at its gateway did not answer; container lookups go through the Mac");
    }
    let scutil = cached_scutil_dns();
    let reply = resolve_relayed_query_policy(
        query,
        Path::new("/etc/resolv.conf"),
        Path::new("/etc/resolver"),
        &scutil,
        super::ports::host_port_53_published(),
        super::ports::host_loopback(),
        Some(&SELF_LOOP_WARNED),
    );
    let rlen = reply.len().min(usize::from(u16::MAX));
    let hdr = (rlen as u16).to_be_bytes();
    let _ = conn.write_all(&hdr).and_then(|()| conn.write_all(&reply[..rlen]));
}

/// Resolves a raw DNS wire query using macOS's full split-horizon resolver
/// stack (`scutil --dns`, `/etc/resolver`, `/etc/resolv.conf`, Happy-Eyeballs
/// failover, and `DNSServiceGetAddrInfo` DoH/DoT fallback). Keeps the blanket
/// `allow_host_loopback` policy (`KIRI_HOST_LOOPBACK=off`) separate from the
/// port-53 relay-loop guard (`skip_loopback_53`). Returns `None` if `query` is
/// not a valid standard DNS query.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn resolve_wire_query(query: &[u8], allow_host_loopback: bool, skip_loopback_53: bool) -> Option<Vec<u8>> {
    if !(12..=4096).contains(&query.len()) || !is_query(query) {
        return None;
    }
    let scutil = cached_scutil_dns();
    let allow_lb = allow_host_loopback && super::ports::host_loopback();
    let skip_53 = skip_loopback_53 || super::ports::host_port_53_published();
    Some(resolve_relayed_query_policy(
        query,
        Path::new("/etc/resolv.conf"),
        Path::new("/etc/resolver"),
        &scutil,
        skip_53,
        allow_lb,
        Some(&SELF_LOOP_WARNED),
    ))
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

enum RelayOutcome {
    Answered(Vec<u8>),
    UpstreamError(Vec<u8>),
    Unanswered,
}

/// The first non-error answer to `query` from `servers` (or `None` when every
/// server failed, timed out, or returned `SERVFAIL` / `REFUSED`).
#[cfg_attr(not(test), allow(dead_code))]
fn relay_query(query: &[u8], servers: &[SocketAddr]) -> Option<Vec<u8>> {
    match relay_query_outcome(query, servers, RELAY_STAGGER, RELAY_BUDGET) {
        RelayOutcome::Answered(r) | RelayOutcome::UpstreamError(r) => Some(r),
        RelayOutcome::Unanswered => None,
    }
}

/// Queries `servers` in order with Happy-Eyeballs staggering: server #0 is sent
/// to immediately with no extra sockets opened on the fast path; if it has not
/// answered after `stagger` (or fails / returns `SERVFAIL` or `REFUSED` sooner),
/// the next server is launched while keeping still-pending earlier sockets in
/// `poll` (#1137).
fn relay_query_outcome(
    query: &[u8],
    servers: &[SocketAddr],
    stagger: Duration,
    budget: Duration,
) -> RelayOutcome {
    if servers.is_empty() {
        return RelayOutcome::Unanswered;
    }
    let start = Instant::now();
    let deadline = start + budget;
    let mut active: Vec<(UdpSocket, SocketAddr)> = Vec::with_capacity(servers.len().min(8));
    let mut next_idx = 0;
    let mut next_launch = start;
    let mut first_err: Option<Vec<u8>> = None;
    let mut buf = vec![0u8; 65_535];

    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        while next_idx < servers.len() && (active.is_empty() || Instant::now() >= next_launch) {
            let server = servers[next_idx];
            next_idx += 1;
            let bind: SocketAddr = if server.is_ipv4() {
                ([0, 0, 0, 0], 0).into()
            } else {
                (std::net::Ipv6Addr::UNSPECIFIED, 0).into()
            };
            let Ok(sock) = UdpSocket::bind(bind) else { continue };
            if sock.set_nonblocking(true).is_err() || sock.connect(server).is_err() || sock.send(query).is_err() {
                continue;
            }
            active.push((sock, server));
            next_launch = Instant::now() + stagger;
        }
        if active.is_empty() {
            break;
        }
        let now = Instant::now();
        let Some(until_deadline) = deadline.checked_duration_since(now).filter(|d| !d.is_zero()) else {
            break;
        };
        let wait = if next_idx < servers.len() {
            until_deadline.min(next_launch.saturating_duration_since(now))
        } else {
            until_deadline
        };
        let poll_ms = wait.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128) as i32;
        let mut fds: Vec<libc::pollfd> = active
            .iter()
            .map(|(s, _)| libc::pollfd { fd: s.as_raw_fd(), events: libc::POLLIN, revents: 0 })
            .collect();
        // SAFETY: `fds` is a valid slice of open socket descriptors owned in `active`.
        let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, poll_ms) };
        if rc <= 0 {
            continue;
        }
        let mut idx = active.len();
        while idx > 0 {
            idx -= 1;
            let revents = fds[idx].revents;
            if revents == 0 {
                continue;
            }
            let server = active[idx].1;
            let mut drop_sock = false;
            loop {
                match active[idx].0.recv(&mut buf) {
                    Ok(n) => {
                        let r = &buf[..n];
                        if response_matches_query(query, r) {
                            let rcode = r[3] & 0x0f;
                            if matches!(rcode, 2 | 5) {
                                if first_err.is_none() {
                                    first_err = Some(r.to_vec());
                                }
                                drop_sock = true;
                                break;
                            }
                            if r[2] & 0x02 != 0
                                && let Some(full) = relay_tcp(query, server, deadline.saturating_duration_since(Instant::now()))
                            {
                                return RelayOutcome::Answered(full);
                            }
                            return RelayOutcome::Answered(r.to_vec());
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::Interrupted => {
                        if revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                            drop_sock = true;
                        }
                        break;
                    }
                    Err(_) => {
                        drop_sock = true;
                        break;
                    }
                }
            }
            if drop_sock {
                active.remove(idx);
                next_launch = Instant::now();
            }
        }
    }

    match first_err {
        Some(r) => RelayOutcome::UpstreamError(r),
        None => RelayOutcome::Unanswered,
    }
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
    response_matches_query(query, &buf).then_some(buf)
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

/// NXDOMAIN for `query`: a DoH/DoT `Supplemental` resolver confirmed neither
/// `A` nor `AAAA` records exist for the queried name (#1145).
fn nxdomain(query: &[u8]) -> Vec<u8> {
    let end = question_end(query).unwrap_or(12).min(query.len());
    let mut r = query[..end].to_vec();
    r[2] = 0x80 | (query[2] & 0x79); // QR, opcode and RD kept
    r[3] = 0x80 | 3; // RA, NXDOMAIN
    r[6..12].fill(0);
    if end > 12 {
        r[4] = 0;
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

/// Monotonic seconds that continue advancing across host sleep/wake so cached
/// DNS answers expire while a laptop sleeps instead of surviving across networks.
fn monotonic_sleep_secs() -> u64 {
    #[cfg(target_os = "macos")]
    {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } == 0 && ts.tv_sec >= 0 {
            return ts.tv_sec as u64;
        }
    }
    #[cfg(target_os = "linux")]
    {
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut ts) } == 0 && ts.tv_sec >= 0 {
            return ts.tv_sec as u64;
        }
    }
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Parses an uncompressed DNS question starting at offset 12, returning
/// `(wire_qname_lower, dotted_qname, qtype, qclass, question_end_offset)`.
/// `wire_qname_lower` preserves exact label length bytes so dotted labels like
/// `[11]"www.example"[3]"com"` never collide with `[3]"www"[7]"example"[3]"com"`.
fn parse_question_at_12(pkt: &[u8]) -> Option<(Vec<u8>, String, u16, u16, usize)> {
    if pkt.len() < 12 || u16::from_be_bytes([pkt[4], pkt[5]]) == 0 {
        return None;
    }
    let mut i = 12;
    let mut wire_lower = Vec::new();
    let mut dotted = String::new();
    loop {
        let len = *pkt.get(i)? as usize;
        if len == 0 {
            wire_lower.push(0);
            if wire_lower.len() > 255 {
                return None;
            }
            break;
        }
        if len > 63 {
            return None;
        }
        let label = pkt.get(i + 1..i + 1 + len)?;
        wire_lower.push(len as u8);
        if !dotted.is_empty() {
            dotted.push('.');
        }
        for &b in label {
            let lb = b.to_ascii_lowercase();
            wire_lower.push(lb);
            dotted.push(lb as char);
        }
        i += 1 + len;
        if wire_lower.len() >= 255 {
            return None;
        }
    }
    let q_end = i + 5;
    if q_end > pkt.len() {
        return None;
    }
    let qtype = u16::from_be_bytes([pkt[i + 1], pkt[i + 2]]);
    let qclass = u16::from_be_bytes([pkt[i + 3], pkt[i + 4]]);
    Some((wire_lower, dotted, qtype, qclass, q_end))
}

/// Validates that an upstream reply carries the caller's transaction ID, QR=1,
/// matching OPCODE, and (when a question is present or RCODE is NOERROR/NXDOMAIN)
/// an exact matching wire-level question `(wire_qname_lower, qtype, qclass)`.
fn response_matches_query(query: &[u8], reply: &[u8]) -> bool {
    if reply.len() < 12 || query.len() < 12 {
        return false;
    }
    if reply[..2] != query[..2] || reply[2] & 0x80 == 0 {
        return false;
    }
    if (reply[2] >> 3) & 0x0f != (query[2] >> 3) & 0x0f {
        return false;
    }
    let qdcount = u16::from_be_bytes([reply[4], reply[5]]);
    let rcode = reply[3] & 0x0f;
    if qdcount == 0 {
        return !matches!(rcode, 0 | 3);
    }
    if qdcount != 1 {
        return false;
    }
    let Some((qqwire, _, qqtype, qqclass, _)) = parse_question_at_12(query) else {
        return false;
    };
    let Some((rqwire, _, rqtype, rqclass, _)) = parse_question_at_12(reply) else {
        return false;
    };
    qqwire == rqwire && qqtype == rqtype && qqclass == rqclass
}

/// Validates and skips a DNS wire name (labels and/or compression pointer)
/// starting at `pos`, returning the wire offset immediately after the name.
/// Follows compression pointers strictly backward (and never into the 12-byte
/// DNS header) to verify referenced names terminate cleanly with no loops.
fn skip_dns_name(pkt: &[u8], start: usize) -> Option<usize> {
    let mut pos = start;
    let mut wire_end: Option<usize> = None;
    let mut min_ptr = usize::MAX;
    let mut labels = 0usize;
    let mut jumps = 0usize;
    loop {
        let b = *pkt.get(pos)?;
        if b == 0 {
            return Some(wire_end.unwrap_or(pos + 1));
        }
        if b & 0xc0 == 0xc0 {
            let b2 = *pkt.get(pos + 1)?;
            let ptr = (usize::from(b & 0x3f) << 8) | usize::from(b2);
            // Reject pointers into the 12-byte DNS header, forward pointers,
            // and non-decreasing pointer chains (prevents indirect loops).
            if ptr < 12 || ptr >= pos || ptr >= min_ptr || ptr >= pkt.len() {
                return None;
            }
            if wire_end.is_none() {
                wire_end = Some(pos + 2);
            }
            min_ptr = ptr;
            pos = ptr;
            jumps += 1;
            if jumps > 16 {
                return None;
            }
            continue;
        }
        if b & 0xc0 != 0 {
            return None;
        }
        let len = usize::from(b);
        pos = pos.checked_add(1 + len)?;
        if pos > pkt.len() {
            return None;
        }
        labels += 1;
        if labels > 128 {
            return None;
        }
    }
}

const DNS_CACHE_MAX_ENTRIES: usize = 2048;
const DNS_CACHE_MAX_BYTES: usize = 4 * 1024 * 1024;
const DNS_CACHE_MAX_INFLIGHT: usize = 256;
const DNS_CACHE_MAX_POSITIVE_TTL_SECS: u32 = 300;
const DNS_CACHE_MAX_NEGATIVE_TTL_SECS: u32 = 30;

const DNS_TYPE_SOA: u16 = 6;
const DNS_TYPE_SIG: u16 = 24;
const DNS_TYPE_OPT: u16 = 41;
const DNS_TYPE_TSIG: u16 = 250;
const DNS_TYPE_IXFR: u16 = 251;
const DNS_TYPE_AXFR: u16 = 252;
const DNS_TYPE_ANY: u16 = 255;

#[derive(Clone, Debug)]
struct ParsedCacheQuery {
    qname_wire_lower: Vec<u8>,
    qtype: u16,
    qclass: u16,
    q_end: usize,
    rd: bool,
    ad: bool,
    cd: bool,
    edns: Option<(u8, bool)>,
    client_udp_size: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct DnsCacheKey {
    qname_wire_lower: Vec<u8>,
    qtype: u16,
    qclass: u16,
    rd: bool,
    ad: bool,
    cd: bool,
    edns: Option<(u8, bool)>,
    servers: Vec<SocketAddr>,
    system_supplemental: bool,
    domain_scoped: bool,
    allow_host_loopback: bool,
    skip_loopback_53: bool,
}

#[derive(Clone, Debug)]
struct CachedDnsEntry {
    wire: Vec<u8>,
    q_end: usize,
    /// Byte offsets of every non-OPT RR's 4-byte TTL field so cache hits
    /// decrement remaining TTLs accurately without corrupting OPT flags.
    ttl_offsets: Vec<usize>,
    ttl_secs: u32,
    inserted_secs: u64,
    last_touch: u64,
    approx_bytes: usize,
}

#[derive(Clone)]
enum InFlightDone {
    Cached(CachedDnsEntry),
    Miss,
}

type InFlightSlot = Arc<(Mutex<Option<InFlightDone>>, Condvar)>;

struct DnsCacheInner {
    entries: HashMap<DnsCacheKey, CachedDnsEntry>,
    in_flight: HashMap<DnsCacheKey, InFlightSlot>,
    total_bytes: usize,
    touch_seq: u64,
}

struct DnsAnswerCache {
    generation: AtomicU64,
    inner: Mutex<DnsCacheInner>,
    clock_secs: fn() -> u64,
}

enum CacheLookup<'a> {
    Hit(Vec<u8>),
    Wait(InFlightSlot),
    Lead(InFlightLeader<'a>),
    Bypass,
}

struct InFlightLeader<'a> {
    cache: &'a DnsAnswerCache,
    key: Option<DnsCacheKey>,
    slot: InFlightSlot,
    gen_before: u64,
}

impl InFlightLeader<'_> {
    fn finish_cached(mut self, entry: CachedDnsEntry) {
        let Some(key) = self.key.take() else { return };
        let gen_ok = self.cache.finish_leader(&key, &self.slot, self.gen_before, Some(entry.clone()));
        let done = if gen_ok { InFlightDone::Cached(entry) } else { InFlightDone::Miss };
        let mut g = self.slot.0.lock().unwrap_or_else(|e| e.into_inner());
        *g = Some(done);
        self.slot.1.notify_all();
    }
}

impl Drop for InFlightLeader<'_> {
    fn drop(&mut self) {
        if let Some(key) = self.key.take() {
            let _ = self.cache.finish_leader(&key, &self.slot, self.gen_before, None);
            let mut g = self.slot.0.lock().unwrap_or_else(|e| e.into_inner());
            if g.is_none() {
                *g = Some(InFlightDone::Miss);
            }
            self.slot.1.notify_all();
        }
    }
}

impl DnsAnswerCache {
    fn new(clock_secs: fn() -> u64) -> Self {
        Self {
            generation: AtomicU64::new(1),
            inner: Mutex::new(DnsCacheInner {
                entries: HashMap::new(),
                in_flight: HashMap::new(),
                total_bytes: 0,
                touch_seq: 0,
            }),
            clock_secs,
        }
    }

    #[cfg(test)]
    fn has_in_flight_waiter(&self) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        // Leader holds 1 Arc in `in_flight` + 1 Arc in `InFlightLeader`; any
        // coalesced waiter holds an additional Arc clone (`strong_count >= 3`).
        inner.in_flight.values().any(|slot| Arc::strong_count(slot) >= 3)
    }

    fn invalidate(&self) {
        let drained: Vec<InFlightSlot> = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            // Advance generation under `inner` lock so no concurrent
            // `begin_lookup` can observe the new generation before `in_flight`
            // is drained.
            self.generation.fetch_add(1, Ordering::AcqRel);
            inner.entries.clear();
            inner.total_bytes = 0;
            inner.in_flight.drain().map(|(_, s)| s).collect()
        };
        for slot in drained {
            let mut g = slot.0.lock().unwrap_or_else(|e| e.into_inner());
            if g.is_none() {
                *g = Some(InFlightDone::Miss);
            }
            slot.1.notify_all();
        }
    }

    fn begin_lookup<'a>(&'a self, key: DnsCacheKey, query: &[u8], client_udp_size: usize) -> CacheLookup<'a> {
        let now = (self.clock_secs)();
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let gen_now = self.generation.load(Ordering::Acquire);

        let next_touch = inner.touch_seq.wrapping_add(1);
        if let Some(entry) = inner.entries.get_mut(&key) {
            if now.saturating_sub(entry.inserted_secs) >= u64::from(entry.ttl_secs) {
                if let Some(removed) = inner.entries.remove(&key) {
                    inner.total_bytes = inner.total_bytes.saturating_sub(removed.approx_bytes);
                }
            } else if entry.wire.len() > client_udp_size {
                // Caller's advertised UDP payload limit is smaller than the
                // cached answer: bypass so upstream applies caller-specific
                // truncation instead of serving an oversized reply.
                return CacheLookup::Bypass;
            } else if let Some(reply) = materialize_cached_reply(entry, query, now) {
                entry.last_touch = next_touch;
                inner.touch_seq = next_touch;
                return CacheLookup::Hit(reply);
            }
        }

        if let Some(slot) = inner.in_flight.get(&key) {
            return CacheLookup::Wait(Arc::clone(slot));
        }
        if inner.in_flight.len() >= DNS_CACHE_MAX_INFLIGHT {
            return CacheLookup::Bypass;
        }
        let slot: InFlightSlot = Arc::new((Mutex::new(None), Condvar::new()));
        inner.in_flight.insert(key.clone(), Arc::clone(&slot));
        CacheLookup::Lead(InFlightLeader {
            cache: self,
            key: Some(key),
            slot,
            gen_before: gen_now,
        })
    }

    fn finish_leader(
        &self,
        key: &DnsCacheKey,
        slot: &InFlightSlot,
        gen_before: u64,
        entry: Option<CachedDnsEntry>,
    ) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(cur) = inner.in_flight.get(key)
            && Arc::ptr_eq(cur, slot)
        {
            inner.in_flight.remove(key);
        }
        if self.generation.load(Ordering::Acquire) != gen_before {
            return false;
        }
        let Some(mut entry) = entry else {
            return false;
        };
        if entry.approx_bytes > DNS_CACHE_MAX_BYTES {
            return true;
        }
        let now = (self.clock_secs)();
        inner.touch_seq = inner.touch_seq.wrapping_add(1);
        entry.last_touch = inner.touch_seq;

        if let Some(prev) = inner.entries.remove(key) {
            inner.total_bytes = inner.total_bytes.saturating_sub(prev.approx_bytes);
        }

        // Purge expired entries first when approaching either bound.
        if inner.entries.len() >= DNS_CACHE_MAX_ENTRIES
            || inner.total_bytes.saturating_add(entry.approx_bytes) > DNS_CACHE_MAX_BYTES
        {
            let mut expired_bytes = 0usize;
            inner.entries.retain(|_, v| {
                let alive = now.saturating_sub(v.inserted_secs) < u64::from(v.ttl_secs);
                if !alive {
                    expired_bytes = expired_bytes.saturating_add(v.approx_bytes);
                }
                alive
            });
            inner.total_bytes = inner.total_bytes.saturating_sub(expired_bytes);
        }

        // Evict least-recently-used entries until within both caps.
        while inner.entries.len() >= DNS_CACHE_MAX_ENTRIES
            || inner.total_bytes.saturating_add(entry.approx_bytes) > DNS_CACHE_MAX_BYTES
        {
            let Some(victim) = inner
                .entries
                .iter()
                .min_by_key(|(_, v)| v.last_touch)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            if let Some(removed) = inner.entries.remove(&victim) {
                inner.total_bytes = inner.total_bytes.saturating_sub(removed.approx_bytes);
            }
        }

        inner.total_bytes = inner.total_bytes.saturating_add(entry.approx_bytes);
        inner.entries.insert(key.clone(), entry);
        true
    }
}

fn dns_cache_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("KIRI_DNS_CACHE").as_deref() != Ok("0"))
}

fn global_dns_cache() -> &'static DnsAnswerCache {
    static CACHE: OnceLock<DnsAnswerCache> = OnceLock::new();
    CACHE.get_or_init(|| DnsAnswerCache::new(monotonic_sleep_secs))
}

fn is_uncacheable_local_wire_name(wire_lower: &[u8]) -> bool {
    // Walk wire labels to inspect the top-level label without flattening dots.
    let mut pos = 0usize;
    let mut last_label: Option<&[u8]> = None;
    while pos < wire_lower.len() {
        let len = usize::from(wire_lower[pos]);
        if len == 0 {
            break;
        }
        let end = pos + 1 + len;
        if end > wire_lower.len() {
            return true;
        }
        last_label = Some(&wire_lower[pos + 1..end]);
        pos = end;
    }
    match last_label {
        None => true,
        Some(tld) => tld == b"localhost" || tld == b"local",
    }
}

/// Extracts cacheable query metadata if `query` is a standard single-question
/// DNS query without non-empty EDNS options, TSIG, or local/special names.
fn extract_cache_query(query: &[u8]) -> Option<ParsedCacheQuery> {
    if query.len() < 12 {
        return None;
    }
    let qr = query[2] & 0x80 != 0;
    let opcode = (query[2] >> 3) & 0x0f;
    let tc = query[2] & 0x02 != 0;
    let qdcount = u16::from_be_bytes([query[4], query[5]]);
    let ancount = u16::from_be_bytes([query[6], query[7]]);
    let nscount = u16::from_be_bytes([query[8], query[9]]);
    let arcount = u16::from_be_bytes([query[10], query[11]]);
    if qr || opcode != 0 || tc || qdcount != 1 || ancount != 0 || nscount != 0 || arcount > 1 {
        return None;
    }
    let (qname_wire_lower, _, qtype, qclass, q_end) = parse_question_at_12(query)?;
    if is_uncacheable_local_wire_name(&qname_wire_lower)
        || matches!(
            qtype,
            DNS_TYPE_ANY | DNS_TYPE_AXFR | DNS_TYPE_IXFR | DNS_TYPE_OPT | DNS_TYPE_TSIG
        )
    {
        return None;
    }
    let (edns, client_udp_size) = if arcount == 0 {
        if q_end != query.len() {
            return None;
        }
        (None, 512usize)
    } else {
        // Only cache EDNS0 OPT records with empty RDATA (no ECS/cookies/etc.),
        // zero extended RCODE, version 0, and zero reserved Z bits.
        if query.len() != q_end + 11 {
            return None;
        }
        if query[q_end] != 0 {
            return None;
        }
        let rtype = u16::from_be_bytes([query[q_end + 1], query[q_end + 2]]);
        let udp_size = usize::from(u16::from_be_bytes([query[q_end + 3], query[q_end + 4]])).max(512);
        let ext_rcode = query[q_end + 5];
        let version = query[q_end + 6];
        let z_flags = u16::from_be_bytes([query[q_end + 7], query[q_end + 8]]);
        let rdlen = u16::from_be_bytes([query[q_end + 9], query[q_end + 10]]);
        if rtype != DNS_TYPE_OPT || ext_rcode != 0 || version != 0 || (z_flags & 0x7fff) != 0 || rdlen != 0 {
            return None;
        }
        let do_bit = (z_flags & 0x8000) != 0;
        (Some((version, do_bit)), udp_size)
    };
    Some(ParsedCacheQuery {
        qname_wire_lower,
        qtype,
        qclass,
        q_end,
        rd: query[2] & 0x01 != 0,
        ad: query[3] & 0x20 != 0,
        cd: query[3] & 0x10 != 0,
        edns,
        client_udp_size,
    })
}

/// Parses an upstream DNS reply, validates its question and sections, extracts
/// non-OPT TTL field offsets, and computes the RFC 1035 / RFC 2181 / RFC 2308
/// cache TTL.
fn parse_cacheable_reply(
    reply: &[u8],
    pq: &ParsedCacheQuery,
    key: &DnsCacheKey,
    now_secs: u64,
) -> Option<CachedDnsEntry> {
    if !(12..=65_535).contains(&reply.len()) {
        return None;
    }
    let qr = reply[2] & 0x80 != 0;
    let opcode = (reply[2] >> 3) & 0x0f;
    let tc = reply[2] & 0x02 != 0;
    let rcode = reply[3] & 0x0f;
    let qdcount = u16::from_be_bytes([reply[4], reply[5]]);
    let ancount = usize::from(u16::from_be_bytes([reply[6], reply[7]]));
    let nscount = usize::from(u16::from_be_bytes([reply[8], reply[9]]));
    let arcount = usize::from(u16::from_be_bytes([reply[10], reply[11]]));
    if !qr || opcode != 0 || tc || qdcount != 1 || !matches!(rcode, 0 | 3) {
        return None;
    }
    let (rqwire, _, rqtype, rqclass, rq_end) = parse_question_at_12(reply)?;
    if rq_end != pq.q_end || rqwire != pq.qname_wire_lower || rqtype != pq.qtype || rqclass != pq.qclass {
        return None;
    }

    let mut pos = rq_end;
    let mut ttl_offsets = Vec::new();
    let mut min_rr_ttl: Option<u32> = None;
    let mut has_matching_answer = false;
    let mut soa_neg_ttl: Option<u32> = None;
    let mut seen_opt = false;

    let total_rrs = ancount.checked_add(nscount)?.checked_add(arcount)?;
    for idx in 0..total_rrs {
        let name_end = skip_dns_name(reply, pos)?;
        if name_end + 10 > reply.len() {
            return None;
        }
        let rtype = u16::from_be_bytes([reply[name_end], reply[name_end + 1]]);
        let rclass = u16::from_be_bytes([reply[name_end + 2], reply[name_end + 3]]);
        let ttl_off = name_end + 4;
        let ttl = u32::from_be_bytes([
            reply[ttl_off],
            reply[ttl_off + 1],
            reply[ttl_off + 2],
            reply[ttl_off + 3],
        ]);
        let rdlen = usize::from(u16::from_be_bytes([reply[name_end + 8], reply[name_end + 9]]));
        let rdata_start = name_end + 10;
        let rdata_end = rdata_start.checked_add(rdlen)?;
        if rdata_end > reply.len() {
            return None;
        }

        if matches!(rtype, DNS_TYPE_TSIG | DNS_TYPE_SIG) {
            return None;
        }
        let in_answer = idx < ancount;
        let in_authority = idx >= ancount && idx < ancount + nscount;
        let in_additional = idx >= ancount + nscount;

        if rtype == DNS_TYPE_OPT {
            // RFC 6891: OPT must appear at most once in the Additional section,
            // with root owner name (0x00), zero extended RCODE (rejects BADVERS
            // etc.), version 0, empty option RDATA, and only for EDNS queries.
            let ext_rcode = reply[ttl_off];
            let opt_ver = reply[ttl_off + 1];
            if !in_additional
                || reply[pos] != 0
                || seen_opt
                || ext_rcode != 0
                || opt_ver != 0
                || pq.edns.is_none()
                || rdlen != 0
            {
                return None;
            }
            seen_opt = true;
            pos = rdata_end;
            continue;
        }

        // RFC 2181 section 8: reject non-OPT RRs with TTL == 0 or MSB set.
        if ttl == 0 || (ttl & 0x8000_0000) != 0 {
            return None;
        }
        ttl_offsets.push(ttl_off);
        min_rr_ttl = Some(min_rr_ttl.map_or(ttl, |cur| cur.min(ttl)));

        if in_answer && rtype == pq.qtype && rclass == pq.qclass {
            has_matching_answer = true;
        }
        if in_authority && rtype == DNS_TYPE_SOA && rclass == pq.qclass {
            let after_mname = skip_dns_name(reply, rdata_start)?;
            let after_rname = skip_dns_name(reply, after_mname)?;
            if after_rname + 20 != rdata_end {
                return None;
            }
            let soa_min = u32::from_be_bytes([
                reply[after_rname + 16],
                reply[after_rname + 17],
                reply[after_rname + 18],
                reply[after_rname + 19],
            ]);
            if soa_min == 0 || (soa_min & 0x8000_0000) != 0 {
                return None;
            }
            let cand = ttl.min(soa_min);
            soa_neg_ttl = Some(soa_neg_ttl.map_or(cand, |cur| cur.min(cand)));
        }
        pos = rdata_end;
    }
    if pos != reply.len() {
        return None;
    }

    // RFC 2308: NOERROR is positive only when an Answer RR has the requested
    // type (a CNAME-only Answer section without `pq.qtype` is NODATA).
    let is_positive = rcode == 0 && has_matching_answer;
    let ttl_secs = if is_positive {
        min_rr_ttl?.min(DNS_CACHE_MAX_POSITIVE_TTL_SECS)
    } else {
        let soa_t = soa_neg_ttl?;
        let eff = min_rr_ttl.map_or(soa_t, |m| soa_t.min(m));
        if eff == 0 {
            return None;
        }
        eff.min(DNS_CACHE_MAX_NEGATIVE_TTL_SECS)
    };

    let mut wire = reply.to_vec();
    if !is_positive {
        // RFC 2308 section 5: cap stored RR TTLs on negative responses (such as
        // the SOA RR) to the effective negative TTL so replayed TTLs never
        // exceed the remaining negative cache lifetime.
        for &off in &ttl_offsets {
            let orig = u32::from_be_bytes([wire[off], wire[off + 1], wire[off + 2], wire[off + 3]]);
            if orig > ttl_secs {
                wire[off..off + 4].copy_from_slice(&ttl_secs.to_be_bytes());
            }
        }
    }

    let approx_bytes = wire.len()
        + ttl_offsets.len() * std::mem::size_of::<usize>()
        + key.qname_wire_lower.len()
        + key.servers.len() * std::mem::size_of::<SocketAddr>()
        + 128;

    Some(CachedDnsEntry {
        wire,
        q_end: pq.q_end,
        ttl_offsets,
        ttl_secs,
        inserted_secs: now_secs,
        last_touch: 0,
        approx_bytes,
    })
}

/// Rewrites TXID, exact incoming question bytes (0x20 case preservation), and
/// remaining non-OPT RR TTLs on a cached reply. Returns `None` if expired.
fn materialize_cached_reply(entry: &CachedDnsEntry, query: &[u8], now_secs: u64) -> Option<Vec<u8>> {
    let elapsed = now_secs.saturating_sub(entry.inserted_secs);
    if elapsed >= u64::from(entry.ttl_secs) {
        return None;
    }
    if query.len() < entry.q_end || entry.wire.len() < entry.q_end {
        return None;
    }
    let elapsed_u32 = elapsed as u32;
    let mut out = entry.wire.clone();
    out[0..2].copy_from_slice(&query[0..2]);
    out[12..entry.q_end].copy_from_slice(&query[12..entry.q_end]);
    for &off in &entry.ttl_offsets {
        if off + 4 <= out.len() {
            let orig = u32::from_be_bytes([out[off], out[off + 1], out[off + 2], out[off + 3]]);
            out[off..off + 4].copy_from_slice(&orig.saturating_sub(elapsed_u32).to_be_bytes());
        }
    }
    Some(out)
}

static SELF_LOOP_WARNED: AtomicBool = AtomicBool::new(false);

/// How long parsed `scutil --dns` state stays cached before refreshing on the
/// next relayed query; route changes via `PF_ROUTE` also invalidate it at once.
#[cfg_attr(any(not(target_os = "macos"), test), allow(dead_code))]
const SCUTIL_DNS_TTL: Duration = Duration::from_secs(5);

struct ScutilCacheState {
    generation: u64,
    snapshot: Option<(Instant, ScutilDns)>,
}

static SCUTIL_DNS_CACHE: Mutex<ScutilCacheState> = Mutex::new(ScutilCacheState { generation: 0, snapshot: None });

/// Invalidates the cached `scutil --dns` resolver snapshot and DNS answer cache
/// when host routes change (for example, a VPN connecting or disconnecting).
/// Clears `SCUTIL_DNS_CACHE` and bumps its generation BEFORE invalidating
/// `global_dns_cache()` so no concurrent lookup can read a stale snapshot and
/// cache answers under the new answer-cache generation.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn invalidate_scutil_cache() {
    {
        let mut guard = SCUTIL_DNS_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        guard.generation = guard.generation.wrapping_add(1);
        guard.snapshot = None;
    }
    global_dns_cache().invalidate();
}

/// Domain-scoped and primary DNS configuration parsed from `scutil --dns` (#1067, #1137).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ScutilDns {
    primary: Vec<SocketAddr>,
    primary_supplemental: bool,
    domains: Vec<ScutilDomain>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ScutilDomain {
    domain: String,
    servers: Vec<SocketAddr>,
    order: u32,
    supplemental: bool,
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn cached_scutil_dns_with<F>(
    state: &Mutex<ScutilCacheState>,
    cache: &DnsAnswerCache,
    mut fetch: F,
) -> ScutilDns
where
    F: FnMut() -> ScutilDns,
{
    for attempt in 0..2 {
        let (gen_before, prev) = {
            let guard = state.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((at, ref parsed)) = guard.snapshot
                && at.elapsed() < SCUTIL_DNS_TTL
            {
                return parsed.clone();
            }
            (guard.generation, guard.snapshot.as_ref().map(|(_, p)| p.clone()))
        };
        let parsed = fetch();
        let (stored, changed) = {
            let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.generation == gen_before {
                // Advance generation on successful publication so any slower
                // overlapping refresh sees the mismatch and uses the newer
                // snapshot instead of overwriting it.
                guard.generation = guard.generation.wrapping_add(1);
                guard.snapshot = Some((Instant::now(), parsed.clone()));
                (true, prev.as_ref().is_some_and(|p| p != &parsed))
            } else {
                (false, false)
            }
        };
        if changed {
            cache.invalidate();
        }
        if stored || attempt == 1 {
            return parsed;
        }
    }
    unreachable!()
}

#[cfg(all(target_os = "macos", not(test)))]
fn cached_scutil_dns() -> ScutilDns {
    cached_scutil_dns_with(&SCUTIL_DNS_CACHE, global_dns_cache(), || {
        crate::fdclean::output_stdout(std::ffi::OsStr::new("/usr/sbin/scutil"), &[std::ffi::OsStr::new("--dns")])
            .ok()
            .filter(|o| o.status.success())
            .map(|o| parse_scutil_dns(&String::from_utf8_lossy(&o.stdout)))
            .unwrap_or_default()
    })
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
        match s.domain.filter(|d| !d.is_empty()) {
            Some(domain) if domain == SUFFIX => {}
            Some(domain) => {
                if !servers.is_empty() || s.supplemental {
                    out.domains.push(ScutilDomain {
                        domain,
                        servers,
                        order: s.order.unwrap_or(200_000),
                        supplemental: s.supplemental,
                    });
                }
            }
            None => {
                if servers.is_empty() && s.supplemental {
                    out.primary_supplemental = true;
                }
                for sa in servers {
                    if !out.primary.contains(&sa) {
                        out.primary.push(sa);
                    }
                }
            }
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

#[cfg_attr(not(test), allow(dead_code))]
fn resolve_relayed_query(
    query: &[u8],
    resolv_conf: &Path,
    resolver_dir: &Path,
    scutil: &ScutilDns,
    skip_loopback_53: bool,
    warn_once: Option<&AtomicBool>,
) -> Vec<u8> {
    resolve_relayed_query_policy(query, resolv_conf, resolver_dir, scutil, skip_loopback_53, true, warn_once)
}

#[allow(clippy::too_many_arguments)]
fn resolve_relayed_query_policy(
    query: &[u8],
    resolv_conf: &Path,
    resolver_dir: &Path,
    scutil: &ScutilDns,
    skip_loopback_53: bool,
    allow_host_loopback: bool,
    warn_once: Option<&AtomicBool>,
) -> Vec<u8> {
    let cache = dns_cache_enabled().then(global_dns_cache);
    resolve_relayed_query_policy_cached(
        query,
        resolv_conf,
        resolver_dir,
        scutil,
        skip_loopback_53,
        allow_host_loopback,
        warn_once,
        RELAY_STAGGER,
        RELAY_BUDGET,
        cache,
        system_lookup_addrs,
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SystemLookup {
    Addrs(Vec<IpAddr>),
    NoSuchRecord,
    Failed,
}

#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
fn resolve_relayed_query_with<F>(
    query: &[u8],
    resolv_conf: &Path,
    resolver_dir: &Path,
    scutil: &ScutilDns,
    skip_loopback_53: bool,
    warn_once: Option<&AtomicBool>,
    stagger: Duration,
    budget: Duration,
    sys_lookup: F,
) -> Vec<u8>
where
    F: FnOnce(&str, u16) -> SystemLookup,
{
    resolve_relayed_query_policy_with(
        query,
        resolv_conf,
        resolver_dir,
        scutil,
        skip_loopback_53,
        true,
        warn_once,
        stagger,
        budget,
        sys_lookup,
    )
}

#[cfg_attr(not(test), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
fn resolve_relayed_query_policy_with<F>(
    query: &[u8],
    resolv_conf: &Path,
    resolver_dir: &Path,
    scutil: &ScutilDns,
    skip_loopback_53: bool,
    allow_host_loopback: bool,
    warn_once: Option<&AtomicBool>,
    stagger: Duration,
    budget: Duration,
    sys_lookup: F,
) -> Vec<u8>
where
    F: FnOnce(&str, u16) -> SystemLookup,
{
    resolve_relayed_query_policy_cached(
        query,
        resolv_conf,
        resolver_dir,
        scutil,
        skip_loopback_53,
        allow_host_loopback,
        warn_once,
        stagger,
        budget,
        None,
        sys_lookup,
    )
}

#[allow(clippy::too_many_arguments)]
fn resolve_relayed_query_policy_cached<F>(
    query: &[u8],
    resolv_conf: &Path,
    resolver_dir: &Path,
    scutil: &ScutilDns,
    skip_loopback_53: bool,
    allow_host_loopback: bool,
    warn_once: Option<&AtomicBool>,
    stagger: Duration,
    budget: Duration,
    cache: Option<&DnsAnswerCache>,
    sys_lookup: F,
) -> Vec<u8>
where
    F: FnOnce(&str, u16) -> SystemLookup,
{
    let start = Instant::now();
    let deadline = start + budget;
    let name = question_name(query).unwrap_or_default();
    let (servers, system_supplemental, domain_scoped) = select_mac_resolvers_full(
        &name,
        resolv_conf,
        resolver_dir,
        scutil,
        skip_loopback_53,
        allow_host_loopback,
        warn_once,
    );

    let parsed_cache_q = cache.and_then(|_| extract_cache_query(query));
    let mut leader: Option<(InFlightLeader<'_>, ParsedCacheQuery, DnsCacheKey)> = None;

    if let (Some(cache), Some(pq)) = (cache, parsed_cache_q) {
        let client_udp_size = pq.client_udp_size;
        let key = DnsCacheKey {
            qname_wire_lower: pq.qname_wire_lower.clone(),
            qtype: pq.qtype,
            qclass: pq.qclass,
            rd: pq.rd,
            ad: pq.ad,
            cd: pq.cd,
            edns: pq.edns,
            servers: servers.clone(),
            system_supplemental,
            domain_scoped,
            allow_host_loopback,
            skip_loopback_53,
        };
        match cache.begin_lookup(key.clone(), query, client_udp_size) {
            CacheLookup::Hit(reply) => return reply,
            CacheLookup::Wait(slot) => {
                let mut g = slot.0.lock().unwrap_or_else(|e| e.into_inner());
                while g.is_none() {
                    let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                        break;
                    };
                    if rem.is_zero() {
                        break;
                    }
                    let (ng, res) = slot.1.wait_timeout(g, rem).unwrap_or_else(|e| e.into_inner());
                    g = ng;
                    if res.timed_out() {
                        break;
                    }
                }
                if let Some(InFlightDone::Cached(entry)) = g.as_ref()
                    && entry.wire.len() <= client_udp_size
                    && let Some(reply) = materialize_cached_reply(entry, query, (cache.clock_secs)())
                {
                    return reply;
                }
            }
            CacheLookup::Lead(l) => {
                leader = Some((l, pq, key));
            }
            CacheLookup::Bypass => {}
        }
    }

    let nxdomain_on_empty = servers.is_empty() && system_supplemental;
    let rem_budget = deadline.saturating_duration_since(Instant::now());
    let outcome = if rem_budget.is_zero() {
        RelayOutcome::Unanswered
    } else {
        relay_query_outcome(query, &servers, stagger, rem_budget)
    };
    match outcome {
        RelayOutcome::Answered(reply) => {
            if let (Some(cache), Some((l, pq, key))) = (cache, leader.take())
                && let Some(entry) = parse_cacheable_reply(&reply, &pq, &key, (cache.clock_secs)())
            {
                l.finish_cached(entry);
            }
            reply
        }
        RelayOutcome::UpstreamError(err_reply) => {
            drop(leader);
            if !skip_loopback_53
                && allow_host_loopback
                && (!domain_scoped || system_supplemental)
                && let Some(reply) = system_resolve_reply_with(query, &name, nxdomain_on_empty, sys_lookup)
            {
                return reply;
            }
            err_reply
        }
        RelayOutcome::Unanswered => {
            drop(leader);
            if !skip_loopback_53
                && allow_host_loopback
                && (!domain_scoped || system_supplemental)
                && let Some(reply) = system_resolve_reply_with(query, &name, nxdomain_on_empty, sys_lookup)
            {
                return reply;
            }
            servfail(query)
        }
    }
}

#[cfg(target_os = "macos")]
fn system_lookup_addrs(name: &str, qtype: u16) -> SystemLookup {
    use std::ffi::{CString, c_char, c_void};

    #[repr(C)]
    struct DnsServiceRefOpaque {
        _priv: [u8; 0],
    }
    type DnsServiceRef = *mut DnsServiceRefOpaque;
    type DnsServiceGetAddrInfoReply = Option<
        unsafe extern "C" fn(
            sd_ref: DnsServiceRef,
            flags: u32,
            interface_index: u32,
            error_code: i32,
            hostname: *const c_char,
            address: *const libc::sockaddr,
            ttl: u32,
            context: *mut c_void,
        ),
    >;

    const FLAGS_MORE_COMING: u32 = 0x1;
    const FLAGS_ADD: u32 = 0x2;
    const FLAGS_RETURN_INTERMEDIATES: u32 = 0x1000;
    const PROTO_IPV4: u32 = 0x1;
    const PROTO_IPV6: u32 = 0x2;
    const ERR_NO_SUCH_NAME: i32 = -65538;
    const ERR_NO_SUCH_RECORD: i32 = -65554;

    unsafe extern "C" {
        fn DNSServiceGetAddrInfo(
            sd_ref: *mut DnsServiceRef,
            flags: u32,
            interface_index: u32,
            protocol: u32,
            hostname: *const c_char,
            callback: DnsServiceGetAddrInfoReply,
            context: *mut c_void,
        ) -> i32;
        fn DNSServiceRefSockFD(sd_ref: DnsServiceRef) -> libc::c_int;
        fn DNSServiceProcessResult(sd_ref: DnsServiceRef) -> i32;
        fn DNSServiceRefDeallocate(sd_ref: DnsServiceRef);
    }

    struct SdGuard(DnsServiceRef);
    impl Drop for SdGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was initialised by `DNSServiceGetAddrInfo` on this thread and is freed once.
                unsafe { DNSServiceRefDeallocate(self.0) };
            }
        }
    }

    struct LookupState {
        addrs: Vec<IpAddr>,
        no_such_record: bool,
        done: bool,
    }

    unsafe extern "C" fn on_addr(
        _sd_ref: DnsServiceRef,
        flags: u32,
        _if_index: u32,
        error_code: i32,
        _hostname: *const c_char,
        address: *const libc::sockaddr,
        _ttl: u32,
        context: *mut c_void,
    ) {
        if context.is_null() {
            return;
        }
        // SAFETY: `context` points to `LookupState` on the stack of `query_proto` for the duration of `DNSServiceProcessResult`.
        let st = unsafe { &mut *context.cast::<LookupState>() };
        if error_code == 0 && (flags & FLAGS_ADD) != 0 && !address.is_null() {
            // SAFETY: `address` is non-null and supplied by `mDNSResponder`.
            let family = i32::from(unsafe { (*address).sa_family });
            let sa_len = usize::from(unsafe { (*address).sa_len });
            if family == libc::AF_INET && sa_len >= std::mem::size_of::<libc::sockaddr_in>() {
                // SAFETY: verified `AF_INET` and `sa_len`.
                let sin = unsafe { address.cast::<libc::sockaddr_in>().read_unaligned() };
                st.addrs.push(IpAddr::V4(std::net::Ipv4Addr::from(sin.sin_addr.s_addr.to_ne_bytes())));
            } else if family == libc::AF_INET6 && sa_len >= std::mem::size_of::<libc::sockaddr_in6>() {
                // SAFETY: verified `AF_INET6` and `sa_len`.
                let sin6 = unsafe { address.cast::<libc::sockaddr_in6>().read_unaligned() };
                st.addrs.push(IpAddr::V6(std::net::Ipv6Addr::from(sin6.sin6_addr.s6_addr)));
            }
        } else if matches!(error_code, ERR_NO_SUCH_RECORD | ERR_NO_SUCH_NAME) {
            st.no_such_record = true;
        }
        if flags & FLAGS_MORE_COMING == 0 {
            st.done = true;
        }
    }

    let Ok(c_name) = CString::new(name) else {
        return SystemLookup::Failed;
    };
    let deadline = Instant::now() + SYSTEM_RESOLVE_TIMEOUT;

    let query_proto = |proto: u32, until: Instant| -> Option<LookupState> {
        let mut sd_ref: DnsServiceRef = std::ptr::null_mut();
        let st = std::cell::UnsafeCell::new(LookupState { addrs: Vec::new(), no_such_record: false, done: false });
        // SAFETY: valid CString pointer, callback and `UnsafeCell` stack allocation that outlive `SdGuard`.
        let err = unsafe {
            DNSServiceGetAddrInfo(
                &mut sd_ref,
                FLAGS_RETURN_INTERMEDIATES,
                0,
                proto,
                c_name.as_ptr(),
                Some(on_addr),
                st.get().cast(),
            )
        };
        if err != 0 || sd_ref.is_null() {
            return None;
        }
        let guard = SdGuard(sd_ref);
        // SAFETY: `guard.0` is a live `DNSServiceRef`.
        let fd = unsafe { DNSServiceRefSockFD(guard.0) };
        if fd < 0 {
            return None;
        }
        loop {
            // SAFETY: `DNSServiceProcessResult` is not running here, so no mutable reference aliases `st`.
            if unsafe { (*st.get()).done } {
                break;
            }
            let Some(wait) = until.checked_duration_since(Instant::now()).filter(|d| !d.is_zero()) else {
                break;
            };
            let ms = wait.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128) as i32;
            let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            // SAFETY: polling `mDNSResponder`'s valid socket descriptor.
            let rc = unsafe { libc::poll(&mut pfd, 1, ms) };
            if rc <= 0 {
                break;
            }
            if pfd.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
                // SAFETY: socket reported readable; `guard.0` and `st` are live on this stack frame.
                if unsafe { DNSServiceProcessResult(guard.0) } != 0 {
                    break;
                }
            }
        }
        // Drop `guard` (`DNSServiceRefDeallocate`) before unwrapping `st`.
        drop(guard);
        Some(st.into_inner())
    };

    fn mac_has_usable_ipv6() -> bool {
        let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
        // SAFETY: `getifaddrs` allocates a linked list freed below by `freeifaddrs`.
        if unsafe { libc::getifaddrs(&mut ifap) } != 0 || ifap.is_null() {
            return false;
        }
        let mut cur = ifap;
        let mut found = false;
        while !cur.is_null() {
            // SAFETY: `cur` is a valid node from `getifaddrs` until `freeifaddrs`.
            let ifa = unsafe { &*cur };
            if (ifa.ifa_flags as i32 & libc::IFF_UP) != 0 && !ifa.ifa_addr.is_null() {
                let fam = i32::from(unsafe { (*ifa.ifa_addr).sa_family });
                let sa_len = usize::from(unsafe { (*ifa.ifa_addr).sa_len });
                if fam == libc::AF_INET6 && sa_len >= std::mem::size_of::<libc::sockaddr_in6>() {
                    // SAFETY: verified `AF_INET6` and `sa_len`.
                    let sin6 = unsafe { ifa.ifa_addr.cast::<libc::sockaddr_in6>().read_unaligned() };
                    let v6 = std::net::Ipv6Addr::from(sin6.sin6_addr.s6_addr);
                    if !v6.is_unspecified() && !v6.is_loopback() && !v6.is_unicast_link_local() {
                        found = true;
                        break;
                    }
                }
            }
            cur = ifa.ifa_next;
        }
        // SAFETY: freeing list allocated by `getifaddrs`.
        unsafe { libc::freeifaddrs(ifap) };
        found
    }

    let has_v6 = mac_has_usable_ipv6();
    let primary_proto = if qtype == 1 || !has_v6 { PROTO_IPV4 } else { PROTO_IPV6 };
    let Some(mut st) = query_proto(primary_proto, deadline) else {
        return SystemLookup::Failed;
    };
    if !st.addrs.is_empty() {
        return SystemLookup::Addrs(st.addrs);
    }
    if st.done && st.no_such_record {
        if !has_v6 {
            return SystemLookup::NoSuchRecord;
        }
        // When both IPv4 and IPv6 are usable and the requested family cleanly
        // reported `NoSuchRecord`, check the sibling family so an existing
        // single-stack host answers `NOERROR` (`NODATA`) while a non-existent
        // name in both families reports `SystemLookup::NoSuchRecord` (#1145).
        let other_proto = if primary_proto == PROTO_IPV4 { PROTO_IPV6 } else { PROTO_IPV4 };
        let Some(other) = query_proto(other_proto, deadline) else {
            return SystemLookup::Failed;
        };
        st.addrs.extend(other.addrs);
        if !st.addrs.is_empty() {
            return SystemLookup::Addrs(st.addrs);
        }
        if other.done && other.no_such_record {
            return SystemLookup::NoSuchRecord;
        }
    }
    SystemLookup::Failed
}

#[cfg(not(target_os = "macos"))]
fn system_lookup_addrs(name: &str, _qtype: u16) -> SystemLookup {
    use std::net::ToSocketAddrs;
    match (name, 0u16).to_socket_addrs() {
        Ok(iter) => {
            let addrs: Vec<IpAddr> = iter.map(|sa| sa.ip()).collect();
            if addrs.is_empty() { SystemLookup::NoSuchRecord } else { SystemLookup::Addrs(addrs) }
        }
        Err(_) => SystemLookup::Failed,
    }
}

/// Synthesises an `A` or `AAAA` response via the host system resolver when a
/// `Supplemental` domain in `scutil --dns` carries no direct `nameserver` IP
/// (such as an Apple `NEDNSSettings` DoH/DoT or `NEDNSProxyProvider` profile,
/// #1067, #1145) or as a last resort when every direct UDP resolver failed (#1137).
fn system_resolve_reply_with<F>(query: &[u8], name: &str, nxdomain_on_empty: bool, lookup: F) -> Option<Vec<u8>>
where
    F: FnOnce(&str, u16) -> SystemLookup,
{
    if name.is_empty() || name == SUFFIX || name.ends_with(&format!(".{SUFFIX}")) {
        return None;
    }
    let end = question_end(query)?;
    let qtype = u16::from_be_bytes([query[end - 4], query[end - 3]]);
    let qclass = u16::from_be_bytes([query[end - 2], query[end - 1]]);
    if qclass != 1 || !matches!(qtype, 1 | 28) {
        return None;
    }
    let addrs = match lookup(name, qtype) {
        SystemLookup::Addrs(addrs) if !addrs.is_empty() => addrs,
        SystemLookup::NoSuchRecord | SystemLookup::Addrs(_) if nxdomain_on_empty => {
            return Some(nxdomain(query));
        }
        SystemLookup::NoSuchRecord | SystemLookup::Addrs(_) | SystemLookup::Failed => {
            return None;
        }
    };
    let allow_loopback = name == "localhost";
    let mut v4s = Vec::new();
    let mut v6s = Vec::new();
    for ip in addrs {
        match ip {
            IpAddr::V4(v4)
                if !v4.is_unspecified()
                    && !v4.is_broadcast()
                    && (allow_loopback || !v4.is_loopback())
                    && !v4s.contains(&v4) =>
            {
                v4s.push(v4);
            }
            IpAddr::V6(v6)
                if !v6.is_unspecified()
                    && !v6.is_unicast_link_local()
                    && (allow_loopback || !v6.is_loopback())
                    && !v6s.contains(&v6) =>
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

#[cfg_attr(not(test), allow(dead_code))]
fn select_mac_resolvers(
    raw_name: &str,
    resolv_conf: &Path,
    resolver_dir: &Path,
    scutil: &ScutilDns,
    skip_loopback_53: bool,
    warn_once: Option<&AtomicBool>,
) -> (Vec<SocketAddr>, bool) {
    let (servers, system_supplemental, _) = select_mac_resolvers_full(
        raw_name,
        resolv_conf,
        resolver_dir,
        scutil,
        skip_loopback_53,
        true,
        warn_once,
    );
    (servers, system_supplemental)
}

#[allow(clippy::too_many_arguments)]
fn select_mac_resolvers_full(
    raw_name: &str,
    resolv_conf: &Path,
    resolver_dir: &Path,
    scutil: &ScutilDns,
    skip_loopback_53: bool,
    allow_host_loopback: bool,
    warn_once: Option<&AtomicBool>,
) -> (Vec<SocketAddr>, bool, bool) {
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
    // When no domain-scoped resolver matches, keep `/etc/resolv.conf` first and append
    // any additional non-scoped resolvers from `scutil --dns` (#1137).
    let (mut servers, system_supplemental, domain_scoped) = match (best_file, best_scutil) {
        (Some((flen, fservers)), Some((slen, sservers, ssupp))) => {
            if flen >= slen {
                (fservers, false, true)
            } else {
                (sservers, ssupp, true)
            }
        }
        (Some((_, fservers)), None) => (fservers, false, true),
        (None, Some((_, sservers, ssupp))) => (sservers, ssupp, true),
        (None, None) => {
            let mut primary = Vec::new();
            for sa in parse_servers(&std::fs::read_to_string(resolv_conf).unwrap_or_default()) {
                if !primary.contains(&sa) {
                    primary.push(sa);
                }
            }
            for &sa in &scutil.primary {
                if !primary.contains(&sa) {
                    primary.push(sa);
                }
            }
            (primary, scutil.primary_supplemental, false)
        }
    };

    if !allow_host_loopback {
        // KIRI_HOST_LOOPBACK=off forbids reaching any host loopback resolver
        // regardless of port (e.g. 127.0.0.1:5353).
        servers.retain(|s| !s.ip().to_canonical().is_loopback());
    }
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
    (servers, system_supplemental, domain_scoped)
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

        // When KIRI_HOST_LOOPBACK=off (allow_host_loopback == false), ALL loopback
        // resolvers on any port (including 127.0.0.1:5353) are filtered out.
        let (no_lb_high, _, _) = super::select_mac_resolvers_full(
            "a.highport.example",
            &conf,
            &resolvers,
            &super::ScutilDns::default(),
            false,
            false,
            None,
        );
        assert!(no_lb_high.is_empty(), "KIRI_HOST_LOOPBACK=off must filter 127.0.0.1:5353");
        let (no_lb_primary, _, _) = super::select_mac_resolvers_full(
            "example.com",
            &conf,
            &resolvers,
            &super::ScutilDns::default(),
            false,
            false,
            None,
        );
        assert_eq!(strs(no_lb_primary), ["192.168.1.1:53"]);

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
        assert_eq!(pick("notcorp.internal", false).0, ["192.168.1.1:53", "[2001:db8::53]:53"]);
        // Tailscale IPv4 + ULA IPv6 nameservers and custom port 8600.
        assert_eq!(pick("node.tailnet-abc.ts.net", false).0, ["100.100.100.100:53", "[fd7a:115c:a1e0::53]:53"]);
        assert_eq!(pick("api.consul.internal", true).0, ["127.0.0.1:8600"]);
        // Supplemental resolver with no nameserver flags `system_supplemental = true`.
        assert_eq!(pick("app.doh.corp.internal", false), (Vec::<String>::new(), true));
        // Scoped-only section after `DNS configuration (for scoped queries)` is ignored.
        assert_eq!(pick("a.scoped-only.internal", false).0, ["192.168.1.1:53", "[2001:db8::53]:53"]);
        // `kiri.local` never loops back to Kiri's host stub.
        assert_eq!(pick("web.kiri.local", false).0, ["192.168.1.1:53", "[2001:db8::53]:53"]);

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

    #[test]
    fn full_tunnel_vpn_with_dead_resolv_conf_falls_back_to_scutil_resolvers_promptly() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::{Duration, Instant};

        // Exact configuration from issue #1137: OpenVPN full-tunnel + Tailscale MagicDNS.
        // `/etc/resolv.conf` lists only Tailscale's offline servers, while `scutil --dns`
        // lists OpenVPN's working resolvers in `resolver #2`.
        let issue_scutil = "\
DNS configuration

resolver #1
  nameserver[0] : 100.100.100.100
  nameserver[1] : fd7a:115c:a1e0::53
  if_index : (utun, Tailscale)
  flags    : Supplemental, Request A records, Request AAAA records

resolver #2
  nameserver[0] : 8.8.8.8
  nameserver[1] : 8.8.4.4
  flags    : Request A records

resolver #3
  domain   : kiri.local
  nameserver[0] : 127.0.0.1
  port     : 53535
  flags    : Request A records, Request AAAA records

DNS configuration (for scoped queries)

resolver #1
  nameserver[0] : 192.0.2.53
  if_index : 14 (en0)
  flags    : Scoped, Request A records
";
        let parsed = super::parse_scutil_dns(issue_scutil);
        let strs = |list: Vec<std::net::SocketAddr>| list.into_iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            strs(parsed.primary.clone()),
            ["100.100.100.100:53", "[fd7a:115c:a1e0::53]:53", "8.8.8.8:53", "8.8.4.4:53"],
            "all non-scoped domainless resolvers in DNS configuration must be retained in order"
        );

        let dir = std::env::temp_dir().join(format!("kiri-vpn-dns-1137-{}", std::process::id()));
        let resolvers = dir.join("resolver");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&resolvers).unwrap();
        let conf = dir.join("resolv.conf");
        std::fs::write(&conf, "nameserver 100.100.100.100\nnameserver fd7a:115c:a1e0::53\n").unwrap();

        let (selected, sys_supp) = super::select_mac_resolvers("registry-1.docker.io", &conf, &resolvers, &parsed, false, None);
        assert!(!sys_supp);
        assert_eq!(
            strs(selected),
            ["100.100.100.100:53", "[fd7a:115c:a1e0::53]:53", "8.8.8.8:53", "8.8.4.4:53"]
        );

        // Healthy server #1 fast path: backup server #2 must receive zero queries.
        let fast1 = UdpSocket::bind("127.0.0.1:0").unwrap();
        let fast1_addr = fast1.local_addr().unwrap();
        let backup2 = UdpSocket::bind("127.0.0.1:0").unwrap();
        backup2.set_nonblocking(true).unwrap();
        let backup2_addr = backup2.local_addr().unwrap();
        let fast_srv = std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            let (n, from) = fast1.recv_from(&mut buf).unwrap();
            let mut rep = buf[..n].to_vec();
            rep[2] = 0x81;
            rep[3] = 0x80;
            rep[6..8].copy_from_slice(&1u16.to_be_bytes());
            rep.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 1, 1, 1, 1]);
            fast1.send_to(&rep, from).unwrap();
        });
        let q_fast = query("registry-1.docker.io", 1);
        let r_fast = super::relay_query(&q_fast, &[fast1_addr, backup2_addr]).expect("fast answer");
        fast_srv.join().unwrap();
        assert_eq!(&r_fast[r_fast.len() - 4..], &[1, 1, 1, 1]);
        let mut stray = [0u8; 64];
        assert!(backup2.recv_from(&mut stray).is_err(), "healthy primary must not fan out to backup resolvers");

        // Real UDP blackhole integration: upstreams #1 and #2 drop packets silently, while
        // upstream #3 (from `scutil --dns` resolver #2) answers A, AAAA, and TXT well within
        // musl / BuildKit DNS timeouts.
        let blackhole1 = UdpSocket::bind("127.0.0.1:0").unwrap();
        let bh1_addr = blackhole1.local_addr().unwrap();
        let blackhole2 = UdpSocket::bind("127.0.0.1:0").unwrap();
        let bh2_addr = blackhole2.local_addr().unwrap();
        let working3 = UdpSocket::bind("127.0.0.1:0").unwrap();
        let w3_addr = working3.local_addr().unwrap();

        let answered_count = Arc::new(AtomicUsize::new(0));
        let answered_bg = Arc::clone(&answered_count);
        let w3_srv = std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            for _ in 0..3 {
                let (n, from) = working3.recv_from(&mut buf).unwrap();
                let end = super::question_end(&buf[..n]).unwrap();
                let qtype = u16::from_be_bytes([buf[end - 4], buf[end - 3]]);
                let mut rep = buf[..end].to_vec();
                rep[2] = 0x81;
                rep[3] = 0x80;
                rep[6..8].copy_from_slice(&1u16.to_be_bytes());
                match qtype {
                    1 => {
                        rep.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 34, 195, 201, 10]);
                    }
                    28 => {
                        rep.extend_from_slice(&[0xc0, 0x0c, 0, 28, 0, 1, 0, 0, 0, 60, 0, 16]);
                        rep.extend_from_slice(&0x2606_4700_0000_0000_0000_0000_6812_7c19u128.to_be_bytes());
                    }
                    16 => {
                        let txt = b"\x07vpn-ok!";
                        rep.extend_from_slice(&[0xc0, 0x0c, 0, 16, 0, 1, 0, 0, 0, 60]);
                        rep.extend_from_slice(&(txt.len() as u16).to_be_bytes());
                        rep.extend_from_slice(txt);
                    }
                    other => panic!("unexpected qtype {other}"),
                }
                working3.send_to(&rep, from).unwrap();
                answered_bg.fetch_add(1, Ordering::Relaxed);
            }
        });

        // Write blackhole1 into resolv.conf (port requires same port per file, so put bh1 in resolv.conf
        // and bh2 + w3 in scutil --dns stanzas with their ephemeral ports).
        std::fs::write(&conf, format!("nameserver {}\nport {}\n", bh1_addr.ip(), bh1_addr.port())).unwrap();
        let live_scutil = super::parse_scutil_dns(&format!(
            "DNS configuration\n\n\
             resolver #1\n  nameserver[0] : {}\n  port : {}\n  flags : Supplemental, Request A records\n\n\
             resolver #2\n  nameserver[0] : {}\n  port : {}\n  flags : Supplemental, Request A records\n\n\
             resolver #3\n  nameserver[0] : {}\n  port : {}\n  flags : Request A records\n",
            bh1_addr.ip(),
            bh1_addr.port(),
            bh2_addr.ip(),
            bh2_addr.port(),
            w3_addr.ip(),
            w3_addr.port(),
        ));

        for (qtype, check_tail) in [
            (1u16, &[34u8, 195, 201, 10][..]),
            (28u16, &0x2606_4700_0000_0000_0000_0000_6812_7c19u128.to_be_bytes()[..]),
            (16u16, b"\x07vpn-ok!" as &[u8]),
        ] {
            let t0 = Instant::now();
            let q = query("registry-1.docker.io", qtype);
            let reply = super::resolve_relayed_query(&q, &conf, &resolvers, &live_scutil, false, None);
            let elapsed = t0.elapsed();
            assert_eq!(reply[3] & 0x0f, 0, "qtype {qtype} must succeed via resolver #3");
            assert_eq!(&reply[reply.len() - check_tail.len()..], check_tail);
            assert!(
                elapsed < Duration::from_millis(1800),
                "staggered relay took {elapsed:?} for qtype {qtype}; must finish well under musl/BuildKit timeout"
            );
        }
        w3_srv.join().unwrap();
        assert_eq!(answered_count.load(Ordering::Relaxed), 3);
        drop((blackhole1, blackhole2));

        // Upstream returning SERVFAIL / REFUSED fails over immediately without waiting the stagger delay.
        let sf_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let sf_addr = sf_sock.local_addr().unwrap();
        let rf_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let rf_addr = rf_sock.local_addr().unwrap();
        let ok_sock = UdpSocket::bind("127.0.0.1:0").unwrap();
        let ok_addr = ok_sock.local_addr().unwrap();
        let err_upstreams = std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            let (n, from) = sf_sock.recv_from(&mut buf).unwrap();
            let mut r1 = buf[..n].to_vec();
            r1[2] = 0x81;
            r1[3] = 0x82; // SERVFAIL
            sf_sock.send_to(&r1, from).unwrap();

            let (n, from) = rf_sock.recv_from(&mut buf).unwrap();
            let mut r2 = buf[..n].to_vec();
            r2[2] = 0x81;
            r2[3] = 0x85; // REFUSED
            rf_sock.send_to(&r2, from).unwrap();

            let (n, from) = ok_sock.recv_from(&mut buf).unwrap();
            let mut r3 = buf[..n].to_vec();
            r3[2] = 0x81;
            r3[3] = 0x80; // NOERROR
            r3[6..8].copy_from_slice(&1u16.to_be_bytes());
            r3.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 8, 8, 8, 8]);
            ok_sock.send_to(&r3, from).unwrap();
        });
        let t0 = Instant::now();
        let q_sf = query("registry-1.docker.io", 1);
        let stagger = Duration::from_secs(10);
        let super::RelayOutcome::Answered(r_sf) = super::relay_query_outcome(&q_sf, &[sf_addr, rf_addr, ok_addr], stagger, stagger * 3) else {
            panic!("failover past SERVFAIL/REFUSED");
        };
        err_upstreams.join().unwrap();
        assert_eq!(r_sf[3] & 0x0f, 0);
        assert_eq!(&r_sf[r_sf.len() - 4..], &[8, 8, 8, 8]);
        assert!(t0.elapsed() < stagger, "SERVFAIL/REFUSED failover must not wait the stagger out");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn system_resolver_fallback_answers_when_all_udp_upstreams_drop_packets() {
        use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!("kiri-sys-dns-1137-{}", std::process::id()));
        let resolvers = dir.join("resolver");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&resolvers).unwrap();
        let conf = dir.join("resolv.conf");

        // All UDP upstreams silently blackhole packets.
        let bh1 = UdpSocket::bind("127.0.0.1:0").unwrap();
        let bh1_addr = bh1.local_addr().unwrap();
        let bh2 = UdpSocket::bind("127.0.0.1:0").unwrap();
        let bh2_addr = bh2.local_addr().unwrap();
        std::fs::write(&conf, format!("nameserver {}\nport {}\n", bh1_addr.ip(), bh1_addr.port())).unwrap();
        let scutil = super::parse_scutil_dns(&format!(
            "DNS configuration\n\nresolver #2\n  nameserver[0] : {}\n  port : {}\n  flags : Request A records\n",
            bh2_addr.ip(),
            bh2_addr.port(),
        ));

        // 1. Live OS system resolver fallback (`DNSServiceGetAddrInfo` on macOS, `getaddrinfo` on Linux)
        // resolves `localhost` A -> 127.0.0.1 and AAAA -> ::1 (or NODATA on IPv4-only hosts) even when
        // every UDP upstream drops packets.
        let q_local_a = query("localhost", 1);
        let r_local_a = super::resolve_relayed_query_with(
            &q_local_a,
            &conf,
            &resolvers,
            &scutil,
            false,
            None,
            Duration::from_millis(25),
            Duration::from_millis(75),
            super::system_lookup_addrs,
        );
        assert_eq!(r_local_a[3] & 0x0f, 0, "system fallback must answer NOERROR for localhost A");
        assert!(u16::from_be_bytes([r_local_a[6], r_local_a[7]]) >= 1);
        assert_eq!(&r_local_a[r_local_a.len() - 4..], &[127, 0, 0, 1]);

        let q_local_aaaa = query("localhost", 28);
        let r_local_aaaa = super::resolve_relayed_query_with(
            &q_local_aaaa,
            &conf,
            &resolvers,
            &scutil,
            false,
            None,
            Duration::from_millis(25),
            Duration::from_millis(75),
            super::system_lookup_addrs,
        );
        assert_eq!(r_local_aaaa[3] & 0x0f, 0, "system fallback must answer NOERROR for localhost AAAA");
        if u16::from_be_bytes([r_local_aaaa[6], r_local_aaaa[7]]) >= 1 {
            assert_eq!(&r_local_aaaa[r_local_aaaa.len() - 16..], &Ipv6Addr::LOCALHOST.octets());
        }

        // 2. Non-localhost A & AAAA synthesis when all UDP upstreams time out, while filtering out
        // host loopback entries (`127.0.0.1`) and disabling fallback when `skip_loopback_53` is active.
        let q_reg_a = query("registry-1.docker.io", 1);
        let r_reg_a = super::resolve_relayed_query_with(
            &q_reg_a,
            &conf,
            &resolvers,
            &scutil,
            false,
            None,
            Duration::from_millis(20),
            Duration::from_millis(60),
            |name, qtype| {
                assert_eq!((name, qtype), ("registry-1.docker.io", 1));
                super::SystemLookup::Addrs(vec![IpAddr::V4(Ipv4Addr::LOCALHOST), IpAddr::V4(Ipv4Addr::new(104, 18, 124, 25))])
            },
        );
        assert_eq!(r_reg_a[3] & 0x0f, 0);
        assert_eq!(u16::from_be_bytes([r_reg_a[6], r_reg_a[7]]), 1, "loopback IP must be filtered for non-localhost");
        assert_eq!(&r_reg_a[r_reg_a.len() - 4..], &[104, 18, 124, 25]);

        let q_reg_aaaa = query("registry-1.docker.io", 28);
        let want_v6 = Ipv6Addr::new(0x2606, 0x4700, 0, 0, 0, 0, 0x6812, 0x7c19);
        let r_reg_aaaa = super::resolve_relayed_query_with(
            &q_reg_aaaa,
            &conf,
            &resolvers,
            &scutil,
            false,
            None,
            Duration::from_millis(20),
            Duration::from_millis(60),
            |_, _| super::SystemLookup::Addrs(vec![IpAddr::V6(Ipv6Addr::LOCALHOST), IpAddr::V6(want_v6)]),
        );
        assert_eq!(r_reg_aaaa[3] & 0x0f, 0);
        assert_eq!(u16::from_be_bytes([r_reg_aaaa[6], r_reg_aaaa[7]]), 1);
        assert_eq!(&r_reg_aaaa[r_reg_aaaa.len() - 16..], &want_v6.octets());

        // When UDP upstreams exist (`!servers.is_empty()`) and drop packets, `NoSuchRecord`
        // still returns `SERVFAIL` rather than turning an offline UDP timeout into false `NXDOMAIN`.
        let r_udp_nsr = super::resolve_relayed_query_with(
            &q_reg_a,
            &conf,
            &resolvers,
            &scutil,
            false,
            None,
            Duration::from_millis(20),
            Duration::from_millis(60),
            |_, _| super::SystemLookup::NoSuchRecord,
        );
        assert_eq!(r_udp_nsr[3] & 0x0f, 2, "blackholed UDP servers must stay SERVFAIL on NoSuchRecord");

        // When a container publishes host port 53 (`skip_loopback_53 == true`), system fallback is
        // suppressed so `mDNSResponder` cannot loop back into the container's own port 53.
        let r_skip = super::resolve_relayed_query_with(
            &q_reg_a,
            &conf,
            &resolvers,
            &scutil,
            true,
            None,
            Duration::from_millis(20),
            Duration::from_millis(60),
            |_, _| panic!("system_lookup must not be called when skip_loopback_53 is true"),
        );
        assert_eq!(r_skip[3] & 0x0f, 2, "must return SERVFAIL rather than risking a host port 53 loop");

        drop((bh1, bh2));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn supplemental_doh_resolver_returns_nxdomain_and_nodata_without_udp_servers() {
        use std::net::{IpAddr, Ipv4Addr};
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!("kiri-doh-nxdomain-1145-{}", std::process::id()));
        let resolvers = dir.join("resolver");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&resolvers).unwrap();
        let conf = dir.join("resolv.conf");
        std::fs::write(&conf, "nameserver 192.168.1.1\n").unwrap();

        // `doh.corp.internal` is an Apple `NEDNSSettings` DoH/DoT `Supplemental` domain
        // with zero UDP `nameserver` entries (`servers.is_empty() && system_supplemental`).
        let scutil = super::parse_scutil_dns(
            "DNS configuration\n\n\
             resolver #1\n  nameserver[0] : 192.168.1.1\n  flags : Request A records\n\n\
             resolver #2\n  domain : doh.corp.internal\n  flags : Supplemental, Request A records, Request AAAA records\n",
        );

        // 1. Clean `NoSuchRecord` (`ERR_NO_SUCH_RECORD` / `-65554` in both families) returns
        //    `NXDOMAIN` (`RCODE = 3`) for both `A` and `AAAA` so container `search`-list lookups
        //    immediately advance to the next search domain instead of failing on `SERVFAIL`.
        for qtype in [1u16, 28u16] {
            let q = query("missing.doh.corp.internal", qtype);
            let r = super::resolve_relayed_query_with(
                &q,
                &conf,
                &resolvers,
                &scutil,
                false,
                None,
                Duration::from_millis(20),
                Duration::from_millis(60),
                |name, qt| {
                    assert_eq!((name, qt), ("missing.doh.corp.internal", qtype));
                    super::SystemLookup::NoSuchRecord
                },
            );
            assert_eq!(&r[..2], &q[..2]);
            assert_eq!(r[2] & 0x80, 0x80);
            assert_eq!(r[3] & 0x0f, 3, "qtype {qtype} on Supplemental DoH miss must return NXDOMAIN (3), got {}", r[3] & 0x0f);
            assert_eq!(u16::from_be_bytes([r[4], r[5]]), 1);
            assert_eq!(u16::from_be_bytes([r[6], r[7]]), 0);
            assert_eq!(&r[12..], &q[12..]);
        }

        // 2. Single-stack IPv4 host under `doh.corp.internal`: `A` returns `NOERROR` with the address,
        //    while `AAAA` returns `NOERROR` with `ANCOUNT = 0` (`NODATA`), NOT `NXDOMAIN` or `SERVFAIL`.
        let q_aaaa = query("v4only.doh.corp.internal", 28);
        let r_nodata = super::resolve_relayed_query_with(
            &q_aaaa,
            &conf,
            &resolvers,
            &scutil,
            false,
            None,
            Duration::from_millis(20),
            Duration::from_millis(60),
            |_, _| super::SystemLookup::Addrs(vec![IpAddr::V4(Ipv4Addr::new(10, 88, 0, 12))]),
        );
        assert_eq!(r_nodata[3] & 0x0f, 0, "existing v4-only host must answer NOERROR (NODATA) for AAAA");
        assert_eq!(u16::from_be_bytes([r_nodata[6], r_nodata[7]]), 0);

        // 3. System resolver timeout or daemon failure (`SystemLookup::Failed`) still returns `SERVFAIL` (`RCODE = 2`).
        let q_fail = query("timeout.doh.corp.internal", 1);
        let r_fail = super::resolve_relayed_query_with(
            &q_fail,
            &conf,
            &resolvers,
            &scutil,
            false,
            None,
            Duration::from_millis(20),
            Duration::from_millis(60),
            |_, _| super::SystemLookup::Failed,
        );
        assert_eq!(r_fail[3] & 0x0f, 2, "resolver failure/timeout must stay SERVFAIL (2)");

        // 4. Non-A/AAAA queries (such as `TXT` = 16) cannot be proved absent by `DNSServiceGetAddrInfo`
        //    and keep returning `SERVFAIL` without calling `sys_lookup`.
        let q_txt = query("missing.doh.corp.internal", 16);
        let r_txt = super::resolve_relayed_query_with(
            &q_txt,
            &conf,
            &resolvers,
            &scutil,
            false,
            None,
            Duration::from_millis(20),
            Duration::from_millis(60),
            |_, _| panic!("sys_lookup must not run for TXT queries"),
        );
        assert_eq!(r_txt[3] & 0x0f, 2);

        #[cfg(target_os = "macos")]
        {
            // Live macOS `mDNSResponder` check on guaranteed RFC 6761 `.invalid` TLD:
            // `DNSServiceGetAddrInfo` completes cleanly with `ERR_NO_SUCH_RECORD` (`NoSuchRecord`).
            assert_eq!(
                super::system_lookup_addrs("kiri-nonexistent-1145.invalid", 1),
                super::SystemLookup::NoSuchRecord
            );
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dns_cache_honors_ttl_sleep_0x20_case_opt_flags_and_negative_soa() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
        use std::time::Duration;

        static FAKE_NOW: AtomicU64 = AtomicU64::new(1_000);
        fn fake_clock() -> u64 {
            FAKE_NOW.load(Ordering::SeqCst)
        }

        let build_q = |txid: u16, host: &str, qtype: u16, rd: bool, edns: Option<(u8, bool, &[u8])>| -> Vec<u8> {
            let mut q = Vec::new();
            q.extend_from_slice(&txid.to_be_bytes());
            q.extend_from_slice(&[if rd { 0x01 } else { 0x00 }, 0x00]);
            q.extend_from_slice(&1u16.to_be_bytes()); // qdcount
            q.extend_from_slice(&0u16.to_be_bytes()); // ancount
            q.extend_from_slice(&0u16.to_be_bytes()); // nscount
            q.extend_from_slice(&(if edns.is_some() { 1u16 } else { 0u16 }).to_be_bytes());
            for label in host.split('.') {
                q.push(label.len() as u8);
                q.extend_from_slice(label.as_bytes());
            }
            q.push(0);
            q.extend_from_slice(&qtype.to_be_bytes());
            q.extend_from_slice(&1u16.to_be_bytes()); // IN
            if let Some((ver, do_bit, rdata)) = edns {
                q.push(0); // root
                q.extend_from_slice(&41u16.to_be_bytes()); // OPT
                q.extend_from_slice(&1232u16.to_be_bytes()); // UDP payload size
                q.push(0); // ext rcode
                q.push(ver);
                q.extend_from_slice(&(if do_bit { 0x8000u16 } else { 0u16 }).to_be_bytes());
                q.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
                q.extend_from_slice(rdata);
            }
            q
        };

        let dir = std::env::temp_dir().join(format!("kiri-dns-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let resolvers = dir.join("resolvers");
        std::fs::create_dir_all(&resolvers).unwrap();
        let conf = dir.join("resolv.conf");

        let up = UdpSocket::bind("127.0.0.1:0").unwrap();
        let up_addr = up.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);
        let srv = std::thread::spawn(move || {
            let mut buf = [0u8; 1024];
            let _ = up.set_read_timeout(Some(Duration::from_secs(3)));
            while let Ok((n, from)) = up.recv_from(&mut buf) {
                let q = &buf[..n];
                let Some((_, name, qtype, _, q_end)) = super::parse_question_at_12(q) else { continue };
                hits_bg.fetch_add(1, Ordering::SeqCst);
                let mut r = Vec::new();
                r.extend_from_slice(&q[..2]);
                r.extend_from_slice(&[0x81, 0x80]); // QR=1, RD=1, RA=1, NOERROR
                r.extend_from_slice(&1u16.to_be_bytes()); // qdcount

                if name == "poison.example.test" {
                    // First send a mismatched question reply (must be rejected), then the real one.
                    let mut bad = build_q(u16::from_be_bytes([q[0], q[1]]), "evil.example.test", 1, true, None);
                    bad[2] = 0x81;
                    bad[3] = 0x80;
                    bad[6..8].copy_from_slice(&1u16.to_be_bytes());
                    bad.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 6, 6, 6, 6]);
                    let _ = up.send_to(&bad, from);
                }

                if name == "nx-soa.example.test" {
                    r[3] = 0x83; // NXDOMAIN
                    r.extend_from_slice(&0u16.to_be_bytes()); // ancount
                    r.extend_from_slice(&1u16.to_be_bytes()); // nscount = 1 SOA
                    r.extend_from_slice(&0u16.to_be_bytes()); // arcount
                    r.extend_from_slice(&q[12..q_end]);
                    // SOA RR: TTL=120, MINIMUM=20 => effective negative TTL = 20
                    r.extend_from_slice(&[0xc0, 12]);
                    r.extend_from_slice(&6u16.to_be_bytes()); // SOA
                    r.extend_from_slice(&1u16.to_be_bytes()); // IN
                    r.extend_from_slice(&120u32.to_be_bytes()); // RR TTL
                    let mut rdata = Vec::new();
                    rdata.extend_from_slice(&[2, b'n', b's', 0]); // MNAME
                    rdata.extend_from_slice(&[1, b'r', 0]); // RNAME
                    rdata.extend_from_slice(&1u32.to_be_bytes()); // serial
                    rdata.extend_from_slice(&60u32.to_be_bytes()); // refresh
                    rdata.extend_from_slice(&60u32.to_be_bytes()); // retry
                    rdata.extend_from_slice(&60u32.to_be_bytes()); // expire
                    rdata.extend_from_slice(&20u32.to_be_bytes()); // MINIMUM = 20
                    r.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
                    r.extend_from_slice(&rdata);
                } else if name == "nx-nosoa.example.test" {
                    r[3] = 0x83; // NXDOMAIN without SOA -> must NOT cache
                    r.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
                    r.extend_from_slice(&q[12..q_end]);
                } else {
                    let has_edns = u16::from_be_bytes([q[10], q[11]]) == 1;
                    r.extend_from_slice(&1u16.to_be_bytes()); // ancount = 1
                    r.extend_from_slice(&0u16.to_be_bytes()); // nscount
                    r.extend_from_slice(&(if has_edns { 1u16 } else { 0u16 }).to_be_bytes()); // arcount
                    r.extend_from_slice(&q[12..q_end]);
                    let ttl: u32 = if name == "zero.example.test" { 0 } else { 60 };
                    r.extend_from_slice(&[0xc0, 12]);
                    r.extend_from_slice(&qtype.to_be_bytes());
                    r.extend_from_slice(&1u16.to_be_bytes());
                    r.extend_from_slice(&ttl.to_be_bytes());
                    r.extend_from_slice(&4u16.to_be_bytes());
                    r.extend_from_slice(&[93, 184, 216, 34]);
                    if has_edns {
                        // Echo OPT record with DO=1 (0x00008000 in TTL field).
                        r.push(0);
                        r.extend_from_slice(&41u16.to_be_bytes());
                        r.extend_from_slice(&1232u16.to_be_bytes());
                        r.extend_from_slice(&0x0000_8000u32.to_be_bytes());
                        r.extend_from_slice(&0u16.to_be_bytes());
                    }
                }
                let _ = up.send_to(&r, from);
            }
        });

        let scutil = super::ScutilDns { primary: vec![up_addr], ..Default::default() };
        let cache = super::DnsAnswerCache::new(fake_clock);
        let run = |q: &[u8]| {
            super::resolve_relayed_query_policy_cached(
                q,
                &conf,
                &resolvers,
                &scutil,
                false,
                true,
                None,
                Duration::from_millis(50),
                Duration::from_millis(500),
                Some(&cache),
                |_, _| super::SystemLookup::Failed,
            )
        };

        // 1. Positive hit: TXID + 0x20 casing rewritten, TTL decremented across sleep, expires at TTL.
        FAKE_NOW.store(1_000, Ordering::SeqCst);
        let q1 = build_q(0x1111, "api.example.test", 1, true, None);
        let r1 = run(&q1);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert_eq!(&r1[0..2], &0x1111u16.to_be_bytes());

        FAKE_NOW.store(1_025, Ordering::SeqCst); // simulate 25s elapsed (including laptop sleep)
        let q2 = build_q(0x2222, "ApI.ExAmPlE.TeSt", 1, true, None);
        let r2 = run(&q2);
        assert_eq!(hits.load(Ordering::SeqCst), 1, "repeat lookup within TTL must hit cache");
        assert_eq!(&r2[0..2], &0x2222u16.to_be_bytes(), "cached hit must rewrite TXID");
        let (_, _, _, _, q_end) = super::parse_question_at_12(&q2).unwrap();
        assert_eq!(&r2[12..q_end], &q2[12..q_end], "cached hit must preserve 0x20 question casing");
        let ttl_off = q_end + 6;
        assert_eq!(u32::from_be_bytes(r2[ttl_off..ttl_off + 4].try_into().unwrap()), 35);

        FAKE_NOW.store(1_060, Ordering::SeqCst); // expired at 60s
        let _ = run(&q2);
        assert_eq!(hits.load(Ordering::SeqCst), 2, "expired entry must re-query upstream");

        // 2. EDNS0 OPT TTL/flags field (DO=1 = 0x00008000) must NEVER be decremented,
        //    and EDNS queries with option RDATA must bypass the cache.
        let qe1 = build_q(0x3333, "edns.example.test", 1, true, Some((0, true, &[])));
        let _ = run(&qe1);
        let before = hits.load(Ordering::SeqCst);
        FAKE_NOW.store(1_070, Ordering::SeqCst);
        let qe2 = build_q(0x4444, "EDNS.example.test", 1, true, Some((0, true, &[])));
        let re2 = run(&qe2);
        assert_eq!(hits.load(Ordering::SeqCst), before, "matching EDNS DO=1 query must hit cache");
        let opt_ttl_off = re2.len() - 6;
        assert_eq!(
            u32::from_be_bytes(re2[opt_ttl_off..opt_ttl_off + 4].try_into().unwrap()),
            0x0000_8000,
            "OPT RR flags/version field must not be decremented"
        );
        // Non-EDNS query for the same name must NOT receive the EDNS OPT reply.
        let q_no_edns = build_q(0x4445, "edns.example.test", 1, true, None);
        let r_no_edns = run(&q_no_edns);
        assert_eq!(hits.load(Ordering::SeqCst), before + 1);
        assert_eq!(u16::from_be_bytes([r_no_edns[10], r_no_edns[11]]), 0);
        // EDNS query with ECS/cookie option bytes bypasses cache.
        let qe_opt = build_q(0x4446, "edns.example.test", 1, true, Some((0, true, &[0, 8, 0, 0])));
        let b2 = hits.load(Ordering::SeqCst);
        let _ = run(&qe_opt);
        let _ = run(&qe_opt);
        assert_eq!(hits.load(Ordering::SeqCst), b2 + 2, "EDNS options must bypass cache");

        // 3. Negative caching: NXDOMAIN with SOA caches for min(soa_ttl, soa_min)=20s;
        //    NXDOMAIN without SOA, TTL=0, and `.local` / `localhost` never cache.
        let b3 = hits.load(Ordering::SeqCst);
        let q_nx = build_q(0x5501, "nx-soa.example.test", 1, true, None);
        let r_nx1 = run(&q_nx);
        assert_eq!(r_nx1[3] & 0x0f, 3);
        FAKE_NOW.store(1_085, Ordering::SeqCst); // +15s < 20s
        let r_nx2 = run(&build_q(0x5502, "NX-SOA.example.test", 1, true, None));
        assert_eq!(r_nx2[3] & 0x0f, 3);
        assert_eq!(hits.load(Ordering::SeqCst), b3 + 1);
        FAKE_NOW.store(1_090, Ordering::SeqCst); // +20s expired
        let _ = run(&q_nx);
        assert_eq!(hits.load(Ordering::SeqCst), b3 + 2);

        for uncacheable in ["nx-nosoa.example.test", "zero.example.test", "app.kiri.local", "localhost"] {
            let b = hits.load(Ordering::SeqCst);
            let q = build_q(0x5510, uncacheable, 1, true, None);
            let _ = run(&q);
            let _ = run(&q);
            assert_eq!(hits.load(Ordering::SeqCst), b + 2, "{uncacheable} must not be cached");
        }

        // 4. Anti-poisoning: mismatched upstream reply question is ignored in favor of real reply.
        let q_p = build_q(0x6601, "poison.example.test", 1, true, None);
        let r_p = run(&q_p);
        assert_eq!(&r_p[r_p.len() - 4..], &[93, 184, 216, 34]);

        drop(srv);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dns_cache_coalesces_inflight_and_invalidates_across_route_change() {
        use std::sync::{Arc, Barrier};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!("kiri-dns-coalesce-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let resolvers = dir.join("resolvers");
        std::fs::create_dir_all(&resolvers).unwrap();
        let conf = dir.join("resolv.conf");

        let up = UdpSocket::bind("127.0.0.1:0").unwrap();
        let up_addr = up.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);
        let srv = std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            let _ = up.set_read_timeout(Some(Duration::from_secs(3)));
            while let Ok((n, from)) = up.recv_from(&mut buf) {
                let c = hits_bg.fetch_add(1, Ordering::SeqCst) + 1;
                // Hold the first request briefly so concurrent callers coalesce on it.
                if c == 1 || c == 2 {
                    std::thread::sleep(Duration::from_millis(80));
                }
                let mut r = buf[..n].to_vec();
                r[2] = 0x81;
                r[3] = 0x80;
                r[6..8].copy_from_slice(&1u16.to_be_bytes());
                r.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 10, 0, 0, c as u8]);
                let _ = up.send_to(&r, from);
            }
        });

        let scutil = Arc::new(super::ScutilDns { primary: vec![up_addr], ..Default::default() });
        let cache = Arc::new(super::DnsAnswerCache::new(super::monotonic_sleep_secs));

        // 1. 4 concurrent callers for the same name coalesce into 1 upstream packet,
        //    each receiving its own TXID and 0x20 casing.
        let barrier = Arc::new(Barrier::new(4));
        let mut handles = Vec::new();
        for i in 0..4u16 {
            let b = Arc::clone(&barrier);
            let sc = Arc::clone(&scutil);
            let ca = Arc::clone(&cache);
            let cf = conf.clone();
            let rs = resolvers.clone();
            handles.push(std::thread::spawn(move || {
                let name = if i % 2 == 0 { "burst.example.test" } else { "BuRsT.ExAmPlE.TeSt" };
                let mut q = query(name, 1);
                let txid = 0x7000 + i;
                q[0..2].copy_from_slice(&txid.to_be_bytes());
                b.wait();
                let r = super::resolve_relayed_query_policy_cached(
                    &q,
                    &cf,
                    &rs,
                    &sc,
                    false,
                    true,
                    None,
                    Duration::from_millis(50),
                    Duration::from_secs(2),
                    Some(&ca),
                    |_, _| super::SystemLookup::Failed,
                );
                assert_eq!(&r[0..2], &txid.to_be_bytes());
                let (_, _, _, _, q_end) = super::parse_question_at_12(&q).unwrap();
                assert_eq!(&r[12..q_end], &q[12..q_end]);
                assert_eq!(&r[r.len() - 4..], &[10, 0, 0, 1]);
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(hits.load(Ordering::SeqCst), 1, "4 concurrent identical queries must coalesce into 1 upstream lookup");

        // 2. Invalidation during an in-flight lookup (VPN/route change) prevents
        //    the stale in-flight answer from populating the cache.
        let ca2 = Arc::clone(&cache);
        let sc2 = Arc::clone(&scutil);
        let cf2 = conf.clone();
        let rs2 = resolvers.clone();
        let leader_h = std::thread::spawn(move || {
            let q = query("vpn-switch.example.test", 1);
            super::resolve_relayed_query_policy_cached(
                &q,
                &cf2,
                &rs2,
                &sc2,
                false,
                true,
                None,
                Duration::from_millis(50),
                Duration::from_secs(2),
                Some(&ca2),
                |_, _| super::SystemLookup::Failed,
            )
        });
        std::thread::sleep(Duration::from_millis(25));
        cache.invalidate();
        let _ = leader_h.join().unwrap();
        let before = hits.load(Ordering::SeqCst);
        let r_after = super::resolve_relayed_query_policy_cached(
            &query("vpn-switch.example.test", 1),
            &conf,
            &resolvers,
            &scutil,
            false,
            true,
            None,
            Duration::from_millis(50),
            Duration::from_secs(2),
            Some(&cache),
            |_, _| super::SystemLookup::Failed,
        );
        assert_eq!(hits.load(Ordering::SeqCst), before + 1, "stale pre-invalidation reply must not populate cache");
        assert_eq!(&r_after[r_after.len() - 4..], &[10, 0, 0, 3]);

        drop(srv);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dns_cache_wire_qname_distinguishes_dotted_labels_and_checks_opcode() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        let build_wire_q = |txid: u16, labels: &[&[u8]], qtype: u16| -> Vec<u8> {
            let mut q = vec![(txid >> 8) as u8, txid as u8, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
            for l in labels {
                q.push(l.len() as u8);
                q.extend_from_slice(l);
            }
            q.push(0);
            q.extend_from_slice(&qtype.to_be_bytes());
            q.extend_from_slice(&1u16.to_be_bytes());
            q
        };

        let dotted_label_q = build_wire_q(0x1001, &[b"www.example", b"com"], 1);
        let normal_q = build_wire_q(0x1002, &[b"www", b"example", b"com"], 1);
        let (wire_a, _, _, _, end_a) = super::parse_question_at_12(&dotted_label_q).unwrap();
        let (wire_b, _, _, _, end_b) = super::parse_question_at_12(&normal_q).unwrap();
        assert_eq!(end_a, end_b, "both encodings have identical wire length");
        assert_ne!(wire_a, wire_b, "wire QNAME must distinguish literal dots inside a label");

        // response_matches_query must reject dotted-label mismatch and OPCODE mismatch.
        let mut bad_label_reply = dotted_label_q.clone();
        bad_label_reply[0..2].copy_from_slice(&normal_q[0..2]);
        bad_label_reply[2] |= 0x80;
        assert!(
            !super::response_matches_query(&normal_q, &bad_label_reply),
            "dotted-label reply must not match standard multi-label query"
        );

        let mut bad_opcode_reply = normal_q.clone();
        bad_opcode_reply[2] = 0x80 | (1 << 3) | 0x01; // QR=1, OPCODE=1 (IQUERY)
        assert!(
            !super::response_matches_query(&normal_q, &bad_opcode_reply),
            "mismatched OPCODE reply must be rejected"
        );

        // Local name check operates on wire labels, not flattened strings.
        let (local_tld_wire, _, _, _, _) =
            super::parse_question_at_12(&build_wire_q(1, &[b"app", b"local"], 1)).unwrap();
        let (dotted_nonlocal_wire, _, _, _, _) =
            super::parse_question_at_12(&build_wire_q(1, &[b"app.local", b"com"], 1)).unwrap();
        assert!(super::is_uncacheable_local_wire_name(&local_tld_wire));
        assert!(!super::is_uncacheable_local_wire_name(&dotted_nonlocal_wire));

        // End-to-end cache isolation: caching NXDOMAIN+SOA for [11]"www.example"[3]"com"
        // must NOT poison lookups for [3]"www"[7]"example"[3]"com".
        let dir = std::env::temp_dir().join(format!("kiri-dns-dotlabel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let resolvers = dir.join("resolvers");
        std::fs::create_dir_all(&resolvers).unwrap();
        let conf = dir.join("resolv.conf");

        let up = UdpSocket::bind("127.0.0.1:0").unwrap();
        let up_addr = up.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);
        let srv = std::thread::spawn(move || {
            let mut buf = [0u8; 512];
            let _ = up.set_read_timeout(Some(Duration::from_secs(3)));
            while let Ok((n, from)) = up.recv_from(&mut buf) {
                let q = &buf[..n];
                let Some((wire, _, _, _, q_end)) = super::parse_question_at_12(q) else { continue };
                hits_bg.fetch_add(1, Ordering::SeqCst);
                let mut r = Vec::new();
                r.extend_from_slice(&q[..2]);
                if wire[0] == 11 {
                    // Dotted single label: return NXDOMAIN + SOA.
                    r.extend_from_slice(&[0x81, 0x83, 0, 1, 0, 0, 0, 1, 0, 0]);
                    r.extend_from_slice(&q[12..q_end]);
                    r.extend_from_slice(&[0xc0, 12, 0, 6, 0, 1, 0, 0, 0, 30]);
                    let rdata = [2, b'n', b's', 0, 1, b'r', 0, 0, 0, 0, 1, 0, 0, 0, 60, 0, 0, 0, 60, 0, 0, 0, 60, 0, 0, 0, 20];
                    r.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
                    r.extend_from_slice(&rdata);
                } else {
                    // Real www.example.com: return NOERROR + A.
                    r.extend_from_slice(&[0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0]);
                    r.extend_from_slice(&q[12..q_end]);
                    r.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 93, 184, 216, 34]);
                }
                let _ = up.send_to(&r, from);
            }
        });

        let scutil = super::ScutilDns { primary: vec![up_addr], ..Default::default() };
        let cache = super::DnsAnswerCache::new(super::monotonic_sleep_secs);
        let r_dot = super::resolve_relayed_query_policy_cached(
            &dotted_label_q,
            &conf,
            &resolvers,
            &scutil,
            false,
            true,
            None,
            Duration::from_millis(50),
            Duration::from_millis(500),
            Some(&cache),
            |_, _| super::SystemLookup::Failed,
        );
        assert_eq!(r_dot[3] & 0x0f, 3);
        let r_real = super::resolve_relayed_query_policy_cached(
            &normal_q,
            &conf,
            &resolvers,
            &scutil,
            false,
            true,
            None,
            Duration::from_millis(50),
            Duration::from_millis(500),
            Some(&cache),
            |_, _| super::SystemLookup::Failed,
        );
        assert_eq!(r_real[3] & 0x0f, 0, "real www.example.com must not hit dotted-label NXDOMAIN");
        assert_eq!(&r_real[r_real.len() - 4..], &[93, 184, 216, 34]);
        assert_eq!(hits.load(Ordering::SeqCst), 2);

        drop(srv);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dns_cache_rfc2308_negative_caching_cname_nodata_and_ttl_clamping() {
        let q = query("alias.example.test", 1);
        let pq = super::extract_cache_query(&q).unwrap();
        let key = super::DnsCacheKey {
            qname_wire_lower: pq.qname_wire_lower.clone(),
            qtype: pq.qtype,
            qclass: pq.qclass,
            rd: pq.rd,
            ad: pq.ad,
            cd: pq.cd,
            edns: pq.edns,
            servers: vec![],
            system_supplemental: false,
            domain_scoped: false,
            allow_host_loopback: true,
            skip_loopback_53: false,
        };

        let append_soa = |pkt: &mut Vec<u8>, rr_ttl: u32, minimum: u32| {
            pkt.extend_from_slice(&[0xc0, 12, 0, 6, 0, 1]);
            pkt.extend_from_slice(&rr_ttl.to_be_bytes());
            let mut rdata = Vec::new();
            rdata.extend_from_slice(&[2, b'n', b's', 0, 1, b'r', 0]);
            rdata.extend_from_slice(&1u32.to_be_bytes());
            rdata.extend_from_slice(&60u32.to_be_bytes());
            rdata.extend_from_slice(&60u32.to_be_bytes());
            rdata.extend_from_slice(&60u32.to_be_bytes());
            rdata.extend_from_slice(&minimum.to_be_bytes());
            pkt.extend_from_slice(&(rdata.len() as u16).to_be_bytes());
            pkt.extend_from_slice(&rdata);
        };
        let append_cname = |pkt: &mut Vec<u8>, ttl: u32| {
            pkt.extend_from_slice(&[0xc0, 12, 0, 5, 0, 1]);
            pkt.extend_from_slice(&ttl.to_be_bytes());
            let target = [3, b't', b'g', b't', 0xc0, 12];
            pkt.extend_from_slice(&(target.len() as u16).to_be_bytes());
            pkt.extend_from_slice(&target);
        };

        // 1. CNAME-only NOERROR without SOA is NODATA (negative) -> must NOT cache.
        let mut cname_no_soa = vec![0x12, 0x34, 0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0];
        cname_no_soa.extend_from_slice(&q[12..]);
        append_cname(&mut cname_no_soa, 60);
        assert!(
            super::parse_cacheable_reply(&cname_no_soa, &pq, &key, 1000).is_none(),
            "CNAME-only NOERROR without SOA must not be cached"
        );

        // 2. CNAME-only NOERROR with SOA (CNAME TTL=10, SOA TTL=120, SOA MIN=20):
        //    negative TTL must be min(10, 120, 20) = 10, and SOA RR TTL must be clamped to 10 (7 at +3s).
        let mut cname_soa = vec![0x12, 0x34, 0x81, 0x80, 0, 1, 0, 1, 0, 1, 0, 0];
        cname_soa.extend_from_slice(&q[12..]);
        append_cname(&mut cname_soa, 10);
        let soa_ttl_off = cname_soa.len() + 6;
        append_soa(&mut cname_soa, 120, 20);
        let entry = super::parse_cacheable_reply(&cname_soa, &pq, &key, 1000).expect("cacheable CNAME NODATA");
        assert_eq!(entry.ttl_secs, 10);
        let hit = super::materialize_cached_reply(&entry, &q, 1003).unwrap();
        assert_eq!(
            u32::from_be_bytes(hit[soa_ttl_off..soa_ttl_off + 4].try_into().unwrap()),
            7,
            "SOA RR TTL must be clamped to negative lifetime before decrementing"
        );

        // 3. NXDOMAIN with SOA TTL=120, MINIMUM=20 -> emitted SOA RR TTL at +15s is 5 (not 105).
        let mut nx_soa = vec![0x12, 0x34, 0x81, 0x83, 0, 1, 0, 0, 0, 1, 0, 0];
        nx_soa.extend_from_slice(&q[12..]);
        let nx_soa_ttl_off = nx_soa.len() + 6;
        append_soa(&mut nx_soa, 120, 20);
        let nx_entry = super::parse_cacheable_reply(&nx_soa, &pq, &key, 1000).unwrap();
        assert_eq!(nx_entry.ttl_secs, 20);
        let nx_hit = super::materialize_cached_reply(&nx_entry, &q, 1015).unwrap();
        assert_eq!(u32::from_be_bytes(nx_hit[nx_soa_ttl_off..nx_soa_ttl_off + 4].try_into().unwrap()), 5);

        // 4. NXDOMAIN with CNAME TTL=2 + SOA MIN=20 -> capped at 2s; CNAME TTL=0 -> not cached.
        let mut nx_short_cname = vec![0x12, 0x34, 0x81, 0x83, 0, 1, 0, 1, 0, 1, 0, 0];
        nx_short_cname.extend_from_slice(&q[12..]);
        append_cname(&mut nx_short_cname, 2);
        append_soa(&mut nx_short_cname, 120, 20);
        let short_entry = super::parse_cacheable_reply(&nx_short_cname, &pq, &key, 1000).unwrap();
        assert_eq!(short_entry.ttl_secs, 2);
        assert!(super::materialize_cached_reply(&short_entry, &q, 1002).is_none());

        let mut nx_zero_cname = vec![0x12, 0x34, 0x81, 0x83, 0, 1, 0, 1, 0, 1, 0, 0];
        nx_zero_cname.extend_from_slice(&q[12..]);
        append_cname(&mut nx_zero_cname, 0);
        append_soa(&mut nx_zero_cname, 120, 20);
        assert!(super::parse_cacheable_reply(&nx_zero_cname, &pq, &key, 1000).is_none());

        // 5. Additional RR TTL caps positive TTL, and TTL=0 or MSB-set TTL (RFC 2181) is rejected.
        let build_a_with_add = |a_ttl: u32, add_ttl: Option<u32>| {
            let arcount: u16 = if add_ttl.is_some() { 1 } else { 0 };
            let mut r = vec![0x12, 0x34, 0x81, 0x80, 0, 1, 0, 1, 0, 0, (arcount >> 8) as u8, arcount as u8];
            r.extend_from_slice(&q[12..]);
            r.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1]);
            r.extend_from_slice(&a_ttl.to_be_bytes());
            r.extend_from_slice(&[0, 4, 1, 2, 3, 4]);
            if let Some(t) = add_ttl {
                r.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1]);
                r.extend_from_slice(&t.to_be_bytes());
                r.extend_from_slice(&[0, 4, 5, 6, 7, 8]);
            }
            r
        };
        let capped = super::parse_cacheable_reply(&build_a_with_add(60, Some(5)), &pq, &key, 1000).unwrap();
        assert_eq!(capped.ttl_secs, 5, "Additional RR TTL must cap cache entry lifetime");
        assert!(super::parse_cacheable_reply(&build_a_with_add(60, Some(0)), &pq, &key, 1000).is_none());
        assert!(super::parse_cacheable_reply(&build_a_with_add(0x8000_0001, None), &pq, &key, 1000).is_none());
    }

    #[test]
    fn dns_cache_rfc6891_edns_udp_size_opt_validation_and_compression_bounds() {
        let build_edns_q = |txid: u16, host: &str, udp_size: u16, ext_rcode: u8, ver: u8, z_flags: u16| -> Vec<u8> {
            let mut q = vec![(txid >> 8) as u8, txid as u8, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 1];
            for l in host.split('.') {
                q.push(l.len() as u8);
                q.extend_from_slice(l.as_bytes());
            }
            q.push(0);
            q.extend_from_slice(&16u16.to_be_bytes()); // TXT
            q.extend_from_slice(&1u16.to_be_bytes());
            q.push(0);
            q.extend_from_slice(&41u16.to_be_bytes()); // OPT
            q.extend_from_slice(&udp_size.to_be_bytes());
            q.push(ext_rcode);
            q.push(ver);
            q.extend_from_slice(&z_flags.to_be_bytes());
            q.extend_from_slice(&0u16.to_be_bytes());
            q
        };

        // Query OPT with non-zero reserved Z-bits or non-zero ext_rcode must bypass cache.
        assert!(super::extract_cache_query(&build_edns_q(1, "big.example.test", 1232, 0, 0, 0x0001)).is_none());
        assert!(super::extract_cache_query(&build_edns_q(1, "big.example.test", 1232, 1, 0, 0)).is_none());

        let q1232 = build_edns_q(0x1111, "big.example.test", 1232, 0, 0, 0);
        let q512 = build_edns_q(0x2222, "big.example.test", 512, 0, 0, 0);
        let pq1232 = super::extract_cache_query(&q1232).unwrap();
        let pq512 = super::extract_cache_query(&q512).unwrap();
        assert_eq!(pq1232.client_udp_size, 1232);
        assert_eq!(pq512.client_udp_size, 512);

        let key = super::DnsCacheKey {
            qname_wire_lower: pq1232.qname_wire_lower.clone(),
            qtype: pq1232.qtype,
            qclass: pq1232.qclass,
            rd: pq1232.rd,
            ad: pq1232.ad,
            cd: pq1232.cd,
            edns: pq1232.edns,
            servers: vec![],
            system_supplemental: false,
            domain_scoped: false,
            allow_host_loopback: true,
            skip_loopback_53: false,
        };

        // Build a ~560-byte TXT reply with a valid OPT record.
        let mut big_reply = vec![0x11, 0x11, 0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 1];
        big_reply.extend_from_slice(&q1232[12..pq1232.q_end]);
        big_reply.extend_from_slice(&[0xc0, 12, 0, 16, 0, 1, 0, 0, 0, 60]);
        let mut txt_rdata = Vec::new();
        for _ in 0..3 {
            txt_rdata.push(180);
            txt_rdata.extend_from_slice(&[b'a'; 180]);
        }
        big_reply.extend_from_slice(&(txt_rdata.len() as u16).to_be_bytes());
        big_reply.extend_from_slice(&txt_rdata);
        big_reply.extend_from_slice(&[0, 0, 41, 0x04, 0xd0, 0, 0, 0, 0, 0, 0]);
        assert!(big_reply.len() > 512 && big_reply.len() <= 1232);

        let cache = super::DnsAnswerCache::new(|| 1000);
        let entry = super::parse_cacheable_reply(&big_reply, &pq1232, &key, 1000).expect("valid big EDNS reply");
        if let super::CacheLookup::Lead(l) = cache.begin_lookup(key.clone(), &q1232, pq1232.client_udp_size) {
            l.finish_cached(entry);
        } else {
            panic!("expected Lead");
        }
        assert!(matches!(cache.begin_lookup(key.clone(), &q1232, pq1232.client_udp_size), super::CacheLookup::Hit(_)));
        assert!(
            matches!(cache.begin_lookup(key.clone(), &q512, pq512.client_udp_size), super::CacheLookup::Bypass),
            "512-byte EDNS caller must bypass cached 560-byte reply"
        );

        // Reject OPT with ext_rcode != 0 (BADVERS), duplicate OPT, non-root OPT, or OPT in Authority.
        let mut badvers = big_reply.clone();
        let opt_start = badvers.len() - 11;
        badvers[opt_start + 5] = 1; // ext_rcode = 1 -> BADVERS (16)
        assert!(super::parse_cacheable_reply(&badvers, &pq1232, &key, 1000).is_none());

        let mut dup_opt = big_reply.clone();
        dup_opt[11] = 2; // arcount = 2
        dup_opt.extend_from_slice(&[0, 0, 41, 0x04, 0xd0, 0, 0, 0, 0, 0, 0]);
        assert!(super::parse_cacheable_reply(&dup_opt, &pq1232, &key, 1000).is_none());

        let mut non_root_opt = vec![0x11, 0x11, 0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 1];
        non_root_opt.extend_from_slice(&q1232[12..pq1232.q_end]);
        non_root_opt.extend_from_slice(&[0xc0, 12, 0, 16, 0, 1, 0, 0, 0, 60, 0, 2, 1, b'x']);
        non_root_opt.extend_from_slice(&[0xc0, 12, 0, 41, 0x04, 0xd0, 0, 0, 0, 0, 0, 0]);
        assert!(super::parse_cacheable_reply(&non_root_opt, &pq1232, &key, 1000).is_none());

        // skip_dns_name rejects pointers into the 12-byte header, forward pointers, and loops.
        let mut header_ptr = vec![0u8; 20];
        header_ptr[12] = 0xc0;
        header_ptr[13] = 0x00; // points to offset 0 (< 12)
        assert!(super::skip_dns_name(&header_ptr, 12).is_none());

        let mut fwd_ptr = vec![0u8; 20];
        fwd_ptr[12] = 0xc0;
        fwd_ptr[13] = 16; // points forward
        assert!(super::skip_dns_name(&fwd_ptr, 12).is_none());

        let mut loop_ptr = vec![0u8; 20];
        loop_ptr[12] = 0xc0;
        loop_ptr[13] = 14;
        loop_ptr[14] = 0xc0;
        loop_ptr[15] = 12;
        assert!(super::skip_dns_name(&loop_ptr, 14).is_none());

        // RFC 1035 section 2.3.4: 255-octet wire QNAME is accepted; 256-octet is rejected.
        let build_long_q = |last_label_len: usize| {
            let mut pkt = vec![0x12, 0x34, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
            for _ in 0..3 {
                pkt.push(63);
                pkt.extend_from_slice(&[b'a'; 63]);
            }
            pkt.push(last_label_len as u8);
            pkt.extend_from_slice(&vec![b'b'; last_label_len]);
            pkt.push(0);
            pkt.extend_from_slice(&[0, 1, 0, 1]);
            pkt
        };
        // 3 * (1 + 63) + (1 + 61) + 1 = 192 + 62 + 1 = 255 octets (valid)
        assert!(super::parse_question_at_12(&build_long_q(61)).is_some());
        // 3 * (1 + 63) + (1 + 62) + 1 = 256 octets (over RFC 1035 limit)
        assert!(super::parse_question_at_12(&build_long_q(62)).is_none());

        // Coalesced waiter with 512-byte UDP payload limit must NOT receive a
        // 560-byte cached reply produced by a concurrent 1232-byte leader.
        let dir = std::env::temp_dir().join(format!("kiri-dns-edns-wait-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let resolvers = dir.join("resolvers");
        std::fs::create_dir_all(&resolvers).unwrap();
        let conf = dir.join("resolv.conf");

        let up = UdpSocket::bind("127.0.0.1:0").unwrap();
        let up_addr = up.local_addr().unwrap();
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hits_bg = std::sync::Arc::clone(&hits);
        let wait_cache = std::sync::Arc::new(super::DnsAnswerCache::new(super::monotonic_sleep_secs));
        let wait_cache_bg = std::sync::Arc::clone(&wait_cache);
        let waiter_observed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let waiter_observed_bg = std::sync::Arc::clone(&waiter_observed);
        let (first_hit_tx, first_hit_rx) = std::sync::mpsc::channel();
        let srv = std::thread::spawn(move || {
            let mut buf = [0u8; 1024];
            let _ = up.set_read_timeout(Some(std::time::Duration::from_secs(3)));
            while let Ok((n, from)) = up.recv_from(&mut buf) {
                let q = &buf[..n];
                let Some((_, _, _, _, q_end)) = super::parse_question_at_12(q) else { continue };
                let c = hits_bg.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                if c == 1 {
                    let _ = first_hit_tx.send(());
                    let wait_deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
                    while std::time::Instant::now() < wait_deadline {
                        if wait_cache_bg.has_in_flight_waiter() {
                            waiter_observed_bg.store(true, std::sync::atomic::Ordering::SeqCst);
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                }
                let udp_cap = u16::from_be_bytes([q[q_end + 3], q[q_end + 4]]);
                let mut r = vec![q[0], q[1], 0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 1];
                r.extend_from_slice(&q[12..q_end]);
                if udp_cap <= 512 {
                    // Small caller gets a compact reply fitting within 512 bytes.
                    r.extend_from_slice(&[0xc0, 12, 0, 16, 0, 1, 0, 0, 0, 60, 0, 6, 5, b's', b'm', b'a', b'l', b'l']);
                } else {
                    // Large caller gets a ~560-byte reply.
                    r.extend_from_slice(&[0xc0, 12, 0, 16, 0, 1, 0, 0, 0, 60]);
                    let mut txt = Vec::new();
                    for _ in 0..3 {
                        txt.push(180);
                        txt.extend_from_slice(&[b'z'; 180]);
                    }
                    r.extend_from_slice(&(txt.len() as u16).to_be_bytes());
                    r.extend_from_slice(&txt);
                }
                r.extend_from_slice(&[0, 0, 41, 0x04, 0xd0, 0, 0, 0, 0, 0, 0]);
                let _ = up.send_to(&r, from);
            }
        });

        let scutil = std::sync::Arc::new(super::ScutilDns { primary: vec![up_addr], ..Default::default() });
        let sc1 = std::sync::Arc::clone(&scutil);
        let ca1 = std::sync::Arc::clone(&wait_cache);
        let cf1 = conf.clone();
        let rs1 = resolvers.clone();
        let q1232_live = build_edns_q(0x3111, "waitbig.example.test", 1232, 0, 0, 0);
        let q512_live = build_edns_q(0x3222, "waitbig.example.test", 512, 0, 0, 0);
        let t_leader = std::thread::spawn(move || {
            super::resolve_relayed_query_policy_cached(
                &q1232_live,
                &cf1,
                &rs1,
                &sc1,
                false,
                true,
                None,
                std::time::Duration::from_secs(2),
                std::time::Duration::from_secs(2),
                Some(&ca1),
                |_, _| super::SystemLookup::Failed,
            )
        });
        first_hit_rx.recv_timeout(std::time::Duration::from_secs(3)).expect("leader query should reach mock upstream");
        let r512 = super::resolve_relayed_query_policy_cached(
            &q512_live,
            &conf,
            &resolvers,
            &scutil,
            false,
            true,
            None,
            std::time::Duration::from_secs(2),
            std::time::Duration::from_secs(2),
            Some(&wait_cache),
            |_, _| super::SystemLookup::Failed,
        );
        let r1232 = t_leader.join().unwrap();
        assert!(waiter_observed.load(std::sync::atomic::Ordering::SeqCst), "512-byte caller must coalesce onto the in-flight 1232-byte leader");
        assert!(r1232.len() > 512);
        assert!(r512.len() <= 512, "512-byte coalesced waiter must not receive oversized 560-byte reply");
        assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 2);

        drop(srv);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dns_cache_coalesced_waiter_shares_single_relay_budget() {
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        let dir = std::env::temp_dir().join(format!("kiri-dns-budget-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let resolvers = dir.join("resolvers");
        std::fs::create_dir_all(&resolvers).unwrap();
        let conf = dir.join("resolv.conf");

        // Silent UDP blackhole that never replies.
        let bh = UdpSocket::bind("127.0.0.1:0").unwrap();
        bh.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        let bh_addr = bh.local_addr().unwrap();
        let scutil = Arc::new(super::ScutilDns { primary: vec![bh_addr], ..Default::default() });
        let cache = Arc::new(super::DnsAnswerCache::new(super::monotonic_sleep_secs));

        // Hold the leader's in-flight slot open for up to 5s (then unblock it
        // immediately once the waiter finishes) so even a multi-second OS
        // scheduling stall before waiter startup cannot make the waiter outlive
        // the leader and spuriously send a second UDP packet.
        let leader_budget = Duration::from_secs(5);
        let waiter_budget = Duration::from_millis(450);
        let sc0 = Arc::clone(&scutil);
        let ca0 = Arc::clone(&cache);
        let cf0 = conf.clone();
        let rs0 = resolvers.clone();
        let t_leader = std::thread::spawn(move || {
            let mut q = query("silent.example.test", 1);
            q[0..2].copy_from_slice(&0x8000u16.to_be_bytes());
            let r = super::resolve_relayed_query_policy_cached(
                &q,
                &cf0,
                &rs0,
                &sc0,
                false,
                true,
                None,
                leader_budget,
                leader_budget,
                Some(&ca0),
                |_, _| super::SystemLookup::Failed,
            );
            r[3] & 0x0f
        });

        // Wait until the leader has acquired the in-flight slot and sent its UDP query.
        let mut pkt = [0u8; 512];
        let (pkt_len, leader_from) = bh.recv_from(&mut pkt).expect("leader query should reach blackhole socket");

        let sc1 = Arc::clone(&scutil);
        let ca1 = Arc::clone(&cache);
        let cf1 = conf.clone();
        let rs1 = resolvers.clone();
        let t_waiter = std::thread::spawn(move || {
            let mut q = query("silent.example.test", 1);
            q[0..2].copy_from_slice(&0x8001u16.to_be_bytes());
            let t1 = Instant::now();
            let r = super::resolve_relayed_query_policy_cached(
                &q,
                &cf1,
                &rs1,
                &sc1,
                false,
                true,
                None,
                waiter_budget,
                waiter_budget,
                Some(&ca1),
                |_, _| {
                    std::thread::sleep(Duration::from_millis(30));
                    super::SystemLookup::Failed
                },
            );
            (r[3] & 0x0f, t1.elapsed())
        });

        // Confirm the waiter actually coalesced on the leader's in-flight slot.
        let reg_deadline = Instant::now() + Duration::from_secs(2);
        let mut registered = false;
        while Instant::now() < reg_deadline {
            if cache.has_in_flight_waiter() {
                registered = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(registered, "waiter must register on the leader's in-flight slot");

        let (waiter_rcode, waiter_elapsed) = t_waiter.join().unwrap();
        assert_eq!(waiter_rcode, 2, "waiter blackholed lookup should return SERVFAIL");
        assert!(
            waiter_elapsed < Duration::from_millis(850),
            "coalesced waiter must share single 450ms budget, not 2x budget (elapsed {waiter_elapsed:?})"
        );
        // Because the waiter's 450ms budget expires while waiting on the 5s leader,
        // it must not start a second upstream relay afterward.
        bh.set_nonblocking(true).unwrap();
        let mut extra = [0u8; 512];
        assert!(
            matches!(bh.recv_from(&mut extra), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock),
            "coalesced waiter must not send a second upstream UDP query after its shared budget expires"
        );
        // Unblock the leader immediately instead of waiting out its 5s budget.
        let _ = bh.send_to(&super::servfail(&pkt[..pkt_len]), leader_from);
        let leader_rcode = t_leader.join().unwrap();
        assert_eq!(leader_rcode, 2, "leader blackholed lookup should return SERVFAIL");
        drop(bh);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scutil_cache_invalidation_during_fetch_never_publishes_stale_snapshot() {
        use std::net::{IpAddr, Ipv4Addr, SocketAddr};
        use std::sync::Mutex;

        let state = Mutex::new(super::ScutilCacheState { generation: 0, snapshot: None });
        let cache = super::DnsAnswerCache::new(|| 1000);
        let stale = super::ScutilDns {
            primary: vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 1)), 53)],
            ..Default::default()
        };
        let fresh = super::ScutilDns {
            primary: vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 50, 0, 1)), 53)],
            ..Default::default()
        };

        let mut calls = 0usize;
        let got = super::cached_scutil_dns_with(&state, &cache, || {
            calls += 1;
            if calls == 1 {
                // Simulate a route-change invalidation racing while `scutil --dns` runs.
                let mut g = state.lock().unwrap();
                g.generation = g.generation.wrapping_add(1);
                g.snapshot = None;
                drop(g);
                cache.invalidate();
                stale.clone()
            } else {
                fresh.clone()
            }
        });
        assert_eq!(calls, 2, "invalidation during fetch must trigger a fresh re-read");
        assert_eq!(got, fresh);

        // Stored snapshot must be `fresh`, never `stale`.
        let cached = super::cached_scutil_dns_with(&state, &cache, || panic!("snapshot should already be fresh"));
        assert_eq!(cached, fresh);

        // Overlapping concurrent refreshes: slower thread with an older snapshot
        // must NOT overwrite the faster thread's newer snapshot because publication
        // advances `ScutilCacheState.generation`.
        let state2 = std::sync::Arc::new(Mutex::new(super::ScutilCacheState { generation: 0, snapshot: None }));
        let cache2 = std::sync::Arc::new(super::DnsAnswerCache::new(|| 1000));
        let old_snap = super::ScutilDns {
            primary: vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)), 53)],
            ..Default::default()
        };
        let new_snap = super::ScutilDns {
            primary: vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 2)), 53)],
            ..Default::default()
        };
        let both_in_fetch = std::sync::Arc::new(std::sync::Barrier::new(2));
        let fast_done = std::sync::Arc::new(std::sync::Barrier::new(2));

        let s_slow = std::sync::Arc::clone(&state2);
        let c_slow = std::sync::Arc::clone(&cache2);
        let b_in_1 = std::sync::Arc::clone(&both_in_fetch);
        let b_done_1 = std::sync::Arc::clone(&fast_done);
        let old_clone = old_snap.clone();
        let t_slow = std::thread::spawn(move || {
            super::cached_scutil_dns_with(&s_slow, &c_slow, || {
                b_in_1.wait();
                b_done_1.wait();
                old_clone.clone()
            })
        });

        let s_fast = std::sync::Arc::clone(&state2);
        let c_fast = std::sync::Arc::clone(&cache2);
        let b_in_2 = std::sync::Arc::clone(&both_in_fetch);
        let new_clone = new_snap.clone();
        let t_fast = std::thread::spawn(move || {
            let res = super::cached_scutil_dns_with(&s_fast, &c_fast, || {
                b_in_2.wait();
                new_clone.clone()
            });
            fast_done.wait();
            res
        });

        assert_eq!(t_fast.join().unwrap(), new_snap);
        assert_eq!(t_slow.join().unwrap(), new_snap, "slower thread must observe newer published snapshot on retry");
        let final_cached = super::cached_scutil_dns_with(&state2, &cache2, || panic!("should stay cached with new_snap"));
        assert_eq!(final_cached, new_snap, "overlapping slower refresh must never overwrite newer snapshot");
    }
}
