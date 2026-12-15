// 乙: EarthVm hosts language domains through the CANONICAL SSA pipeline and runs them on the
// SSA interpreter into its shared Nodule — no legacy stack VM involved.
use easy_lang_frontends::earthvm::default_earthvm;

#[test]
fn earthvm_hosts_languages_on_ssa() {
    // This test hosts legacy probe languages (gorn5/spinel) on the shared runtime.
    let mut g = default_earthvm(1_000_000);
    let doms = g.submit_domains(&[
        ("lang0005", "go", "print(6 * 7)"),
        ("lang0013", "sp", "fn main() {\nval x = 20 + 22\nprintln(x)\n}"),
        ("lang0000", "fl", "fn main() -> i64 { print(3 * 14); return 0; }"),
    ]).unwrap();
    assert_eq!(g.output(doms[0]), vec!["42".to_string()]);
    assert_eq!(g.output(doms[1]), vec!["42".to_string()]);
    assert_eq!(g.output(doms[2]), vec!["42".to_string()], "three languages, one SSA runtime");
}
