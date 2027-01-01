//! Pure-Rust guest kernel & memory-layout builders for Linux KVM (`x86_64`
//! `bzImage` + 64-bit identity page tables + E820 + MPTable, and `aarch64`
//! Linux `Image` + FDT).
//!
//! Kept OS-independent so all layout, header, E820, page-table, MPTable, and
//! `virtio_mmio.device=` cmdline invariants are unit-tested on macOS as well
//! as Linux.

#![allow(dead_code)]

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;

use crate::hvf::mem::{GuestMemory, X86_HIGH_MEM_BASE, X86_LOW_MEM_LIMIT};

// x86_64 fixed low-memory layout (all below 1 MiB)
pub const X86_GDT_ADDR: u64 = 0x0500;
pub const X86_GDT_LIMIT: u16 = 39; // 5 x 8-byte descriptors (40 bytes)
pub const X86_ZERO_PAGE_ADDR: u64 = 0x7000;
pub const X86_BOOT_STACK_ADDR: u64 = 0x8ff0;
pub const X86_PML4_ADDR: u64 = 0x9000;
pub const X86_PDPT_ADDR: u64 = 0xa000;
pub const X86_PD0_ADDR: u64 = 0xb000; // 4 consecutive pages (0xb000..0xf000) -> 4 GiB identity map
pub const X86_CMDLINE_ADDR: u64 = 0x20000;
pub const X86_CMDLINE_MAX: usize = 4096;
/// Reserved EBDA window `[0x9e000, 0xa0000)` (8 KiB):
/// - `PCMP` configuration table at `0x9e000` (up to 7 KiB, fits 254 vCPUs)
/// - `_MP_` floating pointer at `0x9fc00` (16 bytes, scanned first by Linux `mpparse.c`)
pub const X86_EBDA_RESERVED_START: u64 = 0x9e000;
pub const X86_EBDA_RESERVED_SIZE: u64 = 0x2000;
pub const X86_MPTABLE_CFG_ADDR: u64 = 0x9e000;
pub const X86_MPTABLE_CFG_MAX: usize = 0x1c00;
pub const X86_MPTABLE_FP_ADDR: u64 = 0x9fc00;
pub const X86_KERNEL_LOAD_ADDR: u64 = 0x0010_0000; // 1 MiB
pub const X86_STARTUP_64_OFFSET: u64 = 0x200;

pub const X86_VIRTIO_MMIO_BASE: u64 = 0xd000_0000;
pub const X86_VIRTIO_MMIO_STRIDE: u64 = 0x1000;
pub const X86_VIRTIO_IRQ_BASE: u32 = 5;
pub const X86_IOAPIC_ADDR: u32 = 0xfec0_0000;
pub const X86_LAPIC_ADDR: u32 = 0xfee0_0000;

// ARM64 layout (matching HVF / QEMU virt)
pub const ARM64_RAM_BASE: u64 = 0x8000_0000;
pub const ARM64_GICD_BASE: u64 = 0x0800_0000;
pub const ARM64_GICD_SIZE: u64 = 0x0001_0000;
pub const ARM64_GICR_BASE: u64 = 0x080a_0000;
pub const ARM64_GICR_STRIDE: u64 = 0x0002_0000;
pub const ARM64_GICC_BASE: u64 = 0x0801_0000;
pub const ARM64_GICC_SIZE: u64 = 0x0001_0000;
pub const ARM64_VIRTIO_MMIO_BASE: u64 = 0x0a00_0000;
pub const ARM64_VIRTIO_MMIO_STRIDE: u64 = 0x200;

pub const fn align_up(v: u64, align: u64) -> u64 {
    if align <= 1 {
        return v;
    }
    (v + align - 1) & !(align - 1)
}

