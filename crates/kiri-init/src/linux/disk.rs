//! Check, repair and expand the guest ext4 data filesystem (#384, #1118).

use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const EXT4_SUPER_OFFSET: u64 = 1024;
const EXT4_SUPER_LEN: usize = 1024;
const EXT4_SUPER_MAGIC: u16 = 0xEF53;
#[cfg(test)]
const EXT4_VALID_FS: u16 = 0x0001;
const EXT4_ERROR_FS: u16 = 0x0002;
const EXT4_FEATURE_COMPAT_SPARSE_SUPER2: u32 = 0x0200;
const EXT4_FEATURE_INCOMPAT_64BIT: u32 = 0x0080;

// EXT4_IOC_RESIZE_FS = _IOW('f', 16, __u64), on both guest architectures.
const EXT4_IOC_RESIZE_FS: libc::Ioctl = 0x4008_6610_u32 as libc::Ioctl;

const E2FSCK_PATHS: &[&str] = &["/sbin/e2fsck", "/usr/sbin/e2fsck", "/run/current-system/sw/bin/e2fsck"];
const RESIZE2FS_PATHS: &[&str] = &["/sbin/resize2fs", "/usr/sbin/resize2fs", "/run/current-system/sw/bin/resize2fs"];
const PERSISTED_FS_TOOLS_ROOT: &str = "/var/lib/kiri/.fs-tools";

/// Builds a [`Command`] for an ext4 user-space tool (`mke2fs`, `e2fsck`,
/// `resize2fs`) using the persisted VM copy under `/var/lib/kiri/.fs-tools`
/// via its bundled musl loader so the VM never needs those tools kept in tmpfs.
pub(crate) fn persisted_fs_tool_command(bin: &str) -> Option<(Command, PathBuf)> {
    persisted_fs_tool_command_in(Path::new(PERSISTED_FS_TOOLS_ROOT), bin)
}

fn persisted_fs_tool_command_in(root: &Path, bin: &str) -> Option<(Command, PathBuf)> {
    let exe = root.join("sbin").join(bin);
    if !find_executable(&[exe.as_path()]).is_some() {
        return None;
    }
    let loader = [
        root.join("lib/ld-musl-aarch64.so.1"),
        root.join("lib/ld-musl-x86_64.so.1"),
    ]
    .into_iter()
    .find(|p| find_executable(&[p.as_path()]).is_some())?;
    let libdir = root.join("usr/lib");
    let mut cmd = Command::new(&loader);
    cmd.arg("--library-path").arg(&libdir).arg(&exe);
    let conf = root.join("etc/mke2fs.conf");
    if conf.is_file() {
        cmd.env("MKE2FS_CONFIG", &conf);
    }
    Some((cmd, exe))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Superblock {
    blocks: u64,
    block_size: u64,
    state: u16,
    compat: u32,
}

impl Superblock {
    fn parse(sb: &[u8; EXT4_SUPER_LEN]) -> io::Result<Self> {
        let magic = u16::from_le_bytes([sb[0x38], sb[0x39]]);
        if magic != EXT4_SUPER_MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("unexpected ext4 superblock magic 0x{magic:04x}"),
            ));
        }
        let word = |offset: usize| u32::from_le_bytes(sb[offset..offset + 4].try_into().unwrap());
        let log_block_size = word(0x18);
        if log_block_size > 6 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid ext4 s_log_block_size {log_block_size}"),
            ));
        }
        let block_size = 1024u64 << log_block_size;
        let mut blocks = u64::from(word(0x04));
        if word(0x60) & EXT4_FEATURE_INCOMPAT_64BIT != 0 {
            blocks |= u64::from(word(0x150)) << 32;
        }
        let state = u16::from_le_bytes([sb[0x3a], sb[0x3b]]);
        let compat = word(0x5c);
        Ok(Self { blocks, block_size, state, compat })
    }

    fn has_errors(self) -> bool {
        self.state & EXT4_ERROR_FS != 0
    }

    fn has_sparse_super2(self) -> bool {
        self.compat & EXT4_FEATURE_COMPAT_SPARSE_SUPER2 != 0
    }
}

