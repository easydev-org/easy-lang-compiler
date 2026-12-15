// Ruven: loop `break` / `continue` in `while` and `for .. in lo..hi`.
//
// `break;` / `continue;` were unsupported ("unknown variable `break`"): the lexer did not treat them as
// keywords and there were no Stmt variants/handling. Added Stmt::Break/Continue (parse, check, lower to
// the SSA builder's break_loop/continue_loop, plus the Flint/text lowering). Verified on the interpreter
// and native AOT.
use easy_lang_frontends::{lang0002, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0002::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/ruven_bc_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn break_exits_while() {
    let src = "fn main() { let mut i: i64 = 0; while i < 10 { if i == 3 { break; } print(i); i = i + 1; } }";
    assert_eq!(lang0002::run(src).unwrap(), vec!["0", "1", "2"]);
    assert_eq!(native(src, "wbreak"), "0\n1\n2");
}

#[test]
fn continue_skips_iteration() {
    let src = "fn main() { let mut i: i64 = 0; while i < 6 { i = i + 1; if i == 3 { continue; } print(i); } }";
    assert_eq!(lang0002::run(src).unwrap(), vec!["1", "2", "4", "5", "6"]);
    assert_eq!(native(src, "wcont"), "1\n2\n4\n5\n6");
}

#[test]
fn break_in_for_range() {
    let src = "fn main() { for i in 0..10 { if i == 2 { break; } print(i); } }";
    assert_eq!(native(src, "rbreak"), "0\n1");
}

#[test]
fn break_in_for_range_accepts() {
    // The ownership checker must accept break/continue inside loops.
    assert!(lang0002::lower_ssa("fn main() { for i in 0..5 { if i == 2 { continue; } print(i); } }").is_ok());
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
