//! Verify the feature-gate mechanism: a program's IR feature set decides whether a target can
//! compile it, and the gap names exactly what's missing.

extern crate alloc;
extern crate std;
use alloc::vec;
use easy_lang_backend_core::{can_compile, missing_features, program_features, Feature};
use easy_lang_backend_core::Backend;
use easy_lang_ir::{BinOp, Block, Func, Inst, Program, Term, Ty};

fn scalar_program() -> Program {
    // func main() { print(2 + 3) }  — scalars + control flow + call-free + print
    let entry = Block {
        params: vec![],
        insts: vec![Inst::I64(0, 2), Inst::I64(1, 3), Inst::Bin(2, BinOp::Add, 0, 1), Inst::Print(2)],
        term: Term::Ret(2),
    };
    Program { funcs: vec![Func { name: "main".into(), blocks: vec![entry], types: vec![Ty::I64, Ty::I64, Ty::I64] }], ..Default::default() }
}

fn syscall_program() -> Program {
    let entry = Block {
        params: vec![],
        insts: vec![Inst::Syscall(0, vec![]), Inst::I64(1, 0), Inst::Print(1)],
        term: Term::Ret(1),
    };
    Program { funcs: vec![Func { name: "main".into(), blocks: vec![entry], types: vec![Ty::I64, Ty::I64] }], ..Default::default() }
}

#[test]
fn scalar_program_features() {
    let f = program_features(&scalar_program());
    assert!(f.contains(&Feature::ScalarArith));
    assert!(f.contains(&Feature::Print));
    assert!(f.contains(&Feature::ControlFlow));
    assert!(!f.contains(&Feature::Syscall));
    assert!(!f.contains(&Feature::Memory));
}

#[test]
fn syscall_program_is_rejected_by_js_with_reason() {
    let p = syscall_program();
    let js = crate::JsBackend;
    let missing = missing_features(&js, &p);
    assert!(missing.contains(&Feature::Syscall), "syscall must be reported missing: {:?}", missing);
    assert!(!can_compile(&js, &p));

    // compile_to via the default set should mention the missing feature by name.
    let err = easy_lang_backends::compile_to(&p, easy_lang_backend_core::Output::Js).expect_err("must fail");
    assert!(err.contains("syscall"), "error names the blocked feature: {}", err);
}

#[test]
fn scalar_program_is_accepted_by_js() {
    let p = scalar_program();
    let js = crate::JsBackend;
    assert!(can_compile(&js, &p), "scalar/print program is within the JS feature set");
    assert!(missing_features(&js, &p).is_empty());
    // And it actually compiles.
    let bytes = js.compile(&p).expect("compile");
    assert!(!bytes.is_empty());
}

#[test]
fn native_accepts_everything() {
    // Full backends don't override supported_features(), so they accept any feature set.
    let p = syscall_program();
    assert!(easy_lang_backends::NativeSsaBackend.supports_program(&p));
    assert!(can_compile(&easy_lang_backends::NativeSsaBackend, &p));
}
