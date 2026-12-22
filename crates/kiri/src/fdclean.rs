//! Descriptor hygiene for long-lived and helper child processes spawned by the
//! daemon (#1089): marks every file descriptor above `stderr` (`>= 3`)
//! `FD_CLOEXEC` before `exec` without closing Rust's own internal
//! `CLOEXEC_MSG_FOOTER` error pipe before `execvp` runs. On macOS this runs in
//! the parent before `posix_spawnp` so `Command::spawn` does not fall back to
//! `fork()`. Elsewhere it runs in `pre_exec` between `fork` and `exec`.

use std::os::fd::RawFd;
#[cfg(not(target_os = "macos"))]
use std::os::unix::process::CommandExt as _;
use std::process::Command;

/// Snapshot of currently open descriptors `>= 3` in the calling process, taken
/// in the parent before `fork` so `pre_exec` performs zero heap allocations or
/// `opendir` calls.
fn snapshot_open_fds_above_stderr() -> Vec<RawFd> {
    #[cfg(target_os = "macos")]
    const FD_DIR: &str = "/dev/fd";
    #[cfg(not(target_os = "macos"))]
    const FD_DIR: &str = "/proc/self/fd";

    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(FD_DIR) else {
        return out;
    };
    for entry in entries.flatten() {
        if let Some(s) = entry.file_name().to_str()
            && let Ok(fd) = s.parse::<RawFd>()
            && fd >= 3
        {
            out.push(fd);
        }
    }
    out
}

