// Gorn (Go-lineage) SSA frontend: boolean literals, logical NOT, `&&`/`||` with short-circuit,
// and Go-style typed parameters (`n int`).
//
// Several real bugs in `lang0005::compile_gorn` (Gorn's canonical SSA path via `lang0004::to_ssa`):
//  1. `true`/`false` literals were not parsed as bools — they fell through to identifiers and
//     evaluated to 0. So `println(true)` printed 0 and every boolean expression built from
//     literals was wrong.
//  2. `!x` (logical not) was unlexed (`!` was dropped) and unparsed — `!false` produced 0.
//  3. `&&`/`||` short-circuit never fired: the lexer emits Op("and"/"or") for `&&`/`||` but the
//     parse functions matched Id("and"/"or") (the word forms). Mixed forms are now supported and
//     the RHS is bounded by statement start (Gorn has no `;`), so `let r = a && b` followed by
//     `println(..)` no longer swallows the next statement.
//  4. Go-style typed params `func f(n int)` parsed `int` as an extra parameter, producing a
//     verifier "argument count" failure on native (`fib(n int)` could not be compiled). `name Type`
//     (and shared `a, b int`) now bind correctly, including `str`/`bool`.
// interp==native except bool->1/0 printing (a documented family normalization).
use easy_lang_frontends::{lang0004, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn interp(src: &str) -> Vec<String> {
    let p = lang0004::to_ssa(src).expect("gorn lower");
    ssa::Interp::run_program(&p).expect("run")
}

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0004::to_ssa(src).expect("gorn lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/gorn_bool_{}_{}_{}.elf_", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn bool_literals() {
    let src = "func main(){ println(true); println(false) }";
    assert_eq!(interp(src), vec!["true", "false"]);
    // native prints bools as true/false (same as the interpreter and host languages)
    assert_eq!(native(src, "lit"), "true,false");
}

#[test]
fn logical_not() {
    let src = "func main(){ println(!false); println(!true) }";
    assert_eq!(interp(src), vec!["true", "false"]);
    assert_eq!(native(src, "not"), "true,false");
}

#[test]
fn and_or_truth_tables() {
    let src = "func main(){ println(true && false); println(true || false); println(true && true); println(false || false) }";
    assert_eq!(interp(src), vec!["false", "true", "true", "false"]);
    assert_eq!(native(src, "tt"), "false,true,true,false");
}

#[test]
fn short_circuit_skips_side_effect() {
    // false && side() must NOT evaluate side(); true || side() must NOT either.
    let src = "func side() -> bool { println(99)\nreturn true }\nfunc main(){ let a = false && side()\nlet b = true || side()\nprintln(1) }";
    assert_eq!(interp(src), vec!["1"]);
    assert_eq!(native(src, "sc"), "1");
}

#[test]
fn short_circuit_after_let_does_not_swallow_next_stmt() {
    // The RHS scan must stop at the statement boundary (Gorn has no `;`), so the following
    // println is not swallowed into the `&&` operand.
    let src = "func main(){ let r = true && false\nprintln(42); println(r) }";
    assert_eq!(interp(src), vec!["42", "false"]);
    assert_eq!(native(src, "swallow"), "42,false");
}

#[test]
fn comparison_combined_with_and() {
    let src = "func main(){ println(3 < 5 && 2 > 1); println(3 > 5 || 2 > 1) }";
    assert_eq!(interp(src), vec!["true", "true"]);
    assert_eq!(native(src, "cmband"), "true,true");
}

#[test]
fn go_style_typed_params_int() {
    let src = "func add(a int, b int) -> int { return a + b }\nfunc main(){ println(add(3,4)) }";
    assert_eq!(interp(src), vec!["7"]);
    assert_eq!(native(src, "ti"), "7");
}

#[test]
fn go_style_recursion_typed() {
    let src = "func fib(n int) -> int { if n < 2 { return n }\nreturn fib(n-1) + fib(n-2) }\nfunc main(){ println(fib(10)) }";
    assert_eq!(interp(src), vec!["55"]);
    assert_eq!(native(src, "fib"), "55");
}

#[test]
fn go_style_shared_type() {
    let src = "func add(a, b int) -> int { return a + b }\nfunc main(){ println(add(3,4)) }";
    assert_eq!(interp(src), vec!["7"]);
    assert_eq!(native(src, "shared"), "7");
}

#[test]
fn go_style_str_param() {
    let src = "func greet(name str) -> str { return \"hi \" + name }\nfunc main(){ println(greet(\"bob\")) }";
    assert_eq!(interp(src), vec!["hi bob"]);
    assert_eq!(native(src, "str"), "hi bob");
}

#[test]
fn go_style_bool_param() {
    let src = "func neg(b bool) -> bool { return !b }\nfunc main(){ println(neg(false)); println(neg(true)) }";
    assert_eq!(interp(src), vec!["true", "false"]);
    assert_eq!(native(src, "bp"), "1,0");
}

#[test]
fn word_form_and_or_still_work() {
    // The `and`/`or` word forms (used by existing IR tests) must keep working.
    let src = "func main(){ println(1 < 2 and 2 < 3); println(1 > 2 or 2 < 3) }";
    assert_eq!(interp(src), vec!["true", "true"]);
    assert_eq!(native(src, "word"), "true,true");
}
