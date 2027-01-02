//! Where boxes keep things past their own life: snapshots, volumes, and
//! root-confined artifact extraction / diff policy checking.
//!
//! All untrusted archives (guest exports via `kiri box export` / `cp`, and
//! imported snapshots via `kiri box snapshot import`) are extracted through
//! [`extract_tar_confined`] using pure-Rust `tar::Archive` over a byte-bounded
//! reader + `openat` with `O_NOFOLLOW` at every path component so symlinks,
//! hardlinks, `..` traversal, absolute paths, FIFOs, devices, unexpected
//! sibling entries, and oversized blobs/headers are refused without ever
//! invoking external `tar -xf`.

use std::collections::{BTreeMap, HashSet};
use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::wire::BoxInfo;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Snapshot {
    pub name: String,
    pub image: String,
    /// Layers over the image, bottom first.
    pub layers: Vec<String>,
    pub created: u64,
    pub size_bytes: u64,
    #[serde(default)]
    pub from_box: String,
    #[serde(default)]
    pub env: Vec<String>,
    #[serde(default)]
    pub workdir: String,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
}

/// Bounds enforced by [`extract_tar_confined`] on untrusted tar streams.
#[derive(Debug, Clone, Copy)]
pub struct ExtractLimits {
    pub max_files: usize,
    pub max_total_bytes: u64,
    pub max_file_bytes: u64,
}

impl Default for ExtractLimits {
    fn default() -> Self {
        Self {
            max_files: 10_000,
            max_total_bytes: 512 << 20, // 512 MiB
            max_file_bytes: 256 << 20,  // 256 MiB
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ExtractReport {
    pub files: usize,
    pub dirs: usize,
    pub bytes: u64,
}

fn private_dir(p: PathBuf) -> io::Result<PathBuf> {
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&p)?;
    Ok(p)
}

pub fn snapshots_dir() -> io::Result<PathBuf> {
    private_dir(crate::daemon::state_dir()?.join("sandbox-snapshots"))
}

pub fn blobs_dir() -> io::Result<PathBuf> {
    private_dir(snapshots_dir()?.join("blobs"))
}

pub fn volumes_dir() -> io::Result<PathBuf> {
    private_dir(crate::daemon::state_dir()?.join("sandbox-volumes"))
}

/// Dedicated image/blob store for `kiri box`, kept separate from the main
/// `kiri daemon` store (`~/.local/share/kiri`) so the daemon's `redb` lock
/// and post-unpack blob eviction GC never interfere with isolated sandboxes.
pub fn image_store_dir() -> io::Result<PathBuf> {
    private_dir(crate::daemon::state_dir()?.join("sandbox-store"))
}

pub fn open_image_store() -> io::Result<kiri_image::Store> {
    kiri_image::Store::open(image_store_dir()?)
}

/// Resolves `name` for `kiri box` using the dedicated `sandbox-store`, copying
/// locally built, loaded, or tagged images from Kiri's main image store (and
/// restoring daemon-evicted pulled base layers by digest when needed) so
/// `kiri box --image <local>` stays in sync with local images and never
/// silently pulls an unrelated public image of the same name.
pub fn resolve_image(name: &str) -> io::Result<(kiri_image::Image, Vec<kiri_image::store::Pin>)> {
    let sandbox = open_image_store()?;
    resolve_image_in_default(&sandbox, name)
}

/// Like [`resolve_image`], reusing an already-opened `sandbox` store (e.g. in
/// `serve.rs`, which also passes the store to `ensure_layers`).
pub fn resolve_image_in_default(
    sandbox: &kiri_image::Store,
    name: &str,
) -> io::Result<(kiri_image::Image, Vec<kiri_image::store::Pin>)> {
    let main = open_main_image_store_if_present(sandbox.root())?;
    resolve_image_in(
        sandbox,
        main.as_ref(),
        name,
        pull_registry_image,
        restore_evicted_layers,
    )
}

fn open_main_image_store_if_present(sandbox_root: &Path) -> io::Result<Option<kiri_image::Store>> {
    let main_root = kiri_image::Store::default_root()?;
    let same = match (std::fs::canonicalize(&main_root), std::fs::canonicalize(sandbox_root)) {
        (Ok(a), Ok(b)) => a == b,
        _ => main_root == sandbox_root,
    };
    if same {
        return Ok(None);
    }
    let has_db = main_root.join("images.db").try_exists()?;
    let has_json = main_root.join("images.json").try_exists()?;
    if !has_db && !has_json {
        return Ok(None);
    }
    Ok(Some(kiri_image::Store::open(main_root)?))
}

fn pull_registry_image(
    store: &kiri_image::Store,
    reference: &kiri_image::Reference,
) -> io::Result<kiri_image::Image> {
    eprintln!("Unable to find image '{}' locally; pulling", reference.short());
    kiri_image::Client::new()
        .pull(store, reference, &kiri_image::Platform::host_linux(), &|_| {})
        .map_err(io::Error::other)
}

fn restore_evicted_layers(
    store: &kiri_image::Store,
    image: &kiri_image::Image,
) -> Vec<kiri_image::store::Pin> {
    let (_restored, pins) =
        kiri_image::Client::new().restore_evicted(store, image, &kiri_image::Cancel::new());
    pins
}

fn same_image_content(a: &kiri_image::Image, b: &kiri_image::Image) -> bool {
    a.config_digest == b.config_digest
        && a.digest == b.digest
        && a.index_digest == b.index_digest
        && a.platform == b.platform
        && a.layers.len() == b.layers.len()
        && a.layers
            .iter()
            .zip(&b.layers)
            .all(|(x, y)| x.digest == y.digest && x.size == y.size)
}

fn image_blobs_present(store: &kiri_image::Store, image: &kiri_image::Image) -> bool {
    let config_ok = store.blob_path(&image.config_digest).is_ok_and(|p| p.is_file());
    config_ok && image.layers.iter().all(|l| store.has_blob(&l.digest, l.size))
}

enum RestorePlan {
    NoneNeeded,
    Restore(kiri_image::Image),
    Unrecoverable(String),
}

/// Plans restoration of any layer blobs missing from both `sandbox` and `main`.
/// Looks up registry pull sources and `diff_id`s from `main_img` first and then
/// from sibling records in `main` (covering cross-repo tags and images built on
/// top of a pulled base whose layers the daemon already evicted).
fn plan_evicted_restore(
    main: &kiri_image::Store,
    sandbox: &kiri_image::Store,
    main_img: &kiri_image::Image,
) -> io::Result<RestorePlan> {
    let missing_indices: Vec<usize> = main_img
        .layers
        .iter()
        .enumerate()
        .filter(|(_, l)| !sandbox.has_blob(&l.digest, l.size) && !main.has_blob(&l.digest, l.size))
        .map(|(i, _)| i)
        .collect();
    if missing_indices.is_empty() {
        return Ok(RestorePlan::NoneNeeded);
    }

    let self_fallback = main_img
        .repo_digest()
        .and_then(|_| kiri_image::Reference::parse(main_img.repo()).ok())
        .map(|r| r.name());

    let mut sibling_meta: BTreeMap<String, (Option<String>, Option<String>)> = BTreeMap::new();
    for other in main.images()? {
        let other_fallback = other
            .repo_digest()
            .and_then(|_| kiri_image::Reference::parse(other.repo()).ok())
            .map(|r| r.name());
        for layer in &other.layers {
            let src = layer.source.clone().or_else(|| other_fallback.clone());
            let entry = sibling_meta
                .entry(layer.digest.clone())
                .or_insert((None, None));
            if entry.0.is_none() && src.is_some() {
                entry.0 = src;
            }
            if entry.1.is_none() && layer.diff_id.is_some() {
                entry.1 = layer.diff_id.clone();
            }
        }
    }
    let config_diff_ids = main.checked_diff_ids(main_img).ok();

    let mut seen = HashSet::new();
    let mut restore_layers = Vec::new();
    for idx in missing_indices {
        let mut layer = main_img.layers[idx].clone();
        if !seen.insert(layer.digest.clone()) {
            continue;
        }
        let (sib_src, sib_diff) = sibling_meta
            .get(&layer.digest)
            .cloned()
            .unwrap_or((None, None));
        if layer.source.is_none() {
            layer.source = self_fallback.clone().or(sib_src);
        }
        if layer.source.is_none() {
            return Ok(RestorePlan::Unrecoverable(layer.digest));
        }
        if layer.diff_id.is_none() {
            layer.diff_id = sib_diff
                .or_else(|| config_diff_ids.as_ref().and_then(|ids| ids.get(idx).cloned()))
                .or_else(|| Some(layer.digest.clone()));
        }
        restore_layers.push(layer);
    }

    let mut restore_img = main_img.clone();
    restore_img.layers = restore_layers;
    Ok(RestorePlan::Restore(restore_img))
}

fn copy_blob(
    src: &kiri_image::Store,
    dst: &kiri_image::Store,
    digest: &str,
    expected_size: Option<u64>,
) -> io::Result<kiri_image::store::Pin> {
    if let Some(size) = expected_size {
        if let Some(pin) = dst.pin_existing(digest, size) {
            return Ok(pin);
        }
    } else if let Ok(p) = dst.blob_path(digest) {
        if let Ok(md) = std::fs::symlink_metadata(&p) {
            if md.is_file() {
                if let Some(pin) = dst.pin_existing(digest, md.len()) {
                    return Ok(pin);
                }
            }
        }
    }
    let src_path = src.verified_blob_path(digest)?;
    let mut reader = File::open(&src_path)?;
    let mut writer = dst.blob_writer(digest)?;
    let written = io::copy(&mut reader, &mut writer)?;
    if let Some(size) = expected_size {
        if written != size {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("blob {digest} size mismatch: expected {size}, got {written}"),
            ));
        }
    }
    writer.finish_pinned()
}

