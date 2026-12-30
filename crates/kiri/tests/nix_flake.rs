//! Structural and systemd-unit parity checks for `flake.nix` against
//! `packaging/linux/kiri.service` and `packaging/linux/docker-wrapper`.

use std::collections::BTreeMap;
use std::path::PathBuf;

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf()
}

fn strip_nix_comments_and_strings(src: &str) -> Result<(), String> {
    let bytes = src.as_bytes();
    let mut stack: Vec<(char, usize)> = Vec::new();
    let mut i = 0;
    let mut line = 1usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if b == b'#' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let start = line;
            i += 2;
            let mut closed = false;
            while i + 1 < bytes.len() {
                if bytes[i] == b'\n' {
                    line += 1;
                }
                if bytes[i] == b'*' && bytes[i + 1] == b'/' {
                    i += 2;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(format!("unclosed /* comment starting at line {start}"));
            }
            continue;
        }
        if b == b'\'' && bytes.get(i + 1) == Some(&b'\'') {
            let start = line;
            i += 2;
            let mut closed = false;
            while i + 1 < bytes.len() {
                if bytes[i] == b'\n' {
                    line += 1;
                }
                if bytes[i] == b'\'' && bytes[i + 1] == b'\'' {
                    if bytes.get(i + 2) == Some(&b'\'')
                        || bytes.get(i + 2) == Some(&b'$')
                        || bytes.get(i + 2) == Some(&b'\\')
                    {
                        i += 3;
                        continue;
                    }
                    i += 2;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(format!("unclosed '' string starting at line {start}"));
            }
            continue;
        }
        if b == b'"' {
            let start = line;
            i += 1;
            let mut closed = false;
            while i < bytes.len() {
                if bytes[i] == b'\n' {
                    line += 1;
                }
                if bytes[i] == b'\\' {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'$' && bytes.get(i + 1) == Some(&b'{') {
                    // Track nested `${...}` interpolation inside double-quoted strings.
                    stack.push(('"', line));
                    stack.push(('{', line));
                    i += 2;
                    closed = true;
                    break;
                }
                if bytes[i] == b'"' {
                    i += 1;
                    closed = true;
                    break;
                }
                i += 1;
            }
            if !closed {
                return Err(format!("unclosed \" string starting at line {start}"));
            }
            continue;
        }
        match b {
            b'{' | b'(' | b'[' => {
                stack.push((b as char, line));
            }
            b'}' => {
                match stack.pop() {
                    Some(('{', _)) => {}
                    other => return Err(format!("unexpected '}}' at line {line} (open: {other:?})")),
                }
                if stack.last().is_some_and(|(c, _)| *c == '"') {
                    // Resume scanning the enclosing double-quoted string after `${...}`.
                    let (_, str_line) = stack.pop().unwrap();
                    i += 1;
                    let mut closed = false;
                    while i < bytes.len() {
                        if bytes[i] == b'\n' {
                            line += 1;
                        }
                        if bytes[i] == b'\\' {
                            i += 2;
                            continue;
                        }
                        if bytes[i] == b'$' && bytes.get(i + 1) == Some(&b'{') {
                            stack.push(('"', str_line));
                            stack.push(('{', line));
                            i += 2;
                            closed = true;
                            break;
                        }
                        if bytes[i] == b'"' {
                            i += 1;
                            closed = true;
                            break;
                        }
                        i += 1;
                    }
                    if !closed {
                        return Err(format!("unclosed \" string starting at line {str_line}"));
                    }
                    continue;
                }
            }
            b')' => match stack.pop() {
                Some(('(', _)) => {}
                other => return Err(format!("unexpected ')' at line {line} (open: {other:?})")),
            },
            b']' => match stack.pop() {
                Some(('[', _)) => {}
                other => return Err(format!("unexpected ']' at line {line} (open: {other:?})")),
            },
            _ => {}
        }
        i += 1;
    }
    if let Some((ch, open_line)) = stack.pop() {
        return Err(format!("unclosed '{ch}' starting at line {open_line}"));
    }
    Ok(())
}

fn parse_systemd_service(unit: &str) -> BTreeMap<String, Vec<String>> {
    let mut section = String::new();
    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for raw in unit.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            section = line[1..line.len() - 1].to_owned();
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            map.entry(format!("{section}.{}", k.trim()))
                .or_default()
                .push(v.trim().to_owned());
        }
    }
    map
}

