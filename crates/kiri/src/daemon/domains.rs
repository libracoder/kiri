//! HTTP and HTTPS for `<name>.kiri.local` and
//! `<service>.<project>.kiri.local`. Legacy mode uses host listeners and
//! loopback DNS; isolated macOS mode uses the VM uplink instead.
//! The router is for local clients.

use std::fs::File;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::engine::Engine;
use super::vmlink::VmLink;

/// Largest request head read before routing.
const MAX_HEAD: usize = 64 * 1024;
const HEAD_TIMEOUT: Duration = Duration::from_secs(30);

static DOMAIN_SESSIONS: AtomicUsize = AtomicUsize::new(0);

struct DomainPermit;

impl DomainPermit {
    fn take() -> Option<Self> {
        if DOMAIN_SESSIONS.fetch_add(1, Ordering::Relaxed) < kiri_proto::MAX_DOMAIN_SESSIONS {
            Some(Self)
        } else {
            DOMAIN_SESSIONS.fetch_sub(1, Ordering::Relaxed);
            None
        }
    }
}

impl Drop for DomainPermit {
    fn drop(&mut self) {
        DOMAIN_SESSIONS.fetch_sub(1, Ordering::Relaxed);
    }
}

/// How often a router that stepped aside tries its port again.
const RECLAIM_EVERY: Duration = Duration::from_secs(3);

/// Where the domain routers listen: only macOS needs the wildcard (the VM
/// reaches the router over its own network); on a Linux host or in WSL the
/// router is for this machine alone, so it stays on loopback.
fn router_addrs(port: u16) -> [String; 2] {
    if cfg!(target_os = "macos") {
        [format!("0.0.0.0:{port}"), format!("[::]:{port}")]
    } else {
        [format!("127.0.0.1:{port}"), format!("[::1]:{port}")]
    }
}

/// Opt in on macOS without falling back to host listeners.
pub fn isolated() -> bool {
    static MODE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| cfg!(target_os = "macos") && settings_path().is_some_and(|p| isolated_at(&p)))
}

fn configured_mode_at(path: &std::path::Path) -> &'static str {
    if read_settings(path)["mode"] == "isolated" { "isolated" } else { "legacy" }
}

fn mode_override() -> Option<&'static str> {
    match std::env::var("KIRI_DOMAIN_MODE").as_deref() {
        Ok("isolated") => Some("isolated"),
        Ok("legacy") => Some("legacy"),
        _ => None,
    }
}

fn isolated_at(path: &std::path::Path) -> bool {
    mode_override().unwrap_or_else(|| configured_mode_at(path)) == "isolated"
}

#[derive(Clone)]
struct Endpoint {
    vm: Weak<VmLink>,
    address: Option<([u8; 4], [u8; 4])>,
    retry_at: Instant,
    http: u16,
    https: u16,
}

static ENDPOINT: Mutex<Option<Endpoint>> = Mutex::new(None);

fn endpoint() -> Option<Endpoint> {
    ENDPOINT.lock().unwrap_or_else(PoisonError::into_inner).as_ref()
        .filter(|e| e.vm.upgrade().is_some_and(|vm| !vm.is_disconnected()))
        .cloned()
}

/// UDP connect selects a source without sending data. Refuse the endpoint
/// if routing selects a source other than the VM gateway.
fn vm_route_matches(ip: [u8; 4], gateway: [u8; 4]) -> bool {
    std::net::UdpSocket::bind(("0.0.0.0", 0))
        .and_then(|s| {
            s.connect((std::net::Ipv4Addr::from(ip), 80))?;
            s.local_addr()
        })
        .is_ok_and(|addr| addr.ip() == std::net::Ipv4Addr::from(gateway))
}

fn reachable_address(e: &Endpoint) -> Option<[u8; 4]> {
    let (ip, gateway) = e.address?;
    vm_route_matches(ip, gateway).then_some(ip)
}

pub fn dns_needs_work(engine: &Engine, name: &str) -> bool {
    if !isolated() { return false; }
    match endpoint() {
        Some(e) => e.address.is_none() && Instant::now() >= e.retry_at,
        None => super::dns::index_name(name) && !engine.has_awake_vm() && super::engine::shared_nat(),
    }
}

pub fn prepare_dns(engine: &Engine) {
    if !engine.has_awake_vm() {
        let _ = engine.vm();
        return;
    }
    let _move = MOVING.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(mut e) = endpoint() else { return };
    if e.address.is_some() {
        return;
    }
    if Instant::now() < e.retry_at { return; }
    let Some(vm) = e.vm.upgrade() else { return };
    e.retry_at = Instant::now() + RECLAIM_EVERY;
    *ENDPOINT.lock().unwrap_or_else(PoisonError::into_inner) = Some(e.clone());
    let _ = configure_endpoint(e, &vm, Kind::Http.port(), Kind::Https.port());
}

pub fn advertised_address() -> Option<[u8; 4]> {
    endpoint().as_ref().and_then(reachable_address)
}

/// The lease stays fixed until the VM stops; no per-lookup control RPC.
pub fn dns_address(engine: &Engine) -> Option<[u8; 4]> {
    if !isolated() {
        return Some([127, 0, 0, 1]);
    }
    let ip = advertised_address()?;
    engine.touch();
    Some(ip)
}

fn validate_vm_ports(http: u16, https: u16) -> Result<(), String> {
    // The guest's published-port fast path owns 61000..=65535.
    if http == 0 || https == 0 || super::ports::NAT_PORTS.contains(&http) || super::ports::NAT_PORTS.contains(&https) || http == https {
        return Err("isolated domain ports must be distinct and between 1 and 60999".into());
    }
    Ok(())
}

/// Register the control listeners once per VM; guest ingress is host-only.
pub fn attach_vm(vm: &Arc<VmLink>, engine: Weak<Engine>) -> io::Result<()> {
    let _move = MOVING.lock().unwrap_or_else(PoisonError::into_inner);
    if !super::ports::shared_nat_active() {
        return Err(io::Error::other("isolated domains need the VM's shared NAT uplink"));
    }
    let (http, https) = (Kind::Http.port(), Kind::Https.port());
    let config = super::tls::server_config()?;
    let http_engine = engine.clone();
    let http_vm = Arc::downgrade(vm);
    let https_vm = http_vm.clone();
    vm.listen(kiri_proto::DOMAIN_HTTP_PORT, Box::new(move |s| serve_relay(s, http_vm.clone(), http_engine.clone(), None)))?;
    vm.listen(kiri_proto::DOMAIN_HTTPS_PORT, Box::new(move |s| serve_relay(s, https_vm.clone(), engine.clone(), Some(config.clone()))))?;
    let endpoint = Endpoint {
        vm: Arc::downgrade(vm), address: None,
        retry_at: Instant::now(), http, https,
    };
    *ENDPOINT.lock().unwrap_or_else(PoisonError::into_inner) = Some(endpoint.clone());
    configure_endpoint(endpoint, vm, http, https)
}

fn configure_endpoint(mut endpoint: Endpoint, vm: &VmLink, http: u16, https: u16) -> io::Result<()> {
    validate_vm_ports(http, https).map_err(io::Error::other)?;
    let (ip, gateway) = vm.uplink()?;
    let bridge = super::vmnet::current_bridge().ok_or_else(|| io::Error::other("VM bridge unavailable"))?;
    let mask = u32::MAX << (32 - bridge.prefix);
    if gateway != bridge.gateway
        || ip == gateway
        || u32::from_be_bytes(ip) & mask != u32::from_be_bytes(gateway) & mask
        || !vm_route_matches(ip, gateway)
    {
        return Err(io::Error::other("VM domain address is not reachable through its shared NAT bridge"));
    }
    super::ports::set_vm_subnet(gateway, bridge.prefix);
    vm.domain_ingress(http, https)?;
    endpoint.address = Some((ip, gateway));
    endpoint.http = http;
    endpoint.https = https;
    *ENDPOINT.lock().unwrap_or_else(PoisonError::into_inner) = Some(endpoint);
    crate::diag::info!("isolated container domains on the VM", address = std::net::Ipv4Addr::from(ip), http = http, https = https);
    Ok(())
}

