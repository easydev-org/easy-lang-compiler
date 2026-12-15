// Kael: list constructors `listOf` / `mutableListOf` / `arrayListOf`, and collection `.size` /
// `.length` properties.
//
// `listOf(1,2,3)` was an unresolved extern (and mutableListOf/arrayListOf mis-typed as i64), so the
// core Kotlin list constructors didn't work. They now build a list literal (NewList) and type as a
// list. `.size` / `.length` (Kotlin collection properties, no parens) were lowered as a FIELD access
// ("field access on non-record"); they now lower to the length op.
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_listof_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn list_of_constructs_and_prints() {
    let src = "fun main() { println(listOf(1,2,3)) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[1, 2, 3]"]);
    assert_eq!(native(src, "lit"), "[1, 2, 3]");
}

#[test]
fn list_of_size_property() {
    let src = "fun main() { println(listOf(1,2,3).size) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["3"]);
    assert_eq!(native(src, "size"), "3");
}

#[test]
fn mutable_and_array_list() {
    assert_eq!(native("fun main() { println(mutableListOf(1,2).size) }", "mut"), "2");
    assert_eq!(native("fun main() { println(arrayListOf(5,6,7).size) }", "arr"), "3");
}

#[test]
fn list_of_str_and_hof() {
    assert_eq!(native("fun main() { println(listOf(\"a\",\"b\")) }", "str"), "[a, b]");
    assert_eq!(native("fun main() { println(listOf(1,2,3).map { it * 2 }) }", "map"), "[2, 4, 6]");
}

#[test]
fn map_of_list_value_via_list_of() {
    let src = "fun main() { val m = mapOf(1, listOf(10,20))\nprintln(m[1]) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[10, 20]"]);
    assert_eq!(native(src, "maplist"), "[10, 20]");
}

#[test]
fn string_length_property() {
    assert_eq!(native("fun main() { println(\"hello\".length) }", "strlen"), "5");
}
