//! Architecture-specific Linux KVM setup and vCPU execution loops (`x86_64`
//! and `aarch64`).

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::ptr;
use std::sync::Arc;
use std::sync::Once;
use std::sync::atomic::Ordering;

use super::KvmShared;
#[cfg(target_arch = "x86_64")]
use super::ffi::{KVM_EXIT_IO, KVM_EXIT_IO_IN, KVM_EXIT_IO_OUT};
use super::ffi::{
    KVM_EXIT_HLT, KVM_EXIT_INTERNAL_ERROR, KVM_EXIT_INTR, KVM_EXIT_MMIO, KVM_EXIT_SHUTDOWN,
    KVM_EXIT_SYSTEM_EVENT, KVM_RUN, KVM_SYSTEM_EVENT_CRASH, KVM_SYSTEM_EVENT_RESET,
    KVM_SYSTEM_EVENT_SHUTDOWN, KvmRun, ioctl_val,
};

static INSTALL_KICK_SIGNAL: Once = Once::new();

extern "C" fn kick_signal_handler(_sig: libc::c_int) {}

/// Installs a process-wide no-op `SIGUSR1` handler (without `SA_RESTART`) so
/// `pthread_kill(tid, SIGUSR1)` interrupts a vCPU blocked in `KVM_RUN`.
pub fn ensure_kick_signal_handler() {
    INSTALL_KICK_SIGNAL.call_once(|| unsafe {
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = kick_signal_handler as *const () as usize;
        sa.sa_flags = 0; // Explicitly omit SA_RESTART so KVM_RUN returns EINTR
        libc::sigemptyset(&mut sa.sa_mask);
        let _ = libc::sigaction(libc::SIGUSR1, &sa, ptr::null_mut());
    });
}

/// Maps `vcpu_fd`'s `kvm_run` shared page and unmaps it cleanly on drop.
pub struct MmappedRun {
    ptr: *mut KvmRun,
    len: usize,
}

// SAFETY: `MmappedRun` is owned exclusively by one vCPU thread; only
// `immediate_exit` (1-byte volatile store) is touched from `request_stop`
// while `VcpuWakeGuard` keeps this thread registered BEFORE `MmappedRun` drops.
unsafe impl Send for MmappedRun {}

impl MmappedRun {
    pub fn new(vcpu_fd: &OwnedFd, mmap_size: usize) -> io::Result<Self> {
        if mmap_size < std::mem::size_of::<KvmRun>() {
            return Err(io::Error::other(format!(
                "KVM_GET_VCPU_MMAP_SIZE ({mmap_size}) smaller than KvmRun"
            )));
        }
        let p = unsafe {
            libc::mmap(
                ptr::null_mut(),
                mmap_size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                vcpu_fd.as_raw_fd(),
                0,
            )
        };
        if p == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { ptr: p.cast::<KvmRun>(), len: mmap_size })
    }

    pub fn immediate_exit_ptr(&self) -> usize {
        // Offset 1 in `struct kvm_run` is `immediate_exit: u8`.
        (self.ptr as usize) + 1
    }

    pub fn run_mut(&mut self) -> &mut KvmRun {
        // SAFETY: valid mmap for the lifetime of `self`.
        unsafe { &mut *self.ptr }
    }
}

impl Drop for MmappedRun {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.ptr.cast(), self.len);
        }
    }
}

/// RAII guard that unregisters `(tid, immediate_exit_ptr)` BEFORE `MmappedRun`
/// drops, even when unwinding from a panic, eliminating any UAF or stale `tid`.
struct VcpuWakeGuard {
    shared: Arc<KvmShared>,
    tid: libc::pthread_t,
}

impl Drop for VcpuWakeGuard {
    fn drop(&mut self) {
        self.shared.unregister_vcpu_wake(self.tid);
    }
}

/// Minimal 16550 COM1 serial port (`0x3f8..=0x3ff`) for early x86_64 kernel
/// boot logs (`console=ttyS0`). Writes bytes to an optional non-blocking fd.
#[cfg(target_arch = "x86_64")]
struct Com1 {
    lcr: u8,
    ier: u8,
    mcr: u8,
    scr: u8,
    dll: u8,
    dlm: u8,
}

