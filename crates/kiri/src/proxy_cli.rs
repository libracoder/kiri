//! `kiri proxy`: proxy settings from the terminal, the same settings as
//! Settings -> Network (`proxy.json`).
//!
//! The file lives in the daemon's state directory (`~/.kiri/proxy.json` on
//! macOS or a user-run daemon; `/var/lib/kiri-daemon/.kiri/proxy.json` under
//! Linux `kiri.service` and Windows WSL), because pulls, pushes, logins and
//! builds happen in the daemon. Commands talk to the daemon's `/kiri/proxy`
//! API so changes apply at once without restarting `kiri.service`.

use std::io::{self, Read as _};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::client;
use crate::daemon::proxy;

pub(crate) const USAGE: &str = "\
usage: kiri proxy [status] [--json]                   show proxy settings, active proxy, and config path
       kiri proxy set [--mode system|custom|none] [--http URL] [--https URL]
                      [--no-proxy LIST] [--containers on|off] [--json]
                             update proxy settings (setting http/https/no-proxy switches mode to custom)
       kiri proxy system [--containers on|off] [--json]
                             use the system proxy (macOS/Windows settings, or Linux env vars)
       kiri proxy off [--json]
                             disable proxy use (mode = none)
       kiri proxy import PATH [--json]
                             load a proxy.json file (use - for stdin; applies at once, no restart)
       kiri proxy example    print a valid proxy.json example";

const MAX_IMPORT_BYTES: u64 = 64 << 10;

#[derive(Debug, Default, PartialEq, Eq)]
struct SetOpts {
    mode: Option<String>,
    http: Option<String>,
    https: Option<String>,
    no_proxy: Option<String>,
    containers: Option<bool>,
}

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Help,
    Example,
    Show { json: bool },
    Set { opts: SetOpts, json: bool },
    System { containers: Option<bool>, json: bool },
    Off { json: bool },
    Import { path: String, json: bool },
}

fn parse_bool(flag: &str, v: &str) -> Result<bool, String> {
    match v.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "1" | "yes" => Ok(true),
        "off" | "false" | "0" | "no" => Ok(false),
        _ => Err(format!("{flag} must be on or off, not {v:?}")),
    }
}

fn take_value<'a>(flag: &str, inline: Option<&'a str>, it: &mut std::slice::Iter<'a, String>) -> Result<&'a str, String> {
    if let Some(v) = inline {
        return Ok(v);
    }
    it.next().map(String::as_str).ok_or_else(|| format!("{flag} requires a value"))
}

fn split_flag(arg: &str) -> (&str, Option<&str>) {
    match arg.split_once('=') {
        Some((k, v)) => (k, Some(v)),
        None => (arg, None),
    }
}

fn parse_args(args: &[String]) -> Result<Action, String> {
    if args.iter().any(|a| matches!(a.as_str(), "-h" | "--help"))
        || matches!(args.first().map(String::as_str), Some("help"))
    {
        return Ok(Action::Help);
    }
    if matches!(args.first().map(String::as_str), Some("example")) {
        if args.len() > 1 {
            return Err(USAGE.into());
        }
        return Ok(Action::Example);
    }
    let mut json = false;
    let mut rest = Vec::with_capacity(args.len());
    for a in args {
        if a == "--json" {
            json = true;
        } else {
            rest.push(a.clone());
        }
    }
    let Some((first, tail)) = rest.split_first() else {
        return Ok(Action::Show { json });
    };
    match first.as_str() {
        "status" | "show" => {
            if !tail.is_empty() {
                return Err(USAGE.into());
            }
            Ok(Action::Show { json })
        }
        "off" | "none" => {
            if !tail.is_empty() {
                return Err(USAGE.into());
            }
            Ok(Action::Off { json })
        }
        "system" => {
            let mut containers = None;
            let mut it = tail.iter();
            while let Some(raw) = it.next() {
                let (flag, inline) = split_flag(raw);
                match flag {
                    "--containers" => {
                        let v = take_value("--containers", inline, &mut it)?;
                        containers = Some(parse_bool("--containers", v)?);
                    }
                    _ => return Err(format!("unknown option {raw}\n\n{USAGE}")),
                }
            }
            Ok(Action::System { containers, json })
        }
        "set" => {
            let mut opts = SetOpts::default();
            let mut it = tail.iter();
            while let Some(raw) = it.next() {
                let (flag, inline) = split_flag(raw);
                match flag {
                    "--mode" => {
                        let v = take_value("--mode", inline, &mut it)?.trim();
                        if !["system", "custom", "none"].contains(&v) {
                            return Err(format!("--mode must be system, custom or none, not {v:?}"));
                        }
                        opts.mode = Some(v.to_owned());
                    }
                    "--http" => {
                        opts.http = Some(take_value("--http", inline, &mut it)?.trim().to_owned());
                    }
                    "--https" => {
                        opts.https = Some(take_value("--https", inline, &mut it)?.trim().to_owned());
                    }
                    "--no-proxy" => {
                        opts.no_proxy = Some(take_value("--no-proxy", inline, &mut it)?.trim().to_owned());
                    }
                    "--containers" => {
                        let v = take_value("--containers", inline, &mut it)?;
                        opts.containers = Some(parse_bool("--containers", v)?);
                    }
                    _ => return Err(format!("unknown option {raw}\n\n{USAGE}")),
                }
            }
            if opts == SetOpts::default() {
                return Err(USAGE.into());
            }
            Ok(Action::Set { opts, json })
        }
        "import" => match tail {
            [path] if !path.trim().is_empty() => Ok(Action::Import { path: path.clone(), json }),
            _ => Err(USAGE.into()),
        },
        _ => Err(USAGE.into()),
    }
}

