//! One module per provider, and the helpers they share.

use serde_json::Value;

use crate::{Error, Result};

mod http;

pub mod bridge;
pub mod daytona;
pub mod e2b;
pub mod vercel;

#[cfg(unix)]
pub mod docker;

pub use bridge::Bridge;
pub use daytona::Daytona;
#[cfg(unix)]
pub use docker::Docker;
pub use e2b::E2b;
pub use vercel::Vercel;

/// Maps an HTTP answer onto the shared error set.
fn check(status: u16, body: &[u8]) -> Result<()> {
    let message = || {
        serde_json::from_slice::<Value>(body)
            .ok()
            .and_then(|v| {
                v["message"]
                    .as_str()
                    .or(v["error"]["message"].as_str())
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| String::from_utf8_lossy(body).trim().to_owned())
    };
    match status {
        200..=299 | 304 => Ok(()),
        404 => Err(Error::NotFound),
        401 | 403 => Err(Error::AuthFailed),
        429 => Err(Error::RateLimited { retry_after: None }),
        _ => Err(Error::Provider {
            status,
            message: message(),
        }),
    }
}

/// Percent-encodes a query value, keeping `/` readable.
fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn io(e: std::io::Error) -> Error {
    bad(&e.to_string())
}

fn bad(message: &str) -> Error {
    Error::Provider {
        status: 0,
        message: message.to_owned(),
    }
}

/// A random lowercase hex name for things a provider wants us to name.
fn nonce() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
    );
    format!("{:016x}", h.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_map_to_the_shared_set() {
        assert_eq!(
            check(404, b"{\"message\":\"No such container\"}"),
            Err(Error::NotFound)
        );
        assert_eq!(
            check(409, b"{\"message\":\"is paused\"}"),
            Err(Error::Provider {
                status: 409,
                message: "is paused".into()
            })
        );
        assert_eq!(check(401, b""), Err(Error::AuthFailed));
        assert_eq!(check(304, b""), Ok(()));
    }

    #[test]
    fn query_values_are_encoded() {
        assert_eq!(enc("/tmp/a b&c"), "/tmp/a%20b%26c");
    }
}
