//! Unified on-demand static QEMU multi-architecture emulation for macOS VMs.
//!
//! Zero app-bundle bloat: static QEMU 10.2.3 binaries from `tonistiigi/binfmt`
//! (`cli_pins::QEMU_RELEASE_TAG`) are downloaded once on first foreign-arch
//! container start or build into `<app-data>/qemu/<version>/`, verified against
//! their pinned SHA-256 digest, extracted safely in Rust, and streamed into the
//! live macOS Linux VM over `COPY_PORT` (`copy_op::BINFMT`) where `kiri-init`
//! registers them in `/proc/sys/fs/binfmt_misc` with `PF` flags (never `C`).
//!
//! - Apple Silicon + VZ + Rosetta: `linux/amd64` continues to run through
//!   Apple's Rosetta (never shadowed by `qemu-x86_64`); `linux/386` and
//!   `linux/arm` can use on-demand QEMU.
//! - Apple Silicon + HVF (default VMM) or VZ without Rosetta: `linux/amd64`,
//!   `linux/386`, and `linux/arm` use on-demand static QEMU (`#1677`).
//! - Intel Mac: `linux/arm64`, `linux/arm`, and `linux/386` use on-demand
//!   static QEMU (`#59`, `#116`).
//! - Linux hosts and WSL 2: never mutated by Kiri; they continue using any
//!   host-installed `binfmt_misc` handlers.

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use flate2::read::GzDecoder;
use kiri_image::Platform;
use tar::{Archive, EntryType};

use crate::cli_pins::{QEMU_LINUX_AMD64, QEMU_LINUX_ARM64, QEMU_VERSION, qemu_url};

/// Maximum accepted static QEMU binary size (32 MiB), matching `kiri-init`.
const MAX_QEMU_BINARY: u64 = 32 << 20;

/// Foreign architectures supported via on-demand static QEMU in the macOS VM.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum QemuArch {
    X86_64,
    I386,
    Aarch64,
    Arm,
}

impl QemuArch {
    /// Exact binary filename inside the `tonistiigi/binfmt` tarball and
    /// `binfmt_misc` handler name inside the guest.
    pub(crate) fn handler_name(self) -> &'static str {
        match self {
            Self::X86_64 => "qemu-x86_64",
            Self::I386 => "qemu-i386",
            Self::Aarch64 => "qemu-aarch64",
            Self::Arm => "qemu-arm",
        }
    }

    pub(crate) fn oci_label(self) -> &'static str {
        match self {
            Self::X86_64 => "linux/amd64",
            Self::I386 => "linux/386",
            Self::Aarch64 => "linux/arm64",
            Self::Arm => "linux/arm",
        }
    }
}

/// How the macOS Linux VM executes binaries for an OCI image platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EmulationNeed {
    /// Runs natively on the guest CPU without translation.
    Native,
    /// Apple Silicon VZ with Rosetta installed (`linux/amd64`).
    Rosetta,
    /// Runs through on-demand static QEMU registered in guest `binfmt_misc`.
    Qemu(QemuArch),
    /// Platform is not executable in the Linux VM (e.g. `linux/s390x`, `windows/amd64`).
    Unsupported,
}

/// Parses an OCI platform string (`linux/amd64`, `linux/arm64/v8`, `linux/arm/v7`,
/// `amd64`, `linux`, etc.) into `(os, arch)` normalized to Docker/OCI names.
pub(crate) fn parse_os_arch(raw: &str, host_arch: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut parts = trimmed.split('/');
    let first = parts.next()?.trim().to_ascii_lowercase();
    let (os, arch) = match parts.next() {
        Some(a) => (first, a.trim().to_ascii_lowercase()),
        None => {
            if first == "linux" {
                let native = match host_arch {
                    "aarch64" => "arm64",
                    "x86_64" => "amd64",
                    other => other,
                };
                ("linux".to_owned(), native.to_owned())
            } else {
                ("linux".to_owned(), first)
            }
        }
    };
    let arch = match arch.as_str() {
        "x86_64" | "x86-64" => "amd64".to_owned(),
        "aarch64" => "arm64".to_owned(),
        "i386" | "i686" => "386".to_owned(),
        _ => arch,
    };
    Some((os, arch))
}