/// Parses the ext4 superblock's total block count (including metadata).
/// Returns `InvalidData` if the superblock magic or block size is invalid.
#[cfg(test)]
fn superblock_blocks(sb: &[u8; EXT4_SUPER_LEN]) -> io::Result<u64> {
    Superblock::parse(sb).map(|s| s.blocks)
}

fn read_device_superblock(device: &Path) -> io::Result<(u64, Superblock)> {
    let mut disk = File::open(device)?;
    let bytes = disk.seek(SeekFrom::End(0))?;
    if bytes < EXT4_SUPER_OFFSET + EXT4_SUPER_LEN as u64 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is too small ({bytes} B) for an ext4 superblock", device.display()),
        ));
    }
    disk.seek(SeekFrom::Start(EXT4_SUPER_OFFSET))?;
    let mut raw = [0u8; EXT4_SUPER_LEN];
    disk.read_exact(&mut raw)?;
    Ok((bytes, Superblock::parse(&raw)?))
}

fn find_executable(candidates: &[&Path]) -> Option<PathBuf> {
    candidates
        .iter()
        .find(|p| fs::metadata(p).is_ok_and(|m| m.is_file() && (m.permissions().mode() & 0o111 != 0)))
        .map(|p| (*p).to_path_buf())
}

fn format_tool_failure(tool: &Path, args: &[&str], device: &Path, code: Option<i32>, stdout: &[u8], stderr: &[u8]) -> io::Error {
    let err_txt = String::from_utf8_lossy(stderr);
    let out_txt = String::from_utf8_lossy(stdout);
    let detail = if !err_txt.trim().is_empty() { err_txt.trim() } else { out_txt.trim() };
    let status = code.map_or_else(|| "terminated by signal".to_owned(), |c| format!("exit {c}"));
    let msg = if detail.is_empty() {
        format!("{} {} {} failed ({status})", tool.display(), args.join(" "), device.display())
    } else {
        format!(
            "{} {} {} failed ({status}): {}",
            tool.display(),
            args.join(" "),
            device.display(),
            super::sys::one_line(detail)
        )
    };
    io::Error::other(msg)
}

/// Runs `e2fsck -pf <device>` (falling back to `e2fsck -fy <device>` if preen
/// leaves errors uncorrected). Exit codes `0`, `1` and `2` (`(code & !3) == 0`)
/// all indicate a clean or repaired unmounted filesystem.
fn run_e2fsck_cmd(make_cmd: &dyn Fn() -> (Command, PathBuf), device: &Path) -> io::Result<()> {
    let (mut preen_cmd, tool) = make_cmd();
    let preen = preen_cmd.arg("-pf").arg(device).output()?;
    if preen.status.code().is_some_and(|c| (c & !3) == 0) {
        return Ok(());
    }
    let (mut full_cmd, _) = make_cmd();
    let full = full_cmd.arg("-fy").arg(device).output()?;
    if full.status.code().is_some_and(|c| (c & !3) == 0) {
        return Ok(());
    }
    Err(format_tool_failure(
        &tool,
        &["-fy"],
        device,
        full.status.code(),
        &full.stdout,
        &full.stderr,
    ))
}

fn run_resize2fs_cmd(make_cmd: &dyn Fn() -> (Command, PathBuf), device: &Path) -> io::Result<()> {
    let (mut cmd, tool) = make_cmd();
    let out = cmd.arg("-f").arg(device).output()?;
    if out.status.success() {
        return Ok(());
    }
    Err(format_tool_failure(
        &tool,
        &["-f"],
        device,
        out.status.code(),
        &out.stdout,
        &out.stderr,
    ))
}

