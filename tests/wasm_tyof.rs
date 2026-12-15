//! `TyOf` on the wasm backend used to emit a constant 0, so `ty_of(true)` returned 0 instead of 1 —
//! a SILENT wrong answer (the other unsupported ops were rejected, this one was not). The tag is now
//! derived from the register's static type. We execute the module with node to prove the value.
use easy_lang_ir::{FnBuilder, ProgramBuilder};

fn have_node() -> bool {
    std::process::Command::new("node").arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

fn run_wasm(w: &[u8], tag: &str) -> Option<Vec<String>> {
    let path = format!("/tmp/wasm_tyof_{}.wasm", tag);
    std::fs::write(&path, w).ok()?;
    let js = r#"
const fs=require('fs');
const b=fs.readFileSync(process.argv[2]);
let out=[]; let inst;
const mod=new WebAssembly.Module(b);
inst=new WebAssembly.Instance(mod,{env:{ print:(x)=>out.push(x.toString()) }});
inst.exports.main();
console.log(JSON.stringify(out));
"#;
    let jsp = format!("/tmp/wasm_tyof_harness_{}.js", tag);
    std::fs::write(&jsp, js).ok()?;
    let o = std::process::Command::new("node").arg(&jsp).arg(&path).output().ok()?;
    let _ = std::fs::remove_file(&path);
    let s = String::from_utf8_lossy(&o.stdout);
    let s = s.trim();
    if !s.starts_with('[') { return None; }
    let inner = s.trim_start_matches('[').trim_end_matches(']');
    if inner.is_empty() { return Some(vec![]); }
    Some(inner.split(',').map(|x| x.trim().trim_matches('"').to_string()).collect())
}

fn program_with_tag_bool() -> easy_lang_ir::Program {
    let mut f = FnBuilder::new("main", &[]);
    let b = f.const_bool(true);
    let t = f.ty_tag(b);
    f.print(t);
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    pb.build().unwrap()
}

#[test]
fn wasm_tyof_bool_is_one_not_zero() {
    let p = program_with_tag_bool();
    let bytes = easy_lang_backends::compile_to(&p, easy_lang_backend_core::Output::Wasm)
        .expect("wasm compile");
    if !have_node() {
        eprintln!("skip: node unavailable");
        return;
    }
    let out = run_wasm(&bytes, "bool").expect("node run");
    assert_eq!(out, vec!["1".to_string()], "ty_of(true) must be 1 on wasm, not 0");
}

#[test]
fn wasm_rejects_recv_msg_instead_of_silently_returning_zero() {
    // Mailbox semantics are not in the wasm subset; it must say so, not emit 0.
    let mut g = FnBuilder::new("main", &[]);
    let m = g.recv_msg();
    g.print(m);
    let z = g.const_i64(0);
    g.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(g.finish());
    let p = pb.build().unwrap();
    let err = easy_lang_backends::compile_to(&p, easy_lang_backend_core::Output::Wasm)
        .expect_err("RecvMsg must be rejected on wasm");
    assert!(err.contains("RecvMsg") || err.contains("features"), "unexpected error: {err}");
}
