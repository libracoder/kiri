//! Linux: no VM. The guest agent (`kiri-init`) runs as a root process on the
//! host's kernel, and the vsock ports become unix sockets in a private
//! directory: the agent listens on `g<port>.sock`, the daemon on
//! `h<port>.sock`. Everything above this module is unchanged.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The same fields as on macOS, so callers build one `Config`. On Linux,
/// `initrd` names the agent binary (`kiri-init`) and `cmdline` holds its
/// arguments; kernel, disk, shares, memory and network fields do not apply:
/// the host provides them.
#[derive(Debug)]
pub struct Config {
    pub cpus: usize,
    pub memory_mib: u64,
    pub kernel: PathBuf,
    pub initrd: PathBuf,
    /// Optional `O_PATH` descriptor pinned to the agent binary at daemon start
    /// (design.md K1, Piece 3k-4): executed via `/proc/self/fd/<n>` so an
    /// upgrade replacing the on-disk file still launches the daemon's own inode.
    pub initrd_fd: Option<OwnedFd>,
    /// Optional custom kubelet root from `/etc/kiri/cri.toml` (`kubelet_root`),
    /// forwarded to `kiri-init` as `KIRI_KUBELET_ROOT` for CSI raw block devices.
    pub kubelet_root: Option<PathBuf>,
    pub cmdline: String,
    pub console: Option<OwnedFd>,
    pub agent_port: u32,
    pub disk: Option<PathBuf>,
    pub disk_read_only: bool,
    pub share: Option<crate::Share>,
    pub rosetta_tag: Option<String>,
    pub nat_mac: Option<String>,
    pub nat_userspace: bool,
    pub host_loopback: bool,
    pub router_port: Option<fn(u16) -> bool>,
    pub dns_resolver: Option<crate::DnsResolver>,
    pub nested_virtualization: bool,
}

#[derive(Debug)]
pub enum Event {
    /// The agent connected. The fd is a stream socket owned by the caller.
    GuestConnected(OwnedFd),
    /// The agent exited, with the reason if it failed.
    Stopped(Option<String>),
}

/// Lock-free (from `Vm`) handle that reports why the agent or KVM guest stopped,
/// probing `child.try_wait()` immediately for host-process agents when
/// `kiri-vm-reader` observes EOF before the background `watch` thread's next tick (#1444).
#[derive(Clone)]
pub struct StopReason {
    inner: StopReasonInner,
}

#[derive(Clone)]
enum StopReasonInner {
    Process {
        reason: Arc<Mutex<Option<String>>>,
        child: Arc<Mutex<Child>>,
    },
    #[cfg(target_os = "linux")]
    Kvm(Arc<Mutex<Option<String>>>),
}

impl std::fmt::Debug for StopReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let reason = match &self.inner {
            StopReasonInner::Process { reason, .. } => reason.lock().ok().and_then(|g| g.clone()),
            #[cfg(target_os = "linux")]
            StopReasonInner::Kvm(reason) => reason.lock().ok().and_then(|g| g.clone()),
        };
        f.debug_struct("StopReason").field("reason", &reason).finish()
    }
}

impl StopReason {
    pub fn get(&self) -> Option<String> {
        match &self.inner {
            #[cfg(target_os = "linux")]
            StopReasonInner::Kvm(reason) => reason.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            StopReasonInner::Process { reason, child } => {
                if let Some(why) = reason.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                    return Some(why);
                }
                // `exit_files()` closes the control socket slightly before `exit_notify()`
                // makes the zombie reapable by `waitpid(WNOHANG)`; retry briefly.
                for i in 0..10 {
                    if let Ok(mut ch) = child.try_lock() {
                        match ch.try_wait() {
                            Ok(Some(s)) => {
                                let why = if s.success() {
                                    "the agent exited cleanly (status 0)".to_owned()
                                } else {
                                    format!("the agent exited: {s}")
                                };
                                let mut slot = reason.lock().unwrap_or_else(|e| e.into_inner());
                                if slot.is_none() {
                                    *slot = Some(why.clone());
                                }
                                return slot.clone();
                            }
                            Ok(None) => {}
                            Err(e) => return Some(e.to_string()),
                        }
                    }
                    if i < 9 {
                        std::thread::sleep(Duration::from_millis(2));
                    }
                }
                reason.lock().unwrap_or_else(|e| e.into_inner()).clone()
            }
        }
    }
}

#[derive(Default)]
struct ListenersState {
    closed: bool,
    wake_rd: Option<Arc<OwnedFd>>,
    handles: Vec<JoinHandle<()>>,
}

impl std::fmt::Debug for ListenersState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ListenersState")
            .field("closed", &self.closed)
            .field("handles", &self.handles.len())
            .finish()
    }
}

/// Joins retired background threads on a dedicated reaper thread so `retire()`
/// and `Drop` enforce their deadlines even if a callback, `on_stop` hook, or
/// thread-local destructor blocks inside `pthread_join`.
struct JoinReaper {
    handle: JoinHandle<()>,
    done: Arc<(Mutex<bool>, Condvar)>,
}

impl JoinReaper {
    fn spawn(handles: Vec<JoinHandle<()>>) -> Result<Self, (io::Error, Vec<JoinHandle<()>>)> {
        let slot = Arc::new(Mutex::new(handles));
        let done = Arc::new((Mutex::new(false), Condvar::new()));
        let slot_bg = Arc::clone(&slot);
        let done_bg = Arc::clone(&done);
        match std::thread::Builder::new().name("kiri-agent-reap".into()).spawn(move || {
            let handles = std::mem::take(&mut *slot_bg.lock().unwrap_or_else(|e| e.into_inner()));
            for h in handles {
                let _ = h.join();
            }
            let (lock, cv) = &*done_bg;
            *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
            cv.notify_all();
        }) {
            Ok(handle) => Ok(Self { handle, done }),
            Err(e) => {
                let recovered = std::mem::take(&mut *slot.lock().unwrap_or_else(|e| e.into_inner()));
                Err((e, recovered))
            }
        }
    }

    fn wait_until(self, deadline: Instant) -> Result<(), Self> {
        let (lock, cv) = &*self.done;
        let mut finished = lock.lock().unwrap_or_else(|e| e.into_inner());
        while !*finished {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                drop(finished);
                return Err(self);
            }
            let (next, _) = cv.wait_timeout(finished, left).unwrap_or_else(|e| e.into_inner());
            finished = next;
        }
        drop(finished);
        let _ = self.handle.join();
        Ok(())
    }
}

fn join_if_other(handle: JoinHandle<()>) {
    if handle.thread().id() != std::thread::current().id() {
        let _ = handle.join();
    }
}

/// Removes a runtime directory, trying `rmdir(2)` first (which needs no file
/// descriptors, so an empty directory still cleans up under `EMFILE`) before
/// falling back to `remove_dir_all`.
fn remove_runtime_dir(dir: &Path) -> io::Result<()> {
    match std::fs::remove_dir(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => match std::fs::remove_dir_all(dir) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        },
    }
}

