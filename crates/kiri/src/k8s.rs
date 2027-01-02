//! `kiri k8s`: a single- or multi-node Kubernetes cluster (k3s) in privileged
//! Kiri containers, as OrbStack and Docker Desktop offer. Its API server is
//! on `127.0.0.1:6443` (or the next free port), its state in the `kiri-k8s`
//! (and `kiri-k8s-worker-1..4`) volumes, and `kubectl` gets a `kiri` context
//! in its own file (src/kubeconfig.rs), at each start, at the engine's start
//! while the node runs, and by `kiri k8s status`; `delete` takes it out.

use std::io;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::client;
use crate::flavor::CONTEXT;
use crate::k8s_nodes::{
    self, JOIN_MOUNT, JOIN_VOLUME, LABEL, MAX_NODES, NETWORK_NAME, ROLE_LABEL, ROLE_SERVER, ROLE_WORKER,
    SERVER_HOSTNAME, SERVER_NAME,
};

const IMAGE: (&str, &str) = ("rancher/k3s", "v1.37.1-k3s1");
/// Default k3s image reference (`rancher/k3s:v1.37.1-k3s1`).
pub(crate) const DEFAULT_IMAGE: &str = "rancher/k3s:v1.37.1-k3s1";
/// Multi-arch index digest pinned for [`DEFAULT_IMAGE`].
pub(crate) const PINNED_IMAGE: &str = "rancher/k3s@sha256:ca7f37d993d82ef0dcdcfecb2e0e2618ea541dbaffc620c8cedebe01a82acd0d";
/// Expected OCI image config digests (`Id` / container `Image`) for [`DEFAULT_IMAGE`]
/// (`linux/amd64` and `linux/arm64`).
pub(crate) const PINNED_CONFIGS: [&str; 2] = [
    "sha256:3a6621a59ca96f00a38c2455cd3f2635585e06c2891b4800b4b38fcfd657e5a0",
    "sha256:9ef91591ba2b1a07146f334abcfbb1fd6f77bb75bdfc375561e158cdf2ab97aa",
];
/// Default k3s image tag shown in Settings → Kubernetes.
pub(crate) const DEFAULT_VERSION: &str = IMAGE.1;
/// The node container; the window reads the cluster through it.
pub(crate) const NAME: &str = "kiri-k8s";
const VOLUME: &str = "kiri-k8s";
/// Removes `kiri-k8s` along with the three anonymous volumes `rancher/k3s`
/// declares (`/var/lib/cni`, `/var/lib/kubelet`, `/var/log`), while leaving the
/// named `kiri-k8s` state volume intact (#1103).
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) const DELETE_NODE_PATH: &str = "/containers/kiri-k8s?force=1&v=1";
const DELETE_VOLUME_PATH: &str = "/volumes/kiri-k8s?force=1";

fn home() -> io::Result<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| io::Error::other("HOME is not set"))
}

/// The cluster's settings, in `~/.kiri/k8s.json`: whether its API server
/// (and, through the daemon, its LoadBalancer services) answers on every
/// interface rather than 127.0.0.1, extra names for its certificate, its API
/// server port, an optional custom k3s image tag, and optional extra arguments
/// passed to `k3s server`. They are applied when the node container is
/// created, so `kiri k8s set` recreates it; the cluster's state is in the
/// volume and stays.
#[derive(Clone, Default, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Config {
    #[serde(default)]
    pub lan: bool,
    #[serde(default)]
    pub tls_san: Vec<String>,
    /// The Mac port asked for the API server (6443 when unset). When it is
    /// taken the node takes the next free one; `port` in its container says which.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Custom k3s image tag (`rancher/k3s:<version>`), or `None` for `IMAGE.1`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Extra arguments appended to `k3s server`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub k3s_args: Vec<String>,
    /// Total cluster node count (1 to 5, control plane included; omitted when 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nodes: Option<u8>,
}

/// The API server's port in the node, and the Mac port it is published on by default.
pub(crate) const API_PORT: u16 = 6443;
/// How many ports after the asked-for one a start tries before giving up.
const PORT_TRIES: u16 = 20;
/// Maximum byte length of a single custom `--k3s-arg` value.
const MAX_K3S_ARG_LEN: usize = 512;
/// Maximum number of custom `--k3s-arg` values.
const MAX_K3S_ARGS: usize = 64;
/// Maximum size in bytes of an auto-deployed manifest in `~/.kiri/k8s-manifests`.
const MAX_MANIFEST_BYTES: u64 = 4 << 20;

const USAGE_SET: &str = "usage: kiri k8s set [--lan on|off] [--tls-san NAME,…] [--port N] [--version TAG|default] [--nodes N] [--force] [--k3s-arg ARG]… [--clear-k3s-args]";
const USAGE_K8S: &str = "usage: kiri k8s start [--use] [--nodes N] | stop | status [--json] | delete | set [--lan on|off] [--tls-san NAME,…] [--port N] [--version TAG|default] [--nodes N] [--force] [--k3s-arg ARG]… [--clear-k3s-args]";

impl Config {
    pub(crate) fn api_port(&self) -> u16 {
        self.port.unwrap_or(API_PORT)
    }

    pub(crate) fn version_tag(&self) -> &str {
        self.version.as_deref().filter(|v| valid_version(v)).unwrap_or(IMAGE.1)
    }

    pub(crate) fn image(&self) -> String {
        format!("{}:{}", IMAGE.0, self.version_tag())
    }

    pub(crate) fn node_count(&self) -> u8 {
        k8s_nodes::clamp_nodes(self.nodes)
    }

    pub(crate) fn is_multi_node(&self) -> bool {
        self.node_count() > 1
    }
}

/// The label that keeps the Mac port a node was made with, for while it's stopped.
const PORT_LABEL: &str = "dev.kiri.k8s.port";

/// The Mac port a node container publishes its API server on: its live
/// binding while it runs, else the one it was made with.
pub(crate) fn bound_port(info: &serde_json::Value) -> Option<u16> {
    let live = &info["NetworkSettings"]["Ports"][format!("{API_PORT}/tcp")][0]["HostPort"];
    let made = &info["Config"]["Labels"][PORT_LABEL];
    live.as_str().or(made.as_str()).and_then(|p| p.parse().ok())
}

/// A port no program on the Mac holds (another Kiri's cluster, Docker
/// Desktop's, a tunnel): nothing answers on it and it can be bound.
fn port_free(port: u16, lan: bool) -> bool {
    let local = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    if std::net::TcpStream::connect_timeout(&local, Duration::from_millis(300)).is_ok() {
        return false;
    }
    let ip = if lan { [0, 0, 0, 0] } else { [127, 0, 0, 1] };
    std::net::TcpListener::bind(std::net::SocketAddr::from((ip, port))).is_ok()
}

/// The asked-for port, or the first free one of the next few.
fn pick_port(want: u16, lan: bool) -> io::Result<u16> {
    let last = want.saturating_add(PORT_TRIES);
    (want..=last).find(|&p| port_free(p, lan)).ok_or_else(|| {
        io::Error::other(format!(
            "ports {want}–{last} are all in use on this Mac, so the cluster's API server has none to take. Choose another in Settings → Kubernetes (or `kiri k8s set --port N`), or stop what holds them, such as another Kiri's Kubernetes"
        ))
    })
}

fn valid_port(p: &str) -> Option<u16> {
    p.parse::<u16>().ok().filter(|&p| p >= 1024)
}

fn config_path() -> io::Result<PathBuf> {
    Ok(home()?.join(crate::flavor::STATE.get()).join("k8s.json"))
}

pub(crate) fn manifests_dir() -> io::Result<PathBuf> {
    Ok(home()?.join(crate::flavor::STATE.get()).join("k8s-manifests"))
}

fn load_config_from(path: &std::path::Path) -> Config {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// The settings `kiri k8s set` changes and saves back. Only a missing file is
/// the defaults: one that can't be read or parsed is an error, not replaced.
fn load_config_for_edit(path: &std::path::Path) -> io::Result<Config> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Config::default()),
        Err(e) => {
            return Err(io::Error::new(
                e.kind(),
                format!("cannot read {}: {e}", path.display()),
            ));
        }
    };
    serde_json::from_slice(&bytes).map_err(|e| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "{} is not valid Kubernetes settings ({e}); fix or remove it",
                path.display()
            ),
        )
    })
}

fn save_config_to(path: &std::path::Path, cfg: &Config) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, serde_json::to_vec(cfg).map_err(io::Error::other)?)
}

pub(crate) fn config() -> Config {
    config_path().ok().map(|p| load_config_from(&p)).unwrap_or_default()
}

/// An extra certificate name: an IP address or a DNS name (`*.` allowed).
fn valid_san(name: &str) -> bool {
    name.parse::<std::net::IpAddr>().is_ok()
        || (!name.is_empty()
            && name.len() <= 253
            && name.trim_start_matches("*.").split('.').all(|l| !l.is_empty() && l.len() <= 63 && !l.starts_with('-') && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')))
}

/// A k3s image tag for `rancher/k3s:<tag>`: 1..=128 ASCII letters, digits,
/// `.`, `_` or `-`, starting with a letter or digit, with no `..`, spaces,
/// slashes, `@`, `:`, or control characters.
pub(crate) fn valid_version(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 128
        && !tag.eq_ignore_ascii_case("default")
        && !tag.contains("..")
        && tag.as_bytes()[0].is_ascii_alphanumeric()
        && tag.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// An extra argument for `k3s server`: non-empty, bounded length, and free of
/// NUL or control characters.
pub(crate) fn valid_k3s_arg(arg: &str) -> bool {
    !arg.trim().is_empty()
        && arg.len() <= MAX_K3S_ARG_LEN
        && !arg.bytes().any(|b| b < 0x20 || b == 0x7f)
        && !arg.chars().any(char::is_control)
}

/// Parses `kiri k8s start [--use] [--nodes N]`.
pub(crate) fn parse_start_args(args: &[String]) -> io::Result<(bool, Option<u8>)> {
    let mut use_context = false;
    let mut nodes = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let s = a.as_str();
        if s == "--use" {
            use_context = true;
        } else if s == "--nodes" || s.starts_with("--nodes=") {
            let Some(raw) = s.strip_prefix("--nodes=").or_else(|| it.next().map(String::as_str)) else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("--nodes requires a number from 1 to {MAX_NODES}"),
                ));
            };
            let n = k8s_nodes::parse_nodes(raw).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
            nodes = Some(n);
        } else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, USAGE_K8S));
        }
    }
    Ok((use_context, nodes))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SetFlags {
    pub(crate) force: bool,
    pub(crate) nodes_explicit: bool,
}

/// Applies `kiri k8s set` CLI flags to `cfg` without mutating `cfg` on error.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn apply_set_args(cfg: &mut Config, args: &[String]) -> io::Result<()> {
    apply_set_args_with_flags(cfg, args).map(|_| ())
}

/// Applies `kiri k8s set` CLI flags to `cfg` and returns whether `--force` was set.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn apply_set_args_with_force(cfg: &mut Config, args: &[String]) -> io::Result<bool> {
    apply_set_args_with_flags(cfg, args).map(|f| f.force)
}

/// Applies `kiri k8s set` CLI flags to `cfg` and returns parsed `--force` and
/// whether `--nodes` was explicitly supplied.
pub(crate) fn apply_set_args_with_flags(cfg: &mut Config, args: &[String]) -> io::Result<SetFlags> {
    let mut next = cfg.clone();
    let mut custom_args: Option<Vec<String>> = None;
    let mut force = false;
    let mut nodes_explicit = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let s = a.as_str();
        if s == "--lan" || s.starts_with("--lan=") {
            let Some(raw) = s.strip_prefix("--lan=").or_else(|| it.next().map(String::as_str)) else {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, USAGE_SET));
            };
            next.lan = matches!(raw, "on" | "true" | "1");
        } else if s == "--tls-san" || s.starts_with("--tls-san=") {
            let raw = s.strip_prefix("--tls-san=").or_else(|| it.next().map(String::as_str)).unwrap_or("");
            let list: Vec<String> = raw.split(',').map(|n| n.trim().to_owned()).filter(|n| !n.is_empty()).collect();
            if let Some(bad) = list.iter().find(|n| !valid_san(n)) {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("not an IP address or domain name: {bad}")));
            }
            next.tls_san = list;
        } else if s == "--port" || s.starts_with("--port=") {
            let raw = s.strip_prefix("--port=").or_else(|| it.next().map(String::as_str)).unwrap_or("");
            let Some(port) = valid_port(raw) else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("the API server port must be a number from 1024 to 65535, not `{raw}`"),
                ));
            };
            next.port = (port != API_PORT).then_some(port);
        } else if s == "--version" || s.starts_with("--version=") {
            let Some(raw) = s.strip_prefix("--version=").or_else(|| it.next().map(String::as_str)) else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "--version requires a k3s image tag (for example `v1.31.4-k3s1`, or `default` to reset)",
                ));
            };
            if raw.is_empty() || raw.eq_ignore_ascii_case("default") {
                next.version = None;
            } else if valid_version(raw) {
                next.version = Some(raw.to_owned());
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid k3s version tag `{raw}`: expected a clean image tag such as `v1.31.4-k3s1`, or `default`"),
                ));
            }
        } else if s == "--nodes" || s.starts_with("--nodes=") {
            let Some(raw) = s.strip_prefix("--nodes=").or_else(|| it.next().map(String::as_str)) else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("--nodes requires a number from 1 to {MAX_NODES}"),
                ));
            };
            let n = k8s_nodes::parse_nodes(raw).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
            next.nodes = (n > 1).then_some(n);
            nodes_explicit = true;
        } else if s == "--force" {
            force = true;
        } else if s == "--k3s-arg" || s.starts_with("--k3s-arg=") {
            let Some(raw) = s.strip_prefix("--k3s-arg=").or_else(|| it.next().map(String::as_str)) else {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "--k3s-arg requires a k3s server argument"));
            };
            if !valid_k3s_arg(raw) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid --k3s-arg `{raw}`: arguments must be non-empty, free of control characters, and at most {MAX_K3S_ARG_LEN} bytes"),
                ));
            }
            let list = custom_args.get_or_insert_with(Vec::new);
            if list.len() >= MAX_K3S_ARGS {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("too many --k3s-arg values (at most {MAX_K3S_ARGS})"),
                ));
            }
            list.push(raw.to_owned());
        } else if s == "--clear-k3s-args" {
            custom_args = Some(Vec::new());
        } else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, USAGE_SET));
        }
    }
    if let Some(args) = custom_args {
        next.k3s_args = args;
    }
    *cfg = next;
    Ok(SetFlags { force, nodes_explicit })
}

/// Extra kubelet `root-dir` flag passed on Linux ZFS hosts (#607) so kubelet
/// (`nodefs`) lives inside the loopback-ext4 `/var/lib/rancher/k3s` volume
/// alongside containerd (`imagefs`) rather than on the ZFS container rootfs.
pub(crate) const ZFS_KUBELET_ROOT_ARG: &str = "--kubelet-arg=root-dir=/var/lib/rancher/k3s/kubelet";

/// Label recorded on the `kiri-k8s` volume when backed by a loopback ext4 image on ZFS.
const ZFS_BACKING_LABEL: &str = "dev.kiri.k8s.backing";

/// Maximum trailing container log lines included when `kiri-k8s` exits during startup.
const CRASH_LOG_LINES: usize = 15;

/// Whether custom `k3s_args` already specify kubelet's `root-dir`.
pub(crate) fn has_kubelet_root_dir(args: &[String]) -> bool {
    args.iter().filter(|a| valid_k3s_arg(a)).any(|a| {
        let s = a.trim();
        s.contains("root-dir=")
            || s == "root-dir"
            || s == "--root-dir"
            || s.ends_with("=root-dir")
            || s.ends_with("=--root-dir")
    })
}

/// Reads `KiriStorageZfs` from a daemon `/info` response.
pub(crate) fn storage_zfs_from_info(info: &serde_json::Value) -> Option<bool> {
    info["KiriStorageZfs"].as_bool()
}

/// Whether the running daemon's volumes directory sits on ZFS (#607).
fn daemon_storage_zfs() -> bool {
    client::get("/info")
        .ok()
        .and_then(|info| storage_zfs_from_info(&info))
        .unwrap_or_else(|| crate::daemon::rofs::is_daemon_storage_zfs(None))
}

/// Builds the `k3s server` command vector for the node container.
#[cfg(test)]
pub(crate) fn server_cmd(cfg: &Config) -> Vec<String> {
    server_cmd_for(cfg, false)
}

