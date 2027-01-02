//! `kiri box`: agent sandboxes (Kiri Sandbox).
//!
//! Each box is its own small Linux VM with no network card, run by its own
//! `kiri box serve` process (serve.rs), apart from the engine. The VM gets
//! only the agent's vsock port: none of the engine's host listeners (port
//! relays, DNS, the Mac's files, Rosetta) exist for it, and the agent's
//! seccomp filter refuses vsock sockets to everything in the box, so code in
//! a box can reach nothing on the Mac.
//!
//! A box runs one long-lived container from an image; `exec` starts more
//! processes in it. Everything a box holds lives in the VM's memory and goes
//! away with `rm`. A pool (pool.rs) keeps boxes booted and waiting.
//!
//! On disk, `~/.kiri/sandboxes/<id>/`: `box.json`, `pid`, `sock` (the
//! control socket, owner-only), `log`, `history.jsonl` (every command and
//! how it ended) and `jobs/<job>.log` (background commands' output).

mod agent;
mod erofs;
mod net;
mod pool;
mod serve;
mod store;
mod wire;

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use pool::PoolConf;
use wire::{BoxInfo, Mount, root, DEFAULT_CPUS, DEFAULT_IMAGE, DEFAULT_MEMORY_MIB, Request, connect, key_value, now_secs, parse_duration, parse_signal, read_frame, send_request, write_frame};

const USAGE: &str = "usage: kbx COMMAND  (or: kiri box COMMAND)

Agents
  claude [OPTIONS] [ARGS...]   Claude Code in a box, in the folder you are in
  codex [OPTIONS] [ARGS...]    Codex CLI, the same way
                               (kbx claude --help for the options)

Boxes
  create [OPTIONS]             start a box; prints its name
  run [OPTIONS] [-it] [--keep] CMD...
                               create a box, run one command in it, remove it
  ls [--label K=V] [--json] [-q]
  inspect BOX                  settings and state, as JSON
  rm BOX...                    stop and delete
  stop BOX | start BOX | restart BOX
                               power off keeping its files, boot it again
  fork BOX NEW                 a new box with a copy of BOX's files
  pause BOX | resume BOX       freeze every process in the box, or thaw them
  wait BOX                     return when the box is gone
  ping BOX | touch BOX         check it answers | count as activity
  pool [--size N] [--image I] [--cpus N] [--memory MIB]
                               boxes kept booted and waiting (1 by default)

Commands in a box
  exec [-i] [-t] [-d] [-e K=V] [-w DIR] [-u USER] [--timeout DUR] BOX CMD...
                               -d runs it as a job in the background
  shell BOX                    an interactive shell
  jobs BOX                     background jobs and how they ended
  kill [-s SIGNAL] BOX JOB
  logs BOX [JOB]               every command run and its exit code, or a job's output

Files and state
  cp SRC DST                   copy files in or out; one side is BOX:PATH, - is a tar stream
  export BOX PATH DEST [--policy-check] [--keep-running]
                               freeze guest first, confined extract (no symlinks/traversal), optional diff/secret policy check
  policy ls | allow | deny | offline | check BOX ...
                               inspect or tighten L7 egress policy live (deny/offline revoke open streams)
  reap                         wipe crashed/orphaned sandbox state and lingering secret files
  stats BOX | top BOX          resource use | processes
  snapshot create BOX NAME | ls | rm NAME | export NAME FILE | import FILE [NAME]
                               a box's files saved; create --from NAME starts from one
  port BOX HOST_PORT:BOX_PORT  reach a port in the box from this host
  volume ls | create NAME | rm NAME
                               folders on this host that boxes keep between them

Create and run options
  --name NAME  --image IMAGE (alpine)  --cpus N (2)  --memory MIB (1024)
  --pids-limit N (256)  --nofile N (1024)  --read-only-rootfs  --tmpfs-mib N (256)
  -e, --env K=V  -w, --workdir DIR  -u, --user USER  --hostname NAME
  --label K=V  --idle-timeout DUR  --max-duration DUR (90s, 5m, 2h)
  --copy HOST:BOX_PATH  --script CMD (run with sh -c once it is up)  --replace
  --mount HOST:BOX_PATH[:rw] (read-only unless :rw)  --volume NAME:BOX_PATH
  --clone HOST_PATH:BOX_PATH (isolated scratch copy; strips .git/hooks; never mutates host)
  --from SNAPSHOT
  --allow-host RULE (host, *.host, HOST:PORT, or 'POST api.example.com/v1/*'; none by default)
  --deny-host RULE (explicit deny; always wins over allow; '*' = air-gapped)
  --strict-l7 (terminate TLS on all allowlisted HTTPS hosts; no opaque CONNECT passthrough)
  --secret NAME=HOST_ENV@host1,host2[;header=H][;methods=M][;paths=P]
      (the box sees a placeholder in $NAME; injected only into approved headers on outbound leg)
  -p, --publish HOST_PORT:BOX_PORT (127.0.0.1 on this host)

A box is a small isolated sandbox of its own with no network card, for running
an AI agent's code away from your host. BOX is a box's name or id (or the start
of its id). The image needs /bin/sh.";

pub fn run(args: &[String]) -> io::Result<()> {
    let rest = args.get(1..).unwrap_or_default();
    let one = |what: &str| -> io::Result<&String> {
        match rest {
            [b] => Ok(b),
            _ => Err(usage(&format!("{what} takes one box"))),
        }
    };
    match args.first().map(String::as_str) {
        Some(a) if agent::by_name(a).is_some() => agent::run(agent::by_name(a).expect("checked"), rest).map(|code| std::process::exit(code)),
        Some("create") => create_cmd(rest),
        Some("run") => run_cmd(rest).map(|code| std::process::exit(code)),
        Some("ls" | "list") => list(rest),
        Some("inspect") => inspect(one("inspect")?),
        Some("exec") => exec_cmd(rest).map(|code| std::process::exit(code)),
        Some("shell") => exec_box(one("shell")?, &Exec { argv: vec!["sh".into()], stdin: true, tty: true, ..Default::default() }).map(|code| std::process::exit(code)),
        Some("cp") => copy_cmd(rest),
        Some("export") => export_cmd(rest),
        Some("policy") => policy_cmd(rest),
        Some("reap") => {
            let n = pool::reap_orphans()?;
            println!("reaped {n} orphaned sandbox(es)");
            Ok(())
        }
        Some("logs") => logs(rest),
        Some("jobs") => jobs(rest),
        Some("kill") => kill(rest),
        Some("stats") => print_call(one("stats")?, "stats", true),
        Some("top") => print_call(one("top")?, "top", false),
        Some("pause") => simple(one("pause")?, "pause"),
        Some("resume") => simple(one("resume")?, "resume"),
        Some("touch") => simple(one("touch")?, "touch"),
        Some("ping") => ping(one("ping")?),
        Some("wait") => wait(one("wait")?),
        Some("rm" | "remove") if !rest.is_empty() => rest.iter().try_for_each(|b| remove(b)),
        Some("pool") => pool_cmd(rest),
        Some("stop") => stop_box(one("stop")?),
        Some("start") => start_box(one("start")?),
        Some("restart") => stop_box(one("restart")?).and_then(|()| start_box(&rest[0])),
        Some("fork") => match rest {
            [b, new] => fork(b, new),
            _ => Err(usage("fork takes a box and a new name")),
        },
        Some("snapshot" | "snap") => snapshot_cmd(rest),
        Some("volume" | "vol") => volume_cmd(rest),
        Some("port") => match rest {
            [b, spec] => {
                net::parse_port(spec)?;
                let (_, _, s) = open(b)?;
                call_on(s, &Request { op: "publish".into(), path: spec.clone(), ..Default::default() }).map(|_| println!("127.0.0.1:{}", spec.split(':').next().unwrap_or_default()))
            }
            _ => Err(usage("port takes a box and HOST_PORT:BOX_PORT")),
        },
        Some("serve") if rest.len() == 1 => serve::serve(&rest[0]),
        Some("-h" | "--help" | "help") => {
            println!("{USAGE}");
            Ok(())
        }
        _ => Err(usage("")),
    }
}

fn usage(m: &str) -> io::Error {
    let sep = if m.is_empty() { "" } else { "\n\n" };
    io::Error::new(io::ErrorKind::InvalidInput, format!("{m}{sep}{USAGE}"))
}

/// Boxes that belong to someone: not the ones waiting in the pool.
fn boxes() -> io::Result<Vec<(PathBuf, BoxInfo)>> {
    Ok(pool::all_boxes()?.into_iter().filter(|(_, i)| !i.pooled).collect())
}

/// A box by exact name, exact id, or a unique id prefix.
fn find(key: &str) -> io::Result<(PathBuf, BoxInfo)> {
    let boxes = boxes()?;
    if let Some(b) = boxes.iter().find(|(_, i)| i.name == key || i.id == key) {
        return Ok(b.clone());
    }
    let mut hits = boxes.into_iter().filter(|(_, i)| id_prefix_matches(&i.id, key));
    match (hits.next(), hits.next()) {
        (Some(b), None) => Ok(b),
        (Some(_), Some(_)) => Err(io::Error::new(io::ErrorKind::InvalidInput, format!("more than one box starts with {key}; give more of the id"))),
        _ => Err(io::Error::new(io::ErrorKind::NotFound, format!("no box {key}"))),
    }
}

/// Whether `key` abbreviates `id`. An empty key names nothing: `rm "$UNSET"`
/// must not pick the only box there is.
fn id_prefix_matches(id: &str, key: &str) -> bool {
    !key.is_empty() && id.starts_with(key)
}

/// The box's control socket, or a plain error if it isn't running.
fn open(key: &str) -> io::Result<(PathBuf, BoxInfo, UnixStream)> {
    let (dir, info) = find(key)?;
    let s = connect(&dir).map_err(|_| {
        if info.stopped {
            io::Error::other(format!("{} is stopped; kiri box start {} boots it again", info.name, info.name))
        } else {
            io::Error::other(format!("{} is not running; kiri box start {} boots it from its last stop, kiri box rm removes it", info.name, info.name))
        }
    })?;
    Ok((dir, info, s))
}

/// Sends a request and collects its output until the box says it is done.
fn call_on(mut s: UnixStream, req: &Request) -> io::Result<Vec<u8>> {
    send_request(&mut s, req)?;
    let mut out = Vec::new();
    loop {
        let (kind, data) = read_frame(&mut s).map_err(|_| io::Error::other("the box stopped"))?;
        match kind {
            b'o' => out.extend_from_slice(&data),
            b'x' => return Ok(out),
            b'!' => return Err(io::Error::other(String::from_utf8_lossy(&data).into_owned())),
            _ => {}
        }
    }
}