/// Decides how a macOS Linux VM of `host_arch` (`"aarch64"` or `"x86_64"`)
/// executes `platform` given whether Rosetta is active.
pub(crate) fn need_for_platform(platform: &str, host_arch: &str, rosetta_active: bool) -> EmulationNeed {
    let Some((os, arch)) = parse_os_arch(platform, host_arch) else {
        return EmulationNeed::Native;
    };
    if os != "linux" {
        return EmulationNeed::Unsupported;
    }
    match (host_arch, arch.as_str()) {
        ("aarch64", "arm64") => EmulationNeed::Native,
        ("aarch64", "amd64") => {
            if rosetta_active {
                EmulationNeed::Rosetta
            } else {
                EmulationNeed::Qemu(QemuArch::X86_64)
            }
        }
        ("aarch64", "386") => EmulationNeed::Qemu(QemuArch::I386),
        ("aarch64", "arm") => EmulationNeed::Qemu(QemuArch::Arm),

        ("x86_64", "amd64") => EmulationNeed::Native,
        ("x86_64", "arm64") => EmulationNeed::Qemu(QemuArch::Aarch64),
        ("x86_64", "arm") => EmulationNeed::Qemu(QemuArch::Arm),
        ("x86_64", "386") => EmulationNeed::Qemu(QemuArch::I386),
        _ => EmulationNeed::Unsupported,
    }
}

/// Platforms executable on a macOS guest of `host_arch` (native + emulated).
pub(crate) fn supported_mac_platforms_label(host_arch: &str) -> &'static str {
    match host_arch {
        "x86_64" => "linux/amd64, linux/arm64, linux/arm, and linux/386",
        _ => "linux/arm64, linux/amd64, linux/arm, and linux/386",
    }
}

/// Returns a refusal message when none of `platforms` can run on a macOS VM of
/// `host_arch` (neither natively nor via Rosetta/QEMU).
pub(crate) fn mac_unsupported_refusal_for(image: &str, platforms: &[String], host_arch: &str) -> Option<String> {
    if platforms.iter().any(|p| need_for_platform(p, host_arch, false) != EmulationNeed::Unsupported) {
        return None;
    }
    let built = if platforms.is_empty() {
        "no platform Kiri can run".to_owned()
    } else {
        platforms.join(", ")
    };
    let arch_name = if host_arch == "x86_64" { "Intel Mac" } else { "Apple Silicon Mac" };
    Some(format!(
        "{image} is built for {built}, and this {arch_name} supports {}: use an image built for a supported Linux architecture",
        supported_mac_platforms_label(host_arch)
    ))
}

/// Picks an automatic fallback pull platform when the native platform is absent
/// from `available` and the user did not explicitly request `--platform`.
/// Preserves exact ARM variants (preferring `v7`, then `v6`, then `v5`, then
/// the first available `linux/arm` entry) so index resolution always matches.
/// Returns `(platform, translator_description)`.
pub(crate) fn mac_pull_fallback_for(
    wanted: &Platform,
    available: &[String],
    host_arch: &str,
    rosetta_active: bool,
) -> Option<(Platform, &'static str)> {
    if wanted.os != "linux" {
        return None;
    }
    let has = |prefix: &str| {
        available
            .iter()
            .any(|a| a == prefix || a.starts_with(&format!("{prefix}/")))
    };
    let pick_arm = || -> Option<Platform> {
        for pref in ["linux/arm/v7", "linux/arm/v6", "linux/arm/v5", "linux/arm"] {
            if available.iter().any(|a| a == pref) {
                return Platform::parse(pref);
            }
        }
        available
            .iter()
            .find(|a| a.starts_with("linux/arm/"))
            .and_then(|a| Platform::parse(a))
    };
    match host_arch {
        "aarch64" => {
            if wanted.architecture != "amd64" && has("linux/amd64") {
                let via = if rosetta_active { "Rosetta" } else { "QEMU (emulated)" };
                return Some((Platform::new("linux", "amd64"), via));
            }
            if wanted.architecture != "arm"
                && let Some(p) = pick_arm()
            {
                return Some((p, "QEMU (emulated)"));
            }
            if wanted.architecture != "386" && has("linux/386") {
                return Some((Platform::new("linux", "386"), "QEMU (emulated)"));
            }
            None
        }
        "x86_64" => {
            if wanted.architecture != "arm64" && has("linux/arm64") {
                return Some((Platform::new("linux", "arm64"), "QEMU (emulated)"));
            }
            if wanted.architecture != "arm"
                && let Some(p) = pick_arm()
            {
                return Some((p, "QEMU (emulated)"));
            }
            if wanted.architecture != "386" && has("linux/386") {
                return Some((Platform::new("linux", "386"), "QEMU (emulated)"));
            }
            None
        }
        _ => None,
    }
}

