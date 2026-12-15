// Sylth: a function that RETURNS a class instance — the caller sees the returned object's fields.
//
// `func mk() -> Item { var a = Item(); a.v = 7; return a; }` then `x = mk(); print(x.v)` printed the
// EMPTY string (0) because the callee emitted an `ObjRelease` at scope exit BEFORE the `Ret`, dropping
// the returned object to refcount 0 — the caller then read a dead object (nil). Fix: a returned object's
// ownership transfers to the caller — its scope-exit release is skipped (and one retain added so the
// callee's own binding release balances), and a class-returning CALL result is owned by the caller (no
// extra retain). Result: the field reads correctly and the live count returns to 0.
use easy_lang_frontends::{lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/sylth_cret_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn returned_class_field_is_readable() {
    let src = "class Item { var v: Int; }\nfunc mk() -> Item { var a: Item = Item(); a.v = 7; return a; }\nfunc main() { var x: Item = mk(); print(x.v); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "7");
    assert_eq!(native(src, "ret"), "7");
}

#[test]
fn returned_class_through_branches() {
    let src = "class Item { var v: Int; }\nfunc mk(b: Int) -> Item { var a: Item = Item(); if b > 0 { a.v = 7; } else { a.v = 3; } return a; }\nfunc main() { print(mk(1).v); print(mk(0).v); }";
    assert_eq!(lang0003::run(src).unwrap()[0..2].to_vec(), vec!["7", "3"]);
    assert_eq!(native(src, "branch"), "7,3");
}

#[test]
fn returned_class_no_leak() {
    // A returned class that the caller binds and lets go of should leave the live count at 0.
    let src = "class Item { var v: Int; }\nfunc mk() -> Item { var a: Item = Item(); a.v = 5; return a; }\nfunc main() { var x: Item = mk(); print(x.v); }";
    assert_eq!(lang0003::run(src).unwrap().last().map(|s| s.as_str()), Some("live=0"));
}

#[test]
fn returned_class_assigned_to_existing() {
    let src = "class Item { var v: Int; }\nfunc mk() -> Item { var a: Item = Item(); a.v = 9; return a; }\nfunc main() { var x: Item = Item(); x = mk(); print(x.v); }";
    assert_eq!(native(src, "assign"), "9");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
