//! `kiri keeper` CLI for per-pod keepers on Linux nodes (design.md K11/K12,
//! Pieces 3s-2 & 3v-2):
//! - `kiri keeper list` — lists live keepers via read-only `Hello` + `Inventory`
//!   (never takes `daemon.lock` or `Attach`, so leaving it open in a pager
//!   never delays the daemon).
//! - `kiri keeper check` — verifies every live keeper speaks `KEEPER_PROTOCOL`
//!   (exits 0 if all match or none run, exits 78 with drain steps otherwise;
//!   used by `postinst` and `%post`).
//! - `kiri keeper stop` — executes K12's node stop path (daemon-up via
//!   `POST /kiri/keeper/stop`, or daemon-down via `daemon.lock` + keeper
//!   `Shutdown`/pidfd kill + CNI `DEL` from every cache + `cri.json` update).
//! - `kiri keeper restart` — runs the node stop path then `systemctl restart kiri`.

use std::io;

const USAGE: &str = "usage: kiri keeper list | check | stop | restart   Manage Kubernetes node pod keepers (Linux)";

pub fn run(args: &[String]) -> io::Result<()> {
    match args.first().map(String::as_str) {
        Some("-h" | "--help" | "help") => {
            println!("{USAGE}");
            Ok(())
        }
        #[cfg(target_os = "linux")]
        Some("list") if args.len() == 1 => list(),
        #[cfg(target_os = "linux")]
        Some("check") if args.len() == 1 => check(),
        #[cfg(target_os = "linux")]
        Some("stop") if args.len() == 1 => stop_node_pods(),
        #[cfg(target_os = "linux")]
        Some("restart") if args.len() == 1 => restart(),
        #[cfg(not(target_os = "linux"))]
        Some("list" | "check" | "stop" | "restart") => {
            Err(io::Error::other("`kiri keeper` is only for Linux hosts running Kubernetes node mode"))
        }
        _ => Err(io::Error::new(io::ErrorKind::InvalidInput, USAGE)),
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn has_cached_cni() -> bool {
    crate::daemon::cni::cache::list_pod_ids(std::path::Path::new(
        crate::daemon::cni::cache::DEFAULT_CACHE_DIR,
    ))
    .map_or(true, |ids| !ids.is_empty())
}

#[cfg(target_os = "linux")]
pub fn stop_node_pods() -> io::Result<()> {
    // SAFETY: geteuid cannot fail.
    if unsafe { libc::geteuid() } != 0 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "run as root: sudo kiri keeper stop"));
    }

    // 1. Daemon-up path: ask the running daemon to stop all pods through CRI
    //    StopPodSandbox (which runs CNI DEL from cache, unpins netns, deletes
    //    cache, shuts down keepers, and stops node-agent containers).
    if let Ok(sock) = crate::daemon::socket_path()
        && std::os::unix::net::UnixStream::connect(&sock).is_ok()
    {
        match post_daemon_keeper_stop(&sock) {
            Ok(()) => {
                // Verify no stray keepers or cached CNI entries remain (a Docker-mode
                // daemon returns 200 without touching /var/lib/kiri/cni); if any do,
                // fall through to offline cleanup.
                let root = crate::daemon::keepers::default_root();
                if crate::daemon::keepers::list_live_keepers(&root).is_empty() && !has_cached_cni() {
                    return Ok(());
                }
            }
            Err(e) => {
                eprintln!("kiri keeper stop: daemon request failed ({e}); running daemon-down stop path");
            }
        }
    }

    // 2. Daemon-down path (design.md K12 / Piece 3s-2 / 4e-1):
    //    Take daemon.lock so no daemon starts concurrently and our Attach is
    //    accepted as controller, shut down every live keeper (checked pidfd
    //    kill if silent), run CNI DEL from every cache with empty CNI_NETNS,
    //    and mark pods stopped in cri.json.
    stop_node_pods_offline()
}

