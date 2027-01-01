//! On-demand static QEMU `binfmt_misc` registration inside the macOS Linux VM.
//!
//! Runs inside a forked `copy.rs` child over `COPY_PORT` (`copy_op::BINFMT`)
//! so streaming an 8-12 MiB static QEMU interpreter never blocks `kiri-init`'s
//! single-threaded event loop.
//!
//! Security and lifecycle invariants:
//! - Strictly VM-only: refused on Linux hosts / WSL 2 (`is_host_process()`) so
//!   Kiri never mutates the host OS's `/proc/sys/fs/binfmt_misc`, and refused
//!   in isolated `kiri box` sandbox VMs (`is_box_mode()`).
//! - Never registers `qemu-x86_64` when Apple's Rosetta `binfmt_misc` handler
//!   is active.
//! - Registers with flags `PF` (preserve `argv[0]` + open interpreter fd at
//!   registration time so it works inside every container rootfs) and never
//!   sets the `C` (credentials) flag.
//! - Validates ELF magic, 64-bit little-endian class/data, executable/PIE
//!   `e_type`, and native guest `e_machine`, bounded to `MAX_BINFMT_BINARY`.

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use kiri_proto::{CopySpec, Msg, copy_flags};

use super::sys;

/// Where static QEMU interpreters are placed inside the VM's tmpfs.
const BINFMT_DIR: &str = "/run/kiri/binfmt";
const BINFMT_ROOT: &str = "/proc/sys/fs/binfmt_misc";

/// Maximum accepted static QEMU interpreter binary size (32 MiB).
pub const MAX_BINFMT_BINARY: u64 = 32 << 20;

/// Maximum single chunk size accepted over `COPY_PORT` for `BINFMT`.
const MAX_CHUNK: usize = 1 << 20;

/// All recognized handler names reported by `status`.
const KNOWN_HANDLERS: &[&str] = &["rosetta", "qemu-x86_64", "qemu-i386", "qemu-aarch64", "qemu-arm"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BinfmtSpec {
    name: &'static str,
    magic: &'static [u8],
    mask: &'static [u8],
}

const SPEC_X86_64: BinfmtSpec = BinfmtSpec {
    name: "qemu-x86_64",
    magic: b"\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00\x3e\x00",
    mask: b"\xff\xff\xff\xff\xff\xfe\xfe\x00\xff\xff\xff\xff\xff\xff\xff\xff\xfe\xff\xff\xff",
};

const SPEC_I386: BinfmtSpec = BinfmtSpec {
    name: "qemu-i386",
    magic: b"\x7fELF\x01\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00\x03\x00",
    mask: b"\xff\xff\xff\xff\xff\xfe\xfe\x00\xff\xff\xff\xff\xff\xff\xff\xff\xfe\xff\xff\xff",
};

const SPEC_AARCH64: BinfmtSpec = BinfmtSpec {
    name: "qemu-aarch64",
    magic: b"\x7fELF\x02\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00\xb7\x00",
    mask: b"\xff\xff\xff\xff\xff\xff\xff\x00\xff\xff\xff\xff\xff\xff\xff\xff\xfe\xff\xff\xff",
};

const SPEC_ARM: BinfmtSpec = BinfmtSpec {
    name: "qemu-arm",
    magic: b"\x7fELF\x01\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00\x28\x00",
    mask: b"\xff\xff\xff\xff\xff\xff\xff\x00\xff\xff\xff\xff\xff\xff\xff\xff\xfe\xff\xff\xff",
};

/// Returns the `binfmt_misc` spec allowed on a guest of `guest_arch`
/// (`"aarch64"` or `"x86_64"`). Native architectures are never registered.
fn spec_for_guest(name: &str, guest_arch: &str) -> Option<BinfmtSpec> {
    match (guest_arch, name) {
        ("aarch64", "qemu-x86_64") => Some(SPEC_X86_64),
        ("aarch64", "qemu-i386") => Some(SPEC_I386),
        ("aarch64", "qemu-arm") => Some(SPEC_ARM),
        ("x86_64", "qemu-aarch64") => Some(SPEC_AARCH64),
        ("x86_64", "qemu-arm") => Some(SPEC_ARM),
        ("x86_64", "qemu-i386") => Some(SPEC_I386),
        _ => None,
    }
}

/// Native ELF `e_machine` for `guest_arch`.
fn native_elf_machine(guest_arch: &str) -> Option<u16> {
    match guest_arch {
        "aarch64" => Some(0x00b7), // EM_AARCH64
        "x86_64" => Some(0x003e),  // EM_X86_64
        _ => None,
    }
}

/// Validates that `head` starts with a 64-bit little-endian ELF executable or
/// PIE binary compiled for `expected_machine`.
fn validate_elf_header(head: &[u8], expected_machine: u16) -> io::Result<()> {
    if head.len() < 20 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "binfmt interpreter binary is truncated"));
    }
    if &head[0..4] != b"\x7fELF" {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "binfmt interpreter is not an ELF binary"));
    }
    if head[4] != 2 || head[5] != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "binfmt interpreter must be a 64-bit little-endian ELF binary",
        ));
    }
    let e_type = u16::from_le_bytes([head[16], head[17]]);
    if e_type != 2 && e_type != 3 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("binfmt interpreter has unsupported ELF type {e_type}"),
        ));
    }
    let e_machine = u16::from_le_bytes([head[18], head[19]]);
    if e_machine != expected_machine {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("binfmt interpreter ELF machine 0x{e_machine:04x} does not match guest 0x{expected_machine:04x}"),
        ));
    }
    Ok(())
}

