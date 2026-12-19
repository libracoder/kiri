//! E2B: Firecracker microVMs. Lifecycle goes to the control plane; commands
//! and files go to envd, the agent inside each sandbox, on port 49983.

use std::collections::HashMap;
use std::sync::Mutex;

use serde_json::{Value, json};

use super::{bad, check, enc, http};
use crate::{
    Capabilities, Capability, CreateRequest, Credential, Error, ExecRequest, ExecResult, Provider,
    ProviderSandbox, Result, State,
};

const API: &str = "https://api.e2b.app";
const DOMAIN: &str = "e2b.app";
const TEMPLATE: &str = "base";
const ENVD_PORT: u16 = 49983;
const TTL_SECS: u64 = 30 * 60;
/// `Authorization: Basic base64("user:")`, envd's default user.
const USER_AUTH: &str = "Basic dXNlcjo=";

/// How to reach one sandbox's envd.
#[derive(Debug, Clone)]
struct Envd {
    token: Option<String>,
    domain: String,
}

#[derive(Debug)]
pub struct E2b {
    api: String,
    envd: Mutex<HashMap<String, Envd>>,
}

impl Default for E2b {
    fn default() -> Self {
        Self::new(API)
    }
}

impl E2b {
    pub fn new(api: impl Into<String>) -> Self {
        Self {
            api: api.into().trim_end_matches('/').to_owned(),
            envd: Mutex::default(),
        }
    }

    fn api(
        &self,
        cred: &Credential,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value> {
        http::json(
            method,
            &format!("{}{path}", self.api),
            &[("X-API-Key", cred.secret())],
            body,
        )
    }

    fn remember(&self, v: &Value) -> Result<String> {
        let id = v["sandboxID"]
            .as_str()
            .ok_or_else(|| bad("E2B answered no sandboxID"))?
            .to_owned();
        let envd = Envd {
            token: v["envdAccessToken"].as_str().map(str::to_owned),
            domain: v["domain"].as_str().unwrap_or(DOMAIN).to_owned(),
        };
        self.envd
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id.clone(), envd);
        Ok(id)
    }

    fn envd(&self, cred: &Credential, id: &str) -> Result<(String, Option<String>)> {
        let known = self
            .envd
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned();
        let envd = match known {
            Some(e) => e,
            None => {
                self.remember(&self.api(cred, "GET", &format!("/sandboxes/{id}"), None)?)?;
                self.envd
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(id)
                    .cloned()
                    .ok_or(Error::NotFound)?
            }
        };
        Ok((
            format!("https://{ENVD_PORT}-{id}.{}", envd.domain),
            envd.token,
        ))
    }

    fn envd_send(
        &self,
        cred: &Credential,
        id: &str,
        method: &str,
        path: &str,
        extra: &[(&str, &str)],
        body: Option<(&str, Vec<u8>)>,
    ) -> Result<(u16, Vec<u8>)> {
        let (base, token) = self.envd(cred, id)?;
        let mut headers = vec![("Authorization", USER_AUTH)];
        if let Some(t) = token.as_deref() {
            headers.push(("X-Access-Token", t));
        }
        headers.extend_from_slice(extra);
        http::send(method, &format!("{base}{path}"), &headers, body)
    }
}

