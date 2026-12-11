# kiri-plugin-sdk

Rust SDK for building Kiri WebAssembly (`wasm32-unknown-unknown`) plugins.

Documentation: https://developer.runkiri.com/plugins/wasm-sdk/

## Quick start

```toml
[lib]
crate-type = ["cdylib"]

[dependencies]
kiri-plugin-sdk = "0.1.0-alpha.1"
serde_json = "1"
```

```rust
use kiri_plugin_sdk::{Job, export_plugin, host};
use serde_json::{Value, json};

fn handle(job: Job) -> Result<Value, String> {
    if job.kind == "check" {
        let image = job.target_ref.as_str();
        if image.ends_with(":latest") || !image.contains(':') {
            let _ = host::log(&format!("blocked unpinned image: {image}"));
            return Ok(json!({ "answer": "block", "reason": "Pin an explicit image tag or digest." }));
        }
        return Ok(json!({ "answer": "allow" }));
    }
    Ok(json!({}))
}

export_plugin!(handle);
```

Compile with:

```sh
rustup target add wasm32-unknown-unknown
cargo build --target wasm32-unknown-unknown --release
```

## License

Apache-2.0
