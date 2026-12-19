//! Docker: the Engine API over its Unix socket. Any engine that speaks it
//! works, Kiri's own included, so the suite has a local target with no account.

use std::io::{ErrorKind, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::thread::sleep;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use super::{bad, check, enc, io};
use crate::{
    Capabilities, Capability, CreateRequest, Credential, Error, ExecRequest, ExecResult, Provider,
    ProviderSandbox, Result, State,
};

const DEFAULT_IMAGE: &str = "alpine:3.22";
const LABEL: &str = "dev.kiri.sandbox";
const CALL_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, Clone)]
pub struct Docker {
    socket: PathBuf,
}

impl Docker {
    pub fn new(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
        }
    }

    /// The engine `DOCKER_HOST` names when it is a `unix://` socket, else Docker's default socket.
    pub fn from_env() -> Self {
        let host = std::env::var("DOCKER_HOST").ok();
        Self::new(
            host.as_deref()
                .and_then(|h| h.strip_prefix("unix://"))
                .unwrap_or("/var/run/docker.sock"),
        )
    }

    fn call(
        &self,
        method: &str,
        path: &str,
        body: Option<(&str, &[u8])>,
        timeout: Option<Duration>,
    ) -> Result<(u16, Vec<u8>)> {
        let mut s = UnixStream::connect(&self.socket).map_err(io)?;
        s.set_read_timeout(Some(timeout.unwrap_or(CALL_TIMEOUT)))
            .map_err(io)?;
        let (ctype, data) = body.unwrap_or(("", b""));
        let mut head = format!(
            "{method} {path} HTTP/1.1\r\nHost: docker\r\nConnection: close\r\nContent-Length: {}\r\n",
            data.len()
        );
        if !ctype.is_empty() {
            head += &format!("Content-Type: {ctype}\r\n");
        }
        head += "\r\n";
        s.write_all(head.as_bytes())
            .and_then(|()| s.write_all(data))
            .map_err(io)?;
        let mut raw = Vec::new();
        s.read_to_end(&mut raw).map_err(|e| match e.kind() {
            ErrorKind::WouldBlock | ErrorKind::TimedOut => Error::Timeout,
            _ => io(e),
        })?;
        parse_response(&raw)
    }

    fn json(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let text = body.map(Value::to_string);
        let (status, out) = self.call(
            method,
            path,
            text.as_deref().map(|t| ("application/json", t.as_bytes())),
            None,
        )?;
        check(status, &out)?;
        if out.is_empty() {
            Ok(Value::Null)
        } else {
            serde_json::from_slice(&out).map_err(|e| bad(&e.to_string()))
        }
    }

    fn pull(&self, image: &str) -> Result<()> {
        let (name, tag) = match image.rsplit_once(':') {
            Some((n, t)) if !t.contains('/') => (n, t),
            _ => (image, "latest"),
        };
        let (status, out) = self.call(
            "POST",
            &format!("/images/create?fromImage={}&tag={}", enc(name), enc(tag)),
            None,
            None,
        )?;
        check(status, &out)?;
        // A failed pull still answers 200, with an error line in its progress stream.
        match out
            .split(|b| *b == b'\n')
            .filter_map(|l| serde_json::from_slice::<Value>(l).ok())
            .find_map(|v| v["error"].as_str().map(str::to_owned))
        {
            Some(e) => Err(bad(&e)),
            None => Ok(()),
        }
    }
}

