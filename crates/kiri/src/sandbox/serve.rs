//! `kiri box serve ID`: the process that owns one box's microVM.
//!
//! Holds an exclusive `flock` on `dir/serve.lock` for its lifetime, boots the
//! microVM (no network card, no Mac files except explicit per-box shares, no
//! Rosetta), enforces cgroup/rlimit/NO_NEW_PRIVS/optional read-only rootfs
//! hardening, serves the control socket, and executes strict ordered teardown.

use std::collections::{HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use kiri_proto::{Msg, Stream, copy_flags, copy_op, run_flags};
use serde::Serialize;

use super::net::EgressTracker;
use super::wire::{
    BoxInfo, DEFAULT_NOFILE, DEFAULT_PIDS_MAX, DEFAULT_TMPFS_MIB, Request, now_secs, read_frame,
    read_info, root, update_info, write_frame,
};
use crate::daemon::vmlink::{Event, VmLink};
use crate::guest::{BootOptions, Guest};

const MAX_ROUTE_BYTES: usize = 16 << 20; // 16 MiB per command output queue
const MAX_JOB_LOG_BYTES: u64 = 64 << 20; // 64 MiB per background job log
const MAX_HISTORY_BYTES: u64 = 16 << 20; // 16 MiB cap on history.jsonl
const MAX_COMMIT_BYTES: u64 = 4 << 30; // 4 GiB cap on commit blob

enum Out {
    Data(Stream, Vec<u8>),
    Overflow,
    Exit(i32),
    Lost,
}

/// Bounded non-blocking output queue for one command: `kiri-vm-reader` never
/// blocks, host memory stays bounded to `MAX_ROUTE_BYTES`, overflow fails
/// explicitly (never silently drops output), and deadline checks happen BEFORE
/// draining queued data so continuous output never delays `--timeout`.
struct RouteQueue {
    state: Mutex<RouteState>,
    cv: Condvar,
}

struct RouteState {
    q: VecDeque<Out>,
    queued_bytes: usize,
    closed: bool,
}

impl RouteQueue {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(RouteState {
                q: VecDeque::new(),
                queued_bytes: 0,
                closed: false,
            }),
            cv: Condvar::new(),
        })
    }

    fn push_data(&self, stream: Stream, data: Vec<u8>) {
        let mut st = lock(&self.state);
        if st.closed {
            return;
        }
        if st.queued_bytes.saturating_add(data.len()) > MAX_ROUTE_BYTES {
            st.closed = true;
            st.q.push_back(Out::Overflow);
            self.cv.notify_all();
            return;
        }
        st.queued_bytes += data.len();
        st.q.push_back(Out::Data(stream, data));
        self.cv.notify_one();
    }

    fn push_terminal(&self, ev: Out) {
        let mut st = lock(&self.state);
        if !st.closed {
            st.closed = true;
            st.q.push_back(ev);
            self.cv.notify_all();
        }
    }

    fn recv_until(&self, deadline: Option<Instant>) -> Option<Out> {
        let mut st = lock(&self.state);
        loop {
            if let Some(dl) = deadline
                && Instant::now() >= dl
            {
                return None;
            }
            if let Some(item) = st.q.pop_front() {
                if let Out::Data(_, ref d) = item {
                    st.queued_bytes = st.queued_bytes.saturating_sub(d.len());
                }
                return Some(item);
            }
            if st.closed {
                return None;
            }
            match deadline {
                Some(dl) => {
                    let rem = dl.saturating_duration_since(Instant::now());
                    if rem.is_zero() {
                        return None;
                    }
                    let (next, res) = self.cv.wait_timeout(st, rem).unwrap_or_else(|e| e.into_inner());
                    st = next;
                    if res.timed_out() && st.q.is_empty() {
                        return None;
                    }
                }
                None => {
                    st = self.cv.wait(st).unwrap_or_else(|e| e.into_inner());
                }
            }
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct Job {
    id: String,
    argv: Vec<String>,
    started: u64,
    /// None while it runs.
    code: Option<i32>,
}

/// Coordinates primary shutdown election and secondary waiter registration
/// under one mutex so a concurrent `"stop"` / `"halt"` caller cannot observe
/// shutdown without being counted before the primary exits the process.
struct ShutdownState {
    started: bool,
    done: Option<Result<(), String>>,
    waiters: usize,
}

struct ShutdownCoordinator {
    flag: AtomicBool,
    state: Mutex<ShutdownState>,
    cv: Condvar,
}

impl ShutdownCoordinator {
    fn new() -> Self {
        Self {
            flag: AtomicBool::new(false),
            state: Mutex::new(ShutdownState { started: false, done: None, waiters: 0 }),
            cv: Condvar::new(),
        }
    }

    fn is_shutting_down(&self) -> bool {
        self.flag.load(Ordering::Acquire)
    }

    /// Elects the first caller as primary (`true`, leaving `reply` intact).
    /// Later callers register as waiters under the same lock, wait for
    /// `finish`, send their reply on `reply`, and release their waiter count
    /// (`false`).
    fn begin_or_wait(&self, reply: &mut Option<UnixStream>) -> bool {
        let res = {
            let mut st = lock(&self.state);
            if !st.started {
                st.started = true;
                self.flag.store(true, Ordering::Release);
                return true;
            }
            st.waiters += 1;
            while st.done.is_none() {
                st = self.cv.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            st.done.clone().unwrap_or(Ok(()))
        };
        if let Some(ref mut w) = reply.take() {
            send_shutdown_reply(w, &res);
        }
        let mut st = lock(&self.state);
        st.waiters = st.waiters.saturating_sub(1);
        self.cv.notify_all();
        false
    }

    /// Elects the caller as primary without registering as a waiter if another
    /// shutdown is already in progress.
    fn try_begin(&self) -> bool {
        let mut st = lock(&self.state);
        if st.started {
            return false;
        }
        st.started = true;
        self.flag.store(true, Ordering::Release);
        true
    }

    fn finish(&self, res: Result<(), String>) {
        let mut st = lock(&self.state);
        st.done = Some(res);
        self.cv.notify_all();
    }

    fn wait_waiters(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        let mut st = lock(&self.state);
        while st.waiters > 0 {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let (next, res) = self.cv.wait_timeout(st, left).unwrap_or_else(|e| e.into_inner());
            st = next;
            if res.timed_out() {
                break;
            }
        }
    }
}

/// One box: its VM link and everything the request handlers share.
struct Box_ {
    id: String,
    dir: PathBuf,
    link: VmLink,
    routes: Mutex<HashMap<String, Arc<RouteQueue>>>,
    seq: AtomicU64,
    image_env: Vec<String>,
    image_cwd: String,
    image_user: String,
    layers: Vec<String>,
    guest_opts: Vec<String>,
    paused: AtomicBool,
    shutdown: ShutdownCoordinator,
    /// Cached last known-good `BoxInfo` so transient/EMFILE read errors never
    /// reset `max_duration` or `idle_timeout` to 0.
    last_info: Mutex<BoxInfo>,
    /// When the last command started or ended, for the idle timeout.
    active: Mutex<Instant>,
    /// Start of the box's active lifetime (reset while sitting warm in the pool
    /// and on pool claim so `--max-duration` never inherits pre-warm uptime).
    lifetime_start: Mutex<Instant>,
    jobs: Mutex<HashMap<String, Job>>,
    booted: Instant,
    /// Tracks active L7 egress connections for immediate policy revocation and teardown.
    egress: Arc<EgressTracker>,
    /// True when backed by a microVM (macOS VZ/HVF or Linux KVM) rather than
    /// a host-kernel `kiri-init --box` namespace sandbox.
    use_microvm: bool,
    /// True when any host bind mount (including `--clone` workspace) is writable.
    has_rw_mounts: bool,
    /// Held for the lifetime of `serve` (released automatically by OS on exit).
    _serve_lock: File,
}

/// Builds guest cgroup limits from `BoxInfo`:
/// - `memory_max`: 80% of VM RAM (leaving headroom for guest kernel & `kiri-init`)
/// - `swap_max`: `0` (disables swap)
/// - `cpu_quota` / `cpu_period`: caps CPU to `info.cpus`
/// - `pids_max`: fork-bomb protection (default 256)
pub(crate) fn build_guest_limits(info: &BoxInfo) -> kiri_proto::Limits {
    let mem_mib = info.memory_mib.max(256);
    let cap_mib = (mem_mib.saturating_mul(80) / 100).max(128).min(mem_mib);
    let pids_max = if info.pids_max == 0 { DEFAULT_PIDS_MAX } else { info.pids_max };
    let cpus = info.cpus.max(1) as u64;
    kiri_proto::Limits {
        memory_max: cap_mib * 1024 * 1024,
        cpu_quota: cpus * 100_000,
        cpu_period: 100_000,
        cpu_weight: 0,
        pids_max,
        shm_size: 0,
        swap_max: 0,
    }
}

/// Builds guest host options (`RLIMIT_NOFILE = 7` on Linux, plus AppArmor
/// `kiri-default` profile on Linux host-process sandboxes where AppArmor is active).
pub(crate) fn build_guest_opts(info: &BoxInfo, use_microvm: bool) -> io::Result<Vec<String>> {
    let nofile = if info.nofile == 0 { DEFAULT_NOFILE } else { info.nofile };
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut opts = vec![format!("rlimit\t7\t{nofile}\t{nofile}")];
    #[cfg(not(target_os = "linux"))]
    let _ = use_microvm;
    #[cfg(target_os = "linux")]
    if !use_microvm {
        match crate::daemon::apparmor::host() {
            crate::daemon::apparmor::Host::Loaded => {
                opts.push(crate::daemon::apparmor::guest_line(
                    crate::daemon::apparmor::DEFAULT_PROFILE,
                ));
            }
            crate::daemon::apparmor::Host::Failed(why)
            | crate::daemon::apparmor::Host::NoPermission(why) => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("AppArmor profile {} could not be loaded: {why}", crate::daemon::apparmor::DEFAULT_PROFILE),
                ));
            }
            crate::daemon::apparmor::Host::Absent => {}
        }
    }
    Ok(opts)
}

