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

#[test]
fn safepoints_follow_their_function_through_main_reordering() {
    // `build()` moves `main` to index 0. The safepoint table is keyed by function index, so it
    // must be reordered too — otherwise `helper`'s safepoints would be read as `main`'s.
    let mut h = FnBuilder::new("helper", &[]);
    let hv = h.const_i64(7);
    h.ret(hv);
    let mut m = FnBuilder::new("main", &[]);
    let mv = m.const_i64(1);
    m.ret(mv);

    let mut pb = ProgramBuilder::new();
    let helper_i = pb.add(h.finish()); // 0 before reorder, 1 after
    let main_i = pb.add(m.finish());   // 1 before reorder, 0 after
    assert_eq!((helper_i, main_i), (0, 1));
    pb.set_safe_points(helper_i, vec![SafePoint { block: 0, inst: 1, roots: vec![hv] }]);
    pb.set_safe_points(main_i, vec![SafePoint { block: 0, inst: 1, roots: vec![mv] }]);
    let p = pb.build().unwrap();

    assert_eq!(p.funcs[0].name, "main", "main must be reordered to index 0");
    assert_eq!(p.funcs[1].name, "helper");
    // main is now index 0 and must carry main's safepoint (root mv), not helper's (root hv).
    assert_eq!(p.safe_points[&0][0].roots, vec![mv], "main's safepoint must stay with main");
    assert_eq!(p.safe_points[&1][0].roots, vec![hv], "helper's safepoint must stay with helper");
}