fn call(key: &str, op: &str) -> io::Result<Vec<u8>> {
    let (_, _, s) = open(key)?;
    call_on(s, &Request { op: op.into(), ..Default::default() })
}

fn simple(key: &str, op: &str) -> io::Result<()> {
    call(key, op).map(|_| ())
}

fn print_call(key: &str, op: &str, json: bool) -> io::Result<()> {
    let out = call(key, op)?;
    if json {
        let v: serde_json::Value = serde_json::from_slice(&out).map_err(io::Error::other)?;
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
    } else {
        io::stdout().write_all(&out)?;
    }
    Ok(())
}

// --- create / run -------------------------------------------------------------------

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_numeric_uid_gid(user: &str) -> Option<(u32, u32)> {
    let user = user.trim();
    if user.is_empty() {
        return None;
    }
    let (u, g) = match user.split_once(':') {
        Some((u, g)) => (u.parse::<u32>().ok()?, g.parse::<u32>().ok()?),
        None => {
            let u = user.parse::<u32>().ok()?;
            (u, u)
        }
    };
    (u != 0 || g != 0).then_some((u, g))
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn resolve_linux_clone_owner(user: &str) -> io::Result<Option<(u32, u32)>> {
    let u = user.trim();
    if u.is_empty() || matches!(u, "root" | "0" | "0:0" | "root:root" | "root:0" | "0:root") {
        return Ok(None);
    }
    if let Some(ug) = parse_numeric_uid_gid(u) {
        return Ok(Some(ug));
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!(
            "on Linux, --clone with named non-root user {u:?} requires a numeric UID:GID (for example -u 1000:1000)"
        ),
    ))
}

/// What `create` and `run` take besides the command.
#[derive(Default)]
struct CreateOpts {
    info: BoxInfo,
    name: Option<String>,
    copies: Vec<(String, String)>,
    scripts: Vec<String>,
    replace: bool,
    from: Option<String>,
    image_given: bool,
    secrets: Vec<net::Secret>,
    clone_spec: Option<(PathBuf, String)>,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    clone_owner: Option<(u32, u32)>,
}

/// Refuses host paths that must never be mounted, cloned, or copied into a
/// sandbox: `/`, `$HOME` and its ancestors (`/Users`, `/home`, ...), Kiri's
/// own state directory (`~/.kiri`) and anything inside or containing it (which
/// would expose `secrets.json` / `box.json` or cause `--clone` self-recursion),
/// plus on Linux/WSL bare `/mnt`, `/mnt/<drive>`, `/mnt/<drive>/Users`, and
/// `/mnt/<drive>/Users/<user>`.
pub(super) fn is_forbidden_host_root(p: &Path) -> bool {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let state_dir = wire::root().ok().and_then(|r| r.parent().map(Path::to_path_buf));
    is_forbidden_host_path(p, home.as_deref(), state_dir.as_deref())
}

fn is_forbidden_host_path(p: &Path, home: Option<&Path>, state_dir: Option<&Path>) -> bool {
    if p == Path::new("/") {
        return true;
    }
    #[cfg(target_os = "linux")]
    {
        if is_wsl_forbidden_root(p) {
            return true;
        }
    }
    if let Some(h) = home {
        let h_canon = std::fs::canonicalize(h).ok();
        for cand in std::iter::once(h).chain(h_canon.as_deref()) {
            // Refuse `$HOME` itself and any ancestor of `$HOME` (e.g. `/Users`, `/home`).
            if p == cand || cand.starts_with(p) {
                return true;
            }
        }
    }
    if let Some(s) = state_dir {
        let s_canon = std::fs::canonicalize(s).ok();
        for cand in std::iter::once(s).chain(s_canon.as_deref()) {
            // Refuse Kiri's state dir, anything inside it (e.g. secrets.json / box.json),
            // and any ancestor containing it (which would expose state or recurse in --clone).
            if p == cand || p.starts_with(cand) || cand.starts_with(p) {
                return true;
            }
        }
    }
    false
}

#[cfg(any(target_os = "linux", test))]
fn is_wsl_forbidden_root(p: &Path) -> bool {
    let comps: Vec<_> = p.components().collect();
    if comps.first() != Some(&std::path::Component::RootDir) {
        return false;
    }
    let seg = |i: usize| -> Option<&str> {
        match comps.get(i)? {
            std::path::Component::Normal(s) => s.to_str(),
            _ => None,
        }
    };
    if seg(1) != Some("mnt") {
        return false;
    }
    match comps.len() {
        // `/mnt`
        2 => true,
        // `/mnt/<drive>`
        3 => seg(2).is_some_and(|d| d.len() == 1 && d.as_bytes()[0].is_ascii_alphabetic()),
        // `/mnt/<drive>/Users`
        4 => {
            seg(2).is_some_and(|d| d.len() == 1 && d.as_bytes()[0].is_ascii_alphabetic())
                && seg(3).is_some_and(|u| u.eq_ignore_ascii_case("users"))
        }
        // `/mnt/<drive>/Users/<user>`
        5 => {
            seg(2).is_some_and(|d| d.len() == 1 && d.as_bytes()[0].is_ascii_alphabetic())
                && seg(3).is_some_and(|u| u.eq_ignore_ascii_case("users"))
                && seg(4).is_some_and(|u| !u.is_empty())
        }
        _ => false,
    }
}

/// Parses one create option at `it`'s position. Ok(false): not a create option.
/// Accepts both `--flag VALUE` and `--flag=VALUE` for value-taking options.
fn create_opt<'a>(a: &str, it: &mut impl Iterator<Item = &'a String>, o: &mut CreateOpts) -> io::Result<bool> {
    let (flag, inline_val) = match a.split_once('=') {
        Some((f, v))
            if f.starts_with("--")
                && !matches!(f, "--read-only-rootfs" | "--strict-l7" | "--replace") =>
        {
            (f, Some(v))
        }
        _ => (a, None),
    };
    let mut value = || -> io::Result<String> {
        if let Some(v) = inline_val {
            Ok(v.to_owned())
        } else {
            it.next().cloned().ok_or_else(|| usage(&format!("{flag} needs a value")))
        }
    };
    match flag {
        "--name" => o.name = Some(value()?),
        "--image" => {
            o.info.image = value()?;
            o.image_given = true;
        }
        "--from" => o.from = Some(value()?),
        "--mount" => {
            let v = value()?;
            let (spec, rw) = match v.rsplit_once(':') {
                Some((rest, "rw")) => (rest.to_owned(), true),
                Some((rest, "ro")) => (rest.to_owned(), false),
                _ => (v.clone(), false),
            };
            let (h, b) = spec.rsplit_once(':').filter(|(h, b)| !h.is_empty() && b.starts_with('/')).ok_or_else(|| usage("--mount takes HOST_PATH:/BOX_PATH[:rw]"))?;
            let host = std::fs::canonicalize(h).map_err(|_| io::Error::new(io::ErrorKind::NotFound, format!("--mount: no {h} on this host")))?;
            if is_forbidden_host_root(&host) || !host.is_dir() {
                return Err(usage("--mount takes a folder, and not / or a host drive/profile root"));
            }
            o.info.mounts.push(Mount { host: host.to_string_lossy().into_owned(), path: b.to_owned(), rw });
        }
        "--volume" => {
            let v = value()?;
            let (n, b) = v.split_once(':').filter(|(n, b)| !n.is_empty() && b.starts_with('/')).ok_or_else(|| usage("--volume takes NAME:/BOX_PATH"))?;
            let dir = store::volume(n)?;
            o.info.mounts.push(Mount { host: dir.to_string_lossy().into_owned(), path: b.to_owned(), rw: true });
        }
        "--cpus" => o.info.cpus = value()?.parse().map_err(|_| usage("--cpus takes a number"))?,
        "--memory" => o.info.memory_mib = value()?.parse().map_err(|_| usage("--memory takes MiB"))?,
        "--pids-limit" => {
            let n: u32 = value()?.parse().map_err(|_| usage("--pids-limit takes a positive number"))?;
            if !(16..=65536).contains(&n) {
                return Err(usage("--pids-limit is 16 to 65536"));
            }
            o.info.pids_max = n;
        }
        "--nofile" => {
            let n: u64 = value()?.parse().map_err(|_| usage("--nofile takes a positive number"))?;
            if !(64..=1_048_576).contains(&n) {
                return Err(usage("--nofile is 64 to 1048576"));
            }
            o.info.nofile = n;
        }
        "--tmpfs-mib" => {
            let n: u64 = value()?.parse().map_err(|_| usage("--tmpfs-mib takes MiB"))?;
            if !(16..=16384).contains(&n) {
                return Err(usage("--tmpfs-mib is 16 to 16384 MiB"));
            }
            o.info.tmpfs_mib = n;
        }
        "--read-only-rootfs" => o.info.read_only_rootfs = true,
        "--strict-l7" => o.info.strict_l7 = true,
        "--clone" => {
            let v = value()?;
            let (h, b) = v
                .rsplit_once(':')
                .filter(|(h, b)| !h.is_empty() && b.starts_with('/'))
                .ok_or_else(|| usage("--clone takes HOST_PATH:/BOX_PATH"))?;
            let host = std::fs::canonicalize(h)
                .map_err(|_| io::Error::new(io::ErrorKind::NotFound, format!("--clone: no {h} on this host")))?;
            if is_forbidden_host_root(&host) || !host.is_dir() {
                return Err(usage("--clone takes a folder, and not / or a host drive/profile root"));
            }
            o.clone_spec = Some((host, b.to_owned()));
        }
        "-e" | "--env" => {
            let v = value()?;
            key_value(&v).ok_or_else(|| usage("--env takes KEY=VALUE"))?;
            o.info.env.push(v);
        }
        "-w" | "--workdir" => o.info.workdir = value()?,
        "-u" | "--user" => o.info.user = value()?,
        "--hostname" => o.info.hostname = value()?,
        "--label" => {
            let v = value()?;
            let (k, val) = key_value(&v).ok_or_else(|| usage("--label takes KEY=VALUE"))?;
            o.info.labels.insert(k.to_owned(), val.to_owned());
        }
        "--idle-timeout" => o.info.idle_timeout = parse_duration(&value()?).ok_or_else(|| usage("--idle-timeout takes a duration such as 90s, 5m, 2h"))?,
        "--max-duration" => o.info.max_duration = parse_duration(&value()?).ok_or_else(|| usage("--max-duration takes a duration such as 90s, 5m, 2h"))?,
        "--copy" => {
            let v = value()?;
            let (h, b) = v.rsplit_once(':').filter(|(h, b)| !h.is_empty() && !b.is_empty()).ok_or_else(|| usage("--copy takes HOST_PATH:BOX_PATH"))?;
            o.copies.push((h.to_owned(), b.to_owned()));
        }
        "--script" => o.scripts.push(value()?),
        "--allow-host" => {
            let v = value()?;
            if !net::valid_pattern(&v) {
                return Err(usage("--allow-host takes example.com, *.example.com, HOST:PORT, or 'METHOD host/path*'"));
            }
            o.info.allow_hosts.push(v);
        }
        "--deny-host" => {
            let v = value()?;
            if !net::valid_deny_pattern(&v) {
                return Err(usage("--deny-host takes *, example.com, *.example.com, HOST:PORT, or 'METHOD host/path*'"));
            }
            o.info.deny_hosts.push(v);
        }
        "--secret" => o.secrets.push(net::parse_secret(&value()?)?),
        "-p" | "--publish" => {
            let v = value()?;
            net::parse_port(&v)?;
            o.info.ports.push(v);
        }
        "--replace" => o.replace = true,
        _ => return Ok(false),
    }
    Ok(true)
}

