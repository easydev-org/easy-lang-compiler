// Ruven (lang0002) `?` error-propagation operator.
//
// Rust's `expr?` is the core error-handling idiom: if the operand is `Err`, return it from the
// enclosing function; otherwise yield the `Ok` payload. Ruven had NO `?` at all (parse error
// `expected ';', got Sym("?")`). This pins: success path, error path (propagates the original
// payload), the type-check that `?` requires a Result-returning fn, and interp==native.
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
    let path = format!("/tmp/rtry_{}_{}_{}.elf", tag, N.fetch_add(1, Ordering::Relaxed), std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(o.status.success(), "native crashed: {:?}", o.status);
    String::from_utf8_lossy(&o.stdout).lines().collect::<Vec<_>>().join(",")
}
fn norm(x: &str) -> String { x.split(',').map(|t| match t.trim() { "true" => "1", "false" => "0", o => o }).collect::<Vec<_>>().join(",") }

const PROP: &str = "fn g(x: i64) -> Result<i64, str> { if x < 0 { return Err(\"neg\"); } return Ok(x); }\nfn f(x: i64) -> Result<i64, str> { let y: i64 = g(x)?; return Ok(y + 100); }\nfn main() { print(f(5).unwrapOr(0)); print(f(0 - 1).unwrapOr(999)); }";

#[test]
fn question_propagates_ok_and_err() {
    assert_eq!(interp(PROP), "105,999");
    assert_eq!(native(PROP, "p"), "105,999");
}

#[test]
fn question_chains() {
    // Two `?` in a row: each propagates on Err, unwraps on Ok.
    let src = "fn g(x: i64) -> Result<i64, str> { if x < 0 { return Err(\"neg\"); } return Ok(x); }\nfn f(x: i64) -> Result<i64, str> { let a: i64 = g(x)?; let b: i64 = g(a + 1)?; return Ok(b); }\nfn main() { print(f(3).unwrapOr(0)); print(f(0 - 5).unwrapOr(777)); }";
    assert_eq!(interp(src), "4,777");
    assert_eq!(norm(&native(src, "c")), norm(&interp(src)));
}

#[test]
fn question_requires_result_fn() {
    let src = "fn g(x: i64) -> Result<i64, str> { return Ok(x); }\nfn main() { let y: i64 = g(1)?; print(y); }";
    let e = lang0002::lower_ssa(src).err().expect("must reject `?` in non-Result fn");
    assert!(e.contains("must return Result"), "got: {e}");
}
