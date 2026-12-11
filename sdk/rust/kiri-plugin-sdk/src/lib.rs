//! Rust SDK for Kiri WebAssembly plugins (`wasm32-unknown-unknown`).
//!
//! Implement a function `fn handle(job: Job) -> Result<Value, String>` and
//! register it with `kiri_plugin_sdk::export_plugin!(handle);`.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "kiri")]
extern "C" {
    fn kiri_call(ptr: i32, len: i32) -> i64;
}

/// Allocate `len` bytes in guest linear memory (used by the Kiri Wasm host).
pub fn alloc(len: i32) -> i32 {
    let mut buf = Vec::<u8>::with_capacity(len.max(0) as usize);
    let ptr = buf.as_mut_ptr();
    std::mem::forget(buf);
    ptr as i32
}

/// Pack a JSON response into guest linear memory for `kiri_handle`.
pub fn pack_json(val: &Value) -> i64 {
    let bytes = serde_json::to_vec(val).unwrap_or_else(|_| b"{\"error\":\"encode failed\"}".to_vec());
    let ptr = alloc(bytes.len() as i32) as *mut u8;
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len()) };
    (((ptr as u32 as u64) << 32) | (bytes.len() as u32 as u64)) as i64
}

/// Parse an incoming job buffer from `kiri_handle(ptr, len)`.
pub fn read_job(ptr: i32, len: i32) -> Result<Job, String> {
    let slice = unsafe { std::slice::from_raw_parts(ptr as *const u8, len.max(0) as usize) };
    serde_json::from_slice(slice).map_err(|e| format!("bad job JSON: {e}"))
}

#[derive(Debug, Clone, Deserialize)]
pub struct Job {
    pub kind: String,
    #[serde(default)]
    pub page: String,
    #[serde(default)]
    pub tab: String,
    #[serde(default)]
    pub fact: String,
    #[serde(default)]
    pub column: String,
    #[serde(default)]
    pub list: String,
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub hook: String,
    #[serde(default, rename = "ref")]
    pub target_ref: String,
    #[serde(default)]
    pub event: String,
    #[serde(default)]
    pub target: Value,
    #[serde(default)]
    pub rows: Vec<Value>,
    #[serde(default)]
    pub values: Value,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub settings: Value,
    #[serde(default)]
    pub data: Value,
    #[serde(default)]
    pub lang: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallError {
    Refused(String),
    Error(String),
}

/// Host calls from the plugin into Kiri (enforced against `kiri-plugin.toml`).
pub mod host {
    use super::*;

    pub fn call(op: &str, args: Value) -> Result<Value, CallError> {
        let frame = serde_json::to_vec(&json!({ "op": op, "args": args }))
            .map_err(|e| CallError::Error(e.to_string()))?;
        #[cfg(target_arch = "wasm32")]
        let packed = unsafe { kiri_call(frame.as_ptr() as i32, frame.len() as i32) } as u64;
        #[cfg(not(target_arch = "wasm32"))]
        let packed: u64 = {
            let _ = frame;
            0
        };
        let ptr = (packed >> 32) as usize as *const u8;
        let len = (packed & 0xFFFF_FFFF) as usize;
        if ptr.is_null() || len == 0 {
            return Err(CallError::Error("empty host reply".into()));
        }
        let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
        let v: Value = serde_json::from_slice(slice).map_err(|e| CallError::Error(e.to_string()))?;
        if let Some(why) = v.get("refused").and_then(Value::as_str) {
            return Err(CallError::Refused(why.to_owned()));
        }
        if let Some(err) = v.get("error").and_then(Value::as_str) {
            return Err(CallError::Error(err.to_owned()));
        }
        Ok(v.get("result").cloned().unwrap_or(Value::Null))
    }

    pub fn set_status(text: &str, tone: &str, lines: Value, buttons: Value) -> Result<(), CallError> {
        call("status.set", json!({ "text": text, "tone": tone, "lines": lines, "buttons": buttons })).map(|_| ())
    }

    pub fn clear_status() -> Result<(), CallError> {
        call("status.set", Value::Null).map(|_| ())
    }

    pub fn set_counts(counts: Value) -> Result<(), CallError> {
        call("counts.set", counts).map(|_| ())
    }

    pub fn notify(text: &str, tone: &str, button: Option<(&str, &str)>) -> Result<(), CallError> {
        let mut args = json!({ "text": text, "tone": tone });
        if let Some((label, go)) = button {
            args["button"] = json!({ "label": label, "go": go });
        }
        call("notify", args).map(|_| ())
    }

