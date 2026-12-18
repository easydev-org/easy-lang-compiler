// Gorn: bitwise operators `& | ^ << >>` on integers (interpreter + native AOT).
//
// Gorn had NO bitwise operators: the lang0005 lexer didn't tokenize `^`/`<<`/`>>` and the lang0004
// (Gorn→Flint) lexer rejected `^` outright ("unexpected byte 0x5e"), so `12 ^ 10` was a parse error.
// Added the operators in both lexers plus a bitwise precedence level (| < ^ < & < shift) between the
// additive and comparison levels, lowering to the shared BinOp::* bitwise ops.
use easy_lang_frontends::{lang0005, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn interp(src: &str) -> Vec<String> {
    let p = lang0005::compile_gorn(src).expect("gorn lower");
    ssa::Interp::run_program(&p).expect("run")
}

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0005::compile_gorn(src).expect("gorn lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/gorn_bits_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn and_or_xor_shifts() {
    let src = "func main() { print(12 & 10); print(5 | 2); print(12 ^ 10); print(1 << 3); print(16 >> 2) }";
    assert_eq!(interp(src), vec!["8", "7", "6", "8", "4"]);
    assert_eq!(native(src, "all"), "8,7,6,8,4");
}

#[test]
fn bitwise_precedence() {
    // `&` tighter than `|`: 1 | (2 & 0) = 1. `+` tighter than `<<`: (1+2)<<1 = 6.
    assert_eq!(native("func main() { print(1 | 2 & 0) }", "p1"), "1");
    assert_eq!(native("func main() { print(1 + 2 << 1) }", "p2"), "6");
}

#[test]
fn xor_roundtrip() {
    let src = "func main() { var x = 100\nvar k = 45\nprint((x ^ k) ^ k) }";
    assert_eq!(interp(src), vec!["100"]);
    assert_eq!(native(src, "rt"), "100");
}

#[test]
fn logical_operators_unaffected() {
    // `&&` / `||` are logical (lowered to And/Or), not bitwise. `true && false` -> false (0),
    // `true || false` -> true (1). (This previously asserted 0,0, encoding the old bug where
    // the `true`/`false` literals themselves were mis-parsed as 0.)
    let src = "func main() { print(true && false); print(true || false) }";
    assert_eq!(native(src, "logic"), "false,true");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
