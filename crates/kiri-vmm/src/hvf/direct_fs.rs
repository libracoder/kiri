//! Synchronous ARM64 HVC fast path for VirtioFS.
//!
//! Lets the guest Linux `virtio_fs` driver execute fast, non-blocking local
//! APFS FUSE requests inline on the calling vCPU in a single VM exit instead
//! of hopping through the virtqueue, worker condvar, and GIC SPI interrupt.
//! Any request that could block (non-APFS / remote mounts, fsync, large I/O,
//! in-flight renames, or resets) returns `KIRI_FS_HVC_DECLINED` so the guest
//! falls through transparently to the normal asynchronous virtqueue pool.

use std::cell::RefCell;
use std::sync::OnceLock;

use super::fs::VirtioFs;
use super::mem::GuestMemory;
use super::virtio::PooledVirtioMmio;

/// ARM64 SMCCC 1.1 Fast Call 64-bit Vendor-Specific Hypervisor Service IDs.
pub const KIRI_HVC_FS_PROBE: u64 = 0xC600_4B10;
pub const KIRI_HVC_FS_CALL: u64 = 0xC600_4B11;

pub const KIRI_FS_DIRECT_MAGIC: u64 = 0x4B49_5249; // "KIRI"
pub const KIRI_FS_DIRECT_ABI: u64 = 1;

/// Return values below `KIRI_FS_HVC_STATUS` are reply byte counts written to
/// the guest's output segments. Values at or above `KIRI_FS_HVC_STATUS` report
/// that the request did not complete inline and must take the virtqueue.
pub const KIRI_FS_HVC_STATUS: u64 = 1 << 32;
pub const KIRI_FS_HVC_DECLINED: u64 = KIRI_FS_HVC_STATUS;
pub const KIRI_FS_HVC_INVALID: u64 = KIRI_FS_HVC_STATUS | 1;

const PSCI_RET_NOT_SUPPORTED: u64 = (-1i64) as u64;

/// Maximum scatter-gather segments (4 header/arg buffers + up to 128 pages).
pub const KIRI_FS_MAX_SEGS: usize = 132;
/// Maximum total bytes in either direction on the inline path (larger I/O
/// declines to the async worker pool so a vCPU never stalls).
pub const KIRI_FS_MAX_DIRECT_BYTES: usize = 256 * 1024;

const SG_HDR_BYTES: usize = 8;
const SG_ENTRY_BYTES: usize = 16;
const MAX_TABLE_BYTES: usize = SG_HDR_BYTES + KIRI_FS_MAX_SEGS * SG_ENTRY_BYTES;
const FUSE_IN_HDR_BYTES: usize = 40;
const FUSE_OUT_HDR_BYTES: usize = 16;
const HEADER_PEEK_BYTES: usize = 64;
const LINUX_EIO: i32 = 5;

thread_local! {
    static DIRECT_IN_BUF: RefCell<Vec<u8>> = RefCell::new(Vec::with_capacity(4096));
}

/// Kill switch: `KIRI_FS_DIRECT=0` disables the inline HVC fast path so every
/// request takes the standard virtqueue path.
pub fn direct_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var("KIRI_FS_DIRECT").as_deref() != Ok("0"))
}

