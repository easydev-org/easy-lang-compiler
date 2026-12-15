// Faleth: bitwise operators `& | ^ << >>` on integers (interpreter + native AOT).
//
// Previously the lexer had no `^`/`<<`/`>>` tokens and the parser/IR/checker had no bitwise operators
// (`5 & 3` was a parse error; `^` an "unexpected byte"). Added frontend `BinOp::{BitAnd,BitOr,BitXor,
// Shl,Shr}`, lexer `^`, `<<`, `>>` (and `&`/`|` usable infix — they only appear prefix as addr-of/lambda),
// parser levels (or < xor < and < shift, above comparison, below additive), typecheck (Int->Int) and
// lowering to the shared SSA bitwise ops (native band/bor/bxor/ishl/sshr).
use easy_lang_frontends::{lang0000_ssa, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn interp_ret(src: &str) -> i64 {
    let p = lang0000_ssa::lower_ssa(src).expect("faleth lower");
    ssa::Interp::run_program_ret(&p).map(|(_, r)| r).expect("run")
}

fn native(src: &str, tag: &str) -> i32 {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0000_ssa::lower_ssa(src).expect("faleth lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/faleth_bits_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    out.status.code().unwrap_or(-1)
}

#[test]
fn and_or_xor() {
    assert_eq!(interp_ret("fn main() -> i64 { return 5 & 3; }"), 1);
    assert_eq!(interp_ret("fn main() -> i64 { return 5 | 2; }"), 7);
    assert_eq!(interp_ret("fn main() -> i64 { return 5 ^ 1; }"), 4);
    assert_eq!(native("fn main() -> i64 { return 5 & 3; }", "and"), 1);
    assert_eq!(native("fn main() -> i64 { return 5 ^ 1; }", "xor"), 4);
}

#[test]
fn shifts() {
    assert_eq!(interp_ret("fn main() -> i64 { return 1 << 3; }"), 8);
    assert_eq!(interp_ret("fn main() -> i64 { return 8 >> 1; }"), 4);
    assert_eq!(native("fn main() -> i64 { return 1 << 3; }", "shl"), 8);
    assert_eq!(native("fn main() -> i64 { return 256 >> 4; }", "shr"), 16);
}

#[test]
fn precedence_and_over_or_and_shift_over_add() {
    // `&` before `|`: 1 | (2 & 0) = 1
    assert_eq!(interp_ret("fn main() -> i64 { return 1 | 2 & 0; }"), 1);
    // `+` before `<<`: (1 + 2) << 1 = 6
    assert_eq!(interp_ret("fn main() -> i64 { return 1 + 2 << 1; }"), 6);
    assert_eq!(native("fn main() -> i64 { return 1 + 2 << 1; }", "prec"), 6);
}

#[test]
fn bitwise_with_variables_mask_roundtrip() {
    // use small values so the process exit code (mod 256) is representable
    let src = "fn main() -> i64 { let x = 100; let k = 45; return (x ^ k) ^ k; }";
    assert_eq!(interp_ret(src), 100);
    assert_eq!(native(src, "roundtrip"), 100);
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
