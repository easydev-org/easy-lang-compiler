// Kael `none { }` / `asReversed()`; Gorn `firstOrNull()` / `lastOrNull()` / `isEmpty()`.
//
// * Kael `none(pred)` — true when no element satisfies pred — was unknown; implemented as an
//   all-of-not loop.
// * Kael `asReversed()` was unknown; it is the Swift/Kotlin reverse-view spelling of `reversed()`.
// * Gorn `firstOrNull()` / `lastOrNull()` (null/0 on empty) and `isEmpty()` were unknown; added.
use easy_lang_compiler::{lang0001, lang0005, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native_p(p: &easy_lang_compiler::ssa::Program, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let elf = ssa_native::compile_program_elf_for(p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/misc_tail_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn kael_none() {
    let t = "fun main() { println([1,2,3].none { it > 5 }) }";
    assert_eq!(lang0001::run(t).unwrap(), vec!["true"]);
    assert_eq!(native_p(&lang0001::lower_ssa(t).unwrap(), "nonet"), "1");
    let f = "fun main() { println([1,2,3].none { it > 2 }) }";
    assert_eq!(lang0001::run(f).unwrap(), vec!["false"]);
    assert_eq!(native_p(&lang0001::lower_ssa(f).unwrap(), "nonef"), "0");
}

#[test]
fn kael_as_reversed() {
    let src = "fun main() { println([1,2,3].asReversed()) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[3, 2, 1]"]);
    assert_eq!(native_p(&lang0001::lower_ssa(src).unwrap(), "asrev"), "[3, 2, 1]");
}

#[test]
fn gorn_first_last_or_null_and_is_empty() {
    let f = "func main() { let xs = [9,8,7]\nprint(xs.firstOrNull()); print(xs.lastOrNull()) }";
    assert_eq!(ssa::Interp::run_program(&lang0005::golike_with_std(f).unwrap()).unwrap(), vec!["9", "7"]);
    assert_eq!(native_p(&lang0005::golike_with_std(f).unwrap(), "fl"), "9,7");
    let e = "func main() { let xs: [Int] = []\nprint(xs.isEmpty()) }";
    assert_eq!(native_p(&lang0005::golike_with_std(e).unwrap(), "e"), "1");
    let ne = "func main() { let xs = [1]\nprint(xs.isEmpty()) }";
    assert_eq!(native_p(&lang0005::golike_with_std(ne).unwrap(), "ne"), "0");
}
