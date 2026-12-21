//! WASM language-plugin **interface** (execution backend: `wasmi`).
//!
//! We deliberately do **not** hand-write a WebAssembly interpreter. A correct engine (control
//! flow, floats, bulk-memory, SIMD, saturating conversions …) is large, subtle, mature work —
//! reimplementing it would only ever run a toy subset. Instead this module is a thin seam:
//!
//!   * it keeps the plugin **ABI** (all over linear memory, our own format — no C structs),
//!   * it validates a `.wasm` module structurally (magic, version, the `easy_*` exports),
//!   * `WasmPlugin::check/lower` **execute** the module via the vendored `wasmi` interpreter
//!     (`src/wasm_engine.rs`), so a plugin's `easy_check`/`easy_lower` really run.
//!
//! `wasmi` (2.x, `#![no_std]` + `alloc`) is vendored, so the whole compiler lib still builds for
//! `wasm32` and `x86_64-none`. Structural validation still works without instantiating the module.
//!
//! ## Plugin ABI (unchanged; all over linear memory — our own format)
//!   * `easy_abi() -> i32`                must return [`PLUGIN_ABI`]
//!   * `easy_check(src_len: i32) -> i32`  0 = ok, non-zero = rejected
//!   * `easy_lower(src_len: i32) -> i32`  returns IR byte length; plugin wrote IR text at
//!                                        [`OUT_BASE`]
//! The host writes source bytes at [`SRC_BASE`]. The lowered text is the shared mini-IR syntax
//! (our own format), compiled by the normal pipeline.

use alloc::string::String;
use alloc::vec::Vec;

/// Target bitmask matching the SDK `TARGET_*` constants (all targets).
pub const TARGET_ALL_HOST: u32 = (1 << 6) - 1;

/// ABI version a wasm plugin must report. Bump on any change to the serialized
/// `ssa::Program`/`Inst` postcard schema (so a stale plugin fails loud, not silent).
pub const PLUGIN_ABI: i32 = 4;
/// Where the host places the source bytes in plugin memory.
pub const SRC_BASE: usize = 8 * 1024 * 1024; // 8 MiB: above plugin static data / allocator arena
/// Where the plugin must write lowered IR text.
pub const OUT_BASE: usize = 12 * 1024 * 1024; // 12 MiB: output region, above SRC

/// Human-readable marker of the execution backend state (surfaced in `--plugins`).
pub const ENGINE: &str = "wasmi (in-process interpreter)";

/// The actionable message returned when a plugin is exercised without an engine.
pub const ENGINE_UNAVAILABLE: &str =
    "wasm execution engine unavailable: wire the `wasmi` backend (not in the offline vendor set)";

#[derive(Clone, Debug)]
pub struct WasmError(pub String);
impl core::fmt::Display for WasmError { fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { write!(f, "wasm: {}", self.0) } }

// ---------------- Structural validation (no execution) ----------------

fn read_u32(b: &[u8], p: &mut usize) -> Result<u32, WasmError> {
    let mut r = 0u32; let mut s = 0;
    loop {
        let byte = *b.get(*p).ok_or_else(|| WasmError("eof in uleb".into()))?; *p += 1;
        r |= ((byte & 0x7f) as u32) << s;
        if byte & 0x80 == 0 { break; }
        s += 7;
        if s > 35 { return Err(WasmError("uleb too long".into())); }
    }
    Ok(r)
}

/// The names a module exports (parsed from the export section only — cheap, no execution).
pub fn export_names(bytes: &[u8]) -> Result<Vec<String>, WasmError> {
    if bytes.len() < 8 || &bytes[0..4] != b"\0asm" { return Err(WasmError("not a wasm module (bad magic)".into())); }
    if bytes[4..8] != [1, 0, 0, 0] { return Err(WasmError("unsupported wasm version".into())); }
    let mut names = Vec::new();
    let mut p = 8;
    while p < bytes.len() {
        let id = bytes[p]; p += 1;
        let size = read_u32(bytes, &mut p)? as usize;
        let end = p + size;
        if end > bytes.len() { return Err(WasmError("section overruns module".into())); }
        if id == 7 {
            let sec = &bytes[p..end];
            let mut q = 0usize;
            let n = read_u32(sec, &mut q)?;
            for _ in 0..n {
                let len = read_u32(sec, &mut q)? as usize;
                if q + len > sec.len() { return Err(WasmError("export name overruns".into())); }
                names.push(String::from_utf8_lossy(&sec[q..q + len]).into_owned()); q += len;
                q += 1;                       // kind
                let _idx = read_u32(sec, &mut q)?; // index
            }
        }
        p = end;
    }
    Ok(names)
}

