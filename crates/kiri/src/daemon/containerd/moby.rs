//! Docker's images as containerd's namespace `moby` sees them
//! (DESIGN.md 3.7): a view over `images.json` and the blob store, so
//! `ctr -n moby images ls` lists what `docker images` lists and
//! `ctr -n moby content ls` the blobs those images are made of, with the
//! labels a containerd pull would have written (`gc.ref.content.*`,
//! `containerd.io/uncompressed`, `containerd.io/distribution.source.*`).
//!
//! Labels a client sets on a `moby` image or blob are kept in the metadata
//! store's `moby` namespace and laid over the view. Images created or
//! deleted in `moby` through containerd are Docker's own: they are written
//! to (and removed from) `images.json`.

use std::collections::BTreeMap;

use kiri_image::oci::{self, Manifest};
use kiri_image::{Image, Reference, Store};

use crate::daemon::meta::{Content, ImageRec, Labels, Nanos, Target};

/// containerd's name for a Docker image: `alpine:3.21` →
/// `docker.io/library/alpine:3.21`. An untagged image (named by its id)
/// is `moby-dangling@<id>`, as dockerd's containerd store names them.
pub fn full_name(short: &str) -> String {
    if short.starts_with("sha256:") {
        return format!("moby-dangling@{short}");
    }
    Reference::parse(short).map(|r| r.full()).unwrap_or_else(|_| short.to_owned())
}

/// Docker's name for a containerd one: the reverse of [`full_name`].
pub fn short_name(full: &str) -> String {
    if let Some(id) = full.strip_prefix("moby-dangling@") {
        return id.to_owned();
    }
    Reference::parse(full).map(|r| r.short()).unwrap_or_else(|_| full.to_owned())
}

fn secs(s: u64) -> Nanos {
    s.saturating_mul(1_000_000_000)
}

/// What a Docker image's containerd record points at: its index if that is
/// stored, else its manifest (one written for it when it has none:
/// [`oci::manifest_digest`]). A manifest not stored yet (an image pulled
/// before manifests were kept, until it is fetched again) is still named,
/// with size 0: `ctr images check` then says it is incomplete, as it is.
pub fn target(store: &Store, i: &Image) -> Target {
    let manifest = oci::manifest_digest(store, i).unwrap_or_else(|_| i.digest.clone());
    let pick = |d: &str| store.blob_size(d).map(|size| (d.to_owned(), size));
    let (digest, size) = i.index_digest.as_deref().and_then(pick).or_else(|| pick(&manifest)).unwrap_or((manifest.clone(), 0));
    let media_type = oci::media_type_of(store, &digest).unwrap_or_else(|_| oci::OCI_MANIFEST.to_owned());
    Target { media_type, digest, size: size as i64, annotations: Labels::new() }
}

/// Docker's images, by containerd name.
pub fn images(store: &Store) -> BTreeMap<String, ImageRec> {
    let mut out = BTreeMap::new();
    for i in store.images().unwrap_or_default() {
        let t = secs(i.pulled_at);
        out.insert(full_name(&i.name), ImageRec { target: target(store, &i), created: t, updated: t, labels: Labels::new() });
    }
    out
}

/// The Docker image a `moby` name stands for.
pub fn image(store: &Store, name: &str) -> Option<Image> {
    let short = short_name(name);
    store.images().ok()?.into_iter().find(|i| i.name == short)
}

fn mtime(store: &Store, digest: &str) -> Nanos {
    store
        .blob_path(digest)
        .ok()
        .and_then(|p| std::fs::metadata(p).ok())
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos() as u64)
}

