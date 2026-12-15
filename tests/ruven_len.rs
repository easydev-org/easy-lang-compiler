// Ruven: the free functions `len(x)` / `str_len(x)`.
//
// `len(s)` and `len(xs)` failed to lower ("unresolved extern fn `len`"): the frontend had no builtin
// for them and fell through to an extern call. Fix: special-case `len`/`str_len` in `Expr::Call` to
// the shared length op, which works for both strings and lists on the interpreter and native AOT.
use easy_lang_frontends::{lang0002, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0002::lower_ssa(src).expect("ruven lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/ruven_len_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn len_of_string() {
    let src = "fn main() { let s: str = \"hello\"; print(len(s)); }";
    assert_eq!(lang0002::run(src).unwrap(), vec!["5"]);
    assert_eq!(native(src, "str"), "5");
}

#[test]
fn len_of_list() {
    let src = "fn main() { let xs: [i64] = [1,2,3]; print(len(xs)); }";
    assert_eq!(lang0002::run(src).unwrap(), vec!["3"]);
    assert_eq!(native(src, "list"), "3");
}

#[test]
fn str_len_alias() {
    let src = "fn main() { let s: str = \"abcd\"; print(str_len(s)); }";
    assert_eq!(lang0002::run(src).unwrap(), vec!["4"]);
    assert_eq!(native(src, "alias"), "4");
}

#[test]
fn len_of_empty_inputs() {
    let src = "fn main() { let e: str = \"\"; let xs: [i64] = []; print(len(e)); print(len(xs)); }";
    assert_eq!(native(src, "empty"), "0,0");
}

#[test]
fn len_usable_in_expression() {
    let src = "fn main() { let s: str = \"xyz\"; let n: i64 = len(s) + 10; print(n); }";
    assert_eq!(lang0002::run(src).unwrap(), vec!["13"]);
    assert_eq!(native(src, "expr"), "13");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
