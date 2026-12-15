// Kael's defining feature: null safety via flow-narrowing. These pin the soundness AND completeness
// of narrowing across if/else and early returns (the fixes made here). check() = accept/reject.
use easy_lang_frontends::lang0001;
fn rejected(src: &str) -> bool { lang0001::check(src).is_err() }

#[test]
fn nullable_used_as_nonnull_rejected() {
    assert!(rejected("fun f(x: Int?) -> Int { return x }\nfun main() { }"));
}

#[test]
fn narrow_in_then_branch() {
    // inside `if x != null`, x is Int
    assert!(!rejected("fun f(x: Int?) -> Int { if x != null { return x }\n return 0 }\nfun main() { }"));
}

#[test]
fn else_of_not_null_is_null_rejected() {
    // in the else of `x != null`, x is still null -> returning it as Int must be rejected
    assert!(rejected("fun f(x: Int?) -> Int { if x != null { return 0 } else { return x } }\nfun main() { }"));
}

#[test]
fn early_return_narrowing() {
    // `if x == null { return }` then x is non-null afterwards (completeness fix)
    assert!(!rejected("fun f(x: Int?) -> Int { if x == null { return 0 }\n return x + 1 }\nfun main() { }"));
}

#[test]
fn narrow_in_else_of_eq_null() {
    assert!(!rejected("fun f(x: Int?) -> Int { if x == null { return 0 } else { return x + 1 } }\nfun main() { }"));
}

#[test]
fn narrowed_program_runs_correctly() {
    let src = "fun f(x: Int?) -> Int { if x == null { return 0 }\n return x + 1 }\nfun main() { print(f(5)); print(f(null)) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["6", "0"]);
}
