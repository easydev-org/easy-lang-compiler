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
    fn supports_program(&self, _p: &Program) -> bool {
        true
    }
    fn compile(&self, program: &Program) -> Result<Vec<u8>, String> {
        crate::ssa_native::compile_program_elf(program)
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
    fn supports_program(&self, p: &Program) -> bool {
        crate::ssa_wasm::ssa_wasm_supported(p)
    }
    fn compile(&self, program: &Program) -> Result<Vec<u8>, String> {
        crate::ssa_wasm::SsaWasmBackend.compile_ssa(program)
    }
}

/// The default backend set: native SSA (cranelift) + wasm SSA.
pub fn default_set() -> Backends {
    let mut s = Backends::new();
    s.register(Box::new(NativeSsaBackend));
    s.register(Box::new(WasmSsaBackend));
    s
}

/// Convenience: compile an SSA program to a given `Output` using the default set.
pub fn compile_to(p: &Program, out: Output) -> Result<Vec<u8>, String> {
    easy_lang_backend_core::compile_to_with(&default_set(), p, out)
}

#[cfg(test)]
mod tests;