/// Verifies an ELF64 binary file has no `PT_INTERP` program header (is
/// statically linked), because `binfmt_misc` with `PF` pins only the
/// interpreter fd and cannot load host shared libraries inside a container.
fn validate_static_elf_file(path: &Path, expected_machine: u16) -> io::Result<()> {
    let mut f = File::open(path)?;
    let mut ehdr = [0u8; 64];
    f.read_exact(&mut ehdr)?;
    validate_elf_header(&ehdr, expected_machine)?;
    let e_phoff = u64::from_le_bytes(ehdr[32..40].try_into().expect("8 bytes"));
    let e_phentsize = u16::from_le_bytes([ehdr[54], ehdr[55]]) as usize;
    let e_phnum = u16::from_le_bytes([ehdr[56], ehdr[57]]) as usize;
    if e_phnum == 0 {
        return Ok(());
    }
    if e_phentsize < 56 || e_phnum > 512 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "binfmt interpreter has invalid ELF program headers"));
    }
    let table_len = e_phentsize.saturating_mul(e_phnum);
    if e_phoff.saturating_add(table_len as u64) > MAX_BINFMT_BINARY {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "binfmt interpreter program headers exceed limit"));
    }
    f.seek(SeekFrom::Start(e_phoff))?;
    let mut phdrs = vec![0u8; table_len];
    f.read_exact(&mut phdrs)?;
    for chunk in phdrs.chunks_exact(e_phentsize) {
        let p_type = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        if p_type == 3 {
            // PT_INTERP
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "binfmt interpreter is dynamically linked (PT_INTERP present); static binary required",
            ));
        }
    }
    Ok(())
}

/// Formats the `/proc/sys/fs/binfmt_misc/register` line with flags `PF`
/// (preserve `argv[0]` + fix binary open fd; never `C`).
fn register_line(spec: BinfmtSpec, interpreter: &str) -> String {
    let hex = |b: &[u8]| b.iter().map(|x| format!("\\x{x:02x}")).collect::<String>();
    format!(":{}:M::{}:{}:{interpreter}:PF", spec.name, hex(spec.magic), hex(spec.mask))
}

fn handler_enabled(binfmt_root: &Path, name: &str) -> bool {
    fs::read_to_string(binfmt_root.join(name))
        .ok()
        .is_some_and(|s| s.lines().next() == Some("enabled"))
}

fn list_enabled_handlers(binfmt_root: &Path) -> Vec<&'static str> {
    KNOWN_HANDLERS.iter().copied().filter(|name| handler_enabled(binfmt_root, name)).collect()
}

