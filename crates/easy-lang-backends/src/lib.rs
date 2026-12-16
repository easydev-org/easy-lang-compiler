//! Concrete code generators for the canonical easy-lang SSA IR. Standalone `no_std` crate.
//!
//! - [`backend_common`]: shared, target-agnostic provenance analysis over `Program`/`Func`.
//! - [`ssa_native`]: cranelift-based native codegen emitting easyos ELF (no_std).
//! - [`ssa_wasm`]: WebAssembly codegen (the plugin/`wasm32` path).
//!
//! The [`Backend`] trait + [`Backends`] registry live in `easy-lang-backend-core`; this crate
//! implements them for the two concrete targets and re-exports the seam, plus provides a
//! `default_set()` with both registered.
//!
//! The root crate re-exports these modules unchanged (`crate::backend_common`, `crate::ssa_native`,
//! `crate::ssa_wasm`), so every existing path keeps resolving.
#![no_std]
#![allow(dead_code)]

extern crate alloc;

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

// Re-export the seam so `easy_lang_backends::{Backend, Backends, Output, Tier}` all resolve.
pub use easy_lang_backend_core::{Backend, Backends, Output, Tier};

use easy_lang_ir::Program;

pub mod backend_common;
pub mod ssa_native;
pub mod ssa_wasm;

/// Native backend: SSA → cranelift → x86-64 machine code, framed as an ELF.
pub struct NativeSsaBackend;
impl Backend for NativeSsaBackend {
    fn id(&self) -> &'static str {
        "ssa-native-x86_64"
    }
    fn output(&self) -> Output {
        Output::Native
    }
    fn tier(&self) -> Tier {
        Tier::Aot
    }
    fn compile(&self, program: &Program) -> Result<Vec<u8>, String> {
        crate::ssa_native::compile_program_elf(program)
    }
    /// Native (cranelift) supports every IR feature except exceptions: it has no cross-frame
    /// pending-exception unwind, so `Raise/Exc*` programs are rejected rather than miscompiled.
    fn supported_features(&self) -> alloc::collections::BTreeSet<easy_lang_backend_core::Feature> {
        use easy_lang_backend_core::Feature::*;
        easy_lang_backend_core::features::ALL_FEATURES.iter().copied().filter(|f| *f != Exceptions).collect()
    }
}

/// WebAssembly backend: SSA → `.wasm`.
pub struct WasmSsaBackend;
impl Backend for WasmSsaBackend {
    fn id(&self) -> &'static str {
        "ssa-wasm32"
    }
    fn output(&self) -> Output {
        Output::Wasm
    }
    fn tier(&self) -> Tier {
        Tier::Aot
    }
    /// The wasm subset: ints/bools/strings/lists/dicts/records/arrays/calls/closures/print. It
    /// cannot encode messaging, syscalls, raw linear memory, atomics, fibers, lazy thunks, or
    /// functional maps — declaring that makes `missing_features` explain *why* a program is
    /// rejected instead of a vague "no backend can encode this program".
    fn supported_features(&self) -> alloc::collections::BTreeSet<easy_lang_backend_core::Feature> {
        use easy_lang_backend_core::Feature::*;
        [ScalarArith, ControlFlow, Call, Print, Strings, Lists, Dicts, Records,
         Arrays, Closures, Generators, TypeTags, StringLength].into_iter().collect()
    }
    /// The wasm codegen has a few constraints narrower than the coarse feature set (e.g. `NewAgg`
    /// tuple aggregates are not representable even though `Lists` broadly is). This is the single
    /// place that precision lives; `supports_program` derives from it.
    fn check_instructions(&self, p: &Program) -> Option<String> {
        if crate::ssa_wasm::ssa_wasm_supported(p) { None }
        else { Some(alloc::format!("ssa-wasm32: program uses instructions outside the wasm subset")) }
    }
    fn compile(&self, program: &Program) -> Result<Vec<u8>, String> {
        crate::ssa_wasm::SsaWasmBackend.compile_ssa(program)
    }
}

/// The default backend set: native SSA (cranelift) + wasm SSA + JS.
pub fn default_set() -> Backends {
    let mut s = Backends::new();
    s.register(Box::new(NativeSsaBackend));
    s.register(Box::new(WasmSsaBackend));
    s.register(Box::new(easy_backend_js::JsBackend));
    s.register(Box::new(easy_backend_jvm::JvmBackend));
    s.register(Box::new(easy_backend_clr::ClrBackend));
    s.register(Box::new(easy_backend_beam::BeamBackend));
    s
}

/// Convenience: compile an SSA program to a given `Output` using the default set.
///
/// If no registered backend supports the program, the error names the *features* the program uses
/// that no backend for this output provides (see `easy_lang_backend_core::program_features`).
pub fn compile_to(p: &Program, out: Output) -> Result<Vec<u8>, String> {
    let set = default_set();
    match set.select(out, p) {
        Some(be) => be.compile(p),
        None => {
            // Best diagnosis: find any backend for this output and list what it's missing.
            let want = easy_lang_backend_core::program_features(p);
            let have = set.by_output(out).map(|b| b.supported_features()).unwrap_or_default();
            let missing: Vec<&str> = want.iter().filter(|f| !have.contains(f)).map(|f| f.name()).collect();
            if missing.is_empty() {
                Err(alloc::format!("no backend can encode this program for {:?}", out))
            } else {
                Err(alloc::format!(
                    "program needs features not supported by the {:?} target: [{}]",
                    out, missing.join(", ")
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests;
