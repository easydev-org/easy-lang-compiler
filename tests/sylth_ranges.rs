// Sylth (lang0003) Swift-style range operators: `a..<b` (half-open) and `a...b` (closed) in `for`.
//
// Sylth only accepted the Rust-like `a..b` (half-open). Swift's canonical loop forms `0..<n`
// (half-open) and `0...n` (inclusive) both failed to parse ("unexpected in expr: Sym(<)").
// Now: `..` and `..<` are half-open; `...` is inclusive (lowered as hi+1 exclusive). interp==native.
use easy_lang_frontends::{lang0003, ssa, ssa_native};

fn interp(src: &str) -> String {
    let p = lang0003::lower_ssa(src).expect("lower");
    ssa::Interp::run_program(&p).expect("interp").join(",")
}
fn native(src: &str, tag: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/syrange_{}_{}_{}.elf", tag, N.fetch_add(1, Ordering::Relaxed), std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(o.status.success(), "native crashed: {:?}", o.status);
    String::from_utf8_lossy(&o.stdout).lines().collect::<Vec<_>>().join(",")
}

#[test]
fn half_open_range() {
    let src = "func main() { for i in 0..<3 { print(i); } }";
    assert_eq!(interp(src), "0,1,2");
    assert_eq!(native(src, "ho"), "0,1,2");
}

#[test]
fn closed_range() {
    let src = "func main() { for i in 0...3 { print(i); } }";
    assert_eq!(interp(src), "0,1,2,3");
    assert_eq!(native(src, "cl"), "0,1,2,3");
}

#[test]
fn rust_style_range_still_works() {
    let src = "func main() { for i in 0..3 { print(i); } }";
    assert_eq!(interp(src), "0,1,2");
    assert_eq!(native(src, "rs"), "0,1,2");
}

#[test]
fn closed_range_nonzero_lo() {
    let src = "func main() { for i in 2...5 { print(i); } }";
    assert_eq!(interp(src), "2,3,4,5");
    assert_eq!(native(src, "nz"), "2,3,4,5");
}
