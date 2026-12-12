//! The conformance suite: the same checks against every provider, and the
//! row of `matrix.json` they produce. A label comes only from a run, never
//! from what an adapter says about itself.

use std::thread::sleep;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};

use crate::{
    Capability, CreateRequest, Credential, Error, ExecRequest, Provider, ProviderSandbox, State,
};

const PATH: &str = "/tmp/kiri-conformance.txt";
// No final newline: an adapter that adds one fails.
const TEXT: &[u8] = b"kiri conformance";
const SETTLE: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Pass,
    Fail(String),
    /// The provider doesn't declare it.
    Unsupported,
    /// Declared, but the suite has no check for it yet; it doesn't count as a pass.
    Untested,
}

impl Outcome {
    fn from(r: Result<(), String>) -> Self {
        r.map_or_else(Self::Fail, |()| Self::Pass)
    }

    fn to_json(&self) -> Value {
        match self {
            Self::Pass => json!("pass"),
            Self::Fail(why) => json!({ "fail": why }),
            Self::Unsupported => json!("unsupported"),
            Self::Untested => json!("untested"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Label {
    /// Core passes, and so does every capability the provider declares.
    Full,
    /// Every core check passes.
    Core,
    Experimental,
}

impl Label {
    pub fn name(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Core => "core",
            Self::Experimental => "experimental",
        }
    }
}

/// One provider's row in the matrix.
#[derive(Debug, Clone)]
pub struct Row {
    pub provider: String,
    pub core: Vec<(&'static str, Outcome)>,
    pub capabilities: Vec<(Capability, Outcome)>,
}

impl Row {
    pub fn label(&self) -> Label {
        let pass = |o: &Outcome| *o == Outcome::Pass;
        if !self.core.iter().all(|(_, o)| pass(o)) {
            Label::Experimental
        } else if self
            .capabilities
            .iter()
            .all(|(_, o)| pass(o) || *o == Outcome::Unsupported)
        {
            Label::Full
        } else {
            Label::Core
        }
    }

    pub fn to_json(&self) -> Value {
        let core: Map<String, Value> = self
            .core
            .iter()
            .map(|(n, o)| (n.to_string(), o.to_json()))
            .collect();
        let caps: Map<String, Value> = self
            .capabilities
            .iter()
            .map(|(c, o)| (c.name().to_owned(), o.to_json()))
            .collect();
        json!({ "provider": self.provider, "label": self.label().name(), "core": core, "capabilities": caps })
    }
}

/// Runs every check against `p`, creating and destroying its own sandboxes.
pub fn run(p: &dyn Provider, cred: &Credential, req: &CreateRequest) -> Row {
    let declared = p.capabilities();
    let capabilities = Capability::ALL
        .iter()
        .map(|&c| {
            (
                c,
                if declared.has(c) {
                    check(p, cred, req, c)
                } else {
                    Outcome::Unsupported
                },
            )
        })
        .collect();
    Row {
        provider: p.id().to_owned(),
        core: core(p, cred, req),
        capabilities,
    }
}

fn core(p: &dyn Provider, cred: &Credential, req: &CreateRequest) -> Vec<(&'static str, Outcome)> {
    let sb = match p.create(cred, req) {
        Ok(sb) => sb,
        Err(e) => {
            let mut out = vec![("create", Outcome::Fail(e.to_string()))];
            out.extend(
                [
                    "status",
                    "write_file",
                    "exec",
                    "exit_code",
                    "read_file",
                    "destroy",
                ]
                .map(|n| (n, Outcome::Fail("create failed".into()))),
            );
            return out;
        }
    };
    let exec = |cmd: &[&str]| {
        p.exec(cred, &sb, &ExecRequest::new(cmd.iter().copied()))
            .map_err(|e| e.to_string())
    };
    vec![
        ("create", Outcome::Pass),
        (
            "status",
            Outcome::from(settle(p, cred, &sb, State::Running)),
        ),
        (
            "write_file",
            Outcome::from(
                p.write_file(cred, &sb, PATH, TEXT)
                    .map_err(|e| e.to_string()),
            ),
        ),
        (
            "exec",
            Outcome::from(exec(&["cat", PATH]).and_then(|r| {
                expect(r.exit_code == 0 && r.stdout == TEXT, || {
                    format!("exit {}, stdout {:?}", r.exit_code, lossy(&r.stdout))
                })
            })),
        ),
        (
            "exit_code",
            Outcome::from(exec(&["sh", "-c", "echo oops >&2; exit 3"]).and_then(|r| {
                expect(r.exit_code == 3 && r.stderr == b"oops\n", || {
                    format!("exit {}, stderr {:?}", r.exit_code, lossy(&r.stderr))
                })
            })),
        ),
        (
            "read_file",
            Outcome::from(
                p.read_file(cred, &sb, PATH)
                    .map_err(|e| e.to_string())
                    .and_then(|b| expect(b == TEXT, || format!("read {:?}", lossy(&b)))),
            ),
        ),
        ("destroy", Outcome::from(destroy(p, cred, &sb))),
    ]
}

fn check(p: &dyn Provider, cred: &Credential, req: &CreateRequest, c: Capability) -> Outcome {
    match c {
        Capability::PauseResume => Outcome::from(pause_resume(p, cred, req)),
        _ => Outcome::Untested,
    }
}

fn pause_resume(p: &dyn Provider, cred: &Credential, req: &CreateRequest) -> Result<(), String> {
    let sb = p.create(cred, req).map_err(|e| e.to_string())?;
    let run = || {
        settle(p, cred, &sb, State::Running)?;
        p.pause(cred, &sb).map_err(|e| e.to_string())?;
        settle(p, cred, &sb, State::Paused)?;
        p.resume(cred, &sb).map_err(|e| e.to_string())?;
        settle(p, cred, &sb, State::Running)
    };
    let r = run();
    let _ = p.destroy(cred, &sb);
    r
}

fn destroy(p: &dyn Provider, cred: &Credential, sb: &ProviderSandbox) -> Result<(), String> {
    p.destroy(cred, sb).map_err(|e| e.to_string())?;
    match p.status(cred, sb) {
        Ok(State::Gone) | Err(Error::NotFound) => Ok(()),
        Ok(s) => Err(format!("status {s:?} after destroy")),
        Err(e) => Err(e.to_string()),
    }
}

/// Waits up to a minute for the sandbox to reach `want`.
fn settle(
    p: &dyn Provider,
    cred: &Credential,
    sb: &ProviderSandbox,
    want: State,
) -> Result<(), String> {
    let end = Instant::now() + SETTLE;
    loop {
        let s = p.status(cred, sb).map_err(|e| e.to_string())?;
        if s == want {
            return Ok(());
        }
        if Instant::now() > end {
            return Err(format!(
                "still {s:?} after {}s, wanted {want:?}",
                SETTLE.as_secs()
            ));
        }
        sleep(Duration::from_millis(250));
    }
}

fn expect(ok: bool, why: impl FnOnce() -> String) -> Result<(), String> {
    if ok { Ok(()) } else { Err(why()) }
}

fn lossy(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(core: Outcome, pause: Outcome) -> Row {
        Row {
            provider: "x".into(),
            core: vec![("create", Outcome::Pass), ("exec", core)],
            capabilities: vec![
                (Capability::PauseResume, pause),
                (Capability::Gpu, Outcome::Unsupported),
            ],
        }
    }

    #[test]
    fn labels_follow_the_run() {
        assert_eq!(row(Outcome::Pass, Outcome::Pass).label(), Label::Full);
        assert_eq!(
            row(Outcome::Pass, Outcome::Fail("no".into())).label(),
            Label::Core
        );
        assert_eq!(row(Outcome::Pass, Outcome::Untested).label(), Label::Core);
        assert_eq!(
            row(Outcome::Fail("no".into()), Outcome::Pass).label(),
            Label::Experimental
        );
    }

    #[test]
    fn a_row_is_one_json_object_per_provider() {
        let v = row(Outcome::Pass, Outcome::Fail("timed out".into())).to_json();
        assert_eq!(v["label"], "core");
        assert_eq!(v["core"]["exec"], "pass");
        assert_eq!(v["capabilities"]["pause_resume"]["fail"], "timed out");
        assert_eq!(v["capabilities"]["gpu"], "unsupported");
    }
}
