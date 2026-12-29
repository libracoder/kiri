//! A container's own page: its details, live logs, a command line and its
//! files. Each runs on its own thread, so a slow container never stalls the
//! window or the engine thread.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde_json::{Value, json};

use super::{emit, notice, termwire};
use crate::client;

/// The one log stream the page shows, so opening another ends it. Each
/// stream has a generation: one that has been replaced sends nothing more,
/// even what it had already read.
static LOGS: Mutex<Option<UnixStream>> = Mutex::new(None);
static LOGS_GEN: AtomicU64 = AtomicU64::new(0);
/// The same for the live stats on the Overview tab.
static STATS: Mutex<Option<UnixStream>> = Mutex::new(None);
static STATS_GEN: AtomicU64 = AtomicU64::new(0);
static INSPECT_GEN: AtomicU64 = AtomicU64::new(0);

/// A file preview's limit; larger files open in Finder (on Linux, Save to
/// Downloads) instead.
const PREVIEW_MAX: u64 = 256 * 1024;

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    let _ = std::thread::Builder::new().name(name.into()).spawn(f);
}

pub fn inspect(id: String, req: Option<u64>) {
    let generation = INSPECT_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    spawn("kiri-inspect", move || match client::get(&format!("/containers/{id}/json")) {
        Ok(info) if INSPECT_GEN.load(Ordering::SeqCst) == generation => {
            let mut ev = json!({"type": "inspect", "id": id, "info": info});
            if let Some(r) = req {
                ev["req"] = r.into();
            }
            emit(ev.to_string());
        }
        Ok(_) => {}
        Err(e) if INSPECT_GEN.load(Ordering::SeqCst) == generation => emit(notice("error", &e.to_string())),
        Err(_) => {}
    });
}

/// Streams the container's output, the past first, then as it happens.
/// Batches of a few milliseconds keep a chatty container from flooding the page.
pub fn logs(id: String) {
    stop_logs();
    let generation = LOGS_GEN.load(Ordering::SeqCst);
    spawn("kiri-logs", move || {
        let tty = client::get(&format!("/containers/{id}/json")).is_ok_and(|v| v["Config"]["Tty"] == true);
        let mut stream = match client::Stream::open(&format!("/containers/{id}/logs?follow=1&stdout=1&stderr=1&tail={}", super::lastlogs::LIVE_TAIL)) {
            Ok(s) => s,
            Err(e) => return emit(notice("error", &super::trf("Logs: {error}", &[("error", &e)]))),
        };
        if let Ok(closer) = stream.closer() {
            *LOGS.lock().unwrap_or_else(|e| e.into_inner()) = Some(closer);
        }
        let (tx, rx) = mpsc::sync_channel::<(bool, Vec<u8>)>(super::lastlogs::LIVE_CHAN_CAP);
        let flush_id = id.clone();
        spawn("kiri-logs-emit", move || {
            super::lastlogs::run_paced_loop(
                rx,
                || LOGS_GEN.load(Ordering::SeqCst) == generation,
                |parts| emit(json!({"type": "logs", "id": flush_id, "parts": parts}).to_string()),
                || emit(json!({"type": "logs-end", "id": flush_id}).to_string()),
            );
        });
        let mut pending = Vec::new();
        while let Some(c) = stream.next() {
            if LOGS_GEN.load(Ordering::SeqCst) != generation {
                break;
            }
            if tty {
                if tx.send((false, c)).is_err() {
                    break;
                }
                continue;
            }
            // Docker's 8-byte frame headers: stream, 3 zero bytes, big-endian length.
            pending.extend_from_slice(&c);
            let mut off = 0usize;
            let mut disconnected = false;
            while pending.len() - off >= 8 {
                let len = u32::from_be_bytes([pending[off + 4], pending[off + 5], pending[off + 6], pending[off + 7]]) as usize;
                if pending.len() - off < 8 + len {
                    break;
                }
                let err = pending[off] == 2;
                let data = pending[off + 8..off + 8 + len].to_vec();
                off += 8 + len;
                if LOGS_GEN.load(Ordering::SeqCst) != generation || tx.send((err, data)).is_err() {
                    disconnected = true;
                    break;
                }
            }
            if off > 0 {
                pending.drain(..off);
            }
            if disconnected {
                break;
            }
        }
    });
}

/// A stopped container's last lines (crates/kiri/src/ui/lastlogs.rs):
/// `{type: "lastlogs", id, lines}`; no lines if the log can't be read.
pub fn last_logs(id: String) {
    spawn("kiri-lastlogs", move || {
        let tty = client::get(&format!("/containers/{id}/json")).is_ok_and(|v| v["Config"]["Tty"] == true);
        let lines = client::request("GET", &format!("/containers/{id}/logs?stdout=1&stderr=1&tail={}", super::lastlogs::KEEP), None)
            .map(|r| super::lastlogs::lines(&r.body, tty, super::lastlogs::KEEP))
            .unwrap_or_default();
        emit(json!({"type": "lastlogs", "id": id, "lines": lines}).to_string());
    });
}

pub fn stop_logs() {
    LOGS_GEN.fetch_add(1, Ordering::SeqCst);
    if let Some(s) = LOGS.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = s.shutdown(std::net::Shutdown::Both);
    }
}

/// Live figures for the Overview tab, once a second, as Docker's stats
/// stream gives them: CPU % across the VM's CPUs, memory (page cache left
/// out, as `docker stats` does), network and disk totals, processes.
pub fn stats(id: String) {
    stop_stats();
    let generation = STATS_GEN.load(Ordering::SeqCst);
    spawn("kiri-stats", move || {
        let Ok(mut stream) = client::Stream::open(&format!("/containers/{id}/stats?stream=1")) else { return };
        if let Ok(closer) = stream.closer() {
            *STATS.lock().unwrap_or_else(|e| e.into_inner()) = Some(closer);
        }
        let mut pending = Vec::new();
        while let Some(c) = stream.next() {
            if STATS_GEN.load(Ordering::SeqCst) != generation {
                return;
            }
            pending.extend_from_slice(&c);
            while let Some(i) = pending.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = pending.drain(..=i).collect();
                if let Ok(s) = serde_json::from_slice::<Value>(&line) {
                    emit(sample(&id, &s).to_string());
                }
            }
        }
        if STATS_GEN.load(Ordering::SeqCst) == generation {
            emit(json!({"type": "stats-end", "id": id}).to_string());
        }
    });
}

fn sample(id: &str, s: &Value) -> Value {
    let n = |v: &Value| v.as_f64().unwrap_or(0.0);
    let cpu_delta = n(&s["cpu_stats"]["cpu_usage"]["total_usage"]) - n(&s["precpu_stats"]["cpu_usage"]["total_usage"]);
    let sys_delta = n(&s["cpu_stats"]["system_cpu_usage"]) - n(&s["precpu_stats"]["system_cpu_usage"]);
    let cpus = n(&s["cpu_stats"]["online_cpus"]).max(1.0);
    let has_pre = s["precpu_stats"]["system_cpu_usage"].is_number();
    // A share of all the CPUs the container can use (100% = every one busy),
    // not docker's per-core figure, which reads 250% on a busy four-CPU engine.
    let cpu = if has_pre && sys_delta > 0.0 && cpu_delta >= 0.0 { (cpu_delta / sys_delta * 100.0).min(100.0) } else { 0.0 };
    let mem = n(&s["memory_stats"]["usage"]) - n(&s["memory_stats"]["stats"]["inactive_file"]);
    let io = |op: &str| {
        s["blkio_stats"]["io_service_bytes_recursive"].as_array().into_iter().flatten().filter(|e| e["op"] == op).map(|e| n(&e["value"])).sum::<f64>()
    };
    json!({
        "type": "stats", "id": id, "first": !has_pre,
        "cpu": (cpu * 1000.0).round() / 1000.0, "cpus": cpus,
        "mem": mem.max(0.0), "limit": n(&s["memory_stats"]["limit"]),
        "rx": n(&s["networks"]["eth0"]["rx_bytes"]), "tx": n(&s["networks"]["eth0"]["tx_bytes"]),
        "read": io("read"), "write": io("write"),
        "pids": n(&s["pids_stats"]["current"]),
    })
}

