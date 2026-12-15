// Kael: `takeLast` / `dropLast` and `windowed(n, step)`.
//
// `takeLast(n)` / `dropLast(n)` were unknown list methods; `windowed(n, step)` (with a step) was
// rejected ("windowed(n) takes 1 arg"). Implemented:
//   takeLast(n) -> last min(n,len) elements      (clamped)
//   dropLast(n) -> all but the last min(n,len)   (clamped)
//   windowed(n[, step]) -> windows of size n starting every `step` (default 1); count is
//                          (len-n)/step + 1 when len>=n else 0.
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_tailwin_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn take_last() {
    let src = "fun main() { println([1,2,3,4].takeLast(2)) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[3, 4]"]);
    assert_eq!(native(src, "tl"), "[3, 4]");
}

#[test]
fn drop_last() {
    let src = "fun main() { println([1,2,3,4].dropLast(2)) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[1, 2]"]);
    assert_eq!(native(src, "dl"), "[1, 2]");
}

#[test]
fn take_last_clamps() {
    assert_eq!(native("fun main() { println([1,2].takeLast(9)) }", "oob"), "[1, 2]");
    assert_eq!(native("fun main() { println([1,2].dropLast(9)) }", "dlob"), "[]");
}

#[test]
fn windowed_default_step() {
    let src = "fun main() { println([1,2,3,4].windowed(2)) }";
    assert_eq!(native(src, "w1"), "[[1, 2], [2, 3], [3, 4]]");
}

#[test]
fn windowed_with_step() {
    let src = "fun main() { println([1,2,3,4,5].windowed(2, 2)) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[[1, 2], [3, 4]]"]);
    assert_eq!(native(src, "w2"), "[[1, 2], [3, 4]]");
    assert_eq!(native("fun main() { println([1,2,3,4,5,6].windowed(3, 2)) }", "w3"), "[[1, 2, 3], [3, 4, 5]]");
}

#[test]
fn windowed_larger_than_list_is_empty() {
    assert_eq!(native("fun main() { println([1,2].windowed(5)) }", "big"), "[]");
}
