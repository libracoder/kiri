//! Flattened read-only EROFS v1 base-image builder and LRU cache for `kiri box`.
//!
//! Instead of streaming and untarring every base image layer into guest tmpfs
//! on every cold sandbox boot, `kiri box` flattens an image's OCI layers once
//! on the host into an immutable, content-addressed uncompressed EROFS v1 file
//! (`<state_dir>/sandbox-erofs/<key>.erofs`) and attaches it read-only over
//! `virtio-blk` (`/dev/vda`). Inside the guest, `kiri-init` mounts `/dev/vda`
//! read-only at `/var/lib/kiri/layers/<key>`, where `overlayfs` stacks a fresh
//! tmpfs upperdir (and any snapshot/fork delta layers) on top in O(1) time with
//! zero tmpfs RAM copy for base image files.
//!
//! On-disk format follows Linux 6.18 `fs/erofs/erofs_fs.h`:
//! - 4096-byte blocks (`blkszbits = 12`), superblock at byte offset 1024.
//! - 64-byte extended inodes (`EROFS_INODE_LAYOUT_EXTENDED`) at 32-byte slots
//!   starting at `meta_blkaddr = 1`, with the root directory placed at `nid = 0`.
//! - `EROFS_INODE_FLAT_INLINE` for tails (`size % 4096 > 0`) that fit inside
//!   one 4096-byte metadata block alongside the inode and inline xattrs, and
//!   `EROFS_INODE_FLAT_PLAIN` otherwise.
//! - Lexicographically sorted 12-byte `erofs_dirent` blocks with `.` and `..`.
//! - Inline xattrs for `user.*`, `security.*`, and POSIX ACLs (`trusted.*`
//!   stripped to match `kiri-init/src/linux/layers.rs`).

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use kiri_proto::{LayerFormat, UnpackMeter};
use sha2::{Digest, Sha256};

const EROFS_SUPER_OFFSET: usize = 1024;
const EROFS_SUPER_MAGIC: u32 = 0xE0F5_E1E2;
const BLOCK_SIZE: usize = 4096;
const BLKSZBITS: u8 = 12;
const ISLOT_SIZE: usize = 32;
const EXT_INODE_SIZE: usize = 64;
const DIRENT_SIZE: usize = 12;
const XATTR_IBODY_HDR_SIZE: usize = 12;
const EROFS_NAME_MAX: usize = 255;

const EROFS_INODE_LAYOUT_EXTENDED: u16 = 1;
const EROFS_INODE_FLAT_PLAIN: u16 = 0;
const EROFS_INODE_FLAT_INLINE: u16 = 2;

const EROFS_FT_REG_FILE: u8 = 1;
const EROFS_FT_DIR: u8 = 2;
const EROFS_FT_CHRDEV: u8 = 3;
const EROFS_FT_BLKDEV: u8 = 4;
const EROFS_FT_FIFO: u8 = 5;
const EROFS_FT_SOCK: u8 = 6;
const EROFS_FT_SYMLINK: u8 = 7;

const EROFS_XATTR_INDEX_USER: u8 = 1;
const EROFS_XATTR_INDEX_POSIX_ACL_ACCESS: u8 = 2;
const EROFS_XATTR_INDEX_POSIX_ACL_DEFAULT: u8 = 3;
const EROFS_XATTR_INDEX_SECURITY: u8 = 6;

const S_IFMT: u16 = 0o170000;
const S_IFIFO: u16 = 0o010000;
const S_IFCHR: u16 = 0o020000;
const S_IFDIR: u16 = 0o040000;
const S_IFBLK: u16 = 0o060000;
const S_IFREG: u16 = 0o100000;
const S_IFLNK: u16 = 0o120000;

const FORMAT_VERSION: &str = "kiri-erofs-v1";
const MAX_LAYER_ENTRIES: usize = 500_000;
const MAX_TOTAL_NODES: usize = 1_000_000;
const MAX_LAYER_WHITEOUTS: usize = 100_000;
const MAX_PATH_DEPTH: usize = 256;
const MAX_PATH_BYTES: usize = 4096;
const MAX_SYMLINK_LEN: usize = 4096;
const MAX_SYMLINK_DEPTH: usize = 40;
const MAX_INODE_XATTR_BYTES: usize = 256 * 1024;
const MAX_IMAGE_METADATA_BYTES: usize = 64 * 1024 * 1024;
const MAX_CACHE_BYTES: u64 = 4 << 30; // 4 GiB
const MAX_CACHE_IMAGES: usize = 32;
const STALE_TMP_AGE: Duration = Duration::from_secs(600);

/// Distinguishes fatal image integrity/security errors (which must fail closed)
/// from builder limitations or transient cache errors (where `serve.rs` can
/// safely log and fall back to ephemeral layer streaming).
#[derive(Debug)]
pub enum ErofsError {
    Integrity(io::Error),
    Fallback(io::Error),
}

/// Shared lease on a cached read-only EROFS image. Holding this across
/// `Guest::boot()` prevents concurrent LRU eviction from unlinking `path`
/// before the hypervisor opens it.
pub struct ErofsLease {
    pub hex: String,
    pub path: PathBuf,
    _lock: File,
}

/// True unless `KIRI_BOX_EROFS=0` or `false` disables read-only EROFS base
/// images (for A/B benchmarking or debugging).
pub fn enabled() -> bool {
    match std::env::var("KIRI_BOX_EROFS").ok().as_deref().map(str::trim) {
        Some(v) if v == "0" || v.eq_ignore_ascii_case("false") => false,
        _ => true,
    }
}

pub fn cache_dir() -> io::Result<PathBuf> {
    let p = crate::daemon::state_dir()?.join("sandbox-erofs");
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&p)?;
    Ok(p)
}

/// Computes the deterministic 64-lowercase-hex cache key for an ordered layer
/// stack's `diff_id`s.
pub fn cache_key_for_diff_ids(diff_ids: &[&str]) -> String {
    let mut h = Sha256::new();
    h.update(FORMAT_VERSION.as_bytes());
    h.update(b"\0");
    for id in diff_ids {
        h.update(id.as_bytes());
        h.update(b"\0");
    }
    hex_lower(&h.finalize())
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0xf) as usize] as char);
    }
    out
}

fn hex_to_uuid(hex: &str) -> [u8; 16] {
    let mut out = [0u8; 16];
    let bytes = hex.as_bytes();
    for i in 0..16 {
        let hi = from_hex(bytes.get(i * 2).copied().unwrap_or(b'0'));
        let lo = from_hex(bytes.get(i * 2 + 1).copied().unwrap_or(b'0'));
        out[i] = (hi << 4) | lo;
    }
    out
}

fn from_hex(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        b'A'..=b'F' => b - b'A' + 10,
        _ => 0,
    }
}

fn verify_lock_inode(file: &File, lock_path: &Path) -> bool {
    let Ok(fd_meta) = file.metadata() else { return false };
    let Ok(path_meta) = fs::metadata(lock_path) else { return false };
    fd_meta.dev() == path_meta.dev() && fd_meta.ino() == path_meta.ino()
}

/// Opens and locks `<cache_dir>/<key>.lock` while verifying that the locked
/// descriptor still refers to the live directory entry inode (closing the
/// classic `unlink` + `flock` dual-inode race).
fn lock_key_stable(cache_dir: &Path, key: &str, exclusive: bool) -> io::Result<File> {
    let lock_path = cache_dir.join(format!("{key}.lock"));
    let op = if exclusive { libc::LOCK_EX } else { libc::LOCK_SH };
    loop {
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(&lock_path)?;
        // SAFETY: blocking advisory flock on an owned descriptor.
        if unsafe { libc::flock(file.as_raw_fd(), op) } != 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        if verify_lock_inode(&file, &lock_path) {
            return Ok(file);
        }
    }
}

/// Converts a held `LOCK_EX` on `<key>.lock` to a verified `LOCK_SH` lease on
/// the live inode. Because `LOCK_EX -> LOCK_SH` is non-atomic on Unix, this
/// retries `EINTR`, checks that `<key>.lock` still matches the fd's `(dev, ino)`
/// and that `<key>.erofs` is still valid, and falls back to re-acquiring a
/// fresh shared lease on the live inode if an evictor intervened during the
/// downgrade window. Returns `Ok(None)` if the image vanished and must be rebuilt.
fn downgrade_to_shared_verified(
    cache_dir: &Path,
    key: &str,
    lock_file: File,
) -> io::Result<Option<File>> {
    let lock_path = cache_dir.join(format!("{key}.lock"));
    let erofs_path = cache_dir.join(format!("{key}.erofs"));
    loop {
        // SAFETY: valid owned fd.
        if unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_SH) } == 0 {
            break;
        }
        let e = io::Error::last_os_error();
        if e.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(e);
    }
    if verify_lock_inode(&lock_file, &lock_path) && is_valid_erofs_file(&erofs_path, key) {
        return Ok(Some(lock_file));
    }
    // Lock inode changed or image was evicted during the downgrade window;
    // drop the stale descriptor and acquire a fresh shared lease on the live inode.
    drop(lock_file);
    let shared = lock_key_stable(cache_dir, key, false)?;
    if is_valid_erofs_file(&erofs_path, key) {
        return Ok(Some(shared));
    }
    Ok(None)
}

/// Pre-warms the EROFS cache before `start_cold` spawns `serve` so large
/// first-time images finish flattening before the 60 s startup timeout starts.
/// Fails closed on integrity errors; logs and ignores fallback errors so
/// `serve` can fall back cleanly to layer streaming.
pub fn prewarm_image_erofs(store: &kiri_image::Store, image: &kiri_image::Image) -> io::Result<()> {
    if !enabled() || image.layers.is_empty() {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    if !crate::guest::linux_box_will_use_kvm().unwrap_or(false) {
        return Ok(());
    }
    match ensure_image_erofs(store, image) {
        Ok(_) => Ok(()),
        Err(ErofsError::Integrity(e)) => Err(e),
        Err(ErofsError::Fallback(e)) => {
            eprintln!("kiri box: EROFS cache unavailable ({e}); will stream layers instead");
            Ok(())
        }
    }
}

/// Returns a leased `(erofs_hex, erofs_path)` for `image`, building and caching
/// a flattened uncompressed EROFS v1 image on cache miss. Returns `Ok(None)`
/// for empty (`FROM scratch`) images with zero layers.
pub fn ensure_image_erofs(
    store: &kiri_image::Store,
    image: &kiri_image::Image,
) -> Result<Option<ErofsLease>, ErofsError> {
    if image.layers.is_empty() {
        return Ok(None);
    }
    let dir = cache_dir().map_err(ErofsError::Fallback)?;
    ensure_image_erofs_in(&dir, store, image, MAX_CACHE_BYTES, MAX_CACHE_IMAGES).map(Some)
}

fn ensure_image_erofs_in(
    cache_dir: &Path,
    store: &kiri_image::Store,
    image: &kiri_image::Image,
    max_cache_bytes: u64,
    max_cache_images: usize,
) -> Result<ErofsLease, ErofsError> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(cache_dir)
        .map_err(ErofsError::Fallback)?;
    let _held = store.hold_image(image);
    let checked_diff_ids = store.checked_diff_ids(image).map_err(ErofsError::Integrity)?;
    let diff_id_refs: Vec<&str> = checked_diff_ids.iter().map(String::as_str).collect();
    let key = cache_key_for_diff_ids(&diff_id_refs);
    let path = cache_dir.join(format!("{key}.erofs"));

    for _attempt in 0..3 {
        // Fast path: acquire shared lease first so concurrent LRU eviction cannot
        // unlink `path` before our caller opens it.
        let shared_lock = lock_key_stable(cache_dir, &key, false).map_err(ErofsError::Fallback)?;
        if is_valid_erofs_file(&path, &key) {
            touch_mtime(&path);
            return Ok(ErofsLease { hex: key, path, _lock: shared_lock });
        }
        drop(shared_lock);

        // Cache miss or invalid entry: acquire exclusive per-key build lock.
        let lock_file = lock_key_stable(cache_dir, &key, true).map_err(ErofsError::Fallback)?;
        if is_valid_erofs_file(&path, &key) {
            if let Some(shared) =
                downgrade_to_shared_verified(cache_dir, &key, lock_file).map_err(ErofsError::Fallback)?
            {
                touch_mtime(&path);
                return Ok(ErofsLease { hex: key, path, _lock: shared });
            }
            // Image vanished during downgrade; loop back and re-acquire LOCK_EX cleanly.
            continue;
        }

        let mut layer_inputs = Vec::with_capacity(image.layers.len());
        for (layer, want) in image.layers.iter().zip(&checked_diff_ids) {
            let blob = store.verified_blob_path(&layer.digest).map_err(ErofsError::Integrity)?;
            layer_inputs.push((blob, Some(want.as_str())));
        }

        let nonce = fresh_nonce();
        let tmp_erofs = cache_dir.join(format!(".tmp-{key}-{}-{nonce:016x}.erofs", std::process::id()));
        let tmp_data = cache_dir.join(format!(".tmp-{key}-{}-{nonce:016x}.data", std::process::id()));
        let build_res = (|| -> Result<(), ErofsError> {
            build_erofs_from_layers(&layer_inputs, &key, &tmp_data, &tmp_erofs)?;
            fs::rename(&tmp_erofs, &path).map_err(ErofsError::Fallback)?;
            if let Ok(d) = File::open(cache_dir) {
                let _ = d.sync_all();
            }
            Ok(())
        })();
        let _ = fs::remove_file(&tmp_data);
        if build_res.is_err() {
            let _ = fs::remove_file(&tmp_erofs);
        }
        build_res?;

        // Evict stale entries while still holding LOCK_EX on `key` (evict_lru skips
        // `key` and only uses LOCK_NB on other keys, so it cannot deadlock), then
        // downgrade to a verified shared lease so concurrent sandboxes can attach.
        evict_lru(cache_dir, &key, max_cache_bytes, max_cache_images);
        if let Some(shared) =
            downgrade_to_shared_verified(cache_dir, &key, lock_file).map_err(ErofsError::Fallback)?
        {
            return Ok(ErofsLease { hex: key, path, _lock: shared });
        }
    }

    Err(ErofsError::Fallback(io::Error::new(
        io::ErrorKind::NotFound,
        "cached EROFS image vanished repeatedly during lease downgrade",
    )))
}

