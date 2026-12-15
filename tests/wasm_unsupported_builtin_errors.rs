// The wasm backend must FAIL LOUDLY on a builtin it doesn't implement, never silently return 0.
//
// Previously `Inst::Builtin`'s fallback in ssa_wasm emitted `i64.const 0` for any unhandled builtin,
// so an operation the wasm backend lacked (e.g. list `lastIndexOf` -> LastIndex) produced a wrong
// value with no signal. The fallback now returns a compile error, so an unsupported operation is a
// clear failure (mirroring the native/interpreted "outside subset" behaviour).
use easy_lang_frontends::{lang0001, ssa_wasm};

#[test]
fn unimplemented_builtin_is_a_compile_error() {
    let p = lang0001::lower_ssa("fun main() { println([1,2,3].lastIndexOf(2)) }").expect("lower");
    let r = ssa_wasm::SsaWasmBackend.compile_ssa(&p);
    assert!(r.is_err(), "wasm must reject an unimplemented builtin, got: {:?}", r.map(|_| ()));
    let msg = r.err().unwrap();
    assert!(msg.contains("not implemented"), "unexpected error: {msg}");
}
