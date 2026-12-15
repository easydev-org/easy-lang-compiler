// Each of the five core languages is compiled to a **wasm plugin** (crate under sdk/<id>-plugin,
// built by CI). This test loads those .wasm modules and runs them through the real wasmi engine →
// serialized `ssa::Program` → shared interpreter, proving "the compiler is a wasm plugin".
//
// If a plugin's .wasm has not been built (e.g. a local run without the wasm32 target / build
// step), the corresponding case is skipped rather than failing — CI builds them first.
use easy_lang_frontends::managed::GcPolicy;
use easy_lang_frontends::plugin::Language;
use easy_lang_frontends::wasm::WasmLangPlugin;

fn run_via_plugin(id: &str, ext: &str, src: &str) -> Option<Vec<String>> {
    let path = format!("sdk/{}-plugin/target/wasm32-unknown-unknown/release/{}_plugin.wasm", id, id);
    let bytes = std::fs::read(&path).ok()?;
    let lang = WasmLangPlugin::load(&bytes, id, ext, GcPolicy::MarkSweep)
        .unwrap_or_else(|e| panic!("{id}: plugin load failed: {e}"));
    let prog = lang.lower(src).unwrap_or_else(|e| panic!("{id}: wasm lower failed: {e}"));
    Some(easy_lang_frontends::ssa::Interp::run_program(&prog).unwrap_or_else(|e| panic!("{id}: run failed: {e}")))
}

#[test]
fn lang0001_kael_as_wasm_plugin() {
    let Some(out) = run_via_plugin("lang0001", "kael", "fun main() { println(listOf(1,2,3).sum()) }") else { return };
    assert_eq!(out, vec!["6"]);
}

#[test]
fn lang0002_ruven_as_wasm_plugin() {
    let Some(out) = run_via_plugin("lang0002", "rvn", "fn main() { let xs: [i64] = [1,2,3]; print(xs.sum()); }") else { return };
    assert_eq!(out, vec!["6"]);
}

#[test]
fn lang0003_sylth_as_wasm_plugin() {
    let Some(out) = run_via_plugin("lang0003", "sylth", "func main() { let n: Int = 5; print(\"n=\\(n)\"); }") else { return };
    assert_eq!(out, vec!["n=5"]);
}

#[test]
fn lang0004_gorn_as_wasm_plugin() {
    let Some(out) = run_via_plugin("lang0004", "gorn", "func main() { let xs = [1,2,3]; print(xs.sum()) }") else { return };
    assert_eq!(out, vec!["6"]);
}

#[test]
fn lang0000_faleth_as_wasm_plugin() {
    // Faleth is return-based; use a print to observe output through the plugin path.
    let src = "fn main() -> i64 { print(7); return 0; }";
    let Some(out) = run_via_plugin("lang0000", "fl", src) else { return };
    assert_eq!(out, vec!["7"]);
}
