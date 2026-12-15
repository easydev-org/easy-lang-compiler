// Kael (lang0001) `a..b` as a first-class IntRange value (Kotlin). Previously `1..5` was only
// valid inside `for`, not as an expression valid to assign / chain. Now it lowers to a list
// [a..=b] (B::Range) usable where a list is expected. interp==native.
use easy_lang_frontends::{lang0001, ssa, ssa_native};

fn interp(src: &str) -> String { let p = lang0001::lower_ssa(src).expect("lower"); ssa::Interp::run_program(&p).expect("run").join(",") }
fn native(src: &str, t: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering}; static N: AtomicUsize = AtomicUsize::new(0);
    let p = lang0001::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kr_{}_{}_{}.elf", t, N.fetch_add(1, Ordering::Relaxed), std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(o.status.success());
    String::from_utf8_lossy(&o.stdout).lines().collect::<Vec<_>>().join(",")
}

#[test]
fn range_bound_to_typed_list() {
    let src = "fun main() { val xs: [i64] = 1..5; println(xs.sum()); println(xs.size) }";
    assert_eq!(interp(src), "15,5");
    assert_eq!(native(src, "b"), "15,5");
}

#[test]
fn range_expression_list_methods() {
    let src = "fun main() { println((1..5).map { it * 2 }.sum()) }";
    assert_eq!(interp(src), "30");
    assert_eq!(native(src, "m"), "30");
}

#[test]
fn inline_range_properties() {
    // Direct `.size`/`.sum()` on an inline range (receiver type inferred as [i64]).
    let src = "fun main() { println((1..5).size); println((1..5).sum()) }";
    assert_eq!(interp(src), "5,15");
    assert_eq!(native(src, "inline"), "5,15");
}

#[test]
fn for_in_range_still_works() {
    let src = "fun main() { for (i in 1..3) { println(i) } }";
    assert_eq!(interp(src), "1,2,3");
    assert_eq!(native(src, "f"), "1,2,3");
}

#[test]
fn range_with_step_still_works() {
    let src = "fun main() { var s = 0\nfor i in 0..10 step 2 { s = s + i }\nprintln(s) }";
    assert_eq!(interp(src), "30");
    assert_eq!(native(src, "s"), "30");
}
