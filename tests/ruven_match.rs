// Ruven: `match` expression over literal / `_` wildcard arms.
//
// Was unimplemented (`match` was not even a keyword). Now parses `match subj { pat => expr, ... }`
// and lowers to a nested if/else: the FIRST arm whose pattern equals the subject (or a `_`
// wildcard) wins, writing through a result ref cell. Duplicate arms keep the first.
use easy_lang_frontends::{lang0002, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0002::lower_ssa(src).expect("ruven lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/ruven_match_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("6").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

fn check(src: &str, tag: &str, expect: &str) {
    assert_eq!(lang0002::run(src).unwrap(), vec![expect], "interp {tag}");
    assert_eq!(native(src, tag), expect, "native {tag}");
}

#[test]
fn match_literal_arm() {
    check("fn main() { let x: i64 = 2; let y: i64 = match x { 1 => 10, 2 => 20, _ => 30 }; print(y); }", "lit", "20");
}

#[test]
fn match_wildcard_fallthrough() {
    check("fn main() { let x: i64 = 9; let y: i64 = match x { 1 => 10, _ => 99 }; print(y); }", "wild", "99");
    check("fn main() { let x: i64 = 7; let y: i64 = match x { 1 => 10, 2 => 20, _ => 0 }; print(y); }", "miss", "0");
}

#[test]
fn match_arm_bodies_are_expressions() {
    check("fn main() { let x: i64 = 3; let r: i64 = match x { 1 => x + 100, 3 => x * 2, _ => 0 - 1 }; print(r); }", "expr", "6");
}

#[test]
fn match_first_arm_wins() {
    check("fn main() { let x: i64 = 2; let r: i64 = match x { 2 => 22, 2 => 99, _ => 0 }; print(r); }", "first", "22");
}
