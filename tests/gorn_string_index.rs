// Gorn: string index `s[i]` yields a one-character string; out of range is empty.
//
// `"abc"[1]` gave an empty result on the interpreter and crashed on native (`ListGet` treated the
// packed string as a list pointer). Both now special-case a string receiver:
//  * interpreter: the char at index i (matches `.chars()`);
//  * native: a 1-byte substring of the packed string (a packed one-char string), and the result
//    register is tracked as a string (str_regs follows ListGet of a string) so it prints as text.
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
    let path = format!("/tmp/gorn_stridx_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn string_index_literal() {
    let src = "func main() { print(\"abc\"[1]) }";
    assert_eq!(interp(src), vec!["b"]);
    assert_eq!(native(src, "lit"), "b");
}

#[test]
fn string_index_variable() {
    let src = "func main() { let s = \"abc\"\nprint(s[0]); print(s[2]) }";
    assert_eq!(interp(src), vec!["a", "c"]);
    assert_eq!(native(src, "var"), "a,c");
}

#[test]
fn string_index_out_of_range_is_empty() {
    let src = "func main() { let s = \"abc\"\nprint(s[9]) }";
    assert_eq!(native(src, "oob"), "");
}

#[test]
fn list_index_unaffected() {
    assert_eq!(native("func main() { let xs = [10,20,30]\nprint(xs[1]) }", "list"), "20");
    assert_eq!(native("func main() { let xs = [\"a\",\"b\"]\nprint(xs[1]) }", "strlist"), "b");
}
