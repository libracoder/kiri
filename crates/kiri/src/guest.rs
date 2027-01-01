//! A running Kiri guest: the VM plus the agent connection, with boot timings.

// Parts of this serve only the Mac (the window, boot timings).
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use kiri_proto::{HEADER, LayerBegin, Msg, Stream};
use kiri_vmm::{Config, Event, Vm};

pub mod disk;

/// The virtiofs tag the guest mounts the Mac's folders under: `/mnt/mac`.
pub const MAC_TAG: &str = "kiri-mac";

use std::sync::atomic::{AtomicBool, Ordering};

static BOOT_SHARES_RECORDED: AtomicBool = AtomicBool::new(false);
static BOOT_SHARED_OPT: AtomicBool = AtomicBool::new(false);
static BOOT_SHARED_USR_LOCAL: AtomicBool = AtomicBool::new(false);

/// The Mac's folders the guest is given: the ones a bind mount may name.
///
/// `/tmp` and `/var/folders` are not listed because they are links into
/// `/private`, which the daemon resolves a bind source to before the guest
/// sees it; `/opt` and `/usr/local` are included when present on the Mac
/// (`/usr/local` under the single-component name `usr-local` so `/usr` itself
/// is never shared); `/` is never listed because sharing it would put the
/// whole disk behind `/mnt/mac`, where any container that reaches the share
/// (a bind of `/mnt/mac`, or `--cap-add SYS_ADMIN` and `mount -t virtiofs
/// kiri-mac`) would have it.
pub fn mac_share_dirs() -> Vec<kiri_vmm::ShareDir> {
    let dirs = mac_share_dirs_for(|p| p.is_dir());
    BOOT_SHARED_OPT.store(dirs.iter().any(|d| d.name == "opt"), Ordering::Relaxed);
    BOOT_SHARED_USR_LOCAL.store(dirs.iter().any(|d| d.name == "usr-local"), Ordering::Relaxed);
    BOOT_SHARES_RECORDED.store(true, Ordering::Relaxed);
    dirs
}

/// Returns the optional Mac share root (`/opt` or `/usr/local`) if the VM has
/// already booted without it (for example, the folder was created after Kiri
/// started) so callers can ask the user to restart Kiri.
pub fn mac_optional_share_missing_at_boot(host_real: &str) -> Option<&'static str> {
    mac_optional_share_missing(
        host_real,
        BOOT_SHARES_RECORDED.load(Ordering::Relaxed),
        BOOT_SHARED_OPT.load(Ordering::Relaxed),
        BOOT_SHARED_USR_LOCAL.load(Ordering::Relaxed),
    )
}

fn mac_optional_share_missing(host_real: &str, recorded: bool, opt: bool, usr_local: bool) -> Option<&'static str> {
    if !recorded {
        return None;
    }
    if !opt && (host_real == "/opt" || host_real.starts_with("/opt/")) {
        return Some("/opt");
    }
    if !usr_local && (host_real == "/usr/local" || host_real.starts_with("/usr/local/")) {
        return Some("/usr/local");
    }
    None
}

fn mac_share_dirs_for(exists: impl Fn(&std::path::Path) -> bool) -> Vec<kiri_vmm::ShareDir> {
    let mut out: Vec<kiri_vmm::ShareDir> = ["Users", "Volumes", "private"]
        .iter()
        .map(|name| kiri_vmm::ShareDir { name: (*name).to_owned(), dir: PathBuf::from("/").join(name), read_only: false })
        .collect();
    for (name, dir) in [("opt", "/opt"), ("usr-local", "/usr/local")] {
        let p = std::path::Path::new(dir);
        if exists(p) {
            out.push(kiri_vmm::ShareDir { name: name.to_owned(), dir: p.to_path_buf(), read_only: false });
        }
    }
    out
}

/// Translates a resolved Mac host path (already under `MAC_SHARES`) into the
/// path the guest sees under `/mnt/mac`.
pub fn mac_guest_path(host_real: &str) -> String {
    if let Some(rest) = host_real.strip_prefix("/usr/local")
        && (rest.is_empty() || rest.starts_with('/'))
    {
        return format!("/mnt/mac/usr-local{rest}");
    }
    format!("/mnt/mac{host_real}")
}

/// Translates a guest `/mnt/mac/...` bind source back to the Mac's host path
/// (the inverse of [`mac_guest_path`]).
pub fn mac_host_path(guest_path: &str) -> Option<String> {
    let rest = guest_path.strip_prefix("/mnt/mac").filter(|p| p.starts_with('/'))?;
    if let Some(tail) = rest.strip_prefix("/usr-local")
        && (tail.is_empty() || tail.starts_with('/'))
    {
        return Some(format!("/usr/local{tail}"));
    }
    Some(rest.to_owned())
}

/// The share the guest is given: the Mac's folders under [`MAC_TAG`].
pub fn mac_share() -> kiri_vmm::Share {
    kiri_vmm::Share { tag: MAC_TAG.to_owned(), dirs: mac_share_dirs() }
}

/// How long each boot stage took, measured from the host.
#[derive(Debug, Clone, Copy)]
pub struct BootTimings {
    /// Virtualization.framework configure + start.
    pub vm_started: Duration,
    /// Host-side time until the guest agent's Hello arrived.
    pub agent_ready: Duration,
    /// Guest-side: kernel start to PID 1.
    pub kernel: Duration,
    /// Guest-side: PID 1 start to agent ready.
    pub init: Duration,
}

#[derive(Debug, Clone, Copy)]
pub struct Latency {
    pub p50: Duration,
    pub p99: Duration,
}

#[derive(Debug, Default)]
pub struct BootOptions {
    /// Send the guest console to stdout.
    pub console: bool,
    /// Keep a bounded, redacted guest console in this file.
    pub console_log: Option<PathBuf>,
    /// Attach the persistent data disk (layers and containers). Without it
    /// the guest keeps them in memory, which is fine for a quick boot test.
    pub data_disk: bool,
    /// The VM's memory ceiling; 1 GiB if not set. The daemon sets a larger
    /// one and keeps the guest inside it with the balloon.
    pub memory_mib: Option<u64>,
    /// The VM's CPUs; 2 if not set.
    pub cpus: Option<usize>,
    /// The VM's persistent data disk size in GiB (`vm.json`'s `disk_gb`);
    /// `KIRI_DISK_GB` overrides this when set.
    pub disk_gb: Option<u64>,
    /// Whether to attach `VZNATNetworkDeviceAttachment` (`InternetSharing`) on
    /// macOS (`None` reads `KIRI_SHARED_NAT` / `vm.json`'s `shared_nat`).
    pub shared_nat: Option<bool>,
    /// Whether the macOS VM's network card goes behind Kiri's userspace NAT
    /// instead, without InternetSharing (`None` reads `KIRI_USERSPACE_NAT` /
    /// `vm.json`'s `userspace_nat`) (#1467).
    pub userspace_nat: Option<bool>,
    /// The swap file the guest keeps on the data disk, in MiB; 0 removes
    /// it, and `None` leaves it as it is.
    pub swap_mib: Option<u64>,
    /// Enable nested virtualization (`/dev/kvm` in the guest) on Apple Silicon
    /// M3+ / macOS 15+ (`None` defaults to `false`; callers resolve
    /// `KIRI_NESTED_VIRTUALIZATION` / `vm.json` before constructing `BootOptions`).
    pub nested_virtualization: Option<bool>,
    /// Optional macOS VMM backend chosen by the caller (`"hvf"` or `"vz"`).
    /// When `None` (`kiri boot`, `kiri bench`, `kiri run`), `Guest::boot` loads
    /// `"vmm"` from `vm.json`; the daemon passes its locked-in choice so a
    /// concurrent `kiri vm set --vmm` mid-boot cannot flip the backend.
    pub vmm: Option<&'static str>,
    /// Whether the macOS Hypervisor.framework VM asks macOS to run its vCPU and
    /// device I/O threads on the performance cores (`None` reads
    /// `KIRI_FAST_CORES` / `vm.json`'s `fast_cores`, default `true`) (#1609).
    pub fast_cores: Option<bool>,
    /// Explicit host directories to share with a sandbox microVM under
    /// [`MAC_TAG`] (`/mnt/mac/<name>`), with hypervisor-enforced read-only flags.
    pub share_dirs: Vec<kiri_vmm::ShareDir>,
    /// Boot as an isolated `kiri box` sandbox: on macOS, a dedicated microVM
    /// with no NIC; on Linux (including shared cloud VMs and WSL 2), an isolated
    /// `kiri-init --box` agent in a private empty netns + per-box cgroup + data dir.
    pub sandbox: bool,
    /// Per-box isolated `KIRI_AGENT_DATA` directory on Linux when `sandbox` is true.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub sandbox_data_dir: Option<PathBuf>,
    /// Box ID passed to `kiri-init --box <id>` on Linux so each box gets a
    /// non-reusable per-box cgroup (`/sys/fs/cgroup/kiri-boxes/box-<id>`).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub sandbox_id: Option<String>,
    /// Optional flattened read-only EROFS base image `(64-hex key, host path)`
    /// attached at `/dev/vda` (`disk_read_only = true`) for `kiri box` microVMs.
    pub base_erofs: Option<(String, PathBuf)>,
}