fn serve_relay(stream: kiri_vmm::VsockStream, vm: Weak<VmLink>, engine: Weak<Engine>, tls: Option<Arc<rustls::ServerConfig>>) {
    let Some(permit) = DomainPermit::take() else { return };
    let _ = std::thread::Builder::new().name("kiri-domain-conn".into()).spawn(move || {
        let _permit = permit;
        let Some(engine) = engine.upgrade() else { return };
        let Ok(client) = domain_callback(stream, &vm) else { return };
        engine.touch();
        let client = DomainStream::new(File::from(OwnedFd::from(client)), Some(Instant::now() + HEAD_TIMEOUT));
        let _ = match tls {
            Some(config) => serve_tls_stream(client, &engine, config, true),
            None => serve_http_stream(client, &engine, true),
        };
    });
}

fn domain_callback(stream: kiri_vmm::VsockStream, vm: &Weak<VmLink>) -> io::Result<TcpStream> {
    const TOKEN: usize = kiri_proto::DOMAIN_TOKEN_LEN;
    let e = endpoint().filter(|e| e.vm.ptr_eq(vm)).ok_or_else(|| io::Error::other("stale domain relay"))?;
    let mut control = DomainStream::new(File::from(stream.fd.try_clone()?), Some(Instant::now() + Duration::from_millis(500)));
    let mut hello = [0; 2 + TOKEN * 2];
    control.read_exact(&mut hello)?;
    let port = u16::from_be_bytes([hello[0], hello[1]]);
    let mut client = connect_domain_stream(&e, port, hello[2..].try_into().expect("two tokens"))?;
    drop(control);
    drop(stream);
    let mut ready = [0];
    client.read_exact(&mut ready)?;
    if ready != [1] {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "domain callback not ready"));
    }
    client.set_read_timeout(None)?;
    super::ports::relayed_tcp(&client)?;
    Ok(client)
}

/// One router: plain HTTP, or HTTPS with tls.rs's certificates.
struct Router {
    port: u16,
    engine: Arc<Engine>,
    tls: Option<Arc<rustls::ServerConfig>>,
    /// How many addresses it listened on at start (IPv4, and IPv6 where
    /// the host has it): taking the port back needs them all again.
    want: std::sync::atomic::AtomicUsize,
    /// While serving: one wake pipe and accept thread per listener. Empty
    /// while it has stepped aside for a container.
    serving: Mutex<Vec<(OwnedFd, JoinHandle<()>)>>,
}

/// The routers, for a container that publishes their port (`step_aside`).
static ROUTERS: Mutex<Vec<Arc<Router>>> = Mutex::new(Vec::new());

impl Router {
    /// Binds the router's addresses and starts their accept threads; an
    /// error when fewer than `min` (at least one) could be bound, so a
    /// router never comes back on IPv6 alone while a container has IPv4.
    fn listen(self: &Arc<Self>, min: usize) -> io::Result<Vec<(OwnedFd, JoinHandle<()>)>> {
        let listeners: Vec<TcpListener> = router_addrs(self.port).iter().filter_map(|a| TcpListener::bind(a).ok()).collect();
        if listeners.len() < min.max(1) {
            return Err(io::Error::new(io::ErrorKind::AddrInUse, format!("port {} is taken", self.port)));
        }
        let mut out = Vec::new();
        for listener in listeners {
            listener.set_nonblocking(true)?;
            let (wake_r, wake_w) = super::ports::pipe()?;
            let me = self.clone();
            let name = if self.tls.is_some() { "kiri-domains-tls" } else { "kiri-domains" };
            out.push((wake_w, std::thread::Builder::new().name(name.into()).spawn(move || me.accept(&listener, &wake_r))?));
        }
        Ok(out)
    }

    /// Serves `listener` until its wake pipe closes; the listener closes with it.
    fn accept(&self, listener: &TcpListener, wake: &OwnedFd) {
        loop {
            let mut fds = [
                libc::pollfd { fd: listener.as_raw_fd(), events: libc::POLLIN, revents: 0 },
                libc::pollfd { fd: wake.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            ];
            // SAFETY: polling two descriptors we own.
            if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return;
            }
            if fds[1].revents != 0 {
                return; // stepped aside
            }
            while let Ok((conn, _)) = listener.accept() {
                let _ = conn.set_nonblocking(false);
                // A client that never finishes its request must not hold a thread forever.
                let _ = conn.set_read_timeout(Some(Duration::from_secs(30)));
                let (engine, tls) = (self.engine.clone(), self.tls.clone());
                let _ = std::thread::Builder::new().name("kiri-domain-conn".into()).spawn(move || {
                    let _ = match tls {
                        Some(config) => serve_tls(conn, &engine, config),
                        None => serve(conn, &engine),
                    };
                });
            }
        }
    }

    /// Stops serving; returns once every listener is closed.
    fn stop(&self) -> bool {
        let threads = std::mem::take(&mut *self.serving.lock().unwrap_or_else(PoisonError::into_inner));
        let stopped = !threads.is_empty();
        for (wake, thread) in threads {
            drop(wake);
            let _ = thread.join();
        }
        stopped
    }
}

/// A container is publishing host `port` and found it taken: when a router
/// holds it, the router lets it go, so the container gets the port (Laravel
/// Sail's `80:80`, say), and `true` says to bind again. Container names on
/// that port pause meanwhile; the router takes the port back once it is
/// free (`reclaim`). Other routers, and other ports, are left alone.
pub fn step_aside(port: u16) -> bool {
    let routers: Vec<Arc<Router>> = ROUTERS.lock().unwrap_or_else(PoisonError::into_inner).iter().filter(|r| r.port == port).cloned().collect();
    let mut stepped = false;
    for r in routers {
        if r.stop() {
            crate::diag::info!("a container publishes the container-domain router's port: the router lets it go until it is free", port = port);
            stepped = true;
        }
    }
    stepped
}

/// Whether a router serves `port` now. Containers reach the Mac's loopback
/// through host.docker.internal (ports::host_bound), and the router routes
/// by Host header alone: through it a container would reach every other
/// container, whatever network it is on.
pub fn routes(port: u16) -> bool {
    ROUTERS.lock().unwrap_or_else(PoisonError::into_inner).iter().any(|r| r.port == port && !r.serving.lock().unwrap_or_else(PoisonError::into_inner).is_empty())
}

/// Every few seconds, a router that stepped aside tries its port again.
fn reclaim() {
    loop {
        std::thread::sleep(RECLAIM_EVERY);
        let idle: Vec<Arc<Router>> = ROUTERS.lock().unwrap_or_else(PoisonError::into_inner).iter().filter(|r| r.serving.lock().unwrap_or_else(PoisonError::into_inner).is_empty()).cloned().collect();
        for r in idle {
            let mut serving = r.serving.lock().unwrap_or_else(PoisonError::into_inner);
            if serving.is_empty()
                && let Ok(threads) = r.listen(r.want.load(std::sync::atomic::Ordering::Relaxed))
            {
                *serving = threads;
                crate::diag::info!("the container-domain router has its port again", port = r.port);
            }
        }
    }
}

/// Adds a router to the list, starting the take-back thread with the first
/// (once: the list is empty again after `reset` turns a test copy's off).
fn register(router: Arc<Router>) -> io::Result<()> {
    static RECLAIMING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let mut routers = ROUTERS.lock().unwrap_or_else(PoisonError::into_inner);
    if !RECLAIMING.swap(true, std::sync::atomic::Ordering::Relaxed)
        && let Err(e) = std::thread::Builder::new().name("kiri-domains-reclaim".into()).spawn(reclaim)
    {
        RECLAIMING.store(false, std::sync::atomic::Ordering::Relaxed);
        return Err(e);
    }
    routers.push(router);
    Ok(())
}

/// A router on `port`, listening; an error when the port is taken.
fn bind_router(engine: Arc<Engine>, port: u16, tls: Option<Arc<rustls::ServerConfig>>) -> io::Result<Arc<Router>> {
    let router = Arc::new(Router { port, engine, tls, want: 0.into(), serving: Mutex::new(Vec::new()) });
    let threads = router.listen(1)?;
    router.want.store(threads.len(), std::sync::atomic::Ordering::Relaxed);
    *router.serving.lock().unwrap_or_else(PoisonError::into_inner) = threads;
    Ok(router)
}

fn start_router(engine: Arc<Engine>, kind: Kind, tls: Option<Arc<rustls::ServerConfig>>) -> io::Result<u16> {
    let port = kind.port();
    let how = if env_port(kind.var()).is_some() { format!("set {}", kind.var()) } else { "pick another in Settings → Domains".into() };
    register(bind_router(engine, port, tls).map_err(|_| io::Error::new(io::ErrorKind::AddrInUse, format!("port {port} is taken; {how}")))?)?;
    Ok(port)
}

