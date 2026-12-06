//! CRI pods (DESIGN.md 8.2): a record, and a namespace holder: an owned
//! engine container with no image that runs no program (the agent's own
//! pause, `run_flags::PAUSE`), holding the pod's network, IPC and UTS
//! namespaces (and PID, for pods that share it) for its containers.

use std::time::Duration;

use kiri_api_proto::runtime::v1 as pb;
use serde_json::json;
use tonic::Status;

use super::store::{self, PodRec};
use super::NS;
use crate::daemon::containerd::Ctx;
use crate::daemon::engine::{self, Owner, Spec};

fn invalid(m: impl Into<String>) -> Status {
    Status::invalid_argument(m.into())
}

fn key(id: &str) -> String {
    format!("{}{id}", engine::OWNED_KEY)
}

/// Whether a pod's holder runs.
pub fn holder_running(ctx: &Ctx, id: &str) -> bool {
    ctx.engine.with(&key(id), |c| c.status == engine::Status::Running).unwrap_or(false)
}

fn engine_err(e: engine::Error) -> Status {
    match e {
        engine::Error::NotFound(m) => Status::not_found(m),
        engine::Error::Conflict(m) => Status::failed_precondition(m),
        engine::Error::BadRequest(m) => Status::invalid_argument(m),
        engine::Error::Unauthorized(m) | engine::Error::Forbidden(m) => Status::permission_denied(m),
        engine::Error::Io(e) => Status::internal(e.to_string()),
    }
}

/// The holder's engine spec for a pod config.
/// Default cgroup parent for CRI pods when kubelet supplies none (Piece 3f-1b).
/// Keeps CRI pods out of `/sys/fs/cgroup/kiri`.
pub const DEFAULT_CGROUP_PARENT: &str = "/kiri-pods";

/// Validates `raw` as an absolute cgroupfs parent path, defaulting empty to
/// [`DEFAULT_CGROUP_PARENT`].
#[allow(clippy::result_large_err)]
pub fn effective_cgroup_parent(raw: &str) -> Result<String, Status> {
    if raw.is_empty() {
        Ok(DEFAULT_CGROUP_PARENT.to_owned())
    } else {
        crate::daemon::hostopts::normalize_cgroup_parent(raw).map_err(invalid)
    }
}

fn holder_spec(id: &str, c: &pb::PodSandboxConfig, host_network: bool, host_pid: bool, host_ipc: bool) -> Result<Spec, Status> {
    let mut ports = Vec::new();
    if !host_network {
        for p in &c.port_mappings {
            if p.host_port == 0 {
                continue;
            }
            let proto = match pb::Protocol::try_from(p.protocol) {
                Ok(pb::Protocol::Tcp) => "tcp",
                Ok(pb::Protocol::Udp) => "udp",
                _ => return Err(invalid("port mappings: only TCP and UDP are supported by Kiri")),
            };
            let (Ok(cp), Ok(hp)) = (u16::try_from(p.container_port), u16::try_from(p.host_port)) else {
                return Err(invalid(format!("port mapping {}:{}: out of range", p.host_port, p.container_port)));
            };
            if cp == 0 || hp == 0 {
                return Err(invalid(format!("port mapping {}:{}: out of range", p.host_port, p.container_port)));
            }
            if !p.host_ip.is_empty() && p.host_ip.parse::<std::net::IpAddr>().is_err() {
                return Err(invalid(format!("port mapping host IP {:?}: not an address", p.host_ip)));
            }
            ports.push(crate::daemon::ports::Binding { container_port: cp, proto: proto.into(), host_ip: p.host_ip.clone(), host_port: hp });
        }
    }
    let dns = c.dns_config.clone().unwrap_or_default();
    let sysctls: serde_json::Map<String, serde_json::Value> = c.linux.as_ref().map(|l| l.sysctls.iter().map(|(k, v)| (k.clone(), json!(v))).collect()).unwrap_or_default();
    if c.hostname.len() > 63 {
        return Err(invalid("hostname: at most 63 characters"));
    }
    let cg_parent = effective_cgroup_parent(c.linux.as_ref().map_or("", |l| l.cgroup_parent.as_str()))?;
    let mut host_cfg = json!({"Sysctls": sysctls, "CgroupParent": cg_parent});
    if host_ipc {
        host_cfg["IpcMode"] = json!("host");
    }
    let spec = Spec {
        cmd: vec!["/pause".into()],
        user: "65535:65535".into(),
        cwd: "/".into(),
        network_mode: if host_network { "host" } else { "bridge" }.into(),
        pid_mode: if host_pid { "host" } else { "" }.into(),
        labels: json!({}),
        caps: 1u64 << 63,
        security_opt: vec!["no-new-privileges".into()],
        hostname: c.hostname.clone(),
        dns: dns.servers,
        dns_search: dns.searches,
        dns_options: dns.options,
        ports,
        host_opts: crate::daemon::hostopts::from_host(&host_cfg),
        log_config: crate::daemon::logfile::LogConfig { kind: "none".into(), ..Default::default() },
        owner: Some(Owner { namespace: NS.into(), id: id.to_owned() }),
        pause: true,
        ..Default::default()
    };
    // The same checks a Docker create gets (sysctls, above all).
    spec.guest_opts(host_network).map_err(|e| invalid(format!("pod config refused: {e:?}")))?;
    Ok(spec)
}

