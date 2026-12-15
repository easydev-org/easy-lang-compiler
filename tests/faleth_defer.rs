// Faleth's distinctive `defer`: registered actions run LIFO at block exit and on `return`, and
// (Go semantics) capture their ARGUMENTS at defer time, not at run time. Interpreter + native AOT.
use easy_lang_frontends::{lang0000_ssa, ssa, ssa_native};
fn interp(src: &str) -> Vec<String> { ssa::Interp::run_program(&lang0000_ssa::lower_ssa(src).expect("lower")).expect("run") }
fn native(src: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0000_ssa::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/faleth_defer_{}_{}.elf_", n, uniq_tmp());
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

#[test]
fn defer_runs_on_break() {
    // Go semantics: leaving the loop-body block via `break` runs the defers it registered.
    // i=0,1: defer 7 at natural body exit; i=2: defer 7 then break -> three 7s, then 100.
    let src = "fn main() -> i64 { let i = 0; while i < 5 { defer print(7); if i == 2 { break; } i = i + 1; } print(100); return 0; }";
    assert_eq!(interp(src), vec!["7", "7", "7", "100"]);
    assert_eq!(native(src), "7\n7\n7\n100");
}

#[test]
fn defer_runs_on_continue() {
    // Each iteration's defer runs when `continue` leaves the body (LIFO within the body).
    let src = "fn main() -> i64 { let i = 0; while i < 4 { defer print(i); i = i + 1; if i == 2 { continue; } } return 0; }";
    assert_eq!(interp(src), vec!["0", "1", "2", "3"]);
    assert_eq!(native(src), "0\n1\n2\n3");
}

#[test]
fn defer_runs_on_for_break() {
    let src = "fn main() -> i64 { for k in 0..5 { defer print(k + 10); if k == 1 { break; } } return 0; }";
    assert_eq!(interp(src), vec!["10", "11"]);
    assert_eq!(native(src), "10\n11");
}

#[test]
fn return_inside_loop_unwinds_whole_defer_stack() {
    // Iteration 1's body defer runs at its natural exit (99); iteration 2 returns, unwinding the
    // remaining stack LIFO: body defer (99) then the outer defer (1).
    let src = "fn main() -> i64 { defer print(1); let i = 0; while i < 5 { defer print(99); i = i + 1; if i == 2 { return 0; } } return 1; }";
    assert_eq!(interp(src), vec!["99", "99", "1"]);
    assert_eq!(native(src), "99\n99\n1");
}

#[test]
fn defer_runs_after_return_value_expression_side_effects() {
    // The return expression's side effects happen first (1), THEN the deferred call (2).
    let src = "fn side() -> i64 { print(1); return 7; }\nfn main() -> i64 { defer print(2); return side(); }";
    assert_eq!(interp(src), vec!["1", "2"]);
    assert_eq!(native(src), "1\n2");
}

#[test]
fn nested_blocks_return_unwinds_all_defers_lifo() {
    let src = "fn main() -> i64 { defer print(1); { defer print(2); { defer print(3); return 0; } } }";
    assert_eq!(interp(src), vec!["3", "2", "1"]);
    assert_eq!(native(src), "3\n2\n1");
}

#[test]
fn defer_captures_expression_result_at_defer_time() {
    // `a * 2` is evaluated when the defer is registered (6), not at exit (a becomes 10 -> 20).
    let src = "fn main() -> i64 { let a = 3; defer print(a * 2); a = 10; return 0; }";
    assert_eq!(interp(src), vec!["6"]);
    assert_eq!(native(src), "6");
}

#[test]
fn nested_function_defers_interleave_correctly() {
    // g's defer (2) runs when g returns, before main's defer (3). Output: 1 (g body), 2 (g defer), 3.
    let src = "fn g() -> i64 { defer print(2); print(1); return 0; }\nfn main() -> i64 { defer print(3); g(); return 0; }";
    assert_eq!(interp(src), vec!["1", "2", "3"]);
    assert_eq!(native(src), "1\n2\n3");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
