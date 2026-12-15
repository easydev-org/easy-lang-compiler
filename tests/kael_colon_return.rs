// Surface alias: Kotlin-style return type `fun f(): T` is accepted as `fun f() -> T`
// (docs/language-comparison.md §14.3). Pure sugar — identical `Ty`, no new semantics.
use easy_lang_frontends::{lang0001, ssa::Interp};

fn run(src: &str) -> Vec<String> {
    Interp::run_program(&lang0001::lower_ssa(src).expect("lower")).expect("run")
}

#[test]
fn colon_return_type_equals_arrow() {
    // both forms must produce the same ABI/types + behaviour
    assert_eq!(run("fun add(a: i64, b: i64): i64 { return a + b }\nfun main() { println(add(20, 22)) }"),
               vec!["42".to_string()]);
    assert_eq!(run("fun add(a: i64, b: i64) -> i64 { return a + b }\nfun main() { println(add(20, 22)) }"),
               vec!["42".to_string()]);
}

#[test]
fn colon_return_on_main() {
    assert_eq!(run("fun main(): i64 { return 7 }"), Vec::<String>::new());
}

#[test]
fn param_colon_still_works_alongside_return_colon() {
    // `x: i64` params and `: i64` return coexist without ambiguity
    assert_eq!(run("fun sq(x: i64): i64 { return x * x }\nfun main() { println(sq(9)) }"),
               vec!["81".to_string()]);
}
