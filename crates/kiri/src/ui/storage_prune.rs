//! Shared Docker storage cleanup sequence for Settings → Storage across
//! macOS/Linux (`ui/mod.rs`) and Windows (`kiri-win/src/engine.rs`).

use serde_json::{Value, json};

/// Endpoints invoked by `storage_prune` in order: build cache MUST be pruned
/// before container prune removes stopped `buildx_buildkit_*` containers.
pub(crate) const STEPS: [(&str, &str); 3] = [
    ("/build/prune?all=1", "b"),
    ("/containers/prune", "c"),
    ("/images/prune", "i"),
];

pub(crate) fn run_with(mut call: impl FnMut(&str) -> Result<Value, String>) -> Value {
    let mut freed = 0u64;
    let mut containers = 0usize;
    let mut images = 0usize;
    for (endpoint, kind) in STEPS {
        match call(endpoint) {
            Ok(v) => {
                freed = freed.saturating_add(v["SpaceReclaimed"].as_u64().unwrap_or(0));
                if kind == "c" {
                    containers = v["ContainersDeleted"].as_array().map_or(0, Vec::len);
                } else if kind == "i" {
                    images = v["ImagesDeleted"].as_array().map_or(0, Vec::len);
                }
            }
            Err(e) => return json!({"type": "storagepruned", "error": e}),
        }
    }
    json!({"type": "storagepruned", "freed": freed, "containers": containers, "images": images})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_prune_runs_build_before_containers_and_images() {
        let mut order = Vec::new();
        let ev = run_with(|ep| {
            order.push(ep.to_owned());
            Ok(match ep {
                "/build/prune?all=1" => json!({"CachesDeleted": ["k1"], "SpaceReclaimed": 120}),
                "/containers/prune" => json!({"ContainersDeleted": ["c1", "c2"], "SpaceReclaimed": 30}),
                "/images/prune" => json!({"ImagesDeleted": [{"Untagged": "u1"}], "SpaceReclaimed": 50}),
                other => panic!("unexpected endpoint {other}"),
            })
        });
        assert_eq!(order, ["/build/prune?all=1", "/containers/prune", "/images/prune"]);
        assert_eq!(ev, json!({"type": "storagepruned", "freed": 200, "containers": 2, "images": 1}));

        let mut stopped = Vec::new();
        let err_ev = run_with(|ep| {
            stopped.push(ep.to_owned());
            if ep == "/build/prune?all=1" {
                Err("busy".into())
            } else {
                Ok(json!({}))
            }
        });
        assert_eq!(stopped, ["/build/prune?all=1"]);
        assert_eq!(err_ev, json!({"type": "storagepruned", "error": "busy"}));
    }
}
