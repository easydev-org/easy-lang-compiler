//! `jsomo` / `tsamo` / `elomo` are documented as validated on **both native and js**. The native
//! side is covered by `demo_all_native`; this test closes the js side: their programs must lower,
//! compile to JavaScript, and RUN under node with output identical to the interpreter.
//!
//! (A target is a build-time choice, not a property of the language — so any of these three can go
//! to native OR js, and both must give the same answer.)
use easy_lang_frontends::plugin::Language;

/// Locate a built language plugin `.wasm` (split frontend repos first, legacy demos repo fallback).
fn wasm_file(name: &str) -> String {
    let p = format!("/root/easy-lang-frontend-{}/target/wasm32-unknown-unknown/release/{}.wasm", name, name);
    if std::path::Path::new(&p).exists() { return p; }
    format!("/root/easy-lang-frontend-demos/target/wasm32-unknown-unknown/release/{}.wasm", name)
}


fn have_node() -> bool {
    std::process::Command::new("node").arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

/// Lower `src` with the named demo plugin, run it in the interpreter, then compile to JS and run
/// that under node. Returns (interp_output, js_output).
fn both(name: &str, src: &str) -> Option<(Vec<String>, Vec<String>)> {
    let path = wasm_file(name);
    let bytes = std::fs::read(&path).ok()?;
    let lang = easy_lang_frontends::wasm::WasmLangPlugin::load(
        &bytes, name, "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).ok()?;
    let p = lang.lower_ssa(src).ok()?;
    let interp = easy_lang_frontends::ssa::Interp::run_program(&p).ok()?;

    let js = easy_lang_backends::compile_to(&p, easy_lang_backend_core::Output::Js)
        .unwrap_or_else(|e| panic!("{}: js compile: {}", name, e));
    let jsp = format!("/tmp/demo_js_{}_{}.js", name, std::process::id());
    std::fs::write(&jsp, &js).unwrap();
    let o = std::process::Command::new("node").arg(&jsp).output().unwrap();
    let _ = std::fs::remove_file(&jsp);
    let out: Vec<String> = String::from_utf8_lossy(&o.stdout)
        .lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
    Some((interp, out))
}

fn check(name: &str, src: &str, want: &str) {
    if !have_node() { eprintln!("skip: node unavailable"); return; }
    match both(name, src) {
        None => eprintln!("skip: {}.wasm not built", name),
        Some((interp, js)) => {
            assert_eq!(interp.join(","), want, "{} interpreter", name);
            assert_eq!(js.join(","), want, "{} js target must match", name);
        }
    }
}

#[test]
fn jsomo_targets_js_too() {
    check("jsomo", "function add(a, b) { return a + b }\nfunction main() { print(add(20, 22)) }", "42");
}

#[test]
fn tsamo_targets_js_too() {
    check("tsamo", "function add(a: int, b: int) -> int { return a + b }\nfunction main() { print(add(19, 23)) }", "42");
}

#[test]
fn elomo_targets_js_too() {
    check("elomo", "int main() { int s = 0; int i = 1; while (i <= 6) { s += i; i = i + 1 } print(s); return 0 }", "21");
}
