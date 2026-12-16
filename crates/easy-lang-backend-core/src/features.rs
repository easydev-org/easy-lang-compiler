//! IR **feature classification** — the vocabulary for "can this program target that backend?".
//!
//! The idea: a target supports a declared SET of [`Feature`]s. A program *uses* a set computed from
//! the IR it contains ([`program_features`]). Then:
//!
//! ```text
//!   can_compile(program, backend)  ==  program_features(program) ⊆ backend.supported_features()
//! ```
//!
//! So a language (or a single program) whose features all fall inside a target's set compiles to it
//! directly; otherwise the difference names exactly what blocks it. This is the mechanism behind
//! "a JS-shaped language targets JS; a syscall/memory-shaped one does not".

use alloc::collections::BTreeSet;
use easy_lang_ir::{Inst, Program};

/// A coarse, target-relevant capability the IR can require. Coarse on purpose: it groups
/// instruction families by *what a target must implement to run them*, not by opcode.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Feature {
    /// Integer/float arithmetic, comparisons, boolean logic (`I64/Bool/Bin/Neg/Not/Copy/Null`).
    ScalarArith,
    /// Branching / loops / phi (`Term`), present in every real program.
    ControlFlow,
    /// Direct function calls (`Call`).
    Call,
    /// Output (`Print`).
    Print,
    /// String literals and string builtins (`Str`, string `B`/`CollOp`).
    Strings,
    /// List construction/index/len/concat (`CollOp` list subset, `B` list builtins, `NewAgg/AggGet`).
    Lists,
    /// Dictionaries (`CollOp` dict subset, dict `B`).
    Dicts,
    /// Records / objects with named fields (`NewRec/FieldGet/FieldSet/NewObj/ObjGet/ObjSet`).
    Records,
    /// Raw numeric arrays with 1-based indexing (`ArrOp`).
    Arrays,
    /// Growing integer vectors (`VecOp`).
    Vectors,
    /// Functional maps (`MapOp`).
    Maps,
    /// First-class closures / indirect application (`MakeClosure/CallInd/CallInd2/Apply/FnAddr`).
    Closures,
    /// Generators / tasks (`GenNew/GenStep/Yield/SpawnTask/Await/SpawnDyn/Schedule`).
    Generators,
    /// Cross-domain messaging (`SendMsg/SendMsgTo/RecvMsg/RecvTag/RecvAny`).
    Messaging,
    /// OS syscalls (`Syscall`).
    Syscall,
    /// Raw linear memory (`MemLoad/MemStore/MemLoadN/MemStoreN/MemAlloc`).
    Memory,
    /// Atomic read-modify-write (`AtomicOp`).
    Atomics,
    /// Fiber context switches (`CtxSwitch`).
    Fibers,
    /// Mutable local slots / stack frames (`LocalAlloc/LocalGet/LocalSet`).
    Locals,
    /// Lazy thunks (`MakeThunk/Force`).
    Thunks,
    /// External-symbol calls resolved at link time (`CallExtern`).
    ExternLink,
    /// Runtime type tags (`TyOf`) for multiple dispatch. Appended at the END so ordering/tag
    /// stability of the feature set is preserved.
    TypeTags,
    /// String length queries (`StrLenBytes`/`StrCharCount`).
    StringLength,
    /// Relocatable handles (`HandleNew`/`HandleGet`) for a moving collector. A backend without a
    /// handle table makes them the identity on the pointer.
    Handles,
    /// Heap compaction (`GcCompact`) — a real moving collection.
    Compaction,
    /// Exception raising / unwinding (`Raise/ExcPending/ExcTakeValue/ExcTakeTag`). A backend that
    /// cannot represent a pending exception must reject such programs rather than ignore them.
    Exceptions,
}

impl Feature {
    /// Short human name (for error messages).
    pub fn name(self) -> &'static str {
        match self {
            Feature::ScalarArith => "scalar-arith",
            Feature::ControlFlow => "control-flow",
            Feature::Call => "call",
            Feature::Print => "print",
            Feature::Strings => "strings",
            Feature::Lists => "lists",
            Feature::Dicts => "dicts",
            Feature::Records => "records",
            Feature::Arrays => "arrays",
            Feature::Vectors => "vectors",
            Feature::Maps => "maps",
            Feature::Closures => "closures",
            Feature::Generators => "generators",
            Feature::Messaging => "messaging",
            Feature::Syscall => "syscall",
            Feature::Memory => "memory",
            Feature::Atomics => "atomics",
            Feature::Fibers => "fibers",
            Feature::Locals => "locals",
            Feature::Thunks => "thunks",
            Feature::ExternLink => "extern-link",
            Feature::TypeTags => "type-tags",
            Feature::StringLength => "string-length",
            Feature::Handles => "handles",
            Feature::Compaction => "compaction",
            Feature::Exceptions => "exceptions",
        }
    }
}

/// The set of features a program requires (computed from the instructions it actually contains).
pub fn program_features(p: &Program) -> BTreeSet<Feature> {
    let mut f = BTreeSet::new();
    for func in &p.funcs {
        for b in &func.blocks {
            // Any block with a terminator is control flow.
            f.insert(Feature::ControlFlow);
            for ins in &b.insts {
                classify(ins, &mut f);
            }
        }
    }
    f
}

