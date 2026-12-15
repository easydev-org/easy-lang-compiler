// Ruven (lang0002) `Result<T,E>` / `Option<T>` support.
//
// Ruven is Rust-like, so `Result`/`Option` are core abstractions. Previously the frontend had no
// representation for them at all (no `Ty::Result`, no `Ok(...)`/`Err(...)`/`Some`/`None`, no
// `.isOk()`/`.unwrap()`/`.unwrapOr()`), so any such program failed to lower. This test pins both
// the interpreter and the native AOT path, and that they agree.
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
    let path = format!("/tmp/rvres_{}_{}_{}.elf", tag, N.fetch_add(1, Ordering::Relaxed), std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(o.status.success(), "native crashed: {:?}", o.status);
    String::from_utf8_lossy(&o.stdout).lines().collect::<Vec<_>>().join(",")
}
fn norm(x: &str) -> String {
    x.split(',').map(|t| match t.trim() { "true" => "1", "false" => "0", o => o }).collect::<Vec<_>>().join(",")
}

fn check(src: &str, expect_native: &str, tag: &str) {
    let i = interp(src);
    let n = native(src, tag);
    assert_eq!(norm(&i), norm(&n), "interp vs native diverge: src={src}");
    assert_eq!(n, expect_native, "src={src}");
}

#[test]
fn result_ok_isOk_unwrapOr() {
    check(
        "fn main() { let r: Result<i64, str> = Ok(42); print(r.isOk()); print(r.unwrapOr(0)); }",
        "1,42",
        "ok",
    );
}
#[test]
fn result_err_isErr_unwrapOr() {
    check(
        "fn main() { let r: Result<i64, i64> = Err(1); print(r.isErr()); print(r.unwrapOr(7)); }",
        "1,7",
        "err",
    );
}
#[test]
fn result_unwrap_payload() {
    check("fn main() { let r: Result<i64, i64> = Ok(5); print(r.unwrap()); }", "5", "un");
}
#[test]
fn option_some() {
    check(
        "fn main() { let o: Option<i64> = Some(9); print(o.isSome()); print(o.unwrapOr(0)); }",
        "1,9",
        "some",
    );
}
#[test]
fn option_none() {
    check(
        "fn main() { let o: Option<i64> = None; print(o.isNone()); print(o.unwrapOr(11)); }",
        "1,11",
        "none",
    );
}