pub fn handle_probe(abi: u64, has_fs: bool) -> u64 {
    if has_fs && direct_enabled() && abi >= KIRI_FS_DIRECT_ABI {
        (KIRI_FS_DIRECT_ABI << 32) | KIRI_FS_DIRECT_MAGIC
    } else {
        PSCI_RET_NOT_SUPPORTED
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableError {
    Invalid,
    Declined,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ParsedTable {
    segs: [(u64, usize); KIRI_FS_MAX_SEGS],
    total_segs: usize,
    in_segs: usize,
    in_bytes: usize,
    out_bytes: usize,
}

impl ParsedTable {
    pub fn readable(&self) -> &[(u64, usize)] {
        &self.segs[..self.in_segs]
    }

    pub fn writable(&self) -> &[(u64, usize)] {
        &self.segs[self.in_segs..self.total_segs]
    }
}

pub fn parse_and_validate_table(
    mem: &GuestMemory,
    table_ipa: u64,
    table_len: u64,
) -> Result<ParsedTable, TableError> {
    let Ok(tlen) = usize::try_from(table_len) else {
        return Err(TableError::Invalid);
    };
    if !(SG_HDR_BYTES + 2 * SG_ENTRY_BYTES..=MAX_TABLE_BYTES).contains(&tlen)
        || !(tlen - SG_HDR_BYTES).is_multiple_of(SG_ENTRY_BYTES)
    {
        return Err(TableError::Invalid);
    }

    let mut raw = [0u8; MAX_TABLE_BYTES];
    if mem.read_bytes(table_ipa, &mut raw[..tlen]).is_err() {
        return Err(TableError::Invalid);
    }

    let version = u16::from_le_bytes([raw[0], raw[1]]);
    let total_segs = u16::from_le_bytes([raw[2], raw[3]]) as usize;
    let in_segs = u16::from_le_bytes([raw[4], raw[5]]) as usize;
    let hdr_reserved = u16::from_le_bytes([raw[6], raw[7]]);
    if u64::from(version) != KIRI_FS_DIRECT_ABI
        || hdr_reserved != 0
        || total_segs * SG_ENTRY_BYTES != tlen - SG_HDR_BYTES
        || in_segs == 0
        || in_segs >= total_segs
    {
        return Err(TableError::Invalid);
    }

    let mut segs = [(0u64, 0usize); KIRI_FS_MAX_SEGS];
    let mut in_bytes = 0usize;
    let mut out_bytes = 0usize;

    for (i, slot) in segs.iter_mut().enumerate().take(total_segs) {
        let off = SG_HDR_BYTES + i * SG_ENTRY_BYTES;
        let ipa = u64::from_le_bytes(raw[off..off + 8].try_into().unwrap());
        let len = u32::from_le_bytes(raw[off + 8..off + 12].try_into().unwrap()) as usize;
        let seg_reserved = u32::from_le_bytes(raw[off + 12..off + 16].try_into().unwrap());
        if seg_reserved != 0 || len == 0 {
            return Err(TableError::Invalid);
        }
        // Validate every readable AND writable guest segment BEFORE executing
        // any FUSE operation so mutating calls cannot fail mid-reply.
        if mem.gpa_to_ptr(ipa, len).is_none() {
            return Err(TableError::Invalid);
        }
        let total = if i < in_segs { &mut in_bytes } else { &mut out_bytes };
        let Some(next) = total.checked_add(len) else {
            return Err(TableError::Declined);
        };
        if next > KIRI_FS_MAX_DIRECT_BYTES {
            return Err(TableError::Declined);
        }
        *total = next;
        *slot = (ipa, len);
    }

    if in_bytes < FUSE_IN_HDR_BYTES || out_bytes < FUSE_OUT_HDR_BYTES {
        return Err(TableError::Invalid);
    }

    Ok(ParsedTable { segs, total_segs, in_segs, in_bytes, out_bytes })
}

fn read_prefix_from_segs(mem: &GuestMemory, segs: &[(u64, usize)], dst: &mut [u8]) -> Result<usize, ()> {
    let mut copied = 0usize;
    for &(ipa, len) in segs {
        if copied >= dst.len() {
            break;
        }
        let chunk = len.min(dst.len() - copied);
        if mem.read_bytes(ipa, &mut dst[copied..copied + chunk]).is_err() {
            return Err(());
        }
        copied += chunk;
    }
    Ok(copied)
}

pub fn handle_call(
    fs: &PooledVirtioMmio<VirtioFs>,
    mem: &GuestMemory,
    table_ipa: u64,
    table_len: u64,
    desc_ipa: u64,
) -> u64 {
    if !direct_enabled() {
        return KIRI_FS_HVC_DECLINED;
    }
    let parsed = match parse_and_validate_table(mem, table_ipa, table_len) {
        Ok(p) => p,
        Err(TableError::Invalid) => return KIRI_FS_HVC_INVALID,
        Err(TableError::Declined) => return KIRI_FS_HVC_DECLINED,
    };

    // Peek the leading FUSE header + argument prefix first so declined
    // requests (such as writes above the inline threshold or blocking opcodes)
    // do not copy up to 256 KiB of payload from guest RAM for nothing.
    let mut prefix = [0u8; HEADER_PEEK_BYTES];
    let Ok(prefix_len) = read_prefix_from_segs(mem, parsed.readable(), &mut prefix) else {
        return KIRI_FS_HVC_INVALID;
    };
    if !fs.can_execute_direct_header(desc_ipa, &prefix[..prefix_len], parsed.in_bytes, parsed.out_bytes) {
        return KIRI_FS_HVC_DECLINED;
    }

    DIRECT_IN_BUF.with(|cell| {
        let mut in_buf = cell.borrow_mut();
        in_buf.clear();
        in_buf.reserve(parsed.in_bytes);
        // Copy readable segments into contiguous scratch buffer.
        in_buf.resize(parsed.in_bytes, 0);
        let mut off = 0usize;
        for &(ipa, len) in parsed.readable() {
            if mem.read_bytes(ipa, &mut in_buf[off..off + len]).is_err() {
                return KIRI_FS_HVC_INVALID;
            }
            off += len;
        }

        let Some(reply) = fs.execute_direct(desc_ipa, &in_buf, parsed.out_bytes) else {
            return KIRI_FS_HVC_DECLINED;
        };

        // Defensive invariant: `execute_direct_request` validates output
        // capacity before executing, so `reply.len() <= parsed.out_bytes`
        // should always hold. If a mismatch ever occurred, never write a
        // truncated reply with a larger `out_hdr.len`; return a clean 16-byte
        // `-EIO` header instead.
        let mut fallback_eio = [0u8; FUSE_OUT_HDR_BYTES];
        let wire: &[u8] = if reply.len() <= parsed.out_bytes {
            &reply
        } else {
            fallback_eio[0..4].copy_from_slice(&(FUSE_OUT_HDR_BYTES as u32).to_le_bytes());
            fallback_eio[4..8].copy_from_slice(&(-LINUX_EIO).to_le_bytes());
            fallback_eio[8..16].copy_from_slice(&in_buf[8..16]);
            &fallback_eio
        };

        let mut written = 0usize;
        for &(ipa, len) in parsed.writable() {
            if written >= wire.len() {
                break;
            }
            let chunk = len.min(wire.len() - written);
            if mem.write_bytes(ipa, &wire[written..written + chunk]).is_err() {
                return KIRI_FS_HVC_INVALID;
            }
            written += chunk;
        }
        written as u64
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::{Share, ShareDir};

    use super::*;
    use crate::hvf::mem::RAM_BASE;
    use crate::hvf::virtio::IrqSink;

    struct NoopIrq;
    impl IrqSink for NoopIrq {
        fn set_level(&self, _level: bool) {}
    }

    fn encode_table(version: u16, in_segs: u16, segs: &[(u64, u32)]) -> Vec<u8> {
        let mut out = Vec::with_capacity(SG_HDR_BYTES + segs.len() * SG_ENTRY_BYTES);
        out.extend_from_slice(&version.to_le_bytes());
        out.extend_from_slice(&(segs.len() as u16).to_le_bytes());
        out.extend_from_slice(&in_segs.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        for &(ipa, len) in segs {
            out.extend_from_slice(&ipa.to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
        }
        out
    }

    #[test]
    fn direct_fs_table_parser_validates_bounds_headers_and_caps() {
        let mem = GuestMemory::new_for_test(1024 * 1024);
        let tbl_addr = RAM_BASE + 0x1000;
        let r0 = RAM_BASE + 0x4000;
        let r1 = RAM_BASE + 0x5000;
        let w0 = RAM_BASE + 0x6000;
        let w1 = RAM_BASE + 0x7000;

        let good = encode_table(1, 2, &[(r0, 40), (r1, 16), (w0, 16), (w1, 104)]);
        mem.write_bytes(tbl_addr, &good).unwrap();
        let parsed = parse_and_validate_table(&mem, tbl_addr, good.len() as u64).unwrap();
        assert_eq!(parsed.readable(), &[(r0, 40), (r1, 16)]);
        assert_eq!(parsed.writable(), &[(w0, 16), (w1, 104)]);
        assert_eq!(parsed.in_bytes, 56);
        assert_eq!(parsed.out_bytes, 120);

        // Bad table lengths and OOB table address.
        for bad_len in [0u64, 8, 24, good.len() as u64 - 1, good.len() as u64 + 1, u64::MAX] {
            assert_eq!(parse_and_validate_table(&mem, tbl_addr, bad_len), Err(TableError::Invalid));
        }
        assert_eq!(
            parse_and_validate_table(&mem, RAM_BASE + 1024 * 1024, good.len() as u64),
            Err(TableError::Invalid)
        );

        // Bad version / counts / reserved / zero-length / undersized FUSE buffers.
        for bad in [
            encode_table(0, 1, &[(r0, 40), (w0, 16)]),
            encode_table(2, 1, &[(r0, 40), (w0, 16)]),
            encode_table(1, 0, &[(r0, 40), (w0, 16)]),
            encode_table(1, 2, &[(r0, 40), (w0, 16)]),
            encode_table(1, 1, &[(r0, 40), (w0, 0)]),
            encode_table(1, 1, &[(r0, 39), (w0, 16)]),
            encode_table(1, 1, &[(r0, 40), (w0, 15)]),
        ] {
            mem.write_bytes(tbl_addr, &bad).unwrap();
            assert_eq!(parse_and_validate_table(&mem, tbl_addr, bad.len() as u64), Err(TableError::Invalid));
        }

        // Non-zero header reserved and segment reserved.
        let mut bad_hdr = good.clone();
        bad_hdr[6] = 1;
        mem.write_bytes(tbl_addr, &bad_hdr).unwrap();
        assert_eq!(parse_and_validate_table(&mem, tbl_addr, bad_hdr.len() as u64), Err(TableError::Invalid));
        let mut bad_seg = good.clone();
        bad_seg[SG_HDR_BYTES + 12] = 1;
        mem.write_bytes(tbl_addr, &bad_seg).unwrap();
        assert_eq!(parse_and_validate_table(&mem, tbl_addr, bad_seg.len() as u64), Err(TableError::Invalid));

        // Segment outside guest RAM or wrapping u64.
        for bad_segs in [
            &[(RAM_BASE + 1024 * 1024 - 16, 32), (w0, 16)][..],
            &[(r0, 40), (RAM_BASE - 8, 16)][..],
            &[(r0, 40), (u64::MAX - 4, 16)][..],
        ] {
            let t = encode_table(1, 1, bad_segs);
            mem.write_bytes(tbl_addr, &t).unwrap();
            assert_eq!(parse_and_validate_table(&mem, tbl_addr, t.len() as u64), Err(TableError::Invalid));
        }

        // Oversized valid RAM buffers decline cleanly to the async virtqueue.
        let big = (KIRI_FS_MAX_DIRECT_BYTES as u32 / 2) + 1;
        let over = encode_table(1, 2, &[(RAM_BASE + 0x10000, big), (RAM_BASE + 0x10000, big), (w0, 16)]);
        mem.write_bytes(tbl_addr, &over).unwrap();
        assert_eq!(parse_and_validate_table(&mem, tbl_addr, over.len() as u64), Err(TableError::Declined));
    }

    #[test]
    fn direct_fs_executes_apfs_lookup_inline_and_declines_unready_or_blocking_ops() {
        let base = std::env::temp_dir().join(format!("kiri-hvf-direct-fs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("hello.txt"), b"direct-hvc-ok").unwrap();

        let mem = Arc::new(GuestMemory::new_for_test(2 * 1024 * 1024));
        let fs_dev = VirtioFs::new(Share {
            tag: "kiri-mac".to_owned(),
            dirs: vec![ShareDir { name: "proj".to_owned(), dir: base.clone(), read_only: false }],
        });
        let pooled = PooledVirtioMmio::spawn_with_sink(
            "test-direct-fs",
            1,
            Arc::new(NoopIrq),
            Arc::clone(&mem),
            fs_dev,
            false,
        )
        .unwrap();

        // Probe succeeds when fs exists and ABI >= 1.
        assert_eq!(handle_probe(1, true), (KIRI_FS_DIRECT_ABI << 32) | KIRI_FS_DIRECT_MAGIC);
        assert_eq!(handle_probe(0, true), PSCI_RET_NOT_SUPPORTED);
        assert_eq!(handle_probe(1, false), PSCI_RET_NOT_SUPPORTED);

        // Build a FUSE_LOOKUP("proj") request in guest RAM.
        let tbl_addr = RAM_BASE + 0x1000;
        let in_hdr_addr = RAM_BASE + 0x2000;
        let in_arg_addr = RAM_BASE + 0x2100;
        let out_hdr_addr = RAM_BASE + 0x3000;
        let out_body_addr = RAM_BASE + 0x3100;
        let name = b"proj\0";
        let mut in_hdr = Vec::with_capacity(40);
        in_hdr.extend_from_slice(&((40 + name.len()) as u32).to_le_bytes());
        in_hdr.extend_from_slice(&1u32.to_le_bytes()); // FUSE_LOOKUP
        in_hdr.extend_from_slice(&77u64.to_le_bytes()); // unique
        in_hdr.extend_from_slice(&1u64.to_le_bytes()); // ROOT_INODE
        in_hdr.extend_from_slice(&[0u8; 16]);
        mem.write_bytes(in_hdr_addr, &in_hdr).unwrap();
        mem.write_bytes(in_arg_addr, name).unwrap();

        let tbl = encode_table(
            1,
            2,
            &[
                (in_hdr_addr, 40),
                (in_arg_addr, name.len() as u32),
                (out_hdr_addr, 16),
                (out_body_addr, 128),
            ],
        );
        mem.write_bytes(tbl_addr, &tbl).unwrap();

        let desc_ipa = RAM_BASE + 0x8000;
        // Before queue 1 is configured ready, direct call must decline.
        assert_eq!(
            handle_call(&pooled, &mem, tbl_addr, tbl.len() as u64, desc_ipa),
            KIRI_FS_HVC_DECLINED
        );

        // Configure queue 1 ready with `desc_ipa`.
        pooled.mmio_write(0x030, 4, 1); // queue_sel = 1
        pooled.mmio_write(0x080, 4, desc_ipa & 0xffff_ffff);
        pooled.mmio_write(0x084, 4, desc_ipa >> 32);
        pooled.mmio_write(0x044, 4, 1); // queue_ready = 1

        // Wrong desc_ipa still declines.
        assert_eq!(
            handle_call(&pooled, &mem, tbl_addr, tbl.len() as u64, desc_ipa + 0x100),
            KIRI_FS_HVC_DECLINED
        );

        // Matching desc_ipa executes LOOKUP inline and writes 144 bytes (16 + 128).
        let rc = handle_call(&pooled, &mem, tbl_addr, tbl.len() as u64, desc_ipa);
        assert_eq!(rc, 144);
        let mut out_hdr = [0u8; 16];
        mem.read_bytes(out_hdr_addr, &mut out_hdr).unwrap();
        assert_eq!(i32::from_le_bytes(out_hdr[4..8].try_into().unwrap()), 0);
        assert_eq!(u64::from_le_bytes(out_hdr[8..16].try_into().unwrap()), 77);
        let mut entry_out = [0u8; 128];
        mem.read_bytes(out_body_addr, &mut entry_out).unwrap();
        let proj_ino = u64::from_le_bytes(entry_out[0..8].try_into().unwrap());
        assert!(proj_ino >= 2);

        // Blocking opcodes (FUSE_FSYNC = 20) must decline to the async worker pool.
        let mut fsync_hdr = [0u8; 40];
        fsync_hdr[0..4].copy_from_slice(&48u32.to_le_bytes());
        fsync_hdr[4..8].copy_from_slice(&20u32.to_le_bytes()); // FUSE_FSYNC
        fsync_hdr[8..16].copy_from_slice(&78u64.to_le_bytes());
        fsync_hdr[16..24].copy_from_slice(&proj_ino.to_le_bytes());
        mem.write_bytes(in_hdr_addr, &fsync_hdr).unwrap();
        mem.write_bytes(in_arg_addr, &[0u8; 8]).unwrap();
        let ftbl = encode_table(1, 2, &[(in_hdr_addr, 40), (in_arg_addr, 8), (out_hdr_addr, 16)]);
        mem.write_bytes(tbl_addr, &ftbl).unwrap();
        assert_eq!(
            handle_call(&pooled, &mem, tbl_addr, ftbl.len() as u64, desc_ipa),
            KIRI_FS_HVC_DECLINED
        );

        // Missing file lookup returns -ENOENT (-2) inline in 16 bytes.
        let missing = b"does_not_exist\0";
        let mut mhdr = [0u8; 40];
        mhdr[0..4].copy_from_slice(&((40 + missing.len()) as u32).to_le_bytes());
        mhdr[4..8].copy_from_slice(&1u32.to_le_bytes()); // FUSE_LOOKUP
        mhdr[8..16].copy_from_slice(&79u64.to_le_bytes());
        mhdr[16..24].copy_from_slice(&proj_ino.to_le_bytes());
        mem.write_bytes(in_hdr_addr, &mhdr).unwrap();
        mem.write_bytes(in_arg_addr, missing).unwrap();
        let mtbl = encode_table(
            1,
            2,
            &[
                (in_hdr_addr, 40),
                (in_arg_addr, missing.len() as u32),
                (out_hdr_addr, 16),
                (out_body_addr, 128),
            ],
        );
        mem.write_bytes(tbl_addr, &mtbl).unwrap();
        assert_eq!(handle_call(&pooled, &mem, tbl_addr, mtbl.len() as u64, desc_ipa), 16);
        mem.read_bytes(out_hdr_addr, &mut out_hdr).unwrap();
        assert_eq!(i32::from_le_bytes(out_hdr[4..8].try_into().unwrap()), -2);

        // Lookup hello.txt, open it, read <= 128 KiB inline, and verify > 128 KiB FUSE_READ declines.
        let fname = b"hello.txt\0";
        let mut fhdr = [0u8; 40];
        fhdr[0..4].copy_from_slice(&((40 + fname.len()) as u32).to_le_bytes());
        fhdr[4..8].copy_from_slice(&1u32.to_le_bytes()); // FUSE_LOOKUP
        fhdr[8..16].copy_from_slice(&80u64.to_le_bytes());
        fhdr[16..24].copy_from_slice(&proj_ino.to_le_bytes());
        mem.write_bytes(in_hdr_addr, &fhdr).unwrap();
        mem.write_bytes(in_arg_addr, fname).unwrap();
        let ltbl = encode_table(
            1,
            2,
            &[
                (in_hdr_addr, 40),
                (in_arg_addr, fname.len() as u32),
                (out_hdr_addr, 16),
                (out_body_addr, 128),
            ],
        );
        mem.write_bytes(tbl_addr, &ltbl).unwrap();
        assert_eq!(handle_call(&pooled, &mem, tbl_addr, ltbl.len() as u64, desc_ipa), 144);
        mem.read_bytes(out_body_addr, &mut entry_out).unwrap();
        let file_ino = u64::from_le_bytes(entry_out[0..8].try_into().unwrap());

        let mut ohdr = [0u8; 40];
        ohdr[0..4].copy_from_slice(&48u32.to_le_bytes());
        ohdr[4..8].copy_from_slice(&14u32.to_le_bytes()); // FUSE_OPEN
        ohdr[8..16].copy_from_slice(&81u64.to_le_bytes());
        ohdr[16..24].copy_from_slice(&file_ino.to_le_bytes());
        mem.write_bytes(in_hdr_addr, &ohdr).unwrap();
        mem.write_bytes(in_arg_addr, &[0u8; 8]).unwrap();
        let otbl = encode_table(1, 2, &[(in_hdr_addr, 40), (in_arg_addr, 8), (out_hdr_addr, 16), (out_body_addr, 16)]);
        mem.write_bytes(tbl_addr, &otbl).unwrap();
        assert_eq!(handle_call(&pooled, &mem, tbl_addr, otbl.len() as u64, desc_ipa), 32);
        let mut open_out = [0u8; 16];
        mem.read_bytes(out_body_addr, &mut open_out).unwrap();
        let fh = u64::from_le_bytes(open_out[0..8].try_into().unwrap());

        let mut rhdr = [0u8; 40];
        rhdr[0..4].copy_from_slice(&60u32.to_le_bytes());
        rhdr[4..8].copy_from_slice(&15u32.to_le_bytes()); // FUSE_READ
        rhdr[8..16].copy_from_slice(&82u64.to_le_bytes());
        rhdr[16..24].copy_from_slice(&file_ino.to_le_bytes());
        let mut rarg = [0u8; 20];
        rarg[0..8].copy_from_slice(&fh.to_le_bytes());
        rarg[16..20].copy_from_slice(&64u32.to_le_bytes());
        mem.write_bytes(in_hdr_addr, &rhdr).unwrap();
        mem.write_bytes(in_arg_addr, &rarg).unwrap();
        let rtbl = encode_table(1, 2, &[(in_hdr_addr, 40), (in_arg_addr, 20), (out_hdr_addr, 16), (out_body_addr, 64)]);
        mem.write_bytes(tbl_addr, &rtbl).unwrap();
        assert_eq!(handle_call(&pooled, &mem, tbl_addr, rtbl.len() as u64, desc_ipa), 16 + 13);
        let mut read_got = [0u8; 13];
        mem.read_bytes(out_body_addr, &mut read_got).unwrap();
        assert_eq!(&read_got, b"direct-hvc-ok");

        // FUSE_READ > 128 KiB must decline to the async worker pool.
        rarg[16..20].copy_from_slice(&(128 * 1024u32 + 4096).to_le_bytes());
        mem.write_bytes(in_arg_addr, &rarg).unwrap();
        let big_rtbl = encode_table(
            1,
            2,
            &[
                (in_hdr_addr, 40),
                (in_arg_addr, 20),
                (out_hdr_addr, 16),
                (RAM_BASE + 0x10000, 128 * 1024 + 4096),
            ],
        );
        mem.write_bytes(tbl_addr, &big_rtbl).unwrap();
        assert_eq!(
            handle_call(&pooled, &mem, tbl_addr, big_rtbl.len() as u64, desc_ipa),
            KIRI_FS_HVC_DECLINED
        );

        // Device reset clears `req_queue_desc`, causing subsequent direct calls to decline.
        pooled.mmio_write(0x070, 4, 0);
        mem.write_bytes(in_hdr_addr, &in_hdr).unwrap();
        mem.write_bytes(in_arg_addr, name).unwrap();
        mem.write_bytes(tbl_addr, &tbl).unwrap();
        assert_eq!(
            handle_call(&pooled, &mem, tbl_addr, tbl.len() as u64, desc_ipa),
            KIRI_FS_HVC_DECLINED
        );

        pooled.join();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn direct_fs_declines_short_out_trunc_cold_readdir_rename_and_submount_roots_without_side_effects() {
        let base = std::env::temp_dir().join(format!("kiri-hvf-direct-safety-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("keep.txt"), b"must-not-truncate").unwrap();

        let mem = Arc::new(GuestMemory::new_for_test(2 * 1024 * 1024));
        let fs_dev = VirtioFs::new(Share {
            tag: "kiri-mac".to_owned(),
            dirs: vec![
                ShareDir { name: "proj".to_owned(), dir: base.clone(), read_only: false },
                ShareDir { name: "Volumes".to_owned(), dir: std::path::PathBuf::from("/Volumes"), read_only: false },
                ShareDir { name: "rootdir".to_owned(), dir: std::path::PathBuf::from("/"), read_only: false },
            ],
        });
        let pooled = PooledVirtioMmio::spawn_with_sink(
            "test-direct-safety",
            1,
            Arc::new(NoopIrq),
            Arc::clone(&mem),
            fs_dev,
            false,
        )
        .unwrap();

        let desc_ipa = RAM_BASE + 0x8000;
        pooled.mmio_write(0x030, 4, 1);
        pooled.mmio_write(0x080, 4, desc_ipa & 0xffff_ffff);
        pooled.mmio_write(0x084, 4, desc_ipa >> 32);
        pooled.mmio_write(0x044, 4, 1);

        let tbl_addr = RAM_BASE + 0x1000;
        let in_hdr_addr = RAM_BASE + 0x2000;
        let in_arg_addr = RAM_BASE + 0x2100;
        let out_hdr_addr = RAM_BASE + 0x3000;
        let out_body_addr = RAM_BASE + 0x3100;

        let call_op = |opcode: u32, unique: u64, nodeid: u64, body: &[u8], out_body_len: u32| -> u64 {
            let mut hdr = [0u8; 40];
            hdr[0..4].copy_from_slice(&((40 + body.len()) as u32).to_le_bytes());
            hdr[4..8].copy_from_slice(&opcode.to_le_bytes());
            hdr[8..16].copy_from_slice(&unique.to_le_bytes());
            hdr[16..24].copy_from_slice(&nodeid.to_le_bytes());
            mem.write_bytes(in_hdr_addr, &hdr).unwrap();
            let mut segs = vec![(in_hdr_addr, 40u32)];
            let mut in_segs = 1u16;
            if !body.is_empty() {
                mem.write_bytes(in_arg_addr, body).unwrap();
                segs.push((in_arg_addr, body.len() as u32));
                in_segs += 1;
            }
            segs.push((out_hdr_addr, 16));
            if out_body_len > 0 {
                segs.push((out_body_addr, out_body_len));
            }
            let tbl = encode_table(1, in_segs, &segs);
            mem.write_bytes(tbl_addr, &tbl).unwrap();
            handle_call(&pooled, &mem, tbl_addr, tbl.len() as u64, desc_ipa)
        };

        // 1. LOOKUP on `proj` (local APFS) works inline even when `/Volumes` and `/` are also shared.
        assert_eq!(call_op(1, 10, 1, b"proj\0", 128), 144);
        let mut entry_out = [0u8; 128];
        mem.read_bytes(out_body_addr, &mut entry_out).unwrap();
        let proj_ino = u64::from_le_bytes(entry_out[0..8].try_into().unwrap());

        // 2. LOOKUP on `/Volumes` and `/` roots must decline (submount host roots).
        assert_eq!(call_op(1, 11, 1, b"Volumes\0", 128), KIRI_FS_HVC_DECLINED);
        assert_eq!(call_op(1, 12, 1, b"rootdir\0", 128), KIRI_FS_HVC_DECLINED);

        // 2b. Case-insensitive APFS submount lookup (e.g. "Data", "data", "DATA"
        // under `/System/Volumes`) must decline before touching the submount.
        if std::path::Path::new("/System/Volumes/Data").exists() {
            let sys_dev = VirtioFs::new(Share {
                tag: "kiri-mac".to_owned(),
                dirs: vec![ShareDir {
                    name: "sysvol".to_owned(),
                    dir: std::path::PathBuf::from("/System/Volumes"),
                    read_only: false,
                }],
            });
            let sys_pooled = PooledVirtioMmio::spawn_with_sink(
                "test-direct-submount-ci",
                1,
                Arc::new(NoopIrq),
                Arc::clone(&mem),
                sys_dev,
                false,
            )
            .unwrap();
            sys_pooled.mmio_write(0x030, 4, 1);
            sys_pooled.mmio_write(0x080, 4, desc_ipa & 0xffff_ffff);
            sys_pooled.mmio_write(0x084, 4, desc_ipa >> 32);
            sys_pooled.mmio_write(0x044, 4, 1);
            let call_sys = |opcode: u32, unique: u64, nodeid: u64, body: &[u8], out_body_len: u32| -> u64 {
                let mut hdr = [0u8; 40];
                hdr[0..4].copy_from_slice(&((40 + body.len()) as u32).to_le_bytes());
                hdr[4..8].copy_from_slice(&opcode.to_le_bytes());
                hdr[8..16].copy_from_slice(&unique.to_le_bytes());
                hdr[16..24].copy_from_slice(&nodeid.to_le_bytes());
                mem.write_bytes(in_hdr_addr, &hdr).unwrap();
                mem.write_bytes(in_arg_addr, body).unwrap();
                let tbl = encode_table(
                    1,
                    2,
                    &[
                        (in_hdr_addr, 40),
                        (in_arg_addr, body.len() as u32),
                        (out_hdr_addr, 16),
                        (out_body_addr, out_body_len),
                    ],
                );
                mem.write_bytes(tbl_addr, &tbl).unwrap();
                handle_call(&sys_pooled, &mem, tbl_addr, tbl.len() as u64, desc_ipa)
            };
            assert_eq!(call_sys(1, 200, 1, b"sysvol\0", 128), 144);
            mem.read_bytes(out_body_addr, &mut entry_out).unwrap();
            let sysvol_ino = u64::from_le_bytes(entry_out[0..8].try_into().unwrap());
            for (u, variant) in [(201, &b"Data\0"[..]), (202, &b"data\0"[..]), (203, &b"DATA\0"[..])] {
                assert_eq!(
                    call_sys(1, u, sysvol_ino, variant, 128),
                    KIRI_FS_HVC_DECLINED,
                    "submount lookup variant {:?} must decline",
                    std::str::from_utf8(variant)
                );
            }
            sys_pooled.join();
        }

        // 3. Undersized output buffers on MKDIR and CREATE must decline BEFORE mutating disk.
        let mut mkdir_body = Vec::new();
        mkdir_body.extend_from_slice(&0o755u32.to_le_bytes());
        mkdir_body.extend_from_slice(&0u32.to_le_bytes());
        mkdir_body.extend_from_slice(b"short_dir\0");
        assert_eq!(call_op(9, 13, proj_ino, &mkdir_body, 0), KIRI_FS_HVC_DECLINED);
        assert!(!base.join("short_dir").exists());

        let mut create_body = Vec::new();
        create_body.extend_from_slice(&2u32.to_le_bytes()); // O_RDWR
        create_body.extend_from_slice(&0o644u32.to_le_bytes());
        create_body.extend_from_slice(&0u32.to_le_bytes());
        create_body.extend_from_slice(&0u32.to_le_bytes());
        create_body.extend_from_slice(b"short_file.txt\0");
        assert_eq!(call_op(35, 14, proj_ino, &create_body, 16), KIRI_FS_HVC_DECLINED);
        assert!(!base.join("short_file.txt").exists());

        // 4. Lookup keep.txt, then verify OPEN(O_TRUNC) and SETATTR(FATTR_SIZE) decline without truncating.
        assert_eq!(call_op(1, 15, proj_ino, b"keep.txt\0", 128), 144);
        mem.read_bytes(out_body_addr, &mut entry_out).unwrap();
        let keep_ino = u64::from_le_bytes(entry_out[0..8].try_into().unwrap());

        let mut open_trunc = [0u8; 8];
        open_trunc[0..4].copy_from_slice(&(1u32 | 0o1000).to_le_bytes()); // O_WRONLY | O_TRUNC
        assert_eq!(call_op(14, 16, keep_ino, &open_trunc, 16), KIRI_FS_HVC_DECLINED);
        assert_eq!(std::fs::read(base.join("keep.txt")).unwrap(), b"must-not-truncate");

        let mut setattr_size = [0u8; 88];
        setattr_size[0..4].copy_from_slice(&(1u32 << 3).to_le_bytes()); // FATTR_SIZE
        assert_eq!(call_op(4, 17, keep_ino, &setattr_size, 104), KIRI_FS_HVC_DECLINED);
        assert_eq!(std::fs::read(base.join("keep.txt")).unwrap(), b"must-not-truncate");

        // 4b. CREATE(O_TRUNC) succeeds inline for a brand-new file (optimistic
        //     O_EXCL), and declines WITHOUT truncating when targeting an existing file.
        let mut create_trunc_new = Vec::new();
        create_trunc_new.extend_from_slice(&(1u32 | 0o1000).to_le_bytes()); // O_WRONLY | O_TRUNC
        create_trunc_new.extend_from_slice(&0o644u32.to_le_bytes());
        create_trunc_new.extend_from_slice(&0u32.to_le_bytes());
        create_trunc_new.extend_from_slice(&0u32.to_le_bytes());
        create_trunc_new.extend_from_slice(b"brand_new_trunc.txt\0");
        assert_eq!(call_op(35, 170, proj_ino, &create_trunc_new, 128 + 16), 160);
        assert!(base.join("brand_new_trunc.txt").exists());

        let mut create_trunc_existing = Vec::new();
        create_trunc_existing.extend_from_slice(&(1u32 | 0o1000).to_le_bytes()); // O_WRONLY | O_TRUNC
        create_trunc_existing.extend_from_slice(&0o644u32.to_le_bytes());
        create_trunc_existing.extend_from_slice(&0u32.to_le_bytes());
        create_trunc_existing.extend_from_slice(&0u32.to_le_bytes());
        create_trunc_existing.extend_from_slice(b"keep.txt\0");
        assert_eq!(call_op(35, 171, proj_ino, &create_trunc_existing, 128 + 16), KIRI_FS_HVC_DECLINED);
        assert_eq!(std::fs::read(base.join("keep.txt")).unwrap(), b"must-not-truncate");

        // 4c. FUSE_FLUSH (25) returns -ENOSYS (-38) inline so Linux sets fc->no_flush = 1.
        assert_eq!(call_op(25, 172, keep_ino, &[0u8; 24], 0), 16);
        let mut flush_hdr = [0u8; 16];
        mem.read_bytes(out_hdr_addr, &mut flush_hdr).unwrap();
        assert_eq!(i32::from_le_bytes(flush_hdr[4..8].try_into().unwrap()), -38);

        // 5. RENAME (12) and RENAME2 (45) must decline so vCPUs never wait on rename_mu.
        let mut rename_body = Vec::new();
        rename_body.extend_from_slice(&proj_ino.to_le_bytes());
        rename_body.extend_from_slice(b"keep.txt\0moved.txt\0");
        assert_eq!(call_op(12, 18, proj_ino, &rename_body, 0), KIRI_FS_HVC_DECLINED);
        assert!(base.join("keep.txt").exists());
        assert!(!base.join("moved.txt").exists());

        // 6. Small local APFS directories execute READDIR/READDIRPLUS(offset == 0)
        //    inline in one `getattrlistbulk(2)` batch; READDIRPLUS(offset > 0) and
        //    multi-batch large directories decline cleanly to the async worker pool.
        assert_eq!(call_op(27, 19, proj_ino, &[0u8; 8], 16), 32); // FUSE_OPENDIR
        let mut opendir_out = [0u8; 16];
        mem.read_bytes(out_body_addr, &mut opendir_out).unwrap();
        let dir_fh = u64::from_le_bytes(opendir_out[0..8].try_into().unwrap());
        let mut readdir_body = [0u8; 20];
        readdir_body[0..8].copy_from_slice(&dir_fh.to_le_bytes());
        readdir_body[8..16].copy_from_slice(&0u64.to_le_bytes()); // offset == 0
        readdir_body[16..20].copy_from_slice(&4096u32.to_le_bytes());
        let rd_rc = call_op(28, 20, proj_ino, &readdir_body, 4096);
        assert!(rd_rc > 16 && rd_rc < KIRI_FS_HVC_STATUS, "small APFS READDIR(0) should succeed inline, got {rd_rc}");
        let rdp_rc = call_op(44, 201, proj_ino, &readdir_body, 4096);
        assert!(rdp_rc > 16 && rdp_rc < KIRI_FS_HVC_STATUS, "small APFS READDIRPLUS(0) should succeed inline, got {rdp_rc}");
        readdir_body[8..16].copy_from_slice(&1u64.to_le_bytes()); // offset == 1
        assert_eq!(call_op(44, 21, proj_ino, &readdir_body, 4096), KIRI_FS_HVC_DECLINED);

        // Large directory (> 1 64 KiB getattrlistbulk batch) must decline READDIRPLUS(0).
        let big_dir = base.join("bigdir");
        std::fs::create_dir_all(&big_dir).unwrap();
        for i in 0..700 {
            std::fs::write(big_dir.join(format!("long_benchmark_entry_name_{i:04}.txt")), b"").unwrap();
        }
        assert_eq!(call_op(1, 202, proj_ino, b"bigdir\0", 128), 144);
        mem.read_bytes(out_body_addr, &mut entry_out).unwrap();
        let big_ino = u64::from_le_bytes(entry_out[0..8].try_into().unwrap());
        assert_eq!(call_op(27, 203, big_ino, &[0u8; 8], 16), 32);
        mem.read_bytes(out_body_addr, &mut opendir_out).unwrap();
        let big_fh = u64::from_le_bytes(opendir_out[0..8].try_into().unwrap());
        readdir_body[0..8].copy_from_slice(&big_fh.to_le_bytes());
        readdir_body[8..16].copy_from_slice(&0u64.to_le_bytes());
        assert_eq!(call_op(44, 204, big_ino, &readdir_body, 4096), KIRI_FS_HVC_DECLINED);

        // 7. Oversized FUSE_WRITE (> 128 KiB) declines via header pre-check before copying payload.
        let mut write_hdr = [0u8; 40];
        let big_w = 128 * 1024u32 + 4096;
        write_hdr[0..4].copy_from_slice(&(80 + big_w).to_le_bytes());
        write_hdr[4..8].copy_from_slice(&16u32.to_le_bytes()); // FUSE_WRITE
        write_hdr[8..16].copy_from_slice(&21u64.to_le_bytes());
        write_hdr[16..24].copy_from_slice(&keep_ino.to_le_bytes());
        let mut write_in = [0u8; 40];
        write_in[16..20].copy_from_slice(&big_w.to_le_bytes());
        mem.write_bytes(in_hdr_addr, &write_hdr).unwrap();
        mem.write_bytes(in_arg_addr, &write_in).unwrap();
        let wtbl = encode_table(
            1,
            3,
            &[(in_hdr_addr, 40), (in_arg_addr, 40), (RAM_BASE + 0x10000, big_w), (out_hdr_addr, 16), (out_body_addr, 8)],
        );
        mem.write_bytes(tbl_addr, &wtbl).unwrap();
        assert_eq!(handle_call(&pooled, &mem, tbl_addr, wtbl.len() as u64, desc_ipa), KIRI_FS_HVC_DECLINED);

        pooled.join();
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn direct_fs_does_not_downgrade_completed_reply_on_mid_call_reset() {
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicBool, Ordering};
        use crate::hvf::virtio::ConcurrentVirtioDevice;

        struct ResetMidCallDev {
            ran: Arc<AtomicBool>,
            on_exec: Mutex<Option<Box<dyn FnOnce() + Send>>>,
        }
        impl ConcurrentVirtioDevice for ResetMidCallDev {
            fn device_id(&self) -> u32 {
                26
            }
            fn device_features(&self) -> u64 {
                1 << 32
            }
            fn num_queues(&self) -> usize {
                2
            }
            fn execute_request(&self, _: usize, _: &[u8], _: u64) -> Option<Vec<u8>> {
                None
            }
            fn execute_direct_request(&self, _: usize, _: &[u8], _: usize, _: u64) -> Option<Vec<u8>> {
                self.ran.store(true, Ordering::SeqCst);
                if let Some(cb) = self.on_exec.lock().unwrap().take() {
                    cb();
                }
                Some(vec![16, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0])
            }
        }

        let mem = Arc::new(GuestMemory::new_for_test(1024 * 1024));
        let ran = Arc::new(AtomicBool::new(false));
        let dev = ResetMidCallDev { ran: Arc::clone(&ran), on_exec: Mutex::new(None) };
        let pooled = Arc::new(
            PooledVirtioMmio::spawn_with_sink(
                "test-direct-reset",
                1,
                Arc::new(NoopIrq),
                Arc::clone(&mem),
                dev,
                false,
            )
            .unwrap(),
        );
        let desc_ipa = RAM_BASE + 0x8000;
        pooled.mmio_write(0x030, 4, 1);
        pooled.mmio_write(0x080, 4, desc_ipa & 0xffff_ffff);
        pooled.mmio_write(0x084, 4, desc_ipa >> 32);
        pooled.mmio_write(0x044, 4, 1);

        let pooled_for_cb = Arc::clone(&pooled);
        *pooled.dev().on_exec.lock().unwrap() = Some(Box::new(move || {
            pooled_for_cb.mmio_write(0x070, 4, 0); // concurrent device reset mid-execution
        }));

        // Completed execution must return Some(reply) instead of None so the
        // guest does not retry and duplicate a committed operation.
        let reply = pooled.execute_direct(desc_ipa, &[0u8; 40], 16);
        assert!(ran.load(Ordering::SeqCst));
        assert!(reply.is_some());

        // Subsequent calls after the reset decline cleanly.
        assert!(pooled.execute_direct(desc_ipa, &[0u8; 40], 16).is_none());
        pooled.join();
    }
}
