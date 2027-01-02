//! `kiri registry`: daemon.json's registry settings from the terminal, the
//! same lists as Settings → Registries.
//!
//! - `insecure`: registries reached without a verified certificate (a
//!   self-signed one, or plain HTTP), Docker's `insecure-registries`. Only
//!   the hosts and networks listed.
//! - `mirror`: Docker Hub's pull-through mirrors, Docker's
//!   `registry-mirrors`, tried in order before Docker Hub itself.
//!
//! The file is the daemon's (`~/.kiri/daemon.json`), because pulls, pushes
//! and logins happen there, so these commands go through its API as
//! `kiri machine` does. On Windows the whole command runs inside Kiri's WSL
//! distro (crates/kiri/src/wsl.rs), with the daemon's own HOME.

use std::io;

use serde_json::{Value, json};

use kiri_image::{Insecure, Mirror};

use crate::client;

const USAGE: &str = "\
usage: kiri registry                                  both lists and the file they are in
       kiri registry insecure [list] | add HOST... | remove HOST...
                             registries without a verified certificate (self-signed
                             or plain HTTP): registry.lan:5000, 10.0.0.0/8
       kiri registry mirror [list] | add URL... | remove URL...
                             Docker Hub mirrors, tried in order before Docker Hub
       --json, with any of them: one line of JSON, the daemon's report for
                             `kiri registry`, the list itself for the others";

/// Checks an entry and writes it the way daemon.json keeps it.
type Check = fn(&str) -> Result<String, String>;

const INSECURE: &str = "insecure-registries";
const MIRRORS: &str = "registry-mirrors";