fn new_opts() -> CreateOpts {
    CreateOpts { info: BoxInfo { image: DEFAULT_IMAGE.into(), cpus: DEFAULT_CPUS, memory_mib: DEFAULT_MEMORY_MIB, ..Default::default() }, ..Default::default() }
}

fn create_cmd(args: &[String]) -> io::Result<()> {
    let mut o = new_opts();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if !create_opt(a, &mut it, &mut o)? {
            return Err(usage(&format!("unknown option {a}")));
        }
    }
    let t0 = Instant::now();
    let (info, pooled) = create(o)?;
    let how = if pooled { ", from the pool" } else { "" };
    eprintln!("{} is up in {:.1} ms{how} ({})", info.name, t0.elapsed().as_secs_f64() * 1e3, info.id);
    println!("{}", info.name);
    Ok(())
}

/// Makes a box (from the pool when one fits), copies files in and runs the
/// setup scripts. On a failed script the box is removed again.
fn create(mut o: CreateOpts) -> io::Result<(BoxInfo, bool)> {
    let _ = pool::reap_orphans();
    if let Some(from) = &o.from {
        let snap = store::load(from)?;
        if o.image_given && o.info.image != snap.image {
            return Err(usage(&format!("snapshot {from} is of {}; leave out --image", snap.image)));
        }
        o.info.image = snap.image;
        o.info.layers = snap.layers;
        o.info.env = snap.env.into_iter().chain(o.info.env).collect();
        if o.info.workdir.is_empty() {
            o.info.workdir = snap.workdir;
        }
        if o.info.user.is_empty() {
            o.info.user = snap.user;
        }
        for (k, v) in snap.labels {
            o.info.labels.entry(k).or_insert(v);
        }
    }
    let i = &o.info;
    if !(1..=16).contains(&i.cpus) || !(256..=65536).contains(&i.memory_mib) {
        return Err(usage("--cpus is 1 to 16, --memory 256 to 65536 MiB"));
    }
    let id = crate::run::new_id();
    let name = o.name.take().unwrap_or_else(|| format!("box-{}", &id[..6]));
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err(usage("a name is letters, digits, - and _"));
    }
    for (h, _) in &o.copies {
        let canon = std::fs::canonicalize(h)
            .map_err(|_| io::Error::new(io::ErrorKind::NotFound, format!("--copy: no {h} on this host")))?;
        if is_forbidden_host_root(&canon) {
            return Err(usage("--copy refuses / or a host drive/profile root"));
        }
    }
    // Validate backend selection upfront (e.g. invalid KIRI_BOX_BACKEND or
    // missing /dev/kvm / root on Linux) BEFORE `--replace` stops any existing box.
    #[cfg(target_os = "linux")]
    let use_kvm = crate::guest::linux_box_preflight()?;
    o.info.isolation = crate::guest::requested_box_isolation()?.to_owned();
    // On Linux, resolve effective `--clone` workspace ownership (including the
    // image's own default `USER` when `-u` is omitted) BEFORE `--replace` stops
    // any existing box so validation failures never destroy an existing box.
    // Unprivileged KVM maps guest ownership in virtiofs (like macOS) and cannot
    // chown host files, so skip host chown there; root KVM and process mode both
    // preserve real host uid:gid and chown the box-private clone.
    #[cfg(target_os = "linux")]
    let resolved_clone_owner: Option<(u32, u32)> =
        if o.clone_spec.is_some() && (!use_kvm || unsafe { libc::geteuid() == 0 }) {
            if let Some(owner) = o.clone_owner {
                Some(owner)
            } else {
                let effective_user = if !o.info.user.trim().is_empty() {
                    o.info.user.trim().to_owned()
                } else {
                    let (image, _pins) = store::resolve_image(&o.info.image)?;
                    image.config.user.trim().to_owned()
                };
                resolve_linux_clone_owner(&effective_user)?
            }
        } else {
            None
        };
    if let Some((dir, _)) = boxes()?.into_iter().find(|(_, i)| i.name == name) {
        if !o.replace {
            return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("a box named {name} exists (--replace replaces it)")));
        }
        stop(&dir)?;
    }
    o.info.id = id;
    o.info.name = name;
    o.info.created = now_secs();
    let box_dir = root()?.join(&o.info.id);

    // Guard cleans up any partially created `box_dir` (e.g., partial `--clone`
    // workspace or CA files) on ANY error before the box finishes starting.
    struct BoxDirGuard {
        dir: PathBuf,
        armed: bool,
    }
    impl Drop for BoxDirGuard {
        fn drop(&mut self) {
            if self.armed && self.dir.exists() && !pool::alive(&self.dir) {
                net::wipe_secrets_on_disk(&self.dir);
                let _ = std::fs::remove_dir_all(&self.dir);
            }
        }
    }
    let mut dir_guard = BoxDirGuard { dir: box_dir.clone(), armed: false };

    if let Some((src_dir, box_path)) = o.clone_spec.take() {
        dir_guard.armed = true;
        let ws = box_dir.join("workspace");
        store::clone_workspace(&src_dir, &ws)?;
        let ws = std::fs::canonicalize(&ws)?;
        #[cfg(target_os = "linux")]
        {
            // On Linux/WSL, bind mounts preserve host uid:gid (unlike macOS
            // virtiofs). Chown the box-private clone BEFORE booting so non-root
            // box users (e.g. `node` uid 1000 or `-u 1000:1000`) can read/write
            // their workspace with zero race window against a live guest.
            if let Some((uid, gid)) = resolved_clone_owner {
                store::chown_tree_nofollow(&ws, uid, gid)?;
            }
        }
        o.info.cloned_from = src_dir.to_string_lossy().into_owned();
        o.info.mounts.push(Mount {
            host: ws.to_string_lossy().into_owned(),
            path: box_path,
            rw: true,
        });
    }
    // Reject overlapping host mounts AFTER `--clone` appends its mount so all
    // VirtioFS shares remain strictly disjoint.
    for (i, a) in o.info.mounts.iter().enumerate() {
        let pa = std::fs::canonicalize(&a.host).unwrap_or_else(|_| PathBuf::from(&a.host));
        for b in &o.info.mounts[i + 1..] {
            let pb = std::fs::canonicalize(&b.host).unwrap_or_else(|_| PathBuf::from(&b.host));
            if pa.starts_with(&pb) || pb.starts_with(&pa) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("overlapping host mounts are forbidden: {} and {}", a.host, b.host),
                ));
            }
        }
    }
    for s in &o.secrets {
        let env = format!("{}={}", s.name, s.placeholder);
        if !o.info.env.contains(&env) {
            o.info.env.push(env);
        }
        if !o.info.secrets.iter().any(|r| r.name == s.name) {
            o.info.secrets.push(wire::SecretRule {
                name: s.name.clone(),
                hosts: s.hosts.clone(),
                header: s.header.clone(),
                methods: s.methods.clone(),
                paths: s.paths.clone(),
            });
        }
    }

    // For `--read-only-rootfs`, generate the per-box CA BEFORE booting so
    // `dir/ca/kiri-box.crt` is mounted read-only at `/run/kiri-box-ca` and
    // `serve.rs` rebuilds `/tmp/kiri-ca-bundle.crt` on every boot/restart.
    let ca_hosts = net::ca_hosts_for(&o.info, &o.secrets);
    let mut pregenerated_ca_pem: Option<String> = None;
    if o.info.read_only_rootfs && !ca_hosts.is_empty() {
        dir_guard.armed = true;
        std::fs::create_dir_all(&box_dir)?;
        pregenerated_ca_pem = Some(net::make_ca_for_hosts(&box_dir, &ca_hosts)?);
    }

    let conf = PoolConf::load();
    let durable_claim = !o.secrets.is_empty() || !ca_hosts.is_empty();
    let (info, pooled) = match pool::claim(&o.info, durable_claim)? {
        Some((_, info)) => {
            dir_guard.armed = false;
            (info, true)
        }
        None => {
            // Hand directory lifecycle to `start_cold`: if `start_cold` fails
            // after spawning and `sweep_box_cgroup` fails, `box_dir` (and its
            // `box.cgroup` record) must remain on disk rather than being wiped
            // by `BoxDirGuard`.
            dir_guard.armed = false;
            let info = start_cold(&o.info, true)?;
            (info, false)
        }
    };
    let _ = pool::refill(&conf, stop);

    let setup = || -> io::Result<()> {
        let dir = root()?.join(&info.id);
        if !o.secrets.is_empty() {
            net::save_secrets(&dir, &o.secrets)?;
        }
        if !ca_hosts.is_empty() {
            let pem = match pregenerated_ca_pem {
                Some(p) => p,
                None => net::make_ca_for_hosts(&dir, &ca_hosts)?,
            };
            if !info.read_only_rootfs {
                let script = format!(
                    "mkdir -p {d} /etc/ssl/certs && printf '%s' \"$1\" > {f} && cat {f} >> /etc/ssl/certs/ca-certificates.crt",
                    d = Path::new(net::CA_IN_BOX).parent().map(|p| p.display().to_string()).unwrap_or_default(),
                    f = net::CA_IN_BOX
                );
                let code = exec_box(
                    &info.name,
                    &Exec { argv: vec!["sh".into(), "-c".into(), script, "sh".into(), pem], user: "root".into(), ..Default::default() },
                )?;
                if code != 0 {
                    return Err(io::Error::other("could not add the box's certificate authority"));
                }
            }
        }
        // A box from the pool was started before it had ports.
        if pooled {
            for p in &info.ports {
                call_on(connect(&dir)?, &Request { op: "publish".into(), path: p.clone(), ..Default::default() })?;
            }
        }
        for (h, b) in &o.copies {
            copy_in(&info.name, Path::new(h), b)?;
        }
        for s in &o.scripts {
            let code = exec_box(&info.name, &Exec { argv: vec!["sh".into(), "-c".into(), s.clone()], ..Default::default() })?;
            if code != 0 {
                return Err(io::Error::other(format!("--script {s:?} exited {code}")));
            }
        }
        Ok(())
    };
    if let Err(e) = setup() {
        let _ = remove_quiet(&info.name);
        return Err(e);
    }
    Ok((info, pooled))
}