/// Creates a nonblocking `CLOEXEC` pipe used to wake every polling listener
/// thread simultaneously when a `ProcessVm` retires or drops.
fn shutdown_pipe() -> io::Result<(Arc<OwnedFd>, OwnedFd)> {
    let mut fds = [-1i32; 2];
    #[cfg(target_os = "linux")]
    {
        // SAFETY: `fds` is a valid 2-element array for `pipe2`.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `pipe2` succeeded and returned two newly opened FDs.
        let rd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let wr = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        Ok((Arc::new(rd), wr))
    }
    #[cfg(not(target_os = "linux"))]
    {
        // SAFETY: `fds` is a valid 2-element array for `pipe`.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `pipe` succeeded; wrap both FDs immediately so neither leaks on error.
        let rd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let wr = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        for fd in [rd.as_raw_fd(), wr.as_raw_fd()] {
            // SAFETY: `fd` is open and owned above.
            if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: `fd` is open and owned above.
            let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
            if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok((Arc::new(rd), wr))
    }
}

fn signal_wake_pipe(wake_wr: &Mutex<Option<OwnedFd>>) {
    if let Some(wr) = wake_wr.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let byte: u8 = 1;
        // Write 1 byte before closing so polling readers wake via POLLIN even if
        // a concurrent fork on non-Linux briefly inherited the write FD.
        // SAFETY: `wr` is an open nonblocking pipe write end owned here.
        let _ = unsafe { libc::write(wr.as_raw_fd(), (&byte as *const u8).cast(), 1) };
        drop(wr);
    }
}

/// Polls a nonblocking `UnixListener` alongside `wake_rd`, returning the next
/// accepted stream (switched back to blocking mode) or `None` once shutdown is
/// signaled or the listener encounters a fatal error.
fn poll_accept(listener: &UnixListener, wake_rd: &OwnedFd, closing: &AtomicBool) -> Option<UnixStream> {
    loop {
        if closing.load(Ordering::Acquire) {
            return None;
        }
        match listener.accept() {
            Ok((s, _)) => {
                if closing.load(Ordering::Acquire) {
                    return None;
                }
                let _ = s.set_nonblocking(false);
                return Some(s);
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::Interrupted | io::ErrorKind::ConnectionAborted) => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                let mut fds = [
                    libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 },
                    libc::pollfd { fd: wake_rd.as_raw_fd(), events: libc::POLLIN, revents: 0 },
                ];
                // SAFETY: `fds` holds 2 valid `pollfd` entries for open FDs owned by
                // `listener` and `wake_rd` for the full duration of `poll`.
                let rc = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, -1) };
                if rc < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return None;
                }
                if fds[1].revents != 0 || closing.load(Ordering::Acquire) {
                    return None;
                }
                if fds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                    return None;
                }
            }
            Err(e) if matches!(e.raw_os_error(), Some(libc::EMFILE | libc::ENFILE | libc::ENOBUFS | libc::ENOMEM)) => {
                // Transient FD/buffer pressure: pause on `wake_rd` instead of spinning.
                let mut pfd = libc::pollfd { fd: wake_rd.as_raw_fd(), events: libc::POLLIN, revents: 0 };
                // SAFETY: `pfd` references an open FD owned by `wake_rd`.
                let rc = unsafe { libc::poll(&mut pfd, 1, 50) };
                if rc > 0 || closing.load(Ordering::Acquire) {
                    return None;
                }
            }
            Err(_) => return None,
        }
    }
}

struct ProcessVm {
    dir: PathBuf,
    child: Arc<Mutex<Child>>,
    events: Receiver<Event>,
    closing: Arc<AtomicBool>,
    wake_wr: Arc<Mutex<Option<OwnedFd>>>,
    listeners: Mutex<ListenersState>,
    watch_wake: Arc<(Mutex<bool>, Condvar)>,
    watch_handle: Mutex<Option<JoinHandle<()>>>,
    reaper: Mutex<Option<JoinReaper>>,
    retired: bool,
    stopped: Arc<Mutex<OnStop>>,
    stop_reason: Arc<Mutex<Option<String>>>,
}

impl std::fmt::Debug for ProcessVm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcessVm")
            .field("dir", &self.dir)
            .field("retired", &self.retired)
            .field("closing", &self.closing)
            .field("listeners", &self.listeners)
            .field("stopped", &self.stopped)
            .field("stop_reason", &self.stop_reason)
            .finish()
    }
}

impl ProcessVm {
    /// Signals every polling listener thread to stop, prevents new `listen()`
    /// registrations, and drops the VM's own `wake_rd` reference so the read
    /// end closes as soon as the already-spawned listener threads exit.
    fn begin_stop_listeners(&self) {
        self.closing.store(true, Ordering::Release);
        signal_wake_pipe(&self.wake_wr);
        let wake_rd = {
            let mut st = self.listeners.lock().unwrap_or_else(|e| e.into_inner());
            st.closed = true;
            st.wake_rd.take()
        };
        drop(wake_rd);
    }

    fn notify_watcher(&self) {
        let (lock, cv) = &*self.watch_wake;
        *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
        cv.notify_all();
    }

    /// Collects all background thread handles (`kiri-agent-accept`,
    /// `kiri-agent-<port>`, and `kiri-agent-wait`) and waits up to `deadline`
    /// for a reaper thread to finish joining them all (including any
    /// thread-local destructors). Retains the reaper on `TimedOut` for retry.
    fn reap_threads_until(&self, deadline: Instant) -> io::Result<()> {
        let current_id = std::thread::current().id();
        let mut pending = {
            let mut st = self.listeners.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut st.handles)
        };
        if let Some(h) = self.watch_handle.lock().unwrap_or_else(|e| e.into_inner()).take() {
            pending.push(h);
        }
        pending.retain(|h| h.thread().id() != current_id);

        let reaper = if let Some(existing) = self.reaper.lock().unwrap_or_else(|e| e.into_inner()).take() {
            // Re-park any newly gathered handles (impossible under `&mut self`,
            // handled defensively) if a reaper was already active.
            if !pending.is_empty() {
                self.listeners.lock().unwrap_or_else(|e| e.into_inner()).handles.extend(pending);
            }
            Some(existing)
        } else if !pending.is_empty() {
            match JoinReaper::spawn(pending) {
                Ok(reaper) => Some(reaper),
                Err((e, recovered)) => {
                    self.listeners.lock().unwrap_or_else(|e| e.into_inner()).handles.extend(recovered);
                    return Err(e);
                }
            }
        } else {
            None
        };

        if let Some(reaper) = reaper {
            if let Err(still_running) = reaper.wait_until(deadline) {
                *self.reaper.lock().unwrap_or_else(|e| e.into_inner()) = Some(still_running);
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "process backend retirement is still waiting on background threads",
                ));
            }
        }
        Ok(())
    }
}

enum VmBackend {
    Process(ProcessVm),
    #[cfg(target_os = "linux")]
    Kvm(crate::kvm::KvmVm),
}

