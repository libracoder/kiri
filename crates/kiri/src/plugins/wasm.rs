//! WebAssembly plugin runtime powered by Wasmtime (api/plugins.md §2).
//!
//! Guest ABI (works from Rust `wasm32-unknown-unknown`, Go, Zig, AssemblyScript, C):
//! - Exports:
//!   - `memory`: linear memory
//!   - `kiri_alloc(len: i32) -> i32`: allocate `len` bytes in linear memory
//!   - `kiri_handle(ptr: i32, len: i32) -> i64`: handle UTF-8 JSON job, return
//!     packed `(out_ptr << 32) | out_len` pointing to UTF-8 JSON answer
//!     (`{"result":...}` or `{"error":"..."}`).
//! - Imports (module `"kiri"`):
//!   - `kiri_call(ptr: i32, len: i32) -> i64`: pass UTF-8 JSON
//!     `{"op":"...","args":{...}}`, host enforces permissions and returns packed
//!     `(res_ptr << 32) | res_len` allocated via `kiri_alloc`.

use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use serde_json::{Value, json};
use wasmtime::{Caller, Config, Engine, Linker, Module, Store, StoreLimits, StoreLimitsBuilder, Trap};

use super::runtime::{CallHandler, CallReply};

const EPOCH_TICK_MS: u64 = 50;
const MAX_FRAME_BYTES: usize = 16 << 20;

fn shared_engine() -> Result<&'static Engine, String> {
    static ENGINE: OnceLock<Result<Engine, String>> = OnceLock::new();
    ENGINE
        .get_or_init(|| {
            let mut cfg = Config::new();
            cfg.epoch_interruption(true);
            let engine = Engine::new(&cfg).map_err(|e| format!("wasmtime init failed: {e}"))?;
            // One lightweight ticker thread drives timeouts for all Wasm plugins.
            let ticker = engine.clone();
            std::thread::Builder::new()
                .name("kiri-wasm-epoch".into())
                .spawn(move || loop {
                    std::thread::sleep(Duration::from_millis(EPOCH_TICK_MS));
                    ticker.increment_epoch();
                })
                .ok();
            Ok(engine)
        })
        .as_ref()
        .map_err(Clone::clone)
}

const MAX_WASM_BYTES: usize = 16 << 20;
const MAX_HOST_CALLS_PER_JOB: usize = 64;

struct WasmState {
    limits: StoreLimits,
    on_call: CallHandler,
    calls: usize,
    deadline: std::time::Instant,
}

/// A compiled WebAssembly plugin module, ready to execute jobs in milliseconds.
pub struct WasmPlugin {
    module: Module,
    memory_limit: u64,
}