impl Provider for Docker {
    fn id(&self) -> &'static str {
        "docker"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::of(&[Capability::PauseResume])
    }

    fn create(&self, _: &Credential, req: &CreateRequest) -> Result<ProviderSandbox> {
        let image = req.image.as_deref().unwrap_or(DEFAULT_IMAGE);
        let mut labels: Map<String, Value> = req
            .labels
            .iter()
            .map(|(k, v)| (k.clone(), json!(v)))
            .collect();
        labels.insert(LABEL.into(), json!("1"));
        let body = json!({ "Image": image, "Cmd": ["sleep", "2147483647"], "Env": env(&req.env), "Labels": labels });
        let created = match self.json("POST", "/containers/create", Some(&body)) {
            Err(Error::NotFound) => {
                self.pull(image)?;
                self.json("POST", "/containers/create", Some(&body))?
            }
            r => r?,
        };
        let id = created["Id"]
            .as_str()
            .ok_or_else(|| bad("create answered no Id"))?
            .to_owned();
        if let Err(e) = self.json("POST", &format!("/containers/{id}/start"), None) {
            let _ = self.json("DELETE", &format!("/containers/{id}?force=true"), None);
            return Err(e);
        }
        Ok(ProviderSandbox { id })
    }

    fn exec(&self, _: &Credential, sb: &ProviderSandbox, req: &ExecRequest) -> Result<ExecResult> {
        let body = json!({ "AttachStdout": true, "AttachStderr": true, "Cmd": req.cmd, "Env": env(&req.env), "WorkingDir": req.cwd.as_deref().unwrap_or("") });
        let exec = self.json("POST", &format!("/containers/{}/exec", sb.id), Some(&body))?;
        let eid = exec["Id"]
            .as_str()
            .ok_or_else(|| bad("exec answered no Id"))?;
        let start = json!({ "Detach": false, "Tty": false }).to_string();
        let (status, raw) = self.call(
            "POST",
            &format!("/exec/{eid}/start"),
            Some(("application/json", start.as_bytes())),
            req.timeout,
        )?;
        check(status, &raw)?;
        let (stdout, stderr) = demux(&raw);
        // The stream can close a moment before the engine records the exit code.
        let end = Instant::now() + Duration::from_secs(2);
        loop {
            let info = self.json("GET", &format!("/exec/{eid}/json"), None)?;
            if info["Running"] != true || Instant::now() > end {
                return Ok(ExecResult {
                    exit_code: info["ExitCode"].as_i64().unwrap_or(-1),
                    stdout,
                    stderr,
                });
            }
            sleep(Duration::from_millis(20));
        }
    }

    fn read_file(&self, _: &Credential, sb: &ProviderSandbox, path: &str) -> Result<Vec<u8>> {
        let (status, out) = self.call(
            "GET",
            &format!("/containers/{}/archive?path={}", sb.id, enc(path)),
            None,
            None,
        )?;
        check(status, &out)?;
        let mut archive = tar::Archive::new(out.as_slice());
        for entry in archive.entries().map_err(io)? {
            let mut entry = entry.map_err(io)?;
            if entry.header().entry_type().is_file() {
                let mut data = Vec::new();
                entry.read_to_end(&mut data).map_err(io)?;
                return Ok(data);
            }
        }
        Err(Error::NotFound)
    }

    fn write_file(
        &self,
        _: &Credential,
        sb: &ProviderSandbox,
        path: &str,
        data: &[u8],
    ) -> Result<()> {
        let (dir, name) = match path.rsplit_once('/') {
            Some(("", name)) => ("/", name),
            Some((dir, name)) if !name.is_empty() => (dir, name),
            _ => return Err(bad(&format!("not a file path: {path}"))),
        };
        let mut tar = tar::Builder::new(Vec::new());
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_uid(0);
        header.set_gid(0);
        header.set_mtime(0);
        tar.append_data(&mut header, name, data).map_err(io)?;
        let body = tar.into_inner().map_err(io)?;
        let (status, out) = self.call(
            "PUT",
            &format!("/containers/{}/archive?path={}", sb.id, enc(dir)),
            Some(("application/x-tar", &body)),
            None,
        )?;
        check(status, &out)
    }

    fn status(&self, _: &Credential, sb: &ProviderSandbox) -> Result<State> {
        let v = match self.json("GET", &format!("/containers/{}/json", sb.id), None) {
            Err(Error::NotFound) => return Ok(State::Gone),
            r => r?,
        };
        Ok(match v["State"]["Status"].as_str().unwrap_or("") {
            "running" => State::Running,
            "paused" => State::Paused,
            "created" | "restarting" => State::Starting,
            _ => State::Stopped,
        })
    }

    fn destroy(&self, _: &Credential, sb: &ProviderSandbox) -> Result<()> {
        self.json("DELETE", &format!("/containers/{}?force=true", sb.id), None)
            .map(drop)
    }

    fn pause(&self, _: &Credential, sb: &ProviderSandbox) -> Result<()> {
        self.json("POST", &format!("/containers/{}/pause", sb.id), None)
            .map(drop)
    }

    fn resume(&self, _: &Credential, sb: &ProviderSandbox) -> Result<()> {
        self.json("POST", &format!("/containers/{}/unpause", sb.id), None)
            .map(drop)
    }
}