pub fn stop_stats() {
    STATS_GEN.fetch_add(1, Ordering::SeqCst);
    if let Some(s) = STATS.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = s.shutdown(std::net::Shutdown::Both);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PidState {
    Pending,
    Known(u32),
    Unknown,
}

struct CtermSession {
    seq: u64,
    cancelled: Arc<AtomicBool>,
    container: String,
    token: String,
    eff_user: Option<String>,
    exec_id: Option<String>,
    pid_state: PidState,
    input: Option<mpsc::Sender<Vec<u8>>>,
    pending_input: Vec<Vec<u8>>,
    pending_bytes: usize,
    stream: Option<UnixStream>,
    size: (u16, u16),
    applied_size: (u16, u16),
    resizing: bool,
}

static CTERM_SESSIONS: Mutex<Option<HashMap<String, CtermSession>>> = Mutex::new(None);
static CTERM_SEQ: AtomicU64 = AtomicU64::new(0);
const CTERM_PENDING_MAX: usize = 64 * 1024;

fn with_cterm<R>(f: impl FnOnce(&mut HashMap<String, CtermSession>) -> R) -> R {
    f(CTERM_SESSIONS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new))
}

fn cterm_data(id: &str, bytes: &[u8]) -> String {
    json!({"type": "cterm", "ev": "data", "id": id, "b64": termwire::b64(bytes)}).to_string()
}

fn cterm_exit(id: &str, code: Option<i32>, error: Option<&str>) -> String {
    json!({"type": "cterm", "ev": "exit", "id": id, "code": code, "error": error}).to_string()
}

fn cterm_shell_cmd(login: bool) -> &'static [&'static str] {
    if login {
        &["sh", "-c", "printf '\\036KIRI_PID=%d\\037' \"$$\"; exec $(command -v bash || command -v sh) -l"]
    } else {
        &["sh", "-c", "printf '\\036KIRI_PID=%d\\037' \"$$\"; exec $(command -v bash || command -v sh)"]
    }
}

/// Strips the invisible `\x1eKIRI_PID=<digits>\x1f` marker emitted before `exec`
/// replaces `sh` with the interactive shell, even if split across reads or
/// preceded by echoed early input within the initial scan window.
struct PidPrefixParser {
    buf: Vec<u8>,
    scanned: usize,
    done: bool,
}

impl PidPrefixParser {
    const PREFIX: &'static [u8] = b"\x1eKIRI_PID=";
    const MAX_SCAN: usize = 256;

    fn new() -> Self {
        Self { buf: Vec::new(), scanned: 0, done: false }
    }

    fn finish(&mut self) -> Vec<u8> {
        self.done = true;
        std::mem::take(&mut self.buf)
    }

    fn feed(&mut self, chunk: &[u8]) -> (Option<u32>, Vec<u8>) {
        if self.done {
            return (None, chunk.to_vec());
        }
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        loop {
            let Some(pos) = self.buf.iter().position(|&b| b == 0x1e) else {
                self.scanned += self.buf.len();
                out.extend(self.buf.drain(..));
                if self.scanned >= Self::MAX_SCAN {
                    self.done = true;
                }
                return (None, out);
            };
            if pos > 0 {
                self.scanned += pos;
                out.extend(self.buf.drain(..pos));
                if self.scanned >= Self::MAX_SCAN {
                    self.done = true;
                    out.extend(self.buf.drain(..));
                    return (None, out);
                }
            }
            let check_len = self.buf.len().min(Self::PREFIX.len());
            if self.buf[..check_len] != Self::PREFIX[..check_len] {
                self.scanned += 1;
                out.push(self.buf.remove(0));
                if self.scanned >= Self::MAX_SCAN {
                    self.done = true;
                    out.extend(self.buf.drain(..));
                    return (None, out);
                }
                continue;
            }
            if self.buf.len() <= Self::PREFIX.len() {
                return (None, out);
            }
            if let Some(end) = self.buf[Self::PREFIX.len()..].iter().position(|&b| b == 0x1f) {
                let digits = &self.buf[Self::PREFIX.len()..Self::PREFIX.len() + end];
                if !digits.is_empty() && digits.iter().all(u8::is_ascii_digit) {
                    let pid = std::str::from_utf8(digits)
                        .ok()
                        .and_then(|s| s.parse::<u32>().ok())
                        .filter(|&p| p > 1);
                    self.buf.drain(..Self::PREFIX.len() + end + 1);
                    out.extend(self.buf.drain(..));
                    self.done = true;
                    return (pid, out);
                }
                self.scanned += 1;
                out.push(self.buf.remove(0));
                if self.scanned >= Self::MAX_SCAN {
                    self.done = true;
                    out.extend(self.buf.drain(..));
                    return (None, out);
                }
                continue;
            }
            if self.buf.len() > 32 || !self.buf[Self::PREFIX.len()..].iter().all(u8::is_ascii_digit) {
                self.scanned += 1;
                out.push(self.buf.remove(0));
                if self.scanned >= Self::MAX_SCAN {
                    self.done = true;
                    out.extend(self.buf.drain(..));
                    return (None, out);
                }
                continue;
            }
            return (None, out);
        }
    }
}

fn cterm_env(user: Option<&str>, home: Option<&str>, token: &str) -> Vec<String> {
    let mut env = vec!["TERM=xterm-256color".to_owned(), "COLORTERM=truecolor".to_owned()];
    if !token.is_empty() {
        env.push(format!("KIRI_CTERM_SID={token}"));
    }
    if let Some(h) = home.filter(|s| !s.is_empty()) {
        env.push(format!("HOME={h}"));
    }
    if let Some(u) = user.filter(|s| !s.is_empty()) {
        env.push(format!("USER={u}"));
        env.push(format!("LOGNAME={u}"));
    }
    env
}

fn reap_cterm_exec(container: String, exec_id: String, pid: u32, eff_user: Option<String>) {
    if pid <= 1 {
        return;
    }
    spawn("kiri-cterm-reap", move || {
        if !client::exec_running(&exec_id) {
            return;
        }
        client::exec_signal_pid(&container, pid, "HUP", eff_user.as_deref());
        std::thread::sleep(Duration::from_millis(200));
        if client::exec_running(&exec_id) {
            client::exec_signal_pid(&container, pid, "KILL", eff_user.as_deref());
        }
    });
}

fn reap_cterm_exec_by_token(container: String, exec_id: String, token: String, eff_user: Option<String>) {
    if token.is_empty() {
        return;
    }
    spawn("kiri-cterm-reap", move || {
        if !client::exec_running(&exec_id) {
            return;
        }
        client::exec_signal_token(&container, &token, "HUP", eff_user.as_deref());
        std::thread::sleep(Duration::from_millis(200));
        if client::exec_running(&exec_id) {
            client::exec_signal_token(&container, &token, "KILL", eff_user.as_deref());
        }
    });
}

