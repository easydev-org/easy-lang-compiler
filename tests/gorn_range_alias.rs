// Surface alias: Go's `for … := range xs` (docs/language-comparison.md §14.3, "cheap to close").
//
//   for i := range xs      -> i is the INDEX (Go semantics), sum of indices
//   for i, v := range xs   -> i index, v element
//
// This is a pure surface rewrite to the existing for-each lowering; `for x in xs` (the Kotlin-style
// element binding) is unchanged. No new semantics, no IR change.
use easy_lang_frontends::{lang0005, ssa::Interp};

fn run(src: &str) -> Vec<String> {
    Interp::run_program(&lang0005::compile_gorn(src).expect("lower")).expect("run")
}

#[test]
fn go_range_single_name_binds_index() {
    // indices 0+1+2 = 3
    assert_eq!(run("func main() {\n let s = 0\n for i := range [10, 20, 30] { s = s + i }\n print(s) }"), vec!["3".to_string()]);
}

#[test]
fn go_range_two_names_binds_index_and_element() {
    // elements 10+20+30 = 60
    assert_eq!(run("func main() {\n let s = 0\n for i, v := range [10, 20, 30] { s = s + v }\n print(s) }"), vec!["60".to_string()]);
}

#[test]
fn go_range_over_map() {
    // for k, v := range map — k key, v value; sum of keys and values
    let out = run("func main() {\n let m = {\"a\": 1, \"b\": 2}\n let s = 0\n for k, v := range m { s = s + v }\n print(s) }");
    assert_eq!(out, vec!["3".to_string()]);
}

#[test]
fn plain_in_form_still_binds_element() {
    // the existing Kotlin-style `for x in xs` still yields elements (10+20+30 = 60), unchanged.
    assert_eq!(run("func main() {\n let s = 0\n for x in [10, 20, 30] { s = s + x }\n print(s) }"), vec!["60".to_string()]);
}
