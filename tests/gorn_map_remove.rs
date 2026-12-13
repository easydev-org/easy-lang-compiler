// Gorn: dict method-form `m.remove(k)` (remove in place, return the removed value or 0).
//
// `m.remove(k)` was an unknown method (only the `delete(m,k)` builtin existed). Added it: it looks
// up the value, removes the key in place via DictRemove, and yields the old value (0 if absent).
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
    let path = format!("/tmp/gorn_rm_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn remove_removes_key() {
    let src = "func main() { let m = {\"a\": 1, \"b\": 2}\nm.remove(\"a\")\nprint(m.len()) }";
    assert_eq!(interp(src), vec!["1"]);
    assert_eq!(native(src, "len"), "1");
}

#[test]
fn remove_returns_value() {
    let src = "func main() { let m = {\"a\": 5}\nprint(m.remove(\"a\")) }";
    assert_eq!(interp(src), vec!["5"]);
    assert_eq!(native(src, "val"), "5");
}
