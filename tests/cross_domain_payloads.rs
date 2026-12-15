// EarthVM / multi-domain transfer of struct, list and dict payloads.
//
// A struct (`SVal::Rec`) sent between domains fell to the string fallback in `sval_to_nodule` — the
// receiver got the text "{x: 7, y: 8}" instead of a value whose fields can be read. Lists and dicts
// already marshalled. Fix: a record crosses as a heap container with a leading b'R' marker (fields as
// alternating Str-key / value pairs); `decode_obj` recognises it and rebuilds an `SVal::Rec`, so a
// received struct prints correctly AND its fields are readable with `FieldGet`.
//
// These build the SSA directly (a frontend recv-then-`.` field read is a separate parse concern).
use easy_lang_frontends::managed::GcPolicy;
use easy_lang_frontends::nodule::Nodule;
use easy_lang_frontends::ssa::{FnBuilder, Interp, ProgramBuilder};
use std::sync::atomic::{AtomicUsize, Ordering};

fn run(recv: FnBuilder, send: FnBuilder, tag: &str) -> Vec<String> {
    static N: AtomicUsize = AtomicUsize::new(0);
    let _ = N.fetch_add(1, Ordering::Relaxed);
    let mut pb = ProgramBuilder::new(); pb.add(recv.finish()); let rp = pb.build().unwrap();
    let mut pb2 = ProgramBuilder::new(); pb2.add(send.finish()); let sp = pb2.build().unwrap();
    let mut nod = Nodule::new();
    let r = nod.spawn(tag, GcPolicy::MarkSweep);
    let s = nod.spawn("s", GcPolicy::MarkSweep);
    Interp::run_domains(&[rp, sp], &mut nod, &[r, s]).unwrap();
    nod.output(r)
}

#[test]
fn struct_crosses_domain_with_fields_readable() {
    // sender: NewRec{x:7,y:8}, send to 0. receiver: recv, print .x and .y.
    let mut sb = FnBuilder::new("main", &[]);
    let a = sb.const_i64(7); let b = sb.const_i64(8);
    let rec = sb.new_rec(&[("x", a), ("y", b)]);
    let tor = sb.const_i64(0); sb.send_msg_to(tor, rec);
    let mut rb = FnBuilder::new("main", &[]);
    let got = rb.recv_msg();
    let x = rb.field_get(got, "x"); rb.print(x);
    let y = rb.field_get(got, "y"); rb.print(y);
    assert_eq!(run(rb, sb, "r"), vec!["7".to_string(), "8".to_string()]);
}

#[test]
fn struct_crosses_domain_prints_whole() {
    let mut sb = FnBuilder::new("main", &[]);
    let a = sb.const_i64(3); let b = sb.const_i64(4);
    let rec = sb.new_rec(&[("x", a), ("y", b)]);
    let tor = sb.const_i64(0); sb.send_msg_to(tor, rec);
    let mut rb = FnBuilder::new("main", &[]);
    let got = rb.recv_msg();
    // Assert it is a real record: read a field (a stringified struct would yield Unit/0), then print.
    let x = rb.field_get(got, "x"); rb.print(x);
    rb.print(got);
    let out = run(rb, sb, "r");
    assert_eq!(out[0], "3", "field readable after crossing the mailbox (real SVal::Rec)");
    assert_eq!(out[1], "{x: 3, y: 4}");
}

#[test]
fn list_crosses_domain_with_elements_readable() {
    let mut sb = FnBuilder::new("main", &[]);
    let a = sb.const_i64(10); let b = sb.const_i64(20); let c = sb.const_i64(30);
    let lst = sb.coll_op(easy_lang_frontends::ssa::CollOp::NewList, &[a, b, c]);
    let tor = sb.const_i64(0); sb.send_msg_to(tor, lst);
    let mut rb = FnBuilder::new("main", &[]);
    let got = rb.recv_msg();
    let zero = rb.const_i64(0); let one = rb.const_i64(1);
    let e0 = rb.coll_op(easy_lang_frontends::ssa::CollOp::ListGet, &[got, zero]); rb.print(e0);
    let e1 = rb.coll_op(easy_lang_frontends::ssa::CollOp::ListGet, &[got, one]); rb.print(e1);
    assert_eq!(run(rb, sb, "r"), vec!["10".to_string(), "20".to_string()]);
}

#[test]
fn dict_crosses_domain_with_lookup() {
    let mut sb = FnBuilder::new("main", &[]);
    let m = sb.coll_op(easy_lang_frontends::ssa::CollOp::NewDict, &[]);
    let k = sb.const_i64(1); let v = sb.const_i64(99);
    let m2 = sb.coll_op(easy_lang_frontends::ssa::CollOp::DictSet, &[m, k, v]);
    sb.define("__m", m2);
    let tor = sb.const_i64(0);
    let mreg = sb.load("__m").unwrap();
    sb.send_msg_to(tor, mreg);
    let mut rb = FnBuilder::new("main", &[]);
    let got = rb.recv_msg();
    let key = rb.const_i64(1);
    let val = rb.coll_op(easy_lang_frontends::ssa::CollOp::DictGet, &[got, key]);
    rb.print(val);
    assert_eq!(run(rb, sb, "r"), vec!["99".to_string()]);
}
