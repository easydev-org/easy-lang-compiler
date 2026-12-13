// Gorn: numeric range loops `for i in lo..hi { .. }` (in addition to for-each and C-style loops).
//
// `for i in 0..3` failed to lower ("expected `{`, got `.`"): the lexer split `..` into two `.` tokens and
// the for-loop only handled for-each (`for x in list`) / C-style. Fix: the lexer emits a single `..`
// token, and the for-loop detects a top-level `..` in the `in` expression and lowers it as a numeric
// range loop (i = lo; while i < hi { body; i += 1 }), with correct `break`/`continue` via the shared
// while-loop. Bounds may be expressions.
use easy_lang_compiler::{mini_ssa, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn interp(src: &str) -> Vec<String> {
    let p = mini_ssa::golike_with_std(src).expect("gorn lower");
    ssa::Interp::run_program(&p).expect("run")
}

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = mini_ssa::golike_with_std(src).expect("gorn lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/gorn_range_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn for_range_literal_bounds() {
    let src = "func main() { for i in 0..3 { print(i) } }";
    assert_eq!(interp(src), vec!["0", "1", "2"]);
    assert_eq!(native(src, "lit"), "0,1,2");
}

#[test]
fn for_range_expression_bounds() {
    let src = "func main() { let n = 4\nfor i in 1..n { print(i) } }";
    assert_eq!(interp(src), vec!["1", "2", "3"]);
    assert_eq!(native(src, "expr"), "1,2,3");
}

#[test]
fn for_range_with_break() {
    let src = "func main() { for i in 0..10 { if i == 2 { break }\nprint(i) } }";
    assert_eq!(native(src, "break"), "0,1");
}

#[test]
fn for_range_accumulate() {
    let src = "func main() { var s = 0\nfor i in 0..5 { s = s + i }\nprint(s) }";
    assert_eq!(interp(src), vec!["10"]);
    assert_eq!(native(src, "sum"), "10");
}

#[test]
fn for_each_still_works() {
    let src = "func main() { let xs = [10, 20]\nfor x in xs { print(x) } }";
    assert_eq!(native(src, "each"), "10,20");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
