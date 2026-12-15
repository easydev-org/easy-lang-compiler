// Faleth (systems tier) async/await: an `async fn` returns its value as a task; `await f(args)` spawns
// it as a task and waits for the result. Uses the shared SSA SpawnTask/Await ops. Verified on the
// interpreter and native AOT. With this, all five core languages have async/await.
use easy_lang_frontends::{lang0000_ssa, ssa, ssa_native};

fn interp(src: &str) -> Vec<String> {
    let p = lang0000_ssa::lower_ssa(src).expect("faleth lower");
    ssa::Interp::run_program(&p).expect("run")
}

fn native(src: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0000_ssa::lower_ssa(src).expect("faleth lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/faleth_async_{}_{}.elf_", n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn await_async_fn() {
    let src = "async fn work(x: i64) -> i64 { return x * 2; }\nfn main() -> i64 { let r = await work(21); print(r); return 0; }";
    assert_eq!(interp(src), vec!["42"]);
    assert_eq!(native(src), "42");
}

#[test]
fn await_two_async_fns() {
    let src = "async fn a(x: i64) -> i64 { return x + 1; }\nasync fn b(x: i64) -> i64 { return x * 10; }\nfn main() -> i64 { let r = await a(5) + await b(5); print(r); return 0; }";
    assert_eq!(interp(src), vec!["56"]);
    assert_eq!(native(src), "56");
}

#[test]
fn await_nested() {
    let src = "async fn inc(x: i64) -> i64 { return x + 1; }\nfn main() -> i64 { print(await inc(await inc(40))); return 0; }";
    assert_eq!(interp(src), vec!["42"]);
    assert_eq!(native(src), "42");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