fn console_output(opts: &BootOptions) -> io::Result<Option<OwnedFd>> {
    if let Some(path) = &opts.console_log {
        // The log is for diagnosis: a log that can't be written (a full disk,
        // a file made read-only) must not stop the VM booting.
        match crate::diag::console::capture(path) {
            Ok(fd) => Ok(Some(fd)),
            Err(e) => {
                crate::diag::warn!("guest console is not being saved", file = path.display(), error = e);
                Ok(None)
            }
        }
    } else if opts.console {
        io::stdout().as_fd().try_clone_to_owned().map(Some)
    } else {
        Ok(None)
    }
}

/// Network settings for one standalone `Guest::run` container.
#[derive(Debug, Default)]
pub struct NetConfig<'a> {
    pub bridge: &'a str,
    pub ip: [u8; 4],
    pub prefix: u8,
    pub gateway: [u8; 4],
    pub extra_hosts: &'a [String],
}

/// One container run, as the host asks for it.
#[derive(Debug)]
pub struct RunRequest<'a> {
    pub id: &'a str,
    /// Layer digests from the top layer down to the base.
    pub layers: &'a [String],
    pub argv: &'a [String],
    pub env: &'a [String],
    pub cwd: &'a str,
    pub user: &'a str,
    pub hostname: &'a str,
    pub flags: u32,
    pub net: NetConfig<'a>,
}

#[derive(Debug, Clone, Copy)]
pub struct RunResult {
    pub code: i32,
    /// Host-side: request sent until the exit arrived.
    pub total: Duration,
    /// Guest-side: request received until the process was cloned.
    pub guest_setup: Duration,
    /// Guest-side: clone until the exit was reaped.
    pub guest_run: Duration,
}

/// Owned snapshot of the guest agent's startup `Hello` frame.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GuestHello {
    pub protocol: u16,
    pub init_start_ns: u64,
    pub ready_ns: u64,
    pub mem_total_kib: u64,
    pub mem_available_kib: u64,
    pub store_id: String,
}

#[derive(Debug)]
pub struct Guest {
    vm: Vm,
    conn: File,
    /// Reused for every frame, so steady-state traffic does not allocate.
    frame: Vec<u8>,
    out: Vec<u8>,
    rtts: Vec<Duration>,
    seq: u64,
    pub hello: GuestHello,
    pub timings: BootTimings,
}

impl Guest {
    pub fn boot(opts: &BootOptions) -> io::Result<Guest> {
        // The Intel build opened on Apple Silicon runs under Rosetta, where
        // Virtualization.framework cannot boot its x86-64 guest.
        #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
        if translated() {
            return Err(io::Error::other("this is Kiri for Intel Macs, and this Mac has Apple silicon: install Kiri for Apple silicon from runkiri.com"));
        }
        #[cfg(target_os = "macos")]
        {
            let vmm_pref = opts.vmm.or_else(crate::daemon::engine::vm_vmm_config);
            let nested = opts.nested_virtualization.unwrap_or(false)
                && kiri_vmm::nested_virtualization_supported_for(vmm_pref);
            kiri_vmm::set_vmm_state(vmm_pref, nested);
        }
        #[cfg(target_os = "macos")]
        {
            if !Vm::is_supported() {
                return Err(io::Error::other("this Mac does not support virtualization"));
            }
            let cfg = Self::vm_config(opts)?;
            return Self::start(cfg);
        }
        #[cfg(target_os = "linux")]
        {
            if opts.sandbox {
                let mode = linux_box_backend_mode(std::env::var("KIRI_BOX_BACKEND").ok().as_deref())?;
                let guest_dir = linux_kvm_guest_dir();
                let use_kvm = select_linux_box_kvm(mode, Vm::kvm_supported(), guest_dir.is_some())?;
                if use_kvm {
                    let cfg = Self::linux_kvm_config(opts, guest_dir)?;
                    match Self::start(cfg) {
                        Ok(guest) => return Ok(guest),
                        Err(kvm_err) if mode == LinuxBoxBackendMode::Auto && Vm::is_supported() => {
                            eprintln!(
                                "kiri box: KVM microVM boot failed ({kvm_err}); falling back to Linux namespace isolation"
                            );
                        }
                        Err(kvm_err) => return Err(kvm_err),
                    }
                }
            }
            let cfg = Self::linux_process_config(opts)?;
            Self::start(cfg)
        }
    }

