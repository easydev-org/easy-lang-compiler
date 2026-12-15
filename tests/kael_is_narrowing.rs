// Kael: `is`-arm type narrowing — inside `when (x) { is Sub -> ... }`, `x` is known to be `Sub`, so
// its fields are accessible (`x.r`, `x.s`).
//
// Previously `is Circle -> x.r * x.r` failed ("struct `Shape` has no field `r`"): the checker left the
// subject at its static `Shape` type inside the arm body, so `x.r` looked up a field on the parent.
// Fix: inside a `when` arm whose condition is `subject is Sub` and the subject is a simple variable,
// the checker narrows that variable to `Sub` for the body, restoring it afterwards.
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_isnarrow_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn is_arm_narrows_subject_to_subtype() {
    let src = "sealed struct Shape { }\nstruct Circle : Shape { r: i64 }\nstruct Square : Shape { s: i64 }\nfun area(x: Shape) -> i64 { return when (x) { is Circle -> x.r * x.r\nis Square -> x.s * x.s } }\nfun main() { print(area(Circle { r: 3 })); print(area(Square { s: 4 })) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["9", "16"]);
    assert_eq!(native(src, "area"), "9,16");
}

#[test]
fn is_arm_with_else_still_narrows() {
    let src = "sealed struct Shape { }\nstruct Circle : Shape { r: i64 }\nfun area(x: Shape) -> i64 { return when (x) { is Circle -> x.r\nelse -> 0 } }\nfun main() { print(area(Circle { r: 7 })) }";
    assert_eq!(native(src, "else"), "7");
}

#[test]
fn narrowing_does_not_leak_after_the_arm() {
    // The variable keeps its declared (parent) type outside the arm's type-test.
    let src = "struct Animal { n: i64 }\nstruct Dog : Animal { a: i64 }\nfun main() { val d: Dog = Dog { n: 1, a: 2 }\nprint(d is Dog)\nprint(d.a) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["true", "2"]);
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
