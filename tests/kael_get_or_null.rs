// Kael: list `getOrNull(i)` — element at index i, or null when out of range.
//
// `xs.getOrNull(1)` was unknown on a list ("only defined on str or list"). Added: the checker
// accepts an i64 index and returns a nullable element; lowering is a list DictGet (out-of-range
// yields Unit on the interpreter / 0 on native, i.e. the null marker).
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_getornull_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn get_or_null_hit() {
    let src = "fun main() { val xs = listOf(1,2,3)\nprintln(xs.getOrNull(1)) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["2"]);
    assert_eq!(native(src, "hit"), "2");
}

#[test]
fn get_or_null_miss() {
    let src = "fun main() { val xs = listOf(1,2)\nprintln(xs.getOrNull(9)) }";
    assert_eq!(lang0001::run(src).unwrap(), vec![""]);
    assert_eq!(native(src, "miss"), "0");
}