/// Validate that `bytes` is a wasm module exporting the plugin ABI entry points.
pub fn validate_plugin(bytes: &[u8]) -> Result<Vec<String>, WasmError> {
    let names = export_names(bytes)?;
    for need in ["easy_abi", "easy_check", "easy_lower"] {
        if !names.iter().any(|n| n == need) {
            return Err(WasmError(alloc::format!("plugin missing export `{}`", need)));
        }
    }
    Ok(names)
}

// ---------------- Plugin handle (execution delegates to wasmi) ----------------

/// A structurally-validated wasm language plugin. `check`/`lower` run the module via the
/// `wasmi` backend (`crate::wasm_engine`) — a real in-process interpreter.
pub struct WasmPlugin {
    pub name: String,
    pub ext: String,
    bytes: Vec<u8>,
    exports: Vec<String>,
    /// Target bitmask from the plugin's `easy_targets()` export (all targets when absent).
    pub targets: u32,
}

impl WasmPlugin {
    /// Load and structurally validate a wasm plugin (magic, version, `easy_*` exports).
    /// This does not require an execution engine.
    pub fn load(bytes: &[u8], name: &str, ext: &str) -> Result<WasmPlugin, WasmError> {
        let exports = validate_plugin(bytes)?;
        let mut p = WasmPlugin { name: String::from(name), ext: String::from(ext), bytes: bytes.to_vec(), exports, targets: TARGET_ALL_HOST };
        // Verify the plugin's ABI version matches ours (layout/SRC/OUT conventions). Our own
        // hand-assembled test module reports via easy_abi; a real SDK plugin always does.
        if p.exports.iter().any(|n| n == "easy_abi") {
            if let Ok(v) = crate::wasm_engine::run(&p.bytes, b"", "easy_abi", false) {
                if v > 0 && v != PLUGIN_ABI {
                    return Err(WasmError(alloc::format!("plugin `{}` ABI {} != host {}", name, v, PLUGIN_ABI)));
                }
            }
        }
        if p.exports.iter().any(|n| n == "easy_targets") {
            if let Ok(v) = crate::wasm_engine::run_targets(&p.bytes) {
                if v > 0 { p.targets = v as u32; }
            }
        }
        Ok(p)
    }

    /// The module's export names (so callers can introspect without an engine).
    pub fn exports(&self) -> &[String] { &self.exports }

    /// Run `easy_check(src)` in a fresh wasmi instance. Ok(()) when the plugin accepts (returns 0).
    pub fn check(&self, src: &str) -> Result<(), WasmError> {
        let r = crate::wasm_engine::run(self.bytes.as_slice(), src.as_bytes(), "easy_check", false)?;
        // `easy_check` returns 0 for accept; any non-zero (positive `reject()`=1, or negative) is a
        // rejection. (Previously only `r < 0` was treated as error, so a plugin rejecting with the
        // documented `reject()==1` was silently accepted.)
        if r != 0 { return Err(WasmError(alloc::format!("plugin `{}` rejected the program", self.name))); }
        Ok(())
    }

    /// Run `easy_lower(src)`; return the IR text the plugin wrote to OUT_BASE..OUT_BASE+len.
    pub fn lower(&self, src: &str) -> Result<String, WasmError> {
        let (r, bytes) = crate::wasm_engine::run_lower(self.bytes.as_slice(), src.as_bytes(), OUT_BASE, "easy_lower")?;
        if r < 0 { return Err(WasmError(alloc::format!("plugin `{}` rejected the program", self.name))); }
        let len = r as usize;
        if bytes.len() < len { return Err(WasmError("plugin wrote past its output buffer".into())); }
        core::str::from_utf8(&bytes[..len]).map(|s| alloc::string::String::from(s))
            .map_err(|_| WasmError("plugin output is not valid UTF-8".into()))
    }

