//! Backend plug-in seam for the canonical easy-lang SSA IR — **no concrete target here**.
//!
//! Every language lowers to the shared [`easy_lang_ir::Program`]. A [`Backend`] turns that program
//! into target bytes. This crate only defines the contract ([`Backend`], [`Output`], [`Tier`]) and
//! the [`Backends`] registry; concrete generators (cranelift/native, wasm, and future js/jvm/llvm)
//! live in their own crates and register themselves.
//!
//! Layering:
//!
//! ```text
//!   easy-lang-ir
//!        ↑
//!   easy-lang-backend-core   (this crate: trait + registry, deps = ir only)
//!        ↑            ↑
//!   easy-backend-cranelift  easy-backend-wasm   ... (future leaves)
//! ```
//!
//! Adding a target = a new crate implementing [`Backend`] + one `register` call. No change here.
#![no_std]
#![allow(dead_code)]

extern crate alloc;

pub mod features;
pub use features::{program_features, Feature};

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use easy_lang_ir::Program;

/// What a `Backend` produces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Output {
    /// Native machine code, framed as an executable image (e.g. ELF).
    Native,
    /// A WebAssembly binary module (`.wasm`).
    Wasm,
    /// JavaScript source (`.js`) — runs in any JS engine / browser.
    Js,
    /// JVM `.class` bytecode. The backend emits Jasmin `.j` assembly; `jasmin` produces the
    /// `.class` file. (Appended at the END for tag stability.)
    Jvm,
    /// CLR CIL. The backend emits `.il` text; `ilasm` produces a real PE/CIL assembly.
    Clr,
    /// BEAM bytecode. The backend emits Erlang abstract-format terms; `compile:forms/2` produces
    /// `.beam`.
    Beam,
}

/// How a backend executes / is deployed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    Jit,
    Aot,
}

/// A code-generation backend for the canonical SSA IR.
pub trait Backend {
    fn id(&self) -> &'static str;
    fn output(&self) -> Output;
    fn tier(&self) -> Tier {
        Tier::Aot
    }
    /// Can this backend encode the whole program?
    fn supports_program(&self, p: &Program) -> bool;
    /// Compile a program to this backend's bytes.
    fn compile(&self, program: &Program) -> Result<Vec<u8>, String>;

    /// The IR feature set this target can encode. Default: everything (a full backend). A partial
    /// backend (e.g. the JS subset) overrides this so `can_compile`/`why_not` are exact.
    fn supported_features(&self) -> alloc::collections::BTreeSet<Feature> {
        features::ALL_FEATURES.iter().copied().collect()
    }
}

/// Why a program cannot target a base backend: the features it uses minus what the backend
/// supports. Empty set = it CAN compile.
pub fn missing_features(backend: &dyn Backend, p: &Program) -> alloc::collections::BTreeSet<Feature> {
    let have = backend.supported_features();
    let want = features::program_features(p);
    want.into_iter().filter(|f| !have.contains(f)).collect()
}

/// Can `backend` compile `p`? (feature-subset test — the authoritative gate).
pub fn can_compile(backend: &dyn Backend, p: &Program) -> bool {
    missing_features(backend, p).is_empty()
}

/// The set of registered backends + selection helpers.
pub struct Backends {
    list: Vec<Box<dyn Backend>>,
}

impl Backends {
    pub fn new() -> Self {
        Backends { list: Vec::new() }
    }
    pub fn register(&mut self, b: Box<dyn Backend>) {
        self.list.push(b);
    }
    pub fn get(&self, id: &str) -> Option<&dyn Backend> {
        self.list.iter().find(|b| b.id() == id).map(|b| &**b)
    }
    pub fn by_output(&self, o: Output) -> Option<&dyn Backend> {
        self.list.iter().find(|b| b.output() == o).map(|b| &**b)
    }
    pub fn ids(&self) -> Vec<&'static str> {
        self.list.iter().map(|b| b.id()).collect()
    }
    /// Pick the first backend that can compile `p` for output `o`.
    pub fn select(&self, o: Output, p: &Program) -> Option<&dyn Backend> {
        self.list.iter().find(|b| b.output() == o && b.supports_program(p)).map(|b| &**b)
    }
}

/// Convenience: compile `p` to `out` using an explicit backend set.
pub fn compile_to_with(set: &Backends, p: &Program, out: Output) -> Result<Vec<u8>, String> {
    let be = set
        .select(out, p)
        .ok_or_else(|| alloc::format!("no backend supports this program for {:?}", out))?;
    be.compile(p)
}

impl Default for Backends {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Stub;
    impl Backend for Stub {
        fn id(&self) -> &'static str { "stub" }
        fn output(&self) -> Output { Output::Wasm }
        fn supports_program(&self, _p: &Program) -> bool { true }
        fn compile(&self, _p: &Program) -> Result<Vec<u8>, String> { Ok(alloc::vec![1, 2, 3]) }
    }

    #[test]
    fn registry_register_and_select() {
        let mut b = Backends::new();
        assert!(b.get("stub").is_none());
        b.register(Box::new(Stub));
        assert_eq!(b.ids(), alloc::vec!["stub"]);
        assert!(b.get("stub").is_some());
        assert!(b.by_output(Output::Wasm).is_some());
        assert!(b.by_output(Output::Native).is_none());
        let p = Program::default();
        assert!(b.select(Output::Wasm, &p).is_some());
        assert!(b.select(Output::Native, &p).is_none());
    }
}
