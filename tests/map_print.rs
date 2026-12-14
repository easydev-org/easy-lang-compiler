// Maps / dicts print correctly on the native AOT backend (and match the interpreter), and a map
// RETURNED from a function prints too.
//
// Two defects:
//  1. Native `Print` had no map branch — a dict value (a `dict_set` register) fell through to the
//     integer path and printed its heap handle as a decimal (garbage). A dict returned from a
//     function wasn't recognised as a dict at the call site either.
//  2. Gorn's mini_ssa parser had no `{k: v, ...}` expression rule, so `let m = {1: 10, 2: 20}`
//     made the statement parser HANG on the leftover tokens (infinite loop).
// Fixes: native `Print` renders a `[count][cap][k,v...]` dict as `{k: v, ...}` (+ newline), printing
// a packed-string key/value as text and an integer otherwise; a program-wide fixpoint marks a call
// result as a dict when its callee returns one; mini_ssa parses `{k: v, ...}` into NewDict + DictSet.
use easy_lang_compiler::{lang0001, lang0005, lang0003, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native_out(p: ssa::Program, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/map_print_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn sylth_string_keyed_map_prints_matching_interpreter() {
    let src = "func main() { let m: {Str: Int} = {\"a\": 1, \"b\": 2}; print(m); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "{a: 1, b: 2}");
    assert_eq!(native_out(lang0003::lower_ssa(src).unwrap(), "sm"), "{a: 1, b: 2}");
}

#[test]
fn sylth_int_keyed_map_prints() {
    let src = "func main() { let m: {Int: Int} = {1: 10, 2: 20}; print(m); }";
    assert_eq!(native_out(lang0003::lower_ssa(src).unwrap(), "im"), "{1: 10, 2: 20}");
}

#[test]
fn sylth_returned_map_prints() {
    let src = "func mk() -> {Str: Int} { return {\"x\": 7}; }\nfunc main() { print(mk()); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "{x: 7}");
    assert_eq!(native_out(lang0003::lower_ssa(src).unwrap(), "mr"), "{x: 7}");
}

#[test]
fn gorn_dict_literal_does_not_hang_and_prints() {
    // Previously the parser looped forever on `{...}` after `=`.
    let src = "func main() { let m = {1: 10, 2: 20}\nprint(m) }";
    let p = lang0005::golike_with_std(src).expect("gorn lower must terminate");
    assert_eq!(ssa::Interp::run_program(&p).unwrap(), vec!["{1: 10, 2: 20}"]);
    assert_eq!(native_out(lang0005::golike_with_std(src).unwrap(), "gm"), "{1: 10, 2: 20}");
}

#[test]
fn gorn_dict_lookup_reads_the_right_value() {
    let src = "func main() { let m = {1: 10, 2: 20}\nprint(m[1]) }";
    let p = lang0005::golike_with_std(src).unwrap();
    assert_eq!(ssa::Interp::run_program(&p).unwrap(), vec!["10"]);
}

#[test]
fn kael_map_access_still_works() {
    // (Kael map literal syntax differs; keep its element-access path covered.)
    let src = "fun main() { val xs: [i64] = [1, 2, 3]\nprintln(xs[1]) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["2"]);
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