#[cfg(target_arch = "x86_64")]
impl Com1 {
    fn new() -> Self {
        Self { lcr: 0, ier: 0, mcr: 0, scr: 0, dll: 0, dlm: 0 }
    }

    fn read(&self, reg: u16) -> u8 {
        let dlab = (self.lcr & 0x80) != 0;
        match reg {
            0 if dlab => self.dll,
            1 if dlab => self.dlm,
            0 => 0,
            1 => self.ier,
            2 => 0x01, // IIR: no interrupt pending
            3 => self.lcr,
            4 => self.mcr,
            5 => 0x60, // LSR: THR empty + transmitter empty
            6 => 0xb0, // MSR: CTS | DSR | DCD
            7 => self.scr,
            _ => 0,
        }
    }

    fn write(&mut self, reg: u16, val: u8, shared: &KvmShared) {
        let dlab = (self.lcr & 0x80) != 0;
        match reg {
            0 if dlab => self.dll = val,
            1 if dlab => self.dlm = val,
            0 => shared.write_serial_byte(val),
            1 => self.ier = val,
            3 => self.lcr = val,
            4 => self.mcr = val,
            7 => self.scr = val,
            _ => {}
        }
    }
}

/// Executes one vCPU loop until `shared.stop` or guest shutdown/error.
pub fn run_vcpu_loop(
    cpu_idx: usize,
    vcpu_fd: OwnedFd,
    mut run: MmappedRun,
    shared: Arc<KvmShared>,
) -> io::Result<()> {
    let tid = unsafe { libc::pthread_self() };
    shared.register_vcpu_wake(tid, run.immediate_exit_ptr());
    // Declared AFTER `run` so `_wake_guard` is guaranteed to drop BEFORE `run`
    // unmaps the `kvm_run` page (including on panic unwind).
    let _wake_guard = VcpuWakeGuard { shared: Arc::clone(&shared), tid };
    #[cfg(target_arch = "x86_64")]
    let mut com1 = Com1::new();

    loop {
        if shared.stop.load(Ordering::Acquire) {
            return Ok(());
        }
        // SAFETY: `vcpu_fd` is owned by this thread for the duration of the loop.
        match unsafe { ioctl_val(vcpu_fd.as_raw_fd(), KVM_RUN, 0) } {
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted || e.kind() == io::ErrorKind::WouldBlock => {
                continue;
            }
            Err(e) => {
                let msg = format!("vCPU {cpu_idx}: KVM_RUN failed: {e}");
                shared.request_stop_with(Some(msg.clone()));
                return Err(io::Error::other(msg));
            }
        }
        if shared.stop.load(Ordering::Acquire) {
            return Ok(());
        }

        let kr = run.run_mut();
        match kr.exit_reason {
            KVM_EXIT_INTR => continue,
            KVM_EXIT_MMIO => {
                let mmio = kr.mmio();
                let len = (mmio.len as usize).min(8);
                if mmio.is_write != 0 {
                    let mut val = 0u64;
                    for (i, &b) in mmio.data[..len].iter().enumerate() {
                        val |= (b as u64) << (i * 8);
                    }
                    shared.handle_mmio_write(mmio.phys_addr, len, val);
                } else {
                    let val = shared.handle_mmio_read(mmio.phys_addr, len);
                    let mut out = [0u8; 8];
                    for (i, slot) in out[..len].iter_mut().enumerate() {
                        *slot = ((val >> (i * 8)) & 0xff) as u8;
                    }
                    kr.set_mmio_data(out);
                }
            }
            #[cfg(target_arch = "x86_64")]
            KVM_EXIT_IO => {
                let io_ev = kr.io();
                let data_base = (kr as *mut KvmRun as *mut u8).wrapping_add(io_ev.data_offset as usize);
                // Bounds check `size > 0` and `data_offset + size * count` against mmap length.
                let total_bytes = (io_ev.size as usize).saturating_mul(io_ev.count as usize);
                if io_ev.size > 0 && (io_ev.data_offset as usize).saturating_add(total_bytes) <= run.len {
                    for i in 0..(io_ev.count as usize) {
                        let ptr = data_base.wrapping_add(i * (io_ev.size as usize));
                        match io_ev.port {
                            0x3f8..=0x3ff => {
                                let reg = io_ev.port - 0x3f8;
                                if io_ev.direction == KVM_EXIT_IO_OUT {
                                    let b = unsafe { *ptr };
                                    com1.write(reg, b, &shared);
                                } else if io_ev.direction == KVM_EXIT_IO_IN {
                                    unsafe { *ptr = com1.read(reg) };
                                }
                            }
                            // i8042 status port (0x64 IN): report input buffer empty (0) so
                            // Linux `kb_wait()` does not spin for seconds before sending 0xfe.
                            0x64 if io_ev.direction == KVM_EXIT_IO_IN => {
                                unsafe { *ptr = 0 };
                            }
                            // i8042 keyboard reset (0x64 <- 0xfe) or PCI reset (0xcf9) -> clean guest poweroff/reboot
                            0x64 if io_ev.direction == KVM_EXIT_IO_OUT && unsafe { *ptr } == 0xfe => {
                                shared.request_stop_with(None);
                                return Ok(());
                            }
                            0xcf9 if io_ev.direction == KVM_EXIT_IO_OUT && (unsafe { *ptr } & 0x04) != 0 => {
                                shared.request_stop_with(None);
                                return Ok(());
                            }
                            _ => {
                                if io_ev.direction == KVM_EXIT_IO_IN {
                                    unsafe { ptr::write_bytes(ptr, 0xff, io_ev.size as usize) };
                                }
                            }
                        }
                    }
                }
            }
            KVM_EXIT_HLT => {
                shared.request_stop_with(None);
                return Ok(());
            }
            KVM_EXIT_SHUTDOWN => {
                // On x86_64, KVM_EXIT_SHUTDOWN signals a triple fault / fatal guest crash
                // (clean poweroff uses i8042 0x64 <- 0xfe via `reboot=k`).
                let msg = format!("vCPU {cpu_idx}: guest shutdown/triple-fault (KVM_EXIT_SHUTDOWN)");
                shared.request_stop_with(Some(msg.clone()));
                return Err(io::Error::other(msg));
            }
            KVM_EXIT_SYSTEM_EVENT => {
                let ev = kr.system_event();
                match ev.type_ {
                    KVM_SYSTEM_EVENT_SHUTDOWN | KVM_SYSTEM_EVENT_RESET => {
                        shared.request_stop_with(None);
                        return Ok(());
                    }
                    KVM_SYSTEM_EVENT_CRASH => {
                        let msg = format!("vCPU {cpu_idx}: guest crashed (KVM_SYSTEM_EVENT_CRASH)");
                        shared.request_stop_with(Some(msg.clone()));
                        return Err(io::Error::other(msg));
                    }
                    other => {
                        let msg = format!("vCPU {cpu_idx}: unexpected KVM_EXIT_SYSTEM_EVENT type={other}");
                        shared.request_stop_with(Some(msg.clone()));
                        return Err(io::Error::other(msg));
                    }
                }
            }
            KVM_EXIT_INTERNAL_ERROR => {
                let msg = format!("vCPU {cpu_idx}: KVM_EXIT_INTERNAL_ERROR");
                shared.request_stop_with(Some(msg.clone()));
                return Err(io::Error::other(msg));
            }
            other => {
                let msg = format!("vCPU {cpu_idx}: unexpected KVM exit reason {other}");
                shared.request_stop_with(Some(msg.clone()));
                return Err(io::Error::other(msg));
            }
        }
    }
}

