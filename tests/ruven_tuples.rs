// Ruven (lang0002) tuple types — Rust's canonical way to return multiple values.
//
// Previously `-> (i64, i64)`, `(a, b)` literals, `.0`/`.1` access, and `let (a, b) = ..`
// destructuring all failed to parse ("expected type, got Sym(\"(\")"). Now tuples lower to a
// list value; `.N` reads element N; `let (a, b) = ..` binds elements.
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
    let path = format!("/tmp/rtup_{}_{}_{}.elf", tag, N.fetch_add(1, Ordering::Relaxed), std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(o.status.success(), "native crashed: {:?}", o.status);
    String::from_utf8_lossy(&o.stdout).lines().collect::<Vec<_>>().join(",")
}

#[test]
fn tuple_return_and_field_access() {
    let src = "fn f() -> (i64, i64) { return (1, 2); }\nfn main() { let t: (i64, i64) = f(); print(t.0); print(t.1); }";
    assert_eq!(interp(src), "1,2");
    assert_eq!(native(src, "f"), "1,2");
}

#[test]
fn tuple_destructure() {
    let src = "fn pair() -> (i64, i64) { return (10, 20); }\nfn main() { let (a, b) = pair(); print(a); print(b); }";
    assert_eq!(interp(src), "10,20");
    assert_eq!(native(src, "d"), "10,20");
}

#[test]
fn tuple_three_and_arith() {
    let src = "fn main() { let t: (i64, i64, i64) = (1, 2, 3); print(t.0 + t.1 + t.2); }";
    assert_eq!(interp(src), "6");
    assert_eq!(native(src, "3"), "6");
}