fn copy_image_from_store(
    src: &kiri_image::Store,
    dst: &kiri_image::Store,
    image: &kiri_image::Image,
) -> io::Result<(kiri_image::Image, Vec<kiri_image::store::Pin>)> {
    let mut pins = Vec::with_capacity(image.layers.len() + 3);
    pins.push(copy_blob(src, dst, &image.config_digest, None)?);
    for layer in &image.layers {
        pins.push(copy_blob(src, dst, &layer.digest, Some(layer.size))?);
    }
    if image.digest != image.config_digest && src.blob_path(&image.digest).is_ok_and(|p| p.is_file()) {
        pins.push(copy_blob(src, dst, &image.digest, None)?);
    }
    if let Some(ref idx) = image.index_digest {
        if src.blob_path(idx).is_ok_and(|p| p.is_file()) {
            pins.push(copy_blob(src, dst, idx, None)?);
        }
    }
    let mut copied = image.clone();
    for layer in &mut copied.layers {
        layer.diff_id = None;
        layer.unpacked_bytes = None;
    }
    dst.put_image(copied.clone())?;
    Ok((copied, pins))
}

fn resolve_image_in<F, R>(
    sandbox: &kiri_image::Store,
    main: Option<&kiri_image::Store>,
    name: &str,
    pull: F,
    restore: R,
) -> io::Result<(kiri_image::Image, Vec<kiri_image::store::Pin>)>
where
    F: FnOnce(&kiri_image::Store, &kiri_image::Reference) -> io::Result<kiri_image::Image>,
    R: FnOnce(&kiri_image::Store, &kiri_image::Image) -> Vec<kiri_image::store::Pin>,
{
    let reference = kiri_image::Reference::parse(name)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e.to_string()))?;
    let short = reference.short();
    let sandbox_found = sandbox.find_pinned(&short)?;
    let main_found = match main {
        Some(m) => m.find_pinned(&short)?,
        None => None,
    };

    if let Some((main_img, _main_pins)) = main_found {
        if let Some((sandbox_img, sandbox_pins)) = sandbox_found {
            if same_image_content(&sandbox_img, &main_img)
                && image_blobs_present(sandbox, &sandbox_img)
            {
                return Ok((sandbox_img, sandbox_pins));
            }
        }
        let main_store = main.expect("main_found implies main store is Some");
        let config_present = sandbox.blob_path(&main_img.config_digest).is_ok_and(|p| p.is_file())
            || main_store.blob_path(&main_img.config_digest).is_ok_and(|p| p.is_file());
        if !config_present {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "image '{}' exists in Kiri's image store, but its config blob {} is missing on the host (re-build, re-load, or re-pull it)",
                    short, main_img.config_digest
                ),
            ));
        }
        let restored_pins = match plan_evicted_restore(main_store, sandbox, &main_img)? {
            RestorePlan::NoneNeeded => Vec::new(),
            RestorePlan::Unrecoverable(missing_digest) => {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!(
                        "local image '{}' exists in Kiri's image store, but layer blob {} is missing on the host with no registry pull source (re-build or re-load it before using it in kiri box)",
                        short, missing_digest
                    ),
                ));
            }
            RestorePlan::Restore(restore_img) => {
                let pins = restore(sandbox, &restore_img);
                if let Some(still_missing) = main_img.layers.iter().find(|l| {
                    !sandbox.has_blob(&l.digest, l.size) && !main_store.has_blob(&l.digest, l.size)
                }) {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        format!(
                            "image '{}' exists in Kiri's image store, but evicted layer blob {} could not be restored from its registry (check network/auth or re-pull the base image)",
                            short, still_missing.digest
                        ),
                    ));
                }
                pins
            }
        };
        let (copied, mut pins) = copy_image_from_store(main_store, sandbox, &main_img)?;
        pins.extend(restored_pins);
        return Ok((copied, pins));
    }

    if let Some((sandbox_img, sandbox_pins)) = sandbox_found {
        if image_blobs_present(sandbox, &sandbox_img) {
            return Ok((sandbox_img, sandbox_pins));
        }
    }

    let pulled = pull(sandbox, &reference)?;
    let pins = sandbox.hold_image(&pulled);
    Ok((pulled, pins))
}

pub fn blob_path(digest: &str) -> io::Result<PathBuf> {
    let hex = digest
        .strip_prefix("sha256:")
        .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()));
    let hex = hex.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("bad layer digest {digest}")))?;
    Ok(blobs_dir()?.join(format!("{hex}.tar")))
}

/// Letters, digits, `-`, `_` and `.`, not starting with a dot.
pub fn valid_name(n: &str) -> bool {
    !n.is_empty()
        && !n.starts_with('.')
        && n.len() <= 64
        && n.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
}

pub fn load(name: &str) -> io::Result<Snapshot> {
    if !valid_name(name) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("bad snapshot name {name}")));
    }
    let b = std::fs::read(snapshots_dir()?.join(format!("{name}.json")))
        .map_err(|_| io::Error::new(io::ErrorKind::NotFound, format!("no snapshot {name}")))?;
    serde_json::from_slice(&b).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

pub fn save(s: &Snapshot) -> io::Result<()> {
    let dir = snapshots_dir()?;
    let tmp = dir.join(format!(".{}.json.new", s.name));
    std::fs::write(&tmp, serde_json::to_vec_pretty(s).map_err(io::Error::other)?)?;
    std::fs::rename(tmp, dir.join(format!("{}.json", s.name)))
}

pub fn list() -> io::Result<Vec<Snapshot>> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(snapshots_dir()?)?.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if let Some(name) = n.strip_suffix(".json").filter(|n| !n.starts_with('.'))
            && let Ok(s) = load(name)
        {
            out.push(s);
        }
    }
    out.sort_by_key(|s| s.created);
    Ok(out)
}

pub fn remove(name: &str) -> io::Result<()> {
    load(name)?;
    std::fs::remove_file(snapshots_dir()?.join(format!("{name}.json")))
}

/// Deletes blobs no snapshot and no box needs any more.
pub fn gc(boxes: &[BoxInfo]) -> io::Result<()> {
    let mut keep: HashSet<String> = HashSet::new();
    for s in list()? {
        keep.extend(s.layers);
    }
    for b in boxes {
        keep.extend(b.layers.iter().cloned());
    }
    for e in std::fs::read_dir(blobs_dir()?)?.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if let Some(hex) = n.strip_suffix(".tar")
            && !keep.contains(&format!("sha256:{hex}"))
        {
            let _ = std::fs::remove_file(e.path());
        }
    }
    Ok(())
}

pub fn size_of(layers: &[String]) -> u64 {
    layers
        .iter()
        .filter_map(|d| blob_path(d).ok())
        .filter_map(|p| p.metadata().ok())
        .map(|m| m.len())
        .sum()
}

// --- root-confined tar extraction & artifact policy gate -----------------------------------