pub const fn checked_align_up(v: u64, align: u64) -> Option<u64> {
    if align <= 1 {
        return Some(v);
    }
    match v.checked_add(align - 1) {
        Some(sum) => Some(sum & !(align - 1)),
        None => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct X86VirtioMmioSpec {
    pub base: u64,
    pub size: u64,
    pub gsi: u32,
}

/// Appends Linux `virtio_mmio.device=<size>@<base>:<irq>` arguments for each
/// Virtio-MMIO device slot and ensures `reboot=k` is present so `kiri-init`
/// can power off an ACPI-free x86_64 KVM guest immediately via i8042 `0x64`.
pub fn build_x86_cmdline(base_cmdline: &str, slots: &[X86VirtioMmioSpec]) -> String {
    let mut out = String::from(base_cmdline.trim());
    if !out.split_whitespace().any(|w| w.starts_with("reboot=")) {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str("reboot=k");
    }
    for s in slots {
        if !out.is_empty() {
            out.push(' ');
        }
        if s.size % 1024 == 0 {
            out.push_str(&format!("virtio_mmio.device={}K@{:#x}:{}", s.size / 1024, s.base, s.gsi));
        } else {
            out.push_str(&format!("virtio_mmio.device={}@{:#x}:{}", s.size, s.base, s.gsi));
        }
    }
    out
}

/// Parsed fields from an x86_64 Linux `bzImage` setup header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BzImageHeader {
    pub setup_sects: usize,
    pub payload_offset: usize,
    pub boot_protocol: u16,
    pub relocatable: bool,
    pub kernel_alignment: u64,
    pub initrd_addr_max: u64,
    pub cmdline_size: usize,
    pub pref_address: u64,
    pub init_size: u64,
}

/// Validates and parses an x86_64 Linux `bzImage` header (protocol >= 2.06)
/// from the full image slice.
pub fn parse_bzimage_header(kernel: &[u8]) -> io::Result<BzImageHeader> {
    parse_bzimage_header_with_len(kernel, kernel.len())
}

/// Validates and parses an x86_64 Linux `bzImage` header (protocol >= 2.06)
/// from at least the first `0x268` bytes plus the total file length.
pub fn parse_bzimage_header_with_len(kernel: &[u8], total_len: usize) -> io::Result<BzImageHeader> {
    if kernel.len() < 0x268 || total_len < 0x268 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "x86_64 bzImage too small"));
    }
    if &kernel[0x202..0x206] != b"HdrS" {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "kernel is not a Linux bzImage (missing HdrS magic)"));
    }
    let boot_protocol = u16::from_le_bytes(kernel[0x206..0x208].try_into().unwrap());
    if boot_protocol < 0x0206 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unsupported Linux boot protocol {boot_protocol:#06x} (need >= 0x0206)"),
        ));
    }
    let setup_sects = match kernel[0x1f1] {
        0 => 4usize,
        n => n as usize,
    };
    let payload_offset = (setup_sects + 1) * 512;
    if payload_offset >= total_len {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bzImage setup_sects exceeds file length"));
    }
    let initrd_addr_max = match u32::from_le_bytes(kernel[0x22c..0x230].try_into().unwrap()) {
        0 => 0x37ff_ffffu64,
        v => u64::from(v),
    };
    let kernel_alignment = match u32::from_le_bytes(kernel[0x230..0x234].try_into().unwrap()) {
        0 => 0x20_0000u64,
        v => u64::from(v),
    };
    let relocatable = kernel[0x234] != 0;
    let cmdline_size = u32::from_le_bytes(kernel[0x238..0x23c].try_into().unwrap()) as usize;
    let pref_address = if boot_protocol >= 0x020a {
        u64::from_le_bytes(kernel[0x258..0x260].try_into().unwrap())
    } else {
        X86_KERNEL_LOAD_ADDR
    };
    let payload_len = (total_len - payload_offset) as u64;
    let init_size = if boot_protocol >= 0x020a {
        u32::from_le_bytes(kernel[0x260..0x264].try_into().unwrap()) as u64
    } else {
        payload_len.saturating_mul(3)
    };
    Ok(BzImageHeader {
        setup_sects,
        payload_offset,
        boot_protocol,
        relocatable,
        kernel_alignment,
        initrd_addr_max,
        cmdline_size,
        pref_address: if pref_address == 0 { X86_KERNEL_LOAD_ADDR } else { pref_address },
        init_size: init_size.max(payload_len),
    })
}

/// Computes the initrd load address at the top of usable low RAM, verifying it
/// stays completely outside the decompressed kernel's `[load/pref, +init_size)`
/// window and below `initrd_addr_max`.
pub fn compute_x86_initrd_addr(
    hdr: &BzImageHeader,
    kernel_load_addr: u64,
    initrd_len: u64,
    ram_size: u64,
) -> io::Result<u64> {
    let low_ram_end = ram_size.min(X86_LOW_MEM_LIMIT);
    let max_end = low_ram_end.min(hdr.initrd_addr_max.saturating_add(1));
    if initrd_len > max_end {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "initramfs ({} MiB) exceeds usable low RAM ceiling ({} MiB)",
                initrd_len >> 20,
                max_end >> 20
            ),
        ));
    }
    let initrd_addr = (max_end - initrd_len) & !0xfffu64;
    // The self-decompressing x86_64 kernel may relocate into `[pref_address, pref_address + init_size)`
    // or decompress at `align_up(kernel_load_addr, kernel_alignment)`. Keep initrd strictly above both.
    let aligned_load = if hdr.relocatable && hdr.kernel_alignment.is_power_of_two() {
        align_up(kernel_load_addr, hdr.kernel_alignment)
    } else {
        kernel_load_addr
    };
    let kernel_window_end = aligned_load
        .max(hdr.pref_address)
        .saturating_add(hdr.init_size);
    if initrd_addr < kernel_window_end {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "guest low RAM ({} MiB) too small for kernel unpack window ({:#x}) + initramfs ({} MiB)",
                low_ram_end >> 20,
                kernel_window_end,
                initrd_len >> 20
            ),
        ));
    }
    Ok(initrd_addr)
}