fn pod_rec(id: String, runtime_handler: String, c: &pb::PodSandboxConfig, md: &pb::PodSandboxMetadata, linux: &pb::LinuxPodSandboxConfig, nso: &pb::NamespaceOption) -> PodRec {
    PodRec {
        id,
        name: md.name.clone(),
        uid: md.uid.clone(),
        namespace: md.namespace.clone(),
        attempt: md.attempt,
        labels: c.labels.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        annotations: c.annotations.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        created: store::now(),
        ready: false,
        ns: [nso.network, nso.pid, nso.ipc],
        target_id: nso.target_id.clone(),
        log_dir: c.log_directory.clone(),
        ip: String::new(),
        runtime_handler,
        hostname: c.hostname.clone(),
        cgroup_parent: linux.cgroup_parent.clone(),
        overhead: linux.overhead.as_ref().map(super::containers::record),
        resources: linux.resources.as_ref().map(super::containers::record),
    }
}

/// RunPodSandbox.
#[allow(clippy::result_large_err)]
pub fn run(ctx: &Ctx, r: pb::RunPodSandboxRequest) -> Result<String, Status> {
    if !matches!(r.runtime_handler.as_str(), "" | "runc") {
        return Err(Status::not_found(format!("no runtime for {:?} is configured", r.runtime_handler)));
    }
    let c = r.config.ok_or_else(|| invalid("pod sandbox config is required"))?;
    let md = c.metadata.clone().ok_or_else(|| invalid("sandbox config must include metadata"))?;
    if md.name.is_empty() {
        return Err(invalid("sandbox metadata must include a name"));
    }
    if c.windows.is_some() {
        return Err(invalid("Kiri runs Linux pods: windows settings are not accepted"));
    }
    let linux = c.linux.clone().unwrap_or_default();
    let sc = linux.security_context.clone().unwrap_or_default();
    let nso = sc.namespace_options.clone().unwrap_or_default();
    if nso.userns_options.as_ref().is_some_and(|u| u.mode != pb::NamespaceMode::Node as i32) {
        return Err(invalid("user namespaces are not supported by Kiri"));
    }
    if let Some(se) = &sc.selinux_options
        && !(se.user.is_empty() && se.role.is_empty() && se.r#type.is_empty() && se.level.is_empty())
    {
        return Err(invalid("selinux options: Kiri's kernel has no SELinux"));
    }
    let host_network = nso.network == pb::NamespaceMode::Node as i32;
    let host_pid = nso.pid == pb::NamespaceMode::Node as i32;
    let host_ipc = nso.ipc == pb::NamespaceMode::Node as i32;
    let id = engine::random_hex(32);
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut spec = holder_spec(&id, &c, host_network, host_pid, host_ipc)?;
    let rec = pod_rec(id.clone(), r.runtime_handler.clone(), &c, &md, &linux, &nso);
    // The name is reserved while the record lives (containerd's rule).
    ctx.cri.store.mutate(|recs| {
        if recs.pods.len() >= store::MAX_PODS {
            return Err(Status::resource_exhausted(format!("at most {} pods", store::MAX_PODS)));
        }
        if recs.pods.values().any(|p| p.name == rec.name && p.namespace == rec.namespace && p.uid == rec.uid && p.attempt == rec.attempt) {
            return Err(Status::already_exists(format!("pod name {:?} (namespace {:?}, uid {:?}, attempt {}) is reserved", rec.name, rec.namespace, rec.uid, rec.attempt)));
        }
        recs.pods.insert(id.clone(), rec);
        Ok(())
    })?;
    let cg_parent = effective_cgroup_parent(&linux.cgroup_parent)?;
    let holder_cg = format!("{cg_parent}/{id}");
    ctx.cgroups.register(&id, &holder_cg);
    #[cfg(target_os = "linux")]
    let (link_id, keeper_started) = if crate::node::node_mode() {
        let (lid, klink, _rec) = match ctx.keepers.start_for_pod(&ctx.engine, &id, &cg_parent) {
            Ok(v) => v,
            Err(e) => {
                ctx.cgroups.unregister(&id);
                let _ = ctx.cri.store.mutate(|recs| {
                    recs.pods.remove(&id);
                    Ok(())
                });
                return Err(Status::failed_precondition(format!("pod keeper: {e}")));
            }
        };
        spec.pod_id = Some(id.clone());
        if !host_network {
            match klink.netns_pin(Duration::from_secs(10)) {
                Ok((pin_path, _ino)) => {
                    spec.netns_path = Some(pin_path);
                    spec.network_mode = "none".into();
                }
                Err(e) => {
                    ctx.cgroups.unregister(&id);
                    let _ = ctx.keepers.stop_for_pod(&ctx.engine, &id);
                    let _ = ctx.cri.store.mutate(|recs| {
                        recs.pods.remove(&id);
                        Ok(())
                    });
                    return Err(Status::failed_precondition(format!("pod netns pin: {e}")));
                }
            }
        }
        (lid, true)
    } else {
        (crate::daemon::vmlink::LinkId::AGENT, false)
    };
    #[cfg(not(target_os = "linux"))]
    let link_id = crate::daemon::vmlink::LinkId::AGENT;
    let started = ctx.engine.create_owned_on_link(&id, spec, Vec::new(), link_id).and_then(|()| ctx.engine.start_owned(&id));
    if let Err(e) = started {
        let _ = ctx.engine.kill(&key(&id), 9);
        let _ = ctx.engine.forget_owned(&id);
        ctx.cgroups.unregister(&id);
        #[cfg(target_os = "linux")]
        if keeper_started {
            let _ = ctx.keepers.stop_for_pod(&ctx.engine, &id);
            ctx.keepers.remove_pod_roots(&id);
        } else {
            ctx.engine.remove_writable(&id);
        }
        #[cfg(not(target_os = "linux"))]
        ctx.engine.remove_writable(&id);
        let _ = ctx.cri.store.mutate(|recs| {
            recs.pods.remove(&id);
            Ok(())
        });
        return Err(match e {
            engine::Error::Io(e) => Status::failed_precondition(format!("pod sandbox: {e}")),
            e => engine_err(e),
        });
    }
    let ip = ctx.engine.with(&key(&id), |c| c.ip.map(|a| std::net::Ipv4Addr::from(a).to_string())).ok().flatten().unwrap_or_default();
    ctx.cri.store.mutate(|recs| {
        if let Some(p) = recs.pods.get_mut(&id) {
            p.ready = true;
            p.ip = ip;
        }
        Ok(())
    })?;
    Ok(id)
}

/// StopPodSandbox: its containers are killed, then the holder; a pod that
/// is not there is stopped already.
#[allow(clippy::result_large_err)]
pub fn stop(ctx: &Ctx, id: &str) -> Result<(), Status> {
    let pod = {
        let recs = ctx.cri.store.lock();
        match store::resolve(&recs.pods, id) {
            Some(k) => recs.pods[k].clone(),
            None => return Ok(()),
        }
    };
    let members: Vec<String> = ctx.cri.store.lock().containers.values().filter(|c| c.pod == pod.id).map(|c| c.id.clone()).collect();
    for c in members {
        super::containers::stop(ctx, &c, 0)?;
    }
    if holder_running(ctx, &pod.id) {
        ctx.engine.stop(&key(&pod.id), Duration::from_secs(2)).map_err(engine_err)?;
    }
    #[cfg(target_os = "linux")]
    if crate::node::node_mode() {
        let _ = ctx.keepers.stop_for_pod(&ctx.engine, &pod.id);
    }
    ctx.cgroups.unregister(&pod.id);
    ctx.cri.store.mutate(|recs| {
        if let Some(p) = recs.pods.get_mut(&pod.id) {
            p.ready = false;
        }
        Ok(())
    })
}

/// RemovePodSandbox: stops it, removes its containers and its holder.
#[allow(clippy::result_large_err)]
pub fn remove(ctx: &Ctx, id: &str) -> Result<(), Status> {
    let pod = {
        let recs = ctx.cri.store.lock();
        match store::resolve(&recs.pods, id) {
            Some(k) => recs.pods[k].clone(),
            None => return Ok(()),
        }
    };
    stop(ctx, &pod.id)?;
    let members: Vec<String> = ctx.cri.store.lock().containers.values().filter(|c| c.pod == pod.id).map(|c| c.id.clone()).collect();
    for c in members {
        super::containers::remove(ctx, &c)?;
    }
    // Its exit is being recorded: a moment.
    for _ in 0..200 {
        if ctx.engine.forget_owned(&pod.id).is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    ctx.engine.forget_owned(&pod.id).map_err(engine_err)?;
    #[cfg(target_os = "linux")]
    if crate::node::node_mode() {
        // Piece 3o-3: pod roots live under /var/lib/kiri/pods/<pod-id>/; never
        // send a pod holder's Remove to the node agent.
        ctx.keepers.remove_pod_roots(&pod.id);
    } else {
        ctx.engine.remove_writable(&pod.id);
    }
    #[cfg(not(target_os = "linux"))]
    ctx.engine.remove_writable(&pod.id);
    ctx.cri.store.mutate(|recs| {
        recs.pods.remove(&pod.id);
        Ok(())
    })
}

fn state(ctx: &Ctx, p: &PodRec) -> i32 {
    if p.ready && holder_running(ctx, &p.id) { pb::PodSandboxState::SandboxReady as i32 } else { pb::PodSandboxState::SandboxNotready as i32 }
}

fn metadata(p: &PodRec) -> pb::PodSandboxMetadata {
    pb::PodSandboxMetadata { name: p.name.clone(), uid: p.uid.clone(), namespace: p.namespace.clone(), attempt: p.attempt }
}

pub fn status_pb(ctx: &Ctx, p: &PodRec) -> pb::PodSandboxStatus {
    let ready = state(ctx, p);
    pb::PodSandboxStatus {
        id: p.id.clone(),
        metadata: Some(metadata(p)),
        state: ready,
        created_at: p.created,
        network: Some(pb::PodSandboxNetworkStatus { ip: if p.host_network() { String::new() } else { p.ip.clone() }, additional_ips: Vec::new() }),
        linux: Some(pb::LinuxPodSandboxStatus {
            namespaces: Some(pb::Namespace { options: Some(pb::NamespaceOption { network: p.ns[0], pid: p.ns[1], ipc: p.ns[2], target_id: p.target_id.clone(), userns_options: None }) }),
        }),
        labels: p.labels.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        annotations: p.annotations.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        runtime_handler: p.runtime_handler.clone(),
    }
}

/// CRI `LinuxContainerResources` as containerd's verbose PodSandboxStatus
/// info JSON encodes it (snake_case CRI field names, zero/empty omitted).
fn cri_linux_resources(r: &store::Resources) -> serde_json::Value {
    let mut m = serde_json::Map::new();
    if r.cpu_period != 0 {
        m.insert("cpu_period".into(), json!(r.cpu_period));
    }
    if r.cpu_quota != 0 {
        m.insert("cpu_quota".into(), json!(r.cpu_quota));
    }
    if r.cpu_shares != 0 {
        m.insert("cpu_shares".into(), json!(r.cpu_shares));
    }
    if r.memory != 0 {
        m.insert("memory_limit_in_bytes".into(), json!(r.memory));
    }
    if r.oom_score_adj != 0 {
        m.insert("oom_score_adj".into(), json!(r.oom_score_adj));
    }
    if !r.cpuset_cpus.is_empty() {
        m.insert("cpuset_cpus".into(), json!(r.cpuset_cpus));
    }
    if !r.cpuset_mems.is_empty() {
        m.insert("cpuset_mems".into(), json!(r.cpuset_mems));
    }
    if !r.hugepage_limits.is_empty() {
        m.insert("hugepage_limits".into(), json!(r.hugepage_limits));
    }
    if !r.unified.is_empty() {
        m.insert("unified".into(), json!(r.unified));
    }
    if r.memory_swap != 0 {
        m.insert("memory_swap_limit_in_bytes".into(), json!(r.memory_swap));
    }
    serde_json::Value::Object(m)
}

fn verbose_info(p: &PodRec, pid: u32, running: bool) -> serde_json::Value {
    let mut v = json!({
        "pid": pid,
        "processStatus": if running { "running" } else { "stopped" },
        "netNamespaceClosed": !running,
        "runtimeHandler": p.runtime_handler,
        "config": {"metadata": {"name": p.name, "uid": p.uid, "namespace": p.namespace, "attempt": p.attempt}, "hostname": p.hostname, "log_directory": p.log_dir},
    });
    let obj = v.as_object_mut().expect("object");
    if let Some(r) = &p.overhead {
        obj.insert("overhead".into(), json!({"linux": cri_linux_resources(r)}));
    }
    if let Some(r) = &p.resources {
        obj.insert("resources".into(), json!({"linux": cri_linux_resources(r)}));
    }
    v
}

/// PodSandboxStatus.
#[allow(clippy::result_large_err)]
pub fn status(ctx: &Ctx, id: &str, verbose: bool) -> Result<pb::PodSandboxStatusResponse, Status> {
    let p = {
        let recs = ctx.cri.store.lock();
        let k = store::resolve(&recs.pods, id).ok_or_else(|| Status::not_found(format!("sandbox {id:?} not found")))?;
        recs.pods[k].clone()
    };
    let mut info = std::collections::HashMap::new();
    if verbose {
        let pid = ctx.engine.with(&key(&p.id), |c| c.pid).unwrap_or(0);
        let running = holder_running(ctx, &p.id);
        info.insert("info".to_owned(), verbose_info(&p, pid, running).to_string());
    }
    Ok(pb::PodSandboxStatusResponse { status: Some(status_pb(ctx, &p)), info, containers_statuses: Vec::new(), timestamp: store::now() })
}

/// ListPodSandbox.
pub fn list(ctx: &Ctx, f: Option<pb::PodSandboxFilter>) -> Vec<pb::PodSandbox> {
    let pods: Vec<PodRec> = ctx.cri.store.lock().pods.values().cloned().collect();
    pods.iter()
        .filter_map(|p| {
            let st = state(ctx, p);
            let keep = f.as_ref().is_none_or(|f| (f.id.is_empty() || p.id.starts_with(&f.id)) && f.state.as_ref().is_none_or(|s| s.state == st) && store::selects(&p.labels, &f.label_selector));
            keep.then(|| pb::PodSandbox {
                id: p.id.clone(),
                metadata: Some(metadata(p)),
                state: st,
                created_at: p.created,
                labels: p.labels.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                annotations: p.annotations.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
                runtime_handler: p.runtime_handler.clone(),
            })
        })
        .collect()
}

/// UpdatePodSandboxResources: in Kubernetes 1.36 and 1.37
/// (`pkg/kubelet/kuberuntime/kuberuntime_manager.go` and
/// `kuberuntime_container.go`), the kubelet calls this first, before setting
/// the pod cgroup, and rejects the resize on any error except Unimplemented
/// (calling again to roll back if setting the cgroup fails). Kiri records
/// what it was given and answers OK.
#[allow(clippy::result_large_err)]
pub fn update_resources(ctx: &Ctx, r: &pb::UpdatePodSandboxResourcesRequest) -> Result<(), Status> {
    ctx.cri.store.mutate(|recs| record_resources(recs, r))
}

#[allow(clippy::result_large_err)]
fn record_resources(recs: &mut store::Records, r: &pb::UpdatePodSandboxResourcesRequest) -> Result<(), Status> {
    let id = r.pod_sandbox_id.as_str();
    let k = store::resolve(&recs.pods, id).map(str::to_owned);
    let Some(p) = k.and_then(|k| recs.pods.get_mut(&k)) else { return Err(Status::not_found(format!("sandbox {id:?} not found"))) };
    p.overhead = r.overhead.as_ref().map(super::containers::record);
    p.resources = r.resources.as_ref().map(super::containers::record);
    Ok(())
}

/// PodSandboxStats: its containers', and the holder's network.
#[allow(clippy::result_large_err)]
pub fn stats(ctx: &Ctx, id: &str) -> Result<pb::PodSandboxStats, Status> {
    let p = {
        let recs = ctx.cri.store.lock();
        let k = store::resolve(&recs.pods, id).ok_or_else(|| Status::not_found(format!("sandbox {id:?} not found")))?;
        recs.pods[k].clone()
    };
    Ok(stats_of(ctx, &p))
}

fn stats_of(ctx: &Ctx, p: &PodRec) -> pb::PodSandboxStats {
    let members: Vec<store::CtrRec> = ctx.cri.store.lock().containers.values().filter(|c| c.pod == p.id && c.state == store::RUNNING).cloned().collect();
    let containers: Vec<pb::ContainerStats> = members.iter().map(|c| super::containers::stats_of(ctx, c)).collect();
    let ts = store::now();
    let sum = |f: &dyn Fn(&pb::ContainerStats) -> Option<u64>| containers.iter().filter_map(f).sum::<u64>();
    let cpu = sum(&|c| c.cpu.as_ref().and_then(|x| x.usage_core_nano_seconds.as_ref()).map(|v| v.value));
    let ws = sum(&|c| c.memory.as_ref().and_then(|x| x.working_set_bytes.as_ref()).map(|v| v.value));
    let usage = sum(&|c| c.memory.as_ref().and_then(|x| x.usage_bytes.as_ref()).map(|v| v.value));
    let net = ctx.engine.stats(&key(&p.id)).ok().map(|s| s.2);
    let u = |v: u64| Some(pb::UInt64Value { value: v });
    pb::PodSandboxStats {
        attributes: Some(pb::PodSandboxAttributes {
            id: p.id.clone(),
            metadata: Some(metadata(p)),
            labels: p.labels.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            annotations: p.annotations.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
        }),
        linux: Some(pb::LinuxPodSandboxStats {
            cpu: Some(pb::CpuUsage { timestamp: ts, usage_core_nano_seconds: u(cpu), usage_nano_cores: None, psi: None }),
            memory: Some(pb::MemoryUsage { timestamp: ts, working_set_bytes: u(ws), usage_bytes: u(usage), rss_bytes: u(ws), ..Default::default() }),
            network: net.map(|n| pb::NetworkUsage {
                timestamp: ts,
                default_interface: Some(pb::NetworkInterfaceUsage { name: "eth0".into(), rx_bytes: u(n.rx_bytes), rx_errors: u(0), tx_bytes: u(n.tx_bytes), tx_errors: u(0) }),
                interfaces: Vec::new(),
            }),
            process: Some(pb::ProcessUsage { timestamp: ts, process_count: u(net.map_or(0, |n| n.pids as u64) + containers.len() as u64) }),
            containers,
            io: None,
        }),
        windows: None,
    }
}

/// ListPodSandboxStats.
pub fn list_stats(ctx: &Ctx, f: Option<pb::PodSandboxStatsFilter>) -> Vec<pb::PodSandboxStats> {
    let pods: Vec<PodRec> = ctx.cri.store.lock().pods.values().filter(|p| p.ready).cloned().collect();
    pods.iter().filter(|p| f.as_ref().is_none_or(|f| (f.id.is_empty() || p.id.starts_with(&f.id)) && store::selects(&p.labels, &f.label_selector))).map(|p| stats_of(ctx, p)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(id: &str, shares: i64) -> pb::UpdatePodSandboxResourcesRequest {
        let res = |shares| pb::LinuxContainerResources { cpu_period: 100_000, cpu_quota: 50_000, cpu_shares: shares, memory_limit_in_bytes: 1 << 28, ..Default::default() };
        pb::UpdatePodSandboxResourcesRequest { pod_sandbox_id: id.into(), overhead: Some(res(16)), resources: Some(res(shares)) }
    }

    #[test]
    fn update_resources_records_them_on_the_pod() {
        let dir = std::env::temp_dir().join(format!("kiri-cri-podres-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let s = store::Store::open(&dir);
        s.mutate(|r| {
            r.pods.insert("p1abc".into(), PodRec { id: "p1abc".into(), ready: true, ..Default::default() });
            Ok(())
        })
        .unwrap();
        s.mutate(|r| record_resources(r, &req("p1abc", 512))).unwrap();
        // A prefix names the pod, as for the other pod calls; the newest wins.
        s.mutate(|r| record_resources(r, &req("p1", 1024))).unwrap();
        drop(s);
        // Kept across a restart.
        let s = store::Store::open(&dir);
        let r = s.lock();
        let p = &r.pods["p1abc"];
        assert_eq!(p.resources.as_ref().map(|x| (x.cpu_period, x.cpu_quota, x.cpu_shares, x.memory)), Some((100_000, 50_000, 1024, 1 << 28)));
        assert_eq!(p.overhead.as_ref().map(|x| x.cpu_shares), Some(16));
        drop(r);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn update_resources_of_no_pod_is_not_found() {
        let mut r = store::Records::default();
        r.pods.insert("p1".into(), PodRec { id: "p1".into(), ..Default::default() });
        r.pods.insert("p2".into(), PodRec { id: "p2".into(), ..Default::default() });
        for id in ["", "nope", "p"] {
            assert_eq!(record_resources(&mut r, &req(id, 2)).unwrap_err().code(), tonic::Code::NotFound, "{id:?}");
        }
        assert!(r.pods.values().all(|p| p.resources.is_none() && p.overhead.is_none()));
    }

    #[test]
    fn verbose_info_matches_containerd_layout_and_omits_unset() {
        let empty = PodRec { id: "p1".into(), name: "n".into(), ..Default::default() };
        let v = verbose_info(&empty, 42, true);
        assert!(v.get("overhead").is_none(), "unset overhead must be omitted: {v}");
        assert!(v.get("resources").is_none(), "unset resources must be omitted: {v}");

        let mut r = store::Records::default();
        r.pods.insert("p1".into(), empty);
        let upd = pb::UpdatePodSandboxResourcesRequest {
            pod_sandbox_id: "p1".into(),
            overhead: Some(pb::LinuxContainerResources { cpu_shares: 16, memory_limit_in_bytes: 8 << 20, ..Default::default() }),
            resources: Some(pb::LinuxContainerResources {
                cpu_period: 100_000,
                cpu_quota: 50_000,
                cpu_shares: 512,
                memory_limit_in_bytes: 1 << 28,
                oom_score_adj: -500,
                cpuset_cpus: "0-1".into(),
                cpuset_mems: "0".into(),
                hugepage_limits: vec![pb::HugepageLimit { page_size: "2MB".into(), limit: 4 << 20 }],
                unified: [("memory.high".into(), "134217728".into())].into(),
                memory_swap_limit_in_bytes: 2 << 28,
            }),
        };
        record_resources(&mut r, &upd).unwrap();
        let v = verbose_info(&r.pods["p1"], 42, true);
        assert_eq!(v["overhead"], json!({"linux": {"cpu_shares": 16, "memory_limit_in_bytes": 8 << 20}}));
        assert_eq!(
            v["resources"],
            json!({
                "linux": {
                    "cpu_period": 100_000,
                    "cpu_quota": 50_000,
                    "cpu_shares": 512,
                    "memory_limit_in_bytes": 1 << 28,
                    "oom_score_adj": -500,
                    "cpuset_cpus": "0-1",
                    "cpuset_mems": "0",
                    "hugepage_limits": [{"page_size": "2MB", "limit": 4 << 20}],
                    "unified": {"memory.high": "134217728"},
                    "memory_swap_limit_in_bytes": 2 << 28,
                }
            })
        );
    }

    #[test]
    fn run_pod_sandbox_records_initial_overhead_and_resources() {
        let md = pb::PodSandboxMetadata { name: "p".into(), namespace: "ns".into(), uid: "u".into(), attempt: 0 };
        let linux = pb::LinuxPodSandboxConfig {
            overhead: Some(pb::LinuxContainerResources { cpu_shares: 32, memory_limit_in_bytes: 16 << 20, ..Default::default() }),
            resources: Some(pb::LinuxContainerResources {
                cpu_period: 100_000,
                cpu_quota: 25_000,
                cpuset_cpus: "0".into(),
                hugepage_limits: vec![pb::HugepageLimit { page_size: "2MB".into(), limit: 2 << 20 }],
                ..Default::default()
            }),
            ..Default::default()
        };
        let c = pb::PodSandboxConfig { metadata: Some(md.clone()), linux: Some(linux.clone()), ..Default::default() };
        let rec = pod_rec("p1".into(), String::new(), &c, &md, &linux, &pb::NamespaceOption::default());
        assert_eq!(rec.overhead.as_ref().map(|x| (x.cpu_shares, x.memory)), Some((32, 16 << 20)));
        assert_eq!(rec.resources.as_ref().map(|x| (x.cpu_period, x.cpu_quota)), Some((100_000, 25_000)));
        let v = verbose_info(&rec, 1, true);
        assert_eq!(v["overhead"]["linux"]["cpu_shares"], 32);
        assert_eq!(v["resources"]["linux"]["cpuset_cpus"], "0");
        assert_eq!(v["resources"]["linux"]["hugepage_limits"], json!([{"page_size": "2MB", "limit": 2 << 20}]));
    }

    #[test]
    fn holder_spec_sets_host_pid_and_host_ipc_and_blocks_ipc_sysctls() {
        let cfg = pb::PodSandboxConfig::default();
        let spec = holder_spec("pod1", &cfg, false, true, true).unwrap();
        assert_eq!(spec.pid_mode, "host");
        assert_eq!(spec.host_opts["IpcMode"], json!("host"));

        let mut bad = pb::PodSandboxConfig {
            linux: Some(pb::LinuxPodSandboxConfig {
                sysctls: [("kernel.shmmax".into(), "65536".into())].into_iter().collect(),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(holder_spec("pod2", &bad, false, false, true).is_err());
        bad.linux.as_mut().unwrap().sysctls.clear();
        let plain = holder_spec("pod3", &bad, false, false, false).unwrap();
        assert!(plain.pid_mode.is_empty());
        assert!(plain.host_opts.get("IpcMode").is_none());
        assert_eq!(plain.host_opts["CgroupParent"], json!(DEFAULT_CGROUP_PARENT));
    }

    #[test]
    fn holder_spec_uses_explicit_or_default_cgroup_parent_and_rejects_bad() {
        assert_eq!(effective_cgroup_parent("").unwrap(), DEFAULT_CGROUP_PARENT);
        assert_eq!(effective_cgroup_parent("/kubepods/burstable/pod1/").unwrap(), "/kubepods/burstable/pod1");
        assert_eq!(effective_cgroup_parent("../escape").unwrap_err().code(), tonic::Code::InvalidArgument);
        assert_eq!(effective_cgroup_parent("/").unwrap_err().code(), tonic::Code::InvalidArgument);

        let custom = pb::PodSandboxConfig {
            linux: Some(pb::LinuxPodSandboxConfig {
                cgroup_parent: "/kubepods/pod-abc".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let spec = holder_spec("pod-cg", &custom, false, false, false).unwrap();
        assert_eq!(spec.host_opts["CgroupParent"], json!("/kubepods/pod-abc"));

        let invalid_cg = pb::PodSandboxConfig {
            linux: Some(pb::LinuxPodSandboxConfig {
                cgroup_parent: "/kubepods/../escape".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(holder_spec("pod-bad", &invalid_cg, false, false, false).unwrap_err().code(), tonic::Code::InvalidArgument);
    }
}
