//! Code generators for the canonical easy-lang SSA IR. Standalone `no_std` crate.
//!
//! - [`backend_common`]: shared, target-agnostic provenance analysis over `Program`/`Func`.
//! - [`ssa_native`]: cranelift-based native codegen emitting easyos ELF (no_std).
//! - [`ssa_wasm`]: WebAssembly codegen (the plugin/`wasm32` path).
//!
//! The root crate re-exports these modules unchanged (`crate::backend_common`, `crate::ssa_native`,
//! `crate::ssa_wasm`), so every existing path keeps resolving.
#![no_std]
#![allow(dead_code)]

extern crate alloc;

pub mod backend_common;
pub mod ssa_native;
pub mod ssa_wasm;

#[cfg(test)]
mod tests;
