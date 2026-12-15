// A struct's list FIELD prints correctly on native AOT (matching the interpreter).
//
// `print(p.xs)` where `xs` is a list field printed the field's raw heap pointer as a decimal
// integer (garbage) — the register holding a struct field read (`FieldGet`/`ObjGet` of a list-typed
// field) was not recognised as a list. Fix: track which field NAMES receive a list value (any
// FieldSet/ObjSet of a list), program-wide (so a struct returned from one function can have its
// list field printed in another); a FieldGet/ObjGet of such a field is a list and prints `[...]`.
use easy_lang_frontends::{lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/struct_listfield_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn struct_list_field_prints_matching_interpreter() {
    let src = "struct P { var xs: [Int]; var n: Int; }\nfunc main() { var p: P = P(); p.xs = [1, 2, 3]; p.n = 9; print(p.xs); print(p.n); }";
    let out = lang0003::run(src).unwrap();
    assert_eq!(out[0], "[1, 2, 3]");
    assert_eq!(out[1], "9");
    assert_eq!(native(src, "d"), "[1, 2, 3],9");
}

#[test]
fn returned_struct_list_field_prints() {
    // The list field is set in `mk` and printed in `main` — needs cross-function field-list info.
    let src = "struct P { var xs: [Int]; }\nfunc mk() -> P { var p: P = P(); p.xs = [4, 5]; return p; }\nfunc main() { var p: P = mk(); print(p.xs); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "[4, 5]");
    assert_eq!(native(src, "r"), "[4, 5]");
}

#[test]
fn struct_list_field_element_access_still_works() {
    let src = "struct P { var xs: [Int]; }\nfunc mk() -> P { var p: P = P(); p.xs = [4, 5]; return p; }\nfunc main() { var p: P = mk(); print(p.xs.len()); print(p.xs[0]); }";
    assert_eq!(native(src, "e"), "2,4");
}

#[test]
fn scalar_struct_field_unaffected() {
    let src = "struct P { var a: Int; var b: Int; }\nfunc main() { var p: P = P(); p.a = 7; p.b = 8; print(p.a); print(p.b); }";
    assert_eq!(native(src, "s"), "7,8");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
