//! Daemon-side manager for per-pod keepers on Linux nodes (design.md K1/K3,
//! Piece 3k-4).
//!
//! Responsibilities:
//! - Holds `/run/kiri-keeper/daemon.lock` (`flock(LOCK_EX)`) for the lifetime
//!   of a node-mode daemon so keepers authorize its `Attach` requests (R4).
//! - Connects to each pod keeper's `ctl.sock` and verifies the peer via
//!   `SO_PEERCRED` against the pod's `keeper` record (`pid`, `starttime`,
//!   `pod_id == dir_name`, root uid) before sending `Attach` (p7).
//! - Starts a pod's keeper in `RunPodSandbox` (node mode) and shuts it down in
//!   `StopPodSandbox`.

#[cfg(target_os = "linux")]
mod imp {
    use std::collections::HashMap;
    use std::fs::{DirBuilder, File, OpenOptions};
    use std::io::{self, Read};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
    use std::os::unix::net::UnixStream;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use kiri_proto::{DAEMON_LOCK_FILE, KEEPER_PROTOCOL, KEEPER_ROOT, KeeperRecord, is_valid_pod_id};

    use crate::daemon::engine::Engine;
    use crate::daemon::keeperlink::{KeeperEvent, KeeperLink};
    use crate::daemon::vmlink::LinkId;

    const RECORD_FILE: &str = "keeper";
    const CTL_SOCK_FILE: &str = "ctl.sock";
    const MAX_RECORD_BYTES: usize = 16 * 1024;
    const CONNECT_IO_TIMEOUT: Duration = Duration::from_secs(10);

    #[derive(Debug)]
    struct KeeperEntry {
        link_id: LinkId,
        link: Arc<KeeperLink>,
        record: KeeperRecord,
    }

    /// Per-daemon registry of active pod keeper connections and the node state
    /// lock (`/run/kiri-keeper/daemon.lock`).
    #[derive(Debug)]
    pub struct Keepers {
        root: PathBuf,
        daemon_lock: Mutex<Option<File>>,
        entries: Mutex<HashMap<String, KeeperEntry>>,
    }

    impl Default for Keepers {
        fn default() -> Self {
            Self::new(default_root())
        }
    }

    pub fn default_root() -> PathBuf {
        match std::env::var_os("KIRI_KEEPER_ROOT") {
            Some(v) if !v.is_empty() => PathBuf::from(v),
            _ => PathBuf::from(KEEPER_ROOT),
        }
    }

    impl Keepers {
        pub fn new(root: PathBuf) -> Self {
            Self {
                root,
                daemon_lock: Mutex::new(None),
                entries: Mutex::new(HashMap::new()),
            }
        }

        #[allow(dead_code)]
        pub fn root(&self) -> &Path {
            &self.root
        }