/// Extra build platforms supported on macOS (reported to Kiri Forge / buildx).
pub(crate) fn extra_build_platforms_for(host_arch: &str) -> Vec<(&'static str, &'static str)> {
    match host_arch {
        "aarch64" => vec![("amd64", ""), ("386", ""), ("arm", "v7")],
        "x86_64" => vec![("arm64", ""), ("arm", "v7"), ("386", "")],
        _ => Vec::new(),
    }
}

fn guest_tarball_spec(guest_arch: &str) -> io::Result<(&'static str, (&'static str, &'static str), &'static [&'static str], u16)> {
    match guest_arch {
        "aarch64" => Ok(("arm64", QEMU_LINUX_ARM64, &["qemu-x86_64", "qemu-i386", "qemu-arm"], 0x00b7)),
        "x86_64" => Ok(("amd64", QEMU_LINUX_AMD64, &["qemu-aarch64", "qemu-arm", "qemu-i386"], 0x003e)),
        other => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("no static QEMU package available for {other} guest"),
        )),
    }
}

fn validate_elf_bytes(head: &[u8], expected_machine: u16) -> io::Result<()> {
    if head.len() < 20 || &head[0..4] != b"\x7fELF" {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "QEMU binary is not a valid ELF file"));
    }
    if head[4] != 2 || head[5] != 1 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "QEMU binary is not a 64-bit little-endian ELF",
        ));
    }
    let e_type = u16::from_le_bytes([head[16], head[17]]);
    if e_type != 2 && e_type != 3 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("QEMU binary has unexpected ELF type {e_type}"),
        ));
    }
    let e_machine = u16::from_le_bytes([head[18], head[19]]);
    if e_machine != expected_machine {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("QEMU binary ELF machine 0x{e_machine:04x} does not match guest 0x{expected_machine:04x}"),
        ));
    }
    Ok(())
}

fn validate_elf_file(path: &Path, expected_machine: u16) -> io::Result<()> {
    let meta = fs::metadata(path)?;
    if !meta.is_file() || meta.len() < 64 || meta.len() > MAX_QEMU_BINARY {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("QEMU binary {} has invalid size ({} bytes)", path.display(), meta.len()),
        ));
    }
    let mut f = File::open(path)?;
    let mut ehdr = [0u8; 64];
    f.read_exact(&mut ehdr)?;
    validate_elf_bytes(&ehdr, expected_machine)?;
    // Reject dynamically-linked binaries (`PT_INTERP`): `binfmt_misc` with `PF`
    // only pins the interpreter fd, not host shared libraries.
    let e_phoff = u64::from_le_bytes(ehdr[32..40].try_into().expect("8 bytes"));
    let e_phentsize = u16::from_le_bytes([ehdr[54], ehdr[55]]) as usize;
    let e_phnum = u16::from_le_bytes([ehdr[56], ehdr[57]]) as usize;
    if e_phnum > 0 {
        if e_phentsize < 56 || e_phnum > 512 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "QEMU binary has invalid ELF program headers"));
        }
        let table_len = e_phentsize.saturating_mul(e_phnum);
        if e_phoff.saturating_add(table_len as u64) > meta.len() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "QEMU binary program headers exceed file length"));
        }
        f.seek(SeekFrom::Start(e_phoff))?;
        let mut phdrs = vec![0u8; table_len];
        f.read_exact(&mut phdrs)?;
        for chunk in phdrs.chunks_exact(e_phentsize) {
            let p_type = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
            if p_type == 3 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("QEMU binary {} is dynamically linked (PT_INTERP present); static QEMU binary is required", path.display()),
                ));
            }
        }
    }
    Ok(())
}

