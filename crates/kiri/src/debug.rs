//! `kiri debug`: a toolbox shell beside a container or in an image,
//! also one with no shell of its own (distroless, scratch) or one that has
//! stopped.
//!
//! Every engine call is the docker CLI's (docker.rs): it is the one way that
//! works over the Unix socket and the Windows pipe and has a real console on
//! Windows. The toolbox is Kiri's own (`toolbox`).
//!
//! The debug container always joins the PID and network namespaces of another,
//! whose process 1 has the target's root at `/proc/1/root`:
//! - a running or paused target: the target itself;
//! - an image: a container of it that only waits, running a static busybox
//!   copied into it, never the image's own program;
//! - a stopped target: the same, from a snapshot of it (`docker commit`), with
//!   its volumes read-only. The target is never started.

/// `eprintln!` for where the terminal may be gone, after which that one panics.
macro_rules! say {
    ($($line:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($line)*);
    }};
}

mod toolbox;

use std::fs::File;
use std::io::{self, IsTerminal, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;

use crate::client;

pub(crate) const USAGE: &str = "usage: kiri debug [--tools NAME[@VERSION]]... [--rebuild] CONTAINER|IMAGE [-- CMD...]
A name is a container's, else an image's; container://NAME and image://REF say which.
Kiri's toolbox has `pkg` to install more, kept for later sessions; --toolbox REF debugs with another image instead.";

/// On an image a session makes: the lock it holds while it needs it.
const LOCKED: &str = "dev.kiri.debug.lock";
/// On what a session makes: the id of the container or image it debugs, or
/// what kind of passing thing it is.
const LABEL: &str = "dev.kiri.debug";
/// When it was made, in seconds since 1970.
const MADE: &str = "dev.kiri.debug.made";
/// Docker's exit code for a failure of its own, as `docker run`'s.
const FAILED: i32 = 125;
/// How long a cleanup's docker command may take.
const LIMIT: Duration = Duration::from_secs(15);
/// How old, in seconds, something must be before a later run takes it for a
/// killed one's: a session is between making and using it for far less.
const YOUNG: u64 = 60;

/// Where a running container's configured environment is put in the debug
/// container, NUL-separated as `/proc/<pid>/environ` is.
const CONFIGURED: &str = "/.kiri-target-env";

/// What the debug container runs, in Kiri's toolbox and any other: the command
/// given, else a shell, with `in-target` at hand: bash or sh started in
/// `/target`, or zsh where the target works, at a terminal in a toolbox set up
/// for it. Nothing of the target's is sourced.
const PRELUDE: &str = r#"ls "$KIRI_DEBUG_ROOT/" >/dev/null 2>&1 || echo "kiri: can't read $KIRI_DEBUG_ROOT: the host's security policy denies it" >&2
[ -h /target ] || rmdir /target 2>/dev/null
{ [ -d /target ] && [ ! -h /target ]; } || ln -sfn "$KIRI_DEBUG_ROOT" /target 2>/dev/null
d=/usr/local/bin
mkdir -p $d 2>/dev/null
[ -w $d ] || { d=/tmp/kiri-bin; mkdir -p $d 2>/dev/null; }
{ cat >$d/in-target <<'EOF' && chmod 755 $d/in-target; } 2>/dev/null
#!/bin/sh
# in-target CMD...: one of the target's own programs, in its root, with its environment.
[ "$#" -gt 0 ] || { echo "usage: in-target [NAME=VALUE]... CMD..." >&2; exit 2; }
# The program never starts anywhere but where it is typed: in a folder that is
# gone, or one of the toolbox's own that a link of the target's led to, nothing
# runs. A shell has no name for a folder that is gone.
lost() {
  echo "in-target: the folder you are in is gone, or a link led out of /target: cd there again" >&2
  exit 126
}
[ -n "$PWD" ] || lost
# Reading the environment takes `read -d`: bash's, or busybox's sh's.
[ -n "$BASH_VERSION" ] || ! command -v bash >/dev/null 2>&1 || exec bash "$0" "$@"
# NAME=VALUE before the command, as `env` takes them.
# (Every name of this script's is `_kiri_…`: what a person exports, under any
# other, is read as they left it.)
_kiri_pass=
while [ "$#" -gt 1 ]; do
  case $1 in ?*=*) ;; *) break ;; esac
  case ${1%%=*} in *[!A-Za-z0-9_]* | [0-9]*) break ;; esac
  eval "_kiri_set_${1%%=*}=\${1#*=}"
  _kiri_pass="$_kiri_pass ${1%%=*}"
  shift
done
# In Kiri's shell, what was set since it was ready goes too: it noted what
# there was.
if [ -n "${KIRI_DEBUG_BASE-}" ] && [ -r "$KIRI_DEBUG_BASE" ]; then
  declare -A _kiri_base
  while IFS= read -r -d '' _kiri_v; do _kiri_base[${_kiri_v%%=*}]=${_kiri_v#*=}; done <"$KIRI_DEBUG_BASE"
  for _kiri_v in $(compgen -e); do
    case $_kiri_v in PATH | PWD | OLDPWD | SHLVL | _ | TERM | COLUMNS | LINES | LD_* | KIRI_* | _kiri_*) continue ;; esac
    eval "_kiri_now=\$$_kiri_v"
    [ "${_kiri_base[$_kiri_v]+was}${_kiri_base[$_kiri_v]-}" = "was$_kiri_now" ] && continue
    case " $_kiri_pass " in *" $_kiri_v "*) continue ;; esac
    eval "_kiri_set_$_kiri_v=\$_kiri_now"
    _kiri_pass="$_kiri_pass $_kiri_v"
  done
fi
# The folder it is typed in, where that is under /target: a relative path is
# looked for there, and the program starts there.
_kiri_here=
case $PWD/ in
  /target/* | "$KIRI_DEBUG_ROOT"/*)
    _kiri_here=${PWD#/target}
    _kiri_here=${_kiri_here#"$KIRI_DEBUG_ROOT"}
    case $1 in
      /*) ;;
      */*)
        _kiri_first=$_kiri_here/$1
        shift
        set -- "$_kiri_first" "$@"
        ;;
    esac
    ;;
