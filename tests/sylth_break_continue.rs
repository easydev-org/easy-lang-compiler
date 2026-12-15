// Sylth: `break` / `continue` in `while`, `for .. in lo..hi`, and `for .. in list` loops.
//
// These were unsupported ("unexpected `break`"): the lexer did not treat `break`/`continue` as
// keywords, the `Stmt` enum had no variants, and the parser/checker/lowering/rewrites had no arms. Fix:
// add `Stmt::Break` / `Stmt::Continue`, parse `break;` / `continue;`, accept them in the checker, and
// lower to the SSA builder's `break_loop` / `continue_loop` (which jump to the innermost loop's exit /
// head, threading the loop's live variables). Verified on the interpreter and native AOT.
use easy_lang_frontends::{lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/sylth_bc_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn break_exits_while_loop() {
    let src = "func main() { var i: Int = 0; while i < 10 { if i == 3 { break; } print(i); i = i + 1; } }";
    assert_eq!(lang0003::run(src).unwrap()[0..3].to_vec(), vec!["0", "1", "2"]);
    assert_eq!(native(src, "wbreak"), "0,1,2");
}

#[test]
fn continue_skips_the_rest_of_the_iteration() {
    let src = "func main() { var i: Int = 0; while i < 6 { i = i + 1; if i == 3 { continue; } print(i); } }";
    assert_eq!(lang0003::run(src).unwrap()[0..5].to_vec(), vec!["1", "2", "4", "5", "6"]);
    assert_eq!(native(src, "wcont"), "1,2,4,5,6");
}

#[test]
fn break_in_for_range() {
    let src = "func main() { for i in 0..10 { if i == 2 { break; } print(i); } }";
    assert_eq!(native(src, "rbreak"), "0,1");
}

#[test]
fn continue_in_for_in_list() {
    let src = "func main() { let xs: [Int] = [1,2,3,4]; for x in xs { if x == 2 { continue; } print(x); } }";
    assert_eq!(native(src, "lcont"), "1,3,4");
}

#[test]
fn break_out_of_nested_loop_affects_inner_only() {
    let src = "func main() { var i: Int = 0; while i < 3 { var j: Int = 0; while j < 5 { if j == 2 { break; } print(i * 10 + j); j = j + 1; } i = i + 1; } }";
    assert_eq!(native(src, "nested"), "0,1,10,11,20,21");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