    /// Run the optional semantic-analysis export `easy_analyze(src)` (returns a JSON document
    /// describing inferred types for declarations, locals and lambdas). `None` when the plugin
    /// does not export it.
    pub fn analyze(&self, src: &str) -> Result<Option<String>, WasmError> {
        if !self.exports.iter().any(|n| n == "easy_analyze") { return Ok(None); }
        let (r, bytes) = crate::wasm_engine::run_lower(self.bytes.as_slice(), src.as_bytes(), OUT_BASE, "easy_analyze")?;
        if r < 0 { return Err(WasmError(alloc::format!("plugin `{}` rejected the program", self.name))); }
        let len = r as usize;
        if bytes.len() < len { return Err(WasmError("plugin wrote past its output buffer".into())); }
        core::str::from_utf8(&bytes[..len]).map(|s| alloc::string::String::from(s)).map(Some)
            .map_err(|_| WasmError("plugin analysis output is not valid UTF-8".into()))
    }

    /// Try the plugin's `easy_lower_program` (serialized `ssa::Program`). Returns `None` when the
    /// plugin does not export it or returns 0 (meaning "use IR text instead").
    pub fn lower_program(&self, src: &str) -> Result<Option<crate::ssa::Program>, WasmError> {
        if !self.exports.iter().any(|n| n == "easy_lower_program") { return Ok(None); }
        let (r, bytes) = crate::wasm_engine::run_lower(self.bytes.as_slice(), src.as_bytes(), OUT_BASE, "easy_lower_program")?;
        if r < 0 { return Err(WasmError(alloc::format!("plugin `{}` rejected the program", self.name))); }
        if r == 0 { return Ok(None); } // plugin opts out
        let len = r as usize;
        if bytes.len() < len { return Err(WasmError("plugin wrote past its output buffer".into())); }
        crate::ssa::Program::decode(&bytes[..len]).map(Some).map_err(|e| WasmError(e))
    }
}

/// A [`crate::plugin::Language`] backed by a wasm module. Structural load works now; execution
/// runs on the wired engine. Its lowered IR
/// compiles through the normal shared pipeline.
pub struct WasmLangPlugin {
    wasm: WasmPlugin,
    policy: crate::managed::GcPolicy,
}

impl WasmLangPlugin {
    pub fn load(bytes: &[u8], name: &str, ext: &str, policy: crate::managed::GcPolicy) -> Result<Self, WasmError> {
        Ok(WasmLangPlugin { wasm: WasmPlugin::load(bytes, name, ext)?, policy })
    }
}

impl crate::plugin::Language for WasmLangPlugin {
    fn id(&self) -> &str { self.wasm.name.as_str() }
    fn supported_outputs(&self) -> alloc::vec::Vec<crate::plugin::Target> {
        crate::plugin::Target::from_bits(self.wasm.targets)
    }
    fn ext(&self) -> &str { self.wasm.ext.as_str() }
    fn runtime(&self) -> crate::plugin::RuntimeSpec {
        crate::plugin::RuntimeSpec { gc: self.policy, kind: crate::plugin::ExecKind::SharedIr }
    }
    fn check(&self, src: &str) -> Result<(), crate::plugin::LangError> {
        self.wasm.check(src).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::TypeCheck, alloc::format!("{}", e)))
    }
    fn lower(&self, src: &str) -> Result<crate::ssa::Program, crate::plugin::LangError> {
        // Prefer a serialized Program (a full frontend shipped as wasm); else parse IR text.
        if let Some(prog) = self.wasm.lower_program(src).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::Lower, alloc::format!("{}", e)))? {
            return Ok(prog);
        }
        let ir_text = self.wasm.lower(src).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::Lower, alloc::format!("{}", e)))?;
        crate::lang0005::compile_program(&ir_text, &crate::lang0005::Dialect { print_kw: "print" })
            .map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::Lower, e))
    }
    fn lower_ssa(&self, src: &str) -> Result<crate::ssa::Program, crate::plugin::LangError> {
        // Wasm plugins produce the canonical SSA Program (via `lower`, which prefers the
        // serialized-Program export). `--plugin-run` and the registry use this path.
        self.lower(src)
    }
    fn analyze(&self, src: &str) -> Result<Option<alloc::string::String>, crate::plugin::LangError> {
        self.wasm.analyze(src).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::TypeCheck, alloc::format!("{}", e)))
    }
}

#[cfg(test)]
mod engine_tests {
    use super::*;