/// Builds guest container run flags: always sets `NO_NEW_PRIVS`, and adds
/// `READONLY_ROOTFS` when requested.
pub(crate) fn build_run_flags(info: &BoxInfo) -> u32 {
    let mut flags = run_flags::NET_HOST | run_flags::STDIN | run_flags::INIT | run_flags::NO_NEW_PRIVS;
    if info.read_only_rootfs {
        flags |= run_flags::READONLY_ROOTFS;
    }
    flags
}

/// Builds container mount lines, adding a bounded `noexec,nosuid,nodev` `/tmp`
/// tmpfs when `read_only_rootfs` is enabled and no explicit `/tmp` mount exists,
/// plus an optional read-only CA directory mount at `/run/kiri-box-ca`.
///
/// Inside a microVM (`use_virtiofs == true`, on macOS or Linux KVM), host
/// shares arrive at `/mnt/mac/m{i}` and `/mnt/mac/ca` via virtiofs with
/// hypervisor-enforced read-only protection. On Linux host-process fallback
/// (`use_virtiofs == false`), `kiri-init --box` bind-mounts the canonical host
/// directories directly with kernel-enforced `ro` unless `:rw` was requested.
pub(crate) fn build_mounts(info: &BoxInfo, has_ca_share: bool, ca_dir: &Path, use_virtiofs: bool) -> Vec<String> {
    let mut mounts: Vec<String> = info
        .mounts
        .iter()
        .enumerate()
        .map(|(i, m)| {
            if use_virtiofs {
                format!("/mnt/mac/m{i}\t{}\t{}", m.path, if m.rw { "" } else { "ro" })
            } else {
                // On Linux hosts, always add `nosuid,nodev` to bind mounts so
                // root inside a box can never plant setuid binaries or device
                // nodes in a writable host folder.
                let opts = if m.rw { "nosuid,nodev" } else { "ro,nosuid,nodev" };
                format!("{}\t{}\t{opts}", m.host, m.path)
            }
        })
        .collect();
    if has_ca_share {
        if use_virtiofs {
            mounts.push(format!("/mnt/mac/ca\t{}\tro", super::net::CA_RO_MOUNT_DIR));
        } else {
            let ca_src = std::fs::canonicalize(ca_dir).unwrap_or_else(|_| ca_dir.to_path_buf());
            mounts.push(format!(
                "{}\t{}\tro,nosuid,nodev",
                ca_src.display(),
                super::net::CA_RO_MOUNT_DIR
            ));
        }
    }
    if info.read_only_rootfs && !info.mounts.iter().any(|m| m.path == "/tmp") {
        let tmp_mib = if info.tmpfs_mib == 0 { DEFAULT_TMPFS_MIB } else { info.tmpfs_mib };
        mounts.push(format!("tmpfs\t/tmp\ttmpfs,noexec,nosuid,nodev,size={tmp_mib}m"));
    }
    mounts
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn serve(id: &str) -> io::Result<()> {
    // Raise open-file limit above macOS default 256 so control socket, VM, and
    // bounded egress connections cannot hit EMFILE.
    crate::daemon::raise_open_files();

    let dir = root()?.join(id);
    let serve_lock = super::pool::acquire_serve_lock(&dir)?;
    let info = read_info(&dir)?;
    #[cfg(target_os = "linux")]
    {
        // Revalidate every stored host bind source on Linux before booting so a
        // swapped symlink cannot redirect a restarted box to a different host path.
        for m in &info.mounts {
            let p = Path::new(&m.host);
            let md = std::fs::symlink_metadata(p).map_err(|e| {
                io::Error::new(e.kind(), format!("sandbox mount source {} unavailable: {e}", m.host))
            })?;
            if md.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("refusing symlinked sandbox mount source {}", m.host),
                ));
            }
            let canon = std::fs::canonicalize(p)?;
            if canon != p || canon == Path::new("/") {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("sandbox mount source {} changed or resolves to '/' ({})", m.host, canon.display()),
                ));
            }
        }
    }
    let t0 = Instant::now();
    let store = super::store::open_image_store()?;
    let (image, _pins) = super::store::resolve_image_in_default(&store, &info.image)?;

    // Only the box's own Mac folders, each as /mnt/mac/m<N> in the VM, with
    // read-only enforced at the hypervisor/virtiofs layer (both HVF and VZ).
    let mut share_dirs: Vec<kiri_vmm::ShareDir> = info
        .mounts
        .iter()
        .enumerate()
        .map(|(i, m)| kiri_vmm::ShareDir {
            name: format!("m{i}"),
            dir: PathBuf::from(&m.host),
            read_only: !m.rw,
        })
        .collect();
    let ca_dir = dir.join("ca");
    let has_ca_share = ca_dir.join("kiri-box.crt").is_file();
    if has_ca_share {
        share_dirs.push(kiri_vmm::ShareDir {
            name: "ca".to_owned(),
            dir: ca_dir.clone(),
            read_only: true,
        });
    }

    // Only create `agent-data` inside `Guest::boot` when actually booting the
    // Linux host-process fallback, so KVM microVM boxes leave no empty folder.
    let sandbox_data_dir = cfg!(target_os = "linux").then(|| dir.join("agent-data"));

    // Flatten the image's base layers into a cached read-only EROFS image when
    // booting a microVM so the guest mounts `/dev/vda` directly instead of
    // streaming and untarring every layer into tmpfs on every cold start.
    // Hold the shared lease across `Guest::boot()` so concurrent LRU eviction
    // cannot unlink the image before the hypervisor opens it.
    let t_erofs = Instant::now();
    #[cfg(target_os = "linux")]
    let will_try_microvm = crate::guest::linux_box_will_use_kvm().unwrap_or(false);
    #[cfg(not(target_os = "linux"))]
    let will_try_microvm = true;
    let erofs_lease = if will_try_microvm && !image.layers.is_empty() && super::erofs::enabled() {
        match super::erofs::ensure_image_erofs(&store, &image) {
            Ok(lease) => lease,
            Err(super::erofs::ErofsError::Integrity(e)) => return Err(e),
            Err(super::erofs::ErofsError::Fallback(e)) => {
                eprintln!("kiri box: EROFS unavailable ({e}); falling back to layer streaming");
                None
            }
        }
    } else {
        None
    };
    let erofs_elapsed = t_erofs.elapsed();
    let base_erofs = erofs_lease.as_ref().map(|l| (l.hex.clone(), l.path.clone()));

    let mut guest = Guest::boot(&BootOptions {
        memory_mib: Some(info.memory_mib),
        cpus: Some(info.cpus),
        share_dirs,
        sandbox: true,
        sandbox_data_dir,
        sandbox_id: Some(id.to_owned()),
        base_erofs: base_erofs.clone(),
        ..Default::default()
    })?;
    // Hypervisor has already opened the read-only backing file; release the cache lease.
    drop(erofs_lease);
    let booted = t0.elapsed();
    let timings = guest.timings;
    let use_microvm = guest.uses_microvm();
    #[cfg(target_os = "linux")]
    if !use_microvm
        && let Ok(state) = crate::daemon::state_dir()
    {
        crate::daemon::apparmor::init(&state);
    }
    let actual_iso = if use_microvm { "microvm" } else { "linux-namespace" };
    let info = if info.isolation != actual_iso {
        let (updated, _) = update_info(&dir, |i| {
            i.isolation = actual_iso.to_owned();
            Ok(())
        })?;
        updated
    } else {
        info
    };
    let t_layers = Instant::now();
    let used_erofs = use_microvm && base_erofs.is_some();
    if used_erofs {
        // Base image layers are already mounted read-only from `/dev/vda` (EROFS);
        // only stream snapshot/fork delta layers below.
    } else if use_microvm {
        crate::run::send_image_layers_ephemeral(&mut guest, &store, &image)?;
    } else {
        crate::run::ensure_layers(&mut guest, &store, &image)?;
    }
    for d in &info.layers {
        guest.send_layer(d, d, &super::store::blob_path(d)?)?;
    }
    let layers_elapsed = t_layers.elapsed();
    let layers: Vec<String> = if let (true, Some((erofs_hex, _))) = (use_microvm, &base_erofs) {
        info.layers
            .iter()
            .rev()
            .cloned()
            .chain(std::iter::once(erofs_hex.clone()))
            .collect()
    } else {
        info.layers
            .iter()
            .rev()
            .cloned()
            .chain(crate::run::layers_top_down(&image))
            .collect()
    };
    let mounts = build_mounts(&info, has_ca_share, &ca_dir, use_microvm);
    let limits = build_guest_limits(&info);
    let guest_opts = build_guest_opts(&info, use_microvm)?;
    let flags = build_run_flags(&info);
    let (vm, conn, hello) = guest.into_parts();
    let store_id = hello.store_id;

    let slot: Arc<Mutex<Option<Arc<Box_>>>> = Arc::default();
    let link = {
        let slot = slot.clone();
        let box_id = id.to_owned();
        VmLink::new(vm, conn, store_id, move |_link_id, ev| {
            let Some(b) = lock(&slot).clone() else { return };
            match ev {
                Event::Output { id, stream, data } => {
                    if let Some(q) = lock(&b.routes).get(id).cloned() {
                        q.push_data(stream, data.to_vec());
                    }
                }
                Event::Exited { id, code, .. } if id == box_id => {
                    if !b.shutdown.is_shutting_down() {
                        eprintln!("kiri box: the box's shell exited ({code}); stopping");
                        b.abort_unexpected(1);
                    }
                }
                Event::Exited { id, code, .. } => {
                    if let Some(q) = lock(&b.routes).remove(id) {
                        q.push_terminal(Out::Exit(code));
                    }
                }
                Event::Lost => {
                    if !b.shutdown.is_shutting_down() {
                        eprintln!("kiri box: the VM stopped");
                        b.abort_unexpected(1);
                    }
                }
                Event::Pressure { .. } => {}
            }
        })?
    };

    let image_cwd = if image.config.working_dir.is_empty() {
        "/".to_owned()
    } else {
        image.config.working_dir.clone()
    };
    let b = Arc::new(Box_ {
        id: id.to_owned(),
        dir: dir.clone(),
        link,
        routes: Mutex::default(),
        seq: AtomicU64::new(0),
        image_env: image.config.env.clone(),
        image_cwd,
        image_user: image.config.user.clone(),
        layers,
        guest_opts: guest_opts.clone(),
        paused: AtomicBool::new(false),
        use_microvm,
        has_rw_mounts: info.mounts.iter().any(|m| m.rw),
        shutdown: ShutdownCoordinator::new(),
        last_info: Mutex::new(info.clone()),
        active: Mutex::new(Instant::now()),
        lifetime_start: Mutex::new(Instant::now()),
        jobs: Mutex::default(),
        booted: Instant::now(),
        egress: Arc::new(EgressTracker::new()),
        _serve_lock: serve_lock,
    });
    *lock(&slot) = Some(b.clone());

    let none: &[String] = &[];
    let net = kiri_proto::Net {
        bridge: "",
        ip: [0; 4],
        prefix: 0,
        gateway: [0; 4],
        extra_hosts: none,
        dns_names: none,
        opts: none,
    };
    let hostname = if info.hostname.is_empty() { id } else { &info.hostname };
    let cancel = AtomicBool::new(false);
    b.link
        .run(
            id,
            &b.layers,
            &["/bin/sh".to_owned()],
            &b.image_env,
            &b.image_cwd,
            "",
            hostname,
            flags,
            net,
            &mounts,
            &limits,
            0,
            &guest_opts,
            &[],
            &cancel,
        )
        .map_err(|e| io::Error::other(format!("starting the box's shell in {}: {e}", info.image)))?;

    {
        let dir = dir.clone();
        let egress = b.egress.clone();
        b.link.listen(
            kiri_proto::BOX_EGRESS_PORT,
            Box::new(move |s| super::net::serve_egress(dir.clone(), egress.clone(), s)),
        )?;
    }
    // For `--read-only-rootfs` boxes with a per-box CA, build `/tmp/kiri-ca-bundle.crt`
    // inside the fresh `/tmp` tmpfs on EVERY boot (create, start, and restart),
    // and verify the command exited 0 before accepting traffic.
    if info.read_only_rootfs && has_ca_share {
        let init_ca_id = format!("{}-init-ca", b.id);
        let q = RouteQueue::new();
        lock(&b.routes).insert(init_ca_id.clone(), q.clone());
        let script = format!(
            "cat /etc/ssl/certs/ca-certificates.crt {ro} > /tmp/kiri-ca-bundle.crt 2>/dev/null || cp {ro} /tmp/kiri-ca-bundle.crt",
            ro = super::net::CA_RO_MOUNT_FILE
        );
        let exec_res = b.link.exec(
            &b.id,
            &init_ca_id,
            &["sh".to_owned(), "-c".to_owned(), script],
            &b.image_env,
            "/",
            "root",
            run_flags::NO_NEW_PRIVS,
            0,
            &b.guest_opts,
        );
        let init_res = match exec_res {
            Err(e) => Err(io::Error::other(format!("failed to start CA bundle init: {e}"))),
            Ok(_) => {
                let dl = Instant::now() + Duration::from_secs(15);
                loop {
                    match q.recv_until(Some(dl)) {
                        Some(Out::Data(_, _)) => continue,
                        Some(Out::Exit(0)) => break Ok(()),
                        Some(Out::Exit(c)) => {
                            break Err(io::Error::other(format!(
                                "CA bundle init failed with exit status {c}"
                            )));
                        }
                        Some(Out::Overflow) => {
                            let _ = b.link.kill(&init_ca_id, libc::SIGKILL as u32);
                            break Err(io::Error::other("CA bundle init output overflowed"));
                        }
                        Some(Out::Lost) => {
                            break Err(io::Error::other("VM exited during CA bundle init"));
                        }
                        None => {
                            let _ = b.link.kill(&init_ca_id, libc::SIGKILL as u32);
                            break Err(io::Error::other("CA bundle init timed out"));
                        }
                    }
                }
            }
        };
        lock(&b.routes).remove(&init_ca_id);
        if let Err(e) = init_res {
            let _ = b.shutdown.try_begin();
            b.egress.close_permanently();
            b.link.shutdown();
            let _ = b.link.retire_with(Duration::from_secs(5), Duration::from_secs(5));
            return Err(e);
        }
    }
    for p in &info.ports {
        if let Err(e) = b.publish(p) {
            eprintln!("kiri box: port {p}: {e}");
        }
    }

    let sock = dir.join("sock");
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock)?;
    std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600))?;
    // If restarting a previously stopped box, mark `stopped = false` ONLY now
    // that the serve process holds `serve.lock` and is listening on `sock`.
    if info.stopped
        && let Ok((updated, _)) = update_info(&dir, |i| {
            i.stopped = false;
            Ok(())
        })
    {
        *lock(&b.last_info) = updated;
    }
    if info.pooled {
        std::fs::write(dir.join("free"), b"")?;
    }
    eprintln!(
        "kiri box: {id} up: erofs {:.1} ms, VM {:.1} ms (start {:.1}, kernel {:.1}, init {:.1}), layers {:.1} ms, ready {:.1} ms",
        erofs_elapsed.as_secs_f64() * 1e3,
        booted.as_secs_f64() * 1e3,
        timings.vm_started.as_secs_f64() * 1e3,
        timings.kernel.as_secs_f64() * 1e3,
        timings.init.as_secs_f64() * 1e3,
        layers_elapsed.as_secs_f64() * 1e3,
        t0.elapsed().as_secs_f64() * 1e3
    );

    {
        let b = b.clone();
        std::thread::spawn(move || b.watch_time());
    }
    for conn in listener.incoming() {
        let conn = match conn {
            Ok(c) => c,
            Err(e) => {
                // Avoid tight CPU spin on EMFILE / transient accept errors.
                eprintln!("kiri box: accept: {e}");
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
        };
        let b = b.clone();
        std::thread::spawn(move || {
            if let Err(e) = b.client(conn) {
                eprintln!("kiri box: client: {e}");
            }
        });
    }
    Ok(())
}

