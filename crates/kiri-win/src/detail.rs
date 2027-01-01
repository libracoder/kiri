//! The container page, as crates/kiri/src/ui/detail.rs is on the Mac:
//! inspect, live logs and stats, a command line, a terminal and its files.
//! The Mac reads files through its NFS mount at ~/Kiri; here they come
//! through the daemon: listings and previews by exec, saving by the archive
//! API, so a container must be running to browse it.

#[cfg(windows)]
use std::collections::HashMap;
#[cfg(windows)]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(windows)]
use std::sync::{Arc, mpsc};
use std::sync::{Mutex, PoisonError};
#[cfg(windows)]
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::client::{self, Closer};
use crate::engine::{emit, notice, trf};
#[cfg(windows)]
use crate::pipe::Pipe;
#[cfg(windows)]
use crate::term::termwire;

#[path = "../../kiri/src/ui/lastlogs.rs"]
pub(crate) mod lastlogs;

/// The one log stream and the one stats stream: what ends each, and a
/// generation so a stream that was replaced says nothing more.
static LOGS: Mutex<Option<Closer>> = Mutex::new(None);
static LOGS_GEN: AtomicU64 = AtomicU64::new(0);
static ACTIVE_LOGS: Mutex<Option<String>> = Mutex::new(None);
static PAUSED_LOGS: Mutex<Option<(String, u64)>> = Mutex::new(None);
static STATS: Mutex<Option<Closer>> = Mutex::new(None);
static STATS_GEN: AtomicU64 = AtomicU64::new(0);
static INSPECT_GEN: AtomicU64 = AtomicU64::new(0);
static ACTIVE_STATS: Mutex<Option<String>> = Mutex::new(None);
static PAUSED_STATS: Mutex<Option<String>> = Mutex::new(None);

fn unix_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// A file previewed as text up to this size.
const PREVIEW_MAX: usize = 256 * 1024;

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

/// Follows a container's logs, batched so a busy one does not flood the page.
pub fn logs(id: String) {
    logs_since(id, None);
}

fn logs_since(id: String, since: Option<u64>) {
    stop_logs_inner(true);
    *ACTIVE_LOGS.lock().unwrap_or_else(PoisonError::into_inner) = Some(id.clone());
    let generation = LOGS_GEN.load(Ordering::SeqCst);
    spawn("kiri-logs", move || {
        if LOGS_GEN.load(Ordering::SeqCst) != generation {
            return;
        }
        let tty = client::get(&format!("/containers/{id}/json")).map(|i| i["Config"]["Tty"] == true).unwrap_or(false);
        if LOGS_GEN.load(Ordering::SeqCst) != generation {
            return;
        }
        let path = match since {
            Some(ts) => format!("/containers/{id}/logs?follow=1&stdout=1&stderr=1&since={ts}"),
            None => format!("/containers/{id}/logs?follow=1&stdout=1&stderr=1&tail={}", lastlogs::LIVE_TAIL),
        };
        let mut stream = match client::Stream::open(&path) {
            Ok(s) => s,
            Err(e) => {
                if LOGS_GEN.load(Ordering::SeqCst) == generation {
                    emit(notice("error", &trf("Logs: {error}", &[("error", &e)])));
                }
                return;
            }
        };
        let closer = stream.closer();
        {
            let mut slot = LOGS.lock().unwrap_or_else(PoisonError::into_inner);
            if LOGS_GEN.load(Ordering::SeqCst) != generation {
                closer.close();
                return;
            }
            if let Some(prev) = slot.replace(closer) {
                prev.close();
            }
        }
        let (tx, rx) = std::sync::mpsc::sync_channel::<(bool, Vec<u8>)>(lastlogs::LIVE_CHAN_CAP);
        let emit_id = id.clone();
        spawn("kiri-logs-emit", move || {
            lastlogs::run_paced_loop(
                rx,
                || LOGS_GEN.load(Ordering::SeqCst) == generation,
                |parts| emit(json!({"type": "logs", "id": emit_id, "parts": parts}).to_string()),
                || emit(json!({"type": "logs-end", "id": emit_id}).to_string()),
            );
        });
        let mut decoder = crate::ui_queue::MuxDecoder::new();
        loop {
            if LOGS_GEN.load(Ordering::SeqCst) != generation {
                return;
            }
            let Some(c) = stream.next() else { break };
            if LOGS_GEN.load(Ordering::SeqCst) != generation {
                return;
            }
            if tty {
                if tx.send((false, c)).is_err() {
                    return;
                }
                continue;
            }
            let mut disconnected = false;
            decoder.push(&c, |is_err, payload| {
                if !disconnected && (LOGS_GEN.load(Ordering::SeqCst) != generation || tx.send((is_err, payload)).is_err()) {
                    disconnected = true;
                }
            });
            if disconnected {
                return;
            }
        }
    });
}

