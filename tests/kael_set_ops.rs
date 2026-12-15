// Kael: list set operations `intersect` / `union` / `subtract`, and `list + list` printing on native.
//
// * `intersect(other)` kept only the elements of `self` present in `other`; `union(other)` is self
//   then other's not-yet-present elements (deduped); `subtract(other)` removes self's elements that
//   are present in `other`. All were unknown methods; implemented as frontend SSA loops over the
//   existing IndexOf/Append builtins.
// * `[1,2] + [3,4]` (list concatenation) printed a raw pointer on native: list-type inference did
//   not track `BinOp::Add` of two lists, so the result wasn't recognised as a list for printing.
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_setops_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn intersect() {
    let src = "fun main() { println([1,2,3].intersect([2,3,4])) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[2, 3]"]);
    assert_eq!(native(src, "inter"), "[2, 3]");
}

#[test]
fn union() {
    let src = "fun main() { println([1,2].union([2,3])) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[1, 2, 3]"]);
    assert_eq!(native(src, "union"), "[1, 2, 3]");
}

#[test]
fn subtract() {
    let src = "fun main() { println([1,2,3].subtract([2])) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[1, 3]"]);
    assert_eq!(native(src, "sub"), "[1, 3]");
}

#[test]
fn intersect_empty_and_list_concat_print() {
    assert_eq!(native("fun main() { println([1,2].intersect([9])) }", "empty"), "[]");
    // list + list must print as a list, not a pointer.
    let src = "fun main() { println([1,2] + [3,4]) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[1, 2, 3, 4]"]);
    assert_eq!(native(src, "concat"), "[1, 2, 3, 4]");
}
