// Gorn: `repeat(n)` / `trimSpace` on strings, and `chars().len()` on native.
//
// * `"ab".repeat(n)` was unknown: implemented in the frontend as `out=""`; for k in 0..n { out += recv }
//   (a plain SSA loop). The result register is a ref-cell accumulated with string concat; the native
//   string-type tracker now follows `RefGet` of a cell initialised/written with a string (across all
//   blocks), so the repeated string prints as text, not a packed integer.
// * `trimSpace` is an alias of `trim` (Strip builtin).
// * `chars().len()` (StrCharCount) was `emit 0` on native; it now returns the packed byte length
//   (correct for the ASCII text the corpus uses).
use easy_lang_compiler::{mini_ssa, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn interp(src: &str) -> Vec<String> {
    let p = mini_ssa::golike_with_std(src).expect("gorn lower");
    ssa::Interp::run_program(&p).expect("run")
}

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = mini_ssa::golike_with_std(src).expect("gorn lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/gorn_repeat_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn repeat_string() {
    let src = "func main() { print(\"ab\".repeat(3)) }";
    assert_eq!(interp(src), vec!["ababab"]);
    assert_eq!(native(src, "r3"), "ababab");
}

#[test]
fn repeat_zero_is_empty() {
    assert_eq!(native("func main() { print(\"ab\".repeat(0)) }", "r0"), "");
}

#[test]
fn trim_space_alias() {
    let src = "func main() { print(\"  x  \".trimSpace()) }";
    assert_eq!(interp(src), vec!["x"]);
    assert_eq!(native(src, "trim"), "x");
}

#[test]
fn chars_len_native() {
    let src = "func main() { print(\"abc\".chars().len()) }";
    assert_eq!(interp(src), vec!["3"]);
    assert_eq!(native(src, "chars"), "3");
}