#[test]
fn flake_nix_exports_packages_overlay_module_options_and_matches_kiri_service() {
    let root = repo_root();
    let flake = std::fs::read_to_string(root.join("flake.nix")).expect("read flake.nix");
    let service = std::fs::read_to_string(root.join("packaging/linux/kiri.service")).expect("read kiri.service");

    strip_nix_comments_and_strings(&flake).expect("flake.nix brackets and strings must balance cleanly");

    // 1. Supported systems, packages (`kiri`, `kiri-lite`, `default`), overlay, and NixOS modules.
    for required in [
        r#"systems = [ "x86_64-linux" "aarch64-linux" ];"#,
        r#"pname = "kiri-lite";"#,
        r#"pname = "kiri";"#,
        "inherit (built) kiri kiri-lite;",
        "default = built.kiri;",
        "overlays.default =",
        "default = nixosModule;",
        "kiri = nixosModule;",
        "$out/libexec/kiri/bin/docker",
        "$out/libexec/kiri/cli-plugins/docker-compose",
        "$out/libexec/kiri/cli-plugins/docker-buildx",
        "$out/libexec/docker/cli-plugins/docker-compose",
        "$out/libexec/docker/cli-plugins/docker-buildx",
        "$out/bin/docker",
    ] {
        assert!(flake.contains(required), "flake.nix missing `{required}`");
    }

    // 2. NixOS module options (`enable`, `package`, `enableDockerCli`, `users`, `socketGroup`)
    //    plus kernel modules, sysctl, polkit, and NixOS PATH packages.
    for opt in [
        "enable = lib.mkEnableOption",
        "package = lib.mkOption",
        "self.packages.${pkgs.stdenv.hostPlatform.system}.kiri",
        "enableDockerCli = lib.mkOption",
        "!(config.virtualisation.docker.enable or false)",
        "users = lib.mkOption",
        "lib.types.listOf lib.types.str",
        "socketGroup = lib.mkOption",
        "users.groups.${cfg.socketGroup}",
        "members = cfg.users;",
        r#"boot.kernel.sysctl."net.ipv4.ip_forward" = lib.mkDefault true;"#,
        "security.polkit.enable = lib.mkDefault true;",
    ] {
        assert!(flake.contains(opt), "flake.nix missing NixOS option/config `{opt}`");
    }

    for kmod in ["overlay", "br_netfilter", "nf_tables", "tun", "loop", "veth"] {
        assert!(
            flake.contains(&format!("\"{kmod}\"")),
            "flake.nix boot.kernelModules missing `{kmod}`",
        );
    }

    for pkg in [
        "pkgs.kmod",
        "pkgs.iproute2",
        "pkgs.util-linux",
        "pkgs.e2fsprogs",
        "pkgs.nftables",
        "pkgs.iptables",
        "pkgs.coreutils",
        "pkgs.procps",
    ] {
        assert!(
            flake.contains(pkg),
            "flake.nix systemd.services.kiri.path missing `{pkg}`",
        );
    }

    // 3. Exact parity with `packaging/linux/kiri.service`.
    let unit = parse_systemd_service(&service);
    assert_eq!(unit["Service.LimitNPROC"], ["infinity"]);
    assert_eq!(unit["Service.LimitCORE"], ["infinity"]);
    assert_eq!(unit["Service.TasksMax"], ["infinity"]);
    assert_eq!(unit["Service.KillMode"], ["mixed"]);
    assert_eq!(unit["Service.Restart"], ["on-failure"]);
    assert_eq!(unit["Service.RuntimeDirectory"], ["kiri"]);
    assert_eq!(unit["Service.RuntimeDirectoryMode"], ["0755"]);
    assert_eq!(unit["Service.StateDirectory"], ["kiri-daemon"]);
    assert_eq!(unit["Service.StateDirectoryMode"], ["0700"]);
    assert_eq!(unit["Service.UMask"], ["0027"]);
    assert_eq!(unit["Service.Delegate"], ["yes"]);

    for service_setting in [
        r#"ExecStart = "${cfg.package}/bin/kiri daemon";"#,
        "ExecStartPost =",
        "ln -s /run/kiri/docker.sock /run/docker.sock",
        "ExecStopPost =",
        "rm -f /run/docker.sock",
        r#""KIRI_SOCKET=/run/kiri/docker.sock""#,
        r#""KIRI_SOCKET_GROUP=${cfg.socketGroup}""#,
        r#""HOME=/var/lib/kiri-daemon""#,
        "Delegate = true;",
        r#"LimitNPROC = "infinity";"#,
        r#"LimitCORE = "infinity";"#,
        r#"TasksMax = "infinity";"#,
        r#"KillMode = "mixed";"#,
        r#"Restart = "on-failure";"#,
        r#"RuntimeDirectory = "kiri";"#,
        r#"RuntimeDirectoryMode = "0755";"#,
        r#"StateDirectory = "kiri-daemon";"#,
        r#"StateDirectoryMode = "0700";"#,
        r#"UMask = "0027";"#,
    ] {
        assert!(
            flake.contains(service_setting),
            "flake.nix systemd.services.kiri.serviceConfig out of parity with kiri.service: missing `{service_setting}`",
        );
    }
}