fn fresh_nonce() -> u64 {
    let mut b = [0u8; 8];
    if let Ok(mut f) = File::open("/dev/urandom")
        && f.read_exact(&mut b).is_ok()
    {
        return u64::from_ne_bytes(b);
    }
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0)
}

/// Validates that `path` is a complete, non-truncated EROFS v1 image matching
/// `key`: checks block alignment, magic, `blkszbits == 12`, `root_nid == 0`,
/// `inos > 0`, `meta_blkaddr == 1 < blocks_lo`, exact `blocks_lo * 4096 == len`,
/// and matching superblock `uuid`.
fn is_valid_erofs_file(path: &Path, key: &str) -> bool {
    let Ok(mut f) = File::open(path) else { return false };
    let Ok(meta) = f.metadata() else { return false };
    let file_len = meta.len();
    if !meta.is_file() || file_len < (2 * BLOCK_SIZE) as u64 || file_len % BLOCK_SIZE as u64 != 0 {
        return false;
    }
    if f.seek(SeekFrom::Start(EROFS_SUPER_OFFSET as u64)).is_err() {
        return false;
    }
    let mut sb = [0u8; 128];
    if f.read_exact(&mut sb).is_err() {
        return false;
    }
    let magic = u32::from_le_bytes(sb[0..4].try_into().unwrap());
    let blkszbits = sb[12];
    let sb_extslots = sb[13];
    let root_nid = u16::from_le_bytes(sb[14..16].try_into().unwrap());
    let inos = u64::from_le_bytes(sb[16..24].try_into().unwrap());
    let blocks_lo = u32::from_le_bytes(sb[36..40].try_into().unwrap());
    let meta_blkaddr = u32::from_le_bytes(sb[40..44].try_into().unwrap());
    let expected_uuid = hex_to_uuid(key);
    let expected_bytes = u64::from(blocks_lo).saturating_mul(BLOCK_SIZE as u64);

    magic == EROFS_SUPER_MAGIC
        && blkszbits == BLKSZBITS
        && sb_extslots == 0
        && root_nid == 0
        && inos > 0
        && meta_blkaddr == 1
        && blocks_lo > meta_blkaddr
        && expected_bytes == file_len
        && sb[48..64] == expected_uuid
}

/// Updates `path`'s mtime for LRU tracking without opening the immutable file
/// for writing.
fn touch_mtime(path: &Path) {
    let Ok(cpath) = CString::new(path.as_os_str().as_bytes()) else { return };
    let times = [
        libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_OMIT },
        libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_NOW },
    ];
    // SAFETY: valid NUL-terminated path and two-element timespec array.
    let _ = unsafe { libc::utimensat(libc::AT_FDCWD, cpath.as_ptr(), times.as_ptr(), libc::AT_SYMLINK_NOFOLLOW) };
}

fn tmp_key_from_name(name: &str) -> Option<&str> {
    let rest = name.strip_prefix(".tmp-")?;
    let key = rest.split('-').next()?;
    (!key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric())).then_some(key)
}