/// Builds the 4096-byte Linux `struct boot_params` ("zero page") with setup
/// header, cmdline pointer, initrd address/size, and E820 memory map.
/// Preserves the kernel's read-only `cmdline_size` header field at `0x238`.
pub fn build_x86_boot_params(
    kernel: &[u8],
    initrd_addr: u64,
    initrd_size: u64,
    ram_size: u64,
) -> io::Result<[u8; 4096]> {
    if kernel.len() < 0x268 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "bzImage too short for setup header"));
    }
    let mut zp = [0u8; 4096];
    let hdr_end = kernel.len().min(0x290);
    zp[0x1f1..hdr_end].copy_from_slice(&kernel[0x1f1..hdr_end]);

    // type_of_loader = 0xFF (unassigned / custom bootloader)
    zp[0x210] = 0xff;
    // loadflags |= LOADED_HIGH (0x01) | CAN_USE_HEAP (0x80)
    zp[0x211] |= 0x81;
    // heap_end_ptr
    zp[0x224..0x226].copy_from_slice(&0xfe00u16.to_le_bytes());
    // cmd_line_ptr (leave read-only `cmdline_size` at 0x238 intact from bzImage)
    zp[0x228..0x22c].copy_from_slice(&(X86_CMDLINE_ADDR as u32).to_le_bytes());
    // ramdisk_image & ramdisk_size (low 32 bits; initrd always placed in low RAM < 3 GiB)
    if initrd_addr > u32::MAX as u64 || initrd_size > u32::MAX as u64 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "initrd exceeds 32-bit low RAM"));
    }
    zp[0x218..0x21c].copy_from_slice(&(initrd_addr as u32).to_le_bytes());
    zp[0x21c..0x220].copy_from_slice(&(initrd_size as u32).to_le_bytes());
    // ext_ramdisk_image / ext_ramdisk_size = 0
    zp[0x0c0..0x0c8].fill(0);

    // E820 table at offset 0x2d0 (20 bytes per entry: u64 addr, u64 size, u32 type)
    let low_ram_end = ram_size.min(X86_LOW_MEM_LIMIT);
    let mut entries: Vec<(u64, u64, u32)> = vec![
        (0x0, X86_EBDA_RESERVED_START, 1),                      // Conventional RAM below EBDA
        (X86_EBDA_RESERVED_START, X86_EBDA_RESERVED_SIZE, 2),   // EBDA (MPTable config + floating pointer)
        (0xf0000, 0x10000, 2),                                  // BIOS ROM area
        (0x100000, low_ram_end - 0x100000, 1),                  // Extended low RAM
    ];
    if ram_size > X86_LOW_MEM_LIMIT {
        entries.push((X86_HIGH_MEM_BASE, ram_size - X86_LOW_MEM_LIMIT, 1));
    }
    zp[0x1e8] = entries.len() as u8;
    for (i, (addr, size, ty)) in entries.into_iter().enumerate() {
        let off = 0x2d0 + i * 20;
        zp[off..off + 8].copy_from_slice(&addr.to_le_bytes());
        zp[off + 8..off + 16].copy_from_slice(&size.to_le_bytes());
        zp[off + 16..off + 20].copy_from_slice(&ty.to_le_bytes());
    }
    Ok(zp)
}

/// Builds the Intel MP Specification v1.4 floating pointer (16 bytes, placed at
/// `X86_MPTABLE_FP_ADDR`) and configuration table (placed at `cfg_addr`) so
/// Linux x86_64 discovers all `cpus` (up to 254), PIT timer IRQ 0, COM1 IRQ 4,
/// and level-triggered active-high Virtio-MMIO GSIs (`>= 5`).
pub fn build_x86_mptable_parts(cfg_addr: u64, cpus: usize, irqs: &[u32]) -> ([u8; 16], Vec<u8>) {
    let cpus = cpus.clamp(1, 254);

    // Build MP Configuration Table (MPC) body first so we know its size & checksum.
    let mut mpc = vec![0u8; 44]; // MPC header = 44 bytes
    let mut entry_count: u16 = 0;

    // Processor entries (type 0, 20 bytes each)
    for cpu in 0..cpus {
        let mut e = [0u8; 20];
        e[0] = 0; // MP_PROCESSOR
        e[1] = cpu as u8; // local APIC ID
        e[2] = 0x14; // local APIC version
        e[3] = 0x01 | if cpu == 0 { 0x02 } else { 0x00 }; // EN | BP
        e[4..8].copy_from_slice(&0x0000_0600u32.to_le_bytes()); // CPU signature
        e[8..12].copy_from_slice(&0x0000_0201u32.to_le_bytes()); // FPU + APIC
        mpc.extend_from_slice(&e);
        entry_count += 1;
    }

    // Bus entry: ISA bus 0 (type 1, 8 bytes)
    mpc.extend_from_slice(&[1, 0, b'I', b'S', b'A', b' ', b' ', b' ']);
    entry_count += 1;

    // IOAPIC entry (type 2, 8 bytes)
    let ioapic_id = cpus as u8;
    let mut ioapic = [0u8; 8];
    ioapic[0] = 2; // MP_IOAPIC
    ioapic[1] = ioapic_id;
    ioapic[2] = 0x11; // IOAPIC version
    ioapic[3] = 0x01; // EN
    ioapic[4..8].copy_from_slice(&X86_IOAPIC_ADDR.to_le_bytes());
    mpc.extend_from_slice(&ioapic);
    entry_count += 1;

    // IO interrupt assignment entries (type 3, 8 bytes each):
    // Always route ISA IRQ 0 (PIT timer -> IOAPIC pin 0, matching KVM's
    // default `KVM_CREATE_IRQCHIP` routing when no custom `KVM_SET_GSI_ROUTING`
    // table is installed) and IRQ 4 (COM1 -> pin 4) as ISA bus-default
    // (edge-triggered active-high, flags 0x0000).
    let mut routed: Vec<(u8, u8, u8)> = vec![(0, 0, 0x00), (4, 4, 0x00)];
    for &gsi in irqs {
        if gsi < 24 && !routed.iter().any(|&(_, dst, _)| dst as u32 == gsi) {
            // Virtio-MMIO uses level-triggered active-high interrupts (`PO=01`, `EL=11` -> 0x0d).
            routed.push((gsi as u8, gsi as u8, 0x0d));
        }
    }
    for (srcirq, dstirq, flags_lo) in routed {
        // type=3 (IOINT), irqtype=0 (INT), flags_lo, flags_hi=0, srcbus=0, srcirq, dstapic=ioapic_id, dstirq
        mpc.extend_from_slice(&[3, 0, flags_lo, 0, 0, srcirq, ioapic_id, dstirq]);
        entry_count += 1;
    }

    // Local interrupt assignments (type 4, 8 bytes each): ExtINT on LINT0, NMI on LINT1
    mpc.extend_from_slice(&[4, 3, 0, 0, 0, 0, 0xff, 0]);
    mpc.extend_from_slice(&[4, 1, 0, 0, 0, 0, 0xff, 1]);
    entry_count += 2;

    // Fill MPC header
    let mpc_len = mpc.len() as u16;
    mpc[0..4].copy_from_slice(b"PCMP");
    mpc[4..6].copy_from_slice(&mpc_len.to_le_bytes());
    mpc[6] = 4; // spec rev 1.4
    mpc[7] = 0; // checksum (filled below)
    mpc[8..16].copy_from_slice(b"KIRI    ");
    mpc[16..28].copy_from_slice(b"KVM MICROVM ");
    mpc[34..36].copy_from_slice(&entry_count.to_le_bytes());
    mpc[36..40].copy_from_slice(&X86_LAPIC_ADDR.to_le_bytes());
    mpc[7] = mptable_checksum(&mpc);

    // Build MP Floating Pointer Structure (16 bytes) pointing to `cfg_addr`
    let mut mpf = [0u8; 16];
    mpf[0..4].copy_from_slice(b"_MP_");
    mpf[4..8].copy_from_slice(&(cfg_addr as u32).to_le_bytes());
    mpf[8] = 1; // length in 16-byte paragraphs
    mpf[9] = 4; // spec rev 1.4
    mpf[10] = 0; // checksum
    mpf[10] = mptable_checksum(&mpf);

    (mpf, mpc)
}

