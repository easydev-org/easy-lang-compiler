// Struct values print correctly on the native AOT backend (matching the interpreter), including a
// struct RETURNED from a function.
//
// Sylth (and other value-semantics tiers) lower a struct to a record held in a cell
// (`NewRec` + `RefNew`). The native backend's Print had no record branch, so `print(struct)` on the
// stack printed the cell pointer as a decimal integer (garbage). And a struct returned from a
// function wasn't recognised as a record at the call site. Fixes:
//   * `Print` renders a rec-cell as `{f: v, ...}` + newline by loading the cell, then each field at
//     `record + field_index[f]*8`, in declaration order;
//   * a program-wide fixpoint (`functions_returning_rec`) marks a call result as a rec-cell when its
//     callee returns a struct, carrying the field-name list — so `print(f(...))` and wrappers work.
use easy_lang_frontends::{lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/struct_print_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn struct_whole_prints_matching_interpreter() {
    let src = "struct P { var x: Int; var y: Int; }\nfunc main() { var p: P = P(); p.x = 3; p.y = 4; print(p); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "{x: 3, y: 4}");
    assert_eq!(native(src, "w"), "{x: 3, y: 4}");
}

#[test]
fn returned_struct_prints() {
    let src = "struct P { var x: Int; var y: Int; }\nfunc mk() -> P { var p: P = P(); p.x = 5; p.y = 6; return p; }\nfunc main() { print(mk()); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "{x: 5, y: 6}");
    assert_eq!(native(src, "r"), "{x: 5, y: 6}");
}

#[test]
fn returned_struct_through_wrapper_prints() {
    let src = "struct P { var x: Int; }\nfunc inner() -> P { var p: P = P(); p.x = 9; return p; }\nfunc outer() -> P { return inner(); }\nfunc main() { print(outer()); }";
    assert_eq!(native(src, "wr"), "{x: 9}");
}

#[test]
fn struct_fields_still_print_individually() {
    let src = "struct P { var x: Int; var y: Int; }\nfunc mk() -> P { var p: P = P(); p.x = 3; p.y = 4; return p; }\nfunc main() { var q: P = mk(); print(q.x); print(q.y); }";
    assert_eq!(native(src, "fld"), "3,4");
}

#[test]
fn struct_value_semantics_preserved() {
    // Copy then mutate the copy: the original is unchanged (value semantics) — print both.
    let src = "struct P { var x: Int; }\nfunc main() { var a: P = P(); a.x = 1; var b: P = a; b.x = 2; print(a); print(b); }";
    assert_eq!(lang0003::run(src).unwrap()[0..2].to_vec(), vec!["{x: 1}", "{x: 2}"]);
    assert_eq!(native(src, "vs"), "{x: 1},{x: 2}");
}

// ---- Kael data classes print on native (record base directly, sorted fields, string __type) ----

fn kael_native(src: &str, tag: &str) -> String {
    use easy_lang_frontends::lang0001;
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_struct_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn kael_data_class_prints_matching_interpreter() {
    use easy_lang_frontends::lang0001;
    let src = "data class P(x: i64, y: i64)\nfun main() { val p = P(3, 4)\nprintln(p) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["{__type: P, x: 3, y: 4}"]);
    assert_eq!(kael_native(src, "kdc"), "{__type: P, x: 3, y: 4}");
}

#[test]
fn kael_data_class_fields_print() {
    let src = "data class P(x: i64, y: i64)\nfun main() { val p = P(7, 8)\nprintln(p.x); println(p.y) }";
    assert_eq!(kael_native(src, "kdcf"), "7,8");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