/// Flushes the final teardown acknowledgement and waits up to `timeout` for the
/// client to read it and close its end, avoiding a fixed 50 ms exit sleep
/// while preventing an immediate `exit(0)` from resetting unread bytes.
fn drain_ack_close_with_timeout(w: &mut UnixStream, timeout: Duration) {
    let _ = w.flush();
    let _ = w.shutdown(std::net::Shutdown::Write);
    let _ = w.set_read_timeout(Some(timeout));
    let mut buf = [0u8; 1];
    let _ = w.read(&mut buf);
}

fn drain_ack_close(w: &mut UnixStream) {
    drain_ack_close_with_timeout(w, Duration::from_millis(50));
}

/// Returns `true` when guest teardown must freeze and request a graceful guest
/// power-off (to flush writable host bind mounts / `--clone` workspaces or let
/// host-kernel `kiri-init` sweep Linux namespaces), and `false` for microVMs
/// with no writable mounts where direct hypervisor stop is safe and faster.
fn needs_graceful_guest_shutdown(use_microvm: bool, has_rw_mounts: bool) -> bool {
    !use_microvm || has_rw_mounts
}

fn combine_teardown_results(quiesce: Result<(), String>, cleanup: Result<(), String>) -> Result<(), String> {
    match (quiesce, cleanup) {
        (Ok(()), Ok(())) => Ok(()),
        (Err(q), Ok(())) => Err(q),
        (Ok(()), Err(c)) => Err(c),
        (Err(q), Err(c)) => Err(format!("{q}; {c}")),
    }
}

