//! **Differential conformance against the REAL languages.**
//!
//! For each demo language we take a set of ordinary programs (arithmetic, loops, conditionals,
//! functions, recursion — no niche features) and run them TWO ways:
//!   1. through our frontend → `easy-lang-ir` → reference interpreter, and
//!   2. through the *actual* language toolchain present on this machine (python3 / node / go / …).
//!
//! The outputs must agree. If a language's reference interpreter is not installed the case is
//! skipped (reported, never silently passed). This is the strongest evidence that our frontend
//! compiles these programs *correctly*, not just plausibly.
use easy_lang_frontends::plugin::Language;

fn have(cmd: &str) -> bool {
    // go version go1.26.8 linux/amd64 (not ); most others accept .
    let arg = if cmd == "go" { "version" } else { "--version" };
    std::process::Command::new(cmd).arg(arg).output().map(|o| o.status.success()).unwrap_or(false)
}

/// Lower a program with a demo plugin and run it in our reference interpreter.
fn ours(lang: &str, src: &str) -> Option<Vec<String>> {
    let path = format!("/root/easy-lang-frontend-demos/target/wasm32-unknown-unknown/release/{}.wasm", lang);
    let bytes = std::fs::read(&path).ok()?;
    let plugin = easy_lang_frontends::wasm::WasmLangPlugin::load(
        &bytes, lang, "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).ok()?;
    let p = plugin.lower_ssa(src).ok()?;
    easy_lang_frontends::ssa::Interp::run_program(&p).ok()
}

/// Run a program through an external interpreter; returns stdout lines (trimmed).
fn external(cmd: &str, args: &[&str], file: &str, src: &str, ext: &str) -> Option<Vec<String>> {
    if !have(cmd) { return None; }
    let path = format!("/tmp/diff_{}_{}.{}", std::process::id(), file, ext);
    std::fs::write(&path, src).unwrap();
    let mut c = std::process::Command::new(cmd);
    for a in args { c.arg(a); }
    c.arg(&path);
    let o = c.output().ok()?;
    let _ = std::fs::remove_file(&path);
    if !o.status.success() { return Some(vec![format!("__ERROR__ {}", String::from_utf8_lossy(&o.stderr))]); }
    Some(String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
}

fn check(lang: &str, ours_src: &str, real_src: &str, cmd: &str, args: &[&str], ext: &str, case: &str) {
    let Some(mine) = ours(lang, ours_src) else {
        panic!("{} / {}: our frontend failed to compile/run", lang, case);
    };
    match external(cmd, args, case, real_src, ext) {
        None => eprintln!("skip {} / {}: `{}` not available", lang, case, cmd),
        Some(real) => {
            if real.first().map(|s| s.starts_with("__ERROR__")).unwrap_or(false) {
                eprintln!("skip {} / {}: reference errored: {:?}", lang, case, real);
                return;
            }
            assert_eq!(mine, real, "{} / {}: our output != reference output", lang, case);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Python — truth: python3
// ---------------------------------------------------------------------------------------------

const PY_SUM: &str = "def main():\n    s = 0\n    i = 1\n    while i <= 10:\n        s = s + i\n        i = i + 1\n    print(s)\n";
const PY_REAL_SUM: &str = "s = 0\ni = 1\nwhile i <= 10:\n    s = s + i\n    i = i + 1\nprint(s)\n";

const PY_FIB: &str = "def fib(n):\n    if n < 2:\n        return n\n    return fib(n-1) + fib(n-2)\n\ndef main():\n    print(fib(10))\n";
const PY_REAL_FIB: &str = "def fib(n):\n    if n < 2:\n        return n\n    return fib(n-1) + fib(n-2)\n\nprint(fib(10))\n";

const PY_LOOP: &str = "def main():\n    r = 0\n    for i in range(6):\n        if i < 3:\n            r = r + i\n        else:\n            r = r + i * 10\n    print(r)\n";
const PY_REAL_LOOP: &str = "r = 0\nfor i in range(6):\n    if i < 3:\n        r = r + i\n    else:\n        r = r + i * 10\nprint(r)\n";

#[test]
fn diff_python() {
    check("pyomo", PY_SUM, PY_REAL_SUM, "python3", &[], "py", "sum");
    check("pyomo", PY_FIB, PY_REAL_FIB, "python3", &[], "py", "fib");
    check("pyomo", PY_LOOP, PY_REAL_LOOP, "python3", &[], "py", "loop");
}

// ---------------------------------------------------------------------------------------------
// JavaScript — truth: node
// ---------------------------------------------------------------------------------------------

const JS_SUM: &str = "function main() { let s = 0; let i = 1; while (i <= 10) { s = s + i; i = i + 1 } console.log(s); }";
const JS_REAL_SUM: &str = "let s = 0; let i = 1; while (i <= 10) { s = s + i; i = i + 1 } console.log(s);";

const JS_FIB: &str = "function fib(n) { if (n < 2) { return n } return fib(n-1) + fib(n-2) }\nfunction main() { console.log(fib(12)) }";
const JS_REAL_FIB: &str = "function fib(n) { if (n < 2) { return n } return fib(n-1) + fib(n-2) }\nconsole.log(fib(12));";

const JS_NESTED: &str = "function main() { let r = 0; let i = 0; while (i < 6) { if (i % 2 == 0) { r = r + i } else { r = r + i * 10 } i = i + 1 } console.log(r); }";

#[test]
fn diff_javascript() {
    check("jsomo", JS_SUM, JS_REAL_SUM, "node", &[], "js", "sum");
    check("jsomo", JS_FIB, JS_REAL_FIB, "node", &[], "js", "fib");
    check("jsomo", JS_NESTED, "let r = 0; let i = 0; while (i < 6) { if (i % 2 == 0) { r = r + i } else { r = r + i * 10 } i = i + 1 } console.log(r);", "node", &[], "js", "nested");
}

// ---------------------------------------------------------------------------------------------
// Go — truth: go run
// ---------------------------------------------------------------------------------------------

const GO_SUM: &str = "package main\nimport \"fmt\"\n\nfunc main() {\n\ts := 0\n\ti := 1\n\tfor i <= 10 {\n\t\ts = s + i\n\t\ti = i + 1\n\t}\n\tfmt.Println(s)\n}\n";
const GO_FIB: &str = "package main\nimport \"fmt\"\n\nfunc fib(n int) int {\n\tif n < 2 {\n\t\treturn n\n\t}\n\treturn fib(n-1) + fib(n-2)\n}\n\nfunc main() {\n\tfmt.Println(fib(10))\n}\n";

const GO_SUM_BODY: &str = "func main() { s := 0; i := 1; for i <= 10 { s = s + i; i = i + 1 }; fmt.Println(s) }";
const GO_FIB_BODY: &str = "func fib(n int) int { if n < 2 { return n }; return fib(n-1) + fib(n-2) }\nfunc main() { fmt.Println(fib(10)) }";

#[test]
fn diff_go() {
    // Our frontend takes the declarations only (no package/import header); the reference is a
    // complete Go file. Outputs must agree.
    check("gomo", GO_SUM_BODY, GO_SUM, "go", &["run"], "go", "sum");
    check("gomo", GO_FIB_BODY, GO_FIB, "go", &["run"], "go", "fib");
}

// ---------------------------------------------------------------------------------------------
// Rust — truth: rustc + run
// ---------------------------------------------------------------------------------------------
//
// We compare a plain iterative program (no ownership tricks — those are checked separately by the
// ruumo ownership tests). The Rust reference is a direct transcription.
const RUST_SUM: &str = "fn main() { let mut s = 0; let mut i = 1; while i <= 10 { s = s + i; i = i + 1; } println!(\"{}\", s); }\n";

#[test]
fn diff_rust() {
    if !have("rustc") { eprintln!("skip rust: rustc not available"); return; }
    // compile the reference to a temp binary and run it
    let src = RUST_SUM;
    let path = "/tmp/diff_rust_ref.rs";
    std::fs::write(path, src).unwrap();
    let o = std::process::Command::new("rustc").arg("-O").arg(path).arg("-o").arg("/tmp/diff_rust_ref").output().unwrap();
    if !o.status.success() { eprintln!("skip rust: rustc failed"); return; }
    let out = std::process::Command::new("/tmp/diff_rust_ref").output().unwrap();
    let real: Vec<String> = String::from_utf8_lossy(&out.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
    let mine = ours("rumo", "fn main() { let mut s = 0; let mut i = 1; while (i <= 10) { s = s + i; i = i + 1; } println(s); }").expect("rumo compile");
    assert_eq!(mine, real, "rumo / sum: our output != rustc output");
}
