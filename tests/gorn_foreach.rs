// Gorn (Go-like) for-each loops: `for x in list { }` (alongside C-style `for init; cond; post`).
// Lowered to a while_loop over list length; the token-lowering passes the for-each through to
// lang0005. Interpreter + native AOT agree.
use easy_lang_frontends::{lang0004, ssa, ssa_native};

fn interp(src: &str) -> Vec<String> { ssa::Interp::run_program(&lang0004::to_ssa(src).expect("lower")).expect("run") }
fn native(src: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0004::to_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/gorn_fe_{}_{}.elf_", n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn for_each_prints_elements() {
    let src = "func main() { let xs = [10, 20, 30]; for x in xs { print(x) } }";
    assert_eq!(interp(src), vec!["10", "20", "30"]);
    assert_eq!(native(src), "10\n20\n30");
}

#[test]
fn for_each_accumulates() {
    let src = "func main() { let xs = [10, 20, 30]; let s = 0; for x in xs { s = s + x } print(s) }";
    assert_eq!(interp(src), vec!["60"]);
    assert_eq!(native(src), "60");
}

#[test]
fn c_style_for_still_works() {
    let src = "func main() { let s = 0; for i := 0; i < 5; i = i + 1 { s = s + i } print(s) }";
    assert_eq!(interp(src), vec!["10"]);
    assert_eq!(native(src), "10");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
