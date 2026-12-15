// Regression: native must implement `B::Any` / `B::All` (the no-lambda `xs.any()` / `xs.all()` form).
//
// Before the fix, native had no arm for B::Any/B::All, so `xs.any()` fell to the "other builtins ->
// 0" fallback and printed 0 where the interpreter printed true. (The *lambda* forms
// `xs.any(|x| ..)` were already lowered inline by the frontend and were fine.) Now native folds
// the list: any = OR of (elem != 0), all = AND of (elem != 0) — matching the interpreter's
// truthiness over int elements.
use easy_lang_frontends::{lang0002, ssa, ssa_native};

fn interp(src: &str) -> String {
    let p = lang0002::lower_ssa(src).expect("lower");
    ssa::Interp::run_program(&p).expect("interp").join(",")
}
fn native(src: &str, tag: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let p = lang0002::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/anyall_{}_{}_{}.elf", tag, N.fetch_add(1, Ordering::Relaxed), std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(o.status.success(), "native crashed: {:?}", o.status);
    String::from_utf8_lossy(&o.stdout).lines().collect::<Vec<_>>().join(",")
}
fn norm(x: &str) -> String { x.split(',').map(|t| match t.trim() {"true"=>"1","false"=>"0",o=>o}).collect::<Vec<_>>().join(",") }

#[test]
fn native_any_all_no_lambda() {
    let src = "fn main() { let xs: [i64] = [1,2,3]; print(xs.any()); print(xs.all()); }";
    assert_eq!(norm(&interp(src)), "1,1");
    assert_eq!(native(src, "all1"), "1,1");
}

#[test]
fn native_any_all_with_zero() {
    // any true (5 present), all false (0 present).
    let src = "fn main() { let xs: [i64] = [0,0,5]; print(xs.any()); let ys: [i64] = [1,0]; print(ys.all()); }";
    assert_eq!(norm(&interp(src)), "1,0");
    assert_eq!(native(src, "zero"), "1,0");
}

#[test]
fn native_any_all_empty_and_matches_interp() {
    // Empty list: any=false, all=true (vacuous). Just assert interp==native.
    let src = "fn main() { let xs: [i64] = []; print(xs.any()); print(xs.all()); }";
    assert_eq!(norm(&native(src, "empty")), norm(&interp(src)));
}
