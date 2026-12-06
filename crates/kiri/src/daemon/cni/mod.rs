//! CNI, on a Kubernetes node only (design D, Q2). The desktop and VM CRI
//! path keeps Kiri's bridge and never gets here.
//!
//! [`Cni::network`] is the node's network: the conf dir's winning conflist
//! (config.rs) and each of its plugin binaries, checked and open. It is
//! checked again on every call: the conf dir is listed and each file's
//! (inode, mtime, size) compared, so a rewrite in place is seen too. A
//! network that is not ready is loaded afresh each time, so binaries that
//! a CNI is still copying are picked up as they land. On Linux an inotify
//! watch on the conf dir reloads it as soon as a file changes.

#[cfg(any(target_os = "linux", all(unix, test)))]
#[allow(dead_code)]
pub mod cache;
pub mod config;
#[cfg(any(target_os = "linux", all(unix, test)))]
#[allow(dead_code)]
pub mod exec;
#[cfg(any(target_os = "linux", all(unix, test)))]
#[allow(dead_code)]
pub mod result;
#[cfg(any(target_os = "linux", all(unix, test)))]
#[allow(dead_code)]
pub mod verbs;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use config::{Entry, NetConfList, Plugin, Trust, Walk};

/// Where the node's networks and plugins are.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub conf_dir: PathBuf,
    pub bin_dirs: Vec<PathBuf>,
}

impl Settings {
    /// `KIRI_CNI_CONF_DIR` and `KIRI_CNI_BIN_DIRS` (colon-separated), then
    /// `cri.toml`'s values, then `/etc/cni/net.d` and `/opt/cni/bin`.
    #[cfg_attr(not(any(test, target_os = "linux")), allow(dead_code))]
    pub fn new(env: impl Fn(&str) -> Option<String>, toml_conf: Option<&str>, toml_bins: Option<&str>) -> Settings {
        let set = |v: Option<String>| v.filter(|v| !v.is_empty());
        let conf = set(env("KIRI_CNI_CONF_DIR")).or(toml_conf.map(str::to_owned)).unwrap_or_else(|| "/etc/cni/net.d".into());
        let bins = set(env("KIRI_CNI_BIN_DIRS")).or(toml_bins.map(str::to_owned)).unwrap_or_else(|| "/opt/cni/bin".into());
        Settings { conf_dir: conf.into(), bin_dirs: bins.split(':').filter(|d| !d.is_empty()).map(PathBuf::from).collect() }
    }
}

/// The node's CNI settings, or `None` off a node: the one place this
/// module asks about node mode. `cri.toml` may set `cni_conf_dir` and
/// `cni_bin_dirs`.
pub fn node_settings() -> Option<Settings> {
    #[cfg(target_os = "linux")]
    if crate::node::node_mode() {
        let toml = crate::node::cri_toml().ok()?;
        return Some(Settings::new(|k| std::env::var(k).ok(), toml.string("cni_conf_dir"), toml.string("cni_bin_dirs")));
    }
    None
}

/// A network Kiri may run: its conflist and each plugin's checked binary,
/// in the list's order.
#[derive(Debug)]
pub struct Network {
    pub conf: NetConfList,
    pub plugins: Vec<Plugin>,
}

/// The node's CNI.
#[derive(Debug)]
pub struct Cni {
    pub settings: Settings,
    trust: Trust,
    /// The entries last loaded, and what they gave.
    last: Mutex<Option<(Vec<Entry>, Result<Arc<Network>, String>)>>,
}

impl Cni {
    pub fn new(settings: Settings, trust: Trust) -> Cni {
        Cni { settings, trust, last: Mutex::new(None) }
    }

    /// The network to run, or why there is none: what `NetworkReady` says.
    pub fn network(&self) -> Result<Arc<Network>, String> {
        let dir = &self.settings.conf_dir;
        let real = match config::resolve(dir, &self.trust) {
            Ok(d) => d,
            Err(Walk::Missing) => return Err(format!("no network config: {} does not exist", dir.display())),
            Err(Walk::Refused(why)) => return Err(format!("CNI conf dir refused: {why}")),
        };
        let entries = config::list(&real).map_err(|e| format!("{}: {e}", dir.display()))?;
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((seen, Ok(net))) = last.as_ref() {
            if *seen == entries {
                return Ok(net.clone());
            }
        }
        let net = self.load(dir, &entries).map(Arc::new);
        *last = Some((entries, net.clone()));
        net
    }

    fn load(&self, dir: &Path, entries: &[Entry]) -> Result<Network, String> {
        let conf = config::choose(dir, entries, &self.trust)?;
        let at = conf.file.display().to_string();
        let plugins = conf.plugins.iter().map(|p| config::find_plugin(&p.kind, &self.settings.bin_dirs, &self.trust).map_err(|why| format!("{at}: {why}"))).collect::<Result<_, _>>()?;
        Ok(Network { conf, plugins })
    }
}

/// Reloads the network whenever the conf dir changes (create,
/// close-after-write, move in or out, delete). A conf dir that does not
/// exist yet is looked for again every few seconds.
#[cfg(target_os = "linux")]
pub fn watch(cni: std::sync::Weak<Cni>) {
    use std::os::unix::ffi::OsStrExt;
    let spawned = std::thread::Builder::new().name("kiri-cni-watch".into()).spawn(move || {
        // SAFETY: plain syscalls on a descriptor this thread owns.
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
        if fd < 0 {
            return;
        }
        let mask = libc::IN_CREATE | libc::IN_CLOSE_WRITE | libc::IN_MOVED_TO | libc::IN_MOVED_FROM | libc::IN_DELETE | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF | libc::IN_ATTRIB;
        let mut wd = -1;
        let mut buf = [0u8; 4096];
        loop {
            let Some(cni) = cni.upgrade() else { break };
            if wd < 0 {
                if let Ok(real) = config::resolve(&cni.settings.conf_dir, &cni.trust) {
                    if let Ok(path) = std::ffi::CString::new(real.as_os_str().as_bytes()) {
                        wd = unsafe { libc::inotify_add_watch(fd, path.as_ptr(), mask) };
                    }
                }
            }
            let _ = cni.network();
            drop(cni);
            let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
            if unsafe { libc::poll(&mut pfd, 1, 5000) } > 0 {
                let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
                // The dir went away or moved: watch it again where it is.
                let gone = libc::IN_IGNORED | libc::IN_DELETE_SELF | libc::IN_MOVE_SELF;
                let mut at = 0usize;
                while n > 0 && at + std::mem::size_of::<libc::inotify_event>() <= n as usize {
                    // SAFETY: the kernel wrote whole events into buf.
                    let ev = unsafe { std::ptr::read_unaligned(buf.as_ptr().add(at).cast::<libc::inotify_event>()) };
                    if ev.mask & gone != 0 && wd >= 0 {
                        unsafe { libc::inotify_rm_watch(fd, wd) };
                        wd = -1;
                    }
                    at += std::mem::size_of::<libc::inotify_event>() + ev.len as usize;
                }
                // Let a burst of writes settle before reading the files.
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
        unsafe { libc::close(fd) };
    });
    drop(spawned);
}

#[cfg(test)]
mod tests;
