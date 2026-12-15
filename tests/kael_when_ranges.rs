// Kael `when` range arms (`in lo..hi ->` / `in lo until hi ->`) and guarded/nested `when`, on the
// interpreter and native AOT.
//
// `when (x) { in 0..3 -> ... }` was unsupported ("unexpected in expression: in"). Fix: the subject-`when`
// parser desugars an `in lo..hi` / `in lo until hi` arm into a boolean guard `subject >= lo && subject
// <=/ < hi`, and the checker/lowering treat boolean-guard arm conditions (comparisons / `&&` / `||` /
// `!` / bool literals) as branch tests rather than values to equality-match against the subject.
// Guarded `when { cond -> }` and nested `when` already worked and are pinned here too.
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/when_range_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn when_inclusive_range_arms() {
    let src = "fun bucket(x: i64) -> i64 { return when (x) { in 0..3 -> 1\nin 4..6 -> 2\nelse -> 0 } }\nfun main() { print(bucket(0)); print(bucket(3)); print(bucket(4)); print(bucket(6)); print(bucket(7)) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["1", "1", "2", "2", "0"]);
    assert_eq!(native(src, "inc"), "1,1,2,2,0");
}

#[test]
fn when_until_exclusive_range_arm() {
    let src = "fun g(x: i64) -> i64 { return when (x) { in 0 until 3 -> 1\nelse -> 0 } }\nfun main() { print(g(2)); print(g(3)) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["1", "0"]);
    assert_eq!(native(src, "until"), "1,0");
}

#[test]
fn when_mixed_value_and_range_arms() {
    let src = "fun f(x: i64) -> i64 { return when (x) { 0 -> 99\nin 1..2 -> 50\nelse -> 0 } }\nfun main() { print(f(0)); print(f(2)); print(f(9)) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["99", "50", "0"]);
    assert_eq!(native(src, "mix"), "99,50,0");
}

#[test]
fn guarded_when_on_both_backends() {
    let src = "fun f(x: i64) -> i64 { return when { x < 0 -> -1\nx == 0 -> 0\nelse -> 1 } }\nfun main() { print(f(-5)); print(f(0)); print(f(9)) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["-1", "0", "1"]);
    assert_eq!(native(src, "guard"), "-1,0,1");
}

#[test]
fn nested_when_on_both_backends() {
    let src = "fun main() { val x = 3\nval r = when { x > 5 -> 100\nelse -> when { x == 3 -> 33\nelse -> 11 } }\nprint(r) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["33"]);
    assert_eq!(native(src, "nested"), "33");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
