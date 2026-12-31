//! `kiri box claude` and `kiri box codex`: a coding agent in a box, in one
//! command.
//!
//! The first run makes a snapshot with the agent installed (`agent-NAME`);
//! every run after starts from it. The folder you are in is the only part of
//! this Mac the agent sees, at `/work/NAME`. It reaches its model's API, the
//! usual package registries and GitHub, and nothing else; its key stays on
//! this Mac and is added to requests on their way out (see net.rs). Its own
//! settings and history live in a volume, so they outlast the box.

use std::collections::BTreeMap;
use std::io::{self, BufRead};
use std::path::Path;

use super::wire::Mount;
use super::{
    boxes, call_on, create, create_opt, exec_box, find, net, new_opts, remove_quiet,
    snapshot_create, stop_box, store, usage, wire, Exec,
};

/// One agent Kiri knows how to put in a box.
pub struct Agent {
    pub name: &'static str,
    title: &'static str,
    image: &'static str,
    /// Run as root in a fresh box of `image`, with `SETUP_HOSTS` allowed.
    install: &'static str,
    bin: &'static str,
    /// Where the agent keeps its settings in the box: a volume, so they stay.
    home: &'static str,
    env: &'static [&'static str],
    /// Variables on this Mac that hold its key, first one set wins, and the
    /// hosts the key goes to.
    keys: &'static [&'static str],
    key_hosts: &'static [&'static str],
    no_key: &'static str,
    /// Hosts it tries on its own (updates, usage reports) that stay refused
    /// and aren't worth a note afterwards.
    chatter: &'static [&'static str],
    /// What it takes for the agent to work without asking at each step.
    free: &'static [&'static str],
    /// Run as the box's user before each start, with `free` or `ask` and the
    /// folder added: first-run questions answered, the key signed in.
    prepare: &'static [&'static str],
}

const TOOLS: &str = "apt-get update -qq && apt-get install -y -qq --no-install-recommends git ca-certificates curl ripgrep jq less procps openssh-client python3 >/dev/null && rm -rf /var/lib/apt/lists/*";

pub const AGENTS: &[Agent] = &[
    Agent {
        name: "claude",
        title: "Claude Code",
        image: "node:22-slim",
        install: "npm install -g --no-fund --no-audit @anthropic-ai/claude-code",
        bin: "claude",
        home: "/home/node/.claude",
        env: &["CLAUDE_CONFIG_DIR=/home/node/.claude", "DISABLE_AUTOUPDATER=1", "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1"],
        keys: &["ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN"],
        key_hosts: &["api.anthropic.com"],
        no_key: "Claude Code needs a key from this host. Set ANTHROPIC_API_KEY, or run `claude setup-token` and set CLAUDE_CODE_OAUTH_TOKEN to what it prints. The key stays on this host; the box only gets a placeholder.",
        chatter: &["downloads.claude.ai", "datadoghq.com", "statsig.com", "statsig.anthropic.com", "sentry.io"],
        free: &["--dangerously-skip-permissions"],
        prepare: &["node", "-e", "const fs=require('fs'),d=process.env.CLAUDE_CONFIG_DIR,p=d+'/.claude.json';let c={};try{c=JSON.parse(fs.readFileSync(p,'utf8'))}catch{}\
c.hasCompletedOnboarding=true;if(process.argv[1]==='free')c.bypassPermissionsModeAccepted=true;\
const k=(process.env.ANTHROPIC_API_KEY||'').slice(-20);if(k)c.customApiKeyResponses={approved:[k],rejected:[]};\
c.projects=c.projects||{};c.projects[process.argv[2]]={...c.projects[process.argv[2]],hasTrustDialogAccepted:true,hasCompletedProjectOnboarding:true};\
fs.mkdirSync(d,{recursive:true});fs.writeFileSync(p,JSON.stringify(c))"],
    },
    Agent {
        name: "codex",
        title: "Codex CLI",
        image: "node:22-slim",
        install: "npm install -g --no-fund --no-audit @openai/codex",
        bin: "codex",
        home: "/home/node/.codex",
        env: &["CODEX_HOME=/home/node/.codex"],
        keys: &["OPENAI_API_KEY"],
        key_hosts: &["api.openai.com"],
        no_key: "Codex needs a key from this host. Set OPENAI_API_KEY. The key stays on this host; the box only gets a placeholder.",
        chatter: &["chatgpt.com"],
        free: &["--dangerously-bypass-approvals-and-sandbox"],
        // Codex reads its key from its own sign-in, not from the variable.
        prepare: &["sh", "-c", "printenv OPENAI_API_KEY | codex login --with-api-key >/dev/null 2>&1", "sh"],
    },
];