fn ensure_binfmt_mounted() -> io::Result<()> {
    let register = Path::new(BINFMT_ROOT).join("register");
    if register.exists() {
        return Ok(());
    }
    // Call libc::mount directly so EBUSY raw_os_error is preserved.
    // SAFETY: valid NUL-terminated C strings for mount(2).
    let rc = unsafe {
        libc::mount(
            c"binfmt_misc".as_ptr(),
            c"/proc/sys/fs/binfmt_misc".as_ptr(),
            c"binfmt_misc".as_ptr(),
            0,
            std::ptr::null(),
        )
    };
    if rc == 0 {
        return Ok(());
    }
    let e = io::Error::last_os_error();
    if (e.raw_os_error() == Some(libc::EBUSY) || register.exists()) && register.exists() {
        return Ok(());
    }
    Err(io::Error::new(e.kind(), format!("mount binfmt_misc: {e}")))
}

fn write_register_line(root: &Path, name: &str, line: &str) -> io::Result<()> {
    // Use fs::write directly (not sys::write_file) so raw_os_error() == EEXIST
    // is preserved for concurrent registration idempotency.
    match fs::write(root.join("register"), line.as_bytes()) {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(libc::EEXIST) && handler_enabled(root, name) => Ok(()),
        Err(e) => Err(io::Error::new(e.kind(), format!("register binfmt {name}: {e}"))),
    }
}

fn send_done(conn: &mut File) -> io::Result<()> {
    let mut out = Vec::with_capacity(16);
    Msg::CopyDone.encode(&mut out);
    conn.write_all(&out)
}

/// Drains a `copy_flags::CHUNKED` stream up to `MAX_BINFMT_BINARY` bytes so
/// the host side never sees EPIPE when a handler is already registered.
fn drain_chunked(conn: &mut File) -> io::Result<()> {
    let mut total = 0u64;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let mut len_buf = [0u8; 4];
        conn.read_exact(&mut len_buf)?;
        let len = u32::from_le_bytes(len_buf) as usize;
        if len == 0 {
            return Ok(());
        }
        if len > MAX_CHUNK {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "binfmt chunk exceeds limit"));
        }
        total = total.saturating_add(len as u64);
        if total > MAX_BINFMT_BINARY {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "binfmt binary exceeds 32 MiB limit"));
        }
        let mut rem = len;
        while rem > 0 {
            let take = rem.min(buf.len());
            conn.read_exact(&mut buf[..take])?;
            rem -= take;
        }
    }
}

/// Streams a `copy_flags::CHUNKED` ELF binary to `tmp_path`, checking size and
/// ELF header before closing and syncing.
fn recv_elf_chunked(conn: &mut File, tmp_path: &Path, expected_machine: u16) -> io::Result<()> {
    let mut file = File::create(tmp_path)?;
    let mut total = 0u64;
    let mut head = Vec::with_capacity(20);
    let mut head_checked = false;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let mut len_buf = [0u8; 4];
        conn.read_exact(&mut len_buf)?;
        let len = u32::from_le_bytes(len_buf) as usize;
        if len == 0 {
            break;
        }
        if len > MAX_CHUNK {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "binfmt chunk exceeds limit"));
        }
        total = total.saturating_add(len as u64);
        if total > MAX_BINFMT_BINARY {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "binfmt binary exceeds 32 MiB limit"));
        }
        let mut rem = len;
        while rem > 0 {
            let take = rem.min(buf.len());
            conn.read_exact(&mut buf[..take])?;
            if head.len() < 20 {
                let need = (20 - head.len()).min(take);
                head.extend_from_slice(&buf[..need]);
            }
            if !head_checked && head.len() >= 20 {
                validate_elf_header(&head, expected_machine)?;
                head_checked = true;
            }
            file.write_all(&buf[..take])?;
            rem -= take;
        }
    }
    if !head_checked {
        validate_elf_header(&head, expected_machine)?;
    }
    file.set_permissions(fs::Permissions::from_mode(0o755))?;
    file.sync_all()?;
    Ok(())
}

struct FlockGuard(File);