fn cancel_cterm(mut s: CtermSession) {
    s.cancelled.store(true, Ordering::SeqCst);
    drop(s.input.take());
    match (s.exec_id.take(), s.pid_state) {
        (Some(exec_id), PidState::Known(pid)) => {
            if let Some(stream) = s.stream.take() {
                let _ = stream.shutdown(Shutdown::Both);
            }
            reap_cterm_exec(s.container, exec_id, pid, s.eff_user);
        }
        (Some(exec_id), PidState::Unknown) => {
            if let Some(stream) = s.stream.take() {
                let _ = stream.shutdown(Shutdown::Both);
            }
            reap_cterm_exec_by_token(s.container, exec_id, s.token, s.eff_user);
        }
        (None, _) => {
            if let Some(stream) = s.stream.take() {
                let _ = stream.shutdown(Shutdown::Both);
            }
        }
        (Some(_), PidState::Pending) => {
            // Leave `stream` open so the open/reader thread can finish
            // receiving the PID marker (bounded), reap the shell, and shut
            // down the stream itself.
        }
    }
}

fn stream_readable(fd: i32, timeout_ms: i32) -> bool {
    let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    // SAFETY: polling one valid socket descriptor held open by the reader thread.
    unsafe { libc::poll(&mut pfd, 1, timeout_ms) > 0 && (pfd.revents & (libc::POLLIN | libc::POLLHUP)) != 0 }
}

fn schedule_cterm_resize(id: String) {
    let first = with_cterm(|m| {
        let s = m.get_mut(&id)?;
        if s.resizing || s.size == s.applied_size || s.input.is_none() {
            return None;
        }
        let exec_id = s.exec_id.clone()?;
        let size = s.size;
        s.resizing = true;
        s.applied_size = size;
        Some((s.seq, exec_id, size))
    });
    let Some((seq, exec_id, mut size)) = first else { return };
    spawn("kiri-cterm-resize", move || {
        loop {
            let _ = client::exec_resize(&exec_id, size.0, size.1);
            let next = with_cterm(|m| {
                let Some(s) = m.get_mut(&id) else { return None };
                if s.seq != seq || s.size == s.applied_size {
                    if s.seq == seq {
                        s.resizing = false;
                    }
                    return None;
                }
                let next_size = s.size;
                s.applied_size = next_size;
                Some(next_size)
            });
            match next {
                Some(s) => size = s,
                None => break,
            }
        }
    });
}

fn resolve_exec_identity(id: &str, user: Option<&str>, uid: Option<u32>, home: Option<&str>) -> io::Result<(Option<String>, Option<String>)> {
    if user.is_none() && uid.is_none() {
        return Ok((None, home.map(str::to_owned)));
    }
    let req_user = user.unwrap_or("");
    let req_uid = uid.map(|u| u.to_string()).unwrap_or_default();
    let req_home = home.unwrap_or("");
    let probe = r#"u="$1"; uid="$2"; h="$3"
matched_by_name=0
line=""
if [ -n "$u" ]; then
  line=$(getent passwd "$u" 2>/dev/null || true)
  [ -n "$line" ] && matched_by_name=1
fi
if [ -z "$line" ] && [ -n "$uid" ]; then
  line=$(getent passwd "$uid" 2>/dev/null || true)
fi
[ -n "$line" ] || exit 1
nu=$(printf '%s' "$line" | cut -d: -f1)
nh=$(printf '%s' "$line" | cut -d: -f6)
if [ "$matched_by_name" = "1" ] && [ -n "$h" ] && [ -d "$h" ]; then
  fh="$h"
elif [ -n "$nh" ] && [ -d "$nh" ]; then
  fh="$nh"
elif [ -n "$h" ] && [ -d "$h" ]; then
  fh="$h"
else
  fh="/"
fi
printf '%s\n%s\n' "$nu" "$fh""#;
    let (code, out) = client::exec(id, &["sh", "-c", probe, "--", req_user, &req_uid, req_home])?;
    if code != 0 {
        return Err(io::Error::other(format!("could not find user {} in machine", if !req_user.is_empty() { req_user } else { &req_uid })));
    }
    let mut lines = out.lines().map(str::trim).filter(|s| !s.is_empty());
    match (lines.next(), lines.next()) {
        (Some(nu), Some(fh)) => Ok((Some(nu.to_owned()), Some(fh.to_owned()))),
        _ => Err(io::Error::other("could not resolve machine user identity")),
    }
}

