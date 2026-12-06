//! Per-pod keeper state directory (`/run/kiri-keeper/<pod-id>/`), lock, atomic
//! identity record, liveness probe, and stray-child takeover path (design.md K3).
//!
//! Keepers live outside systemd's `RuntimeDirectory=kiri` so daemon stops and
//! restarts never wipe them. Liveness comes solely from the `flock` on `lock`
//! plus kernel process identity (`/proc/<pid>/stat` starttime and
//! `stat("/proc/<pid>/exe")` dev/inode, which stays valid even if the on-disk
//! binary was replaced or unlinked).

// Wired to `--keeper <pod-id>` in piece 3k-2.
#![allow(dead_code)]

use std::fs::{DirBuilder, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use kiri_proto::{KeeperRecord, is_valid_pod_id};

/// How long liveness waits when `lock` is held but `keeper` is missing or empty
/// (the keeper is still starting up).
pub const STARTING_WAIT: Duration = Duration::from_secs(10);

/// How long lock acquisition retries after cleaning up a stray child holding a
/// dead keeper's lock.
pub const STRAY_RETRY_WAIT: Duration = Duration::from_secs(5);

const LOCK_FILE: &str = "lock";
const RECORD_FILE: &str = "keeper";
const MAX_RECORD_BYTES: usize = 16 * 1024;
const POLL_STEP: Duration = Duration::from_millis(20);

/// Result of probing a pod keeper directory's lock and record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Liveness {
    /// No process holds `lock`.
    Dead,
    /// `lock` is held and `keeper` identifies a live keeper process.
    Alive(KeeperRecord),
    /// `lock` is held, but the process named in `keeper` is dead (a stray child
    /// inherited or held the lock).
    StrayHolder { record: KeeperRecord, holders: Vec<u32> },
    /// `lock` remained held with no valid record past `starting_wait`.
    StartingTimeout { holders: Vec<u32> },
}

/// Outcome of attempting to claim a pod's keeper lock.
#[derive(Debug)]
pub enum Acquire {
    /// Exclusive lock acquired for this process.
    Acquired(KeeperLock),
    /// Another live keeper already owns this pod.
    AlreadyRunning(KeeperRecord),
}

/// Exclusive `flock` on `<pod-dir>/lock`, held for the lifetime of a keeper.
#[derive(Debug)]
pub struct KeeperLock {
    _file: File,
    dir: PathBuf,
}

impl KeeperLock {
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Acquires the exclusive lock on `dir/lock`.
    ///
    /// If the lock is held by a live keeper, returns [`Acquire::AlreadyRunning`].
    /// If held by a stray child of a dead keeper, invokes `cleanup(&record)`
    /// once and retries for up to `retry_wait`, returning an error naming the
    /// remaining `/proc/locks` holder PIDs if the lock still cannot be taken.
    pub fn acquire(
        dir: &Path,
        starting_wait: Duration,
        retry_wait: Duration,
        mut cleanup: impl FnMut(&KeeperRecord),
    ) -> io::Result<Acquire> {
        check_pod_dir(dir)?;
        let lock_path = dir.join(LOCK_FILE);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&lock_path)?;
        if try_lock_ex(&file)? {
            return Ok(Acquire::Acquired(KeeperLock { _file: file, dir: dir.to_path_buf() }));
        }

        match probe_liveness(dir, starting_wait)? {
            Liveness::Dead => {
                if try_lock_ex(&file)? {
                    return Ok(Acquire::Acquired(KeeperLock { _file: file, dir: dir.to_path_buf() }));
                }
                // Raced with another starter: re-probe once.
                match probe_liveness(dir, starting_wait)? {
                    Liveness::Alive(rec) => Ok(Acquire::AlreadyRunning(rec)),
                    other => Err(io::Error::new(io::ErrorKind::AddrInUse, format!("keeper lock contested: {other:?}"))),
                }
            }
            Liveness::Alive(rec) => Ok(Acquire::AlreadyRunning(rec)),
            Liveness::StartingTimeout { holders } => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("keeper lock held without a valid record (holders: {holders:?})"),
            )),
            Liveness::StrayHolder { record, .. } => {
                cleanup(&record);
                let deadline = Instant::now() + retry_wait;
                loop {
                    if try_lock_ex(&file)? {
                        return Ok(Acquire::Acquired(KeeperLock { _file: file, dir: dir.to_path_buf() }));
                    }
                    if Instant::now() >= deadline {
                        let holders = lock_holders(&lock_path);
                        return Err(io::Error::new(
                            io::ErrorKind::AddrInUse,
                            format!("keeper lock still held after stray-child cleanup (holders: {holders:?})"),
                        ));
                    }
                    std::thread::sleep(POLL_STEP);
                }
            }
        }
    }
}