    /// Hand-assemble a minimal VALID wasm module that:
    ///   * exports a linear `memory` (1 page),
    ///   * exports `easy_abi() -> i32` = 1,
    ///   * exports `easy_check(len:i32) -> i32` = 0,
    ///   * exports `easy_lower(len:i32) -> i32` that writes the fixed bytes `func main() { print(7) }`
    ///     to the OUT region and returns the length.
    /// This exercises the real wasmi engine without any external file or toolchain.
    fn tiny_plugin() -> alloc::vec::Vec<u8> {
        fn uleb(mut v: u32, out: &mut alloc::vec::Vec<u8>) { loop { let mut b = (v & 0x7f) as u8; v >>= 7; if v != 0 { b |= 0x80; } out.push(b); if v == 0 { break; } } }
        fn name(n: &str, out: &mut alloc::vec::Vec<u8>) { uleb(n.len() as u32, out); out.extend_from_slice(n.as_bytes()); }
        fn sleb(mut v: i64, out: &mut alloc::vec::Vec<u8>) { loop { let mut b = (v & 0x7f) as u8; v >>= 7; let done = (v == 0 && b & 0x40 == 0) || (v == -1 && b & 0x40 != 0); if !done { b |= 0x80; } out.push(b); if done { break; } } }
        let mut m = alloc::vec::Vec::new();
        m.extend_from_slice(b"\0asm"); m.extend_from_slice(&[1, 0, 0, 0]);
        // type section: 3 types
        //  [0] () -> i32
        //  [1] (i32) -> i32
        let mut ty = alloc::vec::Vec::new(); uleb(2, &mut ty);
        ty.push(0x60); uleb(0, &mut ty); uleb(1, &mut ty); ty.push(0x7f);          // () -> i32
        ty.push(0x60); uleb(1, &mut ty); ty.push(0x7f); uleb(1, &mut ty); ty.push(0x7f); // (i32) -> i32
        m.push(1); uleb(ty.len() as u32, &mut m); m.extend_from_slice(&ty);
        // function section: 3 funcs, types [0,1,1]
        let mut fs = alloc::vec::Vec::new(); uleb(3, &mut fs); uleb(0, &mut fs); uleb(1, &mut fs); uleb(1, &mut fs);
        m.push(3); uleb(fs.len() as u32, &mut m); m.extend_from_slice(&fs);
        // memory section: 1 memory, min 1
        let mut ms = alloc::vec::Vec::new(); uleb(1, &mut ms); ms.push(0x00); uleb(1, &mut ms);
        m.push(5); uleb(ms.len() as u32, &mut m); m.extend_from_slice(&ms);
        // export section: memory + 3 funcs
        let mut ex = alloc::vec::Vec::new(); uleb(4, &mut ex);
        name("memory", &mut ex); ex.push(0x02); uleb(0, &mut ex);            // mem 0
        name("easy_abi", &mut ex); ex.push(0x00); uleb(0, &mut ex);
        name("easy_check", &mut ex); ex.push(0x00); uleb(1, &mut ex);
        name("easy_lower", &mut ex); ex.push(0x00); uleb(2, &mut ex);
        m.push(7); uleb(ex.len() as u32, &mut m); m.extend_from_slice(&ex);
        // code section
        let text = b"func main() { print(7) }";
        let mut codes = alloc::vec::Vec::new(); uleb(3, &mut codes);
        // func0: i32.const 1; end
        let body0: [u8; 4] = [0x00, 0x41, 0x01, 0x0b]; // size=4? size counts locals+code
        uleb(4, &mut codes); codes.extend_from_slice(&body0);
        // func1: i32.const 0; end
        let body1: [u8; 4] = [0x00, 0x41, 0x00, 0x0b];
        uleb(4, &mut codes); codes.extend_from_slice(&body1);
        // func2: write `text` to OUT (addr = OUT_BASE + k) then i32.const text.len; end.
        // locals: none. i32.const addr; i32.const byte; i32.store8 align0 off0; ... ; i32.const len
        let mut body2 = alloc::vec::Vec::new();
        body2.push(0x00); // no locals
        for (k, b) in text.iter().enumerate() {
            body2.push(0x41); sleb((OUT_BASE + k) as i64, &mut body2);     // i32.const addr
            body2.push(0x41); sleb(*b as i64, &mut body2);                // i32.const byte
            body2.push(0x3a); body2.push(0x00); body2.push(0x00);            // i32.store8 align=0 offset=0
        }
        body2.push(0x41); sleb(text.len() as i64, &mut body2);        // i32.const len
        body2.push(0x0b); // end
        uleb(body2.len() as u32, &mut codes); codes.extend_from_slice(&body2);
        m.push(10); uleb(codes.len() as u32, &mut m); m.extend_from_slice(&codes);
        m
    }