/// Interactive PTY terminal sessions for container and machine detail tabs.
pub fn cterm_handle(action: &str, id: &str, value: &Value) {
    match action {
        "open" if termwire::valid_id(id) => {
            let Some(container) = value["container"].as_str().filter(|s| !s.is_empty()).map(str::to_owned) else {
                emit(cterm_exit(id, None, Some("missing container id")));
                return;
            };
            if let Err(e) = client::valid_api_id(&container) {
                emit(cterm_exit(id, None, Some(&e.to_string())));
                return;
            }
            let (cols, rows) = termwire::size(value);
            let login = value["login"].as_bool().unwrap_or(false);
            let user = value["user"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
            let uid = value["uid"].as_u64().and_then(|u| u32::try_from(u).ok());
            let home = value["home"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
            let seq = CTERM_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
            let token = format!("{}-{seq}", std::process::id());
            let cancelled = Arc::new(AtomicBool::new(false));
            let prev = with_cterm(|m| {
                let prev = m.insert(
                    id.to_owned(),
                    CtermSession {
                        seq,
                        cancelled: cancelled.clone(),
                        container: container.clone(),
                        token: token.clone(),
                        eff_user: None,
                        exec_id: None,
                        pid_state: PidState::Pending,
                        input: None,
                        pending_input: Vec::new(),
                        pending_bytes: 0,
                        stream: None,
                        size: (cols, rows),
                        applied_size: (cols, rows),
                        resizing: false,
                    },
                );
                if let Some(ref p) = prev {
                    p.cancelled.store(true, Ordering::SeqCst);
                }
                prev
            });
            if let Some(p) = prev {
                cancel_cterm(p);
            }
            let sid = id.to_owned();
            spawn("kiri-cterm-open", move || {
                let fail = |msg: String| {
                    let mine = with_cterm(|m| {
                        let mine = m.get(&sid).is_some_and(|s| s.seq == seq);
                        if mine {
                            m.remove(&sid);
                        }
                        mine
                    });
                    if mine && !cancelled.load(Ordering::SeqCst) {
                        emit(cterm_exit(&sid, None, Some(&msg)));
                    }
                };
                if cancelled.load(Ordering::SeqCst) {
                    return;
                }
                let (eff_user, eff_home) = match resolve_exec_identity(&container, user.as_deref(), uid, home.as_deref()) {
                    Ok(pair) => pair,
                    Err(e) => return fail(e.to_string()),
                };
                if cancelled.load(Ordering::SeqCst) {
                    return;
                }
                let env = cterm_env(eff_user.as_deref(), eff_home.as_deref(), &token);
                let cmd = cterm_shell_cmd(login);
                let sid_conn = sid.clone();
                let eff_user_conn = eff_user.clone();
                let mut registered_exec_id: Option<String> = None;
                let exec = match client::exec_interactive(&container, cmd, eff_user.as_deref(), eff_home.as_deref(), &env, cols, rows, &cancelled, |exec_id, handle| {
                    let ok = with_cterm(|m| {
                        let Some(s) = m.get_mut(&sid_conn) else { return false };
                        if s.seq != seq || s.cancelled.load(Ordering::SeqCst) {
                            return false;
                        }
                        s.exec_id = Some(exec_id.to_owned());
                        s.eff_user = eff_user_conn;
                        s.stream = Some(handle);
                        true
                    });
                    if ok {
                        registered_exec_id = Some(exec_id.to_owned());
                    }
                    ok
                }) {
                    Ok(e) => e,
                    Err(e) => {
                        if cancelled.load(Ordering::SeqCst)
                            && let Some(exec_id) = registered_exec_id
                        {
                            reap_cterm_exec_by_token(container, exec_id, token, eff_user);
                        }
                        return fail(e.to_string());
                    }
                };
                let (exec_id, initial, mut reader, mut writer) = exec.split();
                let mut pid_parser = PidPrefixParser::new();
                let (mut parsed_pid, first_out) = pid_parser.feed(&initial);
                let (in_tx, in_rx) = mpsc::channel::<Vec<u8>>();
                let attached = with_cterm(|m| {
                    let Some(s) = m.get_mut(&sid) else { return None };
                    if s.seq != seq || s.cancelled.load(Ordering::SeqCst) {
                        return None;
                    }
                    if pid_parser.done {
                        s.pid_state = parsed_pid.map_or(PidState::Unknown, PidState::Known);
                    }
                    // Drain queued keystrokes BEFORE publishing `s.input` so live input cannot overtake them.
                    for bytes in std::mem::take(&mut s.pending_input) {
                        let _ = in_tx.send(bytes);
                    }
                    s.pending_bytes = 0;
                    s.input = Some(in_tx);
                    let needs_resize = s.size != s.applied_size;
                    Some(needs_resize)
                });
                let Some(needs_resize) = attached else {
                    // Closed while opening: wait briefly for the shell PID marker so we do not leave an abandoned shell.
                    if parsed_pid.is_none() && !pid_parser.done {
                        let wait = if pid_parser.scanned > 0 { Duration::from_millis(300) } else { Duration::from_secs(2) };
                        let deadline = Instant::now() + wait;
                        let mut tmp = [0u8; 64];
                        while !pid_parser.done {
                            let rem = deadline.saturating_duration_since(Instant::now());
                            if rem.is_zero() {
                                break;
                            }
                            let ms = rem.min(Duration::from_millis(50)).as_millis().max(1) as i32;
                            if !stream_readable(reader.as_raw_fd(), ms) {
                                continue;
                            }
                            match reader.read(&mut tmp) {
                                Ok(0) => break,
                                Ok(n) => {
                                    let (p, _) = pid_parser.feed(&tmp[..n]);
                                    if p.is_some() {
                                        parsed_pid = p;
                                        break;
                                    }
                                }
                                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                                Err(_) => break,
                            }
                        }
                    }
                    let _ = writer.shutdown(Shutdown::Both);
                    drop(reader);
                    drop(writer);
                    if let Some(pid) = parsed_pid {
                        reap_cterm_exec(container, exec_id, pid, eff_user);
                    } else {
                        reap_cterm_exec_by_token(container, exec_id, token, eff_user);
                    }
                    return;
                };
                if needs_resize {
                    schedule_cterm_resize(sid.clone());
                }
                spawn("kiri-cterm-in", move || {
                    while let Ok(bytes) = in_rx.recv() {
                        if writer.write_all(&bytes).is_err() {
                            break;
                        }
                    }
                });
                spawn("kiri-cterm-out", move || {
                    let mut parser_settled = pid_parser.done;
                    let attach_deadline = Instant::now() + Duration::from_secs(2);
                    let mut cancel_deadline: Option<Instant> = None;
                    let finish_pid_parse = |pid: Option<u32>| -> bool {
                        let still_live = with_cterm(|m| {
                            let Some(s) = m.get_mut(&sid) else { return false };
                            if s.seq != seq || s.cancelled.load(Ordering::SeqCst) {
                                return false;
                            }
                            s.pid_state = pid.map_or(PidState::Unknown, PidState::Known);
                            true
                        });
                        if !still_live {
                            match pid {
                                Some(p) => reap_cterm_exec(container.clone(), exec_id.clone(), p, eff_user.clone()),
                                None => reap_cterm_exec_by_token(container.clone(), exec_id.clone(), token.clone(), eff_user.clone()),
                            }
                            return true;
                        }
                        false
                    };
                    if !first_out.is_empty() && !cancelled.load(Ordering::SeqCst) {
                        emit(cterm_data(&sid, &first_out));
                    }
                    let mut buf = vec![0u8; 64 * 1024];
                    'read: loop {
                        let mut filled = if !pid_parser.done {
                            if cancelled.load(Ordering::SeqCst) {
                                let d = *cancel_deadline.get_or_insert_with(|| {
                                    let wait = if pid_parser.scanned > 0 {
                                        Duration::from_millis(300)
                                    } else {
                                        Duration::from_secs(2)
                                    };
                                    Instant::now() + wait
                                });
                                if Instant::now() >= d {
                                    break;
                                }
                            } else if Instant::now() >= attach_deadline {
                                let rem = pid_parser.finish();
                                if !rem.is_empty() && !cancelled.load(Ordering::SeqCst) {
                                    emit(cterm_data(&sid, &rem));
                                }
                                parser_settled = true;
                                if finish_pid_parse(None) {
                                    break;
                                }
                                continue;
                            }
                            if !stream_readable(reader.as_raw_fd(), 50) {
                                continue;
                            }
                            match reader.read(&mut buf) {
                                Ok(0) => break,
                                Ok(n) => n,
                                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                                Err(_) => break,
                            }
                        } else {
                            if cancelled.load(Ordering::SeqCst) {
                                break;
                            }
                            match reader.read(&mut buf) {
                                Ok(0) => break,
                                Ok(n) => n,
                                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                                Err(_) => break,
                            }
                        };
                        if filled >= 512 && pid_parser.done {
                            let deadline = Instant::now() + Duration::from_millis(3);
                            while filled < buf.len() {
                                if deadline.saturating_duration_since(Instant::now()).is_zero()
                                    || !stream_readable(reader.as_raw_fd(), 1)
                                {
                                    break;
                                }
                                match reader.read(&mut buf[filled..]) {
                                    Ok(0) => {
                                        if !cancelled.load(Ordering::SeqCst) {
                                            emit(cterm_data(&sid, &buf[..filled]));
                                        }
                                        break 'read;
                                    }
                                    Ok(n) => filled += n,
                                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                                    Err(_) => {
                                        if !cancelled.load(Ordering::SeqCst) {
                                            emit(cterm_data(&sid, &buf[..filled]));
                                        }
                                        break 'read;
                                    }
                                }
                            }
                        }
                        if !pid_parser.done {
                            let (pid, out) = pid_parser.feed(&buf[..filled]);
                            if pid_parser.done {
                                parser_settled = true;
                                if finish_pid_parse(pid) {
                                    break;
                                }
                            }
                            if cancelled.load(Ordering::SeqCst) {
                                if pid_parser.done {
                                    break;
                                }
                                continue;
                            }
                            if !out.is_empty() {
                                emit(cterm_data(&sid, &out));
                            }
                            continue;
                        }
                        if cancelled.load(Ordering::SeqCst) {
                            break;
                        }
                        emit(cterm_data(&sid, &buf[..filled]));
                    }
                    let _ = reader.shutdown(Shutdown::Both);
                    drop(reader);
                    let mine = with_cterm(|m| {
                        let mine = m.get(&sid).is_some_and(|s| s.seq == seq);
                        if mine {
                            m.remove(&sid);
                        }
                        mine
                    });
                    if cancelled.load(Ordering::SeqCst) {
                        if !parser_settled {
                            reap_cterm_exec_by_token(container, exec_id, token, eff_user);
                        }
                    } else if mine {
                        let code = client::exec_exit_code(&exec_id);
                        emit(cterm_exit(&sid, code, None));
                    }
                });
            });
        }
        "input" => {
            if let Some(bytes) = value.as_str().and_then(termwire::unb64) {
                if bytes.is_empty() {
                    return;
                }
                with_cterm(|m| {
                    if let Some(s) = m.get_mut(id) {
                        if let Some(ref tx) = s.input {
                            let _ = tx.send(bytes);
                        } else if s.pending_bytes + bytes.len() <= CTERM_PENDING_MAX {
                            s.pending_bytes += bytes.len();
                            s.pending_input.push(bytes);
                        }
                    }
                });
            }
        }
        "resize" => {
            let (cols, rows) = termwire::size(value);
            let ready = with_cterm(|m| {
                let s = m.get_mut(id)?;
                s.size = (cols, rows);
                Some(s.input.is_some())
            });
            if ready == Some(true) {
                schedule_cterm_resize(id.to_owned());
            }
        }
        "close" => {
            if let Some(s) = with_cterm(|m| {
                let s = m.remove(id);
                if let Some(ref s) = s {
                    s.cancelled.store(true, Ordering::SeqCst);
                }
                s
            }) {
                cancel_cterm(s);
            }
        }
        "closeall" => cterm_close_all(),
        _ => {}
    }
}

/// Ends every interactive container/machine terminal stream (page reload or window close).
pub fn cterm_close_all() {
    for (_, s) in with_cterm(|m| {
        for s in m.values() {
            s.cancelled.store(true, Ordering::SeqCst);
        }
        std::mem::take(m)
    }) {
        cancel_cterm(s);
    }
}

/// A full interactive shell in a terminal window (Terminal.app on the Mac), through the docker CLI.
pub fn terminal(name: &str) -> io::Result<()> {
    if !name.bytes().all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b)) {
        return Err(io::Error::other("not a container name"));
    }
    let docker = client::docker_cli().ok_or_else(|| io::Error::other("no docker CLI found"))?;
    let line = format!("'{}' --context kiri exec -it {name} sh -c 'exec $(command -v bash || command -v sh)'", docker.display());
    // A .command file Terminal opens, rather than scripting Terminal, which
    // would make macOS ask for permission to control it. It removes itself.
    let dir = super::state_dir().ok_or_else(|| io::Error::other("HOME is not set"))?.join("run");
    std::fs::create_dir_all(&dir)?;
    let file = dir.join(format!("shell-{name}.command"));
    std::fs::write(&file, format!("#!/bin/sh\nrm -f \"$0\"\nexec {line}\n"))?;
    std::fs::set_permissions(&file, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    #[cfg(target_os = "macos")]
    std::process::Command::new("/usr/bin/open").args(["-a", "Terminal"]).arg(&file).spawn()?;
    #[cfg(target_os = "linux")]
    linux_terminal(&file)?;
    Ok(())
}

