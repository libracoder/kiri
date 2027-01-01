//! The pool and out-of-band orphan reaper: boxes booted and waiting, plus
//! `flock`-backed liveness detection and cleanup of crashed/orphaned sandboxes.

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::net;
use super::wire::{
    BoxInfo, DEFAULT_CPUS, DEFAULT_IMAGE, DEFAULT_MEMORY_MIB, connect, now_secs, read_info, root,
    write_info, write_info_nosync,
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PoolConf {
    pub size: usize,
    pub image: String,
    pub cpus: usize,
    pub memory_mib: u64,
}

impl Default for PoolConf {
    fn default() -> Self {
        PoolConf {
            size: 1,
            image: DEFAULT_IMAGE.to_owned(),
            cpus: DEFAULT_CPUS,
            memory_mib: DEFAULT_MEMORY_MIB,
        }
    }
}

impl PoolConf {
    pub fn load() -> PoolConf {
        root()
            .ok()
            .and_then(|r| std::fs::read(r.join("pool.json")).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) -> io::Result<()> {
        let root = root()?;
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&root)?;
        std::fs::write(
            root.join("pool.json"),
            serde_json::to_vec_pretty(self).map_err(io::Error::other)?,
        )
    }

    fn fits(&self, i: &BoxInfo) -> bool {
        same_kind(i, &self.image, self.cpus, self.memory_mib)
    }
}

fn same_kind(i: &BoxInfo, image: &str, cpus: usize, memory_mib: u64) -> bool {
    (i.image.as_str(), i.cpus, i.memory_mib) == (image, cpus, memory_mib) && boot_plain(i)
}

fn boot_plain(i: &BoxInfo) -> bool {
    i.hostname.is_empty()
        && i.mounts.is_empty()
        && i.layers.is_empty()
        && i.pids_max == 0
        && i.nofile == 0
        && !i.read_only_rootfs
        && i.tmpfs_mib == 0
        && i.cloned_from.is_empty()
}

pub fn all_boxes() -> io::Result<Vec<(PathBuf, BoxInfo)>> {
    all_boxes_in(&root()?)
}

fn all_boxes_in(root: &Path) -> io::Result<Vec<(PathBuf, BoxInfo)>> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(root) else { return Ok(out) };
    for e in entries.flatten() {
        if let Ok(info) = read_info(&e.path()) {
            out.push((e.path(), info));
        }
    }
    out.sort_by_key(|(_, i)| i.created);
    Ok(out)
}

/// Acquires the exclusive liveness lock (`dir/serve.lock`) held by `kiri box serve`
/// for its entire lifetime. Retries briefly if a concurrent `alive()` shared-lock
/// probe is in flight.
pub fn acquire_serve_lock(dir: &Path) -> io::Result<File> {
    let f = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(dir.join("serve.lock"))?;
    for attempt in 0..20 {
        // SAFETY: non-blocking exclusive flock on a file descriptor we own.
        if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(f);
        }
        if attempt + 1 < 20 {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    Err(io::Error::new(
        io::ErrorKind::WouldBlock,
        "sandbox serve process is already running",
    ))
}

/// True when the box's `kiri box serve` process is live (probed with a
/// non-blocking shared `flock` on `dir/serve.lock` so concurrent `alive()`
/// probes never block each other; falls back to `kill(pid, 0)` only before
/// `serve.lock` exists).
pub fn alive(dir: &Path) -> bool {
    let lock_path = dir.join("serve.lock");
    if lock_path.exists() {
        if let Ok(f) = OpenOptions::new().read(true).open(&lock_path) {
            // SAFETY: non-blocking shared probe flock on an owned fd; released on drop.
            let rc = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) };
            return rc != 0;
        }
    }
    let pid = std::fs::read_to_string(dir.join("pid"))
        .ok()
        .and_then(|s| s.trim().parse::<i32>().ok());
    // SAFETY: signal 0 only checks that the process exists.
    pid.is_some_and(|p| p > 0 && unsafe { libc::kill(p, 0) } == 0)
}

/// Out-of-band orphan reaper: sweeps crashed/dead non-stopped sandbox
/// directories whose `serve.lock` is no longer held, zeroes and unlinks
/// `secrets.json` / `ca-key.pem`, and wipes scratch workspaces. Deliberately
/// stopped boxes (`info.stopped == true`) preserve their `box.json`, layers,
/// and credentials so `kiri box start` can resume them; only stale sockets are
/// removed for stopped boxes.
pub fn reap_orphans() -> io::Result<usize> {
    reap_orphans_in(&root()?)
}

pub fn reap_orphans_in(root: &Path) -> io::Result<usize> {
    let mut reaped = 0;
    let mut first_err: Option<io::Error> = None;
    let now = now_secs();
    for (dir, info) in all_boxes_in(root)? {
        if alive(&dir) {
            continue;
        }
        // Give a freshly-spawning box up to 15 s before treating a missing lock/pid as dead.
        if !dir.join("serve.lock").exists()
            && !dir.join("pid").exists()
            && now.saturating_sub(info.created) < 15
        {
            continue;
        }
        if info.stopped {
            let _ = std::fs::remove_file(dir.join("sock"));
            continue;
        }
        // Never silently reap a crashed/rebooted box that still holds a cloned
        // workspace or saved stop/snapshot layers: sweep any surviving
        // processes first (refusing to mark stopped if processes survive),
        // wipe orphaned credentials/CA keys on disk, remove stale sock, and
        // mark stopped so `kiri box start` can boot it from its last stop or
        // the user can inspect/rm it.
        let has_saved_state =
            (!info.cloned_from.is_empty() && dir.join("workspace").is_dir()) || !info.layers.is_empty();
        if has_saved_state {
            if let Err(e) = sweep_box_cgroup(&dir) {
                if e.kind() != io::ErrorKind::WouldBlock && first_err.is_none() {
                    first_err = Some(e);
                }
                continue;
            }
            net::wipe_secrets_on_disk(&dir);
            let _ = std::fs::remove_file(dir.join("sock"));
            let _ = super::wire::update_info(&dir, |b| {
                b.stopped = true;
                Ok(())
            });
            continue;
        }
        if let Err(e) = sweep_box_cgroup(&dir) {
            if e.kind() != io::ErrorKind::WouldBlock && first_err.is_none() {
                first_err = Some(e);
            }
            continue;
        }
        net::wipe_secrets_on_disk(&dir);
        if std::fs::remove_dir_all(&dir).is_ok() {
            reaped += 1;
        }
    }
    if let Some(err) = first_err {
        return Err(err);
    }
    Ok(reaped)
}

