//! Shared multi-node k3s cluster topology, naming, argument filtering, and
//! reconciliation helpers (#1225).
//!
//! Included directly by `kiri` (macOS / Linux CLI + daemon + desktop UI) and
//! by `kiri-win` (Windows desktop UI) via `#[path = "../../kiri/src/k8s_nodes.rs"]`
//! so every platform uses the exact same naming, bounds, commands, and safety
//! checks.

#![allow(dead_code)]

use std::net::Ipv4Addr;

/// Minimum and maximum total nodes in a `kiri k8s` cluster (control plane + workers).
pub(crate) const MIN_NODES: u8 = 1;
pub(crate) const MAX_NODES: u8 = 5;
pub(crate) const DEFAULT_NODES: u8 = 1;

/// Control-plane container and state volume name (unchanged from single-node clusters).
pub(crate) const SERVER_NAME: &str = "kiri-k8s";
/// Control-plane hostname and Kubernetes node name (kept unchanged so existing
/// `local-path-provisioner` PersistentVolumes stay bound across single <-> multi-node).
pub(crate) const SERVER_HOSTNAME: &str = "kiri";

/// Worker container and state volume prefix (`kiri-k8s-worker-1` .. `kiri-k8s-worker-4`).
pub(crate) const WORKER_PREFIX: &str = "kiri-k8s-worker-";
/// Worker hostname and Kubernetes node name prefix (`kiri-worker-1` .. `kiri-worker-4`).
pub(crate) const WORKER_HOSTNAME_PREFIX: &str = "kiri-worker-";

/// Dedicated user bridge network created only when `nodes > 1`.
pub(crate) const NETWORK_NAME: &str = "kiri-k8s";
/// Dedicated named volume holding the cluster join token (`0600`) shared between
/// server (read-write) and workers (read-only), keeping the token off host disk,
/// out of `k8s.json`, and out of `docker inspect`.
pub(crate) const JOIN_VOLUME: &str = "kiri-k8s-join";
pub(crate) const JOIN_MOUNT: &str = "/etc/kiri-join";
pub(crate) const TOKEN_FILE: &str = "/etc/kiri-join/token";

/// Labels applied to managed Kubernetes cluster resources.
pub(crate) const LABEL: &str = "dev.kiri.k8s";
pub(crate) const ROLE_LABEL: &str = "dev.kiri.k8s.role";
pub(crate) const ROLE_SERVER: &str = "server";
pub(crate) const ROLE_WORKER: &str = "worker";
/// Kubernetes node label applied to worker agents.
pub(crate) const WORKER_NODE_LABEL: &str = "dev.kiri.k8s.worker=true";

/// Extra kubelet `root-dir` flag passed on Linux ZFS hosts (#607).
pub(crate) const ZFS_KUBELET_ROOT_ARG: &str = "--kubelet-arg=root-dir=/var/lib/rancher/k3s/kubelet";

/// Clamps an optional saved node count to `[MIN_NODES, MAX_NODES]`.
pub(crate) fn clamp_nodes(n: Option<u8>) -> u8 {
    n.unwrap_or(DEFAULT_NODES).clamp(MIN_NODES, MAX_NODES)
}

/// Parses a CLI `--nodes` argument strictly within `MIN_NODES..=MAX_NODES`.
pub(crate) fn parse_nodes(raw: &str) -> Result<u8, String> {
    match raw.trim().parse::<u8>() {
        Ok(n) if (MIN_NODES..=MAX_NODES).contains(&n) => Ok(n),
        _ => Err(format!(
            "node count must be a number from {MIN_NODES} to {MAX_NODES}, not `{raw}`"
        )),
    }
}

/// Returns the 1-based worker index (`1..=MAX_NODES-1`) if `name` is a valid
/// Kiri Kubernetes worker container or volume name (leading `/` stripped).
pub(crate) fn worker_index(name: &str) -> Option<u8> {
    let trimmed = name.trim_start_matches('/');
    let rest = trimmed.strip_prefix(WORKER_PREFIX)?;
    if rest.is_empty() || (rest.len() > 1 && rest.starts_with('0')) {
        return None;
    }
    let idx = rest.parse::<u8>().ok()?;
    (1..MAX_NODES).contains(&idx).then_some(idx)
}

