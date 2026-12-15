// Kael: `single()` / `singleOrNull()` / `elementAt(i)` / `sortedDescending()`.
//
// `single`/`singleOrNull` (the lone element, or null unless exactly one), `elementAt(i)` (element at
// i, null/0 when out of range), and `sortedDescending()` (sort then reverse) were unknown on a list.
// All implemented as frontend SSA (single/elementAt via an index guard; sortedDescending as
// Sorted + Reversed). Note: like `sorted()`, descending string sort relies on the same string-compare
// path (out of scope for this fix; ints are covered).
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_single_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("6").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn single_and_single_or_null() {
    assert_eq!(native("fun main() { println([5].single()) }", "one"), "5");
    let src = "fun main() { println([5,6].singleOrNull()) }";
    assert_eq!(lang0001::run(src).unwrap(), vec![""]);
    assert_eq!(native(src, "many"), "0");
}

#[test]
fn element_at() {
    assert_eq!(native("fun main() { println([1,2,3].elementAt(1)) }", "hit"), "2");
    assert_eq!(native("fun main() { println([1,2,3].elementAt(9)) }", "oob"), "0");
}

#[test]
fn sorted_descending_ints() {
    assert_eq!(native("fun main() { println([1,3,2].sortedDescending()) }", "desc"), "[3, 2, 1]");
}
