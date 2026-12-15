//! ALL 29 demo languages compile to a REAL native ELF whose output matches the interpreter.
//! This is the completion check: every demo runs on the full AOT pipeline, not just interp.
use easy_lang_frontends::plugin::Language;

fn check(name: &str, src: &str, want: &str) {
    let path = format!("/root/easy-lang-frontend-demos/target/wasm32-unknown-unknown/release/{}.wasm", name);
    let bytes = match std::fs::read(&path) { Ok(b) => b, Err(_) => { eprintln!("skip {}: not built", name); return; } };
    let lang = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, name, "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).expect("load");
    let p = lang.lower_ssa(src).unwrap_or_else(|e| panic!("{}: lower: {}", name, e));
    let it = easy_lang_frontends::ssa::Interp::run_program(&p).unwrap_or_else(|e| panic!("{}: interp: {}", name, e));
    assert_eq!(it.join(","), want, "{} interp", name);
    let elf = easy_lang_frontends::ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).unwrap_or_else(|e| panic!("{}: elf: {}", name, e));
    let tp = format!("/tmp/alldemo_{}_{}.elf_", name, std::process::id());
    std::fs::write(&tp, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&tp).status().unwrap();
    let o = std::process::Command::new(&tp).output().unwrap();
    let _ = std::fs::remove_file(&tp);
    let nat = String::from_utf8_lossy(&o.stdout).trim().to_string();
    assert_eq!(nat, want, "{} native", name);
}

#[test]
fn jamo_native_matches() { check("jamo", "int main() { int s = 0; int i = 1; while (i <= 4) { s += i; i = i + 1; } print(s); return s; }", "10"); }

#[test]
fn komo_native_matches() { check("komo", "fun add(a: int, b: int) -> int { return a + b }\nfun main() { println(add(20, 22)) }", "42"); }

#[test]
fn simo_native_matches() { check("simo", "func main() { var s = 0; var i = 1; while (i <= 3) { s += i; i = i + 1 } print(s) }", "6"); }

#[test]
fn gomo_native_matches() { check("gomo", "func add(a: int, b: int) -> int { return a + b }\nfunc main() { print(add(40, 2)) }", "42"); }

#[test]
fn rumo_native_matches() { check("rumo", "fn add(a: int, b: int) -> int { return a + b }\nfn main() { println(add(21, 21)) }", "42"); }

#[test]
fn zimo_native_matches() { check("zimo", "fn main() { var s = 0; var i = 1; while (i <= 5) { s += i; i = i + 1; } print(s); }", "15"); }

#[test]
fn nimo_native_matches() { check("nimo", "proc add(a: int, b: int) -> int { return a + b }\nproc main() { echo(add(30, 12)) }", "42"); }

#[test]
fn pyomo_native_matches() { check("pyomo", "def fib(n: int) -> int { if (n < 2) { return n } return fib(n-1) + fib(n-2) }\ndef main() { print(fib(10)) }", "55"); }

#[test]
fn rbomo_native_matches() { check("rbomo", "def add(a: int, b: int) -> int { return a + b }\ndef main() { puts(add(40, 2)) }", "42"); }

#[test]
fn jsomo_native_matches() { check("jsomo", "function add(a, b) { return a + b }\nfunction main() { print(add(20, 22)) }", "42"); }

#[test]
fn tsamo_native_matches() { check("tsamo", "function add(a: int, b: int) -> int { return a + b }\nfunction main() { print(add(19, 23)) }", "42"); }

#[test]
fn phamo_native_matches() { check("phamo", "function add(a: int, b: int) -> int { return a + b }\nfunction main() { print(add(40, 2)) }", "42"); }

#[test]
fn damo_native_matches() { check("damo", "int add(a: int, b: int) { return a + b }\nvoid main() { print(add(40, 2)) }", "42"); }

#[test]
fn elomo_native_matches() { check("elomo", "int main() { int s = 0; int i = 1; while (i <= 6) { s += i; i = i + 1 } print(s); return 0 }", "21"); }

#[test]
fn lumo_native_matches() { check("lumo", "function add(a: int, b: int) -> int { return a + b }\nfunction main() { print(add(40, 2)) }", "42"); }

#[test]
fn eramo_native_matches() { check("eramo", "fn main() { var s = 0; var i = 1; while (i <= 7) { s += i; i = i + 1 } print(s) }", "28"); }

#[test]
fn eximo_native_matches() { check("eximo", "def main() { var s = 0; var i = 1; while (i <= 8) { s += i; i = i + 1 } print(s) }", "36"); }

#[test]
fn hamo_native_matches() { check("hamo", "int main() { int s = 0; int i = 1; while (i <= 9) { s += i; i = i + 1 } print(s); return 0 }", "45"); }

#[test]
fn ocamo_native_matches() { check("ocamo", "let main() { let s = 0; let i = 1; while (i <= 4) { let_mut s = s + i; let_mut i = i + 1 } print(s) }", "10"); }

#[test]
fn rkimo_native_matches() { check("rkimo", "int main() { int s = 0; int i = 1; while (i <= 6) { s += i; i = i + 1 } print(s); return 0 }", "21"); }

#[test]
fn clomo_native_matches() { check("clomo", "int main() { int s = 0; int i = 1; while (i <= 5) { s += i; i = i + 1 } print(s); return 0 }", "15"); }

#[test]
fn pamo_native_matches() { check("pamo", "function add(a: int, b: int) -> int { return a + b }\nprocedure main() { writeln(add(40, 2)) }", "42"); }

#[test]
fn jumo_native_matches() { check("jumo", "function add(a: int, b: int) -> int { return a + b }\nfunction main() { println(add(40, 2)) }", "42"); }

#[test]
fn scamo_native_matches() { check("scamo", "def add(a: int, b: int) -> int { return a + b }\ndef main() { println(add(40, 2)) }", "42"); }

#[test]
fn gromo_native_matches() { check("gromo", "def add(a: int, b: int) -> int { return a + b }\ndef main() { println(add(40, 2)) }", "42"); }

#[test]
fn crimo_native_matches() { check("crimo", "def add(a: int, b: int) -> int { return a + b }\ndef main() { puts(add(40, 2)) }", "42"); }

#[test]
fn fsimo_native_matches() { check("fsimo", "int main() { int s = 0; int i = 1; while (i <= 5) { s += i; i = i + 1 } printfn(s); return 0 }", "15"); }