/// Streams an uncompressed tar layer from `reader` into `dest`, computing its
/// SHA-256 digest and failing closed (removing `dest`) if shutdown interrupts
/// the stream or the archive lacks its 1024-byte zero-block end-of-archive
/// trailer.
fn stream_commit_tar(reader: &mut impl Read, dest: &Path, shutting_down: &AtomicBool) -> io::Result<String> {
    use sha2::{Digest, Sha256};
    let mut out = File::create(dest)?;
    let res = (|| -> io::Result<String> {
        let mut h = Sha256::new();
        let mut buf = vec![0u8; 256 << 10];
        let mut total: u64 = 0;
        let mut tail = [0u8; 1024];
        let mut tail_len: usize = 0;
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            total = total.saturating_add(n as u64);
            if total > MAX_COMMIT_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "commit layer exceeded 4 GiB limit",
                ));
            }
            let chunk = &buf[..n];
            h.update(chunk);
            out.write_all(chunk)?;
            if chunk.len() >= 1024 {
                tail.copy_from_slice(&chunk[chunk.len() - 1024..]);
                tail_len = 1024;
            } else {
                let keep = (tail_len + chunk.len()).min(1024);
                let drop_old = (tail_len + chunk.len()).saturating_sub(1024);
                if drop_old > 0 && drop_old < tail_len {
                    tail.copy_within(drop_old..tail_len, 0);
                }
                let start = tail_len.saturating_sub(drop_old);
                tail[start..start + chunk.len()].copy_from_slice(chunk);
                tail_len = keep;
            }
        }
        if shutting_down.load(Ordering::Acquire) {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "box stopped during commit"));
        }
        if total < 1024 || total % 512 != 0 || tail_len < 1024 || tail != [0u8; 1024] {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "commit stream truncated before end of tar archive",
            ));
        }
        out.sync_all()?;
        Ok(format!(
            "sha256:{}",
            h.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>()
        ))
    })();
    if res.is_err() {
        drop(out);
        let _ = std::fs::remove_file(dest);
    }
    res
}

fn send_shutdown_reply(w: &mut UnixStream, res: &Result<(), String>) {
    match res {
        Ok(()) => {
            let _ = write_frame(w, b'x', &0i32.to_le_bytes());
        }
        Err(msg) => {
            let _ = write_frame(w, b'!', msg.as_bytes());
        }
    }
    drain_ack_close(w);
}

impl Box_ {
    /// Reads current `box.json`, updating the cached copy on success and
    /// falling back to the last known-good `BoxInfo` on transient error so
    /// time limits can never silently reset to 0.
    fn info(&self) -> BoxInfo {
        if let Ok(fresh) = read_info(&self.dir) {
            *lock(&self.last_info) = fresh.clone();
            fresh
        } else {
            lock(&self.last_info).clone()
        }
    }

    fn touch(&self) {
        *lock(&self.active) = Instant::now();
    }

    fn notify_routes_lost(&self) {
        for (_, q) in lock(&self.routes).drain() {
            q.push_terminal(Out::Lost);
        }
    }

    /// Unexpected VM stop or box shell exit: immediately revoke egress & wipe
    /// secrets on disk before exiting so credentials never linger.
    fn abort_unexpected(&self, code: i32) -> ! {
        if !self.shutdown.try_begin() {
            std::thread::sleep(Duration::from_secs(60));
            std::process::exit(code);
        }
        self.egress.close_permanently();
        super::net::wipe_secrets_on_disk(&self.dir);
        self.notify_routes_lost();
        let _ = std::fs::remove_file(self.dir.join("sock"));
        self.shutdown.finish(Err("box exited unexpectedly".to_owned()));
        self.shutdown.wait_waiters(Duration::from_millis(50));
        std::process::exit(code);
    }

    /// Stops the box's VM/agent and joins all host I/O worker threads before
    /// `serve` exits. MicroVMs with no writable host mounts have no persistent
    /// disk or dirty FUSE cache to flush, so hypervisor `force_stop` halts
    /// vCPUs immediately; writable mounts and Linux namespace boxes perform a
    /// graceful freeze + guest shutdown first.
    fn quiesce_vm_for_exit(&self) -> Result<(), String> {
        let res = if needs_graceful_guest_shutdown(self.use_microvm, self.has_rw_mounts) {
            let _ = self.link.freeze(&self.id, true);
            self.link.shutdown();
            self.link.quiesce_for_exit(Duration::from_secs(10), Duration::from_secs(10))
        } else {
            self.link.quiesce_for_exit(Duration::ZERO, Duration::from_secs(10))
        };
        res.map_err(|e| {
            let msg = format!("VM teardown failed: {e}");
            eprintln!("kiri box: {msg}");
            msg
        })
    }