        /// Ensures `/run/kiri-keeper/` exists (0700, owned by us) and acquires
        /// the exclusive `flock` on `daemon.lock` (0600), keeping it open for
        /// the daemon's lifetime so keepers accept `Attach` from this process.
        pub fn ensure_daemon_lock(&self) -> io::Result<()> {
            let mut guard = self.daemon_lock.lock().unwrap_or_else(|e| e.into_inner());
            if guard.is_some() {
                return Ok(());
            }
            ensure_keeper_root(&self.root)?;
            let lock_path = self.root.join(DAEMON_LOCK_FILE);
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(&lock_path)?;
            // SAFETY: exclusive non-blocking flock on a descriptor we own.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                let err = io::Error::last_os_error();
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    format!("cannot lock {}: {err}", lock_path.display()),
                ));
            }
            *guard = Some(file);
            Ok(())
        }

        /// Spawns a pod keeper via the node agent, connects to its `ctl.sock`,
        /// verifies its `SO_PEERCRED` against its record, wraps it in a
        /// [`KeeperLink`], completes `Attach`, and registers the link on
        /// `engine` so container-scoped calls and events route to it (Piece 3b-2b).
        pub fn start_for_pod(
            &self,
            engine: &Arc<Engine>,
            pod_id: &str,
            cgroup_parent: &str,
        ) -> io::Result<(LinkId, Arc<KeeperLink>, KeeperRecord)> {
            self.ensure_daemon_lock()?;
            let (pid, starttime) = engine
                .spawn_keeper(pod_id, cgroup_parent)
                .map_err(|e| io::Error::other(format!("spawn keeper for pod {pod_id}: {e:?}")))?;
            let link_id = engine.alloc_link_id();
            let weak = Arc::downgrade(engine);
            let (link, record) = connect_verified(&self.root, pod_id, Some(pid), Some(starttime), move |ev| {
                if let Some(eng) = weak.upgrade() {
                    eng.dispatch_keeper_event(link_id, ev);
                }
            })?;
            engine.register_keeper_link(link_id, link.clone());
            self.entries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(pod_id.to_owned(), KeeperEntry { link_id, link: link.clone(), record: record.clone() });
            Ok((link_id, link, record))
        }

        /// Sends `Shutdown` to a pod's keeper (removing it from the map and
        /// unregistering its `LinkId` from `engine`) and waits briefly for its
        /// pod directory to disappear.
        pub fn stop_for_pod(&self, engine: &Engine, pod_id: &str) -> io::Result<()> {
            let entry = self.entries.lock().unwrap_or_else(|e| e.into_inner()).remove(pod_id);
            let (link_id, link) = match entry {
                Some(e) => (Some(e.link_id), e.link),
                None => {
                    let pod_dir = self.root.join(pod_id);
                    if !pod_dir.join(CTL_SOCK_FILE).exists() {
                        return Ok(());
                    }
                    match connect_verified(&self.root, pod_id, None, None, |_| {}) {
                        Ok((l, _)) => (None, l),
                        Err(_) => return Ok(()),
                    }
                }
            };
            let _ = link.shutdown(Duration::from_secs(5));
            link.close();
            if let Some(id) = link_id {
                engine.unregister_link(id);
            }
            drop(link);

            let pod_dir = self.root.join(pod_id);
            let deadline = Instant::now() + Duration::from_secs(3);
            while pod_dir.exists() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(15));
            }
            Ok(())
        }

        pub fn link_id(&self, pod_id: &str) -> Option<LinkId> {
            self.entries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(pod_id)
                .map(|e| e.link_id)
        }

        pub fn link(&self, pod_id: &str) -> Option<Arc<KeeperLink>> {
            self.entries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(pod_id)
                .map(|e| e.link.clone())
        }

        /// Removes a single pod container's root directory under
        /// `/var/lib/kiri/pods/<pod_id>/<engine_id>` via the pod's keeper when
        /// live, or directly on the host if the keeper has already exited —
        /// never via the node agent (design.md K13, Piece 3o-3).
        pub fn remove_container_root(&self, pod_id: &str, engine_id: &str) {
            if let Some(link) = self.link(pod_id) {
                if link.remove(engine_id).is_ok() {
                    return;
                }
            }
            if is_valid_pod_id(pod_id) && is_valid_pod_id(engine_id) {
                let dir = pods_data_root().join(pod_id).join(engine_id);
                unmount_and_remove_tree(&dir);
            }
        }

        /// Removes the entire `/var/lib/kiri/pods/<pod_id>` directory when a
        /// pod sandbox is removed (Piece 3o-3).
        pub fn remove_pod_roots(&self, pod_id: &str) {
            if !is_valid_pod_id(pod_id) {
                return;
            }
            let pod_dir = pods_data_root().join(pod_id);
            if let Ok(entries) = std::fs::read_dir(&pod_dir) {
                for entry in entries.flatten() {
                    unmount_and_remove_tree(&entry.path());
                }
            }
            let _ = std::fs::remove_dir_all(&pod_dir);
        }

        #[allow(dead_code)]
        pub fn record(&self, pod_id: &str) -> Option<KeeperRecord> {
            self.entries
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(pod_id)
                .map(|e| e.record.clone())
        }
    }

    /// Connects to `<root>/<pod_id>/ctl.sock`, checks the record and the peer's
    /// `SO_PEERCRED` (`pid`, `uid`, `starttime`, `pod_id == dir_name`; design.md
    /// K3 p7), wraps the stream in a [`KeeperLink`], sends `Attach`, and
    /// verifies `KeeperHello`.
    pub fn connect_verified<F>(
        root: &Path,
        pod_id: &str,
        expected_pid: Option<u32>,
        expected_starttime: Option<u64>,
        on_event: F,
    ) -> io::Result<(Arc<KeeperLink>, KeeperRecord)>
    where
        F: Fn(KeeperEvent<'_>) + Send + 'static,
    {
        if !is_valid_pod_id(pod_id) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("invalid pod id: {pod_id:?}")));
        }
        let dir = root.join(pod_id);
        let rec = read_record(&dir)?.ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("missing or invalid keeper record for pod {pod_id}"))
        })?;
        if rec.pod_id != pod_id {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("keeper record pod_id {:?} does not match directory {pod_id:?}", rec.pod_id),
            ));
        }
        if let Some(pid) = expected_pid
            && rec.pid != pid
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("keeper record pid {} != spawned pid {pid}", rec.pid),
            ));
        }
        if let Some(st) = expected_starttime
            && rec.starttime != st
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("keeper record starttime {} != spawned starttime {st}", rec.starttime),
            ));
        }

        let sock_path = dir.join(CTL_SOCK_FILE);
        let stream = UnixStream::connect(&sock_path)?;
        verify_keeper_peer(&stream, &rec)?;

        let link = KeeperLink::new(pod_id.to_owned(), stream, on_event)?;
        let (protocol, _, _, _) = link
            .attach(Some(&rec), CONNECT_IO_TIMEOUT)
            .map_err(|e| io::Error::new(io::ErrorKind::PermissionDenied, format!("keeper attach failed: {e}")))?;
        if protocol != KEEPER_PROTOCOL {
            link.close();
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("keeper protocol {protocol} != expected {KEEPER_PROTOCOL}"),
            ));
        }
        Ok((link, rec))
    }

    /// Verifies `SO_PEERCRED` on `stream` against `rec` (design.md K3, p7).
    pub fn verify_keeper_peer(stream: &UnixStream, rec: &KeeperRecord) -> io::Result<()> {
        let mut cred = libc::ucred { pid: 0, uid: u32::MAX, gid: u32::MAX };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: valid `ucred` buffer and open Unix socket descriptor.
        let r = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut cred as *mut libc::ucred).cast(),
                &mut len,
            )
        };
        if r != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: geteuid has no preconditions.
        let want_uid = unsafe { libc::geteuid() };
        if cred.uid != want_uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("keeper SO_PEERCRED uid {} != {want_uid}", cred.uid),
            ));
        }
        if cred.pid <= 0 || cred.pid as u32 != rec.pid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("keeper SO_PEERCRED pid {} != record pid {}", cred.pid, rec.pid),
            ));
        }
        if proc_starttime(rec.pid) != Some(rec.starttime) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("keeper pid {} starttime does not match record {}", rec.pid, rec.starttime),
            ));
        }
        Ok(())
    }

    pub fn read_record(dir: &Path) -> io::Result<Option<KeeperRecord>> {
        let path = dir.join(RECORD_FILE);
        let f = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC).open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let mut buf = Vec::new();
        f.take((MAX_RECORD_BYTES + 1) as u64).read_to_end(&mut buf)?;
        if buf.len() > MAX_RECORD_BYTES {
            return Ok(None);
        }
        let Ok(text) = std::str::from_utf8(&buf) else { return Ok(None) };
        Ok(KeeperRecord::parse(text))
    }

    pub fn proc_starttime(pid: u32) -> Option<u64> {
        if pid == 0 {
            return None;
        }
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let tail = stat.rsplit_once(')')?.1;
        let mut fields = tail.split_whitespace();
        let state = fields.next()?;
        if matches!(state, "Z" | "X" | "x") {
            return None;
        }
        fields.nth(18)?.parse().ok()
    }

    pub fn pods_data_root() -> PathBuf {
        let base = match std::env::var_os("KIRI_AGENT_DATA") {
            Some(v) if !v.is_empty() => PathBuf::from(v),
            _ => PathBuf::from("/var/lib/kiri"),
        };
        base.join("pods")
    }

    pub fn unmount_and_remove_tree(base: &Path) {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        let rootfs = base.join("rootfs");
        if let Ok(c) = CString::new(rootfs.as_os_str().as_bytes()) {
            for _ in 0..8 {
                // SAFETY: valid NUL-terminated path; lazy unmount on a pod rootfs.
                if unsafe { libc::umount2(c.as_ptr(), libc::MNT_DETACH | libc::UMOUNT_NOFOLLOW) } != 0 {
                    break;
                }
            }
        }
        let _ = std::fs::remove_dir_all(base);
    }

    fn ensure_keeper_root(root: &Path) -> io::Result<()> {
        match DirBuilder::new().mode(0o700).create(root) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
        let md = std::fs::symlink_metadata(root)?;
        if !md.file_type().is_dir() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{}: not a directory", root.display())));
        }
        // SAFETY: geteuid has no preconditions.
        let euid = unsafe { libc::geteuid() };
        if md.uid() != euid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{}: owned by uid {}, expected {euid}", root.display(), md.uid()),
            ));
        }
        if md.mode() & 0o077 != 0 {
            std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::unix::net::UnixListener;

        #[test]
        fn stand_in_keeper_with_mismatched_peercred_pid_is_refused() {
            let root = PathBuf::from(format!("/tmp/kd-p7-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            ensure_keeper_root(&root).unwrap();
            let pod = "d".repeat(64);
            let dir = root.join(&pod);
            DirBuilder::new().mode(0o700).create(&dir).unwrap();
            let sock = dir.join(CTL_SOCK_FILE);
            let listener = UnixListener::bind(&sock).unwrap();

            // Record names PID 1 (definitely not our test process PID listening on ctl.sock).
            let rec = KeeperRecord {
                pod_id: pod.clone(),
                pid: 1,
                starttime: proc_starttime(1).unwrap_or(1),
                cgroup_parent: "/kiri-pods".to_owned(),
                protocol: KEEPER_PROTOCOL,
                exe_dev: 1,
                exe_ino: 2,
                daemon_dev: 1,
                daemon_ino: 2,
            };
            std::fs::write(dir.join(RECORD_FILE), rec.encode()).unwrap();

            let srv = std::thread::spawn(move || {
                let _ = listener.accept();
            });
            let err = connect_verified(&root, &pod, None, None, |_| {}).unwrap_err();
            let _ = srv.join();
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied, "stand-in keeper must be refused: {err}");
            assert!(err.to_string().contains("SO_PEERCRED pid"), "{err}");

            let _ = std::fs::remove_dir_all(&root);
        }

        #[test]
        fn record_with_mismatched_pod_id_is_refused() {
            let root = PathBuf::from(format!("/tmp/kd-podid-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            ensure_keeper_root(&root).unwrap();
            let pod_dir_name = "e".repeat(64);
            let other_pod = "f".repeat(64);
            let dir = root.join(&pod_dir_name);
            DirBuilder::new().mode(0o700).create(&dir).unwrap();

            let rec = KeeperRecord {
                pod_id: other_pod,
                pid: std::process::id(),
                starttime: proc_starttime(std::process::id()).unwrap_or(1),
                cgroup_parent: "/kiri-pods".to_owned(),
                protocol: KEEPER_PROTOCOL,
                exe_dev: 1,
                exe_ino: 2,
                daemon_dev: 1,
                daemon_ino: 2,
            };
            std::fs::write(dir.join(RECORD_FILE), rec.encode()).unwrap();

            let err = connect_verified(&root, &pod_dir_name, None, None, |_| {}).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
            assert!(err.to_string().contains("does not match directory"), "{err}");

            let _ = std::fs::remove_dir_all(&root);
        }

        #[test]
        fn daemon_lock_blocks_second_holder() {
            let root = PathBuf::from(format!("/tmp/kd-lock-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            let k1 = Keepers::new(root.clone());
            k1.ensure_daemon_lock().unwrap();
            let k2 = Keepers::new(root.clone());
            let err = k2.ensure_daemon_lock().unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::AddrInUse, "second daemon lock must fail: {err}");
            drop(k1);
            let _ = std::fs::remove_dir_all(&root);
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use std::io;

    use crate::daemon::engine::Engine;

    #[derive(Debug, Default)]
    pub struct Keepers;

    impl Keepers {
        #[allow(dead_code)]
        pub fn ensure_daemon_lock(&self) -> io::Result<()> {
            Ok(())
        }

        #[allow(dead_code)]
        pub fn start_for_pod(&self, _engine: &Engine, _pod_id: &str, _cgroup_parent: &str) -> io::Result<()> {
            Ok(())
        }

        #[allow(dead_code)]
        pub fn stop_for_pod(&self, _pod_id: &str) -> io::Result<()> {
            Ok(())
        }
    }
}

pub use imp::Keepers;
#[cfg(target_os = "linux")]
#[allow(unused_imports)]
pub use imp::{connect_verified, default_root, pods_data_root, proc_starttime, read_record, unmount_and_remove_tree, verify_keeper_peer};