/// Starts the HTTPS router on port 443, or the port Settings → Domains (or
/// `KIRI_HTTPS_PORT`) gives: the same routing, behind TLS with certificates
/// from tls.rs. Returns the port.
pub fn start_tls(engine: Arc<Engine>) -> io::Result<u16> {
    start_router(engine, Kind::Https, Some(super::tls::server_config()?))
}

/// Starts the router on port 80, or the port Settings → Domains (or
/// `KIRI_HTTP_PORT`) gives. Returns the port.
pub fn start(engine: Arc<Engine>) -> io::Result<u16> {
    start_router(engine, Kind::Http, None)
}

/// The two routers.
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Http,
    Https,
}

impl Kind {
    fn var(self) -> &'static str {
        match self {
            Kind::Http => "KIRI_HTTP_PORT",
            Kind::Https => "KIRI_HTTPS_PORT",
        }
    }
    fn key(self) -> &'static str {
        match self {
            Kind::Http => "http",
            Kind::Https => "https",
        }
    }
    fn default(self) -> u16 {
        match self {
            Kind::Http => 80,
            Kind::Https => 443,
        }
    }
    /// The port it should use: the environment variable, then Settings →
    /// Domains (`~/.kiri/domains.json`), then 80 or 443.
    fn port(self) -> u16 {
        env_port(self.var()).or_else(|| saved_port(self)).unwrap_or(self.default())
    }
    /// The running router, serving or stepped aside.
    fn router(self) -> Option<Arc<Router>> {
        ROUTERS.lock().unwrap_or_else(PoisonError::into_inner).iter().find(|r| r.tls.is_some() == (self == Kind::Https)).cloned()
    }
}

fn env_port(var: &str) -> Option<u16> {
    std::env::var(var).ok().and_then(|p| p.trim().parse().ok()).filter(|&p| p != 0)
}

/// Settings → Domains keeps the routers' ports here.
fn settings_path() -> Option<std::path::PathBuf> {
    super::state_dir().ok().map(|d| d.join("domains.json"))
}

/// Settings file path for offline `kiri domains set` and `kiri domains reset`
/// when the daemon is not running (#744). On Linux as root, `kiri.service`
/// sets `HOME=/var/lib/kiri-daemon` while interactive root shells have
/// `HOME=/root`; use `/var/lib/kiri-daemon` when present and no custom `HOME`
/// or `KIRI_SOCKET` overrides it.
fn offline_settings_path() -> io::Result<std::path::PathBuf> {
    // SAFETY: `geteuid` has no preconditions.
    #[cfg(target_os = "linux")]
    if unsafe { libc::geteuid() } == 0
        && std::env::var_os("KIRI_SOCKET").is_none()
        && std::env::var_os("HOME").is_none_or(|h| h == "/root")
        && std::path::Path::new("/var/lib/kiri-daemon").is_dir()
    {
        return Ok(std::path::PathBuf::from("/var/lib/kiri-daemon").join(crate::flavor::STATE.get()).join("domains.json"));
    }
    Ok(super::state_dir()?.join("domains.json"))
}

fn read_settings(path: &std::path::Path) -> serde_json::Value {
    std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok())
        .filter(serde_json::Value::is_object).unwrap_or_else(|| serde_json::json!({}))
}

fn save_settings(path: &std::path::Path, settings: &serde_json::Value) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, settings.to_string())
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|e| e.to_string())
}

fn save_ports(path: &std::path::Path, http: u16, https: u16) -> Result<(), String> {
    let mut settings = read_settings(path);
    settings["http"] = serde_json::json!(http);
    settings["https"] = serde_json::json!(https);
    save_settings(path, &settings)
}

fn reset_ports_at(path: &std::path::Path) -> Result<(), String> {
    let mut settings = read_settings(path);
    if let Some(settings) = settings.as_object_mut() {
        settings.remove("http");
        settings.remove("https");
        if !settings.is_empty() {
            return save_settings(path, &serde_json::Value::Object(settings.clone()));
        }
    }
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e.to_string()),
        _ => Ok(()),
    }
}

fn saved_port_at(path: &std::path::Path, kind: Kind) -> Option<u16> {
    read_settings(path)[kind.key()].as_u64().and_then(|p| u16::try_from(p).ok()).filter(|&p| p != 0)
}

fn save_mode_at(path: &std::path::Path, mode: &str, env: impl Fn(Kind) -> Option<u16>) -> Result<(), String> {
    if !matches!(mode, "legacy" | "isolated") {
        return Err("domain mode must be legacy or isolated".into());
    }
    if mode == "isolated" {
        validate_vm_ports(
            env(Kind::Http).or_else(|| saved_port_at(path, Kind::Http)).unwrap_or(80),
            env(Kind::Https).or_else(|| saved_port_at(path, Kind::Https)).unwrap_or(443),
        )?;
    }
    let mut settings = read_settings(path);
    settings["mode"] = serde_json::json!(mode);
    save_settings(path, &settings)
}

fn saved_port(kind: Kind) -> Option<u16> {
    saved_port_at(&settings_path()?, kind)
}

fn offline_report_at(path: &std::path::Path, env: impl Fn(Kind) -> Option<u16>) -> serde_json::Value {
    let mut v = serde_json::json!({});
    if cfg!(target_os = "macos") {
        v["mode"] = serde_json::json!(if isolated_at(path) { "isolated" } else { "legacy" });
        v["configured_mode"] = serde_json::json!(configured_mode_at(path));
        v["mode_env"] = serde_json::json!(mode_override());
    }
    for kind in [Kind::Http, Kind::Https] {
        let env_p = env(kind);
        let port = env_p.or_else(|| saved_port_at(path, kind)).unwrap_or(kind.default());
        v[kind.key()] = serde_json::json!({
            "port": port,
            "default": kind.default(),
            "running": false,
            "serving": false,
            "env": env_p.map(|_| kind.var()),
        });
    }
    v
}

fn set_ports_offline_at(
    path: &std::path::Path,
    http: Option<u16>,
    https: Option<u16>,
    env: impl Fn(Kind) -> Option<u16>,
) -> Result<serde_json::Value, String> {
    let cur_http = env(Kind::Http).or_else(|| saved_port_at(path, Kind::Http)).unwrap_or(Kind::Http.default());
    let cur_https = env(Kind::Https).or_else(|| saved_port_at(path, Kind::Https)).unwrap_or(Kind::Https.default());
    let http = http.unwrap_or(cur_http);
    let https = https.unwrap_or(cur_https);
    if http == 0 || https == 0 {
        return Err("ports must be 1 to 65535".into());
    }
    if http == https {
        return Err("HTTP and HTTPS need different ports".into());
    }
    for (kind, want) in [(Kind::Http, http), (Kind::Https, https)] {
        if let Some(p) = env(kind)
            && p != want
        {
            return Err(format!("{} sets this port to {p}; remove it to choose the port here", kind.var()));
        }
    }
    if cfg!(target_os = "macos") && (isolated_at(path) || configured_mode_at(path) == "isolated") {
        validate_vm_ports(http, https)?;
    }
    save_ports(path, http, https)?;
    Ok(offline_report_at(path, env))
}

fn reset_offline_at(
    path: &std::path::Path,
    env: impl Fn(Kind) -> Option<u16>,
) -> Result<serde_json::Value, String> {
    reset_ports_at(path)?;
    Ok(offline_report_at(path, env))
}

/// Updates saved router ports on disk when the daemon is not running (#744).
pub fn set_ports_offline(http: Option<u16>, https: Option<u16>) -> Result<serde_json::Value, String> {
    let path = offline_settings_path().map_err(|e| e.to_string())?;
    set_ports_offline_at(&path, http, https, |k| env_port(k.var()))
}

/// Resets saved router ports on disk when the daemon is not running (#744).
pub fn reset_offline() -> Result<serde_json::Value, String> {
    let path = offline_settings_path().map_err(|e| e.to_string())?;
    reset_offline_at(&path, |k| env_port(k.var()))
}

/// Save the mode for the next daemon start, without moving live listeners.
pub fn set_mode(mode: &str, running: bool) -> Result<serde_json::Value, String> {
    if !cfg!(target_os = "macos") {
        return Err("isolated domains are available only on macOS".into());
    }
    let _one = MOVING.lock().unwrap_or_else(PoisonError::into_inner);
    let path = if running {
        let _ = isolated();
        settings_path().ok_or("HOME is not set")?
    } else {
        offline_settings_path().map_err(|e| e.to_string())?
    };
    if mode_override().is_some_and(|m| m != mode) {
        return Err("remove KIRI_DOMAIN_MODE to change the saved mode".into());
    }
    save_mode_at(&path, mode, |k| env_port(k.var()))?;
    if running { Ok(report()) } else { Ok(offline_report_at(&path, |k| env_port(k.var()))) }
}

