// Sylth (Swift-like) for-range loops: `for i in lo..hi { }` lowered to a while_loop counter.
// Interpreter + native AOT agree.
use easy_lang_frontends::{lang0003, ssa_native};

fn interp(src: &str) -> Vec<String> { lang0003::run(src).expect("run") }
fn native(src: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/sylth_loop_{}_{}.elf_", n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn for_range_sum() {
    let src = "func main() { var s: Int = 0; for i in 0..5 { s = s + i; } print(s); }";
    assert_eq!(interp(src)[0], "10");
    assert_eq!(native(src), "10");
}

#[test]
fn for_range_over_list_index() {
    let src = "func main() { let a: [Int] = [10, 20, 30]; var s: Int = 0; for i in 0..a.len() { s = s + a[i]; } print(s); }";
    assert_eq!(interp(src)[0], "60");
    assert_eq!(native(src), "60");
}

#[test]
fn for_each_over_list() {
    let src = "func main() { let xs: [Int] = [10, 20, 30]; var s: Int = 0; for x in xs { s = s + x; } print(s); }";
    assert_eq!(interp(src)[0], "60");
    assert_eq!(native(src), "60");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