/// Builds the `k3s server` command vector, adding `--tls-san kiri-k8s` in
/// multi-node mode and `--kubelet-arg=root-dir=…` on Linux ZFS hosts (#607)
/// unless custom `k3s_args` already configure `root-dir`.
pub(crate) fn server_cmd_for(cfg: &Config, zfs: bool) -> Vec<String> {
    let mut cmd: Vec<String> = [
        "server",
        "--disable",
        "traefik",
        "--tls-san",
        "127.0.0.1",
        "--tls-san",
        "localhost",
        "--write-kubeconfig-mode",
        "644",
    ]
    .map(String::from)
    .to_vec();
    if cfg.is_multi_node() {
        cmd.extend(["--tls-san".to_owned(), SERVER_NAME.to_owned()]);
    }
    for name in cfg.tls_san.iter().filter(|n| valid_san(n)) {
        cmd.extend(["--tls-san".to_owned(), name.clone()]);
    }
    if zfs && !has_kubelet_root_dir(&cfg.k3s_args) {
        cmd.push(ZFS_KUBELET_ROOT_ARG.to_owned());
    }
    for arg in cfg.k3s_args.iter().filter(|a| valid_k3s_arg(a)) {
        cmd.push(arg.clone());
    }
    cmd
}

/// Formats the cluster's saved settings line printed by `kiri k8s set`.
pub(crate) fn format_settings(cfg: &Config) -> String {
    let port = cfg.api_port();
    let host = if cfg.lan { "every interface" } else { "127.0.0.1" };
    let san = if cfg.tls_san.is_empty() { "none".to_owned() } else { cfg.tls_san.join(", ") };
    let version = match cfg.version.as_deref().filter(|v| valid_version(v)) {
        Some(v) => format!("{v} (custom)"),
        None => format!("{} (default)", IMAGE.1),
    };
    let args = if cfg.k3s_args.is_empty() { "none".to_owned() } else { cfg.k3s_args.join(" ") };
    let nodes_part = if cfg.is_multi_node() {
        format!("; nodes: {}", cfg.node_count())
    } else {
        String::new()
    };
    format!("API server on {host}:{port}; extra certificate names: {san}; k3s version: {version}{nodes_part}; extra k3s args: {args}")
}

/// Formats the status summary line printed by `kiri k8s status`.
pub(crate) fn format_status(info: Option<&serde_json::Value>, cfg: &Config) -> String {
    format_status_with_nodes(info, cfg, None)
}

pub(crate) fn format_status_with_nodes(
    info: Option<&serde_json::Value>,
    cfg: &Config,
    node_list: Option<&[serde_json::Value]>,
) -> String {
    let Some(info) = info else {
        let mut out = format!("Kubernetes: not created (kiri k8s start), k3s {}", cfg.version_tag());
        if cfg.is_multi_node() {
            out.push_str(&format!(", {} nodes configured", cfg.node_count()));
        }
        if !cfg.k3s_args.is_empty() {
            out.push_str(&format!(", k3s args: {}", cfg.k3s_args.join(" ")));
        }
        return out;
    };
    let state = info["State"]["Status"].as_str().unwrap_or("unknown");
    let port = bound_port(info).unwrap_or(API_PORT);
    let want = cfg.api_port();
    let moved = if port != want { format!(" ({want} was in use)") } else { String::new() };
    let version = node_version(info, cfg);
    let mut out = format!("Kubernetes: {state}, k3s {version}, API on 127.0.0.1:{port}{moved}");
    if let Some(list) = node_list
        && list.len() > 1
    {
        let ready = list.iter().filter(|n| n["ready"] == true).count();
        out.push_str(&format!(", nodes {ready}/{} ready", list.len()));
    } else if cfg.is_multi_node() {
        out.push_str(&format!(", nodes 0/{} ready", cfg.node_count()));
    }
    if !cfg.k3s_args.is_empty() {
        out.push_str(&format!(", k3s args: {}", cfg.k3s_args.join(" ")));
    }
    out
}

/// The k3s a running node runs (its image's tag), else the one a start runs.
fn node_version<'a>(info: &'a serde_json::Value, cfg: &'a Config) -> &'a str {
    if info["State"]["Status"] == "running" {
        info["Config"]["Image"].as_str().and_then(|img| img.split_once(':').map(|(_, tag)| tag)).unwrap_or_else(|| cfg.version_tag())
    } else {
        cfg.version_tag()
    }
}

/// `kiri k8s status --json`: what `format_status` says, as one object. A
/// cluster not created has `state` null and no `port` yet.
pub(crate) fn status_json(info: Option<&serde_json::Value>, cfg: &Config) -> serde_json::Value {
    status_json_with_nodes(info, cfg, Vec::new())
}

pub(crate) fn status_json_with_nodes(
    info: Option<&serde_json::Value>,
    cfg: &Config,
    node_list: Vec<serde_json::Value>,
) -> serde_json::Value {
    let nodes = if node_list.is_empty() { cfg.node_count() as usize } else { node_list.len() };
    serde_json::json!({
        "state": info.map(|i| i["State"]["Status"].as_str().unwrap_or("unknown")),
        "version": info.map_or_else(|| cfg.version_tag(), |i| node_version(i, cfg)),
        "port": info.map(|i| bound_port(i).unwrap_or(API_PORT)),
        "requested_port": cfg.api_port(),
        "lan": cfg.lan,
        "tls_san": cfg.tls_san,
        "k3s_args": cfg.k3s_args,
        "nodes": nodes,
        "node_list": node_list,
        "context": CONTEXT.get(),
    })
}

/// `kiri k8s set [--lan on|off] [--tls-san a,b] [--port N] [--version TAG|default] [--nodes N] [--force] [--k3s-arg ARG]… [--clear-k3s-args]`:
/// saves the settings and, if the cluster exists and they changed, reconciles nodes cleanly.
fn set(args: &[String]) -> io::Result<()> {
    let path = config_path()?;
    let mut cfg = load_config_for_edit(&path)?;
    let before = cfg.clone();
    let flags = apply_set_args_with_flags(&mut cfg, args)?;
    ensure_daemon()?;
    let node = inspect_existing_container(NAME)?;
    let server_delete_path = match node.as_ref() {
        Some(info) => {
            verify_owned_container(info, NAME)?;
            Some(
                k8s_nodes::container_delete_path_by_id(info["Id"].as_str(), NAME)
                    .map_err(io::Error::other)?,
            )
        }
        None => None,
    };
    let live_worker_entries = live_workers()?;
    let live_workers: Vec<u8> = live_worker_entries.iter().map(|(idx, _)| *idx).collect();
    // A port asked for that the node doesn't already hold must be free now.
    let port = cfg.api_port();
    if port != before.api_port() && node.as_ref().and_then(bound_port) != Some(port) && !port_free(port, cfg.lan) {
        return Err(io::Error::other(format!("port {port} is in use on this Mac; choose another")));
    }

    // Only an explicit `--nodes` authorizes removing live workers; unrelated
    // setting changes (e.g. `--lan on`) preserve live workers even if k8s.json lagged.
    let plan = k8s_nodes::plan_reconcile(cfg.node_count(), &live_workers, flags.nodes_explicit);
    if !flags.nodes_explicit && plan.effective_nodes != cfg.node_count() {
        cfg.nodes = (plan.effective_nodes > 1).then_some(plan.effective_nodes);
    }
    let server_running = node.as_ref().is_some_and(|n| n["State"]["Running"] == true);

    // Preflight EVERY targeted worker atomically (PV safety + ownership) before
    // draining or deleting anything, then persist progress after each removal so
    // a later drain failure never leaves k8s.json out of sync with live workers.
    if !plan.remove_workers.is_empty() {
        preflight_worker_removal(&plan.remove_workers, flags.force, server_running)?;
        let mut progress = before.clone();
        for &idx in &plan.remove_workers {
            let delete_path = live_worker_entries
                .iter()
                .find(|(i, _)| *i == idx)
                .map(|(_, p)| p.as_str())
                .ok_or_else(|| io::Error::other(format!("refusing to delete worker {idx}: missing pinned container Id")))?;
            drain_and_remove_worker(idx, delete_path, flags.force, server_running)?;
            progress.nodes = (idx > 1).then_some(idx);
            save_config_to(&path, &progress)?;
        }
    }

    save_config_to(&path, &cfg)?;
    println!("{}", format_settings(&cfg));
    let Some(node) = node else {
        if cfg != before {
            println!("they apply when the cluster next starts");
        }
        return Ok(());
    };
    let server_delete_path = server_delete_path.expect("server_delete_path present when node is Some");
    if cfg == before && plan.remove_workers.is_empty() {
        return Ok(());
    }
    if !server_running {
        if !cfg.is_multi_node() {
            // Remove the stopped multi-node server container (state stays in `kiri-k8s`
            // volume) so `kiri-k8s-join` and `kiri-k8s` network are not held in use.
            let uses_join = node["HostConfig"]["NetworkMode"].as_str() == Some(NETWORK_NAME)
                || node["HostConfig"]["Binds"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str())
                    .any(|b| b.starts_with(&format!("{JOIN_VOLUME}:")));
            if uses_join {
                ok(client::request("DELETE", &server_delete_path, None))?;
            }
            cleanup_multinode_shared_resources();
        }
        // A stopped node is made again with them at its next start.
        println!("they apply when the cluster next starts");
        return Ok(());
    }

    let zfs = daemon_storage_zfs();
    let want_server_label = made_with_for(&cfg, zfs);
    let cur_server_label = node["Config"]["Labels"][CONFIG_LABEL].as_str();
    let need_server_recreate = cur_server_label != Some(want_server_label.as_str());

    if need_server_recreate {
        println!("recreating the control plane with them (the cluster's state is kept)…");
        ok(client::request("DELETE", &server_delete_path, None))?;
    }
    if !cfg.is_multi_node() {
        cleanup_multinode_shared_resources();
    }
    start_inner(false, None, true)
}

/// The label that keeps the settings a node was made with.
const CONFIG_LABEL: &str = "dev.kiri.k8s.config";

/// What of the settings a node is made with, as its label keeps them. The
/// host folders are in it too, so a node made before it had them (or before
/// one existed) is made again at its next start.
#[cfg(test)]
fn made_with(cfg: &Config) -> String {
    made_with_for(cfg, false)
}

fn made_with_for(cfg: &Config, zfs: bool) -> String {
    let multi = cfg.is_multi_node();
    if !multi && !zfs && cfg.version.is_none() && cfg.k3s_args.is_empty() {
        serde_json::to_string(&(cfg.lan, &cfg.tls_san, cfg.api_port(), host_folders())).unwrap_or_default()
    } else if !multi && !zfs {
        serde_json::to_string(&(cfg.lan, &cfg.tls_san, cfg.api_port(), host_folders(), cfg.version_tag(), &cfg.k3s_args)).unwrap_or_default()
    } else if !multi {
        serde_json::to_string(&(cfg.lan, &cfg.tls_san, cfg.api_port(), host_folders(), cfg.version_tag(), &cfg.k3s_args, "zfs-ext4")).unwrap_or_default()
    } else if !zfs {
        serde_json::to_string(&(cfg.lan, &cfg.tls_san, cfg.api_port(), host_folders(), cfg.version_tag(), &cfg.k3s_args, "multi-node")).unwrap_or_default()
    } else {
        serde_json::to_string(&(cfg.lan, &cfg.tls_san, cfg.api_port(), host_folders(), cfg.version_tag(), &cfg.k3s_args, "zfs-ext4", "multi-node")).unwrap_or_default()
    }
}

fn worker_made_with(cfg: &Config, zfs: bool) -> String {
    let filtered = k8s_nodes::filter_worker_k3s_args(&cfg.k3s_args);
    serde_json::to_string(&(host_folders(), cfg.version_tag(), filtered, zfs)).unwrap_or_default()
}

/// The folders of this computer the node sees at their own paths, so a pod's
/// `hostPath` names a file here as it would with k3s on the host itself
/// (Rancher Desktop, k3s): the Mac's /Users and /Volumes, a Linux host's
/// /home, /mnt and /media. Binds are recursive, so what is mounted under
/// them when the node starts comes too.
const HOST_FOLDERS: &[&str] = if cfg!(target_os = "macos") { &["/Users", "/Volumes"] } else { &["/home", "/mnt", "/media"] };

fn host_folders() -> Vec<&'static str> {
    HOST_FOLDERS.iter().copied().filter(|d| std::path::Path::new(d).is_dir()).collect()
}

/// The node's binds: its state, then the host folders.
#[cfg(test)]
fn binds() -> Vec<String> {
    binds_for(false)
}

/// The node's binds for the active storage backend: on ZFS, `:nocopy` skips
/// cloning the container rootfs for initial volume copy-up while `kiri-init`
/// loop-mounts the sparse `ext4.img` onto `/var/lib/kiri/volumes/kiri-k8s/_data`.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn binds_for(zfs: bool) -> Vec<String> {
    server_binds_for(zfs, false)
}

fn server_binds_for(zfs: bool, multi_node: bool) -> Vec<String> {
    let vol_bind = if zfs {
        format!("{VOLUME}:/var/lib/rancher/k3s:nocopy")
    } else {
        format!("{VOLUME}:/var/lib/rancher/k3s")
    };
    let mut out = vec![vol_bind];
    if multi_node {
        out.push(format!("{JOIN_VOLUME}:{JOIN_MOUNT}"));
    }
    out.extend(host_folders().into_iter().map(|d| format!("{d}:{d}")));
    out
}

fn worker_binds_for(idx: u8, zfs: bool) -> Vec<String> {
    let vol = k8s_nodes::worker_volume(idx);
    let vol_bind = if zfs {
        format!("{vol}:/var/lib/rancher/k3s:nocopy")
    } else {
        format!("{vol}:/var/lib/rancher/k3s")
    };
    let mut out = vec![vol_bind, format!("{JOIN_VOLUME}:{JOIN_MOUNT}:ro")];
    out.extend(host_folders().into_iter().map(|d| format!("{d}:{d}")));
    out
}

/// `POST /volumes/create` body for the `kiri-k8s` volume: keeps `DriverOpts`
/// empty so `kiri-init`'s `volmount::ensure_k8s_ext4` backs `_data` with a
/// sparse loopback `ext4` image when `/var/lib/kiri/volumes` sits on ZFS (#607).
pub(crate) fn volume_create_body(zfs: bool) -> serde_json::Value {
    named_volume_create_body(VOLUME, zfs, Some(ROLE_SERVER))
}

fn worker_volume_create_body(idx: u8, zfs: bool) -> serde_json::Value {
    named_volume_create_body(&k8s_nodes::worker_volume(idx), zfs, Some(ROLE_WORKER))
}

fn join_volume_create_body() -> serde_json::Value {
    json!({"Name": JOIN_VOLUME, "Driver": "local", "Labels": {LABEL: "1"}})
}

fn named_volume_create_body(name: &str, zfs: bool, role: Option<&str>) -> serde_json::Value {
    let mut labels = serde_json::Map::new();
    labels.insert(LABEL.into(), json!("1"));
    if let Some(r) = role
        && name != VOLUME
    {
        labels.insert(ROLE_LABEL.into(), json!(r));
    }
    if zfs {
        labels.insert(ZFS_BACKING_LABEL.into(), json!("ext4-loop"));
    }
    json!({"Name": name, "Driver": "local", "Labels": labels})
}

fn ensure_daemon() -> io::Result<()> {
    if client::alive() {
        return Ok(());
    }
    Err(io::Error::other("kiri daemon is not running: open Kiri.app or run `kiri daemon`"))
}

fn ok(r: io::Result<client::Response>) -> io::Result<client::Response> {
    let r = r?;
    if r.ok() { Ok(r) } else { Err(io::Error::other(r.error())) }
}

pub fn run(args: &[String]) -> io::Result<()> {
    let what = args.first().map(String::as_str).unwrap_or("");
    if args.iter().any(|a| matches!(a.as_str(), "-h" | "--help")) || what == "help" {
        println!("{}", if what == "set" { USAGE_SET } else { USAGE_K8S });
        return Ok(());
    }
    let logged = matches!(what, "start" | "stop" | "delete" | "set");
    // A recreate from the command line (`kiri k8s set`) is attributed to this
    // op, so the node's stop is logged as `k8s set`, not as a memory kill. A
    // child the window started already has its own op (KIRI_OP).
    let _op = (logged && crate::diag::op().is_none()).then(|| crate::diag::enter_op(crate::diag::new_op(&format!("k8s{what}"))));
    if logged {
        crate::diag::info!(format!("Kubernetes {what}"));
    }
    let result = run_inner(args);
    // A failure is logged with the command's error, in main.
    if logged && result.is_ok() {
        crate::diag::info!(format!("Kubernetes {what} done"));
    }
    result
}

fn run_inner(args: &[String]) -> io::Result<()> {
    let flag = |f: &str| args.iter().any(|a| a == f);
    match args.first().map(String::as_str) {
        Some("start") => {
            let (use_ctx, nodes) = parse_start_args(&args[1..])?;
            start(use_ctx, nodes)
        }
        Some("stop") => stop(),
        Some("status") => status(flag("--json")),
        Some("delete") => delete(),
        Some("set") => set(&args[1..]),
        _ => Err(io::Error::other(USAGE_K8S)),
    }
}

