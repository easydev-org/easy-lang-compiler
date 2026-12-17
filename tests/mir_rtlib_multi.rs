//! The MIR-written list/dict runtime on JVM / CLR / JS / BEAM / wasm (differential vs the HIR
//! interpreter).
use easy_lang_ir::*;

fn prog() -> Program {
    // l = [1,2,3]; n = len(l); v = l[1]; d = {5:50, 7:70}; dg = d[5]; print(n); print(v); print(dg)
    let mut f = FnBuilder::new("main", &[]);
    let a = f.const_i64(1);
    let b = f.const_i64(2);
    let c = f.const_i64(3);
    let l = f.coll_op(CollOp::NewList, &[a, b, c]);
    let n = f.coll_op(CollOp::Len, &[l]);
    f.print(n);
    let idx = f.const_i64(1);
    let v = f.coll_op(CollOp::ListGet, &[l, idx]);
    f.print(v);
    let d = f.coll_op(CollOp::NewDict, &[]);
    let k5 = f.const_i64(5);
    let v50 = f.const_i64(50);
    let d = f.coll_op(CollOp::DictSet, &[d, k5, v50]);
    let k7 = f.const_i64(7);
    let v70 = f.const_i64(70);
    let d = f.coll_op(CollOp::DictSet, &[d, k7, v70]);
    let dg = f.coll_op(CollOp::DictGet, &[d, k5]);
    f.print(dg);
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    pb.build().unwrap()
}

fn mir(p: &Program) -> easy_lang_mir::MProgram {
    let m = easy_lang_mir::lower_program(p).expect("lower");
    easy_lang_mir::verify_program(&m).expect("verify");
    easy_lang_mir::optimize(m)
}

fn expected(p: &Program) -> Vec<String> {
    easy_lang_runtime::Interp::run_program(p).expect("hir")
}

#[test]
fn rtlib_jvm() {
    let p = prog();
    let j = easy_backend_jvm::mir_jvm::compile_jvm(&mir(&p)).expect("mir->jvm");
    let d = "/tmp/mir_rtlib_jvm";
    std::fs::create_dir_all(d).unwrap();
    std::fs::write(format!("{d}/EasyProgram.j"), &j).unwrap();
    let o = std::process::Command::new("jasmin").arg("EasyProgram.j").current_dir(d).output().unwrap();
    assert!(o.status.success(), "jasmin: {}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    let o = std::process::Command::new("java").args(["-cp", d, "EasyProgram"]).output().unwrap();
    let out = String::from_utf8_lossy(&o.stdout);
    let got: Vec<String> = out.lines().map(|s| s.to_string()).collect();
    assert_eq!(got, expected(&p), "jvm rtlib: {}{}", out, String::from_utf8_lossy(&o.stderr));
}

#[test]
fn rtlib_clr() {
    let p = prog();
    let il = easy_backend_clr::mir_clr::compile_clr(&mir(&p)).expect("mir->clr");
    let d = "/tmp/mir_rtlib_clr";
    std::fs::create_dir_all(d).unwrap();
    std::fs::write(format!("{d}/EasyProgram.il"), &il).unwrap();
    let o = std::process::Command::new("ilasm").arg(format!("/output={d}/EasyProgram.exe")).arg(format!("{d}/EasyProgram.il")).output().unwrap();
    assert!(o.status.success(), "ilasm: {}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    let o = std::process::Command::new("mono").arg(format!("{d}/EasyProgram.exe")).output().unwrap();
    let out = String::from_utf8_lossy(&o.stdout);
    let got: Vec<String> = out.lines().map(|s| s.to_string()).collect();
    assert_eq!(got, expected(&p), "clr rtlib: {}{}", out, String::from_utf8_lossy(&o.stderr));
}

#[test]
fn rtlib_js() {
    let p = prog();
    let js = easy_backend_js::mir_js::compile_js(&mir(&p)).expect("mir->js");
    std::fs::write("/tmp/mir_rtlib_js.js", &js).unwrap();
    let o = std::process::Command::new("node").arg("/tmp/mir_rtlib_js.js").output().unwrap();
    let out = String::from_utf8_lossy(&o.stdout);
    let got: Vec<String> = out.lines().map(|s| s.to_string()).collect();
    assert_eq!(got, expected(&p), "js rtlib: {}{}", out, String::from_utf8_lossy(&o.stderr));
}

#[test]
fn rtlib_wasm() {
    let p = prog();
    let w = easy_lang_backends::mir_wasm::compile_wasm(&mir(&p)).expect("mir->wasm");
    std::fs::write("/tmp/mir_rtlib_wasm.wasm", &w).unwrap();
    let js = r#"
const fs=require('fs'); const b=fs.readFileSync('/tmp/mir_rtlib_wasm.wasm');
let out=[]; const i=new WebAssembly.Instance(new WebAssembly.Module(b),{env:{print:(x)=>out.push(Number(x))}});
i.exports.main(); console.log(out.join('\n'));
"#;
    std::fs::write("/tmp/mir_rtlib_wasm.js", js).unwrap();
    let o = std::process::Command::new("node").arg("/tmp/mir_rtlib_wasm.js").output().unwrap();
    let out = String::from_utf8_lossy(&o.stdout);
    let got: Vec<String> = out.lines().map(|s| s.to_string()).collect();
    assert_eq!(got, expected(&p), "wasm rtlib: {}{}", out, String::from_utf8_lossy(&o.stderr));
}

#[test]
fn rtlib_beam() {
    let p = prog();
    let ast = easy_backend_beam::mir_beam::compile_beam(&mir(&p)).expect("mir->beam");
    std::fs::write("/tmp/mir_rtlib_beam.ast", &ast).unwrap();
    let script = "{ok,T}=file:read_file(\"/tmp/mir_rtlib_beam.ast\"),{ok,Ts,_}=erl_scan:string(binary_to_list(T)),{ok,F}=erl_parse:parse_term(Ts),{ok,easyprog,B}=compile:forms(F,[binary]),code:load_binary(easyprog,\"x\",B),easyprog:main(),halt().";
    let o = std::process::Command::new("erl").args(["-noshell", "-eval", script]).output().unwrap();
    let out = String::from_utf8_lossy(&o.stdout);
    let got: Vec<String> = out.split_whitespace().map(|s| s.to_string()).collect();
    assert_eq!(got, expected(&p), "beam rtlib: {}{}", out, String::from_utf8_lossy(&o.stderr));
}
