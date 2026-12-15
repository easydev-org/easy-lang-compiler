// Sylth (lang0003) string interpolation — Swift's `"text\(expr)text"`.
//
// Previously `"n=\(n)"` printed the literal `n=\(n)` (no interpolation). Now a string containing
// `\(..)` is split into literal + expression segments, each expression is stringified (B::Str) and
// concatenated. Verified on interpreter and native AOT.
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
    let path = format!("/tmp/sint_{}_{}_{}.elf", tag, N.fetch_add(1, Ordering::Relaxed), std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(o.status.success(), "native crashed: {:?}", o.status);
    String::from_utf8_lossy(&o.stdout).lines().collect::<Vec<_>>().join(",")
}

#[test]
fn simple_interpolation() {
    let src = "func main() { let n: Int = 5; print(\"n=\\(n)\"); }";
    assert_eq!(interp(src), "n=5");
    assert_eq!(native(src, "s"), "n=5");
}

#[test]
fn multi_segment_and_expression() {
    let src = "func main() { let a: Int = 3; let b: Int = 4; print(\"\\(a)+\\(b)=\\(a + b)\"); }";
    assert_eq!(interp(src), "3+4=7");
    assert_eq!(native(src, "m"), "3+4=7");
}

#[test]
fn interpolation_with_string_var() {
    let src = "func main() { let name: Str = \"world\"; print(\"hello \\(name)!\"); }";
    assert_eq!(interp(src), "hello world!");
    assert_eq!(native(src, "str"), "hello world!");
}