fn stop() -> io::Result<()> {
    ensure_daemon()?;
    let workers = live_worker_indices()?;
    // Stop workers in parallel first, then the control plane.
    if !workers.is_empty() {
        let mut errs: Vec<String> = Vec::new();
        std::thread::scope(|s| {
            let handles: Vec<_> = workers
                .iter()
                .map(|&idx| {
                    s.spawn(move || {
                        let wname = k8s_nodes::worker_name(idx);
                        let r = client::request("POST", &format!("/containers/{wname}/stop"), None)?;
                        if !r.ok() && r.status != 304 && r.status != 404 {
                            return Err(io::Error::other(format!("{wname}: {}", r.error())));
                        }
                        Ok(())
                    })
                })
                .collect();
            for h in handles {
                match h.join() {
                    Ok(Ok(())) => {}
                    Ok(Err(e)) => errs.push(e.to_string()),
                    Err(_) => errs.push("worker stop thread panicked".into()),
                }
            }
        });
        if !errs.is_empty() {
            return Err(io::Error::other(errs.join("; ")));
        }
    }
    // Stopped already: Docker's 304, with no body, is done (as Start's is).
    let stopped = client::request("POST", &format!("/containers/{NAME}/stop"), None)?;
    if !stopped.ok() && stopped.status != 304 {
        return Err(io::Error::other(stopped.error()));
    }
    println!("Kubernetes stopped (its state is kept; `kiri k8s start` resumes it)");
    Ok(())
}

/// Returns sorted `(worker_idx, pinned_delete_path)` entries for existing
/// managed worker containers, failing closed if a labelled worker has a
/// missing or invalid container ID.
fn live_workers() -> io::Result<Vec<(u8, String)>> {
    let r = client::request("GET", "/containers/json?all=1", None)?;
    if !r.ok() {
        return Err(io::Error::other(r.error()));
    }
    let mut out = Vec::new();
    for c in r.json().as_array().into_iter().flatten() {
        if c["Labels"][LABEL].is_null() {
            continue;
        }
        for name in c["Names"].as_array().into_iter().flatten().filter_map(|v| v.as_str()) {
            if let Some(idx) = k8s_nodes::worker_index(name) {
                let wname = k8s_nodes::worker_name(idx);
                let del_path = k8s_nodes::container_delete_path_by_id(c["Id"].as_str(), &wname)
                    .map_err(io::Error::other)?;
                out.push((idx, del_path));
            }
        }
    }
    out.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    out.dedup_by(|a, b| a.0 == b.0);
    Ok(out)
}

/// Returns sorted worker indices (`1..=4`) for existing managed worker containers.
fn live_worker_indices() -> io::Result<Vec<u8>> {
    Ok(live_workers()?.into_iter().map(|(idx, _)| idx).collect())
}

fn ensure_k8s_network() -> io::Result<()> {
    let r = client::request("GET", &format!("/networks/{NETWORK_NAME}"), None)?;
    if r.ok() {
        if r.json()["Labels"][LABEL].is_null() {
            return Err(io::Error::other(format!(
                "a Docker network named `{NETWORK_NAME}` already exists without Kiri's `{LABEL}` label; remove or rename it before starting a multi-node cluster"
            )));
        }
        return Ok(());
    }
    if r.status != 404 {
        return Err(io::Error::other(r.error()));
    }
    let body = json!({
        "Name": NETWORK_NAME,
        "Driver": "bridge",
        "Labels": {LABEL: "1"},
    });
    ok(client::request("POST", "/networks/create", Some(&body)))?;
    Ok(())
}

fn cleanup_multinode_shared_resources() {
    if let Ok(r) = client::request("GET", &format!("/networks/{NETWORK_NAME}"), None)
        && r.ok()
        && !r.json()["Labels"][LABEL].is_null()
    {
        let _ = client::request("DELETE", &format!("/networks/{NETWORK_NAME}"), None);
    }
    if let Ok(r) = client::request("GET", &format!("/volumes/{JOIN_VOLUME}"), None)
        && r.ok()
        && !r.json()["Labels"][LABEL].is_null()
    {
        let _ = client::request("DELETE", &format!("/volumes/{JOIN_VOLUME}?force=1"), None);
    }
}

/// Copies k3s's node-token from the server into the shared join volume with
/// mode `0600` so workers can mount it read-only without exposing the token
/// in `k8s.json`, host files, or `docker inspect`.
fn write_join_token() -> io::Result<()> {
    let script = format!(
        "set -e; umask 077; \
         for i in $(seq 60); do [ -s /var/lib/rancher/k3s/server/node-token ] && break; sleep 0.5; done; \
         [ -s /var/lib/rancher/k3s/server/node-token ] || {{ echo 'node-token not ready'; exit 1; }}; \
         mkdir -p {JOIN_MOUNT}; \
         cp /var/lib/rancher/k3s/server/node-token {JOIN_MOUNT}/.token.tmp; \
         chmod 600 {JOIN_MOUNT}/.token.tmp; \
         mv -f {JOIN_MOUNT}/.token.tmp {JOIN_MOUNT}/token"
    );
    let (code, out) = client::exec(NAME, &["sh", "-c", &script])?;
    if code != 0 {
        return Err(io::Error::other(format!("could not publish cluster join token: {}", out.trim())));
    }
    Ok(())
}

/// Inspects container `name`, returning `Ok(None)` on 404 and propagating any
/// other daemon error instead of treating failures as absent.
fn inspect_existing_container(name: &str) -> io::Result<Option<serde_json::Value>> {
    let r = client::request("GET", &format!("/containers/{name}/json"), None)?;
    if r.ok() {
        Ok(Some(r.json()))
    } else if r.status == 404 {
        Ok(None)
    } else {
        Err(io::Error::other(format!("{name}: {}", r.error())))
    }
}

/// Refuses to adopt, recreate, or delete a container that lacks Kiri's
/// `dev.kiri.k8s` ownership label.
fn verify_owned_container(info: &serde_json::Value, name: &str) -> io::Result<()> {
    if info["Config"]["Labels"][LABEL].is_null() {
        return Err(io::Error::other(format!(
            "container `{name}` exists without Kiri's `{LABEL}` label; remove or rename it first"
        )));
    }
    Ok(())
}

/// Verifies ownership of an existing named volume or creates it with Kiri's
/// labels. Never adopts an existing unlabelled volume.
pub(crate) fn ensure_k8s_volume_with(
    name: &str,
    create_body: &serde_json::Value,
    mut request: impl FnMut(&str, &str, Option<&serde_json::Value>) -> io::Result<client::Response>,
) -> io::Result<()> {
    let r = request("GET", &format!("/volumes/{name}"), None)?;
    if r.ok() {
        if r.json()["Labels"][LABEL].is_null() {
            return Err(io::Error::other(format!(
                "volume `{name}` exists without Kiri's `{LABEL}` label; remove or rename it first"
            )));
        }
        return Ok(());
    }
    if r.status != 404 {
        return Err(io::Error::other(format!("volume {name}: {}", r.error())));
    }
    ok(request("POST", "/volumes/create", Some(create_body)))?;
    Ok(())
}

fn ensure_k8s_volume(name: &str, create_body: &serde_json::Value) -> io::Result<()> {
    ensure_k8s_volume_with(name, create_body, client::request)
}

/// Removes a Kiri-owned volume after verifying its `dev.kiri.k8s` label,
/// ignoring 404 and propagating any inspect/delete failure or ownership error.
pub(crate) fn delete_owned_volume_with(
    name: &str,
    mut request: impl FnMut(&str, &str) -> io::Result<client::Response>,
) -> io::Result<()> {
    let r = request("GET", &format!("/volumes/{name}"))?;
    if r.status == 404 {
        return Ok(());
    }
    if !r.ok() {
        return Err(io::Error::other(format!("volume {name}: {}", r.error())));
    }
    if r.json()["Labels"][LABEL].is_null() {
        return Err(io::Error::other(format!(
            "refusing to delete volume `{name}` without Kiri's `{LABEL}` label"
        )));
    }
    let del = request("DELETE", &format!("/volumes/{name}?force=1"))?;
    if !del.ok() && del.status != 404 {
        return Err(io::Error::other(format!("volume {name} was not deleted: {}", del.error())));
    }
    Ok(())
}

fn wait_for_node_ready(container: &str, k8s_node_name: Option<&str>, initial_restarts: Option<u64>) -> io::Result<()> {
    let tail_logs = |tty: bool| {
        client::request(
            "GET",
            &format!("/containers/{container}/logs?stdout=1&stderr=1&tail={CRASH_LOG_LINES}"),
            None,
        )
        .ok()
        .filter(|r| r.ok())
        .map(|r| decode_log_lines(&r.body, tty, CRASH_LOG_LINES))
        .unwrap_or_default()
    };
    wait_for_container_ready_with(
        container,
        initial_restarts,
        Duration::from_secs(180),
        Duration::from_secs(1),
        || client::get(&format!("/containers/{container}/json")),
        || match k8s_node_name {
            Some(node_name) => {
                let query = r#"jsonpath={.status.conditions[?(@.type=="Ready")].status}"#;
                matches!(
                    client::exec(NAME, &["timeout", "-s", "KILL", "20", "kubectl", "get", "node", node_name, "-o", query]),
                    Ok((0, out)) if k8s_nodes::node_condition_ready(&out)
                )
            }
            None => {
                let query = r#"jsonpath={.items[*].status.conditions[?(@.type=="Ready")].status}"#;
                matches!(
                    client::exec(NAME, &["timeout", "-s", "KILL", "20", "kubectl", "get", "nodes", "-o", query]),
                    Ok((0, out)) if k8s_nodes::any_node_ready(&out)
                )
            }
        },
        tail_logs,
        || {
            let _ = client::request("POST", &format!("/containers/{container}/stop"), None);
        },
    )
}

fn delete_worker_password_secret(idx: u8) {
    let secret = k8s_nodes::node_password_secret(idx);
    let _ = client::exec(
        NAME,
        &["timeout", "-s", "KILL", "20", "kubectl", "-n", "kube-system", "delete", "secret", &secret, "--ignore-not-found"],
    );
}

/// Removes stale `kiri-worker-<idx>` Kubernetes `Node` objects and password
/// secrets left behind after a forced scale-down while the cluster was stopped.
fn prune_stale_worker_nodes(target_nodes: u8) {
    let Ok((0, out)) = client::exec(NAME, &["timeout", "-s", "KILL", "20", "kubectl", "get", "nodes", "-o", "json"]) else {
        return;
    };
    let Some(at) = out.find("\n{").map(|i| i + 1).or_else(|| out.starts_with('{').then_some(0)) else {
        return;
    };
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&out[at..]) else {
        return;
    };
    for idx in k8s_nodes::stale_worker_indices_in_nodes(&parsed, target_nodes) {
        let whost = k8s_nodes::worker_hostname(idx);
        let _ = client::exec(
            NAME,
            &["timeout", "-s", "KILL", "20", "kubectl", "delete", "node", &whost, "--ignore-not-found"],
        );
        delete_worker_password_secret(idx);
    }
}

fn ensure_worker(idx: u8, cfg: &Config, zfs: bool, image: &str, recreate_if_stale_running: bool) -> io::Result<()> {
    let wname = k8s_nodes::worker_name(idx);
    let whost = k8s_nodes::worker_hostname(idx);
    let want_made = worker_made_with(cfg, zfs);
    let existing = inspect_existing_container(&wname)?;
    let mut need_create = existing.is_none();
    if let Some(info) = existing {
        verify_owned_container(&info, &wname)?;
        let unpinned = image == DEFAULT_IMAGE && !is_pinned_config(info["Image"].as_str());
        let stale_cfg = info["Config"]["Labels"][CONFIG_LABEL].as_str() != Some(want_made.as_str());
        let wrong_net = info["HostConfig"]["NetworkMode"].as_str() != Some(NETWORK_NAME);
        let running = info["State"]["Running"] == true;
        if unpinned || wrong_net || (stale_cfg && (!running || recreate_if_stale_running)) {
            let del_path = k8s_nodes::container_delete_path_by_id(info["Id"].as_str(), &wname)
                .map_err(io::Error::other)?;
            println!("recreating worker {wname}…");
            ok(client::request("DELETE", &del_path, None))?;
            delete_worker_password_secret(idx);
            need_create = true;
        }
    }
    if need_create {
        let wvol = k8s_nodes::worker_volume(idx);
        ensure_k8s_volume(&wvol, &worker_volume_create_body(idx, zfs))?;
        delete_worker_password_secret(idx);
        let cmd = k8s_nodes::worker_cmd(idx, &cfg.k3s_args, zfs);
        let body = json!({
            "Image": image,
            "Cmd": cmd,
            "Hostname": whost,
            "Labels": {
                LABEL: "1",
                ROLE_LABEL: ROLE_WORKER,
                CONFIG_LABEL: want_made,
            },
            "HostConfig": {
                "Privileged": true,
                "NetworkMode": NETWORK_NAME,
                "Tmpfs": {"/run": "", "/var/run": ""},
                "Binds": worker_binds_for(idx, zfs),
                "RestartPolicy": {"Name": "unless-stopped"},
            },
        });
        ok(client::request("POST", &format!("/containers/create?name={wname}"), Some(&body)))?;
        if image == DEFAULT_IMAGE {
            let created = client::get(&format!("/containers/{wname}/json"))?;
            if !is_pinned_config(created["Image"].as_str()) {
                if verify_owned_container(&created, &wname).is_ok()
                    && let Ok(del_path) = k8s_nodes::container_delete_path_by_id(created["Id"].as_str(), &wname)
                {
                    let _ = client::request("DELETE", &del_path, None);
                }
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("refusing to start privileged {wname}: container image digest {:?} does not match pinned {DEFAULT_IMAGE}", created["Image"].as_str()),
                ));
            }
        }
    }
    let started = client::request("POST", &format!("/containers/{wname}/start"), None)?;
    if !started.ok() && started.status != 304 {
        return Err(io::Error::other(format!("{wname}: {}", started.error())));
    }
    let initial_restarts = client::get(&format!("/containers/{wname}/json"))
        .ok()
        .and_then(|v| v["RestartCount"].as_u64());
    println!("waiting for worker {whost}…");
    wait_for_node_ready(&wname, Some(&whost), initial_restarts)
}

/// Atomically preflights every targeted worker BEFORE any drain or deletion:
/// verifies volume ownership (never deleting an unlabelled volume) and, unless
/// `force` is set, fails closed if the cluster is stopped, if `kubectl get pv`
/// fails or returns invalid JSON, or if any targeted worker holds pinned PVs.
pub(crate) fn preflight_worker_removal_with(
    remove_workers: &[u8],
    force: bool,
    server_running: bool,
    mut exec_get_pv: impl FnMut() -> io::Result<(i64, String)>,
    mut request: impl FnMut(&str, &str) -> io::Result<client::Response>,
) -> io::Result<()> {
    for &idx in remove_workers {
        let wvol = k8s_nodes::worker_volume(idx);
        let r = request("GET", &format!("/volumes/{wvol}"))?;
        if r.ok() && r.json()["Labels"][LABEL].is_null() {
            return Err(io::Error::other(format!(
                "refusing to delete volume `{wvol}` without Kiri's `{LABEL}` label"
            )));
        }
        if !r.ok() && r.status != 404 {
            return Err(io::Error::other(format!("volume {wvol}: {}", r.error())));
        }
    }
    if force {
        return Ok(());
    }
    if !server_running {
        return Err(io::Error::other(
            "cannot verify local PersistentVolumes while Kubernetes is stopped; start the cluster first or pass --force to remove workers anyway",
        ));
    }
    let (code, out) = exec_get_pv().map_err(|e| {
        io::Error::other(format!(
            "could not check PersistentVolumes before removing workers (pass --force to remove anyway): {e}"
        ))
    })?;
    if code != 0 {
        return Err(io::Error::other(format!(
            "could not check PersistentVolumes before removing workers (pass --force to remove anyway): {}",
            out.trim().lines().last().unwrap_or("kubectl get pv failed")
        )));
    }
    let at = out.find("\n{").map(|i| i + 1).or_else(|| out.starts_with('{').then_some(0));
    let Some(parsed) = at.and_then(|i| serde_json::from_str::<serde_json::Value>(&out[i..]).ok()) else {
        return Err(io::Error::other(
            "could not parse PersistentVolumes before removing workers (pass --force to remove anyway)",
        ));
    };
    let hits = k8s_nodes::check_pinned_pvs_for_workers(&parsed, remove_workers).map_err(|reason| {
        io::Error::other(format!(
            "could not validate PersistentVolumes before removing workers (pass --force to remove anyway): {reason}"
        ))
    })?;
    if !hits.is_empty() {
        let detail: Vec<String> = hits
            .into_iter()
            .map(|(idx, pvs)| format!("{} ({})", k8s_nodes::worker_hostname(idx), pvs.join(", ")))
            .collect();
        return Err(io::Error::other(format!(
            "worker(s) hold local PersistentVolumes: {}; pass --force to delete them with the node(s)",
            detail.join("; ")
        )));
    }
    Ok(())
}