fn apply_set(current: &Value, opts: &SetOpts) -> Value {
    let cur_mode = current["mode"].as_str().unwrap_or("system");
    let mode = match opts.mode.as_deref() {
        Some(m) => m,
        None if opts.http.is_some() || opts.https.is_some() || opts.no_proxy.is_some() => "custom",
        None => cur_mode,
    };
    let http = opts.http.as_deref().unwrap_or_else(|| current["http"].as_str().unwrap_or(""));
    let https = opts.https.as_deref().unwrap_or_else(|| current["https"].as_str().unwrap_or(""));
    let no_proxy = opts.no_proxy.as_deref().unwrap_or_else(|| current["no_proxy"].as_str().unwrap_or(""));
    let containers = opts.containers.unwrap_or_else(|| current["containers"].as_bool().unwrap_or(false));
    json!({
        "mode": mode,
        "http": http,
        "https": https,
        "no_proxy": no_proxy,
        "containers": containers,
    })
}

fn read_import_bytes(path: &str) -> io::Result<Vec<u8>> {
    if path == "-" {
        let mut bytes = Vec::new();
        io::stdin().take(MAX_IMPORT_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_IMPORT_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("proxy.json is larger than {} KiB", MAX_IMPORT_BYTES >> 10),
            ));
        }
        return Ok(bytes);
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    let f = options.open(path)?;
    let meta = f.metadata()?;
    if !meta.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{path} is not a regular file")));
    }
    if meta.len() > MAX_IMPORT_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{path} is larger than {} KiB", MAX_IMPORT_BYTES >> 10),
        ));
    }
    let mut bytes = Vec::new();
    f.take(MAX_IMPORT_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_IMPORT_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{path} is larger than {} KiB", MAX_IMPORT_BYTES >> 10),
        ));
    }
    Ok(bytes)
}

fn parse_import(bytes: &[u8]) -> Result<Value, String> {
    let (settings, problems) = proxy::parse_settings(bytes);
    if !problems.is_empty() {
        return Err(problems.join("; "));
    }
    Ok(settings)
}

fn format_report(report: &Value) -> String {
    let s = &report["settings"];
    let e = &report["effective"];
    let mode = s["mode"].as_str().unwrap_or("system");
    let containers = if s["containers"].as_bool().unwrap_or(false) { "on" } else { "off" };
    let redact = |v: &Value| -> String {
        v.as_str()
            .filter(|x| !x.is_empty())
            .map(|x| proxy::without_password(x.to_owned()))
            .unwrap_or_else(|| "(none)".into())
    };

    let mut out = String::new();
    out.push_str(&format!("mode:       {mode}\n"));
    if mode == "custom" || !s["http"].as_str().unwrap_or("").is_empty() || !s["https"].as_str().unwrap_or("").is_empty() {
        out.push_str(&format!("http:       {}\n", redact(&s["http"])));
        out.push_str(&format!("https:      {}\n", redact(&s["https"])));
        let np = s["no_proxy"].as_str().unwrap_or("");
        out.push_str(&format!("no_proxy:   {}\n", if np.is_empty() { "(none)" } else { np }));
    }
    out.push_str(&format!("containers: {containers}\n"));

    let eff_http = e["http"].as_str().map(|x| proxy::without_password(x.to_owned()));
    let eff_https = e["https"].as_str().map(|x| proxy::without_password(x.to_owned()));
    let eff_no: Vec<&str> = e["no_proxy"].as_array().into_iter().flatten().filter_map(|v| v.as_str()).collect();
    let pac = e["pac"].as_bool().unwrap_or(false);
    match (&eff_http, &eff_https) {
        (None, None) if pac => {
            out.push_str("effective:  none (system PAC script is not evaluated; use `kiri proxy set`)\n");
        }
        (None, None) => {
            out.push_str("effective:  none\n");
        }
        _ => {
            let mut parts = Vec::new();
            if let Some(h) = &eff_http {
                parts.push(format!("http={h}"));
            }
            if let Some(h) = &eff_https {
                parts.push(format!("https={h}"));
            }
            if !eff_no.is_empty() {
                parts.push(format!("no_proxy={}", eff_no.join(",")));
            }
            out.push_str(&format!("effective:  {}\n", parts.join(" ")));
        }
    }
    if let Some(p) = report["path"].as_str().filter(|p| !p.is_empty()) {
        out.push_str(&format!("in {p}\n"));
    }
    out
}

