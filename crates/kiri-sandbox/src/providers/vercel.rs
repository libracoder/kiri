//! Vercel Sandbox: a sandbox is named and owned by a project; commands and
//! files go to its current session.

use std::collections::HashMap;
use std::io::Write;
use std::sync::Mutex;

use serde_json::{Value, json};

use super::{bad, check, enc, http, io, nonce};
use crate::{
    Capabilities, CreateRequest, Credential, Error, ExecRequest, ExecResult, Provider,
    ProviderSandbox, Result, State,
};

const API: &str = "https://api.vercel.com";
const TTL_MS: u128 = 30 * 60 * 1000;
/// Vercel allows five tags; one is Kiri's.
const MAX_TAGS: usize = 5;

#[derive(Debug)]
pub struct Vercel {
    api: String,
    team: String,
    project: String,
    sessions: Mutex<HashMap<String, String>>,
}

impl Vercel {
    pub fn new(team: impl Into<String>, project: impl Into<String>) -> Self {
        Self {
            api: API.to_owned(),
            team: team.into(),
            project: project.into(),
            sessions: Mutex::default(),
        }
    }

    fn url(&self, path: &str, query: &str) -> String {
        format!(
            "{}{path}?teamId={}&projectId={}{query}",
            self.api,
            enc(&self.team),
            enc(&self.project)
        )
    }

    fn send(
        &self,
        cred: &Credential,
        method: &str,
        path: &str,
        extra: &[(&str, &str)],
        body: Option<(&str, Vec<u8>)>,
    ) -> Result<(u16, Vec<u8>)> {
        let auth = format!("Bearer {}", cred.secret());
        let mut headers = vec![("Authorization", auth.as_str())];
        headers.extend_from_slice(extra);
        http::send(method, &self.url(path, ""), &headers, body)
    }

    fn json(
        &self,
        cred: &Credential,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value> {
        let auth = format!("Bearer {}", cred.secret());
        http::json(
            method,
            &self.url(path, ""),
            &[("Authorization", &auth)],
            body,
        )
    }

    fn sandbox(&self, cred: &Credential, name: &str) -> Result<Value> {
        let auth = format!("Bearer {}", cred.secret());
        let v = http::json(
            "GET",
            &self.url(&format!("/v2/sandboxes/{}", enc(name)), "&resume=false"),
            &[("Authorization", &auth)],
            None,
        )?;
        if let Some(sid) = v["sandbox"]["currentSessionId"].as_str() {
            self.sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(name.to_owned(), sid.to_owned());
        }
        Ok(v)
    }

    fn session(&self, cred: &Credential, name: &str) -> Result<String> {
        if let Some(sid) = self
            .sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(name)
        {
            return Ok(sid.clone());
        }
        self.sandbox(cred, name)?["sandbox"]["currentSessionId"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| bad("Vercel answered no session"))
    }
}

impl Provider for Vercel {
    fn id(&self) -> &'static str {
        "vercel"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }

    fn create(&self, cred: &Credential, req: &CreateRequest) -> Result<ProviderSandbox> {
        let mut tags: serde_json::Map<String, Value> = req
            .labels
            .iter()
            .take(MAX_TAGS - 1)
            .map(|(k, v)| (k.clone(), json!(v)))
            .collect();
        tags.insert("dev.kiri.sandbox".into(), json!("1"));
        let mut body = json!({
            "projectId": self.project,
            "name": format!("kiri-{}", nonce()),
            "timeout": req.timeout.map_or(TTL_MS, |t| t.as_millis()),
            "persistent": false,
            "env": req.env,
            "tags": tags,
        });
        if let Some(image) = &req.image {
            body["image"] = json!(image);
        }
        let v = self.json(cred, "POST", "/v3/sandboxes", Some(&body))?;
        let name = v["sandbox"]["name"]
            .as_str()
            .ok_or_else(|| bad("Vercel answered no sandbox name"))?
            .to_owned();
        if let Some(sid) = v["session"]["id"].as_str() {
            self.sessions
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(name.clone(), sid.to_owned());
        }
        Ok(ProviderSandbox { id: name })
    }

    fn exec(
        &self,
        cred: &Credential,
        sb: &ProviderSandbox,
        req: &ExecRequest,
    ) -> Result<ExecResult> {
        let sid = self.session(cred, &sb.id)?;
        let (cmd, args) = req.cmd.split_first().ok_or_else(|| bad("empty command"))?;
        let mut body =
            json!({ "command": cmd, "args": args, "env": req.env, "wait": true, "logs": true });
        if let Some(cwd) = &req.cwd {
            body["cwd"] = json!(cwd);
        }
        let (status, out) = self.send(
            cred,
            "POST",
            &format!("/v2/sandboxes/sessions/{sid}/cmd"),
            &[],
            Some(("application/json", body.to_string().into_bytes())),
        )?;
        check(status, &out)?;
        read_lines(&out)
    }

