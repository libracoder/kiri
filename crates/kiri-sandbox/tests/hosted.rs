//! The conformance suite against the hosted providers, each skipped without its key:
//! `source ~/.kiri-sandbox.env && cargo test -p kiri-sandbox --test hosted -- --nocapture`

use kiri_sandbox::conformance::{self, Label};
use kiri_sandbox::providers::{Bridge, Daytona, E2b, Vercel};
use kiri_sandbox::{CreateRequest, Credential, Provider};

fn var(k: &str) -> String {
    std::env::var(k).unwrap_or_default()
}

fn run(p: &dyn Provider, key_var: &str) {
    let key = var(key_var);
    if key.is_empty() {
        eprintln!("skipped: {key_var} is not set");
        return;
    }
    let row = conformance::run(p, &Credential::new(key), &CreateRequest::default());
    println!("{}", serde_json::to_string_pretty(&row.to_json()).unwrap());
    assert_ne!(row.label(), Label::Experimental, "{:#?}", row.core);
}

#[test]
fn e2b_passes_the_core_checks() {
    run(&E2b::default(), "KIRI_SANDBOX_E2B_KEY");
}

#[test]
fn daytona_passes_the_core_checks() {
    run(&Daytona::default(), "KIRI_SANDBOX_DAYTONA_KEY");
}

#[test]
fn vercel_passes_the_core_checks() {
    run(
        &Vercel::new(
            var("KIRI_SANDBOX_VERCEL_TEAM"),
            var("KIRI_SANDBOX_VERCEL_PROJECT"),
        ),
        "KIRI_SANDBOX_VERCEL_KEY",
    );
}

#[test]
fn modal_passes_the_core_checks() {
    run(
        &Bridge::modal(var("KIRI_SANDBOX_MODAL_URL")),
        "KIRI_SANDBOX_MODAL_KEY",
    );
}

#[test]
fn cloudflare_passes_the_core_checks() {
    run(
        &Bridge::cloudflare(var("KIRI_SANDBOX_CLOUDFLARE_URL")),
        "KIRI_SANDBOX_CLOUDFLARE_KEY",
    );
}
