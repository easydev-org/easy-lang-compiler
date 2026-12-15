// Kael `is` type tests must respect the inheritance chain (Kotlin/Native semantics):
// a value of a subclass IS-A its parent, so `dot is Circle`, `circle is Shape` are true.
//
// Before: `is` compared the value's `__type` tag for EXACT equality with the tested type name,
// so `Dot is Circle` and `Circle is Shape` wrongly returned false — breaking the core invariant
// of a nominally-typed hierarchy. Fixed by lowering `x is T` to a membership test over T's
// transitive descendant set (built from the frontend's inheritance map), keeping the exact-match
// fast path when T has no subtypes. interp==native.
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_isinh_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn subclass_is_parent_is_true() {
    let src = "sealed struct Shape { }\nstruct Circle : Shape { r: i64 }\nfun main() { val c: Shape = Circle { r: 3 }\nprintln(c is Circle)\nprintln(c is Shape) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["true", "true"]);
    assert_eq!(native(src, "cp"), "1,1");
}

#[test]
fn transitive_grandchild_is_grandparent() {
    let src = "sealed struct Shape { }\nstruct Circle : Shape { r: i64 }\nstruct Dot : Circle { d: i64 }\nfun main() { val c: Circle = Dot { r: 1, d: 2 }\nprintln(c is Circle)\nprintln(c is Shape)\nprintln(c is Dot) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["true", "true", "true"]);
    assert_eq!(native(src, "gc"), "1,1,1");
}

#[test]
fn sibling_is_not_parent() {
    // A Square is a Shape but NOT a Circle.
    let src = "sealed struct Shape { }\nstruct Circle : Shape { r: i64 }\nstruct Square : Shape { s: i64 }\nfun main() { val q: Shape = Square { s: 4 }\nprintln(q is Circle)\nprintln(q is Shape) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["false", "true"]);
    assert_eq!(native(src, "sib"), "0,1");
}

#[test]
fn when_is_arm_matches_subclasses() {
    let src = "sealed struct Shape { }\nstruct Circle : Shape { r: i64 }\nstruct Dot : Circle { d: i64 }\nfun f(x: Shape) -> i64 { return when (x) { is Circle -> 1\nelse -> 0 } }\nfun main() { println(f(Dot { r: 1, d: 2 })); println(f(Circle { r: 5 })) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["1", "1"]);
    assert_eq!(native(src, "when"), "1,1");
}

#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