    /// True when this guest runs inside an isolated microVM (macOS VZ/HVF or
    /// Linux KVM) rather than as a host-kernel `kiri-init` process.
    pub fn uses_microvm(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            true
        }
        #[cfg(target_os = "linux")]
        {
            self.vm.is_kvm()
        }
    }

    #[cfg(target_os = "linux")]
    fn linux_kvm_config(opts: &BootOptions, guest_dir: Option<PathBuf>) -> io::Result<Config> {
        let dir = guest_dir.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "KIRI_BOX_BACKEND=kvm requires guest kernel ({BOX_KERNEL} or {KERNEL}) and initramfs ({BOX_INITRD} or initramfs.cpio); set KIRI_GUEST_DIR"
                ),
            )
        })?;
        let share = (!opts.share_dirs.is_empty()).then(|| kiri_vmm::Share {
            tag: MAC_TAG.to_owned(),
            dirs: opts.share_dirs.clone(),
        });
        let (kernel, initrd) = resolve_guest_assets(&dir, true);
        let (disk, disk_read_only) = match &opts.base_erofs {
            Some((_, p)) => (Some(p.clone()), true),
            None => (None, false),
        };
        Ok(Config {
            cpus: opts.cpus.unwrap_or(2),
            memory_mib: opts.memory_mib.unwrap_or(1024),
            kernel,
            initrd,
            initrd_fd: None,
            kubelet_root: None,
            cmdline: Self::kernel_cmdline_for(opts, cfg!(target_arch = "x86_64"), true),
            console: console_output(opts)?,
            agent_port: kiri_proto::HOST_PORT,
            disk,
            disk_read_only,
            share,
            rosetta_tag: None,
            nat_mac: None,
            nat_userspace: false,
            host_loopback: false,
            router_port: None,
            dns_resolver: None,
            nested_virtualization: false,
        })
    }

    #[cfg(target_os = "linux")]
    fn linux_process_config(opts: &BootOptions) -> io::Result<Config> {
        if !Vm::is_supported() {
            return Err(io::Error::other(if opts.sandbox {
                "on Linux without /dev/kvm + guest kernel, `kiri box` falls back to namespace/cgroup isolation and needs root: grant /dev/kvm access or run with `sudo kiri box ...`"
            } else {
                "on Linux, Kiri runs containers on this machine's kernel and needs root: sudo kiri daemon"
            }));
        }
        if opts.sandbox
            && let Some(ref agent_data) = opts.sandbox_data_dir
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::create_dir_all(agent_data)?;
            std::fs::set_permissions(agent_data, std::fs::Permissions::from_mode(0o700))?;
        }
        Ok(Config {
            cpus: 0,
            memory_mib: 0,
            kernel: PathBuf::new(),
            initrd: agent_binary(),
            initrd_fd: pinned_agent_fd().ok(),
            kubelet_root: crate::node::kubelet_root().map(PathBuf::from),
            // On a node, kiri-init's only view of node mode (design D, N5).
            // In sandbox mode, pass `--box` exclusively so kiri-init isolates
            // its netns, cgroup, and data directory without touching host state.
            cmdline: if opts.sandbox {
                let id = opts.sandbox_id.as_deref().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "sandbox_id is required for Linux sandbox boot")
                })?;
                format!("--box {id}")
            } else {
                let mut parts = Vec::new();
                if let Some(p) = crate::daemon::mirror::port() {
                    parts.push(format!("kiri.mirror_port={p}"));
                }
                if crate::node::node_mode() {
                    parts.push("--node".into());
                }
                parts.join(" ")
            },
            console: console_output(opts)?,
            agent_port: kiri_proto::HOST_PORT,
            disk: if opts.sandbox {
                opts.sandbox_data_dir.clone()
            } else if opts.data_disk {
                linux_agent_data()?
            } else {
                None
            },
            disk_read_only: false,
            share: None,
            rosetta_tag: None,
            nat_mac: None,
            nat_userspace: false,
            host_loopback: false,
            router_port: None,
            dns_resolver: None,
            nested_virtualization: false,
        })
    }

    /// The guest kernel's command line.
    #[cfg(target_os = "macos")]
    fn kernel_cmdline(opts: &BootOptions) -> String {
        Self::kernel_cmdline_for(opts, cfg!(target_arch = "x86_64"), false)
    }

    fn kernel_cmdline_for(opts: &BootOptions, x86_64: bool, kvm_mmio: bool) -> String {
        // swiotlb=noforce: the VM's virtio devices address all of memory, so
        // the kernel's 64 MB bounce buffer would sit there unused.
        let mut cmdline = String::from("console=hvc0 rdinit=/init panic=-1 rcupdate.rcu_expedited=1 swiotlb=noforce");
        // tsc=reliable: Linux skips its clocksource watchdog for the TSC
        // under hypervisors it knows (VMware, Hyper-V), but not under Apple's.
        // On a busy Intel Mac a stalled vCPU then looks like TSC drift, and the
        // guest switches to the emulated HPET and stays there, with a VM exit on
        // every clock read. The Mac's TSC is invariant (constant_tsc, nonstop_tsc).
        if x86_64 {
            cmdline.push_str(" tsc=reliable");
            // Native Linux x86_64 KVM exposes devices purely via virtio-mmio
            // (no PCI bus and, when serial console is off, no 8250 UARTs).
            // Skip PCI/ISA probing to avoid unnecessary I/O-port VM exits.
            if kvm_mmio {
                cmdline.push_str(" pci=off");
                if !opts.console && opts.console_log.is_none() {
                    cmdline.push_str(" 8250.nr_uarts=0");
                }
            }
        }
        if !opts.console && opts.console_log.is_none() {
            cmdline.push_str(" quiet loglevel=0");
        } else if !opts.console {
            // Keep warnings and oopses even in release builds.
            cmdline.push_str(" quiet loglevel=4");
        }
        // How much swap the agent keeps on the data disk (#326).
        if let Some(mib) = opts.swap_mib.filter(|_| opts.data_disk) {
            cmdline.push_str(&format!(" kiri.swap={mib}"));
        }
        if opts.sandbox {
            cmdline.push_str(" kiri.box dummy.numdummies=0");
            if opts.share_dirs.is_empty() {
                cmdline.push_str(" kiri.nomac");
            }
            if let Some((ref hex, _)) = opts.base_erofs {
                cmdline.push_str(&format!(" kiri.erofs={hex}"));
            }
        }
        cmdline
    }

    /// The VM: kernel, initramfs, data disk, NAT, the Mac's files, Rosetta.
    #[cfg(target_os = "macos")]
    fn vm_config(opts: &BootOptions) -> io::Result<Config> {
        let dir = guest_dir(opts.sandbox);
        let cmdline = Self::kernel_cmdline(opts);
        let (shared_nat, userspace_nat) = if opts.sandbox {
            (false, false)
        } else {
            crate::daemon::engine::effective_nat_modes(
                opts.shared_nat.unwrap_or_else(crate::daemon::engine::shared_nat),
                opts.userspace_nat.unwrap_or_else(crate::daemon::engine::userspace_nat),
                kiri_vmm::hvf_active(),
            )
        };
        let nested_virtualization = !opts.sandbox && opts.nested_virtualization.unwrap_or(false);
        let share = if opts.sandbox {
            (!opts.share_dirs.is_empty()).then(|| kiri_vmm::Share {
                tag: MAC_TAG.to_owned(),
                dirs: opts.share_dirs.clone(),
            })
        } else {
            opts.data_disk.then(mac_share)
        };
        let (kernel, initrd) = resolve_guest_assets(&dir, opts.sandbox);
        let (disk, disk_read_only) = if opts.sandbox {
            match &opts.base_erofs {
                Some((_, p)) => (Some(p.clone()), true),
                None => (None, false),
            }
        } else if opts.data_disk {
            (Some(data_disk(&dir, opts.disk_gb)?), false)
        } else {
            (None, false)
        };
        let cfg = Config {
            cpus: opts.cpus.unwrap_or(2),
            memory_mib: opts.memory_mib.unwrap_or(1024),
            kernel,
            initrd,
            cmdline,
            console: console_output(opts)?,
            agent_port: kiri_proto::HOST_PORT,
            disk,
            disk_read_only,
            nat_mac: if !opts.sandbox && opts.data_disk && (shared_nat || userspace_nat) { Some(mac_address()?) } else { None },
            nat_userspace: userspace_nat,
            host_loopback: !opts.sandbox && crate::daemon::ports::host_loopback(),
            router_port: (!opts.sandbox).then_some(crate::daemon::domains::routes as fn(u16) -> bool),
            dns_resolver: (!opts.sandbox).then(|| kiri_vmm::DnsResolver(std::sync::Arc::new(crate::daemon::dns::resolve_wire_query))),
            // The Mac's folders a bind mount may name: /mnt/mac in the guest.
            share,
            rosetta_tag: (!opts.sandbox && opts.data_disk && !kiri_vmm::hvf_active()).then(|| "rosetta".to_owned()),
            nested_virtualization,
            fast_cores: opts.fast_cores.unwrap_or_else(crate::daemon::engine::fast_cores),
        };
        if !cfg.kernel.is_file() {
            return Err(missing_kernel(&cfg.kernel, std::env::current_exe().ok().as_deref()));
        }
        Ok(cfg)
    }

    fn start(cfg: Config) -> io::Result<Guest> {
        let t0 = Instant::now();
        let mut vm = Vm::start(cfg)?;
        let vm_started = t0.elapsed();
        // Start the 10 s connect + Hello + SetTime deadline after Vm::start
        // completes so VZ's storage-lock retry budget does not eat into boot.
        let deadline = Instant::now() + Duration::from_secs(10);
        let conn = match vm.next_event(deadline.saturating_duration_since(Instant::now())) {
            Some(Event::GuestConnected(fd)) => File::from(fd),
            Some(Event::Stopped(why)) => {
                let _ = vm.retire(Duration::from_secs(2), Duration::from_secs(2));
                return Err(io::Error::other(format!("guest stopped before connecting: {why:?}")));
            }
            None => {
                let _ = vm.retire(Duration::from_secs(2), Duration::from_secs(2));
                return Err(io::Error::new(io::ErrorKind::TimedOut, "guest did not connect within 10 s"));
            }
        };
        let mut guest = Guest {
            vm,
            conn,
            frame: Vec::with_capacity(256),
            out: Vec::with_capacity(64),
            rtts: Vec::new(),
            seq: 0,
            hello: GuestHello::default(),
            timings: BootTimings {
                vm_started,
                agent_ready: Duration::ZERO,
                kernel: Duration::ZERO,
                init: Duration::ZERO,
            },
        };
        if let Err(e) = guest.finish_handshake(t0, deadline) {
            let _ = guest.vm.retire(Duration::from_secs(2), Duration::from_secs(2));
            return Err(e);
        }
        Ok(guest)
    }

    /// Completes the initial `Hello` + `SetTime` handshake within `deadline`
    /// so a connected-but-stalled guest agent cannot wedge daemon boot/shutdown.
    fn finish_handshake(&mut self, t0: Instant, deadline: Instant) -> io::Result<()> {
        let res = read_hello_and_set_time(&mut self.conn, &mut self.frame, &mut self.out, deadline);
        // Clear handshake timeouts before handing `conn` to `VmLink` or `Guest::ping`.
        // Propagate clear failures so the permanent agent reader never stays stuck
        // with a short handshake SO_RCVTIMEO/SO_SNDTIMEO.
        let clear_res = set_conn_timeouts(&self.conn, None);
        let hello = res?;
        clear_res?;
        self.hello = hello;
        self.timings.agent_ready = t0.elapsed();
        self.timings.kernel = Duration::from_nanos(self.hello.init_start_ns);
        self.timings.init = Duration::from_nanos(self.hello.ready_ns.saturating_sub(self.hello.init_start_ns));
        Ok(())
    }

    /// Measures `n` sequential round trips over the agent connection.
    pub fn ping(&mut self, n: usize) -> io::Result<Latency> {
        self.rtts.clear();
        self.rtts.reserve(n);
        for _ in 0..n {
            self.seq += 1;
            let seq = self.seq;
            let s = Instant::now();
            self.send(Msg::Ping(seq))?;
            match self.read()? {
                Msg::Pong(v) if v == seq => {}
                other => return Err(io::Error::other(format!("expected Pong({seq}), got {other:?}"))),
            }
            self.rtts.push(s.elapsed());
        }
        self.rtts.sort_unstable();
        let pct = |p: usize| self.rtts.get((self.rtts.len() * p / 100).min(self.rtts.len().saturating_sub(1)));
        Ok(Latency {
            p50: pct(50).copied().unwrap_or_default(),
            p99: pct(99).copied().unwrap_or_default(),
        })
    }

    pub fn has_layer(&mut self, digest: &str, expected_diff_id: &str) -> io::Result<bool> {
        self.send(Msg::LayerQuery(digest))?;
        match self.read()? {
            Msg::LayerStatus { present, diff_id } => {
                Ok(present && !diff_id.is_empty() && (expected_diff_id.is_empty() || diff_id == expected_diff_id))
            }
            other => Err(unexpected("LayerStatus", &other)),
        }
    }

    /// Streams a compressed layer blob to the guest, which unpacks it and
    /// verifies its unpacked `diff_id`. Returns the unpacked size.
    pub fn send_layer(&mut self, digest: &str, expected_diff_id: &str, blob: &std::path::Path) -> io::Result<u64> {
        let mut file = File::open(blob)?;
        let size = file.metadata()?.len();
        self.send(Msg::LayerBegin(LayerBegin { digest, size }))?;
        let mut buf = vec![0u8; 256 * 1024];
        let mut left = size;
        while left > 0 {
            let want = left.min(buf.len() as u64) as usize;
            let n = file.read(&mut buf[..want])?;
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "layer blob shrank while sending"));
            }
            self.conn.write_all(&buf[..n])?;
            left -= n as u64;
        }
        match self.read()? {
            Msg::LayerStored(s) => {
                if !expected_diff_id.is_empty() && s.diff_id != expected_diff_id {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("layer {digest} unpacked to {} in guest, expected {expected_diff_id}", s.diff_id),
                    ));
                }
                Ok(s.unpacked_bytes)
            }
            Msg::Error(e) => Err(io::Error::other(e.to_owned())),
            other => Err(unexpected("LayerStored", &other)),
        }
    }

    /// Registers a host-side vsock listener on `port` for guest-initiated relays.
    pub fn listen(&self, port: u32, handler: kiri_vmm::Handler) -> io::Result<()> {
        self.vm.listen(port, handler)
    }

    /// Returns a shareable handle for opening vsock streams to the guest.
    pub fn connector(&self) -> kiri_vmm::Connector {
        self.vm.connector()
    }

    /// Queries the VM uplink's IPv4 address and gateway (macOS VM DHCP lease),
    /// enforcing a bounded I/O timeout so a stalled agent never hangs `raw run`.
    /// Returns `Ok(None)` on a complete protocol error reply (e.g. `"no uplink lease"`),
    /// and `Err(_)` on any timeout, transport, or framing error so the caller does
    /// not reuse a potentially desynchronized control stream.
    pub fn uplink_within(&mut self, timeout: Duration) -> io::Result<Option<([u8; 4], [u8; 4])>> {
        set_conn_timeouts(&self.conn, Some(timeout))?;
        let res = (|| {
            self.send(Msg::UplinkQuery)?;
            match self.read_reply()? {
                Msg::Uplink { ip, gateway } => Ok(Some((ip, gateway))),
                Msg::Error(_) => Ok(None),
                other => Err(unexpected("Uplink", &other)),
            }
        })();
        let clear = set_conn_timeouts(&self.conn, None);
        res.and_then(|v| clear.map(|()| v))
    }

    /// Configures the VM uplink (`eth0`) directly when DHCP did not answer,
    /// enforcing a bounded I/O timeout.
    pub fn set_uplink(&mut self, ip: [u8; 4], prefix: u8, gateway: [u8; 4], dns: [u8; 4]) -> io::Result<()> {
        set_conn_timeouts(&self.conn, Some(Duration::from_secs(2)))?;
        let res = (|| {
            self.send(Msg::SetUplink { ip, prefix, gateway, dns })?;
            match self.read_reply()? {
                Msg::Ack => Ok(()),
                Msg::Error(e) => Err(io::Error::other(e.to_owned())),
                other => Err(unexpected("Ack", &other)),
            }
        })();
        let clear = set_conn_timeouts(&self.conn, None);
        res.and_then(|()| clear)
    }

    /// Sends outbound TCP egress redirect CIDRs (VPN / host-egress) to the guest.
    pub fn set_egress_routes(&mut self, routes: &[String]) -> io::Result<()> {
        self.out.clear();
        kiri_proto::encode_set_egress_routes(&mut self.out, routes);
        self.conn.write_all(&self.out)
    }

    /// Deletes a temporary bridge created for a standalone container run.
    pub fn remove_bridge(&mut self, bridge: &str) -> io::Result<()> {
        self.send(Msg::RemoveBridge { bridge })
    }

    /// Runs one container to completion, passing its output to `on_output`.
    pub fn run(&mut self, req: &RunRequest<'_>, on_output: impl FnMut(Stream, &[u8])) -> io::Result<RunResult> {
        self.run_with_started(req, || Ok(()), on_output)
    }

    /// Runs one container to completion, invoking `on_started` once the agent
    /// reports `Msg::Started { starting: false }` (after the container's bridge
    /// and network namespace exist) and streaming output to `on_output`.
    pub fn run_with_started(
        &mut self,
        req: &RunRequest<'_>,
        mut on_started: impl FnMut() -> io::Result<()>,
        mut on_output: impl FnMut(Stream, &[u8]),
    ) -> io::Result<RunResult> {
        self.out.clear();
        let none: &[String] = &[];
        let net = kiri_proto::Net {
            bridge: req.net.bridge,
            ip: req.net.ip,
            prefix: req.net.prefix,
            gateway: req.net.gateway,
            extra_hosts: req.net.extra_hosts,
            dns_names: none,
            opts: none,
        };
        kiri_proto::encode_run(
            &mut self.out, req.id, req.layers, req.argv, req.env, req.cwd, req.user, req.hostname, req.flags, net, none, &kiri_proto::Limits::default(), 0, none, &[],
        );
        let t = Instant::now();
        self.conn.write_all(&self.out)?;
        let mut started_notified = false;
        loop {
            match self.read()? {
                Msg::Started { starting: false, .. } => {
                    if !started_notified {
                        started_notified = true;
                        on_started()?;
                    }
                }
                // Its root is still being made (a new volume filled): ask
                // again until it is, as the daemon's link does. A start that
                // fails meanwhile answers with an error, and sends no exit.
                Msg::Started { starting: true, .. } => {
                    std::thread::sleep(Duration::from_millis(5));
                    self.send(Msg::AwaitStart { id: req.id })?;
                }
                Msg::Output { stream, data, .. } => on_output(stream, data),
                Msg::Exited(e) => {
                    return Ok(RunResult {
                        code: e.code,
                        total: t.elapsed(),
                        guest_setup: Duration::from_nanos(e.setup_ns),
                        guest_run: Duration::from_nanos(e.run_ns),
                    });
                }
                Msg::Error(e) => return Err(io::Error::other(e.to_owned())),
                other => return Err(unexpected("container output", &other)),
            }
        }
    }

    /// Asks the guest to power off and waits for the VM to stop. Returns how
    /// long that took.
    pub fn shutdown(mut self) -> io::Result<Duration> {
        let t = Instant::now();
        self.send(Msg::Shutdown)?;
        loop {
            match self.vm.next_event(Duration::from_secs(10)) {
                Some(Event::Stopped(None)) => return Ok(t.elapsed()),
                Some(Event::Stopped(Some(why))) => return Err(io::Error::other(why)),
                Some(Event::GuestConnected(_)) => continue,
                None => {
                    self.vm.force_stop();
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "guest did not power off; forced"));
                }
            }
        }
    }

    /// Hands over the VM, the agent connection, and the validated `Hello`
    /// metadata, for callers that drive the connection from several threads.
    pub fn into_parts(self) -> (Vm, File, GuestHello) {
        (self.vm, self.conn, self.hello)
    }

    fn send(&mut self, msg: Msg<'_>) -> io::Result<()> {
        self.out.clear();
        msg.encode(&mut self.out);
        self.conn.write_all(&self.out)
    }

    /// Reads the next synchronous reply frame, skipping unsolicited async
    /// notifications (such as `MemoryPressure`) from the agent.
    fn read_reply(&mut self) -> io::Result<Msg<'_>> {
        loop {
            self.frame.resize(4, 0);
            self.conn.read_exact(&mut self.frame[..4])?;
            let len = kiri_proto::frame_len(self.frame[..4].try_into().unwrap())
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{e:?}")))?;
            self.frame.resize(len.max(HEADER), 0);
            self.conn.read_exact(&mut self.frame[4..])?;
            let skip = matches!(
                kiri_proto::decode(&self.frame).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{e:?}")))?,
                Msg::MemoryPressure { .. }
            );
            if !skip {
                return kiri_proto::decode(&self.frame).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{e:?}")));
            }
        }
    }

    fn read(&mut self) -> io::Result<Msg<'_>> {
        self.frame.resize(4, 0);
        self.conn.read_exact(&mut self.frame[..4])?;
        let len = kiri_proto::frame_len(self.frame[..4].try_into().unwrap())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{e:?}")))?;
        self.frame.resize(len.max(HEADER), 0);
        self.conn.read_exact(&mut self.frame[4..])?;
        kiri_proto::decode(&self.frame).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{e:?}")))
    }
}