pub struct Vm {
    backend: VmBackend,
}

impl std::fmt::Debug for Vm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.backend {
            VmBackend::Process(p) => f.debug_tuple("Vm::Process").field(p).finish(),
            #[cfg(target_os = "linux")]
            VmBackend::Kvm(_) => f.write_str("Vm::Kvm(..)"),
        }
    }
}

/// See `Vm::on_stop`.
#[derive(Default)]
struct OnStop {
    stopped: bool,
    hook: Option<Box<dyn FnOnce() + Send>>,
}

impl std::fmt::Debug for OnStop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OnStop").field("stopped", &self.stopped).field("hook", &self.hook.is_some()).finish()
    }
}

fn runtime_directory(root: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    root.join(format!("kiri-agent-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)))
}

/// A connection to one of the agent's ports.
#[derive(Debug)]
pub struct VsockStream {
    pub fd: OwnedFd,
}

/// What `Vm::listen` calls for each connection the agent makes.
pub type Handler = Box<dyn Fn(VsockStream) + Send + Sync>;

/// Atomically records macOS `"vmm"` and nested-virtualization state (no-op on Linux).
pub fn set_vmm_state(_vmm: Option<&str>, _nested: bool) {}

/// Records the macOS `"vmm"` setting from `vm.json` (no-op on Linux).
pub fn set_vmm_config(_vmm: Option<&str>) {}

/// Records whether macOS nested virtualization is enabled (no-op on Linux).
pub fn set_vmm_nested_config(_nested: bool) {}

/// True when this host can run Kiri's native macOS Hypervisor.framework backend.
pub fn hvf_supported() -> bool {
    false
}

/// True when Kiri's native macOS Hypervisor.framework backend is active.
pub fn hvf_active() -> bool {
    false
}

/// Active backend name surfaced in `/info` and `kiri diag`.
pub fn vmm_backend() -> &'static str {
    "linux"
}

/// Rosetta is a macOS feature.
pub fn rosetta_installed() -> bool {
    false
}

/// On Linux/WSL2, containers use the host kernel's `/dev/kvm` directly.
pub fn nested_virtualization_hw_supported() -> bool {
    nested_virtualization_supported()
}

/// On Linux/WSL2, containers use the host kernel's `/dev/kvm` directly.
pub fn nested_virtualization_supported_for(_vmm: Option<&str>) -> bool {
    nested_virtualization_supported()
}

/// On Linux/WSL2, containers use the host kernel's `/dev/kvm` directly.
pub fn nested_virtualization_supported() -> bool {
    Path::new("/dev/kvm").exists()
}

/// Explanation when `/dev/kvm` is absent on a Linux/WSL2 host.
pub fn nested_virtualization_unsupported_reason_for(_vmm: Option<&str>) -> &'static str {
    nested_virtualization_unsupported_reason()
}

/// Explanation when `/dev/kvm` is absent on a Linux/WSL2 host.
pub fn nested_virtualization_unsupported_reason() -> &'static str {
    "/dev/kvm is not available on this host"
}

/// Watches the agent process: says when it exits, then runs the hook given
/// to `Vm::on_stop`. Wakes immediately when `wake` is notified after retirement.
fn watch(
    waiter: Arc<Mutex<Child>>,
    tx: mpsc::Sender<Event>,
    on_stop: Arc<Mutex<OnStop>>,
    stop_reason: Arc<Mutex<Option<String>>>,
    wake: Arc<(Mutex<bool>, Condvar)>,
) -> io::Result<JoinHandle<()>> {
    std::thread::Builder::new().name("kiri-agent-wait".into()).spawn(move || loop {
        let status = waiter.lock().unwrap_or_else(|e| e.into_inner()).try_wait();
        let (reason, event) = match status {
            Ok(Some(s)) => {
                let why = if s.success() {
                    "the agent exited cleanly (status 0)".to_owned()
                } else {
                    format!("the agent exited: {s}")
                };
                (why, Event::Stopped((!s.success()).then(|| format!("the agent exited: {s}"))))
            }
            Ok(None) => {
                let (lock, cv) = &*wake;
                let mut woken = lock.lock().unwrap_or_else(|e| e.into_inner());
                if *woken {
                    *woken = false;
                    continue;
                }
                let _ = cv.wait_timeout(woken, Duration::from_millis(100));
                continue;
            }
            Err(e) => (e.to_string(), Event::Stopped(Some(e.to_string()))),
        };
        *stop_reason.lock().unwrap_or_else(|e| e.into_inner()) = Some(reason);
        let _ = tx.send(event);
        let hook = {
            let mut g = on_stop.lock().unwrap_or_else(|e| e.into_inner());
            g.stopped = true;
            g.hook.take()
        };
        if let Some(hook) = hook {
            hook();
        }
        return;
    })
}

impl Vm {
    /// Containers need root on a Linux host (namespaces, cgroups, netlink).
    pub fn is_supported() -> bool {
        // SAFETY: geteuid cannot fail.
        unsafe { libc::geteuid() == 0 }
    }