/// The blobs of Docker's images, with the labels containerd would give them.
pub fn content(store: &Store) -> BTreeMap<String, Content> {
    let mut out: BTreeMap<String, Content> = BTreeMap::new();
    let add = |out: &mut BTreeMap<String, Content>, digest: &str, labels: Labels| {
        let Some(size) = store.blob_size(digest) else { return };
        let t = mtime(store, digest);
        let e = out.entry(digest.to_owned()).or_insert_with(|| Content { size: size as i64, created: t, updated: t, labels: Labels::new() });
        e.labels.extend(labels);
    };
    for i in store.images().unwrap_or_default() {
        let source = Reference::parse(&i.name).ok().filter(|_| !i.name.starts_with("sha256:")).map(|r| (format!("containerd.io/distribution.source.{}", r.registry), r.repository.clone()));
        let src = || source.iter().cloned().collect::<Labels>();
        // The index and any nested indexes: their children that are here.
        // Traverse breadth-first so every shared index is visited at its
        // shortest depth first and a deep branch cannot shadow a shorter path.
        if let Some(root_idx) = &i.index_digest {
            let mut todo = std::collections::VecDeque::from([(root_idx.clone(), 0usize)]);
            let mut seen = std::collections::HashSet::new();
            while let Some((idx, depth)) = todo.pop_front() {
                if depth >= kiri_image::oci::MAX_INDEX_DEPTH || !seen.insert(idx.clone()) {
                    continue;
                }
                let Ok(m) = store.read_manifest(&idx).and_then(|b| Manifest::parse(&b)) else { continue };
                if !m.is_index() {
                    continue;
                }
                let mut l = src();
                for (n, c) in m.manifests.iter().enumerate() {
                    if store.blob_size(&c.digest).is_some() {
                        l.insert(format!("containerd.io/gc.ref.content.m.{n}"), c.digest.clone());
                        todo.push_back((c.digest.clone(), depth + 1));
                    }
                }
                add(&mut out, &idx, l);
            }
        }
        let mut l = src();
        l.insert("containerd.io/gc.ref.content.config".into(), i.config_digest.clone());
        for (n, layer) in i.layers.iter().enumerate() {
            l.insert(format!("containerd.io/gc.ref.content.l.{n}"), layer.digest.clone());
        }
        add(&mut out, &oci::manifest_digest(store, &i).unwrap_or_else(|_| i.digest.clone()), l);
        add(&mut out, &i.config_digest, src());
        let diff_ids = diff_ids(store, &i.config_digest);
        for (n, layer) in i.layers.iter().enumerate() {
            let mut l = src();
            if let Some(d) = diff_ids.get(n) {
                l.insert("containerd.io/uncompressed".into(), d.clone());
            }
            add(&mut out, &layer.digest, l);
        }
    }
    out
}

/// An image config's `rootfs.diff_ids`.
pub fn diff_ids(store: &Store, config: &str) -> Vec<String> {
    let Ok(b) = store.read_config(config) else { return Vec::new() };
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&b) else { return Vec::new() };
    v["rootfs"]["diff_ids"].as_array().map(|a| a.iter().filter_map(|d| d.as_str()).map(str::to_owned).collect()).unwrap_or_default()
}

