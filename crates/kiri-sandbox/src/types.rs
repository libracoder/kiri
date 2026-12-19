//! The types every provider shares.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::time::Duration;

/// An optional feature a provider may support. A call that needs one the provider lacks fails with `Unsupported`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Capability {
    PauseResume,
    SnapshotFork,
    Gpu,
    Ports,
    EgressPolicy,
    Volumes,
    LongSessions,
    StreamingExec,
}

impl Capability {
    pub const ALL: [Capability; 8] = [
        Self::PauseResume,
        Self::SnapshotFork,
        Self::Gpu,
        Self::Ports,
        Self::EgressPolicy,
        Self::Volumes,
        Self::LongSessions,
        Self::StreamingExec,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::PauseResume => "pause_resume",
            Self::SnapshotFork => "snapshot_fork",
            Self::Gpu => "gpu",
            Self::Ports => "ports",
            Self::EgressPolicy => "egress_policy",
            Self::Volumes => "volumes",
            Self::LongSessions => "long_sessions",
            Self::StreamingExec => "streaming_exec",
        }
    }
}

/// The capabilities a provider declares, or a request needs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Capabilities(BTreeSet<Capability>);

impl Capabilities {
    pub fn of(caps: &[Capability]) -> Self {
        Self(caps.iter().copied().collect())
    }

    pub fn has(&self, c: Capability) -> bool {
        self.0.contains(&c)
    }

    pub fn iter(&self) -> impl Iterator<Item = Capability> + '_ {
        self.0.iter().copied()
    }

    /// The first of `needed` this set lacks.
    pub fn missing(&self, needed: &Capabilities) -> Option<Capability> {
        needed.iter().find(|c| !self.has(*c))
    }
}

#[derive(Debug, Clone, Default)]
pub struct CreateRequest {
    /// The image or template; each provider has a default.
    pub image: Option<String>,
    pub env: BTreeMap<String, String>,
    pub labels: BTreeMap<String, String>,
    pub timeout: Option<Duration>,
    /// A GPU type, such as `a10`; the provider must declare `Gpu`.
    pub gpu: Option<String>,
}

impl CreateRequest {
    /// The capabilities this request can't run without.
    pub fn needs(&self) -> Capabilities {
        match self.gpu {
            Some(_) => Capabilities::of(&[Capability::Gpu]),
            None => Capabilities::default(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ExecRequest {
    pub cmd: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub cwd: Option<String>,
    pub timeout: Option<Duration>,
}

impl ExecRequest {
    pub fn new<I, S>(cmd: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            cmd: cmd.into_iter().map(Into::into).collect(),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecResult {
    pub exit_code: i64,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Starting,
    Running,
    Paused,
    Stopped,
    Gone,
}

/// A provider's key, handed to the adapter for one call. Debug never prints it.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Credential(String);

impl Credential {
    pub fn new(key: impl Into<String>) -> Self {
        Self(key.into())
    }

    pub fn secret(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl fmt::Debug for Credential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.0.is_empty() {
            "Credential(none)"
        } else {
            "Credential(..)"
        })
    }
}

/// The provider's own handle for a sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ProviderSandbox {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unsupported(Capability),
    NotFound,
    AuthFailed,
    RateLimited {
        retry_after: Option<Duration>,
    },
    Timeout,
    /// The hook stopped the call before any adapter saw it.
    Refused(String),
    /// Anything else the provider answered; `status` is 0 when no HTTP answer came back.
    Provider {
        status: u16,
        message: String,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(c) => write!(f, "unsupported: {}", c.name()),
            Self::NotFound => f.write_str("not found"),
            Self::AuthFailed => f.write_str("the provider refused the key"),
            Self::RateLimited {
                retry_after: Some(d),
            } => write!(f, "rate limited, retry in {}s", d.as_secs()),
            Self::RateLimited { retry_after: None } => f.write_str("rate limited"),
            Self::Timeout => f.write_str("timed out"),
            Self::Refused(why) => write!(f, "refused: {why}"),
            Self::Provider { status: 0, message } => write!(f, "provider: {message}"),
            Self::Provider { status, message } => {
                write!(f, "provider answered {status}: {message}")
            }
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;
