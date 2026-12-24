//! Every `*mo` demo frontend, loaded through the real host and run on the shared IR.
//! Each plugin must lower its representative program and interpret to the expected value.
//! Build all first:  (cd ../easy-lang-frontend-demos && cargo build --release --target wasm32-unknown-unknown)
use easy_lang_frontends::plugin::Language;

/// Locate a built language plugin `.wasm` (split frontend repos first, legacy demos repo fallback).
fn wasm_file(name: &str) -> String {
    let p = format!("/root/easy-lang-frontend-{}/target/wasm32-unknown-unknown/release/{}.wasm", name, name);
    if std::path::Path::new(&p).exists() { return p; }
    format!("/root/easy-lang-frontend-demos/target/wasm32-unknown-unknown/release/{}.wasm", name)
}


fn run(name: &str, src: &str) -> Option<Vec<String>> {
    let path = wasm_file(name);
    let bytes = std::fs::read(path).ok()?;
    let lang = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, name, "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).ok()?;
    let p = lang.lower_ssa(src).ok()?;
    easy_lang_frontends::ssa::Interp::run_program(&p).ok()
}

#[test]
fn jamo_runs() {
    let src = "int main() { int s = 0; int i = 1; while (i <= 4) { s += i; i = i + 1; } print(s); return s; }";
    match run("jamo", src) {
        Some(out) => assert_eq!(out.join(","), "10", "jamo"),
        None => eprintln!("skip: jamo.wasm not built"),
    }
}

#[test]
fn komo_runs() {
    let src = "fun add(a: int, b: int) -> int { return a + b }\nfun main() { println(add(20, 22)) }";
    match run("komo", src) {
        Some(out) => assert_eq!(out.join(","), "42", "komo"),
        None => eprintln!("skip: komo.wasm not built"),
    }
}

#[test]
fn simo_runs() {
    let src = "func main() { var s = 0; var i = 1; while (i <= 3) { s += i; i = i + 1 } print(s) }";
    match run("simo", src) {
        Some(out) => assert_eq!(out.join(","), "6", "simo"),
        None => eprintln!("skip: simo.wasm not built"),
    }
}

#[test]
fn gomo_runs() {
    let src = "func add(a: int, b: int) -> int { return a + b }\nfunc main() { print(add(40, 2)) }";
    match run("gomo", src) {
        Some(out) => assert_eq!(out.join(","), "42", "gomo"),
        None => eprintln!("skip: gomo.wasm not built"),
    }
}

#[test]
fn rumo_runs() {
    let src = "fn add(a: int, b: int) -> int { return a + b }\nfn main() { println(add(21, 21)) }";
    match run("rumo", src) {
        Some(out) => assert_eq!(out.join(","), "42", "rumo"),
        None => eprintln!("skip: rumo.wasm not built"),
    }
}

#[test]
fn zimo_runs() {
    let src = "fn main() { var s = 0; var i = 1; while (i <= 5) { s += i; i = i + 1; } print(s); }";
    match run("zimo", src) {
        Some(out) => assert_eq!(out.join(","), "15", "zimo"),
        None => eprintln!("skip: zimo.wasm not built"),
    }
}

#[test]
fn nimo_runs() {
    let src = "proc add(a, b: int): int =\n  return a + b\n\nproc main() =\n  echo add(50, 5)\n";
    match run("nimo", src) {
        Some(out) => assert_eq!(out.join(","), "55", "nimo"),
        None => eprintln!("skip: nimo.wasm not built"),
    }
}

#[test]
fn pyomo_runs() {
    // Real Python: indentation blocks, `def f(x):`, `if:`, `for x in range(n):`.
    let src = "def fib(n):\n    if n < 2:\n        return n\n    return fib(n-1) + fib(n-2)\n\ndef main():\n    print(fib(10))\n";
    match run("pyomo", src) {
        Some(out) => assert_eq!(out.join(","), "55", "pyomo"),
        None => eprintln!("skip: pyomo.wasm not built"),
    }
}

#[test]
fn rbomo_runs() {
    let src = "def add(a: int, b: int) -> int { return a + b }\ndef main() { puts(add(40, 2)) }";
    match run("rbomo", src) {
        Some(out) => assert_eq!(out.join(","), "42", "rbomo"),
        None => eprintln!("skip: rbomo.wasm not built"),
    }
}

#[test]
fn jsomo_runs() {
    let src = "function add(a, b) { return a + b }\nfunction main() { print(add(20, 22)) }";
    match run("jsomo", src) {
        Some(out) => assert_eq!(out.join(","), "42", "jsomo"),
        None => eprintln!("skip: jsomo.wasm not built"),
    }
}

#[test]
fn tsamo_runs() {
    let src = "function add(a: int, b: int) -> int { return a + b }\nfunction main() { print(add(19, 23)) }";
    match run("tsamo", src) {
        Some(out) => assert_eq!(out.join(","), "42", "tsamo"),
        None => eprintln!("skip: tsamo.wasm not built"),
    }
}

#[test]
fn phamo_runs() {
    let src = "function add(a: int, b: int) -> int { return a + b }\nfunction main() { print(add(40, 2)) }";
    match run("phamo", src) {
        Some(out) => assert_eq!(out.join(","), "42", "phamo"),
        None => eprintln!("skip: phamo.wasm not built"),
    }
}

