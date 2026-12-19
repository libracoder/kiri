//! HTTPS for the hosted providers, on the agent Kiri's registry client and updater use.

use std::sync::OnceLock;
use std::time::Duration;

use ureq::http::Request;

use super::{bad, check};
use crate::{Error, Result};

const STALL: Duration = Duration::from_secs(300);

fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        let cfg = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_per_read(Some(STALL))
            .user_agent(concat!("kiri-sandbox/", env!("CARGO_PKG_VERSION")))
            .tls_config(kiri_image::tls_config(&kiri_image::roots::trusted()))
            .build();
        kiri_image::agent_from_config(cfg)
    })
}

/// Sends one request and returns the status and whole body, whatever the status.
pub(super) fn send(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<(&str, Vec<u8>)>,
) -> Result<(u16, Vec<u8>)> {
    let mut req = Request::builder().method(method).uri(url);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let (ctype, data) = body.unwrap_or(("", Vec::new()));
    if !ctype.is_empty() {
        req = req.header("Content-Type", ctype);
    }
    let req = req.body(data).map_err(|e| bad(&e.to_string()))?;
    let mut resp = agent().run(req).map_err(net)?;
    let status = resp.status().as_u16();
    let out = resp
        .body_mut()
        .with_config()
        .limit(1 << 30)
        .read_to_vec()
        .map_err(net)?;
    Ok((status, out))
}

/// [`send`] with a JSON body, failing on an error status and parsing the answer.
pub(super) fn json(
    method: &str,
    url: &str,
    headers: &[(&str, &str)],
    body: Option<&serde_json::Value>,
) -> Result<serde_json::Value> {
    let (status, out) = send(
        method,
        url,
        headers,
        body.map(|b| ("application/json", b.to_string().into_bytes())),
    )?;
    check(status, &out)?;
    if out.is_empty() {
        Ok(serde_json::Value::Null)
    } else {
        serde_json::from_slice(&out).map_err(|e| bad(&e.to_string()))
    }
}

fn net(e: ureq::Error) -> Error {
    match e {
        ureq::Error::Timeout(_) => Error::Timeout,
        e => bad(&e.to_string()),
    }
}
