// 甲: prove the SSA-level linker — SEVERAL different languages all call a function from a
// single **Flint**-written stdlib module (std/result.fl), linked at the SSA level.
use easy_lang_frontends::{lang0000_ssa, ssa::Interp};

fn run_linked(host: easy_lang_frontends::ssa::Program) -> Vec<String> {
    let lib = lang0000_ssa::lower_ssa(include_str!("../std/result.fl")).unwrap();
    Interp::run_program(&host.linked_with("result_", lib).unwrap()).unwrap()
}

#[test]
fn mica_jade_spinel_graphite_share_flint_result_lib() {
    let mica = easy_lang_frontends::mica::lower_ssa(
        "function main() { let w = result_ok(21); let v = result_ok_val(w); console.log(v); }").unwrap();
    assert_eq!(run_linked(mica), vec!["21".to_string()]);

    let kael = easy_lang_frontends::lang0001::lower_ssa(
        "fun main() { val w: i64 = result_ok(21)\nval v: i64 = result_ok_val(w)\nprint(v) }").unwrap();
    assert_eq!(run_linked(kael), vec!["21".to_string()]);

    let spinel = easy_lang_frontends::spinel::lower_ssa(
        "fn main() {\nval w = result_ok(21)\nval v = result_ok_val(w)\nprintln(v)\n}").unwrap();
    assert_eq!(run_linked(spinel), vec!["21".to_string()]);

    let ruven = easy_lang_frontends::lang0002::lower_ssa(
        "fn main() { let w: i64 = result_ok(21); let v: i64 = result_ok_val(w); print(v); }").unwrap();
    assert_eq!(run_linked(ruven), vec!["21".to_string()]);
}
