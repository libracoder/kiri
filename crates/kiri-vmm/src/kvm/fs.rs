//! Security-hardened Linux Virtio-FS device (device ID 26) implementing
//! `hvf::virtio::ConcurrentVirtioDevice` for KVM microVMs.
//!
//! Exposes a virtual root (`inode = 1`) whose top-level children are the
//! explicit `ShareDir` entries configured on the VM. All share roots are
//! pinned once via `O_PATH | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` (and dup'd
//! across device resets without re-resolving host paths). All filesystem ops
//! stay pinned inside each share's root fd via dirfd-relative `*at` syscalls
//! with `O_NOFOLLOW` / `AT_SYMLINK_NOFOLLOW`, stripping host SUID/SGID bits,
//! blocking special device/FIFO opens and `RENAME_WHITEOUT`, and enforcing
//! `-EROFS` for `read_only` shares and the virtual root at the hypervisor
//! boundary.

#![allow(clippy::unnecessary_cast)]

use std::collections::HashMap;
use std::ffi::{CString, OsStr};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::{Mutex, RwLock};

use crate::Share;
use crate::hvf::virtio::{ConcurrentVirtioDevice, VIRTIO_F_VERSION_1};

const FUSE_KERNEL_VERSION: u32 = 7;
const FUSE_KERNEL_MINOR_VERSION: u32 = 31;
const FUSE_ROOT_ID: u64 = 1;
const MAX_WRITE_BYTES: u32 = 1024 * 1024;
const MAX_INODES: usize = 65_536;
const MAX_HANDLES: usize = 4_096;

// FUSE opcodes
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
const FUSE_BIG_WRITES: u32 = 1 << 5;
const FUSE_DONT_MASK: u32 = 1 << 6;
const FUSE_DO_READDIRPLUS: u32 = 1 << 13;
const FUSE_READDIRPLUS_AUTO: u32 = 1 << 14;
const FUSE_MAX_PAGES: u32 = 1 << 22;

// FUSE_SETATTR valid bits (`include/uapi/linux/fuse.h`)
const FATTR_MODE: u32 = 1 << 0;
const FATTR_UID: u32 = 1 << 1;
const FATTR_GID: u32 = 1 << 2;
const FATTR_SIZE: u32 = 1 << 3;
const FATTR_ATIME: u32 = 1 << 4;
const FATTR_MTIME: u32 = 1 << 5;
const FATTR_FH: u32 = 1 << 6;
const FATTR_ATIME_NOW: u32 = 1 << 7;
const FATTR_MTIME_NOW: u32 = 1 << 8;

const FUSE_IN_HEADER_LEN: usize = 40;
const FUSE_OUT_HEADER_LEN: usize = 16;
const FUSE_ATTR_LEN: usize = 88;
const FUSE_ENTRY_OUT_LEN: usize = 128;

// Linux `renameat2` flags permitted from guest (`RENAME_WHITEOUT = 1 << 2` is refused).
const RENAME_NOREPLACE: u32 = 1 << 0;
const RENAME_EXCHANGE: u32 = 1 << 1;
const ALLOWED_RENAME2_FLAGS: u32 = RENAME_NOREPLACE | RENAME_EXCHANGE;

// Linux open flag bits (identical across x86_64 and aarch64 for these masks).
const GUEST_O_ACCMODE: u32 = 0o3;
const GUEST_O_WRONLY: u32 = 0o1;
const GUEST_O_RDWR: u32 = 0o2;
const GUEST_O_CREAT: u32 = 0o100;
const GUEST_O_EXCL: u32 = 0o200;
const GUEST_O_TRUNC: u32 = 0o1000;
const GUEST_O_APPEND: u32 = 0o2000;

/// Share root pinned once at device creation (`O_PATH | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`)
/// so a guest-initiated virtio device reset never re-resolves host paths.
struct PinnedRoot {
    name: String,
    path_fd: OwnedFd,
    read_only: bool,
    dev: u64,
    ino: u64,
}

struct ShareRoot {
    name: String,
    inode: u64,
}

struct InodeEntry {
    /// `O_PATH | O_CLOEXEC` descriptor pinned to the exact host inode (never follows symlinks).
    path_fd: OwnedFd,
    read_only: bool,
    is_share_root: bool,
    lookup_count: u64,
    dev: u64,
    ino: u64,
}

struct OpenFile {
    fd: OwnedFd,
    nodeid: u64,
    share_read_only: bool,
    writable: bool,
}

struct DupOpenFile {
    fd: OwnedFd,
    nodeid: u64,
    share_read_only: bool,
    writable: bool,
}

struct OpenDir {
    entries: Vec<DirEntryInfo>,
}

#[derive(Clone)]
struct DirEntryInfo {
    ino: u64,
    dtype: u32,
    name: Vec<u8>,
}

struct FsState {
    next_inode: u64,
    next_fh: u64,
    shares: Vec<ShareRoot>,
    inodes: HashMap<u64, InodeEntry>,
    by_host_id: HashMap<(u64, u64, bool), u64>,
    files: HashMap<u64, OpenFile>,
    dirs: HashMap<u64, OpenDir>,
}

impl FsState {
    fn from_pinned(pinned: &[PinnedRoot]) -> Self {
        let mut state = Self {
            next_inode: 2,
            next_fh: 1,
            shares: Vec::new(),
            inodes: HashMap::new(),
            by_host_id: HashMap::new(),
            files: HashMap::new(),
            dirs: HashMap::new(),
        };
        for pr in pinned {
            if let Ok(fd) = dup_cloexec(pr.path_fd.as_raw_fd()) {
                let inode = state.next_inode;
                state.next_inode += 1;
                let key = (pr.dev, pr.ino, pr.read_only);
                state.by_host_id.insert(key, inode);
                state.inodes.insert(
                    inode,
                    InodeEntry {
                        path_fd: fd,
                        read_only: pr.read_only,
                        is_share_root: true,
                        lookup_count: 1,
                        dev: pr.dev,
                        ino: pr.ino,
                    },
                );
                state.shares.push(ShareRoot {
                    name: pr.name.clone(),
                    inode,
                });
            }
        }
        state
    }
}

pub struct KvmVirtioFs {
    tag_bytes: [u8; 36],
    pinned_roots: Vec<PinnedRoot>,
    /// True when the host process runs as root (`geteuid() == 0`), in which
    /// case host uid/gid ownership is preserved verbatim and newly created
    /// files are chowned to the guest caller. When unprivileged, the host
    /// kernel already enforces host permissions and caller-owned mapping
    /// lets non-root sandbox users work seamlessly on their own files.
    host_is_root: bool,
    max_inodes: usize,
    state: RwLock<FsState>,
    write_lock: Mutex<()>,
}

impl KvmVirtioFs {
    pub fn new(share: Share) -> Self {
        // SAFETY: geteuid cannot fail.
        let host_is_root = unsafe { libc::geteuid() == 0 };
        Self::with_options(share, host_is_root, MAX_INODES)
    }

    fn with_options(share: Share, host_is_root: bool, max_inodes: usize) -> Self {
        let mut tag_bytes = [0u8; 36];
        let raw = share.tag.as_bytes();
        let n = raw.len().min(tag_bytes.len());
        tag_bytes[..n].copy_from_slice(&raw[..n]);

        let mut pinned_roots = Vec::new();
        for sd in &share.dirs {
            if !is_safe_name(sd.name.as_bytes()) {
                continue;
            }
            if let Ok((fd, st)) = open_opath_dir(&sd.dir) {
                pinned_roots.push(PinnedRoot {
                    name: sd.name.clone(),
                    path_fd: fd,
                    read_only: sd.read_only,
                    dev: st.st_dev as u64,
                    ino: st.st_ino as u64,
                });
            }
        }
        let state = FsState::from_pinned(&pinned_roots);
        Self {
            tag_bytes,
            pinned_roots,
            host_is_root,
            max_inodes: max_inodes.max(2),
            state: RwLock::new(state),
            write_lock: Mutex::new(()),
        }
    }

    /// Drains all open file and inode descriptors so teardown can close them
    /// on a bounded background helper thread.
    pub fn take_fds_for_close(&self) -> Vec<OwnedFd> {
        let mut st = self.state.write().unwrap_or_else(|e| e.into_inner());
        let mut fds = Vec::with_capacity(st.files.len() + st.inodes.len());
        for (_, f) in st.files.drain() {
            fds.push(f.fd);
        }
        st.dirs.clear();
        for (_, entry) in st.inodes.drain() {
            fds.push(entry.path_fd);
        }
        st.by_host_id.clear();
        st.shares.clear();
        fds
    }

    fn dispatch(&self, req: &[u8]) -> Option<Vec<u8>> {
        if req.len() < FUSE_IN_HEADER_LEN {
            return None;
        }
        let opcode = u32::from_le_bytes(req[4..8].try_into().unwrap());
        let unique = u64::from_le_bytes(req[8..16].try_into().unwrap());
        let nodeid = u64::from_le_bytes(req[16..24].try_into().unwrap());
        let uid = u32::from_le_bytes(req[24..28].try_into().unwrap());
        let gid = u32::from_le_bytes(req[28..32].try_into().unwrap());
        let caller = (uid, gid);
        let body = &req[FUSE_IN_HEADER_LEN..];

        match opcode {
            FUSE_FORGET => {
                if body.len() >= 8 {
                    let nlookup = u64::from_le_bytes(body[0..8].try_into().unwrap());
                    self.op_forget(nodeid, nlookup);
                }
                None
            }
            FUSE_BATCH_FORGET => {
                if body.len() >= 4 {
                    let count = u32::from_le_bytes(body[0..4].try_into().unwrap()) as usize;
                    let max_items = ((body.len().saturating_sub(8)) / 16).min(count).min(4096);
                    for i in 0..max_items {
                        let off = 8 + i * 16;
                        let nid = u64::from_le_bytes(body[off..off + 8].try_into().unwrap());
                        let nlookup = u64::from_le_bytes(body[off + 8..off + 16].try_into().unwrap());
                        self.op_forget(nid, nlookup);
                    }
                }
                None
            }
            FUSE_INIT => Some(self.op_init(unique, body)),
            FUSE_DESTROY => Some(fuse_ok(unique, &[])),
            FUSE_LOOKUP => Some(self.op_lookup(unique, nodeid, caller, body)),
            FUSE_GETATTR => Some(self.op_getattr(unique, nodeid, caller)),
            FUSE_SETATTR => Some(self.op_setattr(unique, nodeid, caller, body)),
            FUSE_READLINK => Some(self.op_readlink(unique, nodeid)),
            FUSE_SYMLINK => Some(self.op_symlink(unique, nodeid, caller, body)),
            FUSE_MKNOD => Some(self.op_mknod(unique, nodeid, caller, body)),
            FUSE_MKDIR => Some(self.op_mkdir(unique, nodeid, caller, body)),
            FUSE_UNLINK => Some(self.op_unlink(unique, nodeid, body, false)),
            FUSE_RMDIR => Some(self.op_unlink(unique, nodeid, body, true)),
            FUSE_RENAME => Some(self.op_rename(unique, nodeid, body, false)),
            FUSE_RENAME2 => Some(self.op_rename(unique, nodeid, body, true)),
            FUSE_LINK => Some(self.op_link(unique, nodeid, caller, body)),
            FUSE_OPEN => Some(self.op_open(unique, nodeid, body)),
            FUSE_CREATE => Some(self.op_create(unique, nodeid, caller, body)),
            FUSE_READ => Some(self.op_read(unique, body)),
            FUSE_WRITE => Some(self.op_write(unique, nodeid, body)),
            FUSE_STATFS => Some(self.op_statfs(unique, nodeid)),
            FUSE_RELEASE => Some(self.op_release(unique, body)),
            FUSE_FLUSH => Some(fuse_ok(unique, &[])),
            FUSE_FSYNC | FUSE_FSYNCDIR => Some(self.op_fsync(unique, body, opcode == FUSE_FSYNCDIR)),
            FUSE_OPENDIR => Some(self.op_opendir(unique, nodeid)),
            FUSE_READDIR => Some(self.op_readdir(unique, nodeid, caller, body, false)),
            FUSE_READDIRPLUS => Some(self.op_readdir(unique, nodeid, caller, body, true)),
            FUSE_RELEASEDIR => Some(self.op_releasedir(unique, body)),
            FUSE_ACCESS => Some(self.op_access(unique, nodeid, caller, body)),
            FUSE_FALLOCATE => Some(self.op_fallocate(unique, nodeid, body)),
            FUSE_LSEEK => Some(self.op_lseek(unique, body)),
            FUSE_GETXATTR | FUSE_LISTXATTR | FUSE_SETXATTR | FUSE_REMOVEXATTR => {
                Some(fuse_err(unique, libc::ENOSYS))
            }
            _ => Some(fuse_err(unique, libc::ENOSYS)),
        }
    }