// ============================================================================
// x86_64 KVM machine setup (IRQCHIP, PIT2, dynamic CPUID2, 64-bit SREGS/REGS)
// ============================================================================

#[cfg(target_arch = "x86_64")]
pub mod x86_64 {
    use super::*;
    use crate::kvm::boot::{X86_BOOT_STACK_ADDR, X86_GDT_ADDR, X86_GDT_LIMIT, X86_PML4_ADDR};
    use crate::kvm::ffi::{
        KVM_CREATE_IRQCHIP, KVM_CREATE_PIT2, KVM_CREATE_VCPU, KVM_GET_SREGS,
        KVM_GET_SUPPORTED_CPUID, KVM_PIT_SPEAKER_DUMMY, KVM_SET_CPUID2,
        KVM_SET_IDENTITY_MAP_ADDR, KVM_SET_REGS, KVM_SET_SREGS, KVM_SET_TSS_ADDR,
        KvmCpuid2Header, KvmCpuidEntry2, KvmDtable, KvmPitConfig, KvmRegs, KvmSegment, KvmSregs,
        ioctl_ptr,
    };

    pub fn init_vm_platform(vm_fd: &OwnedFd) -> io::Result<()> {
        let fd = vm_fd.as_raw_fd();
        unsafe {
            ioctl_val(fd, KVM_SET_TSS_ADDR, 0xfffb_d000)?;
            let mut id_map: u64 = 0xfffb_c000;
            ioctl_ptr(fd, KVM_SET_IDENTITY_MAP_ADDR, &mut id_map)?;
            ioctl_val(fd, KVM_CREATE_IRQCHIP, 0)?;
            let mut pit = KvmPitConfig { flags: KVM_PIT_SPEAKER_DUMMY, pad: [0; 15] };
            ioctl_ptr(fd, KVM_CREATE_PIT2, &mut pit)?;
        }
        Ok(())
    }

