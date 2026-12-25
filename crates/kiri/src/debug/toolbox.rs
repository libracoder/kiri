//! Kiri's debug toolbox: made on the engine the first time it is needed, from
//! Alpine's release minirootfs (pinned, `cli_pins.rs`) and packages apk
//! checks, then kept in the engine's image store.

use std::io;
use std::process::Stdio;

use sha2::{Digest, Sha256};

use super::{
    BUILDING, LABEL, LOCKED, Lock, MADE, Made, archive, check_signals, commit, docker, drop_image, image_id, make, now, output, put, random_name, record, recorded, run_bounded, spawn, turn, wait,
};
use crate::cli_pins::{DEBUG_ALPINE, DEBUG_ALPINE_LAYERS, DEBUG_PACKAGES, alpine_minirootfs_url};

/// `.invalid` never resolves: a missing toolbox is never pulled.
const REPOSITORY: &str = "kiri.invalid/debug-toolbox";
pub(super) const TOOLBOX_LABEL: &str = "dev.kiri.toolbox";
/// Keeps what `pkg` installs between sessions, where the toolbox looks for it.
const VOLUME: &str = "kiri-debug-tools";
pub(super) const TOOLS_MOUNT: &str = "kiri-debug-tools:/kiri-tools";
const PKG: &str = include_str!("pkg.sh");
const MISE_CONFIG: &str = include_str!("toolbox-mise.toml");
/// The session's shell at a terminal: prompt, colours, keys, the offer.
const ZSHRC: &str = include_str!("zshrc");
/// mise's tools that `pkg` must not offer on the machine, read at the build.
const UNREADY: &str = include_str!("mise-unready.awk");
/// The toolbox's environment. The mise lines keep it from reading anything of
/// the folder it is run from, which in a session is the target's.
const ENVIRONMENT: &[&str] = &[
    // The volume's tools last: one never takes the place of the toolbox's own.
    // After them, `pkg`'s stubs for the packages of Alpine's it keeps.
    "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/kiri-tools/bin:/kiri-tools/kept",
    "MISE_DATA_DIR=/kiri-tools/mise",
    "MISE_CACHE_DIR=/kiri-tools/cache",
    "MISE_STATE_DIR=/kiri-tools/mise-state",
    "MISE_CONFIG_DIR=/etc/kiri",
    "MISE_SYSTEM_CONFIG_DIR=/etc/kiri",
    "MISE_GLOBAL_CONFIG_FILE=/etc/kiri/mise.toml",
    "MISE_OVERRIDE_CONFIG_FILENAMES=/etc/kiri/mise.toml",
    "MISE_OVERRIDE_TOOL_VERSIONS_FILENAMES=none",
    "MISE_CEILING_PATHS=/",
    "MISE_YES=1",
    "MISE_HIDE_UPDATE_WARNING=1",
];
/// `sh -l`, and tmux's panes, run /etc/profile, which sets PATH anew: the
/// volume's two folders go back at its end, for root.
const PROFILE: &str = r#"for _kiri_d in /kiri-tools/bin /kiri-tools/kept; do
  case ":$PATH:" in
    *":$_kiri_d:"*) ;;
    *) [ ! -w /kiri-tools ] || [ ! -d "$_kiri_d" ] || PATH=$PATH:$_kiri_d ;;
  esac
