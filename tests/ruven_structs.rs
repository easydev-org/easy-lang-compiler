// Ruven (Rust-like) user-defined structs: `struct Point { x: i64, y: i64 }`, struct literals
// `Point { x: 3, y: 4 }`, and field access `p.x`. Lowered to SSA records (new_rec/field_get).
// Verified on the interpreter and native AOT.
use easy_lang_frontends::{lang0002, ssa, ssa_native};

fn interp(src: &str) -> Vec<String> {
    ssa::Interp::run_program(&lang0002::lower_ssa(src).expect("lower")).expect("run")
}

fn native(src: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0002::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/ruven_struct_{}_{}.elf_", n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn struct_literal_and_field_sum() {
    let src = "struct Point { x: i64, y: i64 }\nfn main() { let p: Point = Point { x: 3, y: 4 }; print(p.x + p.y); }";
    assert_eq!(interp(src), vec!["7"]);
    assert_eq!(native(src), "7");
}

#[test]
fn struct_field_reads() {
    let src = "struct P { a: i64, b: i64 }\nfn main() { let p: P = P { a: 10, b: 20 }; print(p.a); print(p.b); }";
    assert_eq!(interp(src), vec!["10", "20"]);
    assert_eq!(native(src), "10\n20");
}

#[test]
fn struct_in_function() {
    // struct value built and passed to a function that reads a field
    let src = "struct P { x: i64 }\nfn getx(p: P) -> i64 { return p.x; }\nfn main() { let p: P = P { x: 42 }; print(getx(p)); }";
    assert_eq!(interp(src), vec!["42"]);
    assert_eq!(native(src), "42");
}

#[test]
fn for_range_loop() {
    let src = "fn main() { let mut s: i64 = 0; for i in 0..5 { s = s + i; } print(s); }";
    assert_eq!(interp(src), vec!["10"]);
    assert_eq!(native(src), "10");

    let src = "fn main() { let a: [i64] = [10, 20, 30]; let mut s: i64 = 0; for i in 0..a.len() { s = s + a[i]; } print(s); }";
    assert_eq!(interp(src), vec!["60"]);
    assert_eq!(native(src), "60");
}

#[test]
fn for_each_over_list() {
    let src = "fn main() { let xs: [i64] = [10, 20, 30]; let mut s: i64 = 0; for x in xs { s = s + x; } print(s); }";
    assert_eq!(interp(src), vec!["60"]);
    assert_eq!(native(src), "60");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