/// The Docker image record for `target` (a manifest, or an index, possibly
/// nested, from which the engine's platform is picked), all of it in the store.
pub fn image_for(store: &Store, name: &str, target: &Target) -> std::io::Result<Image> {
    let short = short_name(name);
    let mut cur = target.digest.clone();
    let mut m = Manifest::parse(&store.read_manifest(&cur)?)?;
    if !m.is_index() {
        return oci::image_from_manifest(store, short, &cur, None);
    }
    let host = kiri_image::Platform::host_linux();
    let mut depth = 0usize;
    while m.is_index() {
        depth += 1;
        if depth > kiri_image::oci::MAX_INDEX_DEPTH {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("{}: index is nested too deeply", target.digest),
            ));
        }
        let child = m
            .manifests
            .iter()
            .find(|c| c.platform.as_ref().is_some_and(|p| oci::platform_matches(p, &host.os, &host.architecture)) && store.blob_size(&c.digest).is_some())
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, format!("{}: no {host} manifest in the store", target.digest)))?;
        cur = child.digest.clone();
        m = Manifest::parse(&store.read_manifest(&cur)?)?;
    }
    oci::image_from_manifest(store, short, &cur, Some(target.digest.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_both_ways() {
        assert_eq!(full_name("alpine:3.21"), "docker.io/library/alpine:3.21");
        assert_eq!(full_name("ghcr.io/o/r:1"), "ghcr.io/o/r:1");
        let id = format!("sha256:{}", "a".repeat(64));
        assert_eq!(full_name(&id), format!("moby-dangling@{id}"));
        for s in ["alpine:3.21", "bitnami/redis:7", "ghcr.io/o/r:1", id.as_str()] {
            assert_eq!(short_name(&full_name(s)), s);
        }
    }

    #[test]
    fn nested_index_resolves_in_moby_image_for_and_content() {
        use std::io::Write;
        const INDEX: &str = "application/vnd.oci.image.index.v1+json";
        const MANIFEST: &str = "application/vnd.oci.image.manifest.v1+json";
        let root = std::env::temp_dir().join(format!("kiri-moby-nested-index-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let store = Store::open(&root).unwrap();
        store.use_native_checks();
        let host = kiri_image::Platform::host_linux();
        let save = |bytes: &[u8]| -> String {
            let d = kiri_image::store::sha256_digest(bytes);
            if store.blob_size(&d).is_none() {
                let mut w = store.blob_writer(&d).unwrap();
                w.write_all(bytes).unwrap();
                w.finish().unwrap();
            }
            d
        };
        let cfg = serde_json::to_vec(&serde_json::json!({
            "architecture": host.architecture,
            "os": host.os,
            "rootfs": {"type": "layers", "diff_ids": []}
        }))
        .unwrap();
        let cfg_d = save(&cfg);
        let leaf = serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 2,
            "mediaType": MANIFEST,
            "config": {"mediaType": "application/vnd.oci.image.config.v1+json", "digest": cfg_d, "size": cfg.len()},
            "layers": []
        }))
        .unwrap();
        let leaf_d = save(&leaf);

        let build_chain = |levels: usize| -> Vec<String> {
            let mut digests = vec![leaf_d.clone()];
            let mut cur_kind = MANIFEST;
            let mut cur_len = leaf.len();
            for _ in 0..levels {
                let child = digests.last().unwrap().clone();
                let idx = serde_json::to_vec(&serde_json::json!({
                    "schemaVersion": 2,
                    "mediaType": INDEX,
                    "manifests": [{
                        "mediaType": cur_kind,
                        "digest": child,
                        "size": cur_len,
                        "platform": {"os": host.os, "architecture": host.architecture}
                    }]
                }))
                .unwrap();
                cur_len = idx.len();
                cur_kind = INDEX;
                digests.push(save(&idx));
            }
            digests
        };

        // 2-level and 3-level nested indexes resolve cleanly via image_for and expose all levels in content().
        for levels in [2usize, 3] {
            let chain = build_chain(levels);
            let top = chain.last().unwrap().clone();
            let target = Target { media_type: INDEX.into(), digest: top.clone(), size: store.blob_size(&top).unwrap() as i64, annotations: Default::default() };
            let img = image_for(&store, &format!("docker.io/library/nested:{levels}"), &target).unwrap();
            assert_eq!(img.digest, leaf_d);
            assert_eq!(img.index_digest.as_deref(), Some(top.as_str()));
            store.put_image(img).unwrap();
            let all = content(&store);
            for (idx_pos, d) in chain.iter().enumerate().skip(1) {
                let rec = all.get(d).unwrap_or_else(|| panic!("missing content record for level {idx_pos} ({d})"));
                assert_eq!(
                    rec.labels.get("containerd.io/gc.ref.content.m.0").map(String::as_str),
                    Some(chain[idx_pos - 1].as_str()),
                    "gc ref mismatch at level {idx_pos}"
                );
            }
        }

        // Deep-first shared index in an isolated store (so earlier images cannot
        // pre-populate `child_d`): root lists the short branch FIRST and the deep
        // branch SECOND so a LIFO stack visits the deep branch first and marks
        // `shared_d` seen at depth MAX_INDEX_DEPTH - 1 (dropping `child_d`),
        // while BFS visits `shared_d` at depth 1 first and records `child_d`.
        let bfs_root_dir = std::env::temp_dir().join(format!("kiri-moby-nested-bfs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&bfs_root_dir);
        let bfs_store = Store::open(&bfs_root_dir).unwrap();
        bfs_store.use_native_checks();
        let save_bfs = |bytes: &[u8]| -> String {
            let d = kiri_image::store::sha256_digest(bytes);
            if bfs_store.blob_size(&d).is_none() {
                let mut w = bfs_store.blob_writer(&d).unwrap();
                w.write_all(bytes).unwrap();
                w.finish().unwrap();
            }
            d
        };
        let bfs_cfg_d = save_bfs(&cfg);
        let bfs_leaf = serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 2,
            "mediaType": MANIFEST,
            "config": {"mediaType": "application/vnd.oci.image.config.v1+json", "digest": bfs_cfg_d, "size": cfg.len()},
            "layers": []
        }))
        .unwrap();
        let bfs_leaf_d = save_bfs(&bfs_leaf);
        let child_idx = serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 2,
            "mediaType": INDEX,
            "manifests": [{
                "mediaType": MANIFEST,
                "digest": bfs_leaf_d,
                "size": bfs_leaf.len(),
                "platform": {"os": host.os, "architecture": host.architecture}
            }]
        }))
        .unwrap();
        let child_d = save_bfs(&child_idx);
        let shared_idx = serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 2,
            "mediaType": INDEX,
            "manifests": [{
                "mediaType": INDEX,
                "digest": child_d,
                "size": child_idx.len(),
                "platform": {"os": host.os, "architecture": host.architecture}
            }]
        }))
        .unwrap();
        let shared_d = save_bfs(&shared_idx);
        let mut cur_d = shared_d.clone();
        let mut cur_sz = shared_idx.len();
        for _ in 0..(kiri_image::oci::MAX_INDEX_DEPTH - 2) {
            let step = serde_json::to_vec(&serde_json::json!({
                "schemaVersion": 2,
                "mediaType": INDEX,
                "manifests": [{
                    "mediaType": INDEX,
                    "digest": cur_d,
                    "size": cur_sz,
                    "platform": {"os": "linux", "architecture": "ppc64le"}
                }]
            }))
            .unwrap();
            cur_sz = step.len();
            cur_d = save_bfs(&step);
        }
        let bfs_root = serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 2,
            "mediaType": INDEX,
            "manifests": [
                {
                    "mediaType": INDEX,
                    "digest": shared_d,
                    "size": shared_idx.len(),
                    "platform": {"os": host.os, "architecture": host.architecture}
                },
                {
                    "mediaType": INDEX,
                    "digest": cur_d,
                    "size": cur_sz,
                    "platform": {"os": "linux", "architecture": "ppc64le"}
                }
            ]
        }))
        .unwrap();
        let bfs_root_d = save_bfs(&bfs_root);
        let bfs_target = Target { media_type: INDEX.into(), digest: bfs_root_d.clone(), size: bfs_root.len() as i64, annotations: Default::default() };
        let bfs_img = image_for(&bfs_store, "docker.io/library/bfs-shared:1", &bfs_target).unwrap();
        bfs_store.put_image(bfs_img).unwrap();
        let all_bfs = content(&bfs_store);
        assert!(all_bfs.contains_key(&child_d), "BFS must visit shared index at depth 1 so child at depth 2 is recorded");
        let _ = std::fs::remove_dir_all(&bfs_root_dir);

        // Nesting beyond MAX_INDEX_DEPTH is refused.
        let deep = build_chain(kiri_image::oci::MAX_INDEX_DEPTH + 1);
        let deep_top = deep.last().unwrap().clone();
        let target = Target { media_type: INDEX.into(), digest: deep_top.clone(), size: store.blob_size(&deep_top).unwrap() as i64, annotations: Default::default() };
        let err = image_for(&store, "docker.io/library/deep:1", &target).unwrap_err();
        assert!(err.to_string().contains("nested too deeply"), "{err}");

        let _ = std::fs::remove_dir_all(&root);
    }
}
