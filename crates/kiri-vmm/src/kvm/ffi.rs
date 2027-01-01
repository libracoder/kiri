//! Pure-Rust Linux `/dev/kvm` UAPI ioctl constants, ABI structs, and
//! `KvmIrqSink` implementing `hvf::virtio::IrqSink`.
//!
//! Covers both `x86_64` and `aarch64` Linux hosts with zero external crate
//! dependencies beyond `libc`.

#![allow(dead_code)]

#[cfg(target_os = "linux")]
use std::io;
#[cfg(target_os = "linux")]
use std::os::fd::{AsRawFd, OwnedFd};
#[cfg(target_os = "linux")]
use std::sync::Arc;
#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(target_os = "linux")]
use crate::hvf::virtio::IrqSink;

pub const KVM_API_VERSION: i32 = 12;

const KVMIO: u32 = 0xAE;
const IOC_NONE: u32 = 0;
const IOC_WRITE: u32 = 1;
const IOC_READ: u32 = 2;

const fn ioc(dir: u32, ty: u32, nr: u32, size: usize) -> u32 {
    (dir << 30) | ((size as u32) << 16) | (ty << 8) | nr
}

const fn kvm_io(nr: u32) -> u32 {
    ioc(IOC_NONE, KVMIO, nr, 0)
}

const fn kvm_ior<T>(nr: u32) -> u32 {
    ioc(IOC_READ, KVMIO, nr, std::mem::size_of::<T>())
}

const fn kvm_iow<T>(nr: u32) -> u32 {
    ioc(IOC_WRITE, KVMIO, nr, std::mem::size_of::<T>())
}

const fn kvm_iowr<T>(nr: u32) -> u32 {
    ioc(IOC_READ | IOC_WRITE, KVMIO, nr, std::mem::size_of::<T>())
}

// System ioctls (on `/dev/kvm`)
pub const KVM_GET_API_VERSION: u32 = kvm_io(0x00);
pub const KVM_CREATE_VM: u32 = kvm_io(0x01);
pub const KVM_CHECK_EXTENSION: u32 = kvm_io(0x03);
pub const KVM_GET_VCPU_MMAP_SIZE: u32 = kvm_io(0x04);
pub const KVM_GET_SUPPORTED_CPUID: u32 = kvm_iowr::<KvmCpuid2Header>(0x05);

// Capabilities (`KVM_CHECK_EXTENSION`)
pub const KVM_CAP_IRQCHIP: u64 = 0;
pub const KVM_CAP_USER_MEMORY: u64 = 3;
pub const KVM_CAP_EXT_CPUID: u64 = 7;
pub const KVM_CAP_NR_VCPUS: u64 = 9;
pub const KVM_CAP_MAX_VCPUS: u64 = 66;
pub const KVM_CAP_ARM_PSCI_0_2: u64 = 102;
pub const KVM_CAP_ARM_VM_IPA_SIZE: u64 = 165;

// VM ioctls (on VM fd)
pub const KVM_CREATE_VCPU: u32 = kvm_io(0x41);
pub const KVM_SET_USER_MEMORY_REGION: u32 = kvm_iow::<KvmUserspaceMemoryRegion>(0x46);
pub const KVM_SET_TSS_ADDR: u32 = kvm_io(0x47);
pub const KVM_SET_IDENTITY_MAP_ADDR: u32 = kvm_iow::<u64>(0x48);
pub const KVM_CREATE_IRQCHIP: u32 = kvm_io(0x60);
pub const KVM_IRQ_LINE: u32 = kvm_iow::<KvmIrqLevel>(0x61);
pub const KVM_CREATE_PIT2: u32 = kvm_iow::<KvmPitConfig>(0x77);
pub const KVM_CREATE_DEVICE: u32 = kvm_iowr::<KvmCreateDevice>(0xE0);
pub const KVM_ARM_PREFERRED_TARGET: u32 = kvm_ior::<KvmVcpuInit>(0xAF);

// Device ioctls (on device fd)
pub const KVM_SET_DEVICE_ATTR: u32 = kvm_iow::<KvmDeviceAttr>(0xE1);