#[test]
fn cargo_lock_git_deps_have_flake_output_hashes() {
    let root = repo_root();
    let flake = std::fs::read_to_string(root.join("flake.nix")).expect("read flake.nix");
    let lock = std::fs::read_to_string(root.join("Cargo.lock")).expect("read Cargo.lock");

    // Group locked git packages by their source (`git+<url>#<rev>`).
    let mut git_groups: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut cur_name: Option<String> = None;
    let mut cur_ver: Option<String> = None;
    let mut cur_src: Option<String> = None;
    let flush = |groups: &mut BTreeMap<String, Vec<String>>,
                 name: &mut Option<String>,
                 ver: &mut Option<String>,
                 src: &mut Option<String>| {
        if let (Some(n), Some(v), Some(s)) = (name.take(), ver.take(), src.take())
            && s.starts_with("git+")
        {
            groups.entry(s).or_default().push(format!("{n}-{v}"));
        }
    };
    for raw in lock.lines() {
        let line = raw.trim();
        if line == "[[package]]" {
            flush(&mut git_groups, &mut cur_name, &mut cur_ver, &mut cur_src);
        } else if let Some(v) = line.strip_prefix("name = ") {
            cur_name = Some(v.trim_matches('"').to_owned());
        } else if let Some(v) = line.strip_prefix("version = ") {
            cur_ver = Some(v.trim_matches('"').to_owned());
        } else if let Some(v) = line.strip_prefix("source = ") {
            cur_src = Some(v.trim_matches('"').to_owned());
        }
    }
    flush(&mut git_groups, &mut cur_name, &mut cur_ver, &mut cur_src);

    assert!(
        !git_groups.is_empty(),
        "expected at least one git dependency in Cargo.lock"
    );
    assert!(
        flake.contains("outputHashes"),
        "flake.nix must define cargoLock.outputHashes when Cargo.lock contains git dependencies"
    );
    for (source, keys) in &git_groups {
        let matched = keys.iter().any(|k| {
            let needle = format!("\"{k}\" = \"sha256-");
            flake.contains(&needle)
        });
        assert!(
            matched,
            "flake.nix cargoLock.outputHashes is missing a sha256 SRI hash for git source `{source}` (candidate keys: {keys:?})"
        );
    }
}