/// True when `name` is a valid Kiri Kubernetes worker container/volume name.
pub(crate) fn is_worker_name(name: &str) -> bool {
    worker_index(name).is_some()
}

/// True when `name` is the control plane (`kiri-k8s`) or a worker (`kiri-k8s-worker-1..4`).
pub(crate) fn is_cluster_container_name(name: &str) -> bool {
    let trimmed = name.trim_start_matches('/');
    trimmed == SERVER_NAME || is_worker_name(trimmed)
}

/// Container and state volume name for worker `idx` (`1..=MAX_NODES-1`).
pub(crate) fn worker_name(idx: u8) -> String {
    format!("{WORKER_PREFIX}{idx}")
}

/// Named state volume for worker `idx` (`1..=MAX_NODES-1`).
pub(crate) fn worker_volume(idx: u8) -> String {
    worker_name(idx)
}

/// Hostname and Kubernetes node name for worker `idx` (`1..=MAX_NODES-1`).
pub(crate) fn worker_hostname(idx: u8) -> String {
    format!("{WORKER_HOSTNAME_PREFIX}{idx}")
}

/// Docker API path to delete worker `idx` and its anonymous volumes while
/// preserving its named state volume.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn worker_delete_path(idx: u8) -> String {
    format!("/containers/{}?force=1&v=1", worker_name(idx))
}

/// Returns `/containers/<id>?force=1&v=1` for a strictly validated full
/// 64-character lowercase hex container ID (matching `Engine`'s container ID
/// generation), failing closed if the ID is missing, a container name, a short
/// prefix, or otherwise malformed so callers never fall back to name-based
/// force deletion.
pub(crate) fn container_delete_path_by_id(id: Option<&str>, label: &str) -> Result<String, String> {
    match id {
        Some(s) if s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) => {
            Ok(format!("/containers/{s}?force=1&v=1"))
        }
        _ => Err(format!("refusing to delete {label}: missing or invalid 64-hex container Id")),
    }
}

/// Docker API path to delete worker `idx`'s named state volume.
pub(crate) fn worker_volume_delete_path(idx: u8) -> String {
    format!("/volumes/{}?force=1", worker_name(idx))
}

/// Kubernetes secret holding worker `idx`'s node password in `kube-system`.
pub(crate) fn node_password_secret(idx: u8) -> String {
    format!("{}.node-password.k3s", worker_hostname(idx))
}

/// Returns all worker indices (`1..=count-1`) expected for a cluster of `count` total nodes.
pub(crate) fn desired_workers(count: u8) -> Vec<u8> {
    let count = count.clamp(MIN_NODES, MAX_NODES);
    (1..count).collect()
}

/// Filters user-supplied `k3s_args` down to flags accepted by `k3s agent`.
///
/// Server-only flags (`--disable`, `--tls-san`, `--cluster-cidr`, etc.) cause
/// `k3s agent` to exit with a flag parse error; only `--kubelet-arg`,
/// `--kube-proxy-arg`, and `--snapshotter` (either `--flag=val` or `--flag val`)
/// are forwarded to workers.
pub(crate) fn filter_worker_k3s_args(args: &[String]) -> Vec<String> {
    const ALLOWED: &[&str] = &["--kubelet-arg", "--kube-proxy-arg", "--snapshotter"];
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].trim();
        if let Some(&flag) = ALLOWED.iter().find(|&&f| a == f) {
            if let Some(val) = args.get(i + 1) {
                let v = val.trim();
                if !v.is_empty() && !v.starts_with("--") {
                    out.push(flag.to_owned());
                    out.push(v.to_owned());
                    i += 2;
                    continue;
                }
            }
            i += 1;
            continue;
        }
        if ALLOWED.iter().any(|&f| a.starts_with(f) && a.as_bytes().get(f.len()) == Some(&b'=')) {
            out.push(a.to_owned());
        }
        i += 1;
    }
    out
}

