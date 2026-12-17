//! Validate HIR->MIR lowering: for a set of HIR programs, verify the MIR, run it on the MIR
//! reference interpreter, and compare its output with the HIR interpreter's.
use easy_lang_ir::*;

fn run_hir(p: &Program) -> Vec<String> {
    easy_lang_runtime::Interp::run_program(p).expect("hir interp")
}

fn run_mir(p: &Program) -> Vec<String> {
    let m = easy_lang_mir::lower_program(p).expect("lower to mir");
    easy_lang_mir::verify_program(&m).expect("verify mir");
    let mut it = easy_lang_mir::interp::Interp::new(&m);
    it.run(&m).expect("mir interp")
}

fn check(label: &str, p: &Program) -> Vec<String> {
    let h = run_hir(p);
    assert!(!h.is_empty(), "HIR produced no output for {label} (test would be vacuous)");
    let m = run_mir(p);
    assert_eq!(m, h, "MIR vs HIR mismatch for {label}");
    m
}

#[test]
fn lowers_arithmetic_and_control_flow() {
    // print((2+3)*4 - 10/2)  -> 15
    let mut f = FnBuilder::new("main", &[]);
    let a = f.const_i64(2);
    let b = f.const_i64(3);
    let s = f.bin(BinOp::Add, a, b);
    let c = f.const_i64(4);
    let m = f.bin(BinOp::Mul, s, c);
    let ten = f.const_i64(10);
    let two = f.const_i64(2);
    let d = f.bin(BinOp::Div, ten, two);
    let r = f.bin(BinOp::Sub, m, d);
    f.print(r);
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    let p = pb.build().unwrap();
    assert_eq!(check("arith", &p), vec!["15"]);
}

#[test]
fn lowers_i32_wrapping() {
    // 32-bit int overflow via as_i32 / I32-typed ops
    let mut f = FnBuilder::new("main", &[]);
    let a = f.const_i32(2000000000);
    let b = f.const_i32(2000000000);
    let s = f.bin(BinOp::Add, a, b); // I32 op -> wraps to -294967296
    let s64 = f.as_i32(s);
    // print as i64 by widening explicitly
    f.print(s64);
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    let p = pb.build().unwrap();
    let out = check("i32wrap", &p);
    assert_eq!(out.len(), 1);
}

#[test]
fn lowers_loop_with_block_params() {
    // sum = 0; i = 0; while i < 10 { sum = sum + i; i = i + 1 } print(sum)  -> 45
    let mut f = FnBuilder::new("main", &[]);
    let zero = f.const_i64(0);
    let ten = f.const_i64(10);
    let one = f.const_i64(1);
    let s = f.define("s", zero);
    let i = f.define("i", zero);
    let _ = s;
    let _ = i;
    let s = f.load("s").unwrap();
    let i = f.load("i").unwrap();
    f.while_loop(
        |b| {
            let i = b.load("i")?;
            let ten = b.const_i64(10);
            Ok(b.bin(BinOp::Lt, i, ten))
        },
        |b| {
            let s = b.load("s")?;
            let i = b.load("i")?;
            let ns = b.bin(BinOp::Add, s, i);
            b.define("s", ns);
            let i = b.load("i")?;
            let one = b.const_i64(1);
            let ni = b.bin(BinOp::Add, i, one);
            b.define("i", ni);
            Ok(())
        },
    )
    .unwrap();
    let s = f.load("s").unwrap();
    f.print(s);
    let _ = (ten, one);
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    let p = pb.build().unwrap();
    assert_eq!(check("loop", &p), vec!["45"]);
}

#[test]
fn lowers_arrays_and_loop() {
    // a = new int[10]; for i in 0..10: a[i] = i*i ; print(a[7]) -> 49
    let mut f = FnBuilder::new("main", &[]);
    let n = f.const_i64(10);
    let a = f.zeros(&[n]);
    f.define("a", a);
    let zero = f.const_i64(0);
    f.define("i", zero);
    f.while_loop(
        |b| {
            let i = b.load("i")?;
            let ten = b.const_i64(10);
            Ok(b.bin(BinOp::Lt, i, ten))
        },
        |b| {
            let i = b.load("i")?;
            let a = b.load("a")?;
            let v = b.bin(BinOp::Mul, i, i);
            // arr ops are 1-based: store at i+1, length guard n+1
            let one = b.const_i64(1);
            let i1 = b.bin(BinOp::Add, i, one);
            let n = b.const_i64(10);
            let l1 = b.bin(BinOp::Add, n, one);
            b.arr_set_bounded(a, i1, l1, v);
            b.define("a", a);
            let i = b.load("i")?;
            let one = b.const_i64(1);
            let ni = b.bin(BinOp::Add, i, one);
            b.define("i", ni);
            Ok(())
        },
    )
    .unwrap();
    // read a[7] (1-based 8)
    let a = f.load("a").unwrap();
    let seven1 = f.const_i64(8);
    let len1 = f.const_i64(11);
    let v = f.arr_index_bounded(a, seven1, len1);
    f.print(v);
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    let p = pb.build().unwrap();
    assert_eq!(check("array", &p), vec!["49"]);
}

#[test]
fn lowers_calls_and_strings() {
    // helper f(x) = x + 1 ; main: print(f(41))
    let mut pb = ProgramBuilder::new();
    {
        let mut b = FnBuilder::new("inc", &[("x", Ty::I64)]);
        let x = b.load("x").unwrap();
        let one = b.const_i64(1);
        let r = b.bin(BinOp::Add, x, one);
        b.ret(r);
        pb.add(b.finish());
    }
    {
        let mut b = FnBuilder::new("main", &[]);
        let a = b.const_i64(41);
        let r = b.call(0, &[a], Ty::I64);
        b.print(r);
        let z = b.const_i64(0);
        b.ret(z);
        pb.add(b.finish());
    }
    let p = pb.build().unwrap();
    assert_eq!(check("call", &p), vec!["42"]);
}
