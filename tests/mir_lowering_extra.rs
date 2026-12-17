//! Differential tests: HIR interpreter vs MIR lowering+interpreter for the newly lowered
//! instruction families (ref cells, local frames, static closures / CallInd / CallInd2 / Apply,
//! thunks / Force, handle table).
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
    assert!(!h.is_empty(), "HIR produced no output for {label}");
    let m = run_mir(p);
    assert_eq!(m, h, "MIR vs HIR mismatch for {label}");
    m
}

#[test]
fn lowers_ref_cells() {
    // x = ref 1; x = x + 41; print(*x)  -> 42
    let mut f = FnBuilder::new("main", &[]);
    let one = f.const_i64(1);
    let c = f.ref_new(one);
    let cur = f.ref_get(c);
    let fortyone = f.const_i64(41);
    let nv = f.bin(BinOp::Add, cur, fortyone);
    f.ref_set(c, nv);
    let out = f.ref_get(c);
    f.print(out);
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    let p = pb.build().unwrap();
    assert_eq!(check("ref", &p), vec!["42"]);
}

#[test]
fn lowers_local_frame() {
    // frame = local_alloc(3); local_set(frame,0,10); local_set(frame,1,20); local_set(frame,2,12);
    // print(local_get(frame,0)+local_get(frame,1)+local_get(frame,2)) -> 42
    let mut f = FnBuilder::new("main", &[]);
    let base = f.local_alloc(3);
    for (i, v) in [(0i64, 10i64), (1, 20), (2, 12)] {
        let idx = f.const_i64(i);
        let val = f.const_i64(v);
        f.local_set(base, idx, val);
    }
    let mut sum = f.const_i64(0);
    for i in 0..3i64 {
        let idx = f.const_i64(i);
        let v = f.local_get(base, idx);
        sum = f.bin(BinOp::Add, sum, v);
    }
    f.print(sum);
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    let p = pb.build().unwrap();
    assert_eq!(check("locals", &p), vec!["42"]);
}

#[test]
fn lowers_handle_table_identity() {
    // h = handle_new(ptr, slot); print(handle_get(h)) — identity on non-moving targets
    let mut f = FnBuilder::new("main", &[]);
    let v = f.const_i64(99);
    let h = f.handle_new(v, 7);
    let g = f.handle_get(h);
    f.print(g);
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    let p = pb.build().unwrap();
    assert_eq!(check("handle", &p), vec!["99"]);
}

#[test]
fn lowers_static_closure_and_apply() {
    // add(cap, x) = cap + x; main: c = make_closure(add, [40]); print(call_ind(c, 2)) -> 42
    let mut pb = ProgramBuilder::new();
    {
        let mut b = FnBuilder::new("add", &[("cap", Ty::I64), ("x", Ty::I64)]);
        let c = b.load("cap").unwrap();
        let x = b.load("x").unwrap();
        let r = b.bin(BinOp::Add, c, x);
        b.ret(r);
        pb.add(b.finish());
    }
    {
        let mut b = FnBuilder::new("main", &[]);
        let forty = b.const_i64(40);
        let clo = b.make_closure(0, &[forty]);
        let two = b.const_i64(2);
        let r = b.call_ind(clo, two);
        b.print(r);
        let z = b.const_i64(0);
        b.ret(z);
        pb.add(b.finish());
    }
    let p = pb.build().unwrap();
    assert_eq!(check("closure", &p), vec!["42"]);
}

#[test]
fn lowers_closure_apply_multi_arg() {
    // f(a,b,c) = a*100 + b*10 + c; c = make_closure(f, [4]); print(apply(c, [2, 3])) -> 423
    let mut pb = ProgramBuilder::new();
    {
        let mut b = FnBuilder::new("f", &[("a", Ty::I64), ("b", Ty::I64), ("c", Ty::I64)]);
        let a = b.load("a").unwrap();
        let bb = b.load("b").unwrap();
        let c = b.load("c").unwrap();
        let h = b.const_i64(100);
        let t = b.const_i64(10);
        let p1 = b.bin(BinOp::Mul, a, h);
        let p2 = b.bin(BinOp::Mul, bb, t);
        let s1 = b.bin(BinOp::Add, p1, p2);
        let r = b.bin(BinOp::Add, s1, c);
        b.ret(r);
        pb.add(b.finish());
    }
    {
        let mut b = FnBuilder::new("main", &[]);
        let four = b.const_i64(4);
        let clo = b.make_closure(0, &[four]);
        let two = b.const_i64(2);
        let three = b.const_i64(3);
        let r = b.apply(clo, &[two, three]);
        b.print(r);
        let z = b.const_i64(0);
        b.ret(z);
        pb.add(b.finish());
    }
    let p = pb.build().unwrap();
    assert_eq!(check("apply", &p), vec!["423"]);
}

#[test]
fn lowers_make_thunk_force() {
    // body() captures none: returns 7; thunk = make_thunk(body, []); print(force(thunk)) -> 7
    let mut pb = ProgramBuilder::new();
    {
        let mut b = FnBuilder::new("body", &[]);
        let v = b.const_i64(7);
        b.ret(v);
        pb.add(b.finish());
    }
    {
        let mut b = FnBuilder::new("main", &[]);
        let t = b.make_thunk(0, &[]);
        let v = b.force(t);
        b.print(v);
        let z = b.const_i64(0);
        b.ret(z);
        pb.add(b.finish());
    }
    let p = pb.build().unwrap();
    assert_eq!(check("thunk", &p), vec!["7"]);
}
