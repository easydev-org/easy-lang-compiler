//! Native output for programs in the canonical IR.
//!
//! The direct SSA -> cranelift backend has been removed. This module is the compatibility
//! surface kept for the existing callers: every program is lowered through the MIR pipeline
//! (`HIR -> MIR -> verify -> optimize -> MIR -> native`), and [`crate::mir_native`] is the only
//! instruction selector left.

use alloc::string::String;
use alloc::vec::Vec;
use easy_lang_ir::Program;

/// Compile `p` to a native ELF for `target` (Linux or Easyos) through the MIR pipeline.
pub fn compile_program_elf_for(p: &Program, target: easy_elf::Target) -> Result<Vec<u8>, String> {
    let m = easy_lang_mir::lower_program(p)?;
    easy_lang_mir::verify_program(&m)?;
    let m = easy_lang_mir::optimize(m);
    crate::mir_native::compile_program_elf_for(&m, target)
}

/// Compile `p` to a Linux x86-64 ELF (the historical default entry point).
pub fn compile_program_elf(p: &Program) -> Result<Vec<u8>, String> {
    compile_program_elf_for(p, easy_elf::Target::Linux)
}

/// Compile `p` to a Linux x86-64 ELF.
pub fn compile_program(p: &Program) -> Result<Vec<u8>, String> {
    compile_program_elf(p)
}