/// Ensures `root` (normally `/run/kiri-keeper`) exists as a 0700 directory
/// owned by the effective uid, refusing symlinks or foreign-owned entries.
pub fn ensure_root(root: &Path) -> io::Result<()> {
    match DirBuilder::new().mode(0o700).create(root) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let md = std::fs::symlink_metadata(root)?;
    if !md.file_type().is_dir() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{}: not a directory", root.display())));
    }
    let euid = effective_uid();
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

/// Creates `<root>/<pod_id>/` (0700) together with `procs/` and `c/`. Fails
/// with `AlreadyExists` if any entry (file, symlink, or directory) was planted
/// at `<root>/<pod_id>`.
pub fn create_pod_dir(root: &Path, pod_id: &str) -> io::Result<PathBuf> {
    if !is_valid_pod_id(pod_id) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("invalid pod id: {pod_id:?}")));
    }
    ensure_root(root)?;
    let dir = root.join(pod_id);
    DirBuilder::new().mode(0o700).create(&dir)?;
    DirBuilder::new().mode(0o700).create(dir.join("procs"))?;
    DirBuilder::new().mode(0o700).create(dir.join("c"))?;
    Ok(dir)
}

/// Verifies that `dir` is a genuine non-symlink 0700 directory owned by us.
pub fn check_pod_dir(dir: &Path) -> io::Result<()> {
    let md = std::fs::symlink_metadata(dir)?;
    if !md.file_type().is_dir() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{}: not a directory", dir.display())));
    }
    let euid = effective_uid();
    if md.uid() != euid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{}: owned by uid {}, expected {euid}", dir.display(), md.uid()),
        ));
    }
    if md.mode() & 0o077 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{}: mode {:o} allows group/other access", dir.display(), md.mode() & 0o777),
        ));
    }
    Ok(())
}

/// Lists valid 64-hex pod directories under `root`, ignoring non-hex names,
/// regular files, and symlinks.
pub fn list_pod_dirs(root: &Path) -> io::Result<Vec<String>> {
    let mut pods = Vec::new();
    let entries = match std::fs::read_dir(root) {
        Ok(e) => e,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(pods),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            eprintln!("kiri-keeper: ignoring non-utf8 entry in {}", root.display());
            continue;
        };
        if !is_valid_pod_id(name) {
            eprintln!("kiri-keeper: ignoring non-hex entry {name:?} in {}", root.display());
            continue;
        }
        let Ok(ft) = entry.file_type() else { continue };
        if !ft.is_dir() {
            eprintln!("kiri-keeper: ignoring non-directory entry {name:?} in {}", root.display());
            continue;
        }
        pods.push(name.to_owned());
    }
    pods.sort();
    Ok(pods)
}

/// Atomically writes `dir/keeper` (temp file, `fsync`, `rename`, dir `fsync`).
pub fn write_record_atomic(dir: &Path, rec: &KeeperRecord) -> io::Result<()> {
    check_pod_dir(dir)?;
    let encoded = rec.encode();
    if KeeperRecord::parse(&encoded).as_ref() != Some(rec) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid keeper record"));
    }
    let tmp = dir.join(format!(".{RECORD_FILE}.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let write_res = (|| -> io::Result<()> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&tmp)?;
        f.write_all(encoded.as_bytes())?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, dir.join(RECORD_FILE)) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Ok(d) = OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC).open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// Reads and parses `dir/keeper`, returning `Ok(None)` if missing, empty, or