/// Whether this engine has router ports of its own: Kiri Dev starts its
/// routers only then, leaving 80 and 443 to the installed Kiri.
pub fn own_ports() -> bool {
    env_port(Kind::Http.var()).is_some() || saved_port(Kind::Http).is_some() || saved_port(Kind::Https).is_some()
}

/// Settings → Domains: the routers' ports, whether each runs and serves
/// (not while a container has its port), and which ones an environment
/// variable fixes.
pub fn report() -> serde_json::Value {
    let mut v = serde_json::json!({});
    if cfg!(target_os = "macos") {
        v["mode"] = serde_json::json!(if isolated() { "isolated" } else { "legacy" });
        v["configured_mode"] = serde_json::json!(settings_path().as_deref().map_or("legacy", configured_mode_at));
        v["mode_env"] = serde_json::json!(mode_override());
    }
    if isolated() {
        let endpoint = endpoint();
        let address = endpoint.as_ref().and_then(reachable_address);
        let serving = address.is_some();
        for kind in [Kind::Http, Kind::Https] {
            let port = endpoint.as_ref().map_or(kind.port(), |e| if kind == Kind::Http { e.http } else { e.https });
            v[kind.key()] = serde_json::json!({
                "port": port,
                "default": kind.default(),
                "running": serving,
                "serving": serving,
                "env": env_port(kind.var()).map(|_| kind.var()),
            });
        }
        v["address"] = serde_json::json!(address.map(|ip| std::net::Ipv4Addr::from(ip).to_string()));
        return v;
    }
    for kind in [Kind::Http, Kind::Https] {
        let r = kind.router();
        v[kind.key()] = serde_json::json!({
            "port": r.as_ref().map_or(kind.port(), |r| r.port),
            "default": kind.default(),
            // Off: no router (its port was taken at start, or Kiri Dev
            // without ports of its own). Running but not serving: it
            // stepped aside for a container.
            "running": r.is_some(),
            "serving": r.is_some_and(|r| !r.serving.lock().unwrap_or_else(PoisonError::into_inner).is_empty()),
            "env": env_port(kind.var()).map(|_| kind.var()),
        });
    }
    v
}

/// One change of ports at a time.
static MOVING: Mutex<()> = Mutex::new(());

/// Settings → Domains: moves the routers to `http` and `https`, at once,
/// with no engine restart. Every new port is bound before an old one
/// closes, so a taken port changes nothing and says so. Saved only once it
/// worked. Connections already open finish on the old port.
pub fn set_ports(engine: &Arc<Engine>, http: u16, https: u16) -> Result<serde_json::Value, String> {
    let _one = MOVING.lock().unwrap_or_else(PoisonError::into_inner);
    if http == 0 || https == 0 {
        return Err("ports must be 1 to 65535".into());
    }
    if http == https {
        return Err("HTTP and HTTPS need different ports".into());
    }
    let path = settings_path().ok_or("HOME is not set")?;
    if cfg!(target_os = "macos") && configured_mode_at(&path) == "isolated" {
        validate_vm_ports(http, https)?;
    }
    move_routers(engine, http, https)?;
    save_ports(&path, http, https)?;
    Ok(report())
}

/// Moves the routers to `http` and `https` (starting one that isn't
/// running); the caller holds `MOVING`.
fn move_routers(engine: &Arc<Engine>, http: u16, https: u16) -> Result<(), String> {
    for (kind, want) in [(Kind::Http, http), (Kind::Https, https)] {
        if let Some(p) = env_port(kind.var())
            && p != want
        {
            return Err(format!("{} sets this port to {p}; remove it to choose the port here", kind.var()));
        }
    }
    if isolated() {
        validate_vm_ports(http, https)?;
        if let Some(e) = endpoint() {
            if (reachable_address(&e).is_none() || (e.http, e.https) != (http, https))
                && let Some(vm) = e.vm.upgrade()
            {
                configure_endpoint(e, &vm, http, https).map_err(|e| e.to_string())?;
            }
        } else if engine.has_awake_vm() {
            return Err("isolated domains need the VM's shared NAT uplink".into());
        }
        return Ok(());
    }
    let mut moves: Vec<(Option<Arc<Router>>, Arc<Router>)> = Vec::new();
    for (kind, want) in [(Kind::Http, http), (Kind::Https, https)] {
        let old = kind.router();
        if old.as_ref().is_some_and(|r| r.port == want) {
            continue;
        }
        let tls = match kind {
            Kind::Https => Some(super::tls::server_config().map_err(|e| e.to_string())?),
            Kind::Http => None,
        };
        match bind_router(engine.clone(), want, tls) {
            Ok(new) => moves.push((old, new)),
            Err(_) => {
                for (_, new) in moves {
                    new.stop();
                }
                return Err(format!("port {want} is in use; pick another"));
            }
        }
    }
    for (old, new) in moves {
        if let Some(old) = old {
            ROUTERS.lock().unwrap_or_else(PoisonError::into_inner).retain(|r| !Arc::ptr_eq(r, &old));
            old.stop();
        }
        let port = new.port;
        register(new).map_err(|e| e.to_string())?;
        crate::diag::info!("the container-domain router moved", port = port);
    }
    Ok(())
}

/// The routers' ports with nothing saved, as the daemon starts them: the
/// environment's, else 80 and 443; `None` for a test copy (Kiri Dev, Kiri
/// Repro...) without KIRI_HTTP_PORT, which starts none and so never takes
/// 80 and 443 from the installed Kiri.
fn default_ports(dev: bool, env: impl Fn(Kind) -> Option<u16>) -> Option<(u16, u16)> {
    if dev && env(Kind::Http).is_none() {
        return None;
    }
    Some((env(Kind::Http).unwrap_or(Kind::Http.default()), env(Kind::Https).unwrap_or(Kind::Https.default())))
}

/// Settings → Domains back to the start: forgets the saved ports and puts
/// the routers where a restart would, with no restart. A test copy's
/// routers stop.
pub fn reset(engine: &Arc<Engine>) -> Result<serde_json::Value, String> {
    let _one = MOVING.lock().unwrap_or_else(PoisonError::into_inner);
    match default_ports(crate::flavor::dev() && !isolated(), |k| env_port(k.var())) {
        Some((http, https)) => move_routers(engine, http, https)?,
        None => {
            let off = std::mem::take(&mut *ROUTERS.lock().unwrap_or_else(PoisonError::into_inner));
            for r in off {
                r.stop();
                crate::diag::info!("the container-domain router stopped", port = r.port);
            }
        }
    }
    if let Some(path) = settings_path() {
        reset_ports_at(&path)?;
    }
    Ok(report())
}

struct DomainStream {
    file: File,
    deadline: Option<Instant>,
}

impl DomainStream {
    fn new(file: File, deadline: Option<Instant>) -> Self {
        Self { file, deadline }
    }

    fn read_bytes(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(deadline) = self.deadline {
            loop {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "domain request timed out"));
                }
                let mut fd = libc::pollfd { fd: self.file.as_raw_fd(), events: libc::POLLIN, revents: 0 };
                // SAFETY: polling one owned socket.
                let r = unsafe { libc::poll(&mut fd, 1, remaining.as_millis().max(1) as _) };
                if r > 0 {
                    break;
                }
                if r < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
                    return Err(io::Error::last_os_error());
                }
            }
        }
        loop {
            match self.file.read(buf) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                result => return result,
            }
        }
    }
}

impl Read for DomainStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.read_bytes(buf)
    }
}

impl Write for DomainStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.file.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

impl AsRawFd for DomainStream {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        self.file.as_raw_fd()
    }
}

fn serve(client: TcpStream, engine: &Engine) -> io::Result<()> {
    // The listener faces the network; only this Mac may use it.
    if !client.peer_addr()?.ip().is_loopback() {
        return Ok(());
    }
    client.set_nodelay(true)?;
    serve_http_stream(DomainStream::new(File::from(OwnedFd::from(client)), None), engine, false)
}

enum Backend {
    Vsock(kiri_vmm::VsockStream),
    Tcp(TcpStream),
}

impl Backend {
    fn file(&self) -> io::Result<File> {
        match self {
            Self::Vsock(stream) => stream.fd.try_clone().map(File::from),
            Self::Tcp(stream) => stream.try_clone().map(|s| File::from(OwnedFd::from(s))),
        }
    }
}