/// Boots a box and waits until it answers. `fresh`: a new box, whose
/// folder goes if it fails (a stopped one keeps its folder).
fn start_cold(want: &BoxInfo, fresh: bool) -> io::Result<BoxInfo> {
    let pre_dir = root()?.join(&want.id);
    let cleanup_pre_spawn = |dir: &Path| {
        if fresh && dir.exists() && !pool::alive(dir) && pool::sweep_box_cgroup(dir).is_ok() {
            net::wipe_secrets_on_disk(dir);
            let _ = std::fs::remove_dir_all(dir);
        }
    };
    // Pull or copy from the main store here, so progress and errors reach this terminal,
    // and pre-warm the read-only EROFS cache before `serve`'s 60 s startup deadline begins.
    let resolved = (|| -> io::Result<()> {
        let sandbox_store = store::open_image_store()?;
        let (image, _pins) = store::resolve_image_in_default(&sandbox_store, &want.image)?;
        erofs::prewarm_image_erofs(&sandbox_store, &image)
    })();
    if let Err(e) = resolved {
        cleanup_pre_spawn(&pre_dir);
        return Err(e);
    }
    let (dir, mut child) = match pool::start_box(want) {
        Ok(pair) => pair,
        Err(e) => {
            cleanup_pre_spawn(&pre_dir);
            return Err(e);
        }
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if connect(&dir).is_ok() {
            return Ok(want.clone());
        }
        if let Some(status) = child.try_wait()? {
            let log = std::fs::read_to_string(dir.join("log")).unwrap_or_default();
            if pool::alive(&dir) {
                // Another concurrent `start_cold` holds `serve.lock`; never sweep
                // its active cgroup or delete its directory.
                return Err(io::Error::other(format!(
                    "the box did not start ({status}; another instance is already starting):\n{}",
                    log.trim_end()
                )));
            }
            if let Err(sweep_err) = pool::sweep_box_cgroup(&dir) {
                return Err(io::Error::other(format!(
                    "the box did not start ({status}), and cleanup failed ({sweep_err}):\n{}",
                    log.trim_end()
                )));
            }
            if fresh {
                let _ = std::fs::remove_dir_all(&dir);
            }
            return Err(io::Error::other(format!("the box did not start ({status}):\n{}", log.trim_end())));
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            if !pool::alive(&dir) {
                if let Err(sweep_err) = pool::sweep_box_cgroup(&dir) {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        format!("the box did not start within 60 s (cleanup failed: {sweep_err})"),
                    ));
                }
                if fresh {
                    let _ = std::fs::remove_dir_all(&dir);
                }
            }
            return Err(io::Error::new(io::ErrorKind::TimedOut, "the box did not start within 60 s"));
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// `kiri box run`: a box for one command, removed afterwards (unless --keep).
fn run_cmd(args: &[String]) -> io::Result<i32> {
    let mut o = new_opts();
    let (mut keep, mut x) = (false, Exec::default());
    let mut it = args.iter();
    loop {
        let Some(a) = it.next() else { return Err(usage("run: no command given")) };
        match a.as_str() {
            "--keep" => keep = true,
            "--rm" => keep = false,
            "-i" => x.stdin = true,
            "-t" => x.tty = true,
            "-it" | "-ti" => (x.stdin, x.tty) = (true, true),
            "--timeout" => x.timeout_ms = 1000 * parse_duration(it.next().ok_or_else(|| usage("--timeout needs a duration"))?).ok_or_else(|| usage("--timeout takes a duration"))?,
            s if s.starts_with('-') => {
                if !create_opt(s, &mut it, &mut o)? {
                    return Err(usage(&format!("unknown option {s}")));
                }
            }
            _ => {
                x.argv = std::iter::once(a.clone()).chain(it.cloned()).collect();
                break;
            }
        }
    }
    let (info, _) = create(o)?;
    let code = exec_box(&info.name, &x);
    if !keep
        && let Err(e) = remove_quiet(&info.name)
    {
        eprintln!("kiri box: cleanup of {} failed: {e}", info.name);
    }
    code
}

// --- ls / inspect / rm / wait ------------------------------------------------------

fn list(args: &[String]) -> io::Result<()> {
    let _ = pool::reap_orphans();
    let (mut json, mut quiet, mut want) = (false, false, Vec::new());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--json" => json = true,
            "-q" | "--quiet" => quiet = true,
            "--label" => {
                let v = it.next().ok_or_else(|| usage("--label needs KEY=VALUE"))?;
                let (k, val) = key_value(v).ok_or_else(|| usage("--label takes KEY=VALUE"))?;
                want.push((k.to_owned(), val.to_owned()));
            }
            _ => return Err(usage(&format!("unknown option {a}"))),
        }
    }
    let boxes: Vec<_> = boxes()?.into_iter().filter(|(_, i)| want.iter().all(|(k, v)| i.labels.get(k) == Some(v))).collect();
    if json {
        let v: Vec<_> = boxes.iter().map(|(d, i)| serde_json::json!({"box": i, "running": connect(d).is_ok()})).collect();
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
        return Ok(());
    }
    if quiet {
        boxes.iter().for_each(|(_, i)| println!("{}", i.name));
        return Ok(());
    }
    println!("{:<14} {:<20} {:<16} {:<8} {:<12} LABELS", "ID", "NAME", "IMAGE", "STATUS", "CREATED");
    for (dir, i) in boxes {
        let status = if connect(&dir).is_ok() { "running" } else { "stopped" };
        let labels: Vec<_> = i.labels.iter().map(|(k, v)| format!("{k}={v}")).collect();
        println!("{:<14} {:<20} {:<16} {:<8} {:<12} {}", i.id, i.name, i.image, status, ago(now_secs().saturating_sub(i.created)), labels.join(","));
    }
    Ok(())
}

fn ago(s: u64) -> String {
    match s {
        0..60 => format!("{s} s ago"),
        60..3600 => format!("{} min ago", s / 60),
        3600..86400 => format!("{} h ago", s / 3600),
        _ => format!("{} days ago", s / 86400),
    }
}

fn inspect(key: &str) -> io::Result<()> {
    let (dir, info) = find(key)?;
    let state = connect(&dir)
        .and_then(|s| call_on(s, &Request { op: "status".into(), ..Default::default() }))
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok());
    let v = serde_json::json!({"box": info, "running": state.is_some(), "state": state, "dir": dir});
    println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
    Ok(())
}

fn remove(key: &str) -> io::Result<()> {
    let (dir, info) = find(key)?;
    stop(&dir)?;
    gc();
    println!("{}", info.name);
    Ok(())
}

/// Drops snapshot blobs nothing uses any more.
fn gc() {
    let boxes: Vec<BoxInfo> = pool::all_boxes().unwrap_or_default().into_iter().map(|(_, i)| i).collect();
    let _ = store::gc(&boxes);
}

/// Saves the box's changes since boot as a blob. Returns its digest.
fn commit(key: &str) -> io::Result<String> {
    let (_, info, s) = open(key)?;
    let tmp = store::blobs_dir()?.join(format!(".tmp-{}-{}", info.id, std::process::id()));
    let out = call_on(s, &Request { op: "commit".into(), path: tmp.to_string_lossy().into_owned(), ..Default::default() });
    let digest = match out {
        Ok(d) => String::from_utf8_lossy(&d).trim().to_owned(),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
    };
    let dest = store::blob_path(&digest)?;
    if dest.exists() {
        let _ = std::fs::remove_file(&tmp);
    } else {
        std::fs::rename(&tmp, &dest)?;
    }
    Ok(digest)
}

/// Powers a box off, keeping its files as its top layer.
fn stop_box(key: &str) -> io::Result<()> {
    let digest = commit(key)?;
    let (dir, _) = find(key)?;
    let (info, _) = wire::update_info(&dir, |info| {
        info.layers.push(digest);
        info.stopped = true;
        Ok(())
    })?;
    let (_, _, s) = open(key)?;
    call_on(s, &Request { op: "halt".into(), ..Default::default() })?;
    let mut step = Duration::from_millis(1);
    while pool::alive(&dir) {
        std::thread::sleep(step);
        step = (step * 2).min(Duration::from_millis(10));
    }
    println!("{}", info.name);
    Ok(())
}

/// Boots a stopped box again, with its files as they were at the stop.
/// Keeps `stopped = true` on disk until the new serve process binds `sock`,
/// so a failed restart never lets the orphan reaper delete preserved state.
fn start_box(key: &str) -> io::Result<()> {
    let (dir, info) = find(key)?;
    if connect(&dir).is_ok() || pool::alive(&dir) {
        return Err(io::Error::other(format!("{} is running", info.name)));
    }
    // Sweep any leftover cgroup/mounts from an earlier double-SIGKILL crash
    // before reusing this box's deterministic `box-<id>` cgroup.
    pool::sweep_box_cgroup(&dir)?;
    let t0 = Instant::now();
    start_cold(&info, false)?;
    eprintln!("{} is up in {:.0} ms", info.name, t0.elapsed().as_secs_f64() * 1e3);
    println!("{}", info.name);
    Ok(())
}