/// A stopped container's last lines, as on the Mac (the shared
/// crates/kiri/src/ui/lastlogs.rs): `{type: "lastlogs", id, lines}`.
pub fn last_logs(id: String) {
    spawn("kiri-lastlogs", move || {
        let tty = client::get(&format!("/containers/{id}/json")).is_ok_and(|v| v["Config"]["Tty"] == true);
        let lines = client::request("GET", &format!("/containers/{id}/logs?stdout=1&stderr=1&tail={}", lastlogs::KEEP), None)
            .map(|r| lastlogs::lines(&r.body, tty, lastlogs::KEEP))
            .unwrap_or_default();
        emit(json!({"type": "lastlogs", "id": id, "lines": lines}).to_string());
    });
}

pub fn stop_logs() {
    stop_logs_inner(true);
}

fn stop_logs_inner(clear_paused: bool) {
    *ACTIVE_LOGS.lock().unwrap_or_else(PoisonError::into_inner) = None;
    if clear_paused {
        *PAUSED_LOGS.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
    let prev = {
        let mut slot = LOGS.lock().unwrap_or_else(PoisonError::into_inner);
        LOGS_GEN.fetch_add(1, Ordering::SeqCst);
        slot.take()
    };
    if let Some(c) = prev {
        c.close();
    }
}

/// Live figures for the Overview tab, once a second, as `docker stats` gives them.
pub fn stats(id: String) {
    stop_stats_inner(true);
    *ACTIVE_STATS.lock().unwrap_or_else(PoisonError::into_inner) = Some(id.clone());
    let generation = STATS_GEN.load(Ordering::SeqCst);
    spawn("kiri-stats", move || {
        if STATS_GEN.load(Ordering::SeqCst) != generation {
            return;
        }
        let Ok(mut stream) = client::Stream::open(&format!("/containers/{id}/stats?stream=1")) else { return };
        let closer = stream.closer();
        {
            let mut slot = STATS.lock().unwrap_or_else(PoisonError::into_inner);
            if STATS_GEN.load(Ordering::SeqCst) != generation {
                closer.close();
                return;
            }
            if let Some(prev) = slot.replace(closer) {
                prev.close();
            }
        }
        let mut pending = Vec::new();
        loop {
            if STATS_GEN.load(Ordering::SeqCst) != generation {
                return;
            }
            let Some(c) = stream.next() else { break };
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
            if pending.is_empty() && pending.capacity() > 64 * 1024 {
                pending.shrink_to(16 * 1024);
            }
        }
        if STATS_GEN.load(Ordering::SeqCst) == generation {
            emit(json!({"type": "stats-end", "id": id}).to_string());
        }
    });
}

pub fn stop_stats() {
    stop_stats_inner(true);
}

fn stop_stats_inner(clear_paused: bool) {
    *ACTIVE_STATS.lock().unwrap_or_else(PoisonError::into_inner) = None;
    if clear_paused {
        *PAUSED_STATS.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
    let prev = {
        let mut slot = STATS.lock().unwrap_or_else(PoisonError::into_inner);
        STATS_GEN.fetch_add(1, Ordering::SeqCst);
        slot.take()
    };
    if let Some(c) = prev {
        c.close();
    }
}

/// Stops live container log and stats streams while the window is hidden in
/// the tray (`SW_HIDE`), remembering which container tab had them open so
/// `resume_streams()` seamlessly reconnects when the window is shown again.
pub fn pause_streams() {
    let active_logs = ACTIVE_LOGS.lock().unwrap_or_else(PoisonError::into_inner).take();
    if let Some(id) = active_logs {
        *PAUSED_LOGS.lock().unwrap_or_else(PoisonError::into_inner) = Some((id, unix_secs()));
        stop_logs_inner(false);
    }
    let active_stats = ACTIVE_STATS.lock().unwrap_or_else(PoisonError::into_inner).take();
    if let Some(id) = active_stats {
        *PAUSED_STATS.lock().unwrap_or_else(PoisonError::into_inner) = Some(id);
        stop_stats_inner(false);
    }
}

/// Resumes any container log or stats stream paused when the window was hidden.
pub fn resume_streams() {
    let logs_resume = PAUSED_LOGS.lock().unwrap_or_else(PoisonError::into_inner).take();
    if let Some((id, since)) = logs_resume {
        logs_since(id, Some(since));
    }
    let stats_resume = PAUSED_STATS.lock().unwrap_or_else(PoisonError::into_inner).take();
    if let Some(id) = stats_resume {
        stats(id);
    }
}

fn sample(id: &str, s: &Value) -> Value {
    let n = |v: &Value| v.as_f64().unwrap_or(0.0);
    let cpu_delta = n(&s["cpu_stats"]["cpu_usage"]["total_usage"]) - n(&s["precpu_stats"]["cpu_usage"]["total_usage"]);
    let sys_delta = n(&s["cpu_stats"]["system_cpu_usage"]) - n(&s["precpu_stats"]["system_cpu_usage"]);
    let cpus = n(&s["cpu_stats"]["online_cpus"]).max(1.0);
    let has_pre = s["precpu_stats"]["system_cpu_usage"].is_number();
    let cpu = if has_pre && sys_delta > 0.0 && cpu_delta >= 0.0 { cpu_delta / sys_delta * cpus * 100.0 } else { 0.0 };
    let mem = n(&s["memory_stats"]["usage"]) - n(&s["memory_stats"]["stats"]["inactive_file"]);
    let io = |op: &str| s["blkio_stats"]["io_service_bytes_recursive"].as_array().into_iter().flatten().filter(|e| e["op"] == op).map(|e| n(&e["value"])).sum::<f64>();
    json!({
        "type": "stats", "id": id, "first": !has_pre,
        "cpu": (cpu * 10.0).round() / 10.0, "cpus": cpus,
        "mem": mem.max(0.0), "limit": n(&s["memory_stats"]["limit"]),
        "rx": n(&s["networks"]["eth0"]["rx_bytes"]), "tx": n(&s["networks"]["eth0"]["tx_bytes"]),
        "read": io("read"), "write": io("write"),
        "pids": n(&s["pids_stats"]["current"]),
    })
}

#[cfg(windows)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PidState {
    Pending,
    Known(u32),
    Unknown,
}

#[cfg(windows)]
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
    pipe: Option<Arc<Pipe>>,
    size: (u16, u16),
    applied_size: (u16, u16),
    resizing: bool,
}

