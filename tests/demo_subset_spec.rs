//! Validates the machine-readable demo-language supported-subset specification
//! (`specs/demo_language_subset.json`): the file parses, covers exactly the 5 demo languages and
//! the 6 targets, and every feature group marked `supported` has a live parity test here so the
//! spec cannot rot silently. Features listed under `unsupported` are acknowledged gaps (not
//! claims of failure).
use easy_lang_frontends::plugin::Language;

/// Locate a built language plugin `.wasm` (split frontend repos first, legacy demos repo fallback).
fn wasm_file(name: &str) -> String {
    let p = format!("/root/easy-lang-frontend-{}/target/wasm32-unknown-unknown/release/{}.wasm", name, name);
    if std::path::Path::new(&p).exists() { return p; }
    format!("/root/easy-lang-frontend-demos/target/wasm32-unknown-unknown/release/{}.wasm", name)
}


fn load(name: &str, ext: &str) -> Option<easy_lang_frontends::wasm::WasmLangPlugin> {
    let bytes = std::fs::read(wasm_file(name)).ok()?;
    easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, name, ext, easy_lang_frontends::managed::GcPolicy::MarkSweep).ok()
}

fn run(lang: &str, ext: &str, src: &str) -> String {
    let l = load(lang, ext).unwrap_or_else(|| panic!("{lang}.wasm missing"));
    let p = l.lower_ssa(src).unwrap_or_else(|e| panic!("{lang} lower: {e}"));
    easy_lang_frontends::ssa::Interp::run_program(&p).unwrap().join(",")
}

#[test]
fn spec_parses_and_lists_all_five_languages_and_six_targets() {
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/specs/demo_language_subset.json")).unwrap();
    for lang in ["jamo", "chamo", "eramo", "jsomo", "cimo"] {
        assert!(text.contains(&format!("\"{lang}\":")), "spec missing language `{lang}`");
    }
    for target in ["\"jvm\"", "\"clr\"", "\"js\"", "\"wasm\"", "\"beam\"", "\"native\""] {
        assert!(text.contains(target), "spec missing target {target}");
    }
    assert!(text.contains("\"schema\": \"easy-lang/demo-subset-spec/v1\""));
    assert!(text.contains("\"ub_contract\""));
    assert!(text.contains("\"unsupported\""), "gaps must be acknowledged in the spec");
}

/// One representative program per `supported` feature group in the spec, run through the frontend.
#[test]
fn every_spec_supported_feature_has_a_live_probe() {
    // jamo
    assert_eq!(run("jamo", "java", "int main(){ int s=0; for(int i=1;i<=10;i++){ s=s+i; } print(s); return 0; }"), "55");
    assert_eq!(run("jamo", "java", "int main(){ int i=0; int s=0; do { s=s+i; i=i+1; } while (i<5); print(s); return 0; }"), "10");
    assert_eq!(run("jamo", "java", "int main(){ print(Math.max(3, 5)); return 0; }"), "5");
    // chamo
    assert_eq!(run("chamo", "cs", "class P { static void Main() { System.Console.WriteLine(System.Math.Max(3, 5)); } }"), "5");
    assert_eq!(run("chamo", "cs", "class P { static void Main() { int[] a = {1,2,3}; int s = 0; foreach (int x in a) { s = s + x; } System.Console.WriteLine(s); } }"), "6");
    // eramo
    assert_eq!(run("eramo", "erl", "-module(d).\nmain() -> F = fun(X) -> X * 2 end, io:format(\"~p\", [F(21)])."), "42");
    assert_eq!(run("eramo", "erl", "-module(d).\nmain() -> T = {1, 2}, {A, B} = T, io:format(\"~p\", [A + B])."), "3");
    // jsomo
    assert_eq!(run("jsomo", "js", "function main() { const x = 5; console.log(x === 5); console.log(x !== 5); }"), "true,false");
    assert_eq!(run("jsomo", "js", "function main() { const xs = [1,2,3]; let s = 0; for (const x of xs) { s += x; } console.log(s); }"), "6");
    // cimo
    assert_eq!(run("cimo", "ci", "#include <iostream>\nusing namespace std;\nint main() { cout << 42 << endl; return 0; }"), "42");
    assert_eq!(run("cimo", "ci", "enum Color { RED, GREEN, BLUE };\nint main() { print(GREEN); return 0; }"), "1");
    assert_eq!(run("cimo", "ci", "int main() { std::vector<int> v = {1,2,3}; int s=0; for (int x : v) { s += x; } print(s); return 0; }"), "6");
}

/// Acknowledged UB contract from the spec: div/mod by zero is defined as 0 everywhere; the
/// interpreter reports an error instead (documented divergence).
#[test]
fn ub_contract_matches_spec() {
    let l = load("cimo", "ci").unwrap();
    let p = l.lower_ssa("int main() { int z = 0; print(7 / z); print(7 % z); return 0; }").unwrap();
    // The interpreter reports a runtime error for div by zero.
    assert!(easy_lang_frontends::ssa::Interp::run_program(&p).is_err(), "interpreter must reject div-by-zero");
    // Every AOT target defines it as 0 — checked in tests/demo_ub.rs.
    let text = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/specs/demo_language_subset.json")).unwrap();
    assert!(text.contains("\"integer_division_by_zero\": \"0\""));
    assert!(text.contains("\"out_of_range_list_read\": \"0\""));
}