    pub fn refresh(place: &str, id: Option<&str>) -> Result<(), CallError> {
        call("refresh", json!({ "place": place, "id": id })).map(|_| ())
    }

    pub fn containers_list() -> Result<Vec<Value>, CallError> {
        Ok(call("containers.list", json!({}))?.as_array().cloned().unwrap_or_default())
    }

    pub fn containers_act(id: &str, action: &str) -> Result<(), CallError> {
        call("containers.act", json!({ "id": id, "do": action })).map(|_| ())
    }

    pub fn images_list() -> Result<Vec<Value>, CallError> {
        Ok(call("images.list", json!({}))?.as_array().cloned().unwrap_or_default())
    }

    pub fn volumes_list() -> Result<Vec<Value>, CallError> {
        Ok(call("volumes.list", json!({}))?.as_array().cloned().unwrap_or_default())
    }

    pub fn networks_list() -> Result<Vec<Value>, CallError> {
        Ok(call("networks.list", json!({}))?.as_array().cloned().unwrap_or_default())
    }

    pub fn builds_list() -> Result<Vec<Value>, CallError> {
        Ok(call("builds.list", json!({}))?.as_array().cloned().unwrap_or_default())
    }

    pub fn pods_list() -> Result<Vec<Value>, CallError> {
        Ok(call("pods.list", json!({}))?.as_array().cloned().unwrap_or_default())
    }

    pub fn services_list() -> Result<Vec<Value>, CallError> {
        Ok(call("services.list", json!({}))?.as_array().cloned().unwrap_or_default())
    }

    pub fn image_inspect(reference: &str) -> Result<Value, CallError> {
        call("image.inspect", json!({ "ref": reference }))
    }

    pub fn volume_inspect(name: &str) -> Result<Value, CallError> {
        call("volume.inspect", json!({ "name": name }))
    }

    pub fn container_http(container: &str, port: u16, method: &str, path: &str, headers: Value, body: Option<&str>) -> Result<Value, CallError> {
        call("container.http", json!({ "container": container, "port": port, "method": method, "path": path, "headers": headers, "body": body }))
    }

    pub fn container_tcp(container: &str, port: u16, send_b64: &str, max_bytes: usize, timeout_ms: u64) -> Result<Value, CallError> {
        call("container.tcp", json!({ "container": container, "port": port, "send_b64": send_b64, "max_bytes": max_bytes, "timeout_ms": timeout_ms }))
    }

    pub fn share_set(target: &str, label: &str, url: &str) -> Result<(), CallError> {
        call("share.set", json!({ "target": target, "label": label, "url": url })).map(|_| ())
    }

    pub fn share_clear(target: &str) -> Result<(), CallError> {
        call("share.clear", json!({ "target": target })).map(|_| ())
    }

    pub fn tunnel_start(container: &str, port: u16, label: &str, url: &str) -> Result<Value, CallError> {
        call("tunnel.start", json!({ "container": container, "port": port, "label": label, "url": url }))
    }

    pub fn tunnel_stop(container: &str) -> Result<(), CallError> {
        call("tunnel.stop", json!({ "container": container })).map(|_| ())
    }

    pub fn store_get(key: &str) -> Result<Value, CallError> {
        Ok(call("store.get", json!({ "key": key }))?.get("value").cloned().unwrap_or(Value::Null))
    }

    pub fn store_set(key: &str, value: Value) -> Result<(), CallError> {
        call("store.set", json!({ "key": key, "value": value })).map(|_| ())
    }

    pub fn settings_get() -> Result<Value, CallError> {
        call("settings.get", json!({}))
    }

    pub fn http_fetch(method: &str, url: &str, headers: Value, body: Option<&str>) -> Result<Value, CallError> {
        call("http.fetch", json!({ "method": method, "url": url, "headers": headers, "body": body }))
    }

    pub fn log(text: &str) -> Result<(), CallError> {
        call("log", json!({ "text": text })).map(|_| ())
    }
}

/// Block builders for `page` and `tab` job results (api/plugins.md §3).
#[derive(Debug, Clone, Serialize)]
pub struct Tile {
    pub k: String,
    pub v: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tone: Option<String>,
}

pub mod block {
    use super::*;