/// A full interactive login shell in a terminal window for a Kiri machine,
/// running `kiri machine shell <name>`. Uses O_CREAT|O_EXCL with a unique
/// filename and mode 0700 so symlinks are rejected and concurrent launches never collide.
pub fn machine_terminal(name: &str) -> io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if name.is_empty() || name.starts_with('-') || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return Err(io::Error::other("not a machine name"));
    }
    let exe = std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("kiri"));
    let exe_escaped = exe.display().to_string().replace('\'', "'\\''");
    let line = format!("'{exe_escaped}' machine shell {name}");
    let dir = super::state_dir().ok_or_else(|| io::Error::other("HOME is not set"))?.join("run");
    std::fs::create_dir_all(&dir)?;
    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let file = dir.join(format!("machine-{name}-{}-{seq}.command", std::process::id()));
    let mut fh = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o700).open(&file)?;
    if let Err(e) = fh.write_all(format!("#!/bin/sh\nrm -f \"$0\"\nexec {line}\n").as_bytes()) {
        drop(fh);
        let _ = std::fs::remove_file(&file);
        return Err(e);
    }
    drop(fh);
    #[cfg(target_os = "macos")]
    let launched = std::process::Command::new("/usr/bin/open").args(["-a", "Terminal"]).arg(&file).spawn().map(|_| ());
    #[cfg(target_os = "linux")]
    let launched = linux_terminal(&file);
    if let Err(e) = launched {
        let _ = std::fs::remove_file(&file);
        return Err(e);
    }
    Ok(())
}

/// The first terminal app found runs the script: Debian's chosen one, then
/// GNOME's (Ptyxis, then the older GNOME Terminal), KDE's and xterm.
#[cfg(target_os = "linux")]
fn linux_terminal(file: &std::path::Path) -> io::Result<()> {
    let tries: [(&str, &[&str]); 5] = [("x-terminal-emulator", &["-e"]), ("ptyxis", &["--new-window", "--"]), ("gnome-terminal", &["--"]), ("konsole", &["-e"]), ("xterm", &["-e"])];
    for (app, args) in tries {
        let mut cmd = std::process::Command::new(app);
        cmd.args(args).arg(file);
        crate::fontconfig::restore_user_env(&mut cmd);
        match cmd.spawn() {
            Ok(_) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        }
    }
    let _ = std::fs::remove_file(file);
    Err(io::Error::other("no terminal app found"))
}

/// The container's root on the Mac (the Finder view), and `path` inside it.
/// Only plain components are allowed, so nothing outside the container is read.
/// `host_path`, once the engine's files are really at `~/Kiri`. On the Mac
/// they are there only while the engine's Finder mount is: it is skipped
/// when the folder already holds the person's own files, and those must
/// never be listed as the container's.
#[cfg_attr(target_os = "linux", allow(dead_code))]
fn shown_path(name: &str, path: &str) -> io::Result<PathBuf> {
    #[cfg(target_os = "macos")]
    if !crate::daemon::nfs::is_mounted() {
        let dir = crate::daemon::nfs::mount_point().map_or_else(|_| "~/Kiri".into(), |d| d.display().to_string());
        return Err(io::Error::other(format!("Container files show through {dir}, and the engine has nothing mounted there now. If {dir} has your own files in it, Kiri leaves them alone: move them and restart the engine.")));
    }
    host_path(name, path)
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
fn host_path(name: &str, path: &str) -> io::Result<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| io::Error::other("HOME is not set"))?;
    let root = home.join(crate::flavor::APP.get()).join(name);
    if name.is_empty() || name.contains('/') || name.starts_with('.') {
        return Err(io::Error::other("not a container name"));
    }
    let rel = Path::new(path.trim_start_matches('/'));
    if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
        return Err(io::Error::other("not a path in the container"));
    }
    Ok(root.join(rel))
}

pub fn files(name: String, path: String) {
    spawn("kiri-files", move || {
        let event = match list(&name, &path) {
            Ok(entries) => json!({"type": "files", "name": name, "path": path, "entries": entries}),
            Err(e) => json!({"type": "files", "name": name, "path": path, "entries": [], "error": e.to_string()}),
        };
        emit(event.to_string());
    });
}

/// The folder's entries. On a Linux host a container's files are not under
/// `~/Kiri` (that is the Mac's Finder mount): the engine is asked (#1346).
fn list(name: &str, path: &str) -> io::Result<Vec<Value>> {
    #[cfg(target_os = "linux")]
    return super::containerfiles::list(name, path);
    #[cfg(not(target_os = "linux"))]
    list_shown(name, path)
}

#[cfg(not(target_os = "linux"))]
fn list_shown(name: &str, path: &str) -> io::Result<Vec<Value>> {
    let dir = shown_path(name, path)?;
    let mut entries: Vec<Value> = Vec::new();
    for e in std::fs::read_dir(&dir)?.flatten() {
        let link = e.file_type().is_ok_and(|t| t.is_symlink());
        let meta = std::fs::metadata(e.path()).or_else(|_| e.metadata());
        let (is_dir, size, mtime) = meta.map_or((false, 0, 0), |m| {
            (m.is_dir(), m.len(), m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs()))
        });
        entries.push(json!({"name": e.file_name().to_string_lossy(), "dir": is_dir, "size": size, "mtime": mtime, "link": link}));
    }
    entries.sort_by(|a, b| (b["dir"].as_bool(), a["name"].as_str()).cmp(&(a["dir"].as_bool(), b["name"].as_str())));
    Ok(entries)
}