    /// Queries `KVM_GET_SUPPORTED_CPUID` using a dynamically sized buffer,
    /// starting at 256 entries and doubling up to 1024 on `E2BIG` so modern
    /// Intel/AMD CPUs with >128 leaves succeed cleanly.
    fn get_supported_cpuid(kvm_fd: &OwnedFd) -> io::Result<Vec<KvmCpuidEntry2>> {
        let mut cap = 256usize;
        loop {
            let mut raw = vec![0u64; 1 + (cap * std::mem::size_of::<KvmCpuidEntry2>()).div_ceil(8)];
            // Header sits in the first 8 bytes (`nent: u32, padding: u32`).
            let hdr_ptr = raw.as_mut_ptr().cast::<KvmCpuid2Header>();
            unsafe {
                (*hdr_ptr).nent = cap as u32;
                (*hdr_ptr).padding = 0;
            }
            match unsafe { ioctl_ptr(kvm_fd.as_raw_fd(), KVM_GET_SUPPORTED_CPUID, hdr_ptr) } {
                Ok(_) => {
                    let count = unsafe { (*hdr_ptr).nent as usize }.min(cap);
                    let entries_ptr = unsafe { raw.as_ptr().add(1).cast::<KvmCpuidEntry2>() };
                    let slice = unsafe { std::slice::from_raw_parts(entries_ptr, count) };
                    return Ok(slice.to_vec());
                }
                Err(e) if e.raw_os_error() == Some(libc::E2BIG) && cap < 1024 => {
                    cap *= 2;
                }
                Err(e) => return Err(e),
            }
        }
    }

    fn set_vcpu_cpuid(vcpu_fd: &OwnedFd, entries: &[KvmCpuidEntry2]) -> io::Result<()> {
        let byte_len = std::mem::size_of_val(entries);
        let mut raw = vec![0u64; 1 + byte_len.div_ceil(8)];
        let hdr_ptr = raw.as_mut_ptr().cast::<KvmCpuid2Header>();
        unsafe {
            (*hdr_ptr).nent = entries.len() as u32;
            (*hdr_ptr).padding = 0;
            let dst = raw.as_mut_ptr().add(1).cast::<KvmCpuidEntry2>();
            ptr::copy_nonoverlapping(entries.as_ptr(), dst, entries.len());
            ioctl_ptr(vcpu_fd.as_raw_fd(), KVM_SET_CPUID2, hdr_ptr)?;
        }
        Ok(())
    }

