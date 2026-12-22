//! # easy-lang-frontends
//!
//! The compiler for the easyos ecosystem: it turns source of *Flint*
//! into a loadable easyos ELF. Architecture (see docs/):
//!
//! ```text
//!   source  ──frontend──►  a tiny AST  ──backend──►  cranelift IR
//!                                                       │  (no_std cranelift-codegen)
//!                                                       ▼
//!                                              x86-64 machine code
//!                                                       │  (easy-elf, no_std)
//!                                                       ▼
//!                                              easyos ELF (ET_EXEC, PT_LOAD)
//! ```
//!
//! The frontend currently accepts a *placeholder* subset of the language:
//! functions returning an integer expression, so the whole pipeline
//! (parse → IR → codegen → ELF) is exercisable and testable end to end. As the
//! real language is specified, the frontend is replaced; the backend and ELF
//! writer are language-independent and stay.
#![no_std]
extern crate alloc;

pub use easy_lang_abi::types;
pub use easy_lang_abi::abi;
pub mod callback;
pub use easy_lang_abi::lang0000_ty;
pub mod module;
pub mod library;
pub use easy_lang_abi::ddl;
pub use easy_lang_abi::proto;
pub use easy_lang_abi::net_idl;
pub use easy_lang_abi::schema;
pub use easy_lang_abi::interop;
pub use easy_lang_abi::marshal;
pub use easy_lang_abi::json;
pub use easy_lang_abi::http;
pub use easy_lang_abi::netserver;
pub mod opal;
pub mod lang0004;
pub use easy_lang_abi::stub;
pub mod manifest;
pub mod callcheck;
pub mod mock;
pub mod lang0000_str;
pub mod frontend;
pub mod mono;
pub mod boundary;
pub mod borrow;
pub mod version;
pub use easy_lang_runtime::managed;
pub use easy_lang_runtime::nodule;
pub use easy_lang_runtime::caps;
pub mod ir;
pub mod plugin;
pub mod langspec;
pub mod wasm;
pub mod wasm_engine;
pub mod earthvm;
pub mod conformance;
pub mod typecheck;
pub mod lang0001;
pub mod lang0002;
pub mod lang0003;
pub mod diamond;
pub mod amber;
pub mod fluorite;
pub mod onyx;
pub mod tourmaline;
pub mod slate;
pub mod mica;
pub mod spinel;
pub mod obsidian;
// The Backend trait + registry now live in `easy-lang-backend-core`; the concrete impls (and the
// default set) live in `easy-lang-backends`. Re-export the seam so `crate::target::*` keeps resolving.
pub use easy_lang_backend_core as target;
pub use easy_lang_backends::compile_to;
/// The registry populated with every backend the compiler ships (native + wasm + js).
pub fn ssa_backends_default() -> target::Backends { easy_lang_backends::default_set() }

/// Compile `p` to `out` **for the given language**: first enforce the language's declared target
/// set (`Language::supported_outputs`), then delegate to the backend feature gate (`compile_to`).
/// A language that targets only some targets (e.g. jamo -> JVM, chamo -> CLR) fails here with a
/// clear "language does not support target ..." message for every other output.
pub fn compile_to_for_language(lang: &dyn crate::plugin::Language, p: &crate::ssa::Program, out: target::Output) -> Result<Vec<u8>, String> {
    let want = match out {
        target::Output::Native => crate::plugin::Target::Native,
        target::Output::Wasm => crate::plugin::Target::Wasm,
        target::Output::Js => crate::plugin::Target::Js,
        target::Output::Jvm => crate::plugin::Target::Jvm,
        target::Output::Clr => crate::plugin::Target::Clr,
        target::Output::Beam => crate::plugin::Target::Beam,
    };
    if !lang.supported_outputs().contains(&want) {
        let names: alloc::vec::Vec<&str> = lang.supported_outputs().iter().map(|t| t.name()).collect();
        return Err(alloc::format!("language `{}` does not support target `{}` (supports: {})", lang.id(), want.name(), names.join(", ")));
    }
    easy_lang_backends::compile_to(p, out)
}
pub use easy_lang_runtime::host;
pub use easy_lang_backends::backend_common;
// The IR data model is now the standalone `easy-lang-ir` crate (workspace crates/easy-lang-ir).
// Re-export it as `crate::ir_model` so all existing paths keep resolving.
pub use easy_lang_ir as ir_model;
// `crate::ssa` is the runtime crate root (Interp/SVal + it re-exports the IR crate).
pub use easy_lang_runtime as ssa;
pub use easy_backend_jvm as backend_jvm;
pub use easy_backend_clr as backend_clr;
pub use easy_backend_beam as backend_beam;
pub use easy_lang_backends::ssa_wasm;
pub use easy_lang_backends::ssa_native;
pub mod esm;
pub mod cppmod;
pub mod lang0005;
pub mod opal_ssa;
pub mod lang0000_ssa;

