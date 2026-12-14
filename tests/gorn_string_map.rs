// Gorn: `s.contains(sub)` on native and `m.containsKey(k)`.
//
// Two defects:
//  * `s.contains(sub)` returned EMPTY on the native backend (interpreter: true). `B::Contains` only
//    implemented the list-membership path; added a string path (find(s, sub) >= 0).
//  * `m.containsKey(k)` was an unknown method. Added it (lowers to keys().contains(k)); `hasKey` too.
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
    let path = format!("/tmp/gorn_str_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn string_contains_native() {
    let src = "func main() { let s = \"hello\"\nprint(s.contains(\"ell\")); print(s.contains(\"zz\")) }";
    assert_eq!(interp(src), vec!["true", "false"]);
    assert_eq!(native(src, "contains"), "1,0");
}

#[test]
fn map_contains_key() {
    let src = "func main() { let m = {\"a\": 1}\nprint(m.containsKey(\"a\")); print(m.containsKey(\"z\")) }";
    assert_eq!(interp(src), vec!["true", "false"]);
    assert_eq!(native(src, "haskey"), "1,0");
}

#[test]
fn map_contains_key_int() {
    let src = "func main() { let m = {1: 10, 2: 20}\nprint(m.containsKey(2)); print(m.containsKey(9)) }";
    assert_eq!(interp(src), vec!["true", "false"]);
    assert_eq!(native(src, "haskeyint"), "1,0");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