    fn op_init(&self, unique: u64, body: &[u8]) -> Vec<u8> {
        let req_flags = if body.len() >= 16 {
            u32::from_le_bytes(body[12..16].try_into().unwrap())
        } else {
            0
        };
        let want = FUSE_BIG_WRITES | FUSE_DONT_MASK | FUSE_DO_READDIRPLUS | FUSE_READDIRPLUS_AUTO | FUSE_MAX_PAGES;
        let out_flags = req_flags & want;
        let mut out = [0u8; 64];
        out[0..4].copy_from_slice(&FUSE_KERNEL_VERSION.to_le_bytes());
        out[4..8].copy_from_slice(&FUSE_KERNEL_MINOR_VERSION.to_le_bytes());
        out[8..12].copy_from_slice(&(128u32 * 1024).to_le_bytes()); // max_readahead
        out[12..16].copy_from_slice(&out_flags.to_le_bytes());
        out[16..18].copy_from_slice(&16u16.to_le_bytes()); // max_background
        out[18..20].copy_from_slice(&12u16.to_le_bytes()); // congestion_threshold
        out[20..24].copy_from_slice(&MAX_WRITE_BYTES.to_le_bytes());
        out[24..28].copy_from_slice(&1u32.to_le_bytes()); // time_gran
        out[28..30].copy_from_slice(&256u16.to_le_bytes()); // max_pages
        fuse_ok(unique, &out)
    }

    fn op_forget(&self, nodeid: u64, nlookup: u64) {
        if nodeid == FUSE_ROOT_ID || nlookup == 0 {
            return;
        }
        let mut st = self.state.write().unwrap_or_else(|e| e.into_inner());
        let drop_key = if let Some(entry) = st.inodes.get_mut(&nodeid) {
            if entry.is_share_root {
                return;
            }
            entry.lookup_count = entry.lookup_count.saturating_sub(nlookup);
            if entry.lookup_count == 0 {
                Some((entry.dev, entry.ino, entry.read_only))
            } else {
                None
            }
        } else {
            None
        };
        if let Some(key) = drop_key {
            st.inodes.remove(&nodeid);
            if st.by_host_id.get(&key) == Some(&nodeid) {
                st.by_host_id.remove(&key);
            }
        }
    }

    fn op_lookup(&self, unique: u64, parent: u64, caller: (u32, u32), body: &[u8]) -> Vec<u8> {
        let Some(name) = cstr_slice(body) else {
            return fuse_err(unique, libc::EINVAL);
        };
        if !is_safe_name(name) {
            return fuse_err(unique, libc::EINVAL);
        }
        if parent == FUSE_ROOT_ID {
            let mut st = self.state.write().unwrap_or_else(|e| e.into_inner());
            let Some(share_ino) = st.shares.iter().find(|s| s.name.as_bytes() == name).map(|s| s.inode) else {
                return fuse_err(unique, libc::ENOENT);
            };
            let Some(entry) = st.inodes.get_mut(&share_ino) else {
                return fuse_err(unique, libc::ENOENT);
            };
            let stat = match fstat_fd(entry.path_fd.as_raw_fd()) {
                Ok(s) => s,
                Err(e) => return fuse_err(unique, e),
            };
            entry.lookup_count = entry.lookup_count.saturating_add(1);
            return fuse_ok(unique, &self.encode_entry_out(share_ino, &stat, caller));
        }
        let (parent_fd, parent_ro) = match self.dup_inode_fd(parent) {
            Ok(v) => v,
            Err(e) => return fuse_err(unique, e),
        };
        let Ok(cname) = CString::new(name) else {
            return fuse_err(unique, libc::EINVAL);
        };
        let (child_fd, stat) = match open_opath_at(parent_fd.as_raw_fd(), &cname) {
            Ok(v) => v,
            Err(e) => return fuse_err(unique, e),
        };
        match self.register_inode(child_fd, &stat, parent_ro) {
            Ok(ino) => fuse_ok(unique, &self.encode_entry_out(ino, &stat, caller)),
            Err(e) => fuse_err(unique, e),
        }
    }

    fn op_getattr(&self, unique: u64, nodeid: u64, caller: (u32, u32)) -> Vec<u8> {
        if nodeid == FUSE_ROOT_ID {
            let st = self.state.read().unwrap_or_else(|e| e.into_inner());
            let mut out = [0u8; 16 + FUSE_ATTR_LEN];
            out[0..8].copy_from_slice(&1u64.to_le_bytes()); // attr_valid
            encode_virtual_root_attr(&mut out[16..], st.shares.len() as u32);
            return fuse_ok(unique, &out);
        }
        let (fd, _) = match self.dup_inode_fd(nodeid) {
            Ok(v) => v,
            Err(e) => return fuse_err(unique, e),
        };
        match fstat_fd(fd.as_raw_fd()) {
            Ok(stat) => {
                let mut out = [0u8; 16 + FUSE_ATTR_LEN];
                out[0..8].copy_from_slice(&1u64.to_le_bytes());
                self.encode_attr(&mut out[16..], nodeid, &stat, caller);
                fuse_ok(unique, &out)
            }
            Err(e) => fuse_err(unique, e),
        }
    }