/// On Linux, kills every leftover container process inside a dead box's
/// per-box cgroup (`/sys/fs/cgroup/kiri-boxes/box-<id>`), waits for
/// `cgroup.events` to explicitly report `populated 0`, unmounts any leftover
/// overlay/shm mounts under `<dir>/agent-data`, and removes the cgroup tree.
/// Holds `serve.lock` atomically for the entire sweep so no competing `serve`
/// process can start in the same box directory while tearing down.
/// Returns `Err` if the box is live, `box.cgroup` is invalid, `cgroup.events`
/// is unreadable/malformed, processes survive, or unmounting fails.
#[cfg(target_os = "linux")]
pub(crate) fn sweep_box_cgroup(dir: &Path) -> io::Result<()> {
    // Hold `serve.lock` atomically whenever `dir` exists so no competing
    // `serve` process can start while we tear down. When `dir` is already gone
    // (e.g. after a normal or forced `serve` exit removed it), skip only the
    // lock and STILL verify/sweep the deterministic `box-<id>` fallback cgroup.
    let _sweep_lock = if dir.exists() {
        Some(acquire_serve_lock(dir).map_err(|e| {
            io::Error::new(
                e.kind(),
                format!("sandbox at {} is still alive; refusing to sweep active cgroup", dir.display()),
            )
        })?)
    } else {
        None
    };
    let expected_id = dir.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let record = dir.join("agent-data").join("box.cgroup");
    let target_cg: Option<PathBuf> = match std::fs::read_to_string(&record) {
        Ok(raw) => {
            let cg = PathBuf::from(raw.trim());
            if !is_safe_box_cgroup_path(&cg, expected_id) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("refusing invalid box.cgroup record {} for box {expected_id}", cg.display()),
                ));
            }
            Some(cg)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            // If `kiri-init --box` was killed before writing `box.cgroup`, check
            // the deterministic default cgroup path for this box ID.
            let default_cg = PathBuf::from(format!("/sys/fs/cgroup/kiri-boxes/box-{expected_id}"));
            if !is_safe_box_cgroup_path(&default_cg, expected_id) {
                None
            } else {
                match std::fs::symlink_metadata(&default_cg) {
                    Ok(m) if m.is_dir() && !m.file_type().is_symlink() => Some(default_cg),
                    Ok(_) => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("fallback sandbox cgroup {} is not a real directory", default_cg.display()),
                        ));
                    }
                    Err(me) if me.kind() == io::ErrorKind::NotFound => None,
                    Err(me) => return Err(me),
                }
            }
        }
        Err(e) => {
            return Err(io::Error::new(
                e.kind(),
                format!("could not read {}: {e}", record.display()),
            ));
        }
    };
    if let Some(cg) = target_cg {
        match std::fs::symlink_metadata(&cg) {
            Ok(m) if m.is_dir() && !m.file_type().is_symlink() => {
                kill_cgroup_tree(&cg)?;
                let mut populated = true;
                for _ in 0..150 {
                    if !cgroup_is_populated(&cg)? {
                        populated = false;
                        break;
                    }
                    kill_cgroup_tree(&cg)?;
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                if populated {
                    return Err(io::Error::other(format!(
                        "processes still alive in sandbox cgroup {}",
                        cg.display()
                    )));
                }
                remove_cgroup_tree(&cg);
            }
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("sandbox cgroup path {} is not a real directory", cg.display()),
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let _ = std::fs::remove_file(&record);
    }
    // Detach any leftover overlay/shm/bind mounts under `dir/agent-data` so
    // `remove_dir_all` never fails with EBUSY after a double SIGKILL.
    unmount_under(&dir.join("agent-data"))?;
    Ok(())
}

#[cfg(any(target_os = "linux", test))]
fn is_cgroup_gone(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ENODEV)
}

#[cfg(any(target_os = "linux", test))]
fn kill_cgroup_tree(cg: &Path) -> io::Result<()> {
    match std::fs::read_dir(cg) {
        Ok(entries) => {
            for e in entries.flatten() {
                let p = e.path();
                if std::fs::symlink_metadata(&p)
                    .is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
                {
                    kill_cgroup_tree(&p)?;
                }
            }
        }
        Err(e) if is_cgroup_gone(&e) => return Ok(()),
        Err(e) => return Err(e),
    }
    // Open WITHOUT O_CREAT: cgroupfs rejects O_CREAT with EACCES on kernels
    // before 5.14 that lack `cgroup.kill`, whereas write-only open returns ENOENT.
    match std::fs::OpenOptions::new().write(true).open(cg.join("cgroup.kill")) {
        Ok(mut f) => match std::io::Write::write_all(&mut f, b"1") {
            Ok(()) => Ok(()),
            Err(e) if is_cgroup_gone(&e) => Ok(()),
            Err(e) => Err(e),
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            // Distinguish a vanished cgroup from a pre-5.14 kernel lacking `cgroup.kill`.
            match std::fs::symlink_metadata(cg) {
                Err(me) if is_cgroup_gone(&me) => Ok(()),
                Err(me) => Err(me),
                Ok(_) => freeze_and_kill_cgroup(cg),
            }
        }
        Err(e) if e.raw_os_error() == Some(libc::ENODEV) => Ok(()),
        Err(e) => Err(e),
    }
}

