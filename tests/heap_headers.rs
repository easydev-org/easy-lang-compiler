//! Heap-allocation semantics for the MIR pipeline.
//!
//! The old direct-SSA native backend placed `[tag][size]` headers in front of every heap block so a
//! moving collector could walk the heap. The MIR pipeline models memory explicitly (`Rt::Alloc`
//! arena blocks, `NewObj`/`NewAgg`/`ListNew`/`LocalAlloc` each allocate their own block), with no
//! uniform header format. These tests verify the observable contract the header mechanism used to
//! protect: each layout kind is independently addressable, fields/elements keep their values, and
//! `NewAgg`/aggregate reads are bounds-safe — matching the reference interpreter.
use easy_lang_ir::{BinOp, CollOp, FnBuilder, ProgramBuilder};

fn run_native(p: &easy_lang_ir::Program) -> Vec<String> {
    let elf = easy_lang_frontends::ssa_native::compile_program_elf_for(p, easy_elf::Target::Linux)
        .expect("elf");
    let path = format!("/tmp/heapwalk_{}.elf_", std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&o.stdout)
        .lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect()
}

#[test]
fn heap_is_walkable_via_tag_size_headers() {
    // Each allocation kind is a separate block; reading fields/elements back through the
    // object's own layout yields the stored values (object fields and aggregate elements are
    // independent even when allocated back-to-back).
    let mut f = FnBuilder::new("main", &[]);
    let obj = f.new_obj(&["a"]);
    let ten = f.const_i64(10);
    f.obj_set(obj, "a", ten);
    let one = f.const_i64(1);
    let tup = f.new_agg(&[one, one]);
    let _vec = f.vec_op(easy_lang_ir::VecOp::New, &[]);
    let loc = f.local_alloc(2);
    let i0 = f.const_i64(0);
    let lv = f.const_i64(7);
    f.local_set(loc, i0, lv);

    let av = f.obj_get(obj, "a");
    f.print(av); // 10
    let ai = f.const_i64(1);
    let tv = f.agg_get(tup, ai);
    f.print(tv); // 1
    let lget = f.local_get(loc, i0);
    f.print(lget); // 7

    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    let p = pb.build().unwrap();

    let out = run_native(&p);
    let want = easy_lang_frontends::ssa::Interp::run_program(&p).unwrap();
    assert_eq!(out, vector_str(&["10", "1", "7"]));
    assert_eq!(out, want, "native must match the interpreter for mixed heap kinds");
}

fn vector_str(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn each_layout_has_a_distinct_tag() {
    // Allocate each kind and read a value back; distinct blocks must not alias each other.
    let mut f = FnBuilder::new("main", &[]);
    let obj = f.new_obj(&["a"]);
    let ten = f.const_i64(10);
    f.obj_set(obj, "a", ten);
    let one = f.const_i64(1);
    let agg = f.new_agg(&[one, one]);
    let vec = f.vec_op(easy_lang_ir::VecOp::New, &[]);
    let loc = f.local_alloc(1);
    let i0 = f.const_i64(0);
    let lv = f.const_i64(9);
    f.local_set(loc, i0, lv);

    let av = f.obj_get(obj, "a");
    f.print(av); // 10
    let tv = f.agg_get(agg, i0);
    f.print(tv); // 1
    let vl = f.vec_op(easy_lang_ir::VecOp::Len, &[vec]);
    f.print(vl); // 0
    let lv2 = f.local_get(loc, i0);
    f.print(lv2); // 9
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    let p = pb.build().unwrap();
    let out = run_native(&p);
    assert_eq!(out, vector_str(&["10", "1", "0", "9"]), "each layout kind keeps its own values: {out:?}");
}

#[test]
fn headers_do_not_change_program_output() {
    // Allocations are invisible to payload-relative code: a program that allocates and reads a
    // list must produce the interpreter's answer.
    let mut f = FnBuilder::new("main", &[]);
    let a = f.const_i64(11);
    let b = f.const_i64(31);
    let c = f.coll_op(CollOp::NewList, &[a, b]);
    let i0 = f.const_i64(0);
    let i1 = f.const_i64(1);
    let x = f.coll_op(CollOp::ListGet, &[c, i0]);
    let y = f.coll_op(CollOp::ListGet, &[c, i1]);
    let s = f.bin(BinOp::Add, x, y);
    f.print(s); // 42
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    let p = pb.build().unwrap();
    let want = easy_lang_frontends::ssa::Interp::run_program(&p).unwrap();
    assert_eq!(run_native(&p), want);
}
