// Lists print correctly on the native AOT backend (and the interpreter), including a list RETURNED
// from a function.
//
// Before this, `print(<list>)` on the native backend printed the list's heap handle as a decimal
// integer (garbage, e.g. 138249876996096) because Print only handled strings and integers; lists
// (a `list_set` register) fell through to the integer path. And a list returned from a function was
// not even recognised as a list at the call site, so its print was garbage too. Fixes:
//   * native `Print` renders a `[len][_][elem...]` list as `[e0, e1, ...]` + newline, matching the
//     interpreter;
//   * a program-wide fixpoint marks a `Call` result as a list when its callee returns a list, so
//     `print(f(...))` renders a returned list (interprocedural, through wrappers).
use easy_lang_compiler::{lang0001, lang0005, lang0003, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native_out(p: easy_lang_compiler::ssa::Program, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/list_print_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn sylth_direct_list_prints_like_interpreter() {
    let src = "func main() { var xs: [Int] = [1, 2, 3]; print(xs); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "[1, 2, 3]");
    assert_eq!(native_out(lang0003::lower_ssa(src).unwrap(), "sd"), "[1, 2, 3]");
}

#[test]
fn sylth_empty_list_prints() {
    let src = "func main() { var xs: [Int] = []; print(xs); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "[]");
    assert_eq!(native_out(lang0003::lower_ssa(src).unwrap(), "se"), "[]");
}

#[test]
fn sylth_returned_list_prints() {
    let src = "func mk() -> [Int] { var xs: [Int] = [1, 2, 3]; return xs; }\nfunc main() { print(mk()); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "[1, 2, 3]");
    assert_eq!(native_out(lang0003::lower_ssa(src).unwrap(), "sr"), "[1, 2, 3]");
}

#[test]
fn sylth_returned_list_through_wrapper() {
    let src = "func inner() -> [Int] { return [4, 5]; }\nfunc outer() -> [Int] { return inner(); }\nfunc main() { print(outer()); }";
    assert_eq!(native_out(lang0003::lower_ssa(src).unwrap(), "sw"), "[4, 5]");
}

#[test]
fn kael_direct_list_prints() {
    let src = "fun main() { val xs: [i64] = [1, 2, 3]\nprintln(xs) }";
    assert_eq!(native_out(lang0001::lower_ssa(src).unwrap(), "kd"), "[1, 2, 3]");
}

#[test]
fn kael_returned_list_prints() {
    let src = "fun mk() -> [i64] { return [1, 2, 3] }\nfun main() { println(mk()) }";
    assert_eq!(native_out(lang0001::lower_ssa(src).unwrap(), "kr"), "[1, 2, 3]");
}

#[test]
fn gorn_direct_list_prints() {
    // Gorn's idiomatic untyped list literal (NewList).
    let src = "func main() { let xs = [1, 2, 3]\nprint(xs) }";
    assert_eq!(native_out(lang0005::golike_with_std(src).unwrap(), "gd"), "[1, 2, 3]");
}

#[test]
fn gorn_returned_list_prints() {
    let src = "func mk() -> [i64] { return [1, 2, 3] }\nfunc main() { print(mk()) }";
    assert_eq!(native_out(lang0005::golike_with_std(src).unwrap(), "gr"), "[1, 2, 3]");
}

#[test]
fn integer_print_still_works() {
    // The int path is unchanged (prints the number + newline, not bracketed).
    let src = "func main() { print(42); }";
    assert_eq!(native_out(lang0003::lower_ssa(src).unwrap(), "ip"), "42");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
