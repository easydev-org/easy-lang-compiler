// Gorn / Kael: list `lastIndexOf(x)` — the last index of an equal element, or -1.
//
// Gorn `xs.lastIndexOf(2)` on a LIST crashed the interpreter (returned 10) and native (SIGSEGV): the
// `LastIndex` builtin only implemented the STRING substring path (`s(arg(0))` on a list is
// invalid). Fix: `LastIndex` now dispatches — a string receiver does a `rfind`, a list receiver scans
// from the end for the last equal element (native: emit_list_lastindexof_native).
// Kael `lastIndexOf(x)` was an unknown list method; it now lowers to the same LastIndex builtin.
use easy_lang_compiler::{lang0001, lang0005, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native_p(p: &easy_lang_compiler::ssa::Program, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let elf = ssa_native::compile_program_elf_for(p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/lastidx_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn gorn_list_last_index() {
    let src = "func main() { let xs = [1,2,3,2]\nprint(xs.lastIndexOf(2)); print(xs.lastIndexOf(9)) }";
    assert_eq!(ssa::Interp::run_program(&lang0005::golike_with_std(src).unwrap()).unwrap(), vec!["3", "-1"]);
    assert_eq!(native_p(&lang0005::golike_with_std(src).unwrap(), "glist"), "3,-1");
}

#[test]
fn gorn_string_last_index_unchanged() {
    let src = "func main() { print(\"aXbXc\".lastIndexOf(\"X\")) }";
    assert_eq!(native_p(&lang0005::golike_with_std(src).unwrap(), "gstr"), "3");
}

#[test]
fn kael_list_last_index() {
    let src = "fun main() { println([1,2,3,2].lastIndexOf(2)); println([1,2].lastIndexOf(9)) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["3", "-1"]);
    assert_eq!(native_p(&lang0001::lower_ssa(src).unwrap(), "klist"), "3,-1");
}