pub fn preview(name: String, path: String) {
    spawn("kiri-preview", move || {
        let event = match read_text(&name, &path) {
            Ok(Some(text)) => json!({"type": "preview", "name": name, "path": path, "text": text}),
            Ok(None) => json!({"type": "preview", "name": name, "path": path, "binary": true}),
            Err(e) => json!({"type": "preview", "name": name, "path": path, "error": e.to_string()}),
        };
        emit(event.to_string());
    });
}

/// The file's text, or `None` when it is binary or too large to show.
fn read_text(name: &str, path: &str) -> io::Result<Option<String>> {
    #[cfg(target_os = "linux")]
    return super::containerfiles::read_text(name, path, PREVIEW_MAX);
    #[cfg(not(target_os = "linux"))]
    read_shown(name, path)
}

#[cfg(not(target_os = "linux"))]
fn read_shown(name: &str, path: &str) -> io::Result<Option<String>> {
    let file = shown_path(name, path)?;
    if std::fs::metadata(&file)?.len() > PREVIEW_MAX {
        return Ok(None);
    }
    let bytes = std::fs::read(&file)?;
    Ok(String::from_utf8(bytes).ok().filter(|t| !t.contains('\0')))
}

/// Copies a file out of the container into ~/Downloads (keeping one already
/// there: `name 2.ext`), then shows it.
pub fn download(name: &str, path: &str) -> io::Result<PathBuf> {
    #[cfg(target_os = "linux")]
    {
        let home = std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| io::Error::other("HOME is not set"))?;
        super::containerfiles::download(name, path, &home.join("Downloads"))
    }
    #[cfg(not(target_os = "linux"))]
    download_shown(name, path)
}

#[cfg(not(target_os = "linux"))]
fn download_shown(name: &str, path: &str) -> io::Result<PathBuf> {
    let from = shown_path(name, path)?;
    let file = from.file_name().ok_or_else(|| io::Error::other("not a file"))?.to_owned();
    let downloads = std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| io::Error::other("HOME is not set"))?.join("Downloads");
    let mut to = downloads.join(&file);
    let (stem, ext) = (Path::new(&file).file_stem().unwrap_or_default().to_string_lossy().into_owned(), Path::new(&file).extension().map(|e| format!(".{}", e.to_string_lossy())));
    let mut n = 2;
    while to.exists() {
        to = downloads.join(format!("{stem} {n}{}", ext.as_deref().unwrap_or("")));
        n += 1;
    }
    std::fs::copy(&from, &to)?;
    Ok(to)
}

