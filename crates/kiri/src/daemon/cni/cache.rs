//! Atomic per-pod CNI cache at `/var/lib/kiri/cni/<pod-id>.json` (Piece 4b-2).
//!
//! Mode 0600, written to a sibling `O_CREAT|O_EXCL|O_NOFOLLOW` temp file,
//! fsynced, atomically renamed, and parent-dir fsynced so a torn write or
//! power loss never corrupts an existing cache entry.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const DEFAULT_CACHE_DIR: &str = "/var/lib/kiri/cni";
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Cached CNI ADD state for one pod, used by DEL (including after reboot).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CacheEntry {
    pub network_name: String,
    pub cni_version: String,
    /// Exact conflist bytes passed to ADD, kept verbatim for DEL.
    pub config_bytes: String,
    pub cni_args: String,
    pub runtime_config: Value,
    pub netns: String,
    /// Exact raw bytes returned by the final ADD plugin (m2).
    pub raw_result: String,
}

pub fn validate_pod_id(pod_id: &str) -> io::Result<()> {
    let ok = !pod_id.is_empty()
        && pod_id.len() <= 128
        && pod_id.as_bytes()[0].is_ascii_alphanumeric()
        && pod_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        && !pod_id.contains("..");
    if ok {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid pod id for CNI cache: {pod_id:?}"),
        ))
    }
}

pub fn entry_path(dir: &Path, pod_id: &str) -> io::Result<PathBuf> {
    validate_pod_id(pod_id)?;
    Ok(dir.join(format!("{pod_id}.json")))
}

fn ensure_cache_dir(dir: &Path) -> io::Result<()> {
    if let Ok(meta) = fs::symlink_metadata(dir) {
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("CNI cache dir {} is not a real directory", dir.display()),
            ));
        }
        return Ok(());
    }
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

/// Atomically write `entry` to `<dir>/<pod-id>.json` (mode 0600, fsynced).
pub fn write(dir: &Path, pod_id: &str, entry: &CacheEntry) -> io::Result<()> {
    write_inner(dir, pod_id, entry, |_| Ok(()))
}

fn write_inner(
    dir: &Path,
    pod_id: &str,
    entry: &CacheEntry,
    after_partial_write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    let target = entry_path(dir, pod_id)?;
    ensure_cache_dir(dir)?;
    let bytes = serde_json::to_vec(entry)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("encode CNI cache: {e}")))?;

    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{pod_id}.{}.{seq}.tmp", std::process::id()));
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&tmp)?;

    let write_res = (|| -> io::Result<()> {
        let half = bytes.len() / 2;
        f.write_all(&bytes[..half])?;
        after_partial_write(&mut f)?;
        f.write_all(&bytes[half..])?;
        f.sync_all()?;
        Ok(())
    })();
    drop(f);
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    if let Ok(d) = File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// Read `<dir>/<pod-id>.json` without following symlinks; returns `Ok(None)` if absent.
pub fn read(dir: &Path, pod_id: &str) -> io::Result<Option<CacheEntry>> {
    let path = entry_path(dir, pod_id)?;
    let mut f = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut buf = Vec::new();
    io::Read::read_to_end(&mut f, &mut buf)?;
    let entry: CacheEntry = serde_json::from_slice(&buf)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("decode CNI cache: {e}")))?;
    Ok(Some(entry))
}

/// Remove `<dir>/<pod-id>.json`; succeeds if already absent.
pub fn remove(dir: &Path, pod_id: &str) -> io::Result<()> {
    let path = entry_path(dir, pod_id)?;
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// List pod IDs currently cached in `dir`, ignoring temp files and symlinks.
pub fn list_pod_ids(dir: &Path) -> io::Result<Vec<String>> {
    let rd = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut ids = Vec::new();
    for item in rd {
        let item = item?;
        if item.file_type()?.is_symlink() || !item.file_type()?.is_file() {
            continue;
        }
        let name = item.file_name();
        let Some(s) = name.to_str() else { continue };
        if s.starts_with('.') { continue; }
        let Some(pod_id) = s.strip_suffix(".json") else { continue };
        if validate_pod_id(pod_id).is_ok() {
            ids.push(pod_id.to_string());
        }
    }
    ids.sort();
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::cni::result::RawResult;

    fn mk_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!(
            "kiri-cni-cache-{tag}-{}-{}",
            std::process::id(),
            TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&p);
        p
    }

    fn sample_031_entry(raw_result: &str) -> CacheEntry {
        CacheEntry {
            network_name: "cilium".into(),
            cni_version: "0.3.1".into(),
            config_bytes: r#"{"cniVersion":"0.3.1","name":"cilium","plugins":[{"type":"cilium-cni"}]}"#.into(),
            cni_args: "IgnoreUnknown=1;K8S_POD_NAME=web".into(),
            runtime_config: serde_json::json!({"portMappings":[{"hostPort":8080,"containerPort":80}]}),
            netns: "/run/netns/kiri-abcd".into(),
            raw_result: raw_result.into(),
        }
    }

    #[test]
    fn caches_031_result_as_exact_bytes_with_mode_0600() {
        let dir = mk_dir("031");
        // Non-canonical key order and whitespace to verify exact bytes survive untouched.
        let raw_031 = "{  \"ips\":[{\"version\":\"4\",\"address\":\"10.244.0.9/24\"}], \"cniVersion\":\"0.3.1\" }";
        let _ = RawResult::from_bytes(raw_031.as_bytes().to_vec()).unwrap();
        let entry = sample_031_entry(raw_031);
        let pod_id = "a".repeat(64);

        write(&dir, &pod_id, &entry).expect("write cache");
        let path = entry_path(&dir, &pod_id).unwrap();
        let mode = fs::symlink_metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        let loaded = read(&dir, &pod_id).unwrap().expect("cached entry");
        assert_eq!(loaded, entry);
        assert_eq!(loaded.raw_result, raw_031);
        assert_eq!(list_pod_ids(&dir).unwrap(), vec![pod_id.clone()]);

        remove(&dir, &pod_id).unwrap();
        assert!(read(&dir, &pod_id).unwrap().is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn torn_cache_write_keeps_previous_file_and_cleans_temp() {
        let dir = mk_dir("torn");
        let pod_id = "b".repeat(64);
        let original = sample_031_entry(r#"{"cniVersion":"0.3.1","ips":[{"version":"4","address":"10.0.0.2/24"}]}"#);
        let replacement = sample_031_entry(r#"{"cniVersion":"0.3.1","ips":[{"version":"4","address":"10.0.0.9/24"}]}"#);

        write(&dir, &pod_id, &original).unwrap();
        let err = write_inner(&dir, &pod_id, &replacement, |_| {
            Err(io::Error::other("simulated crash mid-write"))
        })
        .unwrap_err();
        assert!(err.to_string().contains("simulated crash"));

        // Previous cache file is intact and no .tmp files remain.
        let loaded = read(&dir, &pod_id).unwrap().expect("previous entry kept");
        assert_eq!(loaded, original);
        let leftover_tmps: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftover_tmps.is_empty(), "leftover tmp files: {leftover_tmps:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_path_traversal_pod_ids() {
        let dir = mk_dir("badid");
        assert!(validate_pod_id("../etc/passwd").is_err());
        assert!(validate_pod_id("a/b").is_err());
        assert!(validate_pod_id("").is_err());
        assert!(validate_pod_id(".hidden").is_err());
        assert!(read(&dir, "../escape").is_err());
    }
}