    pub fn create_and_init_vcpus(
        kvm_fd: &OwnedFd,
        vm_fd: &OwnedFd,
        cpus: usize,
        entry_rip: u64,
        zero_page_rsi: u64,
    ) -> io::Result<Vec<OwnedFd>> {
        let base_entries = get_supported_cpuid(kvm_fd)?;

        let mut vcpus = Vec::with_capacity(cpus);
        for cpu_idx in 0..cpus {
            let raw = unsafe { ioctl_val(vm_fd.as_raw_fd(), KVM_CREATE_VCPU, cpu_idx as u64)? };
            let vcpu_fd = unsafe { OwnedFd::from_raw_fd(raw) };

            let mut entries = base_entries.clone();
            for entry in &mut entries {
                match entry.function {
                    1 => {
                        entry.ebx = (entry.ebx & 0x0000_ffff)
                            | (((cpus as u32) & 0xff) << 16)
                            | (((cpu_idx as u32) & 0xff) << 24);
                        entry.ecx |= 1 << 31; // Hypervisor present
                    }
                    0x0b | 0x1f => {
                        entry.edx = cpu_idx as u32;
                    }
                    _ => {}
                }
            }
            set_vcpu_cpuid(&vcpu_fd, &entries)?;

            if cpu_idx == 0 {
                configure_bsp_long_mode(&vcpu_fd, entry_rip, zero_page_rsi)?;
            }
            vcpus.push(vcpu_fd);
        }
        Ok(vcpus)
    }

    fn configure_bsp_long_mode(vcpu_fd: &OwnedFd, entry_rip: u64, zero_page_rsi: u64) -> io::Result<()> {
        let mut sregs = KvmSregs::default();
        unsafe { ioctl_ptr(vcpu_fd.as_raw_fd(), KVM_GET_SREGS, &mut sregs)? };

        let code_seg = KvmSegment {
            base: 0,
            limit: 0xffff_ffff,
            selector: 0x08,
            type_: 0x0b, // Execute/Read, accessed
            present: 1,
            dpl: 0,
            db: 0,
            s: 1,
            l: 1, // 64-bit long mode
            g: 1,
            avl: 0,
            unusable: 0,
            padding: 0,
        };
        let data_seg = KvmSegment {
            base: 0,
            limit: 0xffff_ffff,
            selector: 0x10,
            type_: 0x03, // Read/Write, accessed
            present: 1,
            dpl: 0,
            db: 1,
            s: 1,
            l: 0,
            g: 1,
            avl: 0,
            unusable: 0,
            padding: 0,
        };
        let tss_seg = KvmSegment {
            base: 0,
            limit: 0x67,
            selector: 0x18,
            type_: 0x0b, // 64-bit busy TSS
            present: 1,
            dpl: 0,
            db: 0,
            s: 0,
            l: 0,
            g: 0,
            avl: 0,
            unusable: 0,
            padding: 0,
        };

        sregs.cs = code_seg;
        sregs.ds = data_seg;
        sregs.es = data_seg;
        sregs.fs = data_seg;
        sregs.gs = data_seg;
        sregs.ss = data_seg;
        sregs.tr = tss_seg;
        sregs.gdt = KvmDtable { base: X86_GDT_ADDR, limit: X86_GDT_LIMIT, padding: [0; 3] };
        sregs.idt = KvmDtable { base: 0, limit: 0, padding: [0; 3] };
        sregs.cr0 = 0x8005_0033; // PG | AM | WP | NE | ET | MP | PE
        sregs.cr3 = X86_PML4_ADDR;
        sregs.cr4 = 0x0000_0020; // PAE
        sregs.efer = 0x0000_0500; // LMA | LME
        unsafe { ioctl_ptr(vcpu_fd.as_raw_fd(), KVM_SET_SREGS, &mut sregs)? };

        let mut regs = KvmRegs {
            rip: entry_rip,
            rsi: zero_page_rsi,
            rsp: X86_BOOT_STACK_ADDR,
            rflags: 0x2,
            ..Default::default()
        };
        unsafe { ioctl_ptr(vcpu_fd.as_raw_fd(), KVM_SET_REGS, &mut regs)? };
        Ok(())
    }
}

