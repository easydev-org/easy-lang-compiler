// Sylth: bitwise operators `& | ^ << >>` on integers (interpreter + native AOT).
//
// Previously the lexer didn't recognize `<<`/`>>` and the parser had no bitwise precedence levels, so
// `5 & 3` failed to parse ("expected `)`, got `&`"). Added BinOp::{BitAnd,BitOr,BitXor,Shl,Shr} (SSA
// interpreter + native Cranelift `band/bor/bxor/ishl/sshr` + wasm), lexer `<<`/`>>`, and parser levels
// (or < xor < and < shift, above comparisons, below additive), with checker/lowering wiring.
use easy_lang_frontends::{lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/sylth_bits_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn and_or_xor_shifts() {
    let src = "func main() { print(5 & 3); print(5 | 2); print(5 ^ 1); print(1 << 3); print(8 >> 1); }";
    assert_eq!(lang0003::run(src).unwrap()[0..5].to_vec(), vec!["1", "7", "4", "8", "4"]);
    assert_eq!(native(src, "all"), "1,7,4,8,4");
}

#[test]
fn bitwise_precedence_and_over_or() {
    // `&` binds tighter than `|`: 1 | (2 & 0) = 1.
    assert_eq!(native("func main() { print(1 | 2 & 0); }", "andor"), "1");
}

#[test]
fn shift_binds_looser_than_add() {
    // `+` binds tighter than `<<`: (1 + 2) << 1 = 6.
    assert_eq!(native("func main() { print(1 + 2 << 1); }", "shladd"), "6");
}

#[test]
fn bitwise_in_expression_and_variable() {
    let src = "func main() { let a: Int = 12; let b: Int = 10; let m: Int = a & b; print(m); print(a ^ b); }";
    // 12 & 10 = 8 ; 12 ^ 10 = 6
    assert_eq!(lang0003::run(src).unwrap()[0..2].to_vec(), vec!["8", "6"]);
    assert_eq!(native(src, "vars"), "8,6");
}

#[test]
fn cxor_mask_roundtrip() {
    // (x ^ k) ^ k == x
    let src = "func main() { let x: Int = 12345; let k: Int = 6789; print((x ^ k) ^ k); }";
    assert_eq!(native(src, "roundtrip"), "12345");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
