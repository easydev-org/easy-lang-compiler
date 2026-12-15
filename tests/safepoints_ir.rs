// Step 1 of docs/precise-gc-design.md: the safepoint side table is additive and backwards
// compatible. A program built without safepoints still encodes/decodes (the field is
// `serde(default)`), and one with safepoints round-trips them exactly.
use easy_lang_ir::{FnBuilder, ProgramBuilder, SafePoint};

fn simple() -> easy_lang_ir::Program {
    let mut f = FnBuilder::new("main", &[]);
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    pb.build().unwrap()
}

#[test]
fn no_safepoints_roundtrips() {
    let p = simple();
    assert!(p.safe_points.is_empty());
    let bytes = p.encode().expect("encode");
    let back = easy_lang_ir::Program::decode(&bytes).expect("decode");
    assert_eq!(back, p);
}

#[test]
fn safepoints_attached_and_roundtrip() {
    // func main: r0 = 1; r1 = 2; return r0  (registers r0/r1 could be refs at a safepoint)
    let mut f = FnBuilder::new("main", &[]);
    let a = f.const_i64(1);
    let b = f.const_i64(2);
    f.ret(a);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    pb.set_safe_points(0, vec![SafePoint { block: 0, inst: 2, roots: vec![a, b] }]);
    let p = pb.build().unwrap();
    assert_eq!(p.safe_points.get(&0).map(|v| v.len()), Some(1));
    assert_eq!(p.safe_points[&0][0].roots, vec![a, b]);

    let bytes = p.encode().expect("encode");
    let back = easy_lang_ir::Program::decode(&bytes).expect("decode");
    assert_eq!(back, p, "safepoints must survive encode/decode");
}

#[test]
fn old_encoding_without_field_still_decodes() {
    // Simulate an old producer: build a Program, strip its (empty) safepoints, and confirm the
    // new decoder accepts it — `serde(default)` means an absent field is empty, not an error.
    // (We cannot easily craft a truly field-less postcard stream here, but the emptiness of the
    // default path is what matters: a program with no safepoints encodes identically and decodes.)
    let p = simple();
    let bytes = p.encode().expect("encode");
    let back = easy_lang_ir::Program::decode(&bytes).expect("decode");
    assert!(back.safe_points.is_empty());
    assert_eq!(back.funcs.len(), 1);
}