fn open_dir_nofollow(parent_fd: i32, name: &CString) -> io::Result<OwnedFd> {
    // SAFETY: `parent_fd` is an open directory fd; `name` is a valid CString.
    let fd = unsafe {
        libc::openat(
            parent_fd,
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn ensure_dir_confined(root_fd: i32, components: &[CString]) -> io::Result<OwnedFd> {
    let dup = unsafe { libc::fcntl(root_fd, libc::F_DUPFD_CLOEXEC, 0) };
    if dup < 0 {
        return Err(io::Error::last_os_error());
    }
    let mut cur = unsafe { OwnedFd::from_raw_fd(dup) };
    for comp in components {
        let rc = unsafe { libc::mkdirat(cur.as_raw_fd(), comp.as_ptr(), 0o755) };
        if rc != 0 {
            let e = io::Error::last_os_error();
            if e.raw_os_error() != Some(libc::EEXIST) {
                return Err(e);
            }
        }
        cur = open_dir_nofollow(cur.as_raw_fd(), comp).map_err(|e| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("confined export refused non-directory/symlink component {:?}: {e}", comp),
            )
        })?;
    }
    Ok(cur)
}

fn clean_tar_components(path: &Path) -> io::Result<Vec<CString>> {
    let mut out = Vec::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::Normal(seg) => {
                let bytes = seg.as_bytes();
                if bytes.is_empty() || bytes.contains(&0) || bytes.contains(&b'/') {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("unsafe archive path component in {}", path.display()),
                    ));
                }
                let cs = CString::new(bytes).map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidData, "NUL byte in archive path")
                })?;
                out.push(cs);
            }
            Component::RootDir | Component::Prefix(_) | Component::ParentDir => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("archive path escapes root: {}", path.display()),
                ));
            }
        }
    }
    Ok(out)
}

/// Pure-Rust, root-confined tar extractor (`openat` + `O_NOFOLLOW` on every
/// directory and file component).
///
/// - Bounds the raw input stream so oversized PAX / GNU longname headers cannot
///   exhaust host memory.
/// - When `require_top` is `Some(expected)`, rejects ANY archive entry whose
///   first component does not match `expected` (prevents sibling overwrite).
/// - Rejects absolute paths, `..`, symlinks, hardlinks, FIFOs, devices, and
///   entries exceeding `limits`.
/// - Strips SUID/SGID/sticky bits (`mode & 0o0777`).
pub fn extract_tar_confined<R: Read>(
    reader: R,
    dest: &Path,
    require_top: Option<&str>,
    rename_top: Option<(&str, &str)>,
    limits: ExtractLimits,
) -> io::Result<ExtractReport> {
    std::fs::create_dir_all(dest)?;
    let dest_cs = CString::new(dest.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in destination path"))?;
    let root_raw = unsafe {
        libc::open(
            dest_cs.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if root_raw < 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "destination {} must be a real directory (not a symlink): {}",
                dest.display(),
                io::Error::last_os_error()
            ),
        ));
    }
    let root_fd = unsafe { OwnedFd::from_raw_fd(root_raw) };

    // Bound raw input stream (payload + bounded tar header overhead) so giant
    // PAX/GNU metadata records cannot OOM the host.
    let stream_cap = limits.max_total_bytes.saturating_add(16 << 20);
    let mut archive = tar::Archive::new(reader.take(stream_cap));
    let mut report = ExtractReport::default();
    let mut buf = vec![0u8; 64 * 1024];

    for entry_res in archive.entries()? {
        let mut entry = entry_res?;
        let etype = entry.header().entry_type();
        if etype.is_pax_global_extensions()
            || etype.is_pax_local_extensions()
            || etype.is_gnu_longname()
            || etype.is_gnu_longlink()
        {
            continue;
        }
        let raw_path = entry.path()?.into_owned();
        let mut comps = clean_tar_components(&raw_path)?;
        if comps.is_empty() {
            continue;
        }
        if let Some(expected_top) = require_top
            && comps[0].as_bytes() != expected_top.as_bytes()
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "archive entry {} is outside expected root {expected_top:?}",
                    raw_path.display()
                ),
            ));
        }
        if let Some((from_top, to_top)) = rename_top
            && comps[0].as_bytes() == from_top.as_bytes()
        {
            if to_top.is_empty() || to_top.contains('/') || to_top == "." || to_top == ".." {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unsafe rename target {to_top:?}"),
                ));
            }
            comps[0] = CString::new(to_top.as_bytes())
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in rename target"))?;
        }

        if etype.is_dir() {
            report.dirs += 1;
            if report.files + report.dirs > limits.max_files {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("archive exceeds maximum entry count ({})", limits.max_files),
                ));
            }
            let _ = ensure_dir_confined(root_fd.as_raw_fd(), &comps)?;
            continue;
        }
        if etype.is_symlink() || etype.is_hard_link() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "archive entry {} is a symlink/hardlink (forbidden by confined export)",
                    raw_path.display()
                ),
            ));
        }
        if !etype.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "archive entry {} is not a regular file or directory ({etype:?})",
                    raw_path.display()
                ),
            ));
        }

        report.files += 1;
        if report.files + report.dirs > limits.max_files {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("archive exceeds maximum entry count ({})", limits.max_files),
            ));
        }
        let declared_size = entry.size();
        if declared_size > limits.max_file_bytes {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "archive entry {} ({declared_size} B) exceeds max file size ({} B)",
                    raw_path.display(),
                    limits.max_file_bytes
                ),
            ));
        }
        let (leaf, parents) = comps.split_last().expect("non-empty");
        let parent_fd = ensure_dir_confined(root_fd.as_raw_fd(), parents)?;
        unsafe {
            let _ = libc::unlinkat(parent_fd.as_raw_fd(), leaf.as_ptr(), 0);
        }
        let mode = (entry.header().mode().unwrap_or(0o644) & 0o0777) as libc::mode_t;
        let fd = unsafe {
            libc::openat(
                parent_fd.as_raw_fd(),
                leaf.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                mode as libc::c_uint,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut out_file = File::from(unsafe { OwnedFd::from_raw_fd(fd) });
        let mut written_this_file: u64 = 0;
        loop {
            let n = entry.read(&mut buf)?;
            if n == 0 {
                break;
            }
            written_this_file = written_this_file.saturating_add(n as u64);
            report.bytes = report.bytes.saturating_add(n as u64);
            if written_this_file > limits.max_file_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("archive entry {} exceeded max file size", raw_path.display()),
                ));
            }
            if report.bytes > limits.max_total_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("archive exceeded max total size ({} B)", limits.max_total_bytes),
                ));
            }
            out_file.write_all(&buf[..n])?;
        }
    }

    Ok(report)
}