/// A new box with BOX's settings and a copy of its files as they are now.
/// If BOX uses a `--clone` scratch workspace, the fork gets its own fresh
/// copy of that workspace rather than sharing the original's directory.
fn fork(key: &str, new: &str) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let digest = commit(key)?;
    let (src_dir, src) = find(key)?;
    let raw_ws = src_dir.join("workspace");
    let src_ws = std::fs::canonicalize(&raw_ws).unwrap_or(raw_ws);
    let src_ws_str = src_ws.to_string_lossy().into_owned();
    let mut clone_spec = None;
    let mut clone_owner = None;
    let mut mounts = Vec::with_capacity(src.mounts.len());
    for m in &src.mounts {
        if m.host == src_ws_str && src_ws.is_dir() {
            let meta = std::fs::symlink_metadata(&src_ws)?;
            if meta.uid() != 0 || meta.gid() != 0 {
                clone_owner = Some((meta.uid(), meta.gid()));
            }
            clone_spec = Some((src_ws.clone(), m.path.clone()));
        } else {
            mounts.push(m.clone());
        }
    }
    let mut o = CreateOpts {
        info: BoxInfo {
            layers: src.layers.iter().cloned().chain([digest]).collect(),
            mounts,
            ..src.clone()
        },
        name: Some(new.to_owned()),
        clone_spec,
        clone_owner,
        ..Default::default()
    };
    o.info.idle_timeout = src.idle_timeout;
    o.info.stopped = false;
    o.info.ports.clear();
    o.secrets = net::load_secrets(&src_dir);
    let t0 = Instant::now();
    let (info, _) = create(o)?;
    eprintln!("{} is a fork of {} ({:.0} ms)", info.name, src.name, t0.elapsed().as_secs_f64() * 1e3);
    println!("{}", info.name);
    Ok(())
}

/// Saves a box's files as they are now under `name`.
fn snapshot_create(b: &str, name: &str) -> io::Result<()> {
    if !store::valid_name(name) {
        return Err(usage("a snapshot name is letters, digits, -, _ and ."));
    }
    let digest = commit(b)?;
    let (_, info) = find(b)?;
    let layers: Vec<String> = info.layers.iter().cloned().chain([digest]).collect();
    store::save(&store::Snapshot {
        name: name.to_owned(),
        image: info.image.clone(),
        size_bytes: store::size_of(&layers),
        layers,
        created: now_secs(),
        from_box: info.name.clone(),
        env: info.env.clone(),
        workdir: info.workdir.clone(),
        user: info.user.clone(),
        labels: info.labels.clone(),
    })
}

fn snapshot_cmd(args: &[String]) -> io::Result<()> {
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["create", b, name] => {
            if store::load(name).is_ok() {
                return Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("a snapshot named {name} exists")));
            }
            snapshot_create(b, name)?;
            println!("{name}");
            Ok(())
        }
        ["ls" | "list"] => {
            println!("{:<24} {:<16} {:<7} {:>10}  {:<12} FROM", "NAME", "IMAGE", "LAYERS", "SIZE", "CREATED");
            for s in store::list()? {
                println!("{:<24} {:<16} {:<7} {:>10}  {:<12} {}", s.name, s.image, s.layers.len(), bytes(s.size_bytes), ago(now_secs().saturating_sub(s.created)), s.from_box);
            }
            Ok(())
        }
        ["rm" | "remove", ref names @ ..] if !names.is_empty() => {
            for n in names {
                store::remove(n)?;
                println!("{n}");
            }
            gc();
            Ok(())
        }
        ["export", name, file] => store::export(name, Path::new(file)),
        ["import", file] => store::import(Path::new(file), None).map(|s| println!("{}", s.name)),
        ["import", file, name] => store::import(Path::new(file), Some(name)).map(|s| println!("{}", s.name)),
        _ => Err(usage("snapshot create BOX NAME | ls | rm NAME | export NAME FILE | import FILE [NAME]")),
    }
}

fn volume_cmd(args: &[String]) -> io::Result<()> {
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        ["ls" | "list"] => {
            println!("{:<24} {:>10}  USED BY", "NAME", "SIZE");
            let boxes = boxes()?;
            for (name, dir) in store::volumes()? {
                let size = std::process::Command::new("du").arg("-sk").arg(&dir).output().ok().and_then(|o| String::from_utf8_lossy(&o.stdout).split_whitespace().next().and_then(|k| k.parse::<u64>().ok())).unwrap_or(0) * 1024;
                let host = dir.to_string_lossy();
                let users: Vec<&str> = boxes.iter().filter(|(_, i)| i.mounts.iter().any(|m| m.host == host)).map(|(_, i)| i.name.as_str()).collect();
                println!("{:<24} {:>10}  {}", name, bytes(size), users.join(", "));
            }
            Ok(())
        }
        ["create", name] => store::volume(name).map(|_| println!("{name}")),
        ["rm" | "remove", name] => {
            let dir = store::volume(name)?;
            let md = std::fs::symlink_metadata(&dir)?;
            if md.file_type().is_symlink() || !md.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("refusing to remove non-directory volume {name}"),
                ));
            }
            let host = dir.to_string_lossy();
            if let Some((_, b)) = boxes()?.into_iter().find(|(_, i)| i.mounts.iter().any(|m| m.host == host)) {
                return Err(io::Error::other(format!("box {} uses volume {name}; remove it first", b.name)));
            }
            std::fs::remove_dir_all(&dir)?;
            println!("{name}");
            Ok(())
        }
        _ => Err(usage("volume ls | create NAME | rm NAME")),
    }
}

fn bytes(n: u64) -> String {
    match n {
        0..1024 => format!("{n} B"),
        1024..1048576 => format!("{:.1} KiB", n as f64 / 1024.0),
        1048576..1073741824 => format!("{:.1} MiB", n as f64 / 1048576.0),
        _ => format!("{:.1} GiB", n as f64 / 1073741824.0),
    }
}

fn remove_quiet(key: &str) -> io::Result<()> {
    let (dir, _) = find(key)?;
    stop(&dir)
}

/// Stops a box's VM with confirmed teardown, waiting until the serve process
/// releases `serve.lock` before removing the box directory. Never deletes a
/// live box's directory out from under a running VM.
fn stop(dir: &Path) -> io::Result<()> {
    let mut serve_err: Option<String> = None;
    if let Ok(mut s) = connect(dir) {
        // The serve process closes egress, wipes secrets, stops the VM, removes
        // `dir`, and ONLY THEN sends `x` (or `!` on error) to confirm teardown.
        if send_request(&mut s, &Request { op: "stop".into(), ..Default::default() }).is_ok() {
            let _ = s.set_read_timeout(Some(Duration::from_secs(20)));
            if let Ok((b'!', msg)) = read_frame(&mut s) {
                serve_err = Some(String::from_utf8_lossy(&msg).into_owned());
            }
        }
    }
    // Wait up to 10 s for the serve process to release `serve.lock`.
    let wait_deadline = Instant::now() + Duration::from_secs(10);
    let mut step = Duration::from_millis(1);
    while pool::alive(dir) && Instant::now() < wait_deadline {
        let left = wait_deadline.saturating_duration_since(Instant::now());
        std::thread::sleep(left.min(step));
        step = (step * 2).min(Duration::from_millis(10));
    }
    // If still alive (e.g. wedged or EMFILE), send SIGKILL only while `serve.lock`
    // proves the serve process is live, then wait again before wiping state.
    if pool::alive(dir)
        && let Ok(pid_str) = std::fs::read_to_string(dir.join("pid"))
        && let Ok(pid) = pid_str.trim().parse::<i32>()
        && pid > 0
    {
        // SAFETY: kill verified live sandbox serve process.
        unsafe { libc::kill(pid, libc::SIGKILL) };
        let kill_deadline = Instant::now() + Duration::from_secs(5);
        while pool::alive(dir) && Instant::now() < kill_deadline {
            std::thread::sleep(Duration::from_millis(25));
        }
    }
    if pool::alive(dir) {
        return Err(io::Error::other(format!(
            "sandbox at {} did not stop; refusing to delete live state",
            dir.display()
        )));
    }
    pool::sweep_box_cgroup(dir)?;
    net::wipe_secrets_on_disk(dir);
    if dir.exists() {
        std::fs::remove_dir_all(dir)?;
    }
    // Only fail on a serve teardown error if it was NOT a transient cleanup
    // error that our own post-exit `remove_dir_all` has now cleanly resolved.
    if let Some(msg) = serve_err
        && (dir.exists() || !msg.starts_with("teardown cleanup failed:"))
    {
        return Err(io::Error::other(msg));
    }
    Ok(())
}