/// Safely extracts only allowlisted top-level regular ELF binaries from a
/// verified `.tar.gz` archive into `dest_dir` using atomic temp-file + rename.
fn extract_qemu_tarball(
    tarball: &Path,
    dest_dir: &Path,
    wanted_names: &[&str],
    expected_machine: u16,
) -> io::Result<Vec<String>> {
    fs::create_dir_all(dest_dir)?;
    let f = File::open(tarball)?;
    let gz = GzDecoder::new(f);
    let mut archive = Archive::new(gz);
    let mut extracted = Vec::new();
    let pid = std::process::id();

    for entry in archive.entries()? {
        let mut entry = entry?;
        let raw_path = entry.path()?;
        let clean = raw_path.to_string_lossy();
        let norm = clean.strip_prefix("./").unwrap_or(&clean);
        if norm.contains('/') || norm.contains('\\') || norm == "." || norm == ".." {
            continue;
        }
        let Some(&matched) = wanted_names.iter().find(|&&w| w == norm) else {
            continue;
        };
        if entry.header().entry_type() != EntryType::Regular {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("QEMU archive entry {matched} is not a regular file"),
            ));
        }
        let size = entry.header().size()?;
        if size < 20 || size > MAX_QEMU_BINARY {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("QEMU archive entry {matched} has invalid size ({size} bytes)"),
            ));
        }
        let tmp = dest_dir.join(format!(".{matched}.tmp.{pid}"));
        let write_res = (|| -> io::Result<()> {
            let mut out = File::create(&tmp)?;
            let mut total = 0u64;
            let mut head = Vec::with_capacity(20);
            let mut head_checked = false;
            let mut buf = vec![0u8; 64 * 1024];
            loop {
                let n = entry.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                total = total.saturating_add(n as u64);
                if total > MAX_QEMU_BINARY {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("QEMU entry {matched} exceeded 32 MiB limit"),
                    ));
                }
                if head.len() < 20 {
                    let take = (20 - head.len()).min(n);
                    head.extend_from_slice(&buf[..take]);
                }
                if !head_checked && head.len() >= 20 {
                    validate_elf_bytes(&head, expected_machine)?;
                    head_checked = true;
                }
                out.write_all(&buf[..n])?;
            }
            if !head_checked {
                validate_elf_bytes(&head, expected_machine)?;
            }
            out.set_permissions(fs::Permissions::from_mode(0o755))?;
            out.sync_all()?;
            drop(out);
            validate_elf_file(&tmp, expected_machine)?;
            Ok(())
        })();
        if let Err(e) = write_res {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        let final_path = dest_dir.join(matched);
        if let Err(e) = fs::rename(&tmp, &final_path) {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        extracted.push(matched.to_owned());
    }

    Ok(extracted)
}

/// Default host cache directory for downloaded static QEMU binaries:
/// `<Store::default_root()>/qemu/<QEMU_VERSION>`.
pub(crate) fn cache_dir() -> io::Result<PathBuf> {
    Ok(kiri_image::Store::default_root()?.join("qemu").join(QEMU_VERSION))
}