    /// Strict ordered teardown (Slide 7):
    /// 1. Mark `shutting_down` (concurrent callers wait on `shutdown`)
    /// 2. Immediately close egress + sever active streams + wipe secrets/CA key on disk
    /// 3. Halt guest (graceful freeze + shutdown when writable mounts or host-namespace; direct hypervisor stop otherwise)
    /// 4. Wait until vCPUs and host I/O workers have joined
    /// 5. Remove entire box directory (recording any error)
    /// 6. Acknowledge completion to caller ONLY AFTER teardown finished, then exit
    fn shut(&self, mut reply: Option<UnixStream>) -> ! {
        if !self.shutdown.begin_or_wait(&mut reply) {
            std::thread::sleep(Duration::from_secs(60));
            std::process::exit(0);
        }
        self.egress.close_permanently();
        super::net::wipe_secrets_on_disk(&self.dir);
        let quiesce_res = self.quiesce_vm_for_exit();
        self.notify_routes_lost();
        // Retry briefly if an exiting worker thread was closing a log/history file.
        let mut rm_res = std::fs::remove_dir_all(&self.dir);
        for _ in 0..5 {
            if rm_res.is_ok() || !self.dir.exists() {
                rm_res = Ok(());
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
            rm_res = std::fs::remove_dir_all(&self.dir);
        }
        let rm_res = rm_res.map_err(|e| format!("teardown cleanup failed: {e}"));
        if let Err(ref msg) = rm_res {
            eprintln!("kiri box: teardown remove_dir_all {}: {msg}", self.dir.display());
        }
        let final_res = combine_teardown_results(quiesce_res, rm_res);
        self.shutdown.finish(final_res.clone());
        if let Some(ref mut w) = reply {
            send_shutdown_reply(w, &final_res);
        }
        self.shutdown.wait_waiters(Duration::from_millis(50));
        std::process::exit(if final_res.is_ok() { 0 } else { 1 });
    }

    /// Stops an expired cloned box without deleting its `workspace/`: closes
    /// egress, wipes on-disk credentials/CA keys, powers off the VM, removes
    /// the socket, and marks `stopped = true` in `box.json`.
    fn stop_preserve_workspace(&self) -> ! {
        if !self.shutdown.try_begin() {
            std::thread::sleep(Duration::from_secs(60));
            std::process::exit(0);
        }
        self.egress.close_permanently();
        super::net::wipe_secrets_on_disk(&self.dir);
        let quiesce_res = self.quiesce_vm_for_exit();
        self.notify_routes_lost();
        let _ = std::fs::remove_file(self.dir.join("sock"));
        let _ = update_info(&self.dir, |i| {
            i.stopped = true;
            Ok(())
        });
        self.shutdown.finish(quiesce_res.clone());
        self.shutdown.wait_waiters(Duration::from_millis(50));
        std::process::exit(if quiesce_res.is_ok() { 0 } else { 1 });
    }

    /// The idle timeout and the box's lifetime (measured from latest boot or
    /// pool claim), checked once a second. Cloned boxes stop preserving `workspace/`.
    fn watch_time(&self) {
        let mut was_pooled = self.info().pooled;
        loop {
            std::thread::sleep(Duration::from_secs(1));
            let info = self.info();
            let busy = !lock(&self.routes).is_empty();
            let now = Instant::now();
            let reason = {
                let mut ls = lock(&self.lifetime_start);
                let mut act = lock(&self.active);
                check_time_expiry(
                    info.pooled,
                    &mut was_pooled,
                    &mut ls,
                    &mut act,
                    now,
                    info.max_duration,
                    info.idle_timeout,
                    busy,
                )
            };
            let Some(reason) = reason else { continue };
            let has_clone_ws = !info.cloned_from.is_empty() && self.dir.join("workspace").is_dir();
            if has_clone_ws {
                eprintln!(
                    "kiri box: {} {reason}; stopping (preserving clone workspace)",
                    info.name
                );
                self.stop_preserve_workspace();
            } else {
                eprintln!("kiri box: {} {reason}; removing", info.name);
                self.shut(None);
            }
        }
    }

    fn history(&self, line: serde_json::Value) {
        if self.shutdown.is_shutting_down() {
            return;
        }
        let p = self.dir.join("history.jsonl");
        if std::fs::metadata(&p).is_ok_and(|m| m.len() >= MAX_HISTORY_BYTES) {
            return;
        }
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&p) {
            let _ = writeln!(f, "{line}");
        }
    }

    fn publish(self: &Arc<Self>, spec: &str) -> io::Result<()> {
        let (host, port) = super::net::parse_port(spec)?;
        let me = Arc::downgrade(self);
        super::net::publish(host, port, move || {
            me.upgrade()
                .ok_or_else(|| io::Error::other("the box is gone"))?
                .link
                .connect(super::net::RELAY_FRAMED_PORT)
        })
    }

    fn client(self: &Arc<Self>, conn: UnixStream) -> io::Result<()> {
        let mut reader = BufReader::new(conn.try_clone()?);
        let mut w = conn;
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let req: Request =
            serde_json::from_str(&line).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        let done = |w: &mut UnixStream, r: io::Result<Vec<u8>>| match r {
            Ok(out) => {
                if !out.is_empty() {
                    write_frame(w, b'o', &out)?;
                }
                write_frame(w, b'x', &0i32.to_le_bytes())
            }
            Err(e) => write_frame(w, b'!', e.to_string().as_bytes()),
        };
        match req.op.as_str() {
            "exec" => self.exec(req, reader, w),
            "cp_in" => {
                let r = self.copy_in(&req.path, &mut reader).map(|()| Vec::new());
                done(&mut w, r)
            }
            "cp_out" => self.copy_out(&req.path, &mut w),
            "stop" => self.shut(Some(w)),
            "halt" => {
                let mut reply = Some(w);
                if !self.shutdown.begin_or_wait(&mut reply) {
                    return Ok(());
                }
                self.egress.close_permanently();
                let quiesce_res = self.quiesce_vm_for_exit();
                self.notify_routes_lost();
                let _ = std::fs::remove_file(self.dir.join("sock"));
                self.shutdown.finish(quiesce_res.clone());
                if let Some(ref mut w) = reply {
                    send_shutdown_reply(w, &quiesce_res);
                }
                self.shutdown.wait_waiters(Duration::from_millis(50));
                std::process::exit(if quiesce_res.is_ok() { 0 } else { 1 });
            }
            "revoke_egress" => {
                let revoked = self.egress.revoke_all();
                let payload = serde_json::json!({ "revoked": revoked }).to_string().into_bytes();
                done(&mut w, Ok(payload))
            }
            "commit" => {
                let r = self.commit(Path::new(&req.path)).map(|d| d.into_bytes());
                done(&mut w, r)
            }
            "ping" => {
                let t = Instant::now();
                let r = self
                    .link
                    .stats()
                    .map(|_| format!("{:.3}\n", t.elapsed().as_secs_f64() * 1e3).into_bytes());
                done(&mut w, r)
            }
            "touch" => {
                self.touch();
                done(&mut w, Ok(Vec::new()))
            }
            "pause" | "resume" => {
                let frozen = req.op == "pause";
                let r = self.link.freeze(&self.id, frozen).map(|()| {
                    self.paused.store(frozen, Ordering::Relaxed);
                    self.touch();
                    Vec::new()
                });
                done(&mut w, r)
            }
            "status" => done(&mut w, Ok(self.status())),
            "publish" => {
                let r = self.publish(&req.path).and_then(|()| {
                    let (updated, _) = update_info(&self.dir, |info| {
                        if !info.ports.contains(&req.path) {
                            info.ports.push(req.path.clone());
                        }
                        Ok(())
                    })?;
                    *lock(&self.last_info) = updated;
                    Ok(Vec::new())
                });
                done(&mut w, r)
            }
            "stats" => done(&mut w, self.stats()),
            "top" => done(
                &mut w,
                self.link.top(&self.id).map(|l| (l.join("\n") + "\n").into_bytes()),
            ),
            "jobs" => {
                let mut jobs: Vec<Job> = lock(&self.jobs).values().cloned().collect();
                jobs.sort_by(|a, b| a.started.cmp(&b.started).then(a.id.cmp(&b.id)));
                done(&mut w, serde_json::to_vec(&jobs).map_err(io::Error::other))
            }
            "kill" => {
                let running = lock(&self.jobs).get(&req.job).is_some_and(|j| j.code.is_none());
                let r = if running {
                    self.link
                        .kill(&req.job, if req.signal == 0 { 15 } else { req.signal })
                        .map(|()| Vec::new())
                } else {
                    Err(io::Error::other(format!("no running job {}", req.job)))
                };
                done(&mut w, r)
            }
            other => write_frame(&mut w, b'!', format!("unknown request {other}").as_bytes()),
        }
    }

    fn status(&self) -> Vec<u8> {
        let jobs = lock(&self.jobs);
        serde_json::json!({
            "paused": self.paused.load(Ordering::Relaxed),
            "uptime_s": self.booted.elapsed().as_secs(),
            "idle_s": lock(&self.active).elapsed().as_secs(),
            "running_commands": lock(&self.routes).len(),
            "jobs": jobs.len(),
            "jobs_running": jobs.values().filter(|j| j.code.is_none()).count(),
            "egress_active": self.egress.active_count(),
            "egress_closed": self.egress.is_closed(),
            "isolation": if self.use_microvm { "microvm" } else { "linux-namespace" },
            "pid": std::process::id(),
        })
        .to_string()
        .into_bytes()
    }

