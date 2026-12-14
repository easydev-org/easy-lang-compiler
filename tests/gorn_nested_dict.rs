// Gorn: nested-dict indexing on the native AOT backend — `m[k1][k2]`.
//
// `{"a": {"b": 7}}` then `m["a"]["b"]` crashed on native (SIGSEGV): the frontend lowers the second
// index as a ListGet (it cannot see that the value is a dict), and native's list path computed
// `base + 16 + key*8` with the string key (a huge packed word) -> out-of-bounds dereference. Fix:
// a DictGet of a dict whose VALUES are dicts propagates the dict kind (dict_regs), and native now
// also treats a ListGet whose base register is a KNOWN dict as a dict lookup. A dict-of-LIST
// (`{"a":[10,20]}` -> `m["a"][0]`) is unaffected because the list value register is not a dict.
use easy_lang_compiler::{lang0005, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0005::golike_with_std(src).expect("gorn lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/gorn_nestdict_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

fn interp(src: &str) -> Vec<String> {
    let p = lang0005::golike_with_std(src).expect("gorn lower");
    easy_lang_compiler::ssa::Interp::run_program(&p).expect("run")
}

#[test]
fn chained_dict_index() {
    let src = "func main() { let m = {\"a\": {\"b\": 7}}\nprint(m[\"a\"][\"b\"]) }";
    assert_eq!(interp(src), vec!["7"]);
    assert_eq!(native(src, "chain"), "7");
}

#[test]
fn dict_index_through_binding() {
    let src = "func main() { let m = {\"a\": {\"b\": 7}}\nlet x = m[\"a\"]\nprint(x[\"b\"]) }";
    assert_eq!(native(src, "bind"), "7");
}

#[test]
fn dict_of_list_still_indexes() {
    // Regression guard: a list-valued dict must keep list indexing semantics.
    let src = "func main() { let m = {\"a\": [10,20]}\nprint(m[\"a\"][0]) }";
    assert_eq!(interp(src), vec!["10"]);
    assert_eq!(native(src, "dlist"), "10");
}
