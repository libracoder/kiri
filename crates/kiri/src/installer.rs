//! The headless macOS build's LaunchAgent installer.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The plist for `kiri daemon`, without the app association the window adds.
pub fn agent_plist_for(exe: &Path, log: &Path) -> String {
    crate::setup::agent_plist_xml(exe, log, true)
        .replace("  <key>AssociatedBundleIdentifiers</key><array><string>dev.kiri.app</string></array>\n", "")
}

fn run(cmd: &mut Command) -> io::Result<()> {
    let status = cmd.status()?;
    if status.success() { Ok(()) } else { Err(io::Error::other(format!("{cmd:?} failed: {status}"))) }
}

fn home() -> io::Result<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME is not set"))
}

pub fn agent_plist_path() -> io::Result<PathBuf> {
    Ok(home()?.join("Library/LaunchAgents").join(format!("{}.plist", crate::flavor::AGENT.get())))
}

fn launchd_domain() -> String {
    // SAFETY: getuid cannot fail.
    format!("gui/{}", unsafe { libc::getuid() })
}

fn launchd_service() -> String {
    format!("{}/{}", launchd_domain(), crate::flavor::AGENT.get())
}

/// Whether a `launchctl print` of our label already runs this binary.
fn loaded_program_is(print: &str, exe: &Path) -> bool {
    print.lines().any(|line| line.trim_start().strip_prefix("program = ") == Some(exe.to_string_lossy().as_ref()))
}

pub fn install() -> io::Result<()> {
    let exe = std::env::current_exe()?.canonicalize()?;
    let log = home()?.join(crate::flavor::STATE.get()).join("daemon.log");
    let plist = agent_plist_path()?;
    if let Some(parent) = plist.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&plist, agent_plist_for(&exe, &log))?;
    let domain = launchd_domain();
    let service = launchd_service();
    let boot = Command::new("/bin/launchctl").args(["bootstrap", &domain]).arg(&plist).output()?;
    if !boot.status.success() {
        // A loaded job under this label must be ours; a stale one from the
        // window's app is booted out and replaced, not silently accepted.
        let printed = Command::new("/bin/launchctl").args(["print", &service]).output()?;
        let text = String::from_utf8_lossy(&printed.stdout);
        if !loaded_program_is(&text, &exe) {
            let _ = Command::new("/bin/launchctl").args(["bootout", &service]).output();
            run(Command::new("/bin/launchctl").args(["bootstrap", &domain]).arg(&plist))?;
        }
    }
    println!("kiri: installed {} (the daemon starts at login)", plist.display());
    Ok(())
}

pub fn uninstall() -> io::Result<()> {
    let _ = Command::new("/bin/launchctl").args(["bootout", &launchd_service()]).output();
    match std::fs::remove_file(agent_plist_path()?) {
        Ok(()) => println!("kiri: removed the daemon's LaunchAgent"),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    #[test]
    fn bootstrap_uses_the_domain_but_print_and_bootout_use_the_service() {
        let domain = super::launchd_domain();
        let service = super::launchd_service();
        assert!(domain.starts_with("gui/"), "{domain}");
        assert_eq!(service, format!("{domain}/dev.kiri.daemon"), "{service}");
    }

    #[test]
    fn loaded_program_match_checks_the_launchctl_print_program_line() {
        let print = "gui/502/dev.kiri.daemon = {\n\tprogram = /opt/kiri/bin/kiri\n\tstate = running\n}\n";
        assert!(super::loaded_program_is(print, Path::new("/opt/kiri/bin/kiri")));
        assert!(!super::loaded_program_is(print, Path::new("/Applications/Kiri.app/Contents/MacOS/kiri")));
        assert!(!super::loaded_program_is("Bad request.", Path::new("/opt/kiri/bin/kiri")));
    }

    #[test]
    fn agent_plist_points_at_this_binary_and_starts_at_login() {
        let xml = super::agent_plist_for(Path::new("/opt/kiri/bin/kiri"), Path::new("/Users/x/.kiri/daemon.log"));
        assert!(xml.contains("<string>dev.kiri.daemon</string>"), "{xml}");
        assert!(xml.contains("<string>/opt/kiri/bin/kiri</string><string>daemon</string>"), "{xml}");
        assert!(xml.contains("<key>RunAtLoad</key><true/>"), "{xml}");
        assert!(!xml.contains("AssociatedBundleIdentifiers"), "{xml}");
    }
}