esac
# Whether the target has $1 to run (0, else 126 or 127), its links followed as
# it would follow them: never out of its root.
at() {
  _kiri_rest=$1 _kiri_done= _kiri_links=0
  while [ -n "$_kiri_rest" ]; do
    _kiri_part=${_kiri_rest%%/*}
    case $_kiri_rest in */*) _kiri_rest=${_kiri_rest#*/} ;; *) _kiri_rest= ;; esac
    case $_kiri_part in '' | .) continue ;; ..) _kiri_done=${_kiri_done%/*}; continue ;; esac
    if [ -h "$KIRI_DEBUG_ROOT$_kiri_done/$_kiri_part" ]; then
      _kiri_links=$((_kiri_links + 1))
      [ $_kiri_links -le 40 ] || return 127
      _kiri_to=$(readlink "$KIRI_DEBUG_ROOT$_kiri_done/$_kiri_part")
      case $_kiri_to in /*) _kiri_done= ;; esac
      _kiri_rest=$_kiri_to${_kiri_rest:+/$_kiri_rest}
    else
      _kiri_done=$_kiri_done/$_kiri_part
    fi
  done
  [ -e "$KIRI_DEBUG_ROOT$_kiri_done" ] || return 127
  [ -f "$KIRI_DEBUG_ROOT$_kiri_done" ] && [ -x "$KIRI_DEBUG_ROOT$_kiri_done" ] || return 126
}
# Under /target, the folder has to be the one the target has by that name.
if [ -n "$_kiri_here" ]; then
  at "$_kiri_here"
  { [ $? = 126 ] && [ -d "$KIRI_DEBUG_ROOT$_kiri_done" ] && [ . -ef "$KIRI_DEBUG_ROOT$_kiri_done" ]; } || lost
fi
_kiri_s=/bin/busybox.static _kiri_c=/usr/sbin/capsh
[ -x $_kiri_s ] || _kiri_s=
for _kiri_ld in /lib/ld-musl-*.so.1; do :; done
# Kiri's toolbox has what drops capabilities on the way in; another only chroot.
_kiri_own= _kiri_chroot=
if [ -n "$_kiri_s" ] && [ -x $_kiri_c ] && [ -x "$_kiri_ld" ]; then
  _kiri_own=1
elif [ -z "$_kiri_s" ]; then
  _kiri_chroot=$(command -v chroot)
fi
# A server that renames its process writes over its environment (nginx,
# postgres): the container's configured one then.
_kiri_f=/proc/1/environ _kiri_p=
while IFS= read -r -d '' _kiri_v; do case $_kiri_v in PATH=*) _kiri_p=1 ;; esac; done <$_kiri_f
# Under `--init`, PID 1 is Kiri's init, with an environment of its own.
IFS= read -r -d '' _kiri_v </proc/1/cmdline
case $_kiri_v in */kiri-init) _kiri_p= ;; esac
[ -n "$_kiri_p" ] || [ ! -r /.kiri-target-env ] || _kiri_f=/.kiri-target-env
_kiri_p=
while IFS= read -r -d '' _kiri_v; do case $_kiri_v in PATH=*) _kiri_p=${_kiri_p:-$_kiri_v} ;; esac; done <$_kiri_f
case " $_kiri_pass " in *" PATH "*) _kiri_p=PATH=$_kiri_set_PATH ;; esac
# Whether the target's sh starts, gone into the target as a program will be.
starts() {
  if [ -n "$_kiri_own" ]; then
    # musl's loader, asked to preload nothing: the target's LD_PRELOAD and
    # LD_LIBRARY_PATH are for its own program, not for capsh.
    $_kiri_s env -i "$_kiri_ld" --preload '' --library-path /lib:/usr/lib $_kiri_c --inh= --chroot="$KIRI_DEBUG_ROOT" --drop=cap_sys_ptrace,cap_sys_chroot --shell=/bin/sh -- -c 'exit 42'
  elif [ -n "$_kiri_s" ]; then
    $_kiri_s env -i $_kiri_s chroot "$KIRI_DEBUG_ROOT" /bin/sh -c 'exit 42'
  else
    "$_kiri_chroot" "$KIRI_DEBUG_ROOT" /bin/sh -c 'exit 42'
  fi </dev/null >/dev/null 2>&1
  [ $? = 42 ]
}
_kiri_name=$1
shift
_kiri_prog=$_kiri_name
if [ -n "$_kiri_own" ]; then
  # With SYS_PTRACE, which this container has, the program would reach into its
  # processes through /proc, and so its tools' volume. capsh drops it once it is
  # in the target's root, so nothing without it ever has this container's.
  _kiri_code=127
  case $_kiri_name in
    */*) _kiri_prog=/${_kiri_name#/}; at "$_kiri_prog"; _kiri_code=$? ;;
    *)
      _kiri_dirs=${_kiri_p:-PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin}
      _kiri_dirs=${_kiri_dirs#PATH=}:
      while [ -n "$_kiri_dirs" ] && [ $_kiri_code != 0 ]; do
        _kiri_dir=${_kiri_dirs%%:*} _kiri_dirs=${_kiri_dirs#*:}
        _kiri_prog=${_kiri_dir%/}/$_kiri_name
        _kiri_prog=/${_kiri_prog#/}
        at "$_kiri_prog"
        case $? in 0) _kiri_code=0 ;; 126) _kiri_code=126 ;; esac
      done
      ;;
  esac
  if [ $_kiri_code != 0 ]; then
    [ $_kiri_code = 127 ] && _kiri_why="not found" || _kiri_why="can't be run"
    echo "in-target: $_kiri_name: $_kiri_why" >&2
    exit $_kiri_code
  fi
fi
# Neither capsh nor chroot can change folder: the target's own sh does, once in
# the target's root, if it has one that starts. The folder and the arguments are
# its arguments, never its script.
if [ -n "$_kiri_here" ]; then
  if at /bin/sh && starts; then
    set -- -c 'cd "$0" 2>/dev/null || { echo "in-target: the folder you are in could not be entered" >&2; exit 126; }; unset OLDPWD; exec "$@"' "$_kiri_here" "$_kiri_prog" "$@"
    _kiri_prog=/bin/sh
  elif [ "$_kiri_here" != / ] && [ -t 2 ]; then
    echo "in-target: $_kiri_name starts in /: the target has no shell to change folder with" >&2
  fi
fi
if [ -n "$_kiri_own" ]; then
  set -- "$_kiri_ld" --preload '' --library-path /lib:/usr/lib $_kiri_c --inh= --chroot="$KIRI_DEBUG_ROOT" --drop=cap_sys_ptrace,cap_sys_chroot --shell="$_kiri_prog" -- "$@"
elif [ -n "$_kiri_s" ]; then
  # Another toolbox: the program keeps this container's rights.
  set -- $_kiri_s chroot "$KIRI_DEBUG_ROOT" "$_kiri_prog" "$@"
else
  set -- "$_kiri_chroot" "$KIRI_DEBUG_ROOT" "$_kiri_prog" "$@"
fi
# What goes over the target's own comes last on env's line.
for _kiri_v in $_kiri_pass; do
  eval "_kiri_now=\$_kiri_set_$_kiri_v"
  set -- "$_kiri_v=$_kiri_now" "$@"
done
# At a terminal, TERM is this session's, whatever the target was started with.
_kiri_tty=
{ [ -t 0 ] || [ -t 1 ]; } && _kiri_tty=1
while IFS= read -r -d '' _kiri_v; do
  # Only names: `env` takes an entry like `-x=1` for an option of its own.
  case $_kiri_v in [A-Za-z_]*=*) ;; *) continue ;; esac
  case ${_kiri_v%%=*} in *[!A-Za-z0-9_]*) continue ;; esac
  # A chroot that isn't static would take the target's loader settings.
  case $_kiri_v in LD_*) [ -n "$_kiri_s" ] || continue ;; esac
  case $_kiri_v in TERM=*) [ -z "$_kiri_tty" ] || continue ;; esac
  set -- "$_kiri_v" "$@"
done <$_kiri_f
[ -n "$_kiri_p" ] || set -- PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin "$@"
[ -z "$_kiri_tty" ] || set -- "TERM=${TERM:-xterm}" "$@"
exec $_kiri_s env -i "$@"
EOF
case ":$PATH:" in *":$d:"*) ;; *) PATH=$PATH:$d ;; esac
# A target on another container's network keeps the old one when that restarts.
if [ -n "${KIRI_DEBUG_SHARED-}" ]; then
  theirs=$(readlink /proc/1/ns/net 2>/dev/null)
  [ -z "$theirs" ] || [ "$theirs" = "$(readlink /proc/self/ns/net 2>/dev/null)" ] ||
    echo "kiri: the target is still on the network its --network container had before restarting: this session is on the new one" >&2
fi
# A terminal's default names 8 colours: 256, as in the window's own terminals.
[ "${TERM-}" != xterm ] || export TERM=xterm-256color
export PS1="[kiri debug $KIRI_DEBUG_TARGET] \w \\\$ "
export PROMPT_COMMAND="PS1='$PS1'"
# What --tools installed from Alpine's packages, which the volume has cached.
[ -z "${KIRI_DEBUG_TOOLS-}" ] || pkg restore $KIRI_DEBUG_TOOLS >&2
[ "$#" -gt 0 ] && exec "$@"
# Only a shell starts there: a program can't name a working directory that is
# in another mount namespace.
cd /target 2>/dev/null
# Kiri's toolbox has a shell made for a person at a terminal, and only for one:
# what is piped in is read by bash or sh.
if [ -t 0 ] && [ -t 1 ] && [ -r /etc/kiri/zsh/.zshrc ] && command -v zsh >/dev/null 2>&1; then
  # It starts where the target works, as `docker exec` would, else in its root.
  # The kernel's path of that folder has no link: one there now could lead out
  # of the target, into this container's files.
  w=$(readlink /proc/1/cwd 2>/dev/null)
  case $w/ in */../*) w= ;; /*) ;; *) w= ;; esac
  p=$w
  while [ -n "$p" ]; do
    [ ! -h "/target$p" ] || w=
    p=${p%/*}
  done
  [ -z "$w" ] || cd "/target$w" 2>/dev/null
  ZDOTDIR=/etc/kiri/zsh exec zsh
fi
command -v bash >/dev/null 2>&1 && exec bash
exec sh"#;

/// What holds an image or a snapshot open, run by the program its arguments
/// name, until it is removed. Should kiri be killed, it leaves once nothing
/// else has run in its PID namespace for a minute, so never under a session.
const HOLD: &str = r#"trap 'exit 0' TERM
idle=0
while [ "$idle" -lt 60 ]; do
  "$@" sleep 1 & wait $! || exit 1
  idle=$((idle + 1))
  for p in /proc/[2-9]* /proc/1[0-9]*; do [ -d "$p" ] && idle=0; done
done
exit 0"#;

/// Where the program that runs `HOLD` is put in an image or a snapshot: the
/// static busybox of Kiri's toolbox, so nothing of the target's is loaded into it.
const PROGRAM: &str = "/.kiri-debug/busybox";

#[derive(Debug, PartialEq, Eq)]
enum Target {
    /// A container's name or id, else an image.
    Word(String),
    Container(String),
    Image(String),
}

#[derive(Debug, PartialEq, Eq)]
struct Options {
    toolbox: Option<String>,
    rebuild: bool,
    tools: Vec<String>,
    target: Target,
    cmd: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum Parsed {
    Help,
    Run(Options),
}

fn parse(args: &[String]) -> Result<Parsed, String> {
    let end = args.iter().position(|a| a == "--").unwrap_or(args.len());
    if args[..end].iter().any(|a| a == "-h" || a == "--help") {
        return Ok(Parsed::Help);
    }
    let (mut toolbox, mut rebuild, mut tools, mut target) = (None, false, Vec::new(), None);
    let mut it = args[..end].iter();
    while let Some(a) = it.next() {
        let (name, value) = a.split_once('=').map_or((a.as_str(), None), |(n, v)| (n, Some(v)));
        match name {
            "--toolbox" => {
                let value = value.or_else(|| it.next().map(String::as_str)).unwrap_or_default();
                if value.is_empty() || value.starts_with('-') || value.chars().any(|c| c.is_whitespace() || c.is_control()) {
                    return Err("--toolbox needs a value".into());
                }
                toolbox = Some(value.to_owned());
            }
            "--tools" => {
                let value = value.or_else(|| it.next().map(String::as_str)).unwrap_or_default();
                // A shell in the debug container splits them on spaces.
                if value.is_empty() || value.starts_with('-') || !value.chars().all(|c| c.is_ascii_alphanumeric() || "._+-@:/".contains(c)) {
                    return Err("--tools needs a tool's name, one each time: NAME or NAME@VERSION".into());
                }
                tools.push(value.to_owned());
            }
            "--rebuild" if value.is_none() => rebuild = true,
            _ if a.starts_with('-') => return Err(format!("unknown option {a:?}")),
            _ if target.is_some() => return Err(format!("unexpected {a:?}: put a command after `--`")),
            _ => target = Some(parse_target(a)?),
        }
    }
    let target = target.ok_or("name a container or an image")?;
    if rebuild && toolbox.is_some() {
        return Err("--rebuild makes Kiri's own toolbox anew: not with --toolbox".into());
    }
    if !tools.is_empty() && toolbox.is_some() {
        return Err("--tools installs with Kiri's toolbox: not with --toolbox".into());
    }
    let cmd = args.get(end + 1..).unwrap_or_default().to_vec();
    Ok(Parsed::Run(Options { toolbox, rebuild, tools, target, cmd }))
}

fn parse_target(word: &str) -> Result<Target, String> {
    let named = |rest: &str, target: fn(String) -> Target| match rest {
        "" => Err(format!("{word:?} names nothing")),
        _ if rest.starts_with('-') => Err(format!("{rest:?} is not a name")),
        _ => Ok(target(rest.to_owned())),
    };
    if let Some(rest) = word.strip_prefix("container://") {
        return named(rest, Target::Container);
    }
    if let Some(rest) = word.strip_prefix("image://") {
        return named(rest, Target::Image);
    }
    named(word, Target::Word)
}

/// What `docker container inspect` says of a target, and what it asks for.
#[derive(Debug, PartialEq, Eq)]
struct Plan {
    /// The target's: a container's id, or an image's.
    id: String,
    name: String,
    mode: Mode,
    /// A container's `Config.Env`, for `in-target`.
    env: Vec<String>,
    /// `State.StartedAt`, which a restart during the session changes.
    started: String,
    /// The image's name, as the shell's greeting shows it.
    image: String,
}

/// `security` is the `--security-opt`s of what joins or holds a container,
/// which let the debug container read its `/proc/1/root` across.
#[derive(Debug, PartialEq, Eq)]
enum Mode {
    /// Running or paused: join it. `exposed`: it could reach into the debug
    /// container (`exposed`). `on`: the container whose network it uses.
    Join { paused: bool, security: Vec<String>, exposed: bool, on: Option<String> },
    /// Created, exited or restarting: a snapshot of it, named after this state.
    /// `mounts`: where its volumes are.
    Snapshot { state: String, security: Vec<String>, mounts: Vec<String> },
    Image,
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
}

/// A container's or an image's id, as the engine writes it.
fn is_id(id: &str) -> bool {
    let hex = id.strip_prefix("sha256:").unwrap_or(id);
    !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The AppArmor profile the debug container asks for: the target's, so never
/// a looser one, unless that is `kiri-default`, which it gets anyway.
fn apparmor_of(info: &Value) -> Option<String> {
    let host = &info["HostConfig"];
    let profile = match info["AppArmorProfile"].as_str().unwrap_or_default() {
        // None reported: no AppArmor here, or not applied yet. The last
        // option wins, as in daemon/apparmor.rs.
        "" => match strings(&host["SecurityOpt"]).iter().rev().find_map(|o| o.strip_prefix("apparmor=").or_else(|| o.strip_prefix("apparmor:"))).map(str::trim) {
            Some(name) if !name.is_empty() => name.to_owned(),
            _ if host["Privileged"] == true => "unconfined".to_owned(),
            _ => return None,
        },
        reported => reported.to_owned(),
    };
    (profile != "kiri-default").then_some(profile)
}

/// The debug container's SELinux `label=` options. Kiri gives a target's
/// labels only to an `--ipc container:` join (daemon/engine.rs), so they are
/// asked for: with labels of its own it couldn't read the target's files on an
/// enforcing host. Without SELinux they are only kept for inspect.
fn labels_of(info: &Value) -> Vec<String> {
    // user:role:type:level, where the level has colons of its own.
    let parts: Vec<&str> = info["ProcessLabel"].as_str().unwrap_or_default().splitn(4, ':').collect();
    if let [user, role, kind, level] = parts[..] {
        return [("user", user), ("role", role), ("type", kind), ("level", level)].map(|(key, value)| format!("label={key}:{value}")).to_vec();
    }
    let host = &info["HostConfig"];
    let off = host["Privileged"] == true || host["IpcMode"] == "host" || strings(&host["SecurityOpt"]).iter().any(|o| o == "label=disable" || o == "label:disable");
    off.then(|| "label=disable".to_owned()).into_iter().collect()
}

fn plan(info: &Value) -> Result<Plan, String> {
    let id = text(&info["Id"]);
    let name = text(&info["Name"]).trim_start_matches('/').to_owned();
    if !is_id(&id) {
        return Err("the engine's inspect of the container has no id".into());
    }
    // The name, or the label the engine also knows them by (daemon/api.rs).
    if name.starts_with("kiri-plugin-") || !info["Config"]["Labels"]["kiri.plugin"].is_null() {
        return Err(format!("{name} belongs to a Kiri plugin and can't be debugged"));
    }
    // Empty is the toolbox's own, not a session's.
    if info["Config"]["Labels"][LABEL].as_str().is_some_and(|l| !l.is_empty()) {
        return Err(format!("{name} is a debug session; name the container it debugs"));
    }
    let status = text(&info["State"]["Status"]);
    let mode = match status.as_str() {
        "running" | "paused" => {
            let host = &info["HostConfig"];
            let pid = text(&host["PidMode"]);
            if pid == "host" {
                return Err(format!("{name} uses the host's PID namespace (--pid host): /proc/1/root there would be the host's root, not the container's"));
            }
            if pid.starts_with("container:") {
                return Err(format!("{name} shares another container's PID namespace (--pid container:...): /proc/1/root there would be that container's root; debug that one"));
            }
            Mode::Join { paused: status == "paused", security: security_of(info), exposed: exposed(host), on: network_shared(info) }
        }
        "created" | "exited" | "restarting" => snapshot_of(info, status),
        "" => return Err(format!("the engine's inspect of {name} has no state")),
        other => return Err(format!("{name} is {other} and can't be debugged")),
    };
    Ok(Plan { id, name, mode, env: strings(&info["Config"]["Env"]), started: text(&info["State"]["StartedAt"]), image: text(&info["Config"]["Image"]) })
}

fn snapshot_of(info: &Value, state: String) -> Mode {
    let mounts = info["Mounts"].as_array().into_iter().flatten().map(|m| text(&m["Destination"])).collect();
    Mode::Snapshot { state, security: security_of(info), mounts }
}

/// Whether a running target could reach the debug container's processes, and so
/// write to the volume of tools that later sessions run from.
fn exposed(host: &Value) -> bool {
    host["Privileged"] == true
        || strings(&host["CapAdd"]).iter().any(|cap| {
            // As the engine reads it (daemon/api.rs), which trims.
            let cap = cap.trim().to_ascii_uppercase();
            matches!(cap.strip_prefix("CAP_").unwrap_or(&cap), "ALL" | "SYS_ADMIN" | "SYS_PTRACE")
        })
}

/// The other container whose network one uses (`--network container:`).
fn network_shared(info: &Value) -> Option<String> {
    info["HostConfig"]["NetworkMode"].as_str()?.strip_prefix("container:").map(str::to_owned)
}

/// The container to name in `--network container:` for a target that is on
/// `other`'s, which may be on another's: `None` if one of them no longer runs,
/// as the engine joins none of those.
fn network_of(other: &str, inspect: impl Fn(&str) -> io::Result<Value>) -> io::Result<Option<String>> {
    let mut name = other.to_owned();
    for _ in 0..8 {
        let info = match inspect(&name) {
            Ok(info) if info["State"]["Running"] == true => info,
            Ok(_) => break,
            Err(e) if e.to_string().contains("No such container") => break,
            Err(e) => return Err(e),
        };
        match network_shared(&info) {
            Some(next) => name = next,
            None => return Ok(Some(name)),
        }
    }
    Ok(None)
}

fn security_of(info: &Value) -> Vec<String> {
    apparmor_of(info).map(|profile| format!("apparmor={profile}")).into_iter().chain(labels_of(info)).collect()
}

/// A target's name as it goes into the shell's prompt: nothing a shell reads.
fn sanitise(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_alphanumeric() || "._-/:@".contains(c) { c } else { '_' }).collect()
}

fn words<const N: usize>(words: [&str; N]) -> impl Iterator<Item = String> {
    words.into_iter().map(str::to_owned)
}

fn now() -> u64 {
    SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// What a session debugs with: the toolbox's image, whether it is Kiri's own,
/// and where the volume of tools is mounted, what `--tools` asked for.
struct Toolbox {
    image: String,
    own: bool,
    tools: Option<Vec<String>>,
}

/// What Kiri's toolbox is told of a session at a terminal; what is piped in or
/// out stays as it was. `kind` is `container`, `snapshot` or `image`.
/// With no `command`, Kiri's shell starts, which shows these and greets in place
/// of `banner`.
fn shell_env(kind: &str, image: &str, tty: bool, command: bool) -> Vec<String> {
    let mut env = Vec::new();
    if !tty {
        return env;
    }
    if !command {
        let mode = if matches!(kind, "snapshot" | "image") { "copy" } else { "real" };
        // An id names nothing a person knows.
        let image = if image.starts_with("sha256:") { String::new() } else { sanitise(image) };
        env.extend([format!("KIRI_DEBUG_MODE={mode}"), format!("KIRI_DEBUG_KIND={kind}"), format!("KIRI_DEBUG_IMAGE={image}")]);
        env.push("KIRI_DEBUG_GREET=1".to_owned());
    }
    if std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()) {
        env.push("NO_COLOR=1".to_owned());
    }
    // A terminal that can show nothing gets no colours either.
    if std::env::var_os("TERM").is_some_and(|term| term == "dumb") {
        env.push("TERM=dumb".to_owned());
    }
    env
}

/// `docker create`'s arguments for the debug container `helper` of `plan`,
/// beside `subject` (the target, or what holds it) and on `network`'s network.
fn create_args(plan: &Plan, subject: &str, network: Option<&str>, helper: &str, toolbox: &Toolbox, tty: bool, cmd: &[String]) -> Vec<String> {
    let id = &plan.id;
    let mut args: Vec<String> = words(["create", if tty { "-it" } else { "-i" }, "--name", helper, "--user", "0", "--no-healthcheck", "--cap-add", "SYS_PTRACE"]).collect();
    args.extend(words(["--label", &format!("{LABEL}={id}"), "--label", &format!("{MADE}={}", now())]));
    let network = network.map_or_else(|| "none".to_owned(), |of| format!("container:{of}"));
    args.extend(words(["--pid", &format!("container:{subject}"), "--network", &network]));
    if let Mode::Join { security, .. } | Mode::Snapshot { security, .. } = &plan.mode {
        args.extend(security.iter().flat_map(|option| words(["--security-opt", option])));
    }
    for env in [format!("KIRI_DEBUG_TARGET={}", sanitise(&plan.name)), format!("KIRI_DEBUG_ID={id}"), "KIRI_DEBUG_ROOT=/proc/1/root".to_owned()] {
        args.extend(words(["-e", &env]));
    }
    if let (Mode::Join { on: Some(_), .. }, false) = (&plan.mode, network == "none") {
        args.extend(words(["-e", "KIRI_DEBUG_SHARED=1"]));
    }
    if toolbox.own {
        let kind = match plan.mode {
            Mode::Join { paused: true, .. } => "paused",
            Mode::Join { .. } => "container",
            Mode::Snapshot { .. } => "snapshot",
            Mode::Image => "image",
        };
        args.extend(shell_env(kind, &plan.image, tty, !cmd.is_empty()).into_iter().flat_map(|env| ["-e".to_owned(), env]));
    }
    if let Some(tools) = &toolbox.tools {
        args.extend(words(["-v", toolbox::TOOLS_MOUNT]));
        if !tools.is_empty() {
            args.extend(words(["-e", &format!("KIRI_DEBUG_TOOLS={}", tools.join(" "))]));
        }
    }
    args.extend(words(["--entrypoint", "/bin/sh", &toolbox.image, "-c", PRELUDE, "kiri-debug"]));
    args.extend(cmd.iter().cloned());
    args
}

/// `docker create`'s arguments for `helper`, which holds `from` (the image, or
/// the snapshot) open: `HOLD`, run by `PROGRAM`, as its only process. A
/// snapshot has the target's volumes where `volumes` says so.
fn holder_args(plan: &Plan, helper: &str, from: &str, volumes: bool) -> Vec<String> {
    let mut args: Vec<String> = words(["create", "--rm", "--name", helper, "--user", "0", "--no-healthcheck"]).collect();
    args.extend(words(["--label", &format!("{LABEL}={}", plan.id), "--label", &format!("{MADE}={}", now())]));
    if let Mode::Snapshot { security, .. } = &plan.mode {
        if volumes {
            args.extend(words(["--volumes-from", &format!("{}:ro", plan.id)]));
        }
        args.extend(words(["--network", "none"]));
        args.extend(security.iter().flat_map(|option| words(["--security-opt", option])));
    }
    args.extend(words(["--entrypoint", PROGRAM, from, "sh", "-c", HOLD, "kiri-debug-hold", PROGRAM]));
    args
}

/// The first file of a `docker cp` archive.
fn file_in(archive: &[u8]) -> Option<Vec<u8>> {
    let mut archive = tar::Archive::new(archive);
    let mut entry = archive.entries().ok()?.next()?.ok()?;
    if !entry.header().entry_type().is_file() {
        return None;
    }
    let mut data = Vec::new();
    entry.read_to_end(&mut data).ok()?;
    Some(data)
}

/// An archive for a container's `/`: a folder, or a file and its mode.
fn archive(entries: &[(&str, u32, Option<&[u8]>)]) -> io::Result<Vec<u8>> {
    let mut tar = tar::Builder::new(Vec::new());
    for &(path, mode, data) in entries {
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(if data.is_some() { tar::EntryType::Regular } else { tar::EntryType::Directory });
        h.set_mode(mode);
        h.set_uid(0);
        h.set_gid(0);
        h.set_mtime(0);
        h.set_size(data.map_or(0, |d| d.len() as u64));
        tar.append_data(&mut h, path.trim_start_matches('/'), data.unwrap_or_default())?;
    }
    tar.into_inner()
}

/// `/.kiri-debug` and the program in it.
fn program_archive(busybox: &[u8]) -> io::Result<Vec<u8>> {
    archive(&[("/.kiri-debug/", 0o755, None), (PROGRAM, 0o755, Some(busybox))])
}

/// A child's exit code as a shell tells it: 128+N for a signal N.
fn code_of(code: Option<i32>, signal: Option<i32>) -> i32 {
    code.or_else(|| signal.map(|s| 128 + s)).unwrap_or(FAILED)
}

fn exit_code(status: ExitStatus) -> i32 {
    #[cfg(unix)]
    let signal = std::os::unix::process::ExitStatusExt::signal(&status);
    #[cfg(not(unix))]
    let signal = None;
    code_of(status.code(), signal)
}

/// The signal (or Windows console event) that arrived, 0 for none. Ctrl-C is
/// also the children's: this process records it and lives to clean up.
static PENDING: AtomicI32 = AtomicI32::new(0);
const HUP: i32 = 1;
const INT: i32 = 2;
const TERM: i32 = 15;

fn pending() -> Option<i32> {
    Some(PENDING.load(Ordering::SeqCst)).filter(|&s| s != 0)
}

/// Asked to end: not by Ctrl-C, which during a session is the shell's.
fn told_to_end() -> Option<i32> {
    pending().filter(|&s| s == HUP || s == TERM)
}

/// Records a signal. A Ctrl-C never hides an earlier HUP or TERM.
fn note(signal: i32) {
    if signal == INT {
        let _ = PENDING.compare_exchange(0, INT, Ordering::SeqCst, Ordering::SeqCst);
    } else {
        PENDING.store(signal, Ordering::SeqCst);
    }
}

/// A Ctrl-C the session had for itself must not end what runs after it.
fn forget_int() {
    let _ = PENDING.compare_exchange(INT, 0, Ordering::SeqCst, Ordering::SeqCst);
}

/// A handler, not SIG_IGN, so the children start with the default again.
#[cfg(unix)]
fn catch_signals() {
    extern "C" fn record(signal: libc::c_int) {
        note(signal);
    }
    for signal in [libc::SIGHUP, libc::SIGINT, libc::SIGTERM] {
        // SAFETY: the handler only writes to an atomic.
        unsafe {
            // One already ignored (nohup, a background job) stays ignored.
            if libc::signal(signal, record as *const () as libc::sighandler_t) == libc::SIG_IGN {
                libc::signal(signal, libc::SIG_IGN);
            }
        }
    }
}

#[cfg(windows)]
fn catch_signals() {
    type Handler = unsafe extern "system" fn(u32) -> i32;
    unsafe extern "system" {
        fn SetConsoleCtrlHandler(handler: Option<Handler>, add: i32) -> i32;
    }
    unsafe extern "system" fn record(event: u32) -> i32 {
        // CTRL_C_EVENT and CTRL_BREAK_EVENT; else close, logoff, shutdown.
        if event <= 1 {
            note(INT);
        } else {
            note(TERM);
            // Windows ends the process when this returns: give the cleanup
            // its few seconds first.
            std::thread::sleep(Duration::from_secs(5));
        }
        1
    }
    // SAFETY: the handler has the signature Windows calls and lives forever.
    unsafe { SetConsoleCtrlHandler(Some(record), 1) };
}

/// Out of the terminal's process group, so Ctrl-C doesn't end it half-way:
/// for the create whose container must be known, and the cleanup.
fn apart(cmd: &mut Command) {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(cmd, 0);
    #[cfg(windows)]
    // CREATE_NEW_PROCESS_GROUP.
    std::os::windows::process::CommandExt::creation_flags(cmd, 0x200);
}

fn docker<S: AsRef<str>>(args: &[S]) -> io::Result<Command> {
    let args: Vec<String> = args.iter().map(|a| a.as_ref().to_owned()).collect();
    let mut cmd = crate::docker::command(&args)?;
    // What is here is debugged whatever it is built for: only a pull asks.
    cmd.env_remove("DOCKER_DEFAULT_PLATFORM");
    Ok(cmd)
}

fn spawn(cmd: &mut Command) -> io::Result<Child> {
    cmd.spawn().map_err(|e| io::Error::other(format!("could not run {} ({e})", cmd.get_program().to_string_lossy())))
}

/// Waits for a child that prepares the session; any signal ends it.
fn wait(child: &mut Child) -> io::Result<ExitStatus> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if pending().is_some() {
            let _ = child.kill();
            return child.wait();
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn drain(pipe: Option<impl Read + Send + 'static>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut out = Vec::new();
        if let Some(mut p) = pipe {
            let _ = p.read_to_end(&mut out);
        }
        out
    })
}

/// A child's end: its standard output, or what it said went wrong.
fn finish(mut child: Child) -> io::Result<Vec<u8>> {
    let (out, err) = (drain(child.stdout.take()), drain(child.stderr.take()));
    let status = wait(&mut child)?;
    let (out, err) = (out.join().unwrap_or_default(), err.join().unwrap_or_default());
    if status.success() {
        return Ok(out);
    }
    Err(io::Error::other(complaint(&err).unwrap_or_else(|| format!("docker failed ({status})"))))
}

/// Docker's error without its prefix.
fn complaint(stderr: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(stderr);
    let text = text.trim();
    let text = text.strip_prefix("Error response from daemon: ").or_else(|| text.strip_prefix("Error: ")).unwrap_or(text);
    // `docker start` adds its own line after the engine's.
    let text = text.lines().filter(|l| !l.trim_start_matches("Error: ").starts_with("failed to start containers:")).collect::<Vec<_>>().join("\n");
    (!text.is_empty()).then_some(text)
}

/// `docker <args>`, its standard output.
fn output<S: AsRef<str>>(args: &[S]) -> io::Result<Vec<u8>> {
    let mut cmd = docker(args)?;
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    finish(spawn(&mut cmd)?)
}

fn inspect_container(name: &str) -> io::Result<Value> {
    inspected(name, output(&["container", "inspect", name]))
}

/// What `docker container inspect` said of `name`.
fn inspected(name: &str, out: io::Result<Vec<u8>>) -> io::Result<Value> {
    let out = out?;
    let all: Value = serde_json::from_slice(&out).map_err(|e| io::Error::other(format!("unreadable inspect of {name}: {e}")))?;
    Ok(all[0].clone())
}

/// The id of the image `reference` here, if it is.
fn image_id(reference: &str) -> io::Result<Option<String>> {
    match output(&["image", "inspect", "--format", "{{.Id}}", reference]) {
        Ok(out) => {
            let id = String::from_utf8_lossy(&out).trim().to_owned();
            if is_id(&id) { Ok(Some(id)) } else { Err(io::Error::other(format!("unreadable inspect of {reference}"))) }
        }
        Err(e) if e.to_string().contains("No such image") => Ok(None),
        Err(e) => Err(e),
    }
}

/// The id of the image `reference`, pulled as `docker pull` would if it isn't
/// here.
fn image(reference: &str) -> io::Result<String> {
    if let Some(id) = image_id(reference)? {
        return Ok(id);
    }
    say!("kiri: pulling {reference}");
    let mut pull = crate::docker::command(&["pull".to_owned(), reference.to_owned()])?;
    // Its progress is on standard output, which is the command's.
    pull.stdin(Stdio::null()).stdout(io::stderr());
    if !wait(&mut spawn(&mut pull)?)?.success() {
        return Err(io::Error::other(format!("could not pull {reference}")));
    }
    image_id(reference)?.ok_or_else(|| io::Error::other(format!("{reference} is not here after pulling it")))
}

/// `docker <args>` that no signal ends, but `give_up` does: how it ended, its
/// standard output and its standard error.
fn run_apart<S: AsRef<str>>(args: &[S], mut give_up: impl FnMut() -> bool) -> io::Result<(ExitStatus, Vec<u8>, Vec<u8>)> {
    let mut cmd = docker(args)?;
    apart(&mut cmd);
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = spawn(&mut cmd)?;
    let (out, err) = (drain(child.stdout.take()), drain(child.stderr.take()));
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if give_up() {
            let _ = child.kill();
            break child.wait()?;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    Ok((status, out.join().unwrap_or_default(), err.join().unwrap_or_default()))
}

/// `run_apart` for a cleanup: `LIMIT` ends it.
fn run_bounded<S: AsRef<str>>(args: &[S]) -> io::Result<(ExitStatus, Vec<u8>, Vec<u8>)> {
    let until = Instant::now() + LIMIT;
    run_apart(args, || Instant::now() > until)
}

fn succeeded((status, out, err): (ExitStatus, Vec<u8>, Vec<u8>)) -> io::Result<Vec<u8>> {
    if status.success() {
        return Ok(out);
    }
    Err(io::Error::other(complaint(&err).unwrap_or_else(|| format!("docker failed ({status})"))))
}

/// `run_bounded`'s standard output, or what it said went wrong.
fn bounded<S: AsRef<str>>(args: &[S]) -> io::Result<Vec<u8>> {
    succeeded(run_bounded(args)?)
}

/// Runs a command that makes a container or an image, and gives its id. A
/// signal doesn't end it, as what it made has to be known to be removed: it
/// only stops the wait for one that takes for ever.
fn make<S: AsRef<str>>(args: &[S]) -> io::Result<String> {
    let mut told = None;
    let out = succeeded(run_apart(args, || pending().is_some() && told.get_or_insert_with(Instant::now).elapsed() > LIMIT)?)?;
    let out = String::from_utf8_lossy(&out);
    // The last line: `commit --pause=false` warns on standard output first.
    let id = out.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or_default();
    if !is_id(id) {
        return Err(io::Error::other("the engine did not say what it created"));
    }
    Ok(id.to_owned())
}

/// `make` for a `docker commit`, tried three times: the engine can fail one
/// while another image is removed, as another session's snapshot is.
fn commit<S: AsRef<str>>(args: &[S]) -> io::Result<String> {
    for _ in 0..2 {
        if let Ok(id) = make(args) {
            record(&id);
            return Ok(id);
        }
        check_signals()?;
    }
    make(args).inspect(|id| record(id))
}

/// What Kiri made that a later run may delete. Image labels can't say so:
/// an image or a build made from one of Kiri's carries them too.
fn record_path() -> Option<PathBuf> {
    crate::data_dir().map(|dir| dir.join("debug-made"))
}

/// Notes `what` as Kiri's own. Where it can't be, nothing later deletes it.
fn record(what: &str) {
    let Some(path) = record_path() else { return };
    let _ = path.parent().map(std::fs::create_dir_all);
    if let Ok(mut file) = File::options().create(true).append(true).open(path) {
        // One write: other sessions append too.
        let _ = file.write_all(format!("{what}\n").as_bytes());
    }
}

/// Whether something is noted as Kiri's own.
fn recorded() -> impl Fn(&str) -> bool {
    let made = record_path().and_then(|path| std::fs::read_to_string(path).ok()).unwrap_or_default();
    move |what| made.lines().any(|line| line == what)
}

/// Ends a session that a signal is waiting for, between its steps.
fn check_signals() -> io::Result<()> {
    if pending().is_some() {
        return Err(io::Error::other("interrupted"));
    }
    Ok(())
}

/// Removes an image unless something uses it.
fn drop_image(reference: &str) {
    let _ = run_bounded(&["rmi", reference]);
}

/// Something a session made, removed by its id however the session ends. Only
/// what a command of ours said it made: a name can be someone else's.
enum Made {
    Container(String),
    Image(String),
}

impl Made {
    fn id(&self) -> &str {
        let (Made::Container(id) | Made::Image(id)) = self;
        id
    }

    fn remove(&self) {
        match self {
            Made::Container(id) => drop(run_bounded(&["rm", "-f", "-v", id])),
            Made::Image(id) => drop_image(id),
        }
    }
}

impl Drop for Made {
    fn drop(&mut self) {
        self.remove();
    }
}

fn random_name() -> String {
    use std::hash::{BuildHasher, Hasher};
    // Seeded from the system's random numbers, on every system.
    let n = std::collections::hash_map::RandomState::new().build_hasher().finish();
    format!("kiri-debug-{:012x}", n & 0xffff_ffff_ffff)
}

/// Whether what `made` says was made long enough ago to be left over.
fn is_old(made: &str, now: u64) -> bool {
    made.parse::<u64>().is_ok_and(|at| now.saturating_sub(at) >= YOUNG)
}

fn lock_dir() -> PathBuf {
    crate::data_dir().map(|dir| dir.join("debug-locks")).unwrap_or_else(std::env::temp_dir)
}

fn lock_path(name: &str) -> PathBuf {
    lock_dir().join(format!("{name}.lock"))
}

/// Held while a session lasts, under the name of a container it reads the end
/// of. The system lets go of it however kiri ends, which is how `sweep` tells a
/// live session's from a killed one's, running or not.
struct Lock(Option<File>, PathBuf);

impl Lock {
    fn new(name: &str) -> Lock {
        let path = lock_path(name);
        let _ = std::fs::create_dir_all(lock_dir());
        Lock(File::create(&path).ok().filter(|file| file.try_lock().is_ok()), path)
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        drop(self.0.take());
        let _ = std::fs::remove_file(&self.1);
    }
}

/// The lock builds of the toolbox take in turn, and label what they make with.
/// Never removed: a third could then come in beside one still waiting on it.
const BUILDING: &str = "kiri-debug-build";

/// Waits for the lock `name`, which one kiri at a time holds, saying whose it
/// waits for. The lock goes with the file. `None` where it can't be had.
fn turn(name: &str, whose: &str) -> io::Result<Option<File>> {
    let Some(file) = shared_lock(name) else { return Ok(None) };
    let mut said = false;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(std::fs::TryLockError::WouldBlock) => {}
            Err(std::fs::TryLockError::Error(e)) => return Err(io::Error::other(format!("could not lock {}: {e}", lock_path(name).display()))),
        }
        if !std::mem::replace(&mut said, true) {
            say!("kiri: waiting for another session's {whose}");
        }
        check_signals()?;
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The lock file `name`, not yet locked: read and written, as Windows asks of
/// a file that is locked.
fn shared_lock(name: &str) -> Option<File> {
    std::fs::create_dir_all(lock_dir()).ok()?;
    File::options().read(true).write(true).create(true).truncate(false).open(lock_path(name)).ok()
}

/// Whether the kiri that locked `name` still runs; `None` with no such file, as
/// for another machine's session.
fn locked(name: &str) -> Option<bool> {
    File::open(lock_path(name)).ok().map(|file| file.try_lock().is_err())
}

/// A killed session's container, from a line of `sweep`'s list.
#[derive(Debug, PartialEq)]
struct Leftover<'a> {
    id: &'a str,
    name: &'a str,
    /// A shell nobody is left to use: only force ends it.
    running: bool,
}

/// Whether `name` is one `random_name` gives.
fn is_session(name: &str) -> bool {
    name.strip_prefix("kiri-debug-").is_some_and(|n| n.len() == 12 && n.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// One of ours that ended, that was made a while ago and never started, or that
/// runs though its session is gone. A live session's is never one. Ours have a
/// session's name and say what they are for: one of the toolbox says nothing.
fn leftover(line: &str, now: u64, locked: impl Fn(&str) -> Option<bool>) -> Option<Leftover<'_>> {
    let mut words = line.split(' ');
    let (id, name, state, made) = (words.next()?, words.next()?, words.next()?, words.next().unwrap_or_default());
    if !is_session(name) || !is_id(id) || words.next().unwrap_or_default().is_empty() {
        return None;
    }
    let locked = locked(name);
    let running = state == "running" && locked == Some(false);
    let dead = locked != Some(true) && (matches!(state, "exited" | "dead") || (state == "created" && is_old(made, now)));
    (running || dead).then_some(Leftover { id, name, running })
}

/// The id of an image with no name, from a line of `sweep`'s list.
fn untagged(line: &str) -> Option<&str> {
    line.split_once(' ').filter(|(id, repository)| is_id(id) && *repository == "<none>").map(|(id, _)| id)
}

/// Whether an untagged image is nobody's, from when it says it was made and the
/// lock it names: the one of a session that still runs keeps it. With no such
/// lock here (another machine's session, a reboot since) its age tells.
fn abandoned(labels: &str, now: u64, locked: impl Fn(&str) -> Option<bool>) -> bool {
    let (made, lock) = labels.trim().split_once(' ').unwrap_or((labels.trim(), ""));
    let held = lock.starts_with("kiri-debug-").then(|| locked(lock)).flatten();
    held.map_or_else(|| is_old(made, now), |held| !held)
}

/// Removes what a killed `kiri debug` left behind: only what Kiri can show it
/// made and nothing uses, never by force but for a shell nobody is left to use.
/// A live session's are running or in use.
fn sweep() {
    let now = now();
    let format = format!("{{{{.ID}}}} {{{{.Names}}}} {{{{.State}}}} {{{{.Label \"{MADE}\"}}}} {{{{.Label \"{LABEL}\"}}}}");
    if let Ok(list) = bounded(&["ps", "-a", "--no-trunc", "--filter", &format!("label={LABEL}"), "--format", &format]) {
        // What held an image or a snapshot for one of these leaves by itself.
        for Leftover { id, name, running } in String::from_utf8_lossy(&list).lines().filter_map(|l| leftover(l, now, locked)) {
            let force: &[&str] = if running { &["-f"] } else { &[] };
            if bounded(&[&["rm"], force, &["-v", id]].concat()).is_ok() {
                let _ = std::fs::remove_file(lock_path(name));
            }
        }
    }
    // A snapshot, a toolbox's base, and a toolbox whose build ended between its
    // commit and its tag: all untagged, which only `-a` lists.
    let ours = recorded();
    for label in [format!("{LABEL}=snapshot"), format!("{LABEL}=base"), toolbox::TOOLBOX_LABEL.to_owned()] {
        let Ok(list) = bounded(&["image", "ls", "-a", "--no-trunc", "--filter", &format!("label={label}"), "--format", "{{.ID}} {{.Repository}}"]) else { continue };
        for id in String::from_utf8_lossy(&list).lines().filter_map(untagged).filter(|id| ours(id)) {
            let format = format!("{{{{index .Config.Labels \"{MADE}\"}}}} {{{{index .Config.Labels \"{LOCKED}\"}}}}");
            if bounded(&["image", "inspect", "--format", &format, id]).is_ok_and(|labels| abandoned(&String::from_utf8_lossy(&labels), now, locked)) {
                drop_image(id);
            }
        }
    }
    if let Ok(names) = bounded(&["ps", "-a", "--format", "{{.Names}}"]) {
        sweep_locks(&lock_dir(), &String::from_utf8_lossy(&names));
    }
}

/// The lock files in `dir` of sessions that are gone and have no container
/// left (`containers`: every one's name). A young one may still be being
/// locked.
fn sweep_locks(dir: &std::path::Path, containers: &str) {
    let Ok(files) = std::fs::read_dir(dir) else { return };
    for file in files.flatten() {
        let name = file.file_name();
        let Some(name) = name.to_str().and_then(|n| n.strip_suffix(".lock")).filter(|n| is_session(n)) else { continue };
        let young = file.metadata().and_then(|m| m.modified()).map_or(true, |at| at.elapsed().map_or(true, |age| age.as_secs() < YOUNG));
        if young || containers.lines().any(|c| c == name) {
            continue;
        }
        // Another user's can't be opened, and stays. Held while it goes.
        let held = File::options().read(true).write(true).open(file.path()).ok().filter(|f| f.try_lock().is_ok());
        if held.is_some() {
            let _ = std::fs::remove_file(file.path());
        }
    }
}

/// The session: the child has the terminal. `tick` is asked at each turn, and
/// says when it has asked the child to end: a child that lingers is killed.
fn supervise(child: &mut Child, mut tick: impl FnMut() -> bool) -> io::Result<ExitStatus> {
    let mut deadline = None;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        match deadline {
            None if tick() => deadline = Some(Instant::now() + Duration::from_secs(5)),
            Some(at) if Instant::now() > at => {
                let _ = child.kill();
                return child.wait();
            }
            _ => std::thread::sleep(Duration::from_millis(30)),
        }
    }
}

/// Whether the debug container never ran, from its inspect and the code
/// `docker start` ended with. Kiri's `StartedAt` is set before the namespaces
/// are joined and its `Error` stays empty (daemon/engine.rs), so there a
/// refused start shows as a code that isn't the container's.
fn never_started(info: &Value, code: i32) -> bool {
    let state = &info["State"];
    state["StartedAt"] == "0001-01-01T00:00:00Z"
        || !state["Error"].as_str().unwrap_or_default().is_empty()
        || (state["Running"] == false && state["ExitCode"] != code)
}

/// Whether the target's PID namespace is gone, and the debug container with
/// it: stopped, removed, or started anew since `started`.
fn target_gone(info: &io::Result<Value>, started: &str) -> bool {
    match info {
        Ok(v) => !matches!(v["State"]["Status"].as_str(), Some("running" | "paused")) || text(&v["State"]["StartedAt"]) != started,
        Err(e) => e.to_string().contains("No such container"),
    }
}

/// Whether input held back for a join is due, from the debug container's status
/// and PID: `Some(true)` once it runs, `Some(false)` when it has ended, `None`
/// to ask again. The engine says `running` before it has joined anything
/// (daemon/engine.rs), but has no PID until it has.
fn input_due(state: &[u8]) -> Option<bool> {
    let mut words = state.split(u8::is_ascii_whitespace);
    match (words.next()?, words.next()) {
        (b"running" | b"paused", Some(pid)) if pid != b"0" => Some(true),
        (b"exited" | b"dead", _) => Some(false),
        _ => None,
    }
}

/// Gives the command this process's input, from a thread: it ends with us.
fn forward(mut to: std::process::ChildStdin) {
    std::thread::spawn(move || io::copy(&mut io::stdin().lock(), &mut to));
}

/// Runs the debug container with this process's terminal or pipes. The
/// session's exit code, or `None` when the container never started.
fn attach(plan: &Plan, helper: &Made, tty: bool) -> io::Result<Option<i32>> {
    let mut start = docker(&["start", "-a", "-i", helper.id()])?;
    // Without a terminal, a Ctrl-C would end docker itself, which then says 0:
    // ours passes it on. So it passes the input on too, held back until the
    // container runs: a join can be refused, and a snapshot still gets it.
    if !tty {
        apart(&mut start);
        start.stdin(Stdio::piped());
    }
    let mut child = spawn(&mut start)?;
    let mut held = child.stdin.take();
    let mut look = Instant::now();
    let mut interrupted = false;
    // Removing the container ends docker's attach, which then puts the
    // terminal back as it was.
    let status = supervise(&mut child, || {
        if held.is_some() && Instant::now() >= look {
            let state = bounded(&["container", "inspect", "--format", "{{.State.Status}} {{.State.Pid}}", helper.id()]);
            match input_due(&state.unwrap_or_default()) {
                Some(true) => held.take().into_iter().for_each(forward),
                Some(false) => held = None,
                None => {}
            }
            look = Instant::now() + Duration::from_millis(50);
        }
        if told_to_end().is_some() {
            helper.remove();
            return true;
        }
        // The command has `supervise`'s grace to finish in.
        if !tty && pending() == Some(INT) {
            interrupted = true;
            let _ = run_bounded(&["kill", "--signal", "INT", helper.id()]);
        }
        interrupted
    })?;
    if let Some(signal) = told_to_end() {
        return Ok(Some(128 + signal));
    }
    // `bounded`: the Ctrl-C that is pending ends any other docker command.
    if interrupted && bounded(&["container", "inspect", "--format", "{{.State.Running}}", helper.id()]).is_ok_and(|o| o.trim_ascii() == b"true") {
        return Ok(Some(128 + INT));
    }
    let code = exit_code(status);
    if code != 0 {
        match inspected(helper.id(), bounded(&["container", "inspect", helper.id()])) {
            // A Ctrl-C before the start stays pending: it is why.
            Ok(info) if never_started(&info, code) => return Ok(None),
            Err(_) if client::check_alive().is_err() => return Err(io::Error::other("Kiri's engine is gone: the session's end is not known")),
            _ => {}
        }
    }
    forget_int();
    // SIGKILL: what the kernel does to it when the target's PID 1 ends.
    if code == 137 && matches!(plan.mode, Mode::Join { .. }) {
        // The engine can learn of the target's end a moment after ours.
        for _ in 0..10 {
            if target_gone(&inspect_container(&plan.id), &plan.started) {
                say!("kiri: {} stopped during the session, which ends the debug container too", plan.name);
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    Ok(Some(told_to_end().map_or(code, |signal| 128 + signal)))
}

/// The snapshot to take when a join's target is no longer the running one
/// `old` was planned for, from a new inspect of it: a crash loop caught
/// running.
fn snapshot_instead(old: &Plan, info: io::Result<Value>) -> Option<Plan> {
    if !matches!(old.mode, Mode::Join { .. }) || !target_gone(&info, &old.started) {
        return None;
    }
    let info = info.ok()?;
    let new = plan(&info).ok()?;
    Some(Plan { mode: snapshot_of(&info, text(&info["State"]["Status"])), ..new })
}

/// What the word on the command line names.
#[derive(Debug, PartialEq)]
enum Found {
    Container(Value),
    Image(String),
}

/// A container first, also a stopped or a refused one; an image only when the
/// engine says there is no such container.
fn resolve(target: &Target, inspect: impl Fn(&str) -> io::Result<Value>) -> io::Result<Found> {
    match target {
        Target::Container(name) => inspect(name).map(Found::Container),
        Target::Image(reference) => Ok(Found::Image(reference.clone())),
        // No container's name has these, but for the slash docker writes first.
        Target::Word(word) if word.strip_prefix('/').unwrap_or(word).contains(['/', ':', '@']) => Ok(Found::Image(word.clone())),
        Target::Word(word) => match inspect(word) {
            Ok(info) => Ok(Found::Container(info)),
            Err(e) if e.to_string().contains("No such container") => Ok(Found::Image(word.clone())),
            Err(e) => Err(e),
        },
    }
}

/// A shell and `sleep` that run in any filesystem: the static busybox of Kiri's
/// toolbox, made now if it isn't there, whatever the session debugs with.
fn program() -> io::Result<Vec<u8>> {
    let toolbox = toolbox::ensure(false)?;
    let (name, label, age) = (random_name(), format!("{LABEL}=build"), format!("{MADE}={}", now()));
    let source = Made::Container(make(&["create", "--name", &name, "--label", &label, "--label", &age, "--entrypoint", "/bin/sh", &toolbox])?);
    let found = output(&["cp", &format!("{}:/bin/busybox.static", source.id()), "-"]).ok().and_then(|a| file_in(&a));
    check_signals()?;
    program_archive(&found.ok_or_else(|| io::Error::other("the toolbox has no static busybox: `kiri debug --rebuild` makes it anew"))?)
}

/// Writes `archive` into the container's `/`.
fn put(container: &str, archive: Vec<u8>) -> io::Result<()> {
    let mut cp = docker(&["cp", "-", &format!("{container}:/")])?;
    cp.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
    let mut cp = spawn(&mut cp)?;
    let mut stdin = cp.stdin.take().expect("piped");
    // From a thread: a cp that stops reading must not keep a signal waiting.
    let written = std::thread::spawn(move || stdin.write_all(&archive));
    finish(cp)?;
    written.join().unwrap_or(Ok(()))
}

/// What holds an image or a snapshot open for the debug container to join: its
/// holder is removed first, then the snapshot, which `_lock` keeps from another
/// session's `sweep` until then.
struct Held {
    holder: Made,
    _snapshot: Option<Made>,
    _lock: Lock,
}

/// A started holder of `from`, or why the engine could not start one.
fn holder(plan: &Plan, from: &str, archive: &[u8], volumes: bool) -> io::Result<Made> {
    let holder = Made::Container(make(&holder_args(plan, &random_name(), from, volumes))?);
    check_signals()?;
    if let Err(e) = put(holder.id(), archive.to_vec()) {
        // A mount that fails makes `cp` say less than a start does.
        return Err(output(&["start", holder.id()]).err().unwrap_or(e));
    }
    output(&["start", holder.id()])?;
    Ok(holder)
}

fn hold(plan: &Plan) -> io::Result<Held> {
    let name = random_name();
    let lock = Lock::new(&name);
    let snapshot = match plan.mode {
        Mode::Snapshot { .. } => {
            let labels = [format!("LABEL {LABEL}=snapshot"), format!("LABEL {MADE}={}", now()), format!("LABEL {LOCKED}={name}")];
            let mut args = vec!["commit", "--pause=false"];
            args.extend(labels.iter().flat_map(|label| ["--change", label]));
            args.push(&plan.id);
            // Not paused: the target is not running, and is left alone.
            Some(Made::Image(commit(&args)?))
        }
        _ => None,
    };
    check_signals()?;
    let archive = program()?;
    let from = snapshot.as_ref().map_or(plan.id.as_str(), Made::id);
    let held = holder(plan, from, &archive, true);
    let held = match (&plan.mode, held) {
        // A bind mount whose source is gone, say: the rest is still of use.
        (Mode::Snapshot { mounts, .. }, Err(e)) if !mounts.is_empty() && pending().is_none() => {
            say!("kiri: {}'s volumes can't be mounted, so it is opened without them ({}): {e}", plan.name, mounts.join(", "));
            holder(plan, from, &archive, false)
        }
        (_, held) => held,
    };
    let holder = held.map_err(|e| match e.to_string() {
        why if why.contains("/.kiri-debug") => io::Error::other(format!("{} has something of its own at /.kiri-debug, where what holds it open goes: {why}", plan.name)),
        _ => e,
    })?;
    Ok(Held { holder, _snapshot: snapshot, _lock: lock })
}

/// One debug container for `plan`, and its session: the exit code, or `None`
/// when it never started.
fn attempt(plan: &Plan, toolbox: &Toolbox, tty: bool, cmd: &[String]) -> io::Result<Option<i32>> {
    let held = match plan.mode {
        Mode::Join { .. } => None,
        _ => Some(hold(plan)?),
    };
    let subject = held.as_ref().map_or(plan.id.as_str(), |h| h.holder.id());
    let network = match &plan.mode {
        Mode::Join { on: Some(other), .. } => {
            let found = network_of(other, inspect_container)?;
            if found.is_none() {
                say!("kiri: the container whose network {} uses no longer runs: the session has no network", plan.name);
            }
            found
        }
        _ => Some(subject.to_owned()),
    };
    let name = random_name();
    // Declared first, so dropped last: after the container it speaks for.
    let _lock = Lock::new(&name);
    let helper = Made::Container(make(&create_args(plan, subject, network.as_deref(), &name, toolbox, tty, cmd))?);
    check_signals()?;
    if let Mode::Join { .. } = plan.mode {
        let env: Vec<u8> = plan.env.iter().flat_map(|e| e.bytes().chain([0])).collect();
        put(helper.id(), archive(&[(CONFIGURED, 0o400, Some(&env))])?)?;
    }
    attach(plan, &helper, tty)
}

/// Two lines a shell at a terminal is greeted with. `in-target` takes root.
fn banner(root: bool, changes: &str) {
    let runs = if root { "; `in-target CMD` runs one of its own programs" } else { "" };
    say!("kiri: the target's files are at /target{runs}\nkiri: {changes}");
}

/// `kiri debug` of a container or an image.
fn debug_local(options: &Options, tty: bool) -> io::Result<i32> {
    let mut plan = match resolve(&options.target, inspect_container)? {
        Found::Container(info) => plan(&info).map_err(io::Error::other)?,
        Found::Image(reference) => {
            if let Target::Word(word) = &options.target
                && image_id(word)?.is_none()
            {
                say!("kiri: no container or image here is named {word}: pulling it as an image");
            }
            Plan { id: image(&reference)?, image: reference.clone(), name: reference, mode: Mode::Image, env: Vec::new(), started: String::new() }
        }
    };
    let exposed = matches!(plan.mode, Mode::Join { exposed: true, .. });
    if exposed && !options.tools.is_empty() {
        return Err(io::Error::other(format!("{} is privileged, or has SYS_PTRACE or SYS_ADMIN: --tools would keep tools where it could change them. Run `pkg install` in the session", plan.name)));
    }
    let toolbox = match &options.toolbox {
        Some(reference) => Toolbox { image: image(reference)?, own: false, tools: None },
        None => {
            let image = toolbox::ensure(options.rebuild)?;
            if exposed {
                say!("kiri: {} is privileged, or has SYS_PTRACE or SYS_ADMIN, so it could change Kiri's volume of tools: it isn't mounted, and `pkg` installs for this session only", plan.name);
                Toolbox { image, own: true, tools: None }
            } else {
                toolbox::volume();
                if !options.tools.is_empty() {
                    toolbox::install(&image, &options.tools)?;
                }
                Toolbox { image, own: true, tools: Some(options.tools.clone()) }
            }
        }
    };
    // Kiri's shell greets for itself, and says what becomes of changes.
    let greets = tty && options.cmd.is_empty() && toolbox.own;
    let lost = if greets { "" } else { "; changes there are discarded" };
    let discarded = format!("debugging a snapshot of its filesystem, with its volumes read-only{lost}");
    match &plan.mode {
        Mode::Join { paused: true, .. } => say!("kiri: {} is paused: its processes are frozen", plan.name),
        Mode::Join { .. } => {}
        Mode::Snapshot { state, .. } => say!("kiri: {} is {state}: {discarded}\nkiri: copying its filesystem, which takes a while for a big one", plan.name),
        Mode::Image if greets => {}
        Mode::Image => say!("kiri: debugging the image {}{lost}", plan.name),
    }
    // Twice at most: a snapshot is never replaced.
    loop {
        if tty && options.cmd.is_empty() && !toolbox.own {
            banner(true, match plan.mode {
                Mode::Join { .. } => "changes there are the running container's own",
                _ => "changes there are discarded when the shell ends",
            });
        }
        let why = match attempt(&plan, &toolbox, tty, &options.cmd) {
            Ok(Some(code)) => return Ok(code),
            Ok(None) => io::Error::other("the debug container did not start"),
            Err(e) => e,
        };
        match snapshot_instead(&plan, inspect_container(&plan.id)) {
            Some(snapshot) if pending().is_none() => {
                say!("kiri: {} stopped or restarted before the debug container could join it: {discarded}", snapshot.name);
                plan = snapshot;
            }
            _ => return Err(why),
        }
    }
}

fn session(options: &Options) -> io::Result<i32> {
    let (stdin, stdout) = (io::stdin().is_terminal(), io::stdout().is_terminal());
    let tty = stdin && stdout;
    // A shell reads a script from a pipe; typed into without a terminal, it
    // would sit there showing nothing.
    if options.cmd.is_empty() && !tty && stdin {
        return Err(io::Error::other("a shell needs a terminal: don't redirect its output, or give a command after `--`"));
    }
    client::check_alive()?;
    #[cfg(windows)]
    crate::setup_win::heal_quietly();
    catch_signals();
    sweep();
    debug_local(options, tty)
}

/// `kiri debug`; returns the process's exit code.
pub fn run(args: &[String]) -> i32 {
    let options = match parse(args) {
        Ok(Parsed::Help) => {
            println!("{USAGE}");
            return 0;
        }
        Ok(Parsed::Run(options)) => options,
        Err(why) => {
            say!("kiri: {why}\n{USAGE}");
            return FAILED;
        }
    };
    let result = session(&options);
    match result {
        Ok(code) => code,
        Err(_) if pending().is_some() => {
            say!("kiri: interrupted");
            128 + pending().unwrap_or(INT)
        }
        Err(e) => {
            #[cfg(unix)]
            crate::diag::warn!("command failed", command = "debug", error = e);
            say!("kiri: {e}");
            FAILED
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    pub(super) fn words(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    fn run_of(v: &[&str]) -> Options {
        match parse(&words(v)) {
            Ok(Parsed::Run(o)) => o,
            other => panic!("{v:?}: {other:?}"),
        }
    }

    const ID: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn info(status: &str) -> Value {
        json!({
            "Id": ID, "Name": "/web",
            "State": {"Status": status},
            "HostConfig": {"PidMode": "", "Privileged": false, "SecurityOpt": null},
            "Config": {"Labels": {}},
            "AppArmorProfile": "",
        })
    }

    fn image_plan() -> Plan {
        Plan { id: format!("sha256:{ID}"), name: "nginx:alpine".into(), mode: Mode::Image, env: Vec::new(), started: String::new(), image: "nginx:alpine".into() }
    }

    fn has(args: &[String], pair: [&str; 2]) -> bool {
        args.windows(2).any(|w| w == pair)
    }

    /// Another's toolbox: no volume of tools.
    fn toolbox(image: &str) -> Toolbox {
        Toolbox { image: image.into(), own: false, tools: None }
    }

    #[test]
    fn only_kiris_shell_at_a_terminal_is_told_of_its_session() {
        let own = Toolbox { image: "img".into(), own: true, tools: None };
        let told = |toolbox: &Toolbox, tty: bool, cmd: &[String]| {
            let args = create_args(&image_plan(), ID, None, "h", toolbox, tty, cmd);
            let shells = ["KIRI_DEBUG_MODE=", "KIRI_DEBUG_KIND=", "KIRI_DEBUG_IMAGE=", "KIRI_DEBUG_GREET="];
            args.into_iter().filter(|a| shells.iter().any(|name| a.starts_with(name))).collect::<Vec<_>>()
        };
        assert_eq!(told(&own, true, &[]), words(&["KIRI_DEBUG_MODE=copy", "KIRI_DEBUG_KIND=image", "KIRI_DEBUG_IMAGE=nginx:alpine", "KIRI_DEBUG_GREET=1"]));
        for (toolbox, tty, cmd) in [(&own, false, &[][..]), (&own, true, &["ls".to_owned()][..]), (&toolbox("img"), true, &[][..])] {
            assert!(told(toolbox, tty, cmd).is_empty());
        }
        // An id says nothing to a person, and no name breaks out of its line.
        let shown = |image: &str| shell_env("container", image, true, false)[2].clone();
        assert_eq!(shown(&format!("sha256:{ID}")), "KIRI_DEBUG_IMAGE=");
        assert_eq!(shown("a\n$(b)"), format!("KIRI_DEBUG_IMAGE={}", sanitise("a\n$(b)")));
    }

    #[test]
    fn tools_are_named_one_by_one_and_only_for_kiris_toolbox() {
        let o = run_of(&["--tools", "rg", "--tools=node@22", "--tools", "cargo:eza", "web"]);
        assert_eq!(o.tools, words(&["rg", "node@22", "cargo:eza"]));
        assert!(run_of(&["web", "--", "x", "--tools", "rg"]).tools.is_empty());
        for bad in [
            &["--tools"][..],
            &["--tools=", "web"],
            &["--tools", "-y", "web"],
            &["--tools", "rg fd", "web"],
            &["--tools", "rg,fd", "web"],
            &["--tools", "a*", "web"],
            &["--tools", "$(x)", "web"],
            &["--tools", "rg", "--toolbox", "alpine", "web"],
        ] {
            assert!(parse(&words(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn only_an_image_without_a_name_is_swept() {
        let id = format!("sha256:{ID}");
        assert_eq!(untagged(&format!("{id} <none>")), Some(id.as_str()));
        for kept in [format!("{id} kiri.invalid/debug-toolbox"), "warning: <none>".into(), String::new()] {
            assert_eq!(untagged(&kept), None, "{kept}");
        }
    }

    #[test]
    fn the_command_line_splits_at_the_first_double_dash() {
        let o = run_of(&["web"]);
        assert_eq!((o.toolbox, o.rebuild, o.target, o.cmd), (None, false, Target::Word("web".into()), Vec::new()));
        let o = run_of(&["web", "--", "ls", "--help", "-h", "--", "--toolbox", "x"]);
        assert_eq!(o.cmd, words(&["ls", "--help", "-h", "--", "--toolbox", "x"]));
        assert_eq!(o.toolbox, None);
        assert!(run_of(&["web", "--"]).cmd.is_empty());
        for toolbox in [&["--toolbox", "alpine:3", "web"][..], &["--toolbox=alpine:3", "web"], &["web", "--toolbox", "alpine:3"]] {
            assert_eq!(run_of(toolbox).toolbox.as_deref(), Some("alpine:3"), "{toolbox:?}");
        }
        assert!(run_of(&["--rebuild", "web"]).rebuild);
        for help in [&["-h"][..], &["--help"], &["web", "--help"], &["--bogus", "-h", "--", "x"]] {
            assert_eq!(parse(&words(help)), Ok(Parsed::Help), "{help:?}");
        }
        for bad in [
            &[][..],
            &[""],
            &["--", "web"],
            &["web", "ls"],
            &["--privileged", "web"],
            &["-web"],
            &["--toolbox"],
            &["--toolbox="],
            &["--toolbox", "--", "web"],
            &["--toolbox=-x", "web"],
            &["--toolbox", "a b", "web"],
            &["--platform", "linux/arm64", "web"],
            &["--rebuild=x", "web"],
            &["--rebuild", "--toolbox", "alpine", "web"],
        ] {
            assert!(parse(&words(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_target_is_a_word_or_says_what_it_is() {
        assert_eq!(run_of(&["container://web"]).target, Target::Container("web".into()));
        assert_eq!(run_of(&["image://ghcr.io/a/b:1"]).target, Target::Image("ghcr.io/a/b:1".into()));
        assert_eq!(run_of(&["nginx:alpine"]).target, Target::Word("nginx:alpine".into()));
        for bad in ["container://", "image://", "image://-x", "container://-f"] {
            assert!(parse(&words(&[bad])).is_err(), "{bad}");
        }
        assert!(USAGE.contains("container://NAME and image://REF"), "{USAGE}");
    }

    #[test]
    fn a_word_is_a_container_first_and_an_image_only_when_there_is_none() {
        let no_such = |name: &str| Err::<Value, _>(io::Error::other(format!("No such container: {name}")));
        let found = |_: &str| Ok(info("exited"));
        let never = |_: &str| -> io::Result<Value> { panic!("no container is asked for") };
        let word = |w: &str| Target::Word(w.into());
        assert_eq!(resolve(&word("web"), found).unwrap(), Found::Container(info("exited")));
        assert_eq!(resolve(&word("web"), no_such).unwrap(), Found::Image("web".into()));
        // Any other failure stops: it is no reason to debug something else.
        for why in ["Kiri is not running", "multiple containers match id prefix", "permission denied"] {
            let failed = resolve(&word("web"), |_| Err(io::Error::other(why)));
            assert_eq!(failed.unwrap_err().to_string(), why);
        }
        for reference in ["nginx:alpine", "ghcr.io/a/b", "sha256:abc", "a@sha256:abc"] {
            assert_eq!(resolve(&word(reference), never).unwrap(), Found::Image(reference.into()), "{reference}");
        }
        assert_eq!(resolve(&Target::Image("web".into()), never).unwrap(), Found::Image("web".into()));
        let container = Target::Container("web".into());
        assert_eq!(resolve(&container, found).unwrap(), Found::Container(info("exited")));
        assert!(resolve(&container, no_such).is_err(), "container:// is never an image");
    }

    #[test]
    fn only_a_file_is_taken_from_the_toolbox_as_the_holders_program() {
        let cp = |kind: tar::EntryType| {
            let mut tar = tar::Builder::new(Vec::new());
            let mut h = tar::Header::new_gnu();
            h.set_entry_type(kind);
            h.set_size(3);
            tar.append_data(&mut h, "busybox.static", &b"ELF"[..]).unwrap();
            tar.into_inner().unwrap()
        };
        assert_eq!(file_in(&cp(tar::EntryType::Regular)).as_deref(), Some(&b"ELF"[..]));
        // A link names another file: not copied as if it were one.
        assert_eq!(file_in(&cp(tar::EntryType::Symlink)), None);
        assert_eq!(file_in(b""), None);
    }

    #[test]
    fn a_target_that_could_reach_the_sessions_processes_is_told_apart() {
        assert!(exposed(&json!({"Privileged": true})));
        for cap in ["ALL", "SYS_PTRACE", "CAP_SYS_PTRACE", "sys_admin", "Cap_Sys_Admin", " sys_ptrace ", "\tCAP_ALL\n"] {
            assert!(exposed(&json!({"CapAdd": [cap]})), "{cap}");
        }
        for host in [json!({}), json!({"Privileged": false, "CapAdd": ["NET_ADMIN", "SYS_CHROOT"]})] {
            assert!(!exposed(&host), "{host}");
        }
    }

    #[test]
    fn an_untagged_image_stays_while_the_session_of_its_lock_runs() {
        let now = 10_000;
        for made in ["1", "9999"] {
            let labels = format!("{made} kiri-debug-0123\n");
            assert!(abandoned(&labels, now, |_| Some(false)) && !abandoned(&labels, now, |_| Some(true)), "{made}");
        }
        // No lock to ask, or a name that isn't one of ours: by age.
        assert!(abandoned("1 kiri-debug-0123", now, |_| None) && !abandoned("9999 kiri-debug-0123", now, |_| None));
        for labels in ["1", "1 ../elsewhere"] {
            assert!(abandoned(labels, now, |_| panic!("no lock is asked for")), "{labels}");
        }
    }

    fn security(v: &Value) -> Vec<String> {
        match plan(v).unwrap().mode {
            Mode::Join { security, .. } | Mode::Snapshot { security, .. } => security,
            Mode::Image => panic!("a container"),
        }
    }

    #[test]
    fn the_debug_container_takes_the_targets_apparmor_profile() {
        let asked = |profile: &str, privileged: bool, opts: &[&str]| {
            let mut v = info("running");
            v["AppArmorProfile"] = json!(profile);
            v["HostConfig"]["Privileged"] = json!(privileged);
            v["HostConfig"]["SecurityOpt"] = json!(opts);
            apparmor_of(&v)
        };
        let unconfined = Some("unconfined".to_owned());
        assert_eq!(asked("", false, &[]), None);
        assert_eq!(asked("kiri-default", false, &[]), None);
        assert_eq!(asked("unconfined", false, &[]), unconfined);
        assert_eq!(asked("my-profile", false, &[]).as_deref(), Some("my-profile"));
        // None reported: the last option wins, and only then --privileged.
        assert_eq!(asked("", true, &[]), unconfined);
        assert_eq!(asked("", false, &["apparmor:unconfined"]), unconfined);
        assert_eq!(asked("", false, &["apparmor=unconfined", "apparmor=my-profile"]).as_deref(), Some("my-profile"));
        assert_eq!(asked("", false, &["apparmor=my-profile", "apparmor=unconfined"]), unconfined);
        assert_eq!(asked("", false, &["apparmor=unconfined", "apparmor="]), None);
        assert_eq!(asked("", true, &["apparmor=kiri-default"]), None);
        // The profile the engine reports wins.
        assert_eq!(asked("kiri-default", true, &["apparmor=unconfined"]), None);
        let mut v = info("running");
        v["AppArmorProfile"] = json!("my-profile");
        assert!(has(&create_args(&plan(&v).unwrap(), ID, None, "h", &toolbox("img"), true, &[]), ["--security-opt", "apparmor=my-profile"]));
        // A stopped one's holder has it too.
        v["State"]["Status"] = json!("exited");
        assert!(has(&holder_args(&plan(&v).unwrap(), "h", "img", true), ["--security-opt", "apparmor=my-profile"]));
    }

    #[test]
    fn the_debug_container_takes_the_targets_selinux_labels() {
        let mut v = info("running");
        v["ProcessLabel"] = json!("system_u:system_r:container_t:s0:c12,c34");
        let want = ["label=user:system_u", "label=role:system_r", "label=type:container_t", "label=level:s0:c12,c34"];
        assert_eq!(security(&v), want);
        let args = create_args(&plan(&v).unwrap(), ID, None, "h", &toolbox("img"), true, &[]);
        assert!(want.iter().all(|o| has(&args, ["--security-opt", o])), "{args:?}");
        // Without a label: none for a target that runs without one.
        assert!(security(&info("running")).is_empty());
        for (field, value) in [("IpcMode", json!("host")), ("SecurityOpt", json!(["label=disable"])), ("SecurityOpt", json!(["label:disable"]))] {
            let mut v = info("running");
            v["HostConfig"][field] = value;
            assert_eq!(security(&v), ["label=disable"], "{field}");
        }
        let mut v = info("exited");
        v["HostConfig"]["Privileged"] = json!(true);
        assert_eq!(security(&v), ["apparmor=unconfined", "label=disable"]);
    }

    #[test]
    fn targets_that_would_mislead_are_refused() {
        let refused = |v: &Value| plan(v).unwrap_err();
        let mut v = info("running");
        v["HostConfig"]["PidMode"] = json!("host");
        assert!(refused(&v).contains("host's PID namespace"));
        v["HostConfig"]["PidMode"] = json!(format!("container:{ID}"));
        assert!(refused(&v).contains("another container's PID namespace"));
        // Stopped, its own filesystem is what gets snapshotted.
        v["State"]["Status"] = json!("exited");
        assert!(plan(&v).is_ok());
        let mut v = info("running");
        v["Name"] = json!("/kiri-plugin-x-1");
        assert!(refused(&v).contains("plugin"));
        // Renamed, its label still says what it is.
        let mut v = info("running");
        v["Config"]["Labels"]["kiri.plugin"] = json!("acme");
        assert!(refused(&v).contains("plugin"));
        let mut v = info("exited");
        v["Config"]["Labels"][LABEL] = json!(ID);
        assert!(refused(&v).contains("debug session"));
        // A container someone runs of the toolbox is theirs.
        v["Config"]["Labels"][LABEL] = json!("");
        assert!(plan(&v).is_ok());
        for status in ["dead", "removing"] {
            assert!(refused(&info(status)).contains(status));
        }
        let mut v = info("running");
        v["Id"] = json!("--help");
        assert!(plan(&v).is_err());
    }

    #[test]
    fn a_name_is_made_safe_for_the_prompt() {
        assert_eq!(sanitise("ghcr.io/a/b_c-d:1@sha256:ff"), "ghcr.io/a/b_c-d:1@sha256:ff");
        assert_eq!(sanitise("a$(id)`x`'\"\\ \n"), "a__id__x______");
    }

    #[test]
    fn only_a_killed_sessions_containers_are_swept() {
        let line = |name: &str, state: &str, made: &str| format!("{ID} {name} {state} {made} build");
        let now = 10_000;
        for (state, made, swept) in [
            ("exited", "9999", true),
            ("dead", "", true),
            // Between a create and its start.
            ("created", "9999", false),
            ("created", "9000", true),
            ("created", "", false),
            ("running", "1", false),
            ("paused", "1", false),
            ("removing", "1", false),
        ] {
            let line = line("kiri-debug-0123456789ab", state, made);
            assert_eq!(leftover(&line, now, |_| None).is_some(), swept, "{state} {made:?}");
            // A live session still has to read how its own ended.
            assert_eq!(leftover(&line, now, |_| Some(true)), None, "{state} {made:?}");
        }
        // A shell still running when its kiri is gone, however young.
        let running = line("kiri-debug-0123456789ab", "running", "9999");
        let found = leftover(&running, now, |name| (name == "kiri-debug-0123456789ab").then_some(false));
        assert_eq!(found, Some(Leftover { id: ID, name: "kiri-debug-0123456789ab", running: true }));
        // Someone's own: another name, or one like ours that says nothing of
        // what it is for (a container of the toolbox).
        for name in ["quiet_turing", "kiri-debug-mine", "kiri-debug-0123456789ab-mine"] {
            assert_eq!(leftover(&line(name, "exited", "1"), now, |_| Some(false)), None, "{name}");
        }
        for unsaid in [format!("{ID} kiri-debug-0123456789ab exited 1 "), format!("{ID} kiri-debug-0123456789ab running  ")] {
            assert_eq!(leftover(&unsaid, now, |_| Some(false)), None, "{unsaid}");
        }
        assert_eq!(leftover("", now, |_| Some(false)), None);
        assert!(is_old("9940", now) && !is_old("9941", now) && !is_old("x", now));
    }

    #[test]
    fn only_a_gone_sessions_lock_file_is_swept() {
        let dir = std::env::temp_dir().join(random_name());
        std::fs::create_dir(&dir).unwrap();
        let old = SystemTime::now() - Duration::from_secs(3600);
        let file = |name: &str| {
            let file = File::create(dir.join(format!("{name}.lock"))).unwrap();
            file.set_modified(old).unwrap();
            file
        };
        let (gone, held, young, used) = ("kiri-debug-00000000000a", "kiri-debug-00000000000b", "kiri-debug-00000000000c", "kiri-debug-00000000000d");
        // The build lock stays.
        let kept = [BUILDING, "other"];
        for name in kept.iter().chain(&[gone, used]) {
            file(name);
        }
        let lock = file(held);
        lock.try_lock().unwrap();
        file(young).set_modified(SystemTime::now()).unwrap();
        sweep_locks(&dir, &format!("web\n{used}\n"));
        let exists = |name: &str| dir.join(format!("{name}.lock")).exists();
        assert!(!exists(gone));
        for name in kept.iter().chain(&[held, young, used]) {
            assert!(exists(name), "{name}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_session_is_gone_once_its_lock_is_free() {
        let name = random_name();
        assert_eq!(locked(&name), None);
        let lock = Lock::new(&name);
        assert!(lock.0.is_some() && locked(&name) == Some(true));
        drop(lock);
        assert!(locked(&name).is_none() && !lock_path(&name).exists());
        // Killed: the file stays and the system lets go.
        let mut lock = Lock::new(&name);
        drop(lock.0.take());
        assert_eq!(locked(&name), Some(false));
    }

    #[test]
    fn docker_errors_lose_their_prefixes() {
        assert_eq!(complaint(b"Error response from daemon: No such container: x\n").as_deref(), Some("No such container: x"));
        assert_eq!(complaint(b" \n"), None);
        assert_eq!(complaint(b"Error response from daemon: no such mount\nError: failed to start containers: ab12\n").as_deref(), Some("no such mount"));
    }

    #[test]
    fn only_an_id_is_removed() {
        assert!(is_id(ID) && is_id(&format!("sha256:{ID}")));
        for no in ["", "sha256:", "kiri-debug-0123456789ab", "cafe\nbabe", "-f", "Flag --pause has been deprecated"] {
            assert!(!is_id(no), "{no:?}");
        }
    }

    #[test]
    fn a_refused_start_is_told_from_a_command_that_failed() {
        let state = |running: bool, started: &str, error: &str, code: i32| json!({"State": {"Running": running, "StartedAt": started, "Error": error, "ExitCode": code}});
        let (never, then) = ("0001-01-01T00:00:00Z", "2026-01-02T03:04:05Z");
        assert!(never_started(&state(false, never, "", 0), 1));
        assert!(never_started(&state(false, then, "no such file", 127), 127));
        // Kiri's: a start time, no error, a code `docker start` didn't end with.
        assert!(never_started(&state(false, then, "", 128), 1));
        // What ran, whatever it printed.
        for code in [1, 7, 125, 137] {
            assert!(!never_started(&state(false, then, "", code), code), "{code}");
        }
        // Detached from, or its stream lost: it runs.
        assert!(!never_started(&state(true, then, "", 0), 1));
    }

    #[test]
    fn held_input_waits_for_a_debug_container_that_really_runs() {
        assert_eq!(input_due(b"running 4242\n"), Some(true));
        assert_eq!(input_due(b"paused 7\n"), Some(true));
        // Said to run before its join, which can still be refused.
        for wait in [&b"running 0\n"[..], b"created 0", b"restarting 0", b""] {
            assert_eq!(input_due(wait), None, "{wait:?}");
        }
        assert_eq!(input_due(b"exited 0\n"), Some(false));
    }

    #[test]
    fn a_targets_end_is_seen() {
        let state = |status: &str, started: &str| Ok(json!({"State": {"Status": status, "StartedAt": started}}));
        for alive in ["running", "paused"] {
            assert!(!target_gone(&state(alive, "a"), "a"), "{alive}");
        }
        for gone in [state("exited", "a"), state("restarting", "a"), state("running", "b"), Err(io::Error::other("No such container: web"))] {
            assert!(target_gone(&gone, "a"), "{gone:?}");
        }
        assert!(!target_gone(&Err(io::Error::other("Kiri is not running")), "a"));
    }

    #[test]
    fn a_ctrl_c_is_forgotten_and_never_hides_a_hang_up() {
        // The one test that touches the signals' record.
        note(INT);
        assert_eq!((pending(), told_to_end()), (Some(INT), None));
        forget_int();
        assert_eq!(pending(), None);
        for end in [HUP, TERM] {
            note(end);
            note(INT);
            forget_int();
            assert_eq!(told_to_end(), Some(end));
            PENDING.store(0, Ordering::SeqCst);
        }
    }

    #[test]
    fn a_join_whose_target_stopped_or_restarted_becomes_a_snapshot() {
        let at = |status: &str, started: &str| {
            let mut v = info(status);
            v["State"]["StartedAt"] = json!(started);
            v
        };
        let old = plan(&at("running", "a")).unwrap();
        for (status, started) in [("exited", "a"), ("restarting", "a"), ("running", "b")] {
            let new = snapshot_instead(&old, Ok(at(status, started))).map(|p| p.mode);
            assert_eq!(new, Some(Mode::Snapshot { state: status.into(), security: Vec::new(), mounts: Vec::new() }), "{status}");
        }
        // Still the target it was planned for: the start failed by itself.
        for status in ["running", "paused"] {
            assert_eq!(snapshot_instead(&old, Ok(at(status, "a"))), None);
        }
        assert_eq!(snapshot_instead(&old, Err(io::Error::other("No such container: web"))), None);
        // A snapshot is taken once, and an image's holder is not replaced.
        let snapshot = plan(&at("exited", "a")).unwrap();
        assert_eq!(snapshot_instead(&snapshot, Ok(at("running", "b"))), None);
        assert_eq!(snapshot_instead(&image_plan(), Err(io::Error::other("No such container: x"))), None);
    }

    /// Runs one of the scripts, its files moved under `dir`: (out, err).
    #[cfg(unix)]
    pub(super) fn sh(dir: &std::path::Path, script: &str, args: &[&str], env: &[(&str, &str)], input: &str) -> (String, String) {
        let at = dir.display();
        let script = script
            .replace("/tmp/kiri-bin", &format!("{at}/kiri-bin"))
            .replace("/usr/local/bin", &format!("{at}/bin"))
            .replace("/target", &format!("{at}/target"));
        let mut child = Command::new("/bin/sh")
            .args(["-c", &script, "kiri-debug"])
            .args(args)
            .env("KIRI_DEBUG_ROOT", "/")
            .env("KIRI_DEBUG_TARGET", "web")
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        (String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
    }

    #[cfg(unix)]
    pub(super) fn scripts_folder() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(random_name());
        std::fs::create_dir(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    fn stub_program(at: &std::path::Path, script: &str) {
        std::fs::write(at, script).unwrap();
        std::fs::set_permissions(at, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_prelude_keeps_a_piped_session_clean_and_starts_in_target() {
        let dir = scripts_folder();
        let (out, err) = sh(&dir, PRELUDE, &[], &[], "echo piped-$((6*7))\n");
        assert_eq!((out.as_str(), err.as_str()), ("piped-42\n", ""));
        assert_eq!(std::fs::read_link(dir.join("target")).unwrap().to_str(), Some("/"));
        let (out, _) = sh(&dir, PRELUDE, &["sh", "-c", "echo \"$PS1|$PROMPT_COMMAND\"; command -v in-target"], &[], "");
        let prompt = "[kiri debug web] \\w \\$ ";
        assert_eq!(out, format!("{prompt}|PS1='{prompt}'\n{}/bin/in-target\n", dir.display()));
        // 256 colours for a terminal's default; a toolbox's own choice stays.
        for (term, then) in [("xterm", "xterm-256color"), ("vt100", "vt100")] {
            let (out, _) = sh(&dir, PRELUDE, &["sh", "-c", "echo $TERM"], &[("TERM", term)], "");
            assert_eq!(out.trim_end(), then);
        }
        // A shell starts in /target; a command where the toolbox does.
        let (out, _) = sh(&dir, PRELUDE, &[], &[], "pwd -L\n");
        assert_eq!(out, format!("{}/target\n", dir.display()));
        let (out, _) = sh(&dir, PRELUDE, &["sh", "-c", "pwd -P"], &[], "");
        assert_ne!(out, "/\n");
        let (out, err) = sh(&dir, PRELUDE, &["echo", "on"], &[("KIRI_DEBUG_ROOT", "/kiri-no-such-root")], "");
        assert_eq!(out, "on\n");
        assert!(err.contains("security policy"), "{err}");
        // What --tools asked for comes back first, out of the command's way.
        stub_program(&dir.join("bin/pkg"), "#!/bin/sh\necho \"pkg $*\"\n");
        let (out, err) = sh(&dir, PRELUDE, &["echo", "on"], &[("KIRI_DEBUG_TOOLS", "rg node@22")], "");
        assert_eq!((out.as_str(), err.as_str()), ("on\n", "pkg restore rg node@22\n"));
        // An empty /target of the toolbox's own gives way; a full one stays.
        std::fs::remove_file(dir.join("target")).unwrap();
        std::fs::create_dir(dir.join("target")).unwrap();
        sh(&dir, PRELUDE, &["true"], &[], "");
        assert!(dir.join("target").is_symlink());
        std::fs::remove_file(dir.join("target")).unwrap();
        std::fs::create_dir_all(dir.join("target/theirs")).unwrap();
        sh(&dir, PRELUDE, &["true"], &[], "");
        assert!(!dir.join("target").is_symlink() && std::fs::read_dir(dir.join("target")).unwrap().count() == 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `in-target` as the prelude writes it, what it reads of the system under
    /// `dir`, with a `static` busybox that only runs what it is given.
    #[cfg(unix)]
    fn in_target(dir: &std::path::Path) -> String {
        let at = dir.display();
        assert!(PRELUDE.contains(CONFIGURED));
        let script = PRELUDE.split_once("<<'EOF'").unwrap().1.split_once('\n').unwrap().1.split_once("\nEOF\n").unwrap().0;
        let script = script
            .replace("/bin/busybox.static", &format!("{at}/static"))
            .replace("/usr/sbin/capsh", &format!("{at}/capsh"))
            .replace("/lib/ld-musl-*.so.1", &format!("{at}/ld"))
            .replace("/proc/1/environ", &format!("{at}/environ"))
            .replace(CONFIGURED, &format!("{at}/configured"));
        std::fs::write(dir.join("in-target"), script).unwrap();
        dir.join("in-target").display().to_string()
    }

    #[cfg(unix)]
    #[test]
    fn in_target_gives_the_targets_environment_and_takes_none_of_it_in() {
        // Without capsh, as in another toolbox: the static busybox's chroot.
        let dir = scripts_folder();
        let file = in_target(&dir);
        stub_program(&dir.join("static"), "#!/bin/sh\n[ $1 != env ] || exec \"$@\"\necho \"$1 $2\"\nshift 2\nexec \"$@\"\n");
        // `env` would take what starts with `-` for an option.
        std::fs::write(dir.join("environ"), "PATH=/usr/bin:/bin\0A=b c\0A=second\0M=1\n$(echo run)\0LD_X=y\0not-an-assignment\0-u=PATH\0--x=1\0a-b=1\0").unwrap();
        let (out, err) = sh(&dir, "exec sh \"$0x\" \"$@\"".replace("$0x", &file).as_str(), &["/usr/bin/env"], &[("OURS", "1")], "");
        let mut lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.remove(0), "chroot /", "{err}");
        // The stand-in for chroot is a shell, which adds its own.
        lines.retain(|l| !l.starts_with("PWD=") && !l.starts_with("SHLVL="));
        lines.sort_unstable();
        // Exactly the target's, multi-line values whole, the first of two names.
        assert_eq!(lines, ["$(echo run)", "A=b c", "LD_X=y", "M=1", "PATH=/usr/bin:/bin"]);
        // A process title written over the environment: the configured one.
        std::fs::write(dir.join("environ"), "nginx: master process\0\0\0").unwrap();
        std::fs::write(dir.join("configured"), "PATH=/usr/bin:/bin\0DECLARED=yes\0").unwrap();
        let read = |dir: &std::path::Path| {
            let (out, _) = sh(dir, &format!("exec sh {file} /usr/bin/env"), &[], &[], "");
            let mut lines: Vec<String> = out.lines().skip(1).filter(|l| !l.starts_with("PWD=") && !l.starts_with("SHLVL=")).map(str::to_owned).collect();
            lines.sort_unstable();
            lines
        };
        assert_eq!(read(&dir), ["DECLARED=yes", "PATH=/usr/bin:/bin"]);
        // Neither: a shell's usual PATH.
        std::fs::remove_file(dir.join("configured")).unwrap();
        assert_eq!(read(&dir), ["PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"]);
        // At a terminal TERM is the session's, not what the target was started with.
        std::fs::write(dir.join("environ"), "PATH=/usr/bin:/bin\0TERM=theirs\0").unwrap();
        assert_eq!(read(&dir), ["PATH=/usr/bin:/bin", "TERM=theirs"]);
        let piped = std::fs::read_to_string(&file).unwrap();
        let typed = piped.replace("{ [ -t 0 ] || [ -t 1 ]; } && _kiri_tty=1", "_kiri_tty=1");
        assert_ne!(typed, piped);
        std::fs::write(&file, typed).unwrap();
        let (out, _) = sh(&dir, &format!("exec sh {file} /usr/bin/env"), &[], &[("TERM", "ours")], "");
        assert!(out.contains("TERM=ours\n") && !out.contains("theirs"), "{out}");
        std::fs::write(&file, piped).unwrap();
        std::fs::write(dir.join("environ"), "PATH=/usr/bin:/bin\0").unwrap();
        // NAME=VALUE before the command, as `env` takes them, over the target's.
        std::fs::write(dir.join("environ"), "PATH=/usr/bin:/bin\0A=theirs\0").unwrap();
        let ran = |script: &str| {
            let (out, err) = sh(&dir, script, &[], &[], "");
            let mut lines: Vec<String> = out.lines().skip(1).filter(|l| !l.starts_with("PWD=") && !l.starts_with("SHLVL=")).map(str::to_owned).collect();
            lines.sort_unstable();
            assert!(err.is_empty(), "{err}");
            lines
        };
        assert_eq!(ran(&format!("exec sh {file} A=1 'B=x  $y' /usr/bin/env")), ["A=1", "B=x  $y", "PATH=/usr/bin:/bin"]);
        // In Kiri's shell, what was set or changed since it noted what there was,
        // and nothing else of its own.
        std::fs::write(dir.join("base"), "SAME=1\0CHANGED=old\0EMPTY=\0").unwrap();
        let since =
            format!("exec env -i PATH=\"$PATH\" KIRI_DEBUG_ROOT=/ KIRI_DEBUG_BASE={}/base SAME=1 CHANGED='new  *' EMPTY= NEW= LD_LIBRARY_PATH=/x COLUMNS=80 sh {file} /usr/bin/env", dir.display());
        assert_eq!(ran(&since), ["A=theirs", "CHANGED=new  *", "NEW=", "PATH=/usr/bin:/bin"]);
        // One named as a variable of the script's own arrives as it was set.
        let theirs =
            "pass v now base set_v s c ld f p tty here first prog name code dir dirs rest done links part to why own chroot".split(' ').map(|name| format!("{name}=their-{name}")).collect::<Vec<_>>();
        let named = since.replace("COLUMNS=80", &theirs.join(" "));
        let mut want: Vec<String> = ["A=theirs", "CHANGED=new  *", "NEW=", "PATH=/usr/bin:/bin"].map(str::to_owned).into_iter().chain(theirs).collect();
        want.sort_unstable();
        assert_eq!(ran(&named), want);
        // And the script has no other names than `_kiri_…` to set.
        let script = std::fs::read_to_string(&file).unwrap();
        let ident = |name: &&str| name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        for line in script.lines().filter(|line| !line.trim_start().starts_with('#')) {
            let words: Vec<&str> = line.split([' ', ';', '(', ')', '{', '"']).filter(|word| !word.is_empty()).collect();
            let assigned = words.iter().filter_map(|word| word.split_once('=')).map(|(name, _)| name);
            let looped = words.windows(2).filter(|two| two[0] == "for" || two[0] == "-A").map(|two| two[1]);
            let read = words.windows(2).filter(|two| two[0] == "''" && words.contains(&"read")).map(|two| two[1]);
            for name in assigned.chain(looped).chain(read).filter(ident) {
                assert!(name.starts_with("_kiri_") || ["PATH", "TERM", "IFS"].contains(&name), "{name}: {line}");
            }
        }
        std::fs::write(dir.join("environ"), "PATH=/usr/bin:/bin\0").unwrap();
        // Standard input and the exit code are the command's.
        let (out, _) = sh(&dir, &format!("exec sh {file} sh -c 'cat; exit 7'; "), &[], &[], "typed\n");
        assert_eq!(out, "chroot /\ntyped\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn in_target_runs_only_what_the_target_has_and_without_this_containers_reach() {
        use std::os::unix::fs::symlink;
        let dir = scripts_folder();
        let root = dir.join("root");
        let bin = root.join("usr/bin");
        std::fs::create_dir_all(&bin).unwrap();
        stub_program(&bin.join("app"), "");
        std::fs::write(bin.join("data"), "").unwrap();
        // The last three lead to what only the toolbox has, or nowhere.
        for (link, to) in [("absolute", "/usr/bin/app"), ("relative", "../bin/app"), ("outside", "/bin/sh"), ("above", "../../../../../../../../bin/sh"), ("loop", "loop")] {
            symlink(to, bin.join(link)).unwrap();
        }
        let file = in_target(&dir);
        std::fs::write(dir.join("environ"), "PATH=/usr/bin\0").unwrap();
        stub_program(&dir.join("static"), "#!/bin/sh\nexec \"$@\"\n");
        stub_program(&dir.join("capsh"), "");
        // The loader: how the target's sh answers is in `probe`.
        stub_program(&dir.join("ld"), &format!("#!/bin/sh\ncase \"$*\" in *'exit 42') . {}/probe ;; esac\necho \"$*\"\n", dir.display()));
        std::fs::write(dir.join("probe"), "exit 42").unwrap();
        let run = |name: &str| sh(&dir, &format!("sh {file} \"$@\"; echo $?"), &[name, "a b"], &[("KIRI_DEBUG_ROOT", &root.display().to_string())], "").0;
        let want = |prog: &str| format!("--preload  --library-path /lib:/usr/lib {0}/capsh --inh= --chroot={0}/root --drop=cap_sys_ptrace,cap_sys_chroot --shell={prog} -- a b\n0\n", dir.display());
        for (name, prog) in [("app", "/usr/bin/app"), ("absolute", "/usr/bin/absolute"), ("relative", "/usr/bin/relative"), ("/usr/bin/app", "/usr/bin/app")] {
            assert_eq!(run(name), want(prog), "{name}");
        }
        for (name, code) in [("outside", "127\n"), ("above", "127\n"), ("loop", "127\n"), ("sh", "127\n"), ("data", "126\n"), ("/usr", "126\n")] {
            assert_eq!(run(name), code, "{name}");
        }
        // A relative one is the folder's it is typed in, under the target's files.
        let inside = format!("cd {}/usr && sh {file} ./bin/app 'a b'; echo $?", root.display());
        assert_eq!(sh(&dir, &inside, &[], &[("KIRI_DEBUG_ROOT", &root.display().to_string())], "").0, want("/usr/./bin/app"));
        // The target's own sh, where it has one, goes to that folder: told it as
        // an argument.
        std::fs::create_dir(root.join("bin")).unwrap();
        stub_program(&root.join("bin/sh"), "");
        let inside = format!("cd {}/usr && sh {file} app 'a b'; echo $?", root.display());
        let through = want("/bin/sh")
            .replace("-- a b", r#"-- -c cd "$0" 2>/dev/null || { echo "in-target: the folder you are in could not be entered" >&2; exit 126; }; unset OLDPWD; exec "$@" /usr /usr/bin/app a b"#);
        let at_root = [("KIRI_DEBUG_ROOT", &*root.display().to_string())];
        assert_eq!(sh(&dir, &inside, &[], &at_root, "").0, through);
        // One that does not start is as none: the program starts in /.
        std::fs::write(dir.join("probe"), "exit 1").unwrap();
        assert_eq!(sh(&dir, &inside, &[], &at_root, "").0, want("/usr/bin/app"));
        // A folder that is gone, or one of the toolbox's that a link of the
        // target's led to: nothing runs, anywhere.
        std::fs::create_dir_all(root.join("gone")).unwrap();
        std::fs::create_dir(dir.join("ours")).unwrap();
        symlink(dir.join("ours"), root.join("out")).unwrap();
        for folder in ["gone && rmdir ../gone", "out"] {
            let (out, err) = sh(&dir, &format!("cd {}/{folder} && sh {file} app; echo $?", root.display()), &[], &at_root, "");
            assert_eq!(out, "126\n", "{folder}");
            assert!(err.contains("in-target: the folder you are in is gone"), "{folder}: {err}");
        }
        // In another toolbox, with only chroot: the same.
        std::fs::remove_file(dir.join("capsh")).unwrap();
        stub_program(&dir.join("static"), &format!("#!/bin/sh\n[ $1 != env ] || exec \"$@\"\ncase \"$*\" in *'exit 42') . {}/probe ;; esac\necho \"$*\"\n", dir.display()));
        std::fs::write(dir.join("probe"), "exit 42").unwrap();
        let chroot = |rest: &str| format!("chroot {}/root {rest} a b\n0\n", dir.display());
        let through = chroot(r#"/bin/sh -c cd "$0" 2>/dev/null || { echo "in-target: the folder you are in could not be entered" >&2; exit 126; }; unset OLDPWD; exec "$@" /usr app"#);
        assert_eq!(sh(&dir, &inside, &[], &at_root, "").0, through);
        std::fs::write(dir.join("probe"), "exit 1").unwrap();
        assert_eq!(sh(&dir, &inside, &[], &at_root, "").0, chroot("app"));
        for folder in ["gone && rmdir ../gone", "out"] {
            std::fs::create_dir_all(root.join("gone")).unwrap();
            let (out, _) = sh(&dir, &format!("cd {}/{folder} && sh {file} app; echo $?", root.display()), &[], &at_root, "");
            assert_eq!(out, "126\n", "{folder}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn kiris_shell_starts_at_a_terminal_where_the_target_works() {
        use std::os::unix::fs::symlink;
        let dir = std::fs::canonicalize(scripts_folder()).unwrap();
        let at = dir.display();
        let script = PRELUDE.replace("[ -t 0 ] && [ -t 1 ] &&", "true &&").replace("/etc/kiri/zsh", &format!("{at}/zsh")).replace("/proc/1/cwd", &format!("{at}/cwd"));
        assert!(script.contains("true &&") && script.contains(&format!("{at}/cwd")));
        std::fs::create_dir_all(dir.join("zsh")).unwrap();
        std::fs::write(dir.join("zsh/.zshrc"), "").unwrap();
        std::fs::create_dir(dir.join("bin")).unwrap();
        stub_program(&dir.join("bin/zsh"), "#!/bin/sh\necho \"zsh $ZDOTDIR $(pwd -P)\"\n");
        std::fs::create_dir_all(dir.join("app/src")).unwrap();
        symlink("app", dir.join("link")).unwrap();
        let path = format!("{at}/bin:{}", std::env::var("PATH").unwrap());
        let started = |works_in: &str| {
            let _ = std::fs::remove_file(dir.join("cwd"));
            symlink(works_in, dir.join("cwd")).unwrap();
            sh(&dir, &script, &[], &[("PATH", &path)], "").0
        };
        let zsh = |folder: &str| format!("zsh {at}/zsh {folder}\n");
        assert_eq!(started(&format!("{at}/app/src")), zsh(&format!("{at}/app/src")));
        // A link on the way, a way back up, a deleted folder: its root.
        for elsewhere in [format!("{at}/link/src"), format!("{at}/app/../app"), format!("{at}/app/src (deleted)"), "app".to_owned()] {
            assert_eq!(started(&elsewhere), zsh("/"), "{elsewhere}");
        }
        // A command is run as before, with no shell of anyone's.
        assert_eq!(sh(&dir, &script, &["echo", "on"], &[("PATH", &path)], "").0, "on\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_holder_stays_while_anything_else_runs_in_its_namespace() {
        let dir = scripts_folder();
        let at = dir.display();
        for pid in ["1", "7"] {
            std::fs::create_dir(dir.join(pid)).unwrap();
        }
        let quick = HOLD.replace("/proc/", &format!("{at}/")).replace("-lt 60", "-lt 3").replace("sleep 1", "sleep 0.05");
        // Its argument is the program that runs `sleep`.
        let mut held = Command::new("/bin/sh").args(["-c", &quick, "hold", "env"]).spawn().unwrap();
        std::thread::sleep(Duration::from_millis(800));
        assert!(held.try_wait().unwrap().is_none(), "a session runs beside it");
        std::fs::remove_dir_all(dir.join("7")).unwrap();
        let until = Instant::now() + Duration::from_secs(5);
        while held.try_wait().unwrap().is_none() {
            assert!(Instant::now() < until, "it stays with nothing beside it");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(held.wait().unwrap().success());
        // A program that can't sleep doesn't spin.
        assert!(!Command::new("/bin/sh").args(["-c", HOLD, "hold", "/kiri-no-such-program"]).stderr(Stdio::null()).status().unwrap().success());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_debug_containers_names_differ() {
        let (a, b) = (random_name(), random_name());
        assert_ne!(a, b);
        assert!(a.starts_with("kiri-debug-") && a.len() == 23, "{a}");
    }
}