/// Inspects `device` before mounting it at `/var/lib/kiri`.
///
/// Fast path: when `s_state` has no `EXT4_ERROR_FS` flag and the backing block
/// device has not grown past `s_blocks_count`, returns `Ok(None)` immediately
/// without spawning any child process.
///
/// When `EXT4_ERROR_FS` is set or `target_blocks > current_blocks`, runs
/// `e2fsck` offline (clearing `EXT4_ERROR_FS` and fixing any metadata
/// inconsistencies that would make the kernel refuse `EXT4_IOC_RESIZE_FS` with
/// `EPERM`) and, when grown, runs `resize2fs -f` offline (which also handles
/// `sparse_super2` images where `EXT4_IOC_RESIZE_FS` returns `EOPNOTSUPP`).
fn candidates_with_path(fixed: &[&str], name: &str) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = fixed.iter().map(PathBuf::from).collect();
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if !dir.as_os_str().is_empty() {
                out.push(dir.join(name));
            }
        }
    }
    out
}

pub fn prepare_before_mount(device: &Path) -> io::Result<Option<String>> {
    let e2fsck_owned = candidates_with_path(E2FSCK_PATHS, "e2fsck");
    let resize2fs_owned = candidates_with_path(RESIZE2FS_PATHS, "resize2fs");
    let e2fsck: Vec<&Path> = e2fsck_owned.iter().map(PathBuf::as_path).collect();
    let resize2fs: Vec<&Path> = resize2fs_owned.iter().map(PathBuf::as_path).collect();
    prepare_before_mount_with_tools(device, &e2fsck, &resize2fs)
}

fn prepare_before_mount_with_tools(
    device: &Path,
    e2fsck_candidates: &[&Path],
    resize2fs_candidates: &[&Path],
) -> io::Result<Option<String>> {
    let (bytes, sb) = read_device_superblock(device)?;
    let target_blocks = bytes / sb.block_size;
    let has_errors = sb.has_errors();
    let needs_grow = target_blocks > sb.blocks;
    if !has_errors && !needs_grow {
        return Ok(None);
    }
    let e2fsck_path = find_executable(e2fsck_candidates);
    let make_e2fsck: Box<dyn Fn() -> (Command, PathBuf)> = if let Some(p) = e2fsck_path {
        Box::new(move || (Command::new(&p), p.clone()))
    } else if persisted_fs_tool_command("e2fsck").is_some() {
        Box::new(|| persisted_fs_tool_command("e2fsck").expect("checked above"))
    } else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("e2fsck not found to check {}", device.display()),
        ));
    };
    run_e2fsck_cmd(make_e2fsck.as_ref(), device)?;
    if needs_grow {
        let resize2fs_path = find_executable(resize2fs_candidates);
        let make_resize2fs: Box<dyn Fn() -> (Command, PathBuf)> = if let Some(p) = resize2fs_path {
            Box::new(move || (Command::new(&p), p.clone()))
        } else if persisted_fs_tool_command("resize2fs").is_some() {
            Box::new(|| persisted_fs_tool_command("resize2fs").expect("checked above"))
        } else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("resize2fs not found to grow {}", device.display()),
            ));
        };
        run_resize2fs_cmd(make_resize2fs.as_ref(), device)?;
    }
    let summary = match (has_errors, needs_grow) {
        (true, true) => format!(
            "repaired ext4 error state and grew filesystem from {} to {} blocks",
            sb.blocks, target_blocks
        ),
        (true, false) => String::from("repaired ext4 error state"),
        (false, true) => format!("grew ext4 filesystem from {} to {} blocks", sb.blocks, target_blocks),
        (false, false) => unreachable!(),
    };
    Ok(Some(summary))
}

pub fn grow() -> io::Result<()> {
    grow_device(Path::new("/dev/vda"), Path::new(super::DATA))
}