// ============================================================================
// aarch64 KVM machine setup (vGICv3/v2, PSCI 0.2, ONE_REG)
// ============================================================================

#[cfg(target_arch = "aarch64")]
pub mod aarch64 {
    use super::*;
    use crate::kvm::boot::{
        ARM64_GICC_BASE, ARM64_GICC_SIZE, ARM64_GICD_BASE, ARM64_GICD_SIZE, ARM64_GICR_BASE,
        ARM64_GICR_STRIDE,
    };
    use crate::kvm::ffi::{
        ARM64_CORE_REG_PC, ARM64_CORE_REG_PSTATE, ARM64_CORE_REG_X0, KVM_ARM_PREFERRED_TARGET,
        KVM_ARM_VCPU_INIT, KVM_ARM_VCPU_POWER_OFF, KVM_ARM_VCPU_PSCI_0_2, KVM_CREATE_DEVICE,
        KVM_CREATE_VCPU, KVM_DEV_ARM_VGIC_CTRL_INIT, KVM_DEV_ARM_VGIC_GRP_ADDR,
        KVM_DEV_ARM_VGIC_GRP_CTRL, KVM_DEV_ARM_VGIC_GRP_NR_IRQS, KVM_DEV_TYPE_ARM_VGIC_V2,
        KVM_DEV_TYPE_ARM_VGIC_V3, KVM_SET_DEVICE_ATTR, KVM_SET_ONE_REG,
        KVM_VGIC_V2_ADDR_TYPE_CPU, KVM_VGIC_V2_ADDR_TYPE_DIST, KVM_VGIC_V3_ADDR_TYPE_DIST,
        KVM_VGIC_V3_ADDR_TYPE_REDIST, KvmCreateDevice, KvmDeviceAttr, KvmOneReg, KvmVcpuInit,
        ioctl_ptr,
    };

    pub struct ArmGic {
        pub _fd: OwnedFd,
        pub is_v3: bool,
        pub gicd_base: u64,
        pub gicd_size: u64,
        pub gicr_base: u64,
        pub gicr_size: u64,
        pub gicc_base: u64,
        pub gicc_size: u64,
    }

    /// Creates all ARM64 vCPUs and initializes the in-kernel vGIC (v3 with v2
    /// fallback) so the caller can emit an FDT matching the actual GIC version
    /// before calling `set_bsp_boot_regs`.
    pub fn create_vcpus_and_vgic(vm_fd: &OwnedFd, cpus: usize) -> io::Result<(Vec<OwnedFd>, ArmGic)> {
        let mut preferred = KvmVcpuInit::default();
        unsafe { ioctl_ptr(vm_fd.as_raw_fd(), KVM_ARM_PREFERRED_TARGET, &mut preferred)? };

        let mut vcpus = Vec::with_capacity(cpus);
        for cpu_idx in 0..cpus {
            let raw = unsafe { ioctl_val(vm_fd.as_raw_fd(), KVM_CREATE_VCPU, cpu_idx as u64)? };
            let vcpu_fd = unsafe { OwnedFd::from_raw_fd(raw) };

            let mut init = preferred;
            init.features[0] |= 1 << KVM_ARM_VCPU_PSCI_0_2;
            if cpu_idx > 0 {
                init.features[0] |= 1 << KVM_ARM_VCPU_POWER_OFF;
            }
            unsafe { ioctl_ptr(vcpu_fd.as_raw_fd(), KVM_ARM_VCPU_INIT, &mut init)? };
            vcpus.push(vcpu_fd);
        }

        let gic = create_vgic(vm_fd, cpus)?;
        Ok((vcpus, gic))
    }

