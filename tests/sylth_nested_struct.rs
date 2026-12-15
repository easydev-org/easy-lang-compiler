// Sylth: a struct nested inside another struct — field access through the nesting works on the
// interpreter AND native AOT.
//
// `o.i.v` where `Outer.i: Inner` returned 0 (should be the inner value) on both backends: the free
// lowering helper `field_kind` only resolved CLASS fields, so a struct-valued field never exposed its
// inner struct kind and `o.i.v` fell back to the class/object path (`ObjGet` on a cell) instead of
// chaining `field_get` into the inner record. Fix: `field_kind` also resolves STRUCT fields, so
// `Expr::Field` returns the inner `K::Struct(ix)` and `o.i.v` reads the nested record correctly.
use easy_lang_frontends::{lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/nested_struct_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn nested_struct_set_then_read_matches_interpreter() {
    let src = "struct Inner { var v: Int; }\nstruct Outer { var i: Inner; var n: Int; }\nfunc main() { var o: Outer = Outer(); o.i = Inner(); o.i.v = 7; o.n = 9; print(o.i.v); print(o.n); }";
    assert_eq!(lang0003::run(src).unwrap()[0..2].to_vec(), vec!["7", "9"]);
    assert_eq!(native(src, "set"), "7,9");
}

#[test]
fn build_inner_then_assign_into_outer_field() {
    let src = "struct Inner { var v: Int; }\nstruct Outer { var i: Inner; }\nfunc main() { var inn: Inner = Inner(); inn.v = 7; var o: Outer = Outer(); o.i = inn; print(o.i.v); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "7");
    assert_eq!(native(src, "bta"), "7");
}

#[test]
fn nested_struct_read_without_write_uses_default() {
    // A fresh Outer's inner struct reads its default (0) consistently.
    let src = "struct Inner { var v: Int; }\nstruct Outer { var i: Inner; }\nfunc main() { var o: Outer = Outer(); o.i = Inner(); print(o.i.v); }";
    assert_eq!(native(src, "def"), "0");
}

#[test]
fn three_level_nesting() {
    let src = "struct A { var x: Int; }\nstruct B { var a: A; }\nstruct C { var b: B; }\nfunc main() { var c: C = C(); c.b = B(); c.b.a = A(); c.b.a.x = 42; print(c.b.a.x); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "42");
    assert_eq!(native(src, "deep"), "42");
}

#[test]
fn nested_struct_arithmetic() {
    let src = "struct Inner { var v: Int; }\nstruct Outer { var i: Inner; }\nfunc main() { var o: Outer = Outer(); o.i = Inner(); o.i.v = 20; print(o.i.v + 5); }";
    assert_eq!(native(src, "arith"), "25");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
