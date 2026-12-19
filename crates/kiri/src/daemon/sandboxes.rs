//! Agent sandboxes (#1186): one service over the providers in kiri-sandbox,
//! held by the daemon so the window, the REST API and MCP share it. Provider
//! keys are kept by `crate::secrets` (the Keychain on macOS), the rest of a
//! provider's settings in `sandbox-providers.json`, and the sandboxes
//! themselves in `sandboxes.json`, both in Kiri's state directory.
//!
//! - `GET /kiri/sandboxes`, `POST /kiri/sandboxes` `{provider, image?, env?, timeout_secs?}`
//! - `GET` and `DELETE /kiri/sandboxes/{id}`
//! - `POST /kiri/sandboxes/{id}/exec` `{cmd, env?, cwd?, timeout_secs?}`
//! - `GET` and `PUT /kiri/sandboxes/{id}/file?path=…`, the raw bytes
//! - `GET /kiri/sandbox-providers`, `PUT /kiri/sandbox-providers/{id}` `{field: value}`

use std::collections::BTreeMap;
use std::io;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kiri_sandbox::{CreateRequest, ExecRequest, Keys, SandboxId, Service, State, catalog};
use serde_json::{Map, Value, json};

use super::api::{Next, reply};
use super::engine::Error;
use super::http::{self, Request};

/// The secrets group provider keys are kept under.
const SECRETS: &str = "sandbox providers";

static SERVICE: Mutex<Option<Arc<Service>>> = Mutex::new(None);

fn state_dir() -> io::Result<PathBuf> {
    let home = std::env::var_os("HOME").ok_or_else(|| io::Error::other("HOME is not set"))?;
    Ok(PathBuf::from(home).join(crate::flavor::STATE.get()))
}

fn settings_path() -> io::Result<PathBuf> {
    Ok(state_dir()?.join("sandbox-providers.json"))
}

/// Each provider's plain settings, by provider.
fn settings() -> BTreeMap<String, BTreeMap<String, String>> {
    settings_path()
        .ok()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

fn save_settings(all: &BTreeMap<String, BTreeMap<String, String>>) -> io::Result<()> {
    let path = settings_path()?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec(all).map_err(io::Error::other)?)?;
    std::fs::rename(tmp, path)
}

/// The service, built on first use and again after a provider's settings change.
fn service() -> io::Result<Arc<Service>> {
    let mut slot = SERVICE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(s) = slot.as_ref() {
        return Ok(s.clone());
    }
    let all = settings();
    // A key set in the environment (KIRI_SANDBOX_E2B_KEY) is kept over a missing stored one.
    let mut keys = Keys::from_env();
    let socket = crate::client::socket().ok();
    let mut built = Vec::new();
    for (id, _) in catalog::PROVIDERS {
        if let Some(k) = crate::secrets::get(SECRETS, id) {
            keys.set(id, kiri_sandbox::Credential::new(k));
        }
        if let Some(p) = catalog::build(
            id,
            all.get(*id).unwrap_or(&BTreeMap::new()),
            socket.as_ref(),
        ) {
            built.push(p);
        }
    }
    let mut s = Service::new(keys);
    for p in built {
        s = s.with_boxed(p);
    }
    let s = Arc::new(s.with_store(state_dir()?.join("sandboxes.json")));
    *slot = Some(s.clone());
    Ok(s)
}

