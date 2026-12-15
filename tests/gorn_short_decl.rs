// Gorn (Go-lineage) declaration initialisers: `x := 5` and `let x: i64 = 5` must both keep their
// initial value.
//
// Two real bugs in the Gorn SSA frontend (`lang0005::compile_gorn`, which `lang0004::to_ssa`
// delegates to):
//  1. Go short declaration `x := E` was not recognised — compile_gorn bypasses lang0004's
//     `:=`->`let` rewrite, and the statement handler only matched `=`. So `x := 5` left `x`
//     undeclared and printed 0.
//  2. `let x: i64 = 5` (scalar type annotation) dropped the initialiser: the annotation `:` was
//     not skipped before `=`, so `x` became an uninitialised scalar (printed 0).
// Both now parse to the same `define(name, rhs)` as `let x = 5`. interp==native.
use easy_lang_frontends::{lang0004, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn interp(src: &str) -> Vec<String> {
    let p = lang0004::to_ssa(src).expect("gorn lower");
    ssa::Interp::run_program(&p).expect("run")
}

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0004::to_ssa(src).expect("gorn lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/gorn_decl_{}_{}_{}.elf_", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn short_decl_keeps_value() {
    let src = "func main(){ x := 5\nprintln(x) }";
    assert_eq!(interp(src), vec!["5"]);
    assert_eq!(native(src, "sd"), "5");
}

#[test]
fn short_decl_bool_comparison() {
    let src = "func main(){ x := 1 < 2\nprintln(x) }";
    assert_eq!(interp(src), vec!["true"]);
    assert_eq!(native(src, "sdb"), "1");
}

#[test]
fn typed_let_i64_keeps_value() {
    let src = "func main(){ let x: i64 = 5\nprintln(x) }";
    assert_eq!(interp(src), vec!["5"]);
    assert_eq!(native(src, "ti"), "5");
}

#[test]
fn typed_let_bool_comparison() {
    let src = "func main(){ let x: bool = 1 < 2\nprintln(x) }";
    assert_eq!(interp(src), vec!["true"]);
    assert_eq!(native(src, "tb"), "1");
}

#[test]
fn typed_let_then_assign() {
    let src = "func main(){ let x: i64 = 5\nx = 7\nprintln(x) }";
    assert_eq!(interp(src), vec!["7"]);
    assert_eq!(native(src, "ta"), "7");
}

#[test]
fn untyped_let_still_works() {
    // The already-working form must not regress.
    let src = "func main(){ let x = 5\nprintln(x) }";
    assert_eq!(interp(src), vec!["5"]);
    assert_eq!(native(src, "ul"), "5");
}

#[test]
fn typed_let_list_and_str() {
    assert_eq!(interp("func main(){ let xs: [i64] = [1,2,3]\nprintln(xs.len()) }"), vec!["3"]);
    assert_eq!(interp("func main(){ let s: str = \"hi\"\nprintln(s) }"), vec!["hi"]);
}