/// Whether `args` already specify kubelet's `root-dir`.
pub(crate) fn has_kubelet_root_dir(args: &[String]) -> bool {
    args.iter().any(|a| {
        let s = a.trim();
        s.contains("root-dir=")
            || s == "root-dir"
            || s == "--root-dir"
            || s.ends_with("=root-dir")
            || s.ends_with("=--root-dir")
    })
}

/// Builds the `k3s agent` command vector for worker `idx`.
pub(crate) fn worker_cmd(idx: u8, k3s_args: &[String], zfs: bool) -> Vec<String> {
    let mut cmd: Vec<String> = vec![
        "agent".into(),
        "--server".into(),
        format!("https://{SERVER_NAME}:6443"),
        "--token-file".into(),
        TOKEN_FILE.into(),
        "--node-name".into(),
        worker_hostname(idx),
        "--node-label".into(),
        WORKER_NODE_LABEL.into(),
    ];
    let filtered = filter_worker_k3s_args(k3s_args);
    if zfs && !has_kubelet_root_dir(&filtered) {
        cmd.push(ZFS_KUBELET_ROOT_ARG.to_owned());
    }
    cmd.extend(filtered);
    cmd
}

/// Pure reconciliation plan comparing desired total node count against existing
/// live worker container indices (`1..=4`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReconcilePlan {
    /// Effective total node count (`want_nodes`, or raised to keep live workers when `!allow_remove`).
    pub effective_nodes: u8,
    /// Worker indices to ensure exist and are running (ascending `1..`).
    pub ensure_workers: Vec<u8>,
    /// Worker indices to drain and remove (descending, highest index first).
    pub remove_workers: Vec<u8>,
}

/// Plans worker additions and removals for `start` (`allow_remove = false`)
/// and `set --nodes` (`allow_remove = true`).
pub(crate) fn plan_reconcile(want_nodes: u8, live_workers: &[u8], allow_remove: bool) -> ReconcilePlan {
    let want = want_nodes.clamp(MIN_NODES, MAX_NODES);
    let max_live_worker = live_workers.iter().copied().filter(|&i| (1..MAX_NODES).contains(&i)).max().unwrap_or(0);
    let effective_nodes = if allow_remove {
        want
    } else {
        want.max(max_live_worker.saturating_add(1)).min(MAX_NODES)
    };
    let ensure_workers = desired_workers(effective_nodes);
    let mut remove_workers: Vec<u8> = if allow_remove {
        live_workers
            .iter()
            .copied()
            .filter(|&i| (1..MAX_NODES).contains(&i) && i >= effective_nodes)
            .collect()
    } else {
        Vec::new()
    };
    remove_workers.sort_unstable();
    remove_workers.dedup();
    remove_workers.reverse();
    ReconcilePlan { effective_nodes, ensure_workers, remove_workers }
}

/// Picks the target IP for a Kubernetes `LoadBalancer` service port from its
/// `status.loadBalancer.ingress` IP list, restricted to `allowed_node_ips`
/// (the engine's verified running `is_k8s_node` container IPs). Prefers
/// `server_ip` when present so single-node and default `Cluster` traffic-policy
/// behavior stays unchanged, otherwise picks the first allowlisted worker IP
/// (handling `externalTrafficPolicy: Local` pods scheduled only on a worker),
/// falling back to `server_ip` when no allowlisted ingress IP is present.
pub(crate) fn select_lb_target(
    ingress_ips: &[[u8; 4]],
    server_ip: [u8; 4],
    allowed_node_ips: &[[u8; 4]],
) -> [u8; 4] {
    let valid = |ip: &[u8; 4]| *ip == server_ip || allowed_node_ips.contains(ip);
    if ingress_ips.contains(&server_ip) {
        server_ip
    } else {
        ingress_ips.iter().copied().find(|ip| valid(ip)).unwrap_or(server_ip)
    }
}