/// Sets `SO_RCVTIMEO` and `SO_SNDTIMEO` on the guest agent socket (`None`
/// clears both back to blocking).
fn set_conn_timeouts(conn: &File, timeout: Option<Duration>) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let tv = match timeout {
        Some(d) => {
            let d = d.max(Duration::from_millis(1));
            libc::timeval {
                tv_sec: d.as_secs() as libc::time_t,
                tv_usec: d.subsec_micros() as libc::suseconds_t,
            }
        }
        None => libc::timeval { tv_sec: 0, tv_usec: 0 },
    };
    for opt in [libc::SO_RCVTIMEO, libc::SO_SNDTIMEO] {
        let rc = unsafe {
            libc::setsockopt(
                conn.as_raw_fd(),
                libc::SOL_SOCKET,
                opt,
                (&raw const tv).cast(),
                std::mem::size_of::<libc::timeval>() as libc::socklen_t,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

fn read_exact_deadline(conn: &mut File, mut buf: &mut [u8], deadline: Instant) -> io::Result<()> {
    while !buf.is_empty() {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "guest Hello handshake timed out"));
        }
        set_conn_timeouts(conn, Some(rem))?;
        match conn.read(buf) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "guest closed connection during Hello")),
            Ok(n) => buf = &mut buf[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "guest Hello handshake timed out"));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn write_all_deadline(conn: &mut File, mut buf: &[u8], deadline: Instant) -> io::Result<()> {
    while !buf.is_empty() {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "guest SetTime handshake timed out"));
        }
        set_conn_timeouts(conn, Some(rem))?;
        match conn.write(buf) {
            Ok(0) => return Err(io::Error::new(io::ErrorKind::WriteZero, "guest closed connection during SetTime")),
            Ok(n) => buf = &buf[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "guest SetTime handshake timed out"));
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