fn open_domain_backend(ip: [u8; 4], port: u16) -> io::Result<Backend> {
    use ring::rand::{SecureRandom, SystemRandom};
    const TOKEN: usize = kiri_proto::DOMAIN_TOKEN_LEN;
    let e = endpoint().ok_or_else(|| io::Error::other("domain endpoint unavailable"))?;
    let vm = e.vm.upgrade().ok_or_else(|| io::Error::other("domain VM stopped"))?;
    let mut tokens = [0; TOKEN * 2];
    SystemRandom::new().fill(&mut tokens).map_err(|_| io::Error::other("domain backend random token unavailable"))?;
    let port = vm.domain_backend(ip, port, tokens)?;
    let stream = connect_domain_stream(&e, port, &tokens)?;
    stream.set_read_timeout(None)?;
    super::ports::relayed_tcp(&stream)?;
    Ok(Backend::Tcp(stream))
}

fn connect_domain_stream(e: &Endpoint, port: u16, tokens: &[u8; kiri_proto::DOMAIN_TOKEN_LEN * 2]) -> io::Result<TcpStream> {
    const TOKEN: usize = kiri_proto::DOMAIN_TOKEN_LEN;
    let ip = reachable_address(e).ok_or_else(|| io::Error::other("domain endpoint unreachable"))?;
    if !(1024..61000).contains(&port) || [e.http, e.https].contains(&port) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid domain relay port"));
    }
    let timeout = Duration::from_millis(250);
    let mut stream = TcpStream::connect_timeout(&std::net::SocketAddr::from((ip, port)), timeout)?;
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(timeout))?;
    let deadline = Instant::now() + timeout;
    let mut token = [0; TOKEN];
    let mut have = 0;
    while have < TOKEN {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "domain relay timed out"));
        }
        stream.set_read_timeout(Some(remaining))?;
        let n = stream.read(&mut token[have..])?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "domain relay closed"));
        }
        have += n;
    }
    if token != tokens[..TOKEN] {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "domain relay authentication"));
    }
    stream.write_all(&tokens[TOKEN..])?;
    stream.set_read_timeout(Some(timeout))?;
    Ok(stream)
}

fn serve_http_stream(mut client: DomainStream, engine: &Engine, isolated: bool) -> io::Result<()> {
    let Some((head, guest)) = route(&mut client, engine, "http", isolated)? else { return Ok(()) };
    client.deadline = None;
    let mut from_guest = DomainStream::new(guest.file()?, None);
    let mut to_guest = from_guest.file.try_clone()?;
    // What the client sent so far goes first, unchanged.
    to_guest.write_all(&head)?;
    let mut client_write = client.file.try_clone()?;
    let up = std::thread::Builder::new().name("kiri-domain-up".into()).spawn(move || {
        let result = io::copy(&mut client, &mut to_guest);
        // SAFETY: half-closing the socket, or waking the other direction on error.
        unsafe { libc::shutdown(to_guest.as_raw_fd(), if isolated && result.is_err() { libc::SHUT_RDWR } else { libc::SHUT_WR }) };
    })?;
    let down = io::copy(&mut from_guest, &mut client_write);
    // SAFETY: half-closing the socket, or waking the other direction on error.
    unsafe { libc::shutdown(client_write.as_raw_fd(), if isolated && down.is_err() { libc::SHUT_RDWR } else { libc::SHUT_WR }) };
    let _ = up.join();
    drop(guest);
    Ok(())
}

/// Reads the request head, finds the container its Host names and connects
/// to it. `None` once it has answered by itself (no such container, an
/// unreachable one, or a client that went away).
fn route(client: &mut impl ReadWrite, engine: &Engine, scheme: &str, isolated: bool) -> io::Result<Option<(Vec<u8>, Backend)>> {
    let mut head = Vec::with_capacity(2048);
    let mut buf = [0u8; 4096];
    let end = loop {
        let n = client.read(&mut buf)?;
        if n == 0 {
            return Ok(None);
        }
        head.extend_from_slice(&buf[..n]);
        if let Some(i) = head.windows(4).position(|w| w == b"\r\n\r\n")
            && i + 4 <= MAX_HEAD
        {
            break i + 4;
        }
        if head.len() > MAX_HEAD {
            respond(client, 431, "Request Header Fields Too Large", "")?;
            return Ok(None);
        }
    };
    let text = String::from_utf8_lossy(&head[..end]);
    let mut hosts = text
        .lines()
        .skip(1)
        .filter_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("host")).map(|(_, v)| v.trim().to_owned()));
    let host = hosts.next().unwrap_or_default();
    if hosts.next().is_some() {
        respond(client, 400, "Bad Request", "")?;
        return Ok(None);
    }
    if isolated && !isolated_host(&host) {
        respond(client, 404, "Not Found", &not_found_page(&host, &[], scheme, false))?;
        return Ok(None);
    }
    let Some(target) = engine.route(&host) else {
        if index_host(&host) || isolated && parse_host_name(&host).as_deref() == Some(super::dns::INDEX_ALIAS) {
            respond(client, 200, "OK", &index_page(&engine.index(), scheme))?;
            return Ok(None);
        }
        // The running containers are listed only for this machine's own
        // names. A page reached through DNS rebinding asks with its own
        // domain as the Host, and could read the list from this answer.
        let show_running = local_host(&host);
        let entries = if show_running { engine.index() } else { Vec::new() };
        let body = not_found_page(&host, &entries, scheme, show_running);
        respond(client, 404, "Not Found", &body)?;
        return Ok(None);
    };
    let port = web_port(engine, &target);
    let backend = if isolated {
        open_domain_backend(target.ip, port)
    } else {
        engine.relay_to(target.ip, port).map(Backend::Vsock)
    };
    match backend {
        Ok(g) => Ok(Some((head, g))),
        Err(e) => {
            respond(client, 502, "Bad Gateway", &format!("Kiri could not reach the container: {}", escape(&e.to_string())))?;
            Ok(None)
        }
    }
}

/// A running container on the index page.
pub struct IndexEntry {
    pub domain: String,
    pub name: String,
    pub project: Option<String>,
    pub service: Option<String>,
}

/// The index page's list: Compose projects as collapsible groups, then the
/// other containers as one; a hint with no containers.
fn index_html(entries: &[IndexEntry], scheme: &str) -> String {
    if entries.is_empty() {
        return "<div class=\"empty\">No running containers.<br><small>Start one with <code>docker run</code> or <code>docker compose up</code>, then refresh.</small></div>".to_owned();
    }
    let row = |e: &IndexEntry| {
        let (domain, label) = (escape(&e.domain), escape(e.service.as_deref().unwrap_or(&e.name)));
        format!("<li><span class=\"name\">{label}</span><a href=\"{scheme}://{domain}\">{domain}</a></li>")
    };
    let group = |title: String, note: String, members: &[&IndexEntry]| {
        let rows: String = members.iter().map(|e| row(e)).collect();
        format!("<details open><summary>{title} <small>{note}</small></summary><ul>{rows}</ul></details>")
    };
    let mut projects: Vec<&str> = entries.iter().filter_map(|e| e.project.as_deref()).collect();
    projects.sort_unstable();
    projects.dedup();
    let mut out = String::new();
    for project in projects {
        let members: Vec<&IndexEntry> = entries.iter().filter(|e| e.project.as_deref() == Some(project)).collect();
        out.push_str(&group(escape(project), format!("compose · {}", members.len()), &members));
    }
    let rest: Vec<&IndexEntry> = entries.iter().filter(|e| e.project.is_none()).collect();
    if !rest.is_empty() {
        out.push_str(&group("Standalone".to_owned(), rest.len().to_string(), &rest));
    }
    out
}

