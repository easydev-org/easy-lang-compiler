//! In-process WASM language-plugin execution via the vendored `wasmi` interpreter.
//!
//! This is the real engine behind [`crate::wasm::WasmPlugin`]. A plugin module exports
//! `easy_abi() -> i32`, `easy_check(len: i32) -> i32`, `easy_lower(len: i32) -> i32`, and an
//! exported linear `memory`. The host writes source bytes at [`crate::wasm::SRC_BASE`], calls the
//! entry, and (for `easy_lower`) reads the returned length-worth of bytes from `OUT_BASE`.
//!
//! `wasmi` is `#![no_std]` (with `alloc`), so this compiles for the host AND for wasm targets; the
//! engine is only ever *used* on the host that loads plugin bytes.

use alloc::vec::Vec;
use crate::wasm::WasmError;
use wasmi::{Engine, Module, Store, Linker, Memory};

type HostState = ();

/// Build a store + instance for `bytes`, copy `src` into SRC_BASE, call `entry(SRC len) -> i32`.
fn instantiate(bytes: &[u8], src: &[u8], entry: &str) -> Result<(Store<HostState>, wasmi::Instance, Memory), WasmError> {
    let engine = Engine::default();
    let module = Module::new(&engine, bytes).map_err(|e| WasmError(alloc::format!("parse: {}", e)))?;
    let mut store: Store<HostState> = Store::new(&engine, ());
    let linker = <Linker<HostState>>::new(&engine);
    let instance = linker.instantiate_and_start(&mut store, &module)
        .map_err(|e| WasmError(alloc::format!("instantiate: {}", e)))?;
    let memory = instance.get_memory(&store, "memory")
        .ok_or_else(|| WasmError("plugin has no exported linear `memory`".into()))?;
    // Grow memory so SRC, OUT, the allocator arena (>=13MiB) and output all fit.
    // Reserve out to OUT_BASE + 4MiB of output headroom.
    let need = (crate::wasm::SRC_BASE + src.len()).max(crate::wasm::OUT_BASE + 1024 * 1024);
    let have = memory.data(&store).len();
    if need > have {
        let extra_pages = ((need - have) + 0xffff) / 0x10000;
        memory.grow(&mut store, extra_pages as u64)
            .map_err(|e| WasmError(alloc::format!("memory.grow: {}", e)))?;
    }
    memory.write(&mut store, crate::wasm::SRC_BASE, src)
        .map_err(|e| WasmError(alloc::format!("write src: {}", e)))?;
    Ok((store, instance, memory))
}

/// Run `entry(src.len())` and return its i32 result (no output readback).
pub fn run(bytes: &[u8], src: &[u8], entry: &str, _lower: bool) -> Result<i32, WasmError> {
    let (mut store, instance, _mem) = instantiate(bytes, src, entry)?;
    let f = instance.get_typed_func::<i32, i32>(&store, entry)
        .map_err(|e| WasmError(alloc::format!("export `{}`: {}", entry, e)))?;
    f.call(&mut store, src.len() as i32)
        .map_err(|e| WasmError(alloc::format!("call `{}`: {}", entry, e)))
}

/// Run `entry(src.len())` and return (result len, bytes read from OUT_BASE..OUT_BASE+len).
pub fn run_lower(bytes: &[u8], src: &[u8], out_base: usize, entry: &str) -> Result<(i32, Vec<u8>), WasmError> {
    let (mut store, instance, mem) = instantiate(bytes, src, entry)?;
    let f = instance.get_typed_func::<i32, i32>(&store, entry)
        .map_err(|e| WasmError(alloc::format!("export `{}`: {}", entry, e)))?;
    let ret = f.call(&mut store, src.len() as i32)
        .map_err(|e| WasmError(alloc::format!("call `{}`: {}", entry, e)))?;
    let data = mem.data(&store);
    let mut out = Vec::new();
    if ret > 0 {
        let len = ret as usize;
        let end = out_base + len;
        if end <= data.len() { out.extend_from_slice(&data[out_base..end]); }
    }
    Ok((ret, out))
}

/// Run the plugin's zero-argument `easy_targets() -> i32` export (returns the target bitmask).
pub fn run_targets(bytes: &[u8]) -> Result<i32, WasmError> {
    let (mut store, instance, _mem) = instantiate(bytes, b"", "easy_targets")?;
    let f = instance.get_typed_func::<(), i32>(&store, "easy_targets")
        .map_err(|e| WasmError(alloc::format!("export `easy_targets`: {}", e)))?;
    f.call(&mut store, ()).map_err(|e| WasmError(alloc::format!("call `easy_targets`: {}", e)))
}