/// Pre-5.14 kernel fallback when `cgroup.kill` is absent: freeze the cgroup
/// (`cgroup.freeze = 1`), wait until `cgroup.events` confirms `frozen 1` (so
/// member tasks cannot fork or exit and recycle a PID), SIGKILL every PID in
/// `cgroup.procs`, then thaw so killed tasks can exit cleanly. Fails closed if
/// freezing fails or never completes.
#[cfg(any(target_os = "linux", test))]
fn freeze_and_kill_cgroup(cg: &Path) -> io::Result<()> {
    let freeze_path = cg.join("cgroup.freeze");
    let thaw = || {
        if let Ok(mut f) = std::fs::OpenOptions::new().write(true).open(&freeze_path) {
            let _ = std::io::Write::write_all(&mut f, b"0");
        }
    };
    match std::fs::OpenOptions::new().write(true).open(&freeze_path) {
        Ok(mut f) => match std::io::Write::write_all(&mut f, b"1") {
            Ok(()) => {}
            Err(e) if is_cgroup_gone(&e) => return Ok(()),
            Err(e) => return Err(e),
        },
        Err(e) if is_cgroup_gone(&e) => {
            return match std::fs::symlink_metadata(cg) {
                Err(me) if is_cgroup_gone(&me) => Ok(()),
                Err(me) => Err(me),
                Ok(_) => Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    format!("{}/cgroup.freeze unavailable on pre-5.14 kernel; refusing unsafe PID kill", cg.display()),
                )),
            };
        }
        Err(e) => return Err(e),
    }

    // Wait for the kernel to confirm `frozen 1` before reading `cgroup.procs`
    // so PIDs cannot be recycled while we signal them.
    let mut frozen = false;
    for _ in 0..100 {
        match std::fs::read_to_string(cg.join("cgroup.events")) {
            Ok(text) => {
                if text.lines().any(|l| l.trim() == "frozen 1") {
                    frozen = true;
                    break;
                }
            }
            Err(e) if is_cgroup_gone(&e) => {
                if std::fs::symlink_metadata(cg).is_err_and(|me| is_cgroup_gone(&me)) {
                    return Ok(());
                }
                thaw();
                return Err(e);
            }
            Err(e) => {
                thaw();
                return Err(e);
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    if !frozen {
        thaw();
        return Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!("timed out waiting for {} to freeze before signaling PIDs", cg.display()),
        ));
    }

    let kill_res = match std::fs::read_to_string(cg.join("cgroup.procs")) {
        Ok(procs) => {
            for line in procs.lines() {
                if let Ok(pid) = line.trim().parse::<i32>()
                    && pid > 1
                {
                    // SAFETY: sending SIGKILL to a verified member PID of a frozen dead sandbox cgroup.
                    let rc = unsafe { libc::kill(pid, libc::SIGKILL) };
                    if rc != 0 {
                        let err = io::Error::last_os_error();
                        if err.raw_os_error() != Some(libc::ESRCH) {
                            thaw();
                            return Err(err);
                        }
                    }
                }
            }
            Ok(())
        }
        Err(e) if is_cgroup_gone(&e) => Ok(()),
        Err(e) => Err(e),
    };
    thaw();
    kill_res
}

#[cfg(target_os = "linux")]
fn remove_cgroup_tree(cg: &Path) {
    if let Ok(entries) = std::fs::read_dir(cg) {
        for e in entries.flatten() {
            let p = e.path();
            if std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink()) {
                remove_cgroup_tree(&p);
            }
        }
    }
    let _ = std::fs::remove_dir(cg);
}

#[cfg(any(target_os = "linux", test))]
fn parse_cgroup_populated(text: &str) -> io::Result<bool> {
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed == "populated 0" {
            return Ok(false);
        }
        if trimmed == "populated 1" {
            return Ok(true);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidData,
        "malformed cgroup.events (missing populated field)",
    ))
}

#[cfg(target_os = "linux")]
fn cgroup_is_populated(cg: &Path) -> io::Result<bool> {
    match std::fs::read_to_string(cg.join("cgroup.events")) {
        Ok(text) => parse_cgroup_populated(&text),
        Err(e) if is_cgroup_gone(&e) => match std::fs::symlink_metadata(cg) {
            Err(me) if is_cgroup_gone(&me) => Ok(false),
            Err(me) => Err(me),
            Ok(_) => Err(io::Error::new(
                e.kind(),
                format!("{}/cgroup.events missing while cgroup still exists", cg.display()),
            )),
        },
        Err(e) => Err(io::Error::new(
            e.kind(),
            format!("could not read {}/cgroup.events: {e}", cg.display()),
        )),
    }
}

