// Kael: `indexOfFirst { pred }` / `indexOfLast { pred }` — first/last index satisfying a predicate.
//
// Both were unknown ("only defined on str or list"). Implemented as frontend SSA scans returning the
// index (or -1 when none matches): indexOfFirst keeps the FIRST match (only sets while unset),
// indexOfLast overwrites so the LAST match wins.
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_idxfirst_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn index_of_first() {
    let src = "fun main() { println([1,2,3].indexOfFirst { it > 1 }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["1"]);
    assert_eq!(native(src, "first"), "1");
    let none = "fun main() { println([1,2,3].indexOfFirst { it > 9 }) }";
    assert_eq!(native(none, "fnone"), "-1");
}

#[test]
fn index_of_last() {
    let src = "fun main() { println([1,2,3,2].indexOfLast { it == 2 }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["3"]);
    assert_eq!(native(src, "last"), "3");
    let none = "fun main() { println([1,2,3].indexOfLast { it > 9 }) }";
    assert_eq!(native(none, "lnone"), "-1");
}
