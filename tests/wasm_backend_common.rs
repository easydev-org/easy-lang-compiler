// Cross-backend provenance parity: the SAME IR provenance analysis (`backend_common`) now drives
// both native and wasm, so a construct the wasm backend previously mis-classified is fixed.
//
// Specifically: `list + list` (BinOp::Add on two lists) must be recognised as a LIST on wasm.
// The old wasm-local `wasm_list_regs` lacked the `BinOp::Add` list-concat rule, so the concat
// result was treated as a scalar → wrong output. The shared `backend_common::list_regs` adds the
// rule, and wasm now uses it. Runs the wasm module on node (skipped if node is absent).
use easy_lang_frontends::{lang0001, ssa, ssa_wasm};

fn run_wasm(w: &[u8]) -> Option<Vec<String>> {
    std::fs::write("/tmp/wasm_concat.wasm", w).ok()?;
    let js = r#"const fs=require('fs');const b=fs.readFileSync('/tmp/wasm_concat.wasm');let out=[];let inst;
const mod=new WebAssembly.Module(b);inst=new WebAssembly.Instance(mod,{env:{print:(x)=>out.push(x.toString()),
printstr:(p,l)=>{const m=new Uint8Array(inst.exports.memory.buffer);out.push(Buffer.from(m.slice(Number(p),Number(p)+Number(l))).toString());}}});
inst.exports.main();console.log(JSON.stringify(out));"#;
    std::fs::write("/tmp/wasm_concat.js", js).ok()?;
    let o = std::process::Command::new("node").arg("/tmp/wasm_concat.js").output().ok()?;
    let s = String::from_utf8_lossy(&o.stdout);
    let s = s.trim();
    if !s.starts_with('[') { return None; }
    let inner = s.trim_start_matches('[').trim_end_matches(']');
    if inner.is_empty() { return Some(vec![]); }
    Some(inner.split(',').map(|x| x.trim().trim_matches('"').to_string()).collect())
}

fn have_node() -> bool {
    std::process::Command::new("node").arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

#[test]
fn wasm_list_concat_is_a_list() {
    let src = "fun main() { val a = listOf(1,2)\nval b = listOf(3,4)\nval c = a + b\nprintln(c.size)\nprintln(c[0])\nprintln(c[3]) }";
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let interp = ssa::Interp::run_program(&p).expect("interp");
    assert_eq!(interp, vec!["4", "1", "4"]);
    let w = ssa_wasm::SsaWasmBackend.compile_ssa(&p).expect("wasm");
    if have_node() {
        assert_eq!(run_wasm(&w).expect("node run"), vec!["4", "1", "4"],
            "wasm must treat `list + list` as a list (shared backend_common rule)");
    }
}
