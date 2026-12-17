//! MIR->BEAM array loop via a process-dictionary map arena.
use easy_lang_ir::*;
fn array_loop(n0: i64) -> Program {
    let mut f = FnBuilder::new("main", &[]);
    let n = f.const_i64(n0);
    let n1 = { let one = f.const_i64(1); f.bin(BinOp::Add, n, one) };
    let a = f.zeros(&[n1]);
    f.define("a", a);
    let zero = f.const_i64(0);
    f.define("i", zero);
    f.define("sum", zero);
    f.while_loop(
        |b| { let i = b.load("i")?; let n = b.const_i64(n0); Ok(b.bin(BinOp::Lt, i, n)) },
        |b| {
            let i = b.load("i")?; let a = b.load("a")?;
            let three = b.const_i64(3); let m = b.bin(BinOp::Mul, i, three);
            let thousand = b.const_i64(1000); let v = b.bin(BinOp::Mod, m, thousand);
            let one = b.const_i64(1);
            let i1 = b.bin(BinOp::Add, i, one);
            let n = b.const_i64(n0); let l1 = b.bin(BinOp::Add, n, one);
            b.arr_set_bounded(a, i1, l1, v);
            b.define("a", a);
            let a2 = b.load("a")?; let load = b.arr_index_bounded(a2, i1, l1);
            let s = b.load("sum")?; let ns = b.bin(BinOp::Add, s, load);
            b.define("sum", ns);
            let i2 = b.load("i")?; let one2 = b.const_i64(1);
            let ni = b.bin(BinOp::Add, i2, one2);
            b.define("i", ni);
            Ok(())
        },
    ).unwrap();
    let s = f.load("sum").unwrap(); f.print(s);
    let z = f.const_i64(0); f.ret(z);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish()); pb.build().unwrap()
}
#[test]
fn mir_beam_array_loop_correct() {
    let p = array_loop(1000);
    let m = easy_lang_mir::lower_program(&p).expect("lower");
    easy_lang_mir::verify_program(&m).expect("verify");
    let m = easy_lang_mir::optimize(m);
    let ast = easy_backend_beam::mir_beam::compile_beam(&m).expect("mir->beam");
    let path = "/tmp/mir_beam_arr.ast";
    std::fs::write(path, &ast).unwrap();
    let script = format!(
        "{{ok,T}}=file:read_file(\"{path}\"),{{ok,Ts,_}}=erl_scan:string(binary_to_list(T)),\
{{ok,F}}=erl_parse:parse_term(Ts),case compile:forms(F,[binary,return_errors]) of \
{{ok,easyprog,B}}->code:load_binary(easyprog,\"x\",B),easyprog:main(),halt();E->io:format(\"ERR ~p~n\",[E]),halt(1) end."
    );
    let o = std::process::Command::new("erl").args(["-noshell", "-eval", &script]).output().unwrap();
    let out = String::from_utf8_lossy(&o.stdout);
    let h = easy_lang_runtime::Interp::run_program(&p).unwrap();
    assert_eq!(out.trim(), h[0].trim(), "mir-beam array loop: {} stderr {}", out, String::from_utf8_lossy(&o.stderr));
}