/// Reached while the agent is installed, and only then.
const SETUP_HOSTS: &[&str] = &["registry.npmjs.org", "deb.debian.org"];

/// What an agent reaches besides its model: where code and packages come from.
pub const DEV_HOSTS: &[&str] = &[
    "github.com",
    "api.github.com",
    "codeload.github.com",
    "*.githubusercontent.com",
    "registry.npmjs.org",
    "pypi.org",
    "files.pythonhosted.org",
    "crates.io",
    "index.crates.io",
    "static.crates.io",
    "proxy.golang.org",
    "sum.golang.org",
];

pub fn by_name(name: &str) -> Option<&'static Agent> {
    AGENTS.iter().find(|a| a.name == name)
}

fn help(a: &Agent) -> String {
    format!(
        "usage: kbx {n} [OPTIONS] [{upper} ARGUMENTS...]  (or: kiri box {n} ...)

Runs {t} in an isolated box of its own. By default it works on a scratch clone
of the folder you are in (stripping .git/hooks so your host's repo and git
hooks are never touched), reaches only the hosts on its list, and never holds
your key.

  --ask                 let {t} ask before each step (it doesn't, by default)
  --clone               work on an isolated scratch clone (default)
  --live                bind-mount the folder directly read-write (changes land on your Mac)
  --read-only           bind-mount the folder read-only
  --no-folder           don't give it the folder at all
  --allow-host HOST     one more host or L7 rule it may reach (repeat for more)
  --deny-host RULE      explicitly deny a host or L7 rule (always overrides allow)
  --strict-l7           terminate TLS on all allowlisted HTTPS hosts (no opaque CONNECT)
  --only-model          no package registries or GitHub: its model only
  --name NAME           the box's name ({n}-FOLDER-HASH by default)
  --keep                leave the box running afterwards
  --replace             replace an existing stopped cloned box even if it has unsaved changes
  --update              install the newest {t} first
  --cpus N (4)  --memory MIB (4096)  --pids-limit N (256)  --nofile N (1024)
  --read-only-rootfs  --env K=V  --mount HOST:BOX[:rw]
  --volume NAME:BOX  --publish HOST_PORT:BOX_PORT  --label K=V
  --idle-timeout DUR  --max-duration DUR

Anything else goes to {t} as it is; put -- before arguments that look like
the options above. Run it again in the same folder to join the same box.",
        n = a.name,
        t = a.title,
        upper = a.name.to_ascii_uppercase()
    )
}

/// What `kiri box claude ...` was asked for.
#[derive(Default, Debug, PartialEq)]
struct Opts {
    ask: bool,
    clone: bool,
    live: bool,
    read_only: bool,
    no_folder: bool,
    only_model: bool,
    keep: bool,
    replace: bool,
    update: bool,
    help: bool,
    name: Option<String>,
    /// Options handed on to `create` as they are.
    create: Vec<String>,
    /// The agent's own arguments.
    rest: Vec<String>,
}

const WITH_VALUE: &[&str] = &[
    "--allow-host",
    "--deny-host",
    "--cpus",
    "--memory",
    "--pids-limit",
    "--nofile",
    "--tmpfs-mib",
    "--env",
    "--mount",
    "--volume",
    "--publish",
    "--label",
    "--idle-timeout",
    "--max-duration",
];

fn parse(args: &[String]) -> io::Result<Opts> {
    let mut o = Opts::default();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--ask" => o.ask = true,
            "--clone" => o.clone = true,
            "--live" => o.live = true,
            "--read-only" => o.read_only = true,
            "--no-folder" => o.no_folder = true,
            "--only-model" => o.only_model = true,
            "--keep" => o.keep = true,
            "--replace" => o.replace = true,
            "--update" => o.update = true,
            "--strict-l7" | "--read-only-rootfs" => o.create.push(a.clone()),
            "--help" | "-h" => o.help = true,
            "--name" => o.name = Some(it.next().cloned().ok_or_else(|| usage("--name needs a value"))?),
            s if s.starts_with("--name=") => o.name = Some(s["--name=".len()..].to_owned()),
            s if WITH_VALUE.contains(&s) => {
                let v = it.next().cloned().ok_or_else(|| usage(&format!("{s} needs a value")))?;
                o.create.extend([a.clone(), v]);
            }
            s if s.split_once('=').is_some_and(|(f, _)| WITH_VALUE.contains(&f)) => {
                o.create.push(a.clone());
            }
            "--" => {
                o.rest.extend(it.cloned());
                break;
            }
            _ => {
                o.rest.push(a.clone());
                o.rest.extend(it.cloned());
                break;
            }
        }
    }
    if [o.clone, o.live, o.read_only, o.no_folder].iter().filter(|&&b| b).count() > 1 {
        return Err(usage("choose at most one of --clone, --live, --read-only, --no-folder"));
    }
    Ok(o)
}

