// Gorn: a string-keyed dict's `keys()` is a string-list on native (element access / printing).
//
// `m.keys()[0]` / `print(m.keys())` rendered the packed strings as huge integers
// (e.g. 90071992547409921) — the str-list inference for `Keys` compared the WRONG register: it
// checked the DictSet RESULT register instead of the dict OPERAND (args[0]), so the "string-keyed"
// test never fired for dicts built with DictSet. Fixed to compare `da.first() == dict`.
use easy_lang_compiler::{mini_ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = mini_ssa::golike_with_std(src).expect("gorn lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/gorn_strkeys_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn string_keys_element_is_string() {
    let src = "func main() { let m = {\"b\": 1, \"a\": 2}\nlet ks = m.keys()\nprint(ks[0]) }";
    let n = native(src, "elem");
    assert!(n == "b" || n == "a", "expected a key string, got {n:?}");
}

#[test]
fn string_keys_list_prints_as_strings() {
    let src = "func main() { let m = {\"b\": 1, \"a\": 2}\nprint(m.keys()) }";
    assert_eq!(native(src, "list"), "[b, a]");
}

#[test]
fn string_values_still_work() {
    // Sanity: str-valued dict indexing is unaffected.
    let src = "func main() { let m = {1: \"hi\"}\nprint(m[1]) }";
    assert_eq!(native(src, "vals"), "hi");
}
