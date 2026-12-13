// Gorn: Result constructors `Ok`/`Err` and the methods `isOk` / `isErr` / `unwrap` / `unwrapOr`.
//
// These were unsupported (\"unknown method `isOk`\"): `Ok(x)`/`Err(x)` were lowered as ordinary calls
// (unresolved externs) and there was no method dispatch for the Result combinators. Fix: `Ok`/`Err`
// lower to the shared OkNew/ErrNew builtins (a tag+payload block), and `isOk`/`isErr`/`unwrap`/
// `unwrapOr` lower to the Result builtins, with mini_ssa accepting the methods on a variable receiver.
// Verified on interpreter and native AOT.
use easy_lang_compiler::{mini_ssa, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn interp(src: &str) -> Vec<String> {
    let p = mini_ssa::golike_with_std(src).expect("gorn lower");
    ssa::Interp::run_program(&p).expect("run")
}

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = mini_ssa::golike_with_std(src).expect("gorn lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/gorn_result_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn ok_is_ok() {
    let src = "func main() { let r = Ok(42)\nif r.isOk() { print(99) } }";
    assert_eq!(interp(src), vec!["99"]);
    assert_eq!(native(src, "isok"), "99");
}

#[test]
fn err_is_err() {
    let src = "func main() { let r = Err(1)\nprint(r.isErr()) }";
    assert_eq!(interp(src), vec!["true"]);
    assert_eq!(native(src, "iserr"), "1");
}

#[test]
fn unwrap_or_on_err_returns_default() {
    let src = "func main() { let r = Err(1)\nprint(r.unwrapOr(7)) }";
    assert_eq!(interp(src), vec!["7"]);
    assert_eq!(native(src, "unwrapor"), "7");
}

#[test]
fn unwrap_on_ok_returns_payload() {
    let src = "func main() { let r = Ok(5)\nprint(r.unwrap()) }";
    assert_eq!(interp(src), vec!["5"]);
    assert_eq!(native(src, "unwrap"), "5");
}

#[test]
fn result_discrimination_on_both_arms() {
    let src = "func main() { let ok = Ok(3)\nlet bad = Err(0)\nprint(ok.isOk())\nprint(bad.isOk())\nprint(ok.unwrapOr(0))\nprint(bad.unwrapOr(8)) }";
    assert_eq!(interp(src), vec!["true", "false", "3", "8"]);
    assert_eq!(native(src, "both"), "1,0,3,8");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
