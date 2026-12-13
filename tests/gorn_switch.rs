// Gorn: `switch v { case C: ..; default: .. }` runs exactly ONE matching arm (no fallthrough).
//
// Previously the mini_ssa lowering did not understand `switch`/`case`/`default` at all — it dropped those
// keywords and executed every arm body linearly, so `switch 2 { case 1: print(10) case 2: print(20)
// default: print(0) }` printed `10,20,0`. Fix: `switch` is lowered as an if/else chain comparing the
// scrutinee (evaluated once) for equality against each case; `default` becomes the final else; each body
// is its own scope. Verified on interpreter and native AOT.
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
    let path = format!("/tmp/gorn_switch_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

fn case_src(v: i64) -> String {
    format!("func main() {{ let v = {}\nswitch v {{ case 1: print(10)\ncase 2: print(20)\ndefault: print(0) }} }}", v)
}

#[test]
fn switch_runs_only_matching_case() {
    assert_eq!(interp(&case_src(1)), vec!["10"]);
    assert_eq!(interp(&case_src(2)), vec!["20"]);
    assert_eq!(interp(&case_src(9)), vec!["0"]);
}

#[test]
fn switch_native_parity() {
    assert_eq!(native(&case_src(2), "two"), "20");
    assert_eq!(native(&case_src(9), "def"), "0");
}

#[test]
fn switch_without_default_runs_nothing_on_miss() {
    let src = "func main() { let v = 5\nswitch v { case 1: print(1)\ncase 2: print(2) }\nprint(99) }";
    assert_eq!(interp(src), vec!["99"]);
    assert_eq!(native(src, "nodef"), "99");
}

#[test]
fn switch_body_mutates_state() {
    let src = "func main() { var r = 0\nlet v = 2\nswitch v { case 1: r = 100\ncase 2: r = 200\ndefault: r = 300 }\nprint(r) }";
    assert_eq!(interp(src), vec!["200"]);
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