fn ignored_home_proxy_note(daemon_path: Option<&str>, user_home: Option<&Path>) -> Option<String> {
    let daemon_path = daemon_path.filter(|p| !p.is_empty())?;
    let home = user_home?;
    let home_proxy = home.join(crate::flavor::STATE.get()).join("proxy.json");
    if home_proxy == Path::new(daemon_path) || !home_proxy.is_file() {
        return None;
    }
    Some(format!(
        "note: {} is not read by this daemon (it reads {}); apply it with: kiri proxy import {}",
        home_proxy.display(),
        daemon_path,
        home_proxy.display(),
    ))
}

fn print_report(report: &Value, json: bool) {
    if json {
        println!("{report}");
        return;
    }
    print!("{}", format_report(report));
    if let Some(problems) = report["problems"].as_array() {
        for p in problems.iter().filter_map(|v| v.as_str()) {
            eprintln!("problem: {p}");
        }
    }
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if let Some(note) = ignored_home_proxy_note(report["path"].as_str(), home.as_deref()) {
        eprintln!("{note}");
    }
}

fn save(payload: &Value, json: bool) -> io::Result<()> {
    let r = client::request("POST", "/kiri/proxy", Some(payload))?;
    if !r.ok() {
        return Err(io::Error::other(r.error()));
    }
    let report = serde_json::from_slice::<Value>(&r.body).unwrap_or_else(|_| client::get("/kiri/proxy").unwrap_or(Value::Null));
    print_report(&report, json);
    Ok(())
}