done
unset _kiri_d
"#;
/// Run in the base with the packages as its arguments. The indexes are fetched
/// once and not kept, but for which package has which command: `pkg` offers
/// from that with no network.
const BUILD: &str = r#"set -o pipefail
apk update && apk upgrade && apk add "$@" &&
for index in /var/cache/apk/APKINDEX.*.tar.gz; do tar -xzOf "$index" APKINDEX || exit; done |
awk -F: '$1=="P"{p=$2} $1=="p"{n=split(substr($0,3),a," "); for(i=1;i<=n;i++) if (a[i] ~ /^cmd:/) {c=substr(a[i],5); sub(/[<>=~].*/,"",c); print c, p}}' |
sort -u >/etc/kiri/commands || exit
# What the toolbox has: a package kept in a session takes only the rest.
apk info >/etc/kiri/packages || exit
[ "$(wc -l </etc/kiri/commands)" -ge 5000 ] || { echo "kiri: Alpine's index gave no table of commands" >&2; exit 1; }
rm -rf /var/cache/apk/*"#;
/// Run after `BUILD`: mise's tools that are not for this machine, none if its
/// registry can't be read, and what the session's zsh loads, made ready.
const SHELL: &str = r#"arch=$(apk --print-arch)
case $arch in x86_64) arch=amd64 ;; aarch64) arch=arm64 ;; esac
MISE_GLOBAL_CONFIG_FILE=/etc/kiri/mise.toml mise registry >/tmp/registry &&
  strings /usr/bin/mise | awk -v arch="$arch" -f /etc/kiri/mise-unready.awk /tmp/registry - >/etc/kiri/mise-unready ||
  echo "kiri: no table of what mise can't give here" >&2
rm -f /tmp/registry /etc/kiri/mise-unready.awk
# nano colours nothing until it is told of the syntaxes.
echo 'include "/usr/share/nano/*.nanorc"' >>/etc/nanorc
# Completions for what the toolbox itself has and no other.
ls /bin /sbin /usr/bin /usr/sbin /usr/local/bin | sort -u >/etc/kiri/zsh/own &&
zsh -dfc 'autoload -Uz compinit && compinit -d /etc/kiri/zsh/zcompdump && zcompile /etc/kiri/zsh/zcompdump && zcompile /etc/kiri/zsh/.zshrc &&
  for f in /usr/share/zsh/plugins/zsh-{autosuggestions/zsh-autosuggestions,syntax-highlighting/zsh-syntax-highlighting}.zsh; do zcompile $f || exit; done'"#;

/// The Alpine release and what is made of it: a change to either is a new tag.
fn tag() -> String {
    let recipe = Sha256::digest([BUILD, SHELL, DEBUG_PACKAGES, PKG, MISE_CONFIG, ZSHRC, UNREADY, PROFILE, &ENVIRONMENT.join("\n")].join("\n"));
    let recipe: String = recipe.iter().take(4).map(|b| format!("{b:02x}")).collect();
    format!("{DEBUG_ALPINE}-{recipe}")
}

fn reference() -> String {
    format!("{REPOSITORY}:{}", tag())
}

/// Alpine's name of the engine's architecture, and the base layer expected.
fn arch_of(engine: &str) -> Result<(&'static str, &'static str), String> {
    let found = DEBUG_ALPINE_LAYERS.iter().find(|(name, ..)| *name == engine);
    found.map(|&(_, arch, layer)| (arch, layer)).ok_or_else(|| format!("the debug toolbox is built for x86-64 and arm64 engines, not {engine:?}: use --toolbox IMAGE"))
}

fn check_layers(inspect: &[u8], layer: &str) -> Result<(), String> {
    let layers: Vec<String> = serde_json::from_slice(inspect).unwrap_or_default();
    if layers == [format!("sha256:{layer}")] {
        return Ok(());
    }
    Err(format!("refusing to build the debug toolbox: what was downloaded is not Alpine {DEBUG_ALPINE}'s release (layers {layers:?}, expected sha256:{layer})"))
}

/// The toolbox's name, once it is there. `anew` makes it again.
pub(super) fn ensure(anew: bool) -> io::Result<String> {
    let toolbox = reference();
    if !anew && image_id(&toolbox)?.is_some() {
        return Ok(toolbox);
    }
    let _turn = turn(BUILDING, "build of the toolbox")?;
    // The one waited for has made it.
    if !anew && image_id(&toolbox)?.is_some() {
        return Ok(toolbox);
    }
    let engine = output(&["version", "--format", "{{.Server.Arch}}"])?;
    let (arch, layer) = arch_of(String::from_utf8_lossy(&engine).trim()).map_err(io::Error::other)?;
    let why = if anew { "as asked" } else { "the first time only" };
    say!("kiri: building the debug toolbox from Alpine {DEBUG_ALPINE}, {why} (about 36 MB to download, 94 MB stored)");
    let url = alpine_minirootfs_url(DEBUG_ALPINE, arch);
    // What the build leaves untagged is nobody's once its turn is over.
    let locked = format!("LABEL {LOCKED}={BUILDING}");
    let import = || -> io::Result<Made> {
        let made = format!("LABEL {MADE}={}", now());
        let base = make(&["import", "--change", &format!("LABEL {LABEL}=base"), "--change", &made, "--change", &locked, &url]).map(Made::Image);
        let base = base.map_err(|e| {
            io::Error::other(format!("could not fetch Alpine, which the toolbox is built from: {e}\nkiri: try again once dl-cdn.alpinelinux.org can be reached, or use --toolbox IMAGE"))
        })?;
        record(base.id());
        check_signals()?;
        check_layers(&output(&["image", "inspect", "--format", "{{json .RootFS.Layers}}", base.id()])?, layer).map_err(io::Error::other)?;
        Ok(base)
    };

    let (name, label) = (random_name(), format!("{LABEL}=build"));
    // Another session's sweep must not take it between apk and the commit.
    let _lock = Lock::new(&name);
    let build = format!("{BUILD} || exit\n{SHELL}");
    let create = |base: &Made| {
        let age = format!("{MADE}={}", now());
        let mut args = vec!["create", "--name", &name, "--label", &label, "--label", &age, base.id(), "/bin/sh", "-c", &build, "kiri-debug-toolbox"];
        args.extend(DEBUG_PACKAGES.split_whitespace());
        make(&args).map(Made::Container)
    };
    let mut base = import()?;
    let builder = match create(&base) {
        Ok(builder) => builder,
        // An image imported while the engine makes another container can be one
        // it then never creates from. Removed and imported again, it can.
        Err(_) => {
            check_signals()?;
            drop(base);
            base = import()?;
            create(&base)?
        }
    };
    check_signals()?;
    let files = [
        ("usr/local/bin/pkg", 0o755, Some(PKG.as_bytes())),
        ("etc/kiri/", 0o755, None),
        ("etc/kiri/mise.toml", 0o644, Some(MISE_CONFIG.as_bytes())),
        ("etc/kiri/mise-unready.awk", 0o644, Some(UNREADY.as_bytes())),
        ("etc/kiri/zsh/", 0o755, None),
        ("etc/kiri/zsh/.zshrc", 0o644, Some(ZSHRC.as_bytes())),
        ("etc/profile.d/kiri.sh", 0o644, Some(PROFILE.as_bytes())),
    ];
    put(builder.id(), archive(&files)?)?;
    if !run_shown(builder.id())? {
        return Err(io::Error::other(
            "could not install the toolbox's packages from dl-cdn.alpinelinux.org (see above): try again once it can be reached, or use --toolbox IMAGE",
        ));
    }
    let label = format!("LABEL {TOOLBOX_LABEL}={}", tag());
    // Without the builder's label, containers of the toolbox are nobody's.
    let unmarked = format!("LABEL {LABEL}=");
    let age = format!("LABEL {MADE}={}", now());
    let environment: Vec<String> = ENVIRONMENT.iter().map(|variable| format!("ENV {variable}")).collect();
    let mut args = vec!["commit", "--change", &label, "--change", &unmarked, "--change", &age, "--change", &locked, "--change", "CMD [\"/bin/sh\"]"];
    args.extend(environment.iter().flat_map(|line| ["--change", line]));
    args.push(builder.id());
    // Untagged first: a session interrupted while this commits keeps nothing,
    // and --rebuild then keeps the toolbox there was. `sweep` takes what a
    // killed one left.
    let built = Made::Image(commit(&args)?);
    check_signals()?;
    let previous = image_id(&toolbox)?;
    // The one this takes the name from, if any, goes once it has.
    output(&["tag", built.id(), &toolbox])?;
    if let Some(previous) = previous.filter(|previous| previous != built.id() && recorded()(previous)) {
        drop_image(&previous);
    }
    // It has its name now: not to be removed by its id.
    std::mem::forget(built);
    drop((builder, base));
    remove_older(&toolbox);
    Ok(toolbox)
}

/// Starts a container made for one job, what it says on standard error, as
/// standard output is the command's. Whether it succeeded.
fn run_shown(container: &str) -> io::Result<bool> {
    let mut start = docker(&["start", "-a", container])?;
    start.stdin(Stdio::null()).stdout(io::stderr());
    let status = wait(&mut spawn(&mut start)?)?;
    check_signals()?;
    Ok(status.success())
}

/// The volume sessions keep tools in, labelled so it can be told apart. An
/// engine that refuses, as it is there already, changes nothing.
pub(super) fn volume() {
    let _ = run_bounded(&["volume", "create", "--label", "dev.kiri.tools=", VOLUME]);
}

/// `--tools`: installs them before the session, in a container of its own, on
/// the default network: the target may have none.
pub(super) fn install(toolbox: &str, tools: &[String]) -> io::Result<()> {
    say!("kiri: installing {} before the session", tools.join(" "));
    let (name, label, age) = (random_name(), format!("{LABEL}=build"), format!("{MADE}={}", now()));
    let mut args = vec!["create", "--rm", "--name", &name, "--label", &label, "--label", &age, "-v", TOOLS_MOUNT, toolbox, "pkg", "install"];
    args.extend(tools.iter().map(String::as_str));
    let installer = Made::Container(make(&args)?);
    check_signals()?;
    if !run_shown(installer.id())? {
        return Err(io::Error::other("could not install the tools (see above)"));
    }
    Ok(())
}

/// Whether a build gives a tag of this form.
fn build_tag(tag: &str) -> bool {
    let Some((release, recipe)) = tag.split_once('-') else { return false };
    release.starts_with(|c: char| c.is_ascii_digit()) && recipe.len() == 8 && recipe.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Removes the toolboxes Kiri made of older recipes, never by force: one in
/// use stays until a later build. Untagged ones are `sweep`'s.
fn remove_older(current: &str) {
    let keep = image_id(current).ok().flatten();
    let filter = format!("label={TOOLBOX_LABEL}");
    let Ok(list) = output(&["image", "ls", "-a", "--no-trunc", "--filter", &filter, "--format", "{{.ID}} {{.Repository}} {{.Tag}}"]) else { return };
    let ours = recorded();
    for (id, repository, tag) in String::from_utf8_lossy(&list).lines().filter_map(|l| {
        let mut words = l.split(' ');
        Some((words.next()?, words.next()?, words.next()?))
    }) {
        // A name of another shape is someone's own, on Kiri's image or not.
        if keep.as_deref() == Some(id) || repository != REPOSITORY || !build_tag(tag) || !ours(id) {
            continue;
        }
        drop_image(&format!("{repository}:{tag}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_base_is_the_repos_alpine_release_and_pinned_per_architecture() {
        let script = include_str!("../../../../scripts/kiri-linux.sh");
        assert!(script.contains(&format!("alpine-minirootfs-{DEBUG_ALPINE}-$arch.tar.gz")), "scripts/kiri-linux.sh pins another release");
        assert_eq!(
            alpine_minirootfs_url(DEBUG_ALPINE, "aarch64"),
            "https://dl-cdn.alpinelinux.org/alpine/v3.24/releases/aarch64/alpine-minirootfs-3.24.3-aarch64.tar.gz"
        );
        for (engine, alpine) in [("amd64", "x86_64"), ("arm64", "aarch64")] {
            let (arch, layer) = arch_of(engine).unwrap();
            assert_eq!(arch, alpine);
            assert!(layer.len() == 64 && layer.bytes().all(|b| b.is_ascii_hexdigit()), "{layer}");
        }
        for other in ["arm", "riscv64", "x86_64", ""] {
            assert!(arch_of(other).unwrap_err().contains("--toolbox"), "{other}");
        }
    }

    /// `bash -c script`, with `bin` first on `PATH`: its status and what it
    /// printed, both streams.
    #[cfg(target_os = "linux")]
    fn bash(bin: &std::path::Path, script: &str, args: &[&str]) -> (i32, String) {
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
        let out = std::process::Command::new("bash").args(["-c", &format!("exec 2>&1\n{script}"), "test"]).args(args).env("PATH", path).output().unwrap();
        (out.status.code().unwrap(), String::from_utf8_lossy(&out.stdout).into_owned())
    }

    #[cfg(target_os = "linux")]
    fn stub(dir: &std::path::Path, name: &str, script: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(dir.join(name), format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(dir.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_table_of_commands_is_made_from_the_index_or_the_build_fails() {
        let dir = super::super::tests::scripts_folder();
        let at = dir.display().to_string();
        stub(&dir, "apk", "exit 0");
        let build = BUILD
            .replace("/var/cache/apk", &format!("{at}/cache"))
            .replace("/etc/kiri/commands", &format!("{at}/commands"))
            .replace("/etc/kiri/packages", &format!("{at}/packages"));
        let index = |packages: u32| {
            let body: String = (0..packages).map(|n| format!("P:pkg{n}\np:so:x=1 cmd:tool{n}=1.0-r0\n\n")).collect();
            std::fs::create_dir_all(dir.join("cache")).unwrap();
            std::fs::write(dir.join("APKINDEX"), format!("P:bind-tools\np:cmd:dig=9 cmd:nsupdate\n\n{body}")).unwrap();
            format!("tar -czf '{at}/cache/APKINDEX.1.tar.gz' -C '{at}' APKINDEX\n{build}")
        };
        let (code, out) = bash(&dir, &index(5000), &[]);
        assert_eq!(code, 0, "{out}");
        let table = std::fs::read_to_string(dir.join("commands")).unwrap();
        assert!(table.lines().count() == 5002 && table.contains("dig bind-tools\nnsupdate bind-tools\n"), "{}", &table[..200]);
        assert!(!dir.join("cache/APKINDEX.1.tar.gz").exists());
        for (script, what) in [(index(20), "gave no table"), (format!("rm -rf '{at}/cache'\n{build}"), "APKINDEX")] {
            let (code, out) = bash(&dir, &script, &[]);
            assert!(code != 0 && out.contains(what), "{code} {out}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pkg_which_says_what_install_would_take() {
        let dir = super::super::tests::scripts_folder();
        let at = dir.display().to_string();
        // What mise's registry answers to: nothing for a plugin-only name.
        stub(
            &dir,
            "mise",
            r#"[ "$1" != --version ] || { echo 2025.1.1 linux; exit; }
case $3 in ripgrep | bottom | yq) echo "aqua:x/$3" ;; python | node | ruby | java) echo "core:$3" ;; tokei) echo aqua:XAMPPRocky/tokei ;; yarn) echo aqua:yarnpkg/berry ;; tmux) ;; *) exit 1 ;; esac"#,
        );
        let table = "awk gawk\ndig bind-tools\nmail mailutils\nmail s-nail\nncdu ncdu\nncdu ncdu2\npostgres postgresql17\npostgres postgresql18\npsql postgresql18-client\nrg ripgrep\nsqlite3 sqlite\ntmux tmux\nruby ruby\ntokei tokei\nyarn yarn\njava java-common\n";
        std::fs::write(dir.join("commands"), table).unwrap();
        let pkg = PKG.replace("tools=/kiri-tools", &format!("tools={at}/tools")).replace("table=/etc/kiri/commands", &format!("table={at}/commands"));
        let pkg = pkg.replace("unready=/etc/kiri/mise-unready", &format!("unready={at}/unready"));
        std::fs::write(dir.join("pkg"), pkg).unwrap();
        let which = |name: &str| bash(&dir, &format!("bash '{at}/pkg' which \"$1\""), &[name]);
        for (name, want) in [
            ("dig", "apk bind-tools"),
            ("ncdu", "apk ncdu"),
            ("tmux", "apk tmux"),
            ("psql", "apk postgresql18-client"),
            ("sqlite3", "apk sqlite"),
            ("rg", "mise ripgrep"),
            ("python3", "mise python"),
            ("yq", "mise yq"),
            // What mise has but can't give ready to run here.
            ("ruby", "apk ruby"),
            ("tokei", "apk tokei"),
            ("yarn", "apk yarn"),
            ("java", "apk openjdk21"),
            ("mail", "several mailutils s-nail"),
            ("postgres", "several postgresql17 postgresql18"),
        ] {
            assert_eq!(which(name), (0, format!("{want}\n")), "{name}");
        }
        // Package names that are no command's, unknown ones, and no names at all.
        for name in ["ripgrep", "sqlite", "nodejs", "bottom", "nosuch", "-rf", "a b", "a/b", "a\x1bb", "caf\u{e9}", "", &"a".repeat(65)] {
            assert_eq!(which(name), (1, String::new()), "{name:?}");
        }
        assert!(!dir.join("tools").exists(), "a lookup writes nothing");
        // What mise has no download for here is Alpine's, else refused with why.
        std::fs::write(dir.join("unready"), "ripgrep mise has ripgrep for darwin only\nyq mise's yq is built for glibc\n").unwrap();
        assert_eq!(which("rg"), (0, "apk ripgrep\n".to_owned()));
        assert_eq!(which("yq"), (0, "no mise's yq is built for glibc\n".to_owned()));
        // A download that did not run isn't offered again by the same mise.
        std::fs::create_dir(dir.join("tools")).unwrap();
        std::fs::write(dir.join("tools/did-not-run"), "2025.1.1 bottom\n").unwrap();
        assert_eq!(which("btm"), (0, "no mise's bottom did not run here\n".to_owned()));
        std::fs::write(dir.join("tools/did-not-run"), "2024.1.1 bottom\n").unwrap();
        assert_eq!(which("btm"), (0, "mise bottom\n".to_owned()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pkg_keeps_a_record_until_the_tool_is_gone_and_alpines_to_its_session() {
        let dir = super::super::tests::scripts_folder();
        let at = dir.display().to_string();
        stub(&dir, "mise", r#"case $1 in uninstall) echo no such luck; exit 1 ;; *) exit 1 ;; esac"#);
        stub(&dir, "apk", r#"case $1$2 in list*) echo "$3-1.0-r0 x86_64" ;; esac"#);
        std::fs::write(dir.join("commands"), "ncdu ncdu\n").unwrap();
        let pkg = |session: &str| {
            let script = PKG
                .replace("tools=/kiri-tools", &format!("tools={at}/tools"))
                .replace("table=/etc/kiri/commands", &format!("table={at}/commands"))
                .replace("ours=/var/lib/kiri-pkg", &format!("ours={at}/{session}"));
            std::fs::write(dir.join(session.to_owned() + ".pkg"), script).unwrap();
        };
        pkg("a");
        pkg("b");
        let run = |session: &str, args: &[&str]| bash(&dir, &format!("bash '{at}/{session}.pkg' \"$@\""), args);
        assert_eq!(run("a", &["install", "ncdu"]).0, 0);
        assert!(run("a", &["list"]).1.contains("ncdu-") || run("a", &["list"]).1.contains("ncdu "));
        // Another session has no part in it: not listed, not removed.
        assert_eq!(run("b", &["list"]), (0, String::new()));
        let (code, out) = run("b", &["remove", "ncdu"]);
        assert!(code == 1 && out.contains("pkg did not install ncdu"), "{out}");
        assert!(run("a", &["list"]).1.starts_with("ncdu"));
        assert_eq!(run("a", &["remove", "ncdu"]).0, 0);
        assert_eq!(run("a", &["list"]), (0, String::new()));
        // A removal that fails keeps the record, to be tried again.
        std::fs::write(dir.join("tools/state/rg"), "mise ripgrep 1.0\n").unwrap();
        let (code, out) = run("a", &["remove", "rg"]);
        assert!(code == 1 && out.contains("rg was not removed") && !out.contains("removed rg\n"), "{out}");
        assert!(run("a", &["list"]).1.starts_with("rg "));
        // No option reaches apk as a name.
        let (code, out) = run("a", &["install", "--allow-untrusted"]);
        assert!(code == 1 && out.contains("is no tool's name"), "{out}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_tools_mise_cannot_give_are_listed_by_machine() {
        let dir = super::super::tests::scripts_folder();
        let package = |name: &str, kind: &str, rest: &str| format!("  - type: {kind}\n    repo_owner: o\n    repo_name: {name}\n{rest}");
        let on_linux = |libc: &str| format!("    replacements:\n      linux: unknown-linux-{libc}\n");
        let overridden = |first: &str, then: &str| {
            format!(
                "    version_constraint: \"false\"\n    version_overrides:\n      - version_constraint: semver(\"<= 1\")\n        replacements:\n          linux: unknown-linux-{first}\n      - version_constraint: \"true\"\n        replacements:\n          linux: unknown-linux-{then}\n"
            )
        };
        let arm = format!("{}    overrides:\n      - goos: linux\n        goarch: arm64\n        replacements:\n          linux: unknown-linux-gnu\n", on_linux("musl"));
        // As `strings` gives them: packages between what is no YAML.
        let carried = [
            "junk\npackages:\n".to_owned(),
            package("static", "github_release", &on_linux("musl")),
            package("dynamic", "github_release", &on_linux("gnu")),
            package("intel", "github_release", "    supported_envs:\n      - darwin\n      - linux/amd64\n"),
            package("source", "cargo", ""),
            package("since", "github_release", &overridden("gnu", "musl")),
            package("lately", "github_release", &overridden("musl", "gnu")),
            package("armed", "github_release", &arm),
            "\u{1}\u{2} more junk\n".to_owned(),
        ]
        .concat();
        let registry: String = ["static", "dynamic", "intel", "source", "since", "lately", "armed"].map(|n| format!("{n}  aqua:o/{n}\n")).concat();
        std::fs::write(dir.join("registry"), registry).unwrap();
        std::fs::write(dir.join("carried"), carried).unwrap();
        std::fs::write(dir.join("unready.awk"), UNREADY).unwrap();
        let listed = |arch: &str| bash(&dir, &format!("awk -v arch={arch} -f '{0}/unready.awk' '{0}/registry' - <'{0}/carried'", dir.display()), &[]);
        let dynamic = "dynamic mise's dynamic is built for glibc\n";
        let source = "source mise would build source from source\n";
        let lately = "lately mise's lately is built for glibc\n";
        assert_eq!(listed("amd64"), (0, format!("{dynamic}{source}{lately}")));
        let intel = "intel mise has intel for darwin, linux/amd64 only\n";
        let armed = "armed mise's armed is built for glibc\n";
        assert_eq!(listed("arm64"), (0, format!("{dynamic}{intel}{source}{lately}{armed}")));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `pkg` with an `apk` of the test's: the volume is `tools`, and what is the
    /// session's own (`sys`, `ours`, `installed`) `fresh` empties.
    #[cfg(target_os = "linux")]
    struct Kept(std::path::PathBuf);

    #[cfg(target_os = "linux")]
    impl Kept {
        fn new() -> Self {
            use std::os::unix::fs::PermissionsExt;
            let dir = super::super::tests::scripts_folder();
            let at = dir.display().to_string();
            // Packages have `AT/files/NAME`'s programs, those `AT/links/NAME`
            // names that a trigger makes, and need `AT/deps/NAME`.
            // `AT/fail-no-network` and `AT/fail-update-cache` make an add fail,
            // `AT/slow` wait, and so does a cached file that says `bad`.
            stub(
                &dir,
                "apk",
                &r#"at=@
case $1 in
  info)
    case $2 in
      -e) grep -qx "$3" $at/installed ;;
      --no-network)
        shift 3
        for p; do
          echo "$p-1 contains:"
          sed 's|^|usr/bin/|' $at/files/$p 2>/dev/null
          for f in $(cat $at/links/$p 2>/dev/null); do echo "${at#/}/lib-$f"; done
        done ;;
      *) : >$at/waited ;;
    esac ;;
  list) shift 2; for p; do ! grep -qx "$p" $at/installed || echo "$p-$(cat $at/version)-r0 x86_64"; done ;;
  query) for p in $(cat $at/deps/$6) $6; do echo "Name: $p"; echo; done ;;
  del) for p; do :; done; echo "del $p $(cat $at/apkconf 2>/dev/null)" >>$at/log; sed -i "/^$p\$/d" $at/installed ;;
  add)
    mode=${2#--} cache=$4
    for p; do :; done
    echo "add $mode $p $(cat $at/apkconf 2>/dev/null)" >>$at/log
    [ ! -e $at/fail-$mode ] || { echo "ERROR: $p: masked in: --$mode"; exit 1; }
    [ ! -e $at/slow ] || sleep 2
    for d in $(cat $at/deps/$p) $p; do
      ! grep -qx "$d" $at/installed || continue
      file=$cache/$d-$(cat $at/version)-r0.abc.apk
      if [ -e "$file" ]; then
        [ "$(cat $file)" != bad ] || { echo "ERROR: $d: file format is invalid"; exit 1; }
      else
        [ $mode = update-cache ] || { echo "ERROR: $d: not in the cache"; exit 1; }
        : >"$file"
      fi
      echo "$d" >>$at/installed
    done
    for q in $(cat $at/deps/$p) $p; do
      for f in $(cat $at/files/$q 2>/dev/null); do printf '#!/bin/sh\necho "%s $*"; cat\n' $f >$at/sys/$f; chmod 755 $at/sys/$f; done
      for f in $(cat $at/links/$q 2>/dev/null); do printf '#!/bin/sh\necho "%s $*"; cat\n' $f >$at/lib-$f; chmod 755 $at/lib-$f; ln -sf $at/lib-$f $at/sys/$f; done
    done ;;
esac"#
                    .replace('@', &at),
            );
            stub(&dir, "mountpoint", &format!("[ ! -e {at}/no-volume ]"));
            stub(&dir, "getent", &format!("[ ! -e {at}/offline ]"));
            stub(&dir, "mise", "exit 1");
            let packages =
                [("neovim", "nvim", "", "libluv shared"), ("postgresql18-client", "psql", "pg_dump", "libpq shared musl"), ("findutils", "find xargs", "", ""), ("tcpdump", "tcpdump", "", ""), ("openssh", "e2e-ssh", "", ""), ("mosh", "mosh", "", "openssh")];
            for (name, programs, links, deps) in packages {
                for (folder, content) in [("files", programs), ("links", links), ("deps", deps)] {
                    std::fs::create_dir_all(dir.join(folder)).unwrap();
                    std::fs::write(dir.join(folder).join(name), content.replace(' ', "\n") + "\n").unwrap();
                }
            }
            std::fs::write(dir.join("base"), "musl\ntcpdump\n").unwrap();
            std::fs::write(dir.join("own"), "find\nxargs\n").unwrap();
            std::fs::write(dir.join("commands"), "").unwrap();
            std::fs::write(dir.join("version"), "1.0").unwrap();
            std::fs::create_dir(dir.join("tools")).unwrap();
            let mut pkg = PKG.to_owned();
            for (name, value) in [
                ("tools=/kiri-tools", "tools=@/tools"),
                ("table=/etc/kiri/commands", "table=@/commands"),
                ("ours=/var/lib/kiri-pkg", "ours=@/ours"),
                ("base=/etc/kiri/packages", "base=@/base"),
                ("own=/etc/kiri/zsh/own", "own=@/own"),
                ("apkconf=/etc/apk/config", "apkconf=@/apkconf"),
                ("pkg=/usr/local/bin/pkg", "pkg=@/pkg"),
            ] {
                assert!(pkg.contains(&format!("\n{name}\n")), "{name}");
                pkg = pkg.replacen(&format!("\n{name}\n"), &format!("\n{}\n", value.replace('@', &at)), 1);
            }
            let bindirs = "bindirs='/usr/local/sbin /usr/local/bin /usr/sbin /usr/bin /sbin /bin'";
            assert!(pkg.contains(bindirs));
            std::fs::write(dir.join("pkg"), pkg.replace(bindirs, &format!("bindirs={at}/sys"))).unwrap();
            std::fs::set_permissions(dir.join("pkg"), std::fs::Permissions::from_mode(0o755)).unwrap();
            let kept = Self(dir);
            kept.fresh();
            kept
        }

        fn fresh(&self) {
            for folder in ["sys", "ours"] {
                let _ = std::fs::remove_dir_all(self.0.join(folder));
            }
            std::fs::create_dir(self.0.join("sys")).unwrap();
            for file in ["installed", "log", "apkconf"] {
                let _ = std::fs::remove_file(self.0.join(file));
            }
            std::fs::write(self.0.join("installed"), "").unwrap();
        }

        /// What a session runs: programs of the system's first, then stubs.
        fn run(&self, script: &str) -> (i32, String) {
            let at = self.0.display();
            bash(&self.0, &format!("PATH={at}:{at}/sys:$PATH:{at}/tools/kept\n{script}"), &[])
        }

        fn read(&self, file: &str) -> String {
            std::fs::read_to_string(self.0.join(file)).unwrap_or_default()
        }

        /// The names in the volume's `folder`, sorted.
        fn names(&self, folder: &str) -> String {
            let mut names: Vec<String> = std::fs::read_dir(self.0.join("tools").join(folder)).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
            names.sort();
            names.join(" ")
        }

        fn flag(&self, name: &str, on: bool) {
            if on {
                std::fs::write(self.0.join(name), "").unwrap();
            } else {
                std::fs::remove_file(self.0.join(name)).unwrap();
            }
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_later_session_brings_a_kept_package_back_when_it_is_run() {
        let kept = Kept::new();
        let (code, out) = kept.run("pkg install nvim psql");
        assert!(code == 0 && out.contains("neovim-1.0-r0 installed from Alpine's packages, kept for later sessions"), "{out}");
        assert_eq!(kept.read("tools/state/nvim"), "apk neovim 1.0-r0\nnvim\nneeds libluv shared neovim\n");
        assert_eq!(kept.read("tools/state/psql"), "apk postgresql18-client 1.0-r0\npg_dump\npsql\nneeds libpq shared postgresql18-client\n");
        assert_eq!(kept.names("kept"), "nvim pg_dump psql");

        // From the cache: arguments, input, status and output are the program's.
        kept.fresh();
        let (code, out) = kept.run("echo typed | pg_dump -a 'b c' 2>/dev/null");
        assert_eq!((code, out.as_str()), (0, "pg_dump -a b c\ntyped\n"));
        assert_eq!(kept.read("log"), "add no-network postgresql18-client no-network\n");
        // Nor does apk look for a network to say what the package has.
        assert!(!kept.0.join("waited").exists());
        assert!(!kept.0.join("apkconf").exists());
        // Once back it is the system's: nothing more is added.
        assert_eq!(kept.run("psql </dev/null").1, "psql \n");
        assert_eq!(kept.read("log").lines().count(), 1);

        // What the cache can't give is fetched; the older copy goes.
        kept.fresh();
        kept.flag("fail-no-network", true);
        std::fs::write(kept.0.join("version"), "2.0").unwrap();
        let (code, out) = kept.run("nvim </dev/null");
        assert_eq!((code, out.as_str()), (0, "nvim \n"));
        assert_eq!(kept.read("log"), "add no-network neovim no-network\ndel neovim no-network\nadd update-cache neovim \n");
        assert!(kept.read("tools/state/nvim").starts_with("apk neovim 2.0-r0\n"));
        let cache = kept.names("apk");
        assert!(cache.contains("neovim-2.0-r0.abc.apk") && !cache.contains("neovim-1.0") && cache.contains("libpq-1.0"), "{cache}");

        // Neither: 127, the record stays, apk's world is as it was.
        kept.fresh();
        kept.flag("fail-update-cache", true);
        kept.flag("offline", true);
        let (code, out) = kept.run("nvim");
        assert!(code == 127 && out.contains("nvim is kept, but its files are missing or too old, and this target has no network") && out.contains("kiri debug --tools nvim "), "{out}");
        // With no name server, the network is not even tried.
        assert_eq!(kept.read("log"), "add no-network neovim no-network\ndel neovim no-network\n");
        assert!(kept.read("installed").is_empty() && !kept.0.join("apkconf").exists());
        assert!(kept.0.join("tools/kept/nvim").exists() && kept.0.join("tools/state/nvim").exists());
        kept.flag("offline", false);
        let (code, out) = kept.run("nvim");
        assert!(code == 127 && out.contains("ERROR: neovim") && out.contains("Alpine's neovim could not be installed") && out.contains("pkg remove nvim"), "{out}");
        // One a killed pkg left in apk's configuration goes with the next.
        std::fs::write(kept.0.join("apkconf"), "no-network\n").unwrap();
        kept.run("pkg list; pkg install nosuch");
        assert!(!kept.0.join("apkconf").exists());

        // Removed by another session while its stub was about to run.
        std::fs::rename(kept.0.join("tools/state/nvim"), kept.0.join("aside")).unwrap();
        let (code, out) = kept.run("nvim");
        assert!(code == 127 && out.contains("nvim was removed"), "{out}");
        std::fs::remove_dir_all(&kept.0).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_removed_package_leaves_no_stub_and_only_downloads_another_needs() {
        for restored in [false, true] {
            let kept = Kept::new();
            kept.run("pkg install nvim psql");
            kept.fresh();
            if restored {
                assert_eq!(kept.run("pkg restore nvim; nvim </dev/null"), (0, "nvim \n".to_owned()));
            }
            let (code, out) = kept.run("pkg remove nvim");
            assert!(code == 0 && out.contains("removed nvim"), "{out}");
            // With no network, and what apk runs of its own told so.
            assert_eq!(kept.read("log").contains("del neovim no-network\n"), restored);
            assert_eq!((kept.names("kept"), kept.names("state")), ("pg_dump psql".to_owned(), "psql".to_owned()));
            // (What the toolbox has, musl here, is in no record to say who needs it.)
            assert_eq!(kept.names("apk"), "libpq-1.0-r0.abc.apk musl-1.0-r0.abc.apk postgresql18-client-1.0-r0.abc.apk shared-1.0-r0.abc.apk");
            assert_eq!(kept.run("pkg remove psql").0, 0);
            assert_eq!((kept.names("kept"), kept.names("state"), kept.names("apk")), Default::default());
            std::fs::remove_dir_all(&kept.0).unwrap();
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn what_is_kept_is_listed_and_never_over_mises() {
        let kept = Kept::new();
        // Without a volume: this session's only, and no stub.
        kept.flag("no-volume", true);
        let (_, out) = kept.run("pkg install nvim");
        assert!(out.contains("for this session only"), "{out}");
        assert!(!kept.0.join("tools/kept").exists() && !kept.0.join("tools/state/nvim").exists());
        assert!(kept.run("pkg list").1.ends_with("neovim 1.0-r0  this session only\n"));
        kept.flag("no-volume", false);
        kept.fresh();
        // mise's record of the name, and its program, stay what they are.
        std::fs::write(kept.0.join("tools/state/nvim"), "mise neovim 9\nnvim\n").unwrap();
        let (_, out) = kept.run("pkg install nvim");
        assert!(out.contains("for this session only"), "{out}");
        assert_eq!(kept.read("tools/state/nvim"), "mise neovim 9\nnvim\n");
        let list = kept.run("pkg list").1;
        assert!(list.contains("mise  neovim 9\n") && list.contains("neovim 1.0-r0  this session only\n"), "{list}");
        std::fs::write(kept.0.join("tools/bin/psql"), "").unwrap();
        kept.run("pkg install psql");
        assert_eq!(kept.names("kept"), "pg_dump");
        std::fs::remove_dir_all(&kept.0).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_package_has_one_record_whatever_name_installed_it() {
        let kept = Kept::new();
        kept.run("pkg install psql");
        kept.run("pkg install postgresql18-client");
        assert_eq!((kept.names("state"), kept.names("kept")), ("psql".to_owned(), "pg_dump psql".to_owned()));
        // The package's name, as `list` shows it, removes it.
        assert_eq!(kept.run("pkg remove postgresql18-client").0, 0);
        assert_eq!((kept.names("state"), kept.names("kept")), Default::default());

        // Two records of one, as a volume may have: the other stays whole.
        kept.fresh();
        kept.run("pkg install psql");
        std::fs::copy(kept.0.join("tools/state/psql"), kept.0.join("tools/state/postgresql18-client")).unwrap();
        for program in ["psql", "pg_dump"] {
            let stub = kept.0.join("tools/kept").join(program);
            std::fs::write(&stub, std::fs::read_to_string(&stub).unwrap().replace("kept psql\n", "kept postgresql18-client\n")).unwrap();
        }
        assert_eq!(kept.run("pkg remove postgresql18-client").0, 0);
        assert_eq!((kept.names("state"), kept.names("kept")), ("psql".to_owned(), "pg_dump psql".to_owned()));
        assert!(kept.read("tools/kept/pg_dump").contains("\n# kept psql\n"));
        assert_eq!(kept.run("pg_dump </dev/null 2>/dev/null"), (0, "pg_dump \n".to_owned()));
        kept.run("pkg remove psql");

        // Nor does a package take another's programs along, which it needed too.
        kept.run("pkg install openssh; pkg install mosh");
        assert_eq!(kept.names("kept"), "e2e-ssh mosh");
        assert_eq!(kept.run("pkg remove mosh").0, 0);
        assert_eq!((kept.names("state"), kept.names("kept")), ("openssh".to_owned(), "e2e-ssh".to_owned()));
        kept.fresh();
        assert_eq!(kept.run("e2e-ssh </dev/null 2>/dev/null"), (0, "e2e-ssh \n".to_owned()));
        std::fs::remove_dir_all(&kept.0).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn installing_or_bringing_again_loses_no_program() {
        let kept = Kept::new();
        let whole = |kept: &Kept, when: &str| assert_eq!(kept.names("kept"), "pg_dump psql", "{when}");
        kept.run("pkg install psql; pkg install psql");
        whole(&kept, "installed twice");
        kept.fresh();
        kept.run("psql </dev/null; pkg install psql");
        whole(&kept, "brought back, then installed");
        // A first install cut short: its links are there, and no record.
        kept.run("pkg remove psql");
        kept.fresh();
        std::fs::create_dir(kept.0.join("tools/new")).unwrap();
        std::os::unix::fs::symlink(kept.0.join("lib-pg_dump"), kept.0.join("sys/pg_dump")).unwrap();
        kept.run("pkg install psql");
        whole(&kept, "interrupted, then installed");
        assert!(!kept.0.join("tools/new").exists());
        // A bring cut short: the files are there, apk's record of it is not.
        kept.fresh();
        kept.run("psql </dev/null");
        std::fs::remove_file(kept.0.join("ours/psql")).unwrap();
        kept.run("pkg bring psql");
        whole(&kept, "brought again");
        assert_eq!(kept.read("tools/state/psql"), "apk postgresql18-client 1.0-r0\npg_dump\npsql\nneeds libpq shared postgresql18-client\n");
        std::fs::remove_dir_all(&kept.0).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn what_the_toolbox_has_is_neither_kept_nor_removed() {
        let kept = Kept::new();
        // Its programs come first on PATH: a stub would never run.
        let (code, out) = kept.run("pkg install findutils");
        assert!(code == 0 && out.contains("for this session only"), "{out}");
        assert!(kept.names("state").is_empty() && !kept.0.join("tools/kept").exists());
        assert!(kept.run("pkg list").1.ends_with("findutils 1.0-r0  this session only\n"));
        // (`--tools` still brings it: the download is all there is of it.)
        kept.fresh();
        assert_eq!(kept.run("pkg restore findutils; find x </dev/null"), (0, "find x\n".to_owned()));

        kept.fresh();
        assert_eq!(kept.run("pkg install tcpdump"), (0, "pkg: tcpdump is in the toolbox already\n".to_owned()));
        assert_eq!(kept.read("log"), "");
        // A later toolbox includes the package: removal keeps its copy.
        std::fs::write(kept.0.join("tools/state/tcpdump"), "apk tcpdump 1.0-r0\nneeds \n").unwrap();
        std::fs::create_dir_all(kept.0.join("ours")).unwrap();
        std::fs::write(kept.0.join("ours/tcpdump"), "apk tcpdump 1.0-r0\n").unwrap();
        std::fs::write(kept.0.join("installed"), "tcpdump\n").unwrap();
        assert_eq!(kept.run("pkg remove tcpdump").0, 0);
        assert_eq!((kept.read("log"), kept.read("installed")), (String::new(), "tcpdump\n".to_owned()));
        std::fs::remove_dir_all(&kept.0).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_damaged_download_is_fetched_again_into_a_folder_of_its_own() {
        let kept = Kept::new();
        kept.run("pkg install nvim");
        let cached = kept.0.join("tools/apk/neovim-1.0-r0.abc.apk");
        let damage = || std::fs::write(&cached, "bad\n").unwrap();
        for again in ["nvim", "pkg install nvim"] {
            kept.fresh();
            damage();
            let (code, out) = kept.run(&format!("{again} </dev/null"));
            assert_eq!((code, std::fs::read_to_string(&cached).unwrap().as_str()), (0, ""), "{again}: {out}");
        }
        // A download that fails loses nothing of what was there.
        kept.fresh();
        damage();
        kept.flag("fail-update-cache", true);
        assert_eq!(kept.run("nvim </dev/null").0, 127);
        assert!(std::fs::read_to_string(&cached).unwrap() == "bad\n" && !kept.0.join("tools/new").exists());
        std::fs::remove_dir_all(&kept.0).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn what_is_kept_lists_without_root_and_an_interrupt_writes_no_escape() {
        use std::os::unix::fs::PermissionsExt;
        let kept = Kept::new();
        kept.run("pkg install nvim");
        kept.fresh();
        let mode = |mode| std::fs::set_permissions(kept.0.join("tools"), std::fs::Permissions::from_mode(mode)).unwrap();
        mode(0o555);
        let (code, out) = kept.run("pkg list");
        mode(0o755);
        assert_eq!((code, out.split_whitespace().collect::<Vec<_>>().join(" ").as_str()), (0, "nvim apk neovim 1.0-r0"));

        kept.flag("slow", true);
        let (code, out) = kept.run("pkg bring nvim & sleep 0.5; kill -TERM $!; wait $!");
        assert!(code == 130 && !out.contains('\x1b') && !out.contains('\r'), "{code} {out:?}");
        assert!(!kept.0.join("apkconf").exists());
        std::fs::remove_dir_all(&kept.0).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_login_shell_gets_the_volumes_folders_back_once() {
        let dir = super::super::tests::scripts_folder();
        let at = dir.display().to_string();
        std::fs::create_dir(dir.join("bin")).unwrap();
        let profile = PROFILE.replace("/kiri-tools", &at);
        let twice = format!("PATH=/usr/bin:/bin\n{profile}{profile}echo \"$PATH\"");
        assert_eq!(bash(&dir, &twice, &[]).1, format!("/usr/bin:/bin:{at}/bin\n"));
        std::fs::create_dir(dir.join("kept")).unwrap();
        assert_eq!(bash(&dir, &twice, &[]).1, format!("/usr/bin:/bin:{at}/bin:{at}/kept\n"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn only_a_builds_name_is_kiris() {
        assert!(build_tag(&tag()));
        for theirs in ["mine", "latest", "3.24.3", "3.24.3-mine", "v3-0123abcd", "3.24.3-0123abcd-dev", "3.24.3-0123abcd-0123456789ab-x", "<none>"] {
            assert!(!build_tag(theirs), "{theirs}");
        }
    }

    #[test]
    fn only_the_pinned_base_layer_passes() {
        assert!(check_layers(br#"["sha256:ab"]"#, "ab").is_ok());
        for other in [&br#"["sha256:cd"]"#[..], br#"["sha256:ab","sha256:ab"]"#, b"[]", b"null", b""] {
            assert!(check_layers(other, "ab").unwrap_err().contains("refusing"), "{other:?}");
        }
    }
}
