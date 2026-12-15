// Sylth's defining feature: VALUE semantics for structs + ARC (reference) semantics for classes.
// These adversarial tests pin the guarantees down (each mutation-independence must hold).
// Interpreter + native AOT.
use easy_lang_frontends::{lang0003, ssa_native};
fn interp(src: &str) -> Vec<String> { lang0003::run(src).expect("run") }
fn native(src: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/sylth_vs_{}_{}.elf_", n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    // ARC deinit markers ("deinit") are interleaved in native stdout; drop them for value checks.
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join("\n")
}

#[test]
fn struct_copy_is_independent() {
    // b = a copies the struct; mutating b must not touch a.
    let src = "struct S { var v: Int }\nfunc main() { var a: S = S(); a.v = 1; var b: S = a; b.v = 2; print(a.v); print(b.v); }";
    assert_eq!(interp(src)[0..2].to_vec(), vec!["1", "2"]);
    assert_eq!(native(src), "1\n2");
}

#[test]
fn struct_pass_by_value() {
    // passing a struct to a function copies it; callee mutation must not affect the caller.
    let src = "struct S { var v: Int }\nfunc bump(s: S) { s.v = 99; }\nfunc main() { var a: S = S(); a.v = 1; bump(a); print(a.v); }";
    assert_eq!(interp(src)[0], "1");
    assert_eq!(native(src), "1");
}

#[test]
fn struct_return_preserves_value() {
    // a function returning a struct yields a real value with fields intact.
    let src = "struct S { var v: Int }\nfunc mk(x: Int) -> S { var s: S = S(); s.v = x; return s; }\nfunc main() { var a: S = mk(7); print(a.v); }";
    assert_eq!(interp(src)[0], "7");
    assert_eq!(native(src), "7");
}

#[test]
fn class_is_reference_semantics() {
    // classes are reference types (ARC): mutations through any binding are visible everywhere.
    let src = "class C { var v: Int }\nfunc set(c: C) { c.v = 42; }\nfunc main() { var a: C = C(); a.v = 1; set(a); print(a.v); }";
    assert_eq!(interp(src)[0], "42");
    assert_eq!(native(src), "42");
}

#[test]
fn class_alias_shares_one_object() {
    let src = "class C { var v: Int }\nfunc main() { var a: C = C(); a.v = 5; var b: C = a; b.v = 9; print(a.v); }";
    assert_eq!(interp(src)[0], "9");   // alias sees the mutation
    assert_eq!(native(src), "9");
}

#[test]
fn two_structs_do_not_share() {
    let src = "struct S { var x: Int; var y: Int; }\nfunc main() { var a: S = S(); var b: S = S(); a.x = 1; b.x = 2; a.y = 3; b.y = 4; print(a.x + a.y); print(b.x + b.y); }";
    assert_eq!(interp(src)[0..2].to_vec(), vec!["4", "6"]);
    assert_eq!(native(src), "4\n6");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
