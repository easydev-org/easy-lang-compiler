// Sylth string methods that RETURN a string type-check as `Str` (trim/replace/upper/lower/join) and
// run correctly on interpreter and native AOT.
//
// The checker's method return-kind table listed list-producing and Int-returning methods but had NO
// Str-returning arm, so `let s: Str = x.trim()` was rejected ("expected Str, got Int") even though the
// lowering returns STy::Str. Fix: trim/replace/upper/upper/lower/lowercase/join return Kind::Str.
// `find`/`len` remain Int; chained string methods (`trim().upper()`) now propagate Str.
use easy_lang_frontends::{lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/strm_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn trim_typechecks_and_runs() {
    let src = "func main() { let s: Str = \"  hi  \".trim(); print(s); }";
    assert!(lang0003::check(src).is_ok());
    assert_eq!(lang0003::run(src).unwrap()[0], "hi");
    assert_eq!(native(src, "t"), "hi");
}

#[test]
fn replace_typechecks_and_runs() {
    let src = "func main() { let s: Str = \"a-b-c\".replace(\"-\", \"+\"); print(s); }";
    assert!(lang0003::check(src).is_ok());
    assert_eq!(lang0003::run(src).unwrap()[0], "a+b+c");
    assert_eq!(native(src, "r"), "a+b+c");
}

#[test]
fn upper_lower_typecheck_and_run() {
    let up = "func main() { let s: Str = \"hi\".upper(); print(s); }";
    assert!(lang0003::check(up).is_ok());
    assert_eq!(native(up, "u"), "HI");
    let lo = "func main() { let s: Str = \"BYE\".lower(); print(s); }";
    assert_eq!(native(lo, "l"), "bye");
}

#[test]
fn chained_string_methods_propagate_str() {
    let src = "func main() { let s: Str = \"  hi  \".trim().upper(); print(s); }";
    assert!(lang0003::check(src).is_ok());
    assert_eq!(native(src, "c"), "HI");
}

#[test]
fn find_stays_int() {
    let src = "func main() { let i: Int = \"hello\".find(\"ll\"); print(i); }";
    assert!(lang0003::check(src).is_ok());
    assert_eq!(native(src, "f"), "2");
    // A Str-typed binding of find() must still be rejected.
    assert!(lang0003::check("func main() { let s: Str = \"x\".find(\"x\"); print(s); }").is_err());
}

#[test]
fn join_typechecks_and_runs_native() {
    // join() type-checks as Str AND runs on native (emit_list_join_native: two-pass copy).
    let src = "func main() { let xs: [Str] = \"a,b,c\".split(\",\"); let s: Str = xs.join(\"-\"); print(s); }";
    assert!(lang0003::check(src).is_ok());
    assert_eq!(lang0003::run(src).unwrap()[0], "a-b-c");
    assert_eq!(native(src, "j"), "a-b-c");
}

#[test]
fn join_edge_cases_native() {
    // empty separator concatenates; single element has no separator.
    assert_eq!(native("func main() { let xs: [Str] = [\"x\", \"y\"]; print(xs.join(\"\")); }", "je"), "xy");
    assert_eq!(native("func main() { let xs: [Str] = [\"solo\"]; print(xs.join(\"-\")); }", "j1"), "solo");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
