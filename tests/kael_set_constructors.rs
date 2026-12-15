// Kael: `setOf` / `mutableSetOf` / `hashSetOf` (deduped) and `mutableMapOf` / `hashMapOf`.
//
// `setOf(..)`/`mutableSetOf(..)` mis-typed as i64 (field access failed), and `mutableMapOf` failed
// to index with a str key. They now build a list literal (deduped via SetNew) / a dict respectively,
// typed as list/map, so `.size` and `m[k]` work on both backends.
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_set_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn set_of_dedups() {
    let src = "fun main() { val s = setOf(1,2,2,3,3,3)\nprintln(s.size) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["3"]);
    assert_eq!(native(src, "set"), "3");
}

#[test]
fn mutable_set_of() {
    assert_eq!(lang0001::run("fun main() { val s = mutableSetOf(1,2,3)\nprintln(s.size) }").unwrap(), vec!["3"]);
    assert_eq!(native("fun main() { val s = mutableSetOf(5,6,7)\nprintln(s) }", "mset"), "[5, 6, 7]");
}

#[test]
fn set_of_print_deduped() {
    let src = "fun main() { val s = setOf(1,2,2,3)\nprintln(s) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[1, 2, 3]"]);
    assert_eq!(native(src, "print"), "[1, 2, 3]");
}

#[test]
fn mutable_map_of_str_key() {
    let src = "fun main() { val m = mutableMapOf(\"a\", 1, \"b\", 2)\nprintln(m[\"b\"]) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["2"]);
    assert_eq!(native(src, "mmap"), "2");
}

#[test]
fn set_of_empty_and_contains() {
    assert_eq!(native("fun main() { println(setOf().size) }", "empty"), "0");
    assert_eq!(native("fun main() { println(setOf(1,2,3).contains(2)) }", "has"), "1");
}