fn mptable_checksum(bytes: &[u8]) -> u8 {
    let sum: u8 = bytes.iter().fold(0u8, |acc, &b| acc.wrapping_add(b));
    0u8.wrapping_sub(sum)
}

/// Writes the 64-bit GDT (including full 16-byte 64-bit TSS descriptor) and
/// 4 GiB 2 MiB-page identity page tables into guest memory on x86_64.
pub fn write_x86_long_mode_tables(mem: &GuestMemory) -> io::Result<()> {
    // GDT at X86_GDT_ADDR (5 x 8 bytes = 40 bytes, limit = 39):
    // 0x00: null, 0x08: 64-bit code, 0x10: flat data, 0x18..0x27: 16-byte 64-bit TSS
    let gdt: [u64; 5] = [
        0x0000_0000_0000_0000,
        0x00af_9b00_0000_ffff, // 64-bit code segment (L=1, P=1, DPL=0, S=1, G=1)
        0x00cf_9300_0000_ffff, // flat data segment (P=1, DPL=0, S=1, G=1)
        0x0000_8900_0000_0067, // 64-bit available TSS (low 8 bytes)
        0x0000_0000_0000_0000, // 64-bit available TSS (high 8 bytes, base[63:32]=0)
    ];
    let mut gdt_bytes = [0u8; 40];
    for (i, entry) in gdt.iter().enumerate() {
        gdt_bytes[i * 8..(i + 1) * 8].copy_from_slice(&entry.to_le_bytes());
    }
    mem.write_bytes(X86_GDT_ADDR, &gdt_bytes)?;

    // PML4[0] -> PDPT (present | writable)
    let mut pml4 = [0u8; 4096];
    pml4[0..8].copy_from_slice(&(X86_PDPT_ADDR | 0x03).to_le_bytes());
    mem.write_bytes(X86_PML4_ADDR, &pml4)?;

    // PDPT[0..4] -> PD0..PD3 (covers 0..4 GiB using 2 MiB pages, compatible with every x86_64 CPU)
    let mut pdpt = [0u8; 4096];
    for i in 0..4u64 {
        let pd_addr = X86_PD0_ADDR + i * 0x1000;
        let off = (i as usize) * 8;
        pdpt[off..off + 8].copy_from_slice(&(pd_addr | 0x03).to_le_bytes());
    }
    mem.write_bytes(X86_PDPT_ADDR, &pdpt)?;

    for gib in 0..4u64 {
        let mut pd = [0u8; 4096];
        for entry in 0..512u64 {
            let phys = (gib << 30) | (entry << 21);
            // Present (0x1) | Writable (0x2) | Page Size 2 MiB (0x80) = 0x83
            let val = phys | 0x83;
            let off = (entry as usize) * 8;
            pd[off..off + 8].copy_from_slice(&val.to_le_bytes());
        }
        mem.write_bytes(X86_PD0_ADDR + gib * 0x1000, &pd)?;
    }
    Ok(())
}

fn finish_x86_64_linux(
    mem: &GuestMemory,
    hdr: &BzImageHeader,
    kernel_header: &[u8],
    initrd_addr: u64,
    initrd_len: u64,
    cmdline: &str,
    cpus: usize,
    virtio_slots: &[X86VirtioMmioSpec],
) -> io::Result<(u64, u64)> {
    let full_cmdline = build_x86_cmdline(cmdline, virtio_slots);
    let mut cmd_bytes = full_cmdline.into_bytes();
    let max_cmdline = if hdr.cmdline_size > 0 {
        hdr.cmdline_size.min(X86_CMDLINE_MAX)
    } else {
        X86_CMDLINE_MAX
    };
    if cmd_bytes.len() + 1 > max_cmdline {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("kernel cmdline ({} bytes) exceeds limit ({max_cmdline} bytes)", cmd_bytes.len() + 1),
        ));
    }
    cmd_bytes.push(0);
    mem.write_bytes(X86_CMDLINE_ADDR, &cmd_bytes)?;

    let zp = build_x86_boot_params(kernel_header, initrd_addr, initrd_len, mem.size() as u64)?;
    mem.write_bytes(X86_ZERO_PAGE_ADDR, &zp)?;

    let irqs: Vec<u32> = virtio_slots.iter().map(|s| s.gsi).collect();
    let (mpf, mpc) = build_x86_mptable_parts(X86_MPTABLE_CFG_ADDR, cpus, &irqs);
    if mpc.len() > X86_MPTABLE_CFG_MAX {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("x86_64 MPTable ({} bytes) exceeds {X86_MPTABLE_CFG_MAX}-byte EBDA slot", mpc.len()),
        ));
    }
    mem.write_bytes(X86_MPTABLE_CFG_ADDR, &mpc)?;
    mem.write_bytes(X86_MPTABLE_FP_ADDR, &mpf)?;

    write_x86_long_mode_tables(mem)?;

    Ok((X86_KERNEL_LOAD_ADDR + X86_STARTUP_64_OFFSET, X86_ZERO_PAGE_ADDR))
}