    #[test]
    fn engine_runs_real_wasm_plugin() {
        let bytes = tiny_plugin();
        let p = WasmPlugin::load(&bytes, "tiny", "tiny").expect("structural load");
        assert!(p.exports().iter().any(|n| n == "memory"));
        assert!(p.check("anything").is_ok(), "easy_check returns 0 -> ok");
        assert_eq!(p.lower("anything").unwrap(), "func main() { print(7) }");
    }

    #[test]
    fn program_encode_decode_roundtrip() {
        // The plugin ABI carries a serialized `ssa::Program` (postcard). Round-trip a real
        // frontend program through encode->decode and confirm it still runs.
        let prog = crate::lang0002::lower_ssa("fn main() { let xs: [i64] = [1,2,3]; print(xs.sum()); }").unwrap();
        let bytes = prog.encode().unwrap();
        let back = crate::ssa::Program::decode(&bytes).unwrap();
        assert_eq!(back, prog, "program survives encode/decode");
        assert_eq!(crate::ssa::Interp::run_program(&back).unwrap(), alloc::vec![alloc::string::String::from("6")]);
    }

    #[test]
    fn adapter_lowers_to_ssa_and_runs() {
        use crate::plugin::Language;
        let bytes = tiny_plugin();
        let lang = WasmLangPlugin::load(&bytes, "tiny", "tiny", crate::managed::GcPolicy::MarkSweep).unwrap();
        let prog = lang.lower("x").expect("wasm plugin lowers via the shared pipeline");
        let out = crate::ssa::Interp::run_program(&prog).expect("runs on shared runtime");
        assert_eq!(out, alloc::vec![alloc::string::String::from("7")]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal valid wasm header + an export section naming easy_abi/easy_check/easy_lower
    /// (no code needed) — enough to exercise structural validation without an engine.
    fn stub_plugin_bytes() -> Vec<u8> {
        fn uleb(mut v: u32, out: &mut Vec<u8>) { loop { let mut b = (v & 0x7f) as u8; v >>= 7; if v != 0 { b |= 0x80; } out.push(b); if v == 0 { break; } } }
        let mut m = Vec::new();
        m.extend_from_slice(b"\0asm"); m.extend_from_slice(&[1, 0, 0, 0]);
        // export section (id 7): 3 exports, each (name, kind=0 func, index)
        let mut ex = Vec::new(); uleb(3, &mut ex);
        for (i, name) in ["easy_abi", "easy_check", "easy_lower"].iter().enumerate() {
            uleb(name.len() as u32, &mut ex); ex.extend_from_slice(name.as_bytes()); ex.push(0x00); uleb(i as u32, &mut ex);
        }
        m.push(7); uleb(ex.len() as u32, &mut m); m.extend_from_slice(&ex);
        m
    }

    #[test]
    fn validates_exports() {
        let b = stub_plugin_bytes();
        let p = WasmPlugin::load(&b, "demo", "dm").expect("structural load");
        assert!(p.exports().iter().any(|n| n == "easy_lower"));
        // The engine is wired (wasmi). This stub has no real code/memory, so execution fails with a
        // real wasm error (not the old "engine unavailable" marker).
        assert!(p.check("x").is_err());
        assert!(p.lower("x").is_err());
    }

    #[test]
    fn rejects_missing_exports() {
        // A wasm header with an empty export section must be rejected (no easy_* exports).
        let mut m = Vec::new(); m.extend_from_slice(b"\0asm"); m.extend_from_slice(&[1, 0, 0, 0]);
        m.push(7); m.push(1); m.push(0); // export section, size 1, count 0
        assert!(WasmPlugin::load(&m, "x", "y").is_err(), "missing easy_* exports rejected");
    }

    #[test]
    fn rejects_bad_magic() {
        assert!(WasmPlugin::load(b"not wasm", "x", "y").is_err());
    }
}
