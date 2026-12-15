// Sylth's distinctive ACTOR model (Swift-style): an `actor` is an isolated reference type — its
// state is reachable only through methods (message-style calls), and direct field access from
// outside is a compile error. Methods mutate the actor's own fields; a lifted `Actor_method(self,..)`
// executes on the actor's identity object. Interpreter + native AOT.
use easy_lang_frontends::{lang0003, ssa_native};
fn interp(src: &str) -> Vec<String> { lang0003::run(src).expect("run") }
fn rejected(src: &str) -> bool { lang0003::check(src).is_err() }
fn native(src: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/sylth_actor_{}_{}.elf_", n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join("\n")
}

const COUNTER: &str = "actor Counter {\n var n: Int;\n func inc() { n = n + 1; }\n func get() -> Int { return n; }\n}\n";

#[test]
fn method_mutates_isolated_state() {
    let src = format!("{COUNTER}func main() {{ let c: Counter = Counter(); sync c.inc(); sync c.inc(); sync c.inc(); print(c.get()); }}");
    assert_eq!(interp(&src)[0], "3");
    assert_eq!(native(&src), "3");
}

#[test]
fn two_actors_have_independent_state() {
    let src = format!("{COUNTER}func main() {{ let a: Counter = Counter(); let b: Counter = Counter(); sync a.inc(); sync a.inc(); sync b.inc(); print(a.get()); print(b.get()); }}");
    assert_eq!(interp(&src)[0..2].to_vec(), vec!["2", "1"]);
    assert_eq!(native(&src), "2\n1");
}

#[test]
fn method_takes_arguments() {
    let src = "actor Acc {\n var t: Int;\n func add(x: Int) { t = t + x; }\n func get() -> Int { return t; }\n}\nfunc main() { let a: Acc = Acc(); sync a.add(10); sync a.add(32); print(a.get()); }";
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
    let src = "actor A {\n var n: Int;\n func bump() { n = n + 1; }\n func bump2() { self.bump(); self.bump(); }\n func get() -> Int { return n; }\n}\nfunc main() { let a: A = A(); sync a.bump2(); print(a.get()); }";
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
    let src = "actor A {\n var n: Int;\n func get() -> Int { return n; }\n}\nactor B {\n var v: Int;\n func useA(a: A) -> Int { return a.get() + v; }\n}\nfunc main() { let a: A = A(); let b: B = B(); sync b.useA(a); print(0); }";
    assert_eq!(interp(src)[0], "0");
    assert_eq!(native(src), "0");
}

// ---- async-by-default dispatch vs. `sync` opt-in (message ordering oracle) ----

#[test]
fn messages_are_delivered_after_sender_continues() {
    // Default (async): bare `a.bump();` statements are MESSAGES — deferred to the mailbox phase, so
    // the sender's own `print(100)` runs FIRST, then the messages run serialized (1, 2).
    let src = "actor A {\n var n: Int;\n func bump() { n = n + 1; print(n); }\n}\nfunc main() { let a: A = A(); a.bump(); a.bump(); print(100); }";
    assert_eq!(interp(src)[0..3].to_vec(), vec!["100", "1", "2"]);
}

#[test]
fn sync_opt_in_runs_inline() {
    // `sync a.bump();` opts into an inline call: the side effects happen BEFORE `print(100)`.
    let src = "actor A {\n var n: Int;\n func bump() { n = n + 1; print(n); }\n}\nfunc main() { let a: A = A(); sync a.bump(); sync a.bump(); print(100); }";
    assert_eq!(interp(src)[0..3].to_vec(), vec!["1", "2", "100"]);
}

#[test]
fn value_position_call_is_synchronous() {
    // A method call whose RESULT is used (e.g. inside print(...)) stays synchronous, so the value
    // reflects prior `sync` mutations.
    let src = "actor A {\n var n: Int;\n func inc() { n = n + 1; }\n func get() -> Int { return n; }\n}\nfunc main() { let a: A = A(); sync a.inc(); sync a.inc(); print(a.get()); }";
    assert_eq!(interp(src)[0], "2");
}

#[test]
fn plain_class_same_method_name_is_not_deferred() {
    // A non-actor class with a method sharing an actor method's name must dispatch synchronously:
    // only actor receivers get mailbox deferral.
    let src = "class P {\n var n: Int;\n func bump() { n = n + 1; print(n); }\n}\nactor A {\n var n: Int;\n func bump() { n = n + 1; print(n); }\n}\nfunc main() { let p: P = P(); p.bump(); print(100); }";
    assert_eq!(interp(src)[0..2].to_vec(), vec!["1", "100"]);
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
