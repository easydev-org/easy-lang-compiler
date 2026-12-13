// Gorn: postfix methods on a STRING LITERAL, and chaining after `split`.
//
// Two defects found by probing the stdlib tail:
//  * `"hi".upper()` returned the literal unchanged on BOTH backends: `factor`'s Str arm ignored any
//    following `.method(...)` (it just produced the constant). String literals now flow through
//    the same chain-method path as variables.
//  * `"a,b,c".split(",").len()` returned the SPLIT LIST, not its length: the `split` arm `return`ed
//    immediately without chaining, so a following `.len()` / `[i]` was dropped. `split` now chains.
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
    let path = format!("/tmp/gorn_strchain_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn string_literal_methods() {
    let src = "func main() { print(\"hi\".upper()); print(\"HI\".lower()); print(\"  x  \".trim()); print(\"a-b\".replace(\"-\", \"+\")) }";
    assert_eq!(interp(src), vec!["HI", "hi", "x", "a+b"]);
    assert_eq!(native(src, "lit"), "HI,hi,x,a+b");
}

#[test]
fn string_literal_find() {
    assert_eq!(interp("func main() { print(\"hello\".find(\"ll\")) }"), vec!["2"]);
    assert_eq!(native("func main() { print(\"hello\".find(\"ll\")) }", "find"), "2");
}

#[test]
fn split_then_len() {
    let src = "func main() { print(\"a,b,c\".split(\",\").len()) }";
    assert_eq!(interp(src), vec!["3"]);
    assert_eq!(native(src, "splen"), "3");
}

#[test]
fn split_then_index() {
    let src = "func main() { print(\"x-y\".split(\"-\")[1]) }";
    assert_eq!(interp(src), vec!["y"]);
    assert_eq!(native(src, "spidx"), "y");
}