fn wait(key: &str) -> io::Result<()> {
    let (dir, _) = find(key)?;
    while dir.exists() && pool::alive(&dir) {
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

fn ping(key: &str) -> io::Result<()> {
    let out = call(key, "ping")?;
    println!("{} answered in {} ms", key, String::from_utf8_lossy(&out).trim());
    Ok(())
}

// --- exec / jobs / logs -------------------------------------------------------------

#[derive(Default)]
struct Exec {
    argv: Vec<String>,
    env: Vec<String>,
    cwd: String,
    user: String,
    stdin: bool,
    tty: bool,
    detach: bool,
    timeout_ms: u64,
}

fn exec_cmd(args: &[String]) -> io::Result<i32> {
    let mut x = Exec::default();
    let mut it = args.iter();
    let target = loop {
        let Some(a) = it.next() else { return Err(usage("no box given")) };
        let mut value = |f: &str| it.next().cloned().ok_or_else(|| usage(&format!("{f} needs a value")));
        match a.as_str() {
            "-i" => x.stdin = true,
            "-t" => x.tty = true,
            "-it" | "-ti" => (x.stdin, x.tty) = (true, true),
            "-d" | "--detach" => x.detach = true,
            "-e" | "--env" => x.env.push(value(a)?),
            "-w" | "--workdir" => x.cwd = value(a)?,
            "-u" | "--user" => x.user = value(a)?,
            "--timeout" => x.timeout_ms = 1000 * parse_duration(&value(a)?).ok_or_else(|| usage("--timeout takes a duration such as 30s"))?,
            s if s.starts_with('-') => return Err(usage(&format!("unknown option {s}"))),
            _ => break a.clone(),
        }
    };
    x.argv = it.cloned().collect();
    if x.argv.is_empty() {
        return Err(usage("no command given"));
    }
    exec_box(&target, &x)
}

fn exec_box(key: &str, x: &Exec) -> io::Result<i32> {
    let (_, _, mut s) = open(key)?;
    // SAFETY: isatty only inspects the descriptor.
    let tty = x.tty && unsafe { libc::isatty(0) == 1 };
    let (rows, cols) = if tty { term_size() } else { (0, 0) };
    send_request(&mut s, &Request {
        op: "exec".into(),
        argv: x.argv.clone(),
        env: x.env.clone(),
        cwd: x.cwd.clone(),
        user: x.user.clone(),
        tty,
        stdin: x.stdin,
        rows,
        cols,
        timeout_ms: x.timeout_ms,
        detach: x.detach,
        ..Default::default()
    })?;

    let _raw = if tty { RawMode::enter() } else { None };
    if x.stdin && !x.detach {
        let mut w = s.try_clone()?;
        std::thread::spawn(move || {
            let mut buf = vec![0u8; 32 * 1024];
            let mut input = io::stdin().lock();
            loop {
                match input.read(&mut buf) {
                    Ok(0) | Err(_) => {
                        let _ = write_frame(&mut w, b'c', &[]);
                        return;
                    }
                    Ok(n) => {
                        if write_frame(&mut w, b'i', &buf[..n]).is_err() {
                            return;
                        }
                    }
                }
            }
        });
    }
    let (mut out, mut err) = (io::stdout().lock(), io::stderr().lock());
    loop {
        let (kind, data) = read_frame(&mut s).map_err(|_| io::Error::other("the box stopped"))?;
        match kind {
            b'o' => {
                out.write_all(&data)?;
                out.flush()?;
            }
            b'e' => {
                err.write_all(&data)?;
                err.flush()?;
            }
            b'x' => return Ok(i32::from_le_bytes(data.get(..4).and_then(|b| b.try_into().ok()).unwrap_or([1, 0, 0, 0]))),
            b'!' => return Err(io::Error::other(String::from_utf8_lossy(&data).into_owned())),
            _ => {}
        }
    }
}

fn jobs(args: &[String]) -> io::Result<()> {
    let mut json = false;
    let mut key: Option<&String> = None;
    for a in args {
        match a.as_str() {
            "--json" => json = true,
            s if s.starts_with('-') => return Err(usage(&format!("jobs: unknown option {s}"))),
            _ if key.is_none() => key = Some(a),
            _ => return Err(usage("jobs takes one box [--json]")),
        }
    }
    let key = key.ok_or_else(|| usage("jobs takes one box [--json]"))?;
    let out = call(key, "jobs")?;
    let jobs: Vec<serde_json::Value> = serde_json::from_slice(&out).map_err(io::Error::other)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&jobs).unwrap_or_default());
        return Ok(());
    }
    println!("{:<24} {:<10} {:<12} COMMAND", "JOB", "STATUS", "STARTED");
    for j in jobs {
        let status = match j["code"].as_i64() {
            Some(c) => format!("exited {c}"),
            None => "running".into(),
        };
        let argv: Vec<&str> = j["argv"].as_array().map(|a| a.iter().filter_map(|v| v.as_str()).collect()).unwrap_or_default();
        println!("{:<24} {:<10} {:<12} {}", j["id"].as_str().unwrap_or(""), status, ago(now_secs().saturating_sub(j["started"].as_u64().unwrap_or(0))), argv.join(" "));
    }
    Ok(())
}

fn kill(args: &[String]) -> io::Result<()> {
    let (mut signal, mut rest) = (15, Vec::new());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-s" | "--signal" => signal = parse_signal(it.next().ok_or_else(|| usage("-s needs a signal"))?).ok_or_else(|| usage("unknown signal"))?,
            _ => rest.push(a),
        }
    }
    let [b, job] = rest[..] else { return Err(usage("kill takes a box and a job")) };
    let (_, _, s) = open(b)?;
    call_on(s, &Request { op: "kill".into(), job: job.clone(), signal, ..Default::default() }).map(|_| ())
}

fn logs(args: &[String]) -> io::Result<()> {
    let (dir, _) = match args {
        [b] | [b, _] => find(b)?,
        _ => return Err(usage("logs takes a box and, optionally, a job")),
    };
    if let [_, job] = args {
        let f = dir.join("jobs").join(format!("{job}.log"));
        let b = std::fs::read(&f).map_err(|_| io::Error::new(io::ErrorKind::NotFound, format!("no job {job}")))?;
        return io::stdout().write_all(&b);
    }
    let text = std::fs::read_to_string(dir.join("history.jsonl")).unwrap_or_default();
    for l in text.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(l) else { continue };
        let argv: Vec<&str> = v["argv"].as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default();
        let code = v["code"].as_i64().map(|c| c.to_string()).unwrap_or_else(|| "-".into());
        let job = v["job"].as_str().map(|j| format!("  [job {j}]")).unwrap_or_default();
        println!("{}  exit {code:<4} {:>7} ms  {}{job}", clock(v["t"].as_u64().unwrap_or(0)), v["ms"].as_u64().unwrap_or(0), argv.join(" "));
    }
    Ok(())
}

/// Unix seconds as local `HH:MM:SS`.
fn clock(t: u64) -> String {
    // SAFETY: localtime_r fills the tm we pass.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let tt = t as libc::time_t;
    unsafe { libc::localtime_r(&tt, &mut tm) };
    format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec)
}

fn term_size() -> (u16, u16) {
    // SAFETY: TIOCGWINSZ fills the winsize we pass.
    let mut ws: libc::winsize = unsafe { std::mem::zeroed() };
    if unsafe { libc::ioctl(1, libc::TIOCGWINSZ as _, &mut ws) } == 0 && ws.ws_row > 0 { (ws.ws_row, ws.ws_col) } else { (24, 80) }
}

/// The terminal in raw mode while a TTY exec runs; restored on drop.
struct RawMode(libc::termios);

impl RawMode {
    fn enter() -> Option<RawMode> {
        // SAFETY: tcgetattr/tcsetattr on stdin with a termios we own.
        unsafe {
            let mut t: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut t) != 0 {
                return None;
            }
            let saved = t;
            libc::cfmakeraw(&mut t);
            (libc::tcsetattr(0, libc::TCSANOW, &t) == 0).then_some(RawMode(saved))
        }
    }
}

impl Drop for RawMode {
    fn drop(&mut self) {
        // SAFETY: restores the attributes saved in `enter`.
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &self.0) };
    }
}

// --- cp -------------------------------------------------------------------------------

/// `BOX:PATH` → (box, path). A host path with a colon in it is written
/// `./a:b`, as for docker cp.
fn box_side(s: &str) -> Option<(&str, &str)> {
    if s.starts_with('/') || s.starts_with('.') || s == "-" {
        return None;
    }
    s.split_once(':').filter(|(b, p)| !b.is_empty() && !p.is_empty())
}

fn copy_cmd(args: &[String]) -> io::Result<()> {
    let [src, dst] = args else { return Err(usage("cp takes SRC and DST")) };
    match (box_side(src), box_side(dst)) {
        (None, Some((b, p))) => copy_in(b, Path::new(src), p),
        (Some((b, p)), None) => copy_out(b, p, dst),
        _ => Err(usage("cp: one side is BOX:PATH, the other a path on this host")),
    }
}

/// Where a copy lands, docker cp's way: into `dst` if it is a directory (or
/// ends with /), else as `dst` itself. Returns (directory, name to give).
fn landing(dst: &str, dst_is_dir: bool, src_name: &str) -> (String, String) {
    if dst_is_dir || dst.ends_with('/') {
        let dir = dst.trim_end_matches('/');
        return (if dir.is_empty() { "/".into() } else { dir.into() }, src_name.to_owned());
    }
    let p = Path::new(dst);
    let dir = p.parent().map(|d| d.to_string_lossy().into_owned()).filter(|d| !d.is_empty()).unwrap_or_else(|| ".".into());
    (dir, p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| src_name.to_owned()))
}

fn copy_in(key: &str, src: &Path, dst: &str) -> io::Result<()> {
    let (_, _, mut s) = open(key)?;
    let canon = src.canonicalize()?;
    if is_forbidden_host_root(&canon) {
        return Err(usage("cp refuses / or a host drive/profile root"));
    }
    let src_name = canon.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "root".into());
    // A path ending in / is a folder: make it, as --copy HOST:/work/ expects.
    if dst.ends_with('/') && exec_code(open(key)?.2, &["mkdir", "-p", dst]) != Some(0) {
        return Err(io::Error::other(format!("could not make {dst} in the box")));
    }
    let is_dir = exec_code(open(key)?.2, &["test", "-d", dst]) == Some(0);
    let (dir, name) = landing(dst, is_dir, &src_name);
    send_request(&mut s, &Request { op: "cp_in".into(), path: dir, ..Default::default() })?;
    {
        let mut fw = FrameTarWriter::new(&mut s);
        pack_tar_entry(&canon, &name, &mut fw)?;
        fw.flush_frames()?;
    }
    write_frame(&mut s, b'c', &[])?;
    loop {
        let (kind, data) = read_frame(&mut s).map_err(|_| io::Error::other("the box stopped"))?;
        match kind {
            b'x' => return Ok(()),
            b'!' => return Err(io::Error::other(String::from_utf8_lossy(&data).into_owned())),
            _ => {}
        }
    }
}

/// Streams a `tar::Builder` archive into `cp_in` `b'i'` frames without shelling
/// out to platform-specific `tar` flags (bsdtar `-s`/`--no-mac-metadata` fails
/// on GNU tar on Linux and WSL).
struct FrameTarWriter<'a> {
    stream: &'a mut UnixStream,
    buf: Vec<u8>,
}

impl<'a> FrameTarWriter<'a> {
    fn new(stream: &'a mut UnixStream) -> Self {
        Self { stream, buf: Vec::with_capacity(64 * 1024) }
    }

    fn flush_frames(&mut self) -> io::Result<()> {
        if !self.buf.is_empty() {
            write_frame(self.stream, b'i', &self.buf)?;
            self.buf.clear();
        }
        Ok(())
    }
}

impl Write for FrameTarWriter<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        const CHUNK: usize = 64 * 1024;
        let mut rest = data;
        while !rest.is_empty() {
            if self.buf.len() >= CHUNK {
                self.flush_frames()?;
            }
            let take = (CHUNK - self.buf.len()).min(rest.len());
            self.buf.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_frames()
    }
}

