//! Providers reached through a small bridge deployed to the user's own
//! account (`bridges/`), for those with no REST API: Modal speaks gRPC, and
//! Cloudflare's Sandbox SDK runs only inside a Worker. Every bridge speaks
//! the same HTTP:
//!
//! - `POST /sandboxes` `{image?, env, timeout_secs?}` → `{id}`
//! - `GET /sandboxes/{id}` → `{state}`: `starting`, `running`, `stopped` or `gone`
//! - `DELETE /sandboxes/{id}`
//! - `POST /sandboxes/{id}/exec` `{cmd, env, cwd?, timeout_secs?}` → `{exit_code, stdout, stderr}`, output in base64
//! - `GET` and `PUT /sandboxes/{id}/file?path=…`, the file's raw bytes
//!
//! The credential is the bridge's own bearer token, not the provider's key.

use serde_json::{Value, json};

use super::{bad, check, enc, http};
use crate::{
    Capabilities, CreateRequest, Credential, Error, ExecRequest, ExecResult, Provider,
    ProviderSandbox, Result, State,
};

#[derive(Debug, Clone)]
pub struct Bridge {
    id: &'static str,
    url: String,
}

impl Bridge {
    pub fn new(id: &'static str, url: impl Into<String>) -> Self {
        Self {
            id,
            url: url.into().trim_end_matches('/').to_owned(),
        }
    }

    /// The bridge in `bridges/modal`.
    pub fn modal(url: impl Into<String>) -> Self {
        Self::new("modal", url)
    }

    /// The bridge in `bridges/cloudflare`.
    pub fn cloudflare(url: impl Into<String>) -> Self {
        Self::new("cloudflare", url)
    }

    fn send(
        &self,
        cred: &Credential,
        method: &str,
        path: &str,
        body: Option<(&str, Vec<u8>)>,
    ) -> Result<Vec<u8>> {
        let auth = format!("Bearer {}", cred.secret());
        let (status, out) = http::send(
            method,
            &format!("{}{path}", self.url),
            &[("Authorization", &auth)],
            body,
        )?;
        check(status, &out)?;
        Ok(out)
    }

    fn json(
        &self,
        cred: &Credential,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value> {
        let out = self.send(
            cred,
            method,
            path,
            body.map(|b| ("application/json", b.to_string().into_bytes())),
        )?;
        if out.is_empty() {
            Ok(Value::Null)
        } else {
            serde_json::from_slice(&out).map_err(|e| bad(&e.to_string()))
        }
    }
}

impl Provider for Bridge {
    fn id(&self) -> &'static str {
        self.id
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }

    fn create(&self, cred: &Credential, req: &CreateRequest) -> Result<ProviderSandbox> {
        let body = json!({ "image": req.image, "env": req.env, "timeout_secs": req.timeout.map(|t| t.as_secs()) });
        let v = self.json(cred, "POST", "/sandboxes", Some(&body))?;
        let id = v["id"]
            .as_str()
            .ok_or_else(|| bad("the bridge answered no id"))?;
        Ok(ProviderSandbox { id: id.to_owned() })
    }

    fn exec(
        &self,
        cred: &Credential,
        sb: &ProviderSandbox,
        req: &ExecRequest,
    ) -> Result<ExecResult> {
        let body = json!({ "cmd": req.cmd, "env": req.env, "cwd": req.cwd, "timeout_secs": req.timeout.map(|t| t.as_secs().max(1)) });
        let v = self.json(
            cred,
            "POST",
            &format!("/sandboxes/{}/exec", enc(&sb.id)),
            Some(&body),
        )?;
        let b64 = |k: &str| {
            kiri_image::b64::decode(v[k].as_str().unwrap_or(""))
                .ok_or_else(|| bad(&format!("the bridge sent bad base64 in {k}")))
        };
        Ok(ExecResult {
            exit_code: v["exit_code"]
                .as_i64()
                .ok_or_else(|| bad("the bridge answered no exit_code"))?,
            stdout: b64("stdout")?,
            stderr: b64("stderr")?,
        })
    }

    fn read_file(&self, cred: &Credential, sb: &ProviderSandbox, path: &str) -> Result<Vec<u8>> {
        self.send(
            cred,
            "GET",
            &format!("/sandboxes/{}/file?path={}", enc(&sb.id), enc(path)),
            None,
        )
    }

    fn write_file(
        &self,
        cred: &Credential,
        sb: &ProviderSandbox,
        path: &str,
        data: &[u8],
    ) -> Result<()> {
        self.send(
            cred,
            "PUT",
            &format!("/sandboxes/{}/file?path={}", enc(&sb.id), enc(path)),
            Some(("application/octet-stream", data.to_vec())),
        )
        .map(drop)
    }

    fn status(&self, cred: &Credential, sb: &ProviderSandbox) -> Result<State> {
        let v = match self.json(cred, "GET", &format!("/sandboxes/{}", enc(&sb.id)), None) {
            Err(Error::NotFound) => return Ok(State::Gone),
            r => r?,
        };
        Ok(state(v["state"].as_str().unwrap_or("")))
    }

    fn destroy(&self, cred: &Credential, sb: &ProviderSandbox) -> Result<()> {
        self.send(cred, "DELETE", &format!("/sandboxes/{}", enc(&sb.id)), None)
            .map(drop)
    }
}

fn state(s: &str) -> State {
    match s {
        "running" => State::Running,
        "starting" => State::Starting,
        "gone" => State::Gone,
        _ => State::Stopped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_map_to_the_shared_set() {
        assert_eq!(state("running"), State::Running);
        assert_eq!(state("gone"), State::Gone);
        assert_eq!(state("stopped"), State::Stopped);
    }
}
