// Gorn / native: printing arbitrarily nested containers — list of string-lists, dict of
// list-of-dict, etc.
//
// `[["a"],["b"]]` printed `[[90071992547409921], ...]` (inner string-lists' elements shown as packed
// ints) and `{1: [{2: 3}]}` printed `{1: [123...]}` (inner dict in a list shown as a pointer): the
// list printer used a static `elem_is_str`/`elem_is_list` hint only for the top level and otherwise
// printed ints. Fix: the list printer now dispatches EACH element at runtime through the same
// printer used for dict values (int / packed string / bare list / tagged dict), recursing with a
// depth cap so codegen stays finite.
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
    let path = format!("/tmp/gorn_nestprint2_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn list_of_string_lists_prints() {
    let src = "func main() { let xs = [[\"a\"],[\"b\"]]\nprint(xs) }";
    assert_eq!(interp(src), vec!["[[a], [b]]"]);
    assert_eq!(native(src, "lls"), "[[a], [b]]");
}

#[test]
fn dict_of_list_of_dict_prints() {
    let src = "func main() { let m = {1: [{2: 3}]}\nprint(m) }";
    assert_eq!(interp(src), vec!["{1: [{2: 3}]}"]);
    assert_eq!(native(src, "dld"), "{1: [{2: 3}]}");
}

#[test]
fn plain_lists_unaffected() {
    assert_eq!(native("func main() { let xs = [1,2,3]\nprint(xs) }", "ints"), "[1, 2, 3]");
    assert_eq!(native("func main() { let xs = [\"a\",\"b\"]\nprint(xs) }", "strs"), "[a, b]");
    assert_eq!(native("func main() { let xs = [[1,2],[3]]\nprint(xs) }", "nested"), "[[1, 2], [3]]");
}
