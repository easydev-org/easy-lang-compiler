// Gorn: the `delete(m, key)` builtin — removes a key from a dict in place.
//
// `delete(m, k)` was passed through as an ordinary call (no definition), so it silently did nothing
// (the dict still had every key — a silent wrong-answer). Implemented as a new CollOp::DictRemove
// (interpreter removes the pair from the dict cell; native shifts subsequent pairs left and
// decrements the count).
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
    let path = format!("/tmp/gorn_del_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn delete_removes_key() {
    let src = "func main() { let m = {\"a\": 1, \"b\": 2}\ndelete(m, \"a\")\nprint(m.len()) }";
    assert_eq!(interp(src), vec!["1"]);
    assert_eq!(native(src, "del"), "1");
}

#[test]
fn delete_keeps_other_keys() {
    let src = "func main() { let m = {\"a\": 1, \"b\": 2}\ndelete(m, \"a\")\nprint(m[\"b\"]) }";
    assert_eq!(interp(src), vec!["2"]);
    assert_eq!(native(src, "keep"), "2");
}

#[test]
fn delete_missing_is_noop() {
    let src = "func main() { let m = {\"a\": 1}\ndelete(m, \"z\")\nprint(m.len()) }";
    assert_eq!(interp(src), vec!["1"]);
    assert_eq!(native(src, "noop"), "1");
}

#[test]
fn delete_int_key_from_three() {
    let src = "func main() { let m = {1: 10, 2: 20, 3: 30}\ndelete(m, 2)\nprint(m.len()) }";
    assert_eq!(interp(src), vec!["2"]);
    assert_eq!(native(src, "intkey"), "2");
}