/// unparsable.
pub fn read_record(dir: &Path) -> io::Result<Option<KeeperRecord>> {
    let path = dir.join(RECORD_FILE);
    let mut f = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC).open(&path) {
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

/// Removes `dir/keeper` just before a clean keeper exit.
pub fn remove_record(dir: &Path) -> io::Result<()> {
    match std::fs::remove_file(dir.join(RECORD_FILE)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Probes whether `dir/lock` is currently held by another open file description
/// using `flock(LOCK_SH|LOCK_NB)`, immediately unlocking and closing on success
/// so the probe never leaves the lock held (M2.2).
pub fn probe_lock(dir: &Path) -> io::Result<bool> {
    let path = dir.join(LOCK_FILE);
    let file = match OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC).open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    // SAFETY: non-blocking shared flock on a descriptor we own.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } == 0 {
        // SAFETY: unlock our own descriptor immediately before closing.
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_UN) };
        Ok(false)
    } else {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
            Ok(true)
        } else {
            Err(err)
        }
    }
}

/// Determines liveness of `dir` from `lock` and `keeper` (no ping):
/// - Free lock -> [`Liveness::Dead`]
/// - Held lock + live record -> [`Liveness::Alive`]
/// - Held lock + dead record -> [`Liveness::StrayHolder`]
/// - Held lock + missing/empty/unparsable record -> waits up to `starting_wait`
pub fn probe_liveness(dir: &Path, starting_wait: Duration) -> io::Result<Liveness> {
    let deadline = Instant::now() + starting_wait;
    let require_root = effective_uid() == 0;
    loop {
        if !probe_lock(dir)? {
            return Ok(Liveness::Dead);
        }
        if let Some(rec) = read_record(dir)? {
            if record_is_live(&rec, require_root) {
                return Ok(Liveness::Alive(rec));
            }
            let holders = lock_holders(&dir.join(LOCK_FILE));
            return Ok(Liveness::StrayHolder { record: rec, holders });
        }
        if Instant::now() >= deadline {
            let holders = lock_holders(&dir.join(LOCK_FILE));
            return Ok(Liveness::StartingTimeout { holders });
        }
        std::thread::sleep(POLL_STEP);
    }
}

/// Returns `(pid, starttime, exe_dev, exe_ino)` for the current process.
pub fn self_identity() -> io::Result<(u32, u64, u64, u64)> {
    let pid = std::process::id();
    let starttime = proc_starttime(pid).ok_or_else(|| io::Error::other("cannot read /proc/self/stat starttime"))?;
    let (exe_dev, exe_ino, _) = proc_exe_id(pid).ok_or_else(|| io::Error::other("cannot stat /proc/self/exe"))?;
    Ok((pid, starttime, exe_dev, exe_ino))
}

/// Whether `rec` names a live process with matching starttime and exe
/// `(dev, inode)` (and root exe owner when `require_root` is true).
/// Works even if the binary was unlinked on disk after launch (`stat` on
/// `/proc/<pid>/exe` reaches the mapped kernel inode).
pub fn record_is_live(rec: &KeeperRecord, require_root: bool) -> bool {
    if proc_starttime(rec.pid) != Some(rec.starttime) {
        return false;
    }
    let Some((dev, ino, uid)) = proc_exe_id(rec.pid) else {
        return false;
    };
    dev == rec.exe_dev && ino == rec.exe_ino && (!require_root || uid == 0)
}

/// Field 22 (`starttime`) of `/proc/<pid>/stat`, returning `None` if the
/// process does not exist or is a zombie/dead (`Z`/`X`).
pub fn proc_starttime(pid: u32) -> Option<u64> {
    if pid == 0 {
        return None;
    }
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_stat_starttime(&stat)
}

fn parse_stat_starttime(stat: &str) -> Option<u64> {
    // Format: `<pid> (<comm>) <state> <ppid> ... <starttime=field 22>`.
    // Split on the LAST `)` because `comm` may contain spaces and `)`.
    let tail = stat.rsplit_once(')')?.1;
    let mut fields = tail.split_whitespace();
    let state = fields.next()?;
    if matches!(state, "Z" | "X" | "x") {
        return None;
    }
    // `state` was field 3 (consumed); field 22 is 18 fields later.
    fields.nth(18)?.parse().ok()
}

