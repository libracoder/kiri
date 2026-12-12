//! The window's Sandboxes view (#1186): the daemon's /kiri/sandboxes and
//! /kiri/sandbox-providers, asked on a thread of their own and answered as
//! events. A provider's key goes to the daemon and is never sent back to the page.

use serde_json::{Value, json};

use super::{emit, notice, reveal, trf};
use crate::client;

/// Answers one of the page's sandbox commands, off the window's thread.
pub fn handle(cmd: &str, value: &Value) {
    let (cmd, v) = (cmd.to_owned(), value.clone());
    std::thread::spawn(move || {
        let id = v["id"].as_str().unwrap_or_default().to_owned();
        let path = v["path"].as_str().unwrap_or_default().to_owned();
        match cmd.as_str() {
            "sandboxes" => refresh(),
            "sandboxcreate" => {
                let body = json!({ "provider": v["provider"], "image": v["image"] });
                let ev = match call("POST", "/kiri/sandboxes", Some(&body)) {
                    Ok(s) => json!({ "type": "sandboxop", "op": "create", "id": s["id"] }),
                    Err(e) => json!({ "type": "sandboxop", "op": "create", "error": e }),
                };
                emit(ev.to_string());
                refresh();
            }
            "sandboxdestroy" => {
                let r = call("DELETE", &format!("/kiri/sandboxes/{}", seg(&id)), None);
                emit(
                    json!({ "type": "sandboxop", "op": "destroy", "id": id, "error": r.err() })
                        .to_string(),
                );
                refresh();
            }
            "sandboxexec" => {
                let line = v["cmd"].as_str().unwrap_or_default();
                let ev = match exec(&id, line) {
                    Ok(r) => {
                        json!({ "type": "sandboxexec", "id": id, "cmd": line, "code": r["exit_code"], "stdout": r["stdout"], "stderr": r["stderr"] })
                    }
                    Err(e) => {
                        json!({ "type": "sandboxexec", "id": id, "cmd": line, "code": -1, "stdout": "", "stderr": e })
                    }
                };
                let failed = ev["code"] == -1;
                emit(ev.to_string());
                // A command the provider refused may mean the sandbox ended (a hosted one's time ran out).
                if failed {
                    state(&id);
                }
            }
            "sandboxstate" => state(&id),
            "sandboxfiles" => {
                let ev = match list(&id, &path) {
                    Ok(entries) => {
                        json!({ "type": "sandboxfiles", "id": id, "path": path, "entries": entries })
                    }
                    Err(e) => json!({ "type": "sandboxfiles", "id": id, "path": path, "error": e }),
                };
                emit(ev.to_string());
            }
            "sandboxpreview" => {
                let ev = match file(&id, &path) {
                    Ok(b) if b.len() as u64 > super::detail::PREVIEW_MAX => {
                        json!({ "type": "sandboxpreview", "id": id, "path": path, "binary": true })
                    }
                    Ok(b) => match String::from_utf8(b).ok().filter(|t| !t.contains('\0')) {
                        Some(text) => {
                            json!({ "type": "sandboxpreview", "id": id, "path": path, "text": text })
                        }
                        None => {
                            json!({ "type": "sandboxpreview", "id": id, "path": path, "binary": true })
                        }
                    },
                    Err(e) => {
                        json!({ "type": "sandboxpreview", "id": id, "path": path, "error": e })
                    }
                };
                emit(ev.to_string());
            }
            "sandboxsave" => match save(&id, &path) {
                Ok(to) => {
                    emit(notice(
                        "ok",
                        &trf(
                            "Saved to Downloads as {file}",
                            &[(
                                "file",
                                &to.file_name().unwrap_or_default().to_string_lossy(),
                            )],
                        ),
                    ));
                    reveal(&to);
                }
                Err(e) => emit(notice(
                    "error",
                    &trf("Could not save the file: {error}", &[("error", &e)]),
                )),
            },
            "sandboxprovider" => {
                let r = call(
                    "PUT",
                    &format!("/kiri/sandbox-providers/{}", seg(&id)),
                    Some(&v["fields"]),
                );
                emit(
                    json!({ "type": "sandboxop", "op": "provider", "id": id, "error": r.err() })
                        .to_string(),
                );
                refresh();
            }
            _ => {}
        }
    });
}

/// A sandbox's state as its provider has it; one it no longer knows is gone.
fn state(id: &str) {
    let Ok(r) = client::request("GET", &format!("/kiri/sandboxes/{}", seg(id)), None) else {
        return;
    };
    let state = match r.status {
        200..=299 => r.json()["state"].as_str().unwrap_or("").to_owned(),
        404 | 410 => "gone".to_owned(),
        _ => return,
    };
    emit(json!({ "type": "sandboxstate", "id": id, "state": state }).to_string());
}