// vCPU ioctls (on vCPU fd)
pub const KVM_RUN: u32 = kvm_io(0x80);
pub const KVM_GET_REGS: u32 = kvm_ior::<KvmRegs>(0x81);
pub const KVM_SET_REGS: u32 = kvm_iow::<KvmRegs>(0x82);
pub const KVM_GET_SREGS: u32 = kvm_ior::<KvmSregs>(0x83);
pub const KVM_SET_SREGS: u32 = kvm_iow::<KvmSregs>(0x84);
pub const KVM_SET_CPUID2: u32 = kvm_iow::<KvmCpuid2Header>(0x90);
pub const KVM_SET_MP_STATE: u32 = kvm_iow::<KvmMpState>(0x99);
pub const KVM_GET_ONE_REG: u32 = kvm_iow::<KvmOneReg>(0xAB);
pub const KVM_SET_ONE_REG: u32 = kvm_iow::<KvmOneReg>(0xAC);
pub const KVM_ARM_VCPU_INIT: u32 = kvm_iow::<KvmVcpuInit>(0xAE);

// `kvm_run::exit_reason`
pub const KVM_EXIT_UNKNOWN: u32 = 0;
pub const KVM_EXIT_IO: u32 = 2;
pub const KVM_EXIT_HLT: u32 = 5;
pub const KVM_EXIT_MMIO: u32 = 6;
pub const KVM_EXIT_SHUTDOWN: u32 = 8;
pub const KVM_EXIT_FAIL_ENTRY: u32 = 9;
pub const KVM_EXIT_INTR: u32 = 10;
pub const KVM_EXIT_INTERNAL_ERROR: u32 = 17;
pub const KVM_EXIT_SYSTEM_EVENT: u32 = 24;

pub const KVM_EXIT_IO_IN: u8 = 0;
pub const KVM_EXIT_IO_OUT: u8 = 1;

pub const KVM_SYSTEM_EVENT_SHUTDOWN: u32 = 1;
pub const KVM_SYSTEM_EVENT_RESET: u32 = 2;
pub const KVM_SYSTEM_EVENT_CRASH: u32 = 3;

// x86_64 PIT2 flags
pub const KVM_PIT_SPEAKER_DUMMY: u32 = 1;

// ARM64 vGIC device constants
pub const KVM_DEV_TYPE_ARM_VGIC_V2: u32 = 5;
pub const KVM_DEV_TYPE_ARM_VGIC_V3: u32 = 7;
pub const KVM_DEV_ARM_VGIC_GRP_ADDR: u32 = 0;
pub const KVM_DEV_ARM_VGIC_GRP_NR_IRQS: u32 = 3;
pub const KVM_DEV_ARM_VGIC_GRP_CTRL: u32 = 4;
pub const KVM_VGIC_V2_ADDR_TYPE_DIST: u64 = 0;
pub const KVM_VGIC_V2_ADDR_TYPE_CPU: u64 = 1;
pub const KVM_VGIC_V3_ADDR_TYPE_DIST: u64 = 2;
pub const KVM_VGIC_V3_ADDR_TYPE_REDIST: u64 = 3;
pub const KVM_DEV_ARM_VGIC_CTRL_INIT: u64 = 0;

// ARM64 vCPU init feature bit indices
pub const KVM_ARM_VCPU_POWER_OFF: u32 = 0;
pub const KVM_ARM_VCPU_PSCI_0_2: u32 = 2;

// ARM64 `KVM_IRQ_LINE` SPI encoding: `(type=1 << 24) | intid` (INTID >= 32)
pub const KVM_ARM_IRQ_TYPE_SPI: u32 = 1;
pub const KVM_ARM_IRQ_TYPE_SHIFT: u32 = 24;

