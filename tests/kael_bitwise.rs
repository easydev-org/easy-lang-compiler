// Kael: word-form bitwise operators `and` / `or` / `xor` / `shl` / `shr` on integers.
//
// These failed to parse ("expected `)`, got Id(`and`)"). Kotlin exposes them as infix functions; here
// they are parsed at a bitwise precedence level (below additive, above comparison) and lowered to the
// shared BinOp::{BitAnd,BitOr,BitXor,Shl,Shr} (interpreter + native AOT + wasm), with checker typing
// Int->Int.
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_bits_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn and_or_xor_shifts() {
    let src = "fun main() { println(5 and 3); println(5 or 2); println(5 xor 1); println(1 shl 3); println(8 shr 1) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["1", "7", "4", "8", "4"]);
    assert_eq!(native(src, "all"), "1,7,4,8,4");
}

#[test]
fn shl_binds_looser_than_add() {
    // 1 + 2 shl 1 == (1 + 2) shl 1 == 6
    assert_eq!(native("fun main() { println(1 + 2 shl 1) }", "prec"), "6");
}

#[test]
fn bitwise_checker_requires_int() {
    // A bitwise op on non-int operands is rejected.
    assert!(lang0001::check("fun main() { println(\"a\" and \"b\") }").is_err());
}

#[test]
fn bitwise_with_variables_and_masks() {
    let src = "fun main() { val a = 12\nval b = 10\nprintln(a and b)\nprintln(a xor b)\nprintln(255 and 15) }";
    // 12&10=8 ; 12^10=6 ; 255&15=15
    assert_eq!(lang0001::run(src).unwrap(), vec!["8", "6", "15"]);
    assert_eq!(native(src, "masks"), "8,6,15");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
