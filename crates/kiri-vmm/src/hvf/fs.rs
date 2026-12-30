//! Virtio-FS device (device ID 26) implementing FUSE v7.31 over host
//! `ShareDir` directories.
//!
//! Inode `1` is a synthetic read-only root containing each named `ShareDir`
//! (e.g., `Users -> /Users`, `Volumes -> /Volumes`, `private -> /private`),
//! matching `VZMultipleDirectoryShare` so `kiri-init` mounts `kiri-mac` at
//! `/mnt/mac` identically across backends.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, OsStr, OsString};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use crate::Share;

use super::mem::GuestMemory;
use super::virtio::{ConcurrentVirtioDevice, Desc, VIRTIO_F_VERSION_1, VirtQueue, VirtioDevice};

const FUSE_KERNEL_VERSION: u32 = 7;
const FUSE_KERNEL_MINOR_VERSION: u32 = 31;

// FUSE opcodes (include/uapi/linux/fuse.h)
const FUSE_LOOKUP: u32 = 1;
const FUSE_FORGET: u32 = 2;
const FUSE_GETATTR: u32 = 3;
const FUSE_SETATTR: u32 = 4;
const FUSE_READLINK: u32 = 5;
const FUSE_SYMLINK: u32 = 6;
const FUSE_MKNOD: u32 = 8;
const FUSE_MKDIR: u32 = 9;
const FUSE_UNLINK: u32 = 10;
const FUSE_RMDIR: u32 = 11;
const FUSE_RENAME: u32 = 12;
const FUSE_LINK: u32 = 13;
const FUSE_OPEN: u32 = 14;
const FUSE_READ: u32 = 15;
const FUSE_WRITE: u32 = 16;
const FUSE_STATFS: u32 = 17;
const FUSE_RELEASE: u32 = 18;
const FUSE_FSYNC: u32 = 20;
const FUSE_SETXATTR: u32 = 21;
const FUSE_GETXATTR: u32 = 22;
const FUSE_LISTXATTR: u32 = 23;
const FUSE_REMOVEXATTR: u32 = 24;
const FUSE_FLUSH: u32 = 25;
const FUSE_INIT: u32 = 26;
const FUSE_OPENDIR: u32 = 27;
const FUSE_READDIR: u32 = 28;
const FUSE_RELEASEDIR: u32 = 29;
const FUSE_FSYNCDIR: u32 = 30;
const FUSE_ACCESS: u32 = 34;
const FUSE_CREATE: u32 = 35;
const FUSE_DESTROY: u32 = 38;
const FUSE_BATCH_FORGET: u32 = 42;
const FUSE_FALLOCATE: u32 = 43;
const FUSE_READDIRPLUS: u32 = 44;
const FUSE_RENAME2: u32 = 45;
const FUSE_LSEEK: u32 = 46;

// FUSE_INIT flags
const FUSE_ASYNC_READ: u32 = 1 << 0;
const FUSE_BIG_WRITES: u32 = 1 << 5;
const FUSE_DONT_MASK: u32 = 1 << 6;
const FUSE_DO_READDIRPLUS: u32 = 1 << 13;
const FUSE_READDIRPLUS_AUTO: u32 = 1 << 14;
const FUSE_PARALLEL_DIROPS: u32 = 1 << 18;
const FUSE_MAX_PAGES: u32 = 1 << 22;
const FUSE_CACHE_SYMLINKS: u32 = 1 << 23;

/// Internal error sentinel returned only on the synchronous HVC direct path
/// when a request must fall back to the async virtqueue pool before any host
/// side effect occurs (e.g. `FUSE_CREATE(O_TRUNC)` hitting an existing file,
/// or a directory larger than one `getattrlistbulk(2)` batch).
const DIRECT_DECLINE_ERR: i32 = i32::MAX;

// FUSE setattr valid bits
const FATTR_MODE: u32 = 1 << 0;
const FATTR_UID: u32 = 1 << 1;
const FATTR_GID: u32 = 1 << 2;
const FATTR_SIZE: u32 = 1 << 3;
const FATTR_ATIME: u32 = 1 << 4;
const FATTR_MTIME: u32 = 1 << 5;
const FATTR_FH: u32 = 1 << 6;
const FATTR_ATIME_NOW: u32 = 1 << 7;
const FATTR_MTIME_NOW: u32 = 1 << 8;

const FUSE_GETATTR_FH: u32 = 1 << 0;
const FUSE_WRITE_CACHE: u32 = 1 << 0;

// Linux fallocate mode bits (include/uapi/linux/falloc.h)
const LINUX_FALLOC_FL_KEEP_SIZE: u32 = 0x01;
const LINUX_FALLOC_FL_PUNCH_HOLE: u32 = 0x02;

// Linux lseek whence values (differ from macOS where SEEK_HOLE=3, SEEK_DATA=4)
const LINUX_SEEK_SET: u32 = 0;
const LINUX_SEEK_CUR: u32 = 1;
const LINUX_SEEK_END: u32 = 2;
const LINUX_SEEK_DATA: u32 = 3;
const LINUX_SEEK_HOLE: u32 = 4;

// macOS Darwin fcntl / xattr / getattrlistbulk constants not always exported by libc
const MAC_O_SYMLINK: libc::c_int = 0x0020_0000;
const MAC_O_NOFOLLOW_ANY: libc::c_int = 0x2000_0000;
const MAC_O_SEARCH: libc::c_int = 0x4000_0000 | libc::O_DIRECTORY;
const MAC_XATTR_NOFOLLOW_ANY: libc::c_int = 0x0040;
const MAC_SF_FIRMLINK: u32 = 0x0080_0000;

// macOS <sys/attr.h> constants for getattrlistbulk(2)
const ATTR_BIT_MAP_COUNT: u16 = 5;
const ATTR_CMN_NAME: u32 = 0x0000_0001;
const ATTR_CMN_DEVID: u32 = 0x0000_0002;
const ATTR_CMN_OBJTYPE: u32 = 0x0000_0008;
const ATTR_CMN_MODTIME: u32 = 0x0000_0400;
const ATTR_CMN_CHGTIME: u32 = 0x0000_0800;
const ATTR_CMN_ACCTIME: u32 = 0x0000_1000;
const ATTR_CMN_ACCESSMASK: u32 = 0x0002_0000;
const ATTR_CMN_FLAGS: u32 = 0x0004_0000;
const ATTR_CMN_FILEID: u32 = 0x0200_0000;
const ATTR_CMN_ERROR: u32 = 0x2000_0000;
const ATTR_CMN_RETURNED_ATTRS: u32 = 0x8000_0000;

const ATTR_DIR_ENTRYCOUNT: u32 = 0x0000_0002;
const ATTR_DIR_MOUNTSTATUS: u32 = 0x0000_0004;
const ATTR_DIR_ALLOCSIZE: u32 = 0x0000_0008;
const ATTR_DIR_IOBLOCKSIZE: u32 = 0x0000_0010;
const ATTR_DIR_DATALENGTH: u32 = 0x0000_0020;

const ATTR_FILE_LINKCOUNT: u32 = 0x0000_0001;
const ATTR_FILE_ALLOCSIZE: u32 = 0x0000_0004;
const ATTR_FILE_IOBLOCKSIZE: u32 = 0x0000_0008;
const ATTR_FILE_DEVTYPE: u32 = 0x0000_0020;
const ATTR_FILE_DATALENGTH: u32 = 0x0000_0200;

// macOS <sys/vnode.h> enum vtype values
const VTYPE_REG: u32 = 1;
const VTYPE_DIR: u32 = 2;
const VTYPE_BLK: u32 = 3;
const VTYPE_CHR: u32 = 4;
const VTYPE_LNK: u32 = 5;
const VTYPE_SOCK: u32 = 6;
const VTYPE_FIFO: u32 = 7;

const BULK_READDIR_BUF_BYTES: usize = 64 * 1024;

thread_local! {
    // Reusable 8-byte-aligned 64 KiB scratch buffer for `getattrlistbulk(2)`
    // so directory listings avoid allocating and zero-filling 64 KiB per call.
    static BULK_READDIR_BUF: RefCell<Vec<u64>> =
        RefCell::new(vec![0u64; BULK_READDIR_BUF_BYTES / std::mem::size_of::<u64>()]);
}

const MAC_SF_DATALESS: u32 = 0x4000_0000;
const MAC_MNT_REMOVABLE: u32 = 0x0000_0200;

/// True when `fd` resides on a macOS APFS volume, where `getattrlistbulk(2)`
/// attributes match `fstatat(2)` (including directory link counts and empty-file
/// IDs) and inode numbers remain stable when 0-byte files grow.
fn fd_is_apfs(fd: libc::c_int) -> bool {
    let mut sfs: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatfs(fd, &mut sfs) } != 0 {
        return false;
    }
    let name = unsafe { CStr::from_ptr(sfs.f_fstypename.as_ptr()) };
    name.to_bytes() == b"apfs"
}

/// Stricter APFS check for inline vCPU execution: requires a local,
/// non-removable APFS volume so external USB/Thunderbolt disks never run
/// synchronous I/O with guest preemption disabled. Returns the volume's
/// mountpoint path (`f_mntonname`) when eligible.
fn fd_local_nonremovable_apfs_mnton(fd: libc::c_int) -> Option<PathBuf> {
    let mut sfs: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatfs(fd, &mut sfs) } != 0 {
        return None;
    }
    let name = unsafe { CStr::from_ptr(sfs.f_fstypename.as_ptr()) };
    let flags = sfs.f_flags;
    if name.to_bytes() != b"apfs"
        || (flags & libc::MNT_LOCAL as u32) == 0
        || (flags & MAC_MNT_REMOVABLE) != 0
    {
        return None;
    }
    let mnton = unsafe { CStr::from_ptr(sfs.f_mntonname.as_ptr()) };
    Some(PathBuf::from(OsStr::from_bytes(mnton.to_bytes())))
}

/// Share roots that exist specifically to host arbitrary submounts (`/` and
/// `/Volumes`) are excluded from inline vCPU execution so a lookup or listing
/// inside them cannot cross into a hung network or external volume.
fn path_eligible_for_direct_root(canonical: &Path) -> bool {
    canonical != Path::new("/") && canonical != Path::new("/Volumes") && !canonical.starts_with("/Volumes")
}

struct SubmountEntry {
    mnton: PathBuf,
    components_lower: Vec<(Vec<u8>, bool)>,
}

fn path_components_ascii_lower(p: &Path) -> Vec<(Vec<u8>, bool)> {
    let mut out = Vec::new();
    for comp in p.components() {
        if let std::path::Component::Normal(os) = comp {
            let bytes = os.as_bytes();
            let mut lower = Vec::with_capacity(bytes.len());
            let mut is_ascii = true;
            for &b in bytes {
                if b >= 0x80 {
                    is_ascii = false;
                }
                lower.push(b.to_ascii_lowercase());
            }
            out.push((lower, is_ascii));
        }
    }
    out
}

fn comps_match_prefix(a: &[(Vec<u8>, bool)], b: &[(Vec<u8>, bool)]) -> bool {
    let n = a.len().min(b.len());
    a[..n]
        .iter()
        .zip(&b[..n])
        .all(|((ac, aa), (bc, ba))| if *aa && *ba { ac == bc } else { true })
}

/// Zero-allocation fast pre-filter: true only when at least one active
/// submount could possibly equal, contain, or sit underneath a share root
/// whose canonical path components are `root_comps`.
fn root_has_candidate_submount(
    root_mnton: Option<&Path>,
    root_comps: &[(Vec<u8>, bool)],
    submounts: &[SubmountEntry],
) -> bool {
    submounts.iter().any(|sm| {
        if root_mnton.is_some_and(|rm| rm == sm.mnton.as_path()) || sm.components_lower.is_empty() {
            return false;
        }
        comps_match_prefix(&sm.components_lower, root_comps)
    })
}

/// True when `candidate` equals, sits underneath, OR is an ancestor of any
/// active mountpoint other than `root_mnton` (used before inline directory
/// listings so a listing never crosses into a child submount).
fn path_touches_or_contains_submount(
    root_mnton: Option<&Path>,
    candidate: &Path,
    submounts: &[SubmountEntry],
) -> bool {
    if submounts.is_empty() {
        return false;
    }
    let cand_comps = path_components_ascii_lower(candidate);
    for sm in submounts {
        if root_mnton.is_some_and(|rm| rm == sm.mnton.as_path()) || sm.components_lower.is_empty() {
            continue;
        }
        if comps_match_prefix(&sm.components_lower, &cand_comps) {
            return true;
        }
    }
    false
}

/// True when `candidate` equals or sits underneath any active mountpoint other
/// than the share root's own mountpoint (`root_mnton`). Pure-ASCII components
/// are compared case-insensitively; if either the mountpoint component or the
/// candidate component at that depth contains any non-ASCII byte, it is treated
/// conservatively as a potential APFS Unicode fold/normalization match (covering
/// `U+212A` -> `k`, `U+017F` -> `s`, `U+FB01` -> `fi`, `ß` -> `ss`, NFD/NFC,
/// and ignorable code points without relying on partial lookup tables).
fn path_touches_submount(
    root_mnton: Option<&Path>,
    candidate: &Path,
    submounts: &[SubmountEntry],
) -> bool {
    if submounts.is_empty() {
        return false;
    }
    let cand_comps = path_components_ascii_lower(candidate);
    for sm in submounts {
        if root_mnton.is_some_and(|rm| rm == sm.mnton.as_path()) {
            continue;
        }
        let n = sm.components_lower.len();
        if n == 0 || cand_comps.len() < n {
            continue;
        }
        if comps_match_prefix(&sm.components_lower, &cand_comps[..n]) {
            return true;
        }
    }
    false
}

fn os_comp_eq_lower_or_non_ascii(os: &OsStr, sm_lower: &[u8], sm_is_ascii: bool) -> bool {
    if !sm_is_ascii {
        return true;
    }
    let bytes = os.as_bytes();
    if bytes.iter().any(|&b| b >= 0x80) {
        return true;
    }
    bytes.len() == sm_lower.len() && bytes.iter().zip(sm_lower).all(|(&b, &s)| b.to_ascii_lowercase() == s)
}

/// Zero-allocation submount check over `(base_comps, rel, child)`.
/// Matches `path_touches_submount` (and `path_touches_or_contains_submount`
/// when `check_descendants` is true) with identical ASCII case-folding and
/// conservative Unicode non-ASCII semantics, without allocating `PathBuf` or
/// component vectors on the hot HVC direct path.
fn path_parts_touch_submount(
    root_mnton: Option<&Path>,
    base_comps: &[(Vec<u8>, bool)],
    rel: &Path,
    child: Option<&OsStr>,
    submounts: &[SubmountEntry],
    check_descendants: bool,
) -> bool {
    if submounts.is_empty() {
        return false;
    }
    for sm in submounts {
        if root_mnton.is_some_and(|rm| rm == sm.mnton.as_path()) || sm.components_lower.is_empty() {
            continue;
        }
        let n = sm.components_lower.len();
        let mut idx = 0usize;
        let mut mismatch = false;
        for (bc, ba) in base_comps {
            if idx >= n {
                break;
            }
            let (sc, sa) = &sm.components_lower[idx];
            if *sa && *ba && sc != bc {
                mismatch = true;
                break;
            }
            idx += 1;
        }
        if mismatch {
            continue;
        }
        for comp in rel.components() {
            if let std::path::Component::Normal(os) = comp {
                if idx >= n {
                    break;
                }
                let (sc, sa) = &sm.components_lower[idx];
                if !os_comp_eq_lower_or_non_ascii(os, sc, *sa) {
                    mismatch = true;
                    break;
                }
                idx += 1;
            }
        }
        if mismatch {
            continue;
        }
        if let Some(os) = child
            && idx < n
        {
            let (sc, sa) = &sm.components_lower[idx];
            if !os_comp_eq_lower_or_non_ascii(os, sc, *sa) {
                continue;
            }
            idx += 1;
        }
        if idx >= n || check_descendants {
            return true;
        }
    }
    false
}

/// Returns a cached snapshot (1 s TTL) of active macOS mountpoints other than
/// `/`, gathered via non-blocking `getfsstat(MNT_NOWAIT)`. Uses an `RwLock` so
/// concurrent vCPUs on the HVC direct path share read access with no mutex
/// contention.
fn cached_submounts() -> Arc<Vec<SubmountEntry>> {
    static CACHE: OnceLock<RwLock<(Instant, Arc<Vec<SubmountEntry>>)>> = OnceLock::new();
    const TTL: Duration = Duration::from_secs(1);
    let rw = CACHE.get_or_init(|| RwLock::new((Instant::now() - TTL * 2, Arc::new(Vec::new()))));
    {
        let guard = rw.read().unwrap_or_else(|e| e.into_inner());
        if guard.0.elapsed() < TTL {
            return Arc::clone(&guard.1);
        }
    }
    let mut guard = rw.write().unwrap_or_else(|e| e.into_inner());
    if guard.0.elapsed() < TTL {
        return Arc::clone(&guard.1);
    }
    let mut entries = Vec::new();
    let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    if count > 0 {
        let cap = (count as usize).saturating_add(8);
        let mut buf: Vec<libc::statfs> = vec![unsafe { std::mem::zeroed() }; cap];
        let byte_len = (cap * std::mem::size_of::<libc::statfs>()) as libc::c_int;
        let got = unsafe { libc::getfsstat(buf.as_mut_ptr(), byte_len, libc::MNT_NOWAIT) };
        if got > 0 {
            let mut seen = HashSet::new();
            for sfs in buf.iter().take((got as usize).min(cap)) {
                let mnton = unsafe { CStr::from_ptr(sfs.f_mntonname.as_ptr()) };
                let p = PathBuf::from(OsStr::from_bytes(mnton.to_bytes()));
                if p != Path::new("/") && seen.insert(p.clone()) {
                    let components_lower = path_components_ascii_lower(&p);
                    entries.push(SubmountEntry { mnton: p, components_lower });
                }
            }
        }
    }
    let arc = Arc::new(entries);
    guard.0 = Instant::now();
    guard.1 = Arc::clone(&arc);
    arc
}

#[repr(C)]
struct MacAttrList {
    bitmapcount: u16,
    reserved: u16,
    commonattr: u32,
    volattr: u32,
    dirattr: u32,
    fileattr: u32,
    forkattr: u32,
}

// macOS msdosfs assigns FILENO_EMPTY (999999999) to every 0-byte file on older macOS
const MSDOSFS_FILENO_EMPTY: u64 = 999_999_999;

// Cap guest open-file and open-dir handles so containers cannot exhaust the
// daemon's RLIMIT_NOFILE or memory budget.
const DEFAULT_MAX_OPEN_FILES: usize = 4096;
const DEFAULT_MAX_OPEN_DIRS: usize = 4096;

type MkfifoatFn = unsafe extern "C" fn(libc::c_int, *const libc::c_char, libc::mode_t) -> libc::c_int;

/// `mkfifoat` arrived in macOS 13.0; load it dynamically so the binary stays
/// compatible with macOS 12.3 while HVF (macOS 15+) always gets confined creation.
fn mkfifoat_fn() -> Option<MkfifoatFn> {
    static FN: std::sync::OnceLock<Option<MkfifoatFn>> = std::sync::OnceLock::new();
    *FN.get_or_init(|| {
        // SAFETY: `dlsym` with NUL-terminated symbol name.
        let p = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"mkfifoat".as_ptr()) };
        (!p.is_null()).then(|| unsafe { std::mem::transmute::<*mut libc::c_void, MkfifoatFn>(p) })
    })
}

#[repr(C)]
struct Fpunchhole {
    fp_flags: libc::c_uint,
    reserved: libc::c_uint,
    fp_offset: libc::off_t,
    fp_length: libc::off_t,
}

// Linux errno values that differ from macOS Darwin
const LINUX_EPERM: i32 = 1;
const LINUX_ENOENT: i32 = 2;
const LINUX_EIO: i32 = 5;
const LINUX_ENXIO: i32 = 6;
const LINUX_EBADF: i32 = 9;
const LINUX_EAGAIN: i32 = 11;
const LINUX_EACCES: i32 = 13;
#[cfg(test)]
const LINUX_EEXIST: i32 = 17;
const LINUX_EISDIR: i32 = 21;
const LINUX_EINVAL: i32 = 22;
const LINUX_EMFILE: i32 = 24;
const LINUX_EFBIG: i32 = 27;
const LINUX_EROFS: i32 = 30;
#[cfg(test)]
const LINUX_ERANGE: i32 = 34;
const LINUX_EDEADLK: i32 = 35;
const LINUX_ENAMETOOLONG: i32 = 36;
const LINUX_ENOLCK: i32 = 37;
const LINUX_ENOSYS: i32 = 38;
const LINUX_ENOTEMPTY: i32 = 39;
const LINUX_ELOOP: i32 = 40;
const LINUX_ENODATA: i32 = 61;
const LINUX_EOVERFLOW: i32 = 75;
const LINUX_EILSEQ: i32 = 84;
const LINUX_EOPNOTSUPP: i32 = 95;
const LINUX_ESTALE: i32 = 116;
const LINUX_EDQUOT: i32 = 122;

// Linux RENAME_* flags (include/uapi/linux/fs.h) and macOS renameatx_np flags
const LINUX_RENAME_NOREPLACE: u32 = 1 << 0;
const LINUX_RENAME_EXCHANGE: u32 = 1 << 1;
const MAC_RENAME_SWAP: libc::c_uint = 0x0000_0002;
const MAC_RENAME_EXCL: libc::c_uint = 0x0000_0004;

// Linux XATTR_* flags (differ from macOS XATTR_CREATE=0x2 / XATTR_REPLACE=0x4)
const LINUX_XATTR_CREATE: u32 = 0x1;
const LINUX_XATTR_REPLACE: u32 = 0x2;
const XATTR_MAX_SIZE: usize = 65536;

unsafe extern "C" {
    fn renameatx_np(
        fromfd: libc::c_int,
        from: *const libc::c_char,
        tofd: libc::c_int,
        to: *const libc::c_char,
        flags: libc::c_uint,
    ) -> libc::c_int;

    fn getattrlistbulk(
        dirfd: libc::c_int,
        attr_list: *mut MacAttrList,
        attr_buf: *mut libc::c_void,
        buffer_size: libc::size_t,
        options: u64,
    ) -> libc::c_int;
}

// Linux ARM64 O_* flags (differ from macOS Darwin)
const LINUX_O_ACCMODE: u32 = 0o3;
const LINUX_O_CREAT: u32 = 0o100;
const LINUX_O_EXCL: u32 = 0o200;
const LINUX_O_TRUNC: u32 = 0o1000;
const LINUX_O_APPEND: u32 = 0o2000;
const LINUX_O_NONBLOCK: u32 = 0o4000;
const LINUX_O_DIRECTORY: u32 = 0o40000;
const LINUX_O_NOFOLLOW: u32 = 0o100000;

const ROOT_INODE: u64 = 1;
const ENTRY_TTL_SECS: u64 = 1;
const ATTR_TTL_SECS: u64 = 1;

pub fn macos_to_linux_errno(e: i32) -> i32 {
    match e {
        // Darwin EDEADLK (11) vs Linux EDEADLK (35); check before 1..=34 passthrough.
        libc::EDEADLK => LINUX_EDEADLK,
        libc::EAGAIN => LINUX_EAGAIN,
        libc::ENAMETOOLONG => LINUX_ENAMETOOLONG,
        libc::ENOLCK => LINUX_ENOLCK,
        libc::ENOTEMPTY => LINUX_ENOTEMPTY,
        libc::ENOSYS => LINUX_ENOSYS,
        libc::ENOTSUP | libc::EOPNOTSUPP => LINUX_EOPNOTSUPP,
        libc::ELOOP => LINUX_ELOOP,
        libc::EOVERFLOW => LINUX_EOVERFLOW,
        libc::EILSEQ => LINUX_EILSEQ,
        libc::ESTALE => LINUX_ESTALE,
        libc::EDQUOT => LINUX_EDQUOT,
        libc::ENOATTR => LINUX_ENODATA,
        other if other > 0 && other <= 34 => other,
        _ => LINUX_EIO,
    }
}

pub fn linux_to_macos_open_flags(lf: u32) -> libc::c_int {
    let mut mf = match lf & LINUX_O_ACCMODE {
        1 => libc::O_WRONLY,
        2 => libc::O_RDWR,
        _ => libc::O_RDONLY,
    };
    if lf & LINUX_O_CREAT != 0 {
        mf |= libc::O_CREAT;
    }
    if lf & LINUX_O_EXCL != 0 {
        mf |= libc::O_EXCL;
    }
    if lf & LINUX_O_TRUNC != 0 {
        mf |= libc::O_TRUNC;
    }
    if lf & LINUX_O_APPEND != 0 {
        mf |= libc::O_APPEND;
    }
    if lf & LINUX_O_NONBLOCK != 0 {
        mf |= libc::O_NONBLOCK;
    }
    if lf & LINUX_O_DIRECTORY != 0 {
        mf |= libc::O_DIRECTORY;
    }
    if lf & LINUX_O_NOFOLLOW != 0 {
        mf |= libc::O_NOFOLLOW;
    }
    mf
}

fn cstr_path(p: &Path) -> Result<CString, i32> {
    CString::new(p.as_os_str().as_bytes()).map_err(|_| LINUX_EINVAL)
}

fn lstat_path(p: &Path) -> Result<libc::stat, i32> {
    let cs = cstr_path(p)?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::lstat(cs.as_ptr(), &mut st) } != 0 {
        return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
    }
    Ok(st)
}

fn fstat_fd(fd: libc::c_int) -> Result<libc::stat, i32> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
    }
    Ok(st)
}

const FUSE_OUT_HDR_LEN: usize = 16;
const FUSE_MAX_READ_BYTES: usize = 1024 * 1024;
const FUSE_MAX_WRITE_BYTES: u32 = 1024 * 1024;
const FUSE_MAX_PAGES_VAL: u16 = 256; // 256 * 4 KiB = 1 MiB
// 1,024-slot ring fits three concurrent 1 MiB FUSE_READ direct chains
// (259 descriptors each: in-header, read args, out-header, and 256 pages = 777 slots)
// without enabling indirect descriptors.
const VIRTIO_FS_QUEUE_MAX: u16 = 1024;

/// Reads up to `cap` bytes from `fd` at `offset` directly into `out`'s spare
/// capacity without zero-filling first, retrying on `EINTR`.
fn pread_into_vec(fd: libc::c_int, out: &mut Vec<u8>, cap: usize, offset: u64) -> Result<usize, i32> {
    if cap == 0 {
        return Ok(0);
    }
    let start = out.len();
    out.reserve(cap);
    let dst = out.spare_capacity_mut();
    loop {
        // SAFETY: `dst` has at least `cap` writable uninitialized bytes and
        // `pread` writes at most `cap` bytes starting at `dst.as_mut_ptr()`.
        let n = unsafe { libc::pread(fd, dst.as_mut_ptr().cast(), cap, offset as libc::off_t) };
        if n < 0 {
            let err = io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
            if err == libc::EINTR {
                continue;
            }
            return Err(macos_to_linux_errno(err));
        }
        let n = (n as usize).min(cap);
        // SAFETY: `pread` initialized `n` bytes immediately after `start`.
        unsafe { out.set_len(start + n) };
        return Ok(n);
    }
}

fn pwrite_retry(fd: libc::c_int, data: &[u8], offset: u64) -> Result<usize, i32> {
    loop {
        let n = unsafe { libc::pwrite(fd, data.as_ptr().cast(), data.len(), offset as libc::off_t) };
        if n < 0 {
            let err = io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
            if err == libc::EINTR {
                continue;
            }
            return Err(macos_to_linux_errno(err));
        }
        return Ok(n as usize);
    }
}

fn write_retry(fd: libc::c_int, data: &[u8]) -> Result<usize, i32> {
    loop {
        let n = unsafe { libc::write(fd, data.as_ptr().cast(), data.len()) };
        if n < 0 {
            let err = io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
            if err == libc::EINTR {
                continue;
            }
            return Err(macos_to_linux_errno(err));
        }
        return Ok(n as usize);
    }
}

fn fsync_retry(fd: libc::c_int) -> Result<(), i32> {
    loop {
        if unsafe { libc::fsync(fd) } == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
        if err == libc::EINTR {
            continue;
        }
        return Err(macos_to_linux_errno(err));
    }
}

/// The uid and gid a request came from, in its FUSE header.
#[derive(Clone, Copy, Debug, Default)]
struct Caller {
    uid: u32,
    gid: u32,
}

/// The file's attributes, owned by the caller: Apple's virtiofs server says so
/// in every reply, and the guest kernel (its `caller_owner` patches) counts on
/// it. The Mac's own owner (501:20) would show in containers, on a file they
/// just made or whose kept owner was taken away (#1442).
fn encode_fuse_attr(out: &mut Vec<u8>, ino: u64, st: &libc::stat, caller: Caller) {
    out.extend_from_slice(&ino.to_le_bytes());
    out.extend_from_slice(&(st.st_size as u64).to_le_bytes());
    out.extend_from_slice(&(st.st_blocks as u64).to_le_bytes());
    out.extend_from_slice(&(st.st_atime as u64).to_le_bytes());
    out.extend_from_slice(&(st.st_mtime as u64).to_le_bytes());
    out.extend_from_slice(&(st.st_ctime as u64).to_le_bytes());
    out.extend_from_slice(&(st.st_atime_nsec as u32).to_le_bytes());
    out.extend_from_slice(&(st.st_mtime_nsec as u32).to_le_bytes());
    out.extend_from_slice(&(st.st_ctime_nsec as u32).to_le_bytes());
    out.extend_from_slice(&(st.st_mode as u32).to_le_bytes());
    out.extend_from_slice(&(st.st_nlink as u32).to_le_bytes());
    out.extend_from_slice(&caller.uid.to_le_bytes());
    out.extend_from_slice(&caller.gid.to_le_bytes());
    out.extend_from_slice(&(st.st_rdev as u32).to_le_bytes());
    out.extend_from_slice(&(st.st_blksize as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // flags
}

fn encode_root_attr(out: &mut Vec<u8>, n_entries: usize) {
    out.extend_from_slice(&ROOT_INODE.to_le_bytes());
    out.extend_from_slice(&0u64.to_le_bytes()); // size
    out.extend_from_slice(&0u64.to_le_bytes()); // blocks
    out.extend_from_slice(&0u64.to_le_bytes()); // atime
    out.extend_from_slice(&0u64.to_le_bytes()); // mtime
    out.extend_from_slice(&0u64.to_le_bytes()); // ctime
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(u32::from(libc::S_IFDIR) | 0o555).to_le_bytes());
    out.extend_from_slice(&((2 + n_entries) as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // uid
    out.extend_from_slice(&0u32.to_le_bytes()); // gid
    out.extend_from_slice(&0u32.to_le_bytes()); // rdev
    out.extend_from_slice(&4096u32.to_le_bytes()); // blksize
    out.extend_from_slice(&0u32.to_le_bytes()); // flags
}

fn encode_entry_out(out: &mut Vec<u8>, nodeid: u64, attr_ino: u64, st: &libc::stat, caller: Caller) {
    out.extend_from_slice(&nodeid.to_le_bytes());
    out.extend_from_slice(&1u64.to_le_bytes()); // generation
    out.extend_from_slice(&ENTRY_TTL_SECS.to_le_bytes());
    out.extend_from_slice(&ATTR_TTL_SECS.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    encode_fuse_attr(out, attr_ino, st, caller);
}

fn dtype_from_mode(mode: u32) -> u32 {
    match mode & u32::from(libc::S_IFMT) {
        x if x == u32::from(libc::S_IFREG) => libc::DT_REG as u32,
        x if x == u32::from(libc::S_IFDIR) => libc::DT_DIR as u32,
        x if x == u32::from(libc::S_IFLNK) => libc::DT_LNK as u32,
        x if x == u32::from(libc::S_IFCHR) => libc::DT_CHR as u32,
        x if x == u32::from(libc::S_IFBLK) => libc::DT_BLK as u32,
        x if x == u32::from(libc::S_IFIFO) => libc::DT_FIFO as u32,
        x if x == u32::from(libc::S_IFSOCK) => libc::DT_SOCK as u32,
        _ => libc::DT_UNKNOWN as u32,
    }
}

fn dtype_from_vtype(vtype: u32) -> Option<u32> {
    match vtype {
        VTYPE_REG => Some(libc::DT_REG as u32),
        VTYPE_DIR => Some(libc::DT_DIR as u32),
        VTYPE_BLK => Some(libc::DT_BLK as u32),
        VTYPE_CHR => Some(libc::DT_CHR as u32),
        VTYPE_LNK => Some(libc::DT_LNK as u32),
        VTYPE_SOCK => Some(libc::DT_SOCK as u32),
        VTYPE_FIFO => Some(libc::DT_FIFO as u32),
        _ => None,
    }
}

fn s_ifmt_from_vtype(vtype: u32) -> Option<libc::mode_t> {
    match vtype {
        VTYPE_REG => Some(libc::S_IFREG),
        VTYPE_DIR => Some(libc::S_IFDIR),
        VTYPE_LNK => Some(libc::S_IFLNK),
        VTYPE_SOCK => Some(libc::S_IFSOCK),
        VTYPE_FIFO => Some(libc::S_IFIFO),
        _ => None,
    }
}

fn read_ne_u32(buf: &[u8], off: &mut usize, end: usize) -> Option<u32> {
    let next = off.checked_add(4)?;
    if next > end {
        return None;
    }
    let val = u32::from_ne_bytes(buf[*off..next].try_into().ok()?);
    *off = next;
    Some(val)
}

fn read_ne_i32(buf: &[u8], off: &mut usize, end: usize) -> Option<i32> {
    let next = off.checked_add(4)?;
    if next > end {
        return None;
    }
    let val = i32::from_ne_bytes(buf[*off..next].try_into().ok()?);
    *off = next;
    Some(val)
}

fn read_ne_u64(buf: &[u8], off: &mut usize, end: usize) -> Option<u64> {
    let next = off.checked_add(8)?;
    if next > end {
        return None;
    }
    let val = u64::from_ne_bytes(buf[*off..next].try_into().ok()?);
    *off = next;
    Some(val)
}

fn read_ne_i64(buf: &[u8], off: &mut usize, end: usize) -> Option<i64> {
    let next = off.checked_add(8)?;
    if next > end {
        return None;
    }
    let val = i64::from_ne_bytes(buf[*off..next].try_into().ok()?);
    *off = next;
    Some(val)
}

fn read_timespec(buf: &[u8], off: &mut usize, end: usize) -> Option<libc::timespec> {
    let sz = std::mem::size_of::<libc::timespec>();
    let next = off.checked_add(sz)?;
    if next > end {
        return None;
    }
    // SAFETY: `buf[*off..next]` has exact size `size_of::<libc::timespec>()`
    // and `read_unaligned` handles arbitrary byte offsets safely.
    let ts = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(*off).cast::<libc::timespec>()) };
    *off = next;
    Some(ts)
}

fn validate_name(raw: &[u8]) -> Result<&OsStr, i32> {
    let name = raw.split(|&b| b == 0).next().unwrap_or(raw);
    if name.is_empty() || name == b"." || name == b".." || name.contains(&b'/') {
        return Err(LINUX_EINVAL);
    }
    Ok(OsStr::from_bytes(name))
}

struct DirEntrySnap {
    name: Vec<u8>,
    ino: u64,
    dtype: u32,
    rel: Option<(usize, PathBuf)>,
    stat: Option<libc::stat>,
}

struct OpenDir {
    nodeid: u64,
    snap: Arc<Vec<DirEntrySnap>>,
}

struct OpenFile {
    fd: Arc<OwnedFd>,
    nodeid: u64,
    writable: bool,
    append: bool,
    /// True when the opened file descriptor resides on APFS (immutable for the
    /// lifetime of the fd, immune to `/Volumes` eject and `st_dev` reuse).
    is_apfs: bool,
    /// True when this open handle is eligible for synchronous vCPU execution
    /// (local non-removable APFS share root, same `st_dev`, and not `SF_DATALESS`).
    direct_safe: bool,
}

type HostKey = (libc::dev_t, libc::ino_t);

struct OpenedRoot {
    fd: Arc<OwnedFd>,
    canonical_dir: Option<PathBuf>,
    dev: Option<libc::dev_t>,
    direct_apfs: bool,
}

/// Resolves the kernel's exact canonical path of an already-opened directory fd
/// via Darwin `F_GETPATH` so `dir_fd` and `canonical_dir` can never diverge.
fn fd_canonical_path(fd: libc::c_int) -> Option<PathBuf> {
    let mut buf = [0u8; libc::PATH_MAX as usize];
    if unsafe { libc::fcntl(fd, libc::F_GETPATH, buf.as_mut_ptr()) } != 0 {
        return None;
    }
    let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    if nul == 0 {
        return None;
    }
    Some(PathBuf::from(OsStr::from_bytes(&buf[..nul])))
}

const MUT_GEN_STRIPES: usize = 256;

struct ShareRoot {
    name: String,
    dir: PathBuf,
    read_only: bool,
    ino: u64,
    opened: RwLock<Option<OpenedRoot>>,
    /// Canonical host path populated once the root fd is opened (lock-free
    /// access for submount checks on the direct HVC path).
    canonical_dir: OnceLock<PathBuf>,
    /// Pre-split ASCII-lowercased components of `canonical_dir` for zero-alloc
    /// submount pre-filtering on the direct HVC path.
    canonical_comps: OnceLock<Vec<(Vec<u8>, bool)>>,
    /// Mountpoint (`f_mntonname`) of the root's own APFS volume, so submount
    /// checks distinguish nested mounts from the root's own volume.
    root_mnton: OnceLock<PathBuf>,
    /// Encodes `(1 << 63) | (dev as u32 as u64)` when `opened` holds a local,
    /// non-removable APFS root fd eligible for inline vCPU execution, or `0`
    /// when unopened, closing, non-APFS, removable, or `/` / `/Volumes`.
    apfs_root_dev: AtomicU64,
    /// Per-root rename generation: bumped to odd before a rename on this root
    /// and to even after the cache update completes. Only renames advance this
    /// counter so unrelated creates/unlinks never look like directory moves.
    ns_gen: AtomicU64,
    /// Sharded per-parent-directory mutation counters: bumped on creates,
    /// unlinks, rmdirs, links, symlinks, and renames in a parent directory so
    /// `READDIRPLUS` and `LOOKUP` detect same-directory races without false
    /// conflicts across unrelated directories on multi-vCPU workloads.
    mut_gen: Box<[AtomicU64; MUT_GEN_STRIPES]>,
    /// Leaf condvar signaled when `ns_gen` transitions back to even so concurrent
    /// lookups/stats that hit an in-flight rename wake immediately without spinning.
    ns_wait: (Mutex<()>, Condvar),
    /// Per-root lock serializing overlapping renames within this share root
    /// without ever blocking unrelated share roots.
    rename_mu: Mutex<()>,
}

impl ShareRoot {
    #[inline]
    fn load_mut_gen(&self, parent_nodeid: u64) -> u64 {
        self.mut_gen[(parent_nodeid as usize) & (MUT_GEN_STRIPES - 1)].load(Ordering::Acquire)
    }

    #[inline]
    fn bump_mut_gen(&self, parent_nodeid: u64) {
        self.mut_gen[(parent_nodeid as usize) & (MUT_GEN_STRIPES - 1)].fetch_add(1, Ordering::AcqRel);
    }

    fn wait_ns_even(&self, max_wait: Duration) {
        if (self.ns_gen.load(Ordering::Acquire) & 1) == 0 {
            return;
        }
        let deadline = Instant::now() + max_wait;
        let mut g = self.ns_wait.0.lock().unwrap_or_else(|e| e.into_inner());
        while (self.ns_gen.load(Ordering::Acquire) & 1) != 0 {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if rem.is_zero() {
                break;
            }
            let (next, res) = self.ns_wait.1.wait_timeout(g, rem).unwrap_or_else(|e| e.into_inner());
            g = next;
            if res.timed_out() {
                break;
            }
        }
    }
}

/// RAII guard that keeps a share root's `ns_gen` odd while a rename is in
/// flight and advances it to the next even generation on scope exit.
struct NsGenGuard<'a> {
    roots: &'a [ShareRoot],
    r1: usize,
    r2: Option<usize>,
}

impl<'a> NsGenGuard<'a> {
    fn enter(roots: &'a [ShareRoot], a: usize, b: usize) -> Self {
        let (r1, r2) = if a == b { (a, None) } else if a < b { (a, Some(b)) } else { (b, Some(a)) };
        roots[r1].ns_gen.fetch_add(1, Ordering::AcqRel);
        if let Some(second) = r2 {
            roots[second].ns_gen.fetch_add(1, Ordering::AcqRel);
        }
        Self { roots, r1, r2 }
    }
}

impl Drop for NsGenGuard<'_> {
    fn drop(&mut self) {
        if let Some(second) = self.r2 {
            self.roots[second].ns_gen.fetch_add(1, Ordering::AcqRel);
            let _g = self.roots[second].ns_wait.0.lock().unwrap_or_else(|e| e.into_inner());
            self.roots[second].ns_wait.1.notify_all();
        }
        self.roots[self.r1].ns_gen.fetch_add(1, Ordering::AcqRel);
        let _g = self.roots[self.r1].ns_wait.0.lock().unwrap_or_else(|e| e.into_inner());
        self.roots[self.r1].ns_wait.1.notify_all();
    }
}

/// RAII reservation for one slot in `FsState::open_files` so concurrent opens
/// fail fast with `EMFILE` BEFORE creating or truncating any host file.
struct OpenFileReservation<'a> {
    fs: &'a VirtioFs,
    active: bool,
}

impl<'a> OpenFileReservation<'a> {
    fn try_reserve(fs: &'a VirtioFs, req_epoch: u64) -> Result<Self, i32> {
        let mut st = fs.state();
        if st.epoch != req_epoch {
            return Err(LINUX_ESTALE);
        }
        if st.open_files.len().saturating_add(st.reserved_open_files) >= fs.max_open_files {
            return Err(LINUX_EMFILE);
        }
        st.reserved_open_files += 1;
        Ok(Self { fs, active: true })
    }

    fn consume(&mut self, st: &mut FsState) {
        if self.active {
            st.reserved_open_files = st.reserved_open_files.saturating_sub(1);
            self.active = false;
        }
    }
}

impl Drop for OpenFileReservation<'_> {
    fn drop(&mut self) {
        if self.active {
            let mut st = self.fs.state();
            st.reserved_open_files = st.reserved_open_files.saturating_sub(1);
            self.active = false;
        }
    }
}

struct InodeEntry {
    /// `(root_idx, rel_path)` aliases under `roots[root_idx].dir` (`""` for the
    /// root itself). Each alias tracks its own share root so cross-root hard
    /// links and renames stay isolated.
    paths: Vec<(usize, PathBuf)>,
    host_key: Option<HostKey>,
    open_fhs: Vec<u64>,
    nlookup: u64,
    dead: bool,
    /// True when `st_flags & SF_DATALESS != 0` (evicted iCloud/FileProvider
    /// object that may block waiting for download on read/open).
    dataless: bool,
}

impl InodeEntry {
    fn primary_alias(&self) -> Option<&(usize, PathBuf)> {
        self.paths.first()
    }
}

enum XattrTarget {
    Fd(Arc<OwnedFd>),
    ConfinedPath(PathBuf, libc::c_int),
}

/// True when `st` is a 0-byte regular file on macOS `msdosfs`, where all empty
/// files share the synthetic `FILENO_EMPTY` (999999999) inode number.
fn is_msdos_empty_file(st: &libc::stat) -> bool {
    st.st_ino == MSDOSFS_FILENO_EMPTY
        && st.st_size == 0
        && (st.st_mode & libc::S_IFMT) == libc::S_IFREG
}

fn split_parent_leaf(rel: &Path) -> Option<(&Path, &OsStr)> {
    let leaf = rel.file_name()?;
    let parent = rel.parent().unwrap_or_else(|| Path::new(""));
    Some((parent, leaf))
}

struct FsState {
    epoch: u64,
    inodes: HashMap<u64, InodeEntry>,
    host_to_ino: HashMap<HostKey, u64>,
    path_to_ino: HashMap<(usize, PathBuf), u64>,
    dir_children: HashMap<(usize, PathBuf), HashSet<PathBuf>>,
    next_ino: u64,
    open_files: HashMap<u64, OpenFile>,
    reserved_open_files: usize,
    open_dirs: HashMap<u64, OpenDir>,
    next_fh: u64,
}

impl FsState {
    fn refresh_host_key(&mut self, nodeid: u64, st: &libc::stat) {
        let new_key = (!is_msdos_empty_file(st)).then_some((st.st_dev, st.st_ino));
        let old_key = match self.inodes.get(&nodeid) {
            Some(e) if !e.dead && e.host_key != new_key => e.host_key,
            _ => return,
        };
        if let Some(old_k) = old_key
            && self.host_to_ino.get(&old_k) == Some(&nodeid)
        {
            self.host_to_ino.remove(&old_k);
        }
        if let Some(nk) = new_key {
            self.host_to_ino.insert(nk, nodeid);
        }
        if let Some(e) = self.inodes.get_mut(&nodeid) {
            e.host_key = new_key;
        }
    }

    fn prune_empty_dir_children(&mut self, root_idx: usize, mut child: PathBuf) {
        while !child.as_os_str().is_empty() {
            if self.path_to_ino.contains_key(&(root_idx, child.clone()))
                || self.dir_children.contains_key(&(root_idx, child.clone()))
            {
                break;
            }
            let parent = child.parent().unwrap_or_else(|| Path::new("")).to_path_buf();
            let key = (root_idx, parent.clone());
            let emptied = if let Some(set) = self.dir_children.get_mut(&key) {
                set.remove(&child);
                set.is_empty()
            } else {
                false
            };
            if emptied {
                self.dir_children.remove(&key);
            }
            child = parent;
        }
    }

    fn index_add_path(&mut self, ino: u64, root_idx: usize, rel: PathBuf) {
        if let Some(&prev_ino) = self.path_to_ino.get(&(root_idx, rel.clone()))
            && prev_ino != ino
        {
            let _ = self.index_remove_path(root_idx, &rel);
        }
        let alias = (root_idx, rel.clone());
        if let Some(e) = self.inodes.get_mut(&ino) {
            if let Some(pos) = e.paths.iter().position(|a| a == &alias) {
                if pos != 0 {
                    e.paths.remove(pos);
                    e.paths.insert(0, alias);
                }
            } else {
                e.paths.insert(0, alias);
            }
        }
        self.path_to_ino.insert((root_idx, rel.clone()), ino);
        let mut cur = rel;
        while !cur.as_os_str().is_empty() {
            let parent = cur.parent().unwrap_or_else(|| Path::new("")).to_path_buf();
            let inserted = self.dir_children.entry((root_idx, parent.clone())).or_default().insert(cur);
            if !inserted {
                break;
            }
            cur = parent;
        }
    }

    fn index_remove_path(&mut self, root_idx: usize, rel: &Path) -> Option<u64> {
        let ino = self.path_to_ino.remove(&(root_idx, rel.to_path_buf()))?;
        self.prune_empty_dir_children(root_idx, rel.to_path_buf());
        if let Some(e) = self.inodes.get_mut(&ino) {
            e.paths.retain(|(r, p)| !(*r == root_idx && p == rel));
        }
        Some(ino)
    }

    fn collect_cached_subtree(&self, root_idx: usize, root_rel: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![root_rel.to_path_buf()];
        while let Some(cur) = stack.pop() {
            if self.path_to_ino.contains_key(&(root_idx, cur.clone())) {
                out.push(cur.clone());
            }
            if let Some(children) = self.dir_children.get(&(root_idx, cur)) {
                for ch in children {
                    stack.push(ch.clone());
                }
            }
        }
        out
    }

    fn mark_node_dead(&mut self, ino: u64) {
        if let Some(e) = self.inodes.get_mut(&ino) {
            e.dead = true;
            if let Some(k) = e.host_key
                && self.host_to_ino.get(&k) == Some(&ino)
            {
                self.host_to_ino.remove(&k);
            }
        }
    }

    fn mark_subtree_dead_matching(
        &mut self,
        root_idx: usize,
        root_rel: &Path,
        skip: Option<(usize, &Path)>,
        expected_root_key: Option<HostKey>,
    ) {
        if let Some(expected) = expected_root_key
            && let Some(&ino) = self.path_to_ino.get(&(root_idx, root_rel.to_path_buf()))
            && let Some(e) = self.inodes.get(&ino)
            && e.host_key.is_some_and(|k| k != expected)
        {
            // Another worker already placed a different inode at `root_rel`;
            // do not kill the newer mapping.
            return;
        }
        let paths = self.collect_cached_subtree(root_idx, root_rel);
        for p in paths {
            if skip.is_some_and(|(sr, sp)| sr == root_idx && (p == sp || p.starts_with(sp))) {
                continue;
            }
            if let Some(ino) = self.index_remove_path(root_idx, &p)
                && self.inodes.get(&ino).is_none_or(|e| e.paths.is_empty())
            {
                self.mark_node_dead(ino);
            }
        }
    }

    fn mark_subtree_dead(&mut self, root_idx: usize, root_rel: &Path, skip: Option<(usize, &Path)>) {
        self.mark_subtree_dead_matching(root_idx, root_rel, skip, None);
    }

    fn move_subtree(&mut self, from_root: usize, from_rel: &Path, to_root: usize, to_rel: &Path) {
        let paths = self.collect_cached_subtree(from_root, from_rel);
        let mut moved = Vec::with_capacity(paths.len());
        for old_p in paths {
            if let Some(ino) = self.index_remove_path(from_root, &old_p) {
                let new_p = if old_p == from_rel {
                    to_rel.to_path_buf()
                } else if let Ok(tail) = old_p.strip_prefix(from_rel) {
                    to_rel.join(tail)
                } else {
                    continue;
                };
                moved.push((ino, new_p));
            }
        }
        for (ino, new_p) in moved {
            self.index_add_path(ino, to_root, new_p);
        }
    }

    fn alloc_or_get_ino_opts(&mut self, root_idx: usize, st: &libc::stat, rel: PathBuf, allow_dir_move: bool) -> u64 {
        let dataless = (st.st_flags & MAC_SF_DATALESS) != 0;
        if is_msdos_empty_file(st) {
            if let Some(&ino) = self.path_to_ino.get(&(root_idx, rel.clone()))
                && let Some(e) = self.inodes.get_mut(&ino)
                && !e.dead
            {
                e.nlookup = e.nlookup.saturating_add(1);
                e.dataless = dataless;
                if allow_dir_move {
                    self.refresh_host_key(ino, st);
                }
                return ino;
            }
            let ino = self.next_ino;
            self.next_ino += 1;
            self.inodes.insert(
                ino,
                InodeEntry {
                    paths: Vec::new(),
                    host_key: None,
                    open_fhs: Vec::new(),
                    nlookup: 1,
                    dead: false,
                    dataless,
                },
            );
            self.index_add_path(ino, root_idx, rel);
            return ino;
        }

        let key = (st.st_dev, st.st_ino);
        if let Some(&ino) = self.host_to_ino.get(&key)
            && let Some(e) = self.inodes.get_mut(&ino)
            && !e.dead
        {
            e.nlookup = e.nlookup.saturating_add(1);
            e.dataless = dataless;
            let old_dir = if (st.st_mode & libc::S_IFMT) == libc::S_IFDIR {
                e.primary_alias()
                    .filter(|(r, p)| *r != root_idx || *p != rel)
                    .cloned()
            } else {
                None
            };
            if let Some((old_root, old_rel)) = old_dir {
                if allow_dir_move {
                    if let Some(&prev_ino) = self.path_to_ino.get(&(root_idx, rel.clone()))
                        && prev_ino != ino
                    {
                        self.mark_subtree_dead(root_idx, &rel, Some((old_root, &old_rel)));
                    }
                    self.move_subtree(old_root, &old_rel, root_idx, &rel);
                }
            } else {
                self.index_add_path(ino, root_idx, rel);
            }
            return ino;
        }

        let _ = self.index_remove_path(root_idx, &rel);

        let ino = self.next_ino;
        self.next_ino += 1;
        self.host_to_ino.insert(key, ino);
        self.inodes.insert(
            ino,
            InodeEntry {
                paths: Vec::new(),
                host_key: Some(key),
                open_fhs: Vec::new(),
                nlookup: 1,
                dead: false,
                dataless,
            },
        );
        self.index_add_path(ino, root_idx, rel);
        ino
    }

    fn forget_one(&mut self, ino: u64, nlookup: u64, roots: &[ShareRoot]) {
        if ino == ROOT_INODE || roots.iter().any(|r| r.ino == ino) {
            return;
        }
        let remove = if let Some(e) = self.inodes.get_mut(&ino) {
            e.nlookup = e.nlookup.saturating_sub(nlookup);
            e.nlookup == 0 && e.open_fhs.is_empty()
        } else {
            false
        };
        if remove && let Some(e) = self.inodes.remove(&ino) {
            for (ridx, p) in e.paths {
                if self.path_to_ino.get(&(ridx, p.clone())) == Some(&ino) {
                    self.path_to_ino.remove(&(ridx, p.clone()));
                    self.prune_empty_dir_children(ridx, p);
                }
            }
            if let Some(k) = e.host_key
                && self.host_to_ino.get(&k) == Some(&ino)
            {
                self.host_to_ino.remove(&k);
            }
        }
    }

    fn live_entry(&self, nodeid: u64) -> Result<&InodeEntry, i32> {
        let e = self.inodes.get(&nodeid).ok_or(LINUX_ENOENT)?;
        if e.dead {
            return Err(LINUX_ENOENT);
        }
        Ok(e)
    }

    fn any_open_fd_for_node(&self, nodeid: u64, require_writable: bool) -> Option<Arc<OwnedFd>> {
        let e = self.inodes.get(&nodeid)?;
        for &fh in &e.open_fhs {
            if let Some(of) = self.open_files.get(&fh)
                && (!require_writable || of.writable)
            {
                return Some(Arc::clone(&of.fd));
            }
        }
        None
    }

    fn resolve_child(&self, parent: u64, name: &OsStr, roots: &[ShareRoot]) -> Result<(usize, PathBuf), i32> {
        if parent == ROOT_INODE {
            for (idx, r) in roots.iter().enumerate() {
                if r.name.as_bytes() == name.as_bytes() {
                    return Ok((idx, PathBuf::new()));
                }
            }
            return Err(LINUX_ENOENT);
        }
        let p = self.live_entry(parent)?;
        let (root_idx, base) = p.primary_alias().ok_or(LINUX_ENOENT)?;
        let rel = if base.as_os_str().is_empty() {
            PathBuf::from(name)
        } else {
            base.join(name)
        };
        Ok((*root_idx, rel))
    }

    /// Derives `parent_nodeid/leaf` from the parent's CURRENT cached alias while
    /// holding `FsState`, preventing a create/lookup/unlink/readdirplus racing a
    /// parent rename from indexing or removing under the pre-rename path.
    fn current_child_rel(
        &self,
        parent_nodeid: u64,
        fallback_root: usize,
        fallback_rel: PathBuf,
        leaf: &OsStr,
    ) -> (usize, PathBuf) {
        if parent_nodeid != ROOT_INODE
            && let Some(e) = self.inodes.get(&parent_nodeid)
            && !e.dead
            && let Some((ridx, base)) = e.primary_alias()
        {
            let rel = if base.as_os_str().is_empty() {
                PathBuf::from(leaf)
            } else {
                base.join(leaf)
            };
            return (*ridx, rel);
        }
        (fallback_root, fallback_rel)
    }

    /// Resets in-memory FUSE state to `new_epoch`, keeping `next_fh` and
    /// `next_ino` monotonic so pre-reset handles never collide with post-reset
    /// handles. Returns drained file descriptors to drop OUTSIDE all locks.
    fn reset_to_roots(&mut self, new_epoch: u64, roots: &[ShareRoot]) -> Vec<Arc<OwnedFd>> {
        self.epoch = new_epoch;
        let drained: Vec<Arc<OwnedFd>> = std::mem::take(&mut self.open_files).into_values().map(|of| of.fd).collect();
        self.open_dirs.clear();
        self.dir_children.clear();
        let root_inos: HashSet<u64> = roots.iter().map(|r| r.ino).collect();
        self.inodes.retain(|ino, _| root_inos.contains(ino));
        self.host_to_ino.retain(|_, ino| root_inos.contains(ino));
        self.path_to_ino.retain(|_, ino| root_inos.contains(ino));
        for e in self.inodes.values_mut() {
            e.open_fhs.clear();
            e.nlookup = 1;
            e.dead = false;
        }
        drained
    }
}

pub struct VirtioFs {
    tag: [u8; 36],
    roots: Vec<ShareRoot>,
    ro_roots: Vec<(PathBuf, Vec<OsString>)>,
    primary_dev: Option<libc::dev_t>,
    state: RwLock<FsState>,
    closing: AtomicBool,
    max_open_files: usize,
    max_open_dirs: usize,
}

impl VirtioFs {
    pub fn new(share: Share) -> Self {
        let mut tag = [0u8; 36];
        let tb = share.tag.as_bytes();
        let n = tb.len().min(36);
        tag[..n].copy_from_slice(&tb[..n]);

        let mut inodes = HashMap::new();
        let mut host_to_ino = HashMap::new();
        let mut path_to_ino = HashMap::new();
        let mut roots = Vec::with_capacity(share.dirs.len());
        let mut primary_dev = None;
        let mut next_ino = 2u64;
        for (root_idx, d) in share.dirs.into_iter().enumerate() {
            let ino = next_ino;
            next_ino += 1;
            let mut init_mnton: Option<PathBuf> = None;
            let opened = cstr_path(&d.dir).ok().and_then(|cs| {
                let fd = unsafe {
                    libc::open(cs.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC)
                };
                if fd >= 0 {
                    let canonical_dir = fd_canonical_path(fd);
                    let dev = fstat_fd(fd).ok().map(|s| s.st_dev);
                    let mnton = fd_local_nonremovable_apfs_mnton(fd);
                    let direct_apfs = mnton.is_some()
                        && canonical_dir.as_deref().is_some_and(path_eligible_for_direct_root);
                    init_mnton = mnton;
                    Some(OpenedRoot {
                        fd: Arc::new(unsafe { OwnedFd::from_raw_fd(fd) }),
                        canonical_dir,
                        dev,
                        direct_apfs,
                    })
                } else {
                    None
                }
            });
            let st = opened
                .as_ref()
                .and_then(|o| fstat_fd(o.fd.as_raw_fd()).ok())
                .or_else(|| lstat_path(&d.dir).ok());
            if primary_dev.is_none() {
                primary_dev = st.map(|s| s.st_dev);
            }
            let host_key = st.map(|s| (s.st_dev, s.st_ino));
            let dataless = st.is_some_and(|s| (s.st_flags & MAC_SF_DATALESS) != 0);
            if let Some(k) = host_key {
                host_to_ino.insert(k, ino);
            }
            let root_rel = PathBuf::new();
            path_to_ino.insert((root_idx, root_rel.clone()), ino);
            inodes.insert(
                ino,
                InodeEntry {
                    paths: vec![(root_idx, root_rel)],
                    host_key,
                    open_fhs: Vec::new(),
                    nlookup: 1,
                    dead: false,
                    dataless,
                },
            );
            let root_apfs_tag = opened
                .as_ref()
                .and_then(|o| o.direct_apfs.then_some(o.dev).flatten())
                .map_or(0, |d| (1u64 << 63) | u64::from(d as u32));
            let canonical_cell = OnceLock::new();
            let canonical_comps_cell = OnceLock::new();
            if let Some(p) = opened.as_ref().and_then(|o| o.canonical_dir.clone()) {
                let _ = canonical_comps_cell.set(path_components_ascii_lower(&p));
                let _ = canonical_cell.set(p);
            }
            let mnton_cell = OnceLock::new();
            if let Some(m) = init_mnton {
                let _ = mnton_cell.set(m);
            }
            let canonical_root_dir = std::fs::canonicalize(&d.dir).unwrap_or_else(|_| d.dir.clone());
            roots.push(ShareRoot {
                name: d.name,
                dir: canonical_root_dir,
                read_only: d.read_only,
                ino,
                opened: RwLock::new(opened),
                canonical_dir: canonical_cell,
                canonical_comps: canonical_comps_cell,
                root_mnton: mnton_cell,
                apfs_root_dev: AtomicU64::new(root_apfs_tag),
                ns_gen: AtomicU64::new(0),
                mut_gen: Box::new(std::array::from_fn(|_| AtomicU64::new(0))),
                ns_wait: (Mutex::new(()), Condvar::new()),
                rename_mu: Mutex::new(()),
            });
        }

        let ro_roots: Vec<(PathBuf, Vec<OsString>)> = roots
            .iter()
            .filter(|r| r.read_only)
            .map(|r| {
                let comps = r
                    .dir
                    .components()
                    .filter_map(|c| match c {
                        std::path::Component::Normal(s) => Some(s.to_os_string()),
                        _ => None,
                    })
                    .collect();
                (r.dir.clone(), comps)
            })
            .collect();

        Self {
            tag,
            roots,
            ro_roots,
            primary_dev,
            state: RwLock::new(FsState {
                epoch: 0,
                inodes,
                host_to_ino,
                path_to_ino,
                dir_children: HashMap::new(),
                next_ino,
                open_files: HashMap::new(),
                reserved_open_files: 0,
                open_dirs: HashMap::new(),
                next_fh: 1,
            }),
            closing: AtomicBool::new(false),
            max_open_files: DEFAULT_MAX_OPEN_FILES,
            max_open_dirs: DEFAULT_MAX_OPEN_DIRS,
        }
    }

    #[cfg(test)]
    fn with_max_open_files(mut self, max: usize) -> Self {
        self.max_open_files = max;
        self
    }

    #[cfg(test)]
    fn with_max_open_dirs(mut self, max: usize) -> Self {
        self.max_open_dirs = max;
        self
    }

    fn state(&self) -> std::sync::RwLockWriteGuard<'_, FsState> {
        self.state.write().unwrap_or_else(|e| e.into_inner())
    }

    fn state_read(&self) -> std::sync::RwLockReadGuard<'_, FsState> {
        self.state.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Stable guest `st_ino` / `d_ino` derived from host `(st_dev, st_ino)` so
    /// inode numbers stay constant across FUSE FORGET/re-LOOKUP and VM restarts.
    fn guest_ino_raw(&self, st_dev: libc::dev_t, st_ino: u64) -> u64 {
        let raw = if self.primary_dev == Some(st_dev) {
            st_ino
        } else {
            ((st_dev as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)) ^ st_ino
        };
        if raw <= ROOT_INODE {
            raw.wrapping_add(1 << 60)
        } else {
            raw
        }
    }

    fn guest_ino(&self, st: &libc::stat) -> u64 {
        self.guest_ino_raw(st.st_dev, st.st_ino)
    }

    fn opened_root(&self, root_idx: usize) -> Result<(Arc<OwnedFd>, Option<PathBuf>), i32> {
        if self.closing.load(Ordering::Acquire) {
            return Err(LINUX_EIO);
        }
        let r = self.roots.get(root_idx).ok_or(LINUX_ENOENT)?;
        if let Some(o) = r.opened.read().unwrap_or_else(|e| e.into_inner()).as_ref() {
            return Ok((Arc::clone(&o.fd), o.canonical_dir.clone()));
        }
        let cs = cstr_path(&r.dir)?;
        let fd = unsafe {
            libc::open(cs.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC)
        };
        if fd < 0 {
            return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::ENOENT)));
        }
        let canonical_dir = fd_canonical_path(fd);
        let dev = fstat_fd(fd).ok().map(|s| s.st_dev);
        let mnton = fd_local_nonremovable_apfs_mnton(fd);
        let direct_apfs = mnton.is_some() && canonical_dir.as_deref().is_some_and(path_eligible_for_direct_root);
        let opened_fd = Arc::new(unsafe { OwnedFd::from_raw_fd(fd) });
        let mut slot = r.opened.write().unwrap_or_else(|e| e.into_inner());
        if self.closing.load(Ordering::Acquire) {
            // Do not repopulate `r.opened` once VM teardown has begun.
            return Err(LINUX_EIO);
        }
        if let Some(existing) = slot.as_ref() {
            Ok((Arc::clone(&existing.fd), existing.canonical_dir.clone()))
        } else {
            if let Some(ref p) = canonical_dir {
                let _ = r.canonical_comps.set(path_components_ascii_lower(p));
                let _ = r.canonical_dir.set(p.clone());
            }
            if let Some(m) = mnton {
                let _ = r.root_mnton.set(m);
            }
            let tag = if direct_apfs {
                dev.map_or(0, |d| (1u64 << 63) | u64::from(d as u32))
            } else {
                0
            };
            r.apfs_root_dev.store(tag, Ordering::Release);
            *slot = Some(OpenedRoot {
                fd: Arc::clone(&opened_fd),
                canonical_dir: canonical_dir.clone(),
                dev,
                direct_apfs,
            });
            Ok((opened_fd, canonical_dir))
        }
    }

    fn root_fd(&self, root_idx: usize) -> Result<Arc<OwnedFd>, i32> {
        Ok(self.opened_root(root_idx)?.0)
    }

    /// Drains all open file handles and cached root directory fds for bounded
    /// asynchronous `close(2)` during VM teardown without holding any lock.
    pub(super) fn take_fds_for_close(&self) -> Vec<Arc<OwnedFd>> {
        self.closing.store(true, Ordering::Release);
        let mut out = {
            let mut st = self.state();
            st.epoch = st.epoch.wrapping_add(1);
            let drained: Vec<Arc<OwnedFd>> = std::mem::take(&mut st.open_files).into_values().map(|of| of.fd).collect();
            st.open_dirs.clear();
            drained
        };
        for r in &self.roots {
            let mut slot = r.opened.write().unwrap_or_else(|e| e.into_inner());
            r.apfs_root_dev.store(0, Ordering::Release);
            if let Some(o) = slot.take() {
                out.push(o.fd);
            }
        }
        out
    }

    /// Opens a non-root parent directory confined to its share root and verifies
    /// that its `(st_dev, st_ino)` matches `parent_nodeid`'s cached `host_key`
    /// so concurrent renames cannot redirect mutating ops to a replacement dir.
    /// Returns `(root_idx, parent_rel, fd, g0)` where `g0` is sampled under
    /// `FsState` alongside the aliases so callers can detect any rename after
    /// the alias snapshot.
    fn open_parent_verified(
        &self,
        parent_nodeid: u64,
        req_epoch: u64,
    ) -> Result<(usize, PathBuf, Arc<OwnedFd>, u64), i32> {
        self.open_parent_verified_inner(parent_nodeid, req_epoch, true)
    }

    /// Single-attempt variant for callers that already hold `NsGenGuard` on the
    /// target share root(s), so a failed parent open never waits on its own
    /// odd generation counter.
    fn open_parent_verified_nowait(
        &self,
        parent_nodeid: u64,
        req_epoch: u64,
    ) -> Result<(usize, PathBuf, Arc<OwnedFd>, u64), i32> {
        self.open_parent_verified_inner(parent_nodeid, req_epoch, false)
    }

    fn open_parent_verified_inner(
        &self,
        parent_nodeid: u64,
        req_epoch: u64,
        wait_on_rename: bool,
    ) -> Result<(usize, PathBuf, Arc<OwnedFd>, u64), i32> {
        let mut best_err: Option<i32> = None;
        let max_attempts = if wait_on_rename { 16 } else { 1 };
        for _attempt in 0..max_attempts {
            let (aliases, host_key) = {
                let st = self.state_read();
                if st.epoch != req_epoch {
                    return Err(LINUX_ESTALE);
                }
                let e = st.live_entry(parent_nodeid)?;
                let with_gen: Vec<(usize, PathBuf, u64)> = e
                    .paths
                    .iter()
                    .map(|(ridx, rel)| (*ridx, rel.clone(), self.roots[*ridx].ns_gen.load(Ordering::Acquire)))
                    .collect();
                (with_gen, e.host_key)
            };
            if aliases.is_empty() {
                return Err(LINUX_ENOENT);
            }
            let mut changed_root: Option<usize> = None;
            for (root_idx, rel, g0) in aliases {
                match self.open_dir_confined(root_idx, &rel) {
                    Ok(pfd) => {
                        let st = match fstat_fd(pfd.as_raw_fd()) {
                            Ok(s) => s,
                            Err(e) => {
                                best_err.get_or_insert(e);
                                continue;
                            }
                        };
                        if host_key.is_none_or(|k| (st.st_dev, st.st_ino) == k) {
                            return Ok((root_idx, rel, pfd, g0));
                        }
                        if wait_on_rename
                            && (self.roots[root_idx].ns_gen.load(Ordering::Acquire) != g0 || (g0 & 1) != 0)
                        {
                            changed_root = Some(root_idx);
                        }
                        best_err.get_or_insert(LINUX_ENOENT);
                    }
                    Err(e) => {
                        if wait_on_rename
                            && (self.roots[root_idx].ns_gen.load(Ordering::Acquire) != g0 || (g0 & 1) != 0)
                        {
                            changed_root = Some(root_idx);
                        }
                        if best_err.is_none() || (best_err == Some(LINUX_ENOENT) && e != LINUX_ENOENT) {
                            best_err = Some(e);
                        }
                    }
                }
            }
            let Some(ridx) = changed_root else {
                break;
            };
            self.roots[ridx].wait_ns_even(Duration::from_millis(50));
        }
        Err(best_err.unwrap_or(LINUX_ENOENT))
    }

    /// Opens `rel_dir` under `roots[root_idx]` for traversal (`*at` syscalls)
    /// without following any symlink in any component inside the share. Uses
    /// `O_SEARCH` so search-only (`0311`/`0111`) directories remain traversable.
    fn open_dir_confined(&self, root_idx: usize, rel_dir: &Path) -> Result<Arc<OwnedFd>, i32> {
        let rfd = self.root_fd(root_idx)?;
        if rel_dir.as_os_str().is_empty() {
            return Ok(rfd);
        }
        let cs = cstr_path(rel_dir)?;
        let fd = unsafe {
            libc::openat(
                rfd.as_raw_fd(),
                cs.as_ptr(),
                MAC_O_SEARCH | MAC_O_NOFOLLOW_ANY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::ENOENT)));
        }
        Ok(Arc::new(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    /// Opens `rel_dir` readable (`O_RDONLY | O_DIRECTORY | O_NOFOLLOW_ANY`) for
    /// directory listing (`fdopendir`) and `fsync`.
    fn open_dir_readable_confined(&self, root_idx: usize, rel_dir: &Path) -> Result<Arc<OwnedFd>, i32> {
        let rfd = self.root_fd(root_idx)?;
        if rel_dir.as_os_str().is_empty() {
            return Ok(rfd);
        }
        let cs = cstr_path(rel_dir)?;
        let fd = unsafe {
            libc::openat(
                rfd.as_raw_fd(),
                cs.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | MAC_O_NOFOLLOW_ANY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::ENOENT)));
        }
        Ok(Arc::new(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    /// `lstat` confined to `roots[root_idx]`: refuses symlinks in any parent
    /// component inside the share while inspecting the leaf itself without following it.
    fn lstat_confined(&self, root_idx: usize, rel: &Path) -> Result<libc::stat, i32> {
        let rfd = self.root_fd(root_idx)?;
        if rel.as_os_str().is_empty() {
            return fstat_fd(rfd.as_raw_fd());
        }
        let (parent, leaf) = split_parent_leaf(rel).ok_or(LINUX_EINVAL)?;
        let pfd = self.open_dir_confined(root_idx, parent)?;
        let leaf_cs = CString::new(leaf.as_bytes()).map_err(|_| LINUX_EINVAL)?;
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstatat(pfd.as_raw_fd(), leaf_cs.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
            return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
        }
        Ok(st)
    }

    /// Finds the first live alias of `nodeid` whose confined `lstat` matches
    /// `host_key` (if known), retrying across concurrent renames. Prevents stale
    /// or replaced aliases from hijacking `READLINK`, `LINK`, `ACCESS`, `SETATTR`,
    /// `XATTR`, or `STATFS`.
    fn resolve_verified_alias(&self, nodeid: u64, req_epoch: u64) -> Result<(usize, PathBuf, libc::stat), i32> {
        let mut best_err: Option<i32> = None;
        for _attempt in 0..16 {
            let (aliases, host_key) = {
                let st = self.state_read();
                if st.epoch != req_epoch {
                    return Err(LINUX_ESTALE);
                }
                let e = st.live_entry(nodeid)?;
                let with_gen: Vec<(usize, PathBuf, u64)> = e
                    .paths
                    .iter()
                    .map(|(ridx, rel)| (*ridx, rel.clone(), self.roots[*ridx].ns_gen.load(Ordering::Acquire)))
                    .collect();
                (with_gen, e.host_key)
            };
            if aliases.is_empty() {
                return Err(LINUX_ENOENT);
            }
            let mut changed_root: Option<usize> = None;
            for (ridx, rel, g0) in aliases {
                match self.lstat_confined(ridx, &rel) {
                    Ok(st) => {
                        if host_key.is_none_or(|k| (st.st_dev, st.st_ino) == k) {
                            return Ok((ridx, rel, st));
                        }
                        if self.roots[ridx].ns_gen.load(Ordering::Acquire) != g0 || (g0 & 1) != 0 {
                            changed_root = Some(ridx);
                        }
                        if best_err.is_none() {
                            best_err = Some(LINUX_ENOENT);
                        }
                    }
                    Err(e) => {
                        if self.roots[ridx].ns_gen.load(Ordering::Acquire) != g0 || (g0 & 1) != 0 {
                            changed_root = Some(ridx);
                        }
                        if best_err.is_none() || (best_err == Some(LINUX_ENOENT) && e != LINUX_ENOENT) {
                            best_err = Some(e);
                        }
                    }
                }
            }
            let Some(ridx) = changed_root else {
                break;
            };
            self.roots[ridx].wait_ns_even(Duration::from_millis(50));
        }
        Err(best_err.unwrap_or(LINUX_ENOENT))
    }

    /// Opens a live cached node without following any symlink inside the share,
    /// without blocking on or waking host FIFO writers, verifying `(st_dev, st_ino)`
    /// matches `host_key` BEFORE applying `O_TRUNC`, and retrying across renames.
    fn open_node_verified(
        &self,
        nodeid: u64,
        mflags: libc::c_int,
        allow_symlink: bool,
        req_epoch: u64,
    ) -> Result<(OwnedFd, libc::stat), i32> {
        let want_trunc = (mflags & libc::O_TRUNC) != 0;
        let extra = if allow_symlink { MAC_O_SYMLINK } else { 0 };
        // Strip `O_NOFOLLOW`: Darwin rejects `O_NOFOLLOW | O_NOFOLLOW_ANY` with
        // EINVAL, while `O_NOFOLLOW_ANY` already rejects symlinks in every
        // component (including the leaf when `allow_symlink` is false).
        let open_flags = (mflags & !(libc::O_CREAT | libc::O_TRUNC | libc::O_NOFOLLOW))
            | MAC_O_NOFOLLOW_ANY
            | libc::O_NONBLOCK
            | libc::O_CLOEXEC
            | extra;
        // For metadata/xattr callers (`allow_symlink == true`), refuse opening
        // FIFOs and sockets with `EOPNOTSUPP` so callers fall back to confined
        // path syscalls without waking a host FIFO writer. For regular opens,
        // refuse with `ENXIO`.
        let special_err = if allow_symlink { LINUX_EOPNOTSUPP } else { LINUX_ENXIO };
        let mut best_err: Option<i32> = None;
        let record_err = |best: &mut Option<i32>, e: i32| {
            if best.is_none() || (*best == Some(LINUX_ENOENT) && e != LINUX_ENOENT) {
                *best = Some(e);
            }
        };
        for _attempt in 0..16 {
            let (aliases, host_key) = {
                let st = self.state_read();
                if st.epoch != req_epoch {
                    return Err(LINUX_ESTALE);
                }
                let e = st.live_entry(nodeid)?;
                let with_gen: Vec<(usize, PathBuf, u64)> = e
                    .paths
                    .iter()
                    .map(|(ridx, rel)| (*ridx, rel.clone(), self.roots[*ridx].ns_gen.load(Ordering::Acquire)))
                    .collect();
                (with_gen, e.host_key)
            };
            if aliases.is_empty() {
                return Err(LINUX_ENOENT);
            }
            let mut changed_root: Option<usize> = None;
            for (root_idx, rel, g0) in aliases {
                // Fail closed if the confined pre-open `fstatat` fails or sees
                // a mismatched inode, so we never fall through to `openat` on
                // an unverified path that could be a FIFO. Reuse the confined
                // parent dir fd for `openat` to avoid a second full path walk.
                let (open_dir_fd, leaf_cs, pre_st) = if rel.as_os_str().is_empty() {
                    let rfd = match self.root_fd(root_idx) {
                        Ok(fd) => fd,
                        Err(e) => {
                            record_err(&mut best_err, e);
                            continue;
                        }
                    };
                    let pre_st = match fstat_fd(rfd.as_raw_fd()) {
                        Ok(s) => s,
                        Err(e) => {
                            if self.roots[root_idx].ns_gen.load(Ordering::Acquire) != g0 || (g0 & 1) != 0 {
                                changed_root = Some(root_idx);
                            }
                            record_err(&mut best_err, e);
                            continue;
                        }
                    };
                    (rfd, CString::new(".").unwrap(), pre_st)
                } else {
                    let (parent, leaf) = split_parent_leaf(&rel).ok_or(LINUX_EINVAL)?;
                    let pfd = match self.open_dir_confined(root_idx, parent) {
                        Ok(fd) => fd,
                        Err(e) => {
                            if self.roots[root_idx].ns_gen.load(Ordering::Acquire) != g0 || (g0 & 1) != 0 {
                                changed_root = Some(root_idx);
                            }
                            record_err(&mut best_err, e);
                            continue;
                        }
                    };
                    let leaf_cs = CString::new(leaf.as_bytes()).map_err(|_| LINUX_EINVAL)?;
                    let mut pre_st: libc::stat = unsafe { std::mem::zeroed() };
                    if unsafe {
                        libc::fstatat(pfd.as_raw_fd(), leaf_cs.as_ptr(), &mut pre_st, libc::AT_SYMLINK_NOFOLLOW)
                    } != 0
                    {
                        let e = macos_to_linux_errno(
                            io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO),
                        );
                        if self.roots[root_idx].ns_gen.load(Ordering::Acquire) != g0 || (g0 & 1) != 0 {
                            changed_root = Some(root_idx);
                        }
                        record_err(&mut best_err, e);
                        continue;
                    }
                    (pfd, leaf_cs, pre_st)
                };
                if let Some(k) = host_key
                    && (pre_st.st_dev, pre_st.st_ino) != k
                {
                    if self.roots[root_idx].ns_gen.load(Ordering::Acquire) != g0 || (g0 & 1) != 0 {
                        changed_root = Some(root_idx);
                    }
                    record_err(&mut best_err, LINUX_ENOENT);
                    continue;
                }
                let pre_type = pre_st.st_mode & libc::S_IFMT;
                if pre_type == libc::S_IFIFO || pre_type == libc::S_IFSOCK {
                    record_err(&mut best_err, special_err);
                    continue;
                }
                let fd = unsafe { libc::openat(open_dir_fd.as_raw_fd(), leaf_cs.as_ptr(), open_flags) };
                if fd < 0 {
                    if self.roots[root_idx].ns_gen.load(Ordering::Acquire) != g0 || (g0 & 1) != 0 {
                        changed_root = Some(root_idx);
                    }
                    record_err(
                        &mut best_err,
                        macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)),
                    );
                    continue;
                }
                let owned = unsafe { OwnedFd::from_raw_fd(fd) };
                let mut st = match fstat_fd(owned.as_raw_fd()) {
                    Ok(s) => s,
                    Err(e) => {
                        record_err(&mut best_err, e);
                        continue;
                    }
                };
                if let Some(k) = host_key
                    && (st.st_dev, st.st_ino) != k
                {
                    if self.roots[root_idx].ns_gen.load(Ordering::Acquire) != g0 || (g0 & 1) != 0 {
                        changed_root = Some(root_idx);
                    }
                    record_err(&mut best_err, LINUX_ENOENT);
                    continue;
                }
                let ftype = st.st_mode & libc::S_IFMT;
                if ftype == libc::S_IFIFO || ftype == libc::S_IFSOCK {
                    record_err(&mut best_err, special_err);
                    continue;
                }
                if want_trunc {
                    if unsafe { libc::ftruncate(owned.as_raw_fd(), 0) } != 0 {
                        return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                    }
                    if let Ok(after) = fstat_fd(owned.as_raw_fd()) {
                        st = after;
                        let mut guard = self.state();
                        if guard.epoch == req_epoch {
                            guard.refresh_host_key(nodeid, &st);
                        }
                    }
                }
                return Ok((owned, st));
            }
            let Some(ridx) = changed_root else {
                break;
            };
            self.roots[ridx].wait_ns_even(Duration::from_millis(50));
        }
        Err(best_err.unwrap_or(LINUX_ENOENT))
    }

    fn xattr_target(&self, nodeid: u64, req_epoch: u64) -> Result<XattrTarget, i32> {
        let open_fd = {
            let st = self.state();
            if st.epoch != req_epoch {
                return Err(LINUX_ESTALE);
            }
            st.any_open_fd_for_node(nodeid, false)
        };
        if let Some(fd) = open_fd {
            return Ok(XattrTarget::Fd(fd));
        }
        match self.open_node_verified(nodeid, libc::O_RDONLY, true, req_epoch) {
            Ok((fd, _st)) => Ok(XattrTarget::Fd(Arc::new(fd))),
            Err(e) if e == LINUX_EACCES || e == LINUX_EOPNOTSUPP => {
                let (root_idx, rel, _st) = self.resolve_verified_alias(nodeid, req_epoch)?;
                let (_rfd, canon) = self.opened_root(root_idx)?;
                // Fail closed if we cannot obtain a symlink-free canonical root
                // path via F_GETPATH, so XATTR_NOFOLLOW_ANY always enforces
                // kernel-side parent confinement without TOCTOU.
                let cdir = canon.ok_or(LINUX_EACCES)?;
                let full = if rel.as_os_str().is_empty() { cdir } else { cdir.join(&rel) };
                Ok(XattrTarget::ConfinedPath(full, libc::XATTR_NOFOLLOW | MAC_XATTR_NOFOLLOW_ANY))
            }
            Err(e) => Err(e),
        }
    }

    /// Opens a non-root directory readable (`O_RDONLY | O_DIRECTORY | O_NOFOLLOW_ANY`)
    /// and verifies its `(st_dev, st_ino)` matches `nodeid`'s cached `host_key`,
    /// retrying across concurrent renames.
    fn open_dir_readable_verified(
        &self,
        nodeid: u64,
        req_epoch: u64,
    ) -> Result<(usize, PathBuf, Arc<OwnedFd>, libc::stat), i32> {
        let mut best_err: Option<i32> = None;
        for _attempt in 0..16 {
            let (aliases, host_key) = {
                let st = self.state_read();
                if st.epoch != req_epoch {
                    return Err(LINUX_ESTALE);
                }
                let e = st.live_entry(nodeid)?;
                let with_gen: Vec<(usize, PathBuf, u64)> = e
                    .paths
                    .iter()
                    .map(|(ridx, rel)| (*ridx, rel.clone(), self.roots[*ridx].ns_gen.load(Ordering::Acquire)))
                    .collect();
                (with_gen, e.host_key)
            };
            if aliases.is_empty() {
                return Err(LINUX_ENOENT);
            }
            let mut changed_root: Option<usize> = None;
            for (root_idx, rel, g0) in aliases {
                match self.open_dir_readable_confined(root_idx, &rel) {
                    Ok(dfd) => {
                        let st = match fstat_fd(dfd.as_raw_fd()) {
                            Ok(s) => s,
                            Err(e) => {
                                best_err.get_or_insert(e);
                                continue;
                            }
                        };
                        if host_key.is_none_or(|k| (st.st_dev, st.st_ino) == k) {
                            return Ok((root_idx, rel, dfd, st));
                        }
                        if self.roots[root_idx].ns_gen.load(Ordering::Acquire) != g0 || (g0 & 1) != 0 {
                            changed_root = Some(root_idx);
                        }
                        best_err.get_or_insert(LINUX_ENOENT);
                    }
                    Err(e) => {
                        if self.roots[root_idx].ns_gen.load(Ordering::Acquire) != g0 || (g0 & 1) != 0 {
                            changed_root = Some(root_idx);
                        }
                        if best_err.is_none() || (best_err == Some(LINUX_ENOENT) && e != LINUX_ENOENT) {
                            best_err = Some(e);
                        }
                    }
                }
            }
            let Some(ridx) = changed_root else {
                break;
            };
            self.roots[ridx].wait_ns_even(Duration::from_millis(50));
        }
        Err(best_err.unwrap_or(LINUX_ENOENT))
    }

    fn push_entry_via_fstatat(
        &self,
        dfd: libc::c_int,
        root_idx: usize,
        dir_rel: &Path,
        name_bytes: Vec<u8>,
        entries: &mut Vec<DirEntrySnap>,
    ) -> Result<(), i32> {
        let Ok(leaf_cs) = CString::new(name_bytes.as_slice()) else {
            return Ok(());
        };
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstatat(dfd, leaf_cs.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } == 0 {
            let fname = OsStr::from_bytes(&name_bytes);
            let child_rel = if dir_rel.as_os_str().is_empty() {
                PathBuf::from(fname)
            } else {
                dir_rel.join(fname)
            };
            entries.push(DirEntrySnap {
                name: name_bytes,
                ino: self.guest_ino(&st),
                dtype: dtype_from_mode(u32::from(st.st_mode)),
                rel: Some((root_idx, child_rel)),
                stat: Some(st),
            });
            Ok(())
        } else {
            let err = io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
            if err == libc::ENOENT {
                Ok(())
            } else {
                Err(macos_to_linux_errno(err))
            }
        }
    }

    /// Enumerates an APFS directory using macOS `getattrlistbulk(2)`, avoiding
    /// per-entry `fstatat(2)` syscalls. Returns `Ok(true)` when enumeration
    /// completed, `Ok(false)` when the caller should fall back to `fdopendir` +
    /// `readdir` + `fstatat`, or `Err(linux_errno)`.
    fn snapshot_dir_bulk(
        &self,
        list_fd: libc::c_int,
        root_idx: usize,
        dir_rel: &Path,
        plus: bool,
        direct: bool,
        entries: &mut Vec<DirEntrySnap>,
    ) -> Result<bool, i32> {
        let mut al = if plus {
            MacAttrList {
                bitmapcount: ATTR_BIT_MAP_COUNT,
                reserved: 0,
                commonattr: ATTR_CMN_RETURNED_ATTRS
                    | ATTR_CMN_ERROR
                    | ATTR_CMN_NAME
                    | ATTR_CMN_DEVID
                    | ATTR_CMN_OBJTYPE
                    | ATTR_CMN_MODTIME
                    | ATTR_CMN_CHGTIME
                    | ATTR_CMN_ACCTIME
                    | ATTR_CMN_ACCESSMASK
                    | ATTR_CMN_FLAGS
                    | ATTR_CMN_FILEID,
                volattr: 0,
                dirattr: ATTR_DIR_ENTRYCOUNT
                    | ATTR_DIR_MOUNTSTATUS
                    | ATTR_DIR_ALLOCSIZE
                    | ATTR_DIR_IOBLOCKSIZE
                    | ATTR_DIR_DATALENGTH,
                fileattr: ATTR_FILE_LINKCOUNT
                    | ATTR_FILE_ALLOCSIZE
                    | ATTR_FILE_IOBLOCKSIZE
                    | ATTR_FILE_DEVTYPE
                    | ATTR_FILE_DATALENGTH,
                forkattr: 0,
            }
        } else {
            MacAttrList {
                bitmapcount: ATTR_BIT_MAP_COUNT,
                reserved: 0,
                commonattr: ATTR_CMN_RETURNED_ATTRS
                    | ATTR_CMN_ERROR
                    | ATTR_CMN_NAME
                    | ATTR_CMN_DEVID
                    | ATTR_CMN_OBJTYPE
                    | ATTR_CMN_FLAGS
                    | ATTR_CMN_FILEID,
                volattr: 0,
                dirattr: ATTR_DIR_MOUNTSTATUS,
                fileattr: 0,
                forkattr: 0,
            }
        };

        let initial_entries = entries.len();
        let mut batches = 0usize;

        BULK_READDIR_BUF.with(|cell| {
            let mut raw_buf = cell.borrow_mut();
            loop {
                let count = unsafe {
                    getattrlistbulk(
                        list_fd,
                        &mut al,
                        raw_buf.as_mut_ptr().cast(),
                        BULK_READDIR_BUF_BYTES,
                        0,
                    )
                };
                if count < 0 {
                    let err = io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
                    if err == libc::EINTR {
                        continue;
                    }
                    if err == libc::ERANGE
                        || (entries.len() == initial_entries
                            && matches!(err, libc::ENOTSUP | libc::EOPNOTSUPP | libc::EINVAL | libc::ENOSYS))
                    {
                        entries.truncate(initial_entries);
                        return Ok(false);
                    }
                    return Err(macos_to_linux_errno(err));
                }
                if count == 0 {
                    return Ok(true);
                }
                // On the synchronous HVC direct path, allow only small
                // directories that fit in a single 64 KiB `getattrlistbulk(2)`
                // buffer; larger directories decline cleanly to the async pool.
                if direct && batches >= 1 {
                    entries.truncate(initial_entries);
                    return Err(DIRECT_DECLINE_ERR);
                }
                batches += 1;

                // SAFETY: `raw_buf` is initialized with `BULK_READDIR_BUF_BYTES` bytes.
                let buf: &[u8] =
                    unsafe { std::slice::from_raw_parts(raw_buf.as_ptr().cast(), BULK_READDIR_BUF_BYTES) };
                let mut pos = 0usize;
                for _ in 0..count {
                    let entry_start = pos;
                    let Some(entry_len) = read_ne_u32(buf, &mut pos, buf.len()).map(|v| v as usize) else {
                        entries.truncate(initial_entries);
                        return Ok(false);
                    };
                    if entry_len < 24 || entry_start.checked_add(entry_len).is_none_or(|e| e > buf.len()) {
                        entries.truncate(initial_entries);
                        return Ok(false);
                    }
                    let entry_end = entry_start + entry_len;

                    let (Some(ret_cmn), Some(ret_vol), Some(ret_dir), Some(ret_file), Some(ret_fork)) = (
                        read_ne_u32(buf, &mut pos, entry_end),
                        read_ne_u32(buf, &mut pos, entry_end),
                        read_ne_u32(buf, &mut pos, entry_end),
                        read_ne_u32(buf, &mut pos, entry_end),
                        read_ne_u32(buf, &mut pos, entry_end),
                    ) else {
                        entries.truncate(initial_entries);
                        return Ok(false);
                    };

                    // Reject missing ATTR_CMN_RETURNED_ATTRS or unexpected attribute bits
                    // so cursor offsets stay exact.
                    if (ret_cmn & ATTR_CMN_RETURNED_ATTRS) == 0
                        || (ret_cmn & !al.commonattr) != 0
                        || ret_vol != 0
                        || (ret_dir & !al.dirattr) != 0
                        || (ret_file & !al.fileattr) != 0
                        || ret_fork != 0
                    {
                        entries.truncate(initial_entries);
                        return Ok(false);
                    }

                    // Per getattrlistbulk(2), ATTR_CMN_ERROR immediately follows ATTR_CMN_RETURNED_ATTRS.
                    let entry_err = if (ret_cmn & ATTR_CMN_ERROR) != 0 {
                        let Some(v) = read_ne_u32(buf, &mut pos, entry_end) else {
                            entries.truncate(initial_entries);
                            return Ok(false);
                        };
                        v
                    } else {
                        0
                    };

                    let name_bytes = if (ret_cmn & ATTR_CMN_NAME) != 0 {
                        let name_ref_pos = pos;
                        let (Some(data_off), Some(data_len)) =
                            (read_ne_i32(buf, &mut pos, entry_end), read_ne_u32(buf, &mut pos, entry_end))
                        else {
                            entries.truncate(initial_entries);
                            return Ok(false);
                        };
                        if data_off < 0 {
                            entries.truncate(initial_entries);
                            return Ok(false);
                        }
                        let Some(name_start) = name_ref_pos.checked_add(data_off as usize) else {
                            entries.truncate(initial_entries);
                            return Ok(false);
                        };
                        let Some(name_end) = name_start.checked_add(data_len as usize) else {
                            entries.truncate(initial_entries);
                            return Ok(false);
                        };
                        if name_end > entry_end {
                            entries.truncate(initial_entries);
                            return Ok(false);
                        }
                        let raw = &buf[name_start..name_end];
                        let trimmed = match raw.iter().position(|&b| b == 0) {
                            Some(nul) => &raw[..nul],
                            None => raw,
                        };
                        Some(trimmed.to_vec())
                    } else {
                        None
                    };

                    let dev_id = if (ret_cmn & ATTR_CMN_DEVID) != 0 {
                        let Some(v) = read_ne_i32(buf, &mut pos, entry_end) else {
                            entries.truncate(initial_entries);
                            return Ok(false);
                        };
                        Some(v as libc::dev_t)
                    } else {
                        None
                    };

                    let obj_type = if (ret_cmn & ATTR_CMN_OBJTYPE) != 0 {
                        let Some(v) = read_ne_u32(buf, &mut pos, entry_end) else {
                            entries.truncate(initial_entries);
                            return Ok(false);
                        };
                        Some(v)
                    } else {
                        None
                    };

                    let mod_time = if (ret_cmn & ATTR_CMN_MODTIME) != 0 {
                        let Some(ts) = read_timespec(buf, &mut pos, entry_end) else {
                            entries.truncate(initial_entries);
                            return Ok(false);
                        };
                        Some(ts)
                    } else {
                        None
                    };

                    let chg_time = if (ret_cmn & ATTR_CMN_CHGTIME) != 0 {
                        let Some(ts) = read_timespec(buf, &mut pos, entry_end) else {
                            entries.truncate(initial_entries);
                            return Ok(false);
                        };
                        Some(ts)
                    } else {
                        None
                    };

                    let acc_time = if (ret_cmn & ATTR_CMN_ACCTIME) != 0 {
                        let Some(ts) = read_timespec(buf, &mut pos, entry_end) else {
                            entries.truncate(initial_entries);
                            return Ok(false);
                        };
                        Some(ts)
                    } else {
                        None
                    };

                    let access_mask = if (ret_cmn & ATTR_CMN_ACCESSMASK) != 0 {
                        let Some(v) = read_ne_u32(buf, &mut pos, entry_end) else {
                            entries.truncate(initial_entries);
                            return Ok(false);
                        };
                        Some(v)
                    } else {
                        None
                    };

                    let flags = if (ret_cmn & ATTR_CMN_FLAGS) != 0 {
                        let Some(v) = read_ne_u32(buf, &mut pos, entry_end) else {
                            entries.truncate(initial_entries);
                            return Ok(false);
                        };
                        Some(v)
                    } else {
                        None
                    };

                    let file_id = if (ret_cmn & ATTR_CMN_FILEID) != 0 {
                        let Some(v) = read_ne_u64(buf, &mut pos, entry_end) else {
                            entries.truncate(initial_entries);
                            return Ok(false);
                        };
                        Some(v)
                    } else {
                        None
                    };

                    let dir_entrycount = if (ret_dir & ATTR_DIR_ENTRYCOUNT) != 0 {
                        let Some(v) = read_ne_u32(buf, &mut pos, entry_end) else {
                            entries.truncate(initial_entries);
                            return Ok(false);
                        };
                        Some(v)
                    } else {
                        None
                    };

                    let dir_mountstatus = if (ret_dir & ATTR_DIR_MOUNTSTATUS) != 0 {
                        let Some(v) = read_ne_u32(buf, &mut pos, entry_end) else {
                            entries.truncate(initial_entries);
                            return Ok(false);
                        };
                        v
                    } else {
                        0
                    };

                    let dir_allocsize = if (ret_dir & ATTR_DIR_ALLOCSIZE) != 0 {
                        let Some(v) = read_ne_i64(buf, &mut pos, entry_end) else {
                            entries.truncate(initial_entries);
                            return Ok(false);
                        };
                        Some(v)
                    } else {
                        None
                    };

                    let dir_ioblk = if (ret_dir & ATTR_DIR_IOBLOCKSIZE) != 0 {
                        let Some(v) = read_ne_u32(buf, &mut pos, entry_end) else {
                            entries.truncate(initial_entries);
                            return Ok(false);
                        };
                        Some(v)
                    } else {
                        None
                    };

                    let dir_datalen = if (ret_dir & ATTR_DIR_DATALENGTH) != 0 {
                        let Some(v) = read_ne_i64(buf, &mut pos, entry_end) else {
                            entries.truncate(initial_entries);
                            return Ok(false);
                        };
                        Some(v)
                    } else {
                        None
                    };

                    let file_linkcount = if (ret_file & ATTR_FILE_LINKCOUNT) != 0 {
                        let Some(v) = read_ne_u32(buf, &mut pos, entry_end) else {
                            entries.truncate(initial_entries);
                            return Ok(false);
                        };
                        Some(v)
                    } else {
                        None
                    };

                    let file_allocsize = if (ret_file & ATTR_FILE_ALLOCSIZE) != 0 {
                        let Some(v) = read_ne_i64(buf, &mut pos, entry_end) else {
                            entries.truncate(initial_entries);
                            return Ok(false);
                        };
                        Some(v)
                    } else {
                        None
                    };

                    let file_ioblk = if (ret_file & ATTR_FILE_IOBLOCKSIZE) != 0 {
                        let Some(v) = read_ne_u32(buf, &mut pos, entry_end) else {
                            entries.truncate(initial_entries);
                            return Ok(false);
                        };
                        Some(v)
                    } else {
                        None
                    };

                    let file_devtype = if (ret_file & ATTR_FILE_DEVTYPE) != 0 {
                        let Some(v) = read_ne_u32(buf, &mut pos, entry_end) else {
                            entries.truncate(initial_entries);
                            return Ok(false);
                        };
                        Some(v)
                    } else {
                        None
                    };

                    let file_datalen = if (ret_file & ATTR_FILE_DATALENGTH) != 0 {
                        let Some(v) = read_ne_i64(buf, &mut pos, entry_end) else {
                            entries.truncate(initial_entries);
                            return Ok(false);
                        };
                        Some(v)
                    } else {
                        None
                    };

                    pos = entry_end;

                    let Some(name_bytes) = name_bytes else {
                        entries.truncate(initial_entries);
                        return Ok(false);
                    };
                    if name_bytes.is_empty() || name_bytes == b"." || name_bytes == b".." {
                        continue;
                    }

                    // Submounts and firmlinks report underlying/firmlink attributes in
                    // getattrlistbulk(2); always inspect them with fstatat(2).
                    let is_special_dir = dir_mountstatus != 0
                        || flags.is_some_and(|f| (f & MAC_SF_FIRMLINK) != 0);
                    let is_msdos_empty = file_id == Some(MSDOSFS_FILENO_EMPTY);

                    if entry_err != 0 || is_special_dir || is_msdos_empty {
                        if direct {
                            entries.truncate(initial_entries);
                            return Err(DIRECT_DECLINE_ERR);
                        }
                        self.push_entry_via_fstatat(list_fd, root_idx, dir_rel, name_bytes, entries)?;
                        continue;
                    }

                    if !plus {
                        if let (Some(dev), Some(fid), Some(otype)) = (dev_id, file_id, obj_type)
                            && let Some(dtype) = dtype_from_vtype(otype)
                        {
                            let fname = OsStr::from_bytes(&name_bytes);
                            let child_rel = if dir_rel.as_os_str().is_empty() {
                                PathBuf::from(fname)
                            } else {
                                dir_rel.join(fname)
                            };
                            entries.push(DirEntrySnap {
                                name: name_bytes,
                                ino: self.guest_ino_raw(dev, fid),
                                dtype,
                                rel: Some((root_idx, child_rel)),
                                stat: None,
                            });
                        } else if direct {
                            entries.truncate(initial_entries);
                            return Err(DIRECT_DECLINE_ERR);
                        } else {
                            self.push_entry_via_fstatat(list_fd, root_idx, dir_rel, name_bytes, entries)?;
                        }
                        continue;
                    }

                    // READDIRPLUS on APFS: synthesize a `libc::stat` matching `fstatat(2)`
                    // or fall back per-entry when any required field is missing or special.
                    let built_stat: Option<libc::stat> = (|| {
                        let dev = dev_id?;
                        let fid = file_id?;
                        let otype = obj_type?;
                        let ifmt = s_ifmt_from_vtype(otype)?;
                        let mt = mod_time?;
                        let ct = chg_time?;
                        let at = acc_time?;
                        let acc = access_mask?;

                        let (nlink, size, blocks, blksize, rdev) = if otype == VTYPE_DIR {
                            let ec = dir_entrycount?;
                            let nl = ec.checked_add(2)?;
                            if nl > u32::from(libc::nlink_t::MAX) {
                                return None;
                            }
                            let sz = dir_datalen?;
                            let alloc = dir_allocsize?;
                            if sz < 0 || alloc < 0 {
                                return None;
                            }
                            let blk = dir_ioblk? as libc::blksize_t;
                            (
                                nl as libc::nlink_t,
                                sz as libc::off_t,
                                (alloc as u64).div_ceil(512) as libc::blkcnt_t,
                                blk,
                                0 as libc::dev_t,
                            )
                        } else {
                            let nl = file_linkcount?;
                            if nl > u32::from(libc::nlink_t::MAX) {
                                return None;
                            }
                            let dlen = file_datalen?;
                            let alloc = file_allocsize?;
                            if dlen < 0 || alloc < 0 {
                                return None;
                            }
                            let blk = file_ioblk? as libc::blksize_t;
                            let rd = file_devtype.unwrap_or(0) as libc::dev_t;
                            (
                                nl as libc::nlink_t,
                                dlen as libc::off_t,
                                (alloc as u64).div_ceil(512) as libc::blkcnt_t,
                                blk,
                                rd,
                            )
                        };

                        let mut st: libc::stat = unsafe { std::mem::zeroed() };
                        st.st_dev = dev;
                        st.st_ino = fid;
                        st.st_mode = ifmt | ((acc & 0o7777) as libc::mode_t);
                        st.st_nlink = nlink;
                        st.st_rdev = rdev;
                        st.st_size = size;
                        st.st_blocks = blocks;
                        st.st_blksize = blksize;
                        st.st_atime = at.tv_sec;
                        st.st_atime_nsec = at.tv_nsec;
                        st.st_mtime = mt.tv_sec;
                        st.st_mtime_nsec = mt.tv_nsec;
                        st.st_ctime = ct.tv_sec;
                        st.st_ctime_nsec = ct.tv_nsec;
                        Some(st)
                    })();

                    if let Some(st) = built_stat {
                        let fname = OsStr::from_bytes(&name_bytes);
                        let child_rel = if dir_rel.as_os_str().is_empty() {
                            PathBuf::from(fname)
                        } else {
                            dir_rel.join(fname)
                        };
                        entries.push(DirEntrySnap {
                            name: name_bytes,
                            ino: self.guest_ino(&st),
                            dtype: dtype_from_mode(u32::from(st.st_mode)),
                            rel: Some((root_idx, child_rel)),
                            stat: Some(st),
                        });
                    } else if direct {
                        entries.truncate(initial_entries);
                        return Err(DIRECT_DECLINE_ERR);
                    } else {
                        self.push_entry_via_fstatat(list_fd, root_idx, dir_rel, name_bytes, entries)?;
                    }
                }
            }
        })
    }

    fn snapshot_dir_readdir_fallback(
        &self,
        dfd: libc::c_int,
        root_idx: usize,
        dir_rel: &Path,
        entries: &mut Vec<DirEntrySnap>,
    ) -> Result<(), i32> {
        let list_fd = unsafe {
            libc::openat(
                dfd,
                c".".as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if list_fd < 0 {
            return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
        }
        let dirp = unsafe { libc::fdopendir(list_fd) };
        if dirp.is_null() {
            let err = io::Error::last_os_error().raw_os_error().unwrap_or(libc::ENOTDIR);
            unsafe { libc::close(list_fd) };
            return Err(macos_to_linux_errno(err));
        }
        loop {
            unsafe { *libc::__error() = 0 };
            let dent = unsafe { libc::readdir(dirp) };
            if dent.is_null() {
                let err = unsafe { *libc::__error() };
                if err != 0 {
                    unsafe { libc::closedir(dirp) };
                    return Err(macos_to_linux_errno(err));
                }
                break;
            }
            let name_bytes = unsafe {
                let d = &*dent;
                let len = (d.d_namlen as usize).min(d.d_name.len());
                std::slice::from_raw_parts(d.d_name.as_ptr().cast::<u8>(), len).to_vec()
            };
            if name_bytes == b"." || name_bytes == b".." {
                continue;
            }
            if let Err(e) = self.push_entry_via_fstatat(dfd, root_idx, dir_rel, name_bytes, entries) {
                unsafe { libc::closedir(dirp) };
                return Err(e);
            }
        }
        unsafe { libc::closedir(dirp) };
        Ok(())
    }

    fn snapshot_dir(&self, nodeid: u64, req_epoch: u64, plus: bool, direct: bool) -> Result<Vec<DirEntrySnap>, i32> {
        let mut entries = Vec::new();
        if nodeid == ROOT_INODE {
            entries.push(DirEntrySnap {
                name: b".".to_vec(),
                ino: ROOT_INODE,
                dtype: libc::DT_DIR as u32,
                rel: None,
                stat: None,
            });
            entries.push(DirEntrySnap {
                name: b"..".to_vec(),
                ino: ROOT_INODE,
                dtype: libc::DT_DIR as u32,
                rel: None,
                stat: None,
            });
            for (idx, r) in self.roots.iter().enumerate() {
                let fd = r
                    .opened
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .map(|o| Arc::clone(&o.fd));
                let st = fd.as_ref().and_then(|f| fstat_fd(f.as_raw_fd()).ok());
                let d_ino = st.map(|s| self.guest_ino(&s)).unwrap_or(r.ino);
                entries.push(DirEntrySnap {
                    name: r.name.as_bytes().to_vec(),
                    ino: d_ino,
                    dtype: libc::DT_DIR as u32,
                    rel: Some((idx, PathBuf::new())),
                    stat: st,
                });
            }
        } else {
            let (root_idx, dir_rel, dfd, dir_st) = self.open_dir_readable_verified(nodeid, req_epoch)?;
            let dir_ino = self.guest_ino(&dir_st);
            entries.push(DirEntrySnap {
                name: b".".to_vec(),
                ino: dir_ino,
                dtype: libc::DT_DIR as u32,
                rel: None,
                stat: None,
            });
            entries.push(DirEntrySnap {
                name: b"..".to_vec(),
                ino: dir_ino,
                dtype: libc::DT_DIR as u32,
                rel: None,
                stat: None,
            });
            let use_bulk = self.dev_matches_local_apfs_root(dir_st.st_dev) || fd_is_apfs(dfd.as_raw_fd());
            if direct && !use_bulk {
                return Err(DIRECT_DECLINE_ERR);
            }
            let mut bulk_done = false;
            if use_bulk {
                // For a share root (`dir_rel` is empty), `dfd` is the long-lived shared
                // root fd, so open a fresh independent description via `openat(dfd, ".")`
                // so iterating never mutates the shared cursor. Subdirectories already
                // have a freshly opened exclusive fd from `open_dir_readable_confined`.
                let owned_cursor = if dir_rel.as_os_str().is_empty() {
                    let fd = unsafe {
                        libc::openat(
                            dfd.as_raw_fd(),
                            c".".as_ptr(),
                            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
                        )
                    };
                    if fd < 0 {
                        return Err(macos_to_linux_errno(
                            io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO),
                        ));
                    }
                    Some(unsafe { OwnedFd::from_raw_fd(fd) })
                } else {
                    None
                };
                let list_fd = owned_cursor.as_ref().map_or_else(|| dfd.as_raw_fd(), AsRawFd::as_raw_fd);
                bulk_done = self.snapshot_dir_bulk(list_fd, root_idx, &dir_rel, plus, direct, &mut entries)?;
            }
            if !bulk_done {
                if direct {
                    return Err(DIRECT_DECLINE_ERR);
                }
                self.snapshot_dir_readdir_fallback(dfd.as_raw_fd(), root_idx, &dir_rel, &mut entries)?;
            }
        }
        Ok(entries)
    }

    #[cfg(test)]
    fn handle_fuse(&self, req: &[u8]) -> Option<Vec<u8>> {
        let epoch = self.state().epoch;
        self.handle_fuse_at_epoch(req, epoch, false)
    }

    fn handle_fuse_at_epoch(&self, req: &[u8], req_epoch: u64, direct: bool) -> Option<Vec<u8>> {
        if req.len() < 40 {
            return None;
        }
        let opcode = u32::from_le_bytes(req[4..8].try_into().unwrap());
        let unique = u64::from_le_bytes(req[8..16].try_into().unwrap());
        let nodeid = u64::from_le_bytes(req[16..24].try_into().unwrap());
        let caller = Caller {
            uid: u32::from_le_bytes(req[24..28].try_into().unwrap()),
            gid: u32::from_le_bytes(req[28..32].try_into().unwrap()),
        };
        let body = &req[40..];

        // FORGET / BATCH_FORGET have no reply in FUSE.
        if opcode == FUSE_FORGET {
            if body.len() >= 8 {
                let nlookup = u64::from_le_bytes(body[0..8].try_into().unwrap());
                let mut st = self.state();
                if st.epoch == req_epoch {
                    st.forget_one(nodeid, nlookup, &self.roots);
                }
            }
            return None;
        }
        if opcode == FUSE_BATCH_FORGET {
            if body.len() >= 8 {
                let max_entries = (body.len() - 8) / 16;
                let count = (u32::from_le_bytes(body[0..4].try_into().unwrap()) as usize).min(max_entries);
                let mut st = self.state();
                if st.epoch == req_epoch {
                    for i in 0..count {
                        let off = 8 + i * 16;
                        let ino = u64::from_le_bytes(body[off..off + 8].try_into().unwrap());
                        let nl = u64::from_le_bytes(body[off + 8..off + 16].try_into().unwrap());
                        st.forget_one(ino, nl, &self.roots);
                    }
                }
            }
            return None;
        }

        // Reserve the 16-byte FUSE out-header up front so replies (especially
        // 1 MiB FUSE_READ payloads) are written directly into the final buffer
        // with no second allocation or copy.
        let initial_cap = if opcode == FUSE_READ && body.len() >= 20 {
            let size = u32::from_le_bytes(body[16..20].try_into().unwrap()) as usize;
            FUSE_OUT_HDR_LEN + size.min(FUSE_MAX_READ_BYTES)
        } else {
            FUSE_OUT_HDR_LEN
        };
        let mut out = Vec::with_capacity(initial_cap);
        out.resize(FUSE_OUT_HDR_LEN, 0);
        let res = self.dispatch(opcode, nodeid, caller, body, req_epoch, direct, &mut out);
        let err = match res {
            Ok(()) => 0i32,
            Err(DIRECT_DECLINE_ERR) if direct => return None,
            Err(e) => {
                out.truncate(FUSE_OUT_HDR_LEN);
                -e
            }
        };
        let total_len = out.len() as u32;
        out[0..4].copy_from_slice(&total_len.to_le_bytes());
        out[4..8].copy_from_slice(&err.to_le_bytes());
        out[8..16].copy_from_slice(&unique.to_le_bytes());
        Some(out)
    }

    fn ro_comp_eq(a: &OsStr, b: &OsStr) -> bool {
        if a == b {
            return true;
        }
        match (a.to_str(), b.to_str()) {
            (Some(sa), Some(sb)) => {
                if sa.is_ascii() && sb.is_ascii() {
                    sa.eq_ignore_ascii_case(sb)
                } else {
                    sa.to_lowercase() == sb.to_lowercase()
                }
            }
            _ => false,
        }
    }

    fn path_covered_by_ro_roots(&self, full: &Path, include_ancestors: bool) -> bool {
        if self.ro_roots.is_empty() {
            return false;
        }
        let full_comps: Vec<&OsStr> = full
            .components()
            .filter_map(|c| match c {
                std::path::Component::Normal(s) => Some(s),
                _ => None,
            })
            .collect();
        self.ro_roots.iter().any(|(ro_dir, ro_comps)| {
            if full == *ro_dir || full.starts_with(ro_dir) {
                return true;
            }
            if !ro_comps.is_empty()
                && full_comps.len() >= ro_comps.len()
                && full_comps[..ro_comps.len()]
                    .iter()
                    .zip(ro_comps)
                    .all(|(a, b)| Self::ro_comp_eq(a, b))
            {
                return true;
            }
            if include_ancestors {
                if ro_dir.starts_with(full) {
                    return true;
                }
                if !full_comps.is_empty()
                    && ro_comps.len() > full_comps.len()
                    && ro_comps[..full_comps.len()]
                        .iter()
                        .zip(&full_comps)
                        .all(|(a, b)| Self::ro_comp_eq(a, b))
                {
                    return true;
                }
            }
            false
        })
    }

    /// True when `nodeid` is the synthetic root, has any alias inside a
    /// `read_only` share root, or resolves to a host path covered by any
    /// `read_only` share root (protects even overlapping share configurations
    /// on case-insensitive APFS). Fast-paths with zero locks when no root is
    /// read-only, and uses a shared read lock otherwise so concurrent writes
    /// are never serialized.
    fn is_node_read_only(&self, nodeid: u64, req_epoch: u64) -> Result<bool, i32> {
        if nodeid == ROOT_INODE {
            return Ok(true);
        }
        if self.ro_roots.is_empty() {
            return Ok(false);
        }
        let st = self.state_read();
        if st.epoch != req_epoch {
            return Err(LINUX_ESTALE);
        }
        let Some(entry) = st.inodes.get(&nodeid) else {
            return Ok(false);
        };
        if entry
            .paths
            .iter()
            .any(|(ridx, _)| self.roots.get(*ridx).is_some_and(|r| r.read_only))
        {
            return Ok(true);
        }
        // Also check canonical containment against every read-only root so
        // overlapping RW/RO shares never lose read-only protection when an
        // inode alias is cached through the RW share.
        for (ridx, rel) in &entry.paths {
            let Some(root) = self.roots.get(*ridx) else { continue };
            let full = if rel.as_os_str().is_empty() {
                root.dir.clone()
            } else {
                root.dir.join(rel)
            };
            if self.path_covered_by_ro_roots(&full, false) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// True when a child named `name` inside `parent` resolves to, beneath, or
    /// as an ancestor of any `read_only` share root (protects overlapping RW
    /// parents from unlinking, rmdiring, or renaming a read-only child or its
    /// parent directory).
    fn is_child_read_only(&self, parent: u64, name: &[u8], req_epoch: u64) -> Result<bool, i32> {
        if self.ro_roots.is_empty() || name.is_empty() {
            return Ok(false);
        }
        if parent == ROOT_INODE {
            return Ok(true);
        }
        let st = self.state_read();
        if st.epoch != req_epoch {
            return Err(LINUX_ESTALE);
        }
        let Some(entry) = st.inodes.get(&parent) else {
            return Ok(false);
        };
        let name_os = OsStr::from_bytes(name);
        for (ridx, rel) in &entry.paths {
            let Some(root) = self.roots.get(*ridx) else { continue };
            if root.read_only {
                return Ok(true);
            }
            let full = if rel.as_os_str().is_empty() {
                root.dir.join(name_os)
            } else {
                root.dir.join(rel).join(name_os)
            };
            if self.path_covered_by_ro_roots(&full, true) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch(
        &self,
        opcode: u32,
        nodeid: u64,
        caller: Caller,
        body: &[u8],
        req_epoch: u64,
        direct: bool,
        out: &mut Vec<u8>,
    ) -> Result<(), i32> {
        // Enforce hypervisor-level read-only share protection before any mutating opcode.
        match opcode {
            FUSE_SETATTR | FUSE_SYMLINK | FUSE_MKNOD | FUSE_MKDIR | FUSE_CREATE | FUSE_WRITE
            | FUSE_SETXATTR | FUSE_REMOVEXATTR | FUSE_FALLOCATE => {
                if self.is_node_read_only(nodeid, req_epoch)? {
                    return Err(LINUX_EROFS);
                }
            }
            FUSE_UNLINK | FUSE_RMDIR => {
                if self.is_node_read_only(nodeid, req_epoch)? {
                    return Err(LINUX_EROFS);
                }
                if !self.ro_roots.is_empty() {
                    let name = body.split(|&b| b == 0).next().unwrap_or(&[]);
                    if self.is_child_read_only(nodeid, name, req_epoch)? {
                        return Err(LINUX_EROFS);
                    }
                }
            }
            FUSE_RENAME | FUSE_RENAME2 => {
                if self.is_node_read_only(nodeid, req_epoch)? {
                    return Err(LINUX_EROFS);
                }
                if body.len() >= 8 {
                    let newdir = u64::from_le_bytes(body[0..8].try_into().unwrap());
                    if self.is_node_read_only(newdir, req_epoch)? {
                        return Err(LINUX_EROFS);
                    }
                    if !self.ro_roots.is_empty() {
                        let names_off = if opcode == FUSE_RENAME2 { 16 } else { 8 };
                        if let Some(names) = body.get(names_off..) {
                            let mut parts = names.split(|&b| b == 0);
                            if let Some(old_name) = parts.next()
                                && self.is_child_read_only(nodeid, old_name, req_epoch)?
                            {
                                return Err(LINUX_EROFS);
                            }
                            if let Some(new_name) = parts.next()
                                && self.is_child_read_only(newdir, new_name, req_epoch)?
                            {
                                return Err(LINUX_EROFS);
                            }
                        }
                    }
                }
            }
            FUSE_LINK => {
                if self.is_node_read_only(nodeid, req_epoch)? {
                    return Err(LINUX_EROFS);
                }
                // Refuse hardlinking a read-only file into a writable share, which
                // would allow mutating the read-only host file via the new alias.
                if body.len() >= 8 {
                    let oldnodeid = u64::from_le_bytes(body[0..8].try_into().unwrap());
                    if self.is_node_read_only(oldnodeid, req_epoch)? {
                        return Err(LINUX_EROFS);
                    }
                }
            }
            FUSE_OPEN => {
                if body.len() >= 4 {
                    let flags = u32::from_le_bytes(body[0..4].try_into().unwrap());
                    let wants_write = (flags & LINUX_O_ACCMODE) != 0
                        || (flags & (LINUX_O_CREAT | LINUX_O_TRUNC | LINUX_O_APPEND)) != 0;
                    if wants_write && self.is_node_read_only(nodeid, req_epoch)? {
                        return Err(LINUX_EROFS);
                    }
                }
            }
            FUSE_ACCESS => {
                if body.len() >= 4 {
                    let mask = u32::from_le_bytes(body[0..4].try_into().unwrap());
                    if (mask & 2) != 0 && self.is_node_read_only(nodeid, req_epoch)? {
                        return Err(LINUX_EROFS);
                    }
                }
            }
            _ => {}
        }
        match opcode {
            FUSE_INIT => {
                if body.len() < 16 {
                    return Err(LINUX_EINVAL);
                }
                let guest_minor = u32::from_le_bytes(body[4..8].try_into().unwrap());
                let guest_max_ra = u32::from_le_bytes(body[8..12].try_into().unwrap());
                let guest_flags = u32::from_le_bytes(body[12..16].try_into().unwrap());
                let want = FUSE_ASYNC_READ
                    | FUSE_BIG_WRITES
                    | FUSE_DONT_MASK
                    | FUSE_DO_READDIRPLUS
                    | FUSE_READDIRPLUS_AUTO
                    | FUSE_PARALLEL_DIROPS
                    | FUSE_MAX_PAGES
                    | FUSE_CACHE_SYMLINKS;
                let flags = guest_flags & want;
                let minor = guest_minor.min(FUSE_KERNEL_MINOR_VERSION);

                out.extend_from_slice(&FUSE_KERNEL_VERSION.to_le_bytes());
                out.extend_from_slice(&minor.to_le_bytes());
                out.extend_from_slice(&guest_max_ra.min(1024 * 1024).to_le_bytes()); // max_readahead
                out.extend_from_slice(&flags.to_le_bytes());
                out.extend_from_slice(&64u16.to_le_bytes()); // max_background
                out.extend_from_slice(&48u16.to_le_bytes()); // congestion_threshold
                out.extend_from_slice(&FUSE_MAX_WRITE_BYTES.to_le_bytes()); // max_write (1 MiB)
                out.extend_from_slice(&1u32.to_le_bytes()); // time_gran
                out.extend_from_slice(&FUSE_MAX_PAGES_VAL.to_le_bytes()); // max_pages (1 MiB)
                out.extend_from_slice(&0u16.to_le_bytes()); // map_alignment
                out.extend_from_slice(&[0u8; 28]); // flags2 + max_stack_depth + request_timeout + unused
                Ok(())
            }
            FUSE_DESTROY => Ok(()),
            FUSE_LOOKUP => {
                let name = validate_name(body)?;
                for attempt in 0..16 {
                    let (root_idx, child_rel, pfd_opt, g0, m0) = if nodeid == ROOT_INODE {
                        let (ridx, rel, g0, m0) = {
                            let st = self.state_read();
                            if st.epoch != req_epoch {
                                return Err(LINUX_ESTALE);
                            }
                            let (ridx, rel) = st.resolve_child(nodeid, name, &self.roots)?;
                            let g0 = self.roots[ridx].ns_gen.load(Ordering::Acquire);
                            let m0 = self.roots[ridx].load_mut_gen(nodeid);
                            (ridx, rel, g0, m0)
                        };
                        (ridx, rel, None, g0, m0)
                    } else {
                        let (ridx, parent_rel, pfd, g0) = self.open_parent_verified(nodeid, req_epoch)?;
                        let m0 = self.roots[ridx].load_mut_gen(nodeid);
                        let rel = if parent_rel.as_os_str().is_empty() {
                            PathBuf::from(name)
                        } else {
                            parent_rel.join(name)
                        };
                        (ridx, rel, Some(pfd), g0, m0)
                    };
                    let st = if let Some(ref pfd) = pfd_opt {
                        let leaf_cs = CString::new(name.as_bytes()).map_err(|_| LINUX_EINVAL)?;
                        let mut st: libc::stat = unsafe { std::mem::zeroed() };
                        if unsafe { libc::fstatat(pfd.as_raw_fd(), leaf_cs.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
                            return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                        }
                        st
                    } else {
                        self.lstat_confined(root_idx, &child_rel)?
                    };
                    let mut state = self.state();
                    if state.epoch != req_epoch {
                        return Err(LINUX_ESTALE);
                    }
                    let (use_root, use_rel) = state.current_child_rel(nodeid, root_idx, child_rel, name);
                    let g1 = self.roots[use_root].ns_gen.load(Ordering::Acquire);
                    let m1 = self.roots[use_root].load_mut_gen(nodeid);
                    let rename_raced = use_root != root_idx || g1 != g0 || (g0 & 1) != 0 || (g1 & 1) != 0;
                    if rename_raced || m1 != m0 {
                        if attempt < 15 {
                            drop(state);
                            if (g1 & 1) != 0 {
                                self.roots[use_root].wait_ns_even(Duration::from_millis(50));
                            } else {
                                std::thread::yield_now();
                            }
                            continue;
                        }
                        // Never commit unvalidated stat data across a rename or
                        // concurrent mutation: fail with ESTALE instead of
                        // risking clobbering a newer entry or an active swap.
                        return Err(LINUX_ESTALE);
                    }
                    let ino = state.alloc_or_get_ino_opts(use_root, &st, use_rel, true);
                    drop(state);
                    let attr_ino = self.guest_ino(&st);
                    encode_entry_out(out, ino, attr_ino, &st, caller);
                    return Ok(());
                }
                Err(LINUX_ESTALE)
            }
            FUSE_GETATTR => {
                out.extend_from_slice(&ATTR_TTL_SECS.to_le_bytes());
                out.extend_from_slice(&0u32.to_le_bytes()); // attr_valid_nsec
                out.extend_from_slice(&0u32.to_le_bytes()); // dummy
                if nodeid == ROOT_INODE {
                    encode_root_attr(out, self.roots.len());
                    return Ok(());
                }
                let explicit_fd = if body.len() >= 16 {
                    let flags = u32::from_le_bytes(body[0..4].try_into().unwrap());
                    let fh = u64::from_le_bytes(body[8..16].try_into().unwrap());
                    if flags & FUSE_GETATTR_FH != 0 {
                        let st = self.state_read();
                        if st.epoch != req_epoch {
                            return Err(LINUX_ESTALE);
                        }
                        st.open_files
                            .get(&fh)
                            .filter(|of| of.nodeid == nodeid)
                            .map(|of| Arc::clone(&of.fd))
                    } else {
                        None
                    }
                } else {
                    None
                };
                if let Some(fd) = explicit_fd {
                    let st = fstat_fd(fd.as_raw_fd())?;
                    let attr_ino = self.guest_ino(&st);
                    encode_fuse_attr(out, attr_ino, &st, caller);
                    return Ok(());
                }
                // Bind outside `if let` so the `FsState` RwLockReadGuard drops BEFORE `fstat_fd`.
                let open_fd = {
                    let st = self.state_read();
                    if st.epoch != req_epoch {
                        return Err(LINUX_ESTALE);
                    }
                    st.any_open_fd_for_node(nodeid, false)
                };
                if let Some(fd) = open_fd {
                    let st = fstat_fd(fd.as_raw_fd())?;
                    let attr_ino = self.guest_ino(&st);
                    encode_fuse_attr(out, attr_ino, &st, caller);
                    return Ok(());
                }
                let (_ridx, _rel, st) = self.resolve_verified_alias(nodeid, req_epoch)?;
                let attr_ino = self.guest_ino(&st);
                encode_fuse_attr(out, attr_ino, &st, caller);
                Ok(())
            }
            FUSE_SETATTR => {
                if nodeid == ROOT_INODE {
                    return Err(LINUX_EROFS);
                }
                if body.len() < 88 {
                    return Err(LINUX_EINVAL);
                }
                let valid = u32::from_le_bytes(body[0..4].try_into().unwrap());
                let fh = u64::from_le_bytes(body[8..16].try_into().unwrap());
                let size = u64::from_le_bytes(body[16..24].try_into().unwrap());
                let atime = i64::from_le_bytes(body[32..40].try_into().unwrap());
                let mtime = i64::from_le_bytes(body[40..48].try_into().unwrap());
                let atime_nsec = u32::from_le_bytes(body[56..60].try_into().unwrap());
                let mtime_nsec = u32::from_le_bytes(body[60..64].try_into().unwrap());
                let mode = u32::from_le_bytes(body[68..72].try_into().unwrap());
                let uid = u32::from_le_bytes(body[76..80].try_into().unwrap());
                let gid = u32::from_le_bytes(body[80..84].try_into().unwrap());

                let need_write = valid & FATTR_SIZE != 0;
                let existing_fd = {
                    let st = self.state_read();
                    if st.epoch != req_epoch {
                        return Err(LINUX_ESTALE);
                    }
                    let explicit = if valid & FATTR_FH != 0 {
                        st.open_files
                            .get(&fh)
                            .filter(|of| of.nodeid == nodeid && (!need_write || of.writable))
                            .map(|of| Arc::clone(&of.fd))
                    } else {
                        None
                    };
                    explicit.or_else(|| st.any_open_fd_for_node(nodeid, need_write))
                };

                let target_fd: Option<Arc<OwnedFd>> = if let Some(fd) = existing_fd {
                    Some(fd)
                } else {
                    let mflags = if need_write { libc::O_WRONLY } else { libc::O_RDONLY };
                    match self.open_node_verified(nodeid, mflags, !need_write, req_epoch) {
                        Ok((fd, _st)) => Some(Arc::new(fd)),
                        Err(e) if !need_write && (e == LINUX_EACCES || e == LINUX_EOPNOTSUPP) => {
                            // Unreadable (`chmod 000`) file or Unix domain socket: fall back to
                            // confined `*at(..., AT_SYMLINK_NOFOLLOW)` after verifying host_key.
                            None
                        }
                        Err(e) => return Err(e),
                    }
                };

                let times_opt = if valid & (FATTR_ATIME | FATTR_MTIME | FATTR_ATIME_NOW | FATTR_MTIME_NOW) != 0 {
                    Some([
                        if valid & FATTR_ATIME_NOW != 0 {
                            libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_NOW as libc::c_long }
                        } else if valid & FATTR_ATIME != 0 {
                            libc::timespec { tv_sec: atime as libc::time_t, tv_nsec: atime_nsec as libc::c_long }
                        } else {
                            libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_OMIT as libc::c_long }
                        },
                        if valid & FATTR_MTIME_NOW != 0 {
                            libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_NOW as libc::c_long }
                        } else if valid & FATTR_MTIME != 0 {
                            libc::timespec { tv_sec: mtime as libc::time_t, tv_nsec: mtime_nsec as libc::c_long }
                        } else {
                            libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_OMIT as libc::c_long }
                        },
                    ])
                } else {
                    None
                };

                let st = if let Some(tfd) = target_fd {
                    let raw = tfd.as_raw_fd();
                    if need_write {
                        let rc = unsafe { libc::ftruncate(raw, size as libc::off_t) };
                        if rc != 0 {
                            return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                        }
                    }
                    if valid & FATTR_MODE != 0 {
                        let rc = unsafe { libc::fchmod(raw, (mode & 0o1777) as libc::mode_t) };
                        if rc != 0 {
                            return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                        }
                    }
                    if valid & (FATTR_UID | FATTR_GID) != 0 {
                        let new_uid = if valid & FATTR_UID != 0 { uid } else { u32::MAX };
                        let new_gid = if valid & FATTR_GID != 0 { gid } else { u32::MAX };
                        // Unprivileged macOS daemon cannot chown to arbitrary host uids;
                        // ignore EPERM so guest virtual ownership (kernel patch 0009) works cleanly.
                        let rc = unsafe { libc::fchown(raw, new_uid, new_gid) };
                        if rc != 0 {
                            let e = io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
                            if e != libc::EPERM {
                                return Err(macos_to_linux_errno(e));
                            }
                        }
                    }
                    if let Some(times) = &times_opt {
                        let rc = unsafe { libc::futimens(raw, times.as_ptr()) };
                        if rc != 0 {
                            return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                        }
                    }
                    let st = fstat_fd(raw)?;
                    drop(tfd);
                    if need_write {
                        let mut guard = self.state();
                        if guard.epoch == req_epoch {
                            guard.refresh_host_key(nodeid, &st);
                        }
                    }
                    st
                } else {
                    let (root_idx, rel, _st_cur) = self.resolve_verified_alias(nodeid, req_epoch)?;
                    let (parent, leaf) = split_parent_leaf(&rel).ok_or(LINUX_EACCES)?;
                    let pfd = self.open_dir_confined(root_idx, parent)?;
                    let leaf_cs = CString::new(leaf.as_bytes()).map_err(|_| LINUX_EINVAL)?;
                    if valid & FATTR_MODE != 0 {
                        let rc = unsafe {
                            libc::fchmodat(pfd.as_raw_fd(), leaf_cs.as_ptr(), (mode & 0o1777) as libc::mode_t, libc::AT_SYMLINK_NOFOLLOW)
                        };
                        if rc != 0 {
                            return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                        }
                    }
                    if valid & (FATTR_UID | FATTR_GID) != 0 {
                        let new_uid = if valid & FATTR_UID != 0 { uid } else { u32::MAX };
                        let new_gid = if valid & FATTR_GID != 0 { gid } else { u32::MAX };
                        let rc = unsafe {
                            libc::fchownat(pfd.as_raw_fd(), leaf_cs.as_ptr(), new_uid, new_gid, libc::AT_SYMLINK_NOFOLLOW)
                        };
                        if rc != 0 {
                            let e = io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
                            if e != libc::EPERM {
                                return Err(macos_to_linux_errno(e));
                            }
                        }
                    }
                    if let Some(times) = &times_opt {
                        let rc = unsafe {
                            libc::utimensat(pfd.as_raw_fd(), leaf_cs.as_ptr(), times.as_ptr(), libc::AT_SYMLINK_NOFOLLOW)
                        };
                        if rc != 0 {
                            return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                        }
                    }
                    let mut st_after: libc::stat = unsafe { std::mem::zeroed() };
                    if unsafe { libc::fstatat(pfd.as_raw_fd(), leaf_cs.as_ptr(), &mut st_after, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
                        return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                    }
                    st_after
                };

                let attr_ino = self.guest_ino(&st);
                out.extend_from_slice(&ATTR_TTL_SECS.to_le_bytes());
                out.extend_from_slice(&0u32.to_le_bytes());
                out.extend_from_slice(&0u32.to_le_bytes());
                encode_fuse_attr(out, attr_ino, &st, caller);
                Ok(())
            }
            FUSE_READLINK => {
                let (root_idx, rel, _st) = self.resolve_verified_alias(nodeid, req_epoch)?;
                let (parent, leaf) = split_parent_leaf(&rel).ok_or(LINUX_EINVAL)?;
                let pfd = self.open_dir_confined(root_idx, parent)?;
                let leaf_cs = CString::new(leaf.as_bytes()).map_err(|_| LINUX_EINVAL)?;
                let mut buf = vec![0u8; 4096];
                let n = unsafe { libc::readlinkat(pfd.as_raw_fd(), leaf_cs.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
                if n < 0 {
                    return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                }
                out.extend_from_slice(&buf[..n as usize]);
                Ok(())
            }
            FUSE_SYMLINK => {
                if nodeid == ROOT_INODE {
                    return Err(LINUX_EROFS);
                }
                let mut parts = body.split(|&b| b == 0);
                let name = validate_name(parts.next().ok_or(LINUX_EINVAL)?)?;
                let target_bytes = parts.next().ok_or(LINUX_EINVAL)?;
                let target_cs = CString::new(target_bytes).map_err(|_| LINUX_EINVAL)?;
                let (root_idx, parent_rel, pfd, g0) = self.open_parent_verified(nodeid, req_epoch)?;
                let link_rel = if parent_rel.as_os_str().is_empty() {
                    PathBuf::from(name)
                } else {
                    parent_rel.join(name)
                };
                let leaf_cs = CString::new(name.as_bytes()).map_err(|_| LINUX_EINVAL)?;
                if unsafe { libc::symlinkat(target_cs.as_ptr(), pfd.as_raw_fd(), leaf_cs.as_ptr()) } != 0 {
                    return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                }
                let mut st: libc::stat = unsafe { std::mem::zeroed() };
                if unsafe { libc::fstatat(pfd.as_raw_fd(), leaf_cs.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
                    return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                }
                let ino = {
                    let mut state = self.state();
                    if state.epoch != req_epoch {
                        return Err(LINUX_ESTALE);
                    }
                    let (use_root, use_rel) = state.current_child_rel(nodeid, root_idx, link_rel, name);
                    self.roots[use_root].bump_mut_gen(nodeid);
                    let allow_dir_move = use_root == root_idx
                        && (g0 & 1) == 0
                        && self.roots[use_root].ns_gen.load(Ordering::Acquire) == g0;
                    state.alloc_or_get_ino_opts(use_root, &st, use_rel, allow_dir_move)
                };
                let attr_ino = self.guest_ino(&st);
                encode_entry_out(out, ino, attr_ino, &st, caller);
                Ok(())
            }
            FUSE_MKDIR => {
                if nodeid == ROOT_INODE {
                    return Err(LINUX_EROFS);
                }
                if body.len() < 9 {
                    return Err(LINUX_EINVAL);
                }
                let mode = u32::from_le_bytes(body[0..4].try_into().unwrap());
                let umask = u32::from_le_bytes(body[4..8].try_into().unwrap());
                let name = validate_name(&body[8..])?;
                let (root_idx, parent_rel, pfd, g0) = self.open_parent_verified(nodeid, req_epoch)?;
                let child_rel = if parent_rel.as_os_str().is_empty() {
                    PathBuf::from(name)
                } else {
                    parent_rel.join(name)
                };
                let leaf_cs = CString::new(name.as_bytes()).map_err(|_| LINUX_EINVAL)?;
                let effective = (mode & !umask) & 0o1777;
                if unsafe { libc::mkdirat(pfd.as_raw_fd(), leaf_cs.as_ptr(), effective as libc::mode_t) } != 0 {
                    return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                }
                // Apply exact guest-masked mode only when host umask stripped
                // bits (`FUSE_DONT_MASK`), avoiding a redundant `fchmodat(2)`
                // syscall on every directory created with standard permissions.
                let mut st: libc::stat = unsafe { std::mem::zeroed() };
                if unsafe { libc::fstatat(pfd.as_raw_fd(), leaf_cs.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
                    return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                }
                if (u32::from(st.st_mode) & 0o1777) != effective {
                    let _ = unsafe {
                        libc::fchmodat(
                            pfd.as_raw_fd(),
                            leaf_cs.as_ptr(),
                            effective as libc::mode_t,
                            libc::AT_SYMLINK_NOFOLLOW,
                        )
                    };
                    if unsafe { libc::fstatat(pfd.as_raw_fd(), leaf_cs.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
                        return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                    }
                }
                let ino = {
                    let mut state = self.state();
                    if state.epoch != req_epoch {
                        return Err(LINUX_ESTALE);
                    }
                    let (use_root, use_rel) = state.current_child_rel(nodeid, root_idx, child_rel, name);
                    self.roots[use_root].bump_mut_gen(nodeid);
                    let allow_dir_move = use_root == root_idx
                        && (g0 & 1) == 0
                        && self.roots[use_root].ns_gen.load(Ordering::Acquire) == g0;
                    state.alloc_or_get_ino_opts(use_root, &st, use_rel, allow_dir_move)
                };
                let attr_ino = self.guest_ino(&st);
                encode_entry_out(out, ino, attr_ino, &st, caller);
                Ok(())
            }
            FUSE_MKNOD => {
                if nodeid == ROOT_INODE {
                    return Err(LINUX_EROFS);
                }
                if body.len() < 17 {
                    return Err(LINUX_EINVAL);
                }
                let mode = u32::from_le_bytes(body[0..4].try_into().unwrap());
                let umask = u32::from_le_bytes(body[8..12].try_into().unwrap());
                let name = validate_name(&body[16..])?;
                let (root_idx, parent_rel, pfd, g0) = self.open_parent_verified(nodeid, req_epoch)?;
                let child_rel = if parent_rel.as_os_str().is_empty() {
                    PathBuf::from(name)
                } else {
                    parent_rel.join(name)
                };
                let leaf_cs = CString::new(name.as_bytes()).map_err(|_| LINUX_EINVAL)?;
                let effective = (mode & !umask) & 0o1777;
                let ftype = mode & u32::from(libc::S_IFMT);
                if ftype == u32::from(libc::S_IFIFO) {
                    let Some(mkfifoat) = mkfifoat_fn() else {
                        return Err(LINUX_ENOSYS);
                    };
                    let rc = unsafe { mkfifoat(pfd.as_raw_fd(), leaf_cs.as_ptr(), effective as libc::mode_t) };
                    if rc != 0 {
                        return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                    }
                    unsafe {
                        let _ = libc::fchmodat(pfd.as_raw_fd(), leaf_cs.as_ptr(), effective as libc::mode_t, libc::AT_SYMLINK_NOFOLLOW);
                    }
                } else if ftype == 0 || ftype == u32::from(libc::S_IFREG) {
                    let fd = unsafe {
                        libc::openat(
                            pfd.as_raw_fd(),
                            leaf_cs.as_ptr(),
                            libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                            effective as libc::c_uint,
                        )
                    };
                    if fd < 0 {
                        return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                    }
                    unsafe {
                        let _ = libc::fchmod(fd, effective as libc::mode_t);
                        libc::close(fd);
                    }
                } else if ftype == u32::from(libc::S_IFCHR) || ftype == u32::from(libc::S_IFBLK) {
                    return Err(LINUX_EPERM);
                } else {
                    return Err(LINUX_EOPNOTSUPP);
                }
                let mut st: libc::stat = unsafe { std::mem::zeroed() };
                if unsafe { libc::fstatat(pfd.as_raw_fd(), leaf_cs.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
                    return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                }
                let ino = {
                    let mut state = self.state();
                    if state.epoch != req_epoch {
                        return Err(LINUX_ESTALE);
                    }
                    let (use_root, use_rel) = state.current_child_rel(nodeid, root_idx, child_rel, name);
                    self.roots[use_root].bump_mut_gen(nodeid);
                    let allow_dir_move = use_root == root_idx
                        && (g0 & 1) == 0
                        && self.roots[use_root].ns_gen.load(Ordering::Acquire) == g0;
                    state.alloc_or_get_ino_opts(use_root, &st, use_rel, allow_dir_move)
                };
                let attr_ino = self.guest_ino(&st);
                encode_entry_out(out, ino, attr_ino, &st, caller);
                Ok(())
            }
            FUSE_UNLINK => {
                if nodeid == ROOT_INODE {
                    return Err(LINUX_EROFS);
                }
                let name = validate_name(body)?;
                let (root_idx, parent_rel, pfd, _) = self.open_parent_verified(nodeid, req_epoch)?;
                let child_rel = if parent_rel.as_os_str().is_empty() {
                    PathBuf::from(name)
                } else {
                    parent_rel.join(name)
                };
                let leaf_cs = CString::new(name.as_bytes()).map_err(|_| LINUX_EINVAL)?;
                let mut st_before_raw: libc::stat = unsafe { std::mem::zeroed() };
                let st_before = (unsafe {
                    libc::fstatat(pfd.as_raw_fd(), leaf_cs.as_ptr(), &mut st_before_raw, libc::AT_SYMLINK_NOFOLLOW)
                } == 0)
                    .then_some(st_before_raw);
                if unsafe { libc::unlinkat(pfd.as_raw_fd(), leaf_cs.as_ptr(), 0) } != 0 {
                    return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                }
                let mut state = self.state();
                if state.epoch == req_epoch {
                    let (use_root, use_rel) = state.current_child_rel(nodeid, root_idx, child_rel, name);
                    self.roots[use_root].bump_mut_gen(nodeid);
                    let matches_unlinked = match (state.path_to_ino.get(&(use_root, use_rel.clone())), st_before) {
                        (Some(&ino), Some(stb)) => state
                            .inodes
                            .get(&ino)
                            .is_none_or(|e| e.host_key.is_none_or(|k| k == (stb.st_dev, stb.st_ino))),
                        _ => true,
                    };
                    if matches_unlinked && let Some(ino) = state.index_remove_path(use_root, &use_rel) {
                        let should_mark_dead = match state.inodes.get(&ino) {
                            None => false,
                            Some(e) if !e.paths.is_empty() => false,
                            Some(_) => st_before.is_none_or(|st| st.st_nlink <= 1),
                        };
                        if should_mark_dead {
                            state.mark_node_dead(ino);
                        }
                    }
                }
                Ok(())
            }
            FUSE_RMDIR => {
                if nodeid == ROOT_INODE {
                    return Err(LINUX_EROFS);
                }
                let name = validate_name(body)?;
                let (root_idx, parent_rel, pfd, _) = self.open_parent_verified(nodeid, req_epoch)?;
                let child_rel = if parent_rel.as_os_str().is_empty() {
                    PathBuf::from(name)
                } else {
                    parent_rel.join(name)
                };
                let leaf_cs = CString::new(name.as_bytes()).map_err(|_| LINUX_EINVAL)?;
                let mut st_before_raw: libc::stat = unsafe { std::mem::zeroed() };
                let expected_key = (unsafe {
                    libc::fstatat(pfd.as_raw_fd(), leaf_cs.as_ptr(), &mut st_before_raw, libc::AT_SYMLINK_NOFOLLOW)
                } == 0)
                    .then_some((st_before_raw.st_dev, st_before_raw.st_ino));
                if unsafe { libc::unlinkat(pfd.as_raw_fd(), leaf_cs.as_ptr(), libc::AT_REMOVEDIR) } != 0 {
                    return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                }
                let mut state = self.state();
                if state.epoch == req_epoch {
                    let (use_root, use_rel) = state.current_child_rel(nodeid, root_idx, child_rel, name);
                    self.roots[use_root].bump_mut_gen(nodeid);
                    state.mark_subtree_dead_matching(use_root, &use_rel, None, expected_key);
                }
                Ok(())
            }
            FUSE_RENAME | FUSE_RENAME2 => {
                if nodeid == ROOT_INODE {
                    return Err(LINUX_EROFS);
                }
                let hdr_sz = if opcode == FUSE_RENAME2 { 16 } else { 8 };
                if body.len() <= hdr_sz {
                    return Err(LINUX_EINVAL);
                }
                let newdir = u64::from_le_bytes(body[0..8].try_into().unwrap());
                let flags = if opcode == FUSE_RENAME2 {
                    u32::from_le_bytes(body[8..12].try_into().unwrap())
                } else {
                    0
                };
                if newdir == ROOT_INODE {
                    return Err(LINUX_EROFS);
                }
                let unsupported = flags & !(LINUX_RENAME_NOREPLACE | LINUX_RENAME_EXCHANGE);
                if unsupported != 0 {
                    // Return EINVAL (not ENOSYS) so the Linux FUSE client does
                    // not permanently disable FUSE_RENAME2 for the whole mount.
                    return Err(LINUX_EINVAL);
                }
                if (flags & LINUX_RENAME_NOREPLACE != 0) && (flags & LINUX_RENAME_EXCHANGE != 0) {
                    return Err(LINUX_EINVAL);
                }
                let mut parts = body[hdr_sz..].split(|&b| b == 0);
                let oldname = validate_name(parts.next().ok_or(LINUX_EINVAL)?)?;
                let newname = validate_name(parts.next().ok_or(LINUX_EINVAL)?)?;
                let (old_root, old_parent_rel, old_pfd, new_root, new_parent_rel, new_pfd, _rmu1, _rmu2, _ns_guard) = {
                    let mut attempt = 0usize;
                    loop {
                        let (old_root_hint, new_root_hint) = {
                            let st = self.state();
                            if st.epoch != req_epoch {
                                return Err(LINUX_ESTALE);
                            }
                            let (or, _) = st.resolve_child(nodeid, oldname, &self.roots)?;
                            let (nr, _) = st.resolve_child(newdir, newname, &self.roots)?;
                            (or, nr)
                        };
                        // Serialize overlapping renames within the affected share root(s)
                        // in ascending root index order so dead remote mounts never block
                        // unrelated share roots and concurrent renames never interleave.
                        let (rmu1, rmu2) = if old_root_hint == new_root_hint {
                            (self.roots[old_root_hint].rename_mu.lock().unwrap_or_else(|e| e.into_inner()), None)
                        } else {
                            let lo = old_root_hint.min(new_root_hint);
                            let hi = old_root_hint.max(new_root_hint);
                            (
                                self.roots[lo].rename_mu.lock().unwrap_or_else(|e| e.into_inner()),
                                Some(self.roots[hi].rename_mu.lock().unwrap_or_else(|e| e.into_inner())),
                            )
                        };
                        let ns_guard = NsGenGuard::enter(&self.roots, old_root_hint, new_root_hint);
                        let (old_root, old_parent_rel, old_pfd, _) =
                            self.open_parent_verified_nowait(nodeid, req_epoch)?;
                        let (new_root, new_parent_rel, new_pfd, _) =
                            self.open_parent_verified_nowait(newdir, req_epoch)?;
                        if old_root == old_root_hint && new_root == new_root_hint {
                            break (
                                old_root,
                                old_parent_rel,
                                old_pfd,
                                new_root,
                                new_parent_rel,
                                new_pfd,
                                rmu1,
                                rmu2,
                                ns_guard,
                            );
                        }
                        drop(ns_guard);
                        drop(rmu2);
                        drop(rmu1);
                        attempt += 1;
                        if attempt >= 3 {
                            return Err(LINUX_EAGAIN);
                        }
                    }
                };
                let old_rel = if old_parent_rel.as_os_str().is_empty() {
                    PathBuf::from(oldname)
                } else {
                    old_parent_rel.join(oldname)
                };
                let new_rel = if new_parent_rel.as_os_str().is_empty() {
                    PathBuf::from(newname)
                } else {
                    new_parent_rel.join(newname)
                };
                let (pre_old_ino, pre_new_ino) = {
                    let st = self.state();
                    if st.epoch != req_epoch {
                        return Err(LINUX_ESTALE);
                    }
                    (
                        st.path_to_ino.get(&(old_root, old_rel.clone())).copied(),
                        st.path_to_ino.get(&(new_root, new_rel.clone())).copied(),
                    )
                };
                let old_cs = CString::new(oldname.as_bytes()).map_err(|_| LINUX_EINVAL)?;
                let new_cs = CString::new(newname.as_bytes()).map_err(|_| LINUX_EINVAL)?;
                let mut old_st_raw: libc::stat = unsafe { std::mem::zeroed() };
                let old_st = (unsafe {
                    libc::fstatat(old_pfd.as_raw_fd(), old_cs.as_ptr(), &mut old_st_raw, libc::AT_SYMLINK_NOFOLLOW)
                } == 0)
                    .then_some(old_st_raw);
                let mut new_st_raw: libc::stat = unsafe { std::mem::zeroed() };
                let new_st = (unsafe {
                    libc::fstatat(new_pfd.as_raw_fd(), new_cs.as_ptr(), &mut new_st_raw, libc::AT_SYMLINK_NOFOLLOW)
                } == 0)
                    .then_some(new_st_raw);
                let same_inode = matches!(
                    (old_st, new_st),
                    (Some(a), Some(b))
                        if a.st_dev == b.st_dev
                            && a.st_ino == b.st_ino
                            && !is_msdos_empty_file(&a)
                            && ((old_root == new_root && old_rel == new_rel) || a.st_nlink > 1)
                );
                let rc = if flags != 0 {
                    let mut mac_flags: libc::c_uint = 0;
                    if flags & LINUX_RENAME_NOREPLACE != 0 {
                        mac_flags |= MAC_RENAME_EXCL;
                    }
                    if flags & LINUX_RENAME_EXCHANGE != 0 {
                        mac_flags |= MAC_RENAME_SWAP;
                    }
                    unsafe { renameatx_np(old_pfd.as_raw_fd(), old_cs.as_ptr(), new_pfd.as_raw_fd(), new_cs.as_ptr(), mac_flags) }
                } else {
                    unsafe { libc::renameat(old_pfd.as_raw_fd(), old_cs.as_ptr(), new_pfd.as_raw_fd(), new_cs.as_ptr()) }
                };
                if rc != 0 {
                    return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                }
                if same_inode && (flags & LINUX_RENAME_EXCHANGE == 0) {
                    // POSIX rename between two hard links to the same file is a no-op;
                    // keep the live inode untouched.
                    return Ok(());
                }
                self.roots[old_root].bump_mut_gen(nodeid);
                self.roots[new_root].bump_mut_gen(newdir);
                let old_key = old_st.map(|s| (s.st_dev, s.st_ino));
                let new_key = new_st.map(|s| (s.st_dev, s.st_ino));
                // Distinguishes a truly post-rename concurrent replacement from
                // both (a) a stale pre-rename cached mapping (`cur == pre`) and
                // (b) a pre-existing uncached host inode populated by a
                // concurrent READDIRPLUS before the rename (`host_key == pre_key`).
                let is_concurrent_newer = |cur: Option<u64>,
                                           pre: Option<u64>,
                                           pre_key: Option<HostKey>,
                                           moved_ino: Option<u64>,
                                           state: &FsState|
                 -> bool {
                    let Some(ino) = cur else { return false };
                    if Some(ino) == pre || (moved_ino.is_some() && Some(ino) == moved_ino) {
                        return false;
                    }
                    if let Some(pk) = pre_key
                        && state.inodes.get(&ino).and_then(|e| e.host_key) == Some(pk)
                    {
                        return false;
                    }
                    true
                };
                if flags & LINUX_RENAME_EXCHANGE != 0 {
                    let (old_ino_opt, new_ino_opt) = {
                        let mut state = self.state();
                        if state.epoch != req_epoch {
                            return Err(LINUX_ESTALE);
                        }
                        let cur_old_ino = state.path_to_ino.get(&(old_root, old_rel.clone())).copied();
                        let cur_new_ino = state.path_to_ino.get(&(new_root, new_rel.clone())).copied();
                        let old_can_swap = !is_concurrent_newer(cur_old_ino, pre_old_ino, old_key, None, &state);
                        let new_can_swap = !is_concurrent_newer(cur_new_ino, pre_new_ino, new_key, None, &state);
                        let old_paths = if old_can_swap { state.collect_cached_subtree(old_root, &old_rel) } else { Vec::new() };
                        let new_paths = if new_can_swap { state.collect_cached_subtree(new_root, &new_rel) } else { Vec::new() };
                        let mut swap_entries = Vec::with_capacity(old_paths.len() + new_paths.len());
                        for p in old_paths {
                            if let Some(ino) = state.index_remove_path(old_root, &p) {
                                let dst = if p == old_rel {
                                    new_rel.clone()
                                } else if let Ok(tail) = p.strip_prefix(&old_rel) {
                                    new_rel.join(tail)
                                } else {
                                    continue;
                                };
                                if new_can_swap {
                                    swap_entries.push((ino, new_root, dst));
                                }
                            }
                        }
                        for p in new_paths {
                            if let Some(ino) = state.index_remove_path(new_root, &p) {
                                let dst = if p == new_rel {
                                    old_rel.clone()
                                } else if let Ok(tail) = p.strip_prefix(&new_rel) {
                                    old_rel.join(tail)
                                } else {
                                    continue;
                                };
                                if old_can_swap {
                                    swap_entries.push((ino, old_root, dst));
                                }
                            }
                        }
                        for (ino, dst_root, dst_rel) in swap_entries {
                            state.index_add_path(ino, dst_root, dst_rel);
                        }
                        (
                            state.path_to_ino.get(&(old_root, old_rel.clone())).copied(),
                            state.path_to_ino.get(&(new_root, new_rel.clone())).copied(),
                        )
                    };
                    // Refresh host keys only for FAT32/exFAT empty-file inode churn
                    // (avoiding overwriting a different concurrently created file).
                    if let Some(ino) = old_ino_opt
                        && new_st.is_some_and(|s| is_msdos_empty_file(&s))
                        && let Ok(st) = self.lstat_confined(old_root, &old_rel)
                    {
                        let mut state = self.state();
                        if state.epoch == req_epoch && state.path_to_ino.get(&(old_root, old_rel.clone())) == Some(&ino) {
                            state.refresh_host_key(ino, &st);
                        }
                    }
                    if let Some(ino) = new_ino_opt
                        && old_st.is_some_and(|s| is_msdos_empty_file(&s))
                        && let Ok(st) = self.lstat_confined(new_root, &new_rel)
                    {
                        let mut state = self.state();
                        if state.epoch == req_epoch && state.path_to_ino.get(&(new_root, new_rel.clone())) == Some(&ino) {
                            state.refresh_host_key(ino, &st);
                        }
                    }
                } else {
                    let moved_ino = {
                        let mut state = self.state();
                        if state.epoch != req_epoch {
                            return Err(LINUX_ESTALE);
                        }
                        let cur_old_ino = state.path_to_ino.get(&(old_root, old_rel.clone())).copied();
                        let cur_new_ino = state.path_to_ino.get(&(new_root, new_rel.clone())).copied();
                        let dst_has_newer = is_concurrent_newer(cur_new_ino, pre_new_ino, new_key, pre_old_ino, &state);
                        let src_has_newer = is_concurrent_newer(cur_old_ino, pre_old_ino, old_key, None, &state);
                        if !dst_has_newer {
                            if new_st.is_some_and(|st| (st.st_mode & libc::S_IFMT) != libc::S_IFDIR && st.st_nlink > 1) {
                                let _ = state.index_remove_path(new_root, &new_rel);
                            } else {
                                state.mark_subtree_dead(
                                    new_root,
                                    &new_rel,
                                    Some((old_root, old_rel.as_path())),
                                );
                            }
                        }
                        if !src_has_newer {
                            if dst_has_newer {
                                let old_paths = state.collect_cached_subtree(old_root, &old_rel);
                                for p in old_paths {
                                    let _ = state.index_remove_path(old_root, &p);
                                }
                            } else {
                                state.move_subtree(old_root, &old_rel, new_root, &new_rel);
                            }
                        }
                        state.path_to_ino.get(&(new_root, new_rel.clone())).copied()
                    };
                    if let Some(ino) = moved_ino
                        && old_st.is_some_and(|s| is_msdos_empty_file(&s))
                        && let Ok(st) = self.lstat_confined(new_root, &new_rel)
                    {
                        let mut state = self.state();
                        if state.epoch == req_epoch && state.path_to_ino.get(&(new_root, new_rel.clone())) == Some(&ino) {
                            state.refresh_host_key(ino, &st);
                        }
                    }
                }
                Ok(())
            }
            FUSE_LINK => {
                if nodeid == ROOT_INODE {
                    return Err(LINUX_EROFS);
                }
                if body.len() < 9 {
                    return Err(LINUX_EINVAL);
                }
                let oldnodeid = u64::from_le_bytes(body[0..8].try_into().unwrap());
                let name = validate_name(&body[8..])?;
                let (old_root, old_rel, _st) = self.resolve_verified_alias(oldnodeid, req_epoch)?;
                let (new_root, new_parent_rel, new_pfd, g0) = self.open_parent_verified(nodeid, req_epoch)?;
                let new_rel = if new_parent_rel.as_os_str().is_empty() {
                    PathBuf::from(name)
                } else {
                    new_parent_rel.join(name)
                };
                let (old_parent, old_leaf) = split_parent_leaf(&old_rel).ok_or(LINUX_EINVAL)?;
                let old_pfd = self.open_dir_confined(old_root, old_parent)?;
                let old_cs = CString::new(old_leaf.as_bytes()).map_err(|_| LINUX_EINVAL)?;
                let new_cs = CString::new(name.as_bytes()).map_err(|_| LINUX_EINVAL)?;
                if unsafe { libc::linkat(old_pfd.as_raw_fd(), old_cs.as_ptr(), new_pfd.as_raw_fd(), new_cs.as_ptr(), 0) } != 0 {
                    return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                }
                let mut st: libc::stat = unsafe { std::mem::zeroed() };
                if unsafe { libc::fstatat(new_pfd.as_raw_fd(), new_cs.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
                    return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                }
                let ino = {
                    let mut state = self.state();
                    if state.epoch != req_epoch {
                        return Err(LINUX_ESTALE);
                    }
                    let (use_root, use_rel) = state.current_child_rel(nodeid, new_root, new_rel, name);
                    self.roots[use_root].bump_mut_gen(nodeid);
                    let allow_dir_move = use_root == new_root
                        && (g0 & 1) == 0
                        && self.roots[use_root].ns_gen.load(Ordering::Acquire) == g0;
                    state.alloc_or_get_ino_opts(use_root, &st, use_rel, allow_dir_move)
                };
                let attr_ino = self.guest_ino(&st);
                encode_entry_out(out, ino, attr_ino, &st, caller);
                Ok(())
            }
            FUSE_CREATE => {
                if nodeid == ROOT_INODE {
                    return Err(LINUX_EROFS);
                }
                if body.len() < 17 {
                    return Err(LINUX_EINVAL);
                }
                let flags = u32::from_le_bytes(body[0..4].try_into().unwrap());
                let mode = u32::from_le_bytes(body[4..8].try_into().unwrap());
                let umask = u32::from_le_bytes(body[8..12].try_into().unwrap());
                let name = validate_name(&body[16..])?;
                // Reserve open-file capacity BEFORE creating or truncating any host file.
                let mut reservation = OpenFileReservation::try_reserve(self, req_epoch)?;
                let (root_idx, parent_rel, pfd, g0) = self.open_parent_verified(nodeid, req_epoch)?;
                let child_rel = if parent_rel.as_os_str().is_empty() {
                    PathBuf::from(name)
                } else {
                    parent_rel.join(name)
                };
                let leaf_cs = CString::new(name.as_bytes()).map_err(|_| LINUX_EINVAL)?;
                // Preserve O_APPEND on the host fd so direct append writes
                // (`write(2)`) atomically append past concurrent Mac host writes,
                // while Darwin `pwrite(2)` still honors explicit offsets.
                let base_flags = linux_to_macos_open_flags(flags);
                let writable = (base_flags & libc::O_ACCMODE) != libc::O_RDONLY;
                let append = (flags & LINUX_O_APPEND) != 0;
                let mflags = base_flags | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
                let effective = (mode & !umask) & 0o1777;
                // Optimistically try `O_CREAT | O_EXCL` first (without `O_TRUNC`):
                // for the 99.9% new-file case (`npm ci`, `composer install`, builds),
                // this atomically proves the target did not exist, cannot be a FIFO
                // or socket, and needs no `fstatat(2)` or truncation, letting
                // `FUSE_CREATE(O_TRUNC)` execute inline on HVC Direct safely.
                let excl_flags = (mflags & !libc::O_TRUNC) | libc::O_EXCL;
                let mut existed = false;
                let mut fd = unsafe {
                    libc::openat(pfd.as_raw_fd(), leaf_cs.as_ptr(), excl_flags, effective as libc::c_uint)
                };
                if fd < 0 {
                    let err = io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
                    if err == libc::EEXIST && (flags & LINUX_O_EXCL) == 0 {
                        // Existing entry hit on a non-O_EXCL create: if `O_TRUNC`
                        // is requested on the synchronous HVC direct path, decline
                        // cleanly BEFORE touching or truncating the existing file.
                        if direct && (flags & LINUX_O_TRUNC) != 0 {
                            return Err(DIRECT_DECLINE_ERR);
                        }
                        let mut pre_st: libc::stat = unsafe { std::mem::zeroed() };
                        if unsafe {
                            libc::fstatat(pfd.as_raw_fd(), leaf_cs.as_ptr(), &mut pre_st, libc::AT_SYMLINK_NOFOLLOW)
                        } == 0
                        {
                            let pre_type = pre_st.st_mode & libc::S_IFMT;
                            if pre_type == libc::S_IFIFO || pre_type == libc::S_IFSOCK {
                                return Err(LINUX_ENXIO);
                            }
                            existed = true;
                        }
                        fd = unsafe {
                            libc::openat(pfd.as_raw_fd(), leaf_cs.as_ptr(), mflags, effective as libc::c_uint)
                        };
                        if fd < 0 {
                            return Err(macos_to_linux_errno(
                                io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO),
                            ));
                        }
                    } else {
                        return Err(macos_to_linux_errno(err));
                    }
                }
                let owned = unsafe { OwnedFd::from_raw_fd(fd) };
                let mut st = fstat_fd(owned.as_raw_fd())?;
                let ftype = st.st_mode & libc::S_IFMT;
                if ftype == libc::S_IFIFO || ftype == libc::S_IFSOCK {
                    return Err(LINUX_ENXIO);
                }
                if !existed && (u32::from(st.st_mode) & 0o1777) != effective {
                    let _ = unsafe { libc::fchmod(owned.as_raw_fd(), effective as libc::mode_t) };
                    st = fstat_fd(owned.as_raw_fd())?;
                }
                // On POSIX/Darwin, O_NONBLOCK has no effect on regular files; only
                // clear it via fcntl when a non-regular file was opened without O_NONBLOCK.
                if (flags & LINUX_O_NONBLOCK) == 0 && ftype != libc::S_IFREG {
                    unsafe {
                        let cur = libc::fcntl(owned.as_raw_fd(), libc::F_GETFL);
                        if cur >= 0 {
                            let _ = libc::fcntl(owned.as_raw_fd(), libc::F_SETFL, cur & !libc::O_NONBLOCK);
                        }
                    }
                }
                let on_local_apfs = self.dev_matches_local_apfs_root(st.st_dev);
                let is_apfs = on_local_apfs || fd_is_apfs(owned.as_raw_fd());
                let direct_safe = on_local_apfs && (st.st_flags & MAC_SF_DATALESS) == 0;
                let (ino, fh) = {
                    let mut state = self.state();
                    if state.epoch != req_epoch {
                        return Err(LINUX_ESTALE);
                    }
                    reservation.consume(&mut state);
                    let (use_root, use_rel) = state.current_child_rel(nodeid, root_idx, child_rel, name);
                    self.roots[use_root].bump_mut_gen(nodeid);
                    let allow_dir_move = use_root == root_idx
                        && (g0 & 1) == 0
                        && self.roots[use_root].ns_gen.load(Ordering::Acquire) == g0;
                    let ino = state.alloc_or_get_ino_opts(use_root, &st, use_rel, allow_dir_move);
                    let fh = state.next_fh;
                    state.next_fh += 1;
                    state.open_files.insert(
                        fh,
                        OpenFile { fd: Arc::new(owned), nodeid: ino, writable, append, is_apfs, direct_safe },
                    );
                    if let Some(e) = state.inodes.get_mut(&ino) {
                        e.open_fhs.push(fh);
                    }
                    (ino, fh)
                };
                let attr_ino = self.guest_ino(&st);
                encode_entry_out(out, ino, attr_ino, &st, caller);
                out.extend_from_slice(&fh.to_le_bytes());
                out.extend_from_slice(&0u32.to_le_bytes()); // open_flags
                out.extend_from_slice(&0i32.to_le_bytes()); // backing_id
                Ok(())
            }
            FUSE_OPEN => {
                if nodeid == ROOT_INODE {
                    return Err(LINUX_EISDIR);
                }
                if body.len() < 4 {
                    return Err(LINUX_EINVAL);
                }
                let mut reservation = OpenFileReservation::try_reserve(self, req_epoch)?;
                let flags = u32::from_le_bytes(body[0..4].try_into().unwrap());
                // Keep O_APPEND on the host fd: direct appends use write(2) for
                // atomic EOF append across host+guest writers, while Darwin
                // pwrite(2) honors explicit offsets for page-cache writeback.
                let mflags = linux_to_macos_open_flags(flags) & !libc::O_CREAT;
                let writable = (mflags & libc::O_ACCMODE) != libc::O_RDONLY;
                let append = (flags & LINUX_O_APPEND) != 0;
                let (owned, st) = self.open_node_verified(nodeid, mflags, false, req_epoch)?;
                if (flags & LINUX_O_NONBLOCK) == 0 && (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
                    unsafe {
                        let cur = libc::fcntl(owned.as_raw_fd(), libc::F_GETFL);
                        if cur >= 0 {
                            let _ = libc::fcntl(owned.as_raw_fd(), libc::F_SETFL, cur & !libc::O_NONBLOCK);
                        }
                    }
                }
                let on_local_apfs = self.dev_matches_local_apfs_root(st.st_dev);
                let is_apfs = on_local_apfs || fd_is_apfs(owned.as_raw_fd());
                let direct_safe = on_local_apfs && (st.st_flags & MAC_SF_DATALESS) == 0;
                let fh = {
                    let mut state = self.state();
                    if state.epoch != req_epoch {
                        return Err(LINUX_ESTALE);
                    }
                    reservation.consume(&mut state);
                    let fh = state.next_fh;
                    state.next_fh += 1;
                    state.open_files.insert(
                        fh,
                        OpenFile { fd: Arc::new(owned), nodeid, writable, append, is_apfs, direct_safe },
                    );
                    if let Some(e) = state.inodes.get_mut(&nodeid) {
                        e.open_fhs.push(fh);
                    }
                    fh
                };
                out.extend_from_slice(&fh.to_le_bytes());
                out.extend_from_slice(&0u32.to_le_bytes());
                out.extend_from_slice(&0i32.to_le_bytes());
                Ok(())
            }
            FUSE_READ => {
                if body.len() < 20 {
                    return Err(LINUX_EINVAL);
                }
                let fh = u64::from_le_bytes(body[0..8].try_into().unwrap());
                let offset = u64::from_le_bytes(body[8..16].try_into().unwrap());
                let size = u32::from_le_bytes(body[16..20].try_into().unwrap()) as usize;
                let fd = {
                    let st = self.state_read();
                    if st.epoch != req_epoch {
                        return Err(LINUX_ESTALE);
                    }
                    st.open_files.get(&fh).ok_or(LINUX_EBADF)?.fd.clone()
                };
                let cap = size.min(FUSE_MAX_READ_BYTES);
                pread_into_vec(fd.as_raw_fd(), out, cap, offset)?;
                Ok(())
            }
            FUSE_WRITE => {
                if body.len() < 40 {
                    return Err(LINUX_EINVAL);
                }
                let fh = u64::from_le_bytes(body[0..8].try_into().unwrap());
                let offset = u64::from_le_bytes(body[8..16].try_into().unwrap());
                let size = u32::from_le_bytes(body[16..20].try_into().unwrap()) as usize;
                let write_flags = u32::from_le_bytes(body[20..24].try_into().unwrap());
                let req_flags = u32::from_le_bytes(body[32..36].try_into().unwrap());
                let data = body.get(40..40 + size).ok_or(LINUX_EINVAL)?;
                let (fd, of_nodeid, of_append, needs_key_refresh) = {
                    let st = self.state_read();
                    if st.epoch != req_epoch {
                        return Err(LINUX_ESTALE);
                    }
                    let of = st.open_files.get(&fh).ok_or(LINUX_EBADF)?;
                    if of.nodeid != nodeid {
                        return Err(LINUX_EBADF);
                    }
                    if !of.writable {
                        return Err(LINUX_EROFS);
                    }
                    // On APFS inode numbers never change as a 0-byte file grows,
                    // so skip the post-write `fstat` and second `FsState` lock
                    // when the open fd is bound to APFS and `host_key` is
                    // populated. Non-APFS volumes (FAT32/exFAT/msdosfs) still
                    // refresh `host_key` because temporary 0-byte file IDs change
                    // on first write; binding `is_apfs` to the open fd avoids
                    // stale `st_dev` caching across `/Volumes` eject and mount.
                    let host_key_missing = st.inodes.get(&of.nodeid).is_some_and(|e| e.host_key.is_none());
                    let needs_key_refresh = !of.is_apfs || host_key_missing;
                    (Arc::clone(&of.fd), of.nodeid, of.append, needs_key_refresh)
                };
                // Linux sends current `file->f_flags` in `fuse_write_in.flags`
                // on non-cache writes, so deciding from `req_flags` honors both
                // setting and clearing `O_APPEND` via `fcntl(F_SETFL)`.
                let is_cache_write = (write_flags & FUSE_WRITE_CACHE) != 0;
                let want_append = !is_cache_write && (req_flags & LINUX_O_APPEND) != 0;
                let n = if want_append {
                    if !of_append {
                        let cur = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
                        if cur < 0 {
                            return Err(macos_to_linux_errno(
                                io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO),
                            ));
                        }
                        if (cur & libc::O_APPEND) == 0
                            && unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, cur | libc::O_APPEND) } != 0
                        {
                            return Err(macos_to_linux_errno(
                                io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO),
                            ));
                        }
                        let mut st = self.state();
                        if st.epoch == req_epoch
                            && let Some(of) = st.open_files.get_mut(&fh)
                        {
                            of.append = true;
                        }
                    }
                    write_retry(fd.as_raw_fd(), data)?
                } else {
                    pwrite_retry(fd.as_raw_fd(), data, offset)?
                };
                if n > 0
                    && needs_key_refresh
                    && let Ok(st) = fstat_fd(fd.as_raw_fd())
                {
                    let mut guard = self.state();
                    if guard.epoch == req_epoch {
                        guard.refresh_host_key(of_nodeid, &st);
                    }
                }
                out.extend_from_slice(&(n as u32).to_le_bytes());
                out.extend_from_slice(&0u32.to_le_bytes());
                Ok(())
            }
            // Return ENOSYS so Linux FUSE sets `fc->no_flush = 1` once per mount
            // and stops emitting no-op FUSE_FLUSH requests on every `close(2)`.
            FUSE_FLUSH => Err(LINUX_ENOSYS),
            FUSE_FSYNC => {
                if body.len() < 8 {
                    return Err(LINUX_EINVAL);
                }
                let fh = u64::from_le_bytes(body[0..8].try_into().unwrap());
                let fd = {
                    let st = self.state();
                    if st.epoch != req_epoch {
                        return Err(LINUX_ESTALE);
                    }
                    st.open_files.get(&fh).ok_or(LINUX_EBADF)?.fd.clone()
                };
                fsync_retry(fd.as_raw_fd())?;
                Ok(())
            }
            FUSE_FSYNCDIR => {
                if body.len() < 8 {
                    return Err(LINUX_EINVAL);
                }
                let fh = u64::from_le_bytes(body[0..8].try_into().unwrap());
                let dir_nodeid = {
                    let st = self.state();
                    if st.epoch != req_epoch {
                        return Err(LINUX_ESTALE);
                    }
                    st.open_dirs.get(&fh).ok_or(LINUX_EBADF)?.nodeid
                };
                if dir_nodeid != ROOT_INODE {
                    let (_root_idx, _rel, dfd, _st) = self.open_dir_readable_verified(dir_nodeid, req_epoch)?;
                    fsync_retry(dfd.as_raw_fd())?;
                }
                Ok(())
            }
            FUSE_RELEASE => {
                if body.len() >= 8 {
                    let fh = u64::from_le_bytes(body[0..8].try_into().unwrap());
                    let removed = {
                        let mut state = self.state();
                        if state.epoch != req_epoch {
                            return Err(LINUX_ESTALE);
                        }
                        let of = state.open_files.remove(&fh);
                        if let Some(ref of) = of
                            && let Some(e) = state.inodes.get_mut(&of.nodeid)
                        {
                            e.open_fhs.retain(|&h| h != fh);
                            if e.nlookup == 0 && e.open_fhs.is_empty() {
                                state.forget_one(of.nodeid, 0, &self.roots);
                            }
                        }
                        of
                    };
                    // Drop the Arc<OwnedFd> outside the state lock so close(2) never blocks it.
                    drop(removed);
                }
                Ok(())
            }
            FUSE_OPENDIR => {
                {
                    let st = self.state();
                    if st.epoch != req_epoch {
                        return Err(LINUX_ESTALE);
                    }
                    if st.open_dirs.len() >= self.max_open_dirs {
                        return Err(LINUX_EMFILE);
                    }
                }
                if nodeid != ROOT_INODE {
                    let (_root_idx, _rel, st) = self.resolve_verified_alias(nodeid, req_epoch)?;
                    if (st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
                        return Err(macos_to_linux_errno(libc::ENOTDIR));
                    }
                }
                let fh = {
                    let mut state = self.state();
                    if state.epoch != req_epoch {
                        return Err(LINUX_ESTALE);
                    }
                    if state.open_dirs.len() >= self.max_open_dirs {
                        return Err(LINUX_EMFILE);
                    }
                    let fh = state.next_fh;
                    state.next_fh += 1;
                    // Snapshot lazily on READDIR/READDIRPLUS(offset == 0) so
                    // concurrent creates between OPENDIR and getdents are never
                    // missed or stamped into the guest's readdir snapshot cache.
                    state.open_dirs.insert(fh, OpenDir { nodeid, snap: Arc::new(Vec::new()) });
                    fh
                };
                out.extend_from_slice(&fh.to_le_bytes());
                out.extend_from_slice(&0u32.to_le_bytes());
                out.extend_from_slice(&0i32.to_le_bytes());
                Ok(())
            }
            FUSE_READDIR | FUSE_READDIRPLUS => {
                if body.len() < 20 {
                    return Err(LINUX_EINVAL);
                }
                let fh = u64::from_le_bytes(body[0..8].try_into().unwrap());
                let offset = u64::from_le_bytes(body[8..16].try_into().unwrap()) as usize;
                let max_size = u32::from_le_bytes(body[16..20].try_into().unwrap()) as usize;
                let plus = opcode == FUSE_READDIRPLUS;
                let fresh_snapshot = offset == 0;
                let base_len = out.len();
                let mut i = offset;
                let (dir_nodeid, snap_gens, snap) = if fresh_snapshot {
                    let dir_nodeid = {
                        let st = self.state_read();
                        if st.epoch != req_epoch {
                            return Err(LINUX_ESTALE);
                        }
                        st.open_dirs.get(&fh).ok_or(LINUX_EBADF)?.nodeid
                    };
                    if direct && plus && dir_nodeid == ROOT_INODE {
                        return Err(DIRECT_DECLINE_ERR);
                    }
                    let snap_gens: Vec<(u64, u64)> = self
                        .roots
                        .iter()
                        .map(|r| (r.ns_gen.load(Ordering::Acquire), r.load_mut_gen(dir_nodeid)))
                        .collect();
                    let fresh = Arc::new(self.snapshot_dir(dir_nodeid, req_epoch, plus, direct)?);

                    // Fast single-lock batch path for fresh APFS READDIRPLUS snapshots:
                    // validate generation and publish `od.snap` together with entry
                    // registration. On the synchronous HVC direct path, decline before
                    // publishing `od.snap` or allocating any inodes whenever a concurrent
                    // generation change or missing stat would otherwise enter the live
                    // per-entry `fstatat(2)` fallback.
                    if plus && dir_nodeid != ROOT_INODE {
                        let mut batch_end = i;
                        let mut projected = 0usize;
                        let mut all_stat_ready = true;
                        while batch_end < fresh.len() {
                            let e = &fresh[batch_end];
                            let rec_len = (128 + 24 + e.name.len() + 7) & !7;
                            if projected + rec_len > max_size {
                                break;
                            }
                            if let Some((ridx, _)) = &e.rel {
                                let snap_gen = snap_gens.get(*ridx).copied();
                                let can_reuse = e.stat.is_some()
                                    && snap_gen.is_some_and(|(g0, m0)| {
                                        (g0 & 1) == 0
                                            && self.roots[*ridx].ns_gen.load(Ordering::Acquire) == g0
                                            && self.roots[*ridx].load_mut_gen(dir_nodeid) == m0
                                    });
                                if !can_reuse {
                                    all_stat_ready = false;
                                    break;
                                }
                            }
                            projected += rec_len;
                            batch_end += 1;
                        }
                        if all_stat_ready && (batch_end > i || direct) {
                            let mut state = self.state();
                            if state.epoch != req_epoch {
                                return Err(LINUX_ESTALE);
                            }
                            if !state.open_dirs.contains_key(&fh) {
                                return Err(LINUX_EBADF);
                            }
                            if direct {
                                // Validate the directory's own share-root generation(s)
                                // independently of `fresh[i..batch_end]` so empty
                                // directories and small buffers that only fit `.` / `..`
                                // still decline before publishing `od.snap`.
                                let dir_roots_clean = state.inodes.get(&dir_nodeid).is_some_and(|dir_e| {
                                    !dir_e.dead
                                        && !dir_e.paths.is_empty()
                                        && dir_e.paths.iter().all(|(ridx, _)| {
                                            snap_gens.get(*ridx).is_some_and(|&(g_base, m_base)| {
                                                (g_base & 1) == 0
                                                    && self.roots[*ridx].ns_gen.load(Ordering::Acquire) == g_base
                                                    && self.roots[*ridx].load_mut_gen(dir_nodeid) == m_base
                                            })
                                        })
                                });
                                let entries_clean = fresh[i..batch_end].iter().all(|e| {
                                    let Some((ridx, p)) = &e.rel else {
                                        return true;
                                    };
                                    let (g_base, m_base) = snap_gens[*ridx];
                                    let (final_ridx, _) = state.current_child_rel(
                                        dir_nodeid,
                                        *ridx,
                                        p.clone(),
                                        OsStr::from_bytes(&e.name),
                                    );
                                    final_ridx == *ridx
                                        && (g_base & 1) == 0
                                        && self.roots[final_ridx].ns_gen.load(Ordering::Acquire) == g_base
                                        && self.roots[final_ridx].load_mut_gen(dir_nodeid) == m_base
                                });
                                if !dir_roots_clean || !entries_clean {
                                    return Err(DIRECT_DECLINE_ERR);
                                }
                            }
                            state.open_dirs.get_mut(&fh).ok_or(LINUX_EBADF)?.snap = Arc::clone(&fresh);
                            while i < batch_end {
                                let e = &fresh[i];
                                let reported_ino = if let Some((ridx, p)) = &e.rel {
                                    let st = e.stat.unwrap();
                                    let (g_base, m_base) = snap_gens[*ridx];
                                    let attr_ino = self.guest_ino(&st);
                                    let (final_ridx, final_rel) = state.current_child_rel(
                                        dir_nodeid,
                                        *ridx,
                                        p.clone(),
                                        OsStr::from_bytes(&e.name),
                                    );
                                    let g_now = self.roots[final_ridx].ns_gen.load(Ordering::Acquire);
                                    let m_now = self.roots[final_ridx].load_mut_gen(dir_nodeid);
                                    let clean = final_ridx == *ridx
                                        && (g_base & 1) == 0
                                        && g_now == g_base
                                        && m_now == m_base;
                                    if clean {
                                        let ino = state.alloc_or_get_ino_opts(final_ridx, &st, final_rel, true);
                                        encode_entry_out(out, ino, attr_ino, &st, caller);
                                    } else {
                                        out.extend_from_slice(&[0u8; 128]);
                                    }
                                    attr_ino
                                } else {
                                    out.extend_from_slice(&[0u8; 128]);
                                    e.ino
                                };
                                let next_off = (i + 1) as u64;
                                out.extend_from_slice(&reported_ino.to_le_bytes());
                                out.extend_from_slice(&next_off.to_le_bytes());
                                out.extend_from_slice(&(e.name.len() as u32).to_le_bytes());
                                out.extend_from_slice(&e.dtype.to_le_bytes());
                                out.extend_from_slice(&e.name);
                                while !(out.len() - base_len).is_multiple_of(8) {
                                    out.push(0);
                                }
                                i += 1;
                            }
                            return Ok(());
                        }
                        if direct {
                            return Err(DIRECT_DECLINE_ERR);
                        }
                    }

                    let mut state = self.state();
                    if state.epoch != req_epoch {
                        return Err(LINUX_ESTALE);
                    }
                    let od = state.open_dirs.get_mut(&fh).ok_or(LINUX_EBADF)?;
                    od.snap = Arc::clone(&fresh);
                    (dir_nodeid, snap_gens, fresh)
                } else {
                    if direct && plus {
                        return Err(DIRECT_DECLINE_ERR);
                    }
                    let st = self.state_read();
                    if st.epoch != req_epoch {
                        return Err(LINUX_ESTALE);
                    }
                    let od = st.open_dirs.get(&fh).ok_or(LINUX_EBADF)?;
                    (od.nodeid, Vec::new(), Arc::clone(&od.snap))
                };
                // For non-root READDIRPLUS batches that need live re-statting
                // (e.g. offset > 0 or after a mutation), open `dir_nodeid` by its
                // verified current alias once per batch so renames of the
                // directory or an ancestor never cause dropped entries or
                // cross-directory stat confusion.
                type VerifiedParent = (usize, PathBuf, Arc<OwnedFd>, u64);
                let mut live_dir: Option<Result<VerifiedParent, i32>> = None;
                while i < snap.len() {
                    let e = &snap[i];
                    let entry_hdr = if plus { 128 + 24 } else { 24 };
                    let rec_len = (entry_hdr + e.name.len() + 7) & !7;
                    if (out.len() - base_len) + rec_len > max_size {
                        break;
                    }
                    let reported_ino = if plus {
                        if let Some((ridx, p)) = &e.rel {
                            // Reuse snapshot stat ONLY on the offset==0 batch that just
                            // took it AND when neither renames nor creates/unlinks ran
                            // on that share root; later batches re-stat live per entry.
                            let snap_gen = snap_gens.get(*ridx).copied();
                            let can_reuse = fresh_snapshot
                                && snap_gen.is_some_and(|(g0, m0)| {
                                    (g0 & 1) == 0
                                        && self.roots[*ridx].ns_gen.load(Ordering::Acquire) == g0
                                        && self.roots[*ridx].load_mut_gen(dir_nodeid) == m0
                                });
                            let (use_ridx, child_rel_fallback, st, g_base, m_base) =
                                if can_reuse && let Some(s) = e.stat {
                                    let (g0, m0) = snap_gen.unwrap_or((1, 0));
                                    (*ridx, p.clone(), s, g0, m0)
                                } else if dir_nodeid == ROOT_INODE {
                                    let g_before = self.roots[*ridx].ns_gen.load(Ordering::Acquire);
                                    let m_before = self.roots[*ridx].load_mut_gen(dir_nodeid);
                                    let s = match self.lstat_confined(*ridx, p) {
                                        Ok(s) => s,
                                        Err(_) => {
                                            i += 1;
                                            continue;
                                        }
                                    };
                                    (*ridx, p.clone(), s, g_before, m_before)
                                } else {
                                    let dir_res =
                                        live_dir.get_or_insert_with(|| self.open_parent_verified(dir_nodeid, req_epoch));
                                    let (cur_ridx, cur_parent_rel, cur_pfd, _cur_g0) = match dir_res {
                                        Ok(v) => v,
                                        Err(e) => {
                                            if out.len() == base_len {
                                                return Err(*e);
                                            }
                                            break;
                                        }
                                    };
                                    let Ok(leaf_cs) = CString::new(e.name.as_slice()) else {
                                        i += 1;
                                        continue;
                                    };
                                    // Sample generation per entry right before `fstatat`
                                    // so an unrelated create earlier in the batch does not
                                    // taint subsequent entries.
                                    let g_before = self.roots[*cur_ridx].ns_gen.load(Ordering::Acquire);
                                    let m_before = self.roots[*cur_ridx].load_mut_gen(dir_nodeid);
                                    let mut s: libc::stat = unsafe { std::mem::zeroed() };
                                    if unsafe {
                                        libc::fstatat(
                                            cur_pfd.as_raw_fd(),
                                            leaf_cs.as_ptr(),
                                            &mut s,
                                            libc::AT_SYMLINK_NOFOLLOW,
                                        )
                                    } != 0
                                    {
                                        i += 1;
                                        continue;
                                    }
                                    let fname = OsStr::from_bytes(&e.name);
                                    let rel = if cur_parent_rel.as_os_str().is_empty() {
                                        PathBuf::from(fname)
                                    } else {
                                        cur_parent_rel.join(fname)
                                    };
                                    (*cur_ridx, rel, s, g_before, m_before)
                                };
                            let attr_ino = self.guest_ino(&st);
                            let ino_opt = {
                                let mut state = self.state();
                                if state.epoch != req_epoch {
                                    return Err(LINUX_ESTALE);
                                }
                                let (final_ridx, final_rel) = state.current_child_rel(
                                    dir_nodeid,
                                    use_ridx,
                                    child_rel_fallback,
                                    OsStr::from_bytes(&e.name),
                                );
                                let g_now = self.roots[final_ridx].ns_gen.load(Ordering::Acquire);
                                let m_now = self.roots[final_ridx].load_mut_gen(dir_nodeid);
                                let clean = final_ridx == use_ridx
                                    && (g_base & 1) == 0
                                    && g_now == g_base
                                    && m_now == m_base;
                                if clean {
                                    Some(state.alloc_or_get_ino_opts(final_ridx, &st, final_rel, true))
                                } else {
                                    // Entry raced a concurrent rename/create/unlink:
                                    // emit nodeid 0 so Linux returns the dirent and
                                    // issues a fresh LOOKUP instead of risking a stale
                                    // cache overwrite or pathless inode.
                                    None
                                }
                            };
                            if let Some(ino) = ino_opt {
                                encode_entry_out(out, ino, attr_ino, &st, caller);
                            } else {
                                out.extend_from_slice(&[0u8; 128]);
                            }
                            attr_ino
                        } else {
                            // "." and ".." in READDIRPLUS carry zero nodeid so kernel skips lookup ref.
                            out.extend_from_slice(&[0u8; 128]);
                            e.ino
                        }
                    } else {
                        e.ino
                    };
                    let next_off = (i + 1) as u64;
                    out.extend_from_slice(&reported_ino.to_le_bytes());
                    out.extend_from_slice(&next_off.to_le_bytes());
                    out.extend_from_slice(&(e.name.len() as u32).to_le_bytes());
                    out.extend_from_slice(&e.dtype.to_le_bytes());
                    out.extend_from_slice(&e.name);
                    while !(out.len() - base_len).is_multiple_of(8) {
                        out.push(0);
                    }
                    i += 1;
                }
                Ok(())
            }
            FUSE_RELEASEDIR => {
                if body.len() >= 8 {
                    let fh = u64::from_le_bytes(body[0..8].try_into().unwrap());
                    let mut st = self.state();
                    if st.epoch != req_epoch {
                        return Err(LINUX_ESTALE);
                    }
                    let _ = st.open_dirs.remove(&fh);
                }
                Ok(())
            }
            FUSE_STATFS => {
                let mut sv: libc::statvfs = unsafe { std::mem::zeroed() };
                let rc = if nodeid != ROOT_INODE
                    && let Ok((ridx, rel, st)) = self.resolve_verified_alias(nodeid, req_epoch)
                {
                    let dir_rel = if (st.st_mode & libc::S_IFMT) == libc::S_IFDIR {
                        rel.as_path()
                    } else {
                        rel.parent().unwrap_or_else(|| Path::new(""))
                    };
                    let dfd = self.open_dir_confined(ridx, dir_rel)?;
                    unsafe { libc::fstatvfs(dfd.as_raw_fd(), &mut sv) }
                } else if let Ok(rfd) = self.root_fd(0) {
                    unsafe { libc::fstatvfs(rfd.as_raw_fd(), &mut sv) }
                } else {
                    let cs = cstr_path(Path::new("/"))?;
                    unsafe { libc::statvfs(cs.as_ptr(), &mut sv) }
                };
                if rc != 0 {
                    return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                }
                out.extend_from_slice(&(sv.f_blocks as u64).to_le_bytes());
                out.extend_from_slice(&(sv.f_bfree as u64).to_le_bytes());
                out.extend_from_slice(&(sv.f_bavail as u64).to_le_bytes());
                out.extend_from_slice(&(sv.f_files as u64).to_le_bytes());
                out.extend_from_slice(&(sv.f_ffree as u64).to_le_bytes());
                out.extend_from_slice(&(sv.f_bsize as u32).to_le_bytes());
                out.extend_from_slice(&(sv.f_namemax as u32).to_le_bytes());
                out.extend_from_slice(&(sv.f_frsize as u32).to_le_bytes());
                out.extend_from_slice(&[0u8; 28]); // padding + spare[6]
                Ok(())
            }
            FUSE_ACCESS => {
                if nodeid == ROOT_INODE {
                    return Ok(());
                }
                if body.len() < 4 {
                    return Err(LINUX_EINVAL);
                }
                let mask = u32::from_le_bytes(body[0..4].try_into().unwrap()) as libc::c_int;
                let (root_idx, rel, _st) = self.resolve_verified_alias(nodeid, req_epoch)?;
                if rel.as_os_str().is_empty() {
                    let cs = cstr_path(&self.roots[root_idx].dir)?;
                    if unsafe { libc::access(cs.as_ptr(), mask) } != 0 {
                        return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EACCES)));
                    }
                    return Ok(());
                }
                let (parent, leaf) = split_parent_leaf(&rel).ok_or(LINUX_EINVAL)?;
                let pfd = self.open_dir_confined(root_idx, parent)?;
                let leaf_cs = CString::new(leaf.as_bytes()).map_err(|_| LINUX_EINVAL)?;
                if unsafe { libc::faccessat(pfd.as_raw_fd(), leaf_cs.as_ptr(), mask, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
                    return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EACCES)));
                }
                Ok(())
            }
            FUSE_FALLOCATE => {
                if body.len() < 28 {
                    return Err(LINUX_EINVAL);
                }
                let fh = u64::from_le_bytes(body[0..8].try_into().unwrap());
                let offset = u64::from_le_bytes(body[8..16].try_into().unwrap());
                let length = u64::from_le_bytes(body[16..24].try_into().unwrap());
                let mode = u32::from_le_bytes(body[24..28].try_into().unwrap());
                let end = offset.checked_add(length).ok_or(LINUX_EFBIG)?;
                let end_off = libc::off_t::try_from(end).map_err(|_| LINUX_EFBIG)?;
                let (fd, of_nodeid) = {
                    let st = self.state();
                    if st.epoch != req_epoch {
                        return Err(LINUX_ESTALE);
                    }
                    let of = st.open_files.get(&fh).ok_or(LINUX_EBADF)?;
                    if of.nodeid != nodeid {
                        return Err(LINUX_EBADF);
                    }
                    if !of.writable {
                        return Err(LINUX_EROFS);
                    }
                    (Arc::clone(&of.fd), of.nodeid)
                };
                let raw = fd.as_raw_fd();
                if mode == 0 {
                    // Do not fake mode-0 fallocate via fstat + ftruncate:
                    // ftruncate races with concurrent host appends and does
                    // not reserve physical blocks on Darwin. Return EOPNOTSUPP
                    // so Linux callers (including posix_fallocate) fall back
                    // cleanly, matching Virtualization.framework VirtioFS.
                    let _ = (raw, of_nodeid, end_off);
                    return Err(LINUX_EOPNOTSUPP);
                }
                if mode == (LINUX_FALLOC_FL_PUNCH_HOLE | LINUX_FALLOC_FL_KEEP_SIZE) {
                    let st = fstat_fd(raw)?;
                    let file_size = st.st_size.max(0) as u64;
                    let clamped_end = end.min(file_size);
                    if offset >= clamped_end {
                        return Ok(());
                    }
                    let blk = (st.st_blksize.max(4096) as u64).next_power_of_two();
                    let aligned_start = (offset.saturating_add(blk - 1)) & !(blk - 1);
                    let aligned_end = clamped_end & !(blk - 1);
                    let zero_range = |mut pos: u64, to: u64| -> Result<(), i32> {
                        const ZERO_CHUNK: [u8; 4096] = [0u8; 4096];
                        while pos < to {
                            let step = ((to - pos) as usize).min(ZERO_CHUNK.len());
                            let n = pwrite_retry(raw, &ZERO_CHUNK[..step], pos)?;
                            if n == 0 {
                                return Err(LINUX_EIO);
                            }
                            pos += n as u64;
                        }
                        Ok(())
                    };
                    if aligned_start < aligned_end {
                        // Zero partial leading and trailing edges, punch aligned interior.
                        zero_range(offset, aligned_start)?;
                        let mut arg = Fpunchhole {
                            fp_flags: 0,
                            reserved: 0,
                            fp_offset: aligned_start as libc::off_t,
                            fp_length: (aligned_end - aligned_start) as libc::off_t,
                        };
                        if unsafe { libc::fcntl(raw, libc::F_PUNCHHOLE, &mut arg) } != 0 {
                            let err = io::Error::last_os_error().raw_os_error().unwrap_or(libc::EOPNOTSUPP);
                            if err == libc::EINVAL || err == libc::ENOTSUP || err == libc::EOPNOTSUPP {
                                zero_range(aligned_start, aligned_end)?;
                            } else {
                                return Err(macos_to_linux_errno(err));
                            }
                        }
                        zero_range(aligned_end, clamped_end)?;
                    } else {
                        zero_range(offset, clamped_end)?;
                    }
                    if let Ok(after) = fstat_fd(raw) {
                        let mut guard = self.state();
                        if guard.epoch == req_epoch {
                            guard.refresh_host_key(of_nodeid, &after);
                        }
                    }
                    return Ok(());
                }
                Err(LINUX_EOPNOTSUPP)
            }
            FUSE_LSEEK => {
                if body.len() < 20 {
                    return Err(LINUX_EINVAL);
                }
                let fh = u64::from_le_bytes(body[0..8].try_into().unwrap());
                let offset = i64::from_le_bytes(body[8..16].try_into().unwrap());
                let linux_whence = u32::from_le_bytes(body[16..20].try_into().unwrap());
                let mac_whence = match linux_whence {
                    LINUX_SEEK_SET => libc::SEEK_SET,
                    LINUX_SEEK_CUR => libc::SEEK_CUR,
                    LINUX_SEEK_END => libc::SEEK_END,
                    LINUX_SEEK_DATA => libc::SEEK_DATA,
                    LINUX_SEEK_HOLE => libc::SEEK_HOLE,
                    _ => return Err(LINUX_EINVAL),
                };
                let fd = {
                    let st = self.state();
                    if st.epoch != req_epoch {
                        return Err(LINUX_ESTALE);
                    }
                    st.open_files.get(&fh).ok_or(LINUX_EBADF)?.fd.clone()
                };
                let pos = unsafe { libc::lseek(fd.as_raw_fd(), offset as libc::off_t, mac_whence) };
                if pos < 0 {
                    return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EINVAL)));
                }
                out.extend_from_slice(&(pos as u64).to_le_bytes());
                Ok(())
            }
            FUSE_SETXATTR => {
                if nodeid == ROOT_INODE {
                    return Err(LINUX_EROFS);
                }
                if body.len() < 9 {
                    return Err(LINUX_EINVAL);
                }
                let size = u32::from_le_bytes(body[0..4].try_into().unwrap()) as usize;
                let linux_flags = u32::from_le_bytes(body[4..8].try_into().unwrap());
                if linux_flags & !(LINUX_XATTR_CREATE | LINUX_XATTR_REPLACE) != 0 {
                    return Err(LINUX_EINVAL);
                }
                let rest = &body[8..];
                let nul = rest.iter().position(|&b| b == 0).ok_or(LINUX_EINVAL)?;
                if nul == 0 {
                    return Err(LINUX_EINVAL);
                }
                let name_cs = CString::new(&rest[..nul]).map_err(|_| LINUX_EINVAL)?;
                let val_start = nul + 1;
                if rest.len() < val_start + size {
                    return Err(LINUX_EINVAL);
                }
                let val = &rest[val_start..val_start + size];
                let mut opts: libc::c_int = 0;
                if linux_flags & LINUX_XATTR_CREATE != 0 {
                    opts |= libc::XATTR_CREATE;
                }
                if linux_flags & LINUX_XATTR_REPLACE != 0 {
                    opts |= libc::XATTR_REPLACE;
                }
                let rc = match self.xattr_target(nodeid, req_epoch)? {
                    XattrTarget::Fd(fd) => unsafe {
                        libc::fsetxattr(fd.as_raw_fd(), name_cs.as_ptr(), val.as_ptr().cast(), val.len(), 0, opts)
                    },
                    XattrTarget::ConfinedPath(path, xflags) => {
                        let path_cs = cstr_path(&path)?;
                        unsafe {
                            libc::setxattr(
                                path_cs.as_ptr(),
                                name_cs.as_ptr(),
                                val.as_ptr().cast(),
                                val.len(),
                                0,
                                opts | xflags,
                            )
                        }
                    }
                };
                if rc != 0 {
                    return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                }
                Ok(())
            }
            FUSE_GETXATTR => {
                if nodeid == ROOT_INODE {
                    return Err(LINUX_ENODATA);
                }
                if body.len() < 9 {
                    return Err(LINUX_EINVAL);
                }
                let size = u32::from_le_bytes(body[0..4].try_into().unwrap()) as usize;
                let rest = &body[8..];
                let nul = rest.iter().position(|&b| b == 0).ok_or(LINUX_EINVAL)?;
                if nul == 0 {
                    return Err(LINUX_EINVAL);
                }
                let name_cs = CString::new(&rest[..nul]).map_err(|_| LINUX_EINVAL)?;
                let target = self.xattr_target(nodeid, req_epoch)?;
                if size == 0 {
                    let n = match &target {
                        XattrTarget::Fd(fd) => unsafe {
                            libc::fgetxattr(fd.as_raw_fd(), name_cs.as_ptr(), std::ptr::null_mut(), 0, 0, 0)
                        },
                        XattrTarget::ConfinedPath(path, xflags) => {
                            let path_cs = cstr_path(path)?;
                            unsafe {
                                libc::getxattr(
                                    path_cs.as_ptr(),
                                    name_cs.as_ptr(),
                                    std::ptr::null_mut(),
                                    0,
                                    0,
                                    *xflags,
                                )
                            }
                        }
                    };
                    if n < 0 {
                        return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                    }
                    out.extend_from_slice(&(n as u32).to_le_bytes());
                    out.extend_from_slice(&0u32.to_le_bytes());
                    return Ok(());
                }
                let cap = size.min(XATTR_MAX_SIZE);
                let mut buf = vec![0u8; cap];
                let n = match &target {
                    XattrTarget::Fd(fd) => unsafe {
                        libc::fgetxattr(fd.as_raw_fd(), name_cs.as_ptr(), buf.as_mut_ptr().cast(), buf.len(), 0, 0)
                    },
                    XattrTarget::ConfinedPath(path, xflags) => {
                        let path_cs = cstr_path(path)?;
                        unsafe {
                            libc::getxattr(
                                path_cs.as_ptr(),
                                name_cs.as_ptr(),
                                buf.as_mut_ptr().cast(),
                                buf.len(),
                                0,
                                *xflags,
                            )
                        }
                    }
                };
                if n < 0 {
                    return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                }
                out.extend_from_slice(&buf[..n as usize]);
                Ok(())
            }
            FUSE_LISTXATTR => {
                if nodeid == ROOT_INODE {
                    if body.len() >= 4 && u32::from_le_bytes(body[0..4].try_into().unwrap()) == 0 {
                        out.extend_from_slice(&0u32.to_le_bytes());
                        out.extend_from_slice(&0u32.to_le_bytes());
                    }
                    return Ok(());
                }
                if body.len() < 8 {
                    return Err(LINUX_EINVAL);
                }
                let size = u32::from_le_bytes(body[0..4].try_into().unwrap()) as usize;
                let target = self.xattr_target(nodeid, req_epoch)?;
                if size == 0 {
                    let n = match &target {
                        XattrTarget::Fd(fd) => unsafe {
                            libc::flistxattr(fd.as_raw_fd(), std::ptr::null_mut(), 0, 0)
                        },
                        XattrTarget::ConfinedPath(path, xflags) => {
                            let path_cs = cstr_path(path)?;
                            unsafe {
                                libc::listxattr(path_cs.as_ptr(), std::ptr::null_mut(), 0, *xflags)
                            }
                        }
                    };
                    if n < 0 {
                        return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                    }
                    out.extend_from_slice(&(n as u32).to_le_bytes());
                    out.extend_from_slice(&0u32.to_le_bytes());
                    return Ok(());
                }
                let cap = size.min(XATTR_MAX_SIZE);
                let mut buf = vec![0u8; cap];
                let n = match &target {
                    XattrTarget::Fd(fd) => unsafe {
                        libc::flistxattr(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0)
                    },
                    XattrTarget::ConfinedPath(path, xflags) => {
                        let path_cs = cstr_path(path)?;
                        unsafe {
                            libc::listxattr(path_cs.as_ptr(), buf.as_mut_ptr().cast(), buf.len(), *xflags)
                        }
                    }
                };
                if n < 0 {
                    return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                }
                out.extend_from_slice(&buf[..n as usize]);
                Ok(())
            }
            FUSE_REMOVEXATTR => {
                if nodeid == ROOT_INODE {
                    return Err(LINUX_EROFS);
                }
                let nul = body.iter().position(|&b| b == 0).ok_or(LINUX_EINVAL)?;
                if nul == 0 {
                    return Err(LINUX_EINVAL);
                }
                let name_cs = CString::new(&body[..nul]).map_err(|_| LINUX_EINVAL)?;
                let rc = match self.xattr_target(nodeid, req_epoch)? {
                    XattrTarget::Fd(fd) => unsafe {
                        libc::fremovexattr(fd.as_raw_fd(), name_cs.as_ptr(), 0)
                    },
                    XattrTarget::ConfinedPath(path, xflags) => {
                        let path_cs = cstr_path(&path)?;
                        unsafe {
                            libc::removexattr(path_cs.as_ptr(), name_cs.as_ptr(), xflags)
                        }
                    }
                };
                if rc != 0 {
                    return Err(macos_to_linux_errno(io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)));
                }
                Ok(())
            }
            _ => Err(LINUX_ENOSYS),
        }
    }

    fn reset_state(&self, new_epoch: u64) -> Vec<Arc<OwnedFd>> {
        self.state().reset_to_roots(new_epoch, &self.roots)
    }

    fn read_config_impl(&self, offset: u64, size: usize) -> u64 {
        let mut cfg = [0u8; 40];
        cfg[0..36].copy_from_slice(&self.tag);
        cfg[36..40].copy_from_slice(&1u32.to_le_bytes()); // num_request_queues = 1
        let off = offset as usize;
        let mut val = 0u64;
        for i in 0..size.min(8) {
            if let Some(&b) = cfg.get(off + i) {
                val |= (b as u64) << (i * 8);
            }
        }
        val
    }

    fn execute_chain(&self, queue_idx: usize, chain: &[Desc], mem: &GuestMemory, req_epoch: u64) -> Option<Vec<u8>> {
        const MAX_FUSE_IN_BYTES: usize = 1024 * 1024 + 4096;
        if queue_idx > 1 {
            return None;
        }
        let in_buf = super::virtio::read_chain_bounded(chain, mem, MAX_FUSE_IN_BYTES, true)?;
        self.handle_fuse_at_epoch(&in_buf, req_epoch, false)
    }
}

impl ConcurrentVirtioDevice for VirtioFs {
    fn device_id(&self) -> u32 {
        26
    }

    fn device_features(&self) -> u64 {
        VIRTIO_F_VERSION_1
    }

    fn num_queues(&self) -> usize {
        // 0 = hiprio, 1 = request queue
        2
    }

    fn queue_max(&self) -> u16 {
        VIRTIO_FS_QUEUE_MAX
    }

    fn read_config(&self, offset: u64, size: usize) -> u64 {
        self.read_config_impl(offset, size)
    }

    fn begin_reset(&self, new_epoch: u64) -> Option<Box<dyn Send>> {
        let drained = self.reset_state(new_epoch);
        (!drained.is_empty()).then(|| Box::new(drained) as Box<dyn Send>)
    }

    fn execute_request(&self, queue_idx: usize, req_bytes: &[u8], epoch: u64) -> Option<Vec<u8>> {
        if queue_idx > 1 {
            return None;
        }
        self.handle_fuse_at_epoch(req_bytes, epoch, false)
    }

    fn can_execute_direct_header(
        &self,
        queue_idx: usize,
        req_prefix: &[u8],
        in_bytes: usize,
        out_cap: usize,
    ) -> bool {
        if queue_idx != 1 || req_prefix.len() < 40 || in_bytes < 40 || out_cap < 16 {
            return false;
        }
        let opcode = u32::from_le_bytes(req_prefix[4..8].try_into().unwrap());
        let body_prefix = &req_prefix[40..];
        Self::direct_opcode_and_out_cap_ok(opcode, body_prefix, out_cap)
    }

    fn execute_direct_request(
        &self,
        queue_idx: usize,
        req_bytes: &[u8],
        out_cap: usize,
        epoch: u64,
    ) -> Option<Vec<u8>> {
        if queue_idx != 1 || req_bytes.len() < 40 || out_cap < 16 {
            return None;
        }
        let opcode = u32::from_le_bytes(req_bytes[4..8].try_into().unwrap());
        let nodeid = u64::from_le_bytes(req_bytes[16..24].try_into().unwrap());
        let body = &req_bytes[40..];
        if !Self::direct_opcode_and_out_cap_ok(opcode, body, out_cap)
            || !self.is_direct_safe(opcode, nodeid, body, epoch)
        {
            return None;
        }
        let reply = self.handle_fuse_at_epoch(req_bytes, epoch, true)?;
        // When the vCPU thread runs with `IOPOL_MATERIALIZE_DATALESS_FILES_OFF`,
        // macOS returns `EDEADLK` instead of blocking to download an evicted
        // iCloud/FileProvider object. Decline non-mutating ops on `-EDEADLK` so
        // the guest retries on the async worker pool (which uses default IOPOL).
        if reply.len() >= 8
            && Self::is_direct_readonly_opcode(opcode, body)
            && i32::from_le_bytes(reply[4..8].try_into().unwrap()) == -LINUX_EDEADLK
        {
            return None;
        }
        Some(reply)
    }
}

impl VirtioFs {
    const MAX_DIRECT_IO_BYTES: u32 = 128 * 1024;

    fn dev_matches_local_apfs_root(&self, dev: libc::dev_t) -> bool {
        let want = (1u64 << 63) | u64::from(dev as u32);
        self.roots.iter().any(|r| r.apfs_root_dev.load(Ordering::Acquire) == want)
    }

    fn is_direct_readonly_opcode(opcode: u32, body: &[u8]) -> bool {
        match opcode {
            FUSE_LOOKUP | FUSE_GETATTR | FUSE_READLINK | FUSE_OPENDIR | FUSE_READ | FUSE_READDIR
            | FUSE_READDIRPLUS | FUSE_ACCESS | FUSE_GETXATTR | FUSE_LISTXATTR => true,
            FUSE_OPEN => {
                body.len() >= 4
                    && (u32::from_le_bytes(body[0..4].try_into().unwrap()) & (LINUX_O_CREAT | LINUX_O_TRUNC)) == 0
            }
            _ => false,
        }
    }

    /// Validates that `opcode` is eligible for synchronous vCPU execution, its
    /// payload/request sizes are within the inline threshold, and the caller's
    /// writable guest buffers (`out_cap`) can hold the full reply BEFORE any
    /// host syscall executes.
    fn direct_opcode_and_out_cap_ok(opcode: u32, body: &[u8], out_cap: usize) -> bool {
        const OUT_HDR: usize = 16;
        const ENTRY_OUT: usize = 128;
        const ATTR_OUT: usize = 104;
        const OPEN_OUT: usize = 16;
        const WRITE_OUT: usize = 8;
        const XATTR_OUT: usize = 8;

        match opcode {
            FUSE_LOOKUP | FUSE_SYMLINK | FUSE_MKNOD | FUSE_MKDIR | FUSE_LINK => out_cap >= OUT_HDR + ENTRY_OUT,
            FUSE_GETATTR => out_cap >= OUT_HDR + ATTR_OUT,
            FUSE_SETATTR => {
                // Decline size truncations (`FATTR_SIZE`) to the async worker pool.
                body.len() >= 4
                    && (u32::from_le_bytes(body[0..4].try_into().unwrap()) & FATTR_SIZE) == 0
                    && out_cap >= OUT_HDR + ATTR_OUT
            }
            FUSE_READLINK => out_cap >= OUT_HDR + libc::PATH_MAX as usize,
            FUSE_UNLINK | FUSE_RMDIR | FUSE_FLUSH | FUSE_RELEASE | FUSE_RELEASEDIR | FUSE_ACCESS => {
                out_cap >= OUT_HDR
            }
            FUSE_OPEN => {
                // Decline `O_TRUNC` opens to the async worker pool.
                body.len() >= 4
                    && (u32::from_le_bytes(body[0..4].try_into().unwrap()) & LINUX_O_TRUNC) == 0
                    && out_cap >= OUT_HDR + OPEN_OUT
            }
            FUSE_OPENDIR => out_cap >= OUT_HDR + OPEN_OUT,
            FUSE_CREATE => {
                // New-file creates (even with `O_TRUNC`, as used by `npm ci`
                // and `composer install`) execute inline via optimistic
                // `O_EXCL`; pre-existing files with `O_TRUNC` decline inside
                // `FUSE_CREATE` before any truncation occurs.
                body.len() >= 4 && out_cap >= OUT_HDR + ENTRY_OUT + OPEN_OUT
            }
            FUSE_READ => {
                if body.len() < 20 {
                    return false;
                }
                let size = u32::from_le_bytes(body[16..20].try_into().unwrap());
                size <= Self::MAX_DIRECT_IO_BYTES && out_cap >= OUT_HDR + size as usize
            }
            FUSE_WRITE => {
                if body.len() < 20 {
                    return false;
                }
                let size = u32::from_le_bytes(body[16..20].try_into().unwrap());
                size <= Self::MAX_DIRECT_IO_BYTES && out_cap >= OUT_HDR + WRITE_OUT
            }
            FUSE_READDIR => {
                if body.len() < 20 {
                    return false;
                }
                // Small local APFS directories (`offset == 0`, fitting in one
                // `getattrlistbulk(2)` batch) and cached `FUSE_READDIR` pages
                // (`offset > 0`) execute inline; large directories decline to
                // the async pool inside `snapshot_dir_bulk`.
                let size = u32::from_le_bytes(body[16..20].try_into().unwrap());
                size <= Self::MAX_DIRECT_IO_BYTES && out_cap >= OUT_HDR + size as usize
            }
            FUSE_READDIRPLUS => {
                if body.len() < 20 {
                    return false;
                }
                // Only `offset == 0` small local APFS directories execute inline;
                // `offset > 0` re-stats children live via `fstatat(2)` and stays
                // on the async pool.
                let offset = u64::from_le_bytes(body[8..16].try_into().unwrap());
                let size = u32::from_le_bytes(body[16..20].try_into().unwrap());
                offset == 0 && size <= Self::MAX_DIRECT_IO_BYTES && out_cap >= OUT_HDR + size as usize
            }
            FUSE_GETXATTR | FUSE_LISTXATTR => {
                if body.len() < 4 {
                    return false;
                }
                let size = u32::from_le_bytes(body[0..4].try_into().unwrap());
                if size == 0 {
                    out_cap >= OUT_HDR + XATTR_OUT
                } else {
                    size <= Self::MAX_DIRECT_IO_BYTES && out_cap >= OUT_HDR + size as usize
                }
            }
            _ => false,
        }
    }

    fn direct_child_name(opcode: u32, body: &[u8]) -> Option<&OsStr> {
        let slice = match opcode {
            FUSE_LOOKUP | FUSE_UNLINK | FUSE_RMDIR => body,
            FUSE_SYMLINK => body.split(|&b| b == 0).next()?,
            FUSE_MKDIR | FUSE_LINK => body.get(8..)?,
            FUSE_MKNOD | FUSE_CREATE => body.get(16..)?,
            _ => return None,
        };
        let nul = slice.iter().position(|&b| b == 0).unwrap_or(slice.len());
        if nul == 0 {
            return None;
        }
        Some(OsStr::from_bytes(&slice[..nul]))
    }

    /// Returns `true` only when the target inode(s) live on a confirmed local,
    /// non-removable APFS share root (not `/`, `/Volumes`, submounts, or
    /// `SF_DATALESS` iCloud objects) with no rename in flight on their share root.
    fn is_direct_safe(&self, opcode: u32, nodeid: u64, body: &[u8], req_epoch: u64) -> bool {
        if self.closing.load(Ordering::Acquire) {
            return false;
        }
        if opcode == FUSE_FLUSH {
            // Pure in-memory `-ENOSYS` reply; touches no host filesystem.
            return true;
        }
        let st = self.state_read();
        if st.epoch != req_epoch {
            return false;
        }
        let root_matches_local_apfs = |ridx: usize, dev: libc::dev_t| -> bool {
            let Some(root) = self.roots.get(ridx) else {
                return false;
            };
            let want = (1u64 << 63) | u64::from(dev as u32);
            root.apfs_root_dev.load(Ordering::Acquire) == want
        };

        let root_is_direct_ready = |r: &ShareRoot| -> bool {
            r.apfs_root_dev.load(Ordering::Acquire) != 0 && (r.ns_gen.load(Ordering::Acquire) & 1) == 0
        };

        let submounts = cached_submounts();

        let alias_touches_submount =
            |ridx: usize, rel: &Path, child: Option<&OsStr>, check_descendants: bool| -> bool {
                let root = &self.roots[ridx];
                let root_mnton = root.root_mnton.get().map(PathBuf::as_path);
                if let Some(root_comps) = root.canonical_comps.get() {
                    if !root_has_candidate_submount(root_mnton, root_comps, &submounts) {
                        return false;
                    }
                    // Zero-allocation streaming check over `(root_comps, rel, child)`.
                    return path_parts_touch_submount(
                        root_mnton,
                        root_comps,
                        rel,
                        child,
                        &submounts,
                        check_descendants,
                    );
                }
                let base = root
                    .canonical_dir
                    .get()
                    .map(PathBuf::as_path)
                    .unwrap_or_else(|| root.dir.as_path());
                let mut full = if rel.as_os_str().is_empty() {
                    base.to_path_buf()
                } else {
                    base.join(rel)
                };
                if let Some(name) = child {
                    full.push(name);
                }
                if check_descendants {
                    path_touches_or_contains_submount(root_mnton, &full, &submounts)
                } else {
                    path_touches_submount(root_mnton, &full, &submounts)
                }
            };

        let is_cold_readdir = matches!(opcode, FUSE_READDIR | FUSE_READDIRPLUS)
            && body.len() >= 16
            && u64::from_le_bytes(body[8..16].try_into().unwrap()) == 0;

        let node_is_local_apfs = |nid: u64| -> bool {
            if nid == ROOT_INODE {
                // Synthetic virtual root: `GETATTR` is pure in-memory; for
                // `LOOKUP(ROOT_INODE, name)` check only the named share root so
                // excluding `/Volumes` never penalizes `/Users` or `/tmp`.
                if opcode == FUSE_GETATTR {
                    return true;
                }
                if opcode == FUSE_LOOKUP {
                    if let Some(child_name) = Self::direct_child_name(opcode, body) {
                        if let Some(root) = self.roots.iter().find(|r| OsStr::new(&r.name) == child_name) {
                            return root_is_direct_ready(root);
                        }
                        // Unknown share name returns ENOENT in memory without host I/O.
                        return true;
                    }
                    return false;
                }
                return !self.roots.is_empty() && self.roots.iter().all(root_is_direct_ready);
            }
            let Some(e) = st.inodes.get(&nid) else {
                return false;
            };
            if e.dead || e.dataless {
                return false;
            }
            let Some((dev, _)) = e.host_key else {
                return false;
            };
            if e.paths.is_empty() {
                return false;
            }
            // Require every alias to stay on its share root's own opened local
            // non-removable APFS volume, have no rename in flight on that root,
            // and neither equal nor sit underneath any nested mountpoint (and
            // for cold directory listings, contain no child mountpoints).
            e.paths.iter().all(|(ridx, rel)| {
                root_matches_local_apfs(*ridx, dev)
                    && (self.roots[*ridx].ns_gen.load(Ordering::Acquire) & 1) == 0
                    && !alias_touches_submount(*ridx, rel, None, is_cold_readdir)
            })
        };

        if matches!(opcode, FUSE_READ | FUSE_WRITE | FUSE_RELEASE) {
            if body.len() < 8 {
                return false;
            }
            let fh = u64::from_le_bytes(body[0..8].try_into().unwrap());
            return st.open_files.get(&fh).is_some_and(|of| of.direct_safe);
        }

        let primary_nid = match opcode {
            FUSE_READDIR | FUSE_READDIRPLUS => {
                if body.len() < 16 {
                    return false;
                }
                let fh = u64::from_le_bytes(body[0..8].try_into().unwrap());
                let offset = u64::from_le_bytes(body[8..16].try_into().unwrap());
                match st.open_dirs.get(&fh) {
                    Some(od) if offset == 0 => {
                        if od.nodeid == ROOT_INODE {
                            return false;
                        }
                        od.nodeid
                    }
                    Some(od) if opcode == FUSE_READDIR && !od.snap.is_empty() => od.nodeid,
                    _ => return false,
                }
            }
            FUSE_RELEASEDIR => {
                if body.len() < 8 {
                    return false;
                }
                let fh = u64::from_le_bytes(body[0..8].try_into().unwrap());
                match st.open_dirs.get(&fh) {
                    Some(od) => od.nodeid,
                    None => return false,
                }
            }
            _ => nodeid,
        };
        if !node_is_local_apfs(primary_nid) {
            return false;
        }
        if opcode == FUSE_LINK {
            if body.len() < 8 {
                return false;
            }
            let other_nid = u64::from_le_bytes(body[0..8].try_into().unwrap());
            if !node_is_local_apfs(other_nid) {
                return false;
            }
        }

        // For child-path operations under a non-root directory, decline if any
        // alias+child equals or sits under an active macOS submount (matched
        // case-insensitively and with Unicode non-ASCII caution) so `fstatat(2)`
        // on the vCPU never crosses into a remote or removable mount.
        if primary_nid != ROOT_INODE
            && let Some(child_name) = Self::direct_child_name(opcode, body)
            && let Some(e) = st.inodes.get(&primary_nid)
        {
            for (ridx, rel) in &e.paths {
                if alias_touches_submount(*ridx, rel, Some(child_name), false) {
                    return false;
                }
            }
        }
        true
    }
}

impl VirtioDevice for VirtioFs {
    fn device_id(&self) -> u32 {
        26
    }

    fn device_features(&self) -> u64 {
        VIRTIO_F_VERSION_1
    }

    fn num_queues(&self) -> usize {
        // 0 = hiprio, 1 = request queue
        2
    }

    fn queue_max(&self) -> u16 {
        VIRTIO_FS_QUEUE_MAX
    }

    fn read_config(&self, offset: u64, size: usize) -> u64 {
        self.read_config_impl(offset, size)
    }

    fn reset(&mut self) {
        let next_epoch = self.state().epoch.wrapping_add(1);
        let drained = self.reset_state(next_epoch);
        drop(drained);
    }

    fn handle_queue(&mut self, queue_idx: usize, q: &mut VirtQueue, mem: &GuestMemory) -> bool {
        if queue_idx > 1 {
            return false;
        }
        let epoch = self.state().epoch;
        let mut signaled = false;
        while let Some(head) = q.pop_avail(mem) {
            let chain = q.collect_chain(mem, head);
            let written = self
                .execute_chain(queue_idx, &chain, mem, epoch)
                .map(|reply| super::virtio::write_chain_checked(&chain, mem, &reply).0)
                .unwrap_or(0);
            q.push_used(mem, head, written);
            signaled = true;
        }
        signaled
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ShareDir;

    fn make_hdr(opcode: u32, unique: u64, nodeid: u64, body: &[u8]) -> Vec<u8> {
        let len = (40 + body.len()) as u32;
        let mut v = Vec::with_capacity(len as usize);
        v.extend_from_slice(&len.to_le_bytes());
        v.extend_from_slice(&opcode.to_le_bytes());
        v.extend_from_slice(&unique.to_le_bytes());
        v.extend_from_slice(&nodeid.to_le_bytes());
        v.extend_from_slice(&[0u8; 16]);
        v.extend_from_slice(body);
        v
    }

    /// Files belong to whoever asks, as Apple's server has it: the one it
    /// looks up, the one it makes, and the attributes read again later.
    #[test]
    fn every_reply_says_the_caller_owns_the_file() {
        let dir = std::env::temp_dir().join(format!("kiri-hvf-fs-owner-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("f"), b"x").unwrap();
        let fs = VirtioFs::new(Share { tag: "kiri-mac".to_owned(), dirs: vec![ShareDir { name: "proj".to_owned(), dir: dir.clone(), read_only: false }] });
        let ask = |opcode, nodeid, uid: u32, gid: u32, body: &[u8]| {
            let mut req = make_hdr(opcode, 1, nodeid, body);
            req[24..28].copy_from_slice(&uid.to_le_bytes());
            req[28..32].copy_from_slice(&gid.to_le_bytes());
            let rep = fs.handle_fuse(&req).unwrap();
            assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0, "opcode {opcode}");
            rep[16..].to_vec()
        };
        let u32_at = |b: &[u8], at: usize| u32::from_le_bytes(b[at..at + 4].try_into().unwrap());
        // fuse_entry_out: 40 bytes, then fuse_attr; fuse_attr_out: 16, then it.
        // uid and gid are 68 and 72 bytes into fuse_attr.
        let owner = |b: &[u8], attr: usize| (u32_at(b, attr + 68), u32_at(b, attr + 72));
        let rep = ask(FUSE_LOOKUP, ROOT_INODE, 0, 0, b"proj\0");
        let proj = u64::from_le_bytes(rep[0..8].try_into().unwrap());
        let rep = ask(FUSE_LOOKUP, proj, 1000, 1001, b"f\0");
        assert_eq!(owner(&rep, 40), (1000, 1001));
        let f = u64::from_le_bytes(rep[0..8].try_into().unwrap());
        assert_eq!(owner(&ask(FUSE_GETATTR, f, 0, 0, &[0u8; 16]), 16), (0, 0));
        assert_eq!(owner(&ask(FUSE_GETATTR, f, 33, 34, &[0u8; 16]), 16), (33, 34));
        let mut mkdir = 0o755u32.to_le_bytes().to_vec();
        mkdir.extend_from_slice(&[0u8; 4]);
        mkdir.extend_from_slice(b"d\0");
        assert_eq!(owner(&ask(FUSE_MKDIR, proj, 5, 6, &mkdir), 40), (5, 6));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn translates_macos_errnos_and_linux_open_flags() {
        assert_eq!(macos_to_linux_errno(libc::ENOTEMPTY), LINUX_ENOTEMPTY);
        assert_eq!(macos_to_linux_errno(libc::EAGAIN), LINUX_EAGAIN);
        assert_eq!(macos_to_linux_errno(libc::ENOSYS), LINUX_ENOSYS);
        let mf = linux_to_macos_open_flags(2 | LINUX_O_CREAT | LINUX_O_TRUNC | LINUX_O_NOFOLLOW);
        assert_ne!(mf & libc::O_RDWR, 0);
        assert_ne!(mf & libc::O_CREAT, 0);
        assert_ne!(mf & libc::O_TRUNC, 0);
        assert_ne!(mf & libc::O_NOFOLLOW, 0);
    }

    #[test]
    fn virtio_fs_virtual_root_lookup_and_read_write_roundtrip() {
        let dir = std::env::temp_dir().join(format!("kiri-hvf-fs-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("hello.txt"), b"from-mac").unwrap();

        let fs = VirtioFs::new(Share {
            tag: "kiri-mac".to_owned(),
            dirs: vec![ShareDir { name: "proj".to_owned(), dir: dir.clone(), read_only: false }],
        });

        // Lookup synthetic root -> "proj"
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 1, ROOT_INODE, b"proj\0")).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let proj_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());

        // Lookup "hello.txt" under "proj"
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 2, proj_ino, b"hello.txt\0")).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let file_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());

        // Open and read "hello.txt"
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPEN, 3, file_ino, &[0u8; 8])).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let fh = u64::from_le_bytes(rep[16..24].try_into().unwrap());

        let mut read_in = Vec::new();
        read_in.extend_from_slice(&fh.to_le_bytes());
        read_in.extend_from_slice(&0u64.to_le_bytes());
        read_in.extend_from_slice(&64u32.to_le_bytes());
        read_in.extend_from_slice(&[0u8; 20]);
        let rep = fs.handle_fuse(&make_hdr(FUSE_READ, 4, file_ino, &read_in)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        assert_eq!(&rep[16..], b"from-mac");

        // Writing inside synthetic root must be rejected with -EROFS
        let rep = fs.handle_fuse(&make_hdr(FUSE_UNLINK, 5, ROOT_INODE, b"proj\0")).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_EROFS);

        // Hard link shares the same FUSE nodeid (#1073 Scenario 7)
        std::fs::hard_link(dir.join("hello.txt"), dir.join("hello-hl.txt")).unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 6, proj_ino, b"hello-hl.txt\0")).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let hl_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        assert_eq!(hl_ino, file_ino);

        // Atomic safe-write rename replaces the file with a new host inode -> new FUSE nodeid (#1073)
        std::fs::write(dir.join(".hello.tmp"), b"replaced").unwrap();
        std::fs::rename(dir.join(".hello.tmp"), dir.join("hello.txt")).unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 7, proj_ino, b"hello.txt\0")).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let new_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        assert_ne!(new_ino, file_ino);

        // Host directory rename (`mv a b`) rewrites cached descendant paths (#1044)
        std::fs::create_dir_all(dir.join("a/sub")).unwrap();
        std::fs::write(dir.join("a/sub/g"), b"deep").unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 8, proj_ino, b"a\0")).unwrap();
        let a_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 9, a_ino, b"sub\0")).unwrap();
        let sub_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        std::fs::rename(dir.join("a"), dir.join("b")).unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 10, proj_ino, b"b\0")).unwrap();
        assert_eq!(u64::from_le_bytes(rep[16..24].try_into().unwrap()), a_ino);
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 11, sub_ino, b"g\0")).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);

        // OPENDIR snapshots lazily at READDIR(offset=0), so concurrent creates
        // after OPENDIR are visible when listing starts.
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPENDIR, 12, proj_ino, &[0u8; 8])).unwrap();
        let dfh = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        std::fs::write(dir.join("after-opendir.txt"), b"x").unwrap();
        let mut rd_in = Vec::new();
        rd_in.extend_from_slice(&dfh.to_le_bytes());
        rd_in.extend_from_slice(&0u64.to_le_bytes());
        rd_in.extend_from_slice(&4096u32.to_le_bytes());
        let rep = fs.handle_fuse(&make_hdr(FUSE_READDIR, 13, proj_ino, &rd_in)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        assert!(rep[16..].windows(b"after-opendir.txt".len()).any(|w| w == b"after-opendir.txt"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn virtio_fs_xattrs_rename2_and_dead_node_safety() {
        assert_eq!(macos_to_linux_errno(libc::ENOTSUP), LINUX_EOPNOTSUPP);
        assert_eq!(macos_to_linux_errno(libc::ERANGE), LINUX_ERANGE);

        let dir = std::env::temp_dir().join(format!("kiri-hvf-fs-xattr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), b"alpha").unwrap();
        std::fs::write(dir.join("b.txt"), b"beta").unwrap();
        std::os::unix::fs::symlink("a.txt", dir.join("lnk")).unwrap();

        let fs = VirtioFs::new(Share {
            tag: "kiri-mac".to_owned(),
            dirs: vec![ShareDir { name: "proj".to_owned(), dir: dir.clone(), read_only: false }],
        });
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 1, ROOT_INODE, b"proj\0")).unwrap();
        let proj_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 2, proj_ino, b"a.txt\0")).unwrap();
        let a_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 3, proj_ino, b"b.txt\0")).unwrap();
        let b_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 4, proj_ino, b"lnk\0")).unwrap();
        let lnk_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());

        // 1. SETXATTR with XATTR_CREATE succeeds once, fails EEXIST second time;
        //    XATTR_REPLACE updates existing value and fails ENODATA on missing attr.
        let make_setx = |name: &[u8], val: &[u8], flags: u32| {
            let mut b = Vec::new();
            b.extend_from_slice(&(val.len() as u32).to_le_bytes());
            b.extend_from_slice(&flags.to_le_bytes());
            b.extend_from_slice(name);
            b.push(0);
            b.extend_from_slice(val);
            b
        };
        let rep = fs.handle_fuse(&make_hdr(FUSE_SETXATTR, 10, a_ino, &make_setx(b"trusted.kiri.owner", b"1000:1000", LINUX_XATTR_CREATE))).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let rep = fs.handle_fuse(&make_hdr(FUSE_SETXATTR, 11, a_ino, &make_setx(b"trusted.kiri.owner", b"2000:2000", LINUX_XATTR_CREATE))).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_EEXIST);
        let rep = fs.handle_fuse(&make_hdr(FUSE_SETXATTR, 12, a_ino, &make_setx(b"trusted.kiri.owner", b"1001:1001", LINUX_XATTR_REPLACE))).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let rep = fs.handle_fuse(&make_hdr(FUSE_SETXATTR, 13, a_ino, &make_setx(b"user.missing", b"x", LINUX_XATTR_REPLACE))).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_ENODATA);

        // Symlink XATTR_NOFOLLOW stores on symlink itself, leaving a.txt unchanged.
        let rep = fs.handle_fuse(&make_hdr(FUSE_SETXATTR, 14, lnk_ino, &make_setx(b"trusted.kiri.owner", b"1005:1005", 0))).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);

        // 2. GETXATTR size-0 query, ERANGE on tiny buffer, exact read.
        let make_getx = |name: &[u8], size: u32| {
            let mut b = Vec::new();
            b.extend_from_slice(&size.to_le_bytes());
            b.extend_from_slice(&0u32.to_le_bytes());
            b.extend_from_slice(name);
            b.push(0);
            b
        };
        let rep = fs.handle_fuse(&make_hdr(FUSE_GETXATTR, 15, a_ino, &make_getx(b"trusted.kiri.owner", 0))).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        assert_eq!(u32::from_le_bytes(rep[16..20].try_into().unwrap()), 9);
        let rep = fs.handle_fuse(&make_hdr(FUSE_GETXATTR, 16, a_ino, &make_getx(b"trusted.kiri.owner", 4))).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_ERANGE);
        let rep = fs.handle_fuse(&make_hdr(FUSE_GETXATTR, 17, a_ino, &make_getx(b"trusted.kiri.owner", 9))).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        assert_eq!(&rep[16..], b"1001:1001");
        let rep = fs.handle_fuse(&make_hdr(FUSE_GETXATTR, 18, lnk_ino, &make_getx(b"trusted.kiri.owner", 16))).unwrap();
        assert_eq!(&rep[16..], b"1005:1005");

        // 3. LISTXATTR size-0 + exact read + ERANGE, then REMOVEXATTR.
        let rep = fs.handle_fuse(&make_hdr(FUSE_LISTXATTR, 19, a_ino, &[0u8; 8])).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let list_sz = u32::from_le_bytes(rep[16..20].try_into().unwrap());
        assert!(list_sz >= b"trusted.kiri.owner\0".len() as u32);
        let mut lsmall = [0u8; 8];
        lsmall[0..4].copy_from_slice(&4u32.to_le_bytes());
        let rep = fs.handle_fuse(&make_hdr(FUSE_LISTXATTR, 20, a_ino, &lsmall)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_ERANGE);
        let mut lexact = [0u8; 8];
        lexact[0..4].copy_from_slice(&list_sz.to_le_bytes());
        let rep = fs.handle_fuse(&make_hdr(FUSE_LISTXATTR, 21, a_ino, &lexact)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        assert!(rep[16..].windows(b"trusted.kiri.owner\0".len()).any(|w| w == b"trusted.kiri.owner\0"));

        let rep = fs.handle_fuse(&make_hdr(FUSE_REMOVEXATTR, 22, a_ino, b"trusted.kiri.owner\0")).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let rep = fs.handle_fuse(&make_hdr(FUSE_GETXATTR, 23, a_ino, &make_getx(b"trusted.kiri.owner", 0))).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_ENODATA);

        // 4. RENAME2 RENAME_NOREPLACE must NOT overwrite existing target.
        let make_rename2 = |newdir: u64, flags: u32, oldn: &[u8], newn: &[u8]| {
            let mut b = Vec::new();
            b.extend_from_slice(&newdir.to_le_bytes());
            b.extend_from_slice(&flags.to_le_bytes());
            b.extend_from_slice(&0u32.to_le_bytes());
            b.extend_from_slice(oldn);
            b.push(0);
            b.extend_from_slice(newn);
            b.push(0);
            b
        };
        let rep = fs.handle_fuse(&make_hdr(FUSE_RENAME2, 24, proj_ino, &make_rename2(proj_ino, LINUX_RENAME_NOREPLACE, b"a.txt", b"b.txt"))).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_EEXIST);
        assert_eq!(std::fs::read(dir.join("b.txt")).unwrap(), b"beta");

        // 5. RENAME2 RENAME_EXCHANGE atomically swaps contents and updates cached paths.
        let rep = fs.handle_fuse(&make_hdr(FUSE_RENAME2, 25, proj_ino, &make_rename2(proj_ino, LINUX_RENAME_EXCHANGE, b"a.txt", b"b.txt"))).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        assert_eq!(std::fs::read(dir.join("a.txt")).unwrap(), b"beta");
        assert_eq!(std::fs::read(dir.join("b.txt")).unwrap(), b"alpha");

        // 6. Overwriting rename marks overwritten target inode dead so GETATTR returns -ENOENT.
        let rep = fs.handle_fuse(&make_hdr(FUSE_RENAME2, 26, proj_ino, &make_rename2(proj_ino, 0, b"a.txt", b"b.txt"))).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let rep = fs.handle_fuse(&make_hdr(FUSE_GETATTR, 27, a_ino, &[0u8; 16])).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_ENOENT);
        let rep = fs.handle_fuse(&make_hdr(FUSE_GETATTR, 28, b_ino, &[0u8; 16])).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);

        // 7. Unsupported RENAME2 flag returns -EINVAL (never -ENOSYS, which would disable rename2).
        let rep = fs.handle_fuse(&make_hdr(FUSE_RENAME2, 29, proj_ino, &make_rename2(proj_ino, 0x80, b"b.txt", b"c.txt"))).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_EINVAL);

        // 8. Renaming between two hard links to the same inode is a no-op and keeps the inode live.
        std::fs::hard_link(dir.join("b.txt"), dir.join("b_hl.txt")).unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_RENAME2, 30, proj_ino, &make_rename2(proj_ino, 0, b"b.txt", b"b_hl.txt"))).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let rep = fs.handle_fuse(&make_hdr(FUSE_GETATTR, 31, b_ino, &[0u8; 16])).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        std::fs::remove_file(dir.join("b_hl.txt")).unwrap();

        // 9. UNLINK marks the unlinked file's node dead so a new file at the same path cannot alias it.
        let rep = fs.handle_fuse(&make_hdr(FUSE_UNLINK, 32, proj_ino, b"b.txt\0")).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        std::fs::write(dir.join("b.txt"), b"recreated").unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_GETATTR, 33, b_ino, &[0u8; 16])).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_ENOENT);

        // 10. RMDIR marks the removed directory's node dead.
        std::fs::create_dir(dir.join("sub")).unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 34, proj_ino, b"sub\0")).unwrap();
        let sub_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_RMDIR, 35, proj_ino, b"sub\0")).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        std::fs::create_dir(dir.join("sub")).unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_GETATTR, 36, sub_ino, &[0u8; 16])).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_ENOENT);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn virtio_fs_blocks_hardlink_symlink_escape_and_fifo_hang() {
        let base = std::env::temp_dir().join(format!("kiri-hvf-fs-escape-{}", std::process::id()));
        let share_dir = base.join("share");
        let secret_file = base.join("host-secret.txt");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&share_dir).unwrap();
        std::fs::write(&secret_file, b"TOP-SECRET-HOST-KEY").unwrap();
        std::fs::write(share_dir.join("a"), b"original-data").unwrap();

        let fs = VirtioFs::new(Share {
            tag: "kiri-mac".to_owned(),
            dirs: vec![ShareDir { name: "proj".to_owned(), dir: share_dir.clone(), read_only: false }],
        });

        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 1, ROOT_INODE, b"proj\0")).unwrap();
        let proj_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 2, proj_ino, b"a\0")).unwrap();
        let a_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());

        // LINK a -> h, UNLINK h, SYMLINK h -> host secret outside share.
        let mut link_body = a_ino.to_le_bytes().to_vec();
        link_body.extend_from_slice(b"h\0");
        let rep = fs.handle_fuse(&make_hdr(FUSE_LINK, 3, proj_ino, &link_body)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);

        let rep = fs.handle_fuse(&make_hdr(FUSE_UNLINK, 4, proj_ino, b"h\0")).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);

        let mut sym_body = b"h\0".to_vec();
        sym_body.extend_from_slice(secret_file.as_os_str().as_bytes());
        sym_body.push(0);
        let rep = fs.handle_fuse(&make_hdr(FUSE_SYMLINK, 5, proj_ino, &sym_body)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);

        // OPEN + READ on node `a` must read `a` ("original-data") or fail, NEVER read the host secret!
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPEN, 6, a_ino, &[0u8; 8])).unwrap();
        let err = i32::from_le_bytes(rep[4..8].try_into().unwrap());
        if err == 0 {
            let fh = u64::from_le_bytes(rep[16..24].try_into().unwrap());
            let mut read_in = Vec::new();
            read_in.extend_from_slice(&fh.to_le_bytes());
            read_in.extend_from_slice(&0u64.to_le_bytes());
            read_in.extend_from_slice(&64u32.to_le_bytes());
            read_in.extend_from_slice(&[0u8; 20]);
            let rrep = fs.handle_fuse(&make_hdr(FUSE_READ, 7, a_ino, &read_in)).unwrap();
            assert_eq!(i32::from_le_bytes(rrep[4..8].try_into().unwrap()), 0);
            assert_eq!(&rrep[16..], b"original-data", "node `a` must not follow replaced symlink `h`");
            let _ = fs.handle_fuse(&make_hdr(FUSE_RELEASE, 8, a_ino, &fh.to_le_bytes()));
        }

        // SETATTR size=0 on node `a` must NEVER truncate the outside secret file!
        let mut setattr_body = vec![0u8; 88];
        setattr_body[0..4].copy_from_slice(&FATTR_SIZE.to_le_bytes());
        let _ = fs.handle_fuse(&make_hdr(FUSE_SETATTR, 9, a_ino, &setattr_body));
        assert_eq!(
            std::fs::read(&secret_file).unwrap(),
            b"TOP-SECRET-HOST-KEY",
            "SETATTR on node `a` must never touch outside symlink target"
        );

        // Direct path swap on host: replace a file with a symlink to outside secret while cached.
        std::fs::write(share_dir.join("victim"), b"safe").unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 10, proj_ino, b"victim\0")).unwrap();
        let victim_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        std::fs::remove_file(share_dir.join("victim")).unwrap();
        std::os::unix::fs::symlink(&secret_file, share_dir.join("victim")).unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPEN, 11, victim_ino, &[0u8; 8])).unwrap();
        assert_ne!(
            i32::from_le_bytes(rep[4..8].try_into().unwrap()),
            0,
            "OPEN must refuse symlink replacement at cached path"
        );
        let _ = fs.handle_fuse(&make_hdr(FUSE_SETATTR, 12, victim_ino, &setattr_body));
        assert_eq!(
            std::fs::read(&secret_file).unwrap(),
            b"TOP-SECRET-HOST-KEY",
            "SETATTR must refuse symlink replacement at cached path"
        );

        // FIFO swap on host: OPEN on cached path replaced with a FIFO must NOT block!
        std::fs::write(share_dir.join("pipe_victim"), b"safe").unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 13, proj_ino, b"pipe_victim\0")).unwrap();
        let pv_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        std::fs::remove_file(share_dir.join("pipe_victim")).unwrap();
        let fifo_cs = cstr_path(&share_dir.join("pipe_victim")).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo_cs.as_ptr(), 0o600) }, 0);
        let (tx, rx) = std::sync::mpsc::channel();
        let share_dir_clone = share_dir.clone();
        std::thread::spawn(move || {
            let rep = fs.handle_fuse(&make_hdr(FUSE_OPEN, 14, pv_ino, &[0u8; 8])).unwrap();
            let _ = tx.send(i32::from_le_bytes(rep[4..8].try_into().unwrap()));
            drop(share_dir_clone);
        });
        let err = rx
            .recv_timeout(std::time::Duration::from_millis(500))
            .expect("OPEN on host-swapped FIFO blocked the host thread");
        assert_ne!(err, 0, "OPEN on host-swapped FIFO must return an error");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn virtio_fs_lseek_translates_linux_seek_data_and_seek_hole() {
        let dir = std::env::temp_dir().join(format!("kiri-hvf-fs-lseek-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Create a sparse file: 1 MiB of real data followed by a 1 MiB hole.
        {
            use std::io::Write;
            let mut f = std::fs::File::create(dir.join("sparse.bin")).unwrap();
            f.write_all(&vec![0x5Au8; 1024 * 1024]).unwrap();
            f.set_len(2 * 1024 * 1024).unwrap();
        }

        let mut fs = VirtioFs::new(Share {
            tag: "kiri-mac".to_owned(),
            dirs: vec![ShareDir { name: "proj".to_owned(), dir: dir.clone(), read_only: false }],
        });
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 1, ROOT_INODE, b"proj\0")).unwrap();
        let proj_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 2, proj_ino, b"sparse.bin\0")).unwrap();
        let file_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPEN, 3, file_ino, &[0u8; 8])).unwrap();
        let fh = u64::from_le_bytes(rep[16..24].try_into().unwrap());

        let lseek = |fs: &mut VirtioFs, offset: i64, linux_whence: u32| {
            let mut body = Vec::new();
            body.extend_from_slice(&fh.to_le_bytes());
            body.extend_from_slice(&offset.to_le_bytes());
            body.extend_from_slice(&linux_whence.to_le_bytes());
            body.extend_from_slice(&0u32.to_le_bytes());
            let rep = fs.handle_fuse(&make_hdr(FUSE_LSEEK, 4, file_ino, &body)).unwrap();
            let err = i32::from_le_bytes(rep[4..8].try_into().unwrap());
            if err != 0 {
                Err(err)
            } else {
                Ok(u64::from_le_bytes(rep[16..24].try_into().unwrap()))
            }
        };

        // Linux SEEK_DATA = 3 -> data starts at offset 0.
        assert_eq!(lseek(&mut fs, 0, 3), Ok(0), "Linux SEEK_DATA(0) must return 0, not first hole");
        // Linux SEEK_HOLE = 4 -> first hole starts at >= 1 MiB.
        let hole_off = lseek(&mut fs, 0, 4).expect("Linux SEEK_HOLE(0) must succeed");
        assert!(
            hole_off >= 1024 * 1024,
            "Linux SEEK_HOLE(0) must return >= 1 MiB, got {hole_off}"
        );
        // Unknown whence must return -EINVAL.
        assert_eq!(lseek(&mut fs, 0, 99), Err(-LINUX_EINVAL));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn virtio_fs_open_unlinked_file_supports_getattr_setattr_and_io() {
        let dir = std::env::temp_dir().join(format!("kiri-hvf-fs-unlink-open-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let fs = VirtioFs::new(Share {
            tag: "kiri-mac".to_owned(),
            dirs: vec![ShareDir { name: "proj".to_owned(), dir: dir.clone(), read_only: false }],
        });
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 1, ROOT_INODE, b"proj\0")).unwrap();
        let proj_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());

        // CREATE "tmp.dat" (O_RDWR)
        let mut create_body = Vec::new();
        create_body.extend_from_slice(&2u32.to_le_bytes()); // O_RDWR
        create_body.extend_from_slice(&0o644u32.to_le_bytes());
        create_body.extend_from_slice(&0u32.to_le_bytes());
        create_body.extend_from_slice(&0u32.to_le_bytes());
        create_body.extend_from_slice(b"tmp.dat\0");
        let rep = fs.handle_fuse(&make_hdr(FUSE_CREATE, 2, proj_ino, &create_body)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let file_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let fh = u64::from_le_bytes(rep[16 + 128..16 + 136].try_into().unwrap());

        // WRITE "hello world"
        let mut wbody = Vec::new();
        wbody.extend_from_slice(&fh.to_le_bytes());
        wbody.extend_from_slice(&0u64.to_le_bytes());
        wbody.extend_from_slice(&11u32.to_le_bytes());
        wbody.extend_from_slice(&[0u8; 20]);
        wbody.extend_from_slice(b"hello world");
        let rep = fs.handle_fuse(&make_hdr(FUSE_WRITE, 3, file_ino, &wbody)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);

        // UNLINK "tmp.dat" while still open.
        let rep = fs.handle_fuse(&make_hdr(FUSE_UNLINK, 4, proj_ino, b"tmp.dat\0")).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);

        // GETATTR without FUSE_GETATTR_FH must still succeed while an open handle exists.
        let rep = fs.handle_fuse(&make_hdr(FUSE_GETATTR, 5, file_ino, &[0u8; 16])).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0, "GETATTR without fh on open unlinked file");
        let sz = u64::from_le_bytes(rep[16 + 24..16 + 32].try_into().unwrap());
        assert_eq!(sz, 11);

        // SETATTR with FATTR_SIZE | FATTR_MODE | FATTR_FH (bit 6) must succeed on open unlinked file.
        const TEST_FATTR_FH: u32 = 1 << 6;
        let mut sbody = vec![0u8; 88];
        sbody[0..4].copy_from_slice(&(FATTR_SIZE | FATTR_MODE | TEST_FATTR_FH).to_le_bytes());
        sbody[8..16].copy_from_slice(&fh.to_le_bytes());
        sbody[16..24].copy_from_slice(&5u64.to_le_bytes());
        sbody[68..72].copy_from_slice(&0o600u32.to_le_bytes());
        let rep = fs.handle_fuse(&make_hdr(FUSE_SETATTR, 6, file_ino, &sbody)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0, "SETATTR on open unlinked file");
        let new_sz = u64::from_le_bytes(rep[16 + 24..16 + 32].try_into().unwrap());
        assert_eq!(new_sz, 5);

        // READ returns truncated "hello".
        let mut rbody = Vec::new();
        rbody.extend_from_slice(&fh.to_le_bytes());
        rbody.extend_from_slice(&0u64.to_le_bytes());
        rbody.extend_from_slice(&64u32.to_le_bytes());
        rbody.extend_from_slice(&[0u8; 20]);
        let rep = fs.handle_fuse(&make_hdr(FUSE_READ, 7, file_ino, &rbody)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        assert_eq!(&rep[16..], b"hello");

        // RELEASE closes the last handle; GETATTR must now return -ENOENT.
        let rep = fs.handle_fuse(&make_hdr(FUSE_RELEASE, 8, file_ino, &fh.to_le_bytes())).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let rep = fs.handle_fuse(&make_hdr(FUSE_GETATTR, 9, file_ino, &[0u8; 16])).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_ENOENT);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn virtio_fs_fsync_errors_o_append_umask_mknod_fallocate_and_stable_ino() {
        // Extended macOS -> Linux errno table
        assert_eq!(macos_to_linux_errno(libc::EDEADLK), 35);
        assert_eq!(macos_to_linux_errno(libc::ENOLCK), 37);
        assert_eq!(macos_to_linux_errno(libc::EOVERFLOW), 75);
        assert_eq!(macos_to_linux_errno(libc::EILSEQ), 84);
        assert_eq!(macos_to_linux_errno(libc::ESTALE), 116);

        let dir = std::env::temp_dir().join(format!("kiri-hvf-fs-misc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let fs = VirtioFs::new(Share {
            tag: "kiri-mac".to_owned(),
            dirs: vec![ShareDir { name: "proj".to_owned(), dir: dir.clone(), read_only: false }],
        });
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 1, ROOT_INODE, b"proj\0")).unwrap();
        let proj_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());

        // 1. FUSE_FSYNC on a non-fsyncable fd (pipe) must return an error, not 0.
        let mut fds = [0i32; 2];
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let pipe_r = unsafe { OwnedFd::from_raw_fd(fds[0]) };
        let _pipe_w = unsafe { OwnedFd::from_raw_fd(fds[1]) };
        let bad_fh = 9999u64;
        fs.state().open_files.insert(
            bad_fh,
            OpenFile {
                fd: Arc::new(pipe_r),
                nodeid: proj_ino,
                writable: false,
                append: false,
                is_apfs: false,
                direct_safe: false,
            },
        );
        let rep = fs.handle_fuse(&make_hdr(FUSE_FSYNC, 2, proj_ino, &bad_fh.to_le_bytes())).unwrap();
        assert_ne!(
            i32::from_le_bytes(rep[4..8].try_into().unwrap()),
            0,
            "FUSE_FSYNC must propagate fsync() failure"
        );
        fs.state().open_files.remove(&bad_fh);
        // FUSE_FSYNC on unknown fh must return -EBADF.
        let rep = fs.handle_fuse(&make_hdr(FUSE_FSYNC, 3, proj_ino, &bad_fh.to_le_bytes())).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_EBADF);
        // FUSE_FSYNCDIR on unknown fh must return -EBADF.
        let rep = fs.handle_fuse(&make_hdr(FUSE_FSYNCDIR, 300, proj_ino, &bad_fh.to_le_bytes())).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_EBADF);

        // 2a. O_APPEND + FUSE_WRITE (direct append, no FUSE_WRITE_CACHE) must
        //     append atomically past concurrent host writes even when the guest
        //     passes a stale offset.
        std::fs::write(dir.join("app.txt"), b"0123456789").unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 4, proj_ino, b"app.txt\0")).unwrap();
        let app_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let open_flags = (2u32 | LINUX_O_APPEND).to_le_bytes();
        let mut obody = [0u8; 8];
        obody[0..4].copy_from_slice(&open_flags);
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPEN, 5, app_ino, &obody)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let afh = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        // Host concurrently appends before guest's O_APPEND write arrives with stale offset 10.
        {
            use std::io::Write;
            let mut hf = std::fs::OpenOptions::new().append(true).open(dir.join("app.txt")).unwrap();
            hf.write_all(b"-HOST").unwrap();
        }
        let mut wbody = Vec::new();
        wbody.extend_from_slice(&afh.to_le_bytes());
        wbody.extend_from_slice(&10u64.to_le_bytes()); // stale guest i_size
        wbody.extend_from_slice(&6u32.to_le_bytes());
        wbody.extend_from_slice(&0u32.to_le_bytes()); // write_flags = 0 (direct append)
        wbody.extend_from_slice(&0u64.to_le_bytes()); // lock_owner
        wbody.extend_from_slice(&LINUX_O_APPEND.to_le_bytes()); // flags
        wbody.extend_from_slice(&0u32.to_le_bytes()); // padding
        wbody.extend_from_slice(b"-GUEST");
        let rep = fs.handle_fuse(&make_hdr(FUSE_WRITE, 6, app_ino, &wbody)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        assert_eq!(std::fs::read(dir.join("app.txt")).unwrap(), b"0123456789-HOST-GUEST");

        // 2b. Clearing O_APPEND via fcntl(F_SETFL) (req_flags = 0, write_flags = 0)
        //     must write at explicit offset 0 via pwrite(2) instead of appending.
        let mut wcleared = Vec::new();
        wcleared.extend_from_slice(&afh.to_le_bytes());
        wcleared.extend_from_slice(&0u64.to_le_bytes()); // explicit offset 0
        wcleared.extend_from_slice(&3u32.to_le_bytes());
        wcleared.extend_from_slice(&0u32.to_le_bytes()); // write_flags = 0
        wcleared.extend_from_slice(&0u64.to_le_bytes()); // lock_owner
        wcleared.extend_from_slice(&0u32.to_le_bytes()); // req_flags = 0 (O_APPEND cleared!)
        wcleared.extend_from_slice(&0u32.to_le_bytes());
        wcleared.extend_from_slice(b"XYZ");
        let rep = fs.handle_fuse(&make_hdr(FUSE_WRITE, 59, app_ino, &wcleared)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        assert_eq!(std::fs::read(dir.join("app.txt")).unwrap(), b"XYZ3456789-HOST-GUEST");

        // 2c. Page-cache writeback (FUSE_WRITE_CACHE) on an O_APPEND fd still
        //     honors explicit offset 0 via Darwin pwrite(2).
        let mut wcache = Vec::new();
        wcache.extend_from_slice(&afh.to_le_bytes());
        wcache.extend_from_slice(&0u64.to_le_bytes()); // explicit offset 0
        wcache.extend_from_slice(&3u32.to_le_bytes());
        wcache.extend_from_slice(&FUSE_WRITE_CACHE.to_le_bytes());
        wcache.extend_from_slice(&[0u8; 16]);
        wcache.extend_from_slice(b"ABC");
        let rep = fs.handle_fuse(&make_hdr(FUSE_WRITE, 60, app_ino, &wcache)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        assert_eq!(std::fs::read(dir.join("app.txt")).unwrap(), b"ABC3456789-HOST-GUEST");

        // 3. FUSE_CREATE with mode=0o777, umask=0 must not be stripped by host daemon umask.
        let mut cbody = Vec::new();
        cbody.extend_from_slice(&2u32.to_le_bytes());
        cbody.extend_from_slice(&0o777u32.to_le_bytes());
        cbody.extend_from_slice(&0u32.to_le_bytes()); // umask=0
        cbody.extend_from_slice(&0u32.to_le_bytes());
        cbody.extend_from_slice(b"world.sh\0");
        let rep = fs.handle_fuse(&make_hdr(FUSE_CREATE, 7, proj_ino, &cbody)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let st = lstat_path(&dir.join("world.sh")).unwrap();
        assert_eq!(st.st_mode & 0o777, 0o777, "host umask must not double-mask guest CREATE mode");

        // 4. FUSE_MKNOD must reject S_IFSOCK instead of silently creating a regular file.
        let mut mbody = Vec::new();
        mbody.extend_from_slice(&(u32::from(libc::S_IFSOCK) | 0o666).to_le_bytes());
        mbody.extend_from_slice(&0u32.to_le_bytes());
        mbody.extend_from_slice(&0u32.to_le_bytes());
        mbody.extend_from_slice(&0u32.to_le_bytes());
        mbody.extend_from_slice(b"bad.sock\0");
        let rep = fs.handle_fuse(&make_hdr(FUSE_MKNOD, 8, proj_ino, &mbody)).unwrap();
        assert_ne!(
            i32::from_le_bytes(rep[4..8].try_into().unwrap()),
            0,
            "FUSE_MKNOD(S_IFSOCK) must be rejected"
        );
        assert!(!dir.join("bad.sock").exists());

        // 5. FUSE_FALLOCATE must reject offset + length overflow instead of truncating.
        let mut fbody = Vec::new();
        fbody.extend_from_slice(&afh.to_le_bytes());
        fbody.extend_from_slice(&(u64::MAX - 16).to_le_bytes());
        fbody.extend_from_slice(&64u64.to_le_bytes());
        fbody.extend_from_slice(&0u32.to_le_bytes());
        fbody.extend_from_slice(&0u32.to_le_bytes());
        let rep = fs.handle_fuse(&make_hdr(FUSE_FALLOCATE, 9, app_ino, &fbody)).unwrap();
        assert_ne!(
            i32::from_le_bytes(rep[4..8].try_into().unwrap()),
            0,
            "FUSE_FALLOCATE overflow must fail"
        );

        // 6. Stable attr.ino across FORGET + re-LOOKUP (so git index does not go stale).
        let rep1 = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 10, proj_ino, b"app.txt\0")).unwrap();
        let node1 = u64::from_le_bytes(rep1[16..24].try_into().unwrap());
        let attr_ino1 = u64::from_le_bytes(rep1[16 + 40..16 + 48].try_into().unwrap());
        // Forget all lookup refs (initial lookup + this lookup = 2).
        let _ = fs.handle_fuse(&make_hdr(FUSE_FORGET, 11, node1, &2u64.to_le_bytes()));
        let rep2 = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 12, proj_ino, b"app.txt\0")).unwrap();
        let attr_ino2 = u64::from_le_bytes(rep2[16 + 40..16 + 48].try_into().unwrap());
        assert_eq!(attr_ino1, attr_ino2, "attr.ino must remain stable across FORGET and re-LOOKUP");

        // 7. Open-file FD cap returns -EMFILE without exhausting daemon descriptors.
        let capped = VirtioFs::new(Share {
            tag: "kiri-mac".to_owned(),
            dirs: vec![ShareDir { name: "proj".to_owned(), dir: dir.clone(), read_only: false }],
        })
        .with_max_open_files(2);
        let rep = capped.handle_fuse(&make_hdr(FUSE_LOOKUP, 20, ROOT_INODE, b"proj\0")).unwrap();
        let cproj = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = capped.handle_fuse(&make_hdr(FUSE_LOOKUP, 21, cproj, b"app.txt\0")).unwrap();
        let capp = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let r1 = capped.handle_fuse(&make_hdr(FUSE_OPEN, 22, capp, &[0u8; 8])).unwrap();
        let r2 = capped.handle_fuse(&make_hdr(FUSE_OPEN, 23, capp, &[0u8; 8])).unwrap();
        let r3 = capped.handle_fuse(&make_hdr(FUSE_OPEN, 24, capp, &[0u8; 8])).unwrap();
        assert_eq!(i32::from_le_bytes(r1[4..8].try_into().unwrap()), 0);
        assert_eq!(i32::from_le_bytes(r2[4..8].try_into().unwrap()), 0);
        assert_eq!(i32::from_le_bytes(r3[4..8].try_into().unwrap()), -LINUX_EMFILE);

        // 8. chmod 000 -> chmod 644 via FUSE_SETATTR works even when file is unreadable.
        std::fs::write(dir.join("locked.txt"), b"x").unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 30, proj_ino, b"locked.txt\0")).unwrap();
        let locked_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let mut s0 = vec![0u8; 88];
        s0[0..4].copy_from_slice(&FATTR_MODE.to_le_bytes());
        s0[68..72].copy_from_slice(&0o000u32.to_le_bytes());
        let rep = fs.handle_fuse(&make_hdr(FUSE_SETATTR, 31, locked_ino, &s0)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let mut s644 = vec![0u8; 88];
        s644[0..4].copy_from_slice(&FATTR_MODE.to_le_bytes());
        s644[68..72].copy_from_slice(&0o644u32.to_le_bytes());
        let rep = fs.handle_fuse(&make_hdr(FUSE_SETATTR, 32, locked_ino, &s644)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        assert_eq!(lstat_path(&dir.join("locked.txt")).unwrap().st_mode & 0o777, 0o644);

        // 9. FUSE_SETATTR without FATTR_FH ignores fh and never truncates another open file.
        std::fs::write(dir.join("other.txt"), b"0123456789").unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 33, proj_ino, b"other.txt\0")).unwrap();
        let other_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let mut no_fh_trunc = vec![0u8; 88];
        no_fh_trunc[0..4].copy_from_slice(&FATTR_SIZE.to_le_bytes()); // FATTR_FH NOT set
        no_fh_trunc[8..16].copy_from_slice(&afh.to_le_bytes()); // points to app.txt!
        no_fh_trunc[16..24].copy_from_slice(&2u64.to_le_bytes());
        let rep = fs.handle_fuse(&make_hdr(FUSE_SETATTR, 34, other_ino, &no_fh_trunc)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        assert_eq!(std::fs::read(dir.join("other.txt")).unwrap(), b"01");
        assert_eq!(std::fs::read(dir.join("app.txt")).unwrap(), b"ABC3456789-HOST-GUEST");

        // 10. RENAME overwriting a hard link keeps the surviving hard link's inode live.
        std::fs::write(dir.join("keep.txt"), b"keep").unwrap();
        std::fs::hard_link(dir.join("keep.txt"), dir.join("keep_hl.txt")).unwrap();
        std::fs::write(dir.join("replacer.txt"), b"new").unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 35, proj_ino, b"keep.txt\0")).unwrap();
        let keep_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let _ = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 36, proj_ino, b"keep_hl.txt\0")).unwrap();
        let mut rbody = Vec::new();
        rbody.extend_from_slice(&proj_ino.to_le_bytes());
        rbody.extend_from_slice(b"replacer.txt\0keep_hl.txt\0");
        let rep = fs.handle_fuse(&make_hdr(FUSE_RENAME, 37, proj_ino, &rbody)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let rep = fs.handle_fuse(&make_hdr(FUSE_GETATTR, 38, keep_ino, &[0u8; 16])).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0, "surviving hard link must remain live");

        // 11. FUSE_FALLOCATE with FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE keeps size and zeroes range.
        std::fs::write(dir.join("punch.bin"), vec![0xAAu8; 65536]).unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 39, proj_ino, b"punch.bin\0")).unwrap();
        let punch_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPEN, 40, punch_ino, &2u32.to_le_bytes())).unwrap();
        let pfh = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let mut pbody = Vec::new();
        pbody.extend_from_slice(&pfh.to_le_bytes());
        pbody.extend_from_slice(&0u64.to_le_bytes());
        pbody.extend_from_slice(&16384u64.to_le_bytes());
        pbody.extend_from_slice(&(LINUX_FALLOC_FL_PUNCH_HOLE | LINUX_FALLOC_FL_KEEP_SIZE).to_le_bytes());
        pbody.extend_from_slice(&0u32.to_le_bytes());
        let rep = fs.handle_fuse(&make_hdr(FUSE_FALLOCATE, 41, punch_ino, &pbody)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let punched = std::fs::read(dir.join("punch.bin")).unwrap();
        assert_eq!(punched.len(), 65536);
        assert!(punched[..16384].iter().all(|&b| b == 0));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn virtio_fs_access_nofollow_trunc_guard_dir_overwrite_xattr_000_socket_and_cross_root() {
        let base = std::env::temp_dir().join(format!("kiri-hvf-fs-audit-v2-{}", std::process::id()));
        let root1 = base.join("root1");
        let root2 = base.join("root2");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&root1).unwrap();
        std::fs::create_dir_all(&root2).unwrap();

        let mut fs = VirtioFs::new(Share {
            tag: "kiri-mac".to_owned(),
            dirs: vec![
                ShareDir { name: "r1".to_owned(), dir: root1.clone(), read_only: false },
                ShareDir { name: "r2".to_owned(), dir: root2.clone(), read_only: false },
            ],
        });
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 1, ROOT_INODE, b"r1\0")).unwrap();
        let r1_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 2, ROOT_INODE, b"r2\0")).unwrap();
        let r2_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());

        // 1. FUSE_ACCESS on a dangling symlink must NOT follow it (AT_SYMLINK_NOFOLLOW):
        //    probing /nonexistent_kiri_probe must inspect the symlink itself (0), not return -ENOENT.
        let mut sym = b"probe_lnk\0/nonexistent_kiri_outside_path_xyz\0".to_vec();
        let rep = fs.handle_fuse(&make_hdr(FUSE_SYMLINK, 3, r1_ino, &sym)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let probe_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_ACCESS, 4, probe_ino, &0u32.to_le_bytes())).unwrap();
        assert_eq!(
            i32::from_le_bytes(rep[4..8].try_into().unwrap()),
            0,
            "FUSE_ACCESS must use AT_SYMLINK_NOFOLLOW and not follow symlinks out of share"
        );
        // FUSE_STATFS on a dangling symlink must also use confined fstatvfs and never follow it.
        let rep = fs.handle_fuse(&make_hdr(FUSE_STATFS, 400, probe_ino, &[])).unwrap();
        assert_eq!(
            i32::from_le_bytes(rep[4..8].try_into().unwrap()),
            0,
            "FUSE_STATFS on a dangling symlink must not follow the symlink"
        );
        sym.clear();

        // 2. FUSE_OPEN with O_TRUNC on a host-replaced file must NOT truncate the new file!
        std::fs::write(root1.join("rep.txt"), b"old").unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 5, r1_ino, b"rep.txt\0")).unwrap();
        let old_rep_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        std::fs::remove_file(root1.join("rep.txt")).unwrap();
        std::fs::write(root1.join("rep.txt"), b"DO-NOT-TRUNCATE").unwrap();
        let mut trunc_open = [0u8; 8];
        trunc_open[0..4].copy_from_slice(&(1u32 | LINUX_O_TRUNC).to_le_bytes()); // O_WRONLY | O_TRUNC
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPEN, 6, old_rep_ino, &trunc_open)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_ENOENT);
        assert_eq!(
            std::fs::read(root1.join("rep.txt")).unwrap(),
            b"DO-NOT-TRUNCATE",
            "O_TRUNC must not truncate a host-replaced file before host_key verification"
        );

        // 3. FUSE_RENAME overwriting an empty directory (st_nlink >= 2) must mark target dead.
        std::fs::create_dir(root1.join("dir_a")).unwrap();
        std::fs::create_dir(root1.join("dir_b")).unwrap();
        let _ = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 7, r1_ino, b"dir_a\0")).unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 8, r1_ino, b"dir_b\0")).unwrap();
        let dir_b_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let mut rbody = r1_ino.to_le_bytes().to_vec();
        rbody.extend_from_slice(b"dir_a\0dir_b\0");
        let rep = fs.handle_fuse(&make_hdr(FUSE_RENAME, 9, r1_ino, &rbody)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let rep = fs.handle_fuse(&make_hdr(FUSE_GETATTR, 10, dir_b_ino, &[0u8; 16])).unwrap();
        assert_eq!(
            i32::from_le_bytes(rep[4..8].try_into().unwrap()),
            -LINUX_ENOENT,
            "overwritten empty directory inode must be marked dead"
        );

        // 4. Xattrs work on a write-only (chmod 0200) file where open(O_RDONLY) fails with EACCES.
        std::fs::write(root1.join("z.txt"), b"x").unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 11, r1_ino, b"z.txt\0")).unwrap();
        let z_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let mut s_mode = vec![0u8; 88];
        s_mode[0..4].copy_from_slice(&FATTR_MODE.to_le_bytes());
        s_mode[68..72].copy_from_slice(&0o200u32.to_le_bytes());
        assert_eq!(i32::from_le_bytes(fs.handle_fuse(&make_hdr(FUSE_SETATTR, 12, z_ino, &s_mode)).unwrap()[4..8].try_into().unwrap()), 0);
        let mut sx = Vec::new();
        sx.extend_from_slice(&3u32.to_le_bytes());
        sx.extend_from_slice(&0u32.to_le_bytes());
        sx.extend_from_slice(b"user.zero\0val");
        let rep = fs.handle_fuse(&make_hdr(FUSE_SETXATTR, 13, z_ino, &sx)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0, "SETXATTR on write-only 0200 file");
        // Restore readable mode and verify the xattr was stored.
        s_mode[68..72].copy_from_slice(&0o644u32.to_le_bytes());
        assert_eq!(i32::from_le_bytes(fs.handle_fuse(&make_hdr(FUSE_SETATTR, 14, z_ino, &s_mode)).unwrap()[4..8].try_into().unwrap()), 0);
        let mut gx = Vec::new();
        gx.extend_from_slice(&16u32.to_le_bytes());
        gx.extend_from_slice(&0u32.to_le_bytes());
        gx.extend_from_slice(b"user.zero\0");
        let rep = fs.handle_fuse(&make_hdr(FUSE_GETXATTR, 15, z_ino, &gx)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0, "GETXATTR after 0200 SETXATTR");
        assert_eq!(&rep[16..], b"val");

        // 5. SETATTR works on a Unix domain socket created on the host.
        let sock_path = root1.join("s.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 16, r1_ino, b"s.sock\0")).unwrap();
        let sock_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let mut smode = vec![0u8; 88];
        smode[0..4].copy_from_slice(&FATTR_MODE.to_le_bytes());
        smode[68..72].copy_from_slice(&0o660u32.to_le_bytes());
        let rep = fs.handle_fuse(&make_hdr(FUSE_SETATTR, 17, sock_ino, &smode)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0, "SETATTR chmod on Unix socket");

        // 6. Host rename of symlink + recreation of old name: READLINK reads the moved symlink, not new decoy.
        std::os::unix::fs::symlink("real-target", root1.join("cur.tmp")).unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 18, r1_ino, b"cur.tmp\0")).unwrap();
        let lnk_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        std::fs::rename(root1.join("cur.tmp"), root1.join("cur")).unwrap();
        std::os::unix::fs::symlink("wrong-decoy", root1.join("cur.tmp")).unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 19, r1_ino, b"cur\0")).unwrap();
        assert_eq!(u64::from_le_bytes(rep[16..24].try_into().unwrap()), lnk_ino);
        let rep = fs.handle_fuse(&make_hdr(FUSE_READLINK, 20, lnk_ino, &[])).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        assert_eq!(&rep[16..], b"real-target", "READLINK must follow verified live alias, not replaced old name");

        // 7. Cross-root hard link + rename keeps both roots' aliases intact.
        std::fs::write(root1.join("x.txt"), b"shared-x").unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 21, r1_ino, b"x.txt\0")).unwrap();
        let x_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let mut lbody = x_ino.to_le_bytes().to_vec();
        lbody.extend_from_slice(b"x_in_r2.txt\0");
        let rep = fs.handle_fuse(&make_hdr(FUSE_LINK, 22, r2_ino, &lbody)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        // Unlink root1 alias; node must remain accessible through root2 alias.
        let rep = fs.handle_fuse(&make_hdr(FUSE_UNLINK, 23, r1_ino, b"x.txt\0")).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPEN, 24, x_ino, &[0u8; 8])).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0, "cross-root hard link must remain openable");

        // 8. Search-only (0o311) directory still allows child LOOKUP and OPEN.
        std::fs::create_dir(root1.join("search_only")).unwrap();
        std::fs::write(root1.join("search_only/inside.txt"), b"ok").unwrap();
        unsafe {
            let cs = cstr_path(&root1.join("search_only")).unwrap();
            assert_eq!(libc::chmod(cs.as_ptr(), 0o311), 0);
        }
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 25, r1_ino, b"search_only\0")).unwrap();
        let so_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 26, so_ino, b"inside.txt\0")).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0, "LOOKUP inside 0311 search-only dir");
        unsafe {
            let cs = cstr_path(&root1.join("search_only")).unwrap();
            let _ = libc::chmod(cs.as_ptr(), 0o755);
        }

        // 9. Unaligned FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE zeroes partial range cleanly.
        std::fs::write(root1.join("unaligned.bin"), vec![0xBBu8; 8192]).unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 27, r1_ino, b"unaligned.bin\0")).unwrap();
        let ua_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPEN, 28, ua_ino, &2u32.to_le_bytes())).unwrap();
        let ufh = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let mut ubody = Vec::new();
        ubody.extend_from_slice(&ufh.to_le_bytes());
        ubody.extend_from_slice(&100u64.to_le_bytes());
        ubody.extend_from_slice(&500u64.to_le_bytes());
        ubody.extend_from_slice(&(LINUX_FALLOC_FL_PUNCH_HOLE | LINUX_FALLOC_FL_KEEP_SIZE).to_le_bytes());
        ubody.extend_from_slice(&0u32.to_le_bytes());
        let rep = fs.handle_fuse(&make_hdr(FUSE_FALLOCATE, 29, ua_ino, &ubody)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0, "unaligned punch hole");
        let data = std::fs::read(root1.join("unaligned.bin")).unwrap();
        assert_eq!(data.len(), 8192);
        assert!(data[..100].iter().all(|&b| b == 0xBB));
        assert!(data[100..600].iter().all(|&b| b == 0));
        assert!(data[600..].iter().all(|&b| b == 0xBB));

        // 10. Listing a share root twice via OPENDIR+READDIR must return entries BOTH times
        //     (fresh openat(dfd, ".") offset instead of sharing ShareRoot.dir_fd offset).
        let read_root_names = |fs: &mut VirtioFs, req_id: u64| -> Vec<u8> {
            let rep = fs.handle_fuse(&make_hdr(FUSE_OPENDIR, req_id, r1_ino, &[0u8; 8])).unwrap();
            assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
            let dfh = u64::from_le_bytes(rep[16..24].try_into().unwrap());
            let mut rd = Vec::new();
            rd.extend_from_slice(&dfh.to_le_bytes());
            rd.extend_from_slice(&0u64.to_le_bytes());
            rd.extend_from_slice(&8192u32.to_le_bytes());
            let rep = fs.handle_fuse(&make_hdr(FUSE_READDIR, req_id + 1, r1_ino, &rd)).unwrap();
            assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
            let _ = fs.handle_fuse(&make_hdr(FUSE_RELEASEDIR, req_id + 2, r1_ino, &dfh.to_le_bytes()));
            rep[16..].to_vec()
        };
        let list1 = read_root_names(&mut fs, 30);
        let list2 = read_root_names(&mut fs, 33);
        assert!(
            list1.windows(b"unaligned.bin".len()).any(|w| w == b"unaligned.bin"),
            "first share root listing must contain unaligned.bin"
        );
        assert!(
            list2.windows(b"unaligned.bin".len()).any(|w| w == b"unaligned.bin"),
            "second share root listing must also contain unaligned.bin"
        );

        // 11. Stale alias must NOT mask EOPNOTSUPP/EACCES from the live alias in SETATTR/XATTR fallback.
        let sock2_tmp = root1.join("s2.tmp");
        let sock2_live = root1.join("s2");
        let _listener2 = std::os::unix::net::UnixListener::bind(&sock2_tmp).unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 36, r1_ino, b"s2.tmp\0")).unwrap();
        let sock2_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        std::fs::rename(&sock2_tmp, &sock2_live).unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 37, r1_ino, b"s2\0")).unwrap();
        assert_eq!(u64::from_le_bytes(rep[16..24].try_into().unwrap()), sock2_ino);
        let mut sm2 = vec![0u8; 88];
        sm2[0..4].copy_from_slice(&FATTR_MODE.to_le_bytes());
        sm2[68..72].copy_from_slice(&0o660u32.to_le_bytes());
        let rep = fs.handle_fuse(&make_hdr(FUSE_SETATTR, 38, sock2_ino, &sm2)).unwrap();
        assert_eq!(
            i32::from_le_bytes(rep[4..8].try_into().unwrap()),
            0,
            "SETATTR on host-renamed Unix socket must not let stale ENOENT hide EOPNOTSUPP fallback"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn fuse_open_with_o_nofollow_succeeds_on_regular_file_and_rejects_symlink() {
        let base = std::env::temp_dir().join(format!("kiri-hvf-fs-nofollow-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("share");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("reg.txt"), b"hello-nofollow").unwrap();
        std::os::unix::fs::symlink("reg.txt", root.join("link.txt")).unwrap();

        let fs = VirtioFs::new(Share {
            tag: "kiri-mac".into(),
            dirs: vec![crate::ShareDir { name: "work".into(), dir: root.clone(), read_only: false }],
        });
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 1, ROOT_INODE, b"work\0")).unwrap();
        let dir_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());

        // Linux tools such as SQLite, GNU cp -p/-a, and docker cp pass O_NOFOLLOW
        // when opening regular files. Darwin rejects O_NOFOLLOW | O_NOFOLLOW_ANY
        // with EINVAL unless O_NOFOLLOW is stripped when adding O_NOFOLLOW_ANY.
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 2, dir_ino, b"reg.txt\0")).unwrap();
        let reg_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let open_flags = LINUX_O_NOFOLLOW; // O_RDONLY | O_NOFOLLOW
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPEN, 3, reg_ino, &open_flags.to_le_bytes())).unwrap();
        let err = i32::from_le_bytes(rep[4..8].try_into().unwrap());
        assert_eq!(err, 0, "FUSE_OPEN(O_RDONLY | O_NOFOLLOW) on regular file must succeed, got err={err}");
        let fh = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let mut rbody = Vec::new();
        rbody.extend_from_slice(&fh.to_le_bytes());
        rbody.extend_from_slice(&0u64.to_le_bytes());
        rbody.extend_from_slice(&64u32.to_le_bytes());
        let rep = fs.handle_fuse(&make_hdr(FUSE_READ, 4, reg_ino, &rbody)).unwrap();
        assert_eq!(&rep[16..], b"hello-nofollow");
        let _ = fs.handle_fuse(&make_hdr(FUSE_RELEASE, 5, reg_ino, &fh.to_le_bytes()));

        // O_NOFOLLOW_ANY alone still rejects opening a symlink with ELOOP.
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 6, dir_ino, b"link.txt\0")).unwrap();
        let sym_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPEN, 7, sym_ino, &open_flags.to_le_bytes())).unwrap();
        let sym_err = i32::from_le_bytes(rep[4..8].try_into().unwrap());
        assert_eq!(sym_err, -LINUX_ELOOP, "FUSE_OPEN(O_NOFOLLOW) on symlink must return -ELOOP, got {sym_err}");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn virtio_fs_batch_forget_cap_open_dirs_cap_reset_and_fifo_precheck() {
        let base = std::env::temp_dir().join(format!("kiri-hvf-fs-phase4-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("share");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), b"alpha").unwrap();

        let fs = VirtioFs::new(Share {
            tag: "kiri-mac".into(),
            dirs: vec![crate::ShareDir { name: "work".into(), dir: root.clone(), read_only: false }],
        })
        .with_max_open_dirs(2);

        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 1, ROOT_INODE, b"work\0")).unwrap();
        let dir_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 2, dir_ino, b"a.txt\0")).unwrap();
        let file_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());

        // 1. FUSE_BATCH_FORGET with huge count (u32::MAX) must be bounded by body length.
        let mut bf = Vec::new();
        bf.extend_from_slice(&u32::MAX.to_le_bytes());
        bf.extend_from_slice(&0u32.to_le_bytes());
        let started = std::time::Instant::now();
        assert!(fs.handle_fuse(&make_hdr(FUSE_BATCH_FORGET, 3, ROOT_INODE, &bf)).is_none());
        assert!(started.elapsed() < std::time::Duration::from_millis(50));

        // 2. FUSE_OPENDIR enforces max_open_dirs with -EMFILE.
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPENDIR, 4, dir_ino, &[0u8; 8])).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPENDIR, 5, dir_ino, &[0u8; 8])).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPENDIR, 6, dir_ino, &[0u8; 8])).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_EMFILE);

        // 3. FUSE_OPEN and FUSE_CREATE on a FIFO reject with -ENXIO without opening it.
        let fifo_path = root.join("waiter.fifo");
        let fifo_cs = cstr_path(&fifo_path).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo_cs.as_ptr(), 0o600) }, 0);
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 7, dir_ino, b"waiter.fifo\0")).unwrap();
        let fifo_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPEN, 8, fifo_ino, &0u32.to_le_bytes())).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_ENXIO);
        let mut c_fifo = Vec::new();
        c_fifo.extend_from_slice(&2u32.to_le_bytes());
        c_fifo.extend_from_slice(&0o600u32.to_le_bytes());
        c_fifo.extend_from_slice(&0u32.to_le_bytes());
        c_fifo.extend_from_slice(&0u32.to_le_bytes());
        c_fifo.extend_from_slice(b"waiter.fifo\0");
        let rep = fs.handle_fuse(&make_hdr(FUSE_CREATE, 80, dir_ino, &c_fifo)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_ENXIO);

        // 4. Open a file, then reset(): all open files, open dirs and non-root inodes are cleared,
        //    next_fh stays monotonic, stale pre-reset epoch requests return -ESTALE without
        //    repopulating post-reset state, and share root lookup still works cleanly.
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPEN, 9, file_ino, &0u32.to_le_bytes())).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let fh = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let drained = fs.reset_state(1);
        assert_eq!(drained.len(), 1);
        drop(drained);
        assert!(fs.state().open_files.is_empty());
        assert!(fs.state().open_dirs.is_empty());
        // Stale epoch 0 request must fail with -ESTALE and leave open_files empty.
        let stale = fs.handle_fuse_at_epoch(&make_hdr(FUSE_LOOKUP, 90, ROOT_INODE, b"work\0"), 0, false).unwrap();
        assert_eq!(i32::from_le_bytes(stale[4..8].try_into().unwrap()), -LINUX_ESTALE);
        let mut rbody = Vec::new();
        rbody.extend_from_slice(&fh.to_le_bytes());
        rbody.extend_from_slice(&0u64.to_le_bytes());
        rbody.extend_from_slice(&16u32.to_le_bytes());
        let rep = fs.handle_fuse(&make_hdr(FUSE_READ, 10, file_ino, &rbody)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_EBADF);
        // Share root still resolves after reset and subsequent open gets a strictly higher fh.
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 11, ROOT_INODE, b"work\0")).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 12, dir_ino, b"a.txt\0")).unwrap();
        let file_ino2 = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPEN, 13, file_ino2, &0u32.to_le_bytes())).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let fh2 = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        assert!(fh2 > fh, "fh must stay monotonic across device reset");

        // 5. Open-file slot reservation prevents creating/truncating a file when capped.
        let capped = VirtioFs::new(Share {
            tag: "kiri-mac".into(),
            dirs: vec![crate::ShareDir { name: "work".into(), dir: root.clone(), read_only: false }],
        })
        .with_max_open_files(1);
        let rep = capped.handle_fuse(&make_hdr(FUSE_LOOKUP, 1, ROOT_INODE, b"work\0")).unwrap();
        let cdir = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = capped.handle_fuse(&make_hdr(FUSE_LOOKUP, 2, cdir, b"a.txt\0")).unwrap();
        let cfile = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = capped.handle_fuse(&make_hdr(FUSE_OPEN, 3, cfile, &0u32.to_le_bytes())).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let mut cnew = Vec::new();
        cnew.extend_from_slice(&2u32.to_le_bytes());
        cnew.extend_from_slice(&0o644u32.to_le_bytes());
        cnew.extend_from_slice(&0u32.to_le_bytes());
        cnew.extend_from_slice(&0u32.to_le_bytes());
        cnew.extend_from_slice(b"must-not-exist.txt\0");
        let rep = capped.handle_fuse(&make_hdr(FUSE_CREATE, 4, cdir, &cnew)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_EMFILE);
        assert!(!root.join("must-not-exist.txt").exists(), "EMFILE must not create the file");

        // 6. READDIRPLUS batch with offset > 0 re-stats live instead of returning stale size.
        std::fs::write(root.join("b.txt"), b"12").unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPENDIR, 20, dir_ino, &[0u8; 8])).unwrap();
        let dfh = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let mut rd0 = Vec::new();
        rd0.extend_from_slice(&dfh.to_le_bytes());
        rd0.extend_from_slice(&0u64.to_le_bytes());
        rd0.extend_from_slice(&200u32.to_le_bytes()); // small buffer so later entries spill to offset > 0
        let rep = fs.handle_fuse(&make_hdr(FUSE_READDIRPLUS, 21, dir_ino, &rd0)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        // Grow b.txt AFTER the offset==0 snapshot; later batch must observe the new size (7).
        std::fs::write(root.join("b.txt"), b"1234567").unwrap();
        let mut rd1 = Vec::new();
        rd1.extend_from_slice(&dfh.to_le_bytes());
        rd1.extend_from_slice(&1u64.to_le_bytes());
        rd1.extend_from_slice(&8192u32.to_le_bytes());
        let rep = fs.handle_fuse(&make_hdr(FUSE_READDIRPLUS, 22, dir_ino, &rd1)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        // Scan READDIRPLUS entries for b.txt and check its fuse_attr.size == 7.
        let mut pos = 16usize;
        let mut found_b_size = None;
        while pos + 152 <= rep.len() {
            let attr_size = u64::from_le_bytes(rep[pos + 48..pos + 56].try_into().unwrap());
            let namelen = u32::from_le_bytes(rep[pos + 144..pos + 148].try_into().unwrap()) as usize;
            let name = &rep[pos + 152..pos + 152 + namelen];
            if name == b"b.txt" {
                found_b_size = Some(attr_size);
                break;
            }
            pos += (152 + namelen + 7) & !7;
        }
        assert_eq!(found_b_size, Some(7), "READDIRPLUS offset > 0 must re-stat live instead of serving stale size");

        // 7. Stale-epoch RELEASE and RELEASEDIR must return -ESTALE and leave
        //    post-reset open handles untouched.
        let stale_rel = fs.handle_fuse_at_epoch(&make_hdr(FUSE_RELEASE, 23, file_ino2, &fh2.to_le_bytes()), 0, false).unwrap();
        assert_eq!(i32::from_le_bytes(stale_rel[4..8].try_into().unwrap()), -LINUX_ESTALE);
        assert!(fs.state().open_files.contains_key(&fh2), "stale RELEASE must not remove post-reset fh");
        let stale_rdir = fs.handle_fuse_at_epoch(&make_hdr(FUSE_RELEASEDIR, 24, dir_ino, &dfh.to_le_bytes()), 0, false).unwrap();
        assert_eq!(i32::from_le_bytes(stale_rdir[4..8].try_into().unwrap()), -LINUX_ESTALE);
        assert!(fs.state().open_dirs.contains_key(&dfh), "stale RELEASEDIR must not remove post-reset dir fh");

        // 8. SETATTR (chmod) and GETXATTR on a FIFO must NOT open the FIFO or
        //    wake a host writer blocked in open(O_WRONLY).
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 25, dir_ino, b"waiter.fifo\0")).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let fifo_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let writer_entered = Arc::new(AtomicBool::new(false));
        let writer_entered_bg = Arc::clone(&writer_entered);
        let writer_woke = Arc::new(AtomicBool::new(false));
        let writer_woke_bg = Arc::clone(&writer_woke);
        let fifo_for_writer = fifo_path.clone();
        let writer_thread = std::thread::spawn(move || {
            let cs = CString::new(fifo_for_writer.as_os_str().as_bytes()).unwrap();
            writer_entered_bg.store(true, Ordering::SeqCst);
            let fd = unsafe { libc::open(cs.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC) };
            writer_woke_bg.store(true, Ordering::SeqCst);
            if fd >= 0 {
                unsafe { libc::close(fd) };
            }
        });
        while !writer_entered.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        std::thread::sleep(std::time::Duration::from_millis(40));
        assert!(!writer_woke.load(Ordering::SeqCst), "host FIFO writer should still be blocked");
        // FUSE_SETATTR(FATTR_MODE = 0640) on the FIFO.
        let mut sa = vec![0u8; 88];
        sa[0..4].copy_from_slice(&FATTR_MODE.to_le_bytes());
        sa[68..72].copy_from_slice(&0o640u32.to_le_bytes());
        let rep = fs.handle_fuse(&make_hdr(FUSE_SETATTR, 26, fifo_ino, &sa)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0, "SETATTR on FIFO should succeed via fallback");
        // FUSE_GETXATTR on the FIFO (returns -ENODATA via XATTR_NOFOLLOW_ANY without opening).
        let mut gx = Vec::new();
        gx.extend_from_slice(&0u32.to_le_bytes());
        gx.extend_from_slice(&0u32.to_le_bytes());
        gx.extend_from_slice(b"user.kiri.test\0");
        let rep = fs.handle_fuse(&make_hdr(FUSE_GETXATTR, 27, fifo_ino, &gx)).unwrap();
        let gx_err = i32::from_le_bytes(rep[4..8].try_into().unwrap());
        assert!(gx_err == -LINUX_ENODATA || gx_err == 0, "unexpected GETXATTR err on FIFO: {gx_err}");
        std::thread::sleep(std::time::Duration::from_millis(40));
        assert!(
            !writer_woke.load(Ordering::SeqCst),
            "SETATTR/GETXATTR on FIFO must not wake a blocked host O_WRONLY writer"
        );
        // Unblock the host FIFO writer reliably by opening the read end
        // blocking (which pairs with the writer's O_WRONLY even if scheduled
        // late) and keeping `rfd` open until `writer_thread.join()` completes.
        let rfd = unsafe {
            libc::open(
                CString::new(fifo_path.as_os_str().as_bytes()).unwrap().as_ptr(),
                libc::O_RDONLY | libc::O_CLOEXEC,
            )
        };
        assert!(rfd >= 0);
        writer_thread.join().unwrap();
        unsafe { libc::close(rfd) };

        // 9. READDIRPLUS offset > 0 follows a renamed directory via its nodeid
        //    instead of re-statting the stale pre-rename path or a replacement dir.
        let dir_a = root.join("dir_a");
        std::fs::create_dir(&dir_a).unwrap();
        std::fs::write(dir_a.join("f1.txt"), b"one").unwrap();
        std::fs::write(dir_a.join("f2.txt"), b"real-renamed-content").unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 30, dir_ino, b"dir_a\0")).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let dir_a_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPENDIR, 31, dir_a_ino, &[0u8; 8])).unwrap();
        let dir_a_fh = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        // Batch 0 with small buffer so remaining entries spill to offset > 0.
        let mut rda0 = Vec::new();
        rda0.extend_from_slice(&dir_a_fh.to_le_bytes());
        rda0.extend_from_slice(&0u64.to_le_bytes());
        rda0.extend_from_slice(&200u32.to_le_bytes());
        let rep = fs.handle_fuse(&make_hdr(FUSE_READDIRPLUS, 32, dir_a_ino, &rda0)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        // Rename dir_a -> dir_b through FUSE_RENAME, then place a decoy dir at dir_a.
        let mut ren = Vec::new();
        ren.extend_from_slice(&dir_ino.to_le_bytes());
        ren.extend_from_slice(b"dir_a\0dir_b\0");
        let rep = fs.handle_fuse(&make_hdr(FUSE_RENAME, 33, dir_ino, &ren)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        std::fs::create_dir(&dir_a).unwrap();
        std::fs::write(dir_a.join("f2.txt"), b"X").unwrap(); // decoy size 1 != 20
        // Batch 1 (offset > 0) must follow dir_a_ino to dir_b and report size 20.
        let mut rda1 = Vec::new();
        rda1.extend_from_slice(&dir_a_fh.to_le_bytes());
        rda1.extend_from_slice(&1u64.to_le_bytes());
        rda1.extend_from_slice(&8192u32.to_le_bytes());
        let rep = fs.handle_fuse(&make_hdr(FUSE_READDIRPLUS, 34, dir_a_ino, &rda1)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let mut pos = 16usize;
        let mut found_f2 = None;
        while pos + 152 <= rep.len() {
            let entry_nodeid = u64::from_le_bytes(rep[pos..pos + 8].try_into().unwrap());
            let attr_size = u64::from_le_bytes(rep[pos + 48..pos + 56].try_into().unwrap());
            let namelen = u32::from_le_bytes(rep[pos + 144..pos + 148].try_into().unwrap()) as usize;
            let name = &rep[pos + 152..pos + 152 + namelen];
            if name == b"f2.txt" {
                found_f2 = Some((entry_nodeid, attr_size));
                break;
            }
            pos += (152 + namelen + 7) & !7;
        }
        let (f2_ino, f2_size) = found_f2.expect("f2.txt must not be dropped when dir is renamed");
        assert_eq!(f2_size, 20, "READDIRPLUS offset > 0 must stat dir_b/f2.txt, not decoy dir_a/f2.txt");
        let f2_alias = fs.state().inodes.get(&f2_ino).unwrap().primary_alias().unwrap().1.clone();
        assert_eq!(f2_alias, PathBuf::from("dir_b/f2.txt"));

        // 10. Rename and RENAME_EXCHANGE over a destination replaced on the host
        //     must evict/swap stale cached entries and keep the moved inode reachable.
        std::fs::write(root.join("cfg.json"), b"old-cfg").unwrap();
        std::fs::write(root.join("cfg.tmp"), b"new-cfg").unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 35, dir_ino, b"cfg.json\0")).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 36, dir_ino, b"cfg.tmp\0")).unwrap();
        let tmp_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        // Host atomically replaces cfg.json with a fresh inode before guest rename.
        std::fs::write(root.join("cfg.host"), b"host-cfg").unwrap();
        std::fs::rename(root.join("cfg.host"), root.join("cfg.json")).unwrap();
        let mut r_stale = Vec::new();
        r_stale.extend_from_slice(&dir_ino.to_le_bytes());
        r_stale.extend_from_slice(b"cfg.tmp\0cfg.json\0");
        let rep = fs.handle_fuse(&make_hdr(FUSE_RENAME, 37, dir_ino, &r_stale)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        // Moved inode `tmp_ino` must still be openable at cfg.json!
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPEN, 38, tmp_ino, &0u32.to_le_bytes())).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0, "moved inode lost after stale-dest rename");
        assert_eq!(fs.state().path_to_ino.get(&(0, PathBuf::from("cfg.json"))), Some(&tmp_ino));

        // Same for RENAME_EXCHANGE when one side was replaced on the host.
        std::fs::write(root.join("ex_a"), b"ex-a").unwrap();
        std::fs::write(root.join("ex_b"), b"ex-b").unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 39, dir_ino, b"ex_a\0")).unwrap();
        let ex_a_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 40, dir_ino, b"ex_b\0")).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        std::fs::write(root.join("ex_b_host"), b"ex-b-host").unwrap();
        std::fs::rename(root.join("ex_b_host"), root.join("ex_b")).unwrap();
        let mut r_ex = Vec::new();
        r_ex.extend_from_slice(&dir_ino.to_le_bytes());
        r_ex.extend_from_slice(&LINUX_RENAME_EXCHANGE.to_le_bytes());
        r_ex.extend_from_slice(&0u32.to_le_bytes());
        r_ex.extend_from_slice(b"ex_a\0ex_b\0");
        let rep = fs.handle_fuse(&make_hdr(FUSE_RENAME2, 41, dir_ino, &r_ex)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPEN, 42, ex_a_ino, &0u32.to_le_bytes())).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0, "exchanged inode lost after stale-dest exchange");
        assert_eq!(fs.state().path_to_ino.get(&(0, PathBuf::from("ex_b"))), Some(&ex_a_ino));

        // 11. Failing rename whose parent dir was removed on the host must fail
        //     immediately instead of waiting on its own NsGenGuard (~800ms).
        let gone_parent = root.join("gone_parent");
        std::fs::create_dir(&gone_parent).unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 43, dir_ino, b"gone_parent\0")).unwrap();
        let gone_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        std::fs::remove_dir(&gone_parent).unwrap();
        let mut r_gone = Vec::new();
        r_gone.extend_from_slice(&dir_ino.to_le_bytes());
        r_gone.extend_from_slice(b"x\0y\0");
        let t0 = Instant::now();
        let rep = fs.handle_fuse(&make_hdr(FUSE_RENAME, 44, gone_ino, &r_gone)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_ENOENT);
        assert!(
            t0.elapsed() < Duration::from_millis(100),
            "failing rename waited on its own NsGenGuard: {:?}",
            t0.elapsed()
        );

        // 12. Stale host-replaced entries + concurrent unrelated creates must
        //     never produce a pathless inode across READDIRPLUS, LOOKUP, or MKDIR.
        std::fs::write(root.join("stale_file.txt"), b"v1").unwrap();
        std::fs::create_dir(root.join("stale_dir")).unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 45, dir_ino, b"stale_file.txt\0")).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 46, dir_ino, b"stale_dir\0")).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        // Host replaces stale_file.txt and removes stale_dir without FORGET.
        std::fs::write(root.join("stale_file.new"), b"v2-replaced").unwrap();
        std::fs::rename(root.join("stale_file.new"), root.join("stale_file.txt")).unwrap();
        std::fs::remove_dir(root.join("stale_dir")).unwrap();
        // Bump mut_gen via an unrelated create, then recreate stale_dir and
        // lookup/readdirplus stale_file.txt.
        let mut c_unrel = Vec::new();
        c_unrel.extend_from_slice(&2u32.to_le_bytes());
        c_unrel.extend_from_slice(&0o644u32.to_le_bytes());
        c_unrel.extend_from_slice(&0u32.to_le_bytes());
        c_unrel.extend_from_slice(&0u32.to_le_bytes());
        c_unrel.extend_from_slice(b"unrelated.txt\0");
        let rep = fs.handle_fuse(&make_hdr(FUSE_CREATE, 47, dir_ino, &c_unrel)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let mut mk_stale = Vec::new();
        mk_stale.extend_from_slice(&0o755u32.to_le_bytes());
        mk_stale.extend_from_slice(&0u32.to_le_bytes());
        mk_stale.extend_from_slice(b"stale_dir\0");
        let rep = fs.handle_fuse(&make_hdr(FUSE_MKDIR, 48, dir_ino, &mk_stale)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let new_dir_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        assert!(!fs.state().inodes.get(&new_dir_ino).unwrap().paths.is_empty());
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 49, dir_ino, b"stale_file.txt\0")).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let new_file_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPEN, 50, new_file_ino, &0u32.to_le_bytes())).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0, "host-replaced file must be openable");
        // READDIRPLUS over the directory after unrelated creates also resolves
        // valid openable nodeids (never pathless). Release `dir_a_fh` first
        // since this test instance caps `max_open_dirs` at 2.
        let rep = fs.handle_fuse(&make_hdr(FUSE_RELEASEDIR, 51, dir_a_ino, &dir_a_fh.to_le_bytes())).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPENDIR, 52, dir_ino, &[0u8; 8])).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let rd_fh = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let mut rd_body = Vec::new();
        rd_body.extend_from_slice(&rd_fh.to_le_bytes());
        rd_body.extend_from_slice(&0u64.to_le_bytes());
        rd_body.extend_from_slice(&8192u32.to_le_bytes());
        let rep = fs.handle_fuse(&make_hdr(FUSE_READDIRPLUS, 53, dir_ino, &rd_body)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let mut pos = 16usize;
        let mut found_stale_file = None;
        let mut found_stale_dir = None;
        while pos + 152 <= rep.len() {
            let entry_nodeid = u64::from_le_bytes(rep[pos..pos + 8].try_into().unwrap());
            let namelen = u32::from_le_bytes(rep[pos + 144..pos + 148].try_into().unwrap()) as usize;
            let name = &rep[pos + 152..pos + 152 + namelen];
            if entry_nodeid != 0 {
                assert!(
                    !fs.state().inodes.get(&entry_nodeid).unwrap().paths.is_empty(),
                    "READDIRPLUS must never return a pathless inode"
                );
            }
            if name == b"stale_file.txt" {
                found_stale_file = Some(entry_nodeid);
            } else if name == b"stale_dir" {
                found_stale_dir = Some(entry_nodeid);
            }
            pos += (152 + namelen + 7) & !7;
        }
        let rd_file_ino = found_stale_file.expect("READDIRPLUS must include stale_file.txt");
        assert_ne!(rd_file_ino, 0, "uncontended READDIRPLUS must return nonzero nodeid for stale_file.txt");
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPEN, 54, rd_file_ino, &0u32.to_le_bytes())).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0, "READDIRPLUS file nodeid must be openable");
        let rd_dir_ino = found_stale_dir.expect("READDIRPLUS must include stale_dir");
        assert_ne!(rd_dir_ino, 0, "uncontended READDIRPLUS must return nonzero nodeid for stale_dir");

        // 13. take_fds_for_close marks the device closing so opened_root never
        //     re-caches root fds during VM teardown.
        let drained = fs.take_fds_for_close();
        assert!(!drained.is_empty());
        drop(drained);
        assert_eq!(fs.opened_root(0).unwrap_err(), LINUX_EIO);
        assert!(fs.roots[0].opened.read().unwrap().is_none());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn concurrent_parent_rename_does_not_leave_stale_child_paths_or_false_enoent() {
        let base = std::env::temp_dir().join(format!("kiri-hvf-fs-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("share");
        let parent = root.join("p1");
        std::fs::create_dir_all(&parent).unwrap();
        std::fs::write(parent.join("seed.txt"), b"seed").unwrap();

        let fs = Arc::new(VirtioFs::new(Share {
            tag: "kiri-mac".into(),
            dirs: vec![ShareDir { name: "work".into(), dir: root.clone(), read_only: false }],
        }));
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 1, ROOT_INODE, b"work\0")).unwrap();
        let root_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 2, root_ino, b"p1\0")).unwrap();
        let parent_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 3, parent_ino, b"seed.txt\0")).unwrap();
        let seed_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());

        let done = Arc::new(AtomicBool::new(false));
        let fs_ren = Arc::clone(&fs);
        let done_ren = Arc::clone(&done);
        let renamer = std::thread::spawn(move || {
            let mut at_p1 = true;
            let mut seq = 100u64;
            while !done_ren.load(Ordering::Acquire) {
                let mut body = Vec::new();
                body.extend_from_slice(&root_ino.to_le_bytes());
                if at_p1 {
                    body.extend_from_slice(b"p1\0p2\0");
                } else {
                    body.extend_from_slice(b"p2\0p1\0");
                }
                let rep = fs_ren.handle_fuse(&make_hdr(FUSE_RENAME, seq, root_ino, &body)).unwrap();
                assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
                at_p1 = !at_p1;
                seq += 1;
            }
        });

        let mut created = Vec::new();
        for i in 0..40u64 {
            // MKDIR under the moving parent must index at the parent's current path.
            let mut mk = Vec::new();
            mk.extend_from_slice(&0o755u32.to_le_bytes());
            mk.extend_from_slice(&0u32.to_le_bytes());
            mk.extend_from_slice(format!("sub-{i}\0").as_bytes());
            let rep = fs.handle_fuse(&make_hdr(FUSE_MKDIR, 1000 + i, parent_ino, &mk)).unwrap();
            assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
            let child_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
            created.push((child_ino, format!("sub-{i}")));

            // GETATTR on an existing file inside the moving parent must not fail ENOENT.
            let rep = fs.handle_fuse(&make_hdr(FUSE_GETATTR, 2000 + i, seed_ino, &[0u8; 16])).unwrap();
            assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        }
        done.store(true, Ordering::Release);
        renamer.join().unwrap();

        // After renames stop, every created child directory must be live and
        // reachable by its nodeid (GETATTR) with a path matching its parent.
        let parent_alias = fs.state().inodes.get(&parent_ino).unwrap().primary_alias().unwrap().1.clone();
        for (idx, (child_ino, name)) in created.iter().enumerate() {
            let rep = fs.handle_fuse(&make_hdr(FUSE_GETATTR, 3000 + idx as u64, *child_ino, &[0u8; 16])).unwrap();
            assert_eq!(
                i32::from_le_bytes(rep[4..8].try_into().unwrap()),
                0,
                "child {name} lost after concurrent parent rename"
            );
            let child_alias = fs.state().inodes.get(child_ino).unwrap().primary_alias().unwrap().1.clone();
            assert_eq!(child_alias, parent_alias.join(name));
        }

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn virtio_fs_fallocate_mode0_returns_eopnotsupp_and_modes_strip_suid_sgid() {
        use std::os::unix::fs::PermissionsExt;

        let base = std::env::temp_dir().join(format!("kiri-hvf-fs-hardening-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("grow.txt"), b"0123456789abcdef").unwrap();

        let fs = VirtioFs::new(Share {
            tag: "kiri-mac".to_owned(),
            dirs: vec![ShareDir { name: "proj".to_owned(), dir: base.clone(), read_only: false }],
        });
        let init = fs.handle_fuse(&make_hdr(FUSE_INIT, 1, 0, &[7, 0, 0, 0, 31, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])).unwrap();
        assert_eq!(i32::from_le_bytes(init[4..8].try_into().unwrap()), 0);

        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 2, 1, b"proj\0")).unwrap();
        let proj_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());

        // 1. FUSE_FALLOCATE mode 0 returns EOPNOTSUPP and never truncates host data.
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 3, proj_ino, b"grow.txt\0")).unwrap();
        let grow_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPEN, 4, grow_ino, &2u32.to_le_bytes())).unwrap();
        let gfh = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let mut fbody = Vec::new();
        fbody.extend_from_slice(&gfh.to_le_bytes());
        fbody.extend_from_slice(&0u64.to_le_bytes());
        fbody.extend_from_slice(&4u64.to_le_bytes());
        fbody.extend_from_slice(&0u32.to_le_bytes()); // mode 0
        fbody.extend_from_slice(&0u32.to_le_bytes());
        let rep = fs.handle_fuse(&make_hdr(FUSE_FALLOCATE, 5, grow_ino, &fbody)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_EOPNOTSUPP);
        assert_eq!(std::fs::read(base.join("grow.txt")).unwrap(), b"0123456789abcdef");

        // 2. FUSE_CREATE and FUSE_SETATTR strip S_ISUID (0o4000) and S_ISGID (0o2000).
        let mut cbody = Vec::new();
        cbody.extend_from_slice(&2u32.to_le_bytes()); // flags
        cbody.extend_from_slice(&0o6755u32.to_le_bytes()); // mode with suid + sgid
        cbody.extend_from_slice(&0u32.to_le_bytes()); // umask
        cbody.extend_from_slice(&0u32.to_le_bytes()); // open_flags
        cbody.extend_from_slice(b"suid.bin\0");
        let rep = fs.handle_fuse(&make_hdr(FUSE_CREATE, 6, proj_ino, &cbody)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let suid_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let mode = std::fs::metadata(base.join("suid.bin")).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode & 0o6000, 0, "FUSE_CREATE must strip S_ISUID/S_ISGID: {mode:#o}");

        let mut sbody = vec![0u8; 88];
        sbody[0..4].copy_from_slice(&FATTR_MODE.to_le_bytes());
        sbody[64..68].copy_from_slice(&0o7755u32.to_le_bytes());
        let rep = fs.handle_fuse(&make_hdr(FUSE_SETATTR, 7, suid_ino, &sbody)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let mode2 = std::fs::metadata(base.join("suid.bin")).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode2 & 0o6000, 0, "FUSE_SETATTR must strip S_ISUID/S_ISGID: {mode2:#o}");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn virtio_fs_supports_1mib_max_pages_direct_read_and_1024_slot_ring() {
        use super::super::mem::{GuestMemory, RAM_BASE};
        use super::super::virtio::{VRING_DESC_F_NEXT, VRING_DESC_F_WRITE};

        let base = std::env::temp_dir().join(format!("kiri-hvf-fs-1mib-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        // 1 MiB + 123 KiB file with a deterministic non-zero pattern across every page.
        let file_len = FUSE_MAX_READ_BYTES + 123 * 1024;
        let data: Vec<u8> = (0..file_len).map(|i| ((i.wrapping_mul(31) ^ (i >> 8)) & 0xff) as u8).collect();
        std::fs::write(base.join("big.bin"), &data).unwrap();

        let mut fs = VirtioFs::new(Share {
            tag: "kiri-mac".to_owned(),
            dirs: vec![ShareDir { name: "proj".to_owned(), dir: base.clone(), read_only: false }],
        });

        // 1. Both VirtioDevice and ConcurrentVirtioDevice advertise a 1,024-slot ring.
        assert_eq!(VirtioDevice::queue_max(&fs), 1024);
        assert_eq!(ConcurrentVirtioDevice::queue_max(&fs), 1024);

        // 2. FUSE_INIT negotiates FUSE_MAX_PAGES with max_pages = 256 (1 MiB).
        let mut init_in = Vec::new();
        init_in.extend_from_slice(&7u32.to_le_bytes()); // major
        init_in.extend_from_slice(&39u32.to_le_bytes()); // minor
        init_in.extend_from_slice(&(2 * 1024 * 1024u32).to_le_bytes()); // max_readahead
        init_in.extend_from_slice(&FUSE_MAX_PAGES.to_le_bytes()); // flags
        let init_rep = fs.handle_fuse(&make_hdr(FUSE_INIT, 1, 0, &init_in)).unwrap();
        assert_eq!(i32::from_le_bytes(init_rep[4..8].try_into().unwrap()), 0);
        let init_body = &init_rep[16..];
        let max_ra = u32::from_le_bytes(init_body[8..12].try_into().unwrap());
        let out_flags = u32::from_le_bytes(init_body[12..16].try_into().unwrap());
        let max_pages = u16::from_le_bytes(init_body[28..30].try_into().unwrap());
        assert_eq!(max_ra, FUSE_MAX_READ_BYTES as u32);
        assert_ne!(out_flags & FUSE_MAX_PAGES, 0);
        assert_eq!(max_pages, 256);

        // 3. Direct FUSE_READ reads a full 1 MiB chunk, clamps oversized requests,
        //    handles partial EOF tail reads, and returns a clean 16-byte header on EBADF.
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 2, ROOT_INODE, b"proj\0")).unwrap();
        let proj_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 3, proj_ino, b"big.bin\0")).unwrap();
        let file_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPEN, 4, file_ino, &0u32.to_le_bytes())).unwrap();
        let fh = u64::from_le_bytes(rep[16..24].try_into().unwrap());

        let make_read = |unique: u64, handle: u64, off: u64, size: u32| {
            let mut body = Vec::new();
            body.extend_from_slice(&handle.to_le_bytes());
            body.extend_from_slice(&off.to_le_bytes());
            body.extend_from_slice(&size.to_le_bytes());
            make_hdr(FUSE_READ, unique, file_ino, &body)
        };

        let rep_full = fs.handle_fuse(&make_read(5, fh, 0, FUSE_MAX_READ_BYTES as u32)).unwrap();
        assert_eq!(i32::from_le_bytes(rep_full[4..8].try_into().unwrap()), 0);
        assert_eq!(u32::from_le_bytes(rep_full[0..4].try_into().unwrap()) as usize, 16 + FUSE_MAX_READ_BYTES);
        assert_eq!(&rep_full[16..], &data[..FUSE_MAX_READ_BYTES]);

        let rep_clamped = fs.handle_fuse(&make_read(6, fh, 0, (2 * FUSE_MAX_READ_BYTES) as u32)).unwrap();
        assert_eq!(rep_clamped.len(), 16 + FUSE_MAX_READ_BYTES);
        assert_eq!(&rep_clamped[16..], &data[..FUSE_MAX_READ_BYTES]);

        let rep_tail = fs.handle_fuse(&make_read(7, fh, FUSE_MAX_READ_BYTES as u64, FUSE_MAX_READ_BYTES as u32)).unwrap();
        assert_eq!(i32::from_le_bytes(rep_tail[4..8].try_into().unwrap()), 0);
        assert_eq!(&rep_tail[16..], &data[FUSE_MAX_READ_BYTES..]);

        let rep_bad = fs.handle_fuse(&make_read(8, fh + 999, 0, 4096)).unwrap();
        assert_eq!(rep_bad.len(), 16);
        assert_eq!(u32::from_le_bytes(rep_bad[0..4].try_into().unwrap()), 16);
        assert_eq!(i32::from_le_bytes(rep_bad[4..8].try_into().unwrap()), -LINUX_EBADF);

        // 4. End-to-end 259-descriptor direct chain (in-header + read args +
        //    out-header + 256 x 4 KiB pages, matching Linux 6.18 virtio-fs) on
        //    a 1,024-slot VirtQueue without indirect descriptors.
        let mem = GuestMemory::new_for_test(4 * 1024 * 1024);
        let desc_addr = RAM_BASE;
        let avail_addr = RAM_BASE + 16 * 1024;
        let used_addr = RAM_BASE + 32 * 1024;
        let req_hdr_addr = RAM_BASE + 64 * 1024;
        let req_args_addr = RAM_BASE + 65 * 1024;
        let out_hdr_addr = RAM_BASE + 68 * 1024;
        let pages_base = RAM_BASE + 128 * 1024;

        let req_bytes = make_read(9, fh, 0, FUSE_MAX_READ_BYTES as u32);
        mem.write_bytes(req_hdr_addr, &req_bytes[..40]).unwrap();
        mem.write_bytes(req_args_addr, &req_bytes[40..]).unwrap();

        let write_desc = |idx: u16, addr: u64, len: u32, flags: u16, next: u16| {
            let off = desc_addr + (idx as u64) * 16;
            mem.write_bytes(off, &addr.to_le_bytes()).unwrap();
            mem.write_u32(off + 8, len).unwrap();
            mem.write_u16(off + 12, flags).unwrap();
            mem.write_u16(off + 14, next).unwrap();
        };
        write_desc(0, req_hdr_addr, 40, VRING_DESC_F_NEXT, 1);
        write_desc(1, req_args_addr, (req_bytes.len() - 40) as u32, VRING_DESC_F_NEXT, 2);
        write_desc(2, out_hdr_addr, 16, VRING_DESC_F_WRITE | VRING_DESC_F_NEXT, 3);
        for p in 0..256u16 {
            let idx = 3 + p;
            let flags = if p < 255 { VRING_DESC_F_WRITE | VRING_DESC_F_NEXT } else { VRING_DESC_F_WRITE };
            write_desc(idx, pages_base + (p as u64) * 4096, 4096, flags, idx + 1);
        }
        mem.write_u16(avail_addr + 4, 0).unwrap();
        mem.write_u16(avail_addr + 2, 1).unwrap();

        let mut q = VirtQueue::new_for_test(1024, desc_addr, avail_addr, used_addr);
        assert!(fs.handle_queue(1, &mut q, &mem));
        assert_eq!(mem.read_u16(used_addr + 2).unwrap(), 1);
        assert_eq!(mem.read_u32(used_addr + 8).unwrap() as usize, 16 + FUSE_MAX_READ_BYTES);

        let mut hdr = [0u8; 16];
        mem.read_bytes(out_hdr_addr, &mut hdr).unwrap();
        assert_eq!(u32::from_le_bytes(hdr[0..4].try_into().unwrap()) as usize, 16 + FUSE_MAX_READ_BYTES);
        assert_eq!(i32::from_le_bytes(hdr[4..8].try_into().unwrap()), 0);
        assert_eq!(u64::from_le_bytes(hdr[8..16].try_into().unwrap()), 9);
        let mut got = vec![0u8; FUSE_MAX_READ_BYTES];
        mem.read_bytes(pages_base, &mut got).unwrap();
        assert_eq!(got, data[..FUSE_MAX_READ_BYTES]);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn virtio_fs_bulk_readdir_matches_fstatat_across_types_rfork_unicode_and_multibatch() {
        use std::os::unix::net::UnixListener;

        let base = std::env::temp_dir().join(format!("kiri-hvf-fs-bulk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let sub = base.join("mix");
        std::fs::create_dir_all(&sub).unwrap();

        // 1. Regular file + hard link
        std::fs::write(sub.join("reg.txt"), b"hello world!").unwrap();
        std::fs::hard_link(sub.join("reg.txt"), sub.join("reg_hard.txt")).unwrap();
        // 2. Empty file + 000 mode + executable 0755
        std::fs::write(sub.join("empty"), b"").unwrap();
        std::fs::write(sub.join("zero"), b"").unwrap();
        std::fs::set_permissions(sub.join("zero"), std::os::unix::fs::PermissionsExt::from_mode(0o000)).unwrap();
        std::fs::write(sub.join("exec.sh"), b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(sub.join("exec.sh"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        // 3. Resource-fork file: st_size must match data fork, st_blocks must match total alloc
        let rfork_path = sub.join("rfork");
        std::fs::write(&rfork_path, b"data").unwrap();
        let rfork_cs = CString::new(rfork_path.as_os_str().as_bytes()).unwrap();
        let rfork_val = b"0123456789abcdef0123456789abcdef";
        let rc = unsafe {
            libc::setxattr(
                rfork_cs.as_ptr(),
                c"com.apple.ResourceFork".as_ptr(),
                rfork_val.as_ptr().cast(),
                rfork_val.len(),
                0,
                0,
            )
        };
        assert_eq!(rc, 0, "setxattr ResourceFork failed");
        // 4. Sparse file (128 KiB hole + 4 bytes)
        {
            use std::io::{Seek, SeekFrom, Write};
            let mut f = std::fs::File::create(sub.join("sparse.bin")).unwrap();
            f.seek(SeekFrom::Start(128 * 1024)).unwrap();
            f.write_all(b"tail").unwrap();
        }
        // 5. Short symlink and 200-byte symlink
        std::os::unix::fs::symlink("reg.txt", sub.join("sym_short")).unwrap();
        let long_target = "a".repeat(200);
        std::os::unix::fs::symlink(&long_target, sub.join("sym_long")).unwrap();
        // 6. Empty dir, populated dir, and sticky dir
        std::fs::create_dir(sub.join("dir_empty")).unwrap();
        std::fs::create_dir(sub.join("dir_three")).unwrap();
        for i in 0..3 {
            std::fs::write(sub.join("dir_three").join(format!("c{i}")), b"x").unwrap();
        }
        std::fs::create_dir(sub.join("dir_sticky")).unwrap();
        std::fs::set_permissions(sub.join("dir_sticky"), std::os::unix::fs::PermissionsExt::from_mode(0o1755)).unwrap();
        // 7. FIFO, Unix socket, and Unicode filename
        let fifo_cs = CString::new(sub.join("named.fifo").as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo_cs.as_ptr(), 0o644) }, 0);
        let _sock = UnixListener::bind(sub.join("test.sock")).unwrap();
        std::fs::write(sub.join("caf\u{00e9}-\u{65e5}\u{672c}\u{8a9e}.txt"), b"utf8").unwrap();

        let fs = VirtioFs::new(Share {
            tag: "kiri-mac".to_owned(),
            dirs: vec![ShareDir { name: "proj".to_owned(), dir: base.clone(), read_only: false }],
        });

        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 1, ROOT_INODE, b"proj\0")).unwrap();
        let proj_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 2, proj_ino, b"mix\0")).unwrap();
        let mix_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());

        let epoch = fs.state().epoch;
        let plus_snap = fs.snapshot_dir(mix_ino, epoch, true, false).unwrap();
        let plain_snap = fs.snapshot_dir(mix_ino, epoch, false, false).unwrap();

        let mix_cs = CString::new(sub.as_os_str().as_bytes()).unwrap();
        let dfd = unsafe { libc::open(mix_cs.as_ptr(), libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) };
        assert!(dfd >= 0);

        // Compare every entry from getattrlistbulk(plus=true) bit-for-bit against fstatat.
        let mut seen = HashSet::new();
        for e in &plus_snap {
            if e.name == b"." || e.name == b".." {
                continue;
            }
            assert!(seen.insert(e.name.clone()), "duplicate entry {:?}", String::from_utf8_lossy(&e.name));
            let bulk_st = e.stat.expect("plus snapshot must populate stat");
            let leaf_cs = CString::new(e.name.as_slice()).unwrap();
            let mut ref_st: libc::stat = unsafe { std::mem::zeroed() };
            assert_eq!(
                unsafe { libc::fstatat(dfd, leaf_cs.as_ptr(), &mut ref_st, libc::AT_SYMLINK_NOFOLLOW) },
                0
            );
            let label = String::from_utf8_lossy(&e.name);
            assert_eq!(bulk_st.st_dev, ref_st.st_dev, "st_dev mismatch on {label}");
            assert_eq!(bulk_st.st_ino, ref_st.st_ino, "st_ino mismatch on {label}");
            assert_eq!(bulk_st.st_mode, ref_st.st_mode, "st_mode mismatch on {label}");
            assert_eq!(bulk_st.st_nlink, ref_st.st_nlink, "st_nlink mismatch on {label}");
            assert_eq!(bulk_st.st_size, ref_st.st_size, "st_size mismatch on {label}");
            assert_eq!(bulk_st.st_blocks, ref_st.st_blocks, "st_blocks mismatch on {label}");
            assert_eq!(bulk_st.st_blksize, ref_st.st_blksize, "st_blksize mismatch on {label}");
            assert_eq!(bulk_st.st_rdev, ref_st.st_rdev, "st_rdev mismatch on {label}");
            assert_eq!(bulk_st.st_mtime, ref_st.st_mtime, "st_mtime mismatch on {label}");
            assert_eq!(bulk_st.st_mtime_nsec, ref_st.st_mtime_nsec, "st_mtime_nsec mismatch on {label}");
            assert_eq!(bulk_st.st_ctime, ref_st.st_ctime, "st_ctime mismatch on {label}");
            assert_eq!(bulk_st.st_ctime_nsec, ref_st.st_ctime_nsec, "st_ctime_nsec mismatch on {label}");
            assert_eq!(bulk_st.st_atime, ref_st.st_atime, "st_atime mismatch on {label}");
            assert_eq!(bulk_st.st_atime_nsec, ref_st.st_atime_nsec, "st_atime_nsec mismatch on {label}");
            assert_eq!(e.ino, fs.guest_ino(&ref_st), "guest_ino mismatch on {label}");
            assert_eq!(e.dtype, dtype_from_mode(u32::from(ref_st.st_mode)), "dtype mismatch on {label}");
        }
        assert_eq!(seen.len(), 15, "expected all 15 mixed entries");

        // Plain READDIR snapshot must omit stat while returning exact ino, dtype, and names.
        let mut plain_seen = HashSet::new();
        for e in &plain_snap {
            if e.name == b"." || e.name == b".." {
                continue;
            }
            assert!(e.stat.is_none(), "plain READDIR should not synthesize full stat");
            let leaf_cs = CString::new(e.name.as_slice()).unwrap();
            let mut ref_st: libc::stat = unsafe { std::mem::zeroed() };
            assert_eq!(
                unsafe { libc::fstatat(dfd, leaf_cs.as_ptr(), &mut ref_st, libc::AT_SYMLINK_NOFOLLOW) },
                0
            );
            assert_eq!(e.ino, fs.guest_ino(&ref_st));
            assert_eq!(e.dtype, dtype_from_mode(u32::from(ref_st.st_mode)));
            assert!(plain_seen.insert(e.name.clone()));
        }
        assert_eq!(plain_seen, seen);

        // Fallback readdir+fstatat helper must produce the exact same entry set.
        let mut fb_entries = Vec::new();
        fs.snapshot_dir_readdir_fallback(dfd, 0, Path::new("mix"), &mut fb_entries).unwrap();
        let fb_names: HashSet<Vec<u8>> = fb_entries.into_iter().map(|e| e.name).collect();
        assert_eq!(fb_names, seen);

        // push_entry_via_fstatat must skip ENOENT while propagating real errors like EBADF.
        let mut err_entries = Vec::new();
        assert_eq!(
            fs.push_entry_via_fstatat(dfd, 0, Path::new("mix"), b"vanished_concurrently".to_vec(), &mut err_entries),
            Ok(())
        );
        assert!(err_entries.is_empty());
        assert_eq!(
            fs.push_entry_via_fstatat(-1, 0, Path::new("mix"), b"reg.txt".to_vec(), &mut err_entries),
            Err(LINUX_EBADF),
            "substantive fstatat errors must propagate instead of silently dropping entries"
        );
        unsafe { libc::close(dfd) };

        // 8. Large 1,500-entry directory spanning multiple 64 KiB bulk buffers and
        //    multiple FUSE READDIR / READDIRPLUS batches (no duplicates, no drops).
        let big = base.join("many1500");
        std::fs::create_dir(&big).unwrap();
        for i in 0..1500 {
            std::fs::write(big.join(format!("item_{i:04}.txt")), b"v").unwrap();
        }
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 3, proj_ino, b"many1500\0")).unwrap();
        let big_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());

        for (opcode, hdr_sz) in [(FUSE_READDIR, 24usize), (FUSE_READDIRPLUS, 152usize)] {
            let rep = fs.handle_fuse(&make_hdr(FUSE_OPENDIR, 10, big_ino, &[0u8; 8])).unwrap();
            let fh = u64::from_le_bytes(rep[16..24].try_into().unwrap());
            let mut off = 0u64;
            let mut names = HashSet::new();
            loop {
                let mut body = Vec::new();
                body.extend_from_slice(&fh.to_le_bytes());
                body.extend_from_slice(&off.to_le_bytes());
                body.extend_from_slice(&4096u32.to_le_bytes());
                let rep = fs.handle_fuse(&make_hdr(opcode, 11 + off, big_ino, &body)).unwrap();
                assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
                if rep.len() == 16 {
                    break;
                }
                let mut pos = 16usize;
                while pos + hdr_sz <= rep.len() {
                    let meta_off = if opcode == FUSE_READDIRPLUS { pos + 128 } else { pos };
                    let next_off = u64::from_le_bytes(rep[meta_off + 8..meta_off + 16].try_into().unwrap());
                    let nlen = u32::from_le_bytes(rep[meta_off + 16..meta_off + 20].try_into().unwrap()) as usize;
                    let name = rep[pos + hdr_sz..pos + hdr_sz + nlen].to_vec();
                    assert!(names.insert(name), "duplicate entry in opcode {opcode}");
                    off = next_off;
                    pos += (hdr_sz + nlen + 7) & !7;
                }
            }
            let _ = fs.handle_fuse(&make_hdr(FUSE_RELEASEDIR, 9999, big_ino, &fh.to_le_bytes()));
            assert_eq!(names.len(), 1502, "expected 1500 files + . and .. for opcode {opcode}");
        }

        // 9. Share-root listing twice in a row must never mutate the shared root fd cursor.
        let s1 = fs.snapshot_dir(proj_ino, epoch, false, false).unwrap();
        let s2 = fs.snapshot_dir(proj_ino, epoch, true, false).unwrap();
        let n1: HashSet<Vec<u8>> = s1.into_iter().map(|e| e.name).collect();
        let n2: HashSet<Vec<u8>> = s2.into_iter().map(|e| e.name).collect();
        assert_eq!(n1, n2);
        assert!(n1.contains(b"mix".as_slice()) && n1.contains(b"many1500".as_slice()));

        std::fs::set_permissions(sub.join("zero"), std::os::unix::fs::PermissionsExt::from_mode(0o644)).unwrap();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn virtio_fs_create_excl_fifo_safety_umask_and_single_walk_open() {
        let base = std::env::temp_dir().join(format!("kiri-hvf-fs-create-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        let fifo_path = base.join("blocked.fifo");
        let fifo_cs = CString::new(fifo_path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo_cs.as_ptr(), 0o644) }, 0);

        let fs = VirtioFs::new(Share {
            tag: "kiri-mac".to_owned(),
            dirs: vec![ShareDir { name: "proj".to_owned(), dir: base.clone(), read_only: false }],
        });
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 1, ROOT_INODE, b"proj\0")).unwrap();
        let proj_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());

        // 1. FUSE_CREATE with O_CREAT | O_EXCL on a FIFO with a blocked host writer
        //    must return -EEXIST without waking the writer.
        let writer_entered = Arc::new(AtomicBool::new(false));
        let writer_woke = Arc::new(AtomicBool::new(false));
        let we = Arc::clone(&writer_entered);
        let ww = Arc::clone(&writer_woke);
        let fp = fifo_path.clone();
        let t = std::thread::spawn(move || {
            let cs = CString::new(fp.as_os_str().as_bytes()).unwrap();
            we.store(true, Ordering::SeqCst);
            let fd = unsafe { libc::open(cs.as_ptr(), libc::O_WRONLY | libc::O_CLOEXEC) };
            ww.store(true, Ordering::SeqCst);
            if fd >= 0 {
                unsafe { libc::close(fd) };
            }
        });
        while !writer_entered.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        std::thread::sleep(Duration::from_millis(30));
        assert!(!writer_woke.load(Ordering::SeqCst));

        let mut c_excl = Vec::new();
        c_excl.extend_from_slice(&(2u32 | LINUX_O_CREAT | LINUX_O_EXCL).to_le_bytes());
        c_excl.extend_from_slice(&0o644u32.to_le_bytes());
        c_excl.extend_from_slice(&0u32.to_le_bytes());
        c_excl.extend_from_slice(&0u32.to_le_bytes());
        c_excl.extend_from_slice(b"blocked.fifo\0");
        let rep = fs.handle_fuse(&make_hdr(FUSE_CREATE, 2, proj_ino, &c_excl)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_EEXIST);
        std::thread::sleep(Duration::from_millis(30));
        assert!(!writer_woke.load(Ordering::SeqCst), "O_CREAT|O_EXCL on FIFO must not wake host writer");

        // Unblock writer cleanly.
        let rfd = unsafe { libc::open(fifo_cs.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
        assert!(rfd >= 0);
        t.join().unwrap();
        unsafe { libc::close(rfd) };

        // 2. FUSE_CREATE with 0o644, 0o666 (umask-masked), and 0o1644 (sticky) must
        //    all report and persist the exact guest-masked mode, while FUSE_CREATE
        //    on an existing 0o600 file must preserve its mode.
        for (req_id, name, mode, umask, expect_mode) in [
            (3u64, "m644.txt", 0o644u32, 0u32, 0o644u32),
            (4u64, "m666.txt", 0o666u32, 0u32, 0o666u32),
            (5u64, "m1644.txt", 0o1644u32, 0u32, 0o1644u32),
            (6u64, "masked.txt", 0o666u32, 0o022u32, 0o644u32),
        ] {
            let mut body = Vec::new();
            body.extend_from_slice(&(2u32 | LINUX_O_CREAT | LINUX_O_EXCL).to_le_bytes());
            body.extend_from_slice(&mode.to_le_bytes());
            body.extend_from_slice(&umask.to_le_bytes());
            body.extend_from_slice(&0u32.to_le_bytes());
            body.extend_from_slice(name.as_bytes());
            body.push(0);
            let rep = fs.handle_fuse(&make_hdr(FUSE_CREATE, req_id, proj_ino, &body)).unwrap();
            assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0, "create {name} failed");
            let attr_mode = u32::from_le_bytes(rep[16 + 100..16 + 104].try_into().unwrap()) & 0o1777;
            assert_eq!(attr_mode, expect_mode, "reply mode mismatch for {name}");
            let disk_mode = std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(base.join(name)).unwrap().permissions()) & 0o1777;
            assert_eq!(disk_mode, expect_mode, "disk mode mismatch for {name}");
        }

        // Existing 0o600 file opened via FUSE_CREATE (without O_EXCL) keeps mode 0o600.
        std::fs::write(base.join("keep600.txt"), b"hi").unwrap();
        std::fs::set_permissions(base.join("keep600.txt"), std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
        let mut body = Vec::new();
        body.extend_from_slice(&(2u32 | LINUX_O_CREAT).to_le_bytes());
        body.extend_from_slice(&0o666u32.to_le_bytes());
        body.extend_from_slice(&0u32.to_le_bytes());
        body.extend_from_slice(&0u32.to_le_bytes());
        body.extend_from_slice(b"keep600.txt\0");
        let rep = fs.handle_fuse(&make_hdr(FUSE_CREATE, 7, proj_ino, &body)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let disk_mode = std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(base.join("keep600.txt")).unwrap().permissions()) & 0o1777;
        assert_eq!(disk_mode, 0o600, "FUSE_CREATE on existing file must not overwrite its mode");

        // 3. Single-walk open_node_verified still blocks parent symlink escape.
        let sub = base.join("real_dir");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(sub.join("secret.txt"), b"ok").unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 8, proj_ino, b"real_dir\0")).unwrap();
        let sub_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 9, sub_ino, b"secret.txt\0")).unwrap();
        let file_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        // Swap real_dir to a symlink to /etc on the host before FUSE_OPEN.
        std::fs::remove_dir_all(&sub).unwrap();
        std::os::unix::fs::symlink("/etc", &sub).unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPEN, 10, file_ino, &0u32.to_le_bytes())).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_ELOOP);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn virtio_fs_supports_1mib_write_and_msdos_empty_file_key_refresh() {
        use super::super::mem::{GuestMemory, RAM_BASE};
        use super::super::virtio::{VRING_DESC_F_NEXT, VRING_DESC_F_WRITE};

        let base = std::env::temp_dir().join(format!("kiri-hvf-fs-1mib-wr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        let mut fs = VirtioFs::new(Share {
            tag: "kiri-mac".to_owned(),
            dirs: vec![ShareDir { name: "proj".to_owned(), dir: base.clone(), read_only: false }],
        });

        // 1. FUSE_INIT advertises max_write = 1 MiB.
        let mut init_in = Vec::new();
        init_in.extend_from_slice(&7u32.to_le_bytes());
        init_in.extend_from_slice(&39u32.to_le_bytes());
        init_in.extend_from_slice(&(2 * 1024 * 1024u32).to_le_bytes());
        init_in.extend_from_slice(&FUSE_MAX_PAGES.to_le_bytes());
        let init_rep = fs.handle_fuse(&make_hdr(FUSE_INIT, 1, 0, &init_in)).unwrap();
        assert_eq!(i32::from_le_bytes(init_rep[4..8].try_into().unwrap()), 0);
        let max_write = u32::from_le_bytes(init_rep[16 + 20..16 + 24].try_into().unwrap());
        assert_eq!(max_write, FUSE_MAX_WRITE_BYTES);

        // 2. End-to-end 1 MiB FUSE_WRITE across a 259-descriptor direct VirtQueue chain
        //    (in-header + write args + 256 x 4 KiB pages + out-header/write-out).
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 2, ROOT_INODE, b"proj\0")).unwrap();
        let proj_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let mut cbody = Vec::new();
        cbody.extend_from_slice(&(2u32 | LINUX_O_CREAT | LINUX_O_EXCL).to_le_bytes());
        cbody.extend_from_slice(&0o644u32.to_le_bytes());
        cbody.extend_from_slice(&0u32.to_le_bytes());
        cbody.extend_from_slice(&0u32.to_le_bytes());
        cbody.extend_from_slice(b"write1m.bin\0");
        let rep = fs.handle_fuse(&make_hdr(FUSE_CREATE, 3, proj_ino, &cbody)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let file_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let fh = u64::from_le_bytes(rep[16 + 128..16 + 136].try_into().unwrap());

        let payload: Vec<u8> = (0..FUSE_MAX_WRITE_BYTES as usize)
            .map(|i| ((i.wrapping_mul(17) ^ (i >> 7)) & 0xff) as u8)
            .collect();

        let mem = GuestMemory::new_for_test(4 * 1024 * 1024);
        let desc_addr = RAM_BASE;
        let avail_addr = RAM_BASE + 16 * 1024;
        let used_addr = RAM_BASE + 32 * 1024;
        let in_hdr_addr = RAM_BASE + 64 * 1024;
        let wr_args_addr = RAM_BASE + 65 * 1024;
        let pages_base = RAM_BASE + 128 * 1024;
        let out_addr = RAM_BASE + 128 * 1024 + (FUSE_MAX_WRITE_BYTES as u64) + 4096;

        let mut in_hdr = Vec::with_capacity(40);
        let total_in_len = (40 + 40 + payload.len()) as u32;
        in_hdr.extend_from_slice(&total_in_len.to_le_bytes());
        in_hdr.extend_from_slice(&FUSE_WRITE.to_le_bytes());
        in_hdr.extend_from_slice(&4u64.to_le_bytes()); // unique
        in_hdr.extend_from_slice(&file_ino.to_le_bytes());
        in_hdr.extend_from_slice(&[0u8; 16]);
        mem.write_bytes(in_hdr_addr, &in_hdr).unwrap();

        let mut wr_args = [0u8; 40];
        wr_args[0..8].copy_from_slice(&fh.to_le_bytes());
        wr_args[8..16].copy_from_slice(&0u64.to_le_bytes()); // offset
        wr_args[16..20].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        mem.write_bytes(wr_args_addr, &wr_args).unwrap();
        mem.write_bytes(pages_base, &payload).unwrap();

        let write_desc = |idx: u16, addr: u64, len: u32, flags: u16, next: u16| {
            let off = desc_addr + (idx as u64) * 16;
            mem.write_bytes(off, &addr.to_le_bytes()).unwrap();
            mem.write_u32(off + 8, len).unwrap();
            mem.write_u16(off + 12, flags).unwrap();
            mem.write_u16(off + 14, next).unwrap();
        };
        write_desc(0, in_hdr_addr, 40, VRING_DESC_F_NEXT, 1);
        write_desc(1, wr_args_addr, 40, VRING_DESC_F_NEXT, 2);
        for p in 0..256u16 {
            let idx = 2 + p;
            write_desc(idx, pages_base + (p as u64) * 4096, 4096, VRING_DESC_F_NEXT, idx + 1);
        }
        write_desc(258, out_addr, 24, VRING_DESC_F_WRITE, 0);
        mem.write_u16(avail_addr + 4, 0).unwrap();
        mem.write_u16(avail_addr + 2, 1).unwrap();

        let mut q = VirtQueue::new_for_test(1024, desc_addr, avail_addr, used_addr);
        assert!(fs.handle_queue(1, &mut q, &mem));
        let mut out_rep = [0u8; 24];
        mem.read_bytes(out_addr, &mut out_rep).unwrap();
        assert_eq!(i32::from_le_bytes(out_rep[4..8].try_into().unwrap()), 0);
        assert_eq!(u32::from_le_bytes(out_rep[16..20].try_into().unwrap()), FUSE_MAX_WRITE_BYTES);
        assert_eq!(std::fs::read(base.join("write1m.bin")).unwrap(), payload);

        // 3. Simulated msdosfs 0-byte file (`host_key == None`) must still refresh
        //    `host_key` on its first non-empty FUSE_WRITE.
        let mut c2 = Vec::new();
        c2.extend_from_slice(&(2u32 | LINUX_O_CREAT | LINUX_O_EXCL).to_le_bytes());
        c2.extend_from_slice(&0o644u32.to_le_bytes());
        c2.extend_from_slice(&0u32.to_le_bytes());
        c2.extend_from_slice(&0u32.to_le_bytes());
        c2.extend_from_slice(b"msdos_empty.bin\0");
        let rep = fs.handle_fuse(&make_hdr(FUSE_CREATE, 5, proj_ino, &c2)).unwrap();
        let msdos_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let msdos_fh = u64::from_le_bytes(rep[16 + 128..16 + 136].try_into().unwrap());
        {
            let mut st = fs.state();
            if let Some(e) = st.inodes.get_mut(&msdos_ino)
                && let Some(k) = e.host_key.take()
            {
                st.host_to_ino.remove(&k);
            }
        }
        assert!(fs.state().inodes.get(&msdos_ino).unwrap().host_key.is_none());
        let mut wbody = vec![0u8; 40];
        wbody[0..8].copy_from_slice(&msdos_fh.to_le_bytes());
        wbody[16..20].copy_from_slice(&4u32.to_le_bytes());
        wbody.extend_from_slice(b"abcd");
        let rep = fs.handle_fuse(&make_hdr(FUSE_WRITE, 6, msdos_ino, &wbody)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let refreshed_key = fs.state().inodes.get(&msdos_ino).unwrap().host_key;
        assert!(refreshed_key.is_some(), "FUSE_WRITE must still refresh host_key when host_key was None");

        // 4. Simulated non-APFS (FAT32/exFAT) open handle (`is_apfs == false`) whose
        //    initial 0-byte host_key is Some((dev, temp_ino)) must also refresh host_key
        //    on FUSE_WRITE, even without any st_dev cache.
        let real_key = refreshed_key.unwrap();
        let fake_temp_key = (real_key.0, u64::MAX - 3);
        {
            let mut st = fs.state();
            st.open_files.get_mut(&msdos_fh).unwrap().is_apfs = false;
            st.host_to_ino.remove(&real_key);
            st.host_to_ino.insert(fake_temp_key, msdos_ino);
            st.inodes.get_mut(&msdos_ino).unwrap().host_key = Some(fake_temp_key);
        }
        let mut wbody2 = vec![0u8; 40];
        wbody2[0..8].copy_from_slice(&msdos_fh.to_le_bytes());
        wbody2[8..16].copy_from_slice(&4u64.to_le_bytes());
        wbody2[16..20].copy_from_slice(&4u32.to_le_bytes());
        wbody2.extend_from_slice(b"efgh");
        let rep = fs.handle_fuse(&make_hdr(FUSE_WRITE, 7, msdos_ino, &wbody2)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        assert_eq!(
            fs.state().inodes.get(&msdos_ino).unwrap().host_key,
            Some(real_key),
            "FUSE_WRITE on non-APFS volume must refresh temporary 0-byte host_key"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn virtio_fs_submount_guard_matches_case_unicode_and_cached_ancestors() {
        let make_sm = |p: &str| {
            let pb = PathBuf::from(p);
            let components_lower = path_components_ascii_lower(&pb);
            SubmountEntry { mnton: pb, components_lower }
        };
        // 1. ASCII-only mount list (realistic macOS default mounts).
        let ascii_sms = vec![
            make_sm("/System/Volumes/Data"),
            make_sm("/Users/alice/Kiri"),
            make_sm("/Users/alice/file"),
            make_sm("/Users/alice/Sites"),
        ];

        // Exact, case-insensitive, and descendant matches must trigger.
        assert!(path_touches_submount(Some(Path::new("/")), Path::new("/System/Volumes/Data"), &ascii_sms));
        assert!(path_touches_submount(Some(Path::new("/")), Path::new("/System/Volumes/data"), &ascii_sms));
        assert!(path_touches_submount(Some(Path::new("/")), Path::new("/System/Volumes/DATA/Users"), &ascii_sms));
        assert!(path_touches_submount(Some(Path::new("/System/Volumes/Data")), Path::new("/Users/alice/kiri"), &ascii_sms));
        assert!(path_touches_submount(
            Some(Path::new("/System/Volumes/Data")),
            Path::new("/Users/alice/KIRI/nested/file.txt"),
            &ascii_sms,
        ));
        // Unicode APFS foldings against an ASCII-only mount list:
        // U+212A (Kelvin -> k), U+017F (long s -> s, in leaf and ancestor), U+FB01 (fi ligature -> fi).
        assert!(path_touches_submount(
            Some(Path::new("/System/Volumes/Data")),
            Path::new("/Users/alice/\u{212a}iri"),
            &ascii_sms,
        ));
        assert!(path_touches_submount(
            Some(Path::new("/System/Volumes/Data")),
            Path::new("/Users/alice/\u{212a}iri/nested"),
            &ascii_sms,
        ));
        assert!(path_touches_submount(
            Some(Path::new("/System/Volumes/Data")),
            Path::new("/U\u{017f}ers/alice/Kiri"),
            &ascii_sms,
        ));
        assert!(path_touches_submount(
            Some(Path::new("/System/Volumes/Data")),
            Path::new("/Users/alice/\u{017f}ites"),
            &ascii_sms,
        ));
        assert!(path_touches_submount(
            Some(Path::new("/System/Volumes/Data")),
            Path::new("/Users/alice/\u{fb01}le"),
            &ascii_sms,
        ));

        // Unrelated sibling paths (even with non-ASCII descendants) and the share root's own mountpoint stay inline.
        assert!(!path_touches_submount(
            Some(Path::new("/System/Volumes/Data")),
            Path::new("/System/Volumes/Data/Users/alice/projects"),
            &ascii_sms,
        ));
        assert!(!path_touches_submount(
            Some(Path::new("/System/Volumes/Data")),
            Path::new("/Users/alice/projects"),
            &ascii_sms,
        ));
        assert!(!path_touches_submount(
            Some(Path::new("/System/Volumes/Data")),
            Path::new("/Users/alice/projects/caf\u{00e9}.txt"),
            &ascii_sms,
        ));

        // 2. Non-ASCII mountpoints (ß/ss folding and NFC/NFD normalization).
        let unicode_sms = vec![make_sm("/Users/alice/stra\u{00df}e"), make_sm("/Users/alice/caf\u{00e9}")];
        assert!(path_touches_submount(
            Some(Path::new("/System/Volumes/Data")),
            Path::new("/Users/alice/strasse"),
            &unicode_sms,
        ));
        assert!(path_touches_submount(
            Some(Path::new("/System/Volumes/Data")),
            Path::new("/Users/alice/cafe\u{0301}"),
            &unicode_sms,
        ));
        assert!(!path_touches_submount(
            Some(Path::new("/System/Volumes/Data")),
            Path::new("/Users/bob/projects"),
            &unicode_sms,
        ));

        // Cached node whose alias equals an active submount (`/System/Volumes/Data`)
        // must decline GETATTR and child LOOKUP even if its host_key still matches
        // the parent share root (simulating a mount added over an already-cached folder).
        if Path::new("/System/Volumes/Data").exists() {
            let fs = VirtioFs::new(Share {
                tag: "kiri-mac".to_owned(),
                dirs: vec![ShareDir { name: "sysvol".to_owned(), dir: PathBuf::from("/System/Volumes"), read_only: false }],
            });
            let root_dev = fs.state().inodes.get(&2).and_then(|e| e.host_key).map(|(d, _)| d).unwrap();
            let fake_ino = 999u64;
            {
                let mut st = fs.state();
                st.inodes.insert(
                    fake_ino,
                    InodeEntry {
                        paths: vec![(0, PathBuf::from("data"))],
                        host_key: Some((root_dev, 123456)),
                        open_fhs: Vec::new(),
                        nlookup: 1,
                        dead: false,
                        dataless: false,
                    },
                );
            }
            assert!(!fs.is_direct_safe(FUSE_GETATTR, fake_ino, &[0u8; 16], 0));
            assert!(!fs.is_direct_safe(FUSE_LOOKUP, fake_ino, b"Users\0", 0));
        }
    }

    #[test]
    fn virtio_fs_parallel_dirops_sharded_mut_gen_zero_alloc_submount_and_flush_enosys() {
        let base = std::env::temp_dir().join(format!("kiri-hvf-fs-turbo-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("dir_a")).unwrap();
        std::fs::create_dir_all(base.join("dir_b")).unwrap();
        std::fs::write(base.join("dir_a/existing.txt"), b"keep-me-intact").unwrap();
        let fifo_path = base.join("dir_a/existing_fifo");
        let fifo_cs = CString::new(fifo_path.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo_cs.as_ptr(), 0o600) }, 0);

        let fs = VirtioFs::new(Share {
            tag: "kiri-mac".to_owned(),
            dirs: vec![ShareDir { name: "proj".to_owned(), dir: base.clone(), read_only: false }],
        });

        // 1. FUSE_INIT negotiates FUSE_PARALLEL_DIROPS, FUSE_CACHE_SYMLINKS, and max_background=64.
        let mut init_in = Vec::new();
        init_in.extend_from_slice(&7u32.to_le_bytes());
        init_in.extend_from_slice(&31u32.to_le_bytes());
        init_in.extend_from_slice(&(1024u32 * 1024).to_le_bytes());
        init_in.extend_from_slice(&u32::MAX.to_le_bytes());
        let init_rep = fs.handle_fuse(&make_hdr(FUSE_INIT, 1, 0, &init_in)).unwrap();
        assert_eq!(i32::from_le_bytes(init_rep[4..8].try_into().unwrap()), 0);
        let negotiated = u32::from_le_bytes(init_rep[28..32].try_into().unwrap());
        assert_ne!(negotiated & FUSE_PARALLEL_DIROPS, 0);
        assert_ne!(negotiated & FUSE_CACHE_SYMLINKS, 0);
        let max_bg = u16::from_le_bytes(init_rep[32..34].try_into().unwrap());
        assert_eq!(max_bg, 64);

        // 2. FUSE_FLUSH returns -ENOSYS so Linux sets `fc->no_flush = 1`.
        let flush_rep = fs.handle_fuse(&make_hdr(FUSE_FLUSH, 2, 2, &[0u8; 24])).unwrap();
        assert_eq!(i32::from_le_bytes(flush_rep[4..8].try_into().unwrap()), -LINUX_ENOSYS);

        // 3. Lookup dir_a and dir_b; creating in dir_a advances dir_a's stripe
        //    without advancing dir_b's stripe (different nodeid % 256).
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 3, ROOT_INODE, b"proj\0")).unwrap();
        let proj_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 4, proj_ino, b"dir_a\0")).unwrap();
        let dir_a = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 5, proj_ino, b"dir_b\0")).unwrap();
        let dir_b = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        assert_ne!(dir_a % 256, dir_b % 256);

        let a_before = fs.roots[0].load_mut_gen(dir_a);
        let b_before = fs.roots[0].load_mut_gen(dir_b);
        let mut create_new = Vec::new();
        create_new.extend_from_slice(&(1u32 | LINUX_O_TRUNC).to_le_bytes());
        create_new.extend_from_slice(&0o644u32.to_le_bytes());
        create_new.extend_from_slice(&0u32.to_le_bytes());
        create_new.extend_from_slice(&0u32.to_le_bytes());
        create_new.extend_from_slice(b"fresh.txt\0");
        let rep = fs.handle_fuse_at_epoch(&make_hdr(FUSE_CREATE, 6, dir_a, &create_new), 0, true).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let fresh_fh = u64::from_le_bytes(rep[16 + 128..16 + 136].try_into().unwrap());
        assert_eq!(fs.roots[0].load_mut_gen(dir_a), a_before + 1);
        assert_eq!(fs.roots[0].load_mut_gen(dir_b), b_before);

        // Release fresh.txt and unlink it cleanly.
        let rep = fs.handle_fuse(&make_hdr(FUSE_RELEASE, 7, dir_a, &fresh_fh.to_le_bytes())).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let rep = fs.handle_fuse(&make_hdr(FUSE_UNLINK, 8, dir_a, b"fresh.txt\0")).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        assert!(!base.join("dir_a/fresh.txt").exists());

        // 3b. Unlinking one of two hard links when only the unlinked alias was cached
        //     must keep the surviving inode's nodeid intact (st_nlink > 1), and
        //     unlinking must not kill a replacement inode with a different host_key
        //     already cached at the same path.
        std::fs::write(base.join("dir_a/hl1.txt"), b"hardlink").unwrap();
        std::fs::hard_link(base.join("dir_a/hl1.txt"), base.join("dir_a/hl2.txt")).unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 81, dir_a, b"hl1.txt\0")).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let hl_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_UNLINK, 82, dir_a, b"hl1.txt\0")).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 83, dir_a, b"hl2.txt\0")).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let hl2_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        assert_eq!(hl2_ino, hl_ino, "unlinking one hard link must preserve surviving nodeid");

        std::fs::write(base.join("dir_a/swap.txt"), b"v1").unwrap();
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 831, dir_a, b"swap.txt\0")).unwrap();
        let swap_old_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        // Simulate a replacement inode already cached at `dir_a/swap.txt` with a
        // distinct host_key while the old host file is unlinked.
        {
            let mut st = fs.state();
            st.inodes.get_mut(&swap_old_ino).unwrap().host_key = Some((0, u64::MAX - 1));
        }
        let rep = fs.handle_fuse(&make_hdr(FUSE_UNLINK, 832, dir_a, b"swap.txt\0")).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        assert!(
            !fs.state_read().inodes.get(&swap_old_ino).unwrap().dead,
            "unlink with mismatched host_key must not mark a replacement inode dead"
        );

        // 3c. CREATE and MKDIR with mode wider than host umask (triggering fchmod /
        //     fchmodat) must re-stat so reported mode and ctime match host GETATTR.
        let mut create_wide = Vec::new();
        create_wide.extend_from_slice(&1u32.to_le_bytes()); // O_WRONLY
        create_wide.extend_from_slice(&0o666u32.to_le_bytes());
        create_wide.extend_from_slice(&0u32.to_le_bytes()); // umask = 0
        create_wide.extend_from_slice(&0u32.to_le_bytes());
        create_wide.extend_from_slice(b"wide.txt\0");
        let rep = fs.handle_fuse(&make_hdr(FUSE_CREATE, 84, dir_a, &create_wide)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let wide_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let wide_ctime = u64::from_le_bytes(rep[56 + 40..56 + 48].try_into().unwrap());
        let wide_ctimensec = u32::from_le_bytes(rep[56 + 56..56 + 60].try_into().unwrap());
        let wide_mode = u32::from_le_bytes(rep[56 + 60..56 + 64].try_into().unwrap());
        let wide_fh = u64::from_le_bytes(rep[16 + 128..16 + 136].try_into().unwrap());
        let rep_ga = fs.handle_fuse(&make_hdr(FUSE_GETATTR, 85, wide_ino, &[0u8; 16])).unwrap();
        assert_eq!(i32::from_le_bytes(rep_ga[4..8].try_into().unwrap()), 0);
        let ga_ctime = u64::from_le_bytes(rep_ga[32 + 40..32 + 48].try_into().unwrap());
        let ga_ctimensec = u32::from_le_bytes(rep_ga[32 + 56..32 + 60].try_into().unwrap());
        let ga_mode = u32::from_le_bytes(rep_ga[32 + 60..32 + 64].try_into().unwrap());
        assert_eq!(wide_mode & 0o777, 0o666);
        assert_eq!((wide_mode, wide_ctime, wide_ctimensec), (ga_mode, ga_ctime, ga_ctimensec));
        let _ = fs.handle_fuse(&make_hdr(FUSE_RELEASE, 86, wide_ino, &wide_fh.to_le_bytes())).unwrap();

        let mut mkdir_wide = Vec::new();
        mkdir_wide.extend_from_slice(&0o777u32.to_le_bytes());
        mkdir_wide.extend_from_slice(&0u32.to_le_bytes()); // umask = 0
        mkdir_wide.extend_from_slice(b"wide_dir\0");
        let rep = fs.handle_fuse(&make_hdr(FUSE_MKDIR, 87, dir_a, &mkdir_wide)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let wd_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let wd_ctime = u64::from_le_bytes(rep[56 + 40..56 + 48].try_into().unwrap());
        let wd_ctimensec = u32::from_le_bytes(rep[56 + 56..56 + 60].try_into().unwrap());
        let wd_mode = u32::from_le_bytes(rep[56 + 60..56 + 64].try_into().unwrap());
        let rep_ga = fs.handle_fuse(&make_hdr(FUSE_GETATTR, 88, wd_ino, &[0u8; 16])).unwrap();
        assert_eq!(i32::from_le_bytes(rep_ga[4..8].try_into().unwrap()), 0);
        let ga_ctime = u64::from_le_bytes(rep_ga[32 + 40..32 + 48].try_into().unwrap());
        let ga_ctimensec = u32::from_le_bytes(rep_ga[32 + 56..32 + 60].try_into().unwrap());
        let ga_mode = u32::from_le_bytes(rep_ga[32 + 60..32 + 64].try_into().unwrap());
        assert_eq!(wd_mode & 0o777, 0o777);
        assert_eq!((wd_mode, wd_ctime, wd_ctimensec), (ga_mode, ga_ctime, ga_ctimensec));

        // 3d. Direct READDIRPLUS declines cleanly without publishing `od.snap` when
        //     a rename is in flight (odd ns_gen) across full buffers, small buffers
        //     that only fit `.`/`..` (320 bytes), and empty directories.
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPENDIR, 89, dir_a, &[0u8; 8])).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let rdp_fh = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let mut rdp_body = Vec::new();
        rdp_body.extend_from_slice(&rdp_fh.to_le_bytes());
        rdp_body.extend_from_slice(&0u64.to_le_bytes());
        rdp_body.extend_from_slice(&8192u32.to_le_bytes());
        rdp_body.extend_from_slice(&0u32.to_le_bytes());
        let mut rdp_small = Vec::new();
        rdp_small.extend_from_slice(&rdp_fh.to_le_bytes());
        rdp_small.extend_from_slice(&0u64.to_le_bytes());
        rdp_small.extend_from_slice(&320u32.to_le_bytes());
        rdp_small.extend_from_slice(&0u32.to_le_bytes());
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPENDIR, 891, dir_b, &[0u8; 8])).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        let empty_fh = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let mut rdp_empty = Vec::new();
        rdp_empty.extend_from_slice(&empty_fh.to_le_bytes());
        rdp_empty.extend_from_slice(&0u64.to_le_bytes());
        rdp_empty.extend_from_slice(&8192u32.to_le_bytes());
        rdp_empty.extend_from_slice(&0u32.to_le_bytes());

        fs.roots[0].ns_gen.fetch_add(1, Ordering::AcqRel); // odd => rename in flight
        assert!(
            fs.handle_fuse_at_epoch(&make_hdr(FUSE_READDIRPLUS, 90, dir_a, &rdp_body), 0, true).is_none(),
            "direct READDIRPLUS must decline instead of entering live-stat fallback when ns_gen is odd"
        );
        assert!(fs.state_read().open_dirs.get(&rdp_fh).unwrap().snap.is_empty());
        assert!(
            fs.handle_fuse_at_epoch(&make_hdr(FUSE_READDIRPLUS, 901, dir_a, &rdp_small), 0, true).is_none(),
            "direct READDIRPLUS with 320-byte buffer (. and .. only) must decline when ns_gen is odd"
        );
        assert!(fs.state_read().open_dirs.get(&rdp_fh).unwrap().snap.is_empty());
        assert!(
            fs.handle_fuse_at_epoch(&make_hdr(FUSE_READDIRPLUS, 902, dir_b, &rdp_empty), 0, true).is_none(),
            "direct READDIRPLUS on empty dir must decline when ns_gen is odd"
        );
        assert!(fs.state_read().open_dirs.get(&empty_fh).unwrap().snap.is_empty());

        fs.roots[0].ns_gen.fetch_add(1, Ordering::AcqRel); // restore even ns_gen
        let rep = fs.handle_fuse_at_epoch(&make_hdr(FUSE_READDIRPLUS, 91, dir_a, &rdp_body), 0, true).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        assert!(!fs.state_read().open_dirs.get(&rdp_fh).unwrap().snap.is_empty());
        let rep = fs.handle_fuse_at_epoch(&make_hdr(FUSE_READDIRPLUS, 911, dir_b, &rdp_empty), 0, true).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);
        assert!(!fs.state_read().open_dirs.get(&empty_fh).unwrap().snap.is_empty());
        let _ = fs.handle_fuse(&make_hdr(FUSE_RELEASEDIR, 92, dir_a, &rdp_fh.to_le_bytes())).unwrap();
        let _ = fs.handle_fuse(&make_hdr(FUSE_RELEASEDIR, 921, dir_b, &empty_fh.to_le_bytes())).unwrap();

        // 4. Direct CREATE(O_TRUNC) against an existing file declines cleanly without truncating,
        //    and CREATE against an existing FIFO returns -ENXIO without blocking.
        let mut create_exist = Vec::new();
        create_exist.extend_from_slice(&(1u32 | LINUX_O_TRUNC).to_le_bytes());
        create_exist.extend_from_slice(&0o644u32.to_le_bytes());
        create_exist.extend_from_slice(&0u32.to_le_bytes());
        create_exist.extend_from_slice(&0u32.to_le_bytes());
        create_exist.extend_from_slice(b"existing.txt\0");
        assert!(fs.handle_fuse_at_epoch(&make_hdr(FUSE_CREATE, 9, dir_a, &create_exist), 0, true).is_none());
        assert_eq!(std::fs::read(base.join("dir_a/existing.txt")).unwrap(), b"keep-me-intact");

        let mut create_fifo = Vec::new();
        create_fifo.extend_from_slice(&2u32.to_le_bytes());
        create_fifo.extend_from_slice(&0o644u32.to_le_bytes());
        create_fifo.extend_from_slice(&0u32.to_le_bytes());
        create_fifo.extend_from_slice(&0u32.to_le_bytes());
        create_fifo.extend_from_slice(b"existing_fifo\0");
        let rep = fs.handle_fuse(&make_hdr(FUSE_CREATE, 10, dir_a, &create_fifo)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_ENXIO);

        // 5. Zero-allocation `path_parts_touch_submount` matches `path_touches_submount`
        //    and `path_touches_or_contains_submount` across ASCII case, Unicode foldings,
        //    and child submount containment for directory listings.
        let make_sm = |p: &str| SubmountEntry {
            mnton: PathBuf::from(p),
            components_lower: path_components_ascii_lower(Path::new(p)),
        };
        let ascii_sms = vec![
            make_sm("/System/Volumes/Data"),
            make_sm("/Users/alice/Kiri"),
        ];
        let unicode_sms = vec![
            make_sm("/System/Volumes/Data"),
            make_sm("/Users/alice/stra\u{00df}e"),
        ];
        let base_comps = path_components_ascii_lower(Path::new("/Users"));
        let rm = Some(Path::new("/System/Volumes/Data"));
        assert!(root_has_candidate_submount(rm, &base_comps, &ascii_sms));
        assert!(path_parts_touch_submount(rm, &base_comps, Path::new("alice"), Some(OsStr::new("kiri")), &ascii_sms, false));
        assert!(path_parts_touch_submount(rm, &base_comps, Path::new("alice"), Some(OsStr::new("\u{212a}iri")), &ascii_sms, false));
        assert!(path_parts_touch_submount(rm, &base_comps, Path::new("alice/KIRI/sub"), None, &ascii_sms, false));
        assert!(!path_parts_touch_submount(rm, &base_comps, Path::new("alice/proj"), Some(OsStr::new("app.ts")), &ascii_sms, false));
        assert!(path_parts_touch_submount(rm, &base_comps, Path::new("alice"), Some(OsStr::new("strasse")), &unicode_sms, false));
        assert!(!path_parts_touch_submount(rm, &base_comps, Path::new("bob/proj"), Some(OsStr::new("app.ts")), &unicode_sms, false));
        // Ancestor directory `/Users/alice` contains submount `/Users/alice/Kiri`:
        // `check_descendants = false` allows non-listing lookups of unrelated children,
        // while `check_descendants = true` declines inline directory listings of `/Users/alice`.
        assert!(!path_parts_touch_submount(rm, &base_comps, Path::new("alice"), None, &ascii_sms, false));
        assert!(path_parts_touch_submount(rm, &base_comps, Path::new("alice"), None, &ascii_sms, true));
        assert!(!path_parts_touch_submount(rm, &base_comps, Path::new("alice/proj"), None, &ascii_sms, true));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn virtio_fs_read_only_share_rejects_mutations_and_hardlink_escape() {
        let base = std::env::temp_dir().join(format!("kiri-hvf-fs-ro-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let ro_dir = base.join("ro");
        let rw_dir = base.join("rw");
        std::fs::create_dir_all(&ro_dir).unwrap();
        std::fs::create_dir_all(&rw_dir).unwrap();
        std::fs::write(ro_dir.join("secret.txt"), b"immutable").unwrap();

        let fs = VirtioFs::new(Share {
            tag: "kiri-mac".to_owned(),
            dirs: vec![
                ShareDir { name: "ro".to_owned(), dir: ro_dir.clone(), read_only: true },
                ShareDir { name: "rw".to_owned(), dir: rw_dir.clone(), read_only: false },
            ],
        });
        let init = fs.handle_fuse(&make_hdr(FUSE_INIT, 1, 0, &[7, 0, 0, 0, 31, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])).unwrap();
        assert_eq!(i32::from_le_bytes(init[4..8].try_into().unwrap()), 0);

        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 2, 1, b"ro\0")).unwrap();
        let ro_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 3, 1, b"rw\0")).unwrap();
        let rw_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let rep = fs.handle_fuse(&make_hdr(FUSE_LOOKUP, 4, ro_ino, b"secret.txt\0")).unwrap();
        let file_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());

        // Read-only open succeeds.
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPEN, 5, file_ino, &0u32.to_le_bytes())).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), 0);

        // Write open, truncate, create, unlink, mkdir, setattr all fail with EROFS.
        let rep = fs.handle_fuse(&make_hdr(FUSE_OPEN, 6, file_ino, &2u32.to_le_bytes())).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_EROFS);

        let mut cbody = Vec::new();
        cbody.extend_from_slice(&2u32.to_le_bytes());
        cbody.extend_from_slice(&0o644u32.to_le_bytes());
        cbody.extend_from_slice(&0u32.to_le_bytes());
        cbody.extend_from_slice(&0u32.to_le_bytes());
        cbody.extend_from_slice(b"evil.txt\0");
        let rep = fs.handle_fuse(&make_hdr(FUSE_CREATE, 7, ro_ino, &cbody)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_EROFS);

        let rep = fs.handle_fuse(&make_hdr(FUSE_UNLINK, 8, ro_ino, b"secret.txt\0")).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_EROFS);

        // Cross-root hardlink from RO share into RW share must also fail with EROFS.
        let mut lbody = Vec::new();
        lbody.extend_from_slice(&file_ino.to_le_bytes());
        lbody.extend_from_slice(b"escaped.txt\0");
        let rep = fs.handle_fuse(&make_hdr(FUSE_LINK, 9, rw_ino, &lbody)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_EROFS);

        // Host file remains untouched.
        assert_eq!(std::fs::read(ro_dir.join("secret.txt")).unwrap(), b"immutable");
        assert!(!ro_dir.join("evil.txt").exists());
        assert!(!rw_dir.join("escaped.txt").exists());

        // Overlapping RW/RO shares: case-insensitive APFS lookup + parent-dir
        // unlink/rename of a nested RO child must still return EROFS, and
        // `is_node_read_only` must never require an exclusive write lock.
        let overlap_ro = rw_dir.join("ro_nested");
        std::fs::create_dir_all(&overlap_ro).unwrap();
        std::fs::write(overlap_ro.join("locked.txt"), b"locked").unwrap();
        let fs_overlap = VirtioFs::new(Share {
            tag: "kiri-overlap".to_owned(),
            dirs: vec![
                ShareDir { name: "rw".to_owned(), dir: rw_dir.clone(), read_only: false },
                ShareDir { name: "ro".to_owned(), dir: overlap_ro.clone(), read_only: true },
            ],
        });
        let init = fs_overlap
            .handle_fuse(&make_hdr(FUSE_INIT, 1, 0, &[7, 0, 0, 0, 31, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]))
            .unwrap();
        assert_eq!(i32::from_le_bytes(init[4..8].try_into().unwrap()), 0);
        let rep = fs_overlap.handle_fuse(&make_hdr(FUSE_LOOKUP, 2, 1, b"rw\0")).unwrap();
        let rw_parent_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        // Read lock held simultaneously must not deadlock `is_node_read_only` or `is_child_read_only`.
        {
            let _read_guard = fs_overlap.state_read();
            assert!(!fs_overlap.is_node_read_only(rw_parent_ino, 0).unwrap());
            assert!(fs_overlap.is_child_read_only(rw_parent_ino, b"RO_NESTED", 0).unwrap());
        }
        // Unlink/rmdir/rename targeting the RO child (even with different ASCII case) is refused.
        let rep = fs_overlap.handle_fuse(&make_hdr(FUSE_RMDIR, 3, rw_parent_ino, b"RO_NESTED\0")).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_EROFS);
        let mut rbody = Vec::new();
        rbody.extend_from_slice(&rw_parent_ino.to_le_bytes());
        rbody.extend_from_slice(b"RO_NESTED\0moved\0");
        let rep = fs_overlap.handle_fuse(&make_hdr(FUSE_RENAME, 4, rw_parent_ino, &rbody)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_EROFS);
        assert_eq!(std::fs::read(overlap_ro.join("locked.txt")).unwrap(), b"locked");

        // Renaming an ancestor directory containing a nested RO root is also refused.
        let nested_parent = rw_dir.join("parent_a");
        let nested_ro = nested_parent.join("ro_deep");
        std::fs::create_dir_all(&nested_ro).unwrap();
        let fs_anc = VirtioFs::new(Share {
            tag: "kiri-anc".to_owned(),
            dirs: vec![
                ShareDir { name: "rw".to_owned(), dir: rw_dir.clone(), read_only: false },
                ShareDir { name: "ro".to_owned(), dir: nested_ro.clone(), read_only: true },
            ],
        });
        let init = fs_anc
            .handle_fuse(&make_hdr(FUSE_INIT, 1, 0, &[7, 0, 0, 0, 31, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]))
            .unwrap();
        assert_eq!(i32::from_le_bytes(init[4..8].try_into().unwrap()), 0);
        let rep = fs_anc.handle_fuse(&make_hdr(FUSE_LOOKUP, 2, 1, b"rw\0")).unwrap();
        let anc_rw_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let mut anc_rbody = Vec::new();
        anc_rbody.extend_from_slice(&anc_rw_ino.to_le_bytes());
        anc_rbody.extend_from_slice(b"parent_a\0parent_moved\0");
        let rep = fs_anc.handle_fuse(&make_hdr(FUSE_RENAME, 3, anc_rw_ino, &anc_rbody)).unwrap();
        assert_eq!(i32::from_le_bytes(rep[4..8].try_into().unwrap()), -LINUX_EROFS);

        // Non-ASCII RO share alongside a separate RW share must NEVER make the RW share EROFS.
        let uni_ro = base.join("日本");
        let uni_rw = base.join("state/vol");
        std::fs::create_dir_all(&uni_ro).unwrap();
        std::fs::create_dir_all(&uni_rw).unwrap();
        let fs_uni = VirtioFs::new(Share {
            tag: "kiri-uni".to_owned(),
            dirs: vec![
                ShareDir { name: "ro".to_owned(), dir: uni_ro.clone(), read_only: true },
                ShareDir { name: "rw".to_owned(), dir: uni_rw.clone(), read_only: false },
            ],
        });
        let init = fs_uni
            .handle_fuse(&make_hdr(FUSE_INIT, 1, 0, &[7, 0, 0, 0, 31, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]))
            .unwrap();
        assert_eq!(i32::from_le_bytes(init[4..8].try_into().unwrap()), 0);
        let rep = fs_uni.handle_fuse(&make_hdr(FUSE_LOOKUP, 2, 1, b"rw\0")).unwrap();
        let uni_rw_ino = u64::from_le_bytes(rep[16..24].try_into().unwrap());
        let mut uni_cbody = Vec::new();
        uni_cbody.extend_from_slice(&2u32.to_le_bytes());
        uni_cbody.extend_from_slice(&0o644u32.to_le_bytes());
        uni_cbody.extend_from_slice(&0u32.to_le_bytes());
        uni_cbody.extend_from_slice(&0u32.to_le_bytes());
        uni_cbody.extend_from_slice("café.txt\0".as_bytes());
        let rep = fs_uni.handle_fuse(&make_hdr(FUSE_CREATE, 3, uni_rw_ino, &uni_cbody)).unwrap();
        assert_eq!(
            i32::from_le_bytes(rep[4..8].try_into().unwrap()),
            0,
            "non-ASCII RO share must not cause false EROFS on sibling RW share"
        );
        assert!(uni_rw.join("café.txt").exists());

        let _ = std::fs::remove_dir_all(&base);
    }
}
