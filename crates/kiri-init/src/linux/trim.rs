//! Returns unused ext4 blocks to the Mac's sparse VM disk.

use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::thread;
use std::time::Duration;

const FIRST_TRIM: Duration = Duration::from_secs(15);
const TRIM_INTERVAL: Duration = Duration::from_secs(60 * 60);

// Linux <linux/fs.h>: _IOWR('X', 121, struct fstrim_range).
const FITRIM: libc::Ioctl = 0xc018_5879_u32 as libc::Ioctl;

#[repr(C)]
struct FstrimRange {
    start: u64,
    len: u64,
    minlen: u64,
}

/// Trims in a process of its own, off the agent loop, once the VM has had
/// time to finish booting and hourly after that. A first pass also returns
/// space left behind by older versions.
///
/// Not a thread: the agent must stay single-threaded, because containers are
/// cloned with clone3 without CLONE_VM, and a copy of the agent that still
/// counts a thread fails or hangs in setuid. The agent reaps this child like
/// any other if it ends.
pub(super) fn start(mountpoint: &'static str) {
    // SAFETY: the agent is still single-threaded here, so the child is a
    // consistent copy. It uses nothing the agent opened, and leaves with _exit.
    match unsafe { libc::fork() } {
        0 => {
            // SAFETY: closing this process's own descriptors, leaving `/var/lib/kiri`
            // as cwd so VM shutdown can unmount it cleanly, and naming the child.
            unsafe {
                libc::syscall(libc::SYS_close_range, 3, libc::c_uint::MAX, 0);
                libc::chdir(c"/".as_ptr());
                libc::prctl(libc::PR_SET_NAME, c"kiri-trim".as_ptr());
            }
            run(mountpoint);
            // SAFETY: leaving the child without running the parent's destructors.
            unsafe { libc::_exit(0) }
        }
        pid if pid < 0 => eprintln!("kiri-init: cannot start disk trim: {}", io::Error::last_os_error()),
        _ => {}
    }
}

fn free_bytes(mountpoint: &str) -> Option<u64> {
    stat(mountpoint).ok().map(|(in_use, capacity)| capacity.saturating_sub(in_use))
}

/// Returns whether `FITRIM` should run for `current_bfree` given `last_bfree`
/// from the previous trim or baseline observation.
fn should_trim_for_bfree(last_bfree: Option<u64>, current_bfree: u64) -> bool {
    last_bfree.is_none_or(|prev| current_bfree > prev)
}

fn trim_if_freed(
    last_bfree: &mut Option<u64>,
    current: Option<u64>,
    do_trim: impl FnOnce() -> io::Result<u64>,
    post_stat: impl FnOnce() -> Option<u64>,
) -> io::Result<bool> {
    let should_trim = match current {
        Some(cur) => should_trim_for_bfree(*last_bfree, cur),
        None => true,
    };
    if !should_trim {
        // Track decreases from writes so a later deletion still raises `bfree`
        // above the floor without triggering needless trims while idle/writing.
        if let Some(cur) = current {
            *last_bfree = Some(cur);
        }
        return Ok(false);
    }
    do_trim()?;
    *last_bfree = post_stat().or(current).or(*last_bfree);
    Ok(true)
}

fn run(mountpoint: &str) {
    let mut last_bfree = free_bytes(mountpoint);
    thread::sleep(FIRST_TRIM);
    loop {
        let current = free_bytes(mountpoint);
        if let Err(e) = trim_if_freed(&mut last_bfree, current, || trim(mountpoint), || free_bytes(mountpoint)) {
            if matches!(e.raw_os_error(), Some(libc::EOPNOTSUPP | libc::ENOTTY)) {
                return;
            }
            eprintln!("kiri-init: trimming data disk: {e}");
        }
        thread::sleep(TRIM_INTERVAL);
    }
}