#[cfg(windows)]
static CTERM_SESSIONS: Mutex<Option<HashMap<String, CtermSession>>> = Mutex::new(None);
#[cfg(windows)]
static CTERM_SEQ: AtomicU64 = AtomicU64::new(0);
#[cfg(windows)]
const CTERM_PENDING_MAX: usize = 64 * 1024;

#[cfg(windows)]
fn with_cterm<R>(f: impl FnOnce(&mut HashMap<String, CtermSession>) -> R) -> R {
    f(CTERM_SESSIONS.lock().unwrap_or_else(PoisonError::into_inner).get_or_insert_with(HashMap::new))
}

#[cfg(windows)]
fn cterm_data(id: &str, bytes: &[u8]) -> String {
    json!({"type": "cterm", "ev": "data", "id": id, "b64": termwire::b64(bytes)}).to_string()
}

#[cfg(windows)]
fn cterm_exit(id: &str, code: Option<i32>, error: Option<&str>) -> String {
    json!({"type": "cterm", "ev": "exit", "id": id, "code": code, "error": error}).to_string()
}

#[cfg(windows)]
fn cterm_shell_cmd(login: bool) -> &'static [&'static str] {
    if login {
        &["sh", "-c", "printf '\\036KIRI_PID=%d\\037' \"$$\"; exec $(command -v bash || command -v sh) -l"]
    } else {
        &["sh", "-c", "printf '\\036KIRI_PID=%d\\037' \"$$\"; exec $(command -v bash || command -v sh)"]
    }
}