// ARM64 `KVM_SET_ONE_REG` core register IDs
const KVM_REG_ARM64: u64 = 0x6000_0000_0000_0000;
const KVM_REG_SIZE_U64: u64 = 0x0030_0000_0000_0000;
const KVM_REG_ARM_CORE: u64 = 0x0010_0000;
pub const ARM64_CORE_REG_X0: u64 = KVM_REG_ARM64 | KVM_REG_SIZE_U64 | KVM_REG_ARM_CORE;
pub const ARM64_CORE_REG_PC: u64 = KVM_REG_ARM64 | KVM_REG_SIZE_U64 | KVM_REG_ARM_CORE | 0x40;
pub const ARM64_CORE_REG_PSTATE: u64 = KVM_REG_ARM64 | KVM_REG_SIZE_U64 | KVM_REG_ARM_CORE | 0x42;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct KvmUserspaceMemoryRegion {
    pub slot: u32,
    pub flags: u32,
    pub guest_phys_addr: u64,
    pub memory_size: u64,
    pub userspace_addr: u64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct KvmIrqLevel {
    pub irq: u32,
    pub level: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct KvmPitConfig {
    pub flags: u32,
    pub pad: [u32; 15],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct KvmCreateDevice {
    pub type_: u32,
    pub fd: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct KvmDeviceAttr {
    pub flags: u32,
    pub group: u32,
    pub attr: u64,
    pub addr: u64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct KvmVcpuInit {
    pub target: u32,
    pub features: [u32; 7],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct KvmOneReg {
    pub id: u64,
    pub addr: u64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct KvmMpState {
    pub mp_state: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct KvmRegs {
    pub rax: u64,
    pub rbx: u64,
    pub rcx: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub rsp: u64,
    pub rbp: u64,
    pub r8: u64,
    pub r9: u64,
    pub r10: u64,
    pub r11: u64,
    pub r12: u64,
    pub r13: u64,
    pub r14: u64,
    pub r15: u64,
    pub rip: u64,
    pub rflags: u64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct KvmSegment {
    pub base: u64,
    pub limit: u32,
    pub selector: u16,
    pub type_: u8,
    pub present: u8,
    pub dpl: u8,
    pub db: u8,
    pub s: u8,
    pub l: u8,
    pub g: u8,
    pub avl: u8,
    pub unusable: u8,
    pub padding: u8,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct KvmDtable {
    pub base: u64,
    pub limit: u16,
    pub padding: [u16; 3],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct KvmSregs {
    pub cs: KvmSegment,
    pub ds: KvmSegment,
    pub es: KvmSegment,
    pub fs: KvmSegment,
    pub gs: KvmSegment,
    pub ss: KvmSegment,
    pub tr: KvmSegment,
    pub ldt: KvmSegment,
    pub gdt: KvmDtable,
    pub idt: KvmDtable,
    pub cr0: u64,
    pub cr2: u64,
    pub cr3: u64,
    pub cr4: u64,
    pub cr8: u64,
    pub efer: u64,
    pub apic_base: u64,
    pub interrupt_bitmap: [u64; 4],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct KvmCpuid2Header {
    pub nent: u32,
    pub padding: u32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct KvmCpuidEntry2 {
    pub function: u32,
    pub index: u32,
    pub flags: u32,
    pub eax: u32,
    pub ebx: u32,
    pub ecx: u32,
    pub edx: u32,
    pub padding: [u32; 3],
}

/// Fixed-capacity `struct kvm_cpuid2` buffer suitable for `KVM_GET_SUPPORTED_CPUID`
/// and `KVM_SET_CPUID2`.
#[repr(C)]
pub struct KvmCpuid2Buf<const N: usize> {
    pub nent: u32,
    pub padding: u32,
    pub entries: [KvmCpuidEntry2; N],
}

impl<const N: usize> Default for KvmCpuid2Buf<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> KvmCpuid2Buf<N> {
    pub fn new() -> Self {
        Self {
            nent: N as u32,
            padding: 0,
            entries: [KvmCpuidEntry2::default(); N],
        }
    }
}

/// Leading layout of Linux `struct kvm_run` (offset 0..288).
#[repr(C)]
pub struct KvmRun {
    pub request_interrupt_window: u8,
    pub immediate_exit: u8,
    pub padding1: [u8; 6],
    pub exit_reason: u32,
    pub ready_for_interrupt_injection: u8,
    pub if_flag: u8,
    pub flags: u16,
    pub cr8: u64,
    pub apic_base: u64,
    pub exit_data: [u8; 256],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct KvmRunIo {
    pub direction: u8,
    pub size: u8,
    pub port: u16,
    pub count: u32,
    pub data_offset: u64,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct KvmRunMmio {
    pub phys_addr: u64,
    pub data: [u8; 8],
    pub len: u32,
    pub is_write: u8,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct KvmRunSystemEvent {
    pub type_: u32,
    pub ndata: u32,
}

impl KvmRun {
    /// Reads the `io` union member after `KVM_EXIT_IO`.
    pub fn io(&self) -> KvmRunIo {
        // SAFETY: `exit_data` is 256 bytes, 8-byte aligned inside `KvmRun`.
        unsafe { std::ptr::read_unaligned(self.exit_data.as_ptr().cast::<KvmRunIo>()) }
    }

    /// Reads the `mmio` union member after `KVM_EXIT_MMIO`.
    pub fn mmio(&self) -> KvmRunMmio {
        // SAFETY: `exit_data` is 256 bytes, 8-byte aligned inside `KvmRun`.
        unsafe { std::ptr::read_unaligned(self.exit_data.as_ptr().cast::<KvmRunMmio>()) }
    }

    /// Writes `data` back into `mmio.data` for a `KVM_EXIT_MMIO` read.
    pub fn set_mmio_data(&mut self, data: [u8; 8]) {
        // `mmio.data` starts at offset 8 inside `KvmRunMmio` (after `phys_addr: u64`).
        self.exit_data[8..16].copy_from_slice(&data);
    }

    /// Reads the `system_event` union header after `KVM_EXIT_SYSTEM_EVENT`.
    pub fn system_event(&self) -> KvmRunSystemEvent {
        // SAFETY: `exit_data` is 256 bytes, 8-byte aligned inside `KvmRun`.
        unsafe { std::ptr::read_unaligned(self.exit_data.as_ptr().cast::<KvmRunSystemEvent>()) }
    }
}

/// Encodes a KVM `KVM_IRQ_LINE` irq number for either ARM64 SPI or x86_64 GSI.
#[inline]
pub const fn encode_kvm_irq_line(irq: u32, arm64_spi: bool) -> u32 {
    if arm64_spi {
        (KVM_ARM_IRQ_TYPE_SPI << KVM_ARM_IRQ_TYPE_SHIFT) | ((32 + irq) & 0xffff)
    } else {
        irq
    }
}

#[cfg(target_os = "linux")]
#[cfg(target_env = "musl")]
pub type IoctlReq = libc::c_int;
#[cfg(target_os = "linux")]
#[cfg(not(target_env = "musl"))]
pub type IoctlReq = libc::c_ulong;

/// Invokes a KVM ioctl with a scalar integer argument.
///
/// # Safety
/// `fd` must be a valid open KVM system, VM, device, or vCPU descriptor and
/// `req`/`arg` must uphold the corresponding Linux KVM ioctl contract.
#[cfg(target_os = "linux")]
pub unsafe fn ioctl_val(fd: libc::c_int, req: u32, arg: u64) -> io::Result<i32> {
    let rc = unsafe { libc::ioctl(fd, req as IoctlReq, arg as libc::c_ulong) };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(rc)
    }
}

/// Invokes a KVM ioctl passing a pointer to a `#[repr(C)]` request struct.
///
/// # Safety
/// `fd` must be a valid open KVM descriptor and `arg` must point to a properly
/// aligned, valid `T` matching the ioctl's Linux KVM ABI layout.
#[cfg(target_os = "linux")]
pub unsafe fn ioctl_ptr<T>(fd: libc::c_int, req: u32, arg: *mut T) -> io::Result<i32> {
    let rc = unsafe { libc::ioctl(fd, req as IoctlReq, arg) };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(rc)
    }
}

#[cfg(target_os = "linux")]
pub struct KvmIrqSink {
    vm_fd: Arc<OwnedFd>,
    irq_line: u32,
    errors: AtomicU64,
}

#[cfg(target_os = "linux")]
impl KvmIrqSink {
    pub fn new(vm_fd: Arc<OwnedFd>, irq_line: u32) -> Self {
        Self { vm_fd, irq_line, errors: AtomicU64::new(0) }
    }
}

#[cfg(target_os = "linux")]
impl IrqSink for KvmIrqSink {
    fn set_level(&self, level: bool) {
        let mut req = KvmIrqLevel {
            irq: self.irq_line,
            level: u32::from(level),
        };
        // SAFETY: `vm_fd` is owned by `Arc<OwnedFd>` and kept alive as long as
        // this sink exists; `req` is a valid `KvmIrqLevel`.
        if let Err(e) = unsafe { ioctl_ptr(self.vm_fd.as_raw_fd(), KVM_IRQ_LINE, &mut req) } {
            let n = self.errors.fetch_add(1, Ordering::Relaxed);
            if n < 5 {
                eprintln!(
                    "[kiri-vmm/kvm] KVM_IRQ_LINE(irq={:#x}, level={level}) failed: {e}",
                    self.irq_line
                );
            }
        }
    }
}

/// Checks if `KvmRun` or ioctl ABI sizes match Linux kernel UAPI.
#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;

    #[test]
    fn kvm_abi_struct_sizes_and_ioctls_match_linux_uapi() {
        assert_eq!(size_of::<KvmUserspaceMemoryRegion>(), 32);
        assert_eq!(size_of::<KvmIrqLevel>(), 8);
        assert_eq!(size_of::<KvmPitConfig>(), 64);
        assert_eq!(size_of::<KvmCreateDevice>(), 12);
        assert_eq!(size_of::<KvmDeviceAttr>(), 24);
        assert_eq!(size_of::<KvmVcpuInit>(), 32);
        assert_eq!(size_of::<KvmOneReg>(), 16);
        assert_eq!(size_of::<KvmMpState>(), 4);
        assert_eq!(size_of::<KvmRegs>(), 144);
        assert_eq!(size_of::<KvmSegment>(), 24);
        assert_eq!(size_of::<KvmDtable>(), 16);
        assert_eq!(size_of::<KvmSregs>(), 312);
        assert_eq!(size_of::<KvmCpuid2Header>(), 8);
        assert_eq!(size_of::<KvmCpuidEntry2>(), 40);
        assert_eq!(size_of::<KvmRun>(), 288);

        // Spot-check canonical Linux ioctl numbers.
        assert_eq!(KVM_GET_API_VERSION, 0xae00);
        assert_eq!(KVM_CREATE_VM, 0xae01);
        assert_eq!(KVM_GET_VCPU_MMAP_SIZE, 0xae04);
        assert_eq!(KVM_SET_USER_MEMORY_REGION, 0x4020_ae46);
        assert_eq!(KVM_IRQ_LINE, 0x4008_ae61);
        assert_eq!(KVM_CREATE_PIT2, 0x4040_ae77);
        assert_eq!(KVM_RUN, 0xae80);
        assert_eq!(KVM_GET_REGS, 0x8090_ae81);
        assert_eq!(KVM_SET_REGS, 0x4090_ae82);
        assert_eq!(KVM_GET_SREGS, 0x8138_ae83);
        assert_eq!(KVM_SET_SREGS, 0x4138_ae84);
        assert_eq!(KVM_CREATE_DEVICE, 0xc00c_aee0);
        assert_eq!(KVM_SET_DEVICE_ATTR, 0x4018_aee1);
        assert_eq!(KVM_DEV_ARM_VGIC_GRP_ADDR, 0);
        assert_eq!(KVM_DEV_ARM_VGIC_GRP_NR_IRQS, 3);
        assert_eq!(KVM_DEV_ARM_VGIC_GRP_CTRL, 4);

        // ARM64 SPI 16 -> INTID 48 with type=1 in bits 24..31.
        assert_eq!(encode_kvm_irq_line(16, true), 0x0100_0030);
        // x86_64 GSI 5 -> 5.
        assert_eq!(encode_kvm_irq_line(5, false), 5);
    }
}