/// `(dev, ino, owner_uid)` from `stat("/proc/<pid>/exe")`.
pub fn proc_exe_id(pid: u32) -> Option<(u64, u64, u32)> {
    if pid == 0 {
        return None;
    }
    let md = std::fs::metadata(format!("/proc/{pid}/exe")).ok()?;
    Some((md.dev(), md.ino(), md.uid()))
}

/// PIDs listed in `/proc/locks` as actively holding a `FLOCK` on `lock_path`.
pub fn lock_holders(lock_path: &Path) -> Vec<u32> {
    let Ok(md) = std::fs::symlink_metadata(lock_path) else {
        return Vec::new();
    };
    let target = format!("{:02x}:{:02x}:{}", libc::major(md.dev()), libc::minor(md.dev()), md.ino());
    let Ok(text) = std::fs::read_to_string("/proc/locks") else {
        return Vec::new();
    };
    parse_flock_holders(&text, &target)
}

fn parse_flock_holders(proc_locks: &str, target_dev_ino: &str) -> Vec<u32> {
    let mut pids = Vec::new();
    for line in proc_locks.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        // Active line: `1: FLOCK ADVISORY WRITE <pid> <maj:min:ino> 0 EOF`
        // Blocked waiters carry `->` at `parts[1]` and are ignored.
        if parts.len() < 6 || parts[1] != "FLOCK" || parts[5] != target_dev_ino {
            continue;
        }
        if let Ok(pid) = parts[4].parse::<u32>()
            && pid > 0
            && !pids.contains(&pid)
        {
            pids.push(pid);
        }
    }
    pids
}

fn try_lock_ex(file: &File) -> io::Result<bool> {
    // SAFETY: non-blocking exclusive flock on a descriptor we own.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        Ok(true)
    } else {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EWOULDBLOCK) {
            Ok(false)
        } else {
            Err(err)
        }
    }
}

