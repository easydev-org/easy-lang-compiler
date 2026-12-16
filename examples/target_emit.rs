//! `target_emit` — emit a program for a given demo language to a bytecode target's assembly
//! text, for the end-to-end differential harnesses in /tmp. This is a tracked dev tool (not a
//! test), used to drive real `jasmin`/`ilasm`/`erlc`+VM runs against `javac`/`mcs`/`elixir`.
//!
//!   cargo run --example target_emit -- <lang> <jvm|clr|beam> '<source>'
//!
//! Writes the target assembly to /tmp/M.j, /tmp/M.il, or /tmp/M.forms respectively.
use easy_lang_frontends::plugin::Language;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 4 {
        eprintln!("usage: target_emit <lang> <jvm|clr|beam> '<source>'");
        return;
    }
    let (lang, target, src) = (&a[1], a[2].as_str(), &a[3]);
    let bytes = match std::fs::read(format!(
        "/root/easy-lang-frontend-demos/target/wasm32-unknown-unknown/release/{lang}.wasm"
    )) {
        Ok(b) => b,
        Err(e) => { eprintln!("LOWER-ERR no wasm: {e}"); return; }
    };
    let plugin = match easy_lang_frontends::wasm::WasmLangPlugin::load(
        &bytes, lang, "x", easy_lang_frontends::managed::GcPolicy::MarkSweep) {
        Ok(p) => p,
        Err(e) => { eprintln!("LOWER-ERR load: {e}"); return; }
    };
    let prog = match plugin.lower_ssa(src) {
        Ok(p) => p,
        Err(e) => { eprintln!("LOWER-ERR {e}"); return; }
    };
    let r = match target {
        "jvm" => easy_lang_frontends::backend_jvm::lower_to_jvm(&prog)
            .map(|c| { std::fs::write("/tmp/M.j", c.to_jasmin()).unwrap(); }),
        "clr" => easy_lang_frontends::backend_clr::lower_to_clr(&prog)
            .map(|c| { std::fs::write("/tmp/M.il", c.to_il()).unwrap(); }),
        "beam" => easy_lang_frontends::backend_beam::lower_to_beam(&prog)
            .map(|m| { std::fs::write("/tmp/M.forms", m.to_abstract_text()).unwrap(); }),
        other => Err(format!("unknown target {other}")),
    };
    match r {
        Ok(()) => eprintln!("OK-{target}"),
        Err(e) => eprintln!("BE-ERR {e}"),
    }
}