#[cfg(target_os = "linux")]
fn unmount_under(prefix: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let canon = match std::fs::canonicalize(prefix) {
        Ok(p) => p,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let info = std::fs::read_to_string("/proc/self/mountinfo")?;
    let mut targets: Vec<PathBuf> = Vec::new();
    for line in info.lines() {
        let Some(mp) = line.split_whitespace().nth(4) else {
            continue;
        };
        let unescaped = mp
            .replace("\\040", " ")
            .replace("\\011", "\t")
            .replace("\\012", "\n")
            .replace("\\134", "\\");
        let p = PathBuf::from(unescaped);
        if p == canon || p.starts_with(&canon) {
            targets.push(p);
        }
    }
    // Unmount deepest paths first so parent mounts detach cleanly.
    targets.sort_by(|a, b| b.as_os_str().len().cmp(&a.as_os_str().len()));
    for t in targets {
        let cs = CString::new(t.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in mount path"))?;
        // SAFETY: valid NUL-terminated path for lazy unmount of box-private mount.
        let rc = unsafe { libc::umount2(cs.as_ptr(), libc::MNT_DETACH) };
        if rc != 0 {
            let err = io::Error::last_os_error();
            if !matches!(err.raw_os_error(), Some(libc::EINVAL) | Some(libc::ENOENT)) {
                return Err(io::Error::new(
                    err.kind(),
                    format!("umount2 {} failed: {err}", t.display()),
                ));
            }
        }
    }
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn sweep_box_cgroup(_dir: &Path) -> io::Result<()> {
    Ok(())
}

/// Validates that a recorded Linux box cgroup path is strictly `box-<expected_id>`
/// directly beneath `<cgroup2_root>/kiri-boxes/` with no `..` components,
/// preventing PID reuse or path tampering from ever targeting another box.
#[cfg(any(target_os = "linux", test))]
fn is_safe_box_cgroup_path(cg: &Path, expected_id: &str) -> bool {
    if expected_id.is_empty()
        || !expected_id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return false;
    }
    if !cg.is_absolute()
        || cg
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return false;
    }
    let expected_name = format!("box-{expected_id}");
    if cg.file_name().and_then(|n| n.to_str()) != Some(expected_name.as_str()) {
        return false;
    }
    let Some(parent) = cg.parent() else {
        return false;
    };
    parent.file_name().and_then(|n| n.to_str()) == Some("kiri-boxes")
        && parent
            .parent()
            .is_some_and(|root| root.starts_with("/sys/fs/cgroup"))
}

fn serve_command(exe: &Path, id: &str) -> std::process::Command {
    let resolved = exe.canonicalize().unwrap_or_else(|_| exe.to_path_buf());
    let mut cmd = std::process::Command::new(&resolved);
    // When invoked through a `kbx` symlink (macOS preserves the symlink path in
    // `current_exe()`) or a hardlink/copy named `kbx`, force argv[0] to `kiri`
    // so `box serve <id>` never re-enters `kbx` multicall dispatch.
    cmd.arg0("kiri");
    cmd.args(["box", "serve", id]);
    cmd
}

/// Makes the box's folder and starts its serve process in its own session.
pub fn start_box(info: &BoxInfo) -> io::Result<(PathBuf, std::process::Child)> {
    let root = root()?;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&root)?;
    let dir = root.join(&info.id);
    if !dir.is_dir() {
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
    }
    // Preserve any existing `box.json` (e.g., policy edits made while stopped)
    // when restarting a stopped box; only write `box.json` for brand-new boxes.
    if !dir.join("box.json").exists() {
        if info.pooled {
            write_info_nosync(&dir, info)?;
        } else {
            write_info(&dir, info)?;
        }
    }
    let log = File::create(dir.join("log"))?;
    let mut cmd = serve_command(&std::env::current_exe()?, &info.id);
    cmd.stdin(std::process::Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    // SAFETY: setsid is async-signal-safe and touches nothing else.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        })
    };
    let mut child = cmd.spawn()?;
    if let Err(e) = std::fs::write(dir.join("pid"), child.id().to_string()) {
        let _ = child.kill();
        let _ = child.wait();
        let _ = sweep_box_cgroup(&dir);
        return Err(e);
    }
    Ok((dir, child))
}

pub(crate) fn effective_isolation<'a>(dir: &Path, info: &'a BoxInfo) -> &'a str {
    if !info.isolation.is_empty() {
        &info.isolation
    } else if cfg!(target_os = "linux") && dir.join("agent-data").exists() {
        "linux-namespace"
    } else {
        "microvm"
    }
}