/// Loads an x86_64 Linux `bzImage`, initramfs, cmdline, boot_params, MPTable,
/// and 64-bit long-mode tables into `mem`. Returns `(entry_rip, zero_page_rsi)`.
pub fn load_x86_64_linux(
    mem: &GuestMemory,
    kernel_bytes: &[u8],
    initrd_bytes: &[u8],
    cmdline: &str,
    cpus: usize,
    virtio_slots: &[X86VirtioMmioSpec],
) -> io::Result<(u64, u64)> {
    let hdr = parse_bzimage_header(kernel_bytes)?;
    let payload = &kernel_bytes[hdr.payload_offset..];
    mem.write_bytes(X86_KERNEL_LOAD_ADDR, payload)?;

    let initrd_addr = compute_x86_initrd_addr(&hdr, X86_KERNEL_LOAD_ADDR, initrd_bytes.len() as u64, mem.size() as u64)?;
    mem.write_bytes(initrd_addr, initrd_bytes)?;

    finish_x86_64_linux(mem, &hdr, kernel_bytes, initrd_addr, initrd_bytes.len() as u64, cmdline, cpus, virtio_slots)
}

/// Loads an x86_64 Linux `bzImage` and initramfs directly from disk into `mem`
/// without allocating intermediate heap `Vec<u8>` buffers.
pub fn load_x86_64_linux_files(
    mem: &GuestMemory,
    kernel_path: &Path,
    initrd_path: &Path,
    cmdline: &str,
    cpus: usize,
    virtio_slots: &[X86VirtioMmioSpec],
) -> io::Result<(u64, u64)> {
    let mut kf = File::open(kernel_path)
        .map_err(|e| io::Error::new(e.kind(), format!("reading guest kernel {}: {e}", kernel_path.display())))?;
    let klen = usize::try_from(kf.metadata()?.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "guest kernel exceeds addressable size"))?;
    let hdr_len = klen.min(0x290);
    let mut hdr_buf = [0u8; 0x290];
    kf.read_exact(&mut hdr_buf[..hdr_len])?;
    let hdr = parse_bzimage_header_with_len(&hdr_buf[..hdr_len], klen)?;
    let payload_len = klen - hdr.payload_offset;
    mem.read_from_file(X86_KERNEL_LOAD_ADDR, &kf, hdr.payload_offset as u64, payload_len)?;

    let irf = File::open(initrd_path)
        .map_err(|e| io::Error::new(e.kind(), format!("reading guest initrd {}: {e}", initrd_path.display())))?;
    let initrd_len = usize::try_from(irf.metadata()?.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "guest initrd exceeds addressable size"))?;
    let initrd_addr = compute_x86_initrd_addr(&hdr, X86_KERNEL_LOAD_ADDR, initrd_len as u64, mem.size() as u64)?;
    mem.read_from_file(initrd_addr, &irf, 0, initrd_len)?;

    finish_x86_64_linux(mem, &hdr, &hdr_buf[..hdr_len], initrd_addr, initrd_len as u64, cmdline, cpus, virtio_slots)
}

/// Computes the ARM64 KVM `KVM_CREATE_VM` IPA width argument from guest RAM
/// size and the host's `KVM_CAP_ARM_VM_IPA_SIZE` capability, failing closed
/// when guest memory exceeds the host's physical IPA limit.
pub fn compute_arm64_ipa_bits(ram_bytes: u64, ipa_cap: i32) -> io::Result<u64> {
    if ipa_cap <= 0 {
        return Ok(0);
    }
    let max_bits = ipa_cap as u32;
    let end = ARM64_RAM_BASE
        .checked_add(ram_bytes)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "guest memory size overflows ARM64 IPA"))?;
    let needed = if end <= 1 { 1 } else { 64 - (end - 1).leading_zeros() };
    if needed > max_bits {
        let max_end = if max_bits >= 64 { u64::MAX } else { 1u64 << max_bits };
        let max_mib = max_end.saturating_sub(ARM64_RAM_BASE) >> 20;
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!(
                "guest memory ({} MiB) exceeds host KVM ARM64 IPA width ({max_bits} bits, max {max_mib} MiB)",
                ram_bytes >> 20
            ),
        ));
    }
    // Use at least 36 bits when supported (standard QEMU/KVM default), else `max_bits`.
    Ok(u64::from(needed.max(36.min(max_bits))))
}

/// Computes the ARM64 kernel load GPA per Linux `Documentation/arch/arm64/booting.rst`:
/// when `image_size == 0`, a zero `text_offset` defaults to `0x8_0000`; when
/// `image_size != 0`, `text_offset == 0` is valid and stays 2 MiB aligned at `ARM64_RAM_BASE`.
pub fn compute_aarch64_kernel_gpa(kernel_bytes: &[u8]) -> io::Result<(u64, u64)> {
    compute_aarch64_kernel_gpa_with_len(kernel_bytes, kernel_bytes.len() as u64)
}