#[derive(Debug, PartialEq, Eq)]
enum Cmd {
    Help,
    Show { json: bool },
    List { key: &'static str, json: bool },
    Add { key: &'static str, entries: Vec<String>, json: bool },
    Remove { key: &'static str, entries: Vec<String>, json: bool },
}

fn parse(args: &[String]) -> Result<Cmd, String> {
    if args.iter().any(|a| matches!(a.as_str(), "-h" | "--help"))
        || matches!(args.first().map(String::as_str), Some("help"))
    {
        return Ok(Cmd::Help);
    }
    let mut json = false;
    let mut rest = Vec::with_capacity(args.len());
    for a in args {
        if a == "--json" {
            json = true;
        } else {
            rest.push(a.as_str());
        }
    }
    let (key, check): (&'static str, Check) = match rest.first().copied() {
        None => return Ok(Cmd::Show { json }),
        Some("insecure") => (INSECURE, |s| Insecure::parse(s).map(|e| e.as_string())),
        Some("mirror" | "mirrors") => (MIRRORS, |s| Mirror::parse(s).map(|m| m.as_url())),
        _ => return Err(USAGE.into()),
    };
    let check_entries = |names: &[&str]| -> Result<Vec<String>, String> {
        if names.is_empty() {
            return Err(USAGE.into());
        }
        names.iter().map(|n| check(n)).collect()
    };
    match rest.get(1).copied() {
        None => Ok(Cmd::List { key, json }),
        Some("list" | "ls") if rest.len() == 2 => Ok(Cmd::List { key, json }),
        Some("add") => Ok(Cmd::Add { key, entries: check_entries(&rest[2..])?, json }),
        Some("remove" | "rm") => Ok(Cmd::Remove { key, entries: check_entries(&rest[2..])?, json }),
        _ => Err(USAGE.into()),
    }
}

pub fn run(args: &[String]) -> io::Result<()> {
    run_with(args, client::alive)
}

fn run_with(args: &[String], alive: impl FnOnce() -> bool) -> io::Result<()> {
    let cmd = parse(args).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    if matches!(cmd, Cmd::Help) {
        println!("{USAGE}");
        return Ok(());
    }
    if !alive() {
        return Err(io::Error::other("kiri daemon is not running: open Kiri or run `kiri daemon`"));
    }
    match cmd {
        Cmd::Help => unreachable!(),
        Cmd::Show { json } => show(&client::get("/kiri/registries")?, json),
        Cmd::List { key, json } => {
            let now = client::get("/kiri/registries")?;
            list(key, &strings(&now[key]), json);
            problems(&now);
            Ok(())
        }
        Cmd::Add { key, entries, json } => {
            let mut now = strings(&client::get("/kiri/registries")?[key]);
            for n in entries {
                if !now.contains(&n) {
                    now.push(n);
                }
            }
            save(key, &now, json)
        }
        Cmd::Remove { key, entries, json } => {
            let mut now = strings(&client::get("/kiri/registries")?[key]);
            for n in entries {
                let before = now.len();
                now.retain(|e| *e != n);
                if now.len() == before {
                    return Err(io::Error::other(format!("{n} is not in {key}")));
                }
            }
            save(key, &now, json)
        }
    }
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|s| s.as_str()).map(str::to_owned).collect()
}

fn list(key: &str, entries: &[String], json: bool) {
    if json {
        println!("{}", json!(entries));
        return;
    }
    match (key, entries.is_empty()) {
        (INSECURE, true) => println!("no insecure registries: every registry is reached over verified HTTPS"),
        (INSECURE, false) => println!("insecure registries (no verified certificate; HTTPS first, then plain HTTP):"),
        (_, true) => println!("no registry mirrors: Docker Hub images come from Docker Hub itself"),
        (_, false) => println!("registry mirrors of Docker Hub, in the order a pull tries them:"),
    }
    for e in entries {
        println!("  {e}");
    }
}

fn problems(report: &Value) {
    for p in strings(&report["problems"]) {
        eprintln!("skipped: {p}");
    }
}

fn show(report: &Value, json: bool) -> io::Result<()> {
    if json {
        println!("{report}");
        return Ok(());
    }
    list(INSECURE, &strings(&report[INSECURE]), false);
    list(MIRRORS, &strings(&report[MIRRORS]), false);
    if let Some(p) = report["path"].as_str() {
        println!("in {p}");
    }
    problems(report);
    Ok(())
}

fn save(key: &str, entries: &[String], json: bool) -> io::Result<()> {
    let r = client::request("POST", "/kiri/registries", Some(&json!({ key: entries })))?;
    if !r.ok() {
        return Err(io::Error::other(r.error()));
    }
    let now = client::get("/kiri/registries")?;
    list(key, &strings(&now[key]), json);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{Cmd, INSECURE, MIRRORS, parse, run_with};
    use std::io;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn parses_show_list_add_and_remove() {
        assert_eq!(parse(&[]), Ok(Cmd::Show { json: false }));
        assert_eq!(parse(&args("--json")), Ok(Cmd::Show { json: true }));
        assert_eq!(parse(&args("insecure")), Ok(Cmd::List { key: INSECURE, json: false }));
        assert_eq!(parse(&args("insecure list --json")), Ok(Cmd::List { key: INSECURE, json: true }));
        assert_eq!(parse(&args("mirror ls")), Ok(Cmd::List { key: MIRRORS, json: false }));
        assert_eq!(parse(&args("mirrors --json list")), Ok(Cmd::List { key: MIRRORS, json: true }));
        assert_eq!(
            parse(&args("insecure add registry.lan:5000 10.0.0.0/8")),
            Ok(Cmd::Add { key: INSECURE, entries: vec!["registry.lan:5000".into(), "10.0.0.0/8".into()], json: false }),
        );
        assert_eq!(
            parse(&args("mirror remove https://mirror.example.com --json")),
            Ok(Cmd::Remove { key: MIRRORS, entries: vec!["https://mirror.example.com".into()], json: true }),
        );
        assert_eq!(
            parse(&args("mirrors rm https://mirror.example.com")),
            Ok(Cmd::Remove { key: MIRRORS, entries: vec!["https://mirror.example.com".into()], json: false }),
        );
    }

    #[test]
    fn refuses_extra_list_arguments_and_invalid_entries() {
        for bad in [
            "bogus",
            "--unknown",
            "insecure bogus",
            "insecure list extra",
            "insecure ls --unknown",
            "mirror list extra",
            "mirrors ls a b",
            "insecure add",
            "insecure remove",
            "mirror add",
            "mirror rm",
        ] {
            assert!(parse(&args(bad)).unwrap_err().starts_with("usage:"), "{bad}");
        }
        assert!(parse(&args("mirror add ftp://mirror.example.com")).is_err());
        assert!(parse(&args("insecure add https://not-just-a-host/path")).is_err());
    }

    #[test]
    fn help_succeeds_without_touching_the_socket() {
        for h in ["--help", "-h", "help", "insecure --help", "mirror add -h"] {
            run_with(&args(h), || panic!("help must not check daemon: {h}")).unwrap();
        }
    }

    #[test]
    fn bad_arguments_fail_before_touching_the_socket() {
        for bad in [
            "bogus",
            "insecure list extra",
            "mirror ls extra",
            "insecure add",
            "mirror add ftp://mirror.example.com",
            "insecure add https://bad/path",
        ] {
            let err = run_with(&args(bad), || panic!("checked daemon before arguments: {bad}")).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput, "{bad}: {err}");
        }
    }

    #[test]
    fn says_when_the_daemon_is_not_running() {
        for cmd in ["", "--json", "insecure", "mirror list", "insecure add registry.lan:5000"] {
            let err = run_with(&args(cmd), || false).unwrap_err();
            assert_eq!(err.to_string(), "kiri daemon is not running: open Kiri or run `kiri daemon`", "{cmd}");
        }
    }
}
