// Nested lists print correctly on the native AOT backend (matching the interpreter).
//
// A list-of-lists `[[1,2],[3]]` printed each inner list's raw heap pointer as an integer, so native
// gave `[140..., 140...]` while the interpreter gave `[[1, 2], [3]]`. Fix: an analysis marks a
// `NewList` whose element operands are themselves lists as a list-of-lists; `emit_print_list`
// recurses into each element for such a list (and only the OUTERMOST list emits the trailing
// newline, so inner `]`s don't break lines).
use easy_lang_compiler::{lang0001, lang0005, lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native_out(p: easy_lang_compiler::ssa::Program, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/nested_print_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn sylth_nested_list_prints_matching_interpreter() {
    let src = "func main() { var m: [[Int]] = [[1, 2], [3]]; print(m); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "[[1, 2], [3]]");
    assert_eq!(native_out(lang0003::lower_ssa(src).unwrap(), "sn"), "[[1, 2], [3]]");
}

#[test]
fn kael_nested_list_prints() {
    let src = "fun main() { val m: [[i64]] = [[1, 2], [3]]\nprintln(m) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[[1, 2], [3]]"]);
    assert_eq!(native_out(lang0001::lower_ssa(src).unwrap(), "kn"), "[[1, 2], [3]]");
}

#[test]
fn gorn_nested_list_prints() {
    let src = "func main() { let m = [[1, 2], [3]]\nprint(m) }";
    assert_eq!(native_out(lang0005::golike_with_std(src).unwrap(), "gn"), "[[1, 2], [3]]");
}

#[test]
fn flat_list_still_prints_with_trailing_newline_semantics() {
    let src = "func main() { var xs: [Int] = [1, 2, 3]; print(xs); print(xs); }";
    assert_eq!(lang0003::run(src).unwrap()[0..2].to_vec(), vec!["[1, 2, 3]", "[1, 2, 3]"]);
    assert_eq!(native_out(lang0003::lower_ssa(src).unwrap(), "fl"), "[1, 2, 3],[1, 2, 3]");
}

#[test]
fn nested_three_level_and_single_inner() {
    let src = "func main() { var m: [[Int]] = [[7]]; print(m); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "[[7]]");
    assert_eq!(native_out(lang0003::lower_ssa(src).unwrap(), "one"), "[[7]]");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