fn read_hello_and_set_time(
    conn: &mut File,
    frame: &mut Vec<u8>,
    out: &mut Vec<u8>,
    deadline: Instant,
) -> io::Result<GuestHello> {
    frame.resize(4, 0);
    read_exact_deadline(conn, &mut frame[..4], deadline)?;
    let len = kiri_proto::frame_len(frame[..4].try_into().unwrap())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{e:?}")))?;
    frame.resize(len.max(HEADER), 0);
    read_exact_deadline(conn, &mut frame[4..], deadline)?;
    let msg = kiri_proto::decode(frame)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{e:?}")))?;
    let mut hello = match msg {
        Msg::Hello(h) => GuestHello {
            protocol: h.protocol,
            init_start_ns: h.init_start_ns,
            ready_ns: h.ready_ns,
            mem_total_kib: h.mem_total_kib,
            mem_available_kib: h.mem_available_kib,
            store_id: h.store_id.to_owned(),
        },
        other => return Err(io::Error::other(format!("expected Hello, got {other:?}"))),
    };
    // The agent comes from the same install, so another version means the
    // files changed under a running Kiri: stop rather than misread it.
    kiri_proto::check_protocol(hello.protocol).map_err(|e| io::Error::other(e.to_string()))?;
    hello.store_id = validate_store_id(&hello.store_id)?;
    // The guest has no real-time clock source of its own.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    out.clear();
    Msg::SetTime(now.as_nanos() as u64).encode(out);
    write_all_deadline(conn, out, deadline)?;
    Ok(hello)
}

fn unexpected(wanted: &str, got: &Msg<'_>) -> io::Error {
    io::Error::other(format!("expected {wanted}, got {got:?}"))
}

/// Validates a 32-hex `store_id` from `Hello.store_id` and normalises it to lowercase.
pub(crate) fn validate_store_id(store_id: &str) -> io::Result<String> {
    if store_id.len() != 32 || !store_id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("invalid guest store_id {store_id:?}")));
    }
    Ok(store_id.to_ascii_lowercase())
}

/// The agent's data folder on a Linux host when Settings → Storage moved it
/// off the default location: `<root>/agent`, which `kiri-init` bind-mounts
/// onto `/var/lib/kiri`. None when using the default folder or `KIRI_DATA_DIR`.
#[cfg(target_os = "linux")]
fn linux_agent_data() -> io::Result<Option<PathBuf>> {
    if std::env::var_os("KIRI_DATA_DIR").is_some() {
        return Ok(None);
    }
    let root = kiri_image::Store::default_root()?;
    let default = kiri_image::Store::os_default_root()?;
    Ok((root != default).then(|| root.join("agent")))
}

/// Resolves the Linux guest agent (`kiri-init`): `KIRI_AGENT` override first,
/// then `kiri-init` beside the canonicalized `kiri` executable (e.g. inside
/// `/nix/store/.../bin`), then beside the raw executable path, then NixOS and
/// standard FHS system locations.
#[cfg(any(target_os = "linux", test))]
fn resolve_agent_binary(
    kiri_agent: Option<&std::ffi::OsStr>,
    current_exe: Option<&std::path::Path>,
    system_candidates: &[&std::path::Path],
) -> PathBuf {
    if let Some(p) = kiri_agent.filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    let canon = current_exe.and_then(|e| e.canonicalize().ok());
    let mut exe_candidates = Vec::new();
    for exe in [canon.as_deref(), current_exe].into_iter().flatten() {
        if let Some(dir) = exe.parent() {
            exe_candidates.push(dir.join("kiri-init"));
            exe_candidates.push(dir.join("../libexec/kiri/kiri-init"));
        }
    }
    for cand in &exe_candidates {
        if cand.is_file() {
            return cand.clone();
        }
    }
    for sys in system_candidates {
        if sys.is_file() {
            return (*sys).to_path_buf();
        }
    }
    exe_candidates
        .into_iter()
        .next()
        .unwrap_or_else(|| PathBuf::from("kiri-init"))
}

/// The agent on a Linux host: `KIRI_AGENT`, else `kiri-init` beside `kiri`.
#[cfg(target_os = "linux")]
pub(crate) fn agent_binary() -> PathBuf {
    resolve_agent_binary(
        std::env::var_os("KIRI_AGENT").as_deref(),
        std::env::current_exe().ok().as_deref(),
        &[
            std::path::Path::new("/run/current-system/sw/bin/kiri-init"),
            std::path::Path::new("/usr/local/bin/kiri-init"),
            std::path::Path::new("/usr/bin/kiri-init"),
        ],
    )
}

/// Opens `path` with `O_PATH | O_CLOEXEC` and verifies via `fstat` that it is
/// a regular file owned by our effective uid (root in production) and not
/// writable by group or others (design.md K1, Piece 3k-4).
#[cfg(target_os = "linux")]
pub fn open_checked_agent_fd(path: &std::path::Path) -> io::Result<OwnedFd> {
    use std::ffi::CString;
    use std::os::fd::FromRawFd;
    use std::os::unix::ffi::OsStrExt;

    let cpath = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "agent path contains NUL"))?;
    // SAFETY: `cpath` is a valid NUL-terminated path.
    let raw = unsafe { libc::open(cpath.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `raw` is a fresh open descriptor owned by us.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    // SAFETY: zeroed `stat` is valid for `fstat`.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `fstat` works on `O_PATH` descriptors on Linux 3.6+.
    if unsafe { libc::fstat(raw, &mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if (st.st_mode & libc::S_IFMT) != libc::S_IFREG {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{}: not a regular file", path.display())));
    }
    // SAFETY: geteuid has no preconditions.
    let want_uid = unsafe { libc::geteuid() };
    if st.st_uid != want_uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{}: owned by uid {}, expected {want_uid}", path.display(), st.st_uid),
        ));
    }
    if st.st_mode & 0o022 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{}: mode {:o} is writable by group or others", path.display(), st.st_mode & 0o777),
        ));
    }
    Ok(fd)
}

#[cfg(target_os = "linux")]
static PINNED_AGENT: std::sync::OnceLock<OwnedFd> = std::sync::OnceLock::new();

/// Pins the `kiri-init` binary by `O_PATH` once at daemon start so subsequent
/// agent restarts keep launching the daemon's own inode even after an upgrade
/// replaces the binary on disk.
#[cfg(target_os = "linux")]
pub fn pin_agent_binary() -> io::Result<()> {
    if PINNED_AGENT.get().is_some() {
        return Ok(());
    }
    let fd = open_checked_agent_fd(&agent_binary())?;
    let _ = PINNED_AGENT.set(fd);
    Ok(())
}

/// Returns a cloned `O_PATH` descriptor to the pinned `kiri-init` binary.
#[cfg(target_os = "linux")]
pub fn pinned_agent_fd() -> io::Result<OwnedFd> {
    pin_agent_binary()?;
    PINNED_AGENT
        .get()
        .ok_or_else(|| io::Error::other("pinned kiri-init descriptor unavailable"))?
        .try_clone()
}

#[cfg(target_os = "macos")]
/// The guest's data disk, copied from the empty template on first use. On
/// APFS the copy is a clone: instant, and it takes no space until written.
fn data_disk(guest_dir: &std::path::Path, configured_gb: Option<u64>) -> io::Result<PathBuf> {
    let requested = disk::requested_size(configured_gb)?;
    let vm = kiri_image::Store::default_root()?.join("vm");
    std::fs::create_dir_all(&vm)?;
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = std::fs::set_permissions(&vm, std::fs::Permissions::from_mode(0o700)) {
            eprintln!("kiri: could not tighten permissions on {}: {e}", vm.display());
        }
    }
    let disk = vm.join("data.img");
    if !disk.exists() {
        // In a checkout the Intel guest (guest/out/x86_64) shares the one
        // template in guest/out.
        let template = Some(guest_dir.join("data.img")).filter(|t| t.is_file()).unwrap_or_else(|| guest_dir.join("../data.img"));
        let tmp = vm.join("data.img.tmp");
        if template.is_file() {
            std::fs::copy(&template, &tmp)
                .map_err(|e| io::Error::new(e.kind(), format!("copy data disk template {}: {e}", template.display())))?;
        } else {
            // The app ships the 64 GiB template as a sparse tarball (a few
            // hundred KB); tar recreates its holes, so it stays small on disk.
            let packed = guest_dir.join("data.img.tgz");
            let unpack = vm.join("unpack");
            let _ = std::fs::remove_dir_all(&unpack);
            std::fs::create_dir_all(&unpack)?;
            {
                use std::os::unix::fs::PermissionsExt;
                if let Err(e) = std::fs::set_permissions(&unpack, std::fs::Permissions::from_mode(0o700)) {
                    eprintln!("kiri: could not tighten permissions on {}: {e}", unpack.display());
                }
            }
            let ok = std::process::Command::new("/usr/bin/tar").args(["-xzf"]).arg(&packed).arg("-C").arg(&unpack).status()?.success();
            if !ok {
                return Err(io::Error::other(format!("could not unpack the data disk template {}", packed.display())));
            }
            std::fs::rename(unpack.join("data.img"), &tmp)?;
            let _ = std::fs::remove_dir_all(&unpack);
        }
        {
            use std::os::unix::fs::PermissionsExt;
            if let Err(e) = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600)) {
                eprintln!("kiri: could not tighten permissions on {}: {e}", tmp.display());
            }
        }
        std::fs::rename(tmp, &disk)?;
    }
    {
        use std::os::unix::fs::PermissionsExt;
        if let Err(e) = std::fs::set_permissions(&disk, std::fs::Permissions::from_mode(0o600)) {
            eprintln!("kiri: could not tighten permissions on {}: {e}", disk.display());
        }
    }
    disk::wait_unlocked_and_grow(&disk, requested, disk::DEFAULT_LOCK_TIMEOUT)?;
    Ok(disk)
}

