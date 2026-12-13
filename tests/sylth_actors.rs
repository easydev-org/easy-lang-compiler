// Sylth's distinctive ACTOR model (Swift-style): an `actor` is an isolated reference type — its
// state is reachable only through methods (message-style calls), and direct field access from
// outside is a compile error. Methods mutate the actor's own fields; a lifted `Actor_method(self,..)`
// executes on the actor's identity object. Interpreter + native AOT.
use easy_lang_compiler::{quartz, ssa_native};
fn interp(src: &str) -> Vec<String> { quartz::run(src).expect("run") }
fn rejected(src: &str) -> bool { quartz::check(src).is_err() }
fn native(src: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = quartz::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/sylth_actor_{}_{}.elf", n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join("\n")
}

const COUNTER: &str = "actor Counter {\n var n: Int;\n func inc() { n = n + 1; }\n func get() -> Int { return n; }\n}\n";

#[test]
fn method_mutates_isolated_state() {
    let src = format!("{COUNTER}func main() {{ let c: Counter = Counter(); c.inc(); c.inc(); c.inc(); print(c.get()); }}");
    assert_eq!(interp(&src)[0], "3");
    assert_eq!(native(&src), "3");
}

#[test]
fn two_actors_have_independent_state() {
    let src = format!("{COUNTER}func main() {{ let a: Counter = Counter(); let b: Counter = Counter(); a.inc(); a.inc(); b.inc(); print(a.get()); print(b.get()); }}");
    assert_eq!(interp(&src)[0..2].to_vec(), vec!["2", "1"]);
    assert_eq!(native(&src), "2\n1");
}

#[test]
fn method_takes_arguments() {
    let src = "actor Acc {\n var t: Int;\n func add(x: Int) { t = t + x; }\n func get() -> Int { return t; }\n}\nfunc main() { let a: Acc = Acc(); a.add(10); a.add(32); print(a.get()); }";
    assert_eq!(interp(src)[0], "42");
    assert_eq!(native(src), "42");
}

#[test]
fn external_field_read_is_rejected() {
    let src = format!("{COUNTER}func main() {{ let c: Counter = Counter(); print(c.n); }}");
    assert!(rejected(&src), "reading an actor field from outside must be rejected");
}

#[test]
fn external_field_write_is_rejected() {
    let src = format!("{COUNTER}func main() {{ let c: Counter = Counter(); c.n = 5; }}");
    assert!(rejected(&src), "writing an actor field from outside must be rejected");
}

#[test]
fn plain_class_fields_still_public() {
    // semantics guard: only ACTORS are isolated; a plain class keeps external field access.
    let src = "class P {\n var v: Int;\n}\nfunc main() { let p: P = P(); p.v = 7; print(p.v); }";
    assert!(!rejected(src));
    assert_eq!(interp(src)[0], "7");
}

#[test]
fn method_calls_sibling_method_on_self() {
    // an actor method invoking another of its own methods (`self.bump()`) — a core actor pattern
    let src = "actor A {\n var n: Int;\n func bump() { n = n + 1; }\n func bump2() { self.bump(); self.bump(); }\n func get() -> Int { return n; }\n}\nfunc main() { let a: A = A(); a.bump2(); print(a.get()); }";
    assert_eq!(interp(src)[0], "2");
    assert_eq!(native(src), "2");
}

#[test]
fn method_result_in_expression() {
    let src = "actor A {\n var n: Int;\n func get() -> Int { return n; }\n}\nfunc main() { let a: A = A(); print(a.get() + 10); }";
    assert_eq!(interp(src)[0], "10");
    assert_eq!(native(src), "10");
}

#[test]
fn actor_method_takes_another_actor() {
    // cross-actor: B.useA(a) reads a's state through a method (objects pass by identity)
    let src = "actor A {\n var n: Int;\n func get() -> Int { return n; }\n}\nactor B {\n var v: Int;\n func useA(a: A) -> Int { return a.get() + v; }\n}\nfunc main() { let a: A = A(); let b: B = B(); print(b.useA(a)); }";
    assert_eq!(interp(src)[0], "0");
    assert_eq!(native(src), "0");
}