/// Packs `src` (file or directory) into a portable tar stream under `dest_name`,
/// preserving symlinks inside directories without following them into the host.
fn pack_tar_entry<W: Write>(src: &Path, dest_name: &str, writer: W) -> io::Result<()> {
    let mut builder = tar::Builder::new(writer);
    builder.follow_symlinks(false);
    // NTFS MFT-resident files on WSL 2 (/mnt/c) report st_blocks == 0 with
    // st_size > 0; tar's default sparse detection treats them as all-zero holes.
    builder.sparse(false);
    let meta = std::fs::symlink_metadata(src)?;
    if meta.is_dir() {
        builder.append_dir_all(dest_name, src)?;
    } else {
        builder.append_path_with_name(src, dest_name)?;
    }
    builder.finish()?;
    Ok(())
}

/// A command's exit code, with its output thrown away.
fn exec_code(mut s: UnixStream, argv: &[&str]) -> Option<i32> {
    send_request(&mut s, &Request { op: "exec".into(), argv: argv.iter().map(|a| a.to_string()).collect(), ..Default::default() }).ok()?;
    loop {
        let (kind, data) = read_frame(&mut s).ok()?;
        match kind {
            b'x' => return data.get(..4).and_then(|b| b.try_into().ok()).map(i32::from_le_bytes),
            b'!' => return None,
            _ => {}
        }
    }
}

/// Reads `cp_out` frames from `s` into an in-memory or piped reader for
/// confined extraction without ever invoking external `tar -xf`.
struct FrameReader {
    stream: UnixStream,
    buf: Vec<u8>,
    pos: usize,
    eof: bool,
}

impl FrameReader {
    fn new(stream: UnixStream) -> Self {
        Self { stream, buf: Vec::new(), pos: 0, eof: false }
    }
}

impl Read for FrameReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.pos < self.buf.len() {
                let n = (self.buf.len() - self.pos).min(out.len());
                out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
                self.pos += n;
                if self.pos == self.buf.len() {
                    self.buf.clear();
                    self.pos = 0;
                }
                return Ok(n);
            }
            if self.eof {
                return Ok(0);
            }
            let (kind, data) = read_frame(&mut self.stream).map_err(|_| io::Error::other("the box stopped"))?;
            match kind {
                b'o' => {
                    self.buf = data;
                    self.pos = 0;
                }
                b'x' => {
                    self.eof = true;
                    return Ok(0);
                }
                b'!' => return Err(io::Error::other(String::from_utf8_lossy(&data).into_owned())),
                _ => {}
            }
        }
    }
}

fn copy_out(key: &str, src: &str, dst: &str) -> io::Result<()> {
    let (_, _, mut s) = open(key)?;
    send_request(&mut s, &Request { op: "cp_out".into(), path: src.into(), ..Default::default() })?;
    if dst == "-" {
        let mut sink = io::stdout().lock();
        loop {
            let (kind, data) = read_frame(&mut s).map_err(|_| io::Error::other("the box stopped"))?;
            match kind {
                b'o' => sink.write_all(&data)?,
                b'x' => return Ok(()),
                b'!' => return Err(io::Error::other(String::from_utf8_lossy(&data).into_owned())),
                _ => {}
            }
        }
    }
    let src_name = Path::new(src.trim_end_matches('/'))
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "root".into());
    let (dir, name) = landing(dst, Path::new(dst).is_dir(), &src_name);
    let dest_dir = Path::new(&dir);
    std::fs::create_dir_all(dest_dir)?;
    // Extract into an exclusively created private staging directory first with
    // `require_top = Some(&src_name)` so a hostile guest archive can NEVER
    // overwrite unrelated sibling files in `dest_dir`.
    let staging = dest_dir.join(format!(".kiri-cp-staging-{}-{}", std::process::id(), now_secs()));
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(&staging)?;
    let res = (|| -> io::Result<()> {
        let reader = FrameReader::new(s);
        store::extract_tar_confined(
            reader,
            &staging,
            Some(&src_name),
            Some((&src_name, &name)),
            store::ExtractLimits::default(),
        )?;
        let extracted = staging.join(&name);
        if !extracted.exists() {
            return Err(io::Error::other(format!("expected entry {name:?} missing from archive")));
        }
        // Merge safely into `dest_dir/name` without deleting unrelated existing
        // host files in pre-existing directories.
        store::merge_staged_into_dest(&extracted, dest_dir, &name)?;
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&staging);
    res
}

// --- export (post-freeze confined artifact gate) --------------------------------------

fn export_cmd(args: &[String]) -> io::Result<()> {
    let mut policy_check = false;
    let mut keep_running = false;
    let mut pos = Vec::new();
    for a in args {
        match a.as_str() {
            "--policy-check" => policy_check = true,
            "--keep-running" => keep_running = true,
            s if s.starts_with('-') => return Err(usage(&format!("export: unknown option {s}"))),
            _ => pos.push(a.as_str()),
        }
    }
    let [box_key, guest_path, host_dest] = pos[..] else {
        return Err(usage("export takes BOX GUEST_PATH HOST_DEST [--policy-check] [--keep-running]"));
    };
    if !guest_path.starts_with('/') {
        return Err(usage("export: GUEST_PATH must be an absolute path inside the box"));
    }

    // 1. Prepare the exclusive 0700 staging directory BEFORE pausing the box so
    //    host-side path/permission errors never leave the box paused.
    let dest_path = Path::new(host_dest);
    if dest_path.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("export destination {} already exists", dest_path.display()),
        ));
    }
    let staging_parent = dest_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(staging_parent)?;
    let staging = staging_parent.join(format!(
        ".kiri-export-staging-{}-{}",
        std::process::id(),
        now_secs()
    ));
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(&staging)?;

    // 2. Freeze the guest FIRST so no guest process can race extraction (removes TOCTOU).
    if let Err(e) = simple(box_key, "pause") {
        let _ = std::fs::remove_dir_all(&staging);
        if keep_running {
            let _ = simple(box_key, "resume");
        }
        return Err(e);
    }

    let export_res = (|| -> io::Result<store::ExtractReport> {
        let (_, _, mut s) = open(box_key)?;
        send_request(&mut s, &Request { op: "cp_out".into(), path: guest_path.into(), ..Default::default() })?;
        let reader = FrameReader::new(s);
        let report = store::extract_tar_confined(
            reader,
            &staging,
            None,
            None,
            store::ExtractLimits::default(),
        )?;
        if policy_check {
            let violations = store::check_exported_tree(&staging, Some(guest_path))?;
            if !violations.is_empty() {
                let mut msg = String::from("export blocked by artifact diff/secret policy:\n");
                for v in &violations {
                    msg.push_str(&format!("  - {}: {}\n", v.path, v.reason));
                }
                return Err(io::Error::new(io::ErrorKind::PermissionDenied, msg.trim_end()));
            }
        }
        if dest_path.exists() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!("export destination {} already exists", dest_path.display()),
            ));
        }
        if let Some(parent) = dest_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::rename(&staging, dest_path)?;
        Ok(report)
    })();

    if export_res.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    let resume_res = if keep_running { simple(box_key, "resume") } else { Ok(()) };

    let report = match (export_res, resume_res) {
        (Ok(report), Ok(())) => report,
        (Ok(_), Err(re)) => {
            return Err(io::Error::new(
                re.kind(),
                format!(
                    "exported to {}, but --keep-running failed to resume {box_key}: {re}",
                    dest_path.display()
                ),
            ));
        }
        (Err(ee), Ok(())) => return Err(ee),
        (Err(ee), Err(re)) => {
            return Err(io::Error::new(
                ee.kind(),
                format!("{ee} (also failed to resume {box_key}: {re})"),
            ));
        }
    };
    println!(
        "exported {} file(s), {} dir(s) ({}) to {} (untrusted artifact{})",
        report.files,
        report.dirs,
        bytes(report.bytes),
        dest_path.display(),
        if policy_check { ", policy-checked" } else { "" }
    );
    Ok(())
}

// --- live L7 egress policy CLI --------------------------------------------------------

fn policy_cmd(args: &[String]) -> io::Result<()> {
    let sub = args.first().map(String::as_str);
    let rest = args.get(1..).unwrap_or_default();
    match sub {
        Some("ls" | "list") => {
            let [b] = rest else { return Err(usage("policy ls takes one box")) };
            let (_, info) = find(b)?;
            let out = serde_json::json!({
                "box": info.name,
                "strict_l7": info.strict_l7,
                "allow_hosts": info.allow_hosts,
                "deny_hosts": info.deny_hosts,
                "secrets": info.secrets,
            });
            println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
            Ok(())
        }
        Some("allow") if rest.len() >= 2 => {
            let (dir, _) = find(&rest[0])?;
            for r in &rest[1..] {
                if !net::valid_pattern(r) {
                    return Err(usage(&format!("invalid allow rule {r:?}")));
                }
            }
            let (info, _) = wire::update_info(&dir, |info| {
                for r in &rest[1..] {
                    if !info.allow_hosts.contains(r) {
                        info.allow_hosts.push(r.clone());
                    }
                }
                // Remove wildcard air-gap deny if explicitly re-allowing.
                info.deny_hosts.retain(|d| d != "*");
                Ok(())
            })?;
            println!("updated allow policy for {} ({} rule(s))", info.name, info.allow_hosts.len());
            Ok(())
        }
        Some("deny") if rest.len() >= 2 => {
            let (dir, _) = find(&rest[0])?;
            for r in &rest[1..] {
                if !net::valid_deny_pattern(r) {
                    return Err(usage(&format!("invalid deny rule {r:?}")));
                }
            }
            let (info, _) = wire::update_info(&dir, |info| {
                for r in &rest[1..] {
                    if !info.deny_hosts.contains(r) {
                        info.deny_hosts.push(r.clone());
                    }
                }
                Ok(())
            })?;
            let revoked = revoke_live_egress(&dir)?;
            println!(
                "updated deny policy for {} ({} deny rule(s), {revoked} active connection(s) revoked)",
                info.name,
                info.deny_hosts.len()
            );
            Ok(())
        }
        Some("offline") => {
            let [b] = rest else { return Err(usage("policy offline takes one box")) };
            let (dir, _) = find(b)?;
            let (info, _) = wire::update_info(&dir, |info| {
                info.allow_hosts.clear();
                if !info.deny_hosts.iter().any(|d| d == "*") {
                    info.deny_hosts.push("*".to_owned());
                }
                Ok(())
            })?;
            let revoked = revoke_live_egress(&dir)?;
            println!("{} is now offline ({revoked} active connection(s) revoked)", info.name);
            Ok(())
        }
        Some("check") if rest.len() == 3 => {
            let (dir, info) = find(&rest[0])?;
            let method = rest[1].to_ascii_uppercase();
            let url = &rest[2];
            let (scheme, after) = url
                .split_once("://")
                .ok_or_else(|| usage("policy check URL must start with http:// or https://"))?;
            let default_port = match scheme.to_ascii_lowercase().as_str() {
                "https" => 443,
                "http" => 80,
                _ => return Err(usage("policy check supports http:// and https://")),
            };
            let (auth, path) = after.split_at(after.find('/').unwrap_or(after.len()));
            let (host, port) = match auth.rsplit_once(':') {
                Some((h, p)) if !h.contains(':') => (
                    h.to_ascii_lowercase(),
                    p.parse::<u16>().map_err(|_| usage("bad port in URL"))?,
                ),
                _ => (auth.to_ascii_lowercase(), default_port),
            };
            let path = if path.is_empty() { "/" } else { path };
            let secrets = net::load_secrets(&dir);
            match net::check_l7_policy(&info, &secrets, &method, &host, port, path) {
                Ok(canonical) => {
                    println!("ALLOW {method} {host}:{port}{canonical}");
                    Ok(())
                }
                Err(why) => {
                    println!("DENY  {method} {host}:{port}{path} ({why})");
                    Err(io::Error::new(io::ErrorKind::PermissionDenied, why))
                }
            }
        }
        _ => Err(usage("policy ls BOX | allow BOX RULE... | deny BOX RULE... | offline BOX | check BOX METHOD URL")),
    }
}