/// Publishes a single staged regular file or directory (`staged_item`, inside
/// a private `0700` staging directory) into `dest_dir/target_name` without
/// ever deleting unrelated pre-existing files in `dest_dir/target_name`:
/// - Single regular file: atomic `renameat` over `target_name` (refuses if
///   `target_name` is an existing directory or symlink).
/// - Directory: if `target_name` does not exist, atomic `renameat`; if it
///   already exists as a real directory (not a symlink), recursively merges
///   entries using `openat` + `O_NOFOLLOW`, preserving unrelated files.
pub fn merge_staged_into_dest(
    staged_item: &Path,
    dest_dir: &Path,
    target_name: &str,
) -> io::Result<()> {
    if target_name.is_empty() || target_name.contains('/') || target_name == "." || target_name == ".." {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unsafe destination name {target_name:?}"),
        ));
    }
    let staged_meta = std::fs::symlink_metadata(staged_item)?;
    // Canonicalize the user-chosen destination directory once so macOS symlinked
    // directories such as `/tmp` (-> `/private/tmp`) work cleanly, while every
    // component beneath `dest_dir` stays strictly confined via `openat` + `O_NOFOLLOW`.
    let canon_dest = std::fs::canonicalize(dest_dir).map_err(|e| {
        io::Error::new(
            e.kind(),
            format!("destination {} must be an existing directory: {e}", dest_dir.display()),
        )
    })?;
    let dest_cs = CString::new(canon_dest.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in destination path"))?;
    let dest_fd_raw = unsafe {
        libc::open(
            dest_cs.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if dest_fd_raw < 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("destination {} must be a real directory: {}", dest_dir.display(), io::Error::last_os_error()),
        ));
    }
    let dest_fd = unsafe { OwnedFd::from_raw_fd(dest_fd_raw) };
    let target_cs = CString::new(target_name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in target name"))?;

    let mut dst_st: libc::stat = unsafe { std::mem::zeroed() };
    let target_exists =
        unsafe { libc::fstatat(dest_fd.as_raw_fd(), target_cs.as_ptr(), &mut dst_st, libc::AT_SYMLINK_NOFOLLOW) }
            == 0;

    let staged_cs = CString::new(staged_item.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in staged path"))?;

    if staged_meta.is_file() {
        if target_exists {
            let ftype = dst_st.st_mode & libc::S_IFMT;
            if ftype == libc::S_IFDIR {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("cannot overwrite directory {} with a file", dest_dir.join(target_name).display()),
                ));
            }
            if ftype == libc::S_IFLNK {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("refusing to overwrite symlink {}", dest_dir.join(target_name).display()),
                ));
            }
        }
        // Atomic renameat into the already-opened O_NOFOLLOW destination fd.
        // SAFETY: valid CStrings and owned directory fd.
        if unsafe { libc::renameat(libc::AT_FDCWD, staged_cs.as_ptr(), dest_fd.as_raw_fd(), target_cs.as_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        return Ok(());
    }

    if staged_meta.is_dir() {
        if !target_exists {
            // SAFETY: valid CStrings and owned directory fd.
            if unsafe { libc::renameat(libc::AT_FDCWD, staged_cs.as_ptr(), dest_fd.as_raw_fd(), target_cs.as_ptr()) } != 0 {
                return Err(io::Error::last_os_error());
            }
            return Ok(());
        }
        let ftype = dst_st.st_mode & libc::S_IFMT;
        if ftype != libc::S_IFDIR {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("cannot merge directory onto non-directory {}", dest_dir.join(target_name).display()),
            ));
        }
        let sub_dst_fd = open_dir_nofollow(dest_fd.as_raw_fd(), &target_cs)?;
        merge_dir_into_fd(staged_item, &sub_dst_fd)?;
        return Ok(());
    }

    Err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        "staged entry is neither a regular file nor a directory",
    ))
}

fn merge_dir_into_fd(staged_dir: &Path, dst_dir_fd: &OwnedFd) -> io::Result<()> {
    let src_cs = CString::new(staged_dir.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in staged path"))?;
    let src_fd_raw = unsafe {
        libc::open(
            src_cs.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if src_fd_raw < 0 {
        return Err(io::Error::last_os_error());
    }
    let src_fd = unsafe { OwnedFd::from_raw_fd(src_fd_raw) };
    for entry in std::fs::read_dir(staged_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_cs = CString::new(name.as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "NUL in entry name"))?;
        let meta = std::fs::symlink_metadata(entry.path())?;
        if meta.is_dir() {
            let rc = unsafe { libc::mkdirat(dst_dir_fd.as_raw_fd(), name_cs.as_ptr(), 0o755) };
            if rc != 0 {
                let e = io::Error::last_os_error();
                if e.raw_os_error() != Some(libc::EEXIST) {
                    return Err(e);
                }
            }
            let sub_dst = open_dir_nofollow(dst_dir_fd.as_raw_fd(), &name_cs).map_err(|e| {
                io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("refusing to merge into symlink/non-directory {:?}: {e}", name),
                )
            })?;
            merge_dir_into_fd(&entry.path(), &sub_dst)?;
        } else if meta.is_file() {
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe {
                libc::fstatat(dst_dir_fd.as_raw_fd(), name_cs.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW)
            } == 0
            {
                let ft = st.st_mode & libc::S_IFMT;
                if ft == libc::S_IFDIR || ft == libc::S_IFLNK {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        format!("refusing to replace directory or symlink {:?} during copy-out merge", name),
                    ));
                }
            }
            // Atomic renameat from staged dir fd into destination dir fd.
            let rc = unsafe {
                libc::renameat(
                    src_fd.as_raw_fd(),
                    name_cs.as_ptr(),
                    dst_dir_fd.as_raw_fd(),
                    name_cs.as_ptr(),
                )
            };
            if rc != 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

/// Violation reported by [`check_exported_tree`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyViolation {
    pub path: String,
    pub reason: String,
}

const SECRET_PATTERNS: &[(&[u8], &str)] = &[
    (b"sk-ant-", "Anthropic API key pattern"),
    (b"sk-proj-", "OpenAI API key pattern"),
    (b"ghp_", "GitHub personal access token pattern"),
    (concat!("github_", "pat_").as_bytes(), "GitHub fine-grained token pattern"),
    (b"kiri-secret-", "sandbox secret placeholder"),
    (concat!("-----BEGIN ", "PRIVATE KEY-----").as_bytes(), "private key material"),
    (concat!("-----BEGIN RSA ", "PRIVATE KEY-----").as_bytes(), "RSA private key material"),
    (concat!("-----BEGIN OPENSSH ", "PRIVATE KEY-----").as_bytes(), "OpenSSH private key material"),
    (concat!("-----BEGIN EC ", "PRIVATE KEY-----").as_bytes(), "EC private key material"),
];

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

fn contains_aws_key_id(haystack: &[u8]) -> bool {
    if haystack.len() < 20 {
        return false;
    }
    for i in 0..=haystack.len() - 20 {
        if &haystack[i..i + 4] == b"AKIA"
            && haystack[i + 4..i + 20]
                .iter()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        {
            return true;
        }
    }
    false
}

/// Checks if a path (case-insensitively, for APFS safety) touches `.git`,
/// `.github/workflows`, `.gitlab-ci.yml`, or `.circleci`.
fn protected_path_reason(path: &str) -> Option<&'static str> {
    let lower = path.to_ascii_lowercase();
    let comps: Vec<&str> = lower.split('/').filter(|s| !s.is_empty()).collect();
    if comps.contains(&".git") {
        return Some("git metadata (.git) blocked by export diff policy");
    }
    if comps.contains(&".gitlab-ci.yml") {
        return Some("CI workflow file (.gitlab-ci.yml) blocked by export diff policy");
    }
    if comps.contains(&".circleci") {
        return Some("CI workflow directory (.circleci) blocked by export diff policy");
    }
    for w in comps.windows(2) {
        if w[0] == ".github" && w[1] == "workflows" {
            return Some("CI workflow file (.github/workflows) blocked by export diff policy");
        }
    }
    None
}

/// Streams raw bytes from `path` (regardless of size or non-UTF-8 content) in
/// overlapping chunks to detect secret patterns; fails closed on unreadable files.
fn scan_file_bytes_for_secrets(path: &Path, rel: &str, violations: &mut Vec<PolicyViolation>) {
    let mut f = match File::open(path) {
        Ok(f) => f,
        Err(e) => {
            violations.push(PolicyViolation {
                path: rel.to_owned(),
                reason: format!("unreadable file blocked by fail-closed export policy ({e})"),
            });
            return;
        }
    };
    let mut window = Vec::with_capacity(64 * 1024 + 128);
    let mut chunk = [0u8; 64 * 1024];
    let mut found_secret = false;
    let mut found_aws = false;
    loop {
        let n = match f.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                violations.push(PolicyViolation {
                    path: rel.to_owned(),
                    reason: format!("file read error blocked by fail-closed export policy ({e})"),
                });
                return;
            }
        };
        window.extend_from_slice(&chunk[..n]);
        if !found_secret {
            for (pat, label) in SECRET_PATTERNS {
                if contains_bytes(&window, pat) {
                    violations.push(PolicyViolation {
                        path: rel.to_owned(),
                        reason: format!("possible secret leak ({label})"),
                    });
                    found_secret = true;
                    break;
                }
            }
        }
        if !found_aws && contains_aws_key_id(&window) {
            violations.push(PolicyViolation {
                path: rel.to_owned(),
                reason: "possible secret leak (AWS access key ID)".into(),
            });
            found_aws = true;
        }
        if found_secret && found_aws {
            return;
        }
        // Keep last 128 bytes for cross-chunk pattern matching.
        if window.len() > 128 {
            let drain_to = window.len() - 128;
            window.drain(..drain_to);
        }
    }
}

