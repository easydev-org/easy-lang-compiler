// Sylth `weak` references (ARC): a weak binding does NOT retain its target. It must therefore not be
// released at scope exit (doing so would over-release the owner). Type rules: weak requires a class
// type and a class instance initializer. Interpreter + native AOT (live= observable).
use easy_lang_compiler::{quartz, ssa_native};
fn interp(src: &str) -> Vec<String> { quartz::run(src).expect("run") }
fn rejected(src: &str) -> bool { quartz::check(src).is_err() }
fn native(src: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = quartz::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/sylth_weak_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join("\n")
}

#[test]
fn weak_binding_is_allowed_and_reads_owner() {
    let src = "class C { var v: Int; }\nfunc main() { var a: C = C(); a.v = 5; weak var w: C = a; print(a.v); }";
    assert_eq!(interp(src)[0], "5");
    assert!(!rejected(src));
    assert_eq!(native(src), "5");
}

#[test]
fn weak_does_not_leak_or_over_release() {
    // with a strong owner + weak alias, the object is released exactly once -> live=0, no double free
    let src = "class C { var v: Int; }\nfunc main() { var a: C = C(); weak var w: C = a; print(1); }";
    assert_eq!(interp(src)[0..2].to_vec(), vec!["1", "live=0"]);
}

#[test]
fn weak_requires_class_type() {
    assert!(rejected("func main() { weak var w: Int = 5; }"));
}

#[test]
fn weak_requires_class_instance() {
    assert!(rejected("func main() { var x: Int = 5; weak var w: Int = x; }"));
}

#[test]
fn two_strong_aliases_one_object() {
    // aliasing shares the object (ARC reference semantics); fields identical.
    let src = "class C { var v: Int; }\nfunc main() { var a: C = C(); a.v = 9; var b: C = a; print(b.v); }";
    assert_eq!(interp(src)[0], "9");
    assert_eq!(native(src), "9");
}
