//! End-to-end proof MIR drives a wasm target: HIR -> MIR -> verify -> opt -> mir_wasm -> node.
use easy_lang_ir::*;

fn run(p: &Program, tag: &str) -> String {
    let m = easy_lang_mir::lower_program(p).expect("lower");
    easy_lang_mir::verify_program(&m).expect("verify");
    let m = easy_lang_mir::optimize(m);
    let wasm = easy_lang_backends::mir_wasm::compile_wasm(&m).expect("mir->wasm");
    let wp = format!("/tmp/mir_wasm_{}.wasm", tag);
    std::fs::write(&wp, &wasm).unwrap();
    let js = r#"
const fs=require('fs');
const b=fs.readFileSync(process.argv[2]);
let out=[];
const mod=new WebAssembly.Module(b);
const inst=new WebAssembly.Instance(mod,{env:{ print:(x)=>out.push(x.toString()) }});
if (inst.exports.main) inst.exports.main();
console.log(JSON.stringify(out));
"#;
    let jp = format!("/tmp/mir_wasm_{}_h.js", tag);
    std::fs::write(&jp, js).unwrap();
    let o = std::process::Command::new("node").arg(&jp).arg(&wp).output().expect("node");
    let s = String::from_utf8_lossy(&o.stdout);
    let s = s.trim();
    if !s.starts_with('[') {
        panic!("node failed: {}\n{}", s, String::from_utf8_lossy(&o.stderr));
    }
    s.trim_matches(|c| c == '[' || c == ']' || c == '"').replace("\",\"", ",")
}

fn sum_loop(n0: i64) -> Program {
    let mut f = FnBuilder::new("main", &[]);
    let zero = f.const_i64(0);
    f.define("s", zero);
    f.define("i", zero);
    f.while_loop(
        |b| { let i = b.load("i")?; let n = b.const_i64(n0); Ok(b.bin(BinOp::Lt, i, n)) },
        |b| {
            let s = b.load("s")?; let i = b.load("i")?;
            let ns = b.bin(BinOp::Add, s, i);
            b.define("s", ns);
            let i = b.load("i")?; let one = b.const_i64(1);
            let ni = b.bin(BinOp::Add, i, one);
            b.define("i", ni);
            Ok(())
        },
    ).unwrap();
    let s = f.load("s").unwrap(); f.print(s);
    let z = f.const_i64(0); f.ret(z);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish()); pb.build().unwrap()
}

#[test]
fn mir_wasm_arith_loop() {
    let mut f = FnBuilder::new("main", &[]);
    let a = f.const_i64(2); let b = f.const_i64(3);
    let s = f.bin(BinOp::Add, a, b);
    let c = f.const_i64(4);
    let m = f.bin(BinOp::Mul, s, c);
    let ten = f.const_i64(10); let two = f.const_i64(2);
    let d = f.bin(BinOp::Div, ten, two);
    let r = f.bin(BinOp::Sub, m, d);
    f.print(r);
    let z = f.const_i64(0); f.ret(z);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish());
    let out = run(&pb.build().unwrap(), "arith");
    assert_eq!(out.trim(), "15", "mir->wasm arith: {out}");
    let out = run(&sum_loop(10), "loop10");
    assert_eq!(out.trim(), "45", "mir->wasm sum: {out}");
    let out = run(&sum_loop(1000), "loop1000");
    assert_eq!(out.trim(), "499500", "mir->wasm sum 0..1000: {out}");
}