    fn op_setattr(&self, unique: u64, nodeid: u64, caller: (u32, u32), body: &[u8]) -> Vec<u8> {
        if nodeid == FUSE_ROOT_ID {
            return fuse_err(unique, libc::EROFS);
        }
        if body.len() < 88 {
            return fuse_err(unique, libc::EINVAL);
        }
        // `struct fuse_setattr_in` exact Linux UAPI layout (88 bytes):
        //   0..4   valid: u32
        //   4..8   padding: u32
        //   8..16  fh: u64
        //  16..24  size: u64
        //  24..32  lock_owner: u64
        //  32..40  atime: u64
        //  40..48  mtime: u64
        //  48..56  ctime: u64
        //  56..60  atimensec: u32
        //  60..64  mtimensec: u32
        //  64..68  ctimensec: u32
        //  68..72  mode: u32
        //  72..76  unused4: u32
        //  76..80  uid: u32
        //  80..84  gid: u32
        //  84..88  unused5: u32
        let valid = u32::from_le_bytes(body[0..4].try_into().unwrap());
        let fh = u64::from_le_bytes(body[8..16].try_into().unwrap());
        let size = u64::from_le_bytes(body[16..24].try_into().unwrap());
        let atime = u64::from_le_bytes(body[32..40].try_into().unwrap());
        let mtime = u64::from_le_bytes(body[40..48].try_into().unwrap());
        let atimensec = u32::from_le_bytes(body[56..60].try_into().unwrap());
        let mtimensec = u32::from_le_bytes(body[60..64].try_into().unwrap());
        let mode = u32::from_le_bytes(body[68..72].try_into().unwrap());
        let uid = u32::from_le_bytes(body[76..80].try_into().unwrap());
        let gid = u32::from_le_bytes(body[80..84].try_into().unwrap());

        let (path_fd, ro) = match self.dup_inode_fd(nodeid) {
            Ok(v) => v,
            Err(e) => return fuse_err(unique, e),
        };
        if ro {
            return fuse_err(unique, libc::EROFS);
        }

        // Honor FATTR_FH when the guest specifies an open file handle (required
        // for `ftruncate` on an already-open writable fd whose mode became 0444
        // or after unlinking). Verify the handle belongs to `nodeid` and is not
        // backed by a read-only share so a hostile guest cannot confuse handles
        // across shares to mutate read-only metadata.
        let open_fh: Option<DupOpenFile> = if valid & FATTR_FH != 0 {
            match self.dup_file_fd(fh) {
                Ok(v) => {
                    if v.nodeid != nodeid {
                        return fuse_err(unique, libc::EBADF);
                    }
                    if v.share_read_only {
                        return fuse_err(unique, libc::EROFS);
                    }
                    Some(v)
                }
                Err(e) => return fuse_err(unique, e),
            }
        } else {
            None
        };
        let proc_path = proc_fd_cpath(path_fd.as_raw_fd());

        if valid & FATTR_SIZE != 0 {
            if let Some(ref of) = open_fh {
                if !of.writable {
                    return fuse_err(unique, libc::EBADF);
                }
                if let Err(e) = strip_suid_sgid_if_root(of.fd.as_raw_fd(), self.host_is_root) {
                    return fuse_err(unique, e);
                }
                if unsafe { libc::ftruncate(of.fd.as_raw_fd(), size as libc::off_t) } != 0 {
                    return fuse_err(unique, last_errno());
                }
            } else {
                // Verify regular file BEFORE reopening so FATTR_SIZE can never
                // open a host FIFO or device node.
                let st = match fstat_fd(path_fd.as_raw_fd()) {
                    Ok(s) => s,
                    Err(e) => return fuse_err(unique, e),
                };
                if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
                    return fuse_err(unique, libc::EINVAL);
                }
                let wfd = match reopen_proc_fd(path_fd.as_raw_fd(), libc::O_WRONLY | libc::O_CLOEXEC | libc::O_NONBLOCK) {
                    Ok(f) => f,
                    Err(e) => return fuse_err(unique, e),
                };
                if let Err(e) = strip_suid_sgid_if_root(wfd.as_raw_fd(), self.host_is_root) {
                    return fuse_err(unique, e);
                }
                if unsafe { libc::ftruncate(wfd.as_raw_fd(), size as libc::off_t) } != 0 {
                    return fuse_err(unique, last_errno());
                }
            }
        }
        if valid & FATTR_MODE != 0 {
            // Strip S_ISUID and S_ISGID so a guest can never plant setuid/setgid binaries on host shares.
            let safe_mode = (mode & 0o1777) as libc::mode_t;
            let rc = if let Some(ref of) = open_fh {
                unsafe { libc::fchmod(of.fd.as_raw_fd(), safe_mode) }
            } else {
                unsafe { libc::chmod(proc_path.as_ptr(), safe_mode) }
            };
            if rc != 0 {
                return fuse_err(unique, last_errno());
            }
        }
        if valid & (FATTR_UID | FATTR_GID) != 0 {
            let target_uid = if valid & FATTR_UID != 0 { uid } else { u32::MAX };
            let target_gid = if valid & FATTR_GID != 0 { gid } else { u32::MAX };
            let rc = if let Some(ref of) = open_fh {
                unsafe { libc::fchown(of.fd.as_raw_fd(), target_uid, target_gid) }
            } else {
                unsafe { libc::chown(proc_path.as_ptr(), target_uid, target_gid) }
            };
            if rc != 0 {
                let err = last_errno();
                if self.host_is_root || err != libc::EPERM {
                    return fuse_err(unique, err);
                }
            }
        }
        if valid & (FATTR_ATIME | FATTR_MTIME | FATTR_ATIME_NOW | FATTR_MTIME_NOW) != 0 {
            let ts = [
                if valid & FATTR_ATIME_NOW != 0 {
                    libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_NOW }
                } else if valid & FATTR_ATIME != 0 {
                    libc::timespec { tv_sec: atime as _, tv_nsec: atimensec as libc::c_long }
                } else {
                    libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_OMIT }
                },
                if valid & FATTR_MTIME_NOW != 0 {
                    libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_NOW }
                } else if valid & FATTR_MTIME != 0 {
                    libc::timespec { tv_sec: mtime as _, tv_nsec: mtimensec as libc::c_long }
                } else {
                    libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_OMIT }
                },
            ];
            let rc = if let Some(ref of) = open_fh {
                unsafe { libc::futimens(of.fd.as_raw_fd(), ts.as_ptr()) }
            } else {
                unsafe { libc::utimensat(libc::AT_FDCWD, proc_path.as_ptr(), ts.as_ptr(), 0) }
            };
            if rc != 0 {
                return fuse_err(unique, last_errno());
            }
        }
        let stat_fd = open_fh.as_ref().map_or(path_fd.as_raw_fd(), |of| of.fd.as_raw_fd());
        match fstat_fd(stat_fd) {
            Ok(stat) => {
                let mut out = [0u8; 16 + FUSE_ATTR_LEN];
                out[0..8].copy_from_slice(&1u64.to_le_bytes());
                self.encode_attr(&mut out[16..], nodeid, &stat, caller);
                fuse_ok(unique, &out)
            }
            Err(e) => fuse_err(unique, e),
        }
    }

    fn op_readlink(&self, unique: u64, nodeid: u64) -> Vec<u8> {
        if nodeid == FUSE_ROOT_ID {
            return fuse_err(unique, libc::EINVAL);
        }
        let (fd, _) = match self.dup_inode_fd(nodeid) {
            Ok(v) => v,
            Err(e) => return fuse_err(unique, e),
        };
        let mut buf = vec![0u8; 4096];
        let empty = c"";
        let n = unsafe { libc::readlinkat(fd.as_raw_fd(), empty.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 {
            return fuse_err(unique, last_errno());
        }
        buf.truncate(n as usize);
        fuse_ok(unique, &buf)
    }

    fn op_symlink(&self, unique: u64, parent: u64, caller: (u32, u32), body: &[u8]) -> Vec<u8> {
        if parent == FUSE_ROOT_ID {
            return fuse_err(unique, libc::EROFS);
        }
        let Some((name, target)) = two_cstr_slices(body) else {
            return fuse_err(unique, libc::EINVAL);
        };
        if !is_safe_name(name) || target.is_empty() {
            return fuse_err(unique, libc::EINVAL);
        }
        let (parent_fd, ro) = match self.dup_inode_fd(parent) {
            Ok(v) => v,
            Err(e) => return fuse_err(unique, e),
        };
        if ro {
            return fuse_err(unique, libc::EROFS);
        }
        let (Ok(cname), Ok(ctarget)) = (CString::new(name), CString::new(target)) else {
            return fuse_err(unique, libc::EINVAL);
        };
        if unsafe { libc::symlinkat(ctarget.as_ptr(), parent_fd.as_raw_fd(), cname.as_ptr()) } != 0 {
            return fuse_err(unique, last_errno());
        }
        if self.host_is_root && caller != (0, 0) {
            unsafe {
                let _ = libc::fchownat(
                    parent_fd.as_raw_fd(),
                    cname.as_ptr(),
                    caller.0,
                    caller.1,
                    libc::AT_SYMLINK_NOFOLLOW,
                );
            }
        }
        let (child_fd, stat) = match open_opath_at(parent_fd.as_raw_fd(), &cname) {
            Ok(v) => v,
            Err(e) => return fuse_err(unique, e),
        };
        match self.register_inode(child_fd, &stat, false) {
            Ok(ino) => fuse_ok(unique, &self.encode_entry_out(ino, &stat, caller)),
            Err(e) => fuse_err(unique, e),
        }
    }

    fn op_mknod(&self, unique: u64, parent: u64, caller: (u32, u32), body: &[u8]) -> Vec<u8> {
        if parent == FUSE_ROOT_ID {
            return fuse_err(unique, libc::EROFS);
        }
        if body.len() < 16 {
            return fuse_err(unique, libc::EINVAL);
        }
        // `struct fuse_mknod_in`: mode(0..4), rdev(4..8), umask(8..12), padding(12..16)
        let mode = u32::from_le_bytes(body[0..4].try_into().unwrap());
        let umask = u32::from_le_bytes(body[8..12].try_into().unwrap());
        let Some(name) = cstr_slice(&body[16..]) else {
            return fuse_err(unique, libc::EINVAL);
        };
        if !is_safe_name(name) {
            return fuse_err(unique, libc::EINVAL);
        }
        let (parent_fd, ro) = match self.dup_inode_fd(parent) {
            Ok(v) => v,
            Err(e) => return fuse_err(unique, e),
        };
        if ro {
            return fuse_err(unique, libc::EROFS);
        }
        // Only permit regular files via mknod; refuse creating host device nodes or FIFOs.
        let ftype = mode & libc::S_IFMT;
        if ftype != 0 && ftype != libc::S_IFREG {
            return fuse_err(unique, libc::EPERM);
        }
        let Ok(cname) = CString::new(name) else {
            return fuse_err(unique, libc::EINVAL);
        };
        let safe_mode = ((mode & !umask) & 0o1777) as libc::c_uint;
        let raw = unsafe {
            libc::openat(
                parent_fd.as_raw_fd(),
                cname.as_ptr(),
                libc::O_CREAT | libc::O_EXCL | libc::O_WRONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                safe_mode,
            )
        };
        if raw < 0 {
            return fuse_err(unique, last_errno());
        }
        let created_fd = unsafe { OwnedFd::from_raw_fd(raw) };
        // Apply exact mode regardless of host process umask, and set caller ownership if root.
        unsafe {
            let _ = libc::fchmod(created_fd.as_raw_fd(), safe_mode as libc::mode_t);
            if self.host_is_root && caller != (0, 0) {
                let _ = libc::fchown(created_fd.as_raw_fd(), caller.0, caller.1);
            }
        }
        let (child_fd, stat) = match pin_opath_from_fd(created_fd.as_raw_fd()) {
            Ok(v) => v,
            Err(e) => return fuse_err(unique, e),
        };
        match self.register_inode(child_fd, &stat, false) {
            Ok(ino) => fuse_ok(unique, &self.encode_entry_out(ino, &stat, caller)),
            Err(e) => fuse_err(unique, e),
        }
    }

    fn op_mkdir(&self, unique: u64, parent: u64, caller: (u32, u32), body: &[u8]) -> Vec<u8> {
        if parent == FUSE_ROOT_ID {
            return fuse_err(unique, libc::EROFS);
        }
        if body.len() < 8 {
            return fuse_err(unique, libc::EINVAL);
        }
        // `struct fuse_mkdir_in`: mode(0..4), umask(4..8)
        let mode = u32::from_le_bytes(body[0..4].try_into().unwrap());
        let umask = u32::from_le_bytes(body[4..8].try_into().unwrap());
        let Some(name) = cstr_slice(&body[8..]) else {
            return fuse_err(unique, libc::EINVAL);
        };
        if !is_safe_name(name) {
            return fuse_err(unique, libc::EINVAL);
        }
        let (parent_fd, ro) = match self.dup_inode_fd(parent) {
            Ok(v) => v,
            Err(e) => return fuse_err(unique, e),
        };
        if ro {
            return fuse_err(unique, libc::EROFS);
        }
        let Ok(cname) = CString::new(name) else {
            return fuse_err(unique, libc::EINVAL);
        };
        let safe_mode = ((mode & !umask) & 0o1777) as libc::mode_t;
        if unsafe { libc::mkdirat(parent_fd.as_raw_fd(), cname.as_ptr(), safe_mode) } != 0 {
            return fuse_err(unique, last_errno());
        }
        let (child_fd, _) = match open_opath_at(parent_fd.as_raw_fd(), &cname) {
            Ok(v) => v,
            Err(e) => return fuse_err(unique, e),
        };
        let proc_child = proc_fd_cpath(child_fd.as_raw_fd());
        unsafe {
            let _ = libc::chmod(proc_child.as_ptr(), safe_mode);
            if self.host_is_root && caller != (0, 0) {
                let _ = libc::chown(proc_child.as_ptr(), caller.0, caller.1);
            }
        }
        let stat = match fstat_fd(child_fd.as_raw_fd()) {
            Ok(s) => s,
            Err(e) => return fuse_err(unique, e),
        };
        match self.register_inode(child_fd, &stat, false) {
            Ok(ino) => fuse_ok(unique, &self.encode_entry_out(ino, &stat, caller)),
            Err(e) => fuse_err(unique, e),
        }
    }

    fn op_unlink(&self, unique: u64, parent: u64, body: &[u8], is_rmdir: bool) -> Vec<u8> {
        if parent == FUSE_ROOT_ID {
            return fuse_err(unique, libc::EROFS);
        }
        let Some(name) = cstr_slice(body) else {
            return fuse_err(unique, libc::EINVAL);
        };
        if !is_safe_name(name) {
            return fuse_err(unique, libc::EINVAL);
        }
        let (parent_fd, ro) = match self.dup_inode_fd(parent) {
            Ok(v) => v,
            Err(e) => return fuse_err(unique, e),
        };
        if ro {
            return fuse_err(unique, libc::EROFS);
        }
        let Ok(cname) = CString::new(name) else {
            return fuse_err(unique, libc::EINVAL);
        };
        let flags = if is_rmdir { libc::AT_REMOVEDIR } else { 0 };
        if unsafe { libc::unlinkat(parent_fd.as_raw_fd(), cname.as_ptr(), flags) } != 0 {
            return fuse_err(unique, last_errno());
        }
        fuse_ok(unique, &[])
    }

    fn op_rename(&self, unique: u64, old_parent: u64, body: &[u8], is_rename2: bool) -> Vec<u8> {
        let hdr_len = if is_rename2 { 16 } else { 8 };
        if body.len() < hdr_len {
            return fuse_err(unique, libc::EINVAL);
        }
        let new_parent = u64::from_le_bytes(body[0..8].try_into().unwrap());
        let flags = if is_rename2 { u32::from_le_bytes(body[8..12].try_into().unwrap()) } else { 0 };
        // Refuse RENAME_WHITEOUT (which creates 0/0 char devices on host) and any unknown flags.
        if (flags & !ALLOWED_RENAME2_FLAGS) != 0 {
            return fuse_err(unique, libc::EINVAL);
        }
        if old_parent == FUSE_ROOT_ID || new_parent == FUSE_ROOT_ID {
            return fuse_err(unique, libc::EROFS);
        }
        let Some((old_name, new_name)) = two_cstr_slices(&body[hdr_len..]) else {
            return fuse_err(unique, libc::EINVAL);
        };
        if !is_safe_name(old_name) || !is_safe_name(new_name) {
            return fuse_err(unique, libc::EINVAL);
        }
        let (old_fd, old_ro) = match self.dup_inode_fd(old_parent) {
            Ok(v) => v,
            Err(e) => return fuse_err(unique, e),
        };
        let (new_fd, new_ro) = match self.dup_inode_fd(new_parent) {
            Ok(v) => v,
            Err(e) => return fuse_err(unique, e),
        };
        if old_ro || new_ro {
            return fuse_err(unique, libc::EROFS);
        }
        let (Ok(cold), Ok(cnew)) = (CString::new(old_name), CString::new(new_name)) else {
            return fuse_err(unique, libc::EINVAL);
        };
        let rc = if flags == 0 {
            unsafe { libc::renameat(old_fd.as_raw_fd(), cold.as_ptr(), new_fd.as_raw_fd(), cnew.as_ptr()) }
        } else {
            unsafe {
                libc::syscall(
                    libc::SYS_renameat2,
                    old_fd.as_raw_fd(),
                    cold.as_ptr(),
                    new_fd.as_raw_fd(),
                    cnew.as_ptr(),
                    flags,
                ) as libc::c_int
            }
        };
        if rc != 0 {
            return fuse_err(unique, last_errno());
        }
        fuse_ok(unique, &[])
    }

    fn op_link(&self, unique: u64, new_parent: u64, caller: (u32, u32), body: &[u8]) -> Vec<u8> {
        if new_parent == FUSE_ROOT_ID {
            return fuse_err(unique, libc::EROFS);
        }
        if body.len() < 8 {
            return fuse_err(unique, libc::EINVAL);
        }
        let old_nodeid = u64::from_le_bytes(body[0..8].try_into().unwrap());
        let Some(new_name) = cstr_slice(&body[8..]) else {
            return fuse_err(unique, libc::EINVAL);
        };
        if !is_safe_name(new_name) || old_nodeid == FUSE_ROOT_ID {
            return fuse_err(unique, libc::EINVAL);
        }
        let (old_fd, old_ro) = match self.dup_inode_fd(old_nodeid) {
            Ok(v) => v,
            Err(e) => return fuse_err(unique, e),
        };
        let (parent_fd, parent_ro) = match self.dup_inode_fd(new_parent) {
            Ok(v) => v,
            Err(e) => return fuse_err(unique, e),
        };
        if old_ro || parent_ro {
            return fuse_err(unique, libc::EROFS);
        }
        let Ok(cnew) = CString::new(new_name) else {
            return fuse_err(unique, libc::EINVAL);
        };
        let proc_old = proc_fd_cpath(old_fd.as_raw_fd());
        if unsafe {
            libc::linkat(
                libc::AT_FDCWD,
                proc_old.as_ptr(),
                parent_fd.as_raw_fd(),
                cnew.as_ptr(),
                libc::AT_SYMLINK_FOLLOW,
            )
        } != 0
        {
            return fuse_err(unique, last_errno());
        }
        let (child_fd, stat) = match open_opath_at(parent_fd.as_raw_fd(), &cnew) {
            Ok(v) => v,
            Err(e) => return fuse_err(unique, e),
        };
        match self.register_inode(child_fd, &stat, false) {
            Ok(ino) => fuse_ok(unique, &self.encode_entry_out(ino, &stat, caller)),
            Err(e) => fuse_err(unique, e),
        }
    }

    fn op_open(&self, unique: u64, nodeid: u64, body: &[u8]) -> Vec<u8> {
        if nodeid == FUSE_ROOT_ID {
            return fuse_err(unique, libc::EISDIR);
        }
        if body.len() < 4 {
            return fuse_err(unique, libc::EINVAL);
        }
        let flags = u32::from_le_bytes(body[0..4].try_into().unwrap());
        let (path_fd, ro) = match self.dup_inode_fd(nodeid) {
            Ok(v) => v,
            Err(e) => return fuse_err(unique, e),
        };
        let wants_write = open_flags_write(flags);
        if ro && wants_write {
            return fuse_err(unique, libc::EROFS);
        }
        let stat = match fstat_fd(path_fd.as_raw_fd()) {
            Ok(s) => s,
            Err(e) => return fuse_err(unique, e),
        };
        let ftype = stat.st_mode & libc::S_IFMT;
        if ftype != libc::S_IFREG {
            if ftype == libc::S_IFDIR {
                return fuse_err(unique, libc::EISDIR);
            }
            return fuse_err(unique, libc::EACCES);
        }
        // Defer O_TRUNC until after verifying S_IFREG and stripping host
        // SUID/SGID (when running as root with CAP_FSETID).
        let wants_trunc = (flags & GUEST_O_TRUNC) != 0;
        let host_flags = (map_open_flags(flags) & !libc::O_TRUNC) | libc::O_CLOEXEC | libc::O_NONBLOCK;
        let file_fd = match reopen_proc_fd(path_fd.as_raw_fd(), host_flags) {
            Ok(f) => f,
            Err(e) => return fuse_err(unique, e),
        };
        // Re-verify regular file after reopen before clearing O_NONBLOCK.
        let st2 = match fstat_fd(file_fd.as_raw_fd()) {
            Ok(s) => s,
            Err(e) => return fuse_err(unique, e),
        };
        if (st2.st_mode & libc::S_IFMT) != libc::S_IFREG {
            return fuse_err(unique, libc::EACCES);
        }
        let _ = clear_nonblock(file_fd.as_raw_fd());
        if wants_trunc {
            if let Err(e) = strip_suid_sgid_if_root(file_fd.as_raw_fd(), self.host_is_root) {
                return fuse_err(unique, e);
            }
            if unsafe { libc::ftruncate(file_fd.as_raw_fd(), 0) } != 0 {
                return fuse_err(unique, last_errno());
            }
        }
        let acc = flags & GUEST_O_ACCMODE;
        let writable = !ro && (acc == GUEST_O_WRONLY || acc == GUEST_O_RDWR);
        let fh = match self.insert_file(OpenFile {
            fd: file_fd,
            nodeid,
            share_read_only: ro,
            writable,
        }) {
            Ok(h) => h,
            Err(e) => return fuse_err(unique, e),
        };
        let mut out = [0u8; 16];
        out[0..8].copy_from_slice(&fh.to_le_bytes());
        fuse_ok(unique, &out)
    }

    fn op_create(&self, unique: u64, parent: u64, caller: (u32, u32), body: &[u8]) -> Vec<u8> {
        if parent == FUSE_ROOT_ID {
            return fuse_err(unique, libc::EROFS);
        }
        if body.len() < 16 {
            return fuse_err(unique, libc::EINVAL);
        }
        // `struct fuse_create_in`: flags(0..4), mode(4..8), umask(8..12), open_flags(12..16)
        let flags = u32::from_le_bytes(body[0..4].try_into().unwrap());
        let mode = u32::from_le_bytes(body[4..8].try_into().unwrap());
        let umask = u32::from_le_bytes(body[8..12].try_into().unwrap());
        let Some(name) = cstr_slice(&body[16..]) else {
            return fuse_err(unique, libc::EINVAL);
        };
        if !is_safe_name(name) {
            return fuse_err(unique, libc::EINVAL);
        }
        let (parent_fd, ro) = match self.dup_inode_fd(parent) {
            Ok(v) => v,
            Err(e) => return fuse_err(unique, e),
        };
        if ro {
            return fuse_err(unique, libc::EROFS);
        }
        let Ok(cname) = CString::new(name) else {
            return fuse_err(unique, libc::EINVAL);
        };
        let safe_mode = ((mode & !umask) & 0o1777) as libc::c_uint;
        let base_flags = map_open_flags(flags) & !libc::O_TRUNC;
        // Try exclusive create first so we ONLY apply `fchmod`/`fchown` when a
        // new file was actually created, and never open an existing special file
        // (FIFO/device) before verifying S_IFREG.
        let excl_flags =
            base_flags | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;
        let raw = unsafe {
            libc::openat(
                parent_fd.as_raw_fd(),
                cname.as_ptr(),
                excl_flags,
                safe_mode,
            )
        };
        let (file_fd, child_fd, child_stat) = if raw >= 0 {
            let file_fd = unsafe { OwnedFd::from_raw_fd(raw) };
            let _ = clear_nonblock(file_fd.as_raw_fd());
            // Apply exact mode regardless of host umask and set caller ownership if root.
            unsafe {
                let _ = libc::fchmod(file_fd.as_raw_fd(), safe_mode as libc::mode_t);
                if self.host_is_root && caller != (0, 0) {
                    let _ = libc::fchown(file_fd.as_raw_fd(), caller.0, caller.1);
                }
            }
            // Pin the exact created inode from `file_fd` (no TOCTOU name re-lookup).
            let (child_fd, child_stat) = match pin_opath_from_fd(file_fd.as_raw_fd()) {
                Ok(v) => v,
                Err(e) => return fuse_err(unique, e),
            };
            (file_fd, child_fd, child_stat)
        } else {
            let err = last_errno();
            if err != libc::EEXIST || (flags & GUEST_O_EXCL) != 0 {
                return fuse_err(unique, err);
            }
            // File already exists and caller did not ask for O_EXCL: open via
            // O_PATH first so FIFOs/devices are never opened, verify S_IFREG,
            // and reopen without clobbering existing mode or ownership.
            let (opath, st) = match open_opath_at(parent_fd.as_raw_fd(), &cname) {
                Ok(v) => v,
                Err(e) => return fuse_err(unique, e),
            };
            let ftype = st.st_mode & libc::S_IFMT;
            if ftype != libc::S_IFREG {
                if ftype == libc::S_IFDIR {
                    return fuse_err(unique, libc::EISDIR);
                }
                return fuse_err(unique, libc::EACCES);
            }
            let reopen_flags = (base_flags & !(libc::O_CREAT | libc::O_EXCL)) | libc::O_CLOEXEC | libc::O_NONBLOCK;
            let file_fd = match reopen_proc_fd(opath.as_raw_fd(), reopen_flags) {
                Ok(f) => f,
                Err(e) => return fuse_err(unique, e),
            };
            let st2 = match fstat_fd(file_fd.as_raw_fd()) {
                Ok(s) => s,
                Err(e) => return fuse_err(unique, e),
            };
            if (st2.st_mode & libc::S_IFMT) != libc::S_IFREG {
                return fuse_err(unique, libc::EACCES);
            }
            let _ = clear_nonblock(file_fd.as_raw_fd());
            if (flags & GUEST_O_TRUNC) != 0 {
                if let Err(e) = strip_suid_sgid_if_root(file_fd.as_raw_fd(), self.host_is_root) {
                    return fuse_err(unique, e);
                }
                if unsafe { libc::ftruncate(file_fd.as_raw_fd(), 0) } != 0 {
                    return fuse_err(unique, last_errno());
                }
            }
            let (child_fd, child_stat) = match pin_opath_from_fd(file_fd.as_raw_fd()) {
                Ok(v) => v,
                Err(e) => return fuse_err(unique, e),
            };
            (file_fd, child_fd, child_stat)
        };
        let ino = match self.register_inode(child_fd, &child_stat, false) {
            Ok(i) => i,
            Err(e) => return fuse_err(unique, e),
        };
        let acc = flags & GUEST_O_ACCMODE;
        let writable = acc == GUEST_O_WRONLY || acc == GUEST_O_RDWR;
        let fh = match self.insert_file(OpenFile {
            fd: file_fd,
            nodeid: ino,
            share_read_only: false,
            writable,
        }) {
            Ok(h) => h,
            Err(e) => {
                self.op_forget(ino, 1);
                return fuse_err(unique, e);
            }
        };
        let mut out = Vec::with_capacity(FUSE_ENTRY_OUT_LEN + 16);
        out.extend_from_slice(&self.encode_entry_out(ino, &child_stat, caller));
        out.extend_from_slice(&fh.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());
        fuse_ok(unique, &out)
    }

    fn op_read(&self, unique: u64, body: &[u8]) -> Vec<u8> {
        if body.len() < 20 {
            return fuse_err(unique, libc::EINVAL);
        }
        let fh = u64::from_le_bytes(body[0..8].try_into().unwrap());
        let offset = u64::from_le_bytes(body[8..16].try_into().unwrap());
        let size = u32::from_le_bytes(body[16..20].try_into().unwrap()).min(MAX_WRITE_BYTES) as usize;
        let Ok(of) = self.dup_file_fd(fh) else {
            return fuse_err(unique, libc::EBADF);
        };
        let mut buf = vec![0u8; size];
        let mut total = 0usize;
        while total < size {
            let Some(pos) = offset.checked_add(total as u64).and_then(|p| libc::off_t::try_from(p).ok()) else {
                return fuse_err(unique, libc::EINVAL);
            };
            let n = unsafe {
                libc::pread(
                    of.fd.as_raw_fd(),
                    buf[total..].as_mut_ptr().cast(),
                    size - total,
                    pos,
                )
            };
            if n < 0 {
                let err = last_errno();
                if err == libc::EINTR {
                    continue;
                }
                return fuse_err(unique, err);
            }
            if n == 0 {
                break;
            }
            total += n as usize;
        }
        buf.truncate(total);
        fuse_ok(unique, &buf)
    }

    fn op_write(&self, unique: u64, nodeid: u64, body: &[u8]) -> Vec<u8> {
        if body.len() < 40 {
            return fuse_err(unique, libc::EINVAL);
        }
        let fh = u64::from_le_bytes(body[0..8].try_into().unwrap());
        let offset = u64::from_le_bytes(body[8..16].try_into().unwrap());
        let size = u32::from_le_bytes(body[16..20].try_into().unwrap()) as usize;
        if size > body.len() - 40 {
            return fuse_err(unique, libc::EINVAL);
        }
        let data = &body[40..40 + size];
        let Ok(of) = self.dup_file_fd(fh) else {
            return fuse_err(unique, libc::EBADF);
        };
        if of.nodeid != nodeid {
            return fuse_err(unique, libc::EBADF);
        }
        if of.share_read_only {
            return fuse_err(unique, libc::EROFS);
        }
        if !of.writable {
            return fuse_err(unique, libc::EBADF);
        }
        let _wl = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = strip_suid_sgid_if_root(of.fd.as_raw_fd(), self.host_is_root) {
            return fuse_err(unique, e);
        }
        let mut total = 0usize;
        while total < data.len() {
            let Some(pos) = offset.checked_add(total as u64).and_then(|p| libc::off_t::try_from(p).ok()) else {
                return fuse_err(unique, libc::EINVAL);
            };
            let n = unsafe {
                libc::pwrite(
                    of.fd.as_raw_fd(),
                    data[total..].as_ptr().cast(),
                    data.len() - total,
                    pos,
                )
            };
            if n < 0 {
                let err = last_errno();
                if err == libc::EINTR {
                    continue;
                }
                return fuse_err(unique, err);
            }
            if n == 0 {
                if total == 0 {
                    return fuse_err(unique, libc::EIO);
                }
                break;
            }
            total += n as usize;
        }
        let mut out = [0u8; 8];
        out[0..4].copy_from_slice(&(total as u32).to_le_bytes());
        fuse_ok(unique, &out)
    }

    fn op_release(&self, unique: u64, body: &[u8]) -> Vec<u8> {
        if body.len() >= 8 {
            let fh = u64::from_le_bytes(body[0..8].try_into().unwrap());
            let removed = self.state.write().unwrap_or_else(|e| e.into_inner()).files.remove(&fh);
            drop(removed);
        }
        fuse_ok(unique, &[])
    }

    fn op_fsync(&self, unique: u64, body: &[u8], is_dir: bool) -> Vec<u8> {
        if is_dir || body.len() < 12 {
            return fuse_ok(unique, &[]);
        }
        let fh = u64::from_le_bytes(body[0..8].try_into().unwrap());
        let datasync = u32::from_le_bytes(body[8..12].try_into().unwrap()) & 1 != 0;
        if let Ok(of) = self.dup_file_fd(fh) {
            let rc = unsafe {
                if datasync { libc::fdatasync(of.fd.as_raw_fd()) } else { libc::fsync(of.fd.as_raw_fd()) }
            };
            if rc != 0 {
                return fuse_err(unique, last_errno());
            }
        }
        fuse_ok(unique, &[])
    }

    fn op_opendir(&self, unique: u64, nodeid: u64) -> Vec<u8> {
        let entries = if nodeid == FUSE_ROOT_ID {
            let st = self.state.read().unwrap_or_else(|e| e.into_inner());
            let mut list = vec![
                DirEntryInfo { ino: FUSE_ROOT_ID, dtype: libc::DT_DIR as u32, name: b".".to_vec() },
                DirEntryInfo { ino: FUSE_ROOT_ID, dtype: libc::DT_DIR as u32, name: b"..".to_vec() },
            ];
            for s in &st.shares {
                list.push(DirEntryInfo {
                    ino: s.inode,
                    dtype: libc::DT_DIR as u32,
                    name: s.name.as_bytes().to_vec(),
                });
            }
            list
        } else {
            let (path_fd, _) = match self.dup_inode_fd(nodeid) {
                Ok(v) => v,
                Err(e) => return fuse_err(unique, e),
            };
            match read_dir_snapshot(path_fd.as_raw_fd()) {
                Ok(list) => list,
                Err(e) => return fuse_err(unique, e),
            }
        };
        let mut st = self.state.write().unwrap_or_else(|e| e.into_inner());
        if st.dirs.len() >= MAX_HANDLES {
            return fuse_err(unique, libc::EMFILE);
        }
        let fh = st.next_fh;
        st.next_fh += 1;
        st.dirs.insert(fh, OpenDir { entries });
        let mut out = [0u8; 16];
        out[0..8].copy_from_slice(&fh.to_le_bytes());
        fuse_ok(unique, &out)
    }

    fn op_readdir(&self, unique: u64, nodeid: u64, caller: (u32, u32), body: &[u8], plus: bool) -> Vec<u8> {
        if body.len() < 20 {
            return fuse_err(unique, libc::EINVAL);
        }
        let fh = u64::from_le_bytes(body[0..8].try_into().unwrap());
        let offset = u64::from_le_bytes(body[8..16].try_into().unwrap()) as usize;
        let size = u32::from_le_bytes(body[16..20].try_into().unwrap()).min(MAX_WRITE_BYTES) as usize;

        let snapshot = {
            let st = self.state.read().unwrap_or_else(|e| e.into_inner());
            let Some(dir) = st.dirs.get(&fh) else {
                return fuse_err(unique, libc::EBADF);
            };
            if offset >= dir.entries.len() {
                return fuse_ok(unique, &[]);
            }
            dir.entries[offset..].to_vec()
        };

        let parent_info = if plus && nodeid != FUSE_ROOT_ID {
            self.dup_inode_fd(nodeid).ok()
        } else {
            None
        };

        let mut out = Vec::with_capacity(size.min(65536));
        for (idx, ent) in snapshot.iter().enumerate() {
            let next_off = (offset + idx + 1) as u64;
            let namelen = ent.name.len();
            if plus {
                // Check buffer capacity BEFORE opening/registering the inode so
                // overflowing entries never leak `lookup_count` or `O_PATH` fds.
                let rec_len = align8(FUSE_ENTRY_OUT_LEN + 24 + namelen);
                if out.len() + rec_len > size {
                    break;
                }
                let is_dot = ent.name == b"." || ent.name == b"..";
                let entry_bytes = if is_dot {
                    [0u8; FUSE_ENTRY_OUT_LEN]
                } else if nodeid == FUSE_ROOT_ID {
                    let mut st = self.state.write().unwrap_or_else(|e| e.into_inner());
                    let maybe = st.inodes.get_mut(&ent.ino).and_then(|e| {
                        let stat = fstat_fd(e.path_fd.as_raw_fd()).ok()?;
                        e.lookup_count = e.lookup_count.saturating_add(1);
                        Some(self.encode_entry_out(ent.ino, &stat, caller))
                    });
                    maybe.unwrap_or([0u8; FUSE_ENTRY_OUT_LEN])
                } else if let Some((ref pfd, pro)) = parent_info {
                    if let Ok(cname) = CString::new(ent.name.as_slice()) {
                        match open_opath_at(pfd.as_raw_fd(), &cname) {
                            Ok((cfd, stat)) => match self.register_inode(cfd, &stat, pro) {
                                Ok(ino) => self.encode_entry_out(ino, &stat, caller),
                                // On inode table pressure (ENOMEM), emit nodeid=0 so Linux
                                // FUSE still returns the dirent without silently hiding files.
                                Err(_) => [0u8; FUSE_ENTRY_OUT_LEN],
                            },
                            Err(libc::ENOENT) => continue,
                            Err(_) => [0u8; FUSE_ENTRY_OUT_LEN],
                        }
                    } else {
                        continue;
                    }
                } else {
                    [0u8; FUSE_ENTRY_OUT_LEN]
                };
                let entry_ino = u64::from_le_bytes(entry_bytes[0..8].try_into().unwrap());
                let dirent_ino = if is_dot || entry_ino == 0 { ent.ino } else { entry_ino };
                out.extend_from_slice(&entry_bytes);
                out.extend_from_slice(&dirent_ino.to_le_bytes());
                out.extend_from_slice(&next_off.to_le_bytes());
                out.extend_from_slice(&(namelen as u32).to_le_bytes());
                out.extend_from_slice(&ent.dtype.to_le_bytes());
                out.extend_from_slice(&ent.name);
                out.resize(align8(out.len()), 0);
            } else {
                let rec_len = align8(24 + namelen);
                if out.len() + rec_len > size {
                    break;
                }
                out.extend_from_slice(&ent.ino.to_le_bytes());
                out.extend_from_slice(&next_off.to_le_bytes());
                out.extend_from_slice(&(namelen as u32).to_le_bytes());
                out.extend_from_slice(&ent.dtype.to_le_bytes());
                out.extend_from_slice(&ent.name);
                out.resize(align8(out.len()), 0);
            }
        }
        fuse_ok(unique, &out)
    }

    fn op_releasedir(&self, unique: u64, body: &[u8]) -> Vec<u8> {
        if body.len() >= 8 {
            let fh = u64::from_le_bytes(body[0..8].try_into().unwrap());
            self.state.write().unwrap_or_else(|e| e.into_inner()).dirs.remove(&fh);
        }
        fuse_ok(unique, &[])
    }

    fn op_statfs(&self, unique: u64, nodeid: u64) -> Vec<u8> {
        let fd = if nodeid == FUSE_ROOT_ID {
            let st = self.state.read().unwrap_or_else(|e| e.into_inner());
            st.shares
                .first()
                .and_then(|s| st.inodes.get(&s.inode))
                .and_then(|e| dup_cloexec(e.path_fd.as_raw_fd()).ok())
        } else {
            self.dup_inode_fd(nodeid).ok().map(|(fd, _)| fd)
        };
        let mut out = [0u8; 80];
        if let Some(fd) = fd {
            // `fstatvfs` rejects `O_PATH` fds with `EBADF` on Linux; use
            // `statvfs("/proc/self/fd/<n>")` which works on `O_PATH` fds.
            let p = proc_fd_cpath(fd.as_raw_fd());
            let mut sfs: libc::statvfs = unsafe { std::mem::zeroed() };
            if unsafe { libc::statvfs(p.as_ptr(), &mut sfs) } == 0 {
                out[0..8].copy_from_slice(&(sfs.f_blocks as u64).to_le_bytes());
                out[8..16].copy_from_slice(&(sfs.f_bfree as u64).to_le_bytes());
                out[16..24].copy_from_slice(&(sfs.f_bavail as u64).to_le_bytes());
                out[24..32].copy_from_slice(&(sfs.f_files as u64).to_le_bytes());
                out[32..40].copy_from_slice(&(sfs.f_ffree as u64).to_le_bytes());
                out[40..44].copy_from_slice(&(sfs.f_bsize as u32).to_le_bytes());
                out[44..48].copy_from_slice(&(sfs.f_namemax as u32).to_le_bytes());
                out[48..52].copy_from_slice(&(sfs.f_frsize as u32).to_le_bytes());
                return fuse_ok(unique, &out);
            }
        }
        out[40..44].copy_from_slice(&4096u32.to_le_bytes());
        out[44..48].copy_from_slice(&255u32.to_le_bytes());
        out[48..52].copy_from_slice(&4096u32.to_le_bytes());
        fuse_ok(unique, &out)
    }

    fn op_access(&self, unique: u64, nodeid: u64, caller: (u32, u32), body: &[u8]) -> Vec<u8> {
        let mask = if body.len() >= 4 { u32::from_le_bytes(body[0..4].try_into().unwrap()) } else { 0 };
        if nodeid == FUSE_ROOT_ID {
            if mask & (libc::W_OK as u32) != 0 {
                return fuse_err(unique, libc::EROFS);
            }
            return fuse_ok(unique, &[]);
        }
        let (fd, ro) = match self.dup_inode_fd(nodeid) {
            Ok(v) => v,
            Err(e) => return fuse_err(unique, e),
        };
        if ro && (mask & (libc::W_OK as u32) != 0) {
            return fuse_err(unique, libc::EROFS);
        }
        let st = match fstat_fd(fd.as_raw_fd()) {
            Ok(s) => s,
            Err(e) => return fuse_err(unique, e),
        };
        let mode = st.st_mode as u32;
        if caller.0 == 0 {
            // Root has read/write access on non-RO files, but X_OK on a regular
            // file still requires at least one execute bit.
            if (mask & (libc::X_OK as u32)) != 0
                && (mode & (libc::S_IFMT as u32)) == (libc::S_IFREG as u32)
                && (mode & 0o111) == 0
            {
                return fuse_err(unique, libc::EACCES);
            }
            return fuse_ok(unique, &[]);
        }
        let (file_uid, file_gid) = if self.host_is_root {
            (st.st_uid as u32, st.st_gid as u32)
        } else {
            caller
        };
        let shift = if caller.0 == file_uid {
            6
        } else if caller.1 == file_gid {
            3
        } else {
            0
        };
        let perms = (mode >> shift) & 0o7;
        let need_r = (mask & (libc::R_OK as u32)) != 0;
        let need_w = (mask & (libc::W_OK as u32)) != 0;
        let need_x = (mask & (libc::X_OK as u32)) != 0;
        if (need_r && (perms & 0o4) == 0)
            || (need_w && (perms & 0o2) == 0)
            || (need_x && (perms & 0o1) == 0)
        {
            return fuse_err(unique, libc::EACCES);
        }
        fuse_ok(unique, &[])
    }

    fn op_fallocate(&self, unique: u64, nodeid: u64, body: &[u8]) -> Vec<u8> {
        if body.len() < 28 {
            return fuse_err(unique, libc::EINVAL);
        }
        if nodeid == FUSE_ROOT_ID {
            return fuse_err(unique, libc::EROFS);
        }
        let fh = u64::from_le_bytes(body[0..8].try_into().unwrap());
        let offset = u64::from_le_bytes(body[8..16].try_into().unwrap());
        let length = u64::from_le_bytes(body[16..24].try_into().unwrap());
        let mode = u32::from_le_bytes(body[24..28].try_into().unwrap());
        let Ok(of) = self.dup_file_fd(fh) else {
            return fuse_err(unique, libc::EBADF);
        };
        if of.nodeid != nodeid {
            return fuse_err(unique, libc::EBADF);
        }
        if of.share_read_only {
            return fuse_err(unique, libc::EROFS);
        }
        if !of.writable {
            return fuse_err(unique, libc::EBADF);
        }
        if let Err(e) = strip_suid_sgid_if_root(of.fd.as_raw_fd(), self.host_is_root) {
            return fuse_err(unique, e);
        }
        if unsafe { libc::fallocate(of.fd.as_raw_fd(), mode as libc::c_int, offset as libc::off_t, length as libc::off_t) }
            != 0
        {
            return fuse_err(unique, last_errno());
        }
        fuse_ok(unique, &[])
    }

    fn op_lseek(&self, unique: u64, body: &[u8]) -> Vec<u8> {
        if body.len() < 20 {
            return fuse_err(unique, libc::EINVAL);
        }
        let fh = u64::from_le_bytes(body[0..8].try_into().unwrap());
        let offset = u64::from_le_bytes(body[8..16].try_into().unwrap());
        let whence = u32::from_le_bytes(body[16..20].try_into().unwrap());
        let Ok(of) = self.dup_file_fd(fh) else {
            return fuse_err(unique, libc::EBADF);
        };
        let off = unsafe { libc::lseek(of.fd.as_raw_fd(), offset as libc::off_t, whence as libc::c_int) };
        if off < 0 {
            return fuse_err(unique, last_errno());
        }
        fuse_ok(unique, &(off as u64).to_le_bytes())
    }

    fn dup_inode_fd(&self, nodeid: u64) -> Result<(OwnedFd, bool), i32> {
        let st = self.state.read().unwrap_or_else(|e| e.into_inner());
        let entry = st.inodes.get(&nodeid).ok_or(libc::ENOENT)?;
        let fd = dup_cloexec(entry.path_fd.as_raw_fd())?;
        Ok((fd, entry.read_only))
    }

    fn dup_file_fd(&self, fh: u64) -> Result<DupOpenFile, i32> {
        let st = self.state.read().unwrap_or_else(|e| e.into_inner());
        let f = st.files.get(&fh).ok_or(libc::EBADF)?;
        let fd = dup_cloexec(f.fd.as_raw_fd())?;
        Ok(DupOpenFile {
            fd,
            nodeid: f.nodeid,
            share_read_only: f.share_read_only,
            writable: f.writable,
        })
    }

    fn register_inode(&self, path_fd: OwnedFd, stat: &libc::stat, read_only: bool) -> Result<u64, i32> {
        let key = (stat.st_dev as u64, stat.st_ino as u64, read_only);
        let mut st = self.state.write().unwrap_or_else(|e| e.into_inner());
        if let Some(&existing) = st.by_host_id.get(&key)
            && let Some(entry) = st.inodes.get_mut(&existing)
        {
            entry.lookup_count = entry.lookup_count.saturating_add(1);
            return Ok(existing);
        }
        if st.inodes.len() >= self.max_inodes {
            return Err(libc::ENOMEM);
        }
        let ino = st.next_inode;
        st.next_inode += 1;
        st.by_host_id.insert(key, ino);
        st.inodes.insert(
            ino,
            InodeEntry {
                path_fd,
                read_only,
                is_share_root: false,
                lookup_count: 1,
                dev: key.0,
                ino: key.1,
            },
        );
        Ok(ino)
    }

    fn insert_file(&self, file: OpenFile) -> Result<u64, i32> {
        let mut st = self.state.write().unwrap_or_else(|e| e.into_inner());
        if st.files.len() >= MAX_HANDLES {
            return Err(libc::EMFILE);
        }
        let fh = st.next_fh;
        st.next_fh += 1;
        st.files.insert(fh, file);
        Ok(fh)
    }

    fn encode_attr(&self, dst: &mut [u8], ino: u64, st: &libc::stat, caller: (u32, u32)) {
        // Always strip host SUID/SGID bits. When running as root on the host,
        // preserve real host uid/gid so unprivileged guest users cannot read
        // root-owned 0600 files; when running unprivileged, map to caller so
        // non-root sandbox users can work on their own host workspace.
        let mode = (st.st_mode as u32) & !(libc::S_ISUID | libc::S_ISGID);
        let (uid, gid) = if self.host_is_root {
            (st.st_uid as u32, st.st_gid as u32)
        } else {
            caller
        };
        dst[0..8].copy_from_slice(&ino.to_le_bytes());
        dst[8..16].copy_from_slice(&(st.st_size as u64).to_le_bytes());
        dst[16..24].copy_from_slice(&(st.st_blocks as u64).to_le_bytes());
        dst[24..32].copy_from_slice(&(st.st_atime as u64).to_le_bytes());
        dst[32..40].copy_from_slice(&(st.st_mtime as u64).to_le_bytes());
        dst[40..48].copy_from_slice(&(st.st_ctime as u64).to_le_bytes());
        dst[48..52].copy_from_slice(&(st.st_atime_nsec as u32).to_le_bytes());
        dst[52..56].copy_from_slice(&(st.st_mtime_nsec as u32).to_le_bytes());
        dst[56..60].copy_from_slice(&(st.st_ctime_nsec as u32).to_le_bytes());
        dst[60..64].copy_from_slice(&mode.to_le_bytes());
        dst[64..68].copy_from_slice(&(st.st_nlink as u32).to_le_bytes());
        dst[68..72].copy_from_slice(&uid.to_le_bytes());
        dst[72..76].copy_from_slice(&gid.to_le_bytes());
        dst[76..80].copy_from_slice(&(st.st_rdev as u32).to_le_bytes());
        dst[80..84].copy_from_slice(&(st.st_blksize as u32).to_le_bytes());
    }

    fn encode_entry_out(&self, ino: u64, st: &libc::stat, caller: (u32, u32)) -> [u8; FUSE_ENTRY_OUT_LEN] {
        let mut out = [0u8; FUSE_ENTRY_OUT_LEN];
        out[0..8].copy_from_slice(&ino.to_le_bytes());
        out[8..16].copy_from_slice(&1u64.to_le_bytes()); // generation
        out[16..24].copy_from_slice(&1u64.to_le_bytes()); // entry_valid
        out[24..32].copy_from_slice(&1u64.to_le_bytes()); // attr_valid
        self.encode_attr(&mut out[40..40 + FUSE_ATTR_LEN], ino, st, caller);
        out
    }
}

impl ConcurrentVirtioDevice for KvmVirtioFs {
    fn device_id(&self) -> u32 {
        26
    }

    fn device_features(&self) -> u64 {
        VIRTIO_F_VERSION_1
    }

    fn num_queues(&self) -> usize {
        2 // queue 0: hiprio, queue 1: requests
    }

    fn read_config(&self, offset: u64, size: usize) -> u64 {
        // Virtio-fs config space: 36-byte tag + u32 num_request_queues (1).
        let mut cfg = [0u8; 40];
        cfg[..36].copy_from_slice(&self.tag_bytes);
        cfg[36..40].copy_from_slice(&1u32.to_le_bytes());
        let off = offset as usize;
        let mut out = 0u64;
        for i in 0..size.min(8) {
            if let Some(&b) = cfg.get(off + i) {
                out |= (b as u64) << (i * 8);
            }
        }
        out
    }

    fn begin_reset(&self, _new_epoch: u64) -> Option<Box<dyn Send>> {
        // Re-populate from pinned share root fds instead of re-resolving host paths.
        let fresh = FsState::from_pinned(&self.pinned_roots);
        let old = {
            let mut st = self.state.write().unwrap_or_else(|e| e.into_inner());
            std::mem::replace(&mut *st, fresh)
        };
        Some(Box::new(old))
    }

    fn execute_request(&self, _queue_idx: usize, req_bytes: &[u8], _epoch: u64) -> Option<Vec<u8>> {
        self.dispatch(req_bytes)
    }
}

fn is_safe_name(name: &[u8]) -> bool {
    !name.is_empty()
        && name != b"."
        && name != b".."
        && !name.contains(&b'/')
        && !name.contains(&0)
}

fn cstr_slice(buf: &[u8]) -> Option<&[u8]> {
    let end = buf.iter().position(|&b| b == 0)?;
    Some(&buf[..end])
}

fn two_cstr_slices(buf: &[u8]) -> Option<(&[u8], &[u8])> {
    let p1 = buf.iter().position(|&b| b == 0)?;
    let rest = &buf[p1 + 1..];
    let p2 = rest.iter().position(|&b| b == 0)?;
    Some((&buf[..p1], &rest[..p2]))
}

/// When Kiri runs as root on Linux, the process holds `CAP_FSETID`, so host
/// `pwrite`/`ftruncate`/`fallocate` does not automatically clear pre-existing
/// `S_ISUID`/`S_ISGID` bits on a host file. Strip them explicitly before any
/// content mutation so guest writes can never leave a host setuid/setgid binary.
fn strip_suid_sgid_if_root(fd: RawFd, host_is_root: bool) -> Result<(), i32> {
    if !host_is_root {
        return Ok(());
    }
    let st = fstat_fd(fd)?;
    if (st.st_mode & (libc::S_ISUID | libc::S_ISGID)) != 0 {
        let safe = (st.st_mode & 0o1777) as libc::mode_t;
        if unsafe { libc::fchmod(fd, safe) } != 0 {
            return Err(last_errno());
        }
    }
    Ok(())
}

fn open_flags_write(flags: u32) -> bool {
    let acc = flags & GUEST_O_ACCMODE;
    acc == GUEST_O_WRONLY
        || acc == GUEST_O_RDWR
        || (flags & (GUEST_O_CREAT | GUEST_O_TRUNC | GUEST_O_APPEND)) != 0
}

/// Maps guest FUSE open flags to host Linux `open(2)` flags. Intentionally
/// omits `O_APPEND` because FUSE passes explicit write offsets to `pwrite(2)`,
/// and Linux `pwrite(2)` ignores `offset` whenever `O_APPEND` is set.
fn map_open_flags(flags: u32) -> libc::c_int {
    let mut out = match flags & GUEST_O_ACCMODE {
        GUEST_O_WRONLY => libc::O_WRONLY,
        GUEST_O_RDWR => libc::O_RDWR,
        _ => libc::O_RDONLY,
    };
    if flags & GUEST_O_CREAT != 0 {
        out |= libc::O_CREAT;
    }
    if flags & GUEST_O_EXCL != 0 {
        out |= libc::O_EXCL;
    }
    if flags & GUEST_O_TRUNC != 0 {
        out |= libc::O_TRUNC;
    }
    out
}

fn last_errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO)
}

