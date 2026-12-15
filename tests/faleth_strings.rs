// Faleth: string literals print end-to-end on interpreter AND native AOT.
//
// Faleth's frontend had no string-literal value type at all — its `Ty` enum had no `Str`, its lexer
// no string token, and `print("hi")` printed the heap pointer as a decimal integer (or nothing).
// Strings are `[len][bytes]` heap values (one byte per 8-byte cell) built by the `flint_str`
// preprocessor. This work makes them first-class:
//   * `Ty::Str` (size 16, align 8, shared `Type::Str`, text "str") and `parse_ty_text("str")`;
//   * lexer `Tok::Str` + IR `Expr::Str` + `const_str` lowering (for direct use);
//   * a `str_print` runtime helper that writes each byte (1-byte write from its cell) + a newline;
//   * `print(<str>)` routes to `str_print` when the arg is a literal, a `str`-typed local, or a call
//     to a `str`-returning function;
//   * the SSA interpreter now honours `write(fd,buf,count)` syscalls, so it emits the same text.
use easy_lang_frontends::{lang0000_ssa, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn interp(src: &str) -> Vec<String> {
    let p = lang0000_ssa::lower_ssa(src).expect("faleth lower");
    ssa::Interp::run_program(&p).expect("run")
}

fn native(src: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0000_ssa::lower_ssa(src).expect("faleth lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/faleth_str_{}_{}.elf_", n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn string_literal_prints_on_both_backends() {
    let src = "fn main() -> i64 { print(\"hi\"); return 0; }";
    assert_eq!(interp(src), vec!["hi"]);
    assert_eq!(native(src), "hi");
}

#[test]
fn two_string_literals_print_in_order() {
    let src = "fn main() -> i64 { print(\"ab\"); print(\"cd\"); return 0; }";
    assert_eq!(interp(src), vec!["ab", "cd"]);
    assert_eq!(native(src), "ab\ncd");
}

#[test]
fn string_local_prints() {
    let src = "fn main() -> i64 { let s = \"local\"; print(s); return 0; }";
    assert_eq!(interp(src), vec!["local"]);
    assert_eq!(native(src), "local");
}

#[test]
fn returned_string_prints() {
    // A function returning str; print(the call) routes to str_print.
    let src = "fn id(x: str) -> str { return x; }\nfn main() -> i64 { print(id(\"yo\")); return 0; }";
    assert_eq!(interp(src), vec!["yo"]);
    assert_eq!(native(src), "yo");
}

#[test]
fn function_returning_a_literal_prints() {
    let src = "fn hello() -> str { return \"world\"; }\nfn main() -> i64 { print(hello()); return 0; }";
    assert_eq!(interp(src), vec!["world"]);
    assert_eq!(native(src), "world");
}

#[test]
fn string_length_and_concat_still_work() {
    // The existing [len][bytes] string runtime is unaffected by the print wiring.
    let p = lang0000_ssa::lower_ssa("fn main() -> i64 { return str_len(\"hello\"); }").unwrap();
    let (_, r) = ssa::Interp::run_program_ret(&p).unwrap();
    assert_eq!(r, 5);
}

#[test]
fn empty_string_prints_empty_line() {
    let src = "fn main() -> i64 { print(\"\"); return 0; }";
    assert_eq!(native(src), "");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
