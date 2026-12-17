//! WebAssembly output for programs in the canonical IR.
//!
//! The direct SSA -> wasm backend has been removed. The only code generator is the MIR wasm
//! backend ([`crate::mir_wasm`]); [`ssa_wasm_supported`] is the fine-grained gate that keeps the
//! coarse feature set honest.

use alloc::string::String;
use alloc::vec::Vec;
use easy_lang_ir::{Inst, Program};

pub struct SsaWasmBackend;

impl SsaWasmBackend {
    /// Compile an IR program to a `.wasm` module through the MIR pipeline.
    pub fn compile_ssa(&self, program: &Program) -> Result<Vec<u8>, String> {
        if !ssa_wasm_supported(program) {
            return Err("ssa-wasm32: program uses constructs outside the wasm subset".into());
        }
        let m = easy_lang_mir::lower_program(program)?;
        easy_lang_mir::verify_program(&m)?;
        let m = easy_lang_mir::optimize(m);
        crate::mir_wasm::compile_wasm(&m)
    }
}

pub fn ssa_wasm_supported(p: &Program) -> bool {
    !p.funcs.is_empty() && p.funcs.iter().all(|f| {
        f.blocks.iter().all(|b| b.insts.iter().all(|i| !matches!(i,
            Inst::NewAgg(..) | Inst::AggGet(..) | Inst::AggSet(..)
            | Inst::MakeThunk(..) | Inst::Force(..)
            | Inst::ArrOp(..)
            | Inst::NewObj(..) | Inst::ObjGet(..) | Inst::ObjSet(..) | Inst::ObjRelease(..) | Inst::ObjRetain(..) | Inst::ObjRoot(..) | Inst::Schedule(..) | Inst::SendMsg(..) | Inst::RecvMsg(..) | Inst::RecvTag(..) | Inst::RecvAny(..) | Inst::MapOp(..)
            | Inst::HandleNew(..) | Inst::HandleGet(..) | Inst::GcCompact(..)
            | Inst::Syscall(..) | Inst::MemLoad(..) | Inst::MemLoadN(..) | Inst::MemStore(..) | Inst::MemStoreN(..) | Inst::MemAlloc(..) | Inst::AtomicOp(..) | Inst::FnAddr(..) | Inst::CtxSwitch(..) | Inst::VecOp(..) | Inst::StrLenBytes(..) | Inst::StrCharCount(..) | Inst::LocalAlloc(..) | Inst::LocalGet(..) | Inst::LocalSet(..))))
    })
}