impl Drop for FlockGuard {
    fn drop(&mut self) {
        // SAFETY: unlocking a valid open descriptor we own.
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

fn lock_binfmt_dir(dir: &Path) -> io::Result<FlockGuard> {
    fs::create_dir_all(dir)?;
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o755));
    let lock_file = fs::OpenOptions::new().create(true).read(true).write(true).open(dir.join(".lock"))?;
    // SAFETY: locking a valid open descriptor we own.
    sys::check(unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX) } as _, "flock binfmt")?;
    Ok(FlockGuard(lock_file))
}

/// Serves `copy_op::BINFMT` over `COPY_PORT` inside the forked copy child.
pub fn serve(conn: &mut File, spec: &CopySpec<'_>) -> io::Result<()> {
    if super::transport::is_host_process() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "on-demand binfmt registration is only supported inside the macOS Linux VM",
        ));
    }
    if super::agent::is_box_mode() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "binfmt registration is disabled inside kiri box sandboxes",
        ));
    }

    if spec.id == "status" {
        let mut names = list_enabled_handlers(Path::new(BINFMT_ROOT));
        if super::rosetta::is_registered() && !names.contains(&"rosetta") {
            names.insert(0, "rosetta");
        }
        let body = if names.is_empty() { String::new() } else { format!("{}\n", names.join("\n")) };
        send_done(conn)?;
        if !body.is_empty() {
            let bytes = body.as_bytes();
            conn.write_all(&(bytes.len() as u32).to_le_bytes())?;
            conn.write_all(bytes)?;
        }
        conn.write_all(&0u32.to_le_bytes())?;
        return send_done(conn);
    }

    if spec.flags & copy_flags::CHUNKED == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "binfmt install requires chunked transfer",
        ));
    }
    let guest_arch = std::env::consts::ARCH;
    let Some(bf) = spec_for_guest(spec.id, guest_arch) else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unsupported binfmt handler {:?} for {guest_arch} guest", spec.id),
        ));
    };
    let Some(expected_machine) = native_elf_machine(guest_arch) else {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("unsupported guest architecture {guest_arch}"),
        ));
    };

    let dir = PathBuf::from(BINFMT_DIR);
    let _lock = lock_binfmt_dir(&dir)?;
    ensure_binfmt_mounted()?;

    let root = Path::new(BINFMT_ROOT);
    // Never shadow an active Apple Rosetta handler with qemu-x86_64.
    if bf.name == "qemu-x86_64" && (super::rosetta::is_registered() || handler_enabled(root, "rosetta")) {
        drain_chunked(conn)?;
        return send_done(conn);
    }
    if handler_enabled(root, bf.name) {
        drain_chunked(conn)?;
        return send_done(conn);
    }

    let tmp_path = dir.join(format!(".{}.tmp.{}", bf.name, std::process::id()));
    let final_path = dir.join(bf.name);
    if let Err(e) = recv_elf_chunked(conn, &tmp_path, expected_machine).and_then(|()| validate_static_elf_file(&tmp_path, expected_machine)) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp_path, &final_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }

    let line = register_line(bf, &final_path.to_string_lossy());
    write_register_line(root, bf.name, &line)?;
    send_done(conn)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_elf(class: u8, data: u8, e_type: u16, e_machine: u16) -> Vec<u8> {
        let mut h = vec![0u8; 64];
        h[0..4].copy_from_slice(b"\x7fELF");
        h[4] = class;
        h[5] = data;
        h[6] = 1;
        h[16..18].copy_from_slice(&e_type.to_le_bytes());
        h[18..20].copy_from_slice(&e_machine.to_le_bytes());
        h
    }

    #[test]
    fn binfmt_allowlist_and_register_lines_use_pf_without_c() {
        // Apple Silicon (aarch64) guest allows x86_64, i386, arm; never native aarch64.
        assert!(spec_for_guest("qemu-x86_64", "aarch64").is_some());
        assert!(spec_for_guest("qemu-i386", "aarch64").is_some());
        assert!(spec_for_guest("qemu-arm", "aarch64").is_some());
        assert!(spec_for_guest("qemu-aarch64", "aarch64").is_none());
        assert!(spec_for_guest("rosetta", "aarch64").is_none());
        assert!(spec_for_guest("../evil", "aarch64").is_none());

        // Intel Mac (x86_64) guest allows aarch64, arm, i386; never native x86_64.
        assert!(spec_for_guest("qemu-aarch64", "x86_64").is_some());
        assert!(spec_for_guest("qemu-arm", "x86_64").is_some());
        assert!(spec_for_guest("qemu-i386", "x86_64").is_some());
        assert!(spec_for_guest("qemu-x86_64", "x86_64").is_none());

        for spec in [SPEC_X86_64, SPEC_I386, SPEC_AARCH64, SPEC_ARM] {
            let line = register_line(spec, &format!("/run/kiri/binfmt/{}", spec.name));
            assert!(line.ends_with(":PF"), "must use PF without C flag: {line}");
            assert!(!line.ends_with(":PCF") && !line.ends_with(":OCF") && !line.ends_with(":CF"), "must not set C flag: {line}");
            assert_eq!(spec.magic.len(), 20);
            assert_eq!(spec.mask.len(), 20);
        }
    }

    #[test]
    fn elf_validation_enforces_native_guest_machine() {
        assert!(validate_elf_header(&fake_elf(2, 1, 2, 0x00b7), 0x00b7).is_ok());
        assert!(validate_elf_header(&fake_elf(2, 1, 3, 0x003e), 0x003e).is_ok());
        assert!(validate_elf_header(&fake_elf(2, 1, 2, 0x003e), 0x00b7).is_err(), "wrong arch rejected");
        assert!(validate_elf_header(&fake_elf(1, 1, 2, 0x00b7), 0x00b7).is_err(), "32-bit rejected");
        assert!(validate_elf_header(&fake_elf(2, 2, 2, 0x00b7), 0x00b7).is_err(), "big-endian rejected");
        assert!(validate_elf_header(&fake_elf(2, 1, 1, 0x00b7), 0x00b7).is_err(), "relocatable object rejected");
        assert_eq!(validate_elf_header(b"#!/bin/sh\n", 0x00b7).is_err(), true, "script rejected");
        assert!(validate_elf_header(b"\x7fELF", 0x00b7).is_err(), "truncated rejected");

        // PT_INTERP (dynamically linked) rejection vs static PT_LOAD acceptance.
        let dir = std::env::temp_dir().join(format!("kiri-binfmt-elf-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let make_phdr_elf = |p_type: u32| -> Vec<u8> {
            let mut b = fake_elf(2, 1, 3, 0x00b7);
            b[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff = 64
            b[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize = 56
            b[56..58].copy_from_slice(&1u16.to_le_bytes()); // e_phnum = 1
            let mut ph = vec![0u8; 56];
            ph[0..4].copy_from_slice(&p_type.to_le_bytes());
            b.extend_from_slice(&ph);
            b
        };
        let static_p = dir.join("static");
        let dyn_p = dir.join("dynamic");
        fs::write(&static_p, make_phdr_elf(1)).unwrap(); // PT_LOAD
        fs::write(&dyn_p, make_phdr_elf(3)).unwrap(); // PT_INTERP
        assert!(validate_static_elf_file(&static_p, 0x00b7).is_ok());
        assert!(validate_static_elf_file(&dyn_p, 0x00b7).is_err(), "dynamic PT_INTERP must be rejected");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_lists_only_enabled_known_handlers() {
        let dir = std::env::temp_dir().join(format!("kiri-binfmt-status-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("rosetta"), "enabled\ninterpreter /run/rosetta/rosetta\n").unwrap();
        fs::write(dir.join("qemu-i386"), "enabled\ninterpreter /run/kiri/binfmt/qemu-i386\n").unwrap();
        fs::write(dir.join("qemu-x86_64"), "disabled\ninterpreter /run/kiri/binfmt/qemu-x86_64\n").unwrap();
        fs::write(dir.join("unrelated"), "enabled\n").unwrap();
        assert_eq!(list_enabled_handlers(&dir), vec!["rosetta", "qemu-i386"]);
        let _ = fs::remove_dir_all(&dir);
    }
}