/// Short deterministic hash of a canonical folder path so two folders with the
/// same basename never collide on box name or settings volume.
fn path_hash6(p: &Path) -> String {
    use sha2::{Digest, Sha256};
    let h = Sha256::digest(p.to_string_lossy().as_bytes());
    format!("{:02x}{:02x}{:02x}", h[0], h[1], h[2])
}

/// A folder's name as part of a box's name: `My App` is `my-app`.
fn slug(folder: &Path) -> String {
    let name = folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut s = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            s.push(c.to_ascii_lowercase());
        } else if !s.ends_with('-') && !s.is_empty() {
            s.push('-');
        }
    }
    let s: String = s.trim_end_matches('-').chars().take(32).collect();
    if s.is_empty() { "folder".into() } else { s.trim_end_matches('-').to_owned() }
}

/// The env variable name on this host that holds the agent's key.
fn key_env_var(a: &Agent) -> io::Result<&'static str> {
    a.keys
        .iter()
        .copied()
        .find(|k| std::env::var(k).is_ok_and(|v| !v.trim().is_empty()))
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, a.no_key))
}

/// The key this host has for the agent, as a secret for its hosts.
fn key(a: &Agent, env_var: &'static str) -> io::Result<net::Secret> {
    net::parse_secret(&format!("{env_var}={env_var}@{}", a.key_hosts.join(",")))
}

fn snapshot_name(a: &Agent) -> String {
    format!("agent-{}", a.name)
}

/// Makes the agent's snapshot: a box of its image with the agent and the
/// usual tools installed, saved, and removed again.
fn install(a: &Agent) -> io::Result<()> {
    let snap = snapshot_name(a);
    let setup = format!("{snap}-setup-{}", std::process::id());
    eprintln!("Getting {} ready. This happens once and takes about a minute.", a.title);
    let mut o = new_opts();
    o.info.image = a.image.into();
    o.image_given = true;
    o.info.memory_mib = 2048;
    o.info.max_duration = 900;
    o.info.allow_hosts = SETUP_HOSTS.iter().map(|h| (*h).to_owned()).collect();
    o.name = Some(setup.clone());
    o.replace = false;
    create(o)?;
    let script = format!("({TOOLS} && {}) >/tmp/kiri-setup.log 2>&1 || {{ tail -n 25 /tmp/kiri-setup.log >&2; exit 1; }}", a.install);
    let done = exec_box(&setup, &Exec { argv: vec!["sh".into(), "-c".into(), script], user: "root".into(), ..Default::default() }).and_then(|code| match code {
        0 => {
            let _ = store::remove(&snap);
            snapshot_create(&setup, &snap)
        }
        _ => Err(io::Error::other(format!("{} did not install (see above)", a.title))),
    });
    let _ = remove_quiet(&setup);
    done
}

/// Hosts the box refused while it ran, most asked first.
fn refused(dir: &Path, chatter: &[&str]) -> Vec<(String, usize)> {
    let mut seen: BTreeMap<String, usize> = BTreeMap::new();
    if let Ok(f) = std::fs::File::open(dir.join("history.jsonl")) {
        for line in io::BufReader::new(f).lines().map_while(Result::ok) {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
            if v["allowed"] == false
                && let Some(h) = v["net"].as_str()
            {
                *seen.entry(h.trim_end_matches(":443").trim_end_matches(":80").to_owned()).or_default() += 1;
            }
        }
    }
    let mut v: Vec<_> = seen.into_iter().filter(|(h, _)| !chatter.iter().any(|c| h == c || h.ends_with(&format!(".{c}")))).collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    v
}

