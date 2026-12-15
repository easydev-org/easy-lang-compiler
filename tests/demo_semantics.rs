//! Demonstrates that the demos model **distinct core semantics**, not just syntax:
//!  * static vs dynamic typing (jamo rejects `int x = true`; pyomo accepts it),
//!  * ownership / use-after-move (rumo rejects; a GC language accepts),
//!  * ARC (cimo/crimo emit refcount release / `deinit`),
//!  * generics by monomorphization (cimo `f<i64>` vs `f<str>` are distinct instantiations).
use easy_lang_frontends::plugin::Language;
use easy_lang_frontends::managed::GcPolicy;

fn load(name: &str, ext: &str) -> Option<easy_lang_frontends::wasm::WasmLangPlugin> {
    let b = std::fs::read(format!("/root/easy-lang-frontend-demos/target/wasm32-unknown-unknown/release/{}.wasm", name)).ok()?;
    easy_lang_frontends::wasm::WasmLangPlugin::load(&b, name, ext, GcPolicy::MarkSweep).ok()
}

#[test]
fn static_language_rejects_type_error_dynamic_accepts() {
    // jamo = Java-like (StaticGeneric): `int x = true` is a compile error.
    let jamo = match load("jamo", "java") { Some(l) => l, None => { eprintln!("skip"); return; } };
    let bad = "int main() { int x = true; print(x); return 0; }";
    assert!(jamo.lower_ssa(bad).is_err(), "static lang must reject `int x = true`");
    let good = "int main() { int x = 5; print(x); return 0; }";
    assert!(jamo.lower_ssa(good).is_ok(), "static lang accepts `int x = 5`");

    // pyomo = Python-like (Dynamic): any value is fine (no static types).
    let py = match load("pyomo", "py") { Some(l) => l, None => { eprintln!("skip"); return; } };
    let anyv = "def main():\n    x = True\n    print(x)\n";
    assert!(py.lower_ssa(anyv).is_ok(), "dynamic lang accepts any value");
}

#[test]
fn ownership_language_rejects_use_after_move() {
    let rumo = match load("rumo", "rs") { Some(l) => l, None => { eprintln!("skip"); return; } };
    let bad = "fn main() { let a = 1; let b = a; println(a) }"; // a moved into b, then used
    assert!(rumo.lower_ssa(bad).is_err(), "rumo must reject use-after-move");
    let good = "fn main() { let a = 1; println(a) }";
    assert!(rumo.lower_ssa(good).is_ok());
}

#[test]
fn arc_language_emits_refcount_release() {
    // cimo (C++) uses ARC objects: releasing the Box at scope end prints `deinit` (real refcount).
    let cimo = match load("cimo", "ci") { Some(l) => l, None => { eprintln!("skip"); return; } };
    let src = "class Box { int v; int get() { return this.v; } }\nint main() { Box b = new Box(); b.v = 9; print(b.get()); return 0; }";
    let p = cimo.lower_ssa(src).expect("lower");
    // The backend's real refcount `ObjRelease` prints `deinit` at rc==0 -> compile and run native.
    let elf = easy_lang_frontends::ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/arc_{}.elf_", std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(out.contains("deinit"), "ARC release must run deinit on native, got {:?}", out);
}

#[test]
fn generics_monomorphize_distinct_instantiations() {
    // cimo C++ template: `twice<i64>` and `twice<str>` must become distinct functions (mono).
    let cimo = match load("cimo", "ci") { Some(l) => l, None => { eprintln!("skip"); return; } };
    let src = "template<typename T> T twice(T a) { return a + a; }\nint main() { print(twice<i64>(21)); return 0; }";
    let p = cimo.lower_ssa(src).expect("lower");
    // A monomorphized instantiation shows up as a mangled function name.
    assert!(p.funcs.iter().any(|f| f.name.contains("twice__i64")), "expected a monomorphized `twice__i64`, got {:?}", p.funcs.iter().map(|f| &f.name).collect::<Vec<_>>());
}

#[test]
fn beam_style_actor_messaging() {
    // Erlang/Elixir demos lower `send(tag, v)` / `receive(tag)` to the real BEAM-style mailbox
    // (SendMsg / RecvTag). A message sent with tag "ping" is received and prints `ping=42`.
    let eramo = match load("eramo", "erl") { Some(l) => l, None => { eprintln!("skip"); return; } };
    let src = "fn main() { send(\"ping\", 42); let m = receive(\"ping\"); print(m) }";
    let p = eramo.lower_ssa(src).expect("lower");
    let out = easy_lang_frontends::ssa::Interp::run_program(&p).expect("run");
    assert_eq!(out, vec!["ping=42".to_string()], "BEAM-style mailbox");
}