pub fn compute_aarch64_kernel_gpa_with_len(kernel_header: &[u8], total_len: u64) -> io::Result<(u64, u64)> {
    if kernel_header.len() < 64 || total_len < 64 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "ARM64 kernel Image too small"));
    }
    if &kernel_header[0x38..0x3c] != b"ARM\x64" {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "kernel is not an ARM64 Linux Image (missing ARMd magic)"));
    }
    let raw_text_offset = u64::from_le_bytes(kernel_header[8..16].try_into().unwrap());
    let raw_image_size = u64::from_le_bytes(kernel_header[16..24].try_into().unwrap());
    let text_offset = if raw_image_size == 0 && raw_text_offset == 0 {
        0x8_0000
    } else {
        raw_text_offset
    };
    let image_size = raw_image_size.max(total_len);
    let kernel_gpa = ARM64_RAM_BASE
        .checked_add(text_offset)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "ARM64 kernel text_offset overflow"))?;
    Ok((kernel_gpa, image_size))
}

fn compute_aarch64_initrd_range(kernel_gpa: u64, image_size: u64, initrd_len: u64) -> io::Result<(u64, u64)> {
    let initrd_min = kernel_gpa
        .checked_add(image_size)
        .and_then(|v| v.checked_add(2 << 20))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "ARM64 initrd placement overflow"))?;
    let initrd_start = checked_align_up(initrd_min, 2 << 20)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "ARM64 initrd alignment overflow"))?;
    let initrd_end = initrd_start
        .checked_add(initrd_len)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "initrd address overflow"))?;
    Ok((initrd_start, initrd_end))
}

/// Loads an ARM64 Linux `Image` and initramfs into `mem` above `ARM64_RAM_BASE`.
/// Returns `(kernel_gpa, initrd_start, initrd_end)`.
pub fn load_aarch64_linux(
    mem: &GuestMemory,
    kernel_bytes: &[u8],
    initrd_bytes: &[u8],
) -> io::Result<(u64, u64, u64)> {
    let (kernel_gpa, image_size) = compute_aarch64_kernel_gpa(kernel_bytes)?;
    mem.write_bytes(kernel_gpa, kernel_bytes)?;

    let (initrd_start, initrd_end) = compute_aarch64_initrd_range(kernel_gpa, image_size, initrd_bytes.len() as u64)?;
    mem.write_bytes(initrd_start, initrd_bytes)?;
    Ok((kernel_gpa, initrd_start, initrd_end))
}

