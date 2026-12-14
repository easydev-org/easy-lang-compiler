// Gorn: deeply nested list indexing — `xs[i][j]` and `xs[i][j][k]` on both backends.
//
// `[[1,2],[3,4]][0][1]` failed on the interpreter ("index on non-array") and crashed on native: the
// chained-index lowering only kept the element "indexable" when the variable was declared a
// fixed-dimension list-of-list; after the first index it fell back to the numeric-array path for a
// second index on a plain nested list. Fix: after indexing a dynamic list, the element is kept
// indexable (cur_is_list = true), so arbitrary nesting works. Indexing a real scalar out of range
// still just yields Unit (interp) / 0 (native), which is harmless.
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
    let path = format!("/tmp/gorn_nestidx_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn two_level_index() {
    let src = "func main() { let xs = [[1,2],[3,4]]\nprint(xs[0][1]) }";
    assert_eq!(interp(src), vec!["2"]);
    assert_eq!(native(src, "two"), "2");
}

#[test]
fn three_level_index() {
    let src = "func main() { let xs = [[[1,2],[3]]]\nprint(xs[0][1][0]) }";
    assert_eq!(interp(src), vec!["3"]);
    assert_eq!(native(src, "three"), "3");
}

#[test]
fn flat_list_unaffected() {
    let src = "func main() { let xs = [10,20]\nprint(xs[1]) }";
    assert_eq!(interp(src), vec!["20"]);
    assert_eq!(native(src, "flat"), "20");
}