fn dup_cloexec(fd: RawFd) -> Result<OwnedFd, i32> {
    let new_fd = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
    if new_fd < 0 {
        return Err(last_errno());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(new_fd) })
}

fn clear_nonblock(fd: RawFd) -> Result<(), i32> {
    let fl = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if fl < 0 {
        return Err(last_errno());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFL, fl & !libc::O_NONBLOCK) } < 0 {
        return Err(last_errno());
    }
    Ok(())
}

fn proc_fd_cpath(fd: RawFd) -> CString {
    CString::new(format!("/proc/self/fd/{fd}")).expect("numeric fd path has no NUL")
}

fn reopen_proc_fd(path_fd: RawFd, flags: libc::c_int) -> Result<OwnedFd, i32> {
    let p = proc_fd_cpath(path_fd);
    // Never pass O_CREAT/O_EXCL to 2-argument `open(2)` when reopening an existing `/proc/self/fd` inode.
    let safe_flags = flags & !(libc::O_CREAT | libc::O_EXCL);
    let raw = unsafe { libc::open(p.as_ptr(), safe_flags) };
    if raw < 0 {
        return Err(last_errno());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(raw) })
}

fn pin_opath_from_fd(fd: RawFd) -> Result<(OwnedFd, libc::stat), i32> {
    let opath = reopen_proc_fd(fd, libc::O_PATH | libc::O_CLOEXEC)?;
    let st = fstat_fd(opath.as_raw_fd())?;
    Ok((opath, st))
}

