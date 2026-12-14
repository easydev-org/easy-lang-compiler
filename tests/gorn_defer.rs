// Gorn: `defer stmt` — LIFO deferred execution at every `return` and at function end (Go semantics).
//
// `defer` was silently NOT deferred: `defer print(1); print(2)` printed `1,2` (should be `2,1`) and
// multiple defers ran in source order rather than LIFO. `defer` was also not registered anywhere. Fix:
// a `defer <one statement>` records that statement's token range in a per-function shared stack; on
// every `return` (and at function fall-through, when not already terminated) the registered statements
// run in LIFO order on a clone of the current scope. Statement bounds are found structurally because // the lexer drops newlines (a statement ends at `;`, a balanced `(...)` call chain, or end of block).
use easy_lang_compiler::{lang0005, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn interp(src: &str) -> Vec<String> {
    let p = lang0005::golike_with_std(src).expect("gorn lower");
    ssa::Interp::run_program(&p).expect("run")
}

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0005::golike_with_std(src).expect("gorn lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/gorn_defer_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn defer_runs_after_the_rest_of_the_body() {
    let src = "func main() { defer print(1)\nprint(2) }";
    assert_eq!(interp(src), vec!["2", "1"]);
    assert_eq!(native(src, "after"), "2,1");
}

#[test]
fn multiple_defers_run_lifo() {
    let src = "func main() { print(0)\ndefer print(1)\ndefer print(2)\nprint(3) }";
    assert_eq!(interp(src), vec!["0", "3", "2", "1"]);
    assert_eq!(native(src, "lifo"), "0,3,2,1");
}

#[test]
fn defer_runs_on_early_return_before_the_value_returns() {
    let src = "func f() -> i64 { defer print(99)\nreturn 5 }\nfunc main() { print(f()) }";
    assert_eq!(interp(src), vec!["99", "5"]);
    assert_eq!(native(src, "early"), "99,5");
}

#[test]
fn defer_with_a_call_argument() {
    let src = "func main() { let xs = [1, 2, 3]\ndefer print(xs.len())\nprint(7) }";
    assert_eq!(interp(src), vec!["7", "3"]);
    assert_eq!(native(src, "arg"), "7,3");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