/// Status and body of an HTTP/1.1 answer read to its end, chunked or not.
fn parse_response(raw: &[u8]) -> Result<(u16, Vec<u8>)> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| bad("no HTTP answer"))?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let status = head
        .split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| bad("no HTTP status"))?;
    let body = &raw[split + 4..];
    let chunked = head
        .lines()
        .any(|l| l.to_ascii_lowercase().replace(' ', "") == "transfer-encoding:chunked");
    Ok((
        status,
        if chunked {
            dechunk(body)
        } else {
            body.to_vec()
        },
    ))
}

fn dechunk(mut b: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(eol) = b.windows(2).position(|w| w == b"\r\n") {
        let size = std::str::from_utf8(&b[..eol])
            .ok()
            .and_then(|s| usize::from_str_radix(s.split(';').next()?.trim(), 16).ok());
        let Some(size) = size.filter(|n| *n > 0) else {
            break;
        };
        let start = eol + 2;
        let end = (start + size).min(b.len());
        out.extend_from_slice(&b[start..end]);
        b = b.get(end + 2..).unwrap_or_default();
    }
    out
}

/// Splits Docker's multiplexed exec stream into stdout and stderr.
fn demux(mut b: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let framed = |b: &[u8]| b.len() >= 8 && b[0] <= 2 && b[1..4] == [0, 0, 0];
    if !b.is_empty() && !framed(b) {
        return (b.to_vec(), stderr);
    }
    while framed(b) {
        let size = u32::from_be_bytes([b[4], b[5], b[6], b[7]]) as usize;
        let end = (8 + size).min(b.len());
        if b[0] == 2 { &mut stderr } else { &mut stdout }.extend_from_slice(&b[8..end]);
        b = &b[end..];
    }
    (stdout, stderr)
}

fn env(vars: &std::collections::BTreeMap<String, String>) -> Vec<String> {
    vars.iter().map(|(k, v)| format!("{k}={v}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_parse_plain_and_chunked() {
        let plain = b"HTTP/1.1 201 Created\r\nContent-Length: 11\r\n\r\n{\"Id\":\"ab\"}";
        assert_eq!(
            parse_response(plain).unwrap(),
            (201, b"{\"Id\":\"ab\"}".to_vec())
        );
        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6;x=y\r\n world\r\n0\r\n\r\n";
        assert_eq!(
            parse_response(chunked).unwrap(),
            (200, b"hello world".to_vec())
        );
    }

    #[test]
    fn exec_output_splits_into_stdout_and_stderr() {
        let mut raw = vec![1, 0, 0, 0, 0, 0, 0, 3];
        raw.extend(b"out");
        raw.extend([2, 0, 0, 0, 0, 0, 0, 4]);
        raw.extend(b"err\n");
        assert_eq!(demux(&raw), (b"out".to_vec(), b"err\n".to_vec()));
        assert_eq!(demux(b"plain text"), (b"plain text".to_vec(), vec![]));
    }
}
