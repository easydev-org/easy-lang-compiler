//! The Mid-level IR (MIR) for the easy-lang pipeline.
//!
//! Layering:
//! ```text
//!   HIR (easy_lang_ir: language-level SSA IR)
//!        │  lower::lower_program   — semantics -> explicit width/address + runtime calls
//!        ▼
//!   MIR (this crate: MTy/MInst/MFunc/MProgram, typed, phi-aware SSA, no language sugar)
//!        │  opt::optimize          — target-independent passes (fold, DCE, copy-prop, ...)
//!        │  target lowering        — per-target strategies driven by TargetDesc
//!        ▼
//!   per-target emitters (cranelift / JVM / CLR / BEAM / wasm / JS)
//! ```
#![no_std]
#![allow(dead_code)]

extern crate alloc;

pub mod ir;
pub mod lower;
pub mod interp;
pub mod opt;
pub mod rtlib;
pub mod verify;

pub use ir::*;
pub use lower::{lower_program, lower_program_unlinked};
pub use opt::optimize;
pub use verify::verify_program;