/// Walks an exported directory tree (without following symlinks) and enforces
/// case-insensitive protected-path checks + fail-closed raw-byte secret scanning.
pub fn check_exported_tree(
    root: &Path,
    guest_source_path: Option<&str>,
) -> io::Result<Vec<PolicyViolation>> {
    let mut violations = Vec::new();
    if let Some(src) = guest_source_path
        && let Some(reason) = protected_path_reason(src)
    {
        violations.push(PolicyViolation {
            path: src.to_owned(),
            reason: reason.to_owned(),
        });
    }
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, rel_prefix)) = stack.pop() {
        for entry in std::fs::read_dir(&dir)? {
            let entry = entry?;
            let meta = std::fs::symlink_metadata(entry.path())?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let rel = if rel_prefix.is_empty() {
                name.clone()
            } else {
                format!("{rel_prefix}/{name}")
            };
            if meta.file_type().is_symlink() {
                violations.push(PolicyViolation {
                    path: rel,
                    reason: "symlink in exported artifact".into(),
                });
                continue;
            }
            if let Some(reason) = protected_path_reason(&rel) {
                violations.push(PolicyViolation {
                    path: rel.clone(),
                    reason: reason.to_owned(),
                });
                if meta.is_dir() {
                    continue;
                }
            }
            if meta.is_dir() {
                stack.push((entry.path(), rel));
                continue;
            }
            if !meta.is_file() {
                violations.push(PolicyViolation {
                    path: rel,
                    reason: "non-regular file in exported artifact".into(),
                });
                continue;
            }
            scan_file_bytes_for_secrets(&entry.path(), &rel, &mut violations);
        }
    }
    violations.sort_by(|a, b| a.path.cmp(&b.path).then(a.reason.cmp(&b.reason)));
    Ok(violations)
}

/// Copies a host folder into an isolated per-box scratch workspace (`--clone`
/// mode) using `openat` + `O_NOFOLLOW` on every directory and file so a
/// concurrent symlink swap cannot escape the source directory. Skips symlinks
/// and strips `.git/hooks` (case-insensitively).
pub fn clone_workspace(src: &Path, dst: &Path) -> io::Result<()> {
    let canonical_src = std::fs::canonicalize(src)?;
    let src_cs = CString::new(canonical_src.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in source path"))?;
    let src_fd = unsafe {
        libc::open(
            src_cs.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if src_fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let src_root = unsafe { OwnedFd::from_raw_fd(src_fd) };
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dst)?;
    copy_dir_fd_nofollow(&src_root, dst, false)?;
    Ok(())
}

fn copy_dir_fd_nofollow(src_dir_fd: &OwnedFd, cur_dst: &Path, inside_git: bool) -> io::Result<()> {
    // Duplicate fd for `fdopendir` so `src_dir_fd` stays owned by caller.
    let dup = unsafe { libc::fcntl(src_dir_fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
    if dup < 0 {
        return Err(io::Error::last_os_error());
    }
    let dirp = unsafe { libc::fdopendir(dup) };
    if dirp.is_null() {
        unsafe { libc::close(dup) };
        return Err(io::Error::last_os_error());
    }
    struct DirGuard(*mut libc::DIR);
    impl Drop for DirGuard {
        fn drop(&mut self) {
            unsafe { libc::closedir(self.0) };
        }
    }
    let _dg = DirGuard(dirp);

    loop {
        clear_errno();
        let ent = unsafe { libc::readdir(dirp) };
        if ent.is_null() {
            let err = io::Error::last_os_error();
            if err.raw_os_error().unwrap_or(0) != 0 {
                return Err(err);
            }
            break;
        }
        // SAFETY: `d_name` is a NUL-terminated C string inside `dirent`.
        let name_c = unsafe { std::ffi::CStr::from_ptr((*ent).d_name.as_ptr()) };
        let name_bytes = name_c.to_bytes();
        if name_bytes == b"." || name_bytes == b".." {
            continue;
        }
        let name_lossy = String::from_utf8_lossy(name_bytes);
        // Strip `.git/hooks` (case-insensitively) from cloned scratch workspace.
        if inside_git && name_lossy.eq_ignore_ascii_case("hooks") {
            continue;
        }
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstatat(src_dir_fd.as_raw_fd(), name_c.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
            continue;
        }
        let ftype = st.st_mode & libc::S_IFMT;
        let dst_path = cur_dst.join(std::ffi::OsStr::from_bytes(name_bytes));
        if ftype == libc::S_IFDIR {
            let sub_fd = unsafe {
                libc::openat(
                    src_dir_fd.as_raw_fd(),
                    name_c.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if sub_fd < 0 {
                continue;
            }
            let sub_owned = unsafe { OwnedFd::from_raw_fd(sub_fd) };
            std::fs::create_dir_all(&dst_path)?;
            let next_git = inside_git || name_lossy.eq_ignore_ascii_case(".git");
            copy_dir_fd_nofollow(&sub_owned, &dst_path, next_git)?;
        } else if ftype == libc::S_IFREG {
            let file_fd = unsafe {
                libc::openat(
                    src_dir_fd.as_raw_fd(),
                    name_c.as_ptr(),
                    libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if file_fd < 0 {
                continue;
            }
            let mut src_f = File::from(unsafe { OwnedFd::from_raw_fd(file_fd) });
            // Re-verify opened fd is a regular file (never a FIFO/device).
            let mut fst: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe { libc::fstat(src_f.as_raw_fd(), &mut fst) } != 0
                || (fst.st_mode & libc::S_IFMT) != libc::S_IFREG
            {
                continue;
            }
            let mode = (fst.st_mode & 0o0777) as u32;
            let mut dst_f = OpenOptions::new()
                .create_new(true)
                .write(true)
                .open(&dst_path)?;
            use std::os::unix::fs::PermissionsExt;
            let _ = dst_f.set_permissions(std::fs::Permissions::from_mode(mode));
            io::copy(&mut src_f, &mut dst_f)?;
        }
        // Symlinks, FIFOs, sockets, and device nodes are intentionally skipped in `--clone`.
    }
    Ok(())
}

/// Packs a snapshot and its blobs into one tar file using pure-Rust `tar::Builder`.
pub fn export(name: &str, file: &Path) -> io::Result<()> {
    let s = load(name)?;
    let root = snapshots_dir()?;
    let json_path = root.join(format!("{name}.json"));
    let mut layers = Vec::with_capacity(s.layers.len());
    for d in &s.layers {
        let p = blob_path(d)?;
        if !p.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("snapshot {name} is missing its layer {d}"),
            ));
        }
        layers.push(p);
    }
    write_replacing(file, |out| {
        let mut builder = tar::Builder::new(out);
        builder.sparse(false);
        builder.append_path_with_name(&json_path, format!("{name}.json"))?;
        for p in &layers {
            let rel = format!("blobs/{}", p.file_name().unwrap_or_default().to_string_lossy());
            builder.append_path_with_name(p, rel)?;
        }
        builder.finish()
    })
}

/// Writes `file` through a sibling temporary that replaces it only once
/// `write` succeeded, so an earlier file survives a failure. A pipe or a
/// device is written to directly.
fn write_replacing(file: &Path, write: impl FnOnce(&File) -> io::Result<()>) -> io::Result<()> {
    if std::fs::metadata(file).is_ok_and(|m| !m.is_file()) {
        return write(&OpenOptions::new().write(true).open(file)?);
    }
    let mut tmp = file.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp);
    let out = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
    let res = write(&out).and_then(|()| std::fs::rename(&tmp, file));
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// Unpacks a file made by `export` using pure-Rust confined extraction; `name`
/// renames the snapshot.
pub fn import(file: &Path, name: Option<&str>) -> io::Result<Snapshot> {
    let tmp = private_dir(snapshots_dir()?.join(format!(".import-{}", std::process::id())))?;
    let result = (|| {
        let f = File::open(file)?;
        extract_tar_confined(
            f,
            &tmp,
            None,
            None,
            ExtractLimits {
                max_files: 1024,
                max_total_bytes: 16 << 30,
                max_file_bytes: 8 << 30,
            },
        )?;
        let json = std::fs::read_dir(&tmp)?
            .flatten()
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|x| x == "json"))
            .ok_or_else(|| io::Error::other(format!("{} has no snapshot in it", file.display())))?;
        let mut s: Snapshot = serde_json::from_slice(&std::fs::read(&json)?)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        if let Some(n) = name {
            s.name = n.to_owned();
        }
        if !valid_name(&s.name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("bad snapshot name {}", s.name),
            ));
        }
        if load(&s.name).is_ok() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("a snapshot named {} exists", s.name),
            ));
        }
        for d in &s.layers {
            let dest = blob_path(d)?;
            let src = tmp.join("blobs").join(dest.file_name().unwrap());
            if digest_file(&src)? != *d {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("layer {d} in {} is damaged", file.display()),
                ));
            }
            if !dest.exists() {
                std::fs::rename(&src, &dest)?;
            }
        }
        save(&s)?;
        Ok(s)
    })();
    let _ = std::fs::remove_dir_all(&tmp);
    result
}