#[cfg(windows)]
struct PidPrefixParser {
    buf: Vec<u8>,
    scanned: usize,
    done: bool,
}

#[cfg(windows)]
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

#[cfg(windows)]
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

#[cfg(windows)]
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

#[cfg(windows)]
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

#[cfg(windows)]
fn cancel_cterm(mut s: CtermSession) {
    s.cancelled.store(true, Ordering::SeqCst);
    drop(s.input.take());
    match (s.exec_id.take(), s.pid_state) {
        (Some(exec_id), PidState::Known(pid)) => {
            if let Some(pipe) = s.pipe.take() {
                pipe.abort();
            }
            reap_cterm_exec(s.container, exec_id, pid, s.eff_user);
        }
        (Some(exec_id), PidState::Unknown) => {
            if let Some(pipe) = s.pipe.take() {
                pipe.abort();
            }
            reap_cterm_exec_by_token(s.container, exec_id, s.token, s.eff_user);
        }
        (None, _) => {
            if let Some(pipe) = s.pipe.take() {
                pipe.abort();
            }
        }
        (Some(_), PidState::Pending) => {
            // Leave `pipe` open so the open/reader thread can finish receiving
            // the PID marker (bounded), reap the shell, and abort/drop the
            // pipe itself.
        }
    }
}

#[cfg(windows)]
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