/// Ensures the spawned child closes every inherited file descriptor `>= 3` at
/// `exec`, even if a descriptor in the parent was opened without `FD_CLOEXEC`.
#[cfg(target_os = "macos")]
pub fn close_extra_fds(_cmd: &mut Command) {
    // On macOS, registering `CommandExt::pre_exec` disables Rust std's
    // `posix_spawnp` path and forces `fork()`, which can segfault in
    // `Network.framework`'s atfork child handler (`nw_settings_child_has_forked`
    // -> `NEFlowDirectorDestroy` -> `_os_log_preferences_refresh`). Marking
    // descriptors `FD_CLOEXEC` in the parent before spawning keeps
    // `posix_spawnp` while preventing descriptor leaks across exec.
    for fd in snapshot_open_fds_above_stderr() {
        // SAFETY: setting FD_CLOEXEC does not close descriptors in the parent.
        unsafe {
            let _ = libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
    }
}

#[cfg(not(target_os = "macos"))]
pub fn close_extra_fds(cmd: &mut Command) {
    let open_fds = snapshot_open_fds_above_stderr();
    let sweep_to = open_fds
        .iter()
        .copied()
        .max()
        .unwrap_or(256)
        .saturating_add(256)
        .clamp(1024, 16_384);

    // SAFETY: runs between `fork` and `exec` using only async-signal-safe
    // syscalls (`SYS_close_range` with `CLOSE_RANGE_CLOEXEC` on Linux, falling
    // back to `fcntl(F_SETFD, FD_CLOEXEC)`) and reading a pre-allocated slice.
    // Marking `FD_CLOEXEC` rather than calling `close()` keeps Rust std's own
    // `FD_CLOEXEC` failure-reporting pipe alive if `execvp` fails.
    unsafe {
        cmd.pre_exec(move || {
            #[cfg(target_os = "linux")]
            {
                const CLOSE_RANGE_CLOEXEC: libc::c_uint = 1 << 2;
                if libc::syscall(
                    libc::SYS_close_range,
                    3 as libc::c_uint,
                    libc::c_uint::MAX,
                    CLOSE_RANGE_CLOEXEC,
                ) == 0
                {
                    return Ok(());
                }
            }
            for fd in 3..sweep_to {
                let _ = libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
            for &fd in &open_fds {
                if fd >= sweep_to {
                    let _ = libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                }
            }
            Ok(())
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::process::Stdio;

    fn raw_uncloexec_listener() -> (OwnedFd, u16) {
        // SAFETY: creating and binding an IPv4 stream socket on 127.0.0.1:0.
        unsafe {
            let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0);
            assert!(fd >= 0, "socket failed: {}", std::io::Error::last_os_error());
            let owned = OwnedFd::from_raw_fd(fd);
            let one: libc::c_int = 1;
            libc::setsockopt(
                owned.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_REUSEADDR,
                (&one as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
            let mut sin: libc::sockaddr_in = std::mem::zeroed();
            sin.sin_family = libc::AF_INET as libc::sa_family_t;
            sin.sin_addr.s_addr = u32::from_ne_bytes([127, 0, 0, 1]);
            sin.sin_port = 0;
            #[cfg(target_os = "macos")]
            {
                sin.sin_len = std::mem::size_of::<libc::sockaddr_in>() as u8;
            }
            assert_eq!(
                libc::bind(
                    owned.as_raw_fd(),
                    (&sin as *const libc::sockaddr_in).cast(),
                    std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
                ),
                0
            );
            assert_eq!(libc::listen(owned.as_raw_fd(), 16), 0);
            // Deliberately strip FD_CLOEXEC so an unguarded child would inherit the listener.
            assert_eq!(libc::fcntl(owned.as_raw_fd(), libc::F_SETFD, 0), 0);
            assert_eq!(libc::fcntl(owned.as_raw_fd(), libc::F_GETFD) & libc::FD_CLOEXEC, 0);

            let mut bound: libc::sockaddr_in = std::mem::zeroed();
            let mut len = std::mem::size_of::<libc::sockaddr_in>() as libc::socklen_t;
            assert_eq!(
                libc::getsockname(owned.as_raw_fd(), (&mut bound as *mut libc::sockaddr_in).cast(), &mut len),
                0
            );
            (owned, u16::from_be(bound.sin_port))
        }
    }

    #[test]
    fn child_does_not_inherit_low_or_high_listening_sockets() {
        // Run in an isolated subprocess so stripping FD_CLOEXEC from test sockets
        // cannot be inherited by unrelated tests forking on parallel cargo test threads.
        const CHILD: &str = "KIRI_TEST_FDCLEAN_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let status = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "fdclean::tests::child_does_not_inherit_low_or_high_listening_sockets",
                    "--test-threads=1",
                ])
                .env(CHILD, "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }

        let (low_sock, low_port) = raw_uncloexec_listener();
        let (base_high, high_port) = raw_uncloexec_listener();
        // Move the second listener to a high descriptor number above the 1024 minimum sweep
        // when RLIMIT_NOFILE permits, still without FD_CLOEXEC.
        let high_sock = unsafe {
            let duped = libc::fcntl(base_high.as_raw_fd(), libc::F_DUPFD, 2048);
            if duped >= 0 {
                drop(base_high);
                assert_eq!(libc::fcntl(duped, libc::F_SETFD, 0), 0);
                OwnedFd::from_raw_fd(duped)
            } else {
                base_high
            }
        };

        let mut cmd = Command::new("/bin/sleep");
        cmd.arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        close_extra_fds(&mut cmd);
        let mut child = cmd.spawn().expect("spawn sleep");

        #[cfg(not(target_os = "macos"))]
        // Parent's own descriptors were not mutated across fork.
        assert_eq!(unsafe { libc::fcntl(low_sock.as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC, 0);
        #[cfg(target_os = "macos")]
        // On macOS, close_extra_fds marks parent descriptors FD_CLOEXEC to avoid pre_exec/fork.
        assert_ne!(unsafe { libc::fcntl(low_sock.as_raw_fd(), libc::F_GETFD) } & libc::FD_CLOEXEC, 0);

        // Close parent copies while the child stays alive: both ports must be free immediately.
        drop(low_sock);
        drop(high_sock);
        assert!(child.try_wait().unwrap().is_none(), "child must still be running");

        let rebound_low = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], low_port)))
            .expect("rebind low port while child is alive");
        let rebound_high = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], high_port)))
            .expect("rebind high port while child is alive");
        drop((rebound_low, rebound_high));

        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn preserves_stdio_pipes_and_exec_error_reporting() {
        let mut bad = Command::new("/nonexistent/kiri-fdclean-missing-binary");
        close_extra_fds(&mut bad);
        let err = bad.spawn().expect_err("missing binary must report exec failure");
        assert_eq!(err.kind(), std::io::ErrorKind::NotFound);

        let mut cat = Command::new("/bin/cat");
        cat.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        close_extra_fds(&mut cat);
        let mut child = cat.spawn().expect("spawn cat");
        child.stdin.take().unwrap().write_all(b"hello-stdio\n").unwrap();
        let mut out = String::new();
        child.stdout.take().unwrap().read_to_string(&mut out).unwrap();
        assert!(child.wait().unwrap().success());
        assert_eq!(out, "hello-stdio\n");
    }

    #[test]
    fn close_extra_fds_marks_parent_fds_cloexec_on_macos_without_pre_exec() {
        // Run in an isolated subprocess because raw_uncloexec_listener strips FD_CLOEXEC.
        const CHILD: &str = "KIRI_TEST_FDCLEAN_MACOS_NO_PRE_EXEC";
        if std::env::var_os(CHILD).is_none() {
            let status = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "fdclean::tests::close_extra_fds_marks_parent_fds_cloexec_on_macos_without_pre_exec",
                    "--test-threads=1",
                ])
                .env(CHILD, "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }

        let (sock, _port) = raw_uncloexec_listener();
        let mut cmd = Command::new("/usr/bin/true");
        close_extra_fds(&mut cmd);

        // Before spawn() is even called: on macOS, close_extra_fds must have already
        // marked open FDs >= 3 with FD_CLOEXEC in the parent (avoiding pre_exec/fork).
        // On non-macOS Unix, it defers to pre_exec so parent FDs stay untouched.
        let flags = unsafe { libc::fcntl(sock.as_raw_fd(), libc::F_GETFD) };
        assert!(flags >= 0, "fcntl(F_GETFD) failed");
        #[cfg(target_os = "macos")]
        assert_ne!(flags & libc::FD_CLOEXEC, 0, "macOS must mark parent FD_CLOEXEC directly instead of using pre_exec/fork");
        #[cfg(not(target_os = "macos"))]
        assert_eq!(flags & libc::FD_CLOEXEC, 0, "non-macOS defers FD_CLOEXEC to pre_exec");
    }
}
