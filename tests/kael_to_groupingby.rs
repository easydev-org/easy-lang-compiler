// Kael: infix `a to b` (Pair construction) and `groupingBy { }.eachCount()`.
//
// * `a to b` (Kotlin infix Pair builder) failed to parse ("expected `}`, got `to`"). Added a `to`
//   infix level that lowers to `__pair(a, b)`, so `associate { it to it*10 }`, `3 to 30`, etc. work.
// * `groupingBy { }.eachCount()` was unknown. groupingBy lowers like groupBy (Map<K, List>), and
//   eachCount() rebuilds a Map<K, Int> of group sizes.
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_to_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn infix_to_pair() {
    let src = "fun main() { val p = 3 to 30\nprintln(p.first)\nprintln(p.second) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["3", "30"]);
    assert_eq!(native(src, "pair"), "3,30");
}

#[test]
fn associate_with_to() {
    let src = "fun main() { println([1,2].associate { it to it * 10 }.size) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["2"]);
    assert_eq!(native(src, "assoc"), "2");
}

#[test]
fn grouping_by_each_count() {
    let src = "fun main() { println([1,2,2,3,3,3].groupingBy { it }.eachCount()) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["{1: 1, 2: 2, 3: 3}"]);
    assert_eq!(native(src, "count"), "{1: 1, 2: 2, 3: 3}");
}

#[test]
fn each_count_lookup() {
    let src = "fun main() { val c = [1,2,2,3,3,3].groupingBy { it }.eachCount()\nprintln(c[3]) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["3"]);
    assert_eq!(native(src, "lookup"), "3");
}
