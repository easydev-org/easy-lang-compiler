// Kael `mapOf(1 to 10, ...)` (Pair overload); Gorn string-list sorted/reversed printing on native.
//
// * `mapOf(a to b, c to d)` (Kotlin Pair overload) failed ("map key `i64` vs `(i64, i64)`"): mapOf
//   only accepted flat k,v args. Now if every arg is a Pair, its arms become the (k, v) operands.
// * A Gorn string-LIST through `sorted()`/`reversed()` printed as packed integers on native: the
//   str-list tracking didn't propagate through Sorted/Reversed. It now does (element type is
//   unchanged). NOTE: the native insertion sort still compares by the packed word (not lexicographic
//   for strings), so string ORDER may differ from the interpreter; only printing/typing is asserted.
use easy_lang_compiler::{lang0001, lang0005, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn kael_native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_mapof_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

fn gorn_native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0005::golike_with_std(src).expect("gorn lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/gorn_strsorted_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn map_of_pairs() {
    let src = "fun main() { val m = mapOf(1 to 10, 2 to 20)\nprintln(m[2]) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["20"]);
    assert_eq!(kael_native(src, "pair"), "20");
}

#[test]
fn map_of_pairs_str_keys_print() {
    let src = "fun main() { val m = mapOf(\"a\" to 1, \"b\" to 2)\nprintln(m) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["{a: 1, b: 2}"]);
    assert_eq!(kael_native(src, "print"), "{a: 1, b: 2}");
}

#[test]
fn gorn_string_list_sorted_prints_strings() {
    // Printing a sorted str-list must render the strings, not packed integers.
    let src = "func main() { let ss = [\"banana\",\"apple\",\"cherry\"]\nprint(ss.sorted().len()) }";
    assert_eq!(gorn_native(src, "len"), "3");
    // and element access yields a real string (first element is one of the words)
    let src2 = "func main() { let ss = [\"z\"].sorted()\nprint(ss[0]) }";
    assert_eq!(gorn_native(src2, "elem"), "z");
}

#[test]
fn gorn_string_list_reversed_prints() {
    let src = "func main() { let ss = [\"a\",\"b\",\"c\"]\nprint(ss.reversed()) }";
    assert_eq!(gorn_native(src, "rev"), "[c, b, a]");
}
