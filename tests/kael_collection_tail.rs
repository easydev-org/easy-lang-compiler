// Kael: collection method tail `joinToString` / `onEach` / `sumOf` / `distinctBy`.
//
// All four were unknown methods ("only defined on str or list"). Implemented:
//  * joinToString(sep) -> Str  (via B::Join)
//  * onEach(lambda) -> List    (runs the lambda per element, returns the list)
//  * sumOf(lambda) -> Int      (folds the lambda's results by addition)
//  * distinctBy(lambda) -> List (keeps the first element per distinct key)
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_tail_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn join_to_string() {
    let src = "fun main() { println([1,2,3].joinToString(\",\")) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["1,2,3"]);
    assert_eq!(native(src, "int"), "1,2,3");
    assert_eq!(native("fun main() { println(listOf(\"a\",\"b\").joinToString(\"-\")) }", "str"), "a-b");
}

#[test]
fn on_each() {
    let src = "fun main() { println([1,2,3].onEach { it }.size) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["3"]);
    assert_eq!(native(src, "oe"), "3");
}

#[test]
fn sum_of() {
    let src = "fun main() { println([1,2,3].sumOf { it * 2 }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["12"]);
    assert_eq!(native(src, "sum"), "12");
}

#[test]
fn distinct_by() {
    let src = "fun main() { println([1,2,2,3,3].distinctBy { it }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[1, 2, 3]"]);
    assert_eq!(native(src, "dist"), "[1, 2, 3]");
    assert_eq!(native("fun main() { println([1,3,5,2,4].distinctBy { it % 2 }) }", "mod"), "[1, 2]");
}