impl Provider for E2b {
    fn id(&self) -> &'static str {
        "e2b"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::of(&[Capability::PauseResume])
    }

    fn create(&self, cred: &Credential, req: &CreateRequest) -> Result<ProviderSandbox> {
        let mut metadata = req.labels.clone();
        metadata.insert("dev.kiri.sandbox".into(), "1".into());
        let body = json!({
            "templateID": req.image.as_deref().unwrap_or(TEMPLATE),
            "timeout": req.timeout.map_or(TTL_SECS, |t| t.as_secs().max(1)),
            "metadata": metadata,
            "envVars": req.env,
        });
        let v = self.api(cred, "POST", "/v2/sandboxes", Some(&body))?;
        Ok(ProviderSandbox {
            id: self.remember(&v)?,
        })
    }

    fn exec(
        &self,
        cred: &Credential,
        sb: &ProviderSandbox,
        req: &ExecRequest,
    ) -> Result<ExecResult> {
        let (cmd, args) = req.cmd.split_first().ok_or_else(|| bad("empty command"))?;
        let mut process = json!({ "cmd": cmd, "args": args, "envs": req.env });
        if let Some(cwd) = &req.cwd {
            process["cwd"] = json!(cwd);
        }
        let deadline = req.timeout.map(|t| t.as_millis().to_string());
        let mut headers = vec![
            ("Connect-Protocol-Version", "1"),
            ("Keepalive-Ping-Interval", "50"),
        ];
        if let Some(ms) = deadline.as_deref() {
            headers.push(("Connect-Timeout-Ms", ms));
        }
        let body = envelope(&json!({ "process": process, "stdin": false }));
        let (status, out) = self.envd_send(
            cred,
            &sb.id,
            "POST",
            "/process.Process/Start",
            &headers,
            Some(("application/connect+json", body)),
        )?;
        check(status, &out)?;
        read_events(&out)
    }

    fn read_file(&self, cred: &Credential, sb: &ProviderSandbox, path: &str) -> Result<Vec<u8>> {
        let (status, out) = self.envd_send(
            cred,
            &sb.id,
            "GET",
            &format!("/files?path={}", enc(path)),
            &[],
            None,
        )?;
        check(status, &out)?;
        Ok(out)
    }

    fn write_file(
        &self,
        cred: &Credential,
        sb: &ProviderSandbox,
        path: &str,
        data: &[u8],
    ) -> Result<()> {
        let (status, out) = self.envd_send(
            cred,
            &sb.id,
            "POST",
            &format!("/files?path={}", enc(path)),
            &[],
            Some(("application/octet-stream", data.to_vec())),
        )?;
        check(status, &out)
    }

    fn status(&self, cred: &Credential, sb: &ProviderSandbox) -> Result<State> {
        let v = match self.api(cred, "GET", &format!("/sandboxes/{}", sb.id), None) {
            Err(Error::NotFound) => return Ok(State::Gone),
            r => r?,
        };
        Ok(match v["state"].as_str().unwrap_or("") {
            "running" => State::Running,
            "paused" => State::Paused,
            _ => State::Starting,
        })
    }

    fn destroy(&self, cred: &Credential, sb: &ProviderSandbox) -> Result<()> {
        self.api(cred, "DELETE", &format!("/sandboxes/{}", sb.id), None)?;
        self.envd
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&sb.id);
        Ok(())
    }

    fn pause(&self, cred: &Credential, sb: &ProviderSandbox) -> Result<()> {
        self.api(cred, "POST", &format!("/sandboxes/{}/pause", sb.id), None)
            .map(drop)
    }

    fn resume(&self, cred: &Credential, sb: &ProviderSandbox) -> Result<()> {
        let v = self.api(
            cred,
            "POST",
            &format!("/v2/sandboxes/{}/connect", sb.id),
            Some(&json!({ "timeout": TTL_SECS })),
        )?;
        self.remember(&v).map(drop)
    }
}

/// One Connect streaming message: a flags byte, a big-endian length, the JSON.
fn envelope(v: &Value) -> Vec<u8> {
    let data = v.to_string().into_bytes();
    let mut out = Vec::with_capacity(5 + data.len());
    out.push(0);
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend(data);
    out
}

