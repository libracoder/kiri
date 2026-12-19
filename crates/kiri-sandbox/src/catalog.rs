//! What each provider needs before it can be used, and building it from that.
//! A host (Kiri's daemon) keeps the `key` field in the system's secret store
//! and the rest as plain settings; the settings screen draws its form from
//! [`fields`].

use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::Provider;
use crate::providers::{Bridge, Daytona, E2b, Vercel};

/// The field every provider but Docker keeps its secret in.
pub const KEY: &str = "key";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Field {
    pub name: &'static str,
    pub label: &'static str,
    /// Kept in the secret store, never in settings or a response.
    pub secret: bool,
}

const fn field(name: &'static str, label: &'static str) -> Field {
    Field {
        name,
        label,
        secret: false,
    }
}

const KEY_FIELD: Field = Field {
    name: KEY,
    label: "API key",
    secret: true,
};
const BRIDGE_KEY: Field = Field {
    name: KEY,
    label: "Bridge token",
    secret: true,
};

/// Every provider Kiri knows, in the order the settings screen shows them.
pub const PROVIDERS: &[(&str, &str)] = &[
    ("docker", "Docker"),
    ("e2b", "E2B"),
    ("daytona", "Daytona"),
    ("modal", "Modal"),
    ("vercel", "Vercel Sandbox"),
    ("cloudflare", "Cloudflare Sandbox"),
];

const KEY_ONLY: &[Field] = &[KEY_FIELD];
const VERCEL: &[Field] = &[
    KEY_FIELD,
    field("team", "Team ID"),
    field("project", "Project ID"),
];
const BRIDGED: &[Field] = &[field("url", "Bridge URL"), BRIDGE_KEY];

/// The fields `provider` needs; empty for one that needs none.
pub fn fields(provider: &str) -> &'static [Field] {
    match provider {
        "e2b" | "daytona" => KEY_ONLY,
        "vercel" => VERCEL,
        "modal" | "cloudflare" => BRIDGED,
        _ => &[],
    }
}

/// `provider`, built from its plain settings; `None` while one it needs is missing.
/// Docker reaches the engine at `docker_socket`, Kiri's own when Kiri hosts it.
pub fn build(
    provider: &str,
    settings: &BTreeMap<String, String>,
    docker_socket: Option<&PathBuf>,
) -> Option<Box<dyn Provider>> {
    let get = |k: &str| {
        settings
            .get(k)
            .map(|v| v.trim())
            .filter(|v| !v.is_empty())
            .map(str::to_owned)
    };
    // No Docker adapter on Windows yet (a named pipe, not a socket).
    #[cfg(not(unix))]
    let _ = docker_socket;
    Some(match provider {
        #[cfg(unix)]
        "docker" => Box::new(crate::providers::Docker::new(docker_socket?.clone())),
        "e2b" => Box::new(E2b::default()),
        "daytona" => Box::new(Daytona::default()),
        "vercel" => Box::new(Vercel::new(get("team")?, get("project")?)),
        "modal" => Box::new(Bridge::modal(get("url")?)),
        "cloudflare" => Box::new(Bridge::cloudflare(get("url")?)),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_provider_is_built_only_once_its_settings_are_there() {
        let mut s = BTreeMap::new();
        assert!(build("vercel", &s, None).is_none());
        s.insert("team".into(), "team_1".into());
        s.insert("project".into(), " ".into());
        assert!(build("vercel", &s, None).is_none());
        s.insert("project".into(), "prj_1".into());
        assert_eq!(build("vercel", &s, None).map(|p| p.id()), Some("vercel"));
        assert_eq!(
            build("e2b", &BTreeMap::new(), None).map(|p| p.id()),
            Some("e2b")
        );
        assert!(build("nope", &s, None).is_none());
    }

    #[test]
    fn every_listed_provider_has_its_key_field_marked_secret() {
        for (id, _) in PROVIDERS {
            assert!(
                fields(id).iter().all(|f| f.secret == (f.name == KEY)),
                "{id}"
            );
        }
    }
}