/// Runs `FITRIM` on `mountpoint` and returns the trimmed byte count reported
/// by the kernel (`fstrim_range.len`). Single-threaded and safe from the agent loop.
pub(super) fn trim(mountpoint: &str) -> io::Result<u64> {
    let disk = File::open(mountpoint)?;
    // Commit any pending ext4 journal transactions (e.g. a `docker image prune`
    // or `docker volume rm` that finished moments ago) before FITRIM scans free
    // block bitmaps; otherwise jbd2 still pins those blocks and marks the block
    // group trimmed.
    // SAFETY: syncfs takes any valid open file descriptor on the filesystem.
    unsafe {
        libc::syncfs(disk.as_raw_fd());
    }
    let mut range = FstrimRange {
        start: 0,
        len: u64::MAX,
        minlen: 0,
    };
    // SAFETY: FITRIM takes a writable fstrim_range and an open mount descriptor.
    if unsafe { libc::ioctl(disk.as_raw_fd(), FITRIM, &mut range) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(range.len)
}

/// Reports `(in_use, capacity)` in bytes for the filesystem mounted at
/// `mountpoint`, using `statvfs` (`in_use = (blocks - bfree) * frsize`,
/// `capacity = blocks * frsize`). Uses `f_bfree` rather than `f_bavail`
/// because `FITRIM` discards free blocks (`f_bfree`), never root-reserved
/// non-free blocks.
pub(super) fn stat(mountpoint: &str) -> io::Result<(u64, u64)> {
    let path = std::ffi::CString::new(mountpoint).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    // SAFETY: statvfs fills a zero-initialized struct for a valid NUL-terminated path.
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut s) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let frsize = if s.f_frsize > 0 { s.f_frsize as u64 } else { s.f_bsize as u64 };
    let blocks = s.f_blocks as u64;
    let bfree = s.f_bfree as u64;
    let in_use = blocks.saturating_sub(bfree).saturating_mul(frsize);
    let capacity = blocks.saturating_mul(frsize);
    Ok((in_use, capacity))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_trim_for_bfree_skips_unless_free_blocks_increased() {
        assert!(should_trim_for_bfree(None, 1000));
        assert!(!should_trim_for_bfree(Some(1000), 1000));
        assert!(!should_trim_for_bfree(Some(1000), 900));
        assert!(should_trim_for_bfree(Some(1000), 1001));

        let mut last = Some(10_000);
        let mut trims = 0usize;

        // FIRST_TRIM with unchanged bfree skips FITRIM.
        assert!(!trim_if_freed(&mut last, Some(10_000), || { trims += 1; Ok(0) }, || Some(10_000)).unwrap());
        assert_eq!(trims, 0);

        // Writes reduce bfree: skipped, and floor lowers to observed bfree.
        assert!(!trim_if_freed(&mut last, Some(8_000), || { trims += 1; Ok(0) }, || Some(8_000)).unwrap());
        assert_eq!(trims, 0);
        assert_eq!(last, Some(8_000));

        // Transient trim failure preserves last_bfree so the next wake retries.
        assert!(trim_if_freed(
            &mut last,
            Some(9_500),
            || Err(io::Error::other("busy")),
            || Some(9_500),
        ).is_err());
        assert_eq!(last, Some(8_000));

        // Deletion increases bfree above floor: trim runs and updates last_bfree.
        assert!(trim_if_freed(&mut last, Some(9_500), || { trims += 1; Ok(1500) }, || Some(9_500)).unwrap());
        assert_eq!(trims, 1);
        assert_eq!(last, Some(9_500));

        // Subsequent idle wake with unchanged bfree skips again.
        assert!(!trim_if_freed(&mut last, Some(9_500), || { trims += 1; Ok(0) }, || Some(9_500)).unwrap());
        assert_eq!(trims, 1);

        // Real filesystem stat(".") yields valid non-zero capacity.
        let (_, cap) = stat(".").unwrap();
        assert!(cap > 0);
    }
}