fn preflight_worker_removal(remove_workers: &[u8], force: bool, server_running: bool) -> io::Result<()> {
    preflight_worker_removal_with(
        remove_workers,
        force,
        server_running,
        || client::exec(NAME, &["timeout", "-s", "KILL", "20", "kubectl", "get", "pv", "-o", "json"]),
        |method, path| client::request(method, path, None),
    )
}

pub(crate) fn drain_and_remove_worker_with(
    idx: u8,
    delete_path: &str,
    force: bool,
    server_running: bool,
    mut exec: impl FnMut(&[&str]) -> io::Result<(i64, String)>,
    mut request: impl FnMut(&str, &str) -> io::Result<client::Response>,
) -> io::Result<()> {
    let wname = k8s_nodes::worker_name(idx);
    let whost = k8s_nodes::worker_hostname(idx);
    if server_running {
        println!("draining worker {whost}…");
        let drain = exec(&[
            "timeout", "-s", "KILL", "70", "kubectl", "drain", &whost,
            "--ignore-daemonsets", "--delete-emptydir-data", "--force", "--timeout=60s",
        ]);
        match drain {
            Ok((0, _)) => {}
            Ok((_, out)) if !force => {
                let _ = exec(&["timeout", "-s", "KILL", "20", "kubectl", "uncordon", &whost]);
                return Err(io::Error::other(format!(
                    "could not drain {whost} (pass --force to remove anyway): {}",
                    out.trim().lines().last().unwrap_or("drain failed")
                )));
            }
            Err(e) if !force => {
                let _ = exec(&["timeout", "-s", "KILL", "20", "kubectl", "uncordon", &whost]);
                return Err(io::Error::other(format!("could not drain {whost} (pass --force to remove anyway): {e}")));
            }
            _ => {}
        }
        let _ = exec(&["timeout", "-s", "KILL", "20", "kubectl", "delete", "node", &whost, "--ignore-not-found"]);
        let secret = k8s_nodes::node_password_secret(idx);
        let _ = exec(&["timeout", "-s", "KILL", "20", "kubectl", "-n", "kube-system", "delete", "secret", &secret, "--ignore-not-found"]);
    }
    let del_c = request("DELETE", delete_path)?;
    if !del_c.ok() && del_c.status != 404 {
        return Err(io::Error::other(format!("worker container {wname} was not deleted: {}", del_c.error())));
    }
    delete_owned_volume_with(&k8s_nodes::worker_volume(idx), request)
}

fn drain_and_remove_worker(idx: u8, delete_path: &str, force: bool, server_running: bool) -> io::Result<()> {
    drain_and_remove_worker_with(
        idx,
        delete_path,
        force,
        server_running,
        |args| client::exec(NAME, args),
        |m, p| client::request(m, p, None),
    )
}

fn exists() -> io::Result<bool> {
    Ok(client::request("GET", &format!("/containers/{NAME}/json"), None)?.ok())
}

/// Returns `Some(exit_code)` when `/containers/kiri-k8s/json` shows that the
/// node container is no longer running (`State.Running == false` /
/// `State.Status == "exited"`) or has already crashed and been restarted by its
/// `unless-stopped` policy (`RestartCount > initial_restarts`).
pub(crate) fn node_exit_code(info: &serde_json::Value, initial_restarts: Option<u64>) -> Option<i64> {
    let state = &info["State"];
    let exit_code = state["ExitCode"].as_i64().unwrap_or(1);
    let running = state["Running"].as_bool();
    let status = state["Status"].as_str();
    if running == Some(false) || matches!(status, Some("exited" | "dead" | "created")) {
        return Some(exit_code);
    }
    if let (Some(base), Some(cur)) = (initial_restarts, info["RestartCount"].as_u64())
        && cur > base
    {
        return Some(exit_code);
    }
    None
}

/// Extracts the last `keep` non-empty lines from `/containers/{id}/logs` output,
/// stripping Docker's 8-byte multiplexed stream headers when `!tty`.
pub(crate) fn decode_log_lines(body: &[u8], tty: bool, keep: usize) -> Vec<String> {
    let mut text = Vec::with_capacity(body.len());
    if tty {
        text.extend_from_slice(body);
    } else {
        let mut rest = body;
        while !rest.is_empty() {
            if rest.len() >= 8 && rest[0] <= 2 && rest[1..4] == [0, 0, 0] {
                let len = u32::from_be_bytes([rest[4], rest[5], rest[6], rest[7]]) as usize;
                let end = (8 + len).min(rest.len());
                text.extend_from_slice(&rest[8..end]);
                rest = &rest[end..];
            } else {
                text.extend_from_slice(rest);
                break;
            }
        }
    }
    let decoded = String::from_utf8_lossy(&text);
    let all: Vec<String> = decoded
        .split('\n')
        .map(|l| l.trim_end_matches('\r').to_owned())
        .filter(|l| !l.trim().is_empty())
        .collect();
    all[all.len().saturating_sub(keep)..].to_vec()
}

/// Formats an immediate startup crash error for `container` with its exit code
/// and last log lines.
pub(crate) fn format_container_crash_error(container: &str, exit_code: i64, log_lines: &[String]) -> String {
    let base = format!(
        "the node ({container}) exited before becoming ready (exit code {exit_code}); see `docker --context {CONTEXT} logs {container}`"
    );
    if log_lines.is_empty() {
        base
    } else {
        format!("{base}:\n  {}", log_lines.join("\n  "))
    }
}

/// Polls until `check_kubectl_ready` succeeds, failing fast with `container`'s
/// last log lines if `inspect` reports that it exited or crash-looped.
pub(crate) fn wait_for_container_ready_with(
    container: &str,
    initial_restarts: Option<u64>,
    timeout: Duration,
    poll_interval: Duration,
    mut inspect: impl FnMut() -> io::Result<serde_json::Value>,
    mut check_kubectl_ready: impl FnMut() -> bool,
    mut fetch_tail_logs: impl FnMut(bool) -> Vec<String>,
    mut on_crash: impl FnMut(),
) -> io::Result<()> {
    let deadline = Instant::now() + timeout;
    let mut base_restarts = initial_restarts;
    loop {
        if let Ok(info) = inspect() {
            let base = *base_restarts.get_or_insert_with(|| info["RestartCount"].as_u64().unwrap_or(0));
            if let Some(code) = node_exit_code(&info, Some(base)) {
                let tty = info["Config"]["Tty"].as_bool().unwrap_or(false);
                let lines = fetch_tail_logs(tty);
                on_crash();
                return Err(io::Error::other(format_container_crash_error(container, code, &lines)));
            }
        }
        if check_kubectl_ready() {
            return Ok(());
        }
        if let Ok(info) = inspect() {
            let base = *base_restarts.get_or_insert_with(|| info["RestartCount"].as_u64().unwrap_or(0));
            if let Some(code) = node_exit_code(&info, Some(base)) {
                let tty = info["Config"]["Tty"].as_bool().unwrap_or(false);
                let lines = fetch_tail_logs(tty);
                on_crash();
                return Err(io::Error::other(format_container_crash_error(container, code, &lines)));
            }
        }
        if Instant::now() > deadline {
            return Err(io::Error::other(format!(
                "the node ({container}) was not ready after 3 minutes; see `docker --context {CONTEXT} logs {container}`"
            )));
        }
        std::thread::sleep(poll_interval);
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn wait_for_ready_with(
    initial_restarts: Option<u64>,
    timeout: Duration,
    poll_interval: Duration,
    inspect: impl FnMut() -> io::Result<serde_json::Value>,
    check_kubectl_ready: impl FnMut() -> bool,
    fetch_tail_logs: impl FnMut(bool) -> Vec<String>,
    on_crash: impl FnMut(),
) -> io::Result<()> {
    wait_for_container_ready_with(
        NAME,
        initial_restarts,
        timeout,
        poll_interval,
        inspect,
        check_kubectl_ready,
        fetch_tail_logs,
        on_crash,
    )
}

fn wait_for_ready(initial_restarts: Option<u64>) -> io::Result<()> {
    wait_for_node_ready(NAME, None, initial_restarts)
}

fn start(use_context: bool, requested_nodes: Option<u8>) -> io::Result<()> {
    start_inner(use_context, requested_nodes, false)
}

fn start_inner(use_context: bool, requested_nodes: Option<u8>, recreate_stale_workers: bool) -> io::Result<()> {
    ensure_daemon()?;
    let t0 = Instant::now();
    let path = config_path()?;
    let live_workers = live_worker_indices()?;
    let live_total = live_workers.iter().copied().max().unwrap_or(0).saturating_add(1);

    let cfg = if let Some(n) = requested_nodes {
        if !live_workers.is_empty() && n < live_total {
            return Err(io::Error::other(format!(
                "cluster currently has {live_total} nodes; use `kiri k8s set --nodes {n}` to scale down"
            )));
        }
        let mut c = load_config_for_edit(&path)?;
        let want_opt = (n > 1).then_some(n);
        if c.nodes != want_opt {
            c.nodes = want_opt;
            save_config_to(&path, &c)?;
        }
        c
    } else {
        let mut c = load_config_from(&path);
        // `start` never removes existing workers; if live workers exceed the
        // saved count (for example Windows' two k8s.json copies), raise and persist it
        // (refusing to overwrite a malformed k8s.json).
        let plan = k8s_nodes::plan_reconcile(c.node_count(), &live_workers, false);
        if plan.effective_nodes != c.node_count() {
            let mut editable = load_config_for_edit(&path)?;
            editable.nodes = (plan.effective_nodes > 1).then_some(plan.effective_nodes);
            save_config_to(&path, &editable)?;
            c = editable;
        }
        c
    };

    let zfs = daemon_storage_zfs();
    let multi = cfg.is_multi_node();
    let want = cfg.api_port();
    let repo = IMAGE.0;
    let tag = cfg.version_tag();
    let image = cfg.image();

    if multi {
        ensure_k8s_network()?;
        ensure_k8s_volume(JOIN_VOLUME, &join_volume_create_body())?;
    }

    // A stopped node keeps its port unless something else has taken it since;
    // then it is made again (its state is in the volume) on a free one.
    let mut moved_to = None;
    if let Some(info) = inspect_existing_container(NAME)? {
        verify_owned_container(&info, NAME)?;
        if image == DEFAULT_IMAGE && !is_pinned_config(info["Image"].as_str()) {
            let del_path = k8s_nodes::container_delete_path_by_id(info["Id"].as_str(), NAME)
                .map_err(io::Error::other)?;
            println!("recreating the node from the verified {DEFAULT_IMAGE} image…");
            ok(client::request("DELETE", &del_path, None))?;
        } else {
            let made_label = info["Config"]["Labels"][CONFIG_LABEL].as_str();
            let want_made = made_with_for(&cfg, zfs);
            let wrong_net = multi && info["HostConfig"]["NetworkMode"].as_str() != Some(NETWORK_NAME);
            if info["State"]["Running"] != true || wrong_net || (zfs && made_label != Some(want_made.as_str())) {
                // Settings changed while it was stopped (a node from before the label: its port),
                // or transitioning 1 <-> multi-node, or a ZFS node made without ext4 loopback.
                let stale = wrong_net
                    || match made_label {
                        Some(made) => made != want_made,
                        None => zfs || multi || bound_port(&info) != Some(want),
                    };
                if stale {
                    let del_path = k8s_nodes::container_delete_path_by_id(info["Id"].as_str(), NAME)
                        .map_err(io::Error::other)?;
                    println!("applying the changed settings (the cluster's state is kept)…");
                    ok(client::request("DELETE", &del_path, None))?;
                } else if info["State"]["Running"] != true
                    && let Some(held) = bound_port(&info).filter(|&p| !port_free(p, cfg.lan))
                {
                    let del_path = k8s_nodes::container_delete_path_by_id(info["Id"].as_str(), NAME)
                        .map_err(io::Error::other)?;
                    let port = pick_port(want, cfg.lan)?;
                    println!("port {held} is in use now; moving the API server to {port}…");
                    ok(client::request("DELETE", &del_path, None))?;
                    moved_to = Some(port);
                }
            }
        }
    }
    let mut pulled_image = false;
    if inspect_existing_container(NAME)?.is_none() {
        let port = match moved_to {
            Some(p) => p,
            None => pick_port(want, cfg.lan)?,
        };
        if port != want {
            println!("port {want} is in use; the API server takes {port}");
        }
        ensure_k3s_image(repo, tag, &image)?;
        pulled_image = true;
        ok(client::request("POST", "/volumes/create", Some(&volume_create_body(zfs))))?;
        let cmd = server_cmd_for(&cfg, zfs);
        let mut host_cfg = json!({
            "Privileged": true,
            "Tmpfs": {"/run": "", "/var/run": ""},
            "Binds": server_binds_for(zfs, multi),
            "PortBindings": {"6443/tcp": [{"HostIp": if cfg.lan { "0.0.0.0" } else { "127.0.0.1" }, "HostPort": port.to_string()}]},
            "RestartPolicy": {"Name": "unless-stopped"},
        });
        if multi {
            host_cfg["NetworkMode"] = json!(NETWORK_NAME);
        }
        let body = json!({
            "Image": image,
            "Cmd": cmd,
            "Hostname": SERVER_HOSTNAME,
            "Labels": {
                LABEL: "1",
                ROLE_LABEL: ROLE_SERVER,
                PORT_LABEL: port.to_string(),
                CONFIG_LABEL: made_with_for(&cfg, zfs),
            },
            "ExposedPorts": {"6443/tcp": {}},
            "HostConfig": host_cfg,
        });
        ok(client::request("POST", &format!("/containers/create?name={NAME}"), Some(&body)))?;
        if image == DEFAULT_IMAGE {
            let created = client::get(&format!("/containers/{NAME}/json"))?;
            if !is_pinned_config(created["Image"].as_str()) {
                if verify_owned_container(&created, NAME).is_ok()
                    && let Ok(del_path) = k8s_nodes::container_delete_path_by_id(created["Id"].as_str(), NAME)
                {
                    let _ = client::request("DELETE", &del_path, None);
                }
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("refusing to start privileged {NAME}: container image digest {:?} does not match pinned {DEFAULT_IMAGE}", created["Image"].as_str()),
                ));
            }
        }
    }
    if !multi {
        cleanup_multinode_shared_resources();
    }
    let started = client::request("POST", &format!("/containers/{NAME}/start"), None)?;
    if !started.ok() && started.status != 304 {
        return Err(io::Error::other(started.error()));
    }
    let initial_info = client::get(&format!("/containers/{NAME}/json")).ok();
    let initial_restarts = initial_info.as_ref().and_then(|v| v["RestartCount"].as_u64());
    let mut host_names_written = false;
    if initial_info.as_ref().is_none_or(|v| node_exit_code(v, None).is_none()) {
        // Early, so a new cluster's CoreDNS and user manifests (e.g. a custom CNI) apply right away.
        host_names_written = host_names().unwrap_or_else(|e| {
            if client::get(&format!("/containers/{NAME}/json")).ok().is_none_or(|v| node_exit_code(&v, initial_restarts).is_none()) {
                println!("pods may not resolve host.docker.internal: {e}");
            }
            false
        });
        if let Err(e) = sync_user_manifests()
            && client::get(&format!("/containers/{NAME}/json")).ok().is_none_or(|v| node_exit_code(&v, initial_restarts).is_none())
        {
            println!("user manifests from ~/.kiri/k8s-manifests were not synced: {e}");
        }
    }
    println!("waiting for the node…");
    wait_for_ready(initial_restarts)?;
    prune_stale_worker_nodes(cfg.node_count());
    if host_names_written {
        if let Err(e) = restart_coredns() {
            println!("pods may not resolve host.docker.internal until CoreDNS restarts: {e}");
        }
    }
    if multi {
        if !pulled_image {
            ensure_k3s_image(repo, tag, &image)?;
        }
        write_join_token()?;
        for idx in k8s_nodes::desired_workers(cfg.node_count()) {
            ensure_worker(idx, &cfg, zfs, &image, recreate_stale_workers)?;
        }
    }
    let port = bound_port(&client::get(&format!("/containers/{NAME}/json"))?).unwrap_or(API_PORT);
    kubeconfig(use_context, port)?;
    let moved = if port != want { format!(" ({want} was in use)") } else { String::new() };
    let nodes_note = if multi { format!(" ({} nodes)", cfg.node_count()) } else { String::new() };
    println!("Kubernetes is ready in {:.0} s{nodes_note}, API on 127.0.0.1:{port}{moved}: kubectl --context {CONTEXT} get nodes", t0.elapsed().as_secs_f64());
    Ok(())
}

