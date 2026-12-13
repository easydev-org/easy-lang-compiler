// Gorn: a dict with LIST values (`{1: [10,20], 2: [30]}`) — indexing into a value and printing it.
//
// `m[1][0]` errored "index on non-array" (even on the interpreter): the postfix-index lowering treated
// a dict `m[k]` as a ListGet and then indexed the result as a fixed array. And `print(m[1])` printed
// the raw list pointer. Fixes:
//  - the postfix-index loop now emits DictGet for the first `[k]` on a `Var::Dict` and treats the
//    value as indexable (so `m[1][0]` -> ListGet of the value);
//  - a DictGet of a dict whose values are lists is recognised as a list for printing (the dict may be
//    built via `NewDict([])` + `DictSet(dict, k, list)` — match DictSet's first operand).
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
    let path = format!("/tmp/gorn_dictlist_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn dict_of_list_value_indexing() {
    let src = "func main() { let m = {1: [10, 20], 2: [30]}\nprint(m[1][0])\nprint(m[2][0]) }";
    assert_eq!(interp(src), vec!["10", "30"]);
    assert_eq!(native(src, "idx"), "10,30");
}

#[test]
fn dict_of_list_value_whole_prints() {
    let src = "func main() { let m = {1: [10, 20], 2: [30]}\nprint(m[1]) }";
    assert_eq!(interp(src), vec!["[10, 20]"]);
    assert_eq!(native(src, "print"), "[10, 20]");
}

#[test]
fn scalar_dict_still_indexes_and_prints() {
    let src = "func main() { let m = {1: 10, 2: 20}\nprint(m[1])\nprint(m[2]) }";
    assert_eq!(interp(src), vec!["10", "20"]);
    assert_eq!(native(src, "scalar"), "10,20");
}

#[test]
fn dict_of_list_value_length() {
    let src = "func main() { let m = {1: [10, 20, 30]}\nprint(m[1].len()) }";
    assert_eq!(interp(src), vec!["3"]);
    assert_eq!(native(src, "len"), "3");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
