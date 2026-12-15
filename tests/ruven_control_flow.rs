// Ruven (lang0002) Rust-idiom control flow: `loop`, `if let`, and `match` deconstruction of
// Result/Option (with flowing a bound payload into the arm body), plus block-valued arms.
//
// These are core Rust idioms Ruven lacked:
//   - `loop { .. }`            -> parse error "expected ';', got '{'"
//   - `if let Some(x) = o { }` -> parse error "unexpected in expr: Kw(let)"
//   - `match r { Ok(v) => .. }` -> only literal / `_` patterns existed (no payload binding)
use easy_lang_frontends::{lang0002, ssa, ssa_native};

fn interp(src: &str) -> String {
    let p = lang0002::lower_ssa(src).expect("lower");
    ssa::Interp::run_program(&p).expect("interp").join(",")
}
fn native(src: &str, tag: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let p = lang0002::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/rctl_{}_{}_{}.elf", tag, N.fetch_add(1, Ordering::Relaxed), std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(o.status.success(), "native crashed: {:?}", o.status);
    String::from_utf8_lossy(&o.stdout).lines().collect::<Vec<_>>().join(",")
}
fn norm(x: &str) -> String { x.split(',').map(|t| match t.trim() { "true" => "1", "false" => "0", o => o }).collect::<Vec<_>>().join(",") }

fn check(src: &str, want: &str, tag: &str) {
    assert_eq!(interp(src), want, "interp: {src}");
    assert_eq!(norm(&native(src, tag)), norm(want), "native: {src}");
}

#[test]
fn loop_break() {
    check("fn main() { let mut i: i64 = 0; loop { i = i + 1; if i > 3 { break; } } print(i); }", "4", "loop");
}

#[test]
fn if_let_some_else() {
    check("fn main() { let o: Option<i64> = Some(3); if let Some(x) = o { print(x); } else { print(0); } }", "3", "some");
    check("fn main() { let o: Option<i64> = None; if let Some(x) = o { print(x); } else { print(99); } }", "99", "none");
}

#[test]
fn match_result_payload() {
    check("fn main() { let r: Result<i64, i64> = Ok(5); let x: i64 = match r { Ok(v) => v, Err(e) => e }; print(x); }", "5", "ok");
    check("fn main() { let r: Result<i64, i64> = Err(9); let x: i64 = match r { Ok(v) => v, Err(e) => e }; print(x); }", "9", "err");
}

#[test]
fn match_option_payload_block_arms() {
    check("fn main() { let r: Result<i64, i64> = Ok(5); match r { Ok(v) => { print(v); }, Err(e) => { print(e); } } }", "5", "blk");
    check("fn main() { let o: Option<i64> = Some(7); match o { Some(x) => print(x), None => print(0) } }", "7", "opt");
}