pub(crate) fn is_pinned_config(id: Option<&str>) -> bool {
    id.is_some_and(|d| PINNED_CONFIGS.contains(&d))
}

fn check_stream_pull_error(body: &[u8]) -> io::Result<()> {
    if let Some(e) = String::from_utf8_lossy(body)
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find_map(|v| v["error"].as_str().or_else(|| v["message"].as_str()).map(str::to_owned))
    {
        return Err(io::Error::other(e));
    }
    Ok(())
}

fn local_default_k3s_verified() -> io::Result<bool> {
    let r = client::request("GET", &format!("/images/{DEFAULT_IMAGE}/json"), None)?;
    if r.status == 404 {
        return Ok(false);
    }
    if !r.ok() {
        return Err(io::Error::other(r.error()));
    }
    Ok(is_pinned_config(r.json()["Id"].as_str()))
}

fn ensure_k3s_image(repo: &str, tag: &str, image: &str) -> io::Result<()> {
    if image == DEFAULT_IMAGE {
        if local_default_k3s_verified()? {
            return Ok(());
        }
        println!("pulling {DEFAULT_IMAGE} (pinned digest)…");
        let pulled = ok(client::request("POST", &format!("/images/create?fromImage={PINNED_IMAGE}"), None))?;
        check_stream_pull_error(&pulled.body)?;
        ok(client::request("POST", &format!("/images/{PINNED_IMAGE}/tag?repo={repo}&tag={tag}"), None))?;
        if !local_default_k3s_verified()? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("pulled {DEFAULT_IMAGE} does not match pinned config digest"),
            ));
        }
        return Ok(());
    }
    println!("pulling {repo}:{tag}…");
    let pulled = ok(client::request("POST", &format!("/images/create?fromImage={repo}&tag={tag}"), None))?;
    check_stream_pull_error(&pulled.body)
}

/// k3s' own kubeconfig, from the node.
fn k3s_yaml() -> io::Result<String> {
    let (code, raw) = client::exec(NAME, &["cat", "/etc/rancher/k3s/k3s.yaml"])?;
    if code != 0 || !raw.contains("server:") {
        return Err(io::Error::other("could not read the cluster's kubeconfig"));
    }
    Ok(raw)
}

/// The names every container has in /etc/hosts for the host. A pod's
/// lookups go to CoreDNS, which forwards to the node's resolver, and the
/// node is on the default bridge, which has no embedded DNS: upstream says
/// NXDOMAIN. Docker Desktop's and OrbStack's clusters answer them.
const HOST_NAMES: [&str; 3] = ["host.docker.internal", "host.kiri.internal", "gateway.docker.internal"];
/// Where k3s applies manifests from, at its start and whenever one changes.
/// It is in the cluster's volume, so the file outlives the node container
/// and k3s upgrades (they replace only k3s' own manifests).
const MANIFESTS: &str = "/var/lib/rancher/k3s/server/manifests";
const HOST_MANIFEST: &str = "kiri-host-names.yaml";
/// Isolated subdirectory under k3s's manifests folder for user manifests from
/// `~/.kiri/k8s-manifests`, so syncing user manifests never hides or clobbers
/// k3s's own built-in manifests (`coredns.yaml`, `local-storage.yaml`, etc.)
/// or `kiri-host-names.yaml`.
const USER_MANIFESTS: &str = "/var/lib/rancher/k3s/server/manifests/kiri-user";

/// A safe filename in `~/.kiri/k8s-manifests`: `*.yaml`, `*.yml`, or `*.json`
/// with only ASCII letters, digits, `.`, `_`, or `-`, not starting with `.` or `-`.
pub(crate) fn valid_manifest_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 128 || name.starts_with('.') || name.starts_with('-') || name.contains("..") {
        return false;
    }
    if !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')) {
        return false;
    }
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".yaml") || lower.ends_with(".yml") || lower.ends_with(".json")
}

/// Reads valid manifest files (`*.yaml`, `*.yml`, `*.json`) from `dir`, sorted by filename.
pub(crate) fn collect_user_manifests(dir: &std::path::Path) -> io::Result<Vec<(String, String)>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        if !ft.is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !valid_manifest_name(&name) {
            continue;
        }
        if entry.metadata()?.len() > MAX_MANIFEST_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("manifest `{name}` exceeds {} MiB", MAX_MANIFEST_BYTES >> 20),
            ));
        }
        let body = std::fs::read_to_string(entry.path())?;
        out.push((name, body));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// Syncs `~/.kiri/k8s-manifests` into `/var/lib/rancher/k3s/server/manifests/kiri-user`
/// inside the running k3s node container without touching k3s's built-in manifests.
fn sync_user_manifests() -> io::Result<()> {
    let dir = manifests_dir()?;
    let items = collect_user_manifests(&dir)?;
    if items.is_empty() {
        let (code, out) = client::exec(NAME, &["rm", "-rf", USER_MANIFESTS])?;
        if code != 0 {
            return Err(io::Error::other(format!("could not clean {USER_MANIFESTS}: {}", out.trim())));
        }
        return Ok(());
    }
    // Remove any previous user manifests not in the current list, then write changed ones atomically.
    let clean_script = format!(
        "set -e; d={USER_MANIFESTS}; mkdir -p \"$d\"; \
         for f in \"$d\"/*; do [ -e \"$f\" ] || continue; b=$(basename \"$f\"); keep=0; \
         for w in \"$@\"; do [ \"$b\" = \"$w\" ] && keep=1 && break; done; \
         [ \"$keep\" = 1 ] || rm -f \"$f\"; done"
    );
    let mut clean_cmd: Vec<&str> = vec!["sh", "-c", &clean_script, "sh"];
    for (name, _) in &items {
        clean_cmd.push(name.as_str());
    }
    let (code, out) = client::exec(NAME, &clean_cmd)?;
    if code != 0 {
        return Err(io::Error::other(format!("could not prepare {USER_MANIFESTS}: {}", out.trim())));
    }
    let write_script = format!(
        "set -e; d={USER_MANIFESTS}; f=\"$d/$1\"; t=\"$d/.$1.tmp\"; \
         printf '%s' \"$2\" > \"$t\"; \
         if cmp -s \"$t\" \"$f\"; then rm -f \"$t\"; else mv \"$t\" \"$f\"; fi"
    );
    for (name, body) in &items {
        let (code, out) = client::exec(NAME, &["sh", "-c", &write_script, "sh", name.as_str(), body.as_str()])?;
        if code != 0 {
            return Err(io::Error::other(format!("could not write {USER_MANIFESTS}/{name}: {}", out.trim())));
        }
    }
    Ok(())
}

/// k3s' CoreDNS imports `*.server` from the `coredns-custom` ConfigMap as
/// server blocks of their own: one for the host's names answers them with
/// the host's address (A; AAAA has no records), and only them, so
/// everything else resolves as before. A `hosts` block in a `.override`
/// would clash with the NodeHosts one k3s' Corefile already has.
fn host_manifest() -> String {
    let addr = if crate::hostrelay::wsl_host_active() {
        crate::hostrelay::WSL_HOST_ADDR_STR
    } else {
        crate::daemon::ports::HOST_ADDR
    };
    let zones: Vec<String> = HOST_NAMES.iter().map(|n| format!("{n}:53")).collect();
    format!(
        "# Written by Kiri at each `kiri k8s start`: pods resolve the host's names, as containers do.\n\
apiVersion: v1\n\
kind: ConfigMap\n\
metadata:\n\
\x20 name: coredns-custom\n\
\x20 namespace: kube-system\n\
data:\n\
\x20 kiri-host.server: |\n\
\x20   {zones} {{\n\
\x20       hosts {{\n\
\x20           {addr} {names}\n\
\x20       }}\n\
\x20   }}\n",
        zones = zones.join(" "),
        names = HOST_NAMES.join(" "),
    )
}

/// A CoreDNS that was running before the manifest was there doesn't see it
/// (its `reload` watches the Corefile, not what it imports), so once k3s
/// has applied the ConfigMap, CoreDNS is restarted: only when the manifest
/// was just written, so a cluster's first start with it, or a Kiri that
/// changes it.
fn restart_coredns() -> io::Result<()> {
    let script = "k='kubectl -n kube-system'; for i in $(seq 90); do \
         if $k get configmap coredns-custom -o name >/dev/null 2>&1 && $k get deployment coredns -o name >/dev/null 2>&1; then exec $k rollout restart deployment coredns; fi; sleep 1; done; \
         echo 'the coredns-custom ConfigMap was not applied in 90 s'; exit 1";
    let (code, out) = client::exec(NAME, &["timeout", "-s", "KILL", "120", "sh", "-c", script])?;
    if code != 0 {
        return Err(io::Error::other(out.trim().to_owned()));
    }
    Ok(())
}

/// Puts the host-names manifest in the node, unless it is there already as
/// it should be. Whether it was written.
fn host_names() -> io::Result<bool> {
    let script = format!(
        "set -e; d={MANIFESTS}; f=$d/{HOST_MANIFEST}; mkdir -p $d; printf '%s' \"$1\" > $d/.kiri-host-names.tmp; \
         if cmp -s $d/.kiri-host-names.tmp $f; then rm -f $d/.kiri-host-names.tmp; else mv $d/.kiri-host-names.tmp $f; echo written; fi"
    );
    let manifest = host_manifest();
    let (code, out) = client::exec(NAME, &["sh", "-c", &script, "sh", &manifest])?;
    if code != 0 {
        return Err(io::Error::other(format!("could not write {MANIFESTS}/{HOST_MANIFEST}: {}", out.trim())));
    }
    Ok(out.contains("written"))
}

/// The cluster's kubeconfig, renamed to `kiri`, at ~/.kiri/kubeconfig, and
/// its cluster, user and context put into kubectl's file (src/kubeconfig.rs),
/// with no kubectl needed: the app's `kiri k8s start` runs with launchd's
/// PATH, where none is found. Whether kubectl's file changed.
fn kubeconfig(use_context: bool, port: u16) -> io::Result<bool> {
    let ctx = CONTEXT.get();
    let raw = k3s_yaml()?;
    let ours = if ctx == "kiri" {
        crate::kubeconfig::from_k3s(&raw, port)
    } else {
        crate::kubeconfig::from_k3s_named(&raw, ctx, port)
    }
    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("refused unsafe k3s kubeconfig: {e}")))?;
    let own = home()?.join(crate::flavor::STATE.get()).join("kubeconfig");
    std::fs::create_dir_all(own.parent().expect("has a parent"))?;
    std::fs::write(&own, &ours)?;
    std::fs::set_permissions(&own, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    let Some(kube) = crate::kubeconfig::path() else {
        println!("kubeconfig: {} (HOME is not set, so not in ~/.kube/config)", own.display());
        return Ok(false);
    };
    let changed = crate::kubeconfig::install(&kube, &ours, CONTEXT.get(), use_context)?;
    if changed {
        println!("kubectl context `{CONTEXT}` written to {}", kube.display());
    }
    Ok(changed)
}

/// The context of a cluster that is already running, as at the engine's
/// start, which restarts the node without `kiri k8s start`: written once
/// k3s has its kubeconfig (within `wait`), and rewritten if its port or
/// certificate changed. Nothing when there is no running node.
pub(crate) fn sync(wait: Duration) -> io::Result<bool> {
    let r = client::request("GET", &format!("/containers/{NAME}/json"), None)?;
    let initial = r.json();
    if !r.ok() || initial["State"]["Running"] != true {
        return Ok(false);
    }
    let initial_restarts = initial["RestartCount"].as_u64();
    // A cluster made by an older Kiri gets it here too, at the engine's start.
    let host_names_written = host_names().unwrap_or_else(|e| {
        crate::diag::warn!("host names manifest not written", error = e);
        false
    });
    let deadline = Instant::now() + wait;
    while k3s_yaml().is_err() {
        if let Ok(info) = client::get(&format!("/containers/{NAME}/json"))
            && node_exit_code(&info, initial_restarts).is_some()
        {
            return Err(io::Error::other("the node exited before writing its kubeconfig"));
        }
        if Instant::now() > deadline {
            return Err(io::Error::other("the cluster's kubeconfig was not there in time"));
        }
        std::thread::sleep(Duration::from_secs(2));
    }
    if host_names_written {
        if let Err(e) = restart_coredns() {
            crate::diag::warn!("CoreDNS not restarted for the host names", error = e);
        }
    }
    let port = bound_port(&client::get(&format!("/containers/{NAME}/json"))?).unwrap_or(API_PORT);
    kubeconfig(false, port)
}

/// The engine's start: a node it restarts gets its kubectl context, in
/// the background. A daemon running as root (a Linux host's systemd
/// service) has root's home, not the user's, and leaves it to `kiri k8s`.
pub(crate) fn sync_at_start() {
    #[cfg(target_os = "linux")]
    // SAFETY: geteuid cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let _ = std::thread::Builder::new().name("kiri-k8s-context".into()).spawn(|| {
        for _ in 0..50 {
            if client::alive() {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        match sync(Duration::from_secs(180)) {
            Ok(true) => crate::diag::info!(format!("kubectl context `{CONTEXT}` written")),
            Ok(false) => {}
            Err(e) => crate::diag::warn!("kubectl context not written", error = e),
        }
    });
}

/// Takes the cluster's cluster, context and user out of kubectl's file.
pub(crate) fn forget() {
    let Some(kube) = crate::kubeconfig::path() else { return };
    match crate::kubeconfig::uninstall(&kube, CONTEXT.get()) {
        Ok(true) => println!("removed kubectl context `{CONTEXT}` from {}", kube.display()),
        Ok(false) => {}
        Err(e) => println!("could not remove kubectl context `{CONTEXT}` ({e})"),
    }
}

fn collect_node_list(server_info: &serde_json::Value, cfg: &Config) -> Vec<serde_json::Value> {
    let mut k8s_nodes_map: std::collections::HashMap<String, (bool, String, bool)> = std::collections::HashMap::new();
    if server_info["State"]["Status"] == "running"
        && let Ok((0, out)) = client::exec(NAME, &["timeout", "-s", "KILL", "20", "kubectl", "get", "nodes", "-o", "json"])
        && let Some(at) = out.find("\n{").map(|i| i + 1).or_else(|| out.starts_with('{').then_some(0))
        && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&out[at..])
    {
        for item in parsed["items"].as_array().into_iter().flatten() {
            let Some(name) = item["metadata"]["name"].as_str() else { continue };
            let ready = item["status"]["conditions"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|c| c["type"] == "Ready" && c["status"] == "True");
            let version = item["status"]["nodeInfo"]["kubeletVersion"].as_str().unwrap_or_default().to_owned();
            let is_cp = !item["metadata"]["labels"]["node-role.kubernetes.io/control-plane"].is_null()
                || !item["metadata"]["labels"]["node-role.kubernetes.io/master"].is_null();
            k8s_nodes_map.insert(name.to_owned(), (ready, version, is_cp));
        }
    }
    let mut list = Vec::new();
    let srv_state = server_info["State"]["Status"].as_str().unwrap_or("unknown");
    let (srv_name, srv_ready, srv_ver) = k8s_nodes_map
        .get(SERVER_HOSTNAME)
        .map(|(r, v, _)| (SERVER_HOSTNAME.to_owned(), *r, v.clone()))
        .or_else(|| {
            k8s_nodes_map
                .iter()
                .find(|(_, (_, _, is_cp))| *is_cp)
                .map(|(name, (r, v, _))| (name.clone(), *r, v.clone()))
        })
        .unwrap_or_else(|| (SERVER_HOSTNAME.to_owned(), false, node_version(server_info, cfg).to_owned()));
    list.push(json!({
        "name": srv_name,
        "container": NAME,
        "role": "control-plane",
        "state": srv_state,
        "ready": srv_ready,
        "version": srv_ver,
    }));
    if let Ok(workers) = live_worker_indices() {
        for idx in workers {
            let cname = k8s_nodes::worker_name(idx);
            let hname = k8s_nodes::worker_hostname(idx);
            let winfo = client::get(&format!("/containers/{cname}/json")).ok();
            let wstate = winfo
                .as_ref()
                .and_then(|v| v["State"]["Status"].as_str())
                .unwrap_or("unknown");
            let (wready, wver) = k8s_nodes_map
                .get(&hname)
                .map(|(r, v, _)| (*r, v.clone()))
                .unwrap_or_else(|| (false, cfg.version_tag().to_owned()));
            list.push(json!({
                "name": hname,
                "container": cname,
                "role": ROLE_WORKER,
                "state": wstate,
                "ready": wready,
                "version": wver,
            }));
        }
    }
    list
}

