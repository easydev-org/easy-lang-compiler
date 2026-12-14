// Cross-language ABI: a string RETURNED from a function must print correctly on the native AOT
// backend for Kael and Gorn too (the Sylth fix generalised).
//
// The native backend prints by static register type. A string literal is known, but a value
// RETURNED from a function was typed I64 at the call site, so `print(id("hi"))` printed the packed
// ptr<<32|len as a decimal (garbage, e.g. 90071992547409922). Fixes:
//   * each frontend types function PARAMETERS by their declared kind (Str/Bool, not always I64), so
//     a `str` parameter is seed-typed Str in the SSA type table;
//   * the backend computes which functions RETURN a string (a program-wide fixpoint over
//     `str_regs`), and marks a `Call` result as a string when its callee returns one.
// This covers interprocedural returns (a wrapper calling a string-returner) as well.
//
// Note: Faleth (the C/Zig systems tier) has no string-literal support in its frontend at all, so
// "Faleth string return" is not an ABI bug there — it is a separate, larger feature out of scope.
use easy_lang_compiler::{lang0001, lang0005};
use easy_lang_compiler::ssa_native;
use std::sync::atomic::{AtomicUsize, Ordering};

fn native_out(p: easy_lang_compiler::ssa::Program, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/xlang_strret_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

fn kael(src: &str) -> String { native_out(lang0001::lower_ssa(src).expect("kael lower"), "k") }
fn gorn(src: &str) -> String { native_out(lang0005::golike_with_std(src).expect("gorn lower"), "g") }

#[test]
fn kael_returned_string_prints_on_native() {
    let src = "fun id(x: str) -> str { return x }\nfun main() { println(id(\"hi\")) }";
    assert_eq!(kael(src), "hi");
}

#[test]
fn kael_two_returned_strings_in_order() {
    let src = "fun id(x: str) -> str { return x }\nfun main() { println(id(\"x\")); println(id(\"y\")) }";
    assert_eq!(kael(src), "x,y");
}

#[test]
fn kael_interprocedural_string_return() {
    let src = "fun id(x: str) -> str { return x }\nfun wrap(x: str) -> str { return id(x) }\nfun main() { println(wrap(\"deep\")) }";
    assert_eq!(kael(src), "deep");
}

#[test]
fn kael_int_return_still_integer() {
    let src = "fun sq(x: i64) -> i64 { return x * x }\nfun main() { println(sq(7)) }";
    assert_eq!(kael(src), "49");
}

#[test]
fn gorn_returned_string_prints_on_native() {
    let src = "func id(x: str) -> str { return x }\nfunc main() { print(id(\"hi\")) }";
    assert_eq!(gorn(src), "hi");
}

#[test]
fn gorn_two_returned_strings_in_order() {
    let src = "func id(x: str) -> str { return x }\nfunc main() { print(id(\"x\")); print(id(\"y\")) }";
    assert_eq!(gorn(src), "x,y");
}

#[test]
fn gorn_interprocedural_string_return() {
    let src = "func id(x: str) -> str { return x }\nfunc wrap(x: str) -> str { return id(x) }\nfunc main() { print(wrap(\"deep\")) }";
    assert_eq!(gorn(src), "deep");
}

#[test]
fn gorn_int_return_still_integer() {
    let src = "func sq(x: i64) -> i64 { return x * x }\nfunc main() { print(sq(7)) }";
    assert_eq!(gorn(src), "49");
}

#[test]
fn interpreter_agrees_for_both() {
    assert_eq!(lang0001::run("fun id(x: str) -> str { return x }\nfun main() { println(id(\"hi\")) }").unwrap(), vec!["hi"]);
    // Gorn's interpreter is the shared SSA interpreter.
    let p = lang0005::golike_with_std("func id(x: str) -> str { return x }\nfunc main() { print(id(\"hi\")) }").unwrap();
    assert_eq!(easy_lang_compiler::ssa::Interp::run_program(&p).unwrap(), vec!["hi"]);
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