#[cfg(target_os = "linux")]
fn post_daemon_keeper_stop(sock: &std::path::Path) -> io::Result<()> {
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let mut s = UnixStream::connect(sock)?;
    s.set_read_timeout(Some(Duration::from_secs(120)))?;
    s.set_write_timeout(Some(Duration::from_secs(10)))?;
    s.write_all(b"POST /kiri/keeper/stop HTTP/1.1\r\nHost: localhost\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
    let mut resp = String::new();
    s.read_to_string(&mut resp)?;
    let status_line = resp.lines().next().unwrap_or("");
    if status_line.contains(" 200 ") || status_line.contains(" 204 ") {
        Ok(())
    } else {
        Err(io::Error::other(format!("daemon returned {status_line:?}")))
    }
}

/// Formats offline CNI `DEL` failures: fatal for `kiri keeper stop` (`strict_cni = true`),
/// or emitted as warnings naming the kept cache file for `kiri node enable` / `disable`
/// (`strict_cni = false`) so a removed or broken CNI plugin cannot permanently brick
/// node mode switching.
#[cfg(any(target_os = "linux", test))]
fn handle_cni_del_errors(
    del_errors: Vec<(String, String)>,
    cache_dir: &std::path::Path,
    strict_cni: bool,
    mut warn: impl FnMut(String),
) -> Vec<String> {
    let mut fatal = Vec::new();
    for (pod_id, why) in del_errors {
        if strict_cni {
            fatal.push(format!("CNI DEL {pod_id}: {why}"));
        } else if pod_id == "*" {
            warn(format!("kiri: warning: CNI cache cleanup failed in {} ({why})", cache_dir.display()));
        } else {
            let cache_file = cache_dir.join(format!("{pod_id}.json"));
            warn(format!(
                "kiri: warning: CNI DEL failed for cached pod {pod_id} ({why}); keeping {} for retry",
                cache_file.display()
            ));
        }
    }
    fatal
}

#[cfg(target_os = "linux")]
pub(crate) fn stop_node_pods_offline() -> io::Result<()> {
    stop_node_pods_offline_inner(true)
}

#[cfg(target_os = "linux")]
pub(crate) fn stop_node_pods_offline_best_effort_cni() -> io::Result<()> {
    stop_node_pods_offline_inner(false)
}

#[cfg(target_os = "linux")]
fn stop_node_pods_offline_inner(strict_cni: bool) -> io::Result<()> {
    use std::path::Path;
    use std::time::Duration;

    use crate::daemon::keepers::{
        Keepers, ProbeResult, cgroup_kill_checked, connect_verified, default_root,
        kill_silent_keeper_via_pidfd, list_live_keepers, pods_data_root, probe_keeper_dir,
        unmount_and_remove_tree,
    };

    let root = default_root();
    let mgr = Keepers::new(root.clone());
    mgr.ensure_daemon_lock()?;

    // Shut down every live keeper (30 s Shutdown, then checked-pidfd SIGKILL).
    let live = list_live_keepers(&root);
    let mut errs: Vec<String> = Vec::new();
    for rec in &live {
        let pod_dir = root.join(&rec.pod_id);
        let shutdown_ok = match connect_verified(&root, &rec.pod_id, Some(rec.pid), Some(rec.starttime), |_| {}) {
            Ok((link, _)) => {
                let ok = link.shutdown(Duration::from_secs(30)).is_ok();
                link.close();
                ok
            }
            Err(_) => false,
        };
        if !shutdown_ok && matches!(probe_keeper_dir(&pod_dir, &rec.pod_id), ProbeResult::Alive(_)) {
            if let Err(e) = kill_silent_keeper_via_pidfd(&pod_dir, &rec.pod_id) {
                errs.push(format!("kill silent keeper {}: {e}", rec.pod_id));
            }
        }
        // Clean any remaining procs/ cgroups, netns pin, and keeper dir.
        let eff_parent = crate::daemon::cri::pods::effective_cgroup_parent(&rec.cgroup_parent)
            .unwrap_or_else(|_| crate::daemon::cri::pods::DEFAULT_CGROUP_PARENT.to_owned());
        if let Ok(rd) = std::fs::read_dir(pod_dir.join("procs")) {
            for item in rd.flatten() {
                if let Ok(cg) = std::fs::read_to_string(item.path()) {
                    let _ = cgroup_kill_checked(cg.trim(), &eff_parent);
                }
            }
        }
        let pin = crate::daemon::netns::pod_pin_path(&rec.pod_id);
        let _ = crate::daemon::netns::unpin_verified(&pin);
        let _ = std::fs::remove_dir_all(&pod_dir);
    }

    // Run CNI DEL from every cache entry (with empty CNI_NETNS now that pins are gone).
    // Use `cleanup_settings()` so offline cleanup still releases cached attachments
    // when node mode was activated via `kiri daemon --node` without `cri.toml`.
    let cni = crate::daemon::cni::Cni::new(
        crate::daemon::cni::cleanup_settings(),
        crate::daemon::cni::config::Trust::root(),
    );
    let del_errors = crate::daemon::cni::gc::del_all_cached(&cni);
    errs.extend(handle_cni_del_errors(del_errors, cni.cache_dir(), strict_cni, |msg| eprintln!("{msg}")));

    // Unmount any remaining pod rootfs trees (files stay until RemovePodSandbox).
    let proot = pods_data_root();
    if let Ok(rd) = std::fs::read_dir(&proot) {
        for item in rd.flatten() {
            if let Ok(sub) = std::fs::read_dir(item.path()) {
                for child in sub.flatten() {
                    let rootfs = child.path().join("rootfs");
                    if Path::new(&rootfs).exists() {
                        unmount_and_remove_tree(&child.path());
                    }
                }
            }
        }
    }

    // Mark all pods not-ready and running containers EXITED 255 in cri.json.
    if let Ok(data_root) = kiri_image::Store::default_root() {
        let _ = crate::daemon::cri::store::Store::open_for(&data_root, false);
    }

    // Clear upgrade-pending marker if present.
    let _ = std::fs::remove_file(root.join("upgrade-pending"));

    if !errs.is_empty() {
        return Err(io::Error::other(errs.join("; ")));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn list() -> io::Result<()> {
    use std::io::Write;

    use crate::daemon::keepers::{default_root, list_live_keepers, read_pss_kib};

    let root = default_root();
    let live = list_live_keepers(&root);
    println!("{:<14} {:>7} {:>5} {:>8} {:>5}  {}", "POD", "PID", "PROTO", "PSS_KIB", "PROCS", "CGROUP_PARENT");
    for rec in live {
        let pss = read_pss_kib(rec.pid).unwrap_or(0);
        let procs = query_reader_inventory_count(&root, &rec).unwrap_or(0);
        let short = &rec.pod_id[..12.min(rec.pod_id.len())];
        println!("{:<14} {:>7} {:>5} {:>8} {:>5}  {}", short, rec.pid, rec.protocol, pss, procs, rec.cgroup_parent);
    }
    let _ = io::stdout().flush();
    Ok(())
}

#[cfg(target_os = "linux")]
fn query_reader_inventory_count(root: &std::path::Path, rec: &kiri_proto::KeeperRecord) -> io::Result<usize> {
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    let sock = root.join(&rec.pod_id).join("ctl.sock");
    let mut s = UnixStream::connect(&sock)?;
    s.set_read_timeout(Some(Duration::from_secs(2)))?;
    s.set_write_timeout(Some(Duration::from_secs(2)))?;
    crate::daemon::keepers::verify_keeper_peer(&s, rec)?;

    // Send KeeperHello first to classify as a read-only reader (NEVER Attach!),
    // then query InventoryQuery.
    let mut wire = Vec::new();
    kiri_proto::encode_keeper_msg(
        1,
        kiri_proto::Msg::KeeperHello {
            protocol: kiri_proto::KEEPER_PROTOCOL,
            pod_id: &rec.pod_id,
            pid: 0,
            starttime: 0,
        },
        &mut wire,
    );
    s.write_all(&wire)?;
    let _ = read_one_keeper_frame(&mut s)?;

    wire.clear();
    kiri_proto::encode_keeper_msg(2, kiri_proto::Msg::InventoryQuery, &mut wire);
    s.write_all(&wire)?;
    let frame = read_one_keeper_frame(&mut s)?;
    let mut scratch = Vec::new();
    if let Ok((_, kiri_proto::Msg::Inventory(list))) = kiri_proto::decode_keeper_frame(&frame, &mut scratch) {
        return Ok(list.iter().count());
    }
    Ok(0)
}

#[cfg(target_os = "linux")]
fn read_one_keeper_frame(s: &mut std::os::unix::net::UnixStream) -> io::Result<Vec<u8>> {
    use std::io::Read;
    let mut hdr = [0u8; 4];
    s.read_exact(&mut hdr)?;
    let total = kiri_proto::keeper_frame_len(&hdr)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("keeper frame header: {e:?}")))?;
    let mut buf = vec![0u8; total];
    buf[..4].copy_from_slice(&hdr);
    s.read_exact(&mut buf[4..])?;
    Ok(buf)
}

#[cfg(target_os = "linux")]
fn check() -> io::Result<()> {
    let root = crate::daemon::keepers::default_root();
    match crate::daemon::keepers::check_all_protocols(&root) {
        Ok(live) => {
            println!(
                "ok: {} live pod keeper(s) match protocol {}",
                live.len(),
                kiri_proto::KEEPER_PROTOCOL
            );
            Ok(())
        }
        Err(mismatch) => {
            eprintln!("kiri: {mismatch}");
            std::process::exit(crate::node::EX_CONFIG);
        }
    }
}

#[cfg(target_os = "linux")]
fn restart() -> io::Result<()> {
    // SAFETY: geteuid cannot fail.
    if unsafe { libc::geteuid() } != 0 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "run as root: sudo kiri keeper restart"));
    }
    stop_node_pods()?;
    let systemctl = crate::hostaccess::find_tool("systemctl")
        .ok_or_else(|| io::Error::other("systemctl not found in system directories"))?;
    crate::hostaccess::must(
        crate::hostaccess::tool_cmd(&systemctl)
            .args(["restart", "kiri"])
            .stdin(std::process::Stdio::null()),
        "systemctl restart kiri",
    )?;
    println!("kiri: node keepers restarted cleanly on protocol {}", kiri_proto::KEEPER_PROTOCOL);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_cni_del_errors_are_fatal_for_keeper_stop_and_warnings_for_node_switch() {
        let dir = std::path::Path::new("/var/lib/kiri/cni");
        let sample = vec![
            ("a".repeat(64), "plugin \"fakecni\" is not in /opt/cni/bin".to_owned()),
            ("*".to_owned(), "permission denied".to_owned()),
        ];

        // Strict mode (`kiri keeper stop`): every DEL error is returned as fatal.
        let mut strict_warns = Vec::new();
        let strict_fatal = handle_cni_del_errors(sample.clone(), dir, true, |w| strict_warns.push(w));
        assert!(strict_warns.is_empty());
        assert_eq!(strict_fatal.len(), 2);
        assert!(strict_fatal[0].contains("CNI DEL") && strict_fatal[0].contains("fakecni"));

        // Best-effort mode (`kiri node enable` / `disable`): warns with pod and kept
        // cache path instead of bricking node-mode transitions when a plugin is gone.
        let mut node_warns = Vec::new();
        let node_fatal = handle_cni_del_errors(sample, dir, false, |w| node_warns.push(w));
        assert!(node_fatal.is_empty());
        assert_eq!(node_warns.len(), 2);
        let expected_cache = dir.join(format!("{}.json", "a".repeat(64))).display().to_string();
        assert!(node_warns[0].contains(&expected_cache), "unexpected warning: {}", node_warns[0]);
        assert!(node_warns[1].contains(&dir.display().to_string()) && node_warns[1].contains("permission denied"));
    }
}