fn open_opath_dir(path: &Path) -> Result<(OwnedFd, libc::stat), i32> {
    let cpath = CString::new(OsStr::as_bytes(path.as_os_str())).map_err(|_| libc::EINVAL)?;
    let raw = unsafe {
        libc::open(
            cpath.as_ptr(),
            libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if raw < 0 {
        return Err(last_errno());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let st = fstat_fd(fd.as_raw_fd())?;
    Ok((fd, st))
}

fn open_opath_at(parent_fd: RawFd, cname: &CString) -> Result<(OwnedFd, libc::stat), i32> {
    let raw = unsafe {
        libc::openat(
            parent_fd,
            cname.as_ptr(),
            libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if raw < 0 {
        return Err(last_errno());
    }
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let st = fstat_fd(fd.as_raw_fd())?;
    Ok((fd, st))
}

fn fstat_fd(fd: RawFd) -> Result<libc::stat, i32> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    let empty = c"";
    if unsafe { libc::fstatat(fd, empty.as_ptr(), &mut st, libc::AT_EMPTY_PATH | libc::AT_SYMLINK_NOFOLLOW) } != 0 {
        return Err(last_errno());
    }
    Ok(st)
}

fn read_dir_snapshot(path_fd: RawFd) -> Result<Vec<DirEntryInfo>, i32> {
    let dir_fd = reopen_proc_fd(path_fd, libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC)?;
    // `fdopendir` takes ownership of the raw fd on success.
    let raw = std::os::fd::IntoRawFd::into_raw_fd(dir_fd);
    let dp = unsafe { libc::fdopendir(raw) };
    if dp.is_null() {
        let err = last_errno();
        unsafe { libc::close(raw) };
        return Err(err);
    }
    let mut entries = Vec::new();
    loop {
        let ent = unsafe { libc::readdir(dp) };
        if ent.is_null() {
            break;
        }
        let name = unsafe { std::ffi::CStr::from_ptr((*ent).d_name.as_ptr()) }.to_bytes().to_vec();
        entries.push(DirEntryInfo {
            ino: unsafe { (*ent).d_ino as u64 },
            dtype: unsafe { (*ent).d_type as u32 },
            name,
        });
    }
    unsafe { libc::closedir(dp) };
    Ok(entries)
}

fn align8(n: usize) -> usize {
    (n + 7) & !7
}

fn fuse_ok(unique: u64, payload: &[u8]) -> Vec<u8> {
    let len = (FUSE_OUT_HEADER_LEN + payload.len()) as u32;
    let mut out = Vec::with_capacity(len as usize);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes());
    out.extend_from_slice(&unique.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

fn fuse_err(unique: u64, errno: i32) -> Vec<u8> {
    let mut out = Vec::with_capacity(FUSE_OUT_HEADER_LEN);
    out.extend_from_slice(&(FUSE_OUT_HEADER_LEN as u32).to_le_bytes());
    out.extend_from_slice(&(-errno.abs()).to_le_bytes());
    out.extend_from_slice(&unique.to_le_bytes());
    out
}

fn encode_virtual_root_attr(dst: &mut [u8], share_count: u32) {
    dst[0..8].copy_from_slice(&FUSE_ROOT_ID.to_le_bytes());
    dst[8..16].copy_from_slice(&4096u64.to_le_bytes());
    dst[16..24].copy_from_slice(&8u64.to_le_bytes());
    dst[60..64].copy_from_slice(&(libc::S_IFDIR | 0o555).to_le_bytes());
    dst[64..68].copy_from_slice(&(2 + share_count).to_le_bytes());
    dst[80..84].copy_from_slice(&4096u32.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ShareDir;
    use std::os::unix::fs::PermissionsExt;

    fn make_fuse_req_as(opcode: u32, unique: u64, nodeid: u64, uid: u32, gid: u32, body: &[u8]) -> Vec<u8> {
        let len = (FUSE_IN_HEADER_LEN + body.len()) as u32;
        let mut req = vec![0u8; FUSE_IN_HEADER_LEN];
        req[0..4].copy_from_slice(&len.to_le_bytes());
        req[4..8].copy_from_slice(&opcode.to_le_bytes());
        req[8..16].copy_from_slice(&unique.to_le_bytes());
        req[16..24].copy_from_slice(&nodeid.to_le_bytes());
        req[24..28].copy_from_slice(&uid.to_le_bytes());
        req[28..32].copy_from_slice(&gid.to_le_bytes());
        req.extend_from_slice(body);
        req
    }

    fn make_fuse_req(opcode: u32, unique: u64, nodeid: u64, body: &[u8]) -> Vec<u8> {
        make_fuse_req_as(opcode, unique, nodeid, 0, 0, body)
    }

    fn reply_error(reply: &[u8]) -> i32 {
        i32::from_le_bytes(reply[4..8].try_into().unwrap())
    }

    #[test]
    fn kvm_virtio_fs_enforces_read_only_and_rejects_traversal_names() {
        let tmp = std::env::temp_dir().join(format!("kiri-kvm-fs-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let ro_dir = tmp.join("ro");
        let rw_dir = tmp.join("rw");
        std::fs::create_dir_all(&ro_dir).unwrap();
        std::fs::create_dir_all(&rw_dir).unwrap();
        std::fs::write(ro_dir.join("secret.txt"), b"hello").unwrap();

        let fs = KvmVirtioFs::new(Share {
            tag: "kiri-mac".to_owned(),
            dirs: vec![
                ShareDir { name: "m0".to_owned(), dir: ro_dir.clone(), read_only: true },
                ShareDir { name: "m1".to_owned(), dir: rw_dir.clone(), read_only: false },
            ],
        });

        // Lookup RO share root "m0"
        let r = fs.execute_request(1, &make_fuse_req(FUSE_LOOKUP, 1, FUSE_ROOT_ID, b"m0\0"), 0).unwrap();
        assert_eq!(reply_error(&r), 0);
        let ro_ino = u64::from_le_bytes(r[FUSE_OUT_HEADER_LEN..FUSE_OUT_HEADER_LEN + 8].try_into().unwrap());

        // Path traversal rejected
        let bad = fs.execute_request(1, &make_fuse_req(FUSE_LOOKUP, 2, ro_ino, b"..\0"), 0).unwrap();
        assert_eq!(reply_error(&bad), -libc::EINVAL);

        // Creating a file in RO share returns -EROFS
        let mut create_body = vec![0u8; 16];
        create_body[0..4].copy_from_slice(&(GUEST_O_RDWR | GUEST_O_CREAT).to_le_bytes());
        create_body[4..8].copy_from_slice(&0o644u32.to_le_bytes());
        create_body.extend_from_slice(b"pwn.txt\0");
        let r_ro = fs.execute_request(1, &make_fuse_req(FUSE_CREATE, 3, ro_ino, &create_body), 0).unwrap();
        assert_eq!(reply_error(&r_ro), -libc::EROFS);
        assert!(!ro_dir.join("pwn.txt").exists());

        // Unlinking from virtual root returns -EROFS
        let r_root = fs.execute_request(1, &make_fuse_req(FUSE_UNLINK, 4, FUSE_ROOT_ID, b"m0\0"), 0).unwrap();
        assert_eq!(reply_error(&r_root), -libc::EROFS);

        // Opening existing RO file with O_RDWR returns -EROFS, O_RDONLY succeeds
        let r_file = fs.execute_request(1, &make_fuse_req(FUSE_LOOKUP, 5, ro_ino, b"secret.txt\0"), 0).unwrap();
        assert_eq!(reply_error(&r_file), 0);
        let file_ino = u64::from_le_bytes(r_file[FUSE_OUT_HEADER_LEN..FUSE_OUT_HEADER_LEN + 8].try_into().unwrap());
        let r_open_w = fs.execute_request(1, &make_fuse_req(FUSE_OPEN, 6, file_ino, &GUEST_O_RDWR.to_le_bytes()), 0).unwrap();
        assert_eq!(reply_error(&r_open_w), -libc::EROFS);
        let r_open_r = fs.execute_request(1, &make_fuse_req(FUSE_OPEN, 7, file_ino, &0u32.to_le_bytes()), 0).unwrap();
        assert_eq!(reply_error(&r_open_r), 0);
        let ro_fh = u64::from_le_bytes(r_open_r[FUSE_OUT_HEADER_LEN..FUSE_OUT_HEADER_LEN + 8].try_into().unwrap());

        // Creating a file in RW share succeeds
        let r_rw = fs.execute_request(1, &make_fuse_req(FUSE_LOOKUP, 8, FUSE_ROOT_ID, b"m1\0"), 0).unwrap();
        assert_eq!(reply_error(&r_rw), 0);
        let rw_ino = u64::from_le_bytes(r_rw[FUSE_OUT_HEADER_LEN..FUSE_OUT_HEADER_LEN + 8].try_into().unwrap());
        let r_create_rw = fs.execute_request(1, &make_fuse_req(FUSE_CREATE, 9, rw_ino, &create_body), 0).unwrap();
        assert_eq!(reply_error(&r_create_rw), 0);
        assert!(rw_dir.join("pwn.txt").exists());
        let rw_file_ino = u64::from_le_bytes(
            r_create_rw[FUSE_OUT_HEADER_LEN..FUSE_OUT_HEADER_LEN + 8].try_into().unwrap(),
        );

        // Cross-inode FATTR_FH bypass attempt: SETATTR targeting RW nodeid with RO handle
        // MUST fail with -EBADF and leave the RO share file's mode untouched.
        let ro_mode_before = std::fs::metadata(ro_dir.join("secret.txt")).unwrap().permissions().mode() & 0o7777;
        let mut cross_sa = vec![0u8; 88];
        cross_sa[0..4].copy_from_slice(&(FATTR_FH | FATTR_MODE | FATTR_MTIME).to_le_bytes());
        cross_sa[8..16].copy_from_slice(&ro_fh.to_le_bytes());
        cross_sa[40..48].copy_from_slice(&1u64.to_le_bytes());
        cross_sa[68..72].copy_from_slice(&0o777u32.to_le_bytes());
        let r_cross = fs
            .execute_request(1, &make_fuse_req(FUSE_SETATTR, 10, rw_file_ino, &cross_sa), 0)
            .unwrap();
        assert_eq!(reply_error(&r_cross), -libc::EBADF, "cross-inode FATTR_FH must be rejected");
        let ro_mode_after = std::fs::metadata(ro_dir.join("secret.txt")).unwrap().permissions().mode() & 0o7777;
        assert_eq!(ro_mode_after, ro_mode_before, "RO file mode must not change on cross-inode FATTR_FH");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn kvm_virtio_fs_strips_suid_honors_umask_setattr_fattr_fh_o_append_and_blocks_whiteout() {
        let tmp = std::env::temp_dir().join(format!("kiri-kvm-fs-sec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let rw_dir = tmp.join("rw");
        std::fs::create_dir_all(&rw_dir).unwrap();

        let fs = KvmVirtioFs::new(Share {
            tag: "kiri-mac".to_owned(),
            dirs: vec![ShareDir { name: "m0".to_owned(), dir: rw_dir.clone(), read_only: false }],
        });

        let r_root = fs.execute_request(1, &make_fuse_req(FUSE_LOOKUP, 1, FUSE_ROOT_ID, b"m0\0"), 0).unwrap();
        let rw_ino = u64::from_le_bytes(r_root[FUSE_OUT_HEADER_LEN..FUSE_OUT_HEADER_LEN + 8].try_into().unwrap());

        // 1. CREATE with 04755 and umask 0077 strips SUID and applies umask -> 0700.
        let mut create_body = vec![0u8; 16];
        create_body[0..4].copy_from_slice(&(GUEST_O_RDWR | GUEST_O_CREAT | GUEST_O_APPEND).to_le_bytes());
        create_body[4..8].copy_from_slice(&0o4755u32.to_le_bytes());
        create_body[8..12].copy_from_slice(&0o077u32.to_le_bytes());
        create_body.extend_from_slice(b"suid.bin\0");
        let r_cr = fs.execute_request(1, &make_fuse_req(FUSE_CREATE, 2, rw_ino, &create_body), 0).unwrap();
        assert_eq!(reply_error(&r_cr), 0);
        let ino = u64::from_le_bytes(r_cr[FUSE_OUT_HEADER_LEN..FUSE_OUT_HEADER_LEN + 8].try_into().unwrap());
        let fh = u64::from_le_bytes(
            r_cr[FUSE_OUT_HEADER_LEN + FUSE_ENTRY_OUT_LEN..FUSE_OUT_HEADER_LEN + FUSE_ENTRY_OUT_LEN + 8]
                .try_into()
                .unwrap(),
        );
        let host_mode = std::fs::metadata(rw_dir.join("suid.bin")).unwrap().permissions().mode() & 0o7777;
        assert_eq!(host_mode, 0o700, "SUID must be stripped and umask 0077 applied");

        // 2. O_APPEND must not break positioned pwrite offsets.
        let mut w1 = vec![0u8; 40];
        w1[0..8].copy_from_slice(&fh.to_le_bytes());
        w1[8..16].copy_from_slice(&0u64.to_le_bytes());
        w1[16..20].copy_from_slice(&4u32.to_le_bytes());
        w1.extend_from_slice(b"abcd");
        assert_eq!(reply_error(&fs.execute_request(1, &make_fuse_req(FUSE_WRITE, 3, ino, &w1), 0).unwrap()), 0);
        let mut w2 = vec![0u8; 40];
        w2[0..8].copy_from_slice(&fh.to_le_bytes());
        w2[8..16].copy_from_slice(&0u64.to_le_bytes());
        w2[16..20].copy_from_slice(&1u32.to_le_bytes());
        w2.extend_from_slice(b"Z");
        assert_eq!(reply_error(&fs.execute_request(1, &make_fuse_req(FUSE_WRITE, 4, ino, &w2), 0).unwrap()), 0);
        assert_eq!(std::fs::read(rw_dir.join("suid.bin")).unwrap(), b"Zbcd");

        // 3. SETATTR with exact Linux UAPI mode offset (68..72) strips SUID/SGID (06755 -> 0755)
        //    and FATTR_FH allows ftruncate even after mode becomes 0444.
        let mut sa = vec![0u8; 88];
        sa[0..4].copy_from_slice(&FATTR_MODE.to_le_bytes());
        sa[68..72].copy_from_slice(&0o6755u32.to_le_bytes());
        assert_eq!(reply_error(&fs.execute_request(1, &make_fuse_req(FUSE_SETATTR, 5, ino, &sa), 0).unwrap()), 0);
        let mode_after = std::fs::metadata(rw_dir.join("suid.bin")).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode_after, 0o755, "SETATTR must decode mode at offset 68 and strip SUID/SGID");

        let mut sa_ro = vec![0u8; 88];
        sa_ro[0..4].copy_from_slice(&FATTR_MODE.to_le_bytes());
        sa_ro[68..72].copy_from_slice(&0o444u32.to_le_bytes());
        assert_eq!(reply_error(&fs.execute_request(1, &make_fuse_req(FUSE_SETATTR, 6, ino, &sa_ro), 0).unwrap()), 0);

        let mut sa_trunc = vec![0u8; 88];
        sa_trunc[0..4].copy_from_slice(&(FATTR_SIZE | FATTR_FH).to_le_bytes());
        sa_trunc[8..16].copy_from_slice(&fh.to_le_bytes());
        sa_trunc[16..24].copy_from_slice(&2u64.to_le_bytes());
        assert_eq!(reply_error(&fs.execute_request(1, &make_fuse_req(FUSE_SETATTR, 7, ino, &sa_trunc), 0).unwrap()), 0);
        assert_eq!(std::fs::read(rw_dir.join("suid.bin")).unwrap(), b"Zb");

        // 4. RENAME2 with RENAME_WHITEOUT (4) is rejected with -EINVAL.
        let mut r2 = vec![0u8; 16];
        r2[0..8].copy_from_slice(&rw_ino.to_le_bytes());
        r2[8..12].copy_from_slice(&4u32.to_le_bytes()); // RENAME_WHITEOUT
        r2.extend_from_slice(b"suid.bin\0moved.bin\0");
        assert_eq!(
            reply_error(&fs.execute_request(1, &make_fuse_req(FUSE_RENAME2, 8, rw_ino, &r2), 0).unwrap()),
            -libc::EINVAL
        );

        // 5. FUSE_CREATE without O_EXCL on an existing 0755 file must preserve its mode.
        let existing_path = rw_dir.join("existing.sh");
        std::fs::write(&existing_path, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&existing_path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut create_exist = vec![0u8; 16];
        create_exist[0..4].copy_from_slice(&(GUEST_O_WRONLY | GUEST_O_CREAT).to_le_bytes());
        create_exist[4..8].copy_from_slice(&0o644u32.to_le_bytes());
        create_exist[8..12].copy_from_slice(&0o022u32.to_le_bytes());
        create_exist.extend_from_slice(b"existing.sh\0");
        assert_eq!(
            reply_error(&fs.execute_request(1, &make_fuse_req(FUSE_CREATE, 13, rw_ino, &create_exist), 0).unwrap()),
            0
        );
        let kept_mode = std::fs::metadata(&existing_path).unwrap().permissions().mode() & 0o7777;
        assert_eq!(kept_mode, 0o755, "CREATE without O_EXCL must not overwrite existing file mode");

        // 6. strip_suid_sgid_if_root strips pre-existing SUID/SGID bits on host writes when root.
        let suid_path = rw_dir.join("preexisting-suid");
        std::fs::write(&suid_path, b"abc").unwrap();
        // Set SUID bit if permitted on this filesystem/uid and confirm helper strips it.
        let suid_file = std::fs::OpenOptions::new().read(true).write(true).open(&suid_path).unwrap();
        if unsafe { libc::fchmod(suid_file.as_raw_fd(), 0o4755) } == 0 {
            let before = std::fs::metadata(&suid_path).unwrap().permissions().mode() & 0o7777;
            if before & (libc::S_ISUID as u32) != 0 {
                strip_suid_sgid_if_root(suid_file.as_raw_fd(), true).unwrap();
                let after = std::fs::metadata(&suid_path).unwrap().permissions().mode() & 0o7777;
                assert_eq!(after, 0o755, "host SUID bit must be cleared before root write");
            }
        }

        // 7. STATFS on O_PATH root returns real non-zero filesystem block counts.
        let r_sfs = fs.execute_request(1, &make_fuse_req(FUSE_STATFS, 9, rw_ino, &[]), 0).unwrap();
        assert_eq!(reply_error(&r_sfs), 0);
        let blocks = u64::from_le_bytes(r_sfs[FUSE_OUT_HEADER_LEN..FUSE_OUT_HEADER_LEN + 8].try_into().unwrap());
        assert!(blocks > 0, "STATFS must work on O_PATH fds via /proc/self/fd");

        // 6. Device reset preserves pinned root fd even if the host path is swapped.
        let replaced = tmp.join("rw-swapped");
        std::fs::create_dir_all(&replaced).unwrap();
        std::fs::write(replaced.join("swapped.txt"), b"nope").unwrap();
        let moved_orig = tmp.join("rw-orig");
        std::fs::rename(&rw_dir, &moved_orig).unwrap();
        std::fs::rename(&replaced, &rw_dir).unwrap();
        drop(fs.begin_reset(1));
        let r_m0 = fs.execute_request(1, &make_fuse_req(FUSE_LOOKUP, 10, FUSE_ROOT_ID, b"m0\0"), 1).unwrap();
        let m0_after = u64::from_le_bytes(r_m0[FUSE_OUT_HEADER_LEN..FUSE_OUT_HEADER_LEN + 8].try_into().unwrap());
        assert_eq!(
            reply_error(&fs.execute_request(1, &make_fuse_req(FUSE_LOOKUP, 11, m0_after, b"swapped.txt\0"), 1).unwrap()),
            -libc::ENOENT,
            "reset must reuse pinned root fd, never re-resolve swapped host path"
        );
        assert_eq!(
            reply_error(&fs.execute_request(1, &make_fuse_req(FUSE_LOOKUP, 12, m0_after, b"suid.bin\0"), 1).unwrap()),
            0
        );

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn kvm_virtio_fs_readdirplus_does_not_leak_lookups_or_drop_entries_at_inode_cap() {
        let tmp = std::env::temp_dir().join(format!("kiri-kvm-fs-rdp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let dir = tmp.join("d");
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..8 {
            std::fs::write(dir.join(format!("file-{i}.txt")), b"x").unwrap();
        }

        // Tiny max_inodes (4) proves READDIRPLUS never hides entries past the cap,
        // and tight reply buffer proves overflowing entries don't leak lookup_count.
        let fs = KvmVirtioFs::with_options(
            Share {
                tag: "kiri-mac".to_owned(),
                dirs: vec![ShareDir { name: "m0".to_owned(), dir: dir.clone(), read_only: false }],
            },
            false,
            4,
        );
        let r_root = fs.execute_request(1, &make_fuse_req(FUSE_LOOKUP, 1, FUSE_ROOT_ID, b"m0\0"), 0).unwrap();
        let d_ino = u64::from_le_bytes(r_root[FUSE_OUT_HEADER_LEN..FUSE_OUT_HEADER_LEN + 8].try_into().unwrap());
        let r_od = fs.execute_request(1, &make_fuse_req(FUSE_OPENDIR, 2, d_ino, &[]), 0).unwrap();
        let dfh = u64::from_le_bytes(r_od[FUSE_OUT_HEADER_LEN..FUSE_OUT_HEADER_LEN + 8].try_into().unwrap());

        let mut offset = 0u64;
        let mut seen_names = Vec::new();
        let mut returned_inodes: HashMap<u64, u64> = HashMap::new();
        loop {
            let mut body = vec![0u8; 20];
            body[0..8].copy_from_slice(&dfh.to_le_bytes());
            body[8..16].copy_from_slice(&offset.to_le_bytes());
            // Small buffer (380 B) forces frequent truncation boundaries (~2 entries per reply).
            body[16..20].copy_from_slice(&380u32.to_le_bytes());
            let r = fs.execute_request(1, &make_fuse_req(FUSE_READDIRPLUS, 3 + offset, d_ino, &body), 0).unwrap();
            assert_eq!(reply_error(&r), 0);
            let payload = &r[FUSE_OUT_HEADER_LEN..];
            if payload.is_empty() {
                break;
            }
            let mut pos = 0usize;
            while pos < payload.len() {
                let entry_ino = u64::from_le_bytes(payload[pos..pos + 8].try_into().unwrap());
                let d_off = u64::from_le_bytes(payload[pos + FUSE_ENTRY_OUT_LEN + 8..pos + FUSE_ENTRY_OUT_LEN + 16].try_into().unwrap());
                let namelen = u32::from_le_bytes(payload[pos + FUSE_ENTRY_OUT_LEN + 16..pos + FUSE_ENTRY_OUT_LEN + 20].try_into().unwrap()) as usize;
                let name = payload[pos + FUSE_ENTRY_OUT_LEN + 24..pos + FUSE_ENTRY_OUT_LEN + 24 + namelen].to_vec();
                if entry_ino != 0 {
                    *returned_inodes.entry(entry_ino).or_insert(0) += 1;
                }
                seen_names.push(String::from_utf8(name).unwrap());
                offset = d_off;
                pos = align8(pos + FUSE_ENTRY_OUT_LEN + 24 + namelen);
            }
        }
        // Every single file (plus "." and "..") must be returned without dropping any at max_inodes.
        assert_eq!(seen_names.len(), 10, "expected . + .. + 8 files, got {seen_names:?}");
        for i in 0..8 {
            assert!(seen_names.contains(&format!("file-{i}.txt")), "missing file-{i}.txt");
        }
        // Forgetting every returned inode must leave only the share root inode pinned (no leaks).
        for (ino, count) in returned_inodes {
            let mut fbody = [0u8; 8];
            fbody.copy_from_slice(&count.to_le_bytes());
            assert!(fs.execute_request(1, &make_fuse_req(FUSE_FORGET, 99, ino, &fbody), 0).is_none());
        }
        let st = fs.state.read().unwrap();
        assert_eq!(st.inodes.len(), 1, "only share root inode should remain after forgetting returned entries");

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
