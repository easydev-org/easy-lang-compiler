// Gorn: string `substring(start, end)` (native slice, bounds-clamped).
//
// `s.substring(a, b)` was an unknown method; it lowers to the shared Slice coll-op, which the native
// backend already implements for packed strings (clamped to [0, len], empty when start > end).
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
    let path = format!("/tmp/gorn_substr_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn substring_basic() {
    let src = "func main() { print(\"abcdef\".substring(1, 4)) }";
    assert_eq!(interp(src), vec!["bcd"]);
    assert_eq!(native(src, "bcd"), "bcd");
}

#[test]
fn substring_clamped() {
    let src = "func main() { print(\"abc\".substring(1, 99)) }";
    assert_eq!(interp(src), vec!["bc"]);
    assert_eq!(native(src, "clamp"), "bc");
}