/// Extracts `(port, proto_lower, target_ip)` bindings from `kubectl get svc -A -o json`,
/// restricting target IPs to `allowed_node_ips` (or `server_ip`).
pub(crate) fn parse_lb_services(
    list: &serde_json::Value,
    server_ip: [u8; 4],
    allowed_node_ips: &[[u8; 4]],
) -> Vec<(u16, String, [u8; 4])> {
    let mut out = Vec::new();
    let Some(items) = list["items"].as_array() else { return out };
    for item in items {
        if item["spec"]["type"].as_str() != Some("LoadBalancer") {
            continue;
        }
        let ingress: Vec<[u8; 4]> = item["status"]["loadBalancer"]["ingress"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|i| i["ip"].as_str())
            .filter_map(|s| s.parse::<Ipv4Addr>().ok())
            .map(|ip| ip.octets())
            .collect();
        let target = select_lb_target(&ingress, server_ip, allowed_node_ips);
        for p in item["spec"]["ports"].as_array().into_iter().flatten() {
            let Some(port) = p["port"].as_u64().and_then(|n| u16::try_from(n).ok()).filter(|&n| n > 0) else {
                continue;
            };
            let proto = p["protocol"].as_str().unwrap_or("TCP").to_ascii_lowercase();
            if !out.iter().any(|(ep, eproto, _)| *ep == port && *eproto == proto) {
                out.push((port, proto, target));
            }
        }
    }
    out
}

/// Checks whether `kubectl get node <name> -o jsonpath=...` output reports the
/// `Ready` condition as `"True"`.
pub(crate) fn node_condition_ready(output: &str) -> bool {
    output.trim() == "True"
}

/// Checks whether `kubectl get nodes -o jsonpath=...` output reports at least
/// one `Ready` node (preserves compatibility with custom `--node-name` flags
/// on single-node clusters).
pub(crate) fn any_node_ready(output: &str) -> bool {
    output.split_whitespace().any(|tok| tok == "True")
}

/// Parses PersistentVolume names pinned to `node_name` via `spec.nodeAffinity`
/// (as `local-path-provisioner` writes for local storage) from
/// `kubectl get pv -o json`.
pub(crate) fn pinned_pvs_for_node(list: &serde_json::Value, node_name: &str) -> Vec<String> {
    let mut pinned = Vec::new();
    let Some(items) = list["items"].as_array() else { return pinned };
    for pv in items {
        let terms = pv["spec"]["nodeAffinity"]["required"]["nodeSelectorTerms"].as_array();
        let matches = terms.into_iter().flatten().any(|term| {
            term["matchExpressions"].as_array().into_iter().flatten().any(|expr| {
                let key = expr["key"].as_str().unwrap_or_default();
                let op = expr["operator"].as_str().unwrap_or_default();
                (key == "kubernetes.io/hostname" || key == "topology.kubernetes.io/hostname")
                    && op == "In"
                    && expr["values"].as_array().into_iter().flatten().any(|v| v.as_str() == Some(node_name))
            })
        });
        if matches && let Some(name) = pv["metadata"]["name"].as_str() {
            pinned.push(name.to_owned());
        }
    }
    pinned
}

/// Checks every worker in `worker_indices` against a `kubectl get pv -o json`
/// document and returns `(idx, pinned_pvs)` pairs for every worker holding
/// local-path PersistentVolumes, enabling atomic preflight refusal before any
/// worker is drained or removed. Returns `Err` if `items` is missing or not an
/// array (fail closed on malformed or incomplete Kubernetes responses).
pub(crate) fn check_pinned_pvs_for_workers(
    pv_list: &serde_json::Value,
    worker_indices: &[u8],
) -> Result<Vec<(u8, Vec<String>)>, &'static str> {
    if !pv_list["items"].is_array() {
        return Err("PersistentVolume list is missing an `items` array");
    }
    let mut out = Vec::new();
    for &idx in worker_indices {
        let pvs = pinned_pvs_for_node(pv_list, &worker_hostname(idx));
        if !pvs.is_empty() {
            out.push((idx, pvs));
        }
    }
    Ok(out)
}

