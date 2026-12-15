// Kael: a subject-less `when { a, b -> body }` arm with MULTIPLE comma-separated conditions means OR
// (the arm fires when any of the conditions holds).
//
// Previously `when { x < 0, x > 100 -> 0 ... }` failed to parse ("expected `{`, got `,`"). Fix: after
// the first condition, consume `, cond` repeats and fold them into `||`, so the arm's condition is the
// disjunction.
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_orwhen_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn when_or_conditions_arm() {
    let src = "fun f(x: i64) -> i64 { return when { x < 0, x > 100 -> 0\nelse -> x } }\nfun main() { print(f(-1)); print(f(50)); print(f(200)) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["0", "50", "0"]);
    assert_eq!(native(src, "or2"), "0,50,0");
}

#[test]
fn when_three_or_conditions() {
    let src = "fun f(x: i64) -> i64 { return when { x == 1, x == 2, x == 3 -> 9\nelse -> 0 } }\nfun main() { print(f(1)); print(f(3)); print(f(4)) }";
    assert_eq!(native(src, "or3"), "9,9,0");
}

#[test]
fn when_single_condition_unaffected() {
    let src = "fun f(x: i64) -> i64 { return when { x > 0 -> 1\nelse -> 0 } }\nfun main() { print(f(1)); print(f(-1)) }";
    assert_eq!(native(src, "one"), "1,0");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