/// Revokes live egress connections on a running sandbox. Fails closed if the
/// sandbox is alive (`serve.lock` held) but unreachable on its control socket.
fn revoke_live_egress(dir: &Path) -> io::Result<usize> {
    if !pool::alive(dir) {
        return Ok(0);
    }
    let s = connect(dir).map_err(|e| {
        io::Error::other(format!("sandbox is running but could not connect to revoke active egress: {e}"))
    })?;
    let out = call_on(s, &Request { op: "revoke_egress".into(), ..Default::default() })?;
    let v: serde_json::Value = serde_json::from_slice(&out).map_err(io::Error::other)?;
    Ok(v["revoked"].as_u64().unwrap_or(0) as usize)
}

// --- pool -----------------------------------------------------------------------------

fn pool_cmd(args: &[String]) -> io::Result<()> {
    let _ = pool::reap_orphans();
    let mut conf = PoolConf::load();
    let mut it = args.iter();
    let changed = !args.is_empty();
    while let Some(a) = it.next() {
        let mut value = || it.next().cloned().ok_or_else(|| usage(&format!("{a} needs a value")));
        match a.as_str() {
            "--size" => conf.size = value()?.parse().map_err(|_| usage("--size takes a number"))?,
            "--image" => conf.image = value()?,
            "--cpus" => conf.cpus = value()?.parse().map_err(|_| usage("--cpus takes a number"))?,
            "--memory" => conf.memory_mib = value()?.parse().map_err(|_| usage("--memory takes MiB"))?,
            _ => return Err(usage(&format!("unknown option {a}"))),
        }
    }
    if conf.size > 32 || !(1..=16).contains(&conf.cpus) || !(256..=65536).contains(&conf.memory_mib) {
        return Err(usage("--size is 0 to 32, --cpus 1 to 16, --memory 256 to 65536 MiB"));
    }
    if changed {
        pool::pull(&conf)?;
        conf.save()?;
    }
    pool::refill(&conf, stop)?;
    let (ready, booting) = pool::counts();
    println!("pool: {} × {} ({} CPU, {} MiB): {ready} ready, {booting} booting", conf.size, conf.image, conf.cpus, conf.memory_mib);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn box_paths_and_mac_paths() {
        assert_eq!(box_side("b1:/tmp/x"), Some(("b1", "/tmp/x")));
        assert_eq!(box_side("/tmp/x"), None);
        assert_eq!(box_side("./a:b"), None);
        assert_eq!(box_side("-"), None);
        assert_eq!(box_side("file.txt"), None);
    }

    #[test]
    fn copies_land_like_docker_cp() {
        assert_eq!(landing("/work", true, "a.txt"), ("/work".into(), "a.txt".into()));
        assert_eq!(landing("/work/", false, "a.txt"), ("/work".into(), "a.txt".into()));
        assert_eq!(landing("/work/b.txt", false, "a.txt"), ("/work".into(), "b.txt".into()));
        assert_eq!(landing("/", true, "a.txt"), ("/".into(), "a.txt".into()));
        assert_eq!(landing("b.txt", false, "a.txt"), (".".into(), "b.txt".into()));
    }

    #[test]
    fn wsl_forbidden_roots_cover_drives_and_user_profiles() {
        assert!(is_wsl_forbidden_root(Path::new("/mnt")));
        assert!(is_wsl_forbidden_root(Path::new("/mnt/c")));
        assert!(is_wsl_forbidden_root(Path::new("/mnt/d/Users")));
        assert!(is_wsl_forbidden_root(Path::new("/mnt/c/Users/alice")));
        assert!(!is_wsl_forbidden_root(Path::new("/mnt/c/Users/alice/repo")));
        assert!(!is_wsl_forbidden_root(Path::new("/mnt/data/repo")));
    }

    #[test]
    fn pack_tar_entry_renames_single_file_and_packs_directory_portably() {
        let tmp = std::env::temp_dir().join(format!("kiri-pack-tar-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join("sub")).unwrap();
        std::fs::write(tmp.join("hello.txt"), b"hi").unwrap();
        std::fs::write(tmp.join("sub/nested.txt"), b"ok").unwrap();

        let mut file_tar = Vec::new();
        pack_tar_entry(&tmp.join("hello.txt"), "renamed.txt", &mut file_tar).unwrap();
        let mut ar = tar::Archive::new(file_tar.as_slice());
        let names: Vec<_> = ar.entries().unwrap().map(|e| e.unwrap().path().unwrap().display().to_string()).collect();
        assert_eq!(names, vec!["renamed.txt"]);

        let mut dir_tar = Vec::new();
        pack_tar_entry(&tmp, "copied", &mut dir_tar).unwrap();
        let mut ar2 = tar::Archive::new(dir_tar.as_slice());
        let mut names2: Vec<_> = ar2.entries().unwrap().map(|e| e.unwrap().path().unwrap().display().to_string()).collect();
        names2.sort();
        assert!(names2.contains(&"copied/hello.txt".to_owned()), "got {names2:?}");
        assert!(names2.contains(&"copied/sub/nested.txt".to_owned()), "got {names2:?}");

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn resolve_linux_clone_owner_handles_root_numeric_and_rejects_named_users() {
        assert_eq!(resolve_linux_clone_owner("").unwrap(), None);
        assert_eq!(resolve_linux_clone_owner("root").unwrap(), None);
        assert_eq!(resolve_linux_clone_owner("0").unwrap(), None);
        assert_eq!(resolve_linux_clone_owner("0:0").unwrap(), None);
        assert_eq!(resolve_linux_clone_owner("1000").unwrap(), Some((1000, 1000)));
        assert_eq!(resolve_linux_clone_owner("1000:1001").unwrap(), Some((1000, 1001)));
        assert!(resolve_linux_clone_owner("node").is_err());
        assert!(resolve_linux_clone_owner("nobody").is_err());
    }

    #[test]
    fn forbidden_host_path_blocks_home_ancestors_and_state_dir() {
        let home = Path::new("/Users/alice");
        let state = Path::new("/Users/alice/.kiri");
        assert!(is_forbidden_host_path(Path::new("/"), Some(home), Some(state)));
        assert!(is_forbidden_host_path(Path::new("/Users"), Some(home), Some(state)));
        assert!(is_forbidden_host_path(home, Some(home), Some(state)));
        assert!(is_forbidden_host_path(state, Some(home), Some(state)));
        assert!(is_forbidden_host_path(
            Path::new("/Users/alice/.kiri/sandboxes/box1"),
            Some(home),
            Some(state)
        ));
        assert!(!is_forbidden_host_path(
            Path::new("/Users/alice/projects/app"),
            Some(home),
            Some(state)
        ));
        // Custom KIRI_STATE_DIR outside HOME also blocks its ancestors and children.
        let custom_state = Path::new("/var/lib/kiri-state");
        assert!(is_forbidden_host_path(Path::new("/var/lib"), Some(home), Some(custom_state)));
        assert!(is_forbidden_host_path(custom_state, Some(home), Some(custom_state)));
        assert!(is_forbidden_host_path(
            Path::new("/var/lib/kiri-state/sandboxes"),
            Some(home),
            Some(custom_state)
        ));
        assert!(!is_forbidden_host_path(
            Path::new("/var/lib/other-proj"),
            Some(home),
            Some(custom_state)
        ));
    }

    #[test]
    fn create_opt_accepts_equals_form_and_rejects_boolean_equals() {
        let tmp = std::env::temp_dir().join(format!("kiri-create-opt-eq-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let canon = std::fs::canonicalize(&tmp).unwrap();

        let args = vec![
            format!("--clone={}:/work", tmp.display()),
            format!("--mount={}:/ro", tmp.display()),
            "--allow-host=example.com".to_owned(),
            "--cpus=4".to_owned(),
        ];
        let mut o = new_opts();
        let mut it = args.iter();
        while let Some(a) = it.next() {
            assert!(create_opt(a, &mut it, &mut o).unwrap(), "expected {a} to parse");
        }
        assert_eq!(o.clone_spec, Some((canon.clone(), "/work".to_owned())));
        assert_eq!(o.info.mounts.len(), 1);
        assert_eq!(o.info.mounts[0].host, canon.to_string_lossy());
        assert_eq!(o.info.mounts[0].path, "/ro");
        assert_eq!(o.info.allow_hosts, vec!["example.com"]);
        assert_eq!(o.info.cpus, 4);

        let bad = vec!["--replace=1".to_owned()];
        let mut it_bad = bad.iter();
        assert!(!create_opt(it_bad.next().unwrap(), &mut it_bad, &mut o).unwrap());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}

#[cfg(test)]
mod audit_tests {
    use super::*;

    #[test]
    fn an_empty_key_names_no_box() {
        assert!(!id_prefix_matches("0b3afbf482f4", ""));
        assert!(id_prefix_matches("0b3afbf482f4", "0b3"));
    }
}