/// Resolves an offline override from `KIRI_QEMU_DIR`, if configured.
fn override_binary(override_dir: Option<&Path>, name: &str, expected_machine: u16) -> io::Result<Option<PathBuf>> {
    let Some(dir) = override_dir.filter(|d| !d.as_os_str().is_empty()) else {
        return Ok(None);
    };
    let candidate = dir.join(name);
    if !candidate.exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("KIRI_QEMU_DIR is set to {} but {} was not found there", dir.display(), name),
        ));
    }
    validate_elf_file(&candidate, expected_machine)?;
    Ok(Some(candidate))
}

fn download_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

struct FileLock(File);

impl Drop for FileLock {
    fn drop(&mut self) {
        // SAFETY: unlocking a valid open descriptor owned by this guard.
        unsafe {
            libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

fn lock_cache_dir(dir: &Path) -> io::Result<FileLock> {
    fs::create_dir_all(dir)?;
    let f = fs::OpenOptions::new().create(true).read(true).write(true).open(dir.join(".lock"))?;
    // SAFETY: exclusive flock on a valid descriptor we own.
    let rc = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(FileLock(f))
}

/// Ensures the static QEMU binary for `arch` on a `guest_arch` VM is present on
/// the host (either from `KIRI_QEMU_DIR`, the local cache, or downloaded once
/// from the pinned `tonistiigi/binfmt` release and SHA-256 verified).
pub(crate) fn ensure_cached_binary(arch: QemuArch, guest_arch: &str) -> io::Result<PathBuf> {
    let (go_arch, (version, sha256), wanted_names, expected_machine) = guest_tarball_spec(guest_arch)?;
    let name = arch.handler_name();
    if !wanted_names.contains(&name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{name} is not supported on a {guest_arch} guest"),
        ));
    }
    if let Ok(raw) = std::env::var("KIRI_QEMU_DIR") {
        let trimmed = raw.trim();
        if !trimmed.is_empty()
            && let Some(path) = override_binary(Some(Path::new(trimmed)), name, expected_machine)?
        {
            return Ok(path);
        }
    }

    let dir = cache_dir()?;
    let target = dir.join(name);
    if target.is_file() && validate_elf_file(&target, expected_machine).is_ok() {
        return Ok(target);
    }

    let _guard = download_lock().lock().unwrap_or_else(|e| e.into_inner());
    let _flock = lock_cache_dir(&dir)?;
    if target.is_file() && validate_elf_file(&target, expected_machine).is_ok() {
        return Ok(target);
    }

    let url = qemu_url(version, go_arch);
    let tmp_dir = dir.join(format!(".download-{}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_dir);
    fs::create_dir_all(&tmp_dir)?;
    let tarball = tmp_dir.join(format!("qemu_v{version}_linux-{go_arch}.tar.gz"));

    crate::diag::info!("downloading on-demand static QEMU for multi-arch emulation", version = version, arch = go_arch, handler = name);
    let res = (|| -> io::Result<PathBuf> {
        let agent = crate::tools::agent();
        crate::tools::download(&agent, &url, &tarball, &mut |_| {}).map_err(|e| {
            io::Error::other(format!(
                "could not download static QEMU {version} for {} emulation ({e}); connect to the internet or set KIRI_QEMU_DIR in the daemon environment",
                arch.oci_label()
            ))
        })?;
        crate::tools::verify(&tarball, sha256)?;
        let extracted = extract_qemu_tarball(&tarball, &dir, wanted_names, expected_machine)?;
        if !extracted.iter().any(|n| n == name) || !target.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("QEMU archive did not contain {name}"),
            ));
        }
        validate_elf_file(&target, expected_machine)?;
        Ok(target)
    })();
    let _ = fs::remove_dir_all(&tmp_dir);
    res
}