const INDEX_CSS: &str = r##"  :root { color-scheme: light dark; --fg:#1f2328; --muted:#6a737d; --line:#d8dee4; --bg:#fff; --card:#f6f8fa; --link:#0969da; }
  @media (prefers-color-scheme: dark) { :root { --fg:#e6edf3; --muted:#8b949e; --line:#30363d; --bg:#0d1117; --card:#161b22; --link:#58a6ff; } }
  body { font:14px/1.5 -apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,sans-serif; color:var(--fg); background:var(--bg); max-width:760px; margin:40px auto; padding:0 20px; }
  header { display:flex; align-items:center; justify-content:space-between; gap:16px; margin-bottom:20px; }
  h1 { font-size:20px; font-weight:600; margin:0; }
  h1 .sub { color:var(--muted); font-weight:400; margin-left:6px; }
  input { width:220px; padding:6px 10px; font:inherit; color:var(--fg); background:var(--card); border:1px solid var(--line); border-radius:6px; outline:none; }
  input:focus { border-color:var(--link); }
  .empty { border:1px dashed var(--line); border-radius:8px; background:var(--card); padding:28px 14px; text-align:center; color:var(--muted); }
  .empty small { display:block; margin-top:6px; }
  .empty code { font:12px ui-monospace,SFMono-Regular,Menlo,monospace; }
  #none { color:var(--muted); display:none; }
  details { border:1px solid var(--line); border-radius:8px; margin-bottom:12px; background:var(--card); }
  summary { cursor:pointer; padding:10px 14px; font-weight:600; font-size:13px; list-style:none; display:flex; align-items:center; gap:8px; }
  summary::-webkit-details-marker { display:none; }
  summary::before { content:"▸"; color:var(--muted); font-size:11px; transition:transform .12s; }
  details[open] > summary::before { transform:rotate(90deg); }
  summary small { color:var(--muted); font-weight:400; }
  ul { list-style:none; margin:0; padding:0; border-top:1px solid var(--line); background:var(--bg); border-radius:0 0 8px 8px; }
  li { display:flex; gap:12px; align-items:baseline; padding:8px 14px; }
  li + li { border-top:1px solid var(--line); }
  .name { flex:0 0 160px; overflow:hidden; text-overflow:ellipsis; white-space:nowrap; }
  a { color:var(--link); text-decoration:none; font:13px ui-monospace,SFMono-Regular,Menlo,monospace; }
  a:hover { text-decoration:underline; }
"##;

/// The search box is shown only by the script, so a browser without
/// JavaScript gets the list alone.
const INDEX_JS: &str = r##"  const q = document.getElementById("q"), none = document.getElementById("none");
  q.hidden = false;
  document.addEventListener("keydown", e => {
    if (e.key === "/" && !e.ctrlKey && !e.metaKey && !e.altKey && !/^(INPUT|TEXTAREA|SELECT)$/.test(document.activeElement.tagName)) {
      e.preventDefault();
      q.focus();
      q.select();
    }
  });
  const groups = [...document.querySelectorAll("details")];
  const saved = new Map(groups.map(g => [g, g.open]));
  q.addEventListener("input", () => {
    const t = q.value.trim().toLowerCase();
    let shown = 0;
    for (const g of groups) {
      const groupName = (g.querySelector("summary")?.firstChild?.textContent || "").trim().toLowerCase();
      const groupHit = Boolean(t) && groupName.includes(t);
      let any = false;
      for (const li of g.querySelectorAll("li")) {
        const hit = !t || groupHit || li.textContent.toLowerCase().includes(t);
        li.hidden = !hit;
        any = any || hit;
      }
      g.hidden = !any;
      g.open = t ? any : saved.get(g);
      if (any) shown++;
    }
    none.style.display = shown ? "none" : "block";
  });
  groups.forEach(g => g.addEventListener("toggle", () => { if (!q.value.trim()) saved.set(g, g.open); }));
"##;

/// The index is at `kiri.local` and, in the legacy mode, loopback names.
fn index_host(host: &str) -> bool {
    parse_host_name(host).is_some_and(|n| n == "kiri.local" || n == "localhost" || n.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback()))
}

/// The 404 page for an unknown host, including the index list styles when
/// running containers are shown so `.name` and the link stay separated.
fn not_found_page(host: &str, entries: &[IndexEntry], scheme: &str, show_running: bool) -> String {
    let running = if show_running {
        format!("<p>Running containers:</p>{}", index_html(entries, scheme))
    } else {
        String::new()
    };
    format!(
        "<!doctype html><meta charset=utf-8><title>Kiri</title><style>{INDEX_CSS}</style>\
         <h1>No running container for {}</h1>{running}",
        escape(host),
    )
}

/// The index page: the running containers under a title, with a search box.
fn index_page(entries: &[IndexEntry], scheme: &str) -> String {
    format!(
        "<!doctype html><meta charset=utf-8><title>Kiri · Running containers</title><style>{INDEX_CSS}</style>\
         <header><h1>Kiri <span class=\"sub\">Running containers</span></h1>\
         <input id=\"q\" type=\"search\" placeholder=\"Search by name…  ( / )\" hidden></header>{}\
         <p id=\"none\">No matching containers.</p><script>{INDEX_JS}</script>",
        index_html(entries, scheme),
    )
}

/// A running container a domain names, and what says which port is its
/// web port.
pub struct Target {
    pub ip: [u8; 4],
    pub id: String,
    /// `dev.kiri.http.port`: the owner said so.
    pub label: Option<u16>,
    /// Container ports published with `-p` or `-P`.
    pub published: Vec<u16>,
    /// Ports the image declares (EXPOSE) or `--expose` adds.
    pub exposed: Vec<u16>,
}

/// Ports web servers usually listen on, most likely first.
const WEB_PORTS: [u16; 14] = [80, 8080, 3000, 8000, 5000, 5173, 4200, 8888, 9000, 8081, 4000, 3001, 15672, 8443];
/// Ports that are surely not a web page: databases, queues, caches.
const NOT_WEB: [u16; 12] = [5432, 3306, 6379, 27017, 5672, 4369, 25672, 9042, 11211, 1433, 1521, 2181];

/// The ports that could be the web port, best first, and whether the first
/// is certain (the label, or the only port published): published ports
/// before ports only declared, and within each, common web ports first and
/// database and queue ports last.
fn candidates(t: &Target) -> (Vec<u16>, bool) {
    if let Some(p) = t.label {
        return (vec![p], true);
    }
    let rank = |p: &u16| WEB_PORTS.iter().position(|w| w == p).unwrap_or(if NOT_WEB.contains(p) { usize::MAX } else { WEB_PORTS.len() });
    let sorted = |v: &[u16]| {
        let mut v = v.to_vec();
        v.sort_unstable_by_key(|p| (rank(p), *p));
        v.dedup();
        v
    };
    let mut out = sorted(&t.published);
    let sure = out.len() == 1;
    out.extend(sorted(&t.exposed).into_iter().filter(|p| !t.published.contains(p)));
    (out, sure)
}

/// Of the candidates, the first the container listens on; with none
/// declared, the best port it listens on; else the first, or 80.
fn choose(cands: &[u16], listening: Option<&[u16]>) -> u16 {
    let Some(on) = listening.filter(|l| !l.is_empty()) else { return cands.first().copied().unwrap_or(80) };
    if let Some(p) = cands.iter().find(|p| on.contains(p)) {
        return *p;
    }
    if cands.is_empty() {
        let (best, _) = candidates(&Target { ip: [0; 4], id: String::new(), label: None, published: Vec::new(), exposed: on.to_vec() });
        return best[0];
    }
    cands[0]
}

/// The web port for a request: certain ones at once; otherwise asks the
/// container what it listens on, remembered for a few seconds since a page
/// opens many connections.
fn web_port(engine: &Engine, t: &Target) -> u16 {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static SEEN: Mutex<Option<HashMap<String, (Instant, u16)>>> = Mutex::new(None);
    let (cands, sure) = candidates(t);
    if sure || cands.len() == 1 && !t.exposed.is_empty() {
        return cands[0];
    }
    let fresh = |at: Instant| at.elapsed() < Duration::from_secs(10);
    if let Some(&(at, p)) = SEEN.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).get(&t.id) {
        if fresh(at) {
            return p;
        }
    }
    let on = engine.listening(&t.id).ok().map(|(reach, _)| reach);
    let port = choose(&cands, on.as_deref());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = seen.get_or_insert_with(HashMap::new);
    seen.retain(|_, (at, _)| fresh(*at));
    seen.insert(t.id.clone(), (Instant::now(), port));
    port
}

trait ReadWrite: Read + Write {}
impl<T: Read + Write> ReadWrite for T {}

/// One HTTPS connection: TLS with the browser, plain bytes to the container,
/// pumped in one poll loop (a TLS session cannot be split across threads).
fn serve_tls(tcp: TcpStream, engine: &Engine, config: Arc<rustls::ServerConfig>) -> io::Result<()> {
    if !tcp.peer_addr()?.ip().is_loopback() {
        return Ok(());
    }
    tcp.set_nodelay(true)?;
    serve_tls_stream(DomainStream::new(File::from(OwnedFd::from(tcp)), None), engine, config, false)
}

