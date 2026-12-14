// Gorn: list `join(sep)` and `contains(x)`.
//
// `xs.join(\"-\")` / `xs.contains(x)` were unsupported (\"unknown method `join`\"). Fix: added the
// methods to mini_ssa's dispatch (lowering to the shared Join / Contains builtins, `join` taking the
// separator first). On the native AOT backend `join` of an INT list previously produced an empty
// string (the join helper only handled string elements) — the helper now renders each non-string
// element to a packed string first. `join` results are also typed as strings so they print as text.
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
    let path = format!("/tmp/gorn_join_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn join_int_list() {
    let src = "func main() { let xs = [1,2,3]\nprint(xs.join(\"-\")) }";
    assert_eq!(interp(src), vec!["1-2-3"]);
    assert_eq!(native(src, "ints"), "1-2-3");
}

#[test]
fn join_str_list() {
    let src = "func main() { let xs = [\"a\",\"b\"]\nprint(xs.join(\",\")) }";
    assert_eq!(interp(src), vec!["a,b"]);
    assert_eq!(native(src, "strs"), "a,b");
}

#[test]
fn join_single_and_empty_sep() {
    assert_eq!(native("func main() { let xs = [7]\nprint(xs.join(\"-\")) }", "one"), "7");
    assert_eq!(native("func main() { let xs = [1,2]\nprint(xs.join(\"\")) }", "nosep"), "12");
}

#[test]
fn join_negative_numbers() {
    let src = "func main() { let xs = [-1,-2,3]\nprint(xs.join(\",\")) }";
    assert_eq!(interp(src), vec!["-1,-2,3"]);
    assert_eq!(native(src, "neg"), "-1,-2,3");
}

#[test]
fn contains_on_int_and_str_lists() {
    let ints = "func main() { let xs = [1,2,3]\nprint(xs.contains(2))\nprint(xs.contains(9)) }";
    assert_eq!(interp(ints), vec!["true", "false"]);
    assert_eq!(native(ints, "ints"), "1,0");
    let strs = "func main() { let xs = [\"a\",\"b\"]\nprint(xs.contains(\"b\"))\nprint(xs.contains(\"z\")) }";
    assert_eq!(interp(strs), vec!["true", "false"]);
    assert_eq!(native(strs, "strs"), "1,0");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
