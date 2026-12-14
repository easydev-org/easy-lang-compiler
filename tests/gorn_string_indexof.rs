// Gorn: `s.indexOf(sub)` on a STRING is a substring search (byte offset or -1).
//
// `"hello".indexOf("l")` returned -1 on the interpreter (and crashed on native): `IndexOf` only
// implemented the LIST-membership path (`as_list` of a string is empty -> -1), and native routed
// the string through the list indexer. Both now special-case a string receiver: the interpreter
// uses `find` (byte offset), and native uses the existing `emit_str_find_native`. List `indexOf`
// (element search) is unchanged.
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
    let path = format!("/tmp/gorn_strindexof_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn string_index_of_hit_and_miss() {
    let src = "func main() { print(\"hello\".indexOf(\"l\")); print(\"hello\".indexOf(\"z\")) }";
    assert_eq!(interp(src), vec!["2", "-1"]);
    assert_eq!(native(src, "hit"), "2,-1");
}

#[test]
fn string_index_of_multichar() {
    let src = "func main() { print(\"abcdef\".indexOf(\"cd\")); print(\"abcdef\".indexOf(\"ef\")) }";
    assert_eq!(interp(src), vec!["2", "4"]);
    assert_eq!(native(src, "multi"), "2,4");
}

#[test]
fn list_index_of_unchanged() {
    let src = "func main() { let xs = [10,20,30]\nprint(xs.indexOf(20)); print(xs.indexOf(99)) }";
    assert_eq!(interp(src), vec!["1", "-1"]);
    assert_eq!(native(src, "list"), "1,-1");
}