/// Returns true when the cloned workspace differs from `orig` (any regular file
/// added, removed, or modified, or any new symlink created inside `clone_ws`,
/// ignoring `.git/hooks` and source symlinks which `--clone` omits).
fn workspace_has_changes(orig: &Path, clone_ws: &Path) -> bool {
    let mut orig_files = BTreeMap::new();
    let mut clone_files = BTreeMap::new();
    collect_workspace_entries(orig, orig, false, false, &mut orig_files);
    collect_workspace_entries(clone_ws, clone_ws, false, true, &mut clone_files);
    if orig_files.len() != clone_files.len() {
        return true;
    }
    for (rel, oent) in &orig_files {
        let Some(cent) = clone_files.get(rel) else {
            return true;
        };
        match (oent, cent) {
            (WsEntry::Symlink(ot), WsEntry::Symlink(ct)) => {
                if ot != ct {
                    return true;
                }
            }
            (WsEntry::File(osz, opath), WsEntry::File(csz, cpath)) => {
                if osz != csz {
                    return true;
                }
                let Ok(ob) = std::fs::read(opath) else { return true };
                let Ok(cb) = std::fs::read(cpath) else { return true };
                if ob != cb {
                    return true;
                }
            }
            _ => return true,
        }
    }
    false
}

enum WsEntry {
    File(u64, std::path::PathBuf),
    Symlink(std::path::PathBuf),
}

fn collect_workspace_entries(
    root: &Path,
    cur: &Path,
    inside_git: bool,
    include_symlinks: bool,
    out: &mut BTreeMap<String, WsEntry>,
) {
    let Ok(rd) = std::fs::read_dir(cur) else { return };
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if inside_git && name.eq_ignore_ascii_case("hooks") {
            continue;
        }
        let p = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&p) else { continue };
        if meta.file_type().is_symlink() {
            if include_symlinks
                && let (Ok(rel), Ok(target)) = (p.strip_prefix(root), std::fs::read_link(&p))
            {
                out.insert(rel.to_string_lossy().into_owned(), WsEntry::Symlink(target));
            }
            continue;
        }
        if meta.is_dir() {
            let next_git = inside_git || name.eq_ignore_ascii_case(".git");
            collect_workspace_entries(root, &p, next_git, include_symlinks, out);
        } else if meta.is_file()
            && let Ok(rel) = p.strip_prefix(root)
        {
            out.insert(
                rel.to_string_lossy().into_owned(),
                WsEntry::File(meta.len(), p),
            );
        }
    }
}

/// Returns true when an unreachable existing box still holds a cloned workspace
/// that must NOT be silently replaced (even if `stopped` is still `false` after
/// a crash or host reboot before `reap_orphans` ran).
fn should_refuse_unreachable_clone(
    ex_dir: &Path,
    existing_info: &wire::BoxInfo,
    replace_flag: bool,
) -> bool {
    !replace_flag && !existing_info.cloned_from.is_empty() && ex_dir.join("workspace").is_dir()
}

fn canonical_mount_key(m: &Mount, is_clone_workdir: bool) -> (String, String, bool) {
    let host = if is_clone_workdir {
        String::new()
    } else {
        std::fs::canonicalize(&m.host)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| m.host.clone())
    };
    (host, m.path.clone(), m.rw)
}

/// Checks whether an existing running box matches all requested isolation,
/// mount, network, and resource settings before allowing rejoin.
fn rejoin_matches(
    existing: &wire::BoxInfo,
    existing_iso: &str,
    want: &wire::BoxInfo,
    want_iso: crate::guest::BoxIsolationWant,
) -> bool {
    let mut want_allow = want.allow_hosts.clone();
    want_allow.sort();
    let mut ex_allow = existing.allow_hosts.clone();
    ex_allow.sort();
    let mut want_deny = want.deny_hosts.clone();
    want_deny.sort();
    let mut ex_deny = existing.deny_hosts.clone();
    ex_deny.sort();
    let is_clone = want.labels.get("folder_mode").map(String::as_str) == Some("clone");
    let mut want_mounts: Vec<_> = want
        .mounts
        .iter()
        .map(|m| canonical_mount_key(m, is_clone && m.path == want.workdir))
        .collect();
    want_mounts.sort();
    let mut ex_mounts: Vec<_> = existing
        .mounts
        .iter()
        .map(|m| canonical_mount_key(m, is_clone && m.path == existing.workdir))
        .collect();
    ex_mounts.sort();
    let mut want_ports = want.ports.clone();
    want_ports.sort();
    let mut ex_ports = existing.ports.clone();
    ex_ports.sort();
    existing.labels.get("agent") == want.labels.get("agent")
        && existing.labels.get("folder_mode") == want.labels.get("folder_mode")
        && existing.labels.get("source_dir") == want.labels.get("source_dir")
        && existing.labels.get("only_model") == want.labels.get("only_model")
        && existing.strict_l7 == want.strict_l7
        && existing.read_only_rootfs == want.read_only_rootfs
        && existing.cpus == want.cpus
        && existing.memory_mib == want.memory_mib
        && existing.pids_max == want.pids_max
        && existing.nofile == want.nofile
        && existing.tmpfs_mib == want.tmpfs_mib
        && existing.idle_timeout == want.idle_timeout
        && existing.max_duration == want.max_duration
        && want_iso.accepts(existing_iso)
        && ex_allow == want_allow
        && ex_deny == want_deny
        && ex_ports == want_ports
        && ex_mounts == want_mounts
}

