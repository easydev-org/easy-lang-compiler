// Gorn (and the whole family): `Result` crossing a domain mailbox must preserve its TAG and
// PAYLOAD — it is the family's one error channel, not a value to stringify. Before the fix,
// `sval_to_nodule` had no `SVal::Res` arm and fell through to the string fallback, so the receiver
// got the text "Err(42)": `isErr` was false and `errVal` was empty. These tests build the SSA
// directly (Result isn't exposed as a send-able value by a frontend yet) and pin the wire contract:
//   * an Err arrives with isErr=true and its payload intact;
//   * an Ok arrives with isOk=true and its payload intact;
//   * multiple Results keep FIFO order and independent tags;
//   * a domain is isolated (a Result sent to one receiver doesn't appear in another).
use easy_lang_frontends::managed::GcPolicy;
use easy_lang_frontends::nodule::Nodule;
use easy_lang_frontends::ir::{B, };
use easy_lang_frontends::ssa::{FnBuilder, Interp, ProgramBuilder, Ty};

fn program(f: FnBuilder) -> easy_lang_frontends::ssa::Program {
    let mut pb = ProgramBuilder::new(); pb.add(f.finish()); pb.build().unwrap()
}

#[test]
fn err_result_crosses_domain_with_tag_and_payload() {
    // receiver: print isErr(x), then errVal(x)
    let mut rb = FnBuilder::new("main", &[]);
    let got = rb.recv_msg();
    let iserr = rb.builtin(B::IsErr, &[got], Ty::Bool); rb.print(iserr);
    let ev = rb.builtin(B::ErrVal, &[got], Ty::I64); rb.print(ev);
    let rp = program(rb);
    // sender: send Err(42) to 0
    let mut sb = FnBuilder::new("main", &[]);
    let v = sb.const_i64(42);
    let res = sb.builtin(B::ErrNew, &[v], Ty::Unit);
    let to = sb.const_i64(0); sb.send_msg_to(to, res);
    let sp = program(sb);
    let mut nod = Nodule::new();
    let d0 = nod.spawn("r", GcPolicy::MarkSweep);
    let d1 = nod.spawn("s", GcPolicy::MarkSweep);
    Interp::run_domains(&[rp, sp], &mut nod, &[d0, d1]).unwrap();
    assert_eq!(nod.output(d0), vec!["true".to_string(), "42".to_string()], "Err tag + payload preserved across domains");
}

#[test]
fn ok_result_crosses_domain_with_tag_and_payload() {
    let mut rb = FnBuilder::new("main", &[]);
    let got = rb.recv_msg();
    let isok = rb.builtin(B::IsOk, &[got], Ty::Bool); rb.print(isok);
    let okv = rb.builtin(B::OkVal, &[got], Ty::I64); rb.print(okv);
    let rp = program(rb);
    let mut sb = FnBuilder::new("main", &[]);
    let v = sb.const_i64(7);
    let res = sb.builtin(B::OkNew, &[v], Ty::Unit);
    let to = sb.const_i64(0); sb.send_msg_to(to, res);
    let sp = program(sb);
    let mut nod = Nodule::new();
    let d0 = nod.spawn("r", GcPolicy::MarkSweep);
    let d1 = nod.spawn("s", GcPolicy::MarkSweep);
    Interp::run_domains(&[rp, sp], &mut nod, &[d0, d1]).unwrap();
    assert_eq!(nod.output(d0), vec!["true".to_string(), "7".to_string()]);
}

#[test]
fn multiple_results_keep_fifo_order_and_tags() {
    // Send Ok(7) then Err(9); receiver sees (isOk=true, okVal=7) then (isOk=false).
    let mut rb = FnBuilder::new("main", &[]);
    for _ in 0..2 {
        let got = rb.recv_msg();
        let isok = rb.builtin(B::IsOk, &[got], Ty::Bool); rb.print(isok);
        let okv = rb.builtin(B::OkVal, &[got], Ty::I64); rb.print(okv);
    }
    let rp = program(rb);
    let mut sb = FnBuilder::new("main", &[]);
    let to = sb.const_i64(0);
    let a = sb.const_i64(7); let ok = sb.builtin(B::OkNew, &[a], Ty::Unit); sb.send_msg_to(to, ok);
    let b = sb.const_i64(9); let err = sb.builtin(B::ErrNew, &[b], Ty::Unit); sb.send_msg_to(to, err);
    let sp = program(sb);
    let mut nod = Nodule::new();
    let d0 = nod.spawn("r", GcPolicy::MarkSweep);
    let d1 = nod.spawn("s", GcPolicy::MarkSweep);
    Interp::run_domains(&[rp, sp], &mut nod, &[d0, d1]).unwrap();
    // Ok(7): isOk=true, okVal=7 ; Err(9): isOk=false, okVal=(empty/unit)
    assert_eq!(nod.output(d0), vec!["true".to_string(), "7".to_string(), "false".to_string(), "".to_string()]);
}

#[test]
fn result_stays_isolated_to_its_target_domain() {
    // Result sent to domain 0 must not leak into domain 1's mailbox (a plain int goes to 1).
    let mut r0 = FnBuilder::new("main", &[]);
    let g0 = r0.recv_msg();
    let iserr = r0.builtin(B::IsErr, &[g0], Ty::Bool); r0.print(iserr);
    let p0 = program(r0);
    let mut r1 = FnBuilder::new("main", &[]);
    let g1 = r1.recv_msg(); r1.print(g1);
    let p1 = program(r1);
    let mut sb = FnBuilder::new("main", &[]);
    let v = sb.const_i64(42); let res = sb.builtin(B::ErrNew, &[v], Ty::Unit);
    let z = sb.const_i64(0); sb.send_msg_to(z, res);
    let five = sb.const_i64(5); let one = sb.const_i64(1); sb.send_msg_to(one, five);
    let sp = program(sb);
    let mut nod = Nodule::new();
    let d0 = nod.spawn("r0", GcPolicy::MarkSweep);
    let d1 = nod.spawn("r1", GcPolicy::MarkSweep);
    let d2 = nod.spawn("s", GcPolicy::MarkSweep);
    Interp::run_domains(&[p0, p1, sp], &mut nod, &[d0, d1, d2]).unwrap();
    assert_eq!(nod.output(d0), vec!["true".to_string()], "domain 0 got the Err Result");
    assert_eq!(nod.output(d1), vec!["5".to_string()], "domain 1 got its plain int, not the Result");
}

#[test]
fn result_with_string_payload_crosses_domain() {
    // Err("boom"): the payload is a string; it must survive as a string, not be re-stringified.
    let mut rb = FnBuilder::new("main", &[]);
    let got = rb.recv_msg();
    let iserr = rb.builtin(B::IsErr, &[got], Ty::Bool); rb.print(iserr);
    let ev = rb.builtin(B::ErrVal, &[got], Ty::Str); rb.print(ev);
    let rp = program(rb);
    let mut sb = FnBuilder::new("main", &[]);
    let s = sb.const_str("boom");
    let res = sb.builtin(B::ErrNew, &[s], Ty::Unit);
    let to = sb.const_i64(0); sb.send_msg_to(to, res);
    let sp = program(sb);
    let mut nod = Nodule::new();
    let d0 = nod.spawn("r", GcPolicy::MarkSweep);
    let d1 = nod.spawn("s", GcPolicy::MarkSweep);
    Interp::run_domains(&[rp, sp], &mut nod, &[d0, d1]).unwrap();
    assert_eq!(nod.output(d0), vec!["true".to_string(), "boom".to_string()], "string Err payload crosses intact (not lost, not re-stringified)");
}
