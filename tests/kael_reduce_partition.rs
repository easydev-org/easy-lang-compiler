// Kael: `reduce` / `partition`, and native list-of-list printing for `chunked` / `windowed`.
//
// * `reduce(lambda)` / `partition(pred)` were unknown methods. reduce seeds with the first element
//   and folds the rest; partition returns [[matching...], [non-matching...]].
// * `chunked(n)` / `windowed(n)` (and any list built by appending sub-lists) were printed as a list
//   of raw pointers on native ("[138213393592320, ...]"): `list_of_list_regs` only recognised a
//   list-of-list literal, not one assembled via Append. It now also marks a list that has a list
//   appended to it, so nested results print recursively.
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_reduce_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn reduce_sums() {
    let src = "fun main() { println([1,2,3].reduce { a, b -> a + b }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["6"]);
    assert_eq!(native(src, "sum"), "6");
}

#[test]
fn reduce_single_element() {
    assert_eq!(native("fun main() { println([5].reduce { a, b -> a + b }) }", "one"), "5");
}

#[test]
fn partition_evens_odds() {
    let src = "fun main() { println([1,2,3,4].partition { it % 2 == 0 }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[[2, 4], [1, 3]]"]);
    assert_eq!(native(src, "part"), "[[2, 4], [1, 3]]");
}

#[test]
fn chunked_native_prints() {
    let src = "fun main() { println([1,2,3,4,5].chunked(2)) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[[1, 2], [3, 4], [5]]"]);
    assert_eq!(native(src, "chunk"), "[[1, 2], [3, 4], [5]]");
}

#[test]
fn windowed_native_prints() {
    let src = "fun main() { println([1,2,3,4].windowed(2)) }";
    assert_eq!(native(src, "win"), "[[1, 2], [2, 3], [3, 4]]");
}
