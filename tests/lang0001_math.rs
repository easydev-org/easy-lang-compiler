// Jade: integer math builtins abs / min / max.
use easy_lang_frontends::lang0001;

#[test]
fn math_builtins() {
    assert_eq!(lang0001::run("fun main() { print(abs(0 - 5))\nprint(abs(5)) }").unwrap(), vec!["5", "5"]);
    assert_eq!(lang0001::run("fun main() { print(min(3, 7))\nprint(max(3, 7)) }").unwrap(), vec!["3", "7"]);
    assert_eq!(lang0001::run("fun main() { print(min(9, 2) + max(9, 2)) }").unwrap(), vec!["11"]);
}

#[test]
fn math_requires_int() {
    assert!(lang0001::lower_ssa("fun main() { print(abs(true)) }").is_err());
}