fn classify(ins: &Inst, f: &mut BTreeSet<Feature>) {
    match ins {
        Inst::I64(..) | Inst::F64(..) | Inst::Bool(..) | Inst::Null(..) | Inst::Copy(..) | Inst::Neg(..)
        | Inst::Not(..) | Inst::Bin(..) | Inst::Select(..) => { f.insert(Feature::ScalarArith); }
        Inst::Str(..) => { f.insert(Feature::Strings); }
        Inst::Print(..) => { f.insert(Feature::Print); }
        Inst::Call(..) => { f.insert(Feature::Call); }
        Inst::CallExtern(..) => { f.insert(Feature::Call); f.insert(Feature::ExternLink); }
        Inst::Builtin(..) => {
            // Builtins span string/list/dict/scalar helper families; treat as the union of the
            // collection/string families the backend must provide, plus scalar helpers.
            f.insert(Feature::ScalarArith);
            f.insert(Feature::Strings);
            f.insert(Feature::Lists);
            f.insert(Feature::Dicts);
        }
        Inst::CollOp(..) => { f.insert(Feature::Lists); f.insert(Feature::Dicts); f.insert(Feature::Strings); }
        Inst::NewAgg(..) | Inst::AggGet(..) | Inst::AggSet(..) => { f.insert(Feature::Lists); }
        Inst::NewRec(..) | Inst::FieldGet(..) | Inst::FieldSet(..)
        | Inst::NewObj(..) | Inst::ObjGet(..) | Inst::ObjSet(..)
        | Inst::ObjRelease(..) | Inst::ObjRetain(..) | Inst::ObjRoot(..) => { f.insert(Feature::Records); }
        Inst::ArrOp(..) => { f.insert(Feature::Arrays); }
        Inst::VecOp(..) => { f.insert(Feature::Vectors); }
        Inst::MapOp(..) => { f.insert(Feature::Maps); }
        Inst::MakeClosure(..) | Inst::CallInd(..) | Inst::CallInd2(..) | Inst::Apply(..) | Inst::FnAddr(..) => {
            f.insert(Feature::Closures);
        }
        Inst::MakeThunk(..) | Inst::Force(..) => { f.insert(Feature::Thunks); }
        Inst::Tick(..) | Inst::GenNew(..) | Inst::GenStep(..) | Inst::Yield(..) | Inst::SpawnTask(..) | Inst::Await(..)
        | Inst::SpawnDyn(..) | Inst::Schedule(..) => { f.insert(Feature::Generators); }
        Inst::SendMsg(..) | Inst::SendMsgTo(..) | Inst::RecvMsg(..) | Inst::RecvTag(..) | Inst::RecvAny(..) => {
            f.insert(Feature::Messaging);
        }
        Inst::Syscall(..) => { f.insert(Feature::Syscall); }
        Inst::MemLoad(..) | Inst::MemStore(..) | Inst::MemLoadN(..) | Inst::MemStoreN(..) | Inst::MemAlloc(..) => {
            f.insert(Feature::Memory);
        }
        Inst::AtomicOp(..) => { f.insert(Feature::Atomics); }
        Inst::CtxSwitch(..) => { f.insert(Feature::Fibers); }
        Inst::LocalAlloc(..) | Inst::LocalGet(..) | Inst::LocalSet(..) => { f.insert(Feature::Locals); }
        Inst::RefNew(..) | Inst::RefGet(..) | Inst::RefSet(..) => { f.insert(Feature::Records); }
        // String *length* queries are their own capability: a backend may handle string literals
        // and concat (Strings) without being able to measure a string (the wasm subset, which has
        // no string representation, is exactly this case). Keeping them separate stops the gate
        // from claiming such a program is compilable when the backend cannot encode it.
        Inst::StrLenBytes(..) | Inst::StrCharCount(..) => { f.insert(Feature::StringLength); }
        // `TyOf` is its own capability: a backend that does not tag values must say so instead of
        // silently emitting 0 (which is what the wasm and JS backends used to do).
        Inst::TyOf(..) => { f.insert(Feature::TypeTags); }
        Inst::HandleNew(..) | Inst::HandleGet(..) => { f.insert(Feature::Handles); }
        Inst::GcCompact(..) => { f.insert(Feature::Handles); f.insert(Feature::Compaction); }
        Inst::Raise(..) | Inst::ExcPending(..) | Inst::ExcTakeValue(..) | Inst::ExcTakeTag(..) => {
            f.insert(Feature::Exceptions);
        }
        Inst::TruncI32(..) => { f.insert(Feature::ScalarArith); }
    }
}

/// Every feature (used as the default "supports all" set).
pub const ALL_FEATURES: &[Feature] = &[
    Feature::ScalarArith, Feature::ControlFlow, Feature::Call, Feature::Print, Feature::Strings,
    Feature::Lists, Feature::Dicts, Feature::Records, Feature::Arrays, Feature::Vectors,
    Feature::Maps, Feature::Closures, Feature::Generators, Feature::Messaging, Feature::Syscall,
    Feature::Memory, Feature::Atomics, Feature::Fibers, Feature::Locals, Feature::Thunks,
    Feature::ExternLink, Feature::TypeTags, Feature::StringLength, Feature::Handles,
    Feature::Compaction, Feature::Exceptions,
];