pub fn run(a: &Agent, args: &[String]) -> io::Result<i32> {
    let o = parse(args)?;
    if o.help {
        println!("{}", help(a));
        return Ok(0);
    }
    let cwd = std::fs::canonicalize(std::env::current_dir()?)?;
    if !o.no_folder && super::is_forbidden_host_root(&cwd) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("kiri box {} gives the agent the folder you are in, and this is a filesystem/drive root, your home folder, or Kiri's state folder. Go to a project's folder first, or add --no-folder.", a.name)));
    }
    let slug = slug(&cwd);
    let h6 = path_hash6(&cwd);
    let use_clone = !o.no_folder && !o.live && !o.read_only;
    let folder_mode = if o.no_folder {
        "none"
    } else if use_clone {
        "clone"
    } else if o.read_only {
        "ro"
    } else {
        "live"
    };
    let work = if o.no_folder { "/work".to_owned() } else { format!("/work/{slug}") };
    let name = o.name.clone().unwrap_or_else(|| format!("{}-{slug}-{h6}", a.name));
    let mode = if o.ask { "ask" } else { "free" };
    let cwd_str = cwd.to_string_lossy().into_owned();

    // Parse full desired CreateOpts BEFORE checking rejoin so every security
    // flag (--deny-host, --allow-host, --mount, --cpus, etc.) is compared.
    let mut c = new_opts();
    c.info.cpus = 4;
    c.info.memory_mib = 4096;
    let mut it = o.create.iter();
    while let Some(opt) = it.next() {
        create_opt(opt, &mut it, &mut c)?;
    }
    c.from = Some(snapshot_name(a));
    c.name = Some(name.clone());
    c.replace = o.replace;
    c.info.user = "node".into();
    c.info.workdir = work.clone();
    c.info.hostname = name.chars().take(60).collect();
    c.info.env.extend(a.env.iter().map(|e| (*e).to_owned()));
    c.info.labels.entry("agent".into()).or_insert_with(|| a.name.into());
    c.info.labels.insert("folder_mode".into(), folder_mode.into());
    c.info.labels.insert("only_model".into(), if o.only_model { "1" } else { "0" }.into());
    if !o.no_folder {
        c.info.labels.insert("source_dir".into(), cwd_str.clone());
        if use_clone {
            c.clone_spec = Some((cwd.clone(), work.clone()));
        } else {
            c.info.mounts.push(Mount { host: cwd_str.clone(), path: work.clone(), rw: !o.read_only });
        }
    }
    let vol_name = format!("agent-{}-{slug}-{h6}", a.name);
    let vol_path = store::volume(&vol_name)?;
    c.info.mounts.push(Mount { host: vol_path.to_string_lossy().into_owned(), path: a.home.into(), rw: true });
    let mut hosts: Vec<String> = a.key_hosts.iter().map(|h| (*h).to_owned()).collect();
    if !o.only_model {
        hosts.extend(DEV_HOSTS.iter().map(|h| (*h).to_owned()));
    }
    for h in hosts {
        if !c.info.allow_hosts.contains(&h) {
            c.info.allow_hosts.push(h);
        }
    }
    // Build expected mount count for rejoin comparison (including clone mount).
    let want_iso = crate::guest::requested_box_isolation_want()?;
    c.info.isolation = want_iso.preferred().to_owned();
    let mut want_for_cmp = c.info.clone();
    if c.clone_spec.is_some() {
        want_for_cmp.mounts.push(Mount { host: String::new(), path: work.clone(), rw: true });
    }

    let existing = boxes()?.into_iter().find(|(_, i)| i.name == name);
    let joined = if let Some((ref ex_dir, ref existing_info)) = existing {
        if wire::connect(ex_dir).is_ok() {
            // Re-read `box.json` after connecting so any `auto` fallback write
            // by `serve` before binding `sock` is reflected in rejoin matching.
            let fresh_info = wire::read_info(ex_dir)?;
            let existing_iso = super::pool::effective_isolation(ex_dir, &fresh_info);
            if !rejoin_matches(&fresh_info, existing_iso, &want_for_cmp, want_iso) {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!(
                        "running box {name} has different isolation/network/resource settings; use a different --name or `kiri box rm {name}` first"
                    ),
                ));
            }
            true
        } else if should_refuse_unreachable_clone(ex_dir, existing_info, o.replace) {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "cloned box {name} still holds workspace files at {}; inspect/export it, pass --replace to discard it, or run `kiri box rm {name}`",
                    ex_dir.join("workspace").display()
                ),
            ));
        } else {
            // Only replace non-clone dead boxes automatically, or when the user
            // explicitly passed `--replace`.
            if existing_info.cloned_from.is_empty() || o.replace {
                c.replace = true;
            }
            false
        }
    } else {
        false
    };
    if !joined {
        #[cfg(target_os = "linux")]
        let use_kvm = crate::guest::linux_box_preflight()?;
        let env_var = key_env_var(a)?;
        let secret = key(a, env_var)?;
        if o.update || store::load(&snapshot_name(a)).is_err() {
            install(a)?;
        }
        let n = c.info.allow_hosts.len();
        c.secrets.push(secret);
        // On Linux/WSL process mode and root KVM, host uid:gid is preserved.
        // Chown the box-private settings volume and `--clone` workspace to the
        // `node` user inside the box (uid/gid 1000) BEFORE booting so `claude`
        // and `codex` can read/write them while keeping mode 0700. Unprivileged
        // KVM maps ownership in virtiofs (like macOS) and skips host chown.
        #[cfg(target_os = "linux")]
        if !use_kvm || unsafe { libc::geteuid() == 0 } {
            const NODE_UID: u32 = 1000;
            const NODE_GID: u32 = 1000;
            store::chown_tree_nofollow(&vol_path, NODE_UID, NODE_GID)?;
            if use_clone {
                c.clone_owner = Some((NODE_UID, NODE_GID));
            }
        }
        create(c)?;
        let folder = if o.no_folder {
            "no folder from this host".to_owned()
        } else if use_clone {
            format!("{} (isolated clone; .git/hooks stripped, edits preserved on exit if changed)", cwd.display())
        } else {
            format!("{} ({})", cwd.display(), if o.read_only { "read only" } else { "live read-write (--live)" })
        };
        eprintln!("{} in box {name}\n  sees     {folder}\n  reaches  {} and {} more hosts (kiri box inspect {name})\n  key      ${env_var} stays on this host", a.title, a.key_hosts.join(", "), n - a.key_hosts.len());
    } else {
        eprintln!("Joining {} in box {name}", a.title);
    }

    if !a.prepare.is_empty() {
        let code = exec_box(&name, &Exec { argv: a.prepare.iter().map(|s| (*s).to_owned()).chain([mode.to_owned(), work.clone()]).collect(), ..Default::default() })?;
        if code != 0 {
            eprintln!("kiri: could not prepare {}'s settings; it may ask a few first-run questions", a.title);
        }
    }
    let mut argv = vec![a.bin.to_owned()];
    if !o.ask {
        argv.extend(a.free.iter().map(|s| (*s).to_owned()));
    }
    argv.extend(o.rest.iter().cloned());
    // SAFETY: isatty only inspects the descriptors.
    let (tty_in, tty_out) = unsafe { (libc::isatty(0) == 1, libc::isatty(1) == 1) };
    let code = exec_box(&name, &Exec { argv, stdin: true, tty: tty_in && tty_out, ..Default::default() });

    let active_others: Option<u64> = find(&name)
        .ok()
        .and_then(|(dir, _)| wire::connect(&dir).ok())
        .and_then(|s| call_on(s, &wire::Request { op: "status".into(), ..Default::default() }).ok())
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|v| v["running_commands"].as_u64());

    if let Ok((dir, _)) = find(&name) {
        let no = refused(&dir, a.chatter);
        if !no.is_empty() {
            let list: Vec<String> = no.iter().take(8).map(|(h, n)| if *n > 1 { format!("{h} ({n} times)") } else { h.clone() }).collect();
            eprintln!("\nkiri: {} tried to reach hosts that are not on its list: {}", a.title, list.join(", "));
            eprintln!("      To allow one next time: kiri box {} --allow-host {}", a.name, no[0].0);
        }
    }
    if !joined && !o.keep {
        if active_others.is_none() {
            eprintln!("kiri: could not confirm whether other commands are still running in box {name}; leaving it intact (kiri box rm {name} removes it)");
        } else if active_others.unwrap_or(0) > 0 {
            eprintln!("kiri: leaving box {name} running because {} other command(s) are still active", active_others.unwrap_or(0));
        } else if use_clone
            && let Ok((dir, _)) = find(&name)
            && workspace_has_changes(&cwd, &dir.join("workspace"))
        {
            // Never silently discard edits made inside a cloned workspace: stop
            // the box (`stopped = true`, safe from orphan reaping) and point
            // the user at their cloned workspace.
            let ws_path = dir.join("workspace");
            match stop_box(&name) {
                Ok(()) => {
                    eprintln!(
                        "\nkiri: {} modified files in the isolated clone; box {name} was stopped (not deleted) to preserve your work.\n      workspace: {}\n      remove when done: kiri box rm {name}",
                        a.title,
                        ws_path.display()
                    );
                }
                Err(e) => {
                    eprintln!("kiri: could not stop modified cloned box {name} ({e}); leaving it intact at {}", ws_path.display());
                }
            }
        } else if let Err(e) = remove_quiet(&name) {
            eprintln!("kiri: failed to remove box {name}: {e}");
        }
    } else if o.keep {
        eprintln!("kiri: box {name} is still running (kiri box rm {name} removes it)");
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn kiri_options_come_first_and_the_rest_is_the_agents() {
        let o = parse(&args("--ask --allow-host example.com --memory 8192 -p fix --keep")).unwrap();
        assert!(o.ask && !o.keep);
        assert_eq!(o.create, args("--allow-host example.com --memory 8192"));
        assert_eq!(o.rest, args("-p fix --keep"));
    }

    #[test]
    fn two_dashes_end_kiris_options() {
        let o = parse(&args("--keep -- --ask")).unwrap();
        assert!(o.keep && !o.ask);
        assert_eq!(o.rest, args("--ask"));
    }

    #[test]
    fn an_option_without_its_value_is_refused() {
        assert!(parse(&args("--allow-host")).is_err());
        assert!(parse(&args("--name")).is_err());
    }

    #[test]
    fn folder_names_become_box_names() {
        assert_eq!(slug(Path::new("/Users/me/My App (2)")), "my-app-2");
        assert_eq!(slug(Path::new("/Users/me/shop")), "shop");
        assert_eq!(slug(Path::new("/Users/me/日本")), "folder");
        assert_eq!(slug(Path::new("/Users/me/.dotfiles")), "dotfiles");
    }

    #[test]
    fn every_agent_has_a_key_and_hosts_that_are_valid_patterns() {
        for a in AGENTS {
            assert!(!a.keys.is_empty() && !a.key_hosts.is_empty(), "{}", a.name);
            assert!(a.key_hosts.iter().chain(DEV_HOSTS).chain(SETUP_HOSTS).all(|h| net::valid_pattern(h)));
            assert!(store::valid_name(&snapshot_name(a)));
        }
    }

    #[test]
    fn refused_hosts_are_counted_from_the_history() {
        let dir = std::env::temp_dir().join(format!("kiri-agent-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("history.jsonl"),
            "{\"allowed\":true,\"net\":\"api.anthropic.com:443\"}\n{\"allowed\":false,\"net\":\"example.com:443\"}\n{\"cmd\":\"ls\"}\n{\"allowed\":false,\"net\":\"example.com:443\"}\n{\"allowed\":false,\"net\":\"db.internal:5432\"}\n{\"allowed\":false,\"net\":\"http-intake.logs.us5.datadoghq.com:443\"}\n",
        )
        .unwrap();
        assert_eq!(refused(&dir, &["datadoghq.com"]), vec![("example.com".to_owned(), 2), ("db.internal:5432".to_owned(), 1)]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejoin_rejects_network_mount_and_resource_mismatches() {
        let mut base = wire::BoxInfo {
            cpus: 4,
            memory_mib: 4096,
            pids_max: 512,
            nofile: 4096,
            workdir: "/work/app".into(),
            allow_hosts: vec!["api.anthropic.com".into(), "github.com".into()],
            deny_hosts: vec![],
            mounts: vec![Mount { host: "/tmp/ws".into(), path: "/work/app".into(), rw: true }],
            ..Default::default()
        };
        base.labels.insert("agent".into(), "claude".into());
        base.labels.insert("folder_mode".into(), "clone".into());
        base.labels.insert("source_dir".into(), "/src/app".into());
        base.labels.insert("only_model".into(), "0".into());

        // Same config with clone host placeholder matches.
        let mut same = base.clone();
        same.mounts[0].host.clear();
        let exact_vm = crate::guest::BoxIsolationWant::Exact("microvm");
        assert!(rejoin_matches(&base, "microvm", &same, exact_vm));
        // Strict microvm request refuses rejoining a linux-namespace box, while AutoPrefer accepts it.
        assert!(!rejoin_matches(&base, "linux-namespace", &same, exact_vm));
        assert!(rejoin_matches(
            &base,
            "linux-namespace",
            &same,
            crate::guest::BoxIsolationWant::AutoPrefer("microvm"),
        ));

        // Adding --deny-host refuses rejoin.
        let mut with_deny = same.clone();
        with_deny.deny_hosts.push("github.com".into());
        assert!(!rejoin_matches(&base, "microvm", &with_deny, exact_vm));

        // Different --allow-host refuses rejoin.
        let mut diff_allow = same.clone();
        diff_allow.allow_hosts.push("pypi.org".into());
        assert!(!rejoin_matches(&base, "microvm", &diff_allow, exact_vm));

        // Different extra mount refuses rejoin even with same mount count.
        let mut m1 = base.clone();
        m1.mounts.push(Mount { host: "/a".into(), path: "/data".into(), rw: false });
        let mut m2 = same.clone();
        m2.mounts.push(Mount { host: "/b".into(), path: "/data".into(), rw: false });
        assert!(!rejoin_matches(&m1, "microvm", &m2, exact_vm));

        // Different rw flag on extra mount refuses rejoin.
        let mut m3 = m1.clone();
        m3.mounts[1].rw = true;
        assert!(!rejoin_matches(&m1, "microvm", &m3, exact_vm));

        // Different CPU, tmpfs, idle_timeout, or max_duration refuses rejoin.
        let mut diff_cpu = same.clone();
        diff_cpu.cpus = 2;
        assert!(!rejoin_matches(&base, "microvm", &diff_cpu, exact_vm));

        let mut diff_tmpfs = same.clone();
        diff_tmpfs.tmpfs_mib = 128;
        assert!(!rejoin_matches(&base, "microvm", &diff_tmpfs, exact_vm));

        let mut diff_idle = same.clone();
        diff_idle.idle_timeout = 60;
        assert!(!rejoin_matches(&base, "microvm", &diff_idle, exact_vm));

        let mut diff_max = same.clone();
        diff_max.max_duration = 300;
        assert!(!rejoin_matches(&base, "microvm", &diff_max, exact_vm));
    }

    #[test]
    fn unreaped_crashed_clone_is_refused_without_explicit_replace() {
        let root = std::env::temp_dir().join(format!("kiri-agent-crash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("workspace")).unwrap();
        let crashed_info = wire::BoxInfo {
            name: "claude-app-123456".into(),
            cloned_from: "/Users/me/app".into(),
            stopped: false, // unreaped state right after crash/reboot!
            ..Default::default()
        };
        assert!(should_refuse_unreachable_clone(&root, &crashed_info, false));
        assert!(!should_refuse_unreachable_clone(&root, &crashed_info, true));

        let non_clone = wire::BoxInfo {
            name: "claude-live-123456".into(),
            cloned_from: String::new(),
            stopped: false,
            ..Default::default()
        };
        assert!(!should_refuse_unreachable_clone(&root, &non_clone, false));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn workspace_change_detector_ignores_git_hooks_and_source_symlinks() {
        let root = std::env::temp_dir().join(format!("kiri-ws-diff-{}", std::process::id()));
        let orig = root.join("orig");
        let clone_ws = root.join("clone");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(orig.join(".git/hooks")).unwrap();
        std::fs::create_dir_all(clone_ws.join(".git")).unwrap();
        std::fs::write(orig.join("a.txt"), "hello").unwrap();
        std::fs::write(orig.join(".git/hooks/pre-commit"), "echo hook").unwrap();
        std::os::unix::fs::symlink("a.txt", orig.join("orig-link")).unwrap();
        std::fs::write(clone_ws.join("a.txt"), "hello").unwrap();

        // Identical except stripped .git/hooks and omitted source symlink -> unchanged.
        assert!(!workspace_has_changes(&orig, &clone_ws));

        // Modifying a file -> changed.
        std::fs::write(clone_ws.join("a.txt"), "modified").unwrap();
        assert!(workspace_has_changes(&orig, &clone_ws));

        // Restoring original content -> unchanged; adding a new file -> changed.
        std::fs::write(clone_ws.join("a.txt"), "hello").unwrap();
        assert!(!workspace_has_changes(&orig, &clone_ws));
        std::fs::write(clone_ws.join("new.txt"), "agent patch").unwrap();
        assert!(workspace_has_changes(&orig, &clone_ws));

        let _ = std::fs::remove_dir_all(&root);
    }
}