fn status(json: bool) -> io::Result<()> {
    ensure_daemon()?;
    let cfg = config();
    if !exists()? {
        println!("{}", if json { status_json(None, &cfg).to_string() } else { format_status(None, &cfg) });
        return Ok(());
    }
    let info = client::get(&format!("/containers/{NAME}/json"))?;
    let state = info["State"]["Status"].as_str().unwrap_or("unknown").to_owned();
    let node_list = collect_node_list(&info, &cfg);
    if json {
        // The context is put right as below, quietly: the line stays JSON.
        if state == "running" {
            let _ = sync(Duration::ZERO);
        }
        println!("{}", status_json_with_nodes(Some(&info), &cfg, node_list));
        return Ok(());
    }
    println!("{}", format_status_with_nodes(Some(&info), &cfg, Some(&node_list)));
    if state == "running" {
        // A context missing or out of date (written by an older Kiri, or not at all) is put right.
        if let Err(e) = sync(Duration::ZERO) {
            println!("kubectl context `{CONTEXT}` not written: {e}");
        }
        if let Ok((_, out)) = client::exec(NAME, &["timeout", "-s", "KILL", "20", "kubectl", "get", "nodes", "-o", "wide"]) {
            print!("{out}");
        }
    }
    Ok(())
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn delete_engine_state_with(
    mut request: impl FnMut(&str, &str) -> io::Result<client::Response>,
) -> io::Result<()> {
    let _ = request("DELETE", DELETE_NODE_PATH)?;
    // An explicit delete: forced, so a damaged container list (which makes
    // the engine refuse removals it can't vouch for) doesn't keep it; any
    // other refusal is said, not reported as deleted.
    let r = request("DELETE", DELETE_VOLUME_PATH)?;
    if !r.ok() && r.status != 404 {
        return Err(io::Error::other(format!("Kubernetes' state (volume {VOLUME}) was not deleted: {}", r.error())));
    }
    Ok(())
}

/// Removes all Kiri-managed Kubernetes resources in dependency order:
/// labelled workers -> control plane -> labelled `kiri-k8s` network ->
/// labelled worker state volumes -> `kiri-k8s` state volume -> labelled
/// `kiri-k8s-join` volume. Unlabelled resources with colliding names are
/// left untouched, and inspection/deletion errors are propagated.
pub(crate) fn delete_cluster_state_with(
    mut request: impl FnMut(&str, &str) -> io::Result<client::Response>,
) -> io::Result<()> {
    // 0. Preflight control-plane ownership and container IDs before ANY
    // destructive requests so an unlabelled `kiri-k8s` container or missing/
    // malformed ID fails cleanly without touching workers or falling back to
    // name-based force deletion.
    let server_resp = request("GET", &format!("/containers/{NAME}/json"))?;
    let mut server_delete_path: Option<String> = None;
    if server_resp.ok() {
        let info = server_resp.json();
        if info["Config"]["Labels"][LABEL].is_null() {
            return Err(io::Error::other(format!(
                "refusing to delete container `{NAME}` without Kiri's `{LABEL}` label; remove or rename it first"
            )));
        }
        server_delete_path = Some(
            k8s_nodes::container_delete_path_by_id(info["Id"].as_str(), NAME).map_err(io::Error::other)?,
        );
    } else if server_resp.status != 404 {
        return Err(io::Error::other(format!("could not inspect {NAME}: {}", server_resp.error())));
    }
    let server_owned = server_delete_path.is_some();

    // 1. Collect and validate all labelled worker container IDs before deleting any.
    let list = request("GET", "/containers/json?all=1")?;
    if !list.ok() {
        return Err(io::Error::other(format!("could not list containers: {}", list.error())));
    }
    let mut workers: Vec<(u8, String)> = Vec::new();
    for c in list.json().as_array().into_iter().flatten() {
        if c["Labels"][LABEL].is_null() {
            continue;
        }
        for name in c["Names"].as_array().into_iter().flatten().filter_map(|v| v.as_str()) {
            if let Some(idx) = k8s_nodes::worker_index(name) {
                let wname = k8s_nodes::worker_name(idx);
                let path = k8s_nodes::container_delete_path_by_id(c["Id"].as_str(), &wname)
                    .map_err(io::Error::other)?;
                workers.push((idx, path));
            }
        }
    }
    workers.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    workers.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);
    for (idx, path) in workers {
        let wname = k8s_nodes::worker_name(idx);
        let del = request("DELETE", &path)?;
        if !del.ok() && del.status != 404 {
            return Err(io::Error::other(format!("worker container {wname} was not deleted: {}", del.error())));
        }
    }

    // 2. Delete the verified Kiri-owned control plane container by its inspected ID.
    if let Some(path) = server_delete_path {
        let del = request("DELETE", &path)?;
        if !del.ok() && del.status != 404 {
            return Err(io::Error::other(format!("control plane {NAME} was not deleted: {}", del.error())));
        }
    }

    // 3. Delete the dedicated multi-node network if Kiri owns it.
    let net_resp = request("GET", &format!("/networks/{NETWORK_NAME}"))?;
    if net_resp.ok() {
        if !net_resp.json()["Labels"][LABEL].is_null() {
            let del = request("DELETE", &format!("/networks/{NETWORK_NAME}"))?;
            if !del.ok() && del.status != 404 {
                return Err(io::Error::other(format!("Kubernetes network {NETWORK_NAME} was not deleted: {}", del.error())));
            }
        }
    } else if net_resp.status != 404 {
        return Err(io::Error::other(format!("could not inspect network {NETWORK_NAME}: {}", net_resp.error())));
    }

    // 4. Delete labelled worker volumes, the control-plane volume, and the join volume.
    for idx in (1..MAX_NODES).rev() {
        let vname = k8s_nodes::worker_volume(idx);
        let r = request("GET", &format!("/volumes/{vname}"))?;
        if r.ok() {
            if !r.json()["Labels"][LABEL].is_null() {
                let del = request("DELETE", &k8s_nodes::worker_volume_delete_path(idx))?;
                if !del.ok() && del.status != 404 {
                    return Err(io::Error::other(format!("Kubernetes worker state (volume {vname}) was not deleted: {}", del.error())));
                }
            }
        } else if r.status != 404 {
            return Err(io::Error::other(format!("could not inspect volume {vname}: {}", r.error())));
        }
    }
    // Delete `kiri-k8s` volume when a Kiri-owned control-plane container existed
    // (preserving legacy pre-label single-node volumes) or when the volume itself
    // carries Kiri's `dev.kiri.k8s` label. Leave an unrelated unlabelled volume
    // untouched when no Kiri control-plane container existed.
    let vol_resp = request("GET", &format!("/volumes/{VOLUME}"))?;
    if vol_resp.ok() {
        if server_owned || !vol_resp.json()["Labels"][LABEL].is_null() {
            let r = request("DELETE", DELETE_VOLUME_PATH)?;
            if !r.ok() && r.status != 404 {
                return Err(io::Error::other(format!("Kubernetes' state (volume {VOLUME}) was not deleted: {}", r.error())));
            }
        }
    } else if vol_resp.status != 404 {
        return Err(io::Error::other(format!("could not inspect volume {VOLUME}: {}", vol_resp.error())));
    }
    let join_resp = request("GET", &format!("/volumes/{JOIN_VOLUME}"))?;
    if join_resp.ok() {
        if !join_resp.json()["Labels"][LABEL].is_null() {
            let del = request("DELETE", &format!("/volumes/{JOIN_VOLUME}?force=1"))?;
            if !del.ok() && del.status != 404 {
                return Err(io::Error::other(format!("Kubernetes join volume {JOIN_VOLUME} was not deleted: {}", del.error())));
            }
        }
    } else if join_resp.status != 404 {
        return Err(io::Error::other(format!("could not inspect volume {JOIN_VOLUME}: {}", join_resp.error())));
    }
    Ok(())
}