fn try_sweep_tmp_file(cache_dir: &Path, keep_key: &str, name_str: &str, path: &Path) {
    if let Some(tmp_key) = tmp_key_from_name(name_str) {
        if tmp_key == keep_key {
            return;
        }
        // Every active build holds LOCK_EX on `<tmp_key>.lock` for the entire
        // lifetime of its `.tmp-<tmp_key>-*` staging files. Probing with
        // LOCK_EX | LOCK_NB guarantees we never delete a live staging file
        // (even in the same PID or a slow build > 10 min) while immediately
        // reaping orphans left by crashed processes regardless of PID reuse.
        let lock_path = cache_dir.join(format!("{tmp_key}.lock"));
        let Ok(lf) = OpenOptions::new().create(true).read(true).write(true).mode(0o600).open(&lock_path) else {
            return;
        };
        // SAFETY: non-blocking exclusive probe flock on an owned fd.
        if unsafe { libc::flock(lf.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return;
        }
        if !verify_lock_inode(&lf, &lock_path) {
            return;
        }
        let _ = fs::remove_file(path);
        if !cache_dir.join(format!("{tmp_key}.erofs")).exists() {
            let _ = fs::remove_file(&lock_path);
        }
        return;
    }
    // Fallback for unrecognized `.tmp-*` filenames: only remove when old.
    if let Ok(meta) = fs::metadata(path)
        && let Ok(mtime) = meta.modified()
        && SystemTime::now().duration_since(mtime).is_ok_and(|age| age >= STALE_TMP_AGE)
    {
        let _ = fs::remove_file(path);
    }
}

fn evict_lru(cache_dir: &Path, keep_key: &str, max_bytes: u64, max_images: usize) {
    let Ok(rd) = fs::read_dir(cache_dir) else { return };
    let keep_name = format!("{keep_key}.erofs");
    let mut items: Vec<(PathBuf, String, u64, SystemTime)> = Vec::new();
    let mut total_bytes = 0u64;
    for entry in rd.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else { continue };
        let path = entry.path();
        if name_str.starts_with(".tmp-") {
            try_sweep_tmp_file(cache_dir, keep_key, name_str, &path);
            continue;
        }
        if let Some(stem) = name_str.strip_suffix(".erofs")
            && let Ok(meta) = entry.metadata()
        {
            let sz = meta.len();
            total_bytes = total_bytes.saturating_add(sz);
            let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            if name_str != keep_name {
                items.push((path, stem.to_owned(), sz, mtime));
            }
        }
    }
    let mut count = items.len() + usize::from(cache_dir.join(&keep_name).is_file());
    if total_bytes <= max_bytes && count <= max_images {
        return;
    }
    // Oldest mtime first.
    items.sort_by_key(|(_, _, _, mtime)| *mtime);
    for (path, stem, sz, _) in items {
        if total_bytes <= max_bytes && count <= max_images {
            break;
        }
        // Always lock `<stem>.lock` (creating if missing) with non-blocking
        // LOCK_EX and verify inode identity so active readers (LOCK_SH) and
        // builders (LOCK_EX) can never have their backing image unlinked.
        let lock_path = cache_dir.join(format!("{stem}.lock"));
        let Ok(lf) = OpenOptions::new().create(true).read(true).write(true).mode(0o600).open(&lock_path) else {
            continue;
        };
        // SAFETY: non-blocking exclusive probe flock on an owned fd.
        if unsafe { libc::flock(lf.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            continue;
        }
        if !verify_lock_inode(&lf, &lock_path) {
            continue;
        }
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(&lock_path);
        total_bytes = total_bytes.saturating_sub(sz);
        count = count.saturating_sub(1);
    }
}

// ---------------------------------------------------------------------------
// In-memory VFS tree built per-layer and merged in exact OCI overlayfs order
// ---------------------------------------------------------------------------

type NodeId = usize;

#[derive(Debug, Clone)]
enum NodeKind {
    Dir {
        /// Sorted child map: filename bytes -> child `NodeId`.
        children: BTreeMap<Vec<u8>, NodeId>,
    },
    Reg {
        /// Byte offset and length inside the temporary spooled data file.
        data_offset: u64,
        size: u64,
    },
    Symlink {
        target: Vec<u8>,
    },
    Special {
        rdev: u32,
    },
}

#[derive(Debug, Clone)]
struct Node {
    mode: u16,
    uid: u32,
    gid: u32,
    mtime: i64,
    mtime_nsec: u32,
    /// True if an explicit tar header populated this directory's metadata
    /// (false for implicitly auto-created intermediate parent directories).
    explicit_meta: bool,
    /// `(erofs_xattr_index, name_suffix)` -> value, sorted & deduplicated.
    xattrs: BTreeMap<(u8, Vec<u8>), Vec<u8>>,
    kind: NodeKind,
}

impl Node {
    fn new_dir(mode: u16, uid: u32, gid: u32, mtime: i64, mtime_nsec: u32, explicit_meta: bool) -> Self {
        Self {
            mode: S_IFDIR | (mode & 0o7777),
            uid,
            gid,
            mtime,
            mtime_nsec,
            explicit_meta,
            xattrs: BTreeMap::new(),
            kind: NodeKind::Dir { children: BTreeMap::new() },
        }
    }

    fn xattr_mem_bytes(xattrs: &BTreeMap<(u8, Vec<u8>), Vec<u8>>) -> usize {
        // Account for per-entry BTreeMap + Vec heap overhead (~128 B) as well
        // as key/value payload bytes so many tiny xattrs cannot bypass the
        // 64 MiB metadata budget.
        xattrs
            .iter()
            .fold(0usize, |acc, ((_, k), v)| {
                acc.saturating_add(128).saturating_add(k.len()).saturating_add(v.len())
            })
    }

    fn metadata_bytes(&self) -> usize {
        let sym = match &self.kind {
            NodeKind::Symlink { target } => target.len(),
            _ => 0,
        };
        Self::xattr_mem_bytes(&self.xattrs).saturating_add(sym)
    }

    fn file_type(&self) -> u8 {
        match self.mode & S_IFMT {
            S_IFREG => EROFS_FT_REG_FILE,
            S_IFDIR => EROFS_FT_DIR,
            S_IFCHR => EROFS_FT_CHRDEV,
            S_IFBLK => EROFS_FT_BLKDEV,
            S_IFIFO => EROFS_FT_FIFO,
            S_IFLNK => EROFS_FT_SYMLINK,
            _ => EROFS_FT_SOCK,
        }
    }
}

struct VfsTree {
    nodes: Vec<Node>,
    node_limit: usize,
    metadata_bytes: usize,
}

impl VfsTree {
    fn new(node_limit: usize) -> Self {
        Self {
            nodes: vec![Node::new_dir(0o755, 0, 0, 0, 0, false)],
            node_limit,
            metadata_bytes: 0,
        }
    }

    fn account_metadata(&mut self, add: usize) -> Result<(), ErofsError> {
        let next = self.metadata_bytes.saturating_add(add);
        if next > MAX_IMAGE_METADATA_BYTES {
            return Err(ErofsError::Fallback(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("image metadata exceeds {MAX_IMAGE_METADATA_BYTES} byte budget"),
            )));
        }
        self.metadata_bytes = next;
        Ok(())
    }

    fn alloc(&mut self, node: Node) -> Result<NodeId, ErofsError> {
        if self.nodes.len() >= self.node_limit {
            return Err(ErofsError::Fallback(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("layer exceeds {} VFS nodes", self.node_limit),
            )));
        }
        self.account_metadata(node.metadata_bytes())?;
        let id = self.nodes.len();
        self.nodes.push(node);
        Ok(id)
    }

    fn update_dir_meta(
        &mut self,
        dir_id: NodeId,
        mode: u16,
        uid: u32,
        gid: u32,
        mtime: i64,
        mtime_nsec: u32,
        xattrs: BTreeMap<(u8, Vec<u8>), Vec<u8>>,
    ) -> Result<(), ErofsError> {
        let old_bytes = Node::xattr_mem_bytes(&self.nodes[dir_id].xattrs);
        let new_bytes = Node::xattr_mem_bytes(&xattrs);
        if new_bytes > old_bytes {
            self.account_metadata(new_bytes - old_bytes)?;
        } else {
            self.metadata_bytes = self.metadata_bytes.saturating_sub(old_bytes - new_bytes);
        }
        let dir = &mut self.nodes[dir_id];
        dir.mode = S_IFDIR | (mode & 0o7777);
        dir.uid = uid;
        dir.gid = gid;
        dir.mtime = mtime;
        dir.mtime_nsec = mtime_nsec;
        dir.xattrs = xattrs;
        dir.explicit_meta = true;
        Ok(())
    }

    /// Resolves parent directory components strictly inside THIS single layer
    /// in O(D) time using a live `(NodeId, name)` cursor stack, following
    /// symlinks created earlier in the same layer (confined to root with a loop
    /// limit matching Linux `MAXSYMLINKS` = 40), and auto-creating missing
    /// directories. Returns `(resolved_dir_id, resolved_components, followed_symlink)`.
    fn resolve_parents_in_layer(
        &mut self,
        parents: &[Vec<u8>],
    ) -> Result<(NodeId, Vec<Vec<u8>>, bool), ErofsError> {
        let mut dir_stack: Vec<(NodeId, Vec<u8>)> = Vec::with_capacity(parents.len());
        let mut resolved_bytes = 0usize;
        let mut queue: std::collections::VecDeque<Vec<u8>> = parents.iter().cloned().collect();
        let mut symlinks_followed = 0usize;
        let mut followed_symlink = false;

        while let Some(comp) = queue.pop_front() {
            if comp.is_empty() || comp == b"." {
                continue;
            }
            if comp == b".." {
                if let Some((_, popped)) = dir_stack.pop() {
                    resolved_bytes = resolved_bytes.saturating_sub(popped.len() + 1);
                }
                continue;
            }
            let cur_id = dir_stack.last().map_or(0, |(id, _)| *id);
            let existing = match &self.nodes[cur_id].kind {
                NodeKind::Dir { children } => children.get(&comp).copied(),
                _ => unreachable!("dir_stack entries are always Dir"),
            };
            if let Some(cid) = existing
                && let NodeKind::Symlink { target } = &self.nodes[cid].kind
            {
                followed_symlink = true;
                symlinks_followed += 1;
                if symlinks_followed > MAX_SYMLINK_DEPTH {
                    return Err(ErofsError::Fallback(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "symlink loop while resolving layer path",
                    )));
                }
                let target = target.clone();
                if target.starts_with(b"/") {
                    dir_stack.clear();
                    resolved_bytes = 0;
                }
                let mut parts: Vec<Vec<u8>> = target
                    .split(|&b| b == b'/')
                    .filter(|p| !p.is_empty())
                    .map(|p| p.to_vec())
                    .collect();
                if queue.len().saturating_add(parts.len()) > MAX_PATH_DEPTH * 2 {
                    return Err(ErofsError::Fallback(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "resolved symlink path exceeds depth limit",
                    )));
                }
                for p in parts.drain(..).rev() {
                    if p.len() > EROFS_NAME_MAX {
                        return Err(ErofsError::Fallback(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "symlink target component exceeds EROFS_NAME_MAX",
                        )));
                    }
                    queue.push_front(p);
                }
                continue;
            }

            let next_depth = dir_stack.len() + 1;
            let next_bytes = resolved_bytes.saturating_add(comp.len() + 1);
            if next_depth > MAX_PATH_DEPTH || next_bytes > MAX_PATH_BYTES {
                return Err(ErofsError::Fallback(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "resolved layer path exceeds depth or PATH_MAX limit",
                )));
            }
            let next_id = match existing {
                Some(id) if matches!(self.nodes[id].kind, NodeKind::Dir { .. }) => id,
                _ => {
                    let id = self.alloc(Node::new_dir(0o755, 0, 0, 0, 0, false))?;
                    if let NodeKind::Dir { children } = &mut self.nodes[cur_id].kind {
                        children.insert(comp.clone(), id);
                    }
                    id
                }
            };
            resolved_bytes = next_bytes;
            dir_stack.push((next_id, comp));
        }

        let dir_id = dir_stack.last().map_or(0, |(id, _)| *id);
        let comps = dir_stack.into_iter().map(|(_, name)| name).collect();
        Ok((dir_id, comps, followed_symlink))
    }

    /// Resolves a full path inside THIS layer (following symlinks on parent
    /// components, NOT on the final component, matching `linkat(..., 0)`).
    fn lookup_in_layer(&mut self, comps: &[Vec<u8>]) -> Result<Option<NodeId>, ErofsError> {
        let Some((name, parents)) = comps.split_last() else {
            return Ok(Some(0));
        };
        let (parent_id, resolved_parents, _) = self.resolve_parents_in_layer(parents)?;
        check_resolved_path(&resolved_parents, name)?;
        let NodeKind::Dir { children } = &self.nodes[parent_id].kind else { return Ok(None) };
        Ok(children.get(name).copied())
    }

    fn find_dir_path(&self, parents: &[Vec<u8>]) -> Option<NodeId> {
        let mut cur = 0usize;
        for comp in parents {
            let NodeKind::Dir { children } = &self.nodes[cur].kind else { return None };
            let &id = children.get(comp)?;
            if !matches!(self.nodes[id].kind, NodeKind::Dir { .. }) {
                return None;
            }
            cur = id;
        }
        Some(cur)
    }

    #[cfg(test)]
    fn lookup(&self, comps: &[Vec<u8>]) -> Option<NodeId> {
        let mut cur = 0usize;
        for comp in comps {
            let NodeKind::Dir { children } = &self.nodes[cur].kind else { return None };
            let &id = children.get(comp)?;
            cur = id;
        }
        Some(cur)
    }

    /// Applies OCI `.wh.<name>` removal against lower layers (`base`).
    fn apply_whiteout(&mut self, parents: &[Vec<u8>], target: &[u8]) {
        if let Some(dir_id) = self.find_dir_path(parents)
            && let NodeKind::Dir { children } = &mut self.nodes[dir_id].kind
        {
            children.remove(target);
        }
    }

    /// Applies OCI `.wh..wh..opq` against lower layers (`base`), clearing all
    /// existing lower-layer children of `parents`.
    fn apply_opaque(&mut self, parents: &[Vec<u8>]) {
        if let Some(dir_id) = self.find_dir_path(parents)
            && let NodeKind::Dir { children } = &mut self.nodes[dir_id].kind
        {
            children.clear();
        }
    }

    /// Iteratively merges a single unpacked `layer` tree on top of `self`
    /// (base), matching Linux overlayfs semantics without host call-stack
    /// recursion: directories merge, non-directory entries replace whatever
    /// existed below, and hardlinks sharing a `NodeId` inside `layer` continue
    /// sharing one `NodeId` in `self`.
    fn merge_layer(&mut self, layer: &VfsTree) -> Result<(), ErofsError> {
        let mut remap: HashMap<NodeId, NodeId> = HashMap::new();
        remap.insert(0, 0);
        // Copy explicit root metadata if the layer provided a `.` / `/` header.
        let lroot = &layer.nodes[0];
        if lroot.explicit_meta {
            self.update_dir_meta(
                0,
                lroot.mode,
                lroot.uid,
                lroot.gid,
                lroot.mtime,
                lroot.mtime_nsec,
                lroot.xattrs.clone(),
            )?;
        }

        let mut work: Vec<(NodeId, NodeId)> = vec![(0, 0)];
        while let Some((base_dir, layer_dir)) = work.pop() {
            let NodeKind::Dir { children: layer_children } = &layer.nodes[layer_dir].kind else {
                continue;
            };
            for (name, &lchild_id) in layer_children {
                let lchild = &layer.nodes[lchild_id];
                match &lchild.kind {
                    NodeKind::Dir { .. } => {
                        let existing_base_dir = match &self.nodes[base_dir].kind {
                            NodeKind::Dir { children } => children.get(name).copied().filter(|&bid| {
                                matches!(self.nodes[bid].kind, NodeKind::Dir { .. })
                            }),
                            _ => None,
                        };
                        let bchild_id = match existing_base_dir {
                            Some(bid) => {
                                if lchild.explicit_meta {
                                    self.update_dir_meta(
                                        bid,
                                        lchild.mode,
                                        lchild.uid,
                                        lchild.gid,
                                        lchild.mtime,
                                        lchild.mtime_nsec,
                                        lchild.xattrs.clone(),
                                    )?;
                                }
                                bid
                            }
                            None => {
                                let mut fresh = Node::new_dir(
                                    lchild.mode,
                                    lchild.uid,
                                    lchild.gid,
                                    lchild.mtime,
                                    lchild.mtime_nsec,
                                    lchild.explicit_meta,
                                );
                                fresh.xattrs = lchild.xattrs.clone();
                                let bid = self.alloc(fresh)?;
                                if let NodeKind::Dir { children } = &mut self.nodes[base_dir].kind {
                                    children.insert(name.clone(), bid);
                                }
                                bid
                            }
                        };
                        work.push((bchild_id, lchild_id));
                    }
                    _ => {
                        let mapped = match remap.get(&lchild_id).copied() {
                            Some(existing) => existing,
                            None => {
                                let bid = self.alloc(lchild.clone())?;
                                remap.insert(lchild_id, bid);
                                bid
                            }
                        };
                        if let NodeKind::Dir { children } = &mut self.nodes[base_dir].kind {
                            children.insert(name.clone(), mapped);
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

fn check_resolved_path(parents: &[Vec<u8>], leaf: &[u8]) -> Result<(), ErofsError> {
    let depth = parents.len() + 1;
    let total_bytes = parents
        .iter()
        .fold(0usize, |acc, c| acc.saturating_add(c.len() + 1))
        .saturating_add(leaf.len() + 1);
    if depth > MAX_PATH_DEPTH || total_bytes > MAX_PATH_BYTES {
        return Err(ErofsError::Fallback(io::Error::new(
            io::ErrorKind::InvalidData,
            "resolved layer path exceeds depth or PATH_MAX limit",
        )));
    }
    Ok(())
}

fn path_vec_mem_bytes(comps: &[Vec<u8>], extra: usize) -> usize {
    comps
        .iter()
        .fold(48usize.saturating_add(extra), |acc, c| acc.saturating_add(48).saturating_add(c.len()))
}

/// Normalizes a tar path into relative `Normal` filename components, rejecting
/// `..`, NUL bytes, excessive nesting/length, and names exceeding
/// `EROFS_NAME_MAX` (255 bytes). Returns `ErofsError::Fallback` for archive
/// edge cases (such as `a/../b` or deep nesting) so box creation falls back to
/// the guest streaming unpacker instead of failing closed.
fn normalize_tar_path(path: &Path) -> Result<Vec<Vec<u8>>, ErofsError> {
    let mut out = Vec::new();
    let mut total_bytes = 0usize;
    for comp in path.components() {
        match comp {
            Component::CurDir | Component::RootDir => {}
            Component::Normal(os) => {
                let bytes = os.as_bytes();
                if bytes.is_empty() || bytes.contains(&0) {
                    return Err(ErofsError::Fallback(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid NUL or empty tar path component",
                    )));
                }
                if bytes.len() > EROFS_NAME_MAX {
                    return Err(ErofsError::Fallback(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("tar path component exceeds {EROFS_NAME_MAX} bytes"),
                    )));
                }
                total_bytes = total_bytes.saturating_add(bytes.len() + 1);
                if out.len() >= MAX_PATH_DEPTH || total_bytes > MAX_PATH_BYTES {
                    return Err(ErofsError::Fallback(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "tar path exceeds depth or PATH_MAX limit",
                    )));
                }
                out.push(bytes.to_vec());
            }
            Component::ParentDir | Component::Prefix(_) => {
                return Err(ErofsError::Fallback(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "tar path contains parent traversal or prefix",
                )));
            }
        }
    }
    Ok(out)
}

fn new_encode_dev(major: u32, minor: u32) -> u32 {
    (minor & 0xff) | ((major & 0xfff) << 8) | ((minor & !0xff) << 12)
}

fn map_xattr_name(name: &[u8]) -> Option<(u8, Vec<u8>)> {
    if name.starts_with(b"trusted.") || name.contains(&0) {
        return None;
    }
    if let Some(rest) = name.strip_prefix(b"user.") {
        return (rest.len() <= u8::MAX as usize).then(|| (EROFS_XATTR_INDEX_USER, rest.to_vec()));
    }
    if let Some(rest) = name.strip_prefix(b"security.") {
        return (rest.len() <= u8::MAX as usize).then(|| (EROFS_XATTR_INDEX_SECURITY, rest.to_vec()));
    }
    if name == b"system.posix_acl_access" {
        return Some((EROFS_XATTR_INDEX_POSIX_ACL_ACCESS, Vec::new()));
    }
    if name == b"system.posix_acl_default" {
        return Some((EROFS_XATTR_INDEX_POSIX_ACL_DEFAULT, Vec::new()));
    }
    None
}

struct ParsedPax {
    xattrs: BTreeMap<(u8, Vec<u8>), Vec<u8>>,
    uid: Option<u32>,
    gid: Option<u32>,
    mtime: Option<(i64, u32)>,
}

/// Parses a PAX decimal timestamp (including negative epochs and fractional
/// seconds) into Linux `(tv_sec, tv_nsec)` where `tv_nsec` is in `0..1e9`.
/// For example, `-1.5` maps to `(-2, 500_000_000)`.
fn parse_pax_mtime(s: &str) -> Option<(i64, u32)> {
    let (neg, body) = match s.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    if body.is_empty() {
        return None;
    }
    let (sec_str, frac_str) = match body.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (body, None),
    };
    if sec_str.is_empty() || !sec_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let sec_abs: u64 = sec_str.parse().ok()?;
    let mut nsec: u32 = 0;
    if let Some(frac) = frac_str {
        if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let mut scale = 100_000_000u32;
        for &b in frac.as_bytes().iter().take(9) {
            nsec += u32::from(b - b'0') * scale;
            scale /= 10;
        }
    }
    if !neg {
        let sec = i64::try_from(sec_abs).ok()?;
        return Some((sec, nsec));
    }
    let base_neg = if sec_abs == (i64::MAX as u64) + 1 {
        i64::MIN
    } else {
        -i64::try_from(sec_abs).ok()?
    };
    if nsec == 0 {
        Some((base_neg, 0))
    } else {
        Some((base_neg.checked_sub(1)?, 1_000_000_000 - nsec))
    }
}

fn xattr_inline_entry_len(suffix_len: usize, val_len: usize) -> usize {
    (4usize + suffix_len + val_len).next_multiple_of(4)
}

/// Parses raw length-prefixed PAX `'x'` records for `SCHILY.xattr.*` (preserving
/// binary values containing `0x0a`), plus `uid`, `gid`, and `mtime` overrides.
/// Enforces `MAX_INODE_XATTR_BYTES` during parsing so hostile xattrs cannot
/// accumulate unbounded heap memory.
fn parse_pax_records(raw: &[u8]) -> Result<ParsedPax, ErofsError> {
    let mut out = ParsedPax {
        xattrs: BTreeMap::new(),
        uid: None,
        gid: None,
        mtime: None,
    };
    let mut inline_bytes = XATTR_IBODY_HDR_SIZE;
    let mut pos = 0usize;
    while pos < raw.len() {
        let Some(sp) = raw[pos..].iter().position(|&b| b == b' ') else { break };
        let Ok(len_str) = std::str::from_utf8(&raw[pos..pos + sp]) else { break };
        let Ok(rec_len) = len_str.parse::<usize>() else { break };
        let Some(end) = pos.checked_add(rec_len) else { break };
        if rec_len <= sp + 1 || end > raw.len() {
            break;
        }
        let body = &raw[pos + sp + 1..end];
        let body = body.strip_suffix(b"\n").unwrap_or(body);
        if let Some(eq) = body.iter().position(|&b| b == b'=') {
            let key = &body[..eq];
            let val = &body[eq + 1..];
            if let Some(xname) = key.strip_prefix(b"SCHILY.xattr.") {
                if let Some(mapped) = map_xattr_name(xname) {
                    if val.len() > u16::MAX as usize {
                        return Err(ErofsError::Fallback(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "PAX xattr value exceeds EROFS inline limit",
                        )));
                    }
                    let add = xattr_inline_entry_len(mapped.1.len(), val.len());
                    let prev = out
                        .xattrs
                        .get(&mapped)
                        .map_or(0, |old| xattr_inline_entry_len(mapped.1.len(), old.len()));
                    let next_bytes = inline_bytes.saturating_sub(prev).saturating_add(add);
                    if next_bytes > MAX_INODE_XATTR_BYTES {
                        return Err(ErofsError::Fallback(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "inode xattrs exceed 256 KiB EROFS inline limit",
                        )));
                    }
                    inline_bytes = next_bytes;
                    out.xattrs.insert(mapped, val.to_vec());
                }
            } else if key == b"uid" {
                let v = std::str::from_utf8(val)
                    .ok()
                    .and_then(|s| s.parse::<u32>().ok())
                    .ok_or_else(|| {
                        ErofsError::Fallback(io::Error::new(io::ErrorKind::InvalidData, "invalid PAX uid"))
                    })?;
                out.uid = Some(v);
            } else if key == b"gid" {
                let v = std::str::from_utf8(val)
                    .ok()
                    .and_then(|s| s.parse::<u32>().ok())
                    .ok_or_else(|| {
                        ErofsError::Fallback(io::Error::new(io::ErrorKind::InvalidData, "invalid PAX gid"))
                    })?;
                out.gid = Some(v);
            } else if key == b"mtime" {
                let v = std::str::from_utf8(val)
                    .ok()
                    .and_then(parse_pax_mtime)
                    .ok_or_else(|| {
                        ErofsError::Fallback(io::Error::new(io::ErrorKind::InvalidData, "invalid PAX mtime"))
                    })?;
                out.mtime = Some(v);
            }
        }
        pos = end;
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Tar stream normalizer: handles Go empty octal headers & raw binary PAX 'x'
// ---------------------------------------------------------------------------

type RawPaxSlot = Rc<RefCell<Option<Vec<u8>>>>;

struct TarNormalizer<R> {
    inner: R,
    block: [u8; 512],
    len: usize,
    at: usize,
    data: u64,
    sparse_ext: bool,
    pax: Option<PaxBuf>,
    pending_pax: Option<Vec<u8>>,
    pax_out: RawPaxSlot,
    pax_size: Option<u64>,
    passthrough: bool,
}

struct PaxBuf {
    raw: Vec<u8>,
    left: u64,
    state: PaxState,
}

enum PaxState {
    Len { digits: usize, len: u64 },
    Key { rem: u64, key_buf: [u8; 9], key_len: usize },
    Value { rem: u64, scrub_nl: bool },
    Broken,
}

impl PaxBuf {
    fn new(size: u64) -> Self {
        Self { raw: Vec::new(), left: size, state: PaxState::Len { digits: 0, len: 0 } }
    }

    fn feed(&mut self, chunk: &mut [u8]) {
        self.raw.extend_from_slice(chunk);
        for b in chunk.iter_mut() {
            let after = self.left - 1;
            self.state = match self.state {
                PaxState::Len { digits, len } => {
                    if b.is_ascii_digit() && digits < 20 {
                        match len.checked_mul(10).and_then(|v| v.checked_add(u64::from(*b - b'0'))) {
                            Some(next) => PaxState::Len { digits: digits + 1, len: next },
                            None => PaxState::Broken,
                        }
                    } else if *b == b' ' && digits > 0 {
                        match len.checked_sub(digits as u64 + 1) {
                            Some(rem) if rem >= 2 && rem <= after => PaxState::Key { rem, key_buf: [0; 9], key_len: 0 },
                            _ => PaxState::Broken,
                        }
                    } else {
                        PaxState::Broken
                    }
                }
                PaxState::Key { rem, mut key_buf, mut key_len } => {
                    if *b == b'=' {
                        let k = &key_buf[..key_len];
                        let is_path = k == b"path" || k == b"linkpath";
                        PaxState::Value { rem: rem - 1, scrub_nl: !is_path }
                    } else if *b == b'\n' || rem <= 2 {
                        PaxState::Broken
                    } else {
                        if key_len < key_buf.len() {
                            key_buf[key_len] = *b;
                            key_len += 1;
                        }
                        PaxState::Key { rem: rem - 1, key_buf, key_len }
                    }
                }
                PaxState::Value { rem, scrub_nl } => {
                    if rem > 1 {
                        if scrub_nl && *b == b'\n' {
                            *b = 0;
                        }
                        PaxState::Value { rem: rem - 1, scrub_nl }
                    } else if *b == b'\n' {
                        PaxState::Len { digits: 0, len: 0 }
                    } else {
                        PaxState::Broken
                    }
                }
                PaxState::Broken => PaxState::Broken,
            };
            self.left -= 1;
        }
    }
}

impl<R: Read> TarNormalizer<R> {
    fn new(inner: R, pax_out: RawPaxSlot) -> Self {
        Self {
            inner,
            block: [0; 512],
            len: 0,
            at: 0,
            data: 0,
            sparse_ext: false,
            pax: None,
            pending_pax: None,
            pax_out,
            pax_size: None,
            passthrough: false,
        }
    }

    fn read_full_block(&mut self) -> io::Result<usize> {
        let mut n = 0;
        while n < 512 {
            match self.inner.read(&mut self.block[n..]) {
                Ok(0) => break,
                Ok(k) => n += k,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        self.len = n;
        self.at = 0;
        Ok(n)
    }
}

fn tar_checksum_valid(b: &[u8; 512]) -> bool {
    let Ok(stored) = parse_tar_num(&b[148..156]) else { return false };
    let mut sum: u64 = 0;
    for (i, &byte) in b.iter().enumerate() {
        sum += if (148..156).contains(&i) { b' ' as u64 } else { byte as u64 };
    }
    sum == stored
}

fn parse_tar_num(field: &[u8]) -> Result<u64, ()> {
    if let Some(&first) = field.first()
        && first & 0x80 != 0
    {
        if first != 0x80 {
            return Err(());
        }
        let mut n = 0u64;
        for &b in &field[1..] {
            if n > (u64::MAX >> 8) {
                return Err(());
            }
            n = (n << 8) | u64::from(b);
        }
        return Ok(n);
    }
    let trimmed: Vec<u8> = field
        .iter()
        .copied()
        .skip_while(|&b| b == 0 || b == b' ')
        .take_while(|&b| b != 0 && b != b' ')
        .collect();
    if trimmed.is_empty() {
        return Ok(0);
    }
    let text = std::str::from_utf8(&trimmed).map_err(|_| ())?;
    u64::from_str_radix(text, 8).map_err(|_| ())
}

/// Normalizes Go-style octal header fields identically to
/// `crates/kiri-init/src/linux/tarnum.rs`: both completely blank (NUL/space)
/// fields and fields with leading NUL bytes before octal digits (#993).
fn fix_go_octal(b: &mut [u8; 512], range: (usize, usize)) -> bool {
    let slice = &mut b[range.0..range.1];
    let lead = slice.iter().take_while(|&&c| c == 0 || c == b' ').count();
    if lead == slice.len() {
        let len = slice.len();
        slice[..len - 1].fill(b'0');
        slice[len - 1] = 0;
        return true;
    }
    if slice[..lead].contains(&0) {
        slice[..lead].fill(b'0');
        return true;
    }
    false
}

fn recompute_tar_checksum(b: &mut [u8; 512]) {
    let mut sum: u64 = 0;
    for (i, &byte) in b.iter().enumerate() {
        sum += if (148..156).contains(&i) { b' ' as u64 } else { byte as u64 };
    }
    let s = format!("{sum:06o}\0 ");
    b[148..156].copy_from_slice(s.as_bytes());
}

fn pax_size_from_raw(raw: &[u8]) -> Option<u64> {
    let mut pos = 0usize;
    while pos < raw.len() {
        let sp = raw[pos..].iter().position(|&b| b == b' ')?;
        let rec_len: usize = std::str::from_utf8(&raw[pos..pos + sp]).ok()?.parse().ok()?;
        let end = pos.checked_add(rec_len)?;
        if rec_len <= sp + 1 || end > raw.len() {
            break;
        }
        let body = &raw[pos + sp + 1..end];
        let body = body.strip_suffix(b"\n").unwrap_or(body);
        if let Some(val) = body.strip_prefix(b"size=")
            && let Ok(n) = std::str::from_utf8(val).ok().and_then(|s| s.parse::<u64>().ok()).ok_or(())
        {
            return Some(n);
        }
        pos = end;
    }
    None
}

impl<R: Read> Read for TarNormalizer<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.at < self.len {
            let n = (self.len - self.at).min(buf.len());
            buf[..n].copy_from_slice(&self.block[self.at..self.at + n]);
            self.at += n;
            return Ok(n);
        }
        if self.passthrough {
            return self.inner.read(buf);
        }
        if self.data > 0 {
            if let Some(mut pax) = self.pax.take() {
                let want = (self.data as usize).min(buf.len()).min(512);
                let n = self.inner.read(&mut buf[..want])?;
                if n == 0 {
                    self.pax = Some(pax);
                    return Ok(0);
                }
                let take = (n as u64).min(pax.left) as usize;
                if take > 0 {
                    pax.feed(&mut buf[..take]);
                }
                self.data -= n as u64;
                if self.data == 0 {
                    self.pax_size = pax_size_from_raw(&pax.raw);
                    self.pending_pax = Some(pax.raw);
                } else {
                    self.pax = Some(pax);
                }
                return Ok(n);
            }
            let want = (self.data as usize).min(buf.len());
            let n = self.inner.read(&mut buf[..want])?;
            self.data -= n as u64;
            return Ok(n);
        }

        let n = self.read_full_block()?;
        if n < 512 {
            let k = n.min(buf.len());
            buf[..k].copy_from_slice(&self.block[..k]);
            self.at = k;
            return Ok(k);
        }
        if self.sparse_ext {
            self.sparse_ext = self.block[504] != 0;
            let k = 512.min(buf.len());
            buf[..k].copy_from_slice(&self.block[..k]);
            self.at = k;
            return Ok(k);
        }
        if self.block.iter().all(|&b| b == 0) {
            self.passthrough = true;
            let k = 512.min(buf.len());
            buf[..k].copy_from_slice(&self.block[..k]);
            self.at = k;
            return Ok(k);
        }
        if tar_checksum_valid(&self.block) {
            let ustar = &self.block[257..263] == b"ustar\0" && &self.block[263..265] == b"00";
            let gnu = &self.block[257..263] == b"ustar " && &self.block[263..265] == b" \0";
            let typeflag = self.block[156];
            let is_ext = matches!(typeflag, b'x' | b'g' | b'L' | b'K');
            let mut changed = fix_go_octal(&mut self.block, (124, 136));
            if !is_ext {
                for r in [(100, 108), (108, 116), (116, 124), (136, 148)] {
                    changed |= fix_go_octal(&mut self.block, r);
                }
                if (ustar || gnu) && matches!(typeflag, b'3' | b'4') {
                    changed |= fix_go_octal(&mut self.block, (329, 337));
                    changed |= fix_go_octal(&mut self.block, (337, 345));
                }
                if gnu && typeflag == b'S' {
                    changed |= fix_go_octal(&mut self.block, (483, 495));
                    self.sparse_ext = self.block[482] != 0;
                }
                *self.pax_out.borrow_mut() = self.pending_pax.take();
            }
            if changed {
                recompute_tar_checksum(&mut self.block);
            }
            let hdr_size = parse_tar_num(&self.block[124..136]).unwrap_or(0);
            let data_size = if is_ext {
                hdr_size
            } else {
                self.pax_size.take().unwrap_or(hdr_size)
            };
            if typeflag == b'x' && data_size > (1 << 20) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "PAX header exceeds 1 MiB EROFS builder limit",
                ));
            }
            match data_size.checked_add(511) {
                Some(v) => {
                    self.data = v & !511;
                    if typeflag == b'x' && data_size > 0 {
                        self.pax = Some(PaxBuf::new(data_size));
                    }
                }
                None => {
                    self.passthrough = true;
                }
            }
        }
        let k = 512.min(buf.len());
        buf[..k].copy_from_slice(&self.block[..k]);
        self.at = k;
        Ok(k)
    }
}