fn claim_in(
    root: &Path,
    want: &BoxInfo,
    want_iso: crate::guest::BoxIsolationWant,
    durable: bool,
) -> io::Result<Option<(PathBuf, BoxInfo)>> {
    if !boot_plain(want) {
        return Ok(None);
    }
    // Prefer an exact preferred-backend warm box first (e.g. "microvm" over
    // "linux-namespace" in `AutoPrefer`), falling back to any accepted warm box.
    let mut candidates = all_boxes_in(root)?;
    let preferred = want_iso.preferred();
    candidates.sort_by_key(|(dir, info)| {
        let iso = effective_isolation(dir, info);
        (if iso == preferred { 0u8 } else { 1u8 }, info.created)
    });
    for (dir, info) in candidates {
        let actual_iso = effective_isolation(&dir, &info).to_owned();
        // When EROFS is explicitly disabled (benchmarking/debugging), skip
        // claiming warm microVM boxes that may already have an EROFS base disk.
        if actual_iso == "microvm" && !super::erofs::enabled() {
            continue;
        }
        if !info.pooled
            || !same_kind(&info, &want.image, want.cpus, want.memory_mib)
            || !want_iso.accepts(&actual_iso)
        {
            continue;
        }
        if std::fs::rename(dir.join("free"), dir.join("claimed")).is_err() {
            continue;
        }
        let claimed_path = dir.join("claimed");
        // Stamp the claim time and hold an exclusive flock on `claimed` until
        // `box.json` flips `pooled = false`, so a concurrent `refill()` never
        // mistakes an active claim of an old warm VM for an abandoned claim.
        let _claim_guard = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&claimed_path)
            .ok()
            .map(|mut f| {
                // SAFETY: exclusive flock on an owned descriptor.
                let _ = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) };
                let _ = f.set_len(0);
                let _ = std::io::Write::write_all(&mut f, now_secs().to_string().as_bytes());
                f
            });
        if connect(&dir).is_err() {
            // Never delete a pooled box whose serve process is still alive;
            // return it to `free` so pool refill/claiming does not leak it.
            if !alive(&dir) {
                if sweep_box_cgroup(&dir).is_ok() {
                    net::wipe_secrets_on_disk(&dir);
                    let _ = std::fs::remove_dir_all(&dir);
                }
            } else {
                let _ = std::fs::rename(&claimed_path, dir.join("free"));
            }
            continue;
        }
        // Re-read `box.json` AFTER acquiring `claimed` and connecting so a
        // concurrent `auto` fallback write by `serve` (e.g. `microvm` ->
        // `linux-namespace`) is never overwritten with stale metadata or
        // claimed by a strict `Exact("microvm")` caller.
        let latest = match read_info(&dir) {
            Ok(i) => i,
            Err(_) => {
                if alive(&dir) {
                    let _ = std::fs::rename(&claimed_path, dir.join("free"));
                }
                continue;
            }
        };
        let fresh_iso = effective_isolation(&dir, &latest).to_owned();
        if !latest.pooled
            || !same_kind(&latest, &want.image, want.cpus, want.memory_mib)
            || !want_iso.accepts(&fresh_iso)
        {
            if latest.pooled && alive(&dir) {
                let _ = std::fs::rename(&claimed_path, dir.join("free"));
            } else {
                let _ = std::fs::remove_file(&claimed_path);
            }
            continue;
        }
        let mine = BoxInfo {
            id: latest.id.clone(),
            pooled: false,
            created: now_secs(),
            isolation: fresh_iso,
            ..want.clone()
        };
        if durable {
            write_info(&dir, &mine)?;
        } else {
            write_info_nosync(&dir, &mine)?;
        }
        let _ = std::fs::remove_file(&claimed_path);
        return Ok(Some((dir, mine)));
    }
    Ok(None)
}

pub fn claim(want: &BoxInfo, durable: bool) -> io::Result<Option<(PathBuf, BoxInfo)>> {
    let want_iso = crate::guest::requested_box_isolation_want()?;
    claim_in(&root()?, want, want_iso, durable)
}

pub fn refill(conf: &PoolConf, stop: impl Fn(&Path) -> io::Result<()>) -> io::Result<()> {
    let want_iso = crate::guest::requested_box_isolation_want()?;
    let root = root()?;
    refill_in(&root, conf, want_iso, stop, start_box)
}

fn claim_age_secs(claimed: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(claimed).ok()?;
    let ctime_secs = u64::try_from(meta.ctime()).unwrap_or(0);
    // `rename(2)` atomically updates `st_ctime` (unlike `st_mtime`), and
    // `claim()` also writes its Unix timestamp into `claimed`. Take the newer
    // of the two so a warm VM that waited hours in the pool is never treated
    // as stale the moment it is claimed.
    let stamped = std::fs::read_to_string(claimed)
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let claimed_at = ctime_secs.max(stamped);
    if claimed_at == 0 {
        return None;
    }
    Some(now_secs().saturating_sub(claimed_at))
}

fn refill_in<FStop, FStart>(
    root: &Path,
    conf: &PoolConf,
    want_iso: crate::guest::BoxIsolationWant,
    stop: FStop,
    mut start: FStart,
) -> io::Result<()>
where
    FStop: Fn(&Path) -> io::Result<()>,
    FStart: FnMut(&BoxInfo) -> io::Result<(PathBuf, std::process::Child)>,
{
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(root)?;
    let lock = File::create(root.join("pool.lock"))?;
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Ok(());
    }
    let mut waiting = 0;
    for (dir, info) in all_boxes_in(root)? {
        if !info.pooled {
            continue;
        }
        let claimed = dir.join("claimed");
        if claimed.exists() {
            // Re-read box.json first so a claim that finished while `refill`
            // was iterating its directory snapshot is never treated as pooled.
            let Ok(latest) = read_info(&dir) else {
                continue;
            };
            if !latest.pooled {
                let _ = std::fs::remove_file(&claimed);
                continue;
            }
            if !alive(&dir) {
                if sweep_box_cgroup(&dir).is_ok() {
                    net::wipe_secrets_on_disk(&dir);
                    let _ = std::fs::remove_dir_all(&dir);
                }
                continue;
            }
            // Hold a non-blocking exclusive flock on `claimed` to serialize
            // recovery against any live `claim()` in progress.
            let Ok(claim_f) = OpenOptions::new().read(true).open(&claimed) else {
                continue;
            };
            // SAFETY: non-blocking exclusive flock on an owned descriptor.
            if unsafe { libc::flock(claim_f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                continue;
            }
            // Re-check `box.json` under the lock in case `claim()` just finished.
            let Ok(latest) = read_info(&dir) else {
                continue;
            };
            if !latest.pooled {
                let _ = std::fs::remove_file(&claimed);
                continue;
            }
            // Recover pooled VMs abandoned by a claimer that crashed between
            // renaming `free` -> `claimed` and writing the claimed `box.json`.
            if !claim_age_secs(&claimed).is_some_and(|age| age >= 60) {
                continue;
            }
            if conf.fits(&latest) && want_iso.accepts(effective_isolation(&dir, &latest)) && waiting < conf.size {
                if std::fs::rename(&claimed, dir.join("free")).is_ok() {
                    waiting += 1;
                }
            } else {
                let _ = stop(&dir);
            }
            continue;
        }
        if !alive(&dir) {
            if sweep_box_cgroup(&dir).is_ok() {
                net::wipe_secrets_on_disk(&dir);
                let _ = std::fs::remove_dir_all(&dir);
            }
        } else if !conf.fits(&info) || !want_iso.accepts(effective_isolation(&dir, &info)) || waiting >= conf.size {
            if std::fs::rename(dir.join("free"), dir.join("claimed")).is_ok() {
                let _ = stop(&dir);
            }
        } else {
            waiting += 1;
        }
    }
    for _ in waiting..conf.size {
        let info = BoxInfo {
            id: crate::run::new_id(),
            image: conf.image.clone(),
            cpus: conf.cpus,
            memory_mib: conf.memory_mib,
            created: now_secs(),
            pooled: true,
            isolation: want_iso.preferred().to_owned(),
            ..Default::default()
        };
        start(&info)?;
    }
    Ok(())
}