/// Shows the file or folder in Finder.
pub fn reveal(name: &str, path: &str) -> io::Result<()> {
    // No folder on a Linux host holds them; the page offers Save to Downloads.
    #[cfg(target_os = "linux")]
    {
        let _ = (name, path);
        Err(io::Error::other("a container's files are not in a folder on this computer: use Save to Downloads"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let p = shown_path(name, path)?;
        super::reveal(&p);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    /// Against a running daemon with a running `myapp` nginx container:
    /// `KIRI_LIVE=1 cargo test -p kiri live_container_page -- --nocapture`.
    #[test]
    fn live_container_page() {
        if std::env::var_os("KIRI_LIVE").is_none() {
            return;
        }
        let mut s = crate::client::Stream::open("/containers/myapp/logs?follow=1&stdout=1&stderr=1").unwrap();
        let first = s.next().unwrap();
        assert!(first.len() > 8 && (first[0] == 1 || first[0] == 2), "framed output: {first:?}");
        s.closer().unwrap().shutdown(std::net::Shutdown::Both).unwrap();
        // What was already buffered may still come out, then it ends.
        assert!((0..10_000).any(|_| s.next().is_none()), "closer ends the stream");
        let etc = super::list("myapp", "/etc").unwrap();
        assert!(etc.iter().any(|e| e["name"] == "nginx" && e["dir"] == true), "{etc:?}");
        let conf = super::read_text("myapp", "/etc/nginx/nginx.conf").unwrap().unwrap();
        assert!(conf.contains("worker_processes"));
        assert_eq!(super::read_text("myapp", "/bin/busybox").unwrap(), None, "binary is not previewed");
        let (code, out) = crate::client::exec("myapp", &["sh", "-c", "nginx -v 2>&1; exit 3"]).unwrap();
        assert_eq!((code, out.contains("nginx version")), (3, true), "{out}");
        // Two stats samples: the second has a CPU figure and sane memory.
        let mut st = crate::client::Stream::open("/containers/myapp/stats?stream=1").unwrap();
        let mut lines = Vec::new();
        let mut buf = Vec::new();
        while lines.len() < 2 {
            buf.extend_from_slice(&st.next().unwrap());
            while let Some(i) = buf.iter().position(|&b| b == b'\n') {
                lines.push(super::sample("myapp", &serde_json::from_slice(&buf.drain(..=i).collect::<Vec<_>>()).unwrap()));
            }
        }
        let (a, b) = (&lines[0], &lines[1]);
        assert_eq!((a["first"].as_bool(), b["first"].as_bool()), (Some(true), Some(false)));
        let (cpu, mem, limit, pids) = (b["cpu"].as_f64().unwrap(), b["mem"].as_f64().unwrap(), b["limit"].as_f64().unwrap(), b["pids"].as_f64().unwrap());
        assert!((0.0..=400.0).contains(&cpu), "cpu {cpu}");
        assert!(mem > 1e6 && mem < limit, "mem {mem} of {limit}");
        assert!(pids >= 2.0, "nginx has a master and workers: {pids}");
        eprintln!("stats: cpu {cpu}% mem {mem} of {limit}, pids {pids}");
    }

    /// The Files tab on a Linux host (#1346), against an engine with a
    /// running `lf-run` and a stopped `lf-stopped` alpine container that
    /// `tests/linux-files.sh` makes: `KIRI_LIVE_FILES=1`, with `HOME` a
    /// folder of the test's own (Downloads goes there).
    #[cfg(target_os = "linux")]
    #[test]
    fn live_linux_files_tab() {
        if std::env::var_os("KIRI_LIVE_FILES").is_none() {
            return;
        }
        let names = |v: &[serde_json::Value]| v.iter().map(|e| e["name"].as_str().unwrap_or_default().to_owned()).collect::<Vec<_>>();
        let root = super::list("lf-run", "/").unwrap();
        assert!(root.iter().any(|e| e["name"] == "etc" && e["dir"] == true), "{:?}", names(&root));
        let data = super::list("lf-run", "/data").unwrap();
        let entry = |n: &str| data.iter().find(|e| e["name"] == n).unwrap_or_else(|| panic!("{n} in {:?}", names(&data))).clone();
        assert_eq!((entry("hello.txt")["size"].as_u64(), entry("hello.txt")["dir"].as_bool()), (Some(3), Some(false)));
        assert_eq!(entry("big.bin")["size"].as_u64(), Some(1 << 20));
        assert_eq!((entry("sub")["dir"].as_bool(), entry("link")["link"].as_bool(), entry("link")["dir"].as_bool()), (Some(true), Some(true), Some(false)));
        assert_eq!((entry("with space|bar")["size"].as_u64(), entry(".hidden")["size"].as_u64()), (Some(2), Some(2)));
        assert!(entry("hello.txt")["mtime"].as_u64().unwrap() > 1_600_000_000);
        // Folders first, then names.
        assert_eq!(names(&data).first().map(String::as_str), Some("sub"));

        assert_eq!(super::read_text("lf-run", "/data/hello.txt").unwrap().as_deref(), Some("hi\n"));
        assert_eq!(super::read_text("lf-run", "/data/link").unwrap().as_deref(), Some("hi\n"), "a link previews what it names");
        assert_eq!(super::read_text("lf-run", "/data/sub/up").unwrap().as_deref(), Some("hi\n"), "a relative link with ..");
        let long = format!("/data/{}.txt", "l".repeat(150));
        assert_eq!(super::read_text("lf-run", &long).unwrap().as_deref(), Some("long\n"), "a name past tar's 100 bytes");
        assert_eq!(super::read_text("lf-run", "/data/big.bin").unwrap(), None, "too large to preview");
        assert_eq!(super::read_text("lf-run", "/bin/busybox").unwrap(), None, "binary is not previewed");
        assert!(super::read_text("lf-run", "/data/sub").is_err(), "a folder is no file");
        assert!(super::read_text("lf-run", "/data/missing").is_err());
        assert!(super::read_text("lf-run", "/data/../etc/hostname").is_err(), "no `..`");
        assert!(super::list("lf-run", "/data/../..").is_err(), "no `..`");

        let first = super::download("lf-run", "/data/hello.txt").unwrap();
        let second = super::download("lf-run", "/data/hello.txt").unwrap();
        let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
        assert_eq!((first.clone(), second.clone()), (home.join("Downloads/hello.txt"), home.join("Downloads/hello 2.txt")));
        assert_eq!((std::fs::read(&first).unwrap(), std::fs::read(&second).unwrap()), (b"hi\n".to_vec(), b"hi\n".to_vec()));
        let big = super::download("lf-run", "/data/big.bin").unwrap();
        assert_eq!(std::fs::metadata(&big).unwrap().len(), 1 << 20);
        assert_eq!(std::fs::read(super::download("lf-run", "/data/link").unwrap()).unwrap(), b"hi\n", "a link saves the file it names");

        // A stopped container: its files are read as `docker cp` reads them,
        // while listing a folder needs it running.
        assert!(super::read_text("lf-stopped", "/etc/alpine-release").unwrap().unwrap().starts_with('3'));
        let e = super::list("lf-stopped", "/").unwrap_err().to_string();
        assert!(e.contains("while it runs"), "{e}");
        eprintln!("linux files tab: {} entries in /data, downloads {} and {}", data.len(), first.display(), second.display());
    }

    #[test]
    fn keeps_paths_inside_the_container() {
        assert!(super::host_path("web", "/etc/nginx/nginx.conf").unwrap().ends_with("Kiri/web/etc/nginx/nginx.conf"));
        assert!(super::host_path("web", "").unwrap().ends_with("Kiri/web"));
        assert!(super::host_path("web", "/etc/../../other").is_err());
        assert!(super::host_path("../web", "/").is_err());
        assert!(super::host_path("", "/").is_err());
    }

    #[test]
    fn cterm_shell_and_env_match_container_and_machine_defaults() {
        assert_eq!(
            super::cterm_shell_cmd(false),
            &["sh", "-c", "printf '\\036KIRI_PID=%d\\037' \"$$\"; exec $(command -v bash || command -v sh)"]
        );
        assert_eq!(
            super::cterm_shell_cmd(true),
            &["sh", "-c", "printf '\\036KIRI_PID=%d\\037' \"$$\"; exec $(command -v bash || command -v sh) -l"]
        );
        assert_eq!(super::cterm_env(None, None, ""), vec!["TERM=xterm-256color", "COLORTERM=truecolor"]);
        assert_eq!(
            super::cterm_env(Some("alice"), Some("/Users/alice"), "12-3"),
            vec!["TERM=xterm-256color", "COLORTERM=truecolor", "KIRI_CTERM_SID=12-3", "HOME=/Users/alice", "USER=alice", "LOGNAME=alice"]
        );
    }

    static MOCK_SOCK_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn cterm_close_before_pid_marker_reaps_and_resize_waits_for_attach() {
        let _guard = MOCK_SOCK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use std::io::{Read, Write};
        use std::os::unix::net::UnixListener;
        use std::sync::{Arc, Mutex};
        use std::time::{Duration, Instant};

        let dir = std::env::temp_dir().join(format!("kiri-cterm-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("docker.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let _ = listener.set_nonblocking(true);

        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (start1_tx, start1_rx) = std::sync::mpsc::channel::<()>();
        let (release1_tx, release1_rx) = std::sync::mpsc::channel::<()>();
        let (upgraded2_tx, upgraded2_rx) = std::sync::mpsc::channel::<()>();
        let (release2_tx, release2_rx) = std::sync::mpsc::channel::<()>();
        let (reaped_tx, reaped_rx) = std::sync::mpsc::channel::<String>();

        let seen_s = seen.clone();
        let stop_s = stop.clone();
        let server = std::thread::spawn(move || {
            let mut exec_n = 0u32;
            let mut start1_tx = Some(start1_tx);
            let mut release1_rx = Some(release1_rx);
            let mut upgraded2_tx = Some(upgraded2_tx);
            let mut release2_rx = Some(release2_rx);
            let mut reaped = false;
            while !stop_s.load(std::sync::atomic::Ordering::SeqCst) {
                let mut stream = match listener.accept() {
                    Ok((s, _)) => s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(_) => break,
                };
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = Vec::new();
                let mut tmp = [0u8; 1024];
                loop {
                    let Ok(n) = stream.read(&mut tmp) else { break };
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
                let req = String::from_utf8_lossy(&buf).into_owned();
                let first = req.lines().next().unwrap_or_default().to_owned();
                seen_s.lock().unwrap().push(first.clone());
                if first.starts_with("POST /containers/c1/exec ") {
                    exec_n += 1;
                    let eid = format!("e{exec_n}");
                    if req.contains("kill -HUP") && !reaped {
                        reaped = true;
                        let _ = reaped_tx.send(req.clone());
                    }
                    let body = format!(r#"{{"Id":"{eid}"}}"#);
                    let _ = write!(stream, "HTTP/1.1 201 Created\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                } else if first.starts_with("POST /exec/e1/start ") {
                    // Case 1: pause before 101 so client sends a resize during handshake.
                    if let Some(tx) = start1_tx.take() {
                        let _ = tx.send(());
                    }
                    if let Some(rx) = release1_rx.take() {
                        let _ = rx.recv_timeout(Duration::from_secs(2));
                    }
                    let _ = stream.write_all(b"HTTP/1.1 101 UPGRADED\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n\x1eKIRI_PID=77\x1f$ ");
                    let _ = stream.flush();
                    let hold = stream;
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(500));
                        drop(hold);
                    });
                } else if first.starts_with("POST /exec/e2/start ") {
                    // Case 2: send HTTP 101 immediately, withhold PID marker until client closes!
                    let _ = stream.write_all(b"HTTP/1.1 101 UPGRADED\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n");
                    let _ = stream.flush();
                    if let Some(tx) = upgraded2_tx.take() {
                        let _ = tx.send(());
                    }
                    let rx = release2_rx.take();
                    std::thread::spawn(move || {
                        if let Some(rx) = rx {
                            let _ = rx.recv_timeout(Duration::from_secs(2));
                        }
                        let _ = stream.write_all(b"\x1eKIRI_PID=88\x1f$ ");
                        let _ = stream.flush();
                        std::thread::sleep(Duration::from_millis(300));
                    });
                } else if first.starts_with("POST /exec/") && first.contains("/resize?") {
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
                } else if first.starts_with("GET /exec/e2/json ") {
                    let body = if reaped { r#"{"Running":false,"ExitCode":129}"# } else { r#"{"Running":true,"ExitCode":0}"# };
                    let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                } else if first.starts_with("GET /exec/") && first.ends_with("/json HTTP/1.1") {
                    let body = r#"{"Running":false,"ExitCode":0}"#;
                    let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                } else if first.starts_with("POST /exec/") && first.contains("/start ") {
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
                } else {
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
                }
            }
        });

        crate::client::set_test_socket(Some(sock.clone()));

        // 1. Resize arriving during the /exec/e1/start handshake must wait for HTTP 101,
        //    then replay after attach.
        super::cterm_handle("open", "t1", &serde_json::json!({"container": "c1", "cols": 80, "rows": 24}));
        start1_rx.recv_timeout(Duration::from_secs(2)).expect("e1 start did not arrive");
        super::cterm_handle("resize", "t1", &serde_json::json!({"cols": 132, "rows": 41}));
        std::thread::sleep(Duration::from_millis(40));
        assert!(
            !seen.lock().unwrap().iter().any(|l| l.contains("/exec/e1/resize")),
            "resize must not fire before HTTP 101: {:?}",
            *seen.lock().unwrap()
        );
        let _ = release1_tx.send(());
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if seen.lock().unwrap().iter().any(|l| l.starts_with("POST /exec/e1/resize?h=41&w=132 ")) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            seen.lock().unwrap().iter().any(|l| l.starts_with("POST /exec/e1/resize?h=41&w=132 ")),
            "resize was not replayed after HTTP 101: {:?}",
            *seen.lock().unwrap()
        );
        super::cterm_handle("close", "t1", &serde_json::Value::Null);

        // 2. Closing after HTTP 101 but before PID marker arrives must still receive
        //    the marker and reap PID 88 with HUP.
        super::cterm_handle("open", "t2", &serde_json::json!({"container": "c1", "cols": 80, "rows": 24}));
        upgraded2_rx.recv_timeout(Duration::from_secs(2)).expect("e2 upgrade did not arrive");
        std::thread::sleep(Duration::from_millis(20));
        super::cterm_handle("close", "t2", &serde_json::Value::Null);
        let _ = release2_tx.send(());
        let reap_req = reaped_rx.recv_timeout(Duration::from_secs(2)).expect("closing before PID marker must still reap shell");
        assert!(
            reap_req.contains("kill -HUP") && reap_req.contains("\"88\""),
            "unexpected reap exec: {reap_req}\nseen: {:?}",
            *seen.lock().unwrap()
        );

        super::cterm_close_all();
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = server.join();
        crate::client::set_test_socket(None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pid_prefix_parser_strips_intact_split_and_passes_through_non_marker() {
        let mut p = super::PidPrefixParser::new();
        assert_eq!(p.feed(b"\x1eKIRI_PID=42\x1f$ "), (Some(42), b"$ ".to_vec()));
        assert_eq!(p.feed(b"ls\r\n"), (None, b"ls\r\n".to_vec()));

        let mut split = super::PidPrefixParser::new();
        let mut got_pid = None;
        let mut got_out = Vec::new();
        for b in b"\x1eKIRI_PID=1234\x1fhello" {
            let (pid, out) = split.feed(&[*b]);
            if pid.is_some() {
                got_pid = pid;
            }
            got_out.extend(out);
        }
        assert_eq!(got_pid, Some(1234));
        assert_eq!(got_out, b"hello");

        let mut pid1 = super::PidPrefixParser::new();
        assert_eq!(pid1.feed(b"\x1eKIRI_PID=1\x1fok"), (None, b"ok".to_vec()));

        let mut plain = super::PidPrefixParser::new();
        assert_eq!(plain.feed(b"unable to start"), (None, b"unable to start".to_vec()));
        assert!(!plain.done);

        // Early echoed typing before the PID marker is forwarded cleanly and
        // the marker is still stripped and parsed.
        let mut echoed = super::PidPrefixParser::new();
        assert_eq!(echoed.feed(b"ls\r\n"), (None, b"ls\r\n".to_vec()));
        assert!(!echoed.done);
        assert_eq!(echoed.feed(b"\x1eKIRI_PID=99\x1f$ "), (Some(99), b"$ ".to_vec()));
        assert!(echoed.done);

        // After MAX_SCAN bytes without a marker, parsing finishes with no PID.
        let mut long = super::PidPrefixParser::new();
        let big = vec![b'a'; 300];
        assert_eq!(long.feed(&big), (None, big));
        assert!(long.done);
    }

    #[test]
    fn cterm_non_marker_idle_shell_closes_and_reaps_by_token() {
        let _guard = MOCK_SOCK_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        use std::io::{Read, Write};
        use std::os::unix::net::UnixListener;
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        let dir = std::env::temp_dir().join(format!("kiri-cterm-nomarker-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("docker.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        let _ = listener.set_nonblocking(true);

        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (upgraded_tx, upgraded_rx) = std::sync::mpsc::channel::<()>();
        let (reaped_tx, reaped_rx) = std::sync::mpsc::channel::<String>();
        let (eof_tx, eof_rx) = std::sync::mpsc::channel::<()>();

        let stop_s = stop.clone();
        let server = std::thread::spawn(move || {
            let mut exec_n = 0u32;
            let mut upgraded_tx = Some(upgraded_tx);
            let mut eof_tx = Some(eof_tx);
            let mut reaped = false;
            while !stop_s.load(std::sync::atomic::Ordering::SeqCst) {
                let mut stream = match listener.accept() {
                    Ok((s, _)) => s,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    Err(_) => break,
                };
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut buf = Vec::new();
                let mut tmp = [0u8; 1024];
                loop {
                    let Ok(n) = stream.read(&mut tmp) else { break };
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
                let req = String::from_utf8_lossy(&buf).into_owned();
                let first = req.lines().next().unwrap_or_default().to_owned();
                if first.starts_with("POST /containers/c1/exec ") {
                    exec_n += 1;
                    let eid = format!("e{exec_n}");
                    if req.contains("KIRI_CTERM_SID=") && req.contains("kill -HUP") && !reaped {
                        reaped = true;
                        let _ = reaped_tx.send(req);
                    }
                    let body = format!(r#"{{"Id":"{eid}"}}"#);
                    let _ = write!(stream, "HTTP/1.1 201 Created\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                } else if first.starts_with("POST /exec/e1/start ") {
                    // Send >256 bytes of non-marker output so pid_parser finishes
                    // with PidState::Unknown immediately, then sit idle forever.
                    let banner = format!("HTTP/1.1 101 UPGRADED\r\nConnection: Upgrade\r\nUpgrade: tcp\r\n\r\n{}$ ", "x".repeat(300));
                    let _ = stream.write_all(banner.as_bytes());
                    let _ = stream.flush();
                    if let Some(tx) = upgraded_tx.take() {
                        let _ = tx.send(());
                    }
                    let tx = eof_tx.take();
                    std::thread::spawn(move || {
                        let mut b = [0u8; 64];
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                        while let Ok(n) = stream.read(&mut b) {
                            if n == 0 {
                                break;
                            }
                        }
                        if let Some(tx) = tx {
                            let _ = tx.send(());
                        }
                    });
                } else if first.starts_with("GET /exec/e1/json ") {
                    let body = if reaped { r#"{"Running":false,"ExitCode":129}"# } else { r#"{"Running":true,"ExitCode":0}"# };
                    let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                } else {
                    let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n");
                }
            }
        });

        crate::client::set_test_socket(Some(sock.clone()));
        super::cterm_handle("open", "nm1", &serde_json::json!({"container": "c1", "cols": 80, "rows": 24}));
        upgraded_rx.recv_timeout(Duration::from_secs(2)).expect("upgrade did not arrive");
        std::thread::sleep(Duration::from_millis(30));

        let closed_at = Instant::now();
        super::cterm_handle("close", "nm1", &serde_json::Value::Null);
        let reap_req = reaped_rx.recv_timeout(Duration::from_secs(2)).expect("non-marker shell must reap by token on close");
        assert!(reap_req.contains("KIRI_CTERM_SID="), "{reap_req}");
        eof_rx.recv_timeout(Duration::from_secs(2)).expect("non-marker stream must shut down promptly on close");
        assert!(closed_at.elapsed() < Duration::from_secs(1), "close took too long: {:?}", closed_at.elapsed());

        super::cterm_close_all();
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = server.join();
        crate::client::set_test_socket(None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