/// Folds a `process.Process/Start` stream into one result.
fn read_events(mut b: &[u8]) -> Result<ExecResult> {
    let (mut stdout, mut stderr, mut exit) = (Vec::new(), Vec::new(), None);
    while b.len() >= 5 {
        let size = u32::from_be_bytes([b[1], b[2], b[3], b[4]]) as usize;
        let end = (5 + size).min(b.len());
        let v: Value = serde_json::from_slice(&b[5..end]).map_err(|e| bad(&e.to_string()))?;
        if b[0] & 2 != 0 {
            if let Some(e) = v.get("error") {
                return Err(connect_error(e));
            }
        } else if let Some(data) = v["event"].get("data") {
            for (key, out) in [("stdout", &mut stdout), ("stderr", &mut stderr)] {
                if let Some(text) = data[key].as_str() {
                    out.extend(
                        kiri_image::b64::decode(text).ok_or_else(|| bad("envd sent bad base64"))?,
                    );
                }
            }
        } else if let Some(end) = v["event"].get("end") {
            // envd also fills `error` for a plain non-zero exit; it only matters when the process never exited.
            if let Some(e) = end["error"]
                .as_str()
                .filter(|e| !e.is_empty() && end["exited"] != true)
            {
                return Err(bad(e));
            }
            exit = Some(end["exitCode"].as_i64().unwrap_or(0));
        }
        b = &b[end..];
    }
    let exit_code = exit.ok_or_else(|| bad("envd closed the stream before the process ended"))?;
    Ok(ExecResult {
        exit_code,
        stdout,
        stderr,
    })
}

fn connect_error(e: &Value) -> Error {
    let message = e["message"].as_str().unwrap_or("").to_owned();
    match e["code"].as_str().unwrap_or("") {
        "deadline_exceeded" => Error::Timeout,
        "not_found" => Error::NotFound,
        "unauthenticated" | "permission_denied" => Error::AuthFailed,
        "resource_exhausted" => Error::RateLimited { retry_after: None },
        code => Error::Provider {
            status: 0,
            message: format!("{code}: {message}"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(flags: u8, v: Value) -> Vec<u8> {
        let mut f = envelope(&v);
        f[0] = flags;
        f
    }

    #[test]
    fn a_process_stream_folds_into_one_result() {
        let mut raw = frame(0, json!({ "event": { "start": { "pid": 7 } } }));
        raw.extend(frame(
            0,
            json!({ "event": { "data": { "stdout": kiri_image::b64::encode(b"hi\n") } } }),
        ));
        raw.extend(frame(
            0,
            json!({ "event": { "data": { "stderr": kiri_image::b64::encode(b"oops\n") } } }),
        ));
        raw.extend(frame(0, json!({ "event": { "end": { "exitCode": 3, "exited": true, "status": "exit status 3" } } })));
        raw.extend(frame(2, json!({})));
        assert_eq!(
            read_events(&raw).unwrap(),
            ExecResult {
                exit_code: 3,
                stdout: b"hi\n".to_vec(),
                stderr: b"oops\n".to_vec()
            }
        );
    }

    #[test]
    fn a_zero_exit_code_is_left_out_of_the_json() {
        let raw = frame(
            0,
            json!({ "event": { "end": { "exited": true, "status": "exit status 0" } } }),
        );
        assert_eq!(read_events(&raw).unwrap().exit_code, 0);
    }

    #[test]
    fn a_non_zero_exit_is_a_result_not_an_error() {
        let raw = frame(
            0,
            json!({ "event": { "end": { "exitCode": 3, "exited": true, "error": "exit status 3" } } }),
        );
        assert_eq!(read_events(&raw).unwrap().exit_code, 3);
        let raw = frame(
            0,
            json!({ "event": { "end": { "exited": false, "error": "signal: killed" } } }),
        );
        assert!(read_events(&raw).is_err());
    }

    #[test]
    fn stream_errors_map_to_the_shared_set() {
        let raw = frame(
            2,
            json!({ "error": { "code": "deadline_exceeded", "message": "too slow" } }),
        );
        assert_eq!(read_events(&raw), Err(Error::Timeout));
        assert!(read_events(&[]).is_err());
    }
}
