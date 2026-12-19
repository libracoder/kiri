//! The conformance suite against a Docker Engine API socket, Kiri's included:
//! `KIRI_SANDBOX_DOCKER_SOCKET=~/.kiri-dev/run/docker.sock cargo test -p kiri-sandbox --test docker -- --nocapture`

#![cfg(unix)]

use kiri_sandbox::conformance::{self, Label};
use kiri_sandbox::providers::Docker;
use kiri_sandbox::{CreateRequest, Credential};

#[test]
fn docker_passes_the_core_checks() {
    let Some(socket) = std::env::var_os("KIRI_SANDBOX_DOCKER_SOCKET") else {
        eprintln!("skipped: KIRI_SANDBOX_DOCKER_SOCKET is not set");
        return;
    };
    let row = conformance::run(
        &Docker::new(socket),
        &Credential::default(),
        &CreateRequest::default(),
    );
    println!("{}", serde_json::to_string_pretty(&row.to_json()).unwrap());
    assert_ne!(row.label(), Label::Experimental, "{:#?}", row.core);
}