struct MeteredReader<'a, R> {
    inner: R,
    meter: &'a UnpackMeter,
}

impl<R: Read> Read for MeteredReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.meter.packed(n);
        Ok(n)
    }
}

impl<R: BufRead> BufRead for MeteredReader<'_, R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.inner.fill_buf()
    }

    fn consume(&mut self, amt: usize) {
        self.inner.consume(amt);
        self.meter.packed(amt);
    }
}

struct HashedTarReader<'a, R> {
    inner: R,
    meter: &'a UnpackMeter,
    hasher: &'a mut Sha256,
}

impl<R: Read> Read for HashedTarReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        if !self.meter.unpacked(n) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "layer expands beyond its allowed size"));
        }
        self.hasher.update(&buf[..n]);
        Ok(n)
    }
}

// ---------------------------------------------------------------------------
// Layer flattening + 2-pass EROFS v1 serializer
// ---------------------------------------------------------------------------

fn build_erofs_from_layers(
    layers: &[(PathBuf, Option<&str>)],
    key: &str,
    tmp_data_path: &Path,
    tmp_erofs_path: &Path,
) -> Result<(), ErofsError> {
    let mut base_tree = VfsTree::new(MAX_TOTAL_NODES);
    let mut data_file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(tmp_data_path)
        .map_err(ErofsError::Fallback)?;
    let mut data_pos = 0u64;
    let mut copy_buf = vec![0u8; 64 * 1024];

    for (blob_path, expected_diff_id) in layers {
        let (layer_tree, whiteouts, opaque_dirs) = unpack_layer_blob(
            blob_path,
            *expected_diff_id,
            &mut data_file,
            &mut data_pos,
            &mut copy_buf,
        )?;
        // Exact OCI overlayfs merge order:
        // 1. Apply explicit whiteouts and opaque dir markers strictly to lower layers.
        for (parents, target) in whiteouts {
            base_tree.apply_whiteout(&parents, &target);
        }
        for parents in opaque_dirs {
            base_tree.apply_opaque(&parents);
        }
        // 2. Merge this layer's own tree iteratively on top of `base_tree`.
        base_tree.merge_layer(&layer_tree)?;
    }

    write_erofs_image(&base_tree, &mut data_file, key, tmp_erofs_path)
}

