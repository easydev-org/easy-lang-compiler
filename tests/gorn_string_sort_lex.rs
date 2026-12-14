// Gorn: `sorted()` / `sort()` sorts string lists LEXICOGRAPHICALLY on the native AOT backend.
//
// Previously `sorted()` lowered to `B::Sorted`, whose native implementation compared elements by
// their packed 8-byte word — wrong order for strings (and a Cranelift-standalone comparator kept
// SIGSEGVing). Fix: lower `sorted()` in the frontend (mini_ssa) to an explicit in-place insertion
// sort built from plain SSA. `BinOp::Gt` then dispatches to the backend's existing element-type
// comparison — integer compare for [Int], lexicographic compare for [Str] — so the SAME code sorts
// both correctly. The inner loop guards `j >= 0` with an `if` (not `And`, which does not
// short-circuit and would read list[-1]) and the pivot key is kept as a plain register so it keeps
// its string typing through the loop.
use easy_lang_compiler::{lang0005, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0005::golike_with_std(src).expect("gorn lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/gorn_strsort_{}_{}_{}.elf", tag, n, std::process::id());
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
fn string_sort_lexicographic() {
    let src = "func main() { let ss = [\"banana\",\"apple\",\"cherry\"]\nprint(ss.sorted()) }";
    assert_eq!(interp(src), vec!["[apple, banana, cherry]"]);
    assert_eq!(native(src, "abc"), "[apple, banana, cherry]");
}

#[test]
fn string_sort_short_words() {
    let src = "func main() { let ss = [\"c\",\"a\",\"b\"]\nprint(ss.sorted()) }";
    assert_eq!(interp(src), vec!["[a, b, c]"]);
    assert_eq!(native(src, "cab"), "[a, b, c]");
}

#[test]
fn int_sort_still_works() {
    assert_eq!(native("func main() { let xs = [3,1,2]\nprint(xs.sorted()) }", "i3"), "[1, 2, 3]");
    assert_eq!(native("func main() { let xs = [5,3,9,1,7]\nprint(xs.sorted()) }", "i5"), "[1, 3, 5, 7, 9]");
}

#[test]
fn string_sort_preserves_duplicates() {
    let src = "func main() { let ss = [\"b\",\"a\",\"b\",\"a\"]\nprint(ss.sorted()) }";
    assert_eq!(native(src, "dup"), "[a, a, b, b]");
}
