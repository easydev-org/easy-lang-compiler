// Native: CODE-SIZE-SAFE runtime recursive container printing at ANY depth.
//
// Previously the native printer recursed at COMPILE time (emit_print_dict_scalar <-> emit_print_list
// expanded the whole helper once per nesting level), so >4 levels of mixed dict/list nesting either
// rendered the innermost container as a pointer (depth cap 8) or hit CodeTooLarge / 60s+ codegen when
// the cap was raised. This replaces that with ONE runtime recursive printer: it walks the value with
// an explicit per-frame stack (enter / separator / element / child-push / close states), so codegen
// is a single fixed-size function regardless of nesting depth. Ints print as decimal, packed strings
// as text, lists as `[e0, e1, ...]`, dicts as `{k: v, ...}` — matching the interpreter exactly.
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
    let path = format!("/tmp/gorn_rtprint_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("8").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

fn check(src: &str, tag: &str) {
    assert_eq!(native(src, tag), interp(src).join(","), "native != interp for {tag}");
}

#[test]
fn five_level_mixed() {
    check("func main() { let x = {1: [{2: {3: [{4: 5}]}}]}\nprint(x) }", "five");
}

#[test]
fn eight_level_dict() {
    check("func main() { let x = {1:{2:{3:{4:{5:{6:{7:{8:9}}}}}}}}\nprint(x) }", "eight");
}

#[test]
fn twelve_level_dict() {
    // Well past the old depth-8 compile cap; codegen stays a single fixed function.
    check("func main() { let x = {1:{2:{3:{4:{5:{6:{7:{8:{9:{10:{11:{12:13}}}}}}}}}}}}\nprint(x) }", "twelve");
}

#[test]
fn dict_of_list_of_dict() {
    check("func main() { let m = {1: [{2: 3}]}\nprint(m) }", "dld");
}

#[test]
fn scalar_and_flat_unaffected() {
    check("func main() { print(42) }", "int");
    check("func main() { let xs = [1,2,3]\nprint(xs) }", "ints");
    check("func main() { let xs = [\"a\",\"b\"]\nprint(xs) }", "strs");
    check("func main() { let m = {\"a\": 1, \"b\": 2}\nprint(m) }", "strkey");
}
