// Faleth (systems tier) C-style `enum`: `enum Name { V0, V1, ... }`.
//
// Faleth, refining C/Zig, now has the C-style (payload-free) enum it was missing. It is implemented
// purely in the frontend as a COMPILE-TIME substitution: each variant gets ordinal 0,1,2,…, and every
// use site `Name.Vi` is rewritten to the integer ordinal `i` — i.e. a plain `i64` tag. This is exactly
// the family ABI's model for `enum E` (abi-v1.md §2: "enum E : { tag: u32 }"), so it adds ZERO runtime
// cost and no new AST/SSA node. Payload enums stay expressed as a tagged struct (also the ABI shape).
//
// `union` (unsafe type punning / shared storage) is deliberately NOT implemented — that is the
// memory-unsafety class this language exists to remove; use a tagged struct instead.
use easy_lang_frontends::{lang0000_ssa, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn interp(src: &str) -> Vec<String> {
    let p = lang0000_ssa::lower_ssa(src).expect("faleth lower");
    ssa::Interp::run_program(&p).expect("run")
}
fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0000_ssa::lower_ssa(src).expect("faleth lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/faleth_enum_{}_{}_{}.elf_", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(out.status.code(), Some(0), "native must exit cleanly");
    String::from_utf8_lossy(&out.stdout).lines().collect::<Vec<_>>().join(",")
}

#[test]
fn enum_variants_are_ordinals() {
    let src = "enum Color { RED, GREEN, BLUE }\nfn main() -> i64 { print(Color.RED); print(Color.GREEN); print(Color.BLUE); return 0; }";
    assert_eq!(interp(src), vec!["0", "1", "2"]);
    assert_eq!(native(src, "ord"), "0,1,2");
}

#[test]
fn enum_value_compare() {
    let src = "enum E { A, B, C }\nfn main() -> i64 { let x = E.B; if x == E.B { print(1); } else { print(0); } return 0; }";
    assert_eq!(interp(src), vec!["1"]);
    assert_eq!(native(src, "cmp"), "1");
}

#[test]
fn enum_in_switch() {
    let src = "enum State { Idle, Run, Stop }\nfn main() -> i64 { let s = State.Run; switch s { case 1 { print(100); } default { print(0); } } return 0; }";
    assert_eq!(interp(src), vec!["100"]);
    assert_eq!(native(src, "switch"), "100");
}

#[test]
fn enum_switch_on_member() {
    let src = "enum State { Idle, Run, Stop }\nfn main() -> i64 { switch State.Stop { case 2 { print(2); } default { print(9); } } return 0; }";
    assert_eq!(interp(src), vec!["2"]);
    assert_eq!(native(src, "swmember"), "2");
}

#[test]
fn enum_optional_trailing_semicolon() {
    let src = "enum E { A, B };\nfn main() -> i64 { print(E.B); return 0; }";
    assert_eq!(interp(src), vec!["1"]);
    assert_eq!(native(src, "semi"), "1");
}

#[test]
fn union_is_rejected() {
    // `union` (unsafe shared-storage punning) is intentionally not a Faleth feature.
    let src = "union U { a: i64, b: i64 }\nfn main() -> i64 { return 0; }";
    assert!(lang0000_ssa::lower_ssa(src).is_err(), "union must be rejected");
}