use alloc::string::String;
use alloc::vec::Vec;

/// Compile easy-language source to a loadable easyos ELF image.
pub fn compile_source(source: &str) -> Result<Vec<u8>, String> {
    compile_source_for(source, easy_elf::Target::Easyos)
}

/// Compile to an ELF for a specific target OS (easyos or Linux). Only the base
/// address and entry convention differ — the backend/ELF machinery is shared.
pub fn compile_source_for(source: &str, target: easy_elf::Target) -> Result<Vec<u8>, String> {
    let expanded = lang0000_str::expand(source)?;
    let mut program = frontend::parse(&expanded)?;
    mono::monomorphize(&mut program)?;
    // static type check, then escape checks, before codegen.
    typecheck::check(&program)?;
    borrow::check(&program)?;
    let ssa = lang0000_ssa::lower_ssa(source)?;
    crate::ssa_native::compile_program_elf_for(&ssa, target)
}

/// Compile with imported modules visible: `module.func(...)` calls link to the
/// module's native body in the SAME image (family module system). `sources` are
/// `(module_name, source)` for each imported module.
pub fn compile_source_with_modules(
    source: &str,
    sources: &[(String, String)],
    target: easy_elf::Target,
) -> Result<Vec<u8>, String> {
    let expanded = lang0000_str::expand(source)?;
    let mut program = frontend::parse(&expanded)?;
    let mut set = module::ModuleSet::default();
    for (name, src) in sources {
        let prog = frontend::parse(src)?;
        set.insert(module::ModuleIr::from_program(name, "faleth", &prog));
    }
    mono::monomorphize(&mut program)?;
    typecheck::check_with_modules(&program, Some(&set))?;
    borrow::check(&program)?;
    let ssa = lang0000_ssa::lower_ssa_with_modules(source, sources)?;
    crate::ssa_native::compile_program_elf_for(&ssa, target)
}

/// Compile with a schema IDL as the single source of truth for types: schema
/// structs are injected (no local duplication) and export boundaries are checked
/// to use only schema types. This is the "types defined once in the IDL" path.
pub fn compile_source_with_schema(
    source: &str,
    env: &types::TypeEnv,
    target: easy_elf::Target,
) -> Result<Vec<u8>, String> {
    let expanded = lang0000_str::expand(source)?;
    let mut program = frontend::parse(&expanded)?;
    boundary::inject_schema(&mut program, env)?;
    mono::monomorphize(&mut program)?;
    boundary::check_boundary(&program, env)?;
    typecheck::check(&program)?;
    borrow::check(&program)?;
    let ssa = lang0000_ssa::lower_program(&program)?;
    crate::ssa_native::compile_program_elf_for(&ssa, target)
}

/// Emit a module's neutral IR text (interface + metadata) for other family
/// languages to import. This is the cross-language surface.
pub fn module_ir_text(name: &str, source: &str, lang: &str) -> Result<String, String> {
    let prog = frontend::parse(source)?;
    Ok(module::ModuleIr::from_program(name, lang, &prog).render())
}
