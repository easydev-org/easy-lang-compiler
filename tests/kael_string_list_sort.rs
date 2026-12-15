// Kael: `sorted()` / `sortedDescending()` / `reversed()` on a STRING list sort lexicographically
// on native (previously: `sorted()` was rejected as "only defined on str or list, got `[str]`", and
// `sortedDescending()` produced `[c, a, b]` — it compared packed string words as integers).
//
// Two fixes:
//  * The extension rewrite pass now keeps `sorted`/`reversed`/`sortedDescending` on a LIST as
//    builtin calls (B::Sorted / B::Reversed) instead of routing them to the std extension loops
//    (whose accumulator lost its str-list type on native, so the comparison fell back to integers).
//  * `emit_list_sorted_native` now does a LEXICOGRAPHIC comparison when the element list is a string
//    list (emit_str_cmp), emitted in a dedicated block so it doesn't straddle the sort's brif.
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_strsort_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("6").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn sorted_string_list() {
    let src = "fun main() { println(listOf(\"b\",\"a\",\"c\").sorted()) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[a, b, c]"]);
    assert_eq!(native(src, "asc"), "[a, b, c]");
}

#[test]
fn sorted_descending_string_list() {
    let src = "fun main() { println(listOf(\"b\",\"a\",\"c\").sortedDescending()) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[c, b, a]"]);
    assert_eq!(native(src, "desc"), "[c, b, a]");
}

#[test]
fn multi_char_lexicographic() {
    let src = "fun main() { println(listOf(\"pear\",\"apple\",\"fig\").sorted()) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[apple, fig, pear]"]);
    assert_eq!(native(src, "words"), "[apple, fig, pear]");
}

#[test]
fn int_sort_and_reverse_unaffected() {
    assert_eq!(native("fun main() { println(listOf(3,1,2).sorted()) }", "ints"), "[1, 2, 3]");
    assert_eq!(native("fun main() { println(listOf(1,2,3).reversed()) }", "rev"), "[3, 2, 1]");
}