/// The sandboxes and the providers, in one event.
fn refresh() {
    let ev = match (
        call("GET", "/kiri/sandboxes", None),
        call("GET", "/kiri/sandbox-providers", None),
    ) {
        (Ok(s), Ok(p)) => {
            json!({ "type": "sandboxes", "sandboxes": s["sandboxes"], "providers": p["providers"] })
        }
        (Err(e), _) | (_, Err(e)) => json!({ "type": "sandboxes", "error": e }),
    };
    emit(ev.to_string());
}

fn exec(id: &str, line: &str) -> Result<Value, String> {
    call(
        "POST",
        &format!("/kiri/sandboxes/{}/exec", seg(id)),
        Some(&json!({ "cmd": ["sh", "-c", line] })),
    )
}

/// A folder's entries, folders first: one line each from the sandbox's own shell.
fn list(id: &str, path: &str) -> Result<Vec<Value>, String> {
    let script = format!(
        "cd -- {} || exit 1\nfor f in * .[!.]* ..?*; do [ -e \"$f\" ] || [ -L \"$f\" ] || continue; if [ -d \"$f\" ]; then d=1; else d=0; fi; s=$(stat -c '%s %Y' -- \"$f\" 2>/dev/null || echo '0 0'); printf '%s %s %s\\n' \"$d\" \"$s\" \"$f\"; done",
        quote(path)
    );
    let r = exec(id, &script)?;
    if r["exit_code"].as_i64() != Some(0) {
        let err = r["stderr"].as_str().unwrap_or_default().trim();
        return Err(err
            .rsplit(": ")
            .next()
            .filter(|e| !e.is_empty())
            .unwrap_or("can't open this folder")
            .to_owned());
    }
    Ok(parse(r["stdout"].as_str().unwrap_or_default()))
}

fn parse(out: &str) -> Vec<Value> {
    let mut entries: Vec<(bool, String, u64, u64)> = out
        .lines()
        .filter_map(|l| {
            let mut p = l.splitn(4, ' ');
            let (d, size, mtime, name) = (p.next()?, p.next()?, p.next()?, p.next()?);
            Some((
                d == "1",
                name.to_owned(),
                size.parse().unwrap_or(0),
                mtime.parse().unwrap_or(0),
            ))
        })
        .collect();
    entries.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
    });
    entries.into_iter().map(|(dir, name, size, mtime)| json!({ "name": name, "dir": dir, "size": size, "mtime": mtime })).collect()
}

fn file(id: &str, path: &str) -> Result<Vec<u8>, String> {
    let r = client::request(
        "GET",
        &format!("/kiri/sandboxes/{}/file?path={}", seg(id), query(path)),
        None,
    )
    .map_err(|e| e.to_string())?;
    if (200..300).contains(&r.status) {
        Ok(r.body)
    } else {
        Err(message(&r.json(), r.status))
    }
}

/// Copies a sandbox's file into ~/Downloads, keeping any file already there.
fn save(id: &str, path: &str) -> Result<std::path::PathBuf, String> {
    let name = path
        .rsplit('/')
        .next()
        .filter(|n| !n.is_empty())
        .ok_or("not a file")?;
    let bytes = file(id, path)?;
    let to = super::detail::free_download(std::ffi::OsStr::new(name)).map_err(|e| e.to_string())?;
    std::fs::write(&to, bytes).map_err(|e| e.to_string())?;
    Ok(to)
}

/// One daemon request: its JSON answer, or the daemon's own message.
fn call(method: &str, path: &str, body: Option<&Value>) -> Result<Value, String> {
    let r = client::request(method, path, body).map_err(|e| e.to_string())?;
    let v = r.json();
    if (200..300).contains(&r.status) {
        Ok(v)
    } else {
        Err(message(&v, r.status))
    }
}

fn message(v: &Value, status: u16) -> String {
    v["message"]
        .as_str()
        .map_or_else(|| format!("the engine answered {status}"), str::to_owned)
}

/// A sandbox or provider ID as one path segment.
fn seg(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect()
}

fn query(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_./~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// One shell word, whatever it holds.
fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_stay_one_path_segment() {
        assert_eq!(seg("sbx_0123abcd"), "sbx_0123abcd");
        assert_eq!(seg("../kiri/stop"), "kiristop");
        assert_eq!(query("/tmp/a b&c.txt"), "/tmp/a%20b%26c.txt");
    }

    #[test]
    fn a_listing_puts_folders_first_and_keeps_spaces_in_names() {
        let v = parse(
            "0 12 1700000000 b.txt\n1 4096 1700000001 src\n0 3 1700000002 my notes.md\nnonsense\n",
        );
        let names: Vec<_> = v.iter().map(|e| e["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["src", "b.txt", "my notes.md"]);
        assert_eq!(v[0]["dir"], true);
        assert_eq!(v[1]["size"], 12);
    }

    #[test]
    fn a_path_is_one_shell_word() {
        assert_eq!(quote("/it's here"), "'/it'\\''s here'");
    }
}