pub fn digest_file(p: &Path) -> io::Result<String> {
    use sha2::{Digest, Sha256};
    let mut f = File::open(p)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(format!(
        "sha256:{}",
        h.finalize().iter().map(|b| format!("{b:02x}")).collect::<String>()
    ))
}

pub fn volume(name: &str) -> io::Result<PathBuf> {
    if !valid_name(name) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("bad volume name {name}")));
    }
    let vols = std::fs::canonicalize(volumes_dir()?)?;
    let target = vols.join(name);
    if let Ok(md) = std::fs::symlink_metadata(&target)
        && md.file_type().is_symlink()
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("refusing symlinked volume {name}"),
        ));
    }
    private_dir(target)
}

#[cfg(target_os = "linux")]
fn clear_errno() {
    // SAFETY: thread-local errno pointer on Linux (glibc and musl).
    unsafe { *libc::__errno_location() = 0 };
}

#[cfg(target_os = "macos")]
#[allow(dead_code)]
fn clear_errno() {
    // SAFETY: thread-local errno pointer on macOS.
    unsafe { *libc::__error() = 0 };
}

/// Recursively chowns a box-private directory tree (such as a `--clone`
/// workspace or agent settings volume) to `uid:gid` using `openat` + `O_NOFOLLOW`
/// and `fchown` / `fchownat(AT_SYMLINK_NOFOLLOW)` so symlinks are never followed.
/// Used on Linux/WSL so non-root box users (`node`, uid 1000) can read and write
/// their isolated workspace and settings without relaxing directory permissions.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn chown_tree_nofollow(root: &Path, uid: u32, gid: u32) -> io::Result<()> {
    let cs = CString::new(root.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"))?;
    let fd = unsafe {
        libc::open(
            cs.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let root_fd = unsafe { OwnedFd::from_raw_fd(fd) };
    chown_dir_fd_nofollow(&root_fd, uid, gid)
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn chown_dir_fd_nofollow(dir_fd: &OwnedFd, uid: u32, gid: u32) -> io::Result<()> {
    if unsafe { libc::fchown(dir_fd.as_raw_fd(), uid, gid) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let dup = unsafe { libc::fcntl(dir_fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
    if dup < 0 {
        return Err(io::Error::last_os_error());
    }
    let dirp = unsafe { libc::fdopendir(dup) };
    if dirp.is_null() {
        unsafe { libc::close(dup) };
        return Err(io::Error::last_os_error());
    }
    struct DirGuard(*mut libc::DIR);
    impl Drop for DirGuard {
        fn drop(&mut self) {
            unsafe { libc::closedir(self.0) };
        }
    }
    let _dg = DirGuard(dirp);
    loop {
        clear_errno();
        let ent = unsafe { libc::readdir(dirp) };
        if ent.is_null() {
            let err = io::Error::last_os_error();
            if err.raw_os_error().unwrap_or(0) != 0 {
                return Err(err);
            }
            break;
        }
        let name_c = unsafe { std::ffi::CStr::from_ptr((*ent).d_name.as_ptr()) };
        let bytes = name_c.to_bytes();
        if bytes == b"." || bytes == b".." {
            continue;
        }
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe {
            libc::fstatat(dir_fd.as_raw_fd(), name_c.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW)
        } != 0
        {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::NotFound {
                continue;
            }
            return Err(err);
        }
        let ftype = st.st_mode & libc::S_IFMT;
        if ftype == libc::S_IFDIR {
            let sub_raw = unsafe {
                libc::openat(
                    dir_fd.as_raw_fd(),
                    name_c.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if sub_raw < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::NotFound {
                    continue;
                }
                return Err(err);
            }
            let sub_fd = unsafe { OwnedFd::from_raw_fd(sub_raw) };
            chown_dir_fd_nofollow(&sub_fd, uid, gid)?;
        } else if ftype == libc::S_IFREG || ftype == libc::S_IFLNK {
            if unsafe {
                libc::fchownat(
                    dir_fd.as_raw_fd(),
                    name_c.as_ptr(),
                    uid,
                    gid,
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            } != 0
            {
                let err = io::Error::last_os_error();
                if err.kind() != io::ErrorKind::NotFound {
                    return Err(err);
                }
            }
        }
    }
    Ok(())
}

pub fn volumes() -> io::Result<Vec<(String, PathBuf)>> {
    let vols = std::fs::canonicalize(volumes_dir()?)?;
    let mut v: Vec<_> = std::fs::read_dir(&vols)?
        .flatten()
        .filter(|e| {
            e.file_type().is_ok_and(|t| t.is_dir() && !t.is_symlink())
        })
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .collect();
    v.sort();
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_tar_bytes(add: impl FnOnce(&mut tar::Builder<Vec<u8>>)) -> Vec<u8> {
        let mut b = tar::Builder::new(Vec::new());
        add(&mut b);
        b.into_inner().unwrap()
    }

    #[test]
    fn names() {
        assert!(valid_name("base-1.2_x"));
        assert!(!valid_name(""));
        assert!(!valid_name(".hidden"));
        assert!(!valid_name("a/b"));
        assert!(!valid_name("../x"));
    }

    #[test]
    fn blob_paths_only_take_real_digests() {
        assert!(blob_path("sha256:../../etc").is_err());
        assert!(blob_path("md5:00").is_err());
    }

    #[test]
    fn confined_extract_rejects_traversal_symlinks_siblings_and_oversized() {
        let base = std::env::temp_dir().join(format!("kiri-box-extract-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        let good = build_tar_bytes(|b| {
            let mut h = tar::Header::new_gnu();
            h.set_size(5);
            h.set_mode(0o6755);
            h.set_cksum();
            b.append_data(&mut h, "sub/hello.txt", &b"world"[..]).unwrap();
        });
        let dst1 = base.join("good");
        let rep = extract_tar_confined(&good[..], &dst1, Some("sub"), None, ExtractLimits::default()).unwrap();
        assert_eq!(rep.files, 1);
        assert_eq!(std::fs::read(dst1.join("sub/hello.txt")).unwrap(), b"world");
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dst1.join("sub/hello.txt")).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode & 0o6000, 0, "SUID/SGID must be stripped");

        // Unexpected top-level sibling (`.zshrc`) rejected when `require_top` is set!
        let sibling = build_tar_bytes(|b| {
            let mut h = tar::Header::new_gnu();
            h.set_size(4);
            h.set_mode(0o644);
            h.set_cksum();
            b.append_data(&mut h, ".zshrc", &b"pwn\n"[..]).unwrap();
        });
        let dst_sib = base.join("sib");
        assert!(extract_tar_confined(&sibling[..], &dst_sib, Some("out"), None, ExtractLimits::default()).is_err());
        assert!(!dst_sib.join(".zshrc").exists());

        // Zip-Slip (`../escape.txt`) rejected.
        let mut raw_hdr = tar::Header::new_gnu();
        raw_hdr.set_size(4);
        raw_hdr.set_mode(0o644);
        raw_hdr.as_gnu_mut().unwrap().name[..13].copy_from_slice(b"../escape.txt");
        raw_hdr.set_cksum();
        let mut slip = Vec::new();
        slip.extend_from_slice(raw_hdr.as_bytes());
        slip.extend_from_slice(b"evil");
        slip.resize(slip.len() + (512 - 4) + 1024, 0);
        let dst2 = base.join("slip");
        assert!(extract_tar_confined(&slip[..], &dst2, None, None, ExtractLimits::default()).is_err());
        assert!(!base.join("escape.txt").exists());

        // Symlink, hardlink, FIFO, oversized, and symlink trap all rejected.
        let sym = build_tar_bytes(|b| {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Symlink);
            h.set_size(0);
            h.set_cksum();
            b.append_link(&mut h, "out/leak", "/etc/passwd").unwrap();
        });
        assert!(extract_tar_confined(&sym[..], &base.join("sym"), None, None, ExtractLimits::default()).is_err());

        let hard = build_tar_bytes(|b| {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Link);
            h.set_size(0);
            h.set_cksum();
            b.append_link(&mut h, "link.txt", "target.txt").unwrap();
        });
        assert!(extract_tar_confined(&hard[..], &base.join("hard"), None, None, ExtractLimits::default()).is_err());

        let fifo = build_tar_bytes(|b| {
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(tar::EntryType::Fifo);
            h.set_size(0);
            h.set_cksum();
            b.append_data(&mut h, "pipe", &[][..]).unwrap();
        });
        assert!(extract_tar_confined(&fifo[..], &base.join("fifo"), None, None, ExtractLimits::default()).is_err());

        let small = ExtractLimits { max_files: 10, max_total_bytes: 3, max_file_bytes: 3 };
        assert!(extract_tar_confined(&good[..], &base.join("big"), None, None, small).is_err());

        let dst7 = base.join("trap");
        let outside = base.join("outside");
        std::fs::create_dir_all(&dst7).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, dst7.join("sub")).unwrap();
        assert!(extract_tar_confined(&good[..], &dst7, None, None, ExtractLimits::default()).is_err());
        assert!(!outside.join("hello.txt").exists());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn export_diff_policy_catches_case_variants_git_config_binary_secrets_and_unreadable() {
        use std::os::unix::fs::PermissionsExt;

        let base = std::env::temp_dir().join(format!("kiri-box-policy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join(".github/Workflows")).unwrap();
        std::fs::create_dir_all(base.join(".GIT")).unwrap();
        std::fs::create_dir_all(base.join("src")).unwrap();

        std::fs::write(base.join(".github/Workflows/ci.yml"), "name: pwn\n").unwrap();
        std::fs::write(base.join(".GIT/config"), "[core]\n\tfsmonitor = evil\n").unwrap();
        // Non-UTF-8 binary file with real secret + second AKIA match after decoy.
        let mut bin = vec![0xff, 0xfe, 0x00];
        bin.extend_from_slice(b"AKIA_not_a_key then AKIAIOSFODNN7EXAMPLE and sk-ant-api03-secret");
        std::fs::write(base.join("src/bin.dat"), &bin).unwrap();
        // Mode 000 unreadable file must fail closed.
        let unreadable = base.join("src/locked.txt");
        std::fs::write(&unreadable, b"hidden").unwrap();
        std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();

        let v = check_exported_tree(&base, Some("/work/.git")).unwrap();
        // Restore permissions before cleanup.
        let _ = std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o644));

        assert!(v.iter().any(|x| x.path == "/work/.git"), "direct .git export must be flagged: {v:?}");
        assert!(v.iter().any(|x| x.path.contains(".github/Workflows")), "case-variant workflow: {v:?}");
        assert!(v.iter().any(|x| x.path.contains(".GIT")), "case-variant .GIT: {v:?}");
        assert!(v.iter().any(|x| x.path.contains("src/bin.dat") && x.reason.contains("Anthropic")), "binary secret: {v:?}");
        assert!(v.iter().any(|x| x.path.contains("src/bin.dat") && x.reason.contains("AWS")), "second AKIA match: {v:?}");
        assert!(v.iter().any(|x| x.path.contains("src/locked.txt") && x.reason.contains("unreadable")), "unreadable fail-closed: {v:?}");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn merge_staged_preserves_unrelated_files_and_refuses_symlinks() {
        let base = std::env::temp_dir().join(format!("kiri-box-merge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dest = base.join("home");
        let existing_docs = dest.join("Documents");
        let staged = base.join("staging/Documents");
        std::fs::create_dir_all(existing_docs.join("sub")).unwrap();
        std::fs::create_dir_all(staged.join("sub")).unwrap();

        std::fs::write(existing_docs.join("keep-me.txt"), b"important host file").unwrap();
        std::fs::write(existing_docs.join("sub/old.txt"), b"old").unwrap();
        std::fs::write(staged.join("sub/old.txt"), b"updated").unwrap();
        std::fs::write(staged.join("new.txt"), b"from-box").unwrap();

        merge_staged_into_dest(&staged, &dest, "Documents").unwrap();

        // Pre-existing unrelated file MUST still exist untouched!
        assert_eq!(std::fs::read(existing_docs.join("keep-me.txt")).unwrap(), b"important host file");
        assert_eq!(std::fs::read(existing_docs.join("sub/old.txt")).unwrap(), b"updated");
        assert_eq!(std::fs::read(existing_docs.join("new.txt")).unwrap(), b"from-box");

        // Copying into a symlinked destination directory (such as `/tmp` -> `/private/tmp`
        // on macOS) MUST succeed, while symlinks INSIDE the destination are still refused.
        let link_dest = base.join("tmp-link");
        std::os::unix::fs::symlink(&dest, &link_dest).unwrap();
        let staged_file = base.join("staging/hello.txt");
        std::fs::write(&staged_file, b"via-symlinked-dest").unwrap();
        merge_staged_into_dest(&staged_file, &link_dest, "hello.txt").unwrap();
        assert_eq!(std::fs::read(dest.join("hello.txt")).unwrap(), b"via-symlinked-dest");

        // Refuses merging over a symlinked directory target.
        let outside = base.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, dest.join("LinkDir")).unwrap();
        let staged2 = base.join("staging2/LinkDir");
        std::fs::create_dir_all(&staged2).unwrap();
        std::fs::write(staged2.join("evil.txt"), b"x").unwrap();
        assert!(merge_staged_into_dest(&staged2, &dest, "LinkDir").is_err());
        assert!(!outside.join("evil.txt").exists());

        let _ = std::fs::remove_dir_all(&base);
    }

    fn make_test_image_layers(
        store: &kiri_image::Store,
        name: &str,
        platform: &str,
        layers_spec: &[(&[u8], Option<&str>, Option<&str>)],
        local_only: bool,
        index_digest: Option<String>,
    ) -> kiri_image::Image {
        let mut layers = Vec::new();
        let mut diff_ids = Vec::new();
        let mut total_size = 0u64;
        for (bytes, source, diff_id_opt) in layers_spec {
            let digest = store.put_blob(bytes).unwrap();
            diff_ids.push(format!("\"{digest}\""));
            total_size += bytes.len() as u64;
            let mut layer = kiri_image::store::Layer::new(
                digest.clone(),
                bytes.len() as u64,
                "application/vnd.oci.image.layer.v1.tar".into(),
            );
            layer.source = source.map(str::to_owned);
            layer.diff_id = diff_id_opt.map(str::to_owned);
            layers.push(layer);
        }
        let arch = platform.split('/').nth(1).unwrap_or("amd64");
        let cfg_json = format!(
            r#"{{"architecture":"{arch}","os":"linux","config":{{}},"rootfs":{{"type":"layers","diff_ids":[{}]}}}}"#,
            diff_ids.join(",")
        );
        let config_digest = store.put_blob(cfg_json.as_bytes()).unwrap();
        let digest = if local_only {
            config_digest.clone()
        } else {
            store
                .put_blob(
                    format!(r#"{{"schemaVersion":2,"platform":"{platform}","config":"{config_digest}"}}"#)
                        .as_bytes(),
                )
                .unwrap()
        };
        let img = kiri_image::Image {
            name: name.to_owned(),
            digest,
            index_digest,
            config_digest,
            layers,
            size: total_size,
            platform: platform.to_owned(),
            created: String::new(),
            pulled_at: 1,
            config: Default::default(),
            mirror: None,
        };
        store.put_image(img.clone()).unwrap();
        img
    }

    #[test]
    fn resolve_image_copies_local_restores_evicted_cross_repo_built_and_cross_arch() {
        let base = std::env::temp_dir().join(format!("kiri-box-imgres-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let sandbox = kiri_image::Store::open(base.join("sandbox")).unwrap();
        let main = kiri_image::Store::open(base.join("main")).unwrap();

        let no_pull = |_: &kiri_image::Store, _: &kiri_image::Reference| -> io::Result<kiri_image::Image> {
            unreachable!("local/main-store image must never fall through to registry pull")
        };
        let no_restore = |_: &kiri_image::Store, _: &kiri_image::Image| -> Vec<kiri_image::store::Pin> {
            unreachable!("restore must not run when blobs are present or unrecoverable")
        };

        // 1. Local-only image in main store is copied into sandbox-store without pulling or restoring.
        let v1 = make_test_image_layers(&main, "myapp:latest", "linux/amd64", &[(b"layer-v1-bytes", None, None)], true, None);
        let (resolved, _pins) =
            resolve_image_in(&sandbox, Some(&main), "myapp", no_pull, no_restore).unwrap();
        assert_eq!(resolved.config_digest, v1.config_digest);
        assert!(image_blobs_present(&sandbox, &resolved));

        // 2. Rebuilding the local image in main updates sandbox-store automatically.
        let v2 = make_test_image_layers(&main, "myapp:latest", "linux/amd64", &[(b"layer-v2-rebuilt", None, None)], true, None);
        assert_ne!(v1.config_digest, v2.config_digest);
        let (resolved2, _pins2) =
            resolve_image_in(&sandbox, Some(&main), "myapp:latest", no_pull, no_restore).unwrap();
        assert_eq!(resolved2.config_digest, v2.config_digest);
        assert!(image_blobs_present(&sandbox, &resolved2));

        // 3. Local-only image with missing host blob and no registry source fails closed.
        let broken = make_test_image_layers(&main, "brokenapp:latest", "linux/amd64", &[(b"broken-layer", None, None)], true, None);
        std::fs::remove_file(main.blob_path(&broken.layers[0].digest).unwrap()).unwrap();
        let err =
            resolve_image_in(&sandbox, Some(&main), "brokenapp:latest", no_pull, no_restore)
                .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);

        // 4. Cross-repo retagged image on an evicted pulled base (`docker pull alpine;
        // docker tag alpine mybase:dev`) has `repo_digest() == None` but keeps `layer.source`.
        let base_bytes = b"evicted-alpine-base-layer";
        let pulled_base = make_test_image_layers(
            &main,
            "alpine:latest",
            "linux/amd64",
            &[(base_bytes, Some("docker.io/library/alpine"), Some("sha256:0000000000000000000000000000000000000000000000000000000000000001"))],
            false,
            Some("sha256:1111111111111111111111111111111111111111111111111111111111111111".into()),
        );
        let retagged = pulled_base.tagged("mybase:dev".into());
        assert!(retagged.repo_digest().is_none(), "cross-repo tag clears repo_digest");
        main.put_image(retagged.clone()).unwrap();
        std::fs::remove_file(main.blob_path(&pulled_base.layers[0].digest).unwrap()).unwrap();

        let mut restored_layers = Vec::new();
        let (got_retag, _pins3) = resolve_image_in(
            &sandbox,
            Some(&main),
            "mybase:dev",
            no_pull,
            |dst, img| {
                for l in &img.layers {
                    assert_eq!(l.source.as_deref(), Some("docker.io/library/alpine"));
                    assert!(l.diff_id.is_some());
                    restored_layers.push(l.digest.clone());
                    let d = dst.put_blob(base_bytes).unwrap();
                    assert_eq!(d, l.digest);
                }
                dst.hold_image(img)
            },
        )
        .unwrap();
        assert_eq!(restored_layers, vec![pulled_base.layers[0].digest.clone()]);
        assert_eq!(got_retag.name, "mybase:dev");
        assert_eq!(got_retag.config_digest, retagged.config_digest);
        assert!(image_blobs_present(&sandbox, &got_retag));

        // 5. Built image (`FROM alpine` + `RUN`) on an evicted base has `source: None` and
        // `diff_id: None` on every layer, so the resolver inherits the base layer's pull
        // source from sibling `alpine:latest` in `main` and restores ONLY the evicted base.
        let base2_bytes = b"evicted-base-for-build";
        let top_bytes = b"local-run-layer-bytes";
        let sibling = make_test_image_layers(
            &main,
            "ubuntu:24.04",
            "linux/amd64",
            &[(base2_bytes, Some("docker.io/library/ubuntu"), Some("sha256:0000000000000000000000000000000000000000000000000000000000000002"))],
            false,
            None,
        );
        let built = make_test_image_layers(
            &main,
            "mybuild:latest",
            "linux/amd64",
            &[(base2_bytes, None, None), (top_bytes, None, None)],
            true,
            None,
        );
        std::fs::remove_file(main.blob_path(&sibling.layers[0].digest).unwrap()).unwrap();

        let mut build_restored = Vec::new();
        let (got_built, _pins4) = resolve_image_in(
            &sandbox,
            Some(&main),
            "mybuild:latest",
            no_pull,
            |dst, img| {
                assert_eq!(img.layers.len(), 1, "only the evicted base layer must be restored");
                assert_eq!(img.layers[0].source.as_deref(), Some("docker.io/library/ubuntu"));
                assert!(img.layers[0].diff_id.is_some());
                build_restored.push(img.layers[0].digest.clone());
                let d = dst.put_blob(base2_bytes).unwrap();
                assert_eq!(d, img.layers[0].digest);
                dst.hold_image(img)
            },
        )
        .unwrap();
        assert_eq!(build_restored, vec![sibling.layers[0].digest.clone()]);
        assert_eq!(got_built.config_digest, built.config_digest);
        assert!(image_blobs_present(&sandbox, &got_built));

        // 6. Cross-arch evicted image (`linux/amd64` with multi-arch `index_digest`) restores
        // exact layer digest and preserves `platform`, `digest`, and `index_digest` (never
        // re-pulling with `Platform::host_linux()`).
        let amd64_bytes = b"evicted-amd64-only-layer";
        let cross_arch = make_test_image_layers(
            &main,
            "cross:1.0",
            "linux/amd64",
            &[(amd64_bytes, Some("docker.io/library/cross"), Some("sha256:0000000000000000000000000000000000000000000000000000000000000003"))],
            false,
            Some("sha256:2222222222222222222222222222222222222222222222222222222222222222".into()),
        );
        std::fs::remove_file(main.blob_path(&cross_arch.layers[0].digest).unwrap()).unwrap();
        let (got_cross, _pins5) = resolve_image_in(
            &sandbox,
            Some(&main),
            "cross:1.0",
            no_pull,
            |dst, img| {
                let d = dst.put_blob(amd64_bytes).unwrap();
                assert_eq!(d, img.layers[0].digest);
                dst.hold_image(img)
            },
        )
        .unwrap();
        assert_eq!(got_cross.platform, "linux/amd64");
        assert_eq!(got_cross.digest, cross_arch.digest);
        assert_eq!(got_cross.index_digest, cross_arch.index_digest);
        assert_eq!(got_cross.config_digest, cross_arch.config_digest);

        // 7. Subsequent call hits sandbox-store fast path without pulling or restoring.
        let (cached, _pins6) =
            resolve_image_in(&sandbox, Some(&main), "cross:1.0", no_pull, no_restore).unwrap();
        assert_eq!(cached.config_digest, got_cross.config_digest);

        // 8. If restore fails (e.g. offline), resolve fails closed and never falls through to pull.
        let offline_bytes = b"offline-evicted-layer";
        let offline_img = make_test_image_layers(
            &main,
            "offline:1.0",
            "linux/amd64",
            &[(offline_bytes, Some("docker.io/library/offline"), Some("sha256:0000000000000000000000000000000000000000000000000000000000000004"))],
            false,
            None,
        );
        std::fs::remove_file(main.blob_path(&offline_img.layers[0].digest).unwrap()).unwrap();
        let err = resolve_image_in(
            &sandbox,
            Some(&main),
            "offline:1.0",
            no_pull,
            |_, _| Vec::new(),
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);

        let _ = std::fs::remove_dir_all(&base);
    }
}

#[cfg(test)]
mod audit_tests {
    use super::*;

    #[test]
    fn a_failed_write_keeps_the_earlier_file() {
        let dir = std::env::temp_dir().join(format!("kiri-write-replacing-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("backup.tar");
        std::fs::write(&f, b"good old backup").unwrap();
        let r = write_replacing(&f, |mut out| {
            out.write_all(b"partial")?;
            Err(io::Error::other("layer missing"))
        });
        assert!(r.is_err());
        assert_eq!(std::fs::read(&f).unwrap(), b"good old backup");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no temporary is left");
        write_replacing(&f, |mut out| out.write_all(b"new")).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"new");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
