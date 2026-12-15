// Faleth (lang0000) compile-time integer constants: `const NAME = <int-expr>;`.
//
// Zig has `const x = ...` (evaluated at compile time). Faleth lacked any `const` and rejected
// array sizes / values that weren't literals. Now top-level `const` is parsed, its integer
// expression is folded at compile time (add/sub/mul/div/rem/bitwise/shift, referring to earlier
// consts), and every use site is substituted with the constant literal. interp==native.
use easy_lang_frontends::{lang0000_ssa, ssa, ssa_native};

fn interp(src: &str) -> Vec<String> {
    let p = lang0000_ssa::lower_ssa(src).expect("faleth lower");
    ssa::Interp::run_program(&p).expect("run")
}
fn native(src: &str, tag: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let p = lang0000_ssa::lower_ssa(src).expect("faleth lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/fconst_{}_{}_{}.elf_", tag, N.fetch_add(1, Ordering::Relaxed), std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&o.stdout).lines().collect::<Vec<_>>().join(",")
}

#[test]
fn const_simple_and_expression() {
    let src = "const MAX = 100;\nconst N = MAX / 2 + 1;\nfn main() -> i64 { print(MAX); print(N); return 0; }";
    assert_eq!(interp(src), vec!["100", "51"]);
    assert_eq!(native(src, "e"), "100,51");
}

#[test]
fn const_in_arithmetic_at_use() {
    let src = "const K = 7;\nfn main() -> i64 { print(K * K); return 0; }";
    assert_eq!(interp(src), vec!["49"]);
    assert_eq!(native(src, "a"), "49");
}

#[test]
fn const_rejects_non_constant() {
    // A const referring to a runtime value is a compile error.
    let src = "fn main() -> i64 { const X = 1 + 2; return 0; }";
    assert!(lang0000_ssa::lower_ssa(src).is_err());
}
