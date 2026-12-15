// Kael: `filterNot`, and `partition(..).first` / `.second` (Kotlin Pair-like element access).
//
// * `filterNot { pred }` was unknown; it keeps elements where the predicate is FALSE.
// * `partition { pred }.first` / `.second` failed: partition returns [[matching], [non-matching]]
//   but the result list didn't expose `.first`/`.second` as element accessors, and (on native) the
//   inner list elements weren't print-recognised. Fix: `.first`/`.last`/`.second` on a LIST are
//   rewritten to element accessors (a struct field of the same name is unaffected), and the
//   list-of-list inference now follows a `ListGet` of a list-of-lists across blocks (and a ref-cell
//   holding a list), so the inner lists print as lists.
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_filtpart_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn filter_not() {
    let src = "fun main() { println([1,2,3,4].filterNot { it % 2 == 0 }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[1, 3]"]);
    assert_eq!(native(src, "fnot"), "[1, 3]");
}

#[test]
fn partition_first_second() {
    let first = "fun main() { val p = [1,2,3,4].partition { it > 2 }\nprintln(p.first) }";
    assert_eq!(lang0001::run(first).unwrap(), vec!["[3, 4]"]);
    assert_eq!(native(first, "pf"), "[3, 4]");
    let second = "fun main() { val p = [1,2,3,4].partition { it > 2 }\nprintln(p.second) }";
    assert_eq!(lang0001::run(second).unwrap(), vec!["[1, 2]"]);
    assert_eq!(native(second, "ps"), "[1, 2]");
}

#[test]
fn second_accessor() {
    assert_eq!(native("fun main() { println([10,20,30].second) }", "second"), "20");
}
