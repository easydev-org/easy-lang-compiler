// Kael: explicit type arguments at a call site — `id<i64>(9)`, `pair<i64, str>(5, "x")`.
//
// `name<Type, ...>(args)` was mis-parsed as the comparison `name < Type > (args)` ("unknown
// variable id"). Fix: after an identifier, if `<` begins a valid type-argument list followed by
// `(` , parse and discard the types (erased at runtime) and emit a normal call. If it is NOT a
// type-arg call (e.g. `a < b`), rewind and parse as a comparison, so `<` / `>` semantics are intact.
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/targ_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn explicit_type_arg_single() {
    let src = "fun id<T>(x: T) -> T { return x }\nfun main() { print(id<i64>(9)) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["9"]);
    assert_eq!(native(src, "one"), "9");
}

#[test]
fn explicit_type_arg_two_params() {
    let src = "fun pair<A, B>(a: A, b: B) -> A { return a }\nfun main() { print(pair<i64, str>(5, \"x\")) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["5"]);
    assert_eq!(native(src, "two"), "5");
}

#[test]
fn comparison_less_than_still_works() {
    // The type-arg parser must not eat `a < b` (rewinds to comparison).
    let src = "fun main() { val a = 3\nval b = 7\nprint(a < b)\nprint(b < a) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["true", "false"]);
    assert_eq!(native(src, "lt"), "1,0");
}

#[test]
fn explicit_type_arg_in_expression() {
    let src = "fun sq<T>(x: T) -> T { return x }\nfun main() { val r = sq<i64>(6) + 1\nprint(r) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["7"]);
    assert_eq!(native(src, "expr"), "7");
}

#[test]
fn explicit_str_type_arg_prints_string_on_native() {
    // `id<str>("hi")` returns its Str param; the generic passthrough is recognised as a string on
    // native (callee returns a param, and that arg is Str), so it prints "hi" not the packed bits.
    let src = "fun id<T>(x: T) -> T { return x }\nfun main() { print(id<str>(\"hi\")) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["hi"]);
    assert_eq!(native(src, "sarg"), "hi");
}

#[test]
fn explicit_str_and_int_args_mixed() {
    let src = "fun id<T>(x: T) -> T { return x }\nfun main() { print(id<str>(\"hi\")); print(id<i64>(9)) }";
    assert_eq!(native(src, "mix"), "hi,9");
}

#[test]
fn generic_passthrough_int_arg_still_integer() {
    let src = "fun id<T>(x: T) -> T { return x }\nfun main() { print(id(9)) }";
    assert_eq!(native(src, "int"), "9");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