    /// True when `/dev/kvm` is accessible on this Linux host for Tier-2 KVM microVMs.
    pub fn kvm_supported() -> bool {
        #[cfg(target_os = "linux")]
        {
            crate::kvm::is_supported()
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    /// True when this `Vm` instance is backed by a Linux KVM microVM rather
    /// than a host-kernel `kiri-init` process.
    pub fn is_kvm(&self) -> bool {
        match &self.backend {
            VmBackend::Process(_) => false,
            #[cfg(target_os = "linux")]
            VmBackend::Kvm(_) => true,
        }
    }

    pub fn start(cfg: Config) -> io::Result<Vm> {
        #[cfg(target_os = "linux")]
        if !cfg.kernel.as_os_str().is_empty() {
            let kvm = crate::kvm::KvmVm::start(cfg)?;
            return Ok(Vm { backend: VmBackend::Kvm(kvm) });
        }
        // The agent's sockets take root commands, so their folder must be
        // root's alone: /run, not an inherited XDG_RUNTIME_DIR (`sudo -E`
        // keeps the user's, where they could have put the folder first).
        Self::start_in(cfg, Path::new("/run"))
    }

    fn start_in(cfg: Config, run_root: &Path) -> io::Result<Vm> {
        // Create the shutdown pipe before creating the runtime directory so
        // `EMFILE` fails before leaving an empty directory behind.
        let (wake_rd, wake_wr_fd) = shutdown_pipe()?;
        let dir = runtime_directory(run_root);
        // Made private in one step; an existing entry (a planted folder or
        // link) fails it rather than being used.
        std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700).create(&dir)?;

        let closing = Arc::new(AtomicBool::new(false));
        let wake_wr = Arc::new(Mutex::new(Some(wake_wr_fd)));

        struct StartGuard {
            dir: PathBuf,
            closing: Arc<AtomicBool>,
            wake_rd: Option<Arc<OwnedFd>>,
            wake_wr: Arc<Mutex<Option<OwnedFd>>>,
            accept: Option<JoinHandle<()>>,
            child: Option<Arc<Mutex<Child>>>,
            armed: bool,
        }
        impl Drop for StartGuard {
            fn drop(&mut self) {
                if !self.armed {
                    return;
                }
                self.closing.store(true, Ordering::Release);
                signal_wake_pipe(&self.wake_wr);
                if let Some(child) = self.child.take() {
                    let mut ch = child.lock().unwrap_or_else(|e| e.into_inner());
                    let _ = ch.kill();
                    let _ = ch.wait();
                }
                if let Some(handle) = self.accept.take() {
                    join_if_other(handle);
                }
                drop(self.wake_rd.take());
                let _ = remove_runtime_dir(&self.dir);
            }
        }
        let mut guard = StartGuard {
            dir: dir.clone(),
            closing: closing.clone(),
            wake_rd: Some(wake_rd),
            wake_wr: wake_wr.clone(),
            accept: None,
            child: None,
            armed: true,
        };

        if let Some(port) = cfg
            .cmdline
            .split_whitespace()
            .find_map(|w| w.strip_prefix("kiri.mirror_port="))
            .and_then(|s| s.parse::<u16>().ok())
            .filter(|&p| p > 0)
        {
            let _ = std::fs::write(dir.join("mirror-port"), format!("{port}\n"));
        }
        let (sender, events) = mpsc::channel();
        // The agent's first dial: the host's control connection.
        let control = UnixListener::bind(dir.join(format!("h{}.sock", cfg.agent_port)))?;
        control.set_nonblocking(true)?;
        let tx = sender.clone();
        let accept_wake = Arc::clone(guard.wake_rd.as_ref().expect("wake_rd armed"));
        let accept_closing = closing.clone();
        let accept_handle = std::thread::Builder::new().name("kiri-agent-accept".into()).spawn(move || {
            if let Some(s) = poll_accept(&control, &accept_wake, &accept_closing) {
                let _ = tx.send(Event::GuestConnected(OwnedFd::from(s)));
            }
        })?;
        guard.accept = Some(accept_handle);
        let mut cmd = if let Some(ref fd) = cfg.initrd_fd {
            let raw = fd.as_raw_fd();
            let mut c = Command::new(format!("/proc/self/fd/{raw}"));
            c.arg0("kiri-init");
            // SAFETY: only async-signal-safe `fcntl(F_SETFD, 0)` in child so
            // `/proc/self/fd/<raw>` stays open across `execve` resolution.
            unsafe {
                c.pre_exec(move || {
                    if libc::fcntl(raw, libc::F_SETFD, 0) < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                });
            }
            c
        } else {
            Command::new(&cfg.initrd)
        };
        cmd.args(cfg.cmdline.split_whitespace().filter(|w| !w.starts_with("kiri.mirror_port=")))
            .env("KIRI_AGENT_DIR", &dir)
            .env_remove("KIRI_SOCKET");
        if let Some(data) = &cfg.disk {
            cmd.env("KIRI_AGENT_DATA", data);
        } else {
            cmd.env_remove("KIRI_AGENT_DATA");
        }
        if let Some(root) = &cfg.kubelet_root {
            cmd.env("KIRI_KUBELET_ROOT", root);
        } else {
            cmd.env_remove("KIRI_KUBELET_ROOT");
        }
        if let Some(fd) = cfg.console {
            cmd.stderr(std::process::Stdio::from(fd.try_clone()?)).stdout(std::process::Stdio::from(fd));
        } else {
            cmd.stdout(std::process::Stdio::null());
        }
        let child = Arc::new(Mutex::new(cmd.spawn().map_err(|e| io::Error::new(e.kind(), format!("starting {}: {e}", cfg.initrd.display())))?));
        guard.child = Some(child.clone());
        drop(cfg.initrd_fd);
        let stopped = Arc::new(Mutex::new(OnStop::default()));
        let stop_reason = Arc::new(Mutex::new(None));
        let watch_wake = Arc::new((Mutex::new(false), Condvar::new()));
        let watch_handle = watch(child.clone(), sender, stopped.clone(), stop_reason.clone(), watch_wake.clone())?;
        let accept_handle = guard.accept.take();
        let wake_rd = guard.wake_rd.take();
        guard.armed = false;
        let mut handles = Vec::new();
        if let Some(h) = accept_handle {
            handles.push(h);
        }
        Ok(Vm {
            backend: VmBackend::Process(ProcessVm {
                dir,
                child,
                events,
                closing,
                wake_wr,
                listeners: Mutex::new(ListenersState { closed: false, wake_rd, handles }),
                watch_wake,
                watch_handle: Mutex::new(Some(watch_handle)),
                reaper: Mutex::new(None),
                retired: false,
                stopped,
                stop_reason,
            }),
        })
    }

    /// The folder of the host-process agent's sockets, private to root, where
    /// it also leaves notes for the engine. Empty for KVM microVMs.
    pub fn agent_dir(&self) -> &Path {
        match &self.backend {
            VmBackend::Process(p) => &p.dir,
            #[cfg(target_os = "linux")]
            VmBackend::Kvm(_) => Path::new(""),
        }
    }

    pub fn next_event(&self, timeout: Duration) -> Option<Event> {
        match &self.backend {
            VmBackend::Process(p) => p.events.recv_timeout(timeout).ok(),
            #[cfg(target_os = "linux")]
            VmBackend::Kvm(k) => k.next_event(timeout),
        }
    }

    /// Shared handle reporting why the agent or microVM stopped, so the daemon
    /// can log it without locking the `Vm`.
    pub fn stop_reason_handle(&self) -> StopReason {
        match &self.backend {
            VmBackend::Process(p) => StopReason {
                inner: StopReasonInner::Process {
                    reason: p.stop_reason.clone(),
                    child: p.child.clone(),
                },
            },
            #[cfg(target_os = "linux")]
            VmBackend::Kvm(k) => StopReason { inner: StopReasonInner::Kvm(k.stop_reason()) },
        }
    }

    /// Runs `hook` once the agent process or KVM microVM has exited (at once if it has).
    pub fn on_stop(&self, hook: Box<dyn FnOnce() + Send>) {
        match &self.backend {
            VmBackend::Process(p) => {
                let mut g = p.stopped.lock().unwrap_or_else(|e| e.into_inner());
                if g.stopped {
                    drop(g);
                    hook();
                } else {
                    g.hook = Some(hook);
                }
            }
            #[cfg(target_os = "linux")]
            VmBackend::Kvm(k) => k.on_stop(hook),
        }
    }

    pub fn force_stop(&self) {
        match &self.backend {
            VmBackend::Process(p) => {
                let _ = p.child.lock().unwrap_or_else(|e| e.into_inner()).kill();
            }
            #[cfg(target_os = "linux")]
            VmBackend::Kvm(k) => k.force_stop(),
        }
    }

    pub fn is_running(&self) -> bool {
        match &self.backend {
            VmBackend::Process(p) => matches!(p.child.lock().unwrap_or_else(|e| e.into_inner()).try_wait(), Ok(None)),
            #[cfg(target_os = "linux")]
            VmBackend::Kvm(k) => k.is_running(),
        }
    }

    /// Confirms exit and completes cleanup before a successor starts.
    pub fn retire(&mut self, graceful: Duration, forced: Duration) -> io::Result<()> {
        match &mut self.backend {
            VmBackend::Process(p) => {
                if p.retired {
                    return Ok(());
                }
                let deadline = Instant::now() + graceful + forced;
                p.begin_stop_listeners();
                let child = &p.child;
                super::stop::retire(
                    || child.lock().unwrap_or_else(|e| e.into_inner()).try_wait().map(|s| s.is_some()),
                    |_| child.lock().unwrap_or_else(|e| e.into_inner()).kill(),
                    graceful,
                    forced,
                )?;
                p.notify_watcher();
                p.reap_threads_until(deadline)?;
                while p.events.try_recv().is_ok() {}
                remove_runtime_dir(&p.dir)?;
                p.retired = true;
                Ok(())
            }
            #[cfg(target_os = "linux")]
            VmBackend::Kvm(k) => k.retire(graceful, forced),
        }
    }

    /// Stops the VM and joins all host I/O worker threads for a process that is
    /// about to exit, deferring guest RAM and KVM fd teardown to the OS.
    pub fn quiesce_for_exit(&mut self, graceful: Duration, forced: Duration) -> io::Result<()> {
        match &mut self.backend {
            VmBackend::Process(_) => self.retire(graceful, forced),
            #[cfg(target_os = "linux")]
            VmBackend::Kvm(k) => k.quiesce_for_exit(graceful, forced),
        }
    }

    /// Sets the guest balloon target for KVM microVMs; returns `None` for
    /// host-process agents that share the host kernel's memory directly.
    #[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
    pub fn set_memory_target(&self, bytes: u64) -> Option<u64> {
        match &self.backend {
            VmBackend::Process(_) => None,
            #[cfg(target_os = "linux")]
            VmBackend::Kvm(k) => k.set_memory_target(bytes),
        }
    }

    /// Accepts the agent's connections to `port`.
    pub fn listen(&self, port: u32, handler: Handler) -> io::Result<()> {
        match &self.backend {
            VmBackend::Process(p) => {
                if p.closing.load(Ordering::Acquire) {
                    return Err(io::Error::new(io::ErrorKind::NotConnected, "the VM is retiring"));
                }
                let wake_rd = {
                    let st = p.listeners.lock().unwrap_or_else(|e| e.into_inner());
                    if st.closed {
                        return Err(io::Error::new(io::ErrorKind::NotConnected, "the VM is retiring"));
                    }
                    match &st.wake_rd {
                        Some(rd) => Arc::clone(rd),
                        None => return Err(io::Error::new(io::ErrorKind::NotConnected, "the VM is retiring")),
                    }
                };
                let path = p.dir.join(format!("h{port}.sock"));
                let _ = std::fs::remove_file(&path);
                let l = UnixListener::bind(&path)?;
                l.set_nonblocking(true)?;
                let closing = p.closing.clone();
                let handle = std::thread::Builder::new().name(format!("kiri-agent-{port}")).spawn(move || {
                    while let Some(s) = poll_accept(&l, &wake_rd, &closing) {
                        handler(VsockStream { fd: OwnedFd::from(s) });
                    }
                })?;
                let mut st = p.listeners.lock().unwrap_or_else(|e| e.into_inner());
                if st.closed {
                    drop(st);
                    join_if_other(handle);
                    let _ = std::fs::remove_file(&path);
                    return Err(io::Error::new(io::ErrorKind::NotConnected, "the VM is retiring"));
                }
                st.handles.push(handle);
                Ok(())
            }
            #[cfg(target_os = "linux")]
            VmBackend::Kvm(k) => {
                let handler = Arc::new(handler);
                k.listen(
                    port,
                    Arc::new(move |fd| {
                        handler(VsockStream { fd });
                    }),
                )
            }
        }
    }

    /// Opens a stream to a port the agent listens on.
    pub fn connect(&self, port: u32) -> io::Result<VsockStream> {
        self.connector().connect(port)
    }

    /// What opens streams to the agent's ports from any thread, while the
    /// `Vm` itself is kept elsewhere.
    pub fn connector(&self) -> Connector {
        match &self.backend {
            VmBackend::Process(p) => Connector {
                inner: ConnectorInner::Process { dir: p.dir.clone(), closing: p.closing.clone() },
            },
            #[cfg(target_os = "linux")]
            VmBackend::Kvm(k) => Connector { inner: ConnectorInner::Kvm(k.connector()) },
        }
    }
}

enum ConnectorInner {
    Process {
        dir: PathBuf,
        closing: Arc<AtomicBool>,
    },
    #[cfg(target_os = "linux")]
    Kvm(crate::kvm::KvmConnector),
}

/// Opens streams to the agent's ports (`Vm::connector`).
pub struct Connector {
    inner: ConnectorInner,
}

impl std::fmt::Debug for Connector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.inner {
            ConnectorInner::Process { dir, .. } => f.debug_struct("Connector::Process").field("dir", dir).finish(),
            #[cfg(target_os = "linux")]
            ConnectorInner::Kvm(_) => f.write_str("Connector::Kvm(..)"),
        }
    }
}