    pub fn h(title: &str, sub: Option<&str>) -> Value {
        match sub {
            Some(s) => json!({ "h": title, "sub": s }),
            None => json!({ "h": title }),
        }
    }

    pub fn text(s: &str) -> Value {
        json!({ "text": s })
    }

    pub fn notice(s: &str, tone: &str, button: Option<(&str, &str)>) -> Value {
        let mut v = json!({ "notice": s, "tone": tone });
        if let Some((label, go)) = button {
            v["button"] = json!({ "label": label, "go": go });
        }
        v
    }

    pub fn tiles(items: Vec<Tile>) -> Value {
        json!({ "tiles": items })
    }

    pub fn facts(pairs: Vec<(&str, Value)>) -> Value {
        json!({ "facts": pairs })
    }

    pub fn table(cols: &[&str], rows: Vec<Value>, right: &[usize], empty: Option<&str>) -> Value {
        let mut t = json!({ "cols": cols, "rows": rows, "right": right });
        if let Some(e) = empty {
            t["empty"] = json!(e);
        }
        json!({ "table": t })
    }

    pub fn log(lines: Vec<String>, follow: bool) -> Value {
        json!({ "log": lines, "follow": follow })
    }

    pub fn buttons(items: Vec<Value>) -> Value {
        json!({ "buttons": items })
    }

    pub fn form(id: &str, fields: Vec<Value>, submit: &str) -> Value {
        json!({ "form": { "id": id, "fields": fields, "submit": submit } })
    }

    pub fn empty(title: &str, text: &str, button: Option<(&str, &str)>) -> Value {
        let mut e = json!({ "title": title, "text": text });
        if let Some((label, go)) = button {
            e["button"] = json!({ "label": label, "go": go });
        }
        json!({ "empty": e })
    }

    pub fn cols(left: Vec<Value>, right: Vec<Value>) -> Value {
        json!({ "cols": [left, right] })
    }
}

/// Typed `go` destination builders (api/plugins.md §2).
pub mod go {
    pub fn page(page_id: &str) -> String {
        format!("page:{page_id}")
    }
    pub fn settings() -> String {
        "settings".into()
    }
    pub fn action(action_id: &str) -> String {
        format!("action:{action_id}")
    }
    /// Navigate to Kiri's Share page filtered to this share-provider plugin.
    pub fn share_provider(plugin_id: &str) -> String {
        format!("view:share:{plugin_id}")
    }
    pub fn view(name: &str) -> String {
        format!("view:{name}")
    }
    pub fn container(id: &str) -> String {
        format!("container:{id}")
    }
    pub fn image(reference: &str) -> String {
        format!("image:{reference}")
    }
    pub fn project(name: &str) -> String {
        format!("project:{name}")
    }
    pub fn url(https_url: &str) -> String {
        format!("url:{https_url}")
    }
}

/// Typed `action` job result builders (toasts, navigation, refresh, modals).
pub mod action {
    use super::*;

    pub fn modal(title: &str, subtitle: Option<&str>, blocks: Vec<Value>) -> Value {
        let mut m = json!({ "title": title, "blocks": blocks });
        if let Some(s) = subtitle {
            m["subtitle"] = json!(s);
        }
        json!({ "modal": m })
    }

    pub fn toast(text: &str, tone: &str) -> Value {
        json!({ "toast": { "text": text, "tone": tone } })
    }

    pub fn toast_and_refresh(text: &str, tone: &str) -> Value {
        json!({ "toast": { "text": text, "tone": tone }, "refresh": true })
    }

    pub fn toast_and_open(text: &str, tone: &str, dest: &str) -> Value {
        json!({ "toast": { "text": text, "tone": tone }, "open": dest })
    }
}

/// Export `kiri_alloc` and `kiri_handle` backed by `$handler: fn(Job) -> Result<Value, String>`.
#[macro_export]
macro_rules! export_plugin {
    ($handler:path) => {
        #[no_mangle]
        pub extern "C" fn kiri_alloc(len: i32) -> i32 {
            $crate::alloc(len)
        }

        #[no_mangle]
        pub extern "C" fn kiri_handle(ptr: i32, len: i32) -> i64 {
            let reply = match $crate::read_job(ptr, len) {
                Ok(job) => match $handler(job) {
                    Ok(result) => serde_json::json!({ "result": result }),
                    Err(error) => serde_json::json!({ "error": error }),
                },
                Err(error) => serde_json::json!({ "error": error }),
            };
            $crate::pack_json(&reply)
        }
    };
}
