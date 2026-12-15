// Kael: Kotlin/Native-style reified generics — `x is T` on a type parameter.
//
// Kael's generics are erased by default (Kotlin/JVM model), but Kotlin/Native's headline feature
// is that a type parameter can be used in a runtime type test (`x is T`), which JVM erasure
// forbids. We implement the equivalent of `inline fun <reified T>`: a generic function that
// tests a type parameter is cloned once per concrete binding at each call site, `is T` is
// substituted with `is <Concrete>`, and the call retargeted. Functions that never test a type
// parameter stay fully erased (no bloat).
//
// Two binding sources, both supported:
//  - inference from the argument type (`describe(dog)`),
//  - explicit type arguments (`describe<Cat>(x)`) — Kotlin's `filterIsInstance<T>()` style.
// Primitive type parameters fold to `true` (a bare i64 has no `__type` field, but the checker
// already fixed x:T, so `x is T` holds by typing). interp==native throughout.
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_reify_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn is_type_param_matches_own_type() {
    let src = "struct Dog { a: i64 }\nfun describe<T>(x: T) -> bool { return x is T }\nfun main() { println(describe(Dog { a: 1 })) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["true"]);
    assert_eq!(native(src, "own"), "1");
}

#[test]
fn is_type_param_distinguishes_two_types() {
    // The same generic fn used for Dog and Cat produces distinct reified clones.
    let src = "struct Dog { a: i64 }\nstruct Cat { b: i64 }\nfun same<T>(x: T) -> bool { return x is T }\nfun main() { println(same(Dog { a: 1 })); println(same(Cat { b: 2 })) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["true", "true"]);
    assert_eq!(native(src, "two"), "1,1");
}

#[test]
fn explicit_type_arg_that_mismatches_is_false() {
    // `describe<Cat>(dog)` — explicit T=Cat, the value is a Dog, so `x is T` is false.
    let src = "struct Dog { a: i64 }\nstruct Cat { b: i64 }\nfun describe<T>(x: T) -> bool { return x is T }\nfun main() { println(describe<Cat>(Dog { a: 1 })) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["false"]);
    assert_eq!(native(src, "mismatch"), "0");
}

#[test]
fn explicit_type_arg_matches() {
    let src = "struct Dog { a: i64 }\nfun describe<T>(x: T) -> bool { return x is T }\nfun main() { println(describe<Dog>(Dog { a: 1 })) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["true"]);
    assert_eq!(native(src, "match"), "1");
}

#[test]
fn is_param_uses_inheritance() {
    // A test against a parent type must accept subclasses (Kotlin/Native IS-A).
    let src = "sealed struct Shape { }\nstruct Circle : Shape { r: i64 }\nstruct Square : Shape { s: i64 }\nfun kind<T>(x: T) -> i64 { if x is Shape { return 1 }\nreturn 0 }\nfun main() { println(kind(Circle { r: 1 })); println(kind(Square { s: 2 })) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["1", "1"]);
    assert_eq!(native(src, "inh"), "1,1");
}

#[test]
fn primitive_type_param_is_true() {
    // A bare i64 has no runtime tag; `x is T` with T=i64 is true by typing.
    let src = "fun describe<T>(x: T) -> bool { return x is T }\nfun main() { println(describe(5)) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["true"]);
    assert_eq!(native(src, "prim"), "1");
}

#[test]
fn generic_without_is_stays_erased() {
    // A generic passthrough that never tests a type param must not be cloned (no bloat).
    let src = "fun id<T>(x: T) -> T { return x }\nfun main() { println(id(7)); println(id(\"hi\")) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["7", "hi"]);
    let p = lang0001::lower_ssa(src).unwrap();
    // Exactly one `id` (no `id__*` clones): erasure preserved.
    let ids = p.funcs.iter().filter(|f| f.name == "id" || f.name.starts_with("id__")).count();
    assert_eq!(ids, 1, "non-reified generic must not be monomorphized");
}

#[test]
fn comparison_less_than_still_parses() {
    let src = "fun main() { val a = 3\nval b = 7\nprintln(a < b) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["true"]);
    assert_eq!(native(src, "lt"), "1");
}

#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
