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
    /// Compile a program to this backend's bytes.
    fn compile(&self, program: &Program) -> Result<Vec<u8>, String>;

    /// The IR feature set this target can encode. Default: everything (a full backend). A partial
    /// backend (e.g. the JS subset) overrides this so the gate is exact. **This is the single
    /// source of truth for "can this target encode that program"** — `supports_program`,
    /// `can_compile` and `Backends::select` all derive from it, so a target's declared capabilities
    /// and its actual behaviour cannot drift apart.
    fn supported_features(&self) -> alloc::collections::BTreeSet<Feature> {
        features::ALL_FEATURES.iter().copied().collect()
    }

    /// Can this backend encode the whole program? Derived from the feature-subset test plus an
    /// optional finer instruction-level check. Concrete backends must NOT override this with their
    /// own copy of the subset logic — override [`Self::check_instructions`] instead when a target
    /// has constraints narrower than its coarse feature set (e.g. wasm rejects `NewAgg` even though
    /// it broadly supports `Lists`).
    fn supports_program(&self, p: &Program) -> bool {
        let have = self.supported_features();
        let want = features::program_features(p);
        want.iter().all(|f| have.contains(f)) && self.check_instructions(p).is_none()
    }

    /// Optional fine-grained instruction check: `None` if the program is encodable, else a
    /// human-readable reason. Default: no extra constraint. This is the ONE place a target may add
    /// precision beyond its [`Self::supported_features`]; `supports_program`/`select` honour it.
    fn check_instructions(&self, _p: &Program) -> Option<String> {
        None
    }
}

/// Indices of the functions reachable from `main` (index 0) through direct calls, closures,
/// thunks, generators and spawned tasks.
///
/// Managed code generators that verify *every* emitted method (the JVM verifier, `ilasm`) must
/// only emit reachable functions: a frontend may inject prelude helpers whose parameters are left
/// untyped (defaulting to `i64`), and lowering a dead one as if it were string-typed would emit a
/// method the verifier rejects — failing the whole class. Emitting only reachable functions is
/// both correct and keeps the verifier honest. Unreachable functions can never be called.
pub fn reachable_from_main(p: &Program) -> alloc::collections::BTreeSet<usize> {
    let mut seen = alloc::collections::BTreeSet::new();
    if p.funcs.is_empty() {
        return seen;
    }
    let mut stack = alloc::vec![0usize];
    while let Some(fi) = stack.pop() {
        if fi >= p.funcs.len() || !seen.insert(fi) {
            continue;
        }
        for b in &p.funcs[fi].blocks {
            for ins in &b.insts {
                if let easy_lang_ir::Inst::Call(_, t, _)
                | easy_lang_ir::Inst::MakeClosure(_, t, _)
                | easy_lang_ir::Inst::MakeThunk(_, t, _)
                | easy_lang_ir::Inst::FnAddr(_, t)
                | easy_lang_ir::Inst::GenNew(_, t, _)
                | easy_lang_ir::Inst::SpawnTask(_, t, _) = ins
                {
                    stack.push(*t as usize);
                }
            }
        }
    }
    seen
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
    why_not(backend, p).is_none()
}

/// The single diagnostic entry point: `None` if `backend` can encode `p`, else the reason.
///
/// This is what every caller (selection, CLI diagnosis) should use so a target's *coarse* feature
/// gate and its *fine* [`Backend::check_instructions`] constraint are reported consistently.
pub fn why_not(backend: &dyn Backend, p: &Program) -> Option<String> {
    let missing = missing_features(backend, p);
    if !missing.is_empty() {
        let names: Vec<&str> = missing.iter().map(|f| f.name()).collect();
        return Some(alloc::format!(
            "program needs features not supported by {}: [{}]",
            backend.id(),
            names.join(", ")
        ));
    }
    backend.check_instructions(p)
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