#[cfg(target_os = "macos")]
/// The VM's MAC address: made once (locally administered, unicast) and kept
/// beside the data disk, so the DHCP lease stays the same across boots.
fn mac_address() -> io::Result<String> {
    let path = kiri_image::Store::default_root()?.join("vm/mac");
    if let Ok(s) = std::fs::read_to_string(&path) {
        let s = s.trim().to_owned();
        if s.len() == 17 {
            return Ok(s);
        }
    }
    let mut b = [0u8; 6];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    b[0] = (b[0] | 0x02) & !0x01;
    let mac = b.iter().map(|x| format!("{x:02x}")).collect::<Vec<_>>().join(":");
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, &mac)?;
    Ok(mac)
}

/// The guest kernel in the app: an arm64 `Image` for Apple Silicon, an
/// x86-64 `bzImage` for Intel (each Mac's app carries only its own;
/// `cargo xtask app [--arch x86_64]`).
#[cfg(target_arch = "x86_64")]
pub const KERNEL: &str = "bzImage";
#[cfg(not(target_arch = "x86_64"))]
pub const KERNEL: &str = "Image";

/// Stripped sandbox guest kernel (omits netfilter/IPVS/USB/NFS/dm-crypt/BTF
/// subsystems unused by `kiri box`), preferred when present in `guest_dir`.
#[cfg(target_arch = "x86_64")]
pub const BOX_KERNEL: &str = "bzImage-box";
#[cfg(not(target_arch = "x86_64"))]
pub const BOX_KERNEL: &str = "Image-box";

/// Minimal sandbox initramfs containing only `/init` (no ext4 tools),
/// preferred for `kiri box` when present in `guest_dir`.
pub const BOX_INITRD: &str = "initramfs-box.cpio";

/// Picks `(kernel, initrd)` from `dir`. Sandbox microVMs prefer the stripped
/// `BOX_KERNEL` and minimal `BOX_INITRD` when available and fall back cleanly
/// to the full engine assets (`KERNEL` + `initramfs.cpio`).
#[cfg(any(target_os = "macos", target_os = "linux", test))]
fn resolve_guest_assets(dir: &std::path::Path, sandbox: bool) -> (PathBuf, PathBuf) {
    if sandbox {
        let box_kernel = dir.join(BOX_KERNEL);
        let box_initrd = dir.join(BOX_INITRD);
        let kernel = if box_kernel.is_file() { box_kernel } else { dir.join(KERNEL) };
        let initrd = if box_initrd.is_file() { box_initrd } else { dir.join("initramfs.cpio") };
        return (kernel, initrd);
    }
    (dir.join(KERNEL), dir.join("initramfs.cpio"))
}

/// True when `dir` holds a usable kernel + initramfs pair for Linux KVM boxes
/// (either the stripped sandbox assets or the full engine assets).
#[cfg(any(target_os = "linux", test))]
fn has_linux_kvm_guest_assets(dir: &std::path::Path) -> bool {
    let has_kernel = dir.join(BOX_KERNEL).is_file() || dir.join(KERNEL).is_file();
    let has_initrd = dir.join(BOX_INITRD).is_file() || dir.join("initramfs.cpio").is_file();
    has_kernel && has_initrd
}

/// Whether this process runs under Rosetta (`sysctl.proc_translated`).
#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
fn translated() -> bool {
    let mut on: libc::c_int = 0;
    let mut len = std::mem::size_of::<libc::c_int>();
    // SAFETY: sysctlbyname writes an int into `on`; on a Mac without
    // Rosetta the name does not exist and `on` stays 0.
    unsafe { libc::sysctlbyname(c"sysctl.proc_translated".as_ptr(), (&mut on as *mut libc::c_int).cast(), &mut len, std::ptr::null_mut(), 0) };
    on == 1
}

/// The error for a guest kernel that isn't there. Mostly the app was
/// deleted or moved while its engine ran: say that, not a bare path.
#[cfg(target_os = "macos")]
fn missing_kernel(kernel: &std::path::Path, exe: Option<&std::path::Path>) -> io::Error {
    let msg = match exe {
        Some(exe) if !exe.exists() => format!("{} was deleted or moved while it ran: open Kiri again from where it is now", crate::flavor::APP),
        // The whole path, so it shows where Kiri looked.
        _ => format!("the guest kernel {} is missing: reinstall Kiri", std::path::absolute(kernel).unwrap_or_else(|_| kernel.to_owned()).display()),
    };
    io::Error::new(io::ErrorKind::NotFound, msg)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(any(target_os = "linux", test))]
enum LinuxBoxBackendMode {
    Auto,
    Kvm,
    Process,
}

#[cfg(any(target_os = "linux", test))]
fn linux_box_backend_mode(raw: Option<&str>) -> io::Result<LinuxBoxBackendMode> {
    match raw.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(LinuxBoxBackendMode::Auto),
        Some(v) if v.eq_ignore_ascii_case("auto") => Ok(LinuxBoxBackendMode::Auto),
        Some(v) if v.eq_ignore_ascii_case("kvm") => Ok(LinuxBoxBackendMode::Kvm),
        Some(v) if v.eq_ignore_ascii_case("process") => Ok(LinuxBoxBackendMode::Process),
        Some(other) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid KIRI_BOX_BACKEND={other:?} (expected auto, kvm, or process)"),
        )),
    }
}

#[cfg(any(target_os = "linux", test))]
fn select_linux_box_kvm(mode: LinuxBoxBackendMode, kvm_ok: bool, has_guest_assets: bool) -> io::Result<bool> {
    match mode {
        LinuxBoxBackendMode::Process => Ok(false),
        LinuxBoxBackendMode::Auto => Ok(kvm_ok && has_guest_assets),
        LinuxBoxBackendMode::Kvm => {
            if !kvm_ok {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "KIRI_BOX_BACKEND=kvm requires readable/writable /dev/kvm",
                ));
            }
            if !has_guest_assets {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!(
                        "KIRI_BOX_BACKEND=kvm requires guest kernel ({BOX_KERNEL} or {KERNEL}) and initramfs ({BOX_INITRD} or initramfs.cpio); set KIRI_GUEST_DIR"
                    ),
                ));
            }
            Ok(true)
        }
    }
}

/// Returns whether a Linux `kiri box` boot under the current `KIRI_BOX_BACKEND`
/// setting will launch a native KVM microVM (`true`) or fall back to a
/// host-kernel namespace/cgroup sandbox (`false`). Fails closed on invalid
/// `KIRI_BOX_BACKEND` values or when `KIRI_BOX_BACKEND=kvm` lacks `/dev/kvm`
/// or guest kernel assets.
#[cfg(target_os = "linux")]
pub fn linux_box_will_use_kvm() -> io::Result<bool> {
    let mode = linux_box_backend_mode(std::env::var("KIRI_BOX_BACKEND").ok().as_deref())?;
    select_linux_box_kvm(mode, Vm::kvm_supported(), linux_kvm_guest_dir().is_some())
}

/// Validates that the selected Linux `kiri box` backend can run on this host
/// (either KVM microVM or root for namespace/cgroup fallback) before mutating
/// host state or pulling images.
#[cfg(target_os = "linux")]
pub fn linux_box_preflight() -> io::Result<bool> {
    let use_kvm = linux_box_will_use_kvm()?;
    if !use_kvm && !Vm::is_supported() {
        return Err(io::Error::other(
            "on Linux without /dev/kvm + guest kernel, `kiri box` falls back to namespace/cgroup isolation and needs root: grant /dev/kvm access or run with `sudo kiri box ...`",
        ));
    }
    Ok(use_kvm)
}

/// Desired box isolation policy for pool matching and agent rejoin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoxIsolationWant {
    /// Strictly require this isolation backend (`KIRI_BOX_BACKEND=kvm` or
    /// `process`, or macOS).
    Exact(&'static str),
    /// `KIRI_BOX_BACKEND=auto` on Linux when KVM + guest assets exist: prefers
    /// `"microvm"`, while accepting `"linux-namespace"` if KVM boot failed and
    /// fell back automatically.
    AutoPrefer(&'static str),
}

impl BoxIsolationWant {
    /// Backend label to target when creating a fresh box.
    pub fn preferred(self) -> &'static str {
        match self {
            Self::Exact(s) | Self::AutoPrefer(s) => s,
        }
    }

    /// True if an existing live box running `actual` satisfies this request.
    pub fn accepts(self, actual: &str) -> bool {
        match self {
            Self::Exact(want) => actual == want,
            Self::AutoPrefer(_) => actual == "microvm" || actual == "linux-namespace",
        }
    }
}

/// Returns the expected `BoxInfo.isolation` backend (`"microvm"` or
/// `"linux-namespace"`) for the current platform and `KIRI_BOX_BACKEND` setting.
pub fn requested_box_isolation() -> io::Result<&'static str> {
    Ok(requested_box_isolation_want()?.preferred())
}

