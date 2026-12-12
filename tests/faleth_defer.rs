// Faleth's distinctive `defer`: registered actions run LIFO at block exit and on `return`, and
// (Go semantics) capture their ARGUMENTS at defer time, not at run time. Interpreter + native AOT.
use easy_lang_compiler::{flint_ssa, ssa, ssa_native};
fn interp(src: &str) -> Vec<String> { ssa::Interp::run_program(&flint_ssa::lower_ssa(src).expect("lower")).expect("run") }
fn native(src: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = flint_ssa::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/faleth_defer_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn defers_run_lifo() {
    let src = "fn main() -> i64 { defer print(1); defer print(2); defer print(3); return 0; }";
    assert_eq!(interp(src), vec!["3", "2", "1"]);
    assert_eq!(native(src), "3\n2\n1");
}

#[test]
fn defer_runs_on_return() {
    let src = "fn main() -> i64 { defer print(9); if 1 == 1 { return 0; } return 1; }";
    assert_eq!(interp(src), vec!["9"]);
    assert_eq!(native(src), "9");
}

#[test]
fn defer_captures_args_at_defer_time() {
    // Go semantics: the deferred call sees the value live WHEN IT WAS DEFERRED (1), not later (2).
    let src = "fn main() -> i64 { let x = 1; defer print(x); x = 2; return 0; }";
    assert_eq!(interp(src), vec!["1"]);
    assert_eq!(native(src), "1");
    // compound expression captured: a+b = 30, even though a,b become 0 before exit.
    let src = "fn main() -> i64 { let a = 10; let b = 20; defer print(a + b); a = 0; b = 0; return 0; }";
    assert_eq!(interp(src), vec!["30"]);
    assert_eq!(native(src), "30");
}

#[test]
fn defer_in_nested_block_scope() {
    // inner block's defer runs at ITS exit (before print(3)); outer defer runs at function exit.
    let src = "fn main() -> i64 { { defer print(1); print(2); } print(3); return 0; }";
    assert_eq!(interp(src), vec!["2", "1", "3"]);
    assert_eq!(native(src), "2\n1\n3");
    let src = "fn main() -> i64 { defer print(1); { defer print(2); } print(3); return 0; }";
    assert_eq!(interp(src), vec!["2", "3", "1"]);
    assert_eq!(native(src), "2\n3\n1");
}