#[allow(clippy::type_complexity)]
fn unpack_layer_blob(
    blob_path: &Path,
    expected_diff_id: Option<&str>,
    data_file: &mut File,
    data_pos: &mut u64,
    copy_buf: &mut [u8],
) -> Result<(VfsTree, Vec<(Vec<Vec<u8>>, Vec<u8>)>, Vec<Vec<Vec<u8>>>), ErofsError> {
    let f = File::open(blob_path).map_err(ErofsError::Fallback)?;
    let mut buffered = BufReader::with_capacity(256 * 1024, f);
    let format = LayerFormat::sniff(buffered.fill_buf().map_err(ErofsError::Fallback)?);
    let meter = UnpackMeter::new(format);
    let mut hasher = Sha256::new();
    let raw_pax: RawPaxSlot = Rc::new(RefCell::new(None));

    let mut layer = VfsTree::new(MAX_LAYER_ENTRIES);
    let mut whiteouts: Vec<(Vec<Vec<u8>>, Vec<u8>)> = Vec::new();
    let mut opaque_dirs: Vec<Vec<Vec<u8>>> = Vec::new();

    {
        let decompressed = kiri_zstd::tar_reader(format, MeteredReader { inner: &mut buffered, meter: &meter });
        let hashed = HashedTarReader { inner: decompressed, meter: &meter, hasher: &mut hasher };
        let norm = TarNormalizer::new(hashed, Rc::clone(&raw_pax));
        let mut archive = tar::Archive::new(norm);

        let mut entry_count = 0usize;
        let mut whiteout_count = 0usize;
        let entries = archive.entries().map_err(ErofsError::Fallback)?;
        for entry in entries {
            entry_count += 1;
            if entry_count > MAX_LAYER_ENTRIES {
                return Err(ErofsError::Fallback(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("layer exceeds {MAX_LAYER_ENTRIES} tar entries"),
                )));
            }
            let mut entry = entry.map_err(ErofsError::Fallback)?;
            let entry_pax = raw_pax.borrow_mut().take();
            let etype = entry.header().entry_type();
            if etype.is_pax_global_extensions()
                || etype.is_pax_local_extensions()
                || etype.is_gnu_longname()
                || etype.is_gnu_longlink()
            {
                continue;
            }
            let raw_ends_with_slash = entry.path_bytes().ends_with(b"/");
            let path = entry.path().map_err(ErofsError::Fallback)?.into_owned();
            let comps = normalize_tar_path(&path)?;
            let is_v7_dir = etype.is_file()
                && raw_ends_with_slash
                && entry.header().as_ustar().is_none()
                && entry.header().as_gnu().is_none()
                && entry.header().size().unwrap_or(1) == 0;
            let is_dir = etype.is_dir() || is_v7_dir;

            let mode = entry.header().mode().map_err(ErofsError::Fallback)? as u16;
            let parsed_pax = match entry_pax.as_deref() {
                Some(raw) => Some(parse_pax_records(raw)?),
                None => None,
            };
            let uid = match parsed_pax.as_ref().and_then(|p| p.uid) {
                Some(v) => v,
                None => u32::try_from(entry.header().uid().map_err(ErofsError::Fallback)?).map_err(|_| {
                    ErofsError::Fallback(io::Error::new(io::ErrorKind::InvalidData, "tar uid exceeds u32"))
                })?,
            };
            let gid = match parsed_pax.as_ref().and_then(|p| p.gid) {
                Some(v) => v,
                None => u32::try_from(entry.header().gid().map_err(ErofsError::Fallback)?).map_err(|_| {
                    ErofsError::Fallback(io::Error::new(io::ErrorKind::InvalidData, "tar gid exceeds u32"))
                })?,
            };
            let (mtime, mtime_nsec) = match parsed_pax.as_ref().and_then(|p| p.mtime) {
                Some(ts) => ts,
                None => (entry.header().mtime().map_err(ErofsError::Fallback)? as i64, 0u32),
            };
            let xattrs = parsed_pax.map(|p| p.xattrs).unwrap_or_default();

            let Some((name, parents)) = comps.split_last() else {
                if is_dir {
                    layer.update_dir_meta(0, mode, uid, gid, mtime, mtime_nsec, xattrs)?;
                }
                continue;
            };

            if let Some(hidden) = name.strip_prefix(b".wh.") {
                whiteout_count += 1;
                if whiteout_count > MAX_LAYER_WHITEOUTS {
                    return Err(ErofsError::Fallback(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("layer exceeds {MAX_LAYER_WHITEOUTS} whiteout entries"),
                    )));
                }
                if matches!(hidden, b"" | b"." | b"..") {
                    return Err(ErofsError::Fallback(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "whiteout escapes directory",
                    )));
                }
                // Ensure the parent directory exists in `layer` so whiteout-only
                // opaque directories (including those replacing a lower regular
                // file) survive merge, and fall back if a whiteout traverses a
                // same-layer symlink (matching `kiri-init`'s guest behavior).
                let (_parent_id, resolved_parents, followed_symlink) =
                    layer.resolve_parents_in_layer(parents)?;
                check_resolved_path(&resolved_parents, name)?;
                if followed_symlink {
                    return Err(ErofsError::Fallback(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "whiteout traverses same-layer symlink",
                    )));
                }
                if hidden == b".wh..opq" {
                    layer.account_metadata(path_vec_mem_bytes(&resolved_parents, 0))?;
                    opaque_dirs.push(resolved_parents);
                } else {
                    layer.account_metadata(path_vec_mem_bytes(&resolved_parents, hidden.len() + 48))?;
                    whiteouts.push((resolved_parents, hidden.to_vec()));
                }
                continue;
            }

            if etype.is_hard_link() {
                let link_target = entry
                    .link_name()
                    .map_err(ErofsError::Fallback)?
                    .ok_or_else(|| ErofsError::Fallback(io::Error::new(io::ErrorKind::InvalidData, "hard link has no target")))?;
                let target_comps = normalize_tar_path(&link_target)?;
                let target_id = layer.lookup_in_layer(&target_comps)?.ok_or_else(|| {
                    ErofsError::Fallback(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("hard link target {} does not exist in layer", link_target.display()),
                    ))
                })?;
                if matches!(layer.nodes[target_id].kind, NodeKind::Dir { .. }) {
                    return Err(ErofsError::Fallback(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "hard link to directory is forbidden",
                    )));
                }
                let (parent_id, resolved_parents, _) = layer.resolve_parents_in_layer(parents)?;
                check_resolved_path(&resolved_parents, name)?;
                if let NodeKind::Dir { children } = &mut layer.nodes[parent_id].kind {
                    children.insert(name.clone(), target_id);
                }
                continue;
            }

            let (parent_id, resolved_parents, _) = layer.resolve_parents_in_layer(parents)?;
            check_resolved_path(&resolved_parents, name)?;
            if is_dir {
                let existing = match &layer.nodes[parent_id].kind {
                    NodeKind::Dir { children } => children.get(name).copied(),
                    _ => None,
                };
                if let Some(id) = existing
                    && matches!(layer.nodes[id].kind, NodeKind::Dir { .. })
                {
                    layer.update_dir_meta(id, mode, uid, gid, mtime, mtime_nsec, xattrs)?;
                } else {
                    let mut dir = Node::new_dir(mode, uid, gid, mtime, mtime_nsec, true);
                    dir.xattrs = xattrs;
                    let id = layer.alloc(dir)?;
                    if let NodeKind::Dir { children } = &mut layer.nodes[parent_id].kind {
                        children.insert(name.clone(), id);
                    }
                }
                continue;
            }

            if etype.is_symlink() {
                let target = entry
                    .link_name_bytes()
                    .ok_or_else(|| ErofsError::Fallback(io::Error::new(io::ErrorKind::InvalidData, "symlink has no target")))?
                    .into_owned();
                if target.len() > MAX_SYMLINK_LEN || target.contains(&0) {
                    return Err(ErofsError::Fallback(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "invalid symlink target",
                    )));
                }
                let id = layer.alloc(Node {
                    mode: S_IFLNK | 0o777,
                    uid,
                    gid,
                    mtime,
                    mtime_nsec,
                    explicit_meta: true,
                    xattrs,
                    kind: NodeKind::Symlink { target },
                })?;
                if let NodeKind::Dir { children } = &mut layer.nodes[parent_id].kind {
                    children.insert(name.clone(), id);
                }
                continue;
            }

            if etype.is_file() || etype == tar::EntryType::Continuous {
                let offset = *data_pos;
                let mut written = 0u64;
                loop {
                    let n = entry.read(copy_buf).map_err(ErofsError::Integrity)?;
                    if n == 0 {
                        break;
                    }
                    data_file.write_all(&copy_buf[..n]).map_err(ErofsError::Fallback)?;
                    written += n as u64;
                }
                *data_pos = offset
                    .checked_add(written)
                    .ok_or_else(|| ErofsError::Fallback(io::Error::new(io::ErrorKind::InvalidData, "image data size overflow")))?;
                let id = layer.alloc(Node {
                    mode: S_IFREG | (mode & 0o7777),
                    uid,
                    gid,
                    mtime,
                    mtime_nsec,
                    explicit_meta: true,
                    xattrs,
                    kind: NodeKind::Reg { data_offset: offset, size: written },
                })?;
                if let NodeKind::Dir { children } = &mut layer.nodes[parent_id].kind {
                    children.insert(name.clone(), id);
                }
                continue;
            }

            if etype.is_fifo() || etype.is_character_special() || etype.is_block_special() {
                let (ft, rdev) = if etype.is_fifo() {
                    (S_IFIFO, 0)
                } else {
                    let maj = entry.header().device_major().map_err(ErofsError::Fallback)?.unwrap_or(0);
                    let min = entry.header().device_minor().map_err(ErofsError::Fallback)?.unwrap_or(0);
                    let ft = if etype.is_character_special() { S_IFCHR } else { S_IFBLK };
                    (ft, new_encode_dev(maj, min))
                };
                let id = layer.alloc(Node {
                    mode: ft | (mode & 0o7777),
                    uid,
                    gid,
                    mtime,
                    mtime_nsec,
                    explicit_meta: true,
                    xattrs,
                    kind: NodeKind::Special { rdev },
                })?;
                if let NodeKind::Dir { children } = &mut layer.nodes[parent_id].kind {
                    children.insert(name.clone(), id);
                }
                continue;
            }

            // Explicitly reject GNU sparse or unknown entry types via Fallback
            // rather than silently dropping files from the flattened image.
            return Err(ErofsError::Fallback(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("unsupported tar entry type {etype:?} at {}", path.display()),
            )));
        }

        // Drain any remaining zero padding in the tar stream so SHA-256 covers
        // the entire uncompressed blob and compressed trailers are verified.
        let mut inner = archive.into_inner();
        io::copy(&mut inner, &mut io::sink()).map_err(ErofsError::Integrity)?;
    }

    if let Some(want) = expected_diff_id {
        let got = format!("sha256:{}", hex_lower(&hasher.finalize()));
        if got != want {
            return Err(ErofsError::Integrity(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("layer diff_id mismatch: expected {want}, got {got}"),
            )));
        }
    }
    Ok((layer, whiteouts, opaque_dirs))
}

fn align_up(v: u64, align: u64) -> u64 {
    let rem = v % align;
    if rem == 0 { v } else { v + (align - rem) }
}

/// Encodes inline xattrs (`erofs_xattr_ibody_header` + 4-byte-aligned entries).
/// Returns `(encoded_bytes, i_xattr_icount)`.
fn encode_inline_xattrs(xattrs: &BTreeMap<(u8, Vec<u8>), Vec<u8>>) -> Result<(Vec<u8>, u16), ErofsError> {
    if xattrs.is_empty() {
        return Ok((Vec::new(), 0));
    }
    let mut buf = vec![0u8; XATTR_IBODY_HDR_SIZE];
    for ((index, suffix), val) in xattrs {
        if suffix.len() > u8::MAX as usize || val.len() > u16::MAX as usize {
            continue;
        }
        buf.push(suffix.len() as u8);
        buf.push(*index);
        buf.extend_from_slice(&(val.len() as u16).to_le_bytes());
        buf.extend_from_slice(suffix);
        buf.extend_from_slice(val);
        while buf.len() % 4 != 0 {
            buf.push(0);
        }
    }
    if buf.len() == XATTR_IBODY_HDR_SIZE {
        return Ok((Vec::new(), 0));
    }
    let entry_words = (buf.len() - XATTR_IBODY_HDR_SIZE) / 4;
    let icount = u16::try_from(entry_words + 1).map_err(|_| {
        ErofsError::Fallback(io::Error::new(
            io::ErrorKind::InvalidData,
            "inline xattrs exceed EROFS icount limit",
        ))
    })?;
    Ok((buf, icount))
}

/// Plans directory block splits for `entries` (sorted `(name, child_node_id, file_type)`).
/// Returns a vec of `(start_idx, end_idx, unpadded_bytes)` per block.
fn plan_dir_blocks(entries: &[(Vec<u8>, NodeId, u8)]) -> Vec<(usize, usize, usize)> {
    let mut blocks = Vec::new();
    let mut start = 0usize;
    while start < entries.len() {
        let mut end = start;
        let mut used = 0usize;
        while end < entries.len() {
            let need = DIRENT_SIZE + entries[end].0.len();
            if end > start && used + need > BLOCK_SIZE {
                break;
            }
            used += need;
            end += 1;
        }
        blocks.push((start, end, used));
        start = end;
    }
    blocks
}