/// Returns whether the caller strictly requires one isolation backend (`Exact`)
/// or allows `auto` fallback (`AutoPrefer`) for pool claim/refill and rejoin.
pub fn requested_box_isolation_want() -> io::Result<BoxIsolationWant> {
    #[cfg(target_os = "linux")]
    {
        let mode = linux_box_backend_mode(std::env::var("KIRI_BOX_BACKEND").ok().as_deref())?;
        let use_kvm = select_linux_box_kvm(mode, Vm::kvm_supported(), linux_kvm_guest_dir().is_some())?;
        Ok(match (mode, use_kvm) {
            (LinuxBoxBackendMode::Auto, true) => BoxIsolationWant::AutoPrefer("microvm"),
            (LinuxBoxBackendMode::Auto, false) => BoxIsolationWant::Exact("linux-namespace"),
            (LinuxBoxBackendMode::Kvm, _) => BoxIsolationWant::Exact("microvm"),
            (LinuxBoxBackendMode::Process, _) => BoxIsolationWant::Exact("linux-namespace"),
        })
    }
    #[cfg(not(target_os = "linux"))]
    {
        Ok(BoxIsolationWant::Exact("microvm"))
    }
}

/// Locates Linux KVM guest assets (`KERNEL` + `initramfs.cpio`) when installed
/// beside `kiri`, under `/usr/share/kiri/guest`, in `~/.kiri/guest`, or in a
/// repo checkout (`guest/out[/x86_64]`).
#[cfg(target_os = "linux")]
fn linux_kvm_guest_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("KIRI_GUEST_DIR").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(d);
        return has_linux_kvm_guest_assets(&p).then_some(p);
    }
    let exe = std::env::current_exe().ok().map(|e| e.canonicalize().unwrap_or(e));
    let mut candidates = Vec::new();
    if let Some(dir) = exe.as_ref().and_then(|e| e.parent()) {
        candidates.push(dir.join("guest"));
        candidates.push(dir.join("../share/kiri/guest"));
    }
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        candidates.push(PathBuf::from(home).join(".kiri/guest"));
    }
    candidates.push(PathBuf::from("/usr/local/share/kiri/guest"));
    candidates.push(PathBuf::from("/usr/share/kiri/guest"));
    let built = if cfg!(target_arch = "x86_64") { "guest/out/x86_64" } else { "guest/out" };
    if let Some(repo) = exe
        .as_ref()
        .and_then(|e| e.ancestors().find(|d| d.join("Cargo.lock").is_file() && d.join("guest").is_dir()))
    {
        candidates.push(repo.join(built));
    }
    candidates.into_iter().find(|d| has_linux_kvm_guest_assets(d))
}

#[cfg(any(target_os = "macos", test))]
fn bundled_guest_dir_matches(dir: &std::path::Path, sandbox: bool) -> bool {
    dir.join(KERNEL).is_file() || (sandbox && dir.join(BOX_KERNEL).is_file())
}

