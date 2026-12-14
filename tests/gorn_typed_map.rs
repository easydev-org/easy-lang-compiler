// Gorn: a TYPE-ANNOTATED map declaration `let/var m: {K: V} = {..}` must be a dict, not an array.
//
// `var m: {Int: Int} = {1: 10}` was misclassified: the `: {Int: Int}` annotation was not skipped, so
// the `{...}` was parsed as a fixed-size/array-ish value, printing `0` and rejecting `m[k] = v`
// ("index-set on non-array/non-collection"). The `: [T]` annotation was already skipped; this adds the
// same for a balanced `{...}` map-type annotation, so the var is classified as a dict (like the
// untyped form). Fixed arrays `[T; N]` and dynamic lists `[T]` are unaffected.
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
    let path = format!("/tmp/gorn_typedmap_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("6").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn typed_map_prints() {
    let src = "func main() { var m: {Int: Int} = {1: 10}\nprint(m) }";
    assert_eq!(interp(src), vec!["{1: 10}"]);
    assert_eq!(native(src, "print"), "{1: 10}");
}

#[test]
fn typed_map_index_assign() {
    let src = "func main() { var m: {Int: Int} = {1: 10}\nm[2] = 20\nprint(m) }";
    assert_eq!(interp(src), vec!["{1: 10, 2: 20}"]);
    assert_eq!(native(src, "set"), "{1: 10, 2: 20}");
}

#[test]
fn empty_typed_map_and_index() {
    assert_eq!(native("func main() { var m: {Int: Int} = {}\nprint(m) }", "empty"), "{}");
    assert_eq!(native("func main() { let m: {Int: Int} = {1: 10}\nprint(m[1]) }", "idx"), "10");
}