/// Packs one EROFS directory block into `out`, using resolved `node_nid`s.
fn pack_dir_block(
    entries: &[(Vec<u8>, NodeId, u8)],
    start: usize,
    end: usize,
    node_nids: &[u64],
    pad_to_block: bool,
    out: &mut Vec<u8>,
) {
    out.clear();
    let count = end - start;
    let mut nameoff = (count * DIRENT_SIZE) as u16;
    for (name, child_id, ft) in &entries[start..end] {
        out.extend_from_slice(&node_nids[*child_id].to_le_bytes());
        out.extend_from_slice(&nameoff.to_le_bytes());
        out.push(*ft);
        out.push(0);
        nameoff = nameoff.wrapping_add(name.len() as u16);
    }
    for (name, _, _) in &entries[start..end] {
        out.extend_from_slice(name);
    }
    if pad_to_block && out.len() < BLOCK_SIZE {
        out.resize(BLOCK_SIZE, 0);
    }
}

struct PlannedNode {
    node_id: NodeId,
    ino: u32,
    nlink: u32,
    xattr_bytes: Vec<u8>,
    xattr_icount: u16,
    dir_entries: Vec<(Vec<u8>, NodeId, u8)>,
    dir_blocks: Vec<(usize, usize, usize)>,
    size: u64,
    inline_tail: usize,
    full_data_blocks: u64,
    meta_offset: u64,
    start_blk: u32,
}