fn serve_tls_stream(client: DomainStream, engine: &Engine, config: Arc<rustls::ServerConfig>, isolated: bool) -> io::Result<()> {
    let conn = rustls::ServerConnection::new(config).map_err(|e| io::Error::other(e.to_string()))?;
    let mut tls = rustls::StreamOwned::new(conn, client);
    let Some((head, guest)) = route(&mut tls, engine, "https", isolated)? else {
        tls.conn.send_close_notify();
        let _ = tls.flush();
        return Ok(());
    };
    tls.sock.deadline = None;
    let mut container = DomainStream::new(guest.file()?, None);
    container.write_all(&head)?;
    let (conn, sock) = (&mut tls.conn, &mut tls.sock);
    let mut buf = vec![0u8; 64 * 1024];
    let mut client_open = true;
    loop {
        // Decrypted bytes rustls already holds go first: the socket will not
        // signal them again.
        while client_open {
            match conn.reader().read(&mut buf) {
                Ok(0) => {
                    client_open = false;
                    // SAFETY: half-closing a socket we own.
                    unsafe { libc::shutdown(container.as_raw_fd(), libc::SHUT_WR) };
                }
                Ok(n) => container.write_all(&buf[..n])?,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => {
                    // Closed without TLS's close_notify: the same, for the container.
                    client_open = false;
                    // SAFETY: half-closing a socket we own.
                    unsafe { libc::shutdown(container.as_raw_fd(), libc::SHUT_WR) };
                }
            }
        }
        while conn.wants_write() {
            conn.write_tls(sock)?;
        }
        let mut fds = [
            libc::pollfd { fd: if client_open { sock.as_raw_fd() } else { -1 }, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: container.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        ];
        // SAFETY: two valid pollfds, owned for the call.
        if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
            let e = io::Error::last_os_error();
            if e.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(e);
        }
        let ready = |f: &libc::pollfd| f.revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0;
        if client_open && ready(&fds[0]) {
            match conn.read_tls(sock) {
                Ok(0) | Err(_) => {
                    client_open = false;
                    // SAFETY: half-closing a socket we own.
                    unsafe { libc::shutdown(container.as_raw_fd(), libc::SHUT_WR) };
                }
                Ok(_) => {
                    if conn.process_new_packets().is_err() {
                        let _ = conn.write_tls(sock);
                        break;
                    }
                }
            }
        }
        if ready(&fds[1]) {
            match container.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => conn.writer().write_all(&buf[..n])?,
            }
        }
    }
    conn.send_close_notify();
    while conn.wants_write() {
        if conn.write_tls(sock).is_err() {
            break;
        }
    }
    drop(guest);
    Ok(())
}