    fn stats(&self) -> io::Result<Vec<u8>> {
        let c = self.link.container_stats(&self.id)?;
        let vm = self.link.stats()?;
        Ok(serde_json::json!({
            "memory_bytes": c.mem_current.saturating_sub(c.mem_inactive_file),
            "memory_limit_bytes": if c.mem_max == 0 { vm.mem_total_kib * 1024 } else { c.mem_max },
            "cpu_usage_usec": c.cpu_usage_usec,
            "cpus": c.online_cpus,
            "pids": c.pids,
            "io_read_bytes": c.io_read_bytes,
            "io_write_bytes": c.io_write_bytes,
            "vm_memory_total_kib": vm.mem_total_kib,
            "vm_memory_available_kib": vm.mem_available_kib,
            "vm_uptime_s": vm.uptime_ns / 1_000_000_000,
        })
        .to_string()
        .into_bytes())
    }

    fn exec(&self, req: Request, mut reader: BufReader<UnixStream>, mut w: UnixStream) -> io::Result<()> {
        if req.argv.is_empty() {
            return write_frame(&mut w, b'!', b"no command");
        }
        if self.paused.load(Ordering::Relaxed) {
            return write_frame(&mut w, b'!', b"the box is paused; kiri box resume it first");
        }
        let info = self.info();
        let exec_id = format!("{}-x{}", self.id, self.seq.fetch_add(1, Ordering::Relaxed));
        let mut env = self.image_env.clone();
        env.extend(info.env.iter().cloned());
        if !info.allow_hosts.is_empty()
            || !info.deny_hosts.is_empty()
            || !info.secrets.is_empty()
            || info.strict_l7
        {
            let p = super::net::PROXY;
            env.extend([
                format!("HTTP_PROXY={p}"),
                format!("HTTPS_PROXY={p}"),
                format!("http_proxy={p}"),
                format!("https_proxy={p}"),
                "NO_PROXY=localhost,127.0.0.1".into(),
                "no_proxy=localhost,127.0.0.1".into(),
            ]);
        }
        if !info.secrets.is_empty() || self.dir.join("ca.pem").is_file() {
            if info.read_only_rootfs {
                env.extend([
                    format!("NODE_EXTRA_CA_CERTS={}", super::net::CA_RO_MOUNT_FILE),
                    "SSL_CERT_FILE=/tmp/kiri-ca-bundle.crt".into(),
                    "REQUESTS_CA_BUNDLE=/tmp/kiri-ca-bundle.crt".into(),
                ]);
            } else {
                env.extend([
                    format!("NODE_EXTRA_CA_CERTS={}", super::net::CA_IN_BOX),
                    "SSL_CERT_FILE=/etc/ssl/certs/ca-certificates.crt".into(),
                    "REQUESTS_CA_BUNDLE=/etc/ssl/certs/ca-certificates.crt".into(),
                ]);
            }
        }
        env.extend(req.env.iter().cloned());
        if req.tty {
            env.push("TERM=xterm-256color".into());
        }
        let cwd = [&req.cwd, &info.workdir, &self.image_cwd]
            .into_iter()
            .find(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| "/".into());
        let user = [&req.user, &info.user, &self.image_user]
            .into_iter()
            .find(|s| !s.is_empty())
            .cloned()
            .unwrap_or_default();
        let flags = run_flags::NO_NEW_PRIVS
            | if req.tty { run_flags::TTY } else { 0 }
            | if req.stdin && !req.detach { run_flags::STDIN } else { 0 };

        // For detached jobs, create the log file BEFORE starting the guest
        // process so a log-creation failure never leaves an unmonitored job.
        let mut detach_log = if req.detach {
            let log = self.dir.join("jobs").join(format!("{exec_id}.log"));
            if let Some(parent) = log.parent()
                && let Err(e) = std::fs::create_dir_all(parent)
            {
                return write_frame(&mut w, b'!', e.to_string().as_bytes());
            }
            match File::create(&log) {
                Ok(f) => Some(f),
                Err(e) => return write_frame(&mut w, b'!', e.to_string().as_bytes()),
            }
        } else {
            None
        };

        let q = RouteQueue::new();
        lock(&self.routes).insert(exec_id.clone(), q.clone());
        self.touch();
        // Pass `&self.guest_opts` so `--nofile` (RLIMIT_NOFILE) applies to every
        // executed workload, not just the initial placeholder shell.
        if let Err(e) =
            self.link
                .exec(&self.id, &exec_id, &req.argv, &env, &cwd, &user, flags, 0, &self.guest_opts)
        {
            lock(&self.routes).remove(&exec_id);
            return write_frame(&mut w, b'!', e.to_string().as_bytes());
        }
        let started = Instant::now();

        if req.detach {
            let job = Job {
                id: exec_id.clone(),
                argv: req.argv.clone(),
                started: now_secs(),
                code: None,
            };
            lock(&self.jobs).insert(exec_id.clone(), job);
            let mut f = detach_log.take().unwrap();
            if let Err(e) = write_frame(&mut w, b'o', format!("{exec_id}\n").as_bytes())
                .and_then(|()| write_frame(&mut w, b'x', &0i32.to_le_bytes()))
            {
                // Client disappeared before receiving job ID: kill immediately so
                // the process cannot outlive its requested deadline unmonitored.
                let _ = self.link.kill(&exec_id, libc::SIGKILL as u32);
                lock(&self.routes).remove(&exec_id);
                if let Some(j) = lock(&self.jobs).get_mut(&exec_id) {
                    j.code = Some(-1);
                }
                return Err(e);
            }
            drop(w);
            let mut code = -1;
            let mut written: u64 = 0;
            let detach_dl = (req.timeout_ms > 0)
                .then(|| started + Duration::from_millis(req.timeout_ms));
            let mut timed_out = false;
            loop {
                let wait_dl = if timed_out { None } else { detach_dl };
                let Some(out) = q.recv_until(wait_dl) else {
                    if !timed_out && detach_dl.is_some() {
                        timed_out = true;
                        let _ = self.link.kill(&exec_id, libc::SIGKILL as u32);
                        code = 124;
                        let _ = writeln!(f, "\nkiri box: command timed out after {} ms", req.timeout_ms);
                        continue;
                    }
                    break;
                };
                match out {
                    Out::Data(_, d) => {
                        if written < MAX_JOB_LOG_BYTES {
                            let take = ((MAX_JOB_LOG_BYTES - written) as usize).min(d.len());
                            let _ = f.write_all(&d[..take]);
                            written += take as u64;
                        }
                    }
                    Out::Overflow => {
                        let _ = self.link.kill(&exec_id, libc::SIGKILL as u32);
                        code = -1;
                        break;
                    }
                    Out::Exit(c) => {
                        if !timed_out {
                            code = c;
                        }
                        break;
                    }
                    Out::Lost => break,
                }
            }
            lock(&self.routes).remove(&exec_id);
            if let Some(j) = lock(&self.jobs).get_mut(&exec_id) {
                j.code = Some(code);
            }
            self.touch();
            self.history(serde_json::json!({"t": now_secs(), "job": exec_id, "argv": req.argv, "code": code, "ms": started.elapsed().as_millis() as u64}));
            return Ok(());
        }

        if req.tty && req.rows > 0 {
            let _ = self.link.resize(&exec_id, req.rows, req.cols);
        }
        let deadline = (req.timeout_ms > 0).then(|| started + Duration::from_millis(req.timeout_ms));
        let mut code = None;
        std::thread::scope(|s| {
            s.spawn(|| {
                while let Ok((kind, data)) = read_frame(&mut reader) {
                    let r = match kind {
                        b'i' if req.stdin => self.link.input(&exec_id, &data),
                        b'c' => self.link.close_stdin(&exec_id),
                        b'r' if data.len() == 4 => self.link.resize(
                            &exec_id,
                            u16::from_le_bytes([data[0], data[1]]),
                            u16::from_le_bytes([data[2], data[3]]),
                        ),
                        _ => Ok(()),
                    };
                    if r.is_err() {
                        break;
                    }
                }
                if lock(&self.routes).contains_key(&exec_id) {
                    let _ = self.link.kill(&exec_id, libc::SIGKILL as u32);
                }
            });
            let mut timed_out = false;
            loop {
                let wait_dl = if timed_out { None } else { deadline };
                let out = match q.recv_until(wait_dl) {
                    Some(o) => o,
                    None if !timed_out && deadline.is_some() => {
                        timed_out = true;
                        let _ = self.link.kill(&exec_id, libc::SIGKILL as u32);
                        let _ = write_frame(
                            &mut w,
                            b'e',
                            format!("kiri: timed out after {:.1} s\n", req.timeout_ms as f64 / 1e3)
                                .as_bytes(),
                        );
                        continue;
                    }
                    None => break,
                };
                let r = match out {
                    Out::Data(Stream::Stdout, d) => write_frame(&mut w, b'o', &d),
                    Out::Data(Stream::Stderr, d) => write_frame(&mut w, b'e', &d),
                    Out::Overflow => {
                        let _ = self.link.kill(&exec_id, libc::SIGKILL as u32);
                        let _ = write_frame(
                            &mut w,
                            b'!',
                            b"command output exceeded 16 MiB host buffer (aborted to prevent silent truncation)",
                        );
                        break;
                    }
                    Out::Exit(c) => {
                        let c = if timed_out { 124 } else { c };
                        code = Some(c);
                        let _ = write_frame(&mut w, b'x', &c.to_le_bytes());
                        break;
                    }
                    Out::Lost => {
                        let _ = write_frame(&mut w, b'!', b"the box stopped");
                        break;
                    }
                };
                if r.is_err() {
                    break;
                }
            }
            let _ = w.shutdown(std::net::Shutdown::Both);
        });
        self.touch();
        self.history(serde_json::json!({"t": now_secs(), "argv": req.argv, "code": code, "ms": started.elapsed().as_millis() as u64}));
        Ok(())
    }