fn effective_uid() -> u32 {
    // SAFETY: geteuid has no preconditions.
    unsafe { libc::geteuid() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kiri-keeper-test-{tag}-{}-{}", std::process::id(), super::super::sys::boottime_ns()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn make_record(pod_id: &str, pid: u32, starttime: u64, exe_dev: u64, exe_ino: u64) -> KeeperRecord {
        KeeperRecord {
            pod_id: pod_id.to_owned(),
            pid,
            starttime,
            cgroup_parent: "/kubepods/burstable/pod1".to_owned(),
            protocol: kiri_proto::KEEPER_PROTOCOL,
            exe_dev,
            exe_ino,
            daemon_dev: exe_dev,
            daemon_ino: exe_ino,
        }
    }

    #[test]
    fn planted_entry_fails_pod_dir_creation_and_atomic_record_round_trips() {
        let root = temp_root("planted");
        ensure_root(&root).unwrap();
        let pod_a = "a".repeat(64);
        let pod_b = "b".repeat(64);
        let pod_c = "c".repeat(64);

        // Planted symlink fails creation.
        std::os::unix::fs::symlink("/tmp", root.join(&pod_a)).unwrap();
        assert!(create_pod_dir(&root, &pod_a).is_err(), "planted symlink must fail");

        // Planted regular file fails creation.
        std::fs::write(root.join(&pod_b), b"x").unwrap();
        assert!(create_pod_dir(&root, &pod_b).is_err(), "planted file must fail");

        // Fresh creation succeeds; second creation fails (already exists).
        let dir = create_pod_dir(&root, &pod_c).unwrap();
        assert!(dir.join("procs").is_dir());
        assert!(dir.join("c").is_dir());
        assert!(create_pod_dir(&root, &pod_c).is_err(), "duplicate pod dir must fail");

        let (pid, starttime, dev, ino) = self_identity().unwrap();
        let rec = make_record(&pod_c, pid, starttime, dev, ino);
        write_record_atomic(&dir, &rec).unwrap();
        assert_eq!(read_record(&dir).unwrap(), Some(rec));
        remove_record(&dir).unwrap();
        assert_eq!(read_record(&dir).unwrap(), None);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn probe_leaves_the_lock_free() {
        let root = temp_root("probe");
        let pod = "1".repeat(64);
        let dir = create_pod_dir(&root, &pod).unwrap();
        // Create an unlocked lock file.
        let lock_path = dir.join(LOCK_FILE);
        std::fs::write(&lock_path, b"").unwrap();

        assert!(!probe_lock(&dir).unwrap(), "unlocked file must probe false");
        assert_eq!(probe_liveness(&dir, Duration::from_millis(50)).unwrap(), Liveness::Dead);
        // Exclusive lock must succeed immediately after probing.
        let acquired = KeeperLock::acquire(&dir, Duration::from_millis(50), Duration::from_millis(50), |_| panic!("no cleanup expected")).unwrap();
        assert!(matches!(acquired, Acquire::Acquired(_)));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn empty_record_waits_for_startup_and_times_out_if_never_written() {
        let root = temp_root("empty");
        let pod = "2".repeat(64);
        let dir = create_pod_dir(&root, &pod).unwrap();
        // Hold exclusive lock with an empty `keeper` file.
        let _lock = match KeeperLock::acquire(&dir, Duration::from_millis(50), Duration::from_millis(50), |_| {}).unwrap() {
            Acquire::Acquired(l) => l,
            Acquire::AlreadyRunning(_) => panic!("unexpected"),
        };
        std::fs::write(dir.join(RECORD_FILE), b"").unwrap();

        // Case 1: stays empty -> waits until timeout, returns StartingTimeout.
        let t0 = Instant::now();
        let res = probe_liveness(&dir, Duration::from_millis(120)).unwrap();
        assert!(t0.elapsed() >= Duration::from_millis(100), "must wait for empty record");
        assert!(matches!(res, Liveness::StartingTimeout { .. }), "got {res:?}");

        // Case 2: record appears atomically while probe_liveness is waiting -> Alive.
        let (pid, starttime, dev, ino) = self_identity().unwrap();
        let want = make_record(&pod, pid, starttime, dev, ino);
        let writer_dir = dir.clone();
        let writer_rec = want.clone();
        let writer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            write_record_atomic(&writer_dir, &writer_rec).unwrap();
        });
        let t1 = Instant::now();
        let res = probe_liveness(&dir, Duration::from_secs(2)).unwrap();
        writer.join().unwrap();
        assert!(t1.elapsed() >= Duration::from_millis(60), "must have waited for writer");
        assert_eq!(res, Liveness::Alive(want));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn record_whose_exe_was_unlinked_still_counts_as_live() {
        let root = temp_root("unlinked");
        let pod = "3".repeat(64);
        let dir = create_pod_dir(&root, &pod).unwrap();
        let _lock = match KeeperLock::acquire(&dir, Duration::from_millis(50), Duration::from_millis(50), |_| {}).unwrap() {
            Acquire::Acquired(l) => l,
            Acquire::AlreadyRunning(_) => panic!("unexpected"),
        };

        let sleep_src = if Path::new("/bin/sleep").exists() { "/bin/sleep" } else { "/usr/bin/sleep" };
        let copy = root.join("keeper-bin-copy");
        std::fs::copy(sleep_src, &copy).unwrap();
        std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o755)).unwrap();
        let copy_md = std::fs::metadata(&copy).unwrap();

        let mut child = Command::new(&copy).arg("30").spawn().unwrap();
        let cpid = child.id();
        // Wait until execve completes so `/proc/<cpid>/exe` points to `copy`.
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if proc_exe_id(cpid).is_some_and(|(d, i, _)| (d, i) == (copy_md.dev(), copy_md.ino())) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let st = proc_starttime(cpid).expect("child starttime");
        let rec = make_record(&pod, cpid, st, copy_md.dev(), copy_md.ino());
        write_record_atomic(&dir, &rec).unwrap();

        // Unlink the binary on disk: `/proc/<pid>/exe` now shows "(deleted)".
        std::fs::remove_file(&copy).unwrap();
        assert!(
            std::fs::read_link(format!("/proc/{cpid}/exe"))
                .unwrap()
                .to_string_lossy()
                .ends_with(" (deleted)"),
            "expected unlinked exe symlink"
        );

        let got = probe_liveness(&dir, Duration::from_millis(200)).unwrap();
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(got, Liveness::Alive(rec), "unlinked exe must still count as live");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn stray_child_holding_lock_is_cleaned_up_and_lock_taken() {
        let root = temp_root("stray");
        let pod = "4".repeat(64);
        let dir = create_pod_dir(&root, &pod).unwrap();
        let lock_path = dir.join(LOCK_FILE);

        // Spawn and reap a short-lived process to get a guaranteed-dead PID.
        let mut dead = Command::new("/bin/true").spawn().unwrap();
        let dead_pid = dead.id();
        let _ = dead.wait();
        let (_, _, dev, ino) = self_identity().unwrap();
        let dead_rec = make_record(&pod, dead_pid, 1, dev, ino);
        write_record_atomic(&dir, &dead_rec).unwrap();

        // Spawn a stray child holding an exclusive flock on `lock_path`.
        let lock_for_child = OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(0o600).open(&lock_path).unwrap();
        let raw_fd = lock_for_child.as_raw_fd();
        let sleep_bin = if Path::new("/bin/sleep").exists() { "/bin/sleep" } else { "/usr/bin/sleep" };
        let mut stray = unsafe {
            Command::new(sleep_bin)
                .arg("30")
                .pre_exec(move || {
                    // Dup without O_CLOEXEC so the exec'd child keeps the lock.
                    let kept = libc::dup(raw_fd);
                    if kept < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    if libc::flock(kept, libc::LOCK_EX | libc::LOCK_NB) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(())
                })
                .spawn()
                .unwrap()
        };
        drop(lock_for_child);
        let stray_pid = stray.id();

        let wait_dl = Instant::now() + Duration::from_secs(2);
        while !probe_lock(&dir).unwrap() && Instant::now() < wait_dl {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(probe_lock(&dir).unwrap(), "stray child must hold lock");
        assert!(lock_holders(&lock_path).contains(&stray_pid), "stray pid must appear in /proc/locks");

        let mut cleaned = false;
        let res = KeeperLock::acquire(&dir, Duration::from_millis(200), Duration::from_secs(3), |rec| {
            assert_eq!(rec.pid, dead_pid);
            cleaned = true;
            let _ = stray.kill();
            let _ = stray.wait();
        })
        .unwrap();
        assert!(cleaned, "cleanup callback must have run for stray holder");
        assert!(matches!(res, Acquire::Acquired(_)), "lock must be taken after stray child cleanup");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn non_hex_directory_and_symlinks_are_ignored() {
        let root = temp_root("nonhex");
        let valid = "abcdef01".repeat(8);
        let symlink_hex = "12345678".repeat(8);
        let _ = create_pod_dir(&root, &valid).unwrap();
        std::fs::create_dir(root.join("not-a-hex-dir")).unwrap();
        std::fs::create_dir(root.join("abcd")).unwrap();
        std::fs::write(root.join("f".repeat(64)), b"not a dir").unwrap();
        std::os::unix::fs::symlink(root.join(&valid), root.join(&symlink_hex)).unwrap();

        assert_eq!(list_pod_dirs(&root).unwrap(), vec![valid]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn parse_flock_holders_skips_waiters_and_matches_dev_ino() {
        let sample = "\
1: FLOCK  ADVISORY  WRITE 1111 00:1a:999 0 EOF
2: -> FLOCK  ADVISORY  WRITE 2222 00:1a:999 0 EOF
3: POSIX  ADVISORY  WRITE 3333 00:1a:999 0 EOF
4: FLOCK  ADVISORY  WRITE 4444 00:1a:888 0 EOF
5: FLOCK  ADVISORY  READ  5555 00:1a:999 0 EOF
";
        assert_eq!(parse_flock_holders(sample, "00:1a:999"), vec![1111, 5555]);
    }
}
