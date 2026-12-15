// Kael: `sortedWith { a, b -> cmp }` — sort a list by a 2-argument comparator.
//
// `sortedWith` was unknown ("only defined on str or list"). Implemented as a stable insertion sort
// whose swap condition is `cmp(next, cur) > 0` (comparator returns a negative/zero/positive int, as in
// Kotlin's `Comparator`): `{ a, b -> a - b }` sorts ascending, `{ a, b -> b - a }` descending.
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_sortedwith_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("6").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn ascending_comparator() {
    let src = "fun main() { println([3,1,2].sortedWith { a, b -> a - b }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[1, 2, 3]"]);
    assert_eq!(native(src, "asc"), "[1, 2, 3]");
}

#[test]
fn descending_comparator() {
    let src = "fun main() { println([3,1,2].sortedWith { a, b -> b - a }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[3, 2, 1]"]);
    assert_eq!(native(src, "desc"), "[3, 2, 1]");
}

#[test]
fn already_sorted_and_single() {
    assert_eq!(native("fun main() { println([1,2,3].sortedWith { a, b -> a - b }) }", "sorted"), "[1, 2, 3]");
    assert_eq!(native("fun main() { println([5].sortedWith { a, b -> a - b }) }", "single"), "[5]");
}
