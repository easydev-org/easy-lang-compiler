// Faleth: a function that RETURNS a struct, called and its fields read, works on interpreter + AOT.
//
// `fn mk() -> P { .. return p; }` then `let q: P; q = mk(); q.x` failed to lower ("no field `x`"):
// assigning a call result to an existing struct var replaced its aggregate entry with
// `(reg, Struct, Vec::new())` — losing the field layout that `let q: P` had established, so `q.x`
// could not resolve a field. Fix: assigning to an existing aggregate keeps its (kind, fields), only
// refreshing the register.
use easy_lang_frontends::{lang0000_ssa, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn interp_ret(src: &str) -> (Vec<String>, i64) {
    let p = lang0000_ssa::lower_ssa(src).expect("faleth lower");
    ssa::Interp::run_program_ret(&p).expect("run")
}

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0000_ssa::lower_ssa(src).expect("faleth lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/faleth_structret_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().collect::<Vec<_>>().join(",")
}

#[test]
fn struct_return_fields_readable_interp_and_native() {
    let src = "struct P { x: i64, y: i64 }\nfn mk() -> P { let p: P; p.x = 3; p.y = 4; return p; }\nfn main() -> i64 { let q: P; q = mk(); print(q.x); print(q.y); return 0; }";
    let (out, _) = interp_ret(src);
    assert_eq!(out, vec!["3".to_string(), "4".to_string()]);
    assert_eq!(native(src, "r"), "3,4");
}

#[test]
fn struct_return_value_used_in_arithmetic() {
    let src = "struct P { x: i64, y: i64 }\nfn mk() -> P { let p: P; p.x = 10; p.y = 20; return p; }\nfn main() -> i64 { let q: P; q = mk(); return q.x + q.y; }";
    let (_, r) = interp_ret(src);
    assert_eq!(r, 30);
}

#[test]
fn struct_return_then_mutate_field() {
    let src = "struct P { x: i64, y: i64 }\nfn mk() -> P { let p: P; p.x = 1; p.y = 2; return p; }\nfn main() -> i64 { let q: P; q = mk(); q.x = q.x + 100; print(q.x); return 0; }";
    let (out, _) = interp_ret(src);
    assert_eq!(out, vec!["101".to_string()]);
}

#[test]
fn struct_return_through_wrapper() {
    let src = "struct P { x: i64 }\nfn inner() -> P { let p: P; p.x = 7; return p; }\nfn outer() -> P { return inner(); }\nfn main() -> i64 { let q: P; q = outer(); print(q.x); return 0; }";
    let (out, _) = interp_ret(src);
    assert_eq!(out, vec!["7".to_string()]);
}

#[test]
fn struct_param_by_ref_still_works() {
    // A ref-struct parameter (unchanged path) still reads fields correctly.
    let src = "struct P { x: i64, y: i64 }\nfn sumP(p: ref P) -> i64 { return p.x + p.y; }\nfn main() -> i64 { let q: P; q.x = 5; q.y = 6; return sumP(q); }";
    let (_, r) = interp_ret(src);
    assert_eq!(r, 11);
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