impl WasmPlugin {
    pub fn load(wasm_path: &Path, memory_limit: u64) -> Result<Self, String> {
        let engine = shared_engine()?;
        let meta = std::fs::symlink_metadata(wasm_path)
            .map_err(|e| format!("can't stat {}: {e}", wasm_path.display()))?;
        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
            return Err("wasm file must be a regular file, not a symlink".into());
        }
        if meta.len() > MAX_WASM_BYTES as u64 {
            return Err("wasm module exceeds 16 MB limit".into());
        }
        let bytes = std::fs::read(wasm_path).map_err(|e| format!("can't read {}: {e}", wasm_path.display()))?;
        let module = Module::new(engine, &bytes).map_err(|e| format!("invalid wasm module: {e}"))?;
        Ok(Self { module, memory_limit })
    }

    pub fn run_job(&self, job: &Value, timeout: Duration, on_call: CallHandler) -> Result<Value, String> {
        let engine = shared_engine()?;
        let limits = StoreLimitsBuilder::new()
            .memory_size(self.memory_limit as usize)
            .table_elements(10_000)
            .instances(4)
            .tables(4)
            .memories(1)
            .trap_on_grow_failure(true)
            .build();
        let deadline = std::time::Instant::now() + timeout;
        let mut store = Store::new(engine, WasmState { limits, on_call, calls: 0, deadline });
        store.limiter(|s| &mut s.limits);

        let ticks = (timeout.as_millis() as u64 / EPOCH_TICK_MS).max(1);
        store.set_epoch_deadline(ticks);

        let mut linker = Linker::<WasmState>::new(engine);
        linker
            .func_wrap("kiri", "kiri_call", |mut caller: Caller<'_, WasmState>, ptr: i32, len: i32| -> i64 {
                if std::time::Instant::now() >= caller.data().deadline {
                    return write_guest_json(&mut caller, &json!({"error": "plugin job timed out"}));
                }
                if caller.data().calls >= MAX_HOST_CALLS_PER_JOB {
                    return write_guest_json(&mut caller, &json!({"error": "host call limit exceeded for this job"}));
                }
                caller.data_mut().calls += 1;
                let req_bytes = match read_guest_bytes(&mut caller, ptr, len) {
                    Ok(b) => b,
                    Err(e) => return write_guest_json(&mut caller, &json!({"error": e})),
                };
                let frame = match serde_json::from_slice::<Value>(&req_bytes) {
                    Ok(v) => {
                        let op = v["op"].as_str().unwrap_or("");
                        let args = v.get("args").cloned().unwrap_or_else(|| json!({}));
                        let handler = caller.data().on_call.clone();
                        match handler(op, &args) {
                            CallReply::Result(r) => json!({ "result": r }),
                            CallReply::Refused(why) => json!({ "refused": why }),
                            CallReply::Error(err) => json!({ "error": err }),
                        }
                    }
                    Err(e) => json!({ "error": format!("bad call JSON: {e}") }),
                };
                write_guest_json(&mut caller, &frame)
            })
            .map_err(|e| format!("wasm linker error: {e}"))?;

        let instance = linker
            .instantiate(&mut store, &self.module)
            .map_err(|e| format!("wasm instantiate failed: {e}"))?;

        let memory = instance
            .get_memory(&mut store, "memory")
            .ok_or_else(|| "wasm plugin must export `memory`".to_owned())?;
        let alloc = instance
            .get_typed_func::<i32, i32>(&mut store, "kiri_alloc")
            .map_err(|_| "wasm plugin must export `kiri_alloc(i32) -> i32`".to_owned())?;
        let handle = instance
            .get_typed_func::<(i32, i32), i64>(&mut store, "kiri_handle")
            .map_err(|_| "wasm plugin must export `kiri_handle(i32, i32) -> i64`".to_owned())?;

        let job_bytes = serde_json::to_vec(job).map_err(|e| format!("failed to encode job: {e}"))?;
        let in_len = i32::try_from(job_bytes.len()).map_err(|_| "job too large".to_owned())?;
        let in_ptr = alloc
            .call(&mut store, in_len)
            .map_err(|e| map_trap(e, timeout))?;
        if in_ptr <= 0 {
            return Err("wasm kiri_alloc returned null pointer".into());
        }
        memory
            .write(&mut store, in_ptr as usize, &job_bytes)
            .map_err(|e| format!("wasm memory write failed: {e}"))?;

        let packed = handle
            .call(&mut store, (in_ptr, in_len))
            .map_err(|e| map_trap(e, timeout))?;
        let (out_ptr, out_len) = unpack(packed);
        if out_len > MAX_FRAME_BYTES {
            return Err("wasm plugin answer exceeds size limit".into());
        }
        if out_ptr.checked_add(out_len).is_none_or(|end| end > memory.data_size(&store)) {
            return Err("wasm plugin answer out of memory bounds".into());
        }
        let mut out_bytes = vec![0u8; out_len];
        memory
            .read(&store, out_ptr, &mut out_bytes)
            .map_err(|e| format!("wasm memory read failed: {e}"))?;

        let val: Value = serde_json::from_slice(&out_bytes).map_err(|e| format!("invalid JSON from wasm plugin: {e}"))?;
        if let Some(err) = val.get("error").and_then(Value::as_str) {
            Err(err.to_owned())
        } else {
            Ok(val.get("result").cloned().unwrap_or(Value::Null))
        }
    }
}

fn unpack(packed: i64) -> (usize, usize) {
    let u = packed as u64;
    ((u >> 32) as usize, (u & 0xFFFF_FFFF) as usize)
}

fn pack(ptr: i32, len: i32) -> i64 {
    (((ptr as u32 as u64) << 32) | (len as u32 as u64)) as i64
}

fn read_guest_bytes(caller: &mut Caller<'_, WasmState>, ptr: i32, len: i32) -> Result<Vec<u8>, String> {
    if ptr <= 0 || len < 0 || (len as usize) > MAX_FRAME_BYTES {
        return Err("invalid guest buffer".into());
    }
    let Some(mem) = caller.get_export("memory").and_then(|e| e.into_memory()) else {
        return Err("guest missing memory export".into());
    };
    let (p, l) = (ptr as usize, len as usize);
    if p.checked_add(l).is_none_or(|end| end > mem.data_size(&*caller)) {
        return Err("guest buffer out of bounds".into());
    }
    let mut buf = vec![0u8; l];
    mem.read(&*caller, p, &mut buf).map_err(|e| format!("memory read failed: {e}"))?;
    Ok(buf)
}

fn write_guest_json(caller: &mut Caller<'_, WasmState>, val: &Value) -> i64 {
    let Ok(bytes) = serde_json::to_vec(val) else { return 0 };
    let Ok(len) = i32::try_from(bytes.len()) else { return 0 };
    let Some(alloc_fn) = caller.get_export("kiri_alloc").and_then(|e| e.into_func()) else { return 0 };
    let Ok(alloc) = alloc_fn.typed::<i32, i32>(&*caller) else { return 0 };
    let Ok(ptr) = alloc.call(&mut *caller, len) else { return 0 };
    if ptr <= 0 {
        return 0;
    }
    let Some(mem) = caller.get_export("memory").and_then(|e| e.into_memory()) else { return 0 };
    if mem.write(&mut *caller, ptr as usize, &bytes).is_err() {
        return 0;
    }
    pack(ptr, len)
}

