//! Kiri's native Linux `/dev/kvm` microVM backend (`x86_64` and `aarch64`).
//!
//! Reuses Kiri's pure-Rust virtio devices (`virtio`, `blk`, `net`, `rng`,
//! `vsock`, `balloon`, `console`, `usernet`) and pairs them with a hardened
//! Linux `KvmVirtioFs` (`O_PATH` + `O_NOFOLLOW` + hypervisor-enforced `EROFS`
//! on read-only shares) and direct Linux kernel boot.

#![allow(missing_debug_implementations)]

pub mod boot;
pub mod ffi;

#[cfg(target_os = "linux")]
pub mod arch;
#[cfg(target_os = "linux")]
pub mod fs;

#[cfg(target_os = "linux")]
mod vm {
    use std::collections::VecDeque;
    use std::fs::OpenOptions;
    use std::io;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::mpsc::{self, Receiver};
    use std::sync::{Arc, Condvar, Mutex};
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};

    use crate::hvf::blk::VirtioBlk;
    use crate::hvf::mem::{DEFAULT_RECLAIM_MODE, GuestMemory};
    use crate::hvf::net::{NetHost, VirtioLink, VirtioNet, parse_mac, spawn_net_worker};
    use crate::hvf::rng::VirtioRng;
    use crate::hvf::virtio::{
        AsyncVirtioMmio, ExitTracker, IrqSink, IrqState, PooledVirtioMmio, VirtioBalloon,
        VirtioConsole, VirtioMmio,
    };
    use crate::hvf::vsock::{ListenerCallback, VirtioVsock, VsockHost, spawn_vsock_worker};

    use super::arch::{MmappedRun, ensure_kick_signal_handler, run_vcpu_loop};
    use super::ffi::{
        KVM_API_VERSION, KVM_CAP_MAX_VCPUS, KVM_CAP_NR_VCPUS, KVM_CHECK_EXTENSION, KVM_CREATE_VM,
        KVM_GET_API_VERSION, KVM_GET_VCPU_MMAP_SIZE, KVM_SET_USER_MEMORY_REGION, KvmIrqSink,
        KvmUserspaceMemoryRegion, encode_kvm_irq_line, ioctl_ptr, ioctl_val,
    };
    use super::fs::KvmVirtioFs;

    const VIRTIO_FS_WORKERS: usize = 4;

    #[derive(Clone, Copy)]
    enum MmioTarget {
        Console,
        Rng,
        Blk,
        Vsock,
        Balloon,
        Net,
        Fs,
    }

    struct MmioRange {
        base: u64,
        size: u64,
        target: MmioTarget,
    }

    type StopCallback = Box<dyn FnOnce(Option<String>) + Send>;

    struct VcpuWake {
        tid: usize,
        immediate_exit_ptr: usize,
    }

    pub struct KvmShared {
        pub stop: AtomicBool,
        mmio_ranges: Vec<MmioRange>,
        console: Mutex<VirtioMmio<VirtioConsole>>,
        balloon: Mutex<VirtioMmio<VirtioBalloon>>,
        rng: Mutex<VirtioMmio<VirtioRng>>,
        blk: Option<AsyncVirtioMmio<VirtioBlk>>,
        vsock: Arc<Mutex<VirtioMmio<VirtioVsock>>>,
        vsock_irq: Arc<IrqState>,
        net: Option<Arc<Mutex<VirtioMmio<VirtioNet>>>>,
        net_irq: Option<Arc<IrqState>>,
        fs: Option<PooledVirtioMmio<KvmVirtioFs>>,
        serial_sink: Option<OwnedFd>,
        vcpu_wakes: Mutex<Vec<VcpuWake>>,
        on_stop: Mutex<Option<StopCallback>>,
    }

    impl KvmShared {
        pub fn register_vcpu_wake(&self, tid: libc::pthread_t, immediate_exit_ptr: usize) {
            self.vcpu_wakes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(VcpuWake { tid: tid as usize, immediate_exit_ptr });
        }

        pub fn unregister_vcpu_wake(&self, tid: libc::pthread_t) {
            let id = tid as usize;
            self.vcpu_wakes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .retain(|w| w.tid != id);
        }

        pub fn request_stop(&self) {
            self.request_stop_with(None);
        }

        pub fn request_stop_with(&self, err: Option<String>) {
            let first = !self.stop.swap(true, Ordering::AcqRel);
            if first
                && let Some(cb) = self.on_stop.lock().unwrap_or_else(|e| e.into_inner()).take()
            {
                cb(err);
            }
            let wakes = self.vcpu_wakes.lock().unwrap_or_else(|e| e.into_inner());
            for w in wakes.iter() {
                // SAFETY: `immediate_exit_ptr` points to byte 1 of a live `kvm_run` mmap
                // belonging to the still-registered vCPU thread (`VcpuWakeGuard` drops
                // before `MmappedRun` unmaps).
                unsafe {
                    std::ptr::write_volatile(w.immediate_exit_ptr as *mut u8, 1u8);
                    let _ = libc::pthread_kill(w.tid as libc::pthread_t, libc::SIGUSR1);
                }
            }
        }

        pub fn write_serial_byte(&self, b: u8) {
            if let Some(ref fd) = self.serial_sink {
                // Non-blocking best-effort write so early serial logs never stall a vCPU.
                let _ = unsafe { libc::write(fd.as_raw_fd(), (&b as *const u8).cast(), 1) };
            }
        }

        pub fn handle_mmio_read(&self, addr: u64, size: usize) -> u64 {
            let Some(r) = self.mmio_ranges.iter().find(|r| addr >= r.base && addr < r.base + r.size) else {
                return 0;
            };
            let off = addr - r.base;
            match r.target {
                MmioTarget::Console => self.console.lock().unwrap_or_else(|e| e.into_inner()).mmio_read(off, size),
                MmioTarget::Rng => self.rng.lock().unwrap_or_else(|e| e.into_inner()).mmio_read(off, size),
                MmioTarget::Balloon => self.balloon.lock().unwrap_or_else(|e| e.into_inner()).mmio_read(off, size),
                MmioTarget::Blk => self.blk.as_ref().map_or(0, |b| b.mmio_read(off, size)),
                MmioTarget::Vsock => {
                    if off == 0x060 {
                        self.vsock_irq.read() as u64
                    } else {
                        self.vsock.lock().unwrap_or_else(|e| e.into_inner()).mmio_read(off, size)
                    }
                }
                MmioTarget::Net => {
                    if off == 0x060 {
                        self.net_irq.as_ref().map_or(0, |i| i.read() as u64)
                    } else {
                        self.net.as_ref().map_or(0, |n| n.lock().unwrap_or_else(|e| e.into_inner()).mmio_read(off, size))
                    }
                }
                MmioTarget::Fs => self.fs.as_ref().map_or(0, |f| f.mmio_read(off, size)),
            }
        }

        pub fn handle_mmio_write(&self, addr: u64, size: usize, val: u64) {
            let Some(r) = self.mmio_ranges.iter().find(|r| addr >= r.base && addr < r.base + r.size) else {
                return;
            };
            let off = addr - r.base;
            match r.target {
                MmioTarget::Console => self.console.lock().unwrap_or_else(|e| e.into_inner()).mmio_write(off, size, val),
                MmioTarget::Rng => self.rng.lock().unwrap_or_else(|e| e.into_inner()).mmio_write(off, size, val),
                MmioTarget::Balloon => self.balloon.lock().unwrap_or_else(|e| e.into_inner()).mmio_write(off, size, val),
                MmioTarget::Blk => {
                    if let Some(b) = &self.blk {
                        b.mmio_write(off, size, val);
                    }
                }
                MmioTarget::Vsock => {
                    if off == 0x064 {
                        self.vsock_irq.ack(val as u32);
                    } else {
                        self.vsock.lock().unwrap_or_else(|e| e.into_inner()).mmio_write(off, size, val);
                    }
                }
                MmioTarget::Net => {
                    if off == 0x064 {
                        if let Some(i) = &self.net_irq {
                            i.ack(val as u32);
                        }
                    } else if let Some(n) = &self.net {
                        n.lock().unwrap_or_else(|e| e.into_inner()).mmio_write(off, size, val);
                    }
                }
                MmioTarget::Fs => {
                    if let Some(f) = &self.fs {
                        f.mmio_write(off, size, val);
                    }
                }
            }
        }
    }

    /// Ensures any worker/vCPU threads spawned during `KvmVm::start` are
    /// cleanly shut down and joined if a subsequent fallible step returns `Err`.
    struct StartupRollback {
        net_host: Option<Arc<NetHost>>,
        net_thread: Option<JoinHandle<()>>,
        vsock_host: Option<Arc<VsockHost>>,
        vsock_thread: Option<JoinHandle<()>>,
        shared: Option<Arc<KvmShared>>,
        vcpu_threads: Vec<JoinHandle<io::Result<()>>>,
        committed: bool,
    }

    impl StartupRollback {
        fn new() -> Self {
            Self {
                net_host: None,
                net_thread: None,
                vsock_host: None,
                vsock_thread: None,
                shared: None,
                vcpu_threads: Vec::new(),
                committed: false,
            }
        }
    }

    impl Drop for StartupRollback {
        fn drop(&mut self) {
            if self.committed {
                return;
            }
            if let Some(ref vh) = self.vsock_host {
                vh.shutdown();
            }
            if let Some(ref nh) = self.net_host {
                nh.shutdown();
            }
            if let Some(ref s) = self.shared {
                s.request_stop();
            }
            for h in self.vcpu_threads.drain(..) {
                let _ = h.join();
            }
            if let Some(h) = self.vsock_thread.take() {
                let _ = h.join();
            }
            if let Some(h) = self.net_thread.take() {
                let _ = h.join();
            }
        }
    }

    /// True when `/dev/kvm` is openable read/write and reports KVM API v12.
    pub fn is_supported() -> bool {
        let Ok(f) = OpenOptions::new().read(true).write(true).open("/dev/kvm") else {
            return false;
        };
        unsafe { ioctl_val(f.as_raw_fd(), KVM_GET_API_VERSION, 0) }
            .is_ok_and(|v| v == KVM_API_VERSION)
    }

    #[derive(Clone)]
    pub struct KvmConnector {
        vsock_host: Arc<VsockHost>,
        closing: Arc<AtomicBool>,
    }

    impl KvmConnector {
        pub fn connect(&self, port: u32) -> io::Result<OwnedFd> {
            if self.closing.load(Ordering::Acquire) {
                return Err(io::Error::new(io::ErrorKind::NotConnected, "the VM is retiring"));
            }
            self.vsock_host.connect(port, Duration::from_secs(10))
        }
    }

    type ReapDone = Arc<(Mutex<Option<Result<(), String>>>, Condvar)>;

    #[derive(Default)]
    struct StopHookState {
        stopped: bool,
        hook: Option<Box<dyn FnOnce() + Send>>,
    }

    pub struct KvmVm {
        events: Receiver<crate::Event>,
        _kvm_fd: Option<OwnedFd>,
        _vm_fd: Option<Arc<OwnedFd>>,
        #[cfg(target_arch = "aarch64")]
        _gic: Option<super::arch::aarch64::ArmGic>,
        mem: Option<Arc<GuestMemory>>,
        shared: Option<Arc<KvmShared>>,
        vsock_host: Arc<VsockHost>,
        vsock_thread: Option<JoinHandle<()>>,
        net_host: Option<Arc<NetHost>>,
        net_thread: Option<JoinHandle<()>>,
        vcpu_threads: Vec<JoinHandle<io::Result<()>>>,
        exit_tracker: Arc<ExitTracker>,
        reap_done: Option<ReapDone>,
        ram_bytes: u64,
        memory_target: AtomicU64,
        closing: Arc<AtomicBool>,
        stop_reason: Arc<Mutex<Option<String>>>,
        stop_hook: Arc<Mutex<StopHookState>>,
        stop_cv: Arc<(Mutex<bool>, Condvar)>,
        destroyed: bool,
    }

    fn why_stopped(err: Option<&str>, closing: bool) -> Option<String> {
        match err {
            Some(e) => Some(format!("VM stopped with error: {e}")),
            None if closing => None,
            None => Some("guest powered off".to_owned()),
        }
    }

    fn open_nonblock_dup(fd: &OwnedFd) -> Option<OwnedFd> {
        let dup = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
        if dup < 0 {
            return None;
        }
        let owned = unsafe { OwnedFd::from_raw_fd(dup) };
        let fl = unsafe { libc::fcntl(owned.as_raw_fd(), libc::F_GETFL) };
        if fl >= 0 {
            let _ = unsafe { libc::fcntl(owned.as_raw_fd(), libc::F_SETFL, fl | libc::O_NONBLOCK) };
        }
        Some(owned)
    }

    impl KvmVm {
        pub fn start(cfg: crate::Config) -> io::Result<Self> {
            ensure_kick_signal_handler();
            let kvm_file = OpenOptions::new().read(true).write(true).open("/dev/kvm").map_err(|e| {
                io::Error::new(e.kind(), format!("opening /dev/kvm: {e}"))
            })?;
            let kvm_fd: OwnedFd = kvm_file.into();

            let api = unsafe { ioctl_val(kvm_fd.as_raw_fd(), KVM_GET_API_VERSION, 0)? };
            if api != KVM_API_VERSION {
                return Err(io::Error::other(format!(
                    "unsupported KVM API version {api} (expected {KVM_API_VERSION})"
                )));
            }

            let max_vcpus = unsafe { ioctl_val(kvm_fd.as_raw_fd(), KVM_CHECK_EXTENSION, KVM_CAP_MAX_VCPUS) }
                .ok()
                .filter(|&v| v > 0)
                .or_else(|| {
                    unsafe { ioctl_val(kvm_fd.as_raw_fd(), KVM_CHECK_EXTENSION, KVM_CAP_NR_VCPUS) }
                        .ok()
                        .filter(|&v| v > 0)
                })
                .unwrap_or(8) as usize;
            // On ARM64, GICR spans 0x080a_0000..0x0a00_0000 (251 * 128 KiB slots) before
            // Virtio-MMIO at 0x0a00_0000; on x86_64, MPTable supports up to 254 vCPUs.
            let arch_vcpu_cap = if cfg!(target_arch = "aarch64") { 251 } else { 254 };
            let cpus = cfg.cpus.clamp(1, max_vcpus.min(arch_vcpu_cap));
            let ram_bytes = (cfg.memory_mib.max(64)) << 20;

            let vm_create_arg: u64 = {
                #[cfg(target_arch = "aarch64")]
                {
                    let ipa_cap = unsafe {
                        ioctl_val(kvm_fd.as_raw_fd(), KVM_CHECK_EXTENSION, super::ffi::KVM_CAP_ARM_VM_IPA_SIZE)
                    }
                    .unwrap_or(0);
                    super::boot::compute_arm64_ipa_bits(ram_bytes, ipa_cap)?
                }
                #[cfg(not(target_arch = "aarch64"))]
                {
                    0
                }
            };
            let vm_raw = unsafe { ioctl_val(kvm_fd.as_raw_fd(), KVM_CREATE_VM, vm_create_arg)? };
            let vm_fd = Arc::new(unsafe { OwnedFd::from_raw_fd(vm_raw) });

            let vcpu_mmap_size = unsafe { ioctl_val(kvm_fd.as_raw_fd(), KVM_GET_VCPU_MMAP_SIZE, 0)? } as usize;

            let mem = Arc::new(GuestMemory::new_kvm(ram_bytes as usize, DEFAULT_RECLAIM_MODE)?);
            for (slot, gpa, hva, size) in mem.kvm_regions() {
                let mut reg = KvmUserspaceMemoryRegion {
                    slot,
                    flags: 0,
                    guest_phys_addr: gpa,
                    memory_size: size,
                    userspace_addr: hva,
                };
                unsafe { ioctl_ptr(vm_fd.as_raw_fd(), KVM_SET_USER_MEMORY_REGION, &mut reg)? };
            }

            #[cfg(target_arch = "x86_64")]
            super::arch::x86_64::init_vm_platform(&vm_fd)?;

            let (events_tx, events_rx) = mpsc::channel();
            let closing = Arc::new(AtomicBool::new(false));
            let stop_reason = Arc::new(Mutex::new(None));
            let stop_hook = Arc::new(Mutex::new(StopHookState::default()));
            let exit_tracker = ExitTracker::new();
            let mut rollback = StartupRollback::new();

            let (mmio_base, mmio_stride, irq_base, is_arm64) = {
                #[cfg(target_arch = "aarch64")]
                {
                    (super::boot::ARM64_VIRTIO_MMIO_BASE, super::boot::ARM64_VIRTIO_MMIO_STRIDE, 16u32, true)
                }
                #[cfg(target_arch = "x86_64")]
                {
                    (
                        super::boot::X86_VIRTIO_MMIO_BASE,
                        super::boot::X86_VIRTIO_MMIO_STRIDE,
                        super::boot::X86_VIRTIO_IRQ_BASE,
                        false,
                    )
                }
            };
            let sink_for = |slot_idx: u32| -> Arc<dyn IrqSink> {
                let line = encode_kvm_irq_line(irq_base + slot_idx, is_arm64);
                Arc::new(KvmIrqSink::new(Arc::clone(&vm_fd), line))
            };

            let mut mmio_ranges = vec![
                MmioRange { base: mmio_base, size: mmio_stride, target: MmioTarget::Console },
                MmioRange { base: mmio_base + mmio_stride, size: mmio_stride, target: MmioTarget::Rng },
                MmioRange { base: mmio_base + mmio_stride * 3, size: mmio_stride, target: MmioTarget::Vsock },
                MmioRange { base: mmio_base + mmio_stride * 4, size: mmio_stride, target: MmioTarget::Balloon },
            ];

            #[cfg(target_arch = "x86_64")]
            let mut x86_slots = vec![
                super::boot::X86VirtioMmioSpec { base: mmio_base, size: mmio_stride, gsi: irq_base },
                super::boot::X86VirtioMmioSpec { base: mmio_base + mmio_stride, size: mmio_stride, gsi: irq_base + 1 },
                super::boot::X86VirtioMmioSpec { base: mmio_base + mmio_stride * 3, size: mmio_stride, gsi: irq_base + 3 },
                super::boot::X86VirtioMmioSpec { base: mmio_base + mmio_stride * 4, size: mmio_stride, gsi: irq_base + 4 },
            ];
            #[cfg(target_arch = "aarch64")]
            let mut arm_slots = vec![
                crate::hvf::fdt::VirtioSlot { base: mmio_base, size: mmio_stride, spi: irq_base },
                crate::hvf::fdt::VirtioSlot { base: mmio_base + mmio_stride, size: mmio_stride, spi: irq_base + 1 },
                crate::hvf::fdt::VirtioSlot { base: mmio_base + mmio_stride * 3, size: mmio_stride, spi: irq_base + 3 },
                crate::hvf::fdt::VirtioSlot { base: mmio_base + mmio_stride * 4, size: mmio_stride, spi: irq_base + 4 },
            ];

            let blk = match &cfg.disk {
                Some(path) => {
                    let dev = VirtioBlk::open(path)?;
                    let base = mmio_base + mmio_stride * 2;
                    mmio_ranges.push(MmioRange { base, size: mmio_stride, target: MmioTarget::Blk });
                    #[cfg(target_arch = "x86_64")]
                    x86_slots.push(super::boot::X86VirtioMmioSpec { base, size: mmio_stride, gsi: irq_base + 2 });
                    #[cfg(target_arch = "aarch64")]
                    arm_slots.push(crate::hvf::fdt::VirtioSlot { base, size: mmio_stride, spi: irq_base + 2 });
                    Some(AsyncVirtioMmio::spawn_with_sink_tracked(
                        "kiri-kvm-blk",
                        base,
                        mmio_stride,
                        sink_for(2),
                        Arc::clone(&mem),
                        dev,
                        Some(Arc::clone(&exit_tracker)),
                        false,
                    )?)
                }
                None => None,
            };

            let fs = match cfg.share {
                Some(share) => {
                    let base = mmio_base + mmio_stride * 6;
                    mmio_ranges.push(MmioRange { base, size: mmio_stride, target: MmioTarget::Fs });
                    #[cfg(target_arch = "x86_64")]
                    x86_slots.push(super::boot::X86VirtioMmioSpec { base, size: mmio_stride, gsi: irq_base + 6 });
                    #[cfg(target_arch = "aarch64")]
                    arm_slots.push(crate::hvf::fdt::VirtioSlot { base, size: mmio_stride, spi: irq_base + 6 });
                    Some(PooledVirtioMmio::spawn_with_sink_tracked(
                        "kiri-kvm-fs",
                        VIRTIO_FS_WORKERS,
                        sink_for(6),
                        Arc::clone(&mem),
                        KvmVirtioFs::new(share),
                        Some(Arc::clone(&exit_tracker)),
                        false,
                    )?)
                }
                None => None,
            };

            let net_mmio = match &cfg.nat_mac {
                Some(mac_str) => {
                    let mac = parse_mac(mac_str)?;
                    let base = mmio_base + mmio_stride * 5;
                    mmio_ranges.push(MmioRange { base, size: mmio_stride, target: MmioTarget::Net });
                    #[cfg(target_arch = "x86_64")]
                    x86_slots.push(super::boot::X86VirtioMmioSpec { base, size: mmio_stride, gsi: irq_base + 5 });
                    #[cfg(target_arch = "aarch64")]
                    arm_slots.push(crate::hvf::fdt::VirtioSlot { base, size: mmio_stride, spi: irq_base + 5 });
                    let (nh, nwake_r) = NetHost::new_with_dns_qos(
                        mac,
                        cfg.host_loopback,
                        cfg.router_port,
                        cfg.dns_resolver.clone(),
                        false,
                    )?;
                    let nm = Arc::new(Mutex::new(VirtioMmio::new_with_sink(
                        base,
                        mmio_stride,
                        sink_for(5),
                        Arc::clone(&mem),
                        VirtioNet::new(mac, Arc::clone(&nh)),
                    )));
                    let net_guard = exit_tracker.track();
                    let nt = spawn_net_worker(
                        Arc::clone(&nh),
                        nwake_r,
                        VirtioLink::new(Arc::clone(&nm), Some(net_guard)),
                        false,
                    )?;
                    rollback.net_host = Some(nh);
                    rollback.net_thread = Some(nt);
                    Some(nm)
                }
                None => None,
            };

            let kernel_bytes = std::fs::read(&cfg.kernel).map_err(|e| {
                io::Error::new(e.kind(), format!("reading guest kernel {}: {e}", cfg.kernel.display()))
            })?;
            let initrd_bytes = std::fs::read(&cfg.initrd).map_err(|e| {
                io::Error::new(e.kind(), format!("reading guest initrd {}: {e}", cfg.initrd.display()))
            })?;

            #[cfg(target_arch = "x86_64")]
            let vcpu_fds = {
                let (entry_rip, zero_page_rsi) = super::boot::load_x86_64_linux(
                    &mem,
                    &kernel_bytes,
                    &initrd_bytes,
                    &cfg.cmdline,
                    cpus,
                    &x86_slots,
                )?;
                super::arch::x86_64::create_and_init_vcpus(&kvm_fd, &vm_fd, cpus, entry_rip, zero_page_rsi)?
            };

            #[cfg(target_arch = "aarch64")]
            let (vcpu_fds, gic) = {
                let (kernel_gpa, initrd_start, initrd_end) =
                    super::boot::load_aarch64_linux(&mem, &kernel_bytes, &initrd_bytes)?;
                // Create vCPUs + vGIC first so the FDT matches the actual GIC version (v3 vs v2).
                let (vcpus, gic) = super::arch::aarch64::create_vcpus_and_vgic(&vm_fd, cpus)?;
                let gic_v2 = (!gic.is_v3).then_some((gic.gicc_base, gic.gicc_size));
                let dtb = crate::hvf::fdt::build_fdt_with_gic(
                    &crate::hvf::fdt::FdtConfig {
                        cpus,
                        ram_base: super::boot::ARM64_RAM_BASE,
                        ram_size: mem.size() as u64,
                        gicd_base: gic.gicd_base,
                        gicd_size: gic.gicd_size,
                        gicr_base: gic.gicr_base,
                        gicr_size: gic.gicr_size,
                        vtimer_ppi: 27,
                        ptimer_ppi: 30,
                        cmdline: &cfg.cmdline,
                        initrd: Some((initrd_start, initrd_end)),
                        virtio_slots: &arm_slots,
                    },
                    gic_v2,
                );
                let fdt_gpa = super::boot::align_up(initrd_end + (2 << 20), 2 << 20);
                mem.write_bytes(fdt_gpa, &dtb)?;
                super::arch::aarch64::set_bsp_boot_regs(&vcpus[0], kernel_gpa, fdt_gpa)?;
                (vcpus, gic)
            };

            let serial_sink = cfg.console.as_ref().and_then(open_nonblock_dup);
            let rx_queue = Arc::new(Mutex::new(VecDeque::new()));
            let console = VirtioMmio::new_with_sink(
                mmio_base,
                mmio_stride,
                sink_for(0),
                Arc::clone(&mem),
                VirtioConsole::with_sink(rx_queue, cfg.console),
            );
            let rng = VirtioMmio::new_with_sink(
                mmio_base + mmio_stride,
                mmio_stride,
                sink_for(1),
                Arc::clone(&mem),
                VirtioRng::new(),
            );
            let balloon = VirtioMmio::new_with_sink(
                mmio_base + mmio_stride * 4,
                mmio_stride,
                sink_for(4),
                Arc::clone(&mem),
                VirtioBalloon::new(),
            );

            let (vsock_host, wake_r) = VsockHost::new()?;
            vsock_host.set_priority_port(cfg.agent_port);
            vsock_host.set_single_conn_port(cfg.agent_port);
            let agent_connected = Arc::new(AtomicBool::new(false));
            let agent_tx = events_tx.clone();
            vsock_host.listen(
                cfg.agent_port,
                Arc::new(move |fd: OwnedFd| {
                    if !agent_connected.swap(true, Ordering::AcqRel) {
                        let _ = agent_tx.send(crate::Event::GuestConnected(fd));
                    }
                }),
            );
            let vsock_mmio = Arc::new(Mutex::new(VirtioMmio::new_with_sink(
                mmio_base + mmio_stride * 3,
                mmio_stride,
                sink_for(3),
                Arc::clone(&mem),
                VirtioVsock::new(Arc::clone(&vsock_host)),
            )));
            let vsock_irq = vsock_mmio.lock().unwrap_or_else(|e| e.into_inner()).irq_handle();
            let net_irq = net_mmio.as_ref().map(|n| n.lock().unwrap_or_else(|e| e.into_inner()).irq_handle());

            let vsock_dev = Arc::clone(&vsock_mmio);
            let vsock_guard = exit_tracker.track();
            let serve = move |queue| {
                let _keep = &vsock_guard;
                vsock_dev.lock().unwrap_or_else(|e| e.into_inner()).serve_queue(queue);
            };
            let vsock_thread = spawn_vsock_worker(Arc::clone(&vsock_host), wake_r, serve, false)?;
            rollback.vsock_host = Some(Arc::clone(&vsock_host));
            rollback.vsock_thread = Some(vsock_thread);

            let cb_reason = Arc::clone(&stop_reason);
            let cb_closing = Arc::clone(&closing);
            let cb_vsock = Arc::clone(&vsock_host);
            let cb_hook = Arc::clone(&stop_hook);
            let stop_cv = Arc::new((Mutex::new(false), Condvar::new()));
            let cb_cv = Arc::clone(&stop_cv);
            let on_stop_cb: StopCallback = Box::new(move |err| {
                *cb_reason.lock().unwrap_or_else(|e| e.into_inner()) =
                    why_stopped(err.as_deref(), cb_closing.load(Ordering::Acquire));
                cb_vsock.set_guest_stopped();
                let _ = events_tx.send(crate::Event::Stopped(err));
                {
                    let (lock, cv) = &*cb_cv;
                    *lock.lock().unwrap_or_else(|e| e.into_inner()) = true;
                    cv.notify_all();
                }
                let hook = {
                    let mut g = cb_hook.lock().unwrap_or_else(|e| e.into_inner());
                    g.stopped = true;
                    g.hook.take()
                };
                if let Some(h) = hook {
                    h();
                }
            });

            let shared = Arc::new(KvmShared {
                stop: AtomicBool::new(false),
                mmio_ranges,
                console: Mutex::new(console),
                balloon: Mutex::new(balloon),
                rng: Mutex::new(rng),
                blk,
                vsock: vsock_mmio,
                vsock_irq,
                net: net_mmio,
                net_irq,
                fs,
                serial_sink,
                vcpu_wakes: Mutex::new(Vec::with_capacity(cpus)),
                on_stop: Mutex::new(Some(on_stop_cb)),
            });
            rollback.shared = Some(Arc::clone(&shared));

            // Map every vCPU's `kvm_run` BEFORE spawning any vCPU thread so a
            // mapping error rolls back cleanly with zero live vCPU threads.
            let mut vcpu_runs = Vec::with_capacity(cpus);
            for vcpu_fd in vcpu_fds {
                let run = MmappedRun::new(&vcpu_fd, vcpu_mmap_size)?;
                vcpu_runs.push((vcpu_fd, run));
            }

            for (cpu_idx, (vcpu_fd, run)) in vcpu_runs.into_iter().enumerate() {
                let s = Arc::clone(&shared);
                let vcpu_guard = exit_tracker.track();
                let h = thread::Builder::new()
                    .name(format!("kiri-kvm-vcpu-{cpu_idx}"))
                    .spawn(move || {
                        let _guard = vcpu_guard;
                        run_vcpu_loop(cpu_idx, vcpu_fd, run, s)
                    })?;
                rollback.vcpu_threads.push(h);
            }

            rollback.committed = true;
            let vcpu_threads = std::mem::take(&mut rollback.vcpu_threads);
            let vsock_thread = rollback.vsock_thread.take();
            let net_host = rollback.net_host.take();
            let net_thread = rollback.net_thread.take();

            Ok(Self {
                events: events_rx,
                _kvm_fd: Some(kvm_fd),
                _vm_fd: Some(vm_fd),
                #[cfg(target_arch = "aarch64")]
                _gic: Some(gic),
                mem: Some(mem),
                shared: Some(shared),
                vsock_host,
                vsock_thread,
                net_host,
                net_thread,
                vcpu_threads,
                exit_tracker,
                reap_done: None,
                ram_bytes,
                memory_target: AtomicU64::new(ram_bytes),
                closing,
                stop_reason,
                stop_hook,
                stop_cv,
                destroyed: false,
            })
        }

        pub fn next_event(&self, timeout: Duration) -> Option<crate::Event> {
            self.events.recv_timeout(timeout).ok()
        }

        pub(crate) fn stop_reason(&self) -> Arc<Mutex<Option<String>>> {
            Arc::clone(&self.stop_reason)
        }

        pub fn on_stop(&self, hook: Box<dyn FnOnce() + Send>) {
            let mut g = self.stop_hook.lock().unwrap_or_else(|e| e.into_inner());
            if g.stopped {
                drop(g);
                hook();
            } else {
                g.hook = Some(hook);
            }
        }

        pub fn is_running(&self) -> bool {
            self.shared.as_ref().is_some_and(|s| !s.stop.load(Ordering::Acquire))
        }

        pub fn force_stop(&self) {
            self.closing.store(true, Ordering::Release);
            self.vsock_host.shutdown();
            if let Some(nh) = &self.net_host {
                nh.shutdown();
            }
            if let Some(s) = &self.shared {
                s.request_stop();
            }
        }

        fn wait_graceful(&self, graceful: Duration) {
            if graceful.is_zero() {
                return;
            }
            let grace_deadline = Instant::now() + graceful;
            let (lock, cv) = &*self.stop_cv;
            let mut stopped = lock.lock().unwrap_or_else(|e| e.into_inner());
            while !*stopped && self.is_running() {
                let left = grace_deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                let (guard, res) = cv.wait_timeout(stopped, left).unwrap_or_else(|e| e.into_inner());
                stopped = guard;
                if res.timed_out() {
                    break;
                }
            }
        }

        pub fn retire(&mut self, graceful: Duration, forced: Duration) -> io::Result<()> {
            self.closing.store(true, Ordering::Release);
            self.wait_graceful(graceful);
            self.teardown_with_timeout(forced, true)
        }

        /// Stops the VM and joins all vCPU and host I/O worker threads (closing
        /// all VirtioFS/VirtioBlk descriptors) while leaving guest RAM and KVM
        /// fds for the OS to reclaim on imminent process exit.
        pub fn quiesce_for_exit(&mut self, graceful: Duration, forced: Duration) -> io::Result<()> {
            self.closing.store(true, Ordering::Release);
            self.wait_graceful(graceful);
            self.teardown_with_timeout(forced, false)
        }

        pub fn set_memory_target(&self, bytes: u64) -> Option<u64> {
            let clamped = bytes.min(self.ram_bytes);
            let prev = self.memory_target.swap(clamped, Ordering::AcqRel);
            if let Some(s) = &self.shared {
                let balloon_bytes = self.ram_bytes.saturating_sub(clamped);
                let want_pages = (balloon_bytes >> 12).min(u32::MAX as u64) as u32;
                let mut b = s.balloon.lock().unwrap_or_else(|e| e.into_inner());
                let changed = b.dev.num_pages != want_pages;
                b.dev.num_pages = want_pages;
                if changed && b.is_driver_ok() {
                    b.signal_config_change();
                }
            }
            Some(prev)
        }

        pub fn listen(&self, port: u32, cb: ListenerCallback) -> io::Result<()> {
            if self.closing.load(Ordering::Acquire) {
                return Err(io::Error::new(io::ErrorKind::NotConnected, "the VM is retiring"));
            }
            self.vsock_host.listen(port, cb);
            Ok(())
        }

        pub fn connector(&self) -> KvmConnector {
            KvmConnector {
                vsock_host: Arc::clone(&self.vsock_host),
                closing: Arc::clone(&self.closing),
            }
        }

        fn wait_reap_done(done: &ReapDone, timeout: Duration) -> io::Result<()> {
            let deadline = Instant::now() + timeout;
            let mut finished = done.0.lock().unwrap_or_else(|e| e.into_inner());
            while finished.is_none() {
                let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "KVM VM teardown still waiting on host I/O"));
                };
                if rem.is_zero() {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "KVM VM teardown still waiting on host I/O"));
                }
                let (next, res) = done.1.wait_timeout(finished, rem).unwrap_or_else(|e| e.into_inner());
                finished = next;
                if res.timed_out() && finished.is_none() {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "KVM VM teardown still waiting on host I/O"));
                }
            }
            match finished.as_ref() {
                Some(Ok(())) => Ok(()),
                Some(Err(msg)) => Err(io::Error::other(msg.clone())),
                None => Err(io::Error::new(io::ErrorKind::TimedOut, "KVM VM teardown still waiting on host I/O")),
            }
        }

        fn teardown_with_timeout(&mut self, timeout: Duration, release_vm_resources: bool) -> io::Result<()> {
            if self.destroyed {
                if let Some(done) = &self.reap_done {
                    return Self::wait_reap_done(done, timeout);
                }
                return Ok(());
            }
            if release_vm_resources {
                self.destroyed = true;
            }
            self.force_stop();

            if let Some(s) = &self.shared {
                if let Some(blk) = &s.blk {
                    blk.shutdown();
                }
                if let Some(fs) = &s.fs {
                    fs.shutdown();
                }
            }

            let fs_fds = self
                .shared
                .as_ref()
                .and_then(|s| s.fs.as_ref())
                .map(|fs| fs.dev().take_fds_for_close())
                .unwrap_or_default();
            let fs_fds_slot = Arc::new(Mutex::new((!fs_fds.is_empty()).then_some(fs_fds)));
            let (fs_close_thread, fs_close_spawn_failed) =
                if fs_fds_slot.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
                    let guard = self.exit_tracker.track();
                    let slot = Arc::clone(&fs_fds_slot);
                    match thread::Builder::new().name("kiri-kvm-fs-close".into()).spawn(move || {
                        let _guard = guard;
                        let fds = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
                        drop(fds);
                    }) {
                        Ok(h) => (Some(h), false),
                        Err(e) => {
                            eprintln!("[kiri-vmm/kvm] failed to spawn kiri-kvm-fs-close thread: {e}");
                            (None, true)
                        }
                    }
                } else {
                    (None, false)
                };

            let deadline = Instant::now() + timeout;
            let all_exited = self.exit_tracker.wait_zero(deadline);

            let vcpu_threads = std::mem::take(&mut self.vcpu_threads);
            let vsock_thread = self.vsock_thread.take();
            let net_thread = self.net_thread.take();
            let blk_worker = self.shared.as_ref().and_then(|s| s.blk.as_ref()).and_then(AsyncVirtioMmio::take_worker);
            let fs_workers = self
                .shared
                .as_ref()
                .and_then(|s| s.fs.as_ref())
                .map(PooledVirtioMmio::take_workers)
                .unwrap_or_default();
            let net_host = self.net_host.take();
            let shared = self.shared.take();

            if all_exited && !fs_close_spawn_failed {
                for h in vcpu_threads {
                    let _ = h.join();
                }
                if let Some(h) = vsock_thread {
                    let _ = h.join();
                }
                if let Some(h) = net_thread {
                    let _ = h.join();
                }
                if let Some(h) = blk_worker {
                    let _ = h.join();
                }
                for h in fs_workers {
                    let _ = h.join();
                }
                if let Some(h) = fs_close_thread {
                    let _ = h.join();
                }
                drop(net_host);
                drop(shared);
                if release_vm_resources {
                    #[cfg(target_arch = "aarch64")]
                    let gic = self._gic.take();
                    let vm_fd = self._vm_fd.take();
                    let kvm_fd = self._kvm_fd.take();
                    let mem = self.mem.take();
                    #[cfg(target_arch = "aarch64")]
                    drop(gic);
                    drop(vm_fd);
                    drop(kvm_fd);
                    drop(mem);
                }
                return Ok(());
            }

            self.destroyed = true;
            let mem = self.mem.take();
            #[cfg(target_arch = "aarch64")]
            let gic = self._gic.take();
            let vm_fd = self._vm_fd.take();
            let kvm_fd = self._kvm_fd.take();

            let done = Arc::new((Mutex::new(None), Condvar::new()));
            self.reap_done = Some(Arc::clone(&done));
            let fs_fds_keep = Arc::clone(&fs_fds_slot);
            let done_bg = Arc::clone(&done);
            let reap_res = thread::Builder::new().name("kiri-kvm-reap".into()).spawn(move || {
                for h in vcpu_threads {
                    let _ = h.join();
                }
                if let Some(h) = vsock_thread {
                    let _ = h.join();
                }
                if let Some(h) = net_thread {
                    let _ = h.join();
                }
                if let Some(h) = blk_worker {
                    let _ = h.join();
                }
                for h in fs_workers {
                    let _ = h.join();
                }
                if let Some(h) = fs_close_thread {
                    let _ = h.join();
                }
                let fds = fs_fds_slot.lock().unwrap_or_else(|e| e.into_inner()).take();
                drop(fds);
                drop(net_host);
                drop(shared);
                #[cfg(target_arch = "aarch64")]
                drop(gic);
                drop(vm_fd);
                drop(kvm_fd);
                drop(mem);
                let mut f = done_bg.0.lock().unwrap_or_else(|e| e.into_inner());
                *f = Some(Ok(()));
                done_bg.1.notify_all();
            });
            if let Err(e) = reap_res {
                if fs_close_spawn_failed {
                    std::mem::forget(fs_fds_keep);
                }
                let msg = format!("failed to spawn KVM reaper thread: {e}");
                eprintln!("[kiri-vmm/kvm] {msg}");
                let mut f = done.0.lock().unwrap_or_else(|e| e.into_inner());
                *f = Some(Err(msg.clone()));
                done.1.notify_all();
                return Err(io::Error::other(msg));
            }
            drop(fs_fds_keep);
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "KVM VM teardown timed out waiting for blocked host I/O",
            ))
        }
    }

    impl Drop for KvmVm {
        fn drop(&mut self) {
            if !self.destroyed {
                let _ = self.teardown_with_timeout(Duration::from_secs(5), true);
            }
        }
    }
}

#[cfg(target_os = "linux")]
pub use vm::{KvmConnector, KvmShared, KvmVm, is_supported};