fn respond(client: &mut impl Write, status: u16, reason: &str, body: &str) -> io::Result<()> {
    write!(
        client,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// Parses a request `Host` header (`[::1]:80`, `127.0.0.1:80`,
/// `web.kiri.local:8080`, `web.kiri.local.`), rejecting malformed or zero
/// ports, non-IPv6 bracketed hosts, and multiple trailing dots.
pub(super) fn parse_host_name(host: &str) -> Option<String> {
    let host = host.trim();
    if host.is_empty() {
        return None;
    }
    let valid_port = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) && p.parse::<u16>().is_ok_and(|n| n != 0);
    if let Some(v6) = host.strip_prefix('[') {
        let addr = match v6.split_once(']') {
            Some((addr, "")) => addr,
            Some((addr, rest)) if rest.strip_prefix(':').is_some_and(valid_port) => addr,
            _ => return None,
        };
        addr.parse::<std::net::Ipv6Addr>().ok()?;
        return Some(addr.to_ascii_lowercase());
    }
    let name = match host.rsplit_once(':') {
        Some((name, port)) if !name.contains(':') && valid_port(port) => name,
        Some(_) => return None,
        None => host,
    };
    let name = name.strip_suffix('.').unwrap_or(name);
    if name.is_empty() || name.ends_with('.') {
        return None;
    }
    Some(name.to_ascii_lowercase())
}

fn isolated_host(host: &str) -> bool {
    parse_host_name(host).is_some_and(|n| n == "kiri.local" || n.ends_with(".kiri.local"))
}

/// Whether a request's Host is a name for this machine itself: `localhost`,
/// anything under `.localhost` (which always resolves to loopback), a
/// `.kiri.local` name, or a loopback address. Another site's domain is not,
/// even when its DNS answers with 127.0.0.1.
fn local_host(host: &str) -> bool {
    let Some(name) = parse_host_name(host) else { return false };
    name == "localhost" || name.ends_with(".localhost") || name.ends_with(".kiri.local") || name.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::{index_host, index_html, index_page, IndexEntry, candidates, choose, default_ports, Kind, Target};

    #[test]
    fn domain_request_has_an_absolute_deadline() {
        use std::io::{Read, Write};
        use std::os::fd::OwnedFd;
        use std::os::unix::net::UnixStream;
        use std::time::{Duration, Instant};
        let (client, mut agent) = UnixStream::pair().unwrap();
        agent.write_all(b"x").unwrap();
        let mut client = super::DomainStream::new(std::fs::File::from(OwnedFd::from(client)), Some(Instant::now() + Duration::from_millis(20)));
        let mut buf = [0; 2];
        assert_eq!(client.read(&mut buf).unwrap(), 1);
        assert_eq!(client.read(&mut buf).unwrap_err().kind(), std::io::ErrorKind::TimedOut);
    }

    #[test]
    fn isolated_domain_sessions_are_bounded() {
        let permits: Vec<_> = (0..kiri_proto::MAX_DOMAIN_SESSIONS).map(|_| super::DomainPermit::take().unwrap()).collect();
        assert!(super::DomainPermit::take().is_none());
        drop(permits);
        assert!(super::DomainPermit::take().is_some());
    }

    /// Back to the start: Kiri's routers return to 80 and 443 (or the
    /// environment's ports); a test copy's stop, unless the environment
    /// gives it ports, so it never takes 80 and 443 from Kiri.
    #[test]
    fn reset_puts_back_the_ports_a_start_would_use() {
        let none = |_: Kind| None;
        let env = |k: Kind| Some(if k == Kind::Http { 8080 } else { 8443 });
        let http_only = |k: Kind| (k == Kind::Http).then_some(8080);
        assert_eq!(default_ports(false, none), Some((80, 443)));
        assert_eq!(default_ports(false, env), Some((8080, 8443)));
        assert_eq!(default_ports(true, none), None, "a test copy starts no routers");
        assert_eq!(default_ports(true, env), Some((8080, 8443)));
        assert_eq!(default_ports(true, http_only), Some((8080, 443)), "as the daemon starts it");
        assert_eq!(default_ports(true, |k: Kind| (k == Kind::Https).then_some(8443)), None, "KIRI_HTTPS_PORT alone starts none");
    }

    /// The "no such container" page lists the running containers for this
    /// machine's own names only: a rebinding page's Host is its own domain.
    #[test]
    fn only_this_machines_names_get_the_container_list() {
        for local in ["localhost", "localhost:80", "localhost:65535", "nope.kiri.localhost", "NOPE.Kiri.Localhost:8080", "web.shop.kiri.local", "api.kiri.local:18780", "127.0.0.1", "127.0.0.1:80", "[::1]", "[::1]:1", "[::1]:443", "[::1]:65535", "anything.localhost."] {
            assert!(super::local_host(local), "{local}");
        }
        for foreign in [
            "",
            "rebind.example.com",
            "rebind.example.com:80",
            "kiri.localhost.example.com",
            "localhost.example.com",
            "192.168.1.10",
            "10.0.0.1:80",
            "[2001:db8::1]:80",
            "notlocalhost",
            "kiri.local.evil.io",
            "[::1]rebind.example.com",
            "[::1]:notaport",
            "[::1",
            "[::1]:0",
            "[::1]:65536",
            "[::1]:+80",
            "[::1]:",
            "localhost:0",
            "localhost:65536",
            "localhost:+80",
            "localhost:",
            "localhost:abc",
        ] {
            assert!(!super::local_host(foreign), "{foreign}");
        }
    }

    fn t(label: Option<u16>, published: &[u16], exposed: &[u16]) -> Target {
        Target { ip: [0; 4], id: String::new(), label, published: published.to_vec(), exposed: exposed.to_vec() }
    }

    #[test]
    fn isolated_hosts_do_not_claim_localhost() {
        for host in ["kiri.local", "kiri.local:80", "Web.Shop.kiri.local."] {
            assert!(super::isolated_host(host), "{host}");
        }
        for host in ["localhost", "127.0.0.1", "[::1]", "web.kiri.localhost", "kiri.local.example.com"] {
            assert!(!super::isolated_host(host), "{host}");
        }
    }

    #[test]
    fn isolated_ports_leave_the_guest_nat_pool_free() {
        assert!(super::validate_vm_ports(80, 443).is_ok());
        assert!(super::validate_vm_ports(61000, 443).is_err());
    }

    #[test]
    fn vm_route_requires_the_gateway_source() {
        assert!(super::vm_route_matches([127, 0, 0, 1], [127, 0, 0, 1]));
        assert!(!super::vm_route_matches([127, 0, 0, 1], [192, 0, 2, 1]));
    }

    #[test]
    fn the_port_published_wins_over_the_ones_declared() {
        // `-p 8080:3000` on an image that declares 80.
        assert_eq!(candidates(&t(None, &[3000], &[80, 3000])), (vec![3000, 80], true));
        assert_eq!(candidates(&t(Some(9000), &[3000], &[80])), (vec![9000], true));
    }

    #[test]
    fn several_ports_put_web_ports_first_and_databases_last() {
        // rabbitmq:management with -P.
        let (c, sure) = candidates(&t(None, &[4369, 5671, 5672, 15671, 15672, 15691, 15692, 25672], &[]));
        assert!(!sure);
        assert_eq!(c[0], 15672);
        assert_eq!(&c[c.len() - 3..], &[4369, 5672, 25672]);
        // Declared 443 and 80: 80, not the lower-sorted one.
        assert_eq!(candidates(&t(None, &[], &[443, 80])).0[0], 80);
    }

    #[test]
    fn what_it_listens_on_decides_among_candidates() {
        assert_eq!(choose(&[80, 8080], Some(&[8080])), 8080);
        assert_eq!(choose(&[80, 8080], None), 80);
        // Nothing declared or published: the best port it listens on.
        assert_eq!(choose(&[], Some(&[5432, 8000])), 8000);
        assert_eq!(choose(&[], None), 80);
        // Listening elsewhere only: keep the first candidate.
        assert_eq!(choose(&[3000], Some(&[9229])), 3000);
    }

    #[test]
    fn parse_host_name_trims_trailing_dot_and_rejects_bad_ports() {
        assert_eq!(super::parse_host_name("web.kiri.local."), Some("web.kiri.local".into()));
        assert_eq!(super::parse_host_name("WEB.KIRI.LOCAL:8080"), Some("web.kiri.local".into()));
        assert_eq!(super::parse_host_name("[::1]:8080"), Some("::1".into()));
        for bad in ["", "web.kiri.local:0", "web.kiri.local:65536", "web.kiri.local:abc", "web.kiri.local:", "web.kiri.local:+80", "a:b:80", "[web.kiri.local]:80", "[localhost]", "web.kiri.local.."] {
            assert_eq!(super::parse_host_name(bad), None, "{bad}");
        }
    }

    #[test]
    fn offline_set_and_reset_update_saved_ports_and_validate() {
        let dir = std::env::temp_dir().join(format!("kiri-domains-offline-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("domains.json");
        let no_env = |_: Kind| None;

        let r1 = super::set_ports_offline_at(&path, Some(8080), None, no_env).unwrap();
        assert_eq!(r1["http"]["port"], 8080);
        assert_eq!(r1["https"]["port"], 443);
        assert_eq!(r1["http"]["running"], false);

        let r2 = super::set_ports_offline_at(&path, None, Some(8443), no_env).unwrap();
        assert_eq!(r2["http"]["port"], 8080);
        assert_eq!(r2["https"]["port"], 8443);

        assert_eq!(
            super::set_ports_offline_at(&path, Some(8443), None, no_env).unwrap_err(),
            "HTTP and HTTPS need different ports"
        );
        assert!(
            super::set_ports_offline_at(&path, Some(9000), None, |k| (k == Kind::Http).then_some(18080))
                .unwrap_err()
                .contains("KIRI_HTTP_PORT sets this port to 18080")
        );

        let reset = super::reset_offline_at(&path, no_env).unwrap();
        assert!(!path.exists());
        assert_eq!(reset["http"]["port"], 80);
        assert_eq!(reset["https"]["port"], 443);
        super::save_mode_at(&path, "isolated", no_env).unwrap();
        super::save_ports(&path, 8080, 8443).unwrap();
        assert_eq!(super::configured_mode_at(&path), "isolated");
        super::reset_ports_at(&path).unwrap();
        assert_eq!(super::configured_mode_at(&path), "isolated");
        assert!(super::saved_port_at(&path, Kind::Http).is_none());
        super::save_mode_at(&path, "legacy", no_env).unwrap();
        assert_eq!(super::configured_mode_at(&path), "legacy");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn ie(domain: &str, name: &str, project: Option<&str>) -> IndexEntry {
        IndexEntry {
            domain: domain.into(),
            name: name.into(),
            project: project.map(Into::into),
            service: project.map(|_| name.into()),
        }
    }

    #[test]
    fn index_html_with_nothing_says_so() {
        let html = index_html(&[], "http");
        assert!(html.contains("class=\"empty\"") && html.contains("No running containers."), "{html}");
    }

    #[test]
    fn index_html_groups_compose_and_standalone() {
        let html = index_html(
            &[
                ie("web.shop.kiri.local", "web", Some("shop")),
                ie("db.shop.kiri.local", "db", Some("shop")),
                ie("redis.kiri.local", "redis", None),
            ],
            "http",
        );
        assert_eq!(html.matches("<details open>").count(), 2);
        assert!(html.contains("<summary>shop <small>compose · 2</small></summary>"), "{html}");
        assert!(html.contains("<summary>Standalone <small>1</small></summary>"), "{html}");
        let (group, rest) = html.split_once("</details>").unwrap();
        assert!(group.contains("web.shop.kiri.local") && group.contains("db.shop.kiri.local") && !group.contains("redis"));
        assert!(rest.contains("<span class=\"name\">redis</span><a href=\"http://redis.kiri.local\">redis.kiri.local</a>"), "{rest}");
    }

    #[test]
    fn index_html_without_standalone_has_no_standalone_group() {
        assert!(!index_html(&[ie("web.shop.kiri.local", "web", Some("shop"))], "http").contains("Standalone"));
    }

    #[test]
    fn index_html_escapes_names() {
        let html = index_html(&[ie("x.kiri.local", "<script>", None), ie("y.kiri.local", "a", Some("<i>"))], "https");
        assert!(!html.contains("<script>") && !html.contains("<i>"), "{html}");
    }

    #[test]
    fn index_is_for_this_machine_by_address() {
        for yes in ["kiri.local", "localhost", "LOCALHOST:8080", "127.0.0.1", "[::1]:80"] {
            assert!(index_host(yes), "{yes}");
        }
        for no in ["", "web.kiri.local", "foo.localhost", "rebind.example.com", "192.168.1.10", "localhost:0"] {
            assert!(!index_host(no), "{no}");
        }
    }

    #[test]
    fn index_page_is_not_a_not_found_page() {
        let html = index_page(&[ie("a.kiri.local", "a", None)], "http");
        assert!(html.contains("<title>Kiri · Running containers</title>") && html.contains("<h1>Kiri ") && html.contains("a.kiri.local"));
        assert!(html.contains("id=\"q\"") && html.contains("hidden>") && html.contains("e.key === \"/\""));
        assert!(!html.contains("No running container"));
    }

    #[test]
    fn not_found_page_includes_list_styles_and_respects_rebind_guard() {
        let entries = [ie("web.shop.kiri.local", "web", Some("shop"))];
        let local = super::not_found_page("missing.kiri.local", &entries, "http", true);
        assert!(local.contains("<style>") && local.contains("li { display:flex; gap:12px;") && local.contains(".name {"));
        assert!(local.contains("No running container for missing.kiri.local"));
        assert!(local.contains("web.shop.kiri.local"));

        let external = super::not_found_page("rebind.example.com", &entries, "http", false);
        assert!(external.contains("No running container for rebind.example.com"));
        assert!(!external.contains("web.shop.kiri.local"));
    }

    #[test]
    fn index_js_matches_compose_project_summary_for_custom_domain_services() {
        assert!(super::INDEX_JS.contains("g.querySelector(\"summary\")?.firstChild?.textContent"));
        assert!(super::INDEX_JS.contains("groupHit || li.textContent.toLowerCase().includes(t)"));
    }
}