fn map_trap(err: wasmtime::Error, timeout: Duration) -> String {
    if err.downcast_ref::<Trap>() == Some(&Trap::Interrupt) {
        format!("plugin timed out after {}s", timeout.as_secs())
    } else {
        format!("wasm plugin trapped: {err}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn boundary6_wasm_rejects_symlinks_and_oversized_files() {
        let dir = std::env::temp_dir().join(format!("kiri-wasm-sec-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let real = dir.join("real.wasm");
        std::fs::write(&real, b"\0asm\x01\0\0\0").unwrap();
        #[cfg(unix)]
        {
            let link = dir.join("link.wasm");
            std::os::unix::fs::symlink(&real, &link).unwrap();
            let err = WasmPlugin::load(&link, 16 << 20).err().expect("symlink must be rejected");
            assert!(err.contains("symlink"), "got: {err}");
        }

        let big = dir.join("big.wasm");
        let f = std::fs::File::create(&big).unwrap();
        f.set_len((MAX_WASM_BYTES + 1) as u64).unwrap();
        let err = WasmPlugin::load(&big, 16 << 20).err().expect("oversized wasm must be rejected");
        assert!(err.contains("16 MB"), "got: {err}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn boundary6_wasm_epoch_interrupts_infinite_loop() {
        // Minimal valid Wasm module:
        //   (memory (export "memory") 1)
        //   (func (export "kiri_alloc") (param i32) (result i32) (i32.const 64))
        //   (func (export "kiri_handle") (param i32 i32) (result i64) (loop (br 0)) (i64.const 0))
        #[rustfmt::skip]
        let wasm: &[u8] = &[
            0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, // magic + v1
            // Type section: 0: (i32)->(i32), 1: (i32,i32)->(i64)
            0x01, 0x0c, 0x02,
                0x60, 0x01, 0x7f, 0x01, 0x7f,
                0x60, 0x02, 0x7f, 0x7f, 0x01, 0x7e,
            // Function section: func 0 -> type 0, func 1 -> type 1
            0x03, 0x03, 0x02, 0x00, 0x01,
            // Memory section: 1 memory, min 1 page
            0x05, 0x03, 0x01, 0x00, 0x01,
            // Export section: memory, kiri_alloc, kiri_handle
            0x07, 0x25, 0x03,
                0x06, b'm', b'e', b'm', b'o', b'r', b'y', 0x02, 0x00,
                0x0a, b'k', b'i', b'r', b'i', b'_', b'a', b'l', b'l', b'o', b'c', 0x00, 0x00,
                0x0b, b'k', b'i', b'r', b'i', b'_', b'h', b'a', b'n', b'd', b'l', b'e', 0x00, 0x01,
            // Code section:
            //   func 0: i32.const 32; end
            //   func 1: loop (void); br 0; end; i64.const 0; end
            0x0a, 0x10, 0x02,
                0x04, 0x00, 0x41, 0x20, 0x0b,
                0x09, 0x00, 0x03, 0x40, 0x0c, 0x00, 0x0b, 0x42, 0x00, 0x0b,
        ];
        let dir = std::env::temp_dir().join(format!("kiri-wasm-loop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("loop.wasm");
        std::fs::write(&path, wasm).unwrap();

        let plugin = WasmPlugin::load(&path, 8 << 20).expect("valid wasm should load");
        let start = std::time::Instant::now();
        let res = plugin.run_job(
            &json!({"kind": "page"}),
            Duration::from_millis(150),
            Arc::new(|_, _| CallReply::Result(json!({}))),
        );
        let elapsed = start.elapsed();
        let err = res.expect_err("infinite loop must time out");
        assert!(err.contains("timed out"), "expected timeout error, got: {err}");
        assert!(elapsed < Duration::from_secs(3), "epoch interrupt took too long: {elapsed:?}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn boundary6_wasm_memory_cap_traps_oversized_allocation() {
        // Minimal valid Wasm module requesting 1024 pages (64 MB) while cap is 1 MB
        #[rustfmt::skip]
        let wasm: &[u8] = &[
            0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00,
            0x05, 0x04, 0x01, 0x00, 0x80, 0x08, // min = 1024 pages (LEB128: 0x80 0x08)
            0x07, 0x0a, 0x01, 0x06, b'm', b'e', b'm', b'o', b'r', b'y', 0x02, 0x00,
        ];
        let dir = std::env::temp_dir().join(format!("kiri-wasm-mem-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bigmem.wasm");
        std::fs::write(&path, wasm).unwrap();

        let plugin = WasmPlugin::load(&path, 1 << 20).expect("module compiles");
        let err = plugin
            .run_job(&json!({}), Duration::from_secs(1), Arc::new(|_, _| CallReply::Result(json!({}))))
            .expect_err("64 MB memory under 1 MB cap must fail instantiation");
        assert!(err.contains("instantiate") || err.contains("memory"), "got: {err}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