    fn copy_stream(&self, op: u8, path: &str, flags: u32) -> io::Result<(kiri_vmm::VsockStream, File)> {
        let stream = self.link.connect(kiri_proto::COPY_PORT)?;
        let mut f = File::from(stream.fd.try_clone()?);
        let mut out = Vec::new();
        kiri_proto::encode_copy(&mut out, op, &self.id, path, flags, &self.layers, &[]);
        f.write_all(&out)?;
        Ok((stream, f))
    }

    fn commit(&self, dest: &Path) -> io::Result<String> {
        self.touch();
        let (_stream, mut f) = self.copy_stream(copy_op::COMMIT, "/", 0)?;
        match guest_msg(&mut f)? {
            GuestReply::Done => {}
            GuestReply::Error(m) => return Err(io::Error::other(m)),
            GuestReply::Stat => return Err(io::Error::other("unexpected copy reply")),
        }
        stream_commit_tar(&mut f, dest, &self.shutdown.flag)
    }

    fn copy_in(&self, path: &str, reader: &mut impl Read) -> io::Result<()> {
        if path.is_empty() {
            return Err(io::Error::other("no path in the box"));
        }
        self.touch();
        let (_stream, mut f) = self.copy_stream(copy_op::IN, path, copy_flags::CHUNKED)?;
        loop {
            let (kind, data) = read_frame(reader)?;
            match kind {
                b'i' => {
                    for piece in data.chunks(256 << 10) {
                        f.write_all(&(piece.len() as u32).to_le_bytes())?;
                        f.write_all(piece)?;
                    }
                }
                b'c' => break,
                _ => {}
            }
        }
        f.write_all(&0u32.to_le_bytes())?;
        match guest_msg(&mut f)? {
            GuestReply::Done => Ok(()),
            GuestReply::Error(m) => Err(io::Error::other(copy_error(&m))),
            GuestReply::Stat => Err(io::Error::other("unexpected copy reply")),
        }
    }

    fn copy_out(&self, path: &str, w: &mut UnixStream) -> io::Result<()> {
        self.touch();
        let (_stream, mut f) = match self.copy_stream(copy_op::OUT, path, 0) {
            Ok(s) => s,
            Err(e) => return write_frame(w, b'!', e.to_string().as_bytes()),
        };
        match guest_msg(&mut f) {
            Ok(GuestReply::Stat) => {}
            Ok(GuestReply::Error(m)) => return write_frame(w, b'!', copy_error(&m).as_bytes()),
            Ok(GuestReply::Done) => return write_frame(w, b'!', b"unexpected copy reply"),
            Err(e) => return write_frame(w, b'!', e.to_string().as_bytes()),
        }
        let mut buf = vec![0u8; 256 << 10];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            write_frame(w, b'o', &buf[..n])?;
        }
        if self.shutdown.is_shutting_down() {
            return write_frame(w, b'!', b"box stopped during copy");
        }
        write_frame(w, b'x', &0i32.to_le_bytes())
    }
}

enum GuestReply {
    Done,
    Stat,
    Error(String),
}

fn guest_msg(f: &mut File) -> io::Result<GuestReply> {
    let mut buf = vec![0u8; 4];
    f.read_exact(&mut buf)?;
    let len = kiri_proto::frame_len(buf[..4].try_into().unwrap())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{e:?}")))?;
    buf.resize(len, 0);
    f.read_exact(&mut buf[4..])?;
    match kiri_proto::decode(&buf) {
        Ok(Msg::CopyDone) => Ok(GuestReply::Done),
        Ok(Msg::CopyStat { .. }) => Ok(GuestReply::Stat),
        Ok(Msg::Error(m)) => Ok(GuestReply::Error(m.to_owned())),
        other => Err(io::Error::other(format!("unexpected copy reply: {other:?}"))),
    }
}

fn copy_error(m: &str) -> String {
    if let Some(p) = m.strip_prefix("notfound: ") {
        format!("no such file or directory in the box: {p}")
    } else if let Some(p) = m.strip_prefix("notdir: ") {
        format!("not a directory in the box: {p}")
    } else {
        m.to_owned()
    }
}