/// Loads an ARM64 Linux `Image` and initramfs directly from disk into `mem`
/// without allocating intermediate heap `Vec<u8>` buffers.
pub fn load_aarch64_linux_files(
    mem: &GuestMemory,
    kernel_path: &Path,
    initrd_path: &Path,
) -> io::Result<(u64, u64, u64)> {
    let mut kf = File::open(kernel_path)
        .map_err(|e| io::Error::new(e.kind(), format!("reading guest kernel {}: {e}", kernel_path.display())))?;
    let klen = usize::try_from(kf.metadata()?.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "guest kernel exceeds addressable size"))?;
    if klen < 64 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "ARM64 kernel Image too small"));
    }
    let mut hdr = [0u8; 64];
    kf.read_exact(&mut hdr)?;
    let (kernel_gpa, image_size) = compute_aarch64_kernel_gpa_with_len(&hdr, klen as u64)?;
    mem.read_from_file(kernel_gpa, &kf, 0, klen)?;

    let irf = File::open(initrd_path)
        .map_err(|e| io::Error::new(e.kind(), format!("reading guest initrd {}: {e}", initrd_path.display())))?;
    let initrd_len = usize::try_from(irf.metadata()?.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "guest initrd exceeds addressable size"))?;
    let (initrd_start, initrd_end) = compute_aarch64_initrd_range(kernel_gpa, image_size, initrd_len as u64)?;
    mem.read_from_file(initrd_start, &irf, 0, initrd_len)?;
    Ok((kernel_gpa, initrd_start, initrd_end))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_bzimage(setup_sects: u8, payload: &[u8]) -> Vec<u8> {
        let sects = if setup_sects == 0 { 4 } else { setup_sects as usize };
        let hdr_len = (sects + 1) * 512;
        let mut img = vec![0u8; hdr_len + payload.len()];
        img[0x1f1] = setup_sects;
        img[0x202..0x206].copy_from_slice(b"HdrS");
        img[0x206..0x208].copy_from_slice(&0x020fu16.to_le_bytes()); // protocol 2.15
        img[0x22c..0x230].copy_from_slice(&0x7fff_ffffu32.to_le_bytes()); // initrd_addr_max
        img[0x230..0x234].copy_from_slice(&(2u32 << 20).to_le_bytes()); // kernel_alignment
        img[0x234] = 1; // relocatable
        img[0x238..0x23c].copy_from_slice(&2047u32.to_le_bytes()); // advertised cmdline_size
        img[0x258..0x260].copy_from_slice(&(16u64 << 20).to_le_bytes()); // pref_address = 16 MiB
        img[0x260..0x264].copy_from_slice(&(24u32 << 20).to_le_bytes()); // init_size = 24 MiB
        img[hdr_len..].copy_from_slice(payload);
        img
    }

    #[test]
    fn bzimage_header_initrd_placement_and_boot_params_preserve_kernel_window() {
        let img = synthetic_bzimage(4, &[0x90; 1024]);
        let hdr = parse_bzimage_header(&img).unwrap();
        assert_eq!(hdr.setup_sects, 4);
        assert_eq!(hdr.payload_offset, 5 * 512);
        assert_eq!(hdr.boot_protocol, 0x020f);
        assert!(hdr.relocatable);
        assert_eq!(hdr.pref_address, 16 << 20);
        assert_eq!(hdr.init_size, 24 << 20);
        assert_eq!(hdr.cmdline_size, 2047);

        // With 256 MiB RAM, initrd must sit at top of low RAM, strictly above pref_address + init_size (40 MiB).
        let initrd_len = 8u64 << 20;
        let initrd_addr = compute_x86_initrd_addr(&hdr, X86_KERNEL_LOAD_ADDR, initrd_len, 256 << 20).unwrap();
        assert!(initrd_addr >= hdr.pref_address + hdr.init_size, "initrd {initrd_addr:#x} overlaps kernel unpack window");
        assert_eq!(initrd_addr, (256u64 << 20) - initrd_len);

        // Relocatable kernel with low pref_address still respects kernel_alignment (2 MiB).
        let mut aligned_hdr = hdr;
        aligned_hdr.pref_address = 1 << 20;
        aligned_hdr.kernel_alignment = 2 << 20;
        aligned_hdr.init_size = 16 << 20;
        // Aligned unpack ceiling is 2 MiB + 16 MiB = 18 MiB; 25 MiB RAM with 8 MiB initrd (at 17 MiB) must fail.
        assert!(compute_x86_initrd_addr(&aligned_hdr, X86_KERNEL_LOAD_ADDR, initrd_len, 25 << 20).is_err());
        assert_eq!(
            compute_x86_initrd_addr(&aligned_hdr, X86_KERNEL_LOAD_ADDR, initrd_len, 26 << 20).unwrap(),
            18 << 20
        );

        // Too little RAM for pref_address + init_size + initrd must fail closed.
        assert!(compute_x86_initrd_addr(&hdr, X86_KERNEL_LOAD_ADDR, initrd_len, 44 << 20).is_err());

        // 4 GiB RAM produces 5 E820 entries including the high-RAM entry at 4 GiB,
        // and preserves the kernel's read-only `cmdline_size` (2047) at 0x238.
        let zp = build_x86_boot_params(&img, initrd_addr, initrd_len, 4u64 << 30).unwrap();
        assert_eq!(zp[0x210], 0xff);
        assert_eq!(zp[0x211] & 0x81, 0x81);
        assert_eq!(u32::from_le_bytes(zp[0x228..0x22c].try_into().unwrap()), X86_CMDLINE_ADDR as u32);
        assert_eq!(u32::from_le_bytes(zp[0x238..0x23c].try_into().unwrap()), 2047, "must not overwrite read-only cmdline_size");
        assert_eq!(u32::from_le_bytes(zp[0x218..0x21c].try_into().unwrap()), initrd_addr as u32);
        assert_eq!(u32::from_le_bytes(zp[0x21c..0x220].try_into().unwrap()), initrd_len as u32);
        assert_eq!(zp[0x1e8], 5);
        // Entry 4 is high RAM at 0x1_0000_0000, length 1 GiB, type 1.
        let off = 0x2d0 + 4 * 20;
        assert_eq!(u64::from_le_bytes(zp[off..off + 8].try_into().unwrap()), X86_HIGH_MEM_BASE);
        assert_eq!(u64::from_le_bytes(zp[off + 8..off + 16].try_into().unwrap()), 1u64 << 30);
        assert_eq!(u32::from_le_bytes(zp[off + 16..off + 20].try_into().unwrap()), 1);

        // Bad magic rejected.
        let mut bad = img.clone();
        bad[0x202] = b'X';
        assert!(parse_bzimage_header(&bad).is_err());
    }

    #[test]
    fn x86_cmdline_and_mptable_route_irq0_level_virtio_and_64_vcpus() {
        let slots = [
            X86VirtioMmioSpec { base: X86_VIRTIO_MMIO_BASE, size: X86_VIRTIO_MMIO_STRIDE, gsi: 5 },
            X86VirtioMmioSpec { base: X86_VIRTIO_MMIO_BASE + X86_VIRTIO_MMIO_STRIDE, size: X86_VIRTIO_MMIO_STRIDE, gsi: 6 },
        ];
        let cmd = build_x86_cmdline("console=hvc0 rdinit=/init", &slots);
        assert_eq!(
            cmd,
            "console=hvc0 rdinit=/init reboot=k virtio_mmio.device=4K@0xd0000000:5 virtio_mmio.device=4K@0xd0001000:6"
        );

        let (mpf, mpc) = build_x86_mptable_parts(X86_MPTABLE_CFG_ADDR, 64, &[5, 6, 7]);
        assert_eq!(&mpf[0..4], b"_MP_");
        assert_eq!(u32::from_le_bytes(mpf[4..8].try_into().unwrap()), X86_MPTABLE_CFG_ADDR as u32);
        assert_eq!(&mpc[0..4], b"PCMP");
        assert_eq!(mpf.iter().fold(0u8, |a, &b| a.wrapping_add(b)), 0, "MPF checksum must sum to 0");
        assert_eq!(mpc.iter().fold(0u8, |a, &b| a.wrapping_add(b)), 0, "MPC checksum must sum to 0");
        assert!(mpc.len() <= X86_MPTABLE_CFG_MAX, "64-vCPU MPTable ({} B) must fit in EBDA slot", mpc.len());

        // Inspect IOINT entries (type=3): IRQ 0->pin 0 and IRQ 4->pin 4 are ISA edge (0x00), GSIs 5..7 are level-high (0x0d).
        let ioint_start = 44 + 64 * 20 + 8 + 8;
        let ioints = &mpc[ioint_start..ioint_start + 5 * 8];
        assert_eq!(&ioints[0..8], &[3, 0, 0x00, 0, 0, 0, 64, 0], "ISA IRQ 0 timer must route to IOAPIC pin 0");
        assert_eq!(&ioints[8..16], &[3, 0, 0x00, 0, 0, 4, 64, 4], "COM1 IRQ 4 must be routed");
        assert_eq!(&ioints[16..24], &[3, 0, 0x0d, 0, 0, 5, 64, 5], "Virtio GSI 5 must be level-triggered active-high");
        assert_eq!(&ioints[24..32], &[3, 0, 0x0d, 0, 0, 6, 64, 6], "Virtio GSI 6 must be level-triggered active-high");
        assert_eq!(&ioints[32..40], &[3, 0, 0x0d, 0, 0, 7, 64, 7], "Virtio GSI 7 must be level-triggered active-high");
    }

    #[test]
    fn arm64_kernel_text_offset_and_ipa_bits_handle_edge_cases() {
        // Modern ARM64 Image with image_size != 0 and text_offset == 0 stays at RAM_BASE (2 MiB aligned).
        let mut img = vec![0u8; 128];
        img[16..24].copy_from_slice(&(16u64 << 20).to_le_bytes());
        img[0x38..0x3c].copy_from_slice(b"ARM\x64");
        assert_eq!(compute_aarch64_kernel_gpa(&img).unwrap(), (ARM64_RAM_BASE, 16 << 20));

        // Legacy ARM64 Image with image_size == 0 and text_offset == 0 defaults to +0x80000.
        img[16..24].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(compute_aarch64_kernel_gpa(&img).unwrap(), (ARM64_RAM_BASE + 0x8_0000, 128));

        // IPA bits: never panics when ipa_cap < 36, fails closed when RAM exceeds ipa_cap.
        assert_eq!(compute_arm64_ipa_bits(1 << 30, 0).unwrap(), 0);
        assert_eq!(compute_arm64_ipa_bits(1 << 30, 32).unwrap(), 32);
        assert_eq!(compute_arm64_ipa_bits(1 << 30, 40).unwrap(), 36);
        assert_eq!(compute_arm64_ipa_bits(63 << 30, 40).unwrap(), 37);
        assert_eq!(
            compute_arm64_ipa_bits(63 << 30, 36).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }

    #[test]
    fn direct_file_loaders_match_slice_loaders_byte_for_byte() {
        let dir = std::env::temp_dir().join(format!("kiri-boot-files-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // ARM64 direct file loader parity (works on macOS + Linux test hosts where ARM64_RAM_BASE is active).
        let mut arm_img = vec![0u8; 4096];
        arm_img[16..24].copy_from_slice(&(2u64 << 20).to_le_bytes());
        arm_img[0x38..0x3c].copy_from_slice(b"ARM\x64");
        arm_img[64..128].fill(0x5a);
        let initrd = vec![0xa5u8; 2048];
        let kpath = dir.join("Image");
        let ipath = dir.join("initramfs.cpio");
        std::fs::write(&kpath, &arm_img).unwrap();
        std::fs::write(&ipath, &initrd).unwrap();

        #[cfg(target_arch = "aarch64")]
        {
            let mem_a = GuestMemory::new_for_test(32 << 20);
            let mem_b = GuestMemory::new_for_test(32 << 20);
            let a = load_aarch64_linux(&mem_a, &arm_img, &initrd).unwrap();
            let b = load_aarch64_linux_files(&mem_b, &kpath, &ipath).unwrap();
            assert_eq!(a, b);
            let mut got_k = vec![0u8; arm_img.len()];
            mem_b.read_bytes(b.0, &mut got_k).unwrap();
            assert_eq!(got_k, arm_img);
            let mut got_i = vec![0u8; initrd.len()];
            mem_b.read_bytes(b.1, &mut got_i).unwrap();
            assert_eq!(got_i, initrd);
        }

        // x86_64 header-with-len parser parity against full-slice parser + checked placement overflow.
        let bz = synthetic_bzimage(4, &[0x90; 1024]);
        let full = parse_bzimage_header(&bz).unwrap();
        let prefix = parse_bzimage_header_with_len(&bz[..0x290], bz.len()).unwrap();
        assert_eq!(full, prefix);
        assert_eq!(checked_align_up(u64::MAX, 2 << 20), None);
        assert!(compute_aarch64_initrd_range(ARM64_RAM_BASE, u64::MAX - 4096, 1024).is_err());
        assert!(compute_aarch64_initrd_range(ARM64_RAM_BASE, 4096, u64::MAX).is_err());

        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            let bz_path = dir.join("bzImage");
            std::fs::write(&bz_path, &bz).unwrap();
            let slots = [X86VirtioMmioSpec { base: X86_VIRTIO_MMIO_BASE, size: X86_VIRTIO_MMIO_STRIDE, gsi: 5 }];
            let mem_a = GuestMemory::new_for_test(64 << 20);
            let mem_b = GuestMemory::new_for_test(64 << 20);
            let a = load_x86_64_linux(&mem_a, &bz, &initrd, "console=hvc0 pci=off", 2, &slots).unwrap();
            let b = load_x86_64_linux_files(&mem_b, &bz_path, &ipath, "console=hvc0 pci=off", 2, &slots).unwrap();
            assert_eq!(a, b);
            let mut got_a = vec![0u8; 1024];
            let mut got_b = vec![0u8; 1024];
            mem_a.read_bytes(X86_KERNEL_LOAD_ADDR, &mut got_a).unwrap();
            mem_b.read_bytes(X86_KERNEL_LOAD_ADDR, &mut got_b).unwrap();
            assert_eq!(got_a, got_b);
            let mut zp_a = [0u8; 4096];
            let mut zp_b = [0u8; 4096];
            mem_a.read_bytes(X86_ZERO_PAGE_ADDR, &mut zp_a).unwrap();
            mem_b.read_bytes(X86_ZERO_PAGE_ADDR, &mut zp_b).unwrap();
            assert_eq!(zp_a, zp_b);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