/// Interactive PTY terminal sessions for container and machine detail tabs.
#[cfg(windows)]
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
                        eff_user: user.clone(),
                        exec_id: None,
                        pid_state: PidState::Pending,
                        input: None,
                        pending_input: Vec::new(),
                        pending_bytes: 0,
                        pipe: None,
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
                let env = cterm_env(user.as_deref(), home.as_deref(), &token);
                let cmd = cterm_shell_cmd(login);
                let sid_conn = sid.clone();
                let mut registered_exec_id: Option<String> = None;
                let exec = match client::exec_interactive(&container, cmd, user.as_deref(), home.as_deref(), &env, cols, rows, &cancelled, |exec_id, pipe| {
                    let ok = with_cterm(|m| {
                        let Some(s) = m.get_mut(&sid_conn) else { return false };
                        if s.seq != seq || s.cancelled.load(Ordering::SeqCst) {
                            return false;
                        }
                        s.exec_id = Some(exec_id.to_owned());
                        s.pipe = Some(pipe);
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
                            reap_cterm_exec_by_token(container, exec_id, token, user);
                        }
                        return fail(e.to_string());
                    }
                };
                let (exec_id, initial, pipe) = exec.split();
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
                    for bytes in std::mem::take(&mut s.pending_input) {
                        let _ = in_tx.send(bytes);
                    }
                    s.pending_bytes = 0;
                    s.input = Some(in_tx);
                    let needs_resize = s.size != s.applied_size;
                    Some(needs_resize)
                });
                let Some(needs_resize) = attached else {
                    if parsed_pid.is_none() && !pid_parser.done {
                        let wait = if pid_parser.scanned > 0 { Duration::from_millis(300) } else { Duration::from_secs(2) };
                        let deadline = Instant::now() + wait;
                        let mut tmp = [0u8; 64];
                        while !pid_parser.done {
                            let rem = deadline.saturating_duration_since(Instant::now());
                            if rem.is_zero() {
                                break;
                            }
                            match pipe.read_client(&mut tmp, Some(rem.min(Duration::from_millis(50)).max(Duration::from_millis(1)))) {
                                Ok(0) => break,
                                Ok(n) => {
                                    let (p, _) = pid_parser.feed(&tmp[..n]);
                                    if p.is_some() {
                                        parsed_pid = p;
                                        break;
                                    }
                                }
                                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => continue,
                                Err(_) => break,
                            }
                        }
                    }
                    pipe.abort();
                    drop(pipe);
                    if let Some(pid) = parsed_pid {
                        reap_cterm_exec(container, exec_id, pid, user);
                    } else {
                        reap_cterm_exec_by_token(container, exec_id, token, user);
                    }
                    return;
                };
                if needs_resize {
                    schedule_cterm_resize(sid.clone());
                }
                let write_pipe = pipe.clone();
                spawn("kiri-cterm-in", move || {
                    while let Ok(bytes) = in_rx.recv() {
                        if write_pipe.write(&bytes).is_err() {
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
                                Some(p) => reap_cterm_exec(container.clone(), exec_id.clone(), p, user.clone()),
                                None => reap_cterm_exec_by_token(container.clone(), exec_id.clone(), token.clone(), user.clone()),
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
                            match pipe.read_client(&mut buf, Some(Duration::from_millis(50))) {
                                Ok(0) => break,
                                Ok(n) => n,
                                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => continue,
                                Err(_) => break,
                            }
                        } else {
                            if cancelled.load(Ordering::SeqCst) {
                                break;
                            }
                            match pipe.read_client(&mut buf, None) {
                                Ok(0) => break,
                                Ok(n) => n,
                                Err(_) => break,
                            }
                        };
                        if filled >= 512 && pid_parser.done {
                            let deadline = Instant::now() + Duration::from_millis(3);
                            while filled < buf.len() {
                                let rem = deadline.saturating_duration_since(Instant::now());
                                if rem < Duration::from_millis(1) {
                                    break;
                                }
                                match pipe.read_client(&mut buf[filled..], Some(rem.min(Duration::from_millis(1)))) {
                                    Ok(0) => {
                                        if !cancelled.load(Ordering::SeqCst) {
                                            emit(cterm_data(&sid, &buf[..filled]));
                                        }
                                        break 'read;
                                    }
                                    Ok(n) => filled += n,
                                    Err(e) if e.kind() == std::io::ErrorKind::TimedOut => break,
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
                    pipe.abort();
                    drop(pipe);
                    let mine = with_cterm(|m| {
                        let mine = m.get(&sid).is_some_and(|s| s.seq == seq);
                        if mine {
                            m.remove(&sid);
                        }
                        mine
                    });
                    if cancelled.load(Ordering::SeqCst) {
                        if !parser_settled {
                            reap_cterm_exec_by_token(container, exec_id, token, user);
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
#[cfg(windows)]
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

/// A path inside the container, as the page gives it: absolute, no `..`.
fn container_path(path: &str) -> Option<String> {
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    if parts.contains(&"..") {
        return None;
    }
    Some(format!("/{}", parts.join("/")))
}

/// Lists a directory: `stat` on each entry, in the container.
pub fn files(name: String, path: String) {
    spawn("kiri-files", move || {
        let ev = |entries: Value, error: Option<String>| {
            let mut v = json!({"type": "files", "name": name, "path": path, "entries": entries});
            if let Some(e) = error {
                v["error"] = json!(e);
            }
            emit(v.to_string());
        };
        let Some(dir) = container_path(&path) else { return ev(json!([]), Some("not a path in the container".into())) };
        // link|type|size|mtime|name per entry; the name last, as it may hold '|'.
        let script = r#"cd -- "$1" || exit 2
for f in .* *; do
  case "$f" in .|..) continue;; esac
  [ -e "$f" ] || [ -L "$f" ] || continue
  if [ -L "$f" ]; then l=L; else l=-; fi
  s=$(stat -L -c '%F|%s|%Y' -- "$f" 2>/dev/null || stat -c '%F|%s|%Y' -- "$f") && printf '%s|%s|%s\n' "$l" "$s" "$f"
done"#;
        match client::exec(&name, &["sh", "-c", script, "sh", &dir]) {
            Ok((0, out)) => {
                let mut entries: Vec<Value> = out
                    .lines()
                    .filter_map(|l| {
                        let mut p = l.splitn(5, '|');
                        let (link, kind, size, mtime, file) = (p.next()?, p.next()?, p.next()?, p.next()?, p.next()?);
                        Some(json!({"name": file, "dir": kind == "directory", "size": size.parse::<u64>().unwrap_or(0), "mtime": mtime.parse::<u64>().unwrap_or(0), "link": link == "L"}))
                    })
                    .collect();
                entries.sort_by(|a, b| b["dir"].as_bool().cmp(&a["dir"].as_bool()).then_with(|| a["name"].as_str().cmp(&b["name"].as_str())));
                ev(json!(entries), None);
            }
            Ok((_, out)) => ev(json!([]), Some(if out.trim().is_empty() { "cannot open this directory".into() } else { out.trim().to_owned() })),
            Err(e) => ev(json!([]), Some(format!("{e} (a container's files can be browsed while it runs)"))),
        }
    });
}

/// A file's first 256 KiB as text, or that it is binary.
pub fn preview(name: String, path: String) {
    spawn("kiri-preview", move || {
        let base = json!({"type": "preview", "name": name, "path": path});
        let with = |k: &str, v: Value| {
            let mut e = base.clone();
            e[k] = v;
            emit(e.to_string());
        };
        let Some(file) = container_path(&path) else { return with("error", json!("not a path in the container")) };
        match read_file(&name, &file) {
            Ok(bytes) if bytes.len() > PREVIEW_MAX || bytes.contains(&0) => with("binary", json!(true)),
            Ok(bytes) => match String::from_utf8(bytes) {
                Ok(text) => with("text", json!(text)),
                Err(_) => with("binary", json!(true)),
            },
            Err(e) => with("error", json!(e.to_string())),
        }
    });
}

/// A single safe Windows filename from a container file name. A Linux name
/// can hold `\`, `:`, `..` or a drive/UNC prefix, which `Path::join` would
/// read as path syntax and write outside Downloads (into Startup, or to an
/// SMB server). Everything unsafe becomes `_`.
pub(crate) fn safe_filename(leaf: &str) -> String {
    let mut s: String = leaf
        .chars()
        .map(|c| if "\\/:*?\"<>|".contains(c) || (c as u32) < 0x20 || matches!(c as u32, 0x200B..=0x200F | 0x202A..=0x202E | 0x2066..=0x2069) { '_' } else { c })
        .collect();
    // No leading/trailing dots or spaces (Windows strips them, which could
    // re-expose an extension or an empty name).
    s = s.trim_matches(|c| c == '.' || c == ' ').to_owned();
    s.truncate(200);
    if s.is_empty() {
        s = "file".into();
    }
    // Reserved device names (CON, NUL, COM1…) are unusable as filenames.
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        s.insert(0, '_');
    }
    s
}

/// Copies a file to the Downloads folder, under a free name, and shows it.
pub fn download(name: String, path: String) {
    spawn("kiri-download", move || {
        let result = (|| -> std::io::Result<String> {
            let file = container_path(&path).ok_or_else(|| std::io::Error::other("not a path in the container"))?;
            let bytes = read_file(&name, &file)?;
            let downloads = std::env::var_os("USERPROFILE").map(|h| std::path::PathBuf::from(h).join("Downloads")).ok_or_else(|| std::io::Error::other("no Downloads folder"))?;
            let leaf = safe_filename(file.rsplit('/').next().unwrap_or("file"));
            let (stem, ext) = match leaf.rsplit_once('.') {
                Some((s, e)) if !s.is_empty() => (s.to_owned(), format!(".{e}")),
                _ => (leaf.clone(), String::new()),
            };
            // create_new picks the first free name without a separate exists()
            // check, so there is no swap between the check and the write.
            let mut n = 1;
            let (dest, mut f) = loop {
                let candidate = downloads.join(if n == 1 { leaf.clone() } else { format!("{stem} {n}{ext}") });
                // Defence in depth: the name must stay directly in Downloads.
                if candidate.parent() != Some(downloads.as_path()) {
                    return Err(std::io::Error::other("unsafe file name"));
                }
                match std::fs::OpenOptions::new().write(true).create_new(true).open(&candidate) {
                    Ok(f) => break (candidate, f),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && n < 1000 => n += 1,
                    Err(e) => return Err(e),
                }
            };
            std::io::Write::write_all(&mut f, &bytes)?;
            drop(f);
            // Mark-of-the-Web, as a browser download gets: SmartScreen and
            // Protected View then treat the file as from the internet. Best
            // effort (a FAT volume has no streams).
            let _ = std::fs::write(format!("{}:Zone.Identifier", dest.display()), "[ZoneTransfer]\r\nZoneId=3\r\n");
            crate::app::reveal(&dest);
            Ok(dest.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or(leaf))
        })();
        emit(match result {
            Ok(f) => notice("ok", &trf("Saved to Downloads as {file}", &[("file", &f)])),
            Err(e) => notice("error", &trf("Could not save: {error}", &[("error", &e)])),
        });
    });
}

fn escape(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

/// One regular file's contents, from the archive API's tar.
fn read_file(container: &str, file: &str) -> std::io::Result<Vec<u8>> {
    let r = client::request("GET", &format!("/containers/{container}/archive?path={}", escape(file)), None)?;
    if !r.ok() {
        return Err(std::io::Error::other(r.error()));
    }
    let tar = r.body;
    if tar.len() < 512 {
        return Err(std::io::Error::other("empty archive"));
    }
    if tar[156] == b'5' {
        return Err(std::io::Error::other("a directory"));
    }
    let size_field = String::from_utf8_lossy(&tar[124..136]);
    let size = usize::from_str_radix(size_field.trim_matches(|c: char| c == '\0' || c.is_whitespace()), 8).map_err(|_| std::io::Error::other("bad archive"))?;
    tar.get(512..512 + size).map(<[u8]>::to_vec).ok_or_else(|| std::io::Error::other("short archive"))
}

/// The docker CLI installed beside kiri-win (kiri.ps1 puts it in bin\),
/// else whichever is on PATH.
pub fn docker_cli() -> String {
    // The installed copy first; then the one beside kiri-win.exe (the
    // unzipped bundle), but only if it is the one this build shipped; else
    // whatever docker.exe is on PATH, found explicitly.
    let installed = std::env::var_os("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join("Kiri").join("bin").join("docker.exe"));
    if let Some(p) = installed.filter(|p| p.is_file()) {
        return p.to_string_lossy().into_owned();
    }
    if let Ok(p) = crate::setup::verified("bin/docker.exe") {
        if p.is_file() {
            return p.to_string_lossy().into_owned();
        }
    }
    std::env::var_os("PATH")
        .and_then(|p| std::env::split_paths(&p).map(|d| d.join("docker.exe")).find(|d| d.is_file()))
        .map_or_else(|| "docker.exe".to_owned(), |d| d.to_string_lossy().into_owned())
}

/// A console with a shell in the container, as the Mac opens Terminal.
pub fn terminal(name: &str, pipe: &str) {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c)) {
        return;
    }
    // \\.\pipe\kiri is npipe:////./pipe/kiri to the docker CLI. Launch the
    // docker CLI directly in its own console, not through `cmd /c start`,
    // which would re-parse `&` etc. in the path. The name is validated above.
    let host = format!("npipe://{}", pipe.replace('\\', "/"));
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    let mut cmd = crate::win::tool(&docker_cli());
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, CREATE_NEW_CONSOLE);
    let spawned = cmd
        .args(["--host", &host, "exec", "-it", name, "sh", "-c", "exec $(command -v bash || command -v sh)"])
        .spawn();
    if let Err(e) = spawned {
        emit(notice("error", &trf("Could not open a terminal: {error}", &[("error", &e)])));
    }
}

pub fn machine_terminal(name: &str, pipe: &str) {
    if name.is_empty() || name.starts_with('-') || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return;
    }
    let cname = format!("machine-{name}");
    let cid = match crate::client::request("GET", &format!("/containers/{cname}/json"), None) {
        Ok(r) if r.ok() => {
            let v = r.json();
            if v["Config"]["Labels"]["dev.kiri.machine"].as_str() != Some(name) {
                emit(notice("error", &format!("{name} is not a Kiri machine")));
                return;
            }
            let id = v["Id"].as_str().unwrap_or_default().trim();
            if id.is_empty() {
                emit(notice("error", &format!("Could not resolve machine {name}")));
                return;
            }
            id.to_owned()
        }
        Ok(r) => {
            emit(notice("error", &r.error()));
            return;
        }
        Err(e) => {
            emit(notice("error", &e.to_string()));
            return;
        }
    };
    let host = format!("npipe://{}", pipe.replace('\\', "/"));
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    let mut cmd = crate::win::tool(&docker_cli());
    std::os::windows::process::CommandExt::creation_flags(&mut cmd, CREATE_NEW_CONSOLE);
    let spawned = cmd
        .args(["--host", &host, "exec", "-it", "-u", "root", "-w", "/root", "-e", "HOME=/root", &cid, "sh", "-c", "exec $(command -v bash || command -v sh) -l"])
        .spawn();
    if let Err(e) = spawned {
        emit(notice("error", &trf("Could not open a terminal: {error}", &[("error", &e)])));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{PoisonError, mpsc};
    use std::time::Duration;

    use super::{ACTIVE_LOGS, ACTIVE_STATS, PAUSED_LOGS, PAUSED_STATS, pause_streams, safe_filename};

    #[test]
    fn pause_streams_with_active_logs_and_stats_does_not_deadlock() {
        *PAUSED_LOGS.lock().unwrap_or_else(PoisonError::into_inner) = None;
        *PAUSED_STATS.lock().unwrap_or_else(PoisonError::into_inner) = None;
        *ACTIVE_LOGS.lock().unwrap_or_else(PoisonError::into_inner) = Some("cid-logs".into());
        *ACTIVE_STATS.lock().unwrap_or_else(PoisonError::into_inner) = Some("cid-stats".into());

        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            pause_streams();
            let _ = tx.send(());
        });
        rx.recv_timeout(Duration::from_secs(2))
            .expect("pause_streams deadlocked on ACTIVE_LOGS or ACTIVE_STATS mutex");

        assert!(ACTIVE_LOGS.lock().unwrap_or_else(PoisonError::into_inner).is_none());
        assert!(ACTIVE_STATS.lock().unwrap_or_else(PoisonError::into_inner).is_none());
        assert_eq!(
            PAUSED_LOGS.lock().unwrap_or_else(PoisonError::into_inner).take().map(|(id, _)| id).as_deref(),
            Some("cid-logs")
        );
        assert_eq!(
            PAUSED_STATS.lock().unwrap_or_else(PoisonError::into_inner).take().as_deref(),
            Some("cid-stats")
        );
    }

    #[test]
    fn filenames_cannot_escape() {
        // The result is always one Windows filename: no separators, colon,
        // drive or UNC prefix survives, and it cannot start with a dot.
        for bad in [r"..\Startup\x.cmd", r"C:\Windows\evil", r"\\host\share\x", "a.txt:ads", "../../etc/passwd"] {
            let got = safe_filename(bad);
            assert!(!got.contains(['\\', '/', ':']) && !got.starts_with('.'), "{bad:?} -> {got:?}");
        }
        // Trailing dots/spaces and empties.
        assert_eq!(safe_filename("name.   "), "name");
        assert_eq!(safe_filename("..."), "file");
        // Reserved device names.
        assert_eq!(safe_filename("NUL"), "_NUL");
        assert_eq!(safe_filename("com1.txt"), "_com1.txt");
        // Ordinary names pass through.
        assert_eq!(safe_filename("report.pdf"), "report.pdf");
    }
}
