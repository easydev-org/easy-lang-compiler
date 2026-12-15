// Gorn (lang0004/lang0005) multiple return values + single-path frontend.
//
// Two real defects fixed here:
//  1. `return a, b` silently dropped everything after the first value (the old `return` only
//     lowered ONE expression), and `let x, y = f()` did not destructure. So `divmod(7,2)` bound
//     (0, 3) instead of (3, 1). Now `return a, b, ..` builds a list and `let x, y = f()` reads
//     its elements.
//  2. There were TWO frontend paths (`to_ssa`'s lossy "translate to IR mini-language" vs the
//     full `compile_gorn`). They disagreed (e.g. `for k, v in` only worked via compile_gorn).
//     `to_ssa` now routes straight to `compile_gorn`, so `--run gorn` and `--gorn` share one
//     frontend.
use easy_lang_frontends::{lang0004, lang0005, ssa};

fn run_ssa(src: &str) -> Vec<String> {
    let p = lang0004::to_ssa(src).expect("lower");
    ssa::Interp::run_program(&p).expect("run")
}

#[test]
fn multi_return_pair() {
    assert_eq!(
        run_ssa("func pair() { return 10, 20 }\nfunc main() { let a, b = pair()\nprint(a)\nprint(b) }"),
        vec!["10", "20"]
    );
}

#[test]
fn multi_return_divmod() {
    // The canonical Go idiom — previously produced (0, 3).
    assert_eq!(
        run_ssa("func divmod(a, b) { return a / b, a % b }\nfunc main() { let q, r = divmod(7, 2)\nprint(q)\nprint(r) }"),
        vec!["3", "1"]
    );
}

#[test]
fn multi_return_three() {
    assert_eq!(
        run_ssa("func f() { return 1, 2, 3 }\nfunc main() { let a, b, c = f()\nprint(a); print(b); print(c) }"),
        vec!["1", "2", "3"]
    );
}

#[test]
fn single_path_for_k_v() {
    // `for k, v in` must work through `to_ssa` (the --run/--gorn entry), not just compile_gorn.
    assert_eq!(
        run_ssa("func main() { let m = {1: 10, 2: 20, 3: 30}\nvar s = 0\nfor k, v in m { s = s + v }\nprint(s) }"),
        vec!["60"]
    );
}

#[test]
fn single_path_matches_compile_gorn() {
    // The two former paths must now agree on a program that previously diverged.
    let src = "func main() { let m = {1: 10, 2: 20}\nvar s = 0\nfor k, v in m { s = s + v }\nprint(s) }";
    let via_ssa = run_ssa(src);
    let via_gorn = {
        let p = lang0005::compile_gorn(src).expect("gorn");
        ssa::Interp::run_program(&p).expect("run")
    };
    assert_eq!(via_ssa, via_gorn);
}