/// Evaluates `--max-duration` and `--idle-timeout`, resetting both `lifetime_start`
/// and `active` while a box is warm in the pool and on the tick it is claimed so
/// pre-warmed boxes never expire prematurely when claimed.
#[allow(clippy::too_many_arguments)]
fn check_time_expiry(
    pooled: bool,
    was_pooled: &mut bool,
    lifetime_start: &mut Instant,
    active: &mut Instant,
    now: Instant,
    max_duration: u64,
    idle_timeout: u64,
    busy: bool,
) -> Option<&'static str> {
    if pooled {
        *was_pooled = true;
        *lifetime_start = now;
        *active = now;
        return None;
    }
    if *was_pooled {
        *was_pooled = false;
        *lifetime_start = now;
        *active = now;
        return None;
    }
    if max_duration > 0 && now.saturating_duration_since(*lifetime_start).as_secs() >= max_duration {
        return Some("reached its maximum lifetime");
    }
    if idle_timeout > 0 && !busy && now.saturating_duration_since(*active).as_secs() >= idle_timeout {
        return Some("reached its idle timeout");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_claim_resets_lifetime_and_idle_clocks() {
        let warm_start = Instant::now();
        let mut lifetime_start = warm_start;
        let mut active = warm_start;
        let mut was_pooled = true;

        // Box sits warm in the pool for 15 minutes (900 s).
        let after_warm = warm_start + Duration::from_secs(900);
        assert_eq!(
            check_time_expiry(true, &mut was_pooled, &mut lifetime_start, &mut active, after_warm, 0, 0, false),
            None
        );
        // User claims box with --max-duration 600s and --idle-timeout 60s.
        let claim_tick = after_warm + Duration::from_secs(1);
        assert_eq!(
            check_time_expiry(false, &mut was_pooled, &mut lifetime_start, &mut active, claim_tick, 600, 60, false),
            None
        );
        // 30s after claim: still alive.
        assert_eq!(
            check_time_expiry(false, &mut was_pooled, &mut lifetime_start, &mut active, claim_tick + Duration::from_secs(30), 600, 60, false),
            None
        );
        // 61s after claim while idle: idle timeout triggers.
        assert_eq!(
            check_time_expiry(false, &mut was_pooled, &mut lifetime_start, &mut active, claim_tick + Duration::from_secs(61), 600, 60, false),
            Some("reached its idle timeout")
        );
        // 601s after claim while busy: max_duration triggers.
        assert_eq!(
            check_time_expiry(false, &mut was_pooled, &mut lifetime_start, &mut active, claim_tick + Duration::from_secs(601), 600, 60, true),
            Some("reached its maximum lifetime")
        );
    }

    #[test]
    fn guest_limits_enforce_memory_headroom_zero_swap_pids_and_nofile() {
        let info = BoxInfo {
            cpus: 4,
            memory_mib: 1024,
            ..Default::default()
        };
        let lim = build_guest_limits(&info);
        assert_eq!(lim.swap_max, 0, "swap must be disabled inside sandboxes");
        assert!(lim.memory_max < 1024 * 1024 * 1024, "memory_max must leave VM headroom");
        assert_eq!(lim.memory_max, 819 * 1024 * 1024);
        assert_eq!(lim.cpu_period, 100_000);
        assert_eq!(lim.cpu_quota, 400_000);
        assert_eq!(lim.pids_max, DEFAULT_PIDS_MAX);
        assert_eq!(build_guest_opts(&info, true).unwrap(), vec!["rlimit\t7\t1024\t1024"]);
        assert_ne!(build_run_flags(&info) & run_flags::NO_NEW_PRIVS, 0);
        assert_eq!(build_run_flags(&info) & run_flags::READONLY_ROOTFS, 0);
    }

    #[test]
    fn read_only_rootfs_adds_flag_ca_mount_and_bounded_tmpfs() {
        let info = BoxInfo {
            cpus: 2,
            memory_mib: 512,
            pids_max: 64,
            nofile: 512,
            read_only_rootfs: true,
            tmpfs_mib: 128,
            ..Default::default()
        };
        let lim = build_guest_limits(&info);
        assert_eq!(lim.pids_max, 64);
        assert_eq!(build_guest_opts(&info, true).unwrap(), vec!["rlimit\t7\t512\t512"]);
        assert_ne!(build_run_flags(&info) & run_flags::READONLY_ROOTFS, 0);
        let ca_dir = Path::new("/tmp/box-ca");
        // MicroVM mode (macOS or Linux KVM) uses virtiofs `/mnt/mac/ca`.
        let vm_mounts = build_mounts(&info, true, ca_dir, true);
        assert_eq!(
            vm_mounts,
            vec![
                format!("/mnt/mac/ca\t{}\tro", super::super::net::CA_RO_MOUNT_DIR),
                "tmpfs\t/tmp\ttmpfs,noexec,nosuid,nodev,size=128m".to_owned(),
            ]
        );
        // Host-process fallback mode binds the host CA directory directly with nosuid,nodev.
        let proc_mounts = build_mounts(&info, true, ca_dir, false);
        assert_eq!(
            proc_mounts,
            vec![
                format!("/tmp/box-ca\t{}\tro,nosuid,nodev", super::super::net::CA_RO_MOUNT_DIR),
                "tmpfs\t/tmp\ttmpfs,noexec,nosuid,nodev,size=128m".to_owned(),
            ]
        );
    }

    #[test]
    fn drain_ack_close_exits_promptly_when_client_reads_and_closes() {
        let (mut server, mut client) = UnixStream::pair().unwrap();
        let reader = std::thread::spawn(move || {
            let mut got = Vec::new();
            client.read_to_end(&mut got).unwrap();
            got
        });
        let t0 = Instant::now();
        write_frame(&mut server, b'x', &0i32.to_le_bytes()).unwrap();
        drain_ack_close_with_timeout(&mut server, Duration::from_millis(500));
        let elapsed = t0.elapsed();
        let got = reader.join().unwrap();
        assert!(!got.is_empty(), "client must receive teardown ack frame");
        assert!(elapsed < Duration::from_millis(250), "drain_ack_close waited for timeout: {elapsed:?}");
    }

    #[test]
    fn graceful_guest_shutdown_policy_protects_rw_mounts_and_namespace_boxes() {
        // MicroVM without writable host mounts has no persistent state to flush.
        assert!(!needs_graceful_guest_shutdown(true, false));
        // MicroVM with writable host mounts (or `--clone` workspace) must flush cleanly.
        assert!(needs_graceful_guest_shutdown(true, true));
        // Linux host-namespace boxes must always run graceful guest cleanup.
        assert!(needs_graceful_guest_shutdown(false, false));
        assert!(needs_graceful_guest_shutdown(false, true));
    }

    #[test]
    fn combine_teardown_results_propagates_quiesce_and_cleanup_errors() {
        assert_eq!(combine_teardown_results(Ok(()), Ok(())), Ok(()));
        assert_eq!(
            combine_teardown_results(Err("VM teardown failed: timed out".into()), Ok(())),
            Err("VM teardown failed: timed out".into())
        );
        assert_eq!(
            combine_teardown_results(Ok(()), Err("teardown cleanup failed: EBUSY".into())),
            Err("teardown cleanup failed: EBUSY".into())
        );
        assert_eq!(
            combine_teardown_results(Err("vm err".into()), Err("rm err".into())),
            Err("vm err; rm err".into())
        );
    }

    #[test]
    fn shutdown_coordinator_delivers_result_to_secondary_waiter_before_primary_exits() {
        let coord = Arc::new(ShutdownCoordinator::new());
        let (p_srv, _p_cli) = UnixStream::pair().unwrap();
        let (s_srv, mut s_cli) = UnixStream::pair().unwrap();

        let mut p_reply = Some(p_srv);
        assert!(coord.begin_or_wait(&mut p_reply), "first caller must win primary election");
        assert!(p_reply.is_some(), "primary must retain its reply socket");

        let coord2 = Arc::clone(&coord);
        let secondary = std::thread::spawn(move || {
            let mut s_reply = Some(s_srv);
            assert!(!coord2.begin_or_wait(&mut s_reply), "second caller must register as waiter");
        });

        // Wait until the secondary caller is registered under the shared lock.
        let deadline = Instant::now() + Duration::from_secs(2);
        while lock(&coord.state).waiters == 0 {
            assert!(Instant::now() < deadline, "secondary did not register as waiter");
            std::thread::sleep(Duration::from_millis(1));
        }

        // Publish a failure result; primary must wait until secondary finishes sending its reply.
        coord.finish(Err("VM teardown failed: timed out".to_owned()));
        let reader = std::thread::spawn(move || read_frame(&mut s_cli).unwrap());
        coord.wait_waiters(Duration::from_secs(2));
        secondary.join().unwrap();
        let (kind, body) = reader.join().unwrap();
        assert_eq!(kind, b'!');
        assert_eq!(String::from_utf8(body).unwrap(), "VM teardown failed: timed out");
    }

    #[test]
    fn stream_commit_tar_rejects_truncated_archive_and_shutdown_interruption() {
        let dir = std::env::temp_dir().join(format!("kiri-commit-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 1. Valid empty tar archive (two 512-byte zero blocks from tar::Builder).
        let mut valid_empty = Vec::new();
        tar::Builder::new(&mut valid_empty).finish().unwrap();
        let flag = AtomicBool::new(false);
        let dest = dir.join("empty.tar");
        let digest = stream_commit_tar(&mut valid_empty.as_slice(), &dest, &flag).unwrap();
        assert!(digest.starts_with("sha256:"));
        assert!(dest.is_file());

        // 2. Valid tar archive with a file entry.
        let mut valid_file = Vec::new();
        {
            let mut b = tar::Builder::new(&mut valid_file);
            let payload = b"hello sandbox";
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Regular);
            h.set_size(payload.len() as u64);
            h.set_mode(0o644);
            b.append_data(&mut h, "hi.txt", &payload[..]).unwrap();
            b.finish().unwrap();
        }
        let dest_ok = dir.join("ok.tar");
        let digest_ok = stream_commit_tar(&mut valid_file.as_slice(), &dest_ok, &flag).unwrap();
        assert!(digest_ok.starts_with("sha256:"));

        // 3. Truncated 15-byte archive must fail closed and delete the partial file.
        let dest_trunc = dir.join("trunc.tar");
        let err = stream_commit_tar(&mut &b"partial-tar-15!"[..], &dest_trunc, &flag).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        assert!(!dest_trunc.exists(), "partial commit file must be removed on error");

        // 4. Stream ending while shutting_down is set must fail closed even on zero blocks.
        flag.store(true, Ordering::Release);
        let dest_shut = dir.join("shut.tar");
        let err = stream_commit_tar(&mut valid_file.as_slice(), &dest_shut, &flag).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
        assert!(!dest_shut.exists(), "interrupted commit file must be removed on error");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