pub fn run(args: &[String]) -> io::Result<()> {
    let action = parse_args(args).map_err(io::Error::other)?;
    match action {
        Action::Help => {
            println!("{USAGE}");
            return Ok(());
        }
        Action::Example => {
            print!("{}", proxy::EXAMPLE_JSON);
            return Ok(());
        }
        _ => {}
    }
    if !client::alive() {
        return Err(io::Error::other("kiri daemon is not running: open Kiri or run `kiri daemon`"));
    }
    match action {
        Action::Help | Action::Example => unreachable!(),
        Action::Show { json } => {
            let report = client::get("/kiri/proxy")?;
            print_report(&report, json);
            Ok(())
        }
        Action::Off { json } => {
            let now = client::get("/kiri/proxy")?;
            let mut payload = now["settings"].clone();
            payload["mode"] = json!("none");
            save(&payload, json)
        }
        Action::System { containers, json } => {
            let now = client::get("/kiri/proxy")?;
            let mut payload = now["settings"].clone();
            payload["mode"] = json!("system");
            if let Some(c) = containers {
                payload["containers"] = json!(c);
            }
            save(&payload, json)
        }
        Action::Set { opts, json } => {
            let now = client::get("/kiri/proxy")?;
            let payload = apply_set(&now["settings"], &opts);
            save(&payload, json)
        }
        Action::Import { path, json } => {
            let bytes = read_import_bytes(&path)?;
            let payload = parse_import(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
            save(&payload, json)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| (*a).to_owned()).collect()
    }

    #[test]
    fn parses_proxy_cli_commands_and_flags() {
        assert_eq!(parse_args(&s(&[])).unwrap(), Action::Show { json: false });
        assert_eq!(parse_args(&s(&["status", "--json"])).unwrap(), Action::Show { json: true });
        assert_eq!(parse_args(&s(&["--help"])).unwrap(), Action::Help);
        assert_eq!(parse_args(&s(&["set", "-h"])).unwrap(), Action::Help);
        assert_eq!(parse_args(&s(&["example"])).unwrap(), Action::Example);
        assert_eq!(parse_args(&s(&["off"])).unwrap(), Action::Off { json: false });
        assert_eq!(parse_args(&s(&["system", "--containers", "on"])).unwrap(), Action::System { containers: Some(true), json: false });
        assert_eq!(
            parse_args(&s(&[
                "set",
                "--http",
                "192.168.0.1:1080",
                "--https=192.168.0.1:1080",
                "--no-proxy",
                ".localhost,.lan",
                "--containers=true",
            ]))
            .unwrap(),
            Action::Set {
                opts: SetOpts {
                    mode: None,
                    http: Some("192.168.0.1:1080".into()),
                    https: Some("192.168.0.1:1080".into()),
                    no_proxy: Some(".localhost,.lan".into()),
                    containers: Some(true),
                },
                json: false,
            }
        );
        assert_eq!(
            parse_args(&s(&["import", "/tmp/proxy.json", "--json"])).unwrap(),
            Action::Import { path: "/tmp/proxy.json".into(), json: true }
        );
        // Bare `set` or invalid flags fail cleanly.
        assert!(parse_args(&s(&["set"])).is_err());
        assert!(parse_args(&s(&["set", "--containers", "maybe"])).is_err());
        assert!(parse_args(&s(&["set", "--mode", "manual"])).is_err());
        assert!(parse_args(&s(&["import"])).is_err());
    }

    #[test]
    fn set_merges_existing_fields_and_import_rejects_broken_json() {
        let cur = json!({
            "mode": "system",
            "http": "http://old:8080",
            "https": "",
            "no_proxy": ".local",
            "containers": false,
        });
        // Setting --http switches mode to custom while keeping no_proxy.
        let updated = apply_set(&cur, &SetOpts { http: Some("192.168.0.1:1080".into()), ..Default::default() });
        assert_eq!(updated["mode"], "custom");
        assert_eq!(updated["http"], "192.168.0.1:1080");
        assert_eq!(updated["no_proxy"], ".local");

        // Setting only --containers preserves current mode.
        let toggled = apply_set(&cur, &SetOpts { containers: Some(true), ..Default::default() });
        assert_eq!(toggled["mode"], "system");
        assert_eq!(toggled["containers"], true);

        // Import accepts valid macOS proxy.json (with or without UTF-8 BOM) and rejects typos.
        let mac_json = br#"{
            "containers": true,
            "http": "192.168.0.1:1080",
            "https": "192.168.0.1:1080",
            "mode": "custom",
            "no_proxy": ".localhost,.internal,.local,.lan"
        }"#;
        let imported = parse_import(mac_json).unwrap();
        assert_eq!(imported["mode"], "custom");
        assert_eq!(imported["http"], "192.168.0.1:1080");
        assert_eq!(imported["containers"], true);

        assert!(parse_import(br#"{"mode":"custom","http_proxy":"1.2.3.4:8080"}"#).is_err());
        assert!(parse_import(br#"{"mode":"custom","http":"socks4://127.0.0.1:1080"}"#).is_err());
    }

    #[test]
    fn human_output_redacts_passwords_and_notes_ignored_home_proxy_json() {
        let rep = json!({
            "settings": {
                "mode": "custom",
                "http": "http://alice:s3cr3t@192.168.0.1:1080",
                "https": "socks5h://bob:pw@192.168.0.1:1080",
                "no_proxy": ".localhost,.lan",
                "containers": true
            },
            "effective": {
                "http": "http://alice:s3cr3t@192.168.0.1:1080",
                "https": "socks5h://bob:pw@192.168.0.1:1080",
                "no_proxy": [".localhost", ".lan"],
                "pac": false
            },
            "path": "/var/lib/kiri-daemon/.kiri/proxy.json",
            "problems": []
        });
        let text = format_report(&rep);
        assert!(!text.contains("s3cr3t") && !text.contains("bob:pw"), "{text}");
        assert!(text.contains("http://192.168.0.1:1080"), "{text}");
        assert!(text.contains("socks5h://192.168.0.1:1080"), "{text}");
        assert!(text.contains("in /var/lib/kiri-daemon/.kiri/proxy.json"), "{text}");

        // When user created ~/.kiri/proxy.json while daemon reads /var/lib/kiri-daemon/.kiri/proxy.json,
        // print an actionable import hint; suppress it when the two paths are the same.
        let tmp = std::env::temp_dir().join(format!("kiri-proxy-cli-home-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let state = tmp.join(crate::flavor::STATE.get());
        std::fs::create_dir_all(&state).unwrap();
        let home_proxy = state.join("proxy.json");
        std::fs::write(&home_proxy, proxy::EXAMPLE_JSON).unwrap();

        let note = ignored_home_proxy_note(Some("/var/lib/kiri-daemon/.kiri/proxy.json"), Some(&tmp)).unwrap();
        assert!(note.contains("is not read by this daemon"), "{note}");
        assert!(note.contains("kiri proxy import"), "{note}");

        assert_eq!(ignored_home_proxy_note(Some(&home_proxy.display().to_string()), Some(&tmp)), None);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
