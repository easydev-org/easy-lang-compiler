// Kael: parenthesized `for (x in xs) { .. }` (and typed `for (x: T in xs)`) — the idiomatic Kotlin
// form — in addition to the bare `for x in xs`.
//
// Previously `for (x in xs)` failed to parse ("for var, got `(`"): the parser only accepted a bare
// identifier after `for`. Fix: accept an optional `(` before the loop variable (and an optional
// `: Type` annotation, erased at runtime), closing the `)` before the body.
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_forp_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn parenthesized_for_over_list() {
    let src = "fun main() { val xs = [1, 2, 3]\nvar s = 0\nfor (x in xs) { s = s + x }\nprintln(s) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["6"]);
    assert_eq!(native(src, "list"), "6");
}

#[test]
fn parenthesized_for_over_range() {
    let src = "fun main() { var s = 0\nfor (i in 0..3) { s = s + i }\nprintln(s) }";
    assert_eq!(native(src, "range"), "6");
}

#[test]
fn typed_loop_variable() {
    let src = "fun main() { val xs = [10, 20]\nfor (x: i64 in xs) { println(x) } }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["10", "20"]);
    assert_eq!(native(src, "typed"), "10,20");
}

#[test]
fn bare_for_still_works() {
    let src = "fun main() { val xs = [1, 2]\nvar s = 0\nfor x in xs { s = s + x }\nprintln(s) }";
    assert_eq!(native(src, "bare"), "3");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