#[cfg(target_os = "macos")]
/// Where the kernel and initramfs live: `KIRI_GUEST_DIR`, else
/// `Kiri.app/Contents/Resources/guest` when running from the app, else the
/// in-repo build output (development).
pub fn guest_dir(sandbox: bool) -> PathBuf {
    if let Some(d) = std::env::var_os("KIRI_GUEST_DIR") {
        return PathBuf::from(d);
    }
    // Through its links: `kiri` on the PATH is one (~/.kiri/bin/kiri), and
    // the guest is beside the binary it leads to, not beside the link.
    let exe = std::env::current_exe().ok().map(|e| e.canonicalize().unwrap_or(e));
    let bundled = exe
        .as_ref()
        .and_then(|e| e.parent().map(|d| d.join("../Resources/guest")))
        .filter(|d| bundled_guest_dir_matches(d, sandbox));
    // From a checkout: what `cargo xtask guest`/`kernel` built, the Intel
    // guest under guest/out/x86_64. Found from the binary's place in
    // target/<profile>/, not a path compiled in, so no build machine's
    // folders end up in the binary.
    let built = if cfg!(target_arch = "x86_64") { "guest/out/x86_64" } else { "guest/out" };
    bundled.unwrap_or_else(|| {
        let repo = exe.as_ref().and_then(|e| e.ancestors().find(|d| d.join("Cargo.lock").is_file() && d.join("guest").is_dir()));
        repo.map(|r| r.join(built)).unwrap_or_else(|| PathBuf::from(built))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_prefers_stripped_kernel_and_minimal_initrd_with_fallback() {
        let dir = std::env::temp_dir().join(format!("kiri-guest-assets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Empty directory: no KVM assets; fallback resolves to full engine names.
        assert!(!has_linux_kvm_guest_assets(&dir));
        assert_eq!(resolve_guest_assets(&dir, true), (dir.join(KERNEL), dir.join("initramfs.cpio")));
        assert_eq!(resolve_guest_assets(&dir, false), (dir.join(KERNEL), dir.join("initramfs.cpio")));

        // Only full assets present: sandbox falls back cleanly to full assets.
        std::fs::write(dir.join(KERNEL), b"engine-kernel").unwrap();
        std::fs::write(dir.join("initramfs.cpio"), b"engine-initrd").unwrap();
        assert!(has_linux_kvm_guest_assets(&dir));
        assert_eq!(resolve_guest_assets(&dir, true), (dir.join(KERNEL), dir.join("initramfs.cpio")));

        // Add box assets: sandbox picks box assets while full engine still picks full assets.
        std::fs::write(dir.join(BOX_KERNEL), b"box-kernel").unwrap();
        std::fs::write(dir.join(BOX_INITRD), b"box-initrd").unwrap();
        assert_eq!(resolve_guest_assets(&dir, true), (dir.join(BOX_KERNEL), dir.join(BOX_INITRD)));
        assert_eq!(resolve_guest_assets(&dir, false), (dir.join(KERNEL), dir.join("initramfs.cpio")));

        // Only box assets present: KVM detection and macOS sandbox bundle discovery both succeed.
        std::fs::remove_file(dir.join(KERNEL)).unwrap();
        std::fs::remove_file(dir.join("initramfs.cpio")).unwrap();
        assert!(has_linux_kvm_guest_assets(&dir));
        assert!(bundled_guest_dir_matches(&dir, true));
        assert!(!bundled_guest_dir_matches(&dir, false));
        assert_eq!(resolve_guest_assets(&dir, true), (dir.join(BOX_KERNEL), dir.join(BOX_INITRD)));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Only an Intel guest gets tsc=reliable: an arm64 kernel does not know
    /// the word and would hand it to init.
    #[test]
    fn an_intel_guest_trusts_the_tsc() {
        let intel = Guest::kernel_cmdline_for(&BootOptions::default(), true, false);
        assert!(intel.split(' ').any(|word| word == "tsc=reliable"), "{intel}");
        assert!(!intel.split(' ').any(|word| word == "pci=off"), "macOS VZ needs PCI: {intel}");
        assert!(intel.starts_with("console=hvc0 rdinit=/init "), "{intel}");

        let kvm_x86 = Guest::kernel_cmdline_for(&BootOptions { sandbox: true, ..Default::default() }, true, true);
        assert!(kvm_x86.split(' ').any(|word| word == "pci=off"), "{kvm_x86}");
        assert!(kvm_x86.split(' ').any(|word| word == "8250.nr_uarts=0"), "{kvm_x86}");
        assert!(kvm_x86.split(' ').any(|word| word == "kiri.box"), "{kvm_x86}");
        assert!(kvm_x86.split(' ').any(|word| word == "kiri.nomac"), "{kvm_x86}");

        let kvm_with_console = Guest::kernel_cmdline_for(
            &BootOptions {
                sandbox: true,
                console: true,
                share_dirs: vec![kiri_vmm::ShareDir {
                    name: "m0".into(),
                    dir: PathBuf::from("/tmp"),
                    read_only: true,
                }],
                ..Default::default()
            },
            true,
            true,
        );
        assert!(kvm_with_console.split(' ').any(|word| word == "pci=off"), "{kvm_with_console}");
        assert!(!kvm_with_console.split(' ').any(|word| word == "8250.nr_uarts=0"), "{kvm_with_console}");
        assert!(!kvm_with_console.split(' ').any(|word| word == "kiri.nomac"), "{kvm_with_console}");

        let arm64 = Guest::kernel_cmdline_for(&BootOptions::default(), false, false);
        assert!(!arm64.split(' ').any(|word| word == "tsc=reliable"), "{arm64}");
        assert!(!arm64.split(' ').any(|word| word == "pci=off"), "{arm64}");
        assert!(arm64.starts_with("console=hvc0 rdinit=/init "), "{arm64}");

        #[cfg(target_os = "macos")]
        {
            let host = Guest::kernel_cmdline(&BootOptions::default());
            assert_eq!(host.split(' ').any(|word| word == "tsc=reliable"), cfg!(target_arch = "x86_64"), "{host}");
        }
    }

    /// What the guest is given is the Mac's folders, never the disk they sit
    /// on: a container that reaches the share gets only these.
    #[test]
    fn the_share_is_the_macs_folders_not_the_disk() {
        let base_only = mac_share_dirs_for(|_| false);
        let base_names: Vec<&str> = base_only.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(base_names, ["Users", "Volumes", "private"]);

        let all = mac_share_dirs_for(|_| true);
        let all_names: Vec<&str> = all.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(all_names, ["Users", "Volumes", "private", "opt", "usr-local"]);
        assert_eq!(all[3].dir, PathBuf::from("/opt"));
        assert_eq!(all[4].dir, PathBuf::from("/usr/local"));

        for d in &all {
            assert_ne!(d.dir, PathBuf::from("/"), "the disk itself is never shared");
            assert_ne!(d.dir, PathBuf::from("/usr"), "/usr itself is never shared");
            assert!(!d.name.contains('/'), "a share name is one path component");
            assert!(d.name != "." && d.name != "..");
        }
        assert_eq!(MAC_TAG, "kiri-mac");
        let share = mac_share();
        assert_eq!(share.tag, MAC_TAG);
        assert_eq!(share.dirs.len(), mac_share_dirs().len());

        // Round-trip translation for standard paths, /opt, and /usr/local.
        assert_eq!(mac_guest_path("/Users/me/src"), "/mnt/mac/Users/me/src");
        assert_eq!(mac_guest_path("/opt/my-code"), "/mnt/mac/opt/my-code");
        assert_eq!(mac_guest_path("/usr/local"), "/mnt/mac/usr-local");
        assert_eq!(mac_guest_path("/usr/local/share/app"), "/mnt/mac/usr-local/share/app");
        assert_eq!(mac_host_path("/mnt/mac/Users/me/src").as_deref(), Some("/Users/me/src"));
        assert_eq!(mac_host_path("/mnt/mac/opt/my-code").as_deref(), Some("/opt/my-code"));
        assert_eq!(mac_host_path("/mnt/mac/usr-local").as_deref(), Some("/usr/local"));
        assert_eq!(mac_host_path("/mnt/mac/usr-local/share/app").as_deref(), Some("/usr/local/share/app"));
        assert_eq!(mac_host_path("/mnt/mac/usr-local2/x").as_deref(), Some("/usr-local2/x"));
        assert_eq!(mac_host_path("/var/lib/kiri/volumes/v/_data"), None);
    }

    #[test]
    fn linux_box_backend_selection_prefers_kvm_in_auto_and_fails_closed_when_forced() {
        assert_eq!(linux_box_backend_mode(None).unwrap(), LinuxBoxBackendMode::Auto);
        assert_eq!(linux_box_backend_mode(Some("kvm")).unwrap(), LinuxBoxBackendMode::Kvm);
        assert_eq!(linux_box_backend_mode(Some("process")).unwrap(), LinuxBoxBackendMode::Process);
        assert!(linux_box_backend_mode(Some("bogus")).is_err());

        assert!(select_linux_box_kvm(LinuxBoxBackendMode::Auto, true, true).unwrap());
        assert!(!select_linux_box_kvm(LinuxBoxBackendMode::Auto, true, false).unwrap());
        assert!(!select_linux_box_kvm(LinuxBoxBackendMode::Auto, false, true).unwrap());
        assert!(!select_linux_box_kvm(LinuxBoxBackendMode::Process, true, true).unwrap());
        assert!(select_linux_box_kvm(LinuxBoxBackendMode::Kvm, true, true).unwrap());
        assert_eq!(
            select_linux_box_kvm(LinuxBoxBackendMode::Kvm, false, true).unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );
        assert_eq!(
            select_linux_box_kvm(LinuxBoxBackendMode::Kvm, true, false).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );

        // Poison / prefix-confusion inputs never collapse onto /usr/local.
        assert_eq!(mac_guest_path("/usr/local_evil/x"), "/mnt/mac/usr/local_evil/x");
        assert_eq!(mac_guest_path("/usr/local2/x"), "/mnt/mac/usr/local2/x");
        assert_eq!(mac_host_path("/mnt/mac/usr-local_evil/x").as_deref(), Some("/usr-local_evil/x"));
        assert_eq!(mac_host_path("/mnt/mac"), None);
        assert_eq!(mac_host_path("/mnt/mac_other/opt"), None);
        assert_eq!(mac_host_path(""), None);

        // Post-boot optional share detection.
        assert_eq!(mac_optional_share_missing("/opt/app", false, false, false), None);
        assert_eq!(mac_optional_share_missing("/opt/app", true, false, true), Some("/opt"));
        assert_eq!(mac_optional_share_missing("/opt/app", true, true, false), None);
        assert_eq!(mac_optional_share_missing("/usr/local/share", true, true, false), Some("/usr/local"));
        assert_eq!(mac_optional_share_missing("/usr/local/share", true, false, true), None);
        assert_eq!(mac_optional_share_missing("/Users/me", true, false, false), None);
    }

    // A console log that can't be written (a full disk, a read-only file)
    // leaves the VM booting without one, not failing every request.
    #[test]
    fn an_unwritable_console_log_does_not_stop_the_boot() {
        let opts = super::BootOptions { console_log: Some("/dev/null/guest-console.log".into()), ..Default::default() };
        assert!(super::console_output(&opts).unwrap().is_none());
    }

    #[cfg(unix)]
    #[test]
    fn agent_binary_prefers_canonical_sibling_kiri_init_before_nixos_and_fhs_paths() {
        let root = std::env::temp_dir().join(format!("kiri-agent-bin-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let store_bin = root.join("nix/store/abc-kiri-0.3.0/bin");
        let profile_bin = root.join("profile/bin");
        let nixos_sw = root.join("run/current-system/sw/bin/kiri-init");
        let usr_bin = root.join("usr/bin/kiri-init");
        std::fs::create_dir_all(&store_bin).unwrap();
        std::fs::create_dir_all(&profile_bin).unwrap();
        std::fs::create_dir_all(nixos_sw.parent().unwrap()).unwrap();
        std::fs::create_dir_all(usr_bin.parent().unwrap()).unwrap();

        let store_kiri = store_bin.join("kiri");
        let store_init = store_bin.join("kiri-init");
        std::fs::write(&store_kiri, "#!/bin/sh\n").unwrap();
        std::fs::write(&store_init, "#!/bin/sh\n").unwrap();
        std::fs::write(&nixos_sw, "#!/bin/sh\n").unwrap();
        std::fs::write(&usr_bin, "#!/bin/sh\n").unwrap();
        let linked_kiri = profile_bin.join("kiri");
        std::os::unix::fs::symlink(&store_kiri, &linked_kiri).unwrap();

        // 1. Canonicalized sibling (`.../nix/store/.../bin/kiri-init`) wins over `/run/current-system` and `/usr/bin`.
        let got = super::resolve_agent_binary(None, Some(&linked_kiri), &[&nixos_sw, &usr_bin]);
        assert_eq!(got, store_init.canonicalize().unwrap());

        // 2. Explicit `KIRI_AGENT` wins over everything.
        assert_eq!(
            super::resolve_agent_binary(Some(std::ffi::OsStr::new("/custom/kiri-init")), Some(&linked_kiri), &[&nixos_sw, &usr_bin]),
            PathBuf::from("/custom/kiri-init"),
        );

        // 3. When no sibling exists, `/run/current-system/sw/bin/kiri-init` wins before `/usr/bin/kiri-init`.
        std::fs::remove_file(&store_init).unwrap();
        assert_eq!(super::resolve_agent_binary(None, Some(&linked_kiri), &[&nixos_sw, &usr_bin]), nixos_sw);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn open_checked_agent_fd_pins_inode_across_replace_and_refuses_writable() {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        let root = std::env::temp_dir().join(format!("kiri-opath-agent-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let bin = root.join("kiri-init");
        std::fs::write(&bin, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let orig_ino = std::fs::metadata(&bin).unwrap().ino();

        // Pin via O_PATH, then replace the on-disk path by atomic rename (`mv`).
        let fd = super::open_checked_agent_fd(&bin).unwrap();
        let next = root.join("kiri-init.new");
        std::fs::write(&next, b"#!/bin/sh\n# upgraded\n").unwrap();
        std::fs::set_permissions(&next, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::rename(&next, &bin).unwrap();
        let new_ino = std::fs::metadata(&bin).unwrap().ino();
        assert_ne!(orig_ino, new_ino);

        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::fstat(fd.as_raw_fd(), &mut st) }, 0);
        assert_eq!(st.st_ino, orig_ino, "pinned O_PATH fd must keep referring to the old inode");

        // Group-writable binary must be refused.
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o775)).unwrap();
        assert_eq!(super::open_checked_agent_fd(&bin).unwrap_err().kind(), io::ErrorKind::PermissionDenied);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn hello_handshake_times_out_on_silent_or_partial_peer() {
        use std::io::Write;
        use std::os::fd::FromRawFd;

        let make_pair = || -> (File, File) {
            let mut fds = [-1i32; 2];
            assert_eq!(unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) }, 0);
            unsafe { (File::from_raw_fd(fds[0]), File::from_raw_fd(fds[1])) }
        };

        // 1. Silent peer: must fail with TimedOut within the deadline.
        let (mut host, _silent_peer) = make_pair();
        let mut frame = Vec::new();
        let mut out = Vec::new();
        let start = Instant::now();
        let err = super::read_hello_and_set_time(&mut host, &mut frame, &mut out, start + Duration::from_millis(80))
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() < Duration::from_secs(2), "silent Hello peer blocked too long");

        // 2. Partial 2-byte header peer: must also time out cleanly.
        let (mut host2, mut partial_peer) = make_pair();
        partial_peer.write_all(&[0u8, 1u8]).unwrap();
        let start2 = Instant::now();
        let err2 = super::read_hello_and_set_time(&mut host2, &mut frame, &mut out, start2 + Duration::from_millis(80))
            .unwrap_err();
        assert_eq!(err2.kind(), io::ErrorKind::TimedOut);
        assert!(start2.elapsed() < Duration::from_secs(2), "partial Hello peer blocked too long");
    }
}