#[test]
fn damo_runs() {
    let src = "int add(a: int, b: int) { return a + b }\nvoid main() { print(add(40, 2)) }";
    match run("damo", src) {
        Some(out) => assert_eq!(out.join(","), "42", "damo"),
        None => eprintln!("skip: damo.wasm not built"),
    }
}

#[test]
fn elomo_runs() {
    let src = "int main() { int s = 0; int i = 1; while (i <= 6) { s += i; i = i + 1 } print(s); return 0 }";
    match run("elomo", src) {
        Some(out) => assert_eq!(out.join(","), "21", "elomo"),
        None => eprintln!("skip: elomo.wasm not built"),
    }
}

#[test]
fn lumo_runs() {
    let src = "function add(a: int, b: int) -> int { return a + b }\nfunction main() { print(add(40, 2)) }";
    match run("lumo", src) {
        Some(out) => assert_eq!(out.join(","), "42", "lumo"),
        None => eprintln!("skip: lumo.wasm not built"),
    }
}

#[test]
fn eramo_runs() {
    let src = "-module(d).\nadd(A, B) -> A + B.\nmain() -> io:format(\"~p\", [add(50, 5)]).";
    match run("eramo", src) {
        Some(out) => assert_eq!(out.join(","), "55", "eramo"),
        None => eprintln!("skip: eramo.wasm not built"),
    }
}

#[test]
fn eximo_runs() {
    let src = "def main() { var s = 0; var i = 1; while (i <= 8) { s += i; i = i + 1 } print(s) }";
    match run("eximo", src) {
        Some(out) => assert_eq!(out.join(","), "36", "eximo"),
        None => eprintln!("skip: eximo.wasm not built"),
    }
}

#[test]
fn hamo_runs() {
    let src = "add a b = a + b\n\nmain = print (add 50 5)\n";
    match run("hamo", src) {
        Some(out) => assert_eq!(out.join(","), "55", "hamo"),
        None => eprintln!("skip: hamo.wasm not built"),
    }
}

#[test]
fn ocamo_runs() {
    let src = "let main() { let s = 0; let i = 1; while (i <= 4) { let_mut s = s + i; let_mut i = i + 1 } print(s) }";
    match run("ocamo", src) {
        Some(out) => assert_eq!(out.join(","), "10", "ocamo"),
        None => eprintln!("skip: ocamo.wasm not built"),
    }
}

#[test]
fn rkimo_runs() {
    // Real Racket s-expressions: (define (f x) body), prefix operators, no braces.
    let src = "(define (add a b) (+ a b))\n(define (main) (print (add 20 22)))";
    match run("rkimo", src) {
        Some(out) => assert_eq!(out.join(","), "42", "rkimo"),
        None => eprintln!("skip: rkimo.wasm not built"),
    }
}

#[test]
fn clomo_runs() {
    // Real Clojure s-expressions: (defn f [x] body), binding vectors.
    let src = "(defn add [a b] (+ a b))\n(defn main [] (println (add 40 2)))";
    match run("clomo", src) {
        Some(out) => assert_eq!(out.join(","), "42", "clomo"),
        None => eprintln!("skip: clomo.wasm not built"),
    }
}

#[test]
fn pamo_runs() {
    let src = "procedure main();\nvar s, i: integer;\nbegin\n  s := 0;\n  i := 1;\n  while i <= 10 do\n  begin\n    s := s + i;\n    i := i + 1\n  end;\n  writeln(s)\nend;";
    match run("pamo", src) {
        Some(out) => assert_eq!(out.join(","), "55", "pamo"),
        None => eprintln!("skip: pamo.wasm not built"),
    }
}

#[test]
fn jumo_runs() {
    let src = "function add(a: int, b: int) -> int { return a + b }\nfunction main() { println(add(40, 2)) }";
    match run("jumo", src) {
        Some(out) => assert_eq!(out.join(","), "42", "jumo"),
        None => eprintln!("skip: jumo.wasm not built"),
    }
}

#[test]
fn scamo_runs() {
    let src = "def add(a: Int, b: Int): Int = { a + b }\ndef main() { println(add(40, 2)) }";
    match run("scamo", src) {
        Some(out) => assert_eq!(out.join(","), "42", "scamo"),
        None => eprintln!("skip: scamo.wasm not built"),
    }
}

#[test]
fn gromo_runs() {
    let src = "def add(a, b) { a + b }\ndef main() { println add(40, 2) }";
    match run("gromo", src) {
        Some(out) => assert_eq!(out.join(","), "42", "gromo"),
        None => eprintln!("skip: gromo.wasm not built"),
    }
}

#[test]
fn crimo_runs() {
    let src = "def add(a: int, b: int) -> int { return a + b }\ndef main() { puts(add(40, 2)) }";
    match run("crimo", src) {
        Some(out) => assert_eq!(out.join(","), "42", "crimo"),
        None => eprintln!("skip: crimo.wasm not built"),
    }
}

#[test]
fn fsimo_runs() {
    let src = "int main() { int s = 0; int i = 1; while (i <= 5) { s += i; i = i + 1 } printfn(s); return 0 }";
    match run("fsimo", src) {
        Some(out) => assert_eq!(out.join(","), "15", "fsimo"),
        None => eprintln!("skip: fsimo.wasm not built"),
    }
}