pub(crate) fn grow_device(device: &Path, mountpoint: &Path) -> io::Result<()> {
    let (bytes, sb) = read_device_superblock(device)?;
    let current = sb.blocks;
    let fs = File::open(mountpoint)?;
    // SAFETY: statfs is plain data; fstatfs writes it before it is read.
    let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: fs is open and stat is valid writable storage.
    super::sys::check(
        unsafe { libc::fstatfs(fs.as_raw_fd(), &mut stat) } as _,
        "data disk statfs",
    )?;
    let block_size = stat.f_bsize as u64;
    if block_size == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid ext4 block size",
        ));
    }
    let blocks = bytes / block_size;
    if blocks <= current {
        return Ok(());
    }
    if sb.has_sparse_super2() {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "ext4 data disk uses sparse_super2 and requires offline resize2fs before mount",
        ));
    }
    // SAFETY: fs is the mounted ext4 directory and blocks is a valid u64.
    super::sys::check(
        unsafe { libc::ioctl(fs.as_raw_fd(), EXT4_IOC_RESIZE_FS, &blocks) } as _,
        "grow ext4 data disk",
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::OpenOptions;
    use std::io::Write;
    use std::os::fd::{FromRawFd, OwnedFd};

    const EXT4_FEATURE_RO_COMPAT_METADATA_CSUM: u32 = 0x0400;

    fn fake_superblock(lo: u32, hi: u32, is_64bit: bool) -> [u8; EXT4_SUPER_LEN] {
        let mut sb = [0u8; EXT4_SUPER_LEN];
        sb[0x38..0x3a].copy_from_slice(&EXT4_SUPER_MAGIC.to_le_bytes());
        sb[0x3a..0x3c].copy_from_slice(&EXT4_VALID_FS.to_le_bytes());
        // s_log_block_size = 2 => 4096-byte blocks.
        sb[0x18..0x1c].copy_from_slice(&2u32.to_le_bytes());
        sb[0x04..0x08].copy_from_slice(&lo.to_le_bytes());
        let incompat: u32 = if is_64bit {
            EXT4_FEATURE_INCOMPAT_64BIT
        } else {
            0
        };
        sb[0x60..0x64].copy_from_slice(&incompat.to_le_bytes());
        sb[0x150..0x154].copy_from_slice(&hi.to_le_bytes());
        sb
    }

    /// Raw Castagnoli CRC32C (`ext2fs_crc32c_le(~0, sb, 0x3fc)`, without final
    /// inversion) used by ext4 `metadata_csum` for `s_checksum` at `0x3fc`.
    fn ext4_superblock_csum(sb: &[u8; EXT4_SUPER_LEN]) -> u32 {
        let mut crc = 0xffff_ffffu32;
        for &byte in &sb[..0x3fc] {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0x82f6_3b78 & mask);
            }
        }
        crc
    }

    #[test]
    fn superblock_reads_32bit_64bit_state_and_features() {
        let sb32 = fake_superblock(16_777_216, 99, false);
        let parsed32 = Superblock::parse(&sb32).unwrap();
        assert_eq!(parsed32.blocks, 16_777_216);
        assert_eq!(parsed32.block_size, 4096);
        assert!(!parsed32.has_errors());
        assert!(!parsed32.has_sparse_super2());

        let mut sb64 = fake_superblock(0x0000_0001, 0x0000_0002, true);
        sb64[0x3a..0x3c].copy_from_slice(&(EXT4_VALID_FS | EXT4_ERROR_FS).to_le_bytes());
        sb64[0x5c..0x60].copy_from_slice(&EXT4_FEATURE_COMPAT_SPARSE_SUPER2.to_le_bytes());
        let parsed64 = Superblock::parse(&sb64).unwrap();
        assert_eq!(parsed64.blocks, (2u64 << 32) | 1);
        assert!(parsed64.has_errors());
        assert!(parsed64.has_sparse_super2());
    }

    #[test]
    fn superblock_rejects_bad_magic_and_invalid_block_shift() {
        let sb = [0u8; EXT4_SUPER_LEN];
        assert_eq!(
            superblock_blocks(&sb).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );

        let mut bad_shift = fake_superblock(1024, 0, false);
        bad_shift[0x18..0x1c].copy_from_slice(&7u32.to_le_bytes());
        assert_eq!(
            Superblock::parse(&bad_shift).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn prepare_before_mount_fast_path_skips_clean_full_capacity_image() {
        let dir = std::env::temp_dir().join(format!("kiri-disk-fast-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let img = dir.join("clean.img");
        let f = OpenOptions::new().read(true).write(true).create_new(true).open(&img).unwrap();
        // 16 MiB = 4096 * 4096-byte blocks.
        f.set_len(16 << 20).unwrap();
        let sb = fake_superblock(4096, 0, false);
        let mut w = &f;
        w.seek(SeekFrom::Start(EXT4_SUPER_OFFSET)).unwrap();
        w.write_all(&sb).unwrap();
        drop(f);

        let missing = Path::new("/nonexistent/kiri-missing-tool");
        let res = prepare_before_mount_with_tools(&img, &[missing], &[missing]).unwrap();
        assert_eq!(res, None, "clean full-capacity disk must take the zero-spawn fast path");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prepare_before_mount_handles_e2fsck_preen_fallback_and_resize2fs() {
        let dir = std::env::temp_dir().join(format!("kiri-disk-mock-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let img = dir.join("grow.img");
        let f = OpenOptions::new().read(true).write(true).create_new(true).open(&img).unwrap();
        // Backing file is 32 MiB (8192 blocks) while superblock still says 4096 blocks and EXT4_ERROR_FS.
        f.set_len(32 << 20).unwrap();
        let mut sb = fake_superblock(4096, 0, false);
        sb[0x3a..0x3c].copy_from_slice(&(EXT4_VALID_FS | EXT4_ERROR_FS).to_le_bytes());
        (&f).seek(SeekFrom::Start(EXT4_SUPER_OFFSET)).unwrap();
        (&f).write_all(&sb).unwrap();
        drop(f);

        let log = dir.join("calls.log");
        let e2fsck = dir.join("e2fsck");
        let resize2fs = dir.join("resize2fs");
        // `-pf` returns 4 (errors left uncorrected) so `run_e2fsck` falls back to `-fy`, which returns 1 (repaired).
        fs::write(
            &e2fsck,
            format!(
                "#!/bin/sh\necho \"e2fsck $1\" >> '{}'\nif [ \"$1\" = \"-pf\" ]; then exit 4; fi\nexit 1\n",
                log.display()
            ),
        )
        .unwrap();
        fs::write(
            &resize2fs,
            format!("#!/bin/sh\necho \"resize2fs $1\" >> '{}'\nexit 0\n", log.display()),
        )
        .unwrap();
        fs::set_permissions(&e2fsck, fs::Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&resize2fs, fs::Permissions::from_mode(0o755)).unwrap();

        let note = prepare_before_mount_with_tools(&img, &[&e2fsck], &[&resize2fs])
            .unwrap()
            .expect("must report repair + grow");
        assert!(note.contains("repaired ext4 error state"), "{note}");
        assert!(note.contains("4096 to 8192 blocks"), "{note}");
        let calls = fs::read_to_string(&log).unwrap();
        assert_eq!(calls, "e2fsck -pf\ne2fsck -fy\nresize2fs -f\n");

        // Operational failure (exit 8) must surface as Err.
        fs::write(&e2fsck, "#!/bin/sh\necho 'bad superblock' >&2\nexit 8\n").unwrap();
        fs::set_permissions(&e2fsck, fs::Permissions::from_mode(0o755)).unwrap();
        let err = prepare_before_mount_with_tools(&img, &[&e2fsck], &[&resize2fs]).unwrap_err();
        assert!(err.to_string().contains("bad superblock"), "{err}");

        let _ = fs::remove_dir_all(&dir);
    }

    fn in_user_namespace() -> bool {
        let Ok(map) = fs::read_to_string("/proc/self/uid_map") else { return true };
        let mut parts = map.split_whitespace();
        let (Some(inside), Some(outside), Some(count)) = (parts.next(), parts.next(), parts.next()) else {
            return true;
        };
        !(inside == "0" && outside == "0" && count == "4294967295")
    }

    struct LoopMountGuard {
        dev_path: PathBuf,
        mnt: PathBuf,
        mounted: bool,
    }

    impl LoopMountGuard {
        fn attach(backing: &Path, mnt: PathBuf) -> Self {
            const LOOP_CTL_GET_FREE: libc::Ioctl = 0x4C82 as libc::Ioctl;
            const LOOP_SET_FD: libc::Ioctl = 0x4C00 as libc::Ioctl;
            const LOOP_MAJOR: u32 = 7;

            let img_c = super::super::sys::cstr(backing).unwrap();
            let img_raw = unsafe { libc::open(img_c.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
            assert!(img_raw >= 0, "open {}: {}", backing.display(), io::Error::last_os_error());
            let img_fd = unsafe { OwnedFd::from_raw_fd(img_raw) };

            let ctl_raw = unsafe { libc::open(c"/dev/loop-control".as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
            assert!(ctl_raw >= 0, "open /dev/loop-control: {}", io::Error::last_os_error());
            let ctl_fd = unsafe { OwnedFd::from_raw_fd(ctl_raw) };

            for _ in 0..32 {
                let n = unsafe { libc::ioctl(ctl_fd.as_raw_fd(), LOOP_CTL_GET_FREE, 0 as libc::c_ulong) };
                assert!(n >= 0, "LOOP_CTL_GET_FREE: {}", io::Error::last_os_error());
                let dev_path = PathBuf::from(format!("/dev/loop{n}"));
                let dev_c = super::super::sys::cstr(&dev_path).unwrap();
                let mut lraw = unsafe { libc::open(dev_c.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
                if lraw < 0 && io::Error::last_os_error().raw_os_error() == Some(libc::ENOENT) {
                    let _ = super::super::sys::mknod(&dev_c, libc::S_IFBLK | 0o660, LOOP_MAJOR, n as u32);
                    lraw = unsafe { libc::open(dev_c.as_ptr(), libc::O_RDWR | libc::O_CLOEXEC) };
                }
                assert!(lraw >= 0, "open {}: {}", dev_path.display(), io::Error::last_os_error());
                let loop_fd = unsafe { OwnedFd::from_raw_fd(lraw) };
                if unsafe { libc::ioctl(loop_fd.as_raw_fd(), LOOP_SET_FD, img_fd.as_raw_fd() as libc::c_ulong) } == 0 {
                    // Close `loop_fd` immediately so Linux 6.5+ `BLK_OPEN_RESTRICT_WRITES`
                    // sees no open `O_RDWR` descriptor when `mount(2)` or `e2fsck` opens `/dev/loopN`.
                    drop(loop_fd);
                    return Self { dev_path, mnt, mounted: false };
                }
                assert_eq!(
                    io::Error::last_os_error().raw_os_error(),
                    Some(libc::EBUSY),
                    "LOOP_SET_FD {}: {}",
                    dev_path.display(),
                    io::Error::last_os_error()
                );
            }
            panic!("could not claim a free loop device");
        }

        fn mount_ext4(&mut self) {
            fs::create_dir_all(&self.mnt).unwrap();
            let dev_c = super::super::sys::cstr(&self.dev_path).unwrap();
            let mnt_c = super::super::sys::cstr(&self.mnt).unwrap();
            super::super::sys::mount(&dev_c, &mnt_c, c"ext4", libc::MS_NOATIME, Some(c"noinit_itable")).unwrap();
            self.mounted = true;
        }

        fn umount(&mut self) {
            if self.mounted {
                let mnt_c = super::super::sys::cstr(&self.mnt).unwrap();
                assert_eq!(
                    unsafe { libc::umount2(mnt_c.as_ptr(), 0) },
                    0,
                    "umount {}: {}",
                    self.mnt.display(),
                    io::Error::last_os_error()
                );
                self.mounted = false;
            }
        }
    }

    impl Drop for LoopMountGuard {
        fn drop(&mut self) {
            const LOOP_CLR_FD: libc::Ioctl = 0x4C01 as libc::Ioctl;
            if self.mounted {
                if let Ok(mnt_c) = super::super::sys::cstr(&self.mnt) {
                    unsafe { libc::umount2(mnt_c.as_ptr(), libc::MNT_DETACH) };
                }
            }
            if let Ok(dev_c) = super::super::sys::cstr(&self.dev_path) {
                let fd = unsafe { libc::open(dev_c.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
                if fd >= 0 {
                    unsafe {
                        libc::ioctl(fd, LOOP_CLR_FD, 0 as libc::c_ulong);
                        libc::close(fd);
                    }
                }
            }
        }
    }

    fn format_ext4(img: &Path, size_bytes: u64, feature_arg: &str) {
        let f = OpenOptions::new().read(true).write(true).create_new(true).open(img).unwrap();
        f.set_len(size_bytes).unwrap();
        drop(f);
        let mkfs = find_executable(&[Path::new("/sbin/mkfs.ext4"), Path::new("/usr/sbin/mkfs.ext4")])
            .expect("mkfs.ext4 must be installed when running kiri-init root tests");
        let out = Command::new(&mkfs)
            .args(["-q", "-F", "-m", "0", "-O", feature_arg])
            .arg(img)
            .output()
            .unwrap();
        assert!(out.status.success(), "mkfs.ext4 failed: {}", String::from_utf8_lossy(&out.stderr));
    }

    fn stamp_ext4_error_fs(img: &Path) {
        let mut f = OpenOptions::new().read(true).write(true).open(img).unwrap();
        f.seek(SeekFrom::Start(EXT4_SUPER_OFFSET)).unwrap();
        let mut sb = [0u8; EXT4_SUPER_LEN];
        f.read_exact(&mut sb).unwrap();
        let ro_compat = u32::from_le_bytes(sb[0x64..0x68].try_into().unwrap());
        if ro_compat & EXT4_FEATURE_RO_COMPAT_METADATA_CSUM != 0 {
            let stored = u32::from_le_bytes(sb[0x3fc..0x400].try_into().unwrap());
            assert_eq!(stored, ext4_superblock_csum(&sb), "initial mkfs.ext4 superblock CRC32C must match");
        }
        let state = u16::from_le_bytes([sb[0x3a], sb[0x3b]]) | EXT4_ERROR_FS;
        sb[0x3a..0x3c].copy_from_slice(&state.to_le_bytes());
        if ro_compat & EXT4_FEATURE_RO_COMPAT_METADATA_CSUM != 0 {
            let csum = ext4_superblock_csum(&sb);
            sb[0x3fc..0x400].copy_from_slice(&csum.to_le_bytes());
        }
        f.seek(SeekFrom::Start(EXT4_SUPER_OFFSET)).unwrap();
        f.write_all(&sb).unwrap();
        f.sync_all().unwrap();
    }

    fn fs_total_bytes(mnt: &Path) -> u64 {
        let f = File::open(mnt).unwrap();
        let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
        assert_eq!(unsafe { libc::fstatfs(f.as_raw_fd(), &mut stat) }, 0);
        (stat.f_blocks as u64) * (stat.f_bsize as u64)
    }

    /// End-to-end root integration test on real Linux loop devices (#1118):
    /// 1. `EXT4_ERROR_FS` (`0x0002` + valid `metadata_csum` CRC32C) causes
    ///    online `EXT4_IOC_RESIZE_FS` to fail with `EPERM`, whereas
    ///    `prepare_before_mount` repairs the filesystem and grows it from
    ///    128 MiB to 256 MiB offline, leaving `EXT4_ERROR_FS` cleared.
    /// 2. An ext4 image formatted with `sparse_super2` grows cleanly from
    ///    128 MiB to 256 MiB via `prepare_before_mount`.
    /// 3. Online `grow_device` still grows a clean `^sparse_super2` mount from
    ///    128 MiB to 256 MiB idempotently.
    #[test]
    fn repairs_dirty_ext4_grows_sparse_super2_and_grows_online_when_root() {
        // SAFETY: `geteuid` has no preconditions.
        if unsafe { libc::geteuid() } != 0 || in_user_namespace() {
            return;
        }
        let base = std::env::temp_dir().join(format!("kiri-disk-root-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        // 1. Dirty EXT4_ERROR_FS image grown 128 MiB -> 256 MiB.
        let dirty_img = base.join("dirty.img");
        format_ext4(&dirty_img, 128 << 20, "^sparse_super2");
        stamp_ext4_error_fs(&dirty_img);
        OpenOptions::new().write(true).open(&dirty_img).unwrap().set_len(256 << 20).unwrap();
        {
            let mut lg = LoopMountGuard::attach(&dirty_img, base.join("mnt-dirty"));
            // Mounting directly with EXT4_ERROR_FS set causes kernel EXT4_IOC_RESIZE_FS to reject with EPERM.
            lg.mount_ext4();
            fs::write(lg.mnt.join("keep.txt"), b"preserved-across-repair").unwrap();
            let online_err = grow_device(&lg.dev_path, &lg.mnt).unwrap_err();
            assert_eq!(
                online_err.kind(),
                io::ErrorKind::PermissionDenied,
                "kernel rejects online resize on EXT4_ERROR_FS: {online_err}"
            );
            lg.umount();

            // Re-stamp EXT4_ERROR_FS in case unmount only updated superblock timestamp, then run prepare_before_mount.
            assert!(read_device_superblock(&lg.dev_path).unwrap().1.has_errors());
            let note = prepare_before_mount(&lg.dev_path).unwrap().expect("must repair and grow");
            assert!(note.contains("repaired"), "{note}");

            lg.mount_ext4();
            assert_eq!(fs::read(lg.mnt.join("keep.txt")).unwrap(), b"preserved-across-repair");
            grow_device(&lg.dev_path, &lg.mnt).expect("post-mount grow_device must be an idempotent no-op");
            let total = fs_total_bytes(&lg.mnt);
            assert!(total > 220 << 20, "expected > 220 MiB after growing to 256 MiB, got {total}");
            lg.umount();
        }
        let (_, repaired_sb) = read_device_superblock(&dirty_img).unwrap();
        assert!(!repaired_sb.has_errors(), "EXT4_ERROR_FS must be cleared after repair and clean unmount");
        assert_ne!(repaired_sb.state & EXT4_VALID_FS, 0, "EXT4_VALID_FS must be set after clean unmount");

        // 2. sparse_super2 image grown 128 MiB -> 256 MiB offline via prepare_before_mount.
        let s2_img = base.join("sparse_super2.img");
        format_ext4(&s2_img, 128 << 20, "sparse_super2");
        OpenOptions::new().write(true).open(&s2_img).unwrap().set_len(256 << 20).unwrap();
        {
            let mut lg = LoopMountGuard::attach(&s2_img, base.join("mnt-s2"));
            assert!(read_device_superblock(&lg.dev_path).unwrap().1.has_sparse_super2());
            prepare_before_mount(&lg.dev_path).unwrap().expect("must grow sparse_super2 image offline");
            lg.mount_ext4();
            grow_device(&lg.dev_path, &lg.mnt).unwrap();
            let total = fs_total_bytes(&lg.mnt);
            assert!(total > 220 << 20, "expected > 220 MiB for sparse_super2 grow, got {total}");
            lg.umount();
        }

        // 3. Clean ^sparse_super2 image grown online via EXT4_IOC_RESIZE_FS fallback.
        let online_img = base.join("online.img");
        format_ext4(&online_img, 128 << 20, "^sparse_super2");
        OpenOptions::new().write(true).open(&online_img).unwrap().set_len(256 << 20).unwrap();
        {
            let mut lg = LoopMountGuard::attach(&online_img, base.join("mnt-online"));
            lg.mount_ext4();
            grow_device(&lg.dev_path, &lg.mnt).expect("first online ext4 resize must succeed");
            grow_device(&lg.dev_path, &lg.mnt).expect("second online ext4 resize must be idempotent");
            let total = fs_total_bytes(&lg.mnt);
            assert!(total > 220 << 20, "expected > 220 MiB for online grow, got {total}");
            lg.umount();
        }

        let _ = fs::remove_dir_all(&base);
    }
}
