// Surface alias: Zig-style `var x: i64 = …` is accepted as `let` (mutable binding) in Faleth
// (docs/language-comparison.md §14.3). Pure sugar — same `Stmt::Let`, no new semantics.
use easy_lang_frontends::{lang0000_ssa, ssa::Interp};

fn run(src: &str) -> Vec<String> {
    Interp::run_program(&lang0000_ssa::lower_ssa(src).expect("lower")).expect("run")
}

#[test]
fn zig_var_is_a_mutable_binding() {
    assert_eq!(run("fn main() -> i64 { var x: i64 = 5; x = x + 2; print(x); return x; }"), vec!["7".to_string()]);
}

#[test]
fn let_still_works() {
    assert_eq!(run("fn main() -> i64 { let x: i64 = 5; print(x); return x; }"), vec!["5".to_string()]);
}

#[test]
fn var_in_loop_counter() {
    let src = "fn main() -> i64 { var s: i64 = 0; var i: i64 = 1; while i <= 4 { s = s + i; i = i + 1; } print(s); return s; }";
    assert_eq!(run(src), vec!["10".to_string()]);
}