fn rebuild() {
    *SERVICE.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Whether the request is one of ours.
pub(super) fn owns(path: &str) -> bool {
    path == "/kiri/sandboxes"
        || path.starts_with("/kiri/sandboxes/")
        || path == "/kiri/sandbox-providers"
        || path.starts_with("/kiri/sandbox-providers/")
}

pub(super) fn route(req: &Request, w: &mut UnixStream) -> io::Result<Next> {
    let s = match service() {
        Ok(s) => s,
        Err(e) => return reply(w, Err(Error::Io(e)), 200),
    };
    let m = req.method.as_str();
    if let Some(rest) = req.path.strip_prefix("/kiri/sandbox-providers") {
        return match (m, rest.strip_prefix('/')) {
            ("GET", None) => reply(w, Ok(providers(&s)), 200),
            ("PUT", Some(id)) => reply(w, set_provider(id, &req.body), 200),
            _ => reply(w, Err(Error::NotFound("no such route".into())), 200),
        };
    }
    let rest = req.path.strip_prefix("/kiri/sandboxes").unwrap_or_default();
    let mut parts = rest.trim_start_matches('/').splitn(2, '/');
    let (id, action) = (parts.next().filter(|i| !i.is_empty()), parts.next());
    let Some(id) = id else {
        return match m {
            "GET" => reply(w, Ok(json!({ "sandboxes": list(&s) })), 200),
            "POST" => reply(w, create(&s, &req.body), 201),
            _ => reply(w, Err(Error::NotFound("no such route".into())), 200),
        };
    };
    let Some(id) = SandboxId::parse(id) else {
        return reply(
            w,
            Err(Error::NotFound(format!("no such sandbox: {id}"))),
            200,
        );
    };
    match (m, action) {
        ("GET", None) => reply(w, describe(&s, &id), 200),
        ("DELETE", None) => reply(w, s.destroy(&id).map(|()| Value::Null).map_err(err), 204),
        ("POST", Some("exec")) => reply(w, exec(&s, &id, &req.body), 200),
        ("GET", Some("file")) => {
            let Some(path) = req.query("path") else {
                return reply(w, Err(Error::BadRequest("path is required".into())), 200);
            };
            match s.read_file(&id, path) {
                Ok(data) => {
                    http::respond_with(w, 200, "application/octet-stream", "", &data)?;
                    Ok(Next::KeepAlive)
                }
                Err(e) => reply(w, Err(err(e)), 200),
            }
        }
        ("PUT", Some("file")) => {
            let Some(path) = req.query("path") else {
                return reply(w, Err(Error::BadRequest("path is required".into())), 200);
            };
            reply(
                w,
                s.write_file(&id, path, &req.body)
                    .map(|()| Value::Null)
                    .map_err(err),
                204,
            )
        }
        _ => reply(w, Err(Error::NotFound("no such route".into())), 200),
    }
}

fn list(s: &Service) -> Vec<Value> {
    s.list().into_iter().map(|l| json!({ "id": l.id.as_str(), "provider": l.provider, "image": l.image, "created": l.created })).collect()
}

fn describe(s: &Service, id: &SandboxId) -> Result<Value, Error> {
    let l = s
        .list()
        .into_iter()
        .find(|l| &l.id == id)
        .ok_or_else(|| Error::NotFound(format!("no such sandbox: {id}")))?;
    let state = s.status(id).map_err(err)?;
    Ok(
        json!({ "id": id.as_str(), "provider": l.provider, "image": l.image, "created": l.created, "state": state_name(state) }),
    )
}

fn create(s: &Service, body: &[u8]) -> Result<Value, Error> {
    let v: Value = serde_json::from_slice(body).map_err(|e| Error::BadRequest(e.to_string()))?;
    let provider = v["provider"]
        .as_str()
        .ok_or_else(|| Error::BadRequest("provider is required".into()))?;
    let req = CreateRequest {
        image: v["image"]
            .as_str()
            .filter(|i| !i.is_empty())
            .map(str::to_owned),
        env: strings(&v["env"]),
        timeout: v["timeout_secs"].as_u64().map(Duration::from_secs),
        ..CreateRequest::default()
    };
    let id = s.create(provider, &req).map_err(err)?;
    describe(s, &id)
}

fn exec(s: &Service, id: &SandboxId, body: &[u8]) -> Result<Value, Error> {
    let v: Value = serde_json::from_slice(body).map_err(|e| Error::BadRequest(e.to_string()))?;
    let cmd: Vec<String> = v["cmd"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|c| c.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    if cmd.is_empty() {
        return Err(Error::BadRequest("cmd is required".into()));
    }
    let mut req = ExecRequest::new(cmd);
    req.env = strings(&v["env"]);
    req.cwd = v["cwd"].as_str().map(str::to_owned);
    req.timeout = v["timeout_secs"].as_u64().map(Duration::from_secs);
    let r = s.exec(id, &req).map_err(err)?;
    Ok(
        json!({ "exit_code": r.exit_code, "stdout": String::from_utf8_lossy(&r.stdout), "stderr": String::from_utf8_lossy(&r.stderr) }),
    )
}

/// Every provider, its fields (secrets as set or not, never their values) and whether it's ready to use.
fn providers(s: &Service) -> Value {
    let all = settings();
    let ready: Vec<&str> = s.providers().map(|(id, _)| id).collect();
    let list: Vec<Value> = catalog::PROVIDERS
        .iter()
        .map(|(id, name)| {
            let mine = all.get(*id);
            let fields: Vec<Value> = catalog::fields(id)
                .iter()
                .map(|f| {
                    if f.secret {
                        json!({ "name": f.name, "label": f.label, "secret": true, "set": s.has_key(id) })
                    } else {
                        let value = mine.and_then(|m| m.get(f.name)).cloned().unwrap_or_default();
                        json!({ "name": f.name, "label": f.label, "secret": false, "set": !value.is_empty(), "value": value })
                    }
                })
                .collect();
            let needs_key = catalog::fields(id).iter().any(|f| f.secret);
            let caps: Vec<&str> = s.providers().find(|(p, _)| p == id).map(|(_, c)| c.iter().map(|c| c.name()).collect()).unwrap_or_default();
            json!({
                "id": id,
                "name": name,
                "ready": ready.contains(id) && (!needs_key || s.has_key(id)),
                "fields": fields,
                "capabilities": caps,
            })
        })
        .collect();
    json!({ "providers": list })
}

/// Saves the fields sent for `id`: its key in the secret store, the rest in settings; an empty value clears one.
fn set_provider(id: &str, body: &[u8]) -> Result<Value, Error> {
    let fields = catalog::fields(id);
    if !catalog::PROVIDERS.iter().any(|(p, _)| *p == id) {
        return Err(Error::NotFound(format!("no such provider: {id}")));
    }
    let v: Map<String, Value> =
        serde_json::from_slice(body).map_err(|e| Error::BadRequest(e.to_string()))?;
    let mut all = settings();
    for (name, value) in &v {
        let f = fields
            .iter()
            .find(|f| f.name == name)
            .ok_or_else(|| Error::BadRequest(format!("{id} has no field {name}")))?;
        let value = value
            .as_str()
            .ok_or_else(|| Error::BadRequest(format!("{name} must be a string")))?
            .trim();
        if f.secret {
            crate::secrets::set(SECRETS, id, value).map_err(Error::Io)?;
        } else if value.is_empty() {
            all.entry(id.to_owned()).or_default().remove(f.name);
        } else {
            all.entry(id.to_owned())
                .or_default()
                .insert(f.name.to_owned(), value.to_owned());
        }
    }
    all.retain(|_, m| !m.is_empty());
    save_settings(&all).map_err(Error::Io)?;
    rebuild();
    let s = service().map_err(Error::Io)?;
    let mut doc = providers(&s);
    let one = doc["providers"]
        .as_array_mut()
        .and_then(|a| a.iter_mut().find(|p| p["id"] == id))
        .map(Value::take);
    Ok(one.unwrap_or(Value::Null))
}

fn strings(v: &Value) -> BTreeMap<String, String> {
    v.as_object()
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}

fn state_name(s: State) -> &'static str {
    match s {
        State::Starting => "starting",
        State::Running => "running",
        State::Paused => "paused",
        State::Stopped => "stopped",
        State::Gone => "gone",
    }
}

fn err(e: kiri_sandbox::Error) -> Error {
    use kiri_sandbox::Error as E;
    match e {
        E::NotFound => Error::NotFound("not found".into()),
        E::Unsupported(c) => {
            Error::BadRequest(format!("the provider doesn't support {}", c.name()))
        }
        E::AuthFailed => {
            Error::BadRequest("the provider refused its key; check it in Settings".into())
        }
        E::Refused(why) => Error::Forbidden(why),
        e => Error::Io(io::Error::other(e.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owns_only_its_paths() {
        assert!(owns("/kiri/sandboxes"));
        assert!(owns("/kiri/sandboxes/sbx_0000000000000000/exec"));
        assert!(owns("/kiri/sandbox-providers/e2b"));
        assert!(!owns("/kiri/sandboxesx"));
        assert!(!owns("/kiri/storage"));
    }

    #[test]
    fn provider_errors_map_to_http_ones() {
        assert!(matches!(
            err(kiri_sandbox::Error::NotFound),
            Error::NotFound(_)
        ));
        assert!(matches!(
            err(kiri_sandbox::Error::AuthFailed),
            Error::BadRequest(_)
        ));
        assert!(matches!(err(kiri_sandbox::Error::Timeout), Error::Io(_)));
    }
}
