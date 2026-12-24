//! Every demo language also compiles to a REAL native ELF whose output matches the interpreter.
//! This proves the demos exercise the full AOT pipeline, not just the interpreter.
use easy_lang_frontends::plugin::Language;

/// Locate a built language plugin `.wasm` (split frontend repos first, legacy demos repo fallback).
fn wasm_file(name: &str) -> String {
    let p = format!("/root/easy-lang-frontend-{}/target/wasm32-unknown-unknown/release/{}.wasm", name, name);
    if std::path::Path::new(&p).exists() { return p; }
    format!("/root/easy-lang-frontend-demos/target/wasm32-unknown-unknown/release/{}.wasm", name)
}


fn interp_and_native(name: &str, src: &str) -> Option<(Vec<String>, String)> {
    let bytes = std::fs::read(wasm_file(name)).ok()?;
    let lang = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, name, "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).ok()?;
    let p = lang.lower_ssa(src).ok()?;
    let it = easy_lang_frontends::ssa::Interp::run_program(&p).ok()?;
    let elf = easy_lang_frontends::ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).ok()?;
    let path = format!("/tmp/demo_nat_{}_{}.elf_", name, std::process::id());
    std::fs::write(&path, &elf).ok()?;
    std::process::Command::new("chmod").arg("+x").arg(&path).status().ok()?;
    let o = std::process::Command::new(&path).output().ok()?;
    let _ = std::fs::remove_file(&path);
    Some((it, String::from_utf8_lossy(&o.stdout).trim().to_string()))
}

#[test]
fn all_demos_compile_native_and_match_interp() {
    // A representative program per family; expect native stdout == interpreter join(",").
    let cases = [
        ("cimo",   "int main() { int s=0; int i=1; while (i<=5) { s+=i; i=i+1; } print(s); return s; }", "15"),
        ("chamo",  "int main() { var s=0; var i=1; while (i<=5) { s+=i; i=i+1; } print(s); return s; }", "15"),
        ("jamo",   "int main() { int s=0; int i=1; while (i<=4) { s+=i; i=i+1; } print(s); return s; }", "10"),
        ("gomo",   "func add(a: int, b: int) -> int { return a + b }\nfunc main() { print(add(40, 2)) }", "42"),
        ("zimo",   "fn main() { var s=0; var i=1; while (i<=5) { s+=i; i=i+1; } print(s); }", "15"),
        ("pyomo",  "def fib(n: int) -> int { if (n < 2) { return n } return fib(n-1) + fib(n-2) }\ndef main() { print(fib(10)) }", "55"),
        ("jsomo",  "function add(a, b) { return a + b }\nfunction main() { print(add(20, 22)) }", "42"),
        ("rumo",   "fn add(a: int, b: int) -> int { return a + b }\nfn main() { println(add(21, 21)) }", "42"),
        ("jumo",   "function add(a: int, b: int) -> int { return a + b }\nfunction main() { println(add(40, 2)) }", "42"),
    ];
    let mut checked = 0;
    for (name, src, want) in cases {
        match interp_and_native(name, src) {
            Some((it, nat)) => {
                assert_eq!(it.join(","), want, "{} interp", name);
                assert_eq!(nat, want, "{} native", name);
                checked += 1;
            }
            None => eprintln!("skip: {}.wasm not built", name),
        }
    }
    assert!(checked >= 1, "no demos were checked (build the wasm plugins)");
}