impl Connector {
    /// Opens a stream to a port the agent listens on. Its listeners appear
    /// just after it connects, so a moment of waiting is allowed for.
    pub fn connect(&self, port: u32) -> io::Result<VsockStream> {
        match &self.inner {
            #[cfg(target_os = "linux")]
            ConnectorInner::Kvm(k) => k.connect(port).map(|fd| VsockStream { fd }),
            ConnectorInner::Process { dir, closing } => {
                let path = dir.join(format!("g{port}.sock"));
                let deadline = Instant::now() + Duration::from_secs(2);
                loop {
                    if closing.load(Ordering::Acquire) {
                        return Err(io::Error::new(io::ErrorKind::NotConnected, "the VM is retiring"));
                    }
                    match UnixStream::connect(&path) {
                        Ok(s) => return Ok(VsockStream { fd: OwnedFd::from(s) }),
                        Err(e)
                            if Instant::now() < deadline
                                && matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused) =>
                        {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(e) => return Err(e),
                    }
                }
            }
        }
    }
}

impl Drop for ProcessVm {
    fn drop(&mut self) {
        if self.retired {
            return;
        }
        self.begin_stop_listeners();
        {
            let mut ch = self.child.lock().unwrap_or_else(|e| e.into_inner());
            let _ = ch.kill();
            let _ = ch.wait();
        }
        self.notify_watcher();
        let deadline = Instant::now() + Duration::from_secs(5);
        let _ = self.reap_threads_until(deadline);
        while self.events.try_recv().is_ok() {}
        let _ = remove_runtime_dir(&self.dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let root = runtime_directory(&std::env::temp_dir());
            std::fs::create_dir(&root).unwrap();
            Self(root)
        }

        fn vm(&self, name: &str, child: Child) -> Vm {
            let dir = self.0.join(name);
            std::fs::create_dir(&dir).unwrap();
            let (_, events) = mpsc::channel();
            let (wake_rd, wake_wr) = shutdown_pipe().unwrap();
            Vm {
                backend: VmBackend::Process(ProcessVm {
                    dir,
                    child: Arc::new(Mutex::new(child)),
                    events,
                    closing: Arc::new(AtomicBool::new(false)),
                    wake_wr: Arc::new(Mutex::new(Some(wake_wr))),
                    listeners: Mutex::new(ListenersState {
                        closed: false,
                        wake_rd: Some(wake_rd),
                        handles: Vec::new(),
                    }),
                    watch_wake: Arc::new((Mutex::new(false), Condvar::new())),
                    watch_handle: Mutex::new(None),
                    reaper: Mutex::new(None),
                    retired: false,
                    stopped: Default::default(),
                    stop_reason: Arc::new(Mutex::new(None)),
                }),
            }
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn as_process(vm: &Vm) -> &ProcessVm {
        match &vm.backend {
            VmBackend::Process(p) => p,
            #[cfg(target_os = "linux")]
            VmBackend::Kvm(_) => unreachable!(),
        }
    }

    fn as_process_mut(vm: &mut Vm) -> &mut ProcessVm {
        match &mut vm.backend {
            VmBackend::Process(p) => p,
            #[cfg(target_os = "linux")]
            VmBackend::Kvm(_) => unreachable!(),
        }
    }

    #[test]
    fn retirement_waits_for_a_natural_exit_and_finishes_cleanup() {
        let fixture = Fixture::new();
        let marker = fixture.0.join("flushed");
        let child = Command::new("/bin/sh").args(["-c", "printf flushed > \"$1\"", "sh"]).arg(&marker).spawn().unwrap();
        let mut vm = fixture.vm("natural", child);
        let dir = as_process(&vm).dir.clone();
        vm.retire(Duration::from_secs(2), Duration::from_secs(1)).unwrap();
        assert!(as_process(&vm).child.lock().unwrap().try_wait().unwrap().unwrap().success(), "retirement must allow the graceful flush to finish");
        assert_eq!(std::fs::read_to_string(marker).unwrap(), "flushed");
        assert!(!dir.exists());
        vm.retire(Duration::ZERO, Duration::ZERO).unwrap();
    }

    #[test]
    fn retained_old_handles_cannot_reach_or_delete_the_successor() {
        let fixture = Fixture::new();
        let child = Command::new("/bin/sleep").arg("60").spawn().unwrap();
        let mut old = fixture.vm("generation", child);
        let connector = old.connector();
        let dir = as_process(&old).dir.clone();
        old.retire(Duration::ZERO, Duration::from_secs(2)).unwrap();
        assert!(as_process(&old).child.lock().unwrap().try_wait().unwrap().is_some(), "force-stop success must mean the child was reaped");
        assert!(!dir.exists());
        std::fs::create_dir(&dir).unwrap();
        let listener = UnixListener::bind(dir.join("g123.sock")).unwrap();
        assert_eq!(connector.connect(123).unwrap_err().kind(), io::ErrorKind::NotConnected);
        drop(old);
        assert!(dir.exists(), "late destruction of a retired VM must not remove successor resources");
        assert!(dir.join("g123.sock").exists());
        drop(listener);
    }

    #[test]
    fn cleanup_failure_retains_ownership_and_can_be_retried() {
        let fixture = Fixture::new();
        let child = Command::new("/bin/sleep").arg("60").spawn().unwrap();
        let mut vm = fixture.vm("cleanup", child);
        let dir = as_process(&vm).dir.clone();
        std::fs::remove_dir(&dir).unwrap();
        std::fs::write(&dir, b"not a directory").unwrap();
        assert!(vm.retire(Duration::ZERO, Duration::from_secs(2)).is_err());
        assert!(!as_process(&vm).retired, "cleanup failure must not authorize a successor");
        assert!(dir.is_file());
        std::fs::remove_file(&dir).unwrap();
        std::fs::create_dir(&dir).unwrap();
        vm.retire(Duration::ZERO, Duration::from_secs(2)).unwrap();
        assert!(as_process(&vm).retired);
    }

    /// The hook runs once the agent process exits, whatever still holds its
    /// connection; given after the exit, it runs at once.
    #[test]
    fn the_stop_hook_runs_when_the_agent_exits() {
        let child = Arc::new(Mutex::new(Command::new("/bin/sleep").arg("0.3").spawn().unwrap()));
        let (tx, events) = mpsc::channel();
        let on_stop = Arc::new(Mutex::new(OnStop::default()));
        let stop_reason = Arc::new(Mutex::new(None));
        let watch_wake = Arc::new((Mutex::new(false), Condvar::new()));
        let watch_handle = watch(child.clone(), tx, on_stop.clone(), stop_reason.clone(), watch_wake).unwrap();
        let (ran, seen) = mpsc::channel();
        let vm_like = |hook: Box<dyn FnOnce() + Send>| {
            let mut g = on_stop.lock().unwrap();
            assert!(!g.stopped);
            g.hook = Some(hook);
        };
        let t = std::time::Instant::now();
        let r = ran.clone();
        vm_like(Box::new(move || r.send(t.elapsed()).unwrap()));
        let after = seen.recv_timeout(Duration::from_secs(5)).expect("the hook ran");
        assert!(after >= Duration::from_millis(250), "not before the agent exited: {after:?}");
        assert!(matches!(events.recv_timeout(Duration::from_secs(1)), Ok(Event::Stopped(None))));
        watch_handle.join().unwrap();
        // Given after the exit: at once.
        let fixture = Fixture::new();
        let mut vm = fixture.vm("late", Command::new("/bin/sh").args(["-c", "true"]).spawn().unwrap());
        as_process_mut(&mut vm).stopped = on_stop;
        vm.on_stop(Box::new(move || ran.send(Duration::ZERO).unwrap()));
        assert_eq!(seen.try_recv(), Ok(Duration::ZERO));
    }

    #[test]
    fn runtime_directories_belong_to_one_generation() {
        let root = Path::new("/run");
        assert_ne!(runtime_directory(root), runtime_directory(root));
    }

    fn open_fd_count() -> usize {
        for dir in ["/proc/self/fd", "/dev/fd"] {
            if let Ok(rd) = std::fs::read_dir(dir) {
                return rd.count();
            }
        }
        panic!("neither /proc/self/fd nor /dev/fd is readable");
    }

    fn test_config(initrd: &str, cmdline: &str, agent_port: u32) -> Config {
        Config {
            cpus: 1,
            memory_mib: 64,
            kernel: PathBuf::new(),
            initrd: PathBuf::from(initrd),
            initrd_fd: None,
            kubelet_root: None,
            cmdline: cmdline.into(),
            console: None,
            agent_port,
            disk: None,
            disk_read_only: false,
            share: None,
            rosetta_tag: None,
            nat_mac: None,
            nat_userspace: false,
            host_loopback: true,
            router_port: None,
            dns_resolver: None,
            nested_virtualization: false,
        }
    }

    /// Repeated wake/listen/retire cycles (and Drop without explicit retire)
    /// must release every `kiri-agent-*` listener thread, control-accept
    /// thread, watcher thread, listening Unix socket FD, wake-pipe FD, and
    /// runtime directory so thousands of idle sleep/wake cycles stay O(1)
    /// bounded (#1758).
    #[test]
    fn repeated_wake_retire_cycles_do_not_leak_listener_threads_or_fds() {
        use std::io::{Read as _, Write as _};

        let fixture = Fixture::new();
        // 4-digit ports keep `kiri-agent-<port>` at 15 bytes (`TASK_COMM_LEN - 1`)
        // so Linux `/proc/self/task/*/comm` records the exact thread name.
        let ports = [9026u32, 9027, 9038, 9041, 9042];
        let cycles = 48usize;

        #[cfg(target_os = "linux")]
        let task_comms = || -> Vec<String> {
            std::fs::read_dir("/proc/self/task")
                .unwrap()
                .flatten()
                .filter_map(|e| std::fs::read_to_string(e.path().join("comm")).ok())
                .map(|s| s.trim().to_owned())
                .collect()
        };

        // Warm up once before capturing baseline FDs.
        {
            let mut vm = Vm::start_in(test_config("/bin/sleep", "60", 9024), &fixture.0).unwrap();
            for &port in &ports {
                vm.listen(port, Box::new(|_| {})).unwrap();
            }
            vm.retire(Duration::ZERO, Duration::from_secs(2)).unwrap();
        }

        let fds_before = open_fd_count();
        let mut retained = Vec::new();
        for cycle in 0..cycles {
            let mut vm = Vm::start_in(test_config("/bin/sleep", "60", 9024), &fixture.0).unwrap();
            let dir = vm.agent_dir().to_path_buf();

            // Exercise the one-shot control socket on even cycles and leave it
            // unaccepted on odd cycles (simulating an agent that exits before
            // connecting) to cover both paths.
            if cycle % 2 == 0 {
                let mut ctl = UnixStream::connect(dir.join("h9024.sock")).unwrap();
                ctl.write_all(b"hi").unwrap();
                let ev = vm.next_event(Duration::from_secs(2)).expect("GuestConnected");
                let Event::GuestConnected(fd) = ev else { panic!("expected GuestConnected, got {ev:?}") };
                let mut s = UnixStream::from(fd);
                let mut buf = [0u8; 2];
                s.read_exact(&mut buf).unwrap();
                assert_eq!(&buf, b"hi");
            }

            let (tx, rx) = mpsc::channel();
            for (idx, &port) in ports.iter().enumerate() {
                let tx = tx.clone();
                vm.listen(
                    port,
                    Box::new(move |stream| {
                        let mut s = UnixStream::from(stream.fd);
                        let mut buf = [0u8; 4];
                        if idx == 0 && s.read_exact(&mut buf).is_ok() {
                            let _ = tx.send(buf);
                        }
                    }),
                )
                .unwrap();
            }

            #[cfg(target_os = "linux")]
            if cycle == 0 {
                // Prove that the Linux thread names are observable while live,
                // so the post-retire zero-leak check below is non-vacuous.
                let expected: Vec<String> = ports.iter().map(|p| format!("kiri-agent-{p}")).collect();
                let deadline = Instant::now() + Duration::from_secs(1);
                loop {
                    let comms = task_comms();
                    if expected.iter().all(|name| comms.iter().any(|c| c == name))
                        && comms.iter().any(|c| c == "kiri-agent-wait")
                    {
                        break;
                    }
                    assert!(
                        Instant::now() < deadline,
                        "expected live listener/watcher names {expected:?} in /proc/self/task: {comms:?}"
                    );
                    std::thread::sleep(Duration::from_millis(5));
                }
            }

            // Verify accepted port stream is blocking and functional.
            let mut client = UnixStream::connect(dir.join(format!("h{}.sock", ports[0]))).unwrap();
            client.write_all(b"ping").unwrap();
            assert_eq!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), *b"ping");
            drop(client);

            // Alternate between Drop, immediate retire+drop, and retained retired Vm
            // (verifying retire() releases wake-pipe FDs immediately rather than
            // holding them until Drop).
            if cycle % 3 == 0 {
                drop(vm);
            } else {
                let wake_rd_weak = Arc::downgrade(
                    as_process(&vm)
                        .listeners
                        .lock()
                        .unwrap()
                        .wake_rd
                        .as_ref()
                        .expect("live VM holds wake_rd"),
                );
                vm.retire(Duration::ZERO, Duration::from_secs(2)).unwrap();
                assert!(
                    wake_rd_weak.upgrade().is_none(),
                    "retired VM must release wake_rd before Drop (cycle {cycle})"
                );
                assert!(
                    as_process(&vm).wake_wr.lock().unwrap().is_none(),
                    "retired VM must close wake_wr (cycle {cycle})"
                );
                assert!(vm.listen(ports[0], Box::new(|_| {})).is_err(), "listen after retire must fail");
                if cycle >= 6 {
                    retained.push(vm);
                }
            }
            assert!(!dir.exists(), "runtime directory must be removed after cycle {cycle}");
        }

        // Check FDs BEFORE dropping `retained` retired VMs as well, to verify
        // retired VMs release wake-pipe FDs on `retire()` rather than `Drop`.
        assert!(retained.len() > 24, "must retain enough VMs to catch 1-FD leaks: {}", retained.len());
        let fds_while_retained = open_fd_count();
        assert!(
            fds_while_retained <= fds_before + 24,
            "FD count grew across {cycles} wake/retire cycles (with {} retired VMs retained): before={fds_before}, after={fds_while_retained}",
            retained.len()
        );
        drop(retained);

        let fds_after = open_fd_count();
        // 48 cycles * (5 port listeners + 1 control socket + 2 pipe ends) = 384 FDs
        // if leaked; allow a small margin for parallel unit tests in the same process.
        assert!(
            fds_after <= fds_before + 24,
            "FD count grew across {cycles} wake/retire cycles: before={fds_before}, after={fds_after}"
        );

        #[cfg(target_os = "linux")]
        {
            // Verify zero leaked `kiri-agent-90*` listener threads and bounded
            // `kiri-agent-wait` / `kiri-agent-reap` counts (allowing at most a
            // handful from sibling unit tests running in parallel in this binary).
            let deadline = Instant::now() + Duration::from_secs(1);
            loop {
                let comms = task_comms();
                let leaked_listeners: Vec<String> = comms
                    .iter()
                    .filter(|c| ports.iter().any(|p| *c == &format!("kiri-agent-{p}")))
                    .cloned()
                    .collect();
                let wait_count = comms.iter().filter(|c| c.as_str() == "kiri-agent-wait").count();
                let reap_count = comms.iter().filter(|c| c.as_str() == "kiri-agent-reap").count();
                if leaked_listeners.is_empty() && wait_count <= 4 && reap_count <= 4 {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "leaked threads after {cycles} cycles: listeners={leaked_listeners:?}, wait_count={wait_count}, reap_count={reap_count}"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        // Verify no leftover kiri-agent-* directories remain in the fixture root.
        let leftover: Vec<_> = std::fs::read_dir(&fixture.0).unwrap().flatten().collect();
        assert!(leftover.is_empty(), "leftover runtime directories: {leftover:?}");
    }

    /// A failed `Vm::start` (for example missing binary or spawn EAGAIN) must
    /// wake and join `kiri-agent-accept`, close its control socket and wake
    /// pipe FDs, and remove the runtime directory (#1758).
    #[test]
    fn failed_start_cleans_up_accept_thread_fds_and_runtime_directory() {
        let fixture = Fixture::new();
        let fds_before = open_fd_count();
        for _ in 0..30 {
            let err = Vm::start_in(test_config("/nonexistent-kiri-init-binary", "", 9099), &fixture.0).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::NotFound, "{err:?}");
        }
        let fds_after = open_fd_count();
        assert!(
            fds_after <= fds_before + 24,
            "FD count grew across 30 failed starts: before={fds_before}, after={fds_after}"
        );
        let leftover: Vec<_> = std::fs::read_dir(&fixture.0).unwrap().flatten().collect();
        assert!(leftover.is_empty(), "failed start leaked runtime directories: {leftover:?}");
    }

    /// A listener callback or `on_stop` hook that blocks beyond `retire()`'s
    /// deadline must not stop `retire()` from killing the child or returning
    /// `TimedOut`, and retrying once unblocked must finish cleanup (#1758).
    #[test]
    fn blocked_listener_or_stop_hook_respects_retire_deadline_and_can_retry() {
        use std::io::Read as _;

        // 1. Blocked listener callback: child must still be killed, retire must
        // return TimedOut promptly, and retry succeeds once the peer closes.
        {
            let fixture = Fixture::new();
            let mut vm = Vm::start_in(test_config("/bin/sleep", "60", 9124), &fixture.0).unwrap();
            let dir = vm.agent_dir().to_path_buf();
            let (entered_tx, entered_rx) = mpsc::channel();
            vm.listen(
                9126,
                Box::new(move |stream| {
                    let _ = entered_tx.send(());
                    let mut s = UnixStream::from(stream.fd);
                    let mut buf = [0u8; 1];
                    let _ = s.read(&mut buf);
                }),
            )
            .unwrap();
            let client = UnixStream::connect(dir.join("h9126.sock")).unwrap();
            entered_rx.recv_timeout(Duration::from_secs(2)).expect("handler entered");

            let start = Instant::now();
            let err = vm.retire(Duration::ZERO, Duration::from_millis(80)).unwrap_err();
            let elapsed = start.elapsed();
            assert_eq!(err.kind(), io::ErrorKind::TimedOut, "{err:?}");
            assert!(elapsed < Duration::from_secs(1), "retire hung past deadline: {elapsed:?}");
            assert!(!vm.is_running(), "child must be killed before waiting on blocked listeners");
            assert!(!as_process(&vm).retired);

            drop(client);
            vm.retire(Duration::ZERO, Duration::from_secs(2)).unwrap();
            assert!(as_process(&vm).retired);
            assert!(!dir.exists());
        }

        // 2. Blocked `on_stop` hook: child must be killed, retire returns
        // TimedOut promptly, and retry succeeds once the hook unblocks.
        {
            let fixture = Fixture::new();
            let mut vm = Vm::start_in(test_config("/bin/sleep", "60", 9125), &fixture.0).unwrap();
            let dir = vm.agent_dir().to_path_buf();
            let (hook_entered_tx, hook_entered_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            vm.on_stop(Box::new(move || {
                let _ = hook_entered_tx.send(());
                let _ = release_rx.recv_timeout(Duration::from_secs(5));
            }));

            let start = Instant::now();
            let err = vm.retire(Duration::ZERO, Duration::from_millis(80)).unwrap_err();
            let elapsed = start.elapsed();
            hook_entered_rx.recv_timeout(Duration::from_secs(2)).expect("on_stop entered");
            assert_eq!(err.kind(), io::ErrorKind::TimedOut, "{err:?}");
            assert!(elapsed < Duration::from_secs(1), "retire hung on blocked on_stop: {elapsed:?}");
            assert!(!vm.is_running());

            let _ = release_tx.send(());
            vm.retire(Duration::ZERO, Duration::from_secs(2)).unwrap();
            assert!(as_process(&vm).retired);
            assert!(!dir.exists());
        }

        // 3. Slow thread-local destructor on a listener thread: retire must
        // still enforce its deadline (returning TimedOut promptly) and succeed
        // on retry once the TLS destructor finishes.
        {
            struct BlockingTls(Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>);
            impl Drop for BlockingTls {
                fn drop(&mut self) {
                    if let Some((entered, release)) = self.0.take() {
                        let _ = entered.send(());
                        let _ = release.recv_timeout(Duration::from_secs(5));
                    }
                }
            }
            thread_local! {
                static TLS_BLOCKER: std::cell::RefCell<BlockingTls> = const { std::cell::RefCell::new(BlockingTls(None)) };
            }

            let fixture = Fixture::new();
            let mut vm = Vm::start_in(test_config("/bin/sleep", "60", 9127), &fixture.0).unwrap();
            let dir = vm.agent_dir().to_path_buf();
            let (armed_tx, armed_rx) = mpsc::channel();
            let (tls_entered_tx, tls_entered_rx) = mpsc::channel();
            let (tls_release_tx, tls_release_rx) = mpsc::channel();
            let tls_slot = Mutex::new(Some((tls_entered_tx, tls_release_rx)));
            vm.listen(
                9128,
                Box::new(move |_stream| {
                    if let Some(pair) = tls_slot.lock().unwrap().take() {
                        TLS_BLOCKER.with(|cell| cell.borrow_mut().0 = Some(pair));
                        let _ = armed_tx.send(());
                    }
                }),
            )
            .unwrap();
            let client = UnixStream::connect(dir.join("h9128.sock")).unwrap();
            armed_rx.recv_timeout(Duration::from_secs(2)).expect("TLS armed");
            drop(client);

            let start = Instant::now();
            let err = vm.retire(Duration::ZERO, Duration::from_millis(80)).unwrap_err();
            let elapsed = start.elapsed();
            tls_entered_rx.recv_timeout(Duration::from_secs(2)).expect("TLS drop entered");
            assert_eq!(err.kind(), io::ErrorKind::TimedOut, "{err:?}");
            assert!(elapsed < Duration::from_secs(1), "retire hung on TLS destructor: {elapsed:?}");
            assert!(!vm.is_running());

            let _ = tls_release_tx.send(());
            vm.retire(Duration::ZERO, Duration::from_secs(2)).unwrap();
            assert!(as_process(&vm).retired);
            assert!(!dir.exists());
        }
    }
}