    pub fn set_bsp_boot_regs(vcpu0: &OwnedFd, kernel_gpa: u64, fdt_gpa: u64) -> io::Result<()> {
        set_one_reg(vcpu0, ARM64_CORE_REG_PSTATE, 0x3c5)?; // EL1h, DAIF masked
        set_one_reg(vcpu0, ARM64_CORE_REG_PC, kernel_gpa)?;
        set_one_reg(vcpu0, ARM64_CORE_REG_X0, fdt_gpa)?;
        Ok(())
    }

    fn set_one_reg(vcpu_fd: &OwnedFd, id: u64, mut val: u64) -> io::Result<()> {
        let mut req = KvmOneReg { id, addr: (&mut val as *mut u64) as u64 };
        unsafe { ioctl_ptr(vcpu_fd.as_raw_fd(), KVM_SET_ONE_REG, &mut req)? };
        Ok(())
    }

    fn create_vgic(vm_fd: &OwnedFd, cpus: usize) -> io::Result<ArmGic> {
        let mut dev = KvmCreateDevice { type_: KVM_DEV_TYPE_ARM_VGIC_V3, fd: 0, flags: 0 };
        let is_v3 = match unsafe { ioctl_ptr(vm_fd.as_raw_fd(), KVM_CREATE_DEVICE, &mut dev) } {
            Ok(_) => true,
            Err(_) => {
                dev = KvmCreateDevice { type_: KVM_DEV_TYPE_ARM_VGIC_V2, fd: 0, flags: 0 };
                unsafe { ioctl_ptr(vm_fd.as_raw_fd(), KVM_CREATE_DEVICE, &mut dev)? };
                false
            }
        };
        let gic_fd = unsafe { OwnedFd::from_raw_fd(dev.fd as libc::c_int) };
        let gicr_size = ARM64_GICR_STRIDE * (cpus.max(1) as u64);

        let mut nr_irqs: u32 = 128;
        set_dev_attr(
            &gic_fd,
            KVM_DEV_ARM_VGIC_GRP_NR_IRQS,
            0,
            (&mut nr_irqs as *mut u32) as u64,
        )?;

        if is_v3 {
            let mut dist = ARM64_GICD_BASE;
            let mut redist = ARM64_GICR_BASE;
            set_dev_attr(&gic_fd, KVM_DEV_ARM_VGIC_GRP_ADDR, KVM_VGIC_V3_ADDR_TYPE_DIST, (&mut dist as *mut u64) as u64)?;
            set_dev_attr(&gic_fd, KVM_DEV_ARM_VGIC_GRP_ADDR, KVM_VGIC_V3_ADDR_TYPE_REDIST, (&mut redist as *mut u64) as u64)?;
        } else {
            let mut dist = ARM64_GICD_BASE;
            let mut cpu_if = ARM64_GICC_BASE;
            set_dev_attr(&gic_fd, KVM_DEV_ARM_VGIC_GRP_ADDR, KVM_VGIC_V2_ADDR_TYPE_DIST, (&mut dist as *mut u64) as u64)?;
            set_dev_attr(&gic_fd, KVM_DEV_ARM_VGIC_GRP_ADDR, KVM_VGIC_V2_ADDR_TYPE_CPU, (&mut cpu_if as *mut u64) as u64)?;
        }

        set_dev_attr(&gic_fd, KVM_DEV_ARM_VGIC_GRP_CTRL, KVM_DEV_ARM_VGIC_CTRL_INIT, 0)?;

        Ok(ArmGic {
            _fd: gic_fd,
            is_v3,
            gicd_base: ARM64_GICD_BASE,
            gicd_size: ARM64_GICD_SIZE,
            gicr_base: ARM64_GICR_BASE,
            gicr_size,
            gicc_base: ARM64_GICC_BASE,
            gicc_size: ARM64_GICC_SIZE,
        })
    }

    fn set_dev_attr(fd: &OwnedFd, group: u32, attr: u64, addr: u64) -> io::Result<()> {
        let mut req = KvmDeviceAttr { flags: 0, group, attr, addr };
        unsafe { ioctl_ptr(fd.as_raw_fd(), KVM_SET_DEVICE_ATTR, &mut req)? };
        Ok(())
    }
}
