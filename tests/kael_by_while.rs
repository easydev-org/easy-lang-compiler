// Kael: `minByOrNull` / `maxByOrNull` (and `minBy` / `maxBy`) and `takeWhile` / `dropWhile`.
//
// All four were unknown methods. Implemented as frontend SSA loops:
//   minByOrNull/maxByOrNull(lambda) -> element whose key(lambda) is smallest/largest (0 if empty)
//   takeWhile(pred) -> longest prefix satisfying pred
//   dropWhile(pred) -> the suffix after the first element that fails pred
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_bywhile_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn min_max_by() {
    let src = "fun main() { println([3,1,2].minByOrNull { it }); println([3,1,2].maxByOrNull { it }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["1", "3"]);
    assert_eq!(native(src, "mm"), "1,3");
}

#[test]
fn min_by_negative_key() {
    // key = -it : smallest key is at it=3
    assert_eq!(native("fun main() { println([3,1,2].minByOrNull { 0 - it }) }", "neg"), "3");
}

#[test]
fn take_while() {
    let src = "fun main() { println([1,2,3,4].takeWhile { it < 3 }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[1, 2]"]);
    assert_eq!(native(src, "take"), "[1, 2]");
}

#[test]
fn drop_while() {
    let src = "fun main() { println([1,2,3,4].dropWhile { it < 3 }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[3, 4]"]);
    assert_eq!(native(src, "drop"), "[3, 4]");
}

#[test]
fn take_drop_while_edges() {
    assert_eq!(native("fun main() { println([1,2,3].takeWhile { it > 9 }) }", "none"), "[]");
    assert_eq!(native("fun main() { println([1,2,3].dropWhile { it < 9 }) }", "all"), "[]");
}
