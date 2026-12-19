//! Daytona: lifecycle on the REST API, commands and files on each sandbox's
//! toolbox behind the proxy URL the sandbox carries.

use std::collections::HashMap;
use std::sync::Mutex;

use serde_json::{Value, json};

use super::{bad, check, enc, http, nonce};
use crate::{
    Capabilities, CreateRequest, Credential, Error, ExecRequest, ExecResult, Provider,
    ProviderSandbox, Result, State,
};

const API: &str = "https://app.daytona.io/api";
/// Minutes of inactivity before Daytona stops a sandbox, so a crashed run doesn't leave one running.
const AUTO_STOP_MINUTES: u64 = 15;

#[derive(Debug)]
pub struct Daytona {
    api: String,
    toolbox: Mutex<HashMap<String, String>>,
}

impl Default for Daytona {
    fn default() -> Self {
        Self::new(API)
    }
}

impl Daytona {
    pub fn new(api: impl Into<String>) -> Self {
        Self {
            api: api.into().trim_end_matches('/').to_owned(),
            toolbox: Mutex::default(),
        }
    }

    fn api(
        &self,
        cred: &Credential,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value> {
        let auth = format!("Bearer {}", cred.secret());
        http::json(
            method,
            &format!("{}{path}", self.api),
            &[("Authorization", &auth)],
            body,
        )
    }

    fn remember(&self, v: &Value) -> Result<String> {
        let id = v["id"]
            .as_str()
            .ok_or_else(|| bad("Daytona answered no sandbox id"))?
            .to_owned();
        if let Some(url) = v["toolboxProxyUrl"].as_str() {
            let base = format!("{}/{id}", url.trim_end_matches('/'));
            self.toolbox
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id.clone(), base);
        }
        Ok(id)
    }

    fn toolbox(&self, cred: &Credential, id: &str) -> Result<String> {
        if let Some(base) = self
            .toolbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
        {
            return Ok(base.clone());
        }
        self.remember(&self.api(cred, "GET", &format!("/sandbox/{id}"), None)?)?;
        self.toolbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
            .ok_or_else(|| bad("Daytona answered no toolboxProxyUrl"))
    }

    fn tool(
        &self,
        cred: &Credential,
        id: &str,
        method: &str,
        path: &str,
        body: Option<(&str, Vec<u8>)>,
    ) -> Result<Vec<u8>> {
        let url = format!("{}{path}", self.toolbox(cred, id)?);
        let auth = format!("Bearer {}", cred.secret());
        let (status, out) = http::send(method, &url, &[("Authorization", &auth)], body)?;
        check(status, &out)?;
        Ok(out)
    }