    fn read_file(&self, cred: &Credential, sb: &ProviderSandbox, path: &str) -> Result<Vec<u8>> {
        let sid = self.session(cred, &sb.id)?;
        let body = json!({ "path": path }).to_string().into_bytes();
        let (status, out) = self.send(
            cred,
            "POST",
            &format!("/v2/sandboxes/sessions/{sid}/fs/read"),
            &[],
            Some(("application/json", body)),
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
        let sid = self.session(cred, &sb.id)?;
        let body = tarball(path, data)?;
        let (status, out) = self.send(
            cred,
            "POST",
            &format!("/v2/sandboxes/sessions/{sid}/fs/write"),
            &[("x-cwd", "/")],
            Some(("application/gzip", body)),
        )?;
        check(status, &out)
    }

    fn status(&self, cred: &Credential, sb: &ProviderSandbox) -> Result<State> {
        let v = match self.sandbox(cred, &sb.id) {
            Err(Error::NotFound) => return Ok(State::Gone),
            r => r?,
        };
        Ok(state(v["sandbox"]["status"].as_str().unwrap_or("")))
    }

    fn destroy(&self, cred: &Credential, sb: &ProviderSandbox) -> Result<()> {
        if let Ok(sid) = self.session(cred, &sb.id) {
            let _ = self.send(
                cred,
                "POST",
                &format!("/v2/sandboxes/sessions/{sid}/stop"),
                &[],
                None,
            );
        }
        self.json(
            cred,
            "DELETE",
            &format!("/v2/sandboxes/{}", enc(&sb.id)),
            None,
        )?;
        self.sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&sb.id);
        Ok(())
    }
}

fn state(s: &str) -> State {
    match s {
        "running" => State::Running,
        "pending" | "snapshotting" => State::Starting,
        _ => State::Stopped,
    }
}

/// Folds the command's NDJSON stream (command, log lines, finished command) into one result.
fn read_lines(body: &[u8]) -> Result<ExecResult> {
    let (mut stdout, mut stderr, mut exit) = (Vec::new(), Vec::new(), None);
    for line in body
        .split(|b| *b == b'\n')
        .filter(|l| !l.iter().all(u8::is_ascii_whitespace))
    {
        let v: Value = serde_json::from_slice(line).map_err(|e| bad(&e.to_string()))?;
        if let Some(code) = v["command"].get("exitCode") {
            exit = code.as_i64().or(exit);
            continue;
        }
        let data = &v["data"];
        match v["stream"].as_str() {
            Some("stdout") => stdout.extend_from_slice(data.as_str().unwrap_or("").as_bytes()),
            Some("stderr") => stderr.extend_from_slice(data.as_str().unwrap_or("").as_bytes()),
            Some("error") => {
                return Err(bad(&format!(
                    "{}: {}",
                    data["code"].as_str().unwrap_or(""),
                    data["message"].as_str().unwrap_or("")
                )));
            }
            _ => {}
        }
    }
    let exit_code =
        exit.ok_or_else(|| bad("Vercel closed the stream before the command finished"))?;
    Ok(ExecResult {
        exit_code,
        stdout,
        stderr,
    })
}

/// One file as a gzipped tar, its entry named relative to `/`.
fn tarball(path: &str, data: &[u8]) -> Result<Vec<u8>> {
    let name = path.trim_start_matches('/');
    if name.is_empty() || name.ends_with('/') {
        return Err(bad(&format!("not a file path: {path}")));
    }
    let mut tar = tar::Builder::new(Vec::new());
    let mut header = tar::Header::new_gnu();
    header.set_size(data.len() as u64);
    header.set_mode(0o644);
    header.set_mtime(0);
    tar.append_data(&mut header, name, data).map_err(io)?;
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gz.write_all(&tar.into_inner().map_err(io)?).map_err(io)?;
    gz.finish().map_err(io)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn a_command_stream_folds_into_one_result() {
        let body = concat!(
            "{\"command\":{\"id\":\"c\",\"exitCode\":null}}\n",
            "{\"stream\":\"stdout\",\"data\":\"hi\\n\"}\n",
            "{\"stream\":\"stderr\",\"data\":\"oops\\n\"}\n",
            "{\"command\":{\"id\":\"c\",\"exitCode\":3}}\n",
        );
        assert_eq!(
            read_lines(body.as_bytes()).unwrap(),
            ExecResult {
                exit_code: 3,
                stdout: b"hi\n".to_vec(),
                stderr: b"oops\n".to_vec()
            }
        );
        assert!(
            read_lines(b"{\"stream\":\"error\",\"data\":{\"code\":\"x\",\"message\":\"y\"}}\n")
                .is_err()
        );
        assert!(read_lines(b"{\"command\":{\"exitCode\":null}}\n").is_err());
    }

    #[test]
    fn files_go_up_as_one_gzipped_tar_entry() {
        let gz = tarball("/tmp/a.txt", b"hi").unwrap();
        let mut tar = Vec::new();
        flate2::read::GzDecoder::new(gz.as_slice())
            .read_to_end(&mut tar)
            .unwrap();
        let mut archive = tar::Archive::new(tar.as_slice());
        let mut entry = archive.entries().unwrap().next().unwrap().unwrap();
        assert_eq!(entry.path().unwrap().to_str(), Some("tmp/a.txt"));
        let mut data = Vec::new();
        entry.read_to_end(&mut data).unwrap();
        assert_eq!(data, b"hi");
    }

    #[test]
    fn states_map_to_the_shared_set() {
        assert_eq!(state("running"), State::Running);
        assert_eq!(state("pending"), State::Starting);
        assert_eq!(state("aborted"), State::Stopped);
    }
}
