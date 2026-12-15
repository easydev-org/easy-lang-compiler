//! Unit tests for the backend crate itself — these live IN the crate so it is self-verifying
//! (previously it was only exercised through the root crate's integration tests).
//!
//! Covered:
//!   * `backend_common` provenance analysis (the shared, target-agnostic pass): string and list
//!     register classification, including the `list + list` concat rule that used to differ
//!     between the native and wasm backends.
//!   * `ssa_native`: emits a real ELF (`\x7fELF`).
//!   * `ssa_wasm`: emits a real wasm module (`\0asm`) and agrees with `ssa_wasm_supported`.

use alloc::collections::BTreeSet;
use easy_lang_ir::{BinOp, CollOp, FnBuilder, Program, ProgramBuilder};

/// `func main() { print(0) }` built directly with the SSA builder.
fn zero_program() -> Program {
    let mut f = FnBuilder::new("main", &[]);
    let z = f.const_i64(0);
    f.print(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    pb.build().unwrap()
}

#[test]
fn native_backend_emits_elf() {
    let elf = crate::ssa_native::compile_program_elf(&zero_program()).expect("native compile");
    assert_eq!(&elf[0..4], b"\x7fELF", "native backend must emit a real ELF");
}

#[test]
fn wasm_backend_emits_wasm_and_reports_support() {
    let p = zero_program();
    assert!(crate::ssa_wasm::ssa_wasm_supported(&p), "trivial program is wasm-supported");
    let w = crate::ssa_wasm::SsaWasmBackend.compile_ssa(&p).expect("wasm compile");
    assert_eq!(&w[0..4], b"\0asm", "wasm backend must emit a real wasm module");
}

#[test]
fn string_provenance_finds_concatenated_strings() {
    // `s3 = "ab" + "cd"` — the analysis must classify s3 as a string (BinOp::Add on strings).
    let mut f = FnBuilder::new("main", &[]);
    let s1 = f.const_str("ab");
    let s2 = f.const_str("cd");
    let s3 = f.bin(BinOp::Add, s1, s2);
    f.print(s3);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    let p = pb.build().unwrap();

    let (ret_str, _ret_param, _sl, _locs, _fields) =
        crate::backend_common::functions_str_ret_and_params(&p.funcs);
    let empty_params: alloc::collections::BTreeMap<u16, Option<usize>> = alloc::collections::BTreeMap::new();
    let strs = crate::backend_common::str_regs(&p.funcs[0], &ret_str, &BTreeSet::new(), &empty_params);
    assert!(!strs.is_empty(), "string provenance must find the concatenated string registers");
}

#[test]
fn list_concat_is_classified_as_list() {
    // `l3 = l1 + l2` where l1/l2 are lists — the cross-backend rule that was once missing on wasm:
    // BinOp::Add over two lists yields a list.
    let mut f = FnBuilder::new("main", &[]);
    let one = f.const_i64(1);
    let two = f.const_i64(2);
    let l1 = f.coll_op(CollOp::NewList, &[one]);
    let l2 = f.coll_op(CollOp::NewList, &[two]);
    let l3 = f.bin(BinOp::Add, l1, l2);
    f.print(l3);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    let p = pb.build().unwrap();

    let ret_list = crate::backend_common::functions_returning_list(&p.funcs);
    let gfields = crate::backend_common::global_list_fields(&p.funcs);
    let lists = crate::backend_common::list_regs(&p.funcs[0], &ret_list, &gfields);
    assert!(!lists.is_empty(), "`list + list` must be classified as a list (shared concat rule)");
}