/// Returns sorted worker indices (`>= target_nodes`) whose Kubernetes `Node`
/// object (`kiri-worker-<idx>`) still lingers in the cluster datastore (for
/// example after a forced scale-down while the cluster was stopped). Requires
/// Kiri's managed worker label (`dev.kiri.k8s.worker=true`) and excludes
/// control-plane nodes so a custom `--node-name=kiri-worker-1` single-node
/// control plane is never pruned.
pub(crate) fn stale_worker_indices_in_nodes(node_list: &serde_json::Value, target_nodes: u8) -> Vec<u8> {
    let target = target_nodes.clamp(MIN_NODES, MAX_NODES);
    let mut stale = Vec::new();
    let Some(items) = node_list["items"].as_array() else { return stale };
    for item in items {
        let Some(name) = item["metadata"]["name"].as_str() else { continue };
        let Some(rest) = name.strip_prefix("kiri-worker-") else { continue };
        let Ok(idx) = rest.parse::<u8>() else { continue };
        if !(target..MAX_NODES).contains(&idx) || name != worker_hostname(idx) {
            continue;
        }
        let labels = &item["metadata"]["labels"];
        if labels["dev.kiri.k8s.worker"].as_str() != Some("true") {
            continue;
        }
        if !labels["node-role.kubernetes.io/control-plane"].is_null()
            || !labels["node-role.kubernetes.io/master"].is_null()
        {
            continue;
        }
        stale.push(idx);
    }
    stale.sort_unstable();
    stale.dedup();
    stale
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn worker_name_parsing_and_bounds() {
        assert_eq!(clamp_nodes(None), 1);
        assert_eq!(clamp_nodes(Some(0)), 1);
        assert_eq!(clamp_nodes(Some(3)), 3);
        assert_eq!(clamp_nodes(Some(9)), 5);

        assert_eq!(parse_nodes("1"), Ok(1));
        assert_eq!(parse_nodes("5"), Ok(5));
        assert!(parse_nodes("0").is_err());
        assert!(parse_nodes("6").is_err());
        assert!(parse_nodes("abc").is_err());

        assert_eq!(worker_index("kiri-k8s-worker-1"), Some(1));
        assert_eq!(worker_index("/kiri-k8s-worker-4"), Some(4));
        assert_eq!(worker_index("kiri-k8s-worker-0"), None);
        assert_eq!(worker_index("kiri-k8s-worker-5"), None);
        assert_eq!(worker_index("kiri-k8s-worker-01"), None);
        assert_eq!(worker_index("kiri-k8s"), None);
        assert_eq!(worker_index("kiri-k8s-worker-1-extra"), None);

        assert!(is_cluster_container_name("kiri-k8s"));
        assert!(is_cluster_container_name("/kiri-k8s-worker-2"));
        assert!(!is_cluster_container_name("kiri-k8s-worker-9"));
        assert!(!is_cluster_container_name("nginx"));

        let valid_hex = "0123456789abcdef".repeat(4);
        assert_eq!(
            container_delete_path_by_id(Some(&valid_hex), "kiri-k8s").unwrap(),
            format!("/containers/{valid_hex}?force=1&v=1")
        );
        assert!(container_delete_path_by_id(None, "kiri-k8s").is_err());
        assert!(container_delete_path_by_id(Some(""), "kiri-k8s").is_err());
        assert!(container_delete_path_by_id(Some("kiri-k8s"), "kiri-k8s").is_err());
        assert!(container_delete_path_by_id(Some("kiri-k8s-worker-1"), "kiri-k8s-worker-1").is_err());
        assert!(container_delete_path_by_id(Some("abc123"), "kiri-k8s").is_err());
        assert!(container_delete_path_by_id(Some(&"A".repeat(64)), "kiri-k8s").is_err());
        assert!(container_delete_path_by_id(Some("."), "kiri-k8s").is_err());
        assert!(container_delete_path_by_id(Some(".."), "kiri-k8s").is_err());
        assert!(container_delete_path_by_id(Some("../other"), "kiri-k8s").is_err());
        assert!(container_delete_path_by_id(Some("bad?x=1"), "kiri-k8s").is_err());
    }

    #[test]
    fn worker_arg_filtering_and_command() {
        let args: Vec<String> = [
            "--disable=servicelb",
            "--tls-san",
            "10.0.0.1",
            "--kubelet-arg=max-pods=200",
            "--kube-proxy-arg",
            "metrics-bind-address=0.0.0.0",
            "--snapshotter=native",
            "--cluster-cidr=10.42.0.0/16",
            "--snapshotter",
            "fuse-overlayfs",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(
            filter_worker_k3s_args(&args),
            vec![
                "--kubelet-arg=max-pods=200",
                "--kube-proxy-arg",
                "metrics-bind-address=0.0.0.0",
                "--snapshotter=native",
                "--snapshotter",
                "fuse-overlayfs",
            ]
        );

        let cmd = worker_cmd(2, &args, true);
        assert_eq!(cmd[0], "agent");
        assert!(cmd.windows(2).any(|w| w == ["--server", "https://kiri-k8s:6443"]));
        assert!(cmd.windows(2).any(|w| w == ["--token-file", "/etc/kiri-join/token"]));
        assert!(cmd.windows(2).any(|w| w == ["--node-name", "kiri-worker-2"]));
        assert!(cmd.windows(2).any(|w| w == ["--node-label", "dev.kiri.k8s.worker=true"]));
        assert!(cmd.contains(&ZFS_KUBELET_ROOT_ARG.to_owned()));
        assert!(!cmd.iter().any(|a| a.contains("servicelb") || a.contains("cluster-cidr")));
    }

    #[test]
    fn plan_reconcile_covers_scale_up_down_and_start_preservation() {
        // 1 -> 3 scale up
        assert_eq!(
            plan_reconcile(3, &[], true),
            ReconcilePlan { effective_nodes: 3, ensure_workers: vec![1, 2], remove_workers: vec![] }
        );
        // 3 -> 2 scale down (highest index first)
        assert_eq!(
            plan_reconcile(2, &[1, 2], true),
            ReconcilePlan { effective_nodes: 2, ensure_workers: vec![1], remove_workers: vec![2] }
        );
        // 4 -> 1 scale down (descending order: 3, 2, 1)
        assert_eq!(
            plan_reconcile(1, &[1, 3, 2], true),
            ReconcilePlan { effective_nodes: 1, ensure_workers: vec![], remove_workers: vec![3, 2, 1] }
        );
        // start never removes existing live workers even if saved count is lower
        assert_eq!(
            plan_reconcile(1, &[1, 2], false),
            ReconcilePlan { effective_nodes: 3, ensure_workers: vec![1, 2], remove_workers: vec![] }
        );
        // missing middle worker (e.g. worker 1 pruned while worker 2 exists) is rebuilt
        assert_eq!(
            plan_reconcile(3, &[2], false),
            ReconcilePlan { effective_nodes: 3, ensure_workers: vec![1, 2], remove_workers: vec![] }
        );
    }

    #[test]
    fn lb_target_selection_handles_local_traffic_policy_on_workers() {
        let srv = [172, 19, 0, 2];
        let w1 = [172, 19, 0, 3];
        let w2 = [172, 19, 0, 4];
        let allowed = [srv, w1, w2];
        let untrusted = [127, 0, 0, 1];
        let metadata = [169, 254, 169, 254];
        // Prefers server when both server and workers are in ingress
        assert_eq!(select_lb_target(&[w1, srv, w2], srv, &allowed), srv);
        // Picks allowlisted worker when externalTrafficPolicy: Local lists only the worker
        assert_eq!(select_lb_target(&[w2], srv, &allowed), w2);
        // Falls back to server when ingress is empty
        assert_eq!(select_lb_target(&[], srv, &allowed), srv);
        // Rejects untrusted/non-node IPs and falls back to server or allowlisted worker
        assert_eq!(select_lb_target(&[untrusted, metadata], srv, &allowed), srv);
        assert_eq!(select_lb_target(&[untrusted, w2], srv, &allowed), w2);

        let svcs = json!({"items": [
            {"spec": {"type": "ClusterIP", "ports": [{"port": 80, "protocol": "TCP"}]}},
            {"spec": {"type": "LoadBalancer", "ports": [{"port": 8080, "protocol": "TCP"}]},
             "status": {"loadBalancer": {"ingress": [{"ip": "172.19.0.4"}]}}},
            {"spec": {"type": "LoadBalancer", "ports": [{"port": 8443, "protocol": "TCP"}]},
             "status": {"loadBalancer": {"ingress": [{"ip": "172.19.0.3"}, {"ip": "172.19.0.2"}]}}},
            {"spec": {"type": "LoadBalancer", "ports": [{"port": 9090, "protocol": "TCP"}]},
             "status": {"loadBalancer": {"ingress": [{"ip": "169.254.169.254"}]}}},
        ]});
        assert_eq!(
            parse_lb_services(&svcs, srv, &allowed),
            vec![(8080, "tcp".into(), w2), (8443, "tcp".into(), srv), (9090, "tcp".into(), srv)]
        );
    }

    #[test]
    fn pinned_pvs_detects_local_path_volumes_on_worker() {
        let pvs = json!({"items": [
            {"metadata": {"name": "pvc-worker2"}, "spec": {"nodeAffinity": {"required": {"nodeSelectorTerms": [
                {"matchExpressions": [{"key": "kubernetes.io/hostname", "operator": "In", "values": ["kiri-worker-2"]}]}
            ]}}}},
            {"metadata": {"name": "pvc-worker1"}, "spec": {"nodeAffinity": {"required": {"nodeSelectorTerms": [
                {"matchExpressions": [{"key": "topology.kubernetes.io/hostname", "operator": "In", "values": ["kiri-worker-1"]}]}
            ]}}}},
            {"metadata": {"name": "pvc-server"}, "spec": {"nodeAffinity": {"required": {"nodeSelectorTerms": [
                {"matchExpressions": [{"key": "kubernetes.io/hostname", "operator": "In", "values": ["kiri"]}]}
            ]}}}},
        ]});
        assert_eq!(pinned_pvs_for_node(&pvs, "kiri-worker-2"), vec!["pvc-worker2"]);
        assert_eq!(pinned_pvs_for_node(&pvs, "kiri-worker-1"), vec!["pvc-worker1"]);
        assert_eq!(pinned_pvs_for_node(&pvs, "kiri-worker-3"), Vec::<String>::new());
        assert_eq!(
            check_pinned_pvs_for_workers(&pvs, &[3, 2, 1]).unwrap(),
            vec![(2, vec!["pvc-worker2".into()]), (1, vec!["pvc-worker1".into()])]
        );
        // Missing or null `items` fails closed instead of looking like an empty PV list.
        assert!(check_pinned_pvs_for_workers(&json!({}), &[1]).is_err());
        assert!(check_pinned_pvs_for_workers(&json!({"items": null}), &[1]).is_err());
        assert_eq!(check_pinned_pvs_for_workers(&json!({"items": []}), &[1]).unwrap(), vec![]);

        assert!(any_node_ready("False True"));
        assert!(!any_node_ready("False Unknown"));

        // Only nodes carrying `dev.kiri.k8s.worker=true` and NOT control-plane labels are pruned;
        // a single-node control plane named `kiri-worker-1` is never pruned.
        let nodes = json!({"items": [
            {"metadata": {"name": "kiri", "labels": {"node-role.kubernetes.io/control-plane": "true"}}},
            {"metadata": {"name": "kiri-worker-1", "labels": {"node-role.kubernetes.io/control-plane": "true"}}},
            {"metadata": {"name": "kiri-worker-01", "labels": {"dev.kiri.k8s.worker": "true"}}},
            {"metadata": {"name": "kiri-worker-2", "labels": {"dev.kiri.k8s.worker": "true"}}},
            {"metadata": {"name": "kiri-worker-3", "labels": {"dev.kiri.k8s.worker": "true"}}},
            {"metadata": {"name": "kiri-worker-4", "labels": {"dev.kiri.k8s.worker": "true", "node-role.kubernetes.io/control-plane": "true"}}},
            {"metadata": {"name": "custom-node"}},
        ]});
        assert_eq!(stale_worker_indices_in_nodes(&nodes, 2), vec![2, 3]);
        assert_eq!(stale_worker_indices_in_nodes(&nodes, 1), vec![2, 3]);
    }
}
