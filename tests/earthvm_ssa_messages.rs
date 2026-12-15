// 乙 step 2: cross-domain messaging on the SSA scheduler (no stack VM).
// kael5 `send 41 to 0` -> gorn5 `recv got; print(got+1)` = 42.
use easy_lang_frontends::earthvm::default_earthvm;

#[test]
fn ssa_cross_domain_send_recv() {
    let mut g = default_earthvm(1_000_000);
    // domain 0: gorn5 receiver ; domain 1: kael5 sender
    let doms = g.submit_domains(&[
        ("lang0005", "recv_side", "recv got\nprint(got + 1)"),
        ("lang0005", "send_side", "send 41 to 0\nprintln(100 - 1)"),
    ]).expect("submit_domains");
    assert_eq!(g.output(doms[0]), vec!["42".to_string()], "gorn5 received 41 and printed 42");
    assert_eq!(g.output(doms[1]), vec!["99".to_string()], "kael5 printed 99");
}