pub fn counts() -> (usize, usize) {
    let (mut ready, mut booting) = (0, 0);
    for (dir, info) in all_boxes().unwrap_or_default() {
        if info.pooled && !dir.join("claimed").exists() {
            if dir.join("free").exists() {
                ready += 1
            } else {
                booting += 1
            }
        }
    }
    (ready, booting)
}

pub fn pull(conf: &PoolConf) -> io::Result<()> {
    if conf.size > 0 {
        super::store::resolve_image(&conf.image)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_box_with_a_hostname_or_custom_limits_never_comes_from_the_pool() {
        let pool = BoxInfo {
            image: "alpine".into(),
            cpus: 2,
            memory_mib: 1024,
            ..Default::default()
        };
        assert!(same_kind(&pool, "alpine", 2, 1024));
        assert!(!same_kind(&pool, "alpine", 1, 1024));
        assert!(!same_kind(&pool, "ubuntu", 2, 1024));
        let named = BoxInfo { hostname: "web".into(), ..pool.clone() };
        assert!(!same_kind(&named, "alpine", 2, 1024));
        let mounted = BoxInfo {
            mounts: vec![super::super::wire::Mount {
                host: "/tmp".into(),
                path: "/w".into(),
                rw: false,
            }],
            ..pool.clone()
        };
        assert!(!same_kind(&mounted, "alpine", 2, 1024));
        let snap = BoxInfo { layers: vec!["sha256:00".into()], ..pool.clone() };
        assert!(!same_kind(&snap, "alpine", 2, 1024));
        let ro_root = BoxInfo { read_only_rootfs: true, ..pool.clone() };
        assert!(!same_kind(&ro_root, "alpine", 2, 1024));
        let custom_pids = BoxInfo { pids_max: 64, ..pool };
        assert!(!same_kind(&custom_pids, "alpine", 2, 1024));
    }

    #[test]
    fn orphan_reaper_uses_flock_liveness_and_preserves_stopped_and_locked_boxes() {
        let root = std::env::temp_dir().join(format!("kiri-box-reaper-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        // 1. Dead orphan with stale unlocked serve.lock (even if pid were reused!) -> wiped.
        let dead_dir = root.join("dead-orphan");
        std::fs::create_dir_all(&dead_dir).unwrap();
        write_info(
            &dead_dir,
            &BoxInfo {
                id: "dead-orphan".into(),
                name: "dead-orphan".into(),
                image: "alpine".into(),
                cpus: 2,
                memory_mib: 1024,
                created: 1,
                ..Default::default()
            },
        )
        .unwrap();
        // Create unlocked serve.lock AND write current PID to simulate PID reuse.
        File::create(dead_dir.join("serve.lock")).unwrap();
        std::fs::write(dead_dir.join("pid"), std::process::id().to_string()).unwrap();
        std::fs::write(dead_dir.join("secrets.json"), b"super-secret").unwrap();
        std::fs::write(dead_dir.join("ca-key.pem"), b"private-key").unwrap();

        // 2. Deliberately stopped box -> preserved, stale sock removed.
        let stopped_dir = root.join("stopped-box");
        std::fs::create_dir_all(&stopped_dir).unwrap();
        write_info(
            &stopped_dir,
            &BoxInfo {
                id: "stopped-box".into(),
                name: "stopped-box".into(),
                image: "alpine".into(),
                cpus: 2,
                memory_mib: 1024,
                created: 1,
                stopped: true,
                ..Default::default()
            },
        )
        .unwrap();
        File::create(stopped_dir.join("serve.lock")).unwrap();
        std::fs::write(stopped_dir.join("sock"), b"").unwrap();

        // 3. Live box holding exclusive serve.lock -> untouched.
        let live_dir = root.join("live-box");
        std::fs::create_dir_all(&live_dir).unwrap();
        write_info(
            &live_dir,
            &BoxInfo {
                id: "live-box".into(),
                name: "live-box".into(),
                image: "alpine".into(),
                cpus: 2,
                memory_mib: 1024,
                created: now_secs(),
                ..Default::default()
            },
        )
        .unwrap();
        let _held_lock = acquire_serve_lock(&live_dir).unwrap();

        // 4. Crashed cloned box holding workspace edits -> NOT deleted; marked stopped.
        let crashed_clone_dir = root.join("crashed-clone");
        std::fs::create_dir_all(crashed_clone_dir.join("workspace")).unwrap();
        std::fs::write(crashed_clone_dir.join("workspace/work.txt"), b"agent edits").unwrap();
        write_info(
            &crashed_clone_dir,
            &BoxInfo {
                id: "crashed-clone".into(),
                name: "crashed-clone".into(),
                image: "alpine".into(),
                cpus: 2,
                memory_mib: 1024,
                created: 1,
                cloned_from: "/Users/me/project".into(),
                ..Default::default()
            },
        )
        .unwrap();
        File::create(crashed_clone_dir.join("serve.lock")).unwrap();
        std::fs::write(crashed_clone_dir.join("sock"), b"").unwrap();
        std::fs::write(crashed_clone_dir.join("secrets.json"), b"orphan-secret").unwrap();
        std::fs::write(crashed_clone_dir.join("ca-key.pem"), b"orphan-key").unwrap();

        // 5. Crashed box that previously saved layers (e.g. stopped then started,
        //    then host rebooted) -> NOT deleted; marked stopped so `start` works.
        let crashed_layered_dir = root.join("crashed-layered");
        std::fs::create_dir_all(&crashed_layered_dir).unwrap();
        write_info(
            &crashed_layered_dir,
            &BoxInfo {
                id: "crashed-layered".into(),
                name: "crashed-layered".into(),
                image: "alpine".into(),
                cpus: 2,
                memory_mib: 1024,
                created: 1,
                layers: vec!["sha256:deadbeef".into()],
                ..Default::default()
            },
        )
        .unwrap();
        File::create(crashed_layered_dir.join("serve.lock")).unwrap();
        std::fs::write(crashed_layered_dir.join("sock"), b"").unwrap();

        let reaped = reap_orphans_in(&root).unwrap();
        assert_eq!(reaped, 1);
        assert!(!dead_dir.exists(), "unlocked dead orphan must be reaped even on PID reuse");
        assert!(stopped_dir.exists(), "deliberately stopped box must be kept");
        assert!(!stopped_dir.join("sock").exists(), "stale sock must be cleaned");
        assert!(live_dir.exists(), "locked live box must stay intact");
        assert!(
            crashed_clone_dir.join("workspace/work.txt").exists(),
            "crashed cloned box workspace must not be deleted by orphan reaper"
        );
        assert!(!crashed_clone_dir.join("sock").exists());
        assert!(!crashed_clone_dir.join("secrets.json").exists(), "orphaned credentials must be wiped");
        assert!(!crashed_clone_dir.join("ca-key.pem").exists(), "orphaned CA key must be wiped");
        assert!(read_info(&crashed_clone_dir).unwrap().stopped);
        assert!(
            crashed_layered_dir.exists(),
            "crashed box with saved layers must not be deleted by orphan reaper"
        );
        assert!(!crashed_layered_dir.join("sock").exists());
        assert!(read_info(&crashed_layered_dir).unwrap().stopped);

        drop(_held_lock);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn safe_box_cgroup_path_validator_only_accepts_matching_box_id() {
        assert!(is_safe_box_cgroup_path(
            Path::new("/sys/fs/cgroup/kiri-boxes/box-a1b2c3d4e5f6"),
            "a1b2c3d4e5f6"
        ));
        assert!(is_safe_box_cgroup_path(
            Path::new("/sys/fs/cgroup/unified/kiri-boxes/box-abc123"),
            "abc123"
        ));
        // Mismatched box ID must be refused so PID/record reuse cannot kill another box.
        assert!(!is_safe_box_cgroup_path(
            Path::new("/sys/fs/cgroup/kiri-boxes/box-other999"),
            "abc123"
        ));
        assert!(!is_safe_box_cgroup_path(Path::new("/sys/fs/cgroup/kiri"), "kiri"));
        assert!(!is_safe_box_cgroup_path(Path::new("/sys/fs/cgroup/kiri-boxes"), "kiri-boxes"));
        assert!(!is_safe_box_cgroup_path(Path::new("/sys/fs/cgroup/kiri-boxes/box-"), ""));
        assert!(!is_safe_box_cgroup_path(
            Path::new("/sys/fs/cgroup/kiri-boxes/box-12/../other"),
            "other"
        ));
        assert!(!is_safe_box_cgroup_path(Path::new("/tmp/kiri-boxes/box-1234"), "1234"));
    }

    #[test]
    fn parse_cgroup_populated_rejects_empty_and_malformed_events() {
        assert!(!parse_cgroup_populated("populated 0\nfrozen 0\n").unwrap());
        assert!(parse_cgroup_populated("populated 1\nfrozen 0\n").unwrap());
        assert!(parse_cgroup_populated("").is_err());
        assert!(parse_cgroup_populated("frozen 0\n").is_err());
    }

    #[test]
    fn kill_cgroup_tree_falls_back_when_cgroup_kill_is_absent() {
        let cg = std::env::temp_dir().join(format!("kiri-cg-pre514-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cg);
        std::fs::create_dir_all(&cg).unwrap();
        std::fs::write(cg.join("cgroup.freeze"), "0\n").unwrap();
        std::fs::write(cg.join("cgroup.events"), "populated 0\nfrozen 1\n").unwrap();
        std::fs::write(cg.join("cgroup.procs"), "").unwrap();

        kill_cgroup_tree(&cg).unwrap();
        // Must NOT create `cgroup.kill` (proves O_CREAT is not used).
        assert!(!cg.join("cgroup.kill").exists());
        // Must leave cgroup thawed after freeze-and-kill.
        assert_eq!(std::fs::read_to_string(cg.join("cgroup.freeze")).unwrap().trim(), "0");

        // Missing cgroup.freeze must fail closed rather than killing unfrozen PIDs.
        std::fs::remove_file(cg.join("cgroup.freeze")).unwrap();
        assert!(kill_cgroup_tree(&cg).is_err());

        let _ = std::fs::remove_dir_all(&cg);
    }

    #[test]
    fn refill_never_reclaims_freshly_claimed_old_warm_vm() {
        let root = std::env::temp_dir().join(format!("kiri-pool-claim-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("warm-vm");
        std::fs::create_dir_all(&dir).unwrap();
        write_info(
            &dir,
            &BoxInfo {
                id: "warm-vm".into(),
                image: "alpine".into(),
                cpus: 2,
                memory_mib: 1024,
                created: now_secs().saturating_sub(600),
                pooled: true,
                ..Default::default()
            },
        )
        .unwrap();
        let _live = acquire_serve_lock(&dir).unwrap();

        // Simulate a warm VM whose `free` marker has an mtime 10 minutes old.
        let free_path = dir.join("free");
        File::create(&free_path).unwrap();
        let ten_min_ago = libc::timespec {
            tv_sec: (now_secs().saturating_sub(600)) as libc::time_t,
            tv_nsec: 0,
        };
        let times = [ten_min_ago, ten_min_ago];
        let free_cs = std::ffi::CString::new(free_path.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: valid path and timespec pair for utimensat.
        assert_eq!(unsafe { libc::utimensat(libc::AT_FDCWD, free_cs.as_ptr(), times.as_ptr(), 0) }, 0);

        // Claimer renames `free` -> `claimed` (preserves old mtime, updates ctime).
        std::fs::rename(&free_path, dir.join("claimed")).unwrap();

        // Running `refill` with size 0 must NOT stop it, and with size 1 must NOT revert to `free`.
        let stopped = std::cell::Cell::new(false);
        let conf0 = PoolConf { size: 0, ..Default::default() };
        refill_in(
            &root,
            &conf0,
            crate::guest::BoxIsolationWant::Exact("microvm"),
            |_| {
                stopped.set(true);
                Ok(())
            },
            |_| unreachable!("size 0 never starts boxes"),
        )
        .unwrap();
        assert!(!stopped.get(), "freshly claimed warm VM must not be stopped by refill");
        assert!(dir.join("claimed").exists());
        assert!(!dir.join("free").exists());

        let conf1 = PoolConf { size: 1, ..Default::default() };
        let started = std::cell::Cell::new(0usize);
        let _ = refill_in(
            &root,
            &conf1,
            crate::guest::BoxIsolationWant::Exact("microvm"),
            |_| {
                stopped.set(true);
                Ok(())
            },
            |_| {
                started.set(started.get() + 1);
                Err(io::Error::other("stop after counting"))
            },
        );
        assert!(!stopped.get());
        assert!(!dir.join("free").exists(), "freshly claimed warm VM must not be reverted to free");
        assert_eq!(started.get(), 1, "refill should treat the active claim as unavailable and start a replacement");

        drop(_live);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn pool_claim_and_refill_never_cross_isolation_backends() {
        let root = std::env::temp_dir().join(format!("kiri-pool-iso-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("warm-ns");
        std::fs::create_dir_all(&dir).unwrap();
        write_info(
            &dir,
            &BoxInfo {
                id: "warm-ns".into(),
                image: "alpine".into(),
                cpus: 2,
                memory_mib: 1024,
                created: now_secs(),
                pooled: true,
                isolation: "linux-namespace".into(),
                ..Default::default()
            },
        )
        .unwrap();
        let _live = acquire_serve_lock(&dir).unwrap();
        File::create(dir.join("free")).unwrap();

        let want = BoxInfo {
            image: "alpine".into(),
            cpus: 2,
            memory_mib: 1024,
            ..Default::default()
        };
        // Strict microvm request (KIRI_BOX_BACKEND=kvm) must NEVER claim a warm linux-namespace box.
        assert!(
            claim_in(&root, &want, crate::guest::BoxIsolationWant::Exact("microvm"), false)
                .unwrap()
                .is_none()
        );
        assert!(dir.join("free").exists(), "mismatched warm box must remain unclaimed");

        // Auto mode (AutoPrefer("microvm")) keeps an already-warm linux-namespace fallback box
        // instead of throwing it away in an infinite cold-boot loop.
        let stopped_auto = std::cell::Cell::new(false);
        let conf = PoolConf { size: 1, ..Default::default() };
        refill_in(
            &root,
            &conf,
            crate::guest::BoxIsolationWant::AutoPrefer("microvm"),
            |_| {
                stopped_auto.set(true);
                Ok(())
            },
            |_| unreachable!("warm fallback box satisfies size 1 in auto mode"),
        )
        .unwrap();
        assert!(!stopped_auto.get(), "auto mode refill must keep a live fallback warm box");

        // Strict microvm refill stops the mismatched linux-namespace box and starts a microvm replacement.
        let stopped = std::cell::Cell::new(false);
        let started_iso = std::cell::RefCell::new(String::new());
        let _ = refill_in(
            &root,
            &conf,
            crate::guest::BoxIsolationWant::Exact("microvm"),
            |_| {
                stopped.set(true);
                Ok(())
            },
            |info| {
                *started_iso.borrow_mut() = info.isolation.clone();
                Err(io::Error::other("stop after recording"))
            },
        );
        assert!(stopped.get(), "mismatched isolation pool box must be retired by strict refill");
        assert_eq!(started_iso.borrow().as_str(), "microvm");

        drop(_live);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn serve_command_canonicalizes_kbx_symlink_and_preserves_kiri_argv0() {
        let root = std::env::temp_dir().join(format!("kiri-kbx-serve-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let kiri = root.join("kiri");
        let kbx = root.join("kbx");
        std::fs::write(&kiri, b"bin").unwrap();
        std::os::unix::fs::symlink(&kiri, &kbx).unwrap();

        let cmd = serve_command(&kbx, "box123");
        let want_prog = std::fs::canonicalize(&kiri).unwrap();
        assert_eq!(cmd.get_program(), want_prog.as_os_str());
        let args: Vec<_> = cmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(args, vec!["box", "serve", "box123"]);

        let _ = std::fs::remove_dir_all(&root);
    }
}