fn delete() -> io::Result<()> {
    ensure_daemon()?;
    delete_cluster_state_with(|method, path| client::request(method, path, None))?;
    let _ = std::fs::remove_file(home()?.join(crate::flavor::STATE.get()).join("kubeconfig"));
    forget();
    println!("Kubernetes deleted, with its state");
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn editing_rejects_malformed_settings() {
        let dir = std::env::temp_dir().join(format!("kiri-k8s-edit-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("k8s.json");
        let bad = br#"{"lan":true,"port":6445,"tls_san":["#;
        std::fs::write(&path, bad).unwrap();
        let err = super::load_config_for_edit(&path)
            .expect_err("malformed settings must not load as defaults");
        assert!(
            err.to_string().contains(&path.display().to_string()),
            "{err}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), bad);

        // No file yet: the defaults, so a first `kiri k8s set` still saves.
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            super::load_config_for_edit(&path).unwrap(),
            super::Config::default()
        );

        std::fs::write(
            &path,
            br#"{"lan":true,"port":6445,"tls_san":["k8s.example"]}"#,
        )
        .unwrap();
        let cfg = super::load_config_for_edit(&path).unwrap();
        assert_eq!(
            (cfg.port, cfg.tls_san),
            (Some(6445), vec!["k8s.example".to_owned()])
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_port_comes_from_the_binding_then_the_label() {
        let running = serde_json::json!({"NetworkSettings": {"Ports": {"6443/tcp": [{"HostIp": "127.0.0.1", "HostPort": "6444"}]}}, "Config": {"Labels": {"dev.kiri.k8s.port": "6450"}}});
        assert_eq!(super::bound_port(&running), Some(6444));
        let stopped = serde_json::json!({"NetworkSettings": {"Ports": {}}, "Config": {"Labels": {"dev.kiri.k8s.port": "6450"}}});
        assert_eq!(super::bound_port(&stopped), Some(6450));
        assert_eq!(super::bound_port(&serde_json::json!({})), None);
    }

    #[test]
    fn the_node_sees_the_host_folders_at_their_own_paths() {
        let b = super::binds();
        assert_eq!(b[0], "kiri-k8s:/var/lib/rancher/k3s");
        let home = if cfg!(target_os = "macos") { "/Users" } else { "/home" };
        assert!(b.contains(&format!("{home}:{home}")), "{b:?}");
        // A node made before the folders were bound is made again.
        let old = serde_json::to_string(&(false, Vec::<String>::new(), 6443u16)).unwrap();
        assert_ne!(super::made_with(&super::Config::default()), old);
    }

    #[test]
    fn api_ports_are_unprivileged() {
        assert_eq!(super::valid_port("6444"), Some(6444));
        for bad in ["80", "1023", "65536", "", "x", "-1"] {
            assert_eq!(super::valid_port(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_busy_port_moves_the_api_to_the_next_free_one() {
        let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = held.local_addr().unwrap().port();
        assert!(!super::port_free(port, false));
        let got = super::pick_port(port, false).unwrap();
        assert!(got > port && got <= port + super::PORT_TRIES, "{got}");
    }

    #[test]
    fn pods_resolve_the_host_names_in_a_server_block_of_their_own() {
        let m = super::host_manifest();
        assert!(m.contains("\n  name: coredns-custom\n  namespace: kube-system\n"), "{m}");
        assert!(m.contains("\n  kiri-host.server: |\n    host.docker.internal:53 host.kiri.internal:53 gateway.docker.internal:53 {\n"), "{m}");
        assert!(m.contains(&format!("\n            {} host.docker.internal host.kiri.internal gateway.docker.internal\n", crate::daemon::ports::HOST_ADDR)), "{m}");
        // No `fallthrough`: the block is for these names only, and nothing else reaches it.
        assert!(!m.contains("fallthrough") && !m.contains('\t'), "{m}");
    }

    #[test]
    fn certificate_names_are_addresses_or_domains() {
        for ok in ["192.168.1.20", "::1", "my-mac.local", "*.example.com", "k8s"] {
            assert!(super::valid_san(ok), "{ok}");
        }
        for bad in ["", "a b", "-x.com", "a..b", "x/y", "--flag"] {
            assert!(!super::valid_san(bad), "{bad}");
        }
    }

    #[test]
    fn k3s_version_tags_are_strictly_validated() {
        for ok in ["v1.31.4-k3s1", "v1.21.14-k3s1", "v1.37.1-k3s1", "v1.31.4-rc1-k3s1", "1.31.4-k3s1", "v1.30.0_k3s1"] {
            assert!(super::valid_version(ok), "{ok}");
        }
        let too_long = format!("v{}", "1".repeat(128));
        for bad in [
            "",
            "default",
            "DEFAULT",
            "v1.31.4 k3s1",
            " v1.31.4-k3s1",
            "v1.31.4-k3s1 ",
            "v1.31.4/k3s1",
            "rancher/k3s:v1.31.4-k3s1",
            "v1.31.4:k3s1",
            "v1.31.4@sha256:1234",
            "v1.31.4?tag=evil",
            "v1.31.4&fromImage=evil",
            "v1.31.4#frag",
            "-v1.31.4-k3s1",
            ".v1.31.4-k3s1",
            "_v1.31.4-k3s1",
            "v1..31-k3s1",
            "v1.31.4\n",
            "v1.31.4\0",
            "v1.31.4\x1b[31m",
            too_long.as_str(),
        ] {
            assert!(!super::valid_version(bad), "{bad:?}");
        }
    }

    #[test]
    fn k3s_server_args_reject_empty_control_and_overlong_values() {
        for ok in [
            "--flannel-backend=none",
            "--disable=traefik",
            "--disable-network-policy",
            "--cluster-cidr=10.42.0.0/16",
            "--kube-apiserver-arg=enable-admission-plugins=NodeRestriction",
        ] {
            assert!(super::valid_k3s_arg(ok), "{ok}");
        }
        let max_ok = format!("--{}", "a".repeat(super::MAX_K3S_ARG_LEN - 2));
        assert!(super::valid_k3s_arg(&max_ok));
        let too_long = format!("--{}", "a".repeat(super::MAX_K3S_ARG_LEN - 1));
        for bad in ["", "   ", "\t", "--arg\0evil", "--arg\nevil", "--arg\revil", "--arg\tevil", "--arg\x7f", "--arg\x1b[31m", too_long.as_str()] {
            assert!(!super::valid_k3s_arg(bad), "{bad:?}");
        }
    }

    #[test]
    fn set_parses_persists_resets_and_builds_k3s_server_command() {
        let s = |items: &[&str]| items.iter().map(|x| (*x).to_owned()).collect::<Vec<String>>();
        let mut cfg = super::Config::default();
        assert_eq!(cfg.version_tag(), super::IMAGE.1);
        assert_eq!(cfg.image(), format!("rancher/k3s:{}", super::IMAGE.1));

        // Configure custom version and repeatable --k3s-arg flags.
        super::apply_set_args(
            &mut cfg,
            &s(&[
                "--version",
                "v1.31.4-k3s1",
                "--k3s-arg",
                "--flannel-backend=none",
                "--k3s-arg",
                "--disable-network-policy",
                "--tls-san",
                "192.168.1.20",
                "--port",
                "6445",
                "--lan",
                "on",
            ]),
        )
        .unwrap();
        assert_eq!(cfg.version.as_deref(), Some("v1.31.4-k3s1"));
        assert_eq!(cfg.version_tag(), "v1.31.4-k3s1");
        assert_eq!(cfg.image(), "rancher/k3s:v1.31.4-k3s1");
        assert_eq!(cfg.k3s_args, vec!["--flannel-backend=none", "--disable-network-policy"]);
        assert!(cfg.lan);
        assert_eq!(cfg.api_port(), 6445);

        let cmd = super::server_cmd(&cfg);
        assert_eq!(
            cmd,
            vec![
                "server",
                "--disable",
                "traefik",
                "--tls-san",
                "127.0.0.1",
                "--tls-san",
                "localhost",
                "--write-kubeconfig-mode",
                "644",
                "--tls-san",
                "192.168.1.20",
                "--flannel-backend=none",
                "--disable-network-policy",
            ]
        );
        assert_ne!(super::made_with(&cfg), super::made_with(&super::Config::default()));

        // Persistence round-trip through k8s.json.
        let dir = std::env::temp_dir().join(format!("kiri-k8s-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("k8s.json");
        super::save_config_to(&path, &cfg).unwrap();
        let loaded = super::load_config_from(&path);
        assert_eq!(loaded, cfg);

        // Updating another flag preserves version and k3s_args.
        let mut updated = loaded;
        super::apply_set_args(&mut updated, &s(&["--lan", "off"])).unwrap();
        assert!(!updated.lan);
        assert_eq!(updated.version.as_deref(), Some("v1.31.4-k3s1"));
        assert_eq!(updated.k3s_args, vec!["--flannel-backend=none", "--disable-network-policy"]);

        // Invalid input does not partially mutate config.
        let snapshot = updated.clone();
        assert!(super::apply_set_args(&mut updated, &s(&["--version", "v1.31.4-k3s1", "--k3s-arg", ""])).is_err());
        assert_eq!(updated, snapshot);
        assert!(super::apply_set_args(&mut updated, &s(&["--version", "bad/tag"])).is_err());
        assert!(super::apply_set_args(&mut updated, &s(&["--version"])).is_err());
        assert!(super::apply_set_args(&mut updated, &s(&["--k3s-arg"])).is_err());

        // Exceeding MAX_K3S_ARGS is rejected.
        let mut many = Vec::new();
        for i in 0..=super::MAX_K3S_ARGS {
            many.push("--k3s-arg".to_owned());
            many.push(format!("--arg-{i}"));
        }
        assert!(super::apply_set_args(&mut updated, &many).is_err());

        // Reset version with "default" and "", and clear custom k3s args with --clear-k3s-args.
        super::apply_set_args(&mut updated, &s(&["--version", "default", "--clear-k3s-args"])).unwrap();
        assert_eq!(updated.version, None);
        assert_eq!(updated.version_tag(), super::IMAGE.1);
        assert!(updated.k3s_args.is_empty());

        super::apply_set_args(&mut updated, &s(&["--version=v1.30.2-k3s1", "--k3s-arg=--disable=servicelb"])).unwrap();
        assert_eq!(updated.version.as_deref(), Some("v1.30.2-k3s1"));
        assert_eq!(updated.k3s_args, vec!["--disable=servicelb"]);

        super::apply_set_args(&mut updated, &s(&["--version", ""])).unwrap();
        assert_eq!(updated.version, None);

        super::apply_set_args(&mut updated, &s(&["--version=v1.30.2-k3s1"])).unwrap();
        super::apply_set_args(&mut updated, &s(&["--version="])).unwrap();
        assert_eq!(updated.version, None);

        super::save_config_to(&path, &super::Config::default()).unwrap();
        let raw_json = std::fs::read_to_string(&path).unwrap();
        assert!(!raw_json.contains("version") && !raw_json.contains("k3s_args"), "{raw_json}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn formats_settings_and_status_with_version_and_k3s_args() {
        let mut cfg = super::Config::default();
        assert_eq!(
            super::format_settings(&cfg),
            format!("API server on 127.0.0.1:6443; extra certificate names: none; k3s version: {} (default); extra k3s args: none", super::IMAGE.1)
        );
        assert_eq!(
            super::format_status(None, &cfg),
            format!("Kubernetes: not created (kiri k8s start), k3s {}", super::IMAGE.1)
        );

        cfg.version = Some("v1.31.4-k3s1".into());
        cfg.k3s_args = vec!["--flannel-backend=none".into(), "--disable=traefik".into()];
        assert_eq!(
            super::format_settings(&cfg),
            "API server on 127.0.0.1:6443; extra certificate names: none; k3s version: v1.31.4-k3s1 (custom); extra k3s args: --flannel-backend=none --disable=traefik"
        );
        let running = serde_json::json!({
            "State": {"Status": "running"},
            "Config": {"Image": "rancher/k3s:v1.31.4-k3s1", "Labels": {"dev.kiri.k8s.port": "6443"}},
            "NetworkSettings": {"Ports": {"6443/tcp": [{"HostIp": "127.0.0.1", "HostPort": "6443"}]}}
        });
        assert_eq!(
            super::format_status(Some(&running), &cfg),
            "Kubernetes: running, k3s v1.31.4-k3s1, API on 127.0.0.1:6443, k3s args: --flannel-backend=none --disable=traefik"
        );
        let j = super::status_json(Some(&running), &cfg);
        assert_eq!((&j["state"], &j["version"], &j["port"], &j["requested_port"]), (&"running".into(), &"v1.31.4-k3s1".into(), &6443.into(), &6443.into()));
        assert_eq!(j["k3s_args"], serde_json::json!(["--flannel-backend=none", "--disable=traefik"]));
        let none = super::status_json(None, &super::Config::default());
        assert!(none["state"].is_null() && none["port"].is_null(), "{none}");
        assert_eq!(none["version"], super::IMAGE.1);
    }

    #[test]
    fn collects_user_manifests_without_clobbering_builtin_manifests() {
        assert_eq!(super::USER_MANIFESTS, "/var/lib/rancher/k3s/server/manifests/kiri-user");
        assert_ne!(super::USER_MANIFESTS, super::MANIFESTS);
        for ok in ["cilium.yaml", "01-cni.yml", " policy_v1.json".trim()] {
            assert!(super::valid_manifest_name(ok), "{ok}");
        }
        for bad in ["", ".hidden.yaml", "-flag.yaml", "../evil.yaml", "a/b.yaml", "notes.txt", "a b.yaml"] {
            assert!(!super::valid_manifest_name(bad), "{bad}");
        }

        let dir = std::env::temp_dir().join(format!("kiri-k8s-manifests-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(super::collect_user_manifests(&dir).unwrap(), Vec::<(String, String)>::new());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("b-app.yml"), "kind: Service\n").unwrap();
        std::fs::write(dir.join("a-cilium.yaml"), "kind: DaemonSet\n").unwrap();
        std::fs::write(dir.join(".ignored.yaml"), "ignored\n").unwrap();
        std::fs::write(dir.join("README.md"), "ignored\n").unwrap();

        let items = super::collect_user_manifests(&dir).unwrap();
        assert_eq!(
            items,
            vec![
                ("a-cilium.yaml".to_owned(), "kind: DaemonSet\n".to_owned()),
                ("b-app.yml".to_owned(), "kind: Service\n".to_owned()),
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn zfs_mode_wires_kubelet_root_dir_and_loopback_ext4_volume_options() {
        // /info KiriStorageZfs parsing.
        assert_eq!(super::storage_zfs_from_info(&serde_json::json!({"KiriStorageZfs": true})), Some(true));
        assert_eq!(super::storage_zfs_from_info(&serde_json::json!({"KiriStorageZfs": false})), Some(false));
        assert_eq!(super::storage_zfs_from_info(&serde_json::json!({})), None);

        // Volume create payload keeps DriverOpts empty (so kiri-init's volmount::ensure_k8s_ext4
        // runs on /var/lib/kiri/volumes/kiri-k8s/_data) and marks ZFS loopback backing in Labels.
        let std_vol = super::volume_create_body(false);
        assert_eq!(std_vol["Name"], "kiri-k8s");
        assert_eq!(std_vol["Driver"], "local");
        assert!(std_vol.get("DriverOpts").is_none());
        assert!(std_vol["Labels"].get(super::ZFS_BACKING_LABEL).is_none());

        let zfs_vol = super::volume_create_body(true);
        assert_eq!(zfs_vol["Name"], "kiri-k8s");
        assert_eq!(zfs_vol["Driver"], "local");
        assert!(zfs_vol.get("DriverOpts").is_none());
        assert_eq!(zfs_vol["Labels"][super::ZFS_BACKING_LABEL], "ext4-loop");

        // Binds use :nocopy on ZFS and plain volume bind otherwise.
        assert_eq!(super::binds_for(false)[0], "kiri-k8s:/var/lib/rancher/k3s");
        assert_eq!(super::binds_for(true)[0], "kiri-k8s:/var/lib/rancher/k3s:nocopy");

        // Default ZFS server_cmd adds --kubelet-arg=root-dir=/var/lib/rancher/k3s/kubelet
        // so kubelet (nodefs) sits on the ext4 loop device instead of ZFS rootfs (#607).
        let mut cfg = super::Config::default();
        assert!(!super::server_cmd_for(&cfg, false).contains(&super::ZFS_KUBELET_ROOT_ARG.to_owned()));
        let zfs_cmd = super::server_cmd_for(&cfg, true);
        assert!(zfs_cmd.contains(&super::ZFS_KUBELET_ROOT_ARG.to_owned()), "{zfs_cmd:?}");

        // Custom user args come after ZFS kubelet root-dir when they don't set root-dir.
        cfg.k3s_args = vec!["--flannel-backend=none".into()];
        let zfs_with_extra = super::server_cmd_for(&cfg, true);
        let root_pos = zfs_with_extra.iter().position(|a| a == super::ZFS_KUBELET_ROOT_ARG).unwrap();
        let extra_pos = zfs_with_extra.iter().position(|a| a == "--flannel-backend=none").unwrap();
        assert!(root_pos < extra_pos, "{zfs_with_extra:?}");

        // User-supplied root-dir in k3s_args is respected and not duplicated.
        for user_args in [
            vec!["--kubelet-arg=root-dir=/custom/kubelet".to_owned()],
            vec!["--kubelet-arg=--root-dir=/custom/kubelet".to_owned()],
            vec!["--kubelet-arg".to_owned(), "root-dir=/custom/kubelet".to_owned()],
            vec!["--kubelet-arg=root-dir".to_owned(), "/custom/kubelet".to_owned()],
        ] {
            cfg.k3s_args = user_args.clone();
            assert!(super::has_kubelet_root_dir(&cfg.k3s_args), "{user_args:?}");
            let cmd = super::server_cmd_for(&cfg, true);
            assert!(!cmd.contains(&super::ZFS_KUBELET_ROOT_ARG.to_owned()), "{cmd:?}");
        }

        // made_with_for distinguishes ZFS from non-ZFS so pre-fix ZFS nodes are recreated,
        // while keeping non-ZFS made_with identical.
        let plain = super::Config::default();
        assert_eq!(super::made_with(&plain), super::made_with_for(&plain, false));
        assert_ne!(super::made_with_for(&plain, true), super::made_with_for(&plain, false));
    }

    #[test]
    fn readiness_wait_fails_fast_when_container_exits_or_crash_loops() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::{Duration, Instant};

        fn docker_frame(stream: u8, line: &str) -> Vec<u8> {
            let mut out = vec![stream, 0, 0, 0];
            out.extend_from_slice(&(line.len() as u32).to_be_bytes());
            out.extend_from_slice(line.as_bytes());
            out
        }

        // Multiplexed Docker log decoding + tail truncation.
        let mut raw_logs = docker_frame(1, "time=\"2026-11-24T17:00:00Z\" level=info msg=\"Starting k3s\"\n");
        raw_logs.extend(docker_frame(
            2,
            "F1124 17:00:01.123456 1 server.go:123] Failed to start ContainerManager: cannot find filesystem info for device \"rpool/ROOT/ubuntu\"\r\n\n",
        ));
        let decoded = super::decode_log_lines(&raw_logs, false, 15);
        assert_eq!(decoded.len(), 2);
        assert!(decoded[1].contains("cannot find filesystem info for device \"rpool/ROOT/ubuntu\""));
        assert_eq!(super::decode_log_lines(&raw_logs, false, 1), vec![decoded[1].clone()]);
        assert_eq!(super::decode_log_lines(b"tty line 1\r\ntty line 2\n", true, 5), vec!["tty line 1", "tty line 2"]);

        // 1) Immediate container exit (State.Running == false, State.Status == "exited") fails fast (not after 180 s, nor the 5 s between looks).
        let crashed_stops = AtomicUsize::new(0);
        let t0 = Instant::now();
        let err = super::wait_for_ready_with(
            Some(0),
            Duration::from_secs(180),
            Duration::from_secs(5),
            || {
                Ok(serde_json::json!({
                    "State": {"Status": "exited", "Running": false, "ExitCode": 1},
                    "RestartCount": 0,
                    "Config": {"Tty": false}
                }))
            },
            || false,
            |tty| super::decode_log_lines(&raw_logs, tty, 15),
            || {
                crashed_stops.fetch_add(1, Ordering::SeqCst);
            },
        )
        .unwrap_err();
        assert!(t0.elapsed() < Duration::from_secs(4), "took {:?}", t0.elapsed());
        assert_eq!(crashed_stops.load(Ordering::SeqCst), 1);
        let msg = err.to_string();
        assert!(msg.contains("exit code 1"), "{msg}");
        assert!(msg.contains("cannot find filesystem info for device"), "{msg}");
        // Last line is the fatal k3s log line so ui/k8s.rs surfaces it directly.
        assert!(msg.lines().last().unwrap().contains("cannot find filesystem info for device"), "{msg}");

        // 2) Crash-loop under `RestartPolicy: unless-stopped` (Running == true again, RestartCount > initial_restarts).
        let loop_stops = AtomicUsize::new(0);
        let err_loop = super::wait_for_ready_with(
            Some(2),
            Duration::from_secs(180),
            Duration::from_secs(5),
            || {
                Ok(serde_json::json!({
                    "State": {"Status": "running", "Running": true, "ExitCode": 255},
                    "RestartCount": 3,
                    "Config": {"Tty": true}
                }))
            },
            || false,
            |_| vec!["Error: unknown flag: --bad-k3s-arg".into()],
            || {
                loop_stops.fetch_add(1, Ordering::SeqCst);
            },
        )
        .unwrap_err();
        assert_eq!(loop_stops.load(Ordering::SeqCst), 1);
        assert!(err_loop.to_string().contains("exit code 255") && err_loop.to_string().contains("--bad-k3s-arg"));

        // 3) Healthy startup polls until kubectl reports Ready without false-failing on prior RestartCount.
        let polls = AtomicUsize::new(0);
        let healthy_stops = AtomicUsize::new(0);
        super::wait_for_ready_with(
            Some(2),
            Duration::from_secs(5),
            Duration::from_millis(1),
            || {
                Ok(serde_json::json!({
                    "State": {"Status": "running", "Running": true, "ExitCode": 0},
                    "RestartCount": 2,
                    "Config": {"Tty": false}
                }))
            },
            || polls.fetch_add(1, Ordering::SeqCst) >= 2,
            |_| Vec::new(),
            || {
                healthy_stops.fetch_add(1, Ordering::SeqCst);
            },
        )
        .unwrap();
        assert_eq!(healthy_stops.load(Ordering::SeqCst), 0);
        assert!(polls.load(Ordering::SeqCst) >= 3);
    }

    #[test]
    fn default_k3s_image_pinning_checks_config_digests() {
        assert_eq!(super::Config::default().image(), super::DEFAULT_IMAGE);
        assert!(super::PINNED_IMAGE.starts_with("rancher/k3s@sha256:"));
        for d in super::PINNED_CONFIGS {
            assert!(super::is_pinned_config(Some(d)), "{d}");
        }
        assert!(!super::is_pinned_config(None));
        assert!(!super::is_pinned_config(Some("")));
        assert!(!super::is_pinned_config(Some("sha256:0000000000000000000000000000000000000000000000000000000000000000")));
    }

    #[test]
    fn delete_cluster_removes_node_with_anonymous_volumes_then_named_volume() {
        assert_eq!(super::DELETE_NODE_PATH, format!("/containers/{}?force=1&v=1", super::NAME));
        assert_eq!(super::DELETE_VOLUME_PATH, format!("/volumes/{}?force=1", super::VOLUME));

        let mut calls = Vec::new();
        super::delete_engine_state_with(|method, path| {
            calls.push((method.to_owned(), path.to_owned()));
            Ok(crate::client::Response { status: 204, body: Vec::new() })
        })
        .unwrap();
        assert_eq!(
            calls,
            vec![
                ("DELETE".into(), "/containers/kiri-k8s?force=1&v=1".into()),
                ("DELETE".into(), "/volumes/kiri-k8s?force=1".into()),
            ]
        );

        // Missing volume (404) is accepted on idempotent delete.
        super::delete_engine_state_with(|_, path| {
            let status = if path.starts_with("/volumes/") { 404 } else { 204 };
            Ok(crate::client::Response { status, body: Vec::new() })
        })
        .unwrap();

        // Refused volume removal (409) surfaces an error instead of claiming state was deleted.
        let err = super::delete_engine_state_with(|_, path| {
            if path.starts_with("/volumes/") {
                Ok(crate::client::Response { status: 409, body: br#"{"message":"volume is in use"}"#.to_vec() })
            } else {
                Ok(crate::client::Response { status: 204, body: Vec::new() })
            }
        })
        .unwrap_err();
        assert!(err.to_string().contains("volume is in use"), "{err}");
    }

    #[test]
    fn multi_node_config_compat_cmd_labels_and_delete_order() {
        let s = |items: &[&str]| items.iter().map(|x| (*x).to_owned()).collect::<Vec<String>>();

        // Old k8s.json without `nodes` loads as 1 node and keeps byte-identical config label.
        let legacy: super::Config = serde_json::from_str(r#"{"lan":false,"tls_san":[]}"#).unwrap();
        assert_eq!(legacy.nodes, None);
        assert_eq!(legacy.node_count(), 1);
        assert!(!legacy.is_multi_node());
        assert_eq!(super::made_with(&legacy), super::made_with(&super::Config::default()));
        assert!(!super::server_cmd(&legacy).contains(&"kiri-k8s".to_owned()));

        // Multi-node adds `--tls-san kiri-k8s` and keeps identical server config label for 2 vs 3 nodes.
        let mut c2 = super::Config::default();
        assert!(!super::apply_set_args_with_force(&mut c2, &s(&["--nodes", "2"])).unwrap());
        assert_eq!(c2.nodes, Some(2));
        assert!(super::server_cmd(&c2).windows(2).any(|w| w == ["--tls-san", "kiri-k8s"]));
        let mut c3 = c2.clone();
        assert!(super::apply_set_args_with_force(&mut c3, &s(&["--nodes=3", "--force"])).unwrap());
        assert_eq!(super::made_with(&c2), super::made_with(&c3));
        assert_ne!(super::made_with(&legacy), super::made_with(&c2));

        // Resetting back to 1 node omits `nodes` from serialized k8s.json.
        super::apply_set_args(&mut c3, &s(&["--nodes", "1"])).unwrap();
        assert_eq!(c3.nodes, None);
        assert!(!serde_json::to_string(&c3).unwrap().contains("nodes"));

        // `parse_start_args` handles `--use` and `--nodes` and rejects out-of-range counts.
        assert_eq!(super::parse_start_args(&s(&["--use", "--nodes", "3"])).unwrap(), (true, Some(3)));
        assert_eq!(super::parse_start_args(&s(&["--nodes=5"])).unwrap(), (false, Some(5)));
        assert!(super::parse_start_args(&s(&["--nodes", "6"])).is_err());
        assert!(super::parse_start_args(&s(&["--nodes", "0"])).is_err());

        // `delete_cluster_state_with` deletes labelled workers -> server -> network -> worker vols -> server vol -> join vol,
        // and skips unlabelled colliding containers/networks/volumes.
        let srv_hex = "a".repeat(64);
        let w1_hex = "b".repeat(64);
        let w2_hex = "c".repeat(64);
        let w3_hex = "d".repeat(64);
        let mut calls: Vec<(String, String)> = Vec::new();
        super::delete_cluster_state_with(|method, path| {
            calls.push((method.to_owned(), path.to_owned()));
            let resp = match (method, path) {
                ("GET", "/containers/json?all=1") => crate::client::Response {
                    status: 200,
                    body: serde_json::to_vec(&serde_json::json!([
                        {"Id": w1_hex, "Names": ["/kiri-k8s-worker-1"], "Labels": {"dev.kiri.k8s": "1"}},
                        {"Id": w2_hex, "Names": ["/kiri-k8s-worker-2"], "Labels": {"dev.kiri.k8s": "1"}},
                        {"Id": w3_hex, "Names": ["/kiri-k8s-worker-3"], "Labels": {}},
                    ]))
                    .unwrap(),
                },
                ("GET", "/containers/kiri-k8s/json") => crate::client::Response {
                    status: 200,
                    body: serde_json::to_vec(&serde_json::json!({"Id": srv_hex, "Config": {"Labels": {"dev.kiri.k8s": "1"}}})).unwrap(),
                },
                ("GET", "/networks/kiri-k8s") => crate::client::Response {
                    status: 200,
                    body: serde_json::to_vec(&serde_json::json!({"Labels": {"dev.kiri.k8s": "1"}})).unwrap(),
                },
                ("GET", "/volumes/kiri-k8s-worker-2" | "/volumes/kiri-k8s-worker-1" | "/volumes/kiri-k8s" | "/volumes/kiri-k8s-join") => {
                    crate::client::Response {
                        status: 200,
                        body: serde_json::to_vec(&serde_json::json!({"Labels": {"dev.kiri.k8s": "1"}})).unwrap(),
                    }
                }
                ("GET", "/volumes/kiri-k8s-worker-3") => crate::client::Response {
                    status: 200,
                    body: serde_json::to_vec(&serde_json::json!({"Labels": {}})).unwrap(),
                },
                ("GET", p) if p.starts_with("/volumes/") => crate::client::Response { status: 404, body: Vec::new() },
                _ => crate::client::Response { status: 204, body: Vec::new() },
            };
            Ok(resp)
        })
        .unwrap();
        let deletes: Vec<&str> = calls.iter().filter(|(m, _)| m == "DELETE").map(|(_, p)| p.as_str()).collect();
        assert_eq!(
            deletes,
            vec![
                format!("/containers/{w2_hex}?force=1&v=1"),
                format!("/containers/{w1_hex}?force=1&v=1"),
                format!("/containers/{srv_hex}?force=1&v=1"),
                "/networks/kiri-k8s".to_owned(),
                "/volumes/kiri-k8s-worker-2?force=1".to_owned(),
                "/volumes/kiri-k8s-worker-1?force=1".to_owned(),
                "/volumes/kiri-k8s?force=1".to_owned(),
                "/volumes/kiri-k8s-join?force=1".to_owned(),
            ]
        );

        // Unrelated `set` flags must report `nodes_explicit = false` so live workers are never removed.
        let mut c_lan = super::Config::default();
        let f_lan = super::apply_set_args_with_flags(&mut c_lan, &s(&["--lan", "on"])).unwrap();
        assert!(!f_lan.nodes_explicit && !f_lan.force);
        let plan_keep = crate::k8s_nodes::plan_reconcile(c_lan.node_count(), &[1, 2], f_lan.nodes_explicit);
        assert!(plan_keep.remove_workers.is_empty());
        assert_eq!(plan_keep.effective_nodes, 3);

        // Explicit `--nodes` sets `nodes_explicit = true`.
        let mut c_down = super::Config::default();
        let f_down = super::apply_set_args_with_flags(&mut c_down, &s(&["--nodes", "1"])).unwrap();
        assert!(f_down.nodes_explicit && !f_down.force);

        // Preflight fails closed when cluster is stopped without `--force`.
        let ok_vol = |_: &str, _: &str| {
            Ok(crate::client::Response {
                status: 200,
                body: br#"{"Labels":{"dev.kiri.k8s":"1"}}"#.to_vec(),
            })
        };
        let stopped_err = super::preflight_worker_removal_with(
            &[2, 1],
            false,
            false,
            || panic!("must not exec kubectl while stopped"),
            ok_vol,
        )
        .unwrap_err();
        assert!(stopped_err.to_string().contains("stopped"), "{stopped_err}");
        // Stopped scale-down succeeds with `--force` (still checking volume labels).
        super::preflight_worker_removal_with(&[2, 1], true, false, || panic!("no exec"), ok_vol).unwrap();

        // Preflight fails closed when `kubectl get pv` fails or returns bad JSON without `--force`.
        let exec_err = super::preflight_worker_removal_with(
            &[2, 1],
            false,
            true,
            || Ok((137, "Killed".into())),
            ok_vol,
        )
        .unwrap_err();
        assert!(exec_err.to_string().contains("PersistentVolumes"), "{exec_err}");

        // Atomic preflight: PV pinned on worker-1 refuses entire 3 -> 1 removal BEFORE any worker is touched.
        let pv_on_w1 = serde_json::json!({"items": [{
            "metadata": {"name": "pvc-w1"},
            "spec": {"nodeAffinity": {"required": {"nodeSelectorTerms": [{
                "matchExpressions": [{"key": "kubernetes.io/hostname", "operator": "In", "values": ["kiri-worker-1"]}]
            }]}}}
        }]});
        let pv_err = super::preflight_worker_removal_with(
            &[2, 1],
            false,
            true,
            || Ok((0, pv_on_w1.to_string())),
            ok_vol,
        )
        .unwrap_err();
        assert!(pv_err.to_string().contains("kiri-worker-1") && pv_err.to_string().contains("pvc-w1"), "{pv_err}");

        // Unlabelled worker volume is refused on BOTH adopt (`ensure_k8s_volume_with`) and delete (`preflight` / `delete_owned_volume_with`).
        let unlabelled_vol = |_: &str, _: &str| {
            Ok(crate::client::Response { status: 200, body: br#"{"Labels":{}}"#.to_vec() })
        };
        assert!(super::preflight_worker_removal_with(&[1], true, false, || Ok((0, "{}".into())), unlabelled_vol).is_err());
        assert!(super::delete_owned_volume_with("kiri-k8s-worker-1", unlabelled_vol).is_err());
        assert!(
            super::ensure_k8s_volume_with("kiri-k8s-worker-1", &serde_json::json!({}), |_, _, _| {
                Ok(crate::client::Response { status: 200, body: br#"{"Labels":{}}"#.to_vec() })
            })
            .is_err()
        );

        // Preflight fails closed when `kubectl get pv` returns `{}` or `{"items":null}`.
        for bad in ["{}", r#"{"items":null}"#] {
            let err = super::preflight_worker_removal_with(&[1], false, true, || Ok((0, bad.into())), ok_vol).unwrap_err();
            assert!(err.to_string().contains("items"), "{bad}: {err}");
        }

        // Unlabelled `kiri-k8s` server container refuses deletion BEFORE deleting any labelled workers or volume.
        let mut unlab_deletes = Vec::new();
        let unlab_err = super::delete_cluster_state_with(|method, path| {
            if method == "DELETE" {
                unlab_deletes.push(path.to_owned());
                return Ok(crate::client::Response { status: 204, body: Vec::new() });
            }
            match path {
                "/containers/json?all=1" => Ok(crate::client::Response {
                    status: 200,
                    body: serde_json::to_vec(&serde_json::json!([
                        {"Names": ["/kiri-k8s-worker-1"], "Labels": {"dev.kiri.k8s": "1"}},
                    ]))
                    .unwrap(),
                }),
                "/containers/kiri-k8s/json" => Ok(crate::client::Response {
                    status: 200,
                    body: br#"{"Config":{"Labels":{}}}"#.to_vec(),
                }),
                _ => Ok(crate::client::Response { status: 404, body: Vec::new() }),
            }
        })
        .unwrap_err();
        assert!(unlab_err.to_string().contains("dev.kiri.k8s"), "{unlab_err}");
        assert!(unlab_deletes.is_empty(), "unlabelled kiri-k8s must not delete workers, server, or volume: {unlab_deletes:?}");

        // Absent server container + unrelated unlabelled `kiri-k8s` volume leaves that volume untouched.
        let mut absent_deletes = Vec::new();
        super::delete_cluster_state_with(|method, path| {
            if method == "DELETE" {
                absent_deletes.push(path.to_owned());
                return Ok(crate::client::Response { status: 204, body: Vec::new() });
            }
            match path {
                "/containers/json?all=1" => Ok(crate::client::Response { status: 200, body: b"[]".to_vec() }),
                "/volumes/kiri-k8s" => Ok(crate::client::Response { status: 200, body: br#"{"Labels":{}}"#.to_vec() }),
                _ => Ok(crate::client::Response { status: 404, body: Vec::new() }),
            }
        })
        .unwrap();
        assert!(absent_deletes.is_empty(), "unrelated unlabelled kiri-k8s volume must not be deleted: {absent_deletes:?}");

        // HTTP 500 during server inspect aborts delete instead of deleting server/volume.
        let err500 = super::delete_cluster_state_with(|_, path| match path {
            "/containers/json?all=1" => Ok(crate::client::Response { status: 200, body: b"[]".to_vec() }),
            "/containers/kiri-k8s/json" => Ok(crate::client::Response { status: 500, body: br#"{"message":"boom"}"#.to_vec() }),
            _ => panic!("must not continue after 500 inspect: {path}"),
        })
        .unwrap_err();
        assert!(err500.to_string().contains("boom"), "{err500}");

        // Deletion pins the inspected 64-hex container IDs so a mid-delete replacement
        // named `kiri-k8s` can never be deleted by name without ownership verification.
        let mut pinned_deletes = Vec::new();
        super::delete_cluster_state_with(|method, path| {
            if method == "DELETE" {
                pinned_deletes.push(path.to_owned());
                return Ok(crate::client::Response { status: 204, body: Vec::new() });
            }
            match path {
                "/containers/kiri-k8s/json" => Ok(crate::client::Response {
                    status: 200,
                    body: serde_json::to_vec(&serde_json::json!({"Id": srv_hex, "Config": {"Labels": {"dev.kiri.k8s": "1"}}})).unwrap(),
                }),
                "/containers/json?all=1" => Ok(crate::client::Response {
                    status: 200,
                    body: serde_json::to_vec(&serde_json::json!([
                        {"Id": w1_hex, "Names": ["/kiri-k8s-worker-1"], "Labels": {"dev.kiri.k8s": "1"}},
                    ]))
                    .unwrap(),
                }),
                _ => Ok(crate::client::Response { status: 404, body: Vec::new() }),
            }
        })
        .unwrap();
        assert_eq!(
            pinned_deletes,
            vec![format!("/containers/{w1_hex}?force=1&v=1"), format!("/containers/{srv_hex}?force=1&v=1")]
        );

        // Missing, name-like, short-prefix, or malformed server/worker container IDs fail closed BEFORE any DELETE.
        for bad_srv in [
            r#"{"Config":{"Labels":{"dev.kiri.k8s":"1"}}}"#,
            r#"{"Id":"","Config":{"Labels":{"dev.kiri.k8s":"1"}}}"#,
            r#"{"Id":"kiri-k8s","Config":{"Labels":{"dev.kiri.k8s":"1"}}}"#,
            r#"{"Id":"abc123","Config":{"Labels":{"dev.kiri.k8s":"1"}}}"#,
            r#"{"Id":"../escape","Config":{"Labels":{"dev.kiri.k8s":"1"}}}"#,
        ] {
            let mut bad_deletes = Vec::new();
            let err = super::delete_cluster_state_with(|method, path| {
                if method == "DELETE" {
                    bad_deletes.push(path.to_owned());
                }
                match path {
                    "/containers/kiri-k8s/json" => Ok(crate::client::Response { status: 200, body: bad_srv.as_bytes().to_vec() }),
                    _ => Ok(crate::client::Response { status: 404, body: Vec::new() }),
                }
            })
            .unwrap_err();
            assert!(err.to_string().contains("Id"), "{bad_srv}: {err}");
            assert!(bad_deletes.is_empty(), "{bad_deletes:?}");
        }
        let mut bad_w_deletes = Vec::new();
        let bad_w_err = super::delete_cluster_state_with(|method, path| {
            if method == "DELETE" {
                bad_w_deletes.push(path.to_owned());
            }
            match path {
                "/containers/kiri-k8s/json" => Ok(crate::client::Response {
                    status: 200,
                    body: serde_json::to_vec(&serde_json::json!({"Id": srv_hex, "Config": {"Labels": {"dev.kiri.k8s": "1"}}})).unwrap(),
                }),
                "/containers/json?all=1" => Ok(crate::client::Response {
                    status: 200,
                    body: serde_json::to_vec(&serde_json::json!([
                        {"Id": w2_hex, "Names": ["/kiri-k8s-worker-2"], "Labels": {"dev.kiri.k8s": "1"}},
                        {"Id": "kiri-k8s-worker-1", "Names": ["/kiri-k8s-worker-1"], "Labels": {"dev.kiri.k8s": "1"}},
                    ]))
                    .unwrap(),
                }),
                _ => Ok(crate::client::Response { status: 404, body: Vec::new() }),
            }
        })
        .unwrap_err();
        assert!(bad_w_err.to_string().contains("Id"), "{bad_w_err}");
        assert!(bad_w_deletes.is_empty(), "malformed worker Id must fail before any DELETE: {bad_w_deletes:?}");

        // Scale-down worker removal (`drain_and_remove_worker_with`) deletes ONLY the
        // pinned 64-hex container ID, never by name, even if a replacement takes the name mid-drain.
        let mut scale_deletes = Vec::new();
        let w1_del_path = format!("/containers/{w1_hex}?force=1&v=1");
        super::drain_and_remove_worker_with(
            1,
            &w1_del_path,
            false,
            true,
            |_| Ok((0, String::new())),
            |method, path| {
                if method == "DELETE" {
                    scale_deletes.push(path.to_owned());
                    return Ok(crate::client::Response { status: 204, body: Vec::new() });
                }
                if path == "/volumes/kiri-k8s-worker-1" {
                    return Ok(crate::client::Response {
                        status: 200,
                        body: br#"{"Labels":{"dev.kiri.k8s":"1"}}"#.to_vec(),
                    });
                }
                Ok(crate::client::Response { status: 404, body: Vec::new() })
            },
        )
        .unwrap();
        assert_eq!(
            scale_deletes,
            vec![w1_del_path, "/volumes/kiri-k8s-worker-1?force=1".to_owned()]
        );

        // Worker crash error names the failing worker container, not `kiri-k8s`.
        let werr = super::format_container_crash_error("kiri-k8s-worker-2", 1, &["boom".into()]);
        assert!(werr.contains("kiri-k8s-worker-2") && !werr.contains("logs kiri-k8s`"), "{werr}");
    }
}