fn write_erofs_image(
    tree: &VfsTree,
    data_file: &mut File,
    key: &str,
    out_path: &Path,
) -> Result<(), ErofsError> {
    // Pass 0: Discover reachable nodes from root `0` in deterministic DFS order
    // (root is always index 0 -> nid 0) and compute exact link counts.
    let mut reachable_order: Vec<(NodeId, NodeId)> = Vec::new();
    let mut seen = vec![false; tree.nodes.len()];
    let mut nlinks = vec![0u32; tree.nodes.len()];

    let mut stack: Vec<(NodeId, NodeId)> = vec![(0, 0)];
    seen[0] = true;
    nlinks[0] = 2; // `.` and `..`
    while let Some((id, parent)) = stack.pop() {
        reachable_order.push((id, parent));
        if let NodeKind::Dir { children } = &tree.nodes[id].kind {
            let kids: Vec<NodeId> = children.values().copied().collect();
            for &cid in &kids {
                if matches!(tree.nodes[cid].kind, NodeKind::Dir { .. }) {
                    nlinks[id] = nlinks[id].saturating_add(1);
                    nlinks[cid] = nlinks[cid].saturating_add(2);
                } else {
                    nlinks[cid] = nlinks[cid].saturating_add(1);
                }
            }
            for &cid in kids.iter().rev() {
                if !seen[cid] {
                    seen[cid] = true;
                    stack.push((cid, id));
                }
            }
        }
    }

    // Pass 1: Compute exact metadata offsets (nids) and data block ranges.
    let mut planned: Vec<PlannedNode> = Vec::with_capacity(reachable_order.len());
    let mut node_nids = vec![0u64; tree.nodes.len()];
    let mut meta_pos = 0u64;

    for (idx, &(node_id, parent_id)) in reachable_order.iter().enumerate() {
        let node = &tree.nodes[node_id];
        let (xattr_bytes, xattr_icount) = encode_inline_xattrs(&node.xattrs)?;
        let (dir_entries, dir_blocks, size) = match &node.kind {
            NodeKind::Dir { children } => {
                let mut entries: Vec<(Vec<u8>, NodeId, u8)> = Vec::with_capacity(children.len() + 2);
                entries.push((b".".to_vec(), node_id, EROFS_FT_DIR));
                entries.push((b"..".to_vec(), parent_id, EROFS_FT_DIR));
                for (name, &cid) in children {
                    entries.push((name.clone(), cid, tree.nodes[cid].file_type()));
                }
                entries.sort_by(|a, b| a.0.cmp(&b.0));
                let blocks = plan_dir_blocks(&entries);
                let sz = if blocks.is_empty() {
                    0u64
                } else {
                    ((blocks.len() - 1) * BLOCK_SIZE + blocks.last().unwrap().2) as u64
                };
                (entries, blocks, sz)
            }
            NodeKind::Reg { size, .. } => (Vec::new(), Vec::new(), *size),
            NodeKind::Symlink { target } => (Vec::new(), Vec::new(), target.len() as u64),
            NodeKind::Special { .. } => (Vec::new(), Vec::new(), 0),
        };

        let tail = (size % BLOCK_SIZE as u64) as usize;
        let xlen = xattr_bytes.len();
        let (inline_tail, full_data_blocks) = if tail > 0 {
            let tail_off = ((meta_pos + EXT_INODE_SIZE as u64 + xlen as u64) % BLOCK_SIZE as u64) as usize;
            if tail_off + tail <= BLOCK_SIZE {
                (tail, size / BLOCK_SIZE as u64)
            } else if EXT_INODE_SIZE + xlen + tail <= BLOCK_SIZE {
                meta_pos = align_up(meta_pos, BLOCK_SIZE as u64);
                (tail, size / BLOCK_SIZE as u64)
            } else {
                (0, size.div_ceil(BLOCK_SIZE as u64))
            }
        } else {
            (0, size / BLOCK_SIZE as u64)
        };

        let meta_offset = meta_pos;
        let nid = meta_offset / ISLOT_SIZE as u64;
        node_nids[node_id] = nid;
        meta_pos = align_up(
            meta_offset + EXT_INODE_SIZE as u64 + xlen as u64 + inline_tail as u64,
            ISLOT_SIZE as u64,
        );

        let ino = u32::try_from(idx + 1).map_err(|_| {
            ErofsError::Fallback(io::Error::new(io::ErrorKind::InvalidData, "inode count exceeds u32"))
        })?;

        planned.push(PlannedNode {
            node_id,
            ino,
            nlink: nlinks[node_id].max(1),
            xattr_bytes,
            xattr_icount,
            dir_entries,
            dir_blocks,
            size,
            inline_tail,
            full_data_blocks,
            meta_offset,
            start_blk: 0,
        });
    }

    let meta_blocks = meta_pos.div_ceil(BLOCK_SIZE as u64).max(1);
    let data_start_blk = 1u64 + meta_blocks;
    let mut cur_blk = data_start_blk;
    for p in &mut planned {
        if p.full_data_blocks > 0 {
            p.start_blk = u32::try_from(cur_blk).map_err(|_| {
                ErofsError::Fallback(io::Error::new(io::ErrorKind::InvalidData, "EROFS block count exceeds u32"))
            })?;
            cur_blk = cur_blk.checked_add(p.full_data_blocks).ok_or_else(|| {
                ErofsError::Fallback(io::Error::new(io::ErrorKind::InvalidData, "EROFS block count overflow"))
            })?;
        }
    }
    let total_blocks = u32::try_from(cur_blk).map_err(|_| {
        ErofsError::Fallback(io::Error::new(io::ErrorKind::InvalidData, "EROFS total blocks exceeds u32"))
    })?;

    // Pass 2: Sequential single-pass write of block 0 (superblock), metadata, and data blocks.
    let out_file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(out_path)
        .map_err(ErofsError::Fallback)?;
    let mut w = BufWriter::with_capacity(256 * 1024, out_file);

    // Block 0: superblock at byte offset 1024.
    let mut blk0 = [0u8; BLOCK_SIZE];
    let sb = &mut blk0[EROFS_SUPER_OFFSET..EROFS_SUPER_OFFSET + 128];
    sb[0..4].copy_from_slice(&EROFS_SUPER_MAGIC.to_le_bytes());
    sb[12] = BLKSZBITS;
    sb[13] = 0; // sb_extslots
    sb[14..16].copy_from_slice(&0u16.to_le_bytes()); // rootnid_2b = 0 (always root)
    sb[16..24].copy_from_slice(&(planned.len() as u64).to_le_bytes()); // inos
    sb[36..40].copy_from_slice(&total_blocks.to_le_bytes()); // blocks_lo
    sb[40..44].copy_from_slice(&1u32.to_le_bytes()); // meta_blkaddr = 1
    sb[48..64].copy_from_slice(&hex_to_uuid(key)); // uuid
    sb[64..78].copy_from_slice(b"kiri-box-erofs"); // volume_name
    w.write_all(&blk0).map_err(ErofsError::Fallback)?;

    // Blocks 1 .. 1 + meta_blocks: extended inodes + inline xattrs + inline tails.
    let zeros = [0u8; BLOCK_SIZE];
    let mut written_meta = 0u64;
    let mut dir_buf = Vec::with_capacity(BLOCK_SIZE);
    let mut tail_buf = vec![0u8; BLOCK_SIZE];

    for p in &planned {
        if p.meta_offset > written_meta {
            let mut pad = (p.meta_offset - written_meta) as usize;
            while pad > 0 {
                let n = pad.min(BLOCK_SIZE);
                w.write_all(&zeros[..n]).map_err(ErofsError::Fallback)?;
                pad -= n;
            }
            written_meta = p.meta_offset;
        }
        let node = &tree.nodes[p.node_id];
        let datalayout = if p.inline_tail > 0 { EROFS_INODE_FLAT_INLINE } else { EROFS_INODE_FLAT_PLAIN };
        let i_format = EROFS_INODE_LAYOUT_EXTENDED | (datalayout << 1);
        let i_u = match &node.kind {
            NodeKind::Special { rdev } => *rdev,
            _ => p.start_blk,
        };
        let mut ino_hdr = [0u8; EXT_INODE_SIZE];
        ino_hdr[0..2].copy_from_slice(&i_format.to_le_bytes());
        ino_hdr[2..4].copy_from_slice(&p.xattr_icount.to_le_bytes());
        ino_hdr[4..6].copy_from_slice(&node.mode.to_le_bytes());
        ino_hdr[8..16].copy_from_slice(&p.size.to_le_bytes());
        ino_hdr[16..20].copy_from_slice(&i_u.to_le_bytes());
        ino_hdr[20..24].copy_from_slice(&p.ino.to_le_bytes());
        ino_hdr[24..28].copy_from_slice(&node.uid.to_le_bytes());
        ino_hdr[28..32].copy_from_slice(&node.gid.to_le_bytes());
        ino_hdr[32..40].copy_from_slice(&(node.mtime as u64).to_le_bytes());
        ino_hdr[40..44].copy_from_slice(&node.mtime_nsec.to_le_bytes());
        ino_hdr[44..48].copy_from_slice(&p.nlink.to_le_bytes());
        w.write_all(&ino_hdr).map_err(ErofsError::Fallback)?;
        written_meta += EXT_INODE_SIZE as u64;

        if !p.xattr_bytes.is_empty() {
            w.write_all(&p.xattr_bytes).map_err(ErofsError::Fallback)?;
            written_meta += p.xattr_bytes.len() as u64;
        }

        if p.inline_tail > 0 {
            match &node.kind {
                NodeKind::Dir { .. } => {
                    let &(s, e, expected) = p.dir_blocks.last().unwrap();
                    pack_dir_block(&p.dir_entries, s, e, &node_nids, false, &mut dir_buf);
                    debug_assert_eq!(dir_buf.len(), expected);
                    debug_assert_eq!(dir_buf.len(), p.inline_tail);
                    w.write_all(&dir_buf).map_err(ErofsError::Fallback)?;
                }
                NodeKind::Symlink { target } => {
                    let off = (p.full_data_blocks as usize) * BLOCK_SIZE;
                    w.write_all(&target[off..off + p.inline_tail]).map_err(ErofsError::Fallback)?;
                }
                NodeKind::Reg { data_offset, .. } => {
                    let off = *data_offset + p.full_data_blocks * BLOCK_SIZE as u64;
                    data_file.seek(SeekFrom::Start(off)).map_err(ErofsError::Fallback)?;
                    data_file.read_exact(&mut tail_buf[..p.inline_tail]).map_err(ErofsError::Fallback)?;
                    w.write_all(&tail_buf[..p.inline_tail]).map_err(ErofsError::Fallback)?;
                }
                NodeKind::Special { .. } => {}
            }
            written_meta += p.inline_tail as u64;
        }
    }

    let meta_total_bytes = meta_blocks * BLOCK_SIZE as u64;
    if meta_total_bytes > written_meta {
        let mut pad = (meta_total_bytes - written_meta) as usize;
        while pad > 0 {
            let n = pad.min(BLOCK_SIZE);
            w.write_all(&zeros[..n]).map_err(ErofsError::Fallback)?;
            pad -= n;
        }
    }

    // Data blocks (`data_start_blk .. total_blocks`).
    let mut copy_buf = vec![0u8; 64 * 1024];
    for p in &planned {
        if p.full_data_blocks == 0 {
            continue;
        }
        let node = &tree.nodes[p.node_id];
        match &node.kind {
            NodeKind::Dir { .. } => {
                let count = p.full_data_blocks as usize;
                for &(s, e, _) in &p.dir_blocks[..count] {
                    pack_dir_block(&p.dir_entries, s, e, &node_nids, true, &mut dir_buf);
                    w.write_all(&dir_buf).map_err(ErofsError::Fallback)?;
                }
            }
            NodeKind::Symlink { target } => {
                let full_bytes = (p.full_data_blocks as usize) * BLOCK_SIZE;
                let write_len = target.len().min(full_bytes);
                w.write_all(&target[..write_len]).map_err(ErofsError::Fallback)?;
                if write_len < full_bytes {
                    w.write_all(&zeros[..full_bytes - write_len]).map_err(ErofsError::Fallback)?;
                }
            }
            NodeKind::Reg { data_offset, size } => {
                let full_bytes = p.full_data_blocks * BLOCK_SIZE as u64;
                let to_copy = (*size).min(full_bytes);
                data_file.seek(SeekFrom::Start(*data_offset)).map_err(ErofsError::Fallback)?;
                let mut rem = to_copy;
                while rem > 0 {
                    let want = (rem as usize).min(copy_buf.len());
                    data_file.read_exact(&mut copy_buf[..want]).map_err(ErofsError::Fallback)?;
                    w.write_all(&copy_buf[..want]).map_err(ErofsError::Fallback)?;
                    rem -= want as u64;
                }
                let pad = (full_bytes - to_copy) as usize;
                if pad > 0 {
                    w.write_all(&zeros[..pad]).map_err(ErofsError::Fallback)?;
                }
            }
            NodeKind::Special { .. } => {}
        }
    }

    let inner = w.into_inner().map_err(|e| ErofsError::Fallback(e.into_error()))?;
    inner.sync_all().map_err(ErofsError::Fallback)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_tar_gz(build: impl FnOnce(&mut tar::Builder<Vec<u8>>)) -> (Vec<u8>, String) {
        let mut tb = tar::Builder::new(Vec::new());
        build(&mut tb);
        let raw_tar = tb.into_inner().unwrap();
        let diff_id = format!("sha256:{}", hex_lower(&Sha256::digest(&raw_tar)));
        let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        enc.write_all(&raw_tar).unwrap();
        (enc.finish().unwrap(), diff_id)
    }

    fn append_file(tb: &mut tar::Builder<Vec<u8>>, path: &str, data: &[u8], mode: u32) {
        let mut hdr = tar::Header::new_gnu();
        hdr.set_entry_type(tar::EntryType::Regular);
        hdr.set_size(data.len() as u64);
        hdr.set_mode(mode);
        hdr.set_uid(1000);
        hdr.set_gid(1000);
        hdr.set_mtime(1_700_000_000);
        hdr.set_cksum();
        tb.append_data(&mut hdr, path, data).unwrap();
    }

    fn append_dir(tb: &mut tar::Builder<Vec<u8>>, path: &str, mode: u32) {
        let mut hdr = tar::Header::new_gnu();
        hdr.set_entry_type(tar::EntryType::Directory);
        hdr.set_size(0);
        hdr.set_mode(mode);
        hdr.set_cksum();
        tb.append_data(&mut hdr, path, io::empty()).unwrap();
    }

    fn append_symlink(tb: &mut tar::Builder<Vec<u8>>, path: &str, target: &str) {
        let mut hdr = tar::Header::new_gnu();
        hdr.set_entry_type(tar::EntryType::Symlink);
        hdr.set_size(0);
        hdr.set_mode(0o777);
        hdr.set_cksum();
        tb.append_link(&mut hdr, path, target).unwrap();
    }

    fn append_hardlink(tb: &mut tar::Builder<Vec<u8>>, path: &str, target: &str) {
        let mut hdr = tar::Header::new_gnu();
        hdr.set_entry_type(tar::EntryType::Link);
        hdr.set_size(0);
        hdr.set_mode(0o644);
        hdr.set_cksum();
        tb.append_link(&mut hdr, path, target).unwrap();
    }

    fn flatten_for_test(dir: &Path, layers: &[(PathBuf, String)]) -> VfsTree {
        let mut base = VfsTree::new(MAX_TOTAL_NODES);
        let mut df = OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(dir.join("test.data"))
            .unwrap();
        let mut pos = 0u64;
        let mut buf = vec![0u8; 4096];
        for (p, diff) in layers {
            let (lt, wh, opq) = unpack_layer_blob(p, Some(diff.as_str()), &mut df, &mut pos, &mut buf).unwrap();
            for (parents, target) in wh {
                base.apply_whiteout(&parents, &target);
            }
            for parents in opq {
                base.apply_opaque(&parents);
            }
            base.merge_layer(&lt).unwrap();
        }
        base
    }

    #[test]
    fn flattens_nested_whiteouts_opaque_dirs_symlinks_and_hardlinks_matching_oci() {
        let dir = std::env::temp_dir().join(format!("kiri-erofs-oci-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let (l1_bytes, l1_diff) = make_tar_gz(|tb| {
            append_file(tb, "etc/old.txt", b"removed-by-whiteout", 0o644);
            append_file(tb, "etc/keep.txt", b"from-layer-1", 0o644);
            // Nested opaque tests: both implicit and explicit subdir re-creation in layer 2.
            append_file(tb, "opt/sub/old-implicit.txt", b"must-vanish", 0o644);
            append_file(tb, "srv/sub/old-explicit.txt", b"must-vanish-too", 0o644);
            // Nested named whiteout on directory recreated in layer 2.
            append_file(tb, "conf.d/old.conf", b"stale", 0o644);
            // Lower regular file replaced by a whiteout-only opaque directory in layer 2.
            append_file(tb, "was_file", b"lower-regular-file", 0o644);
            // Lower dir whose mode (0700) must survive a whiteout-only layer 2 child removal.
            append_dir(tb, "privdir/", 0o700);
            append_file(tb, "privdir/gone.txt", b"bye", 0o600);
            let multi = vec![b'X'; 5000];
            append_file(tb, "bin/big", &multi, 0o755);
            append_hardlink(tb, "bin/big-hard", "bin/big");
        });
        let (l2_bytes, l2_diff) = make_tar_gz(|tb| {
            append_file(tb, "etc/.wh.old.txt", b"", 0o644);
            // Case A: implicit subdir `opt/sub/new.txt` BEFORE `opt/.wh..wh..opq`.
            append_file(tb, "opt/sub/new.txt", b"fresh", 0o644);
            append_file(tb, "opt/.wh..wh..opq", b"", 0o644);
            // Case B: explicit `srv/sub/` + `srv/sub/new.txt` BEFORE `srv/.wh..wh..opq`.
            append_dir(tb, "srv/", 0o755);
            append_dir(tb, "srv/sub/", 0o755);
            append_file(tb, "srv/sub/new.txt", b"fresh", 0o644);
            append_file(tb, "srv/.wh..wh..opq", b"", 0o644);
            // Case C: explicit `conf.d/` + `conf.d/new.conf` + `.wh.conf.d` in same layer.
            append_dir(tb, "conf.d/", 0o755);
            append_file(tb, "conf.d/new.conf", b"fresh", 0o644);
            append_file(tb, ".wh.conf.d", b"", 0o644);
            // Case C2: whiteout-only opaque directories (empty new dir + replacing lower regular file).
            append_file(tb, "empty_opq/.wh..wh..opq", b"", 0o644);
            append_file(tb, "was_file/.wh..wh..opq", b"", 0o644);
            append_file(tb, "privdir/.wh.gone.txt", b"", 0o644);
            // Case D: same-layer symlink parent resolution + hardlink through it.
            append_file(tb, "usr/lib/ld.so", b"elf", 0o755);
            append_symlink(tb, "lib", "usr/lib");
            append_file(tb, "lib/extra.so", b"extra", 0o755);
            append_hardlink(tb, "usr/lib/ld-link.so", "lib/ld.so");
            // Case E: Continuous (type '7') entry is preserved.
            let mut chdr = tar::Header::new_gnu();
            chdr.set_entry_type(tar::EntryType::Continuous);
            chdr.set_size(4);
            chdr.set_mode(0o644);
            chdr.set_cksum();
            tb.append_data(&mut chdr, "var/contig.bin", &b"1234"[..]).unwrap();
            // Case F: V7 regular header with trailing slash (size 0) becomes a directory.
            let mut v7 = tar::Header::new_old();
            v7.set_entry_type(tar::EntryType::Regular);
            v7.set_size(0);
            v7.set_mode(0o755);
            v7.set_uid(0);
            v7.set_gid(0);
            v7.set_mtime(1_700_000_000);
            v7.set_cksum();
            tb.append_data(&mut v7, "v7dir/", io::empty()).unwrap();
            // Case G: USTAR regular header with trailing slash AND data stays a regular file.
            let mut ustar_f = tar::Header::new_ustar();
            ustar_f.set_entry_type(tar::EntryType::Regular);
            ustar_f.set_size(3);
            ustar_f.set_mode(0o644);
            ustar_f.set_uid(0);
            ustar_f.set_gid(0);
            ustar_f.set_mtime(1_700_000_000);
            ustar_f.set_cksum();
            tb.append_data(&mut ustar_f, "ustar_file/", &b"abc"[..]).unwrap();
        });

        let p1 = dir.join("l1.tar.gz");
        let p2 = dir.join("l2.tar.gz");
        fs::write(&p1, &l1_bytes).unwrap();
        fs::write(&p2, &l2_bytes).unwrap();

        let tree = flatten_for_test(&dir, &[(p1.clone(), l1_diff.clone()), (p2.clone(), l2_diff.clone())]);

        // Whiteout & nested opaque invariants:
        assert!(tree.lookup(&[b"etc".to_vec(), b"old.txt".to_vec()]).is_none());
        assert!(tree.lookup(&[b"etc".to_vec(), b"keep.txt".to_vec()]).is_some());
        assert!(tree.lookup(&[b"opt".to_vec(), b"sub".to_vec(), b"old-implicit.txt".to_vec()]).is_none());
        assert!(tree.lookup(&[b"opt".to_vec(), b"sub".to_vec(), b"new.txt".to_vec()]).is_some());
        assert!(tree.lookup(&[b"srv".to_vec(), b"sub".to_vec(), b"old-explicit.txt".to_vec()]).is_none());
        assert!(tree.lookup(&[b"srv".to_vec(), b"sub".to_vec(), b"new.txt".to_vec()]).is_some());
        assert!(tree.lookup(&[b"conf.d".to_vec(), b"old.conf".to_vec()]).is_none());
        assert!(tree.lookup(&[b"conf.d".to_vec(), b"new.conf".to_vec()]).is_some());

        // Whiteout-only opaque directories survive and replace lower regular files:
        let empty_opq_id = tree.lookup(&[b"empty_opq".to_vec()]).expect("empty opaque dir must exist");
        assert!(matches!(tree.nodes[empty_opq_id].kind, NodeKind::Dir { ref children } if children.is_empty()));
        let was_file_id = tree.lookup(&[b"was_file".to_vec()]).expect("opaque dir replacing file must exist");
        assert!(matches!(tree.nodes[was_file_id].kind, NodeKind::Dir { ref children } if children.is_empty()));
        let priv_id = tree.lookup(&[b"privdir".to_vec()]).unwrap();
        assert_eq!(tree.nodes[priv_id].mode & 0o7777, 0o700, "lower dir mode preserved on whiteout-only layer");
        assert!(tree.lookup(&[b"privdir".to_vec(), b"gone.txt".to_vec()]).is_none());

        // V7 trailing-slash regular header became a directory; USTAR regular file kept its data:
        let v7_id = tree.lookup(&[b"v7dir".to_vec()]).expect("v7dir must exist");
        assert!(matches!(tree.nodes[v7_id].kind, NodeKind::Dir { .. }));
        let ustar_id = tree.lookup(&[b"ustar_file".to_vec()]).expect("ustar_file must exist");
        assert!(matches!(tree.nodes[ustar_id].kind, NodeKind::Reg { size: 3, .. }));

        // Same-layer symlink parent resolution preserved `lib` as a symlink and placed `extra.so` under `usr/lib`:
        let lib_id = tree.lookup(&[b"lib".to_vec()]).unwrap();
        assert!(matches!(tree.nodes[lib_id].kind, NodeKind::Symlink { ref target } if target == b"usr/lib"));
        assert!(tree.lookup(&[b"usr".to_vec(), b"lib".to_vec(), b"extra.so".to_vec()]).is_some());
        assert_eq!(
            tree.lookup(&[b"usr".to_vec(), b"lib".to_vec(), b"ld.so".to_vec()]),
            tree.lookup(&[b"usr".to_vec(), b"lib".to_vec(), b"ld-link.so".to_vec()])
        );
        assert_eq!(
            tree.lookup(&[b"bin".to_vec(), b"big".to_vec()]),
            tree.lookup(&[b"bin".to_vec(), b"big-hard".to_vec()])
        );
        assert!(tree.lookup(&[b"var".to_vec(), b"contig.bin".to_vec()]).is_some());

        // Build full EROFS and verify superblock + truncation rejection.
        let key = cache_key_for_diff_ids(&[&l1_diff, &l2_diff]);
        let tmp_data = dir.join("staging.data");
        let out_erofs = dir.join(format!("{key}.erofs"));
        build_erofs_from_layers(
            &[(p1.clone(), Some(l1_diff.as_str())), (p2.clone(), Some(l2_diff.as_str()))],
            &key,
            &tmp_data,
            &out_erofs,
        )
        .unwrap();
        assert!(is_valid_erofs_file(&out_erofs, &key));

        // Truncating to 4096 or 8192 bytes must fail validation!
        let trunc = dir.join("trunc.erofs");
        let full_bytes = fs::read(&out_erofs).unwrap();
        fs::write(&trunc, &full_bytes[..BLOCK_SIZE]).unwrap();
        assert!(!is_valid_erofs_file(&trunc, &key), "4 KiB truncated image must be rejected");
        if full_bytes.len() > 2 * BLOCK_SIZE {
            fs::write(&trunc, &full_bytes[..2 * BLOCK_SIZE]).unwrap();
            assert!(!is_valid_erofs_file(&trunc, &key), "8 KiB truncated image must be rejected");
        }
        // Wrong key UUID must fail validation!
        assert!(!is_valid_erofs_file(&out_erofs, &"0".repeat(64)));

        // Wrong diff_id must fail with Integrity (not Fallback).
        let bad = build_erofs_from_layers(
            &[(p1, Some("sha256:0000000000000000000000000000000000000000000000000000000000000000"))],
            &key,
            &tmp_data,
            &dir.join("bad.erofs"),
        );
        assert!(matches!(bad, Err(ErofsError::Integrity(_))));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gnu_sparse_and_symlink_whiteout_and_deep_paths_return_fallback() {
        let dir = std::env::temp_dir().join(format!("kiri-erofs-fallback-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // 1. GNU sparse entry returns Fallback.
        let (bytes, diff) = make_tar_gz(|tb| {
            let mut hdr = tar::Header::new_gnu();
            hdr.set_entry_type(tar::EntryType::GNUSparse);
            hdr.set_size(0);
            hdr.set_mode(0o644);
            hdr.set_cksum();
            tb.append_data(&mut hdr, "sparse.bin", io::empty()).unwrap();
        });
        let p = dir.join("sparse.tar.gz");
        fs::write(&p, &bytes).unwrap();
        let key = cache_key_for_diff_ids(&[&diff]);
        let res = build_erofs_from_layers(&[(p, Some(diff.as_str()))], &key, &dir.join("d"), &dir.join("o"));
        assert!(matches!(res, Err(ErofsError::Fallback(_))), "GNUSparse must return Fallback, got {res:?}");

        // 2. Whiteout through same-layer symlink returns Fallback.
        let (bytes2, diff2) = make_tar_gz(|tb| {
            append_symlink(tb, "lib", "usr/lib");
            append_file(tb, "lib/.wh.secret", b"", 0o644);
        });
        let p2 = dir.join("symwh.tar.gz");
        fs::write(&p2, &bytes2).unwrap();
        let res2 = build_erofs_from_layers(&[(p2, Some(diff2.as_str()))], &key, &dir.join("d2"), &dir.join("o2"));
        assert!(matches!(res2, Err(ErofsError::Fallback(_))), "symlink whiteout must return Fallback, got {res2:?}");

        // 3. Deeply nested path (500 levels) returns Fallback cleanly without stack overflow.
        let deep: String = (0..500).map(|_| "a").collect::<Vec<_>>().join("/") + "/leaf";
        assert!(matches!(normalize_tar_path(Path::new(&deep)), Err(ErofsError::Fallback(_))));

        // 4. Symlink resolving to MAX_PATH_DEPTH (256) parent components + leaf (257) returns Fallback.
        let deep_target: String = (0..MAX_PATH_DEPTH).map(|_| "d").collect::<Vec<_>>().join("/");
        let (bytes3, diff3) = make_tar_gz(|tb| {
            append_symlink(tb, "jump", &deep_target);
            append_file(tb, "jump/leaf", b"x", 0o644);
        });
        let p3 = dir.join("symdepth.tar.gz");
        fs::write(&p3, &bytes3).unwrap();
        let res3 = build_erofs_from_layers(&[(p3, Some(diff3.as_str()))], &key, &dir.join("d3"), &dir.join("o3"));
        assert!(matches!(res3, Err(ErofsError::Fallback(_))), "256-deep symlink + leaf must return Fallback, got {res3:?}");

        // 5. Oversized (>1 MiB) PAX header returns Fallback instead of silently dropping metadata.
        let big_pax_val = vec![b'z'; (1 << 20) + 64];
        let mut big_pax_rec = b"comment=".to_vec();
        big_pax_rec.extend_from_slice(&big_pax_val);
        big_pax_rec.push(b'\n');
        let mut big_pax_len = big_pax_rec.len() + 1;
        let digits = big_pax_len.to_string().len();
        big_pax_len += digits;
        if big_pax_len.to_string().len() != digits {
            big_pax_len += 1;
        }
        let mut pax_payload = format!("{big_pax_len} ").into_bytes();
        pax_payload.extend_from_slice(&big_pax_rec);
        let (bytes4, diff4) = make_tar_gz(|tb| {
            let mut xhdr = tar::Header::new_ustar();
            xhdr.set_entry_type(tar::EntryType::XHeader);
            xhdr.set_size(pax_payload.len() as u64);
            xhdr.set_mode(0o644);
            xhdr.set_cksum();
            tb.append_data(&mut xhdr, "PaxHeaders.0/f", pax_payload.as_slice()).unwrap();
            append_file(tb, "f", b"ok", 0o644);
        });
        let p4 = dir.join("bigpax.tar.gz");
        fs::write(&p4, &bytes4).unwrap();
        let res4 = build_erofs_from_layers(&[(p4, Some(diff4.as_str()))], &key, &dir.join("d4"), &dir.join("o4"));
        assert!(matches!(res4, Err(ErofsError::Fallback(_))), ">1 MiB PAX header must return Fallback, got {res4:?}");

        // 6. Many tiny xattrs charge per-entry heap overhead and trip the 64 MiB metadata budget.
        let mut tiny_tree = VfsTree::new(MAX_TOTAL_NODES);
        let mut tiny_xattrs = BTreeMap::new();
        for i in 0..25_000u32 {
            tiny_xattrs.insert((EROFS_XATTR_INDEX_USER, format!("k{i:05}").into_bytes()), Vec::new());
        }
        let mut hit_budget = false;
        for _ in 0..40 {
            let res = tiny_tree.alloc(Node {
                mode: S_IFREG | 0o644,
                uid: 0,
                gid: 0,
                mtime: 0,
                mtime_nsec: 0,
                explicit_meta: true,
                xattrs: tiny_xattrs.clone(),
                kind: NodeKind::Reg { data_offset: 0, size: 0 },
            });
            if matches!(res, Err(ErofsError::Fallback(_))) {
                hit_budget = true;
                break;
            }
        }
        assert!(hit_budget, "many tiny xattrs must trip the 64 MiB metadata budget");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn handles_leading_nul_octal_fields_and_pax_fractional_negative_mtimes() {
        // #993 leading-NUL octal header normalization: uid=1000 (0o1750) prefixed with NULs.
        let dir = std::env::temp_dir().join(format!("kiri-erofs-tarnum-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let mut raw = vec![0u8; 512 * 3];
        raw[0..7].copy_from_slice(b"nul.txt");
        raw[100..108].copy_from_slice(b"\0\000644\0");
        raw[108..116].copy_from_slice(b"\0\001750\0"); // uid = 1000
        raw[116..124].copy_from_slice(b"\0\001750\0"); // gid = 1000
        raw[124..136].copy_from_slice(b"\0\0\0\0\0\0\0\0005\0"); // size = 5
        raw[136..148].copy_from_slice(b"\0\0000000012\0"); // mtime = 10
        raw[156] = b'0';
        raw[257..263].copy_from_slice(b"ustar\0");
        raw[263..265].copy_from_slice(b"00");
        recompute_tar_checksum((&mut raw[..512]).try_into().unwrap());
        raw[512..517].copy_from_slice(b"hello");
        raw.extend_from_slice(&[0u8; 1024]);

        let diff_id = format!("sha256:{}", hex_lower(&Sha256::digest(&raw)));
        let p = dir.join("nul.tar");
        fs::write(&p, &raw).unwrap();
        let tree = flatten_for_test(&dir, &[(p, diff_id)]);
        let id = tree.lookup(&[b"nul.txt".to_vec()]).expect("leading-NUL entry must unpack");
        assert_eq!(tree.nodes[id].uid, 1000);
        assert_eq!(tree.nodes[id].gid, 1000);
        assert_eq!(tree.nodes[id].mtime, 10);
        assert_eq!(tree.nodes[id].mode & 0o7777, 0o644);

        // PAX fractional & negative mtime parsing.
        assert_eq!(parse_pax_mtime("1700000000.123456789"), Some((1_700_000_000, 123_456_789)));
        assert_eq!(parse_pax_mtime("-1.5"), Some((-2, 500_000_000)));
        assert_eq!(parse_pax_mtime("-1.0"), Some((-1, 0)));
        assert_eq!(parse_pax_mtime("-0.25"), Some((-1, 750_000_000)));
        assert_eq!(parse_pax_mtime("bogus"), None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_path_traversal_huge_pax_lengths_and_xattr_bombs_and_strips_trusted_xattrs() {
        assert!(matches!(normalize_tar_path(Path::new("../etc/passwd")), Err(ErofsError::Fallback(_))));
        assert!(matches!(normalize_tar_path(Path::new("a/../b")), Err(ErofsError::Fallback(_))));
        assert_eq!(
            normalize_tar_path(Path::new("./usr/bin/env")).unwrap(),
            vec![b"usr".to_vec(), b"bin".to_vec(), b"env".to_vec()]
        );

        // Malformed huge PAX length after valid records must not panic or overflow.
        let mut pax = Vec::new();
        let rec1 = b"SCHILY.xattr.security.capability=\x01\x00\x0a\x02\n";
        pax.extend_from_slice(format!("{} ", rec1.len() + 3).as_bytes());
        pax.extend_from_slice(rec1);
        let rec2 = b"SCHILY.xattr.trusted.overlay.opaque=y\n";
        pax.extend_from_slice(format!("{} ", rec2.len() + 3).as_bytes());
        pax.extend_from_slice(rec2);
        let rec_uid = b"uid=3000000\n";
        pax.extend_from_slice(format!("{} ", rec_uid.len() + 3).as_bytes());
        pax.extend_from_slice(rec_uid);
        let rec_mtime = b"mtime=-1.5\n";
        pax.extend_from_slice(format!("{} ", rec_mtime.len() + 3).as_bytes());
        pax.extend_from_slice(rec_mtime);
        pax.extend_from_slice(b"18446744073709551615 a=b\n");

        let parsed = parse_pax_records(&pax).unwrap();
        assert_eq!(parsed.xattrs.len(), 1);
        assert_eq!(
            parsed.xattrs.get(&(EROFS_XATTR_INDEX_SECURITY, b"capability".to_vec())).map(Vec::as_slice),
            Some(&b"\x01\x00\x0a\x02"[..])
        );
        assert_eq!(parsed.uid, Some(3_000_000));
        assert_eq!(parsed.mtime, Some((-2, 500_000_000)));
        assert_eq!(pax_size_from_raw(&pax), None);

        // Per-inode >256 KiB xattr bomb must fail with Fallback during parsing.
        let mut bomb = Vec::new();
        let val = vec![b'A'; 60_000];
        for i in 0..6 {
            let mut rec = format!("SCHILY.xattr.user.k{i}=").into_bytes();
            rec.extend_from_slice(&val);
            rec.push(b'\n');
            let mut len = rec.len() + 1;
            let digits = len.to_string().len();
            len += digits;
            if len.to_string().len() != digits {
                len += 1;
            }
            bomb.extend_from_slice(format!("{len} ").as_bytes());
            bomb.extend_from_slice(&rec);
        }
        assert!(matches!(parse_pax_records(&bomb), Err(ErofsError::Fallback(_))));
    }

    #[test]
    fn lru_eviction_respects_shared_leases_and_never_sweeps_locked_tmp_files() {
        let dir = std::env::temp_dir().join(format!("kiri-erofs-lru-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let p_leased = dir.join("leased.erofs");
        let p_old = dir.join("old.erofs");
        let p_keep = dir.join("keep.erofs");
        let p_dead_tmp = dir.join(".tmp-deadkey-99999999-1234.erofs");
        let p_live_tmp = dir.join(format!(".tmp-busykey-{}-5678.erofs", std::process::id()));
        fs::write(&p_leased, vec![0u8; 4096]).unwrap();
        std::thread::sleep(Duration::from_millis(15));
        fs::write(&p_old, vec![0u8; 4096]).unwrap();
        std::thread::sleep(Duration::from_millis(15));
        fs::write(&p_keep, vec![0u8; 4096]).unwrap();
        fs::write(&p_dead_tmp, vec![0u8; 4096]).unwrap();
        fs::write(&p_live_tmp, vec![0u8; 4096]).unwrap();

        // Backdate `p_live_tmp` by 700 seconds (> STALE_TMP_AGE) while holding LOCK_EX on `busykey.lock`.
        let old_time = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            .saturating_sub(700) as libc::time_t;
        let cpath = CString::new(p_live_tmp.as_os_str().as_bytes()).unwrap();
        let times = [
            libc::timespec { tv_sec: old_time, tv_nsec: 0 },
            libc::timespec { tv_sec: old_time, tv_nsec: 0 },
        ];
        unsafe { libc::utimensat(libc::AT_FDCWD, cpath.as_ptr(), times.as_ptr(), 0) };

        // Hold a shared lease on `leased` and an exclusive build lock on `busykey`.
        let _lease = lock_key_stable(&dir, "leased", false).unwrap();
        let _busy_lock = lock_key_stable(&dir, "busykey", true).unwrap();
        evict_lru(&dir, "keep", 8192, 2);
        assert!(p_leased.exists(), "shared-leased entry must not be evicted");
        assert!(!p_old.exists(), "unleased oldest entry should be evicted");
        assert!(p_keep.exists(), "current key must never be evicted");
        assert!(!p_dead_tmp.exists(), "unlocked orphaned temp file must be swept");
        assert!(p_live_tmp.exists(), "locked live staging file must NEVER be swept even when >600s old");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn packs_multiblock_directories_and_inline_tail_boundaries_validly() {
        let dir = std::env::temp_dir().join(format!("kiri-erofs-stress-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let (bytes, diff) = make_tar_gz(|tb| {
            // 300 entries in one directory forces multiple 4 KiB directory blocks.
            for i in 0..300 {
                append_file(tb, &format!("many/entry-{i:04}.txt"), b"x", 0o644);
            }
            // Exact inline-tail boundary sizes around 4032 and 4096.
            append_file(tb, "edges/4032.bin", &vec![0xaa; 4032], 0o644);
            append_file(tb, "edges/4033.bin", &vec![0xbb; 4033], 0o644);
            append_file(tb, "edges/4096.bin", &vec![0xcc; 4096], 0o644);
            append_file(tb, "edges/4097.bin", &vec![0xdd; 4097], 0o644);
        });
        let p = dir.join("stress.tar.gz");
        fs::write(&p, &bytes).unwrap();
        let key = cache_key_for_diff_ids(&[&diff]);
        let out = dir.join(format!("{key}.erofs"));
        build_erofs_from_layers(&[(p, Some(diff.as_str()))], &key, &dir.join("s.data"), &out).unwrap();
        assert!(is_valid_erofs_file(&out, &key));

        let _ = fs::remove_dir_all(&dir);
    }
}