/// Ensures the live macOS VM can execute binaries for `platform`.
///
/// - No-op on non-macOS hosts, native platforms, Apple Silicon when Rosetta is
///   confirmed enabled inside this running VM, and unknown/custom architectures
///   (leaving user-registered `binfmt_misc` emulators undisturbed).
/// - Downloads static QEMU on demand if not yet cached, streams it into the VM
///   over `COPY_PORT` (`copy_op::BINFMT`), and caches the registration on `vm`.
#[cfg(target_os = "macos")]
pub(crate) fn ensure_for_platform(vm: &super::vmlink::VmLink, platform: &str) -> Result<(), super::engine::Error> {
    let host_arch = std::env::consts::ARCH;
    // Fast check before touching vsock: native or non-QEMU platforms return immediately.
    match need_for_platform(platform, host_arch, false) {
        EmulationNeed::Native | EmulationNeed::Rosetta | EmulationNeed::Unsupported => return Ok(()),
        EmulationNeed::Qemu(_) => {}
    }
    // Check live guest `binfmt_misc` status (cached once per VM boot) rather
    // than guessing from host-side `rosetta_installed()`.
    let rosetta = vm.rosetta_active_in_guest().map_err(super::engine::Error::Io)?;
    match need_for_platform(platform, host_arch, rosetta) {
        EmulationNeed::Native | EmulationNeed::Rosetta | EmulationNeed::Unsupported => Ok(()),
        EmulationNeed::Qemu(arch) => {
            let name = arch.handler_name();
            if vm.has_binfmt(name) {
                return Ok(());
            }
            let bin = match ensure_cached_binary(arch, host_arch) {
                Ok(b) => b,
                Err(e) => {
                    // Offline or download failed: re-check live guest binfmt in
                    // case the user manually registered a handler after boot.
                    if vm.refresh_guest_binfmt().is_ok()
                        && (vm.has_binfmt(name) || (arch == QemuArch::X86_64 && vm.has_binfmt("rosetta")))
                    {
                        return Ok(());
                    }
                    return Err(super::engine::Error::Io(e));
                }
            };
            vm.install_binfmt(name, &bin).map_err(super::engine::Error::Io)?;
            crate::diag::info!("registered on-demand QEMU binfmt handler in VM", handler = name, platform = platform);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;

    fn fake_elf(e_machine: u16) -> Vec<u8> {
        let mut b = vec![0u8; 64];
        b[0..4].copy_from_slice(b"\x7fELF");
        b[4] = 2; // 64-bit
        b[5] = 1; // little-endian
        b[6] = 1;
        b[16..18].copy_from_slice(&3u16.to_le_bytes()); // ET_DYN (PIE)
        b[18..20].copy_from_slice(&e_machine.to_le_bytes());
        b
    }

    fn build_tar_gz(entries: &[(&str, EntryType, &[u8])]) -> Vec<u8> {
        let enc = GzEncoder::new(Vec::new(), Compression::fast());
        let mut builder = tar::Builder::new(enc);
        for &(name, kind, data) in entries {
            let mut hdr = tar::Header::new_gnu();
            hdr.set_entry_type(kind);
            hdr.set_mode(0o755);
            hdr.set_size(if kind == EntryType::Regular { data.len() as u64 } else { 0 });
            if kind == EntryType::Symlink {
                hdr.set_link_name("/etc/passwd").unwrap();
            }
            hdr.set_cksum();
            let payload: &[u8] = if kind == EntryType::Regular { data } else { &[] };
            builder.append_data(&mut hdr, name, payload).unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn platform_emulation_matrix_covers_hvf_vz_and_intel_mac() {
        // Apple Silicon + VZ + Rosetta: amd64 stays on Rosetta (never shadowed by QEMU).
        assert_eq!(need_for_platform("linux/arm64", "aarch64", true), EmulationNeed::Native);
        assert_eq!(need_for_platform("linux/arm64/v8", "aarch64", true), EmulationNeed::Native);
        assert_eq!(need_for_platform("linux/amd64", "aarch64", true), EmulationNeed::Rosetta);
        assert_eq!(need_for_platform("linux/amd64/v3", "aarch64", true), EmulationNeed::Rosetta);
        assert_eq!(need_for_platform("linux/386", "aarch64", true), EmulationNeed::Qemu(QemuArch::I386));
        assert_eq!(need_for_platform("linux/arm/v7", "aarch64", true), EmulationNeed::Qemu(QemuArch::Arm));

        // Apple Silicon + HVF (or VZ without Rosetta): amd64 uses on-demand QEMU (#1677).
        assert_eq!(need_for_platform("linux/amd64", "aarch64", false), EmulationNeed::Qemu(QemuArch::X86_64));
        assert_eq!(need_for_platform("linux/386", "aarch64", false), EmulationNeed::Qemu(QemuArch::I386));
        assert_eq!(need_for_platform("linux/arm/v7", "aarch64", false), EmulationNeed::Qemu(QemuArch::Arm));

        // Intel Mac: amd64 is native; arm64, arm, and 386 use on-demand QEMU (#59, #116).
        assert_eq!(need_for_platform("linux/amd64", "x86_64", false), EmulationNeed::Native);
        assert_eq!(need_for_platform("linux/arm64", "x86_64", false), EmulationNeed::Qemu(QemuArch::Aarch64));
        assert_eq!(need_for_platform("linux/arm64/v8", "x86_64", false), EmulationNeed::Qemu(QemuArch::Aarch64));
        assert_eq!(need_for_platform("linux/arm/v7", "x86_64", false), EmulationNeed::Qemu(QemuArch::Arm));
        assert_eq!(need_for_platform("linux/386", "x86_64", false), EmulationNeed::Qemu(QemuArch::I386));

        // Unsupported platforms are rejected cleanly everywhere.
        assert_eq!(need_for_platform("linux/s390x", "aarch64", false), EmulationNeed::Unsupported);
        assert_eq!(need_for_platform("linux/ppc64le", "x86_64", false), EmulationNeed::Unsupported);
        assert_eq!(need_for_platform("windows/amd64", "x86_64", false), EmulationNeed::Unsupported);

        // Lone "linux" maps to host arch, and "x86-64" normalizes to amd64.
        assert_eq!(need_for_platform("linux", "aarch64", false), EmulationNeed::Native);
        assert_eq!(need_for_platform("linux", "x86_64", false), EmulationNeed::Native);
        assert_eq!(need_for_platform("linux/x86-64", "aarch64", false), EmulationNeed::Qemu(QemuArch::X86_64));
    }

    #[test]
    fn mac_refusal_and_pull_fallback_support_hvf_and_intel_mac() {
        let p = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // Intel Mac accepts amd64, arm64, arm/v7, and 386; only refuses unsupported platforms.
        assert_eq!(mac_unsupported_refusal_for("alpine", &p(&["linux/amd64"]), "x86_64"), None);
        assert_eq!(mac_unsupported_refusal_for("arm-only", &p(&["linux/arm64"]), "x86_64"), None);
        assert_eq!(mac_unsupported_refusal_for("arm32", &p(&["linux/arm/v7"]), "x86_64"), None);
        let refused = mac_unsupported_refusal_for("z:1", &p(&["linux/s390x"]), "x86_64").unwrap();
        assert!(refused.contains("linux/s390x") && refused.contains("linux/arm64"), "{refused}");

        // Apple Silicon HVF pulls amd64-only images via QEMU; VZ + Rosetta via Rosetta.
        let arm64 = Platform::new("linux", "arm64");
        let amd64 = Platform::new("linux", "amd64");
        assert_eq!(
            mac_pull_fallback_for(&arm64, &p(&["linux/amd64"]), "aarch64", false),
            Some((amd64.clone(), "QEMU (emulated)"))
        );
        assert_eq!(
            mac_pull_fallback_for(&arm64, &p(&["linux/amd64"]), "aarch64", true),
            Some((amd64.clone(), "Rosetta"))
        );
        // Intel Mac falls back to arm64-only images via QEMU.
        assert_eq!(
            mac_pull_fallback_for(&amd64, &p(&["linux/arm64"]), "x86_64", false),
            Some((arm64.clone(), "QEMU (emulated)"))
        );
        // ARM-only index preserves exact variant (v6-only picks v6; v6+v7 prefers v7).
        assert_eq!(
            mac_pull_fallback_for(&amd64, &p(&["linux/arm/v6"]), "x86_64", false),
            Some((Platform::with_variant("linux", "arm", Some("v6")), "QEMU (emulated)"))
        );
        assert_eq!(
            mac_pull_fallback_for(&amd64, &p(&["linux/arm/v6", "linux/arm/v7"]), "x86_64", false),
            Some((Platform::with_variant("linux", "arm", Some("v7")), "QEMU (emulated)"))
        );
        assert_eq!(mac_pull_fallback_for(&amd64, &p(&["linux/s390x"]), "x86_64", false), None);
    }

    #[test]
    fn tarball_extraction_validates_elf_and_rejects_symlinks_and_wrong_arch() {
        let dir = std::env::temp_dir().join(format!("kiri-qemu-extract-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let arm64_elf = fake_elf(0x00b7);
        let x86_elf = fake_elf(0x003e);

        // Valid arm64 guest tarball extracts qemu-x86_64 and ignores unrelated entries.
        let good_tgz = dir.join("good.tar.gz");
        fs::write(
            &good_tgz,
            build_tar_gz(&[
                ("qemu-x86_64", EntryType::Regular, &arm64_elf),
                ("qemu-i386", EntryType::Regular, &arm64_elf),
                ("ignored/file", EntryType::Regular, b"ignored"),
            ]),
        )
        .unwrap();
        let out_dir = dir.join("out");
        let extracted = extract_qemu_tarball(&good_tgz, &out_dir, &["qemu-x86_64", "qemu-i386"], 0x00b7).unwrap();
        assert_eq!(extracted, vec!["qemu-x86_64", "qemu-i386"]);
        assert!(validate_elf_file(&out_dir.join("qemu-x86_64"), 0x00b7).is_ok());

        // Offline override accepts valid directory and rejects missing binary.
        assert_eq!(override_binary(Some(&out_dir), "qemu-x86_64", 0x00b7).unwrap(), Some(out_dir.join("qemu-x86_64")));
        assert!(override_binary(Some(&out_dir), "qemu-arm", 0x00b7).is_err());

        // Wrong guest architecture ELF is rejected.
        let wrong_arch_tgz = dir.join("wrong-arch.tar.gz");
        fs::write(&wrong_arch_tgz, build_tar_gz(&[("qemu-x86_64", EntryType::Regular, &x86_elf)])).unwrap();
        assert!(extract_qemu_tarball(&wrong_arch_tgz, &dir.join("bad1"), &["qemu-x86_64"], 0x00b7).is_err());

        // Symlink disguised as qemu-x86_64 is rejected.
        let sym_tgz = dir.join("sym.tar.gz");
        fs::write(&sym_tgz, build_tar_gz(&[("qemu-x86_64", EntryType::Symlink, &[])])).unwrap();
        assert!(extract_qemu_tarball(&sym_tgz, &dir.join("bad2"), &["qemu-x86_64"], 0x00b7).is_err());

        // Dynamically-linked binary with PT_INTERP is rejected.
        let mut dyn_elf = fake_elf(0x00b7);
        dyn_elf[32..40].copy_from_slice(&64u64.to_le_bytes());
        dyn_elf[54..56].copy_from_slice(&56u16.to_le_bytes());
        dyn_elf[56..58].copy_from_slice(&1u16.to_le_bytes());
        let mut ph = vec![0u8; 56];
        ph[0..4].copy_from_slice(&3u32.to_le_bytes()); // PT_INTERP
        dyn_elf.extend_from_slice(&ph);
        let dyn_path = dir.join("qemu-x86_64-dyn");
        fs::write(&dyn_path, &dyn_elf).unwrap();
        assert!(validate_elf_file(&dyn_path, 0x00b7).is_err(), "PT_INTERP must be rejected");

        let _ = fs::remove_dir_all(&dir);
    }
}
