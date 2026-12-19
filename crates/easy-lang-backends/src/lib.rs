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
pub mod mir_native;
pub mod mir_wasm;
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
        // MIR-only pipeline: HIR -> MIR -> verify -> resolve symbols/rtlib -> optimize -> native.
        let m = easy_lang_mir::lower_program_unlinked(program)?;
        easy_lang_mir::verify_program(&m)?;
        let m = resolve_foreign(&m, "native")?;
        let m = easy_lang_mir::optimize(m);
        crate::mir_native::compile_program_elf(&m)
    }
    /// Native (cranelift) supports every IR feature except exceptions: it has no cross-frame
    /// pending-exception unwind, so `Raise/Exc*` programs are rejected rather than miscompiled.
    fn supported_features(&self) -> alloc::collections::BTreeSet<easy_lang_backend_core::Feature> {
        use easy_lang_backend_core::Feature::*;
        // Native has no lightweight-process runtime (spawn/!/receive is only modelled by the
        // SSA interpreter's process scheduler), so it does not advertise `Processes`.
        easy_lang_backend_core::features::ALL_FEATURES.iter().copied().filter(|f| *f != Exceptions && *f != Processes).collect()
        // ExternLink is included via ALL_FEATURES (native supports ext/native/... calls).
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
         Arrays, Closures, Generators, TypeTags, StringLength, ExternLink].into_iter().collect()
    }
    /// The wasm codegen has a few constraints narrower than the coarse feature set (e.g. `NewAgg`
    /// tuple aggregates are not representable even though `Lists` broadly is). This is the single
    /// place that precision lives; `supports_program` derives from it.
    fn check_instructions(&self, p: &Program) -> Option<String> {
        if crate::ssa_wasm::ssa_wasm_supported(p) { None }
        else { Some(alloc::format!("ssa-wasm32: program uses instructions outside the wasm subset")) }
    }
    fn compile(&self, program: &Program) -> Result<Vec<u8>, String> {
        // MIR-only pipeline: HIR -> MIR -> verify -> resolve symbols/rtlib -> optimize -> wasm.
        let m = easy_lang_mir::lower_program_unlinked(program)?;
        easy_lang_mir::verify_program(&m)?;
        let m = resolve_foreign(&m, "wasm")?;
        let m = easy_lang_mir::optimize(m);
        crate::mir_wasm::compile_wasm(&m)
    }
}

/// Resolve portable foreign symbols (`std/…`) to their runtime ops, link the MIR runtime library,
/// and reject any symbol this target cannot implement (`ext/<other-target>/…` or unknown).
pub fn resolve_foreign(p: &easy_lang_mir::MProgram, target: &str) -> Result<easy_lang_mir::MProgram, String> {
    let mut m = p.clone();
    easy_lang_mir::rtlib::resolve_foreign_default(&mut m, &[]);
    let left = easy_lang_mir::rtlib::unresolved_foreign_for_target(&m, target);
    if !left.is_empty() {
        return Err(alloc::format!("program uses foreign symbols not supported by this target: [{}]", left.join(", ")));
    }
    easy_lang_mir::rtlib::link_rtlib(&mut m);
    Ok(m)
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
    // Optimize once on the shared IR: every backend benefits. Gate on the OPTIMIZED program too,
    // so `select`/`missing_features` and the actual `compile` agree exactly (optimization can
    // remove the very instructions that made a target infeasible, and cannot ADD features).
    let optimized = easy_lang_ir::optimize::optimize(p.clone());
    let p = &optimized;
    let set = default_set();
    match set.select(out, p) {
        Some(be) => be.compile(p),
        None => {
            // Give the *same* diagnosis the gate used: a missing-feature list, or the target's own
            // fine-grained reason (e.g. wasm rejecting a specific instruction). Falls back to a
            // generic message when no backend for this output is registered at all.
            match set.by_output(out) {
                Some(be) => Err(easy_lang_backend_core::why_not(be, p)
                    .unwrap_or_else(|| alloc::format!("no backend can encode this program for {:?}", out))),
                None => Err(alloc::format!("no backend registered for {:?}", out)),
            }
        }
    }
}

#[cfg(test)]
mod tests;
