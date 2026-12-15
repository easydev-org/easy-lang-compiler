// Sylth: monomorphized generics (the charter's "generics (monomorphized) ✔").
//
// Before this, Sylth did not PARSE `<T>` at all: `func id<T>(x: T) -> T`, `struct Box<T>`,
// `class Box<T>` were all syntax errors, so the documented generic feature was absent. Sylth's
// runtime is dynamically typed (everything lowers to one value kind), so generic type parameters
// are ERASED: a `T` is a wildcard the checker accepts for/from any concrete type, while the syntax,
// arity, and bodies are fully checked. Programs then run identically on the interpreter and native
// AOT (generics do not change codegen).
use easy_lang_frontends::{lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn interp(src: &str) -> Vec<String> { lang0003::run(src).expect("run") }
fn rejected(src: &str) -> bool { lang0003::check(src).is_err() }

fn native(src: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/sylth_generic_{}_{}.elf_", n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn generic_function_parses_and_runs_on_both_types() {
    // Interpreter handles both int and str through a generic function; native AOT matches — a
    // generic return now adopts the concrete argument's kind (Str), so the string prints correctly.
    let src = "func id<T>(x: T) -> T { return x; }\nfunc main() { print(id(5)); print(id(\"hi\")); }";
    assert_eq!(interp(src)[0], "5");
    assert_eq!(interp(src)[1], "hi");
    assert_eq!(native(src), "5,hi");
}

#[test]
fn generic_function_with_two_type_params() {
    let src = "func pair<A, B>(a: A, b: B) -> A { print(b); return a; }\nfunc main() { print(pair(1, \"x\")); }";
    let out = interp(src);
    assert_eq!(out[0], "x"); // b printed first
    assert_eq!(out[1], "1"); // returns a
}

#[test]
fn generic_struct_field_accepts_any_type() {
    let src = "struct Box<T> { var v: T; }\nfunc main() { var b: Box = Box(); b.v = 42; print(b.v); }";
    assert_eq!(interp(src)[0], "42");
    assert_eq!(native(src), "42");
}

#[test]
fn generic_class_field_accepts_any_type() {
    let src = "class Box<T> { var v: T; }\nfunc main() { var b: Box = Box(); b.v = 7; print(b.v); }";
    assert_eq!(interp(src)[0], "7");
    assert_eq!(native(src), "7");
}

#[test]
fn generic_method_in_class() {
    let src = "class C { func wrap<T>(x: T) -> T { return x; } }\nfunc main() { var c: C = C(); print(c.wrap(9)); print(c.wrap(\"ok\")); }";
    let out = interp(src);
    assert_eq!(out[0], "9");
    assert_eq!(out[1], "ok");
}

#[test]
fn erased_type_param_still_checks_arity() {
    // Generics erase the type, but a wrong argument COUNT is still a type error.
    assert!(rejected("func id<T>(x: T) -> T { return x; }\nfunc main() { print(id(1, 2)); }"));
}

#[test]
fn erased_type_param_still_checks_body() {
    // A body error (returning the wrong concrete relationship) is still caught: `return` of a Str
    // from a function declared `-> Int` fails even though its params are generic.
    assert!(rejected("func f<T>(x: T) -> Int { return \"nope\"; }\nfunc main() { print(f(1)); }"));
}

#[test]
fn erased_type_param_is_a_wildcard_for_locals() {
    // A generic parameter flows into a `var x: T` local, and a concrete init is accepted.
    let src = "func keep<T>(x: T) -> T { var y: T = x; return y; }\nfunc main() { print(keep(3)); }";
    assert_eq!(interp(src)[0], "3");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
