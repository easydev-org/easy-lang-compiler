// Kael: indexed collection methods — mapIndexed / forEachIndexed / reduceIndexed / foldIndexed /
// flatMapIndexed.
//
// All were unknown ("only defined on str or list"). They take a lambda whose first parameter is the
// element index; lowering uses Apply with 2 or 3 args (index, [accumulator], element).
//   mapIndexed { i, x -> .. }        -> List of results
//   forEachIndexed { i, x -> .. }    -> Void (side effects)
//   reduceIndexed { i, a, b -> .. }  -> seed = first element, index starts at 1
//   foldIndexed(init) { i, a, b -> } -> fold with an explicit init
//   flatMapIndexed { i, x -> list }  -> concatenated lists
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_idx_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn map_indexed() {
    let src = "fun main() { println([10,20].mapIndexed { i, x -> x + i }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[10, 21]"]);
    assert_eq!(native(src, "map"), "[10, 21]");
}

#[test]
fn reduce_indexed() {
    // 1+2+3 + (1+2) = 9
    let src = "fun main() { println([1,2,3].reduceIndexed { i, a, b -> a + b + i }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["9"]);
    assert_eq!(native(src, "reduce"), "9");
}

#[test]
fn fold_indexed() {
    let src = "fun main() { println([1,2,3].foldIndexed(0) { i, a, b -> a + b + i }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["9"]);
    assert_eq!(native(src, "fold"), "9");
}

#[test]
fn flat_map_indexed() {
    let src = "fun main() { println([1,2].flatMapIndexed { i, x -> listOf(i, x) }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[0, 1, 1, 2]"]);
    assert_eq!(native(src, "flat"), "[0, 1, 1, 2]");
}

#[test]
fn for_each_indexed() {
    // sum(v) + sum(i) = 6 + 3 = 9
    let src = "fun main() { val xs = [1,2,3]\nvar s = 0\nxs.forEachIndexed { i, v -> s = s + v + i }\nprintln(s) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["9"]);
    assert_eq!(native(src, "each"), "9");
}
