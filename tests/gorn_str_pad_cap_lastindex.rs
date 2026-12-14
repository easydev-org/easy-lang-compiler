// Gorn: string `padStart` / `padEnd` / `capitalize` / `lastIndexOf`.
//
// All four were unknown methods:
//   padStart(n, c) / padEnd(n, c) -> pad with repeated `c` to length n (no-op when already long),
//                                   prepended / appended
//   capitalize()   -> first byte upper-cased, rest unchanged
//   lastIndexOf(s) -> last byte offset of s in the receiver (or -1); native gained a LastIndex
//                     builtin (record-latest over the same byte-scan as find) plus a working
//                     StrLenBytes (was an "emit 0" placeholder).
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
    let path = format!("/tmp/gorn_pad_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn pad_start_end() {
    let src = "func main() { print(\"5\".padStart(3, \"0\")); print(\"5\".padEnd(3, \"0\")) }";
    assert_eq!(interp(src), vec!["005", "500"]);
    assert_eq!(native(src, "pad"), "005,500");
}

#[test]
fn pad_noop_when_long_enough() {
    assert_eq!(native("func main() { print(\"hello\".padStart(3, \"0\")) }", "noop"), "hello");
}

#[test]
fn capitalize() {
    let src = "func main() { print(\"ab\".capitalize()); print(\"a\".capitalize()) }";
    assert_eq!(interp(src), vec!["Ab", "A"]);
    assert_eq!(native(src, "cap"), "Ab,A");
}

#[test]
fn last_index_of() {
    let src = "func main() { print(\"aXbXc\".lastIndexOf(\"X\")); print(\"abc\".lastIndexOf(\"z\")) }";
    assert_eq!(interp(src), vec!["3", "-1"]);
    assert_eq!(native(src, "last"), "3,-1");
}
