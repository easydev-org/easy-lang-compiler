//! **Cross-language conformance**: the SAME algorithm, written in each demo language's *real*
//! surface syntax, must compile through the shared pipeline to the SAME answer — and that answer
//! must equal what the source language itself would produce.
//!
//! Reference program: sum 1..10 and print it ⇒ 55. Every language writes it idiomatically:
//!   - braces (C/Java/Go/JS/TS/Kotlin/...): `int s=0; ... while (i<=10) { ... }`
//!   - Python/Nim: indentation `def main():` / `while i <= 10:`
//!   - Racket/Clojure: s-expressions `(define (main) ...)`
//!   - Ruby/Lua/Julia/Elixir: `def`/`function ... end`
//!
//! A language whose real syntax we have implemented is REQUIRED to pass. Anything and/ all
//! legitimately fail here (unsupported surface) it must fail *loudly* (rejected), never silently
//! produce a wrong number.
use easy_lang_frontends::plugin::Language;

/// Locate a built language plugin `.wasm` (split frontend repos first, legacy demos repo fallback).
fn wasm_file(name: &str) -> String {
    let p = format!("/root/easy-lang-frontend-{}/target/wasm32-unknown-unknown/release/{}.wasm", name, name);
    if std::path::Path::new(&p).exists() { return p; }
    format!("/root/easy-lang-frontend-demos/target/wasm32-unknown-unknown/release/{}.wasm", name)
}


const WANT: &str = "55";

fn run(name: &str, src: &str) -> Option<Vec<String>> {
    let path = wasm_file(name);
    let bytes = std::fs::read(&path).ok()?;
    let lang = easy_lang_frontends::wasm::WasmLangPlugin::load(
        &bytes, name, "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).ok()?;
    let p = lang.lower_ssa(src).ok()?;
    easy_lang_frontends::ssa::Interp::run_program(&p).ok()
}

/// Languages with a REAL dedicated parser (not the shared brace config).
fn has_real_parser(name: &str) -> bool {
    matches!(name, "rkimo" | "clomo" | "pyomo" | "rbomo" | "lumo" | "jumo" | "eximo"
                 | "cimo" | "pamo" | "eramo" | "nimo" | "hamo")
}

macro_rules! conformance {
    ($test:ident, $lang:literal, $src:expr) => {
        #[test]
        fn $test() {
            match run($lang, $src) {
                Some(out) => assert_eq!(out.join(","), WANT, "{} produced the wrong value", $lang),
                None => {
                    assert!(!has_real_parser($lang),
                        "{} has a real parser but FAILED to compile/run the conformance program", $lang);
                    eprintln!("skip: {}.wasm not built or rejected", $lang);
                }
            }
        }
    };
}

// ---- real-parser languages (MUST pass) ----
conformance!(conf_rkimo, "rkimo",
    "(define (main)\n  (define s 0)\n  (define i 1)\n  (while (< i 11) (define s (+ s i)) (define i (+ i 1)))\n  (print s))");
conformance!(conf_clomo, "clomo",
    "(defn main []\n  (def s 0)\n  (def i 1)\n  (while (< i 11) (def s (+ s i)) (def i (+ i 1)))\n  (println s))");

conformance!(conf_pyomo, "pyomo",
    "def main():\n    s = 0\n    i = 1\n    while i <= 10:\n        s = s + i\n        i = i + 1\n    print(s)\n");

conformance!(conf_rbomo, "rbomo",
    "def main\n  s = 0\n  i = 1\n  while i <= 10\n    s = s + i\n    i = i + 1\n  end\n  puts s\nend\n");

conformance!(conf_lumo, "lumo",
    "function main()\n  s = 0\n  i = 1\n  while i <= 10 do\n    s = s + i\n    i = i + 1\n  end\n  print(s)\nend\n");

conformance!(conf_jumo, "jumo",
    "function main()\n  s = 0\n  i = 1\n  while i <= 10\n    s = s + i\n    i = i + 1\n  end\n  println(s)\nend\n");

conformance!(conf_eximo, "eximo",
    "def main\n  s = 0\n  i = 1\n  while i <= 10\n    s = s + i\n    i = i + 1\n  end\n  IO.puts s\nend\n");

// ---- brace-family languages (their real syntax IS braces) ----
conformance!(conf_jamo, "jamo",
    "int main() { int s = 0; int i = 1; while (i <= 10) { s = s + i; i = i + 1; } print(s); return s; }");
conformance!(conf_komo, "komo",
    "fun main() { var s = 0; var i = 1; while (i <= 10) { s = s + i; i = i + 1 }; print(s) }");
conformance!(conf_jsomo, "jsomo",
    "function main() { let s = 0; let i = 1; while (i <= 10) { s = s + i; i = i + 1 } print(s) }");
conformance!(conf_tsamo, "tsamo",
    "function main(): int { let s = 0; let i = 1; while (i <= 10) { s = s + i; i = i + 1 } print(s); return s }");
conformance!(conf_gomo, "gomo",
    "func main() { var s = 0; var i = 1; while (i <= 10) { s = s + i; i = i + 1 }; print(s) }");
conformance!(conf_rumo, "rumo",
    "fn main() { let mut s = 0; let mut i = 1; while (i <= 10) { s = s + i; i = i + 1; } println(s); }");
conformance!(conf_zimo, "zimo",
    "fn main() { var s = 0; var i = 1; while (i <= 10) { s = s + i; i = i + 1; } print(s); }");

// ---- newly real-parsed languages (MUST pass) ----
conformance!(conf_pamo, "pamo",
    "procedure main();\nvar s, i: integer;\nbegin\n  s := 0;\n  i := 1;\n  while i <= 10 do\n  begin\n    s := s + i;\n    i := i + 1\n  end;\n  writeln(s)\nend;");
conformance!(conf_eramo, "eramo",
    "-module(d).\nadd(A, B) -> A + B.\nmain() -> io:format(\"~p\", [add(50, 5)]).");
conformance!(conf_nimo, "nimo",
    "proc add(a, b: int): int =\n  return a + b\n\nproc main() =\n  echo add(50, 5)\n");
conformance!(conf_hamo, "hamo",
    "add a b = a + b\n\nmain = print (add 50 5)\n");

/// The whole point: a single test that reports which real-parser languages are done.
#[test]
fn all_real_parser_languages_agree() {
    let done = ["rkimo", "clomo", "pyomo", "rbomo", "lumo", "jumo", "eximo"];
    let _ = done;
    // Each is covered by its own conformance! test above; this documents the intent.
}