    fn tool_json(
        &self,
        cred: &Credential,
        id: &str,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value> {
        let out = self.tool(
            cred,
            id,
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

impl Provider for Daytona {
    fn id(&self) -> &'static str {
        "daytona"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }

    fn create(&self, cred: &Credential, req: &CreateRequest) -> Result<ProviderSandbox> {
        let mut labels = req.labels.clone();
        labels.insert("dev.kiri.sandbox".into(), "1".into());
        let minutes = req
            .timeout
            .map_or(AUTO_STOP_MINUTES, |t| t.as_secs().div_ceil(60).max(1));
        let mut body = json!({ "env": req.env, "labels": labels, "autoStopInterval": minutes });
        if let Some(image) = &req.image {
            body["snapshot"] = json!(image);
        }
        let v = self.api(cred, "POST", "/sandbox", Some(&body))?;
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
        // Session output merges both streams and adds a newline, so each goes to a file read back after.
        let session = format!("kiri-{}", nonce());
        let (out, err) = (format!("/tmp/{session}.out"), format!("/tmp/{session}.err"));
        self.tool_json(
            cred,
            &sb.id,
            "POST",
            "/process/session",
            Some(&json!({ "sessionId": session })),
        )?;
        let run = |line: String| {
            self.tool_json(
                cred,
                &sb.id,
                "POST",
                &format!("/process/session/{session}/exec"),
                Some(&json!({ "command": line, "runAsync": false })),
            )
        };
        let result = (|| {
            let v = run(format!(
                "{{ {}; }} >{} 2>{}",
                command(req),
                quote(&out),
                quote(&err)
            ))?;
            let exit_code = v["exitCode"]
                .as_i64()
                .ok_or_else(|| bad("Daytona answered no exitCode"))?;
            let stdout = self.read_file(cred, sb, &out)?;
            let stderr = self.read_file(cred, sb, &err)?;
            Ok(ExecResult {
                exit_code,
                stdout,
                stderr,
            })
        })();
        let _ = run(format!("rm -f {} {}", quote(&out), quote(&err)));
        let _ = self.tool(
            cred,
            &sb.id,
            "DELETE",
            &format!("/process/session/{session}"),
            None,
        );
        result
    }

    fn read_file(&self, cred: &Credential, sb: &ProviderSandbox, path: &str) -> Result<Vec<u8>> {
        self.tool(
            cred,
            &sb.id,
            "GET",
            &format!("/files/download?path={}", enc(path)),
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
        let name = path
            .rsplit('/')
            .next()
            .filter(|n| !n.is_empty())
            .ok_or_else(|| bad(&format!("not a file path: {path}")))?;
        let (ctype, body) = multipart(name, data);
        self.tool(
            cred,
            &sb.id,
            "POST",
            &format!("/files/upload-v2?path={}", enc(path)),
            Some((&ctype, body)),
        )
        .map(drop)
    }

    fn status(&self, cred: &Credential, sb: &ProviderSandbox) -> Result<State> {
        let v = match self.api(cred, "GET", &format!("/sandbox/{}", sb.id), None) {
            Err(Error::NotFound) => return Ok(State::Gone),
            r => r?,
        };
        state(&v)
    }

    fn destroy(&self, cred: &Credential, sb: &ProviderSandbox) -> Result<()> {
        self.api(cred, "DELETE", &format!("/sandbox/{}", sb.id), None)?;
        self.toolbox
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&sb.id);
        Ok(())
    }
}

fn state(v: &Value) -> Result<State> {
    Ok(match v["state"].as_str().unwrap_or("") {
        "started" => State::Running,
        "paused" | "pausing" => State::Paused,
        "stopped" | "stopping" | "archived" | "archiving" => State::Stopped,
        "destroyed" | "destroying" => State::Gone,
        "error" | "build_failed" => {
            let why = v["errorReason"].as_str().unwrap_or("no reason given");
            return Err(Error::Provider {
                status: 0,
                message: format!("sandbox {}: {why}", v["state"].as_str().unwrap_or("")),
            });
        }
        _ => State::Starting,
    })
}

/// The argv as one shell line, with `cwd` and `env` applied.
fn command(req: &ExecRequest) -> String {
    let mut line = String::new();
    if let Some(cwd) = &req.cwd {
        line += &format!("cd {} && ", quote(cwd));
    }
    if !req.env.is_empty() {
        line += "env ";
        for (k, v) in &req.env {
            line += &format!("{}={} ", k, quote(v));
        }
    }
    line + &req
        .cmd
        .iter()
        .map(|a| quote(a))
        .collect::<Vec<_>>()
        .join(" ")
}

fn quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

fn multipart(name: &str, data: &[u8]) -> (String, Vec<u8>) {
    let boundary = format!("kiri-{}", nonce());
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{}\"\r\nContent-Type: application/octet-stream\r\n\r\n",
        name.replace('"', "")
    )
    .into_bytes();
    body.extend_from_slice(data);
    body.extend(format!("\r\n--{boundary}--\r\n").into_bytes());
    (format!("multipart/form-data; boundary={boundary}"), body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn argv_becomes_one_quoted_shell_line() {
        let mut req = ExecRequest::new(["sh", "-c", "echo 'hi' >&2"]);
        assert_eq!(command(&req), r"'sh' '-c' 'echo '\''hi'\'' >&2'");
        req.cwd = Some("/tmp/a b".into());
        req.env.insert("K".into(), "v w".into());
        assert_eq!(
            command(&req),
            r"cd '/tmp/a b' && env K='v w' 'sh' '-c' 'echo '\''hi'\'' >&2'"
        );
    }

    #[test]
    fn states_map_to_the_shared_set() {
        assert_eq!(state(&json!({ "state": "started" })), Ok(State::Running));
        assert_eq!(
            state(&json!({ "state": "pulling_snapshot" })),
            Ok(State::Starting)
        );
        assert_eq!(state(&json!({ "state": "destroying" })), Ok(State::Gone));
        assert!(state(&json!({ "state": "error", "errorReason": "no capacity" })).is_err());
    }

    #[test]
    fn uploads_are_one_file_field() {
        let (ctype, body) = multipart("a.txt", b"hi");
        let boundary = ctype
            .strip_prefix("multipart/form-data; boundary=")
            .unwrap();
        let text = String::from_utf8(body).unwrap();
        assert!(text.starts_with(&format!("--{boundary}\r\n")));
        assert!(text.contains("name=\"file\"; filename=\"a.txt\""));
        assert!(text.ends_with(&format!("\r\n\r\nhi\r\n--{boundary}--\r\n")));
    }
}
