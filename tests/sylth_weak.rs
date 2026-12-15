// Sylth `weak` references under REAL ARC reference counting.
//
// A `weak` binding does NOT retain its target. The guarantee (Swift semantics) is that a weak
// reference to a deallocated object reads as `nil`, NEVER as a stale value. Making that sound
// required a real per-object refcount in the lowering/runtime:
//
//   * a class-typed alias (`var b = a`) retains; a fresh allocation (`var a = C()`) transfers its
//     +1; a `weak` binding retains NOTHING and a `weak` binding of a fresh temporary drops it;
//   * reassigning a class-typed var (`a = C()`) releases the OLD value, so a prior weak ref to it
//     now observes nil;
//   * a closure env retains captured objects (so a deferred actor message outliving `main` keeps
//     its actor alive) and releases them after the message runs;
//   * reading a field of a dead object yields nil, not stale data — on the interpreter AND on the
//     native AOT backend (which keeps a real `[refcount][fields]` layout).
//
// Each test below failed on the pre-refcount implementation (weak kept the target alive, so a
// reassigned-away target stayed live=1 and its weak ref returned a stale field value).
use easy_lang_frontends::{lang0003, ssa_native};

fn interp(src: &str) -> Vec<String> { lang0003::run(src).expect("run") }
fn rejected(src: &str) -> bool { lang0003::check(src).is_err() }

fn native(src: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/sylth_weakarc_{}_{}.elf_", n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| l.trim() != "deinit")
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn weak_reads_nil_after_target_is_reassigned_away() {
    // `a` is reassigned to a fresh C; the old object's rc hits 0. A weak ref to it must now read
    // nil (interpreter: empty line), NOT the stale value 5. live=0 confirms the old object is gone.
    let src = "class C { var v: Int; }\nfunc main() { var a: C = C(); a.v = 5; weak var w: C = a; a = C(); print(w.v); }";
    let out = interp(src);
    assert_eq!(out[0], ""); // nil, not "5"
    assert_eq!(out[1], "live=0"); // no leak: the reassigned-away object was released
}

#[test]
fn weak_reads_live_value_while_target_alive() {
    // While a strong owner exists, the weak ref resolves normally, and the object is freed at exit.
    let src = "class C { var v: Int; }\nfunc main() { var a: C = C(); a.v = 7; weak var w: C = a; print(w.v); }";
    let out = interp(src);
    assert_eq!(out[0], "7");
    assert_eq!(out[1], "live=0");
}

#[test]
fn weak_to_fresh_temporary_is_immediately_nil_and_does_not_leak() {
    // `weak var w = C()`: the allocation has no strong holder, so its +1 is dropped at once. The
    // weak reads nil and nothing leaks (live=0). (Pre-refcount this leaked: live=1.)
    let src = "class C { var v: Int; }\nfunc main() { weak var w: C = C(); print(w.v); }";
    let out = interp(src);
    assert_eq!(out[0], "");
    assert_eq!(out[1], "live=0");
}

#[test]
fn strong_aliases_keep_object_alive_through_reassignment() {
    // Two strong aliases share one object; reassigning ONE alias must not free the object (the
    // other alias still owns a ref). b.v is still 7 and nothing dangles.
    let src = "class C { var v: Int; }\nfunc main() { var a: C = C(); a.v = 7; var b: C = a; a = C(); print(b.v); print(1); }";
    let out = interp(src);
    assert_eq!(out[0], "7");
    assert_eq!(out[1], "1");
    assert_eq!(out[2], "live=0");
}

#[test]
fn passing_object_to_fn_does_not_over_release_caller() {
    // A callee that owns its class-typed parameter retains on entry and releases at exit; the
    // caller's object must remain valid after the call returns (no use-after-free).
    let src = "class C { var v: Int; }\nfunc peek(x: C) -> Int { return x.v; }\nfunc main() { var a: C = C(); a.v = 5; print(peek(a)); print(a.v); }";
    let out = interp(src);
    assert_eq!(out[0], "5");
    assert_eq!(out[1], "5");
    assert_eq!(out[2], "live=0");
}

#[test]
fn deferred_actor_message_keeps_actor_alive_through_main_exit() {
    // Async-by-default: bare actor calls are deferred past `main`. The message closure retains the
    // actor, so it survives main's scope release and the enqueued messages still run (1,2), then
    // the actor is freed (live=0).
    let src = "actor A {\n var n: Int;\n func bump() { n = n + 1; print(n); }\n}\nfunc main() { let a: A = A(); a.bump(); a.bump(); print(100); }";
    let out = interp(src);
    assert_eq!(out[0..3].to_vec(), vec!["100", "1", "2"]);
    assert_eq!(out[3], "live=0");
}

#[test]
fn native_weak_nil_after_reassign_does_not_return_stale_value() {
    // Native AOT keeps a real refcount; a dead object's field read must yield 0 (nil), not the
    // stale 5. (Pre-fix the native backend returned the stale value.)
    let src = "class C { var v: Int; }\nfunc main() { var a: C = C(); a.v = 5; weak var w: C = a; a = C(); print(w.v); print(1); }";
    let out = native(src);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "0"); // nil, not "5"
    assert_eq!(lines[1], "1");
}

#[test]
fn native_weak_reads_live_value() {
    let src = "class C { var v: Int; }\nfunc main() { var a: C = C(); a.v = 7; weak var w: C = a; print(w.v); }";
    assert_eq!(native(src), "7");
}

#[test]
fn native_strong_alias_survives_reassignment() {
    let src = "class C { var v: Int; }\nfunc main() { var a: C = C(); a.v = 7; var b: C = a; a = C(); print(b.v); }";
    assert_eq!(native(src), "7");
}

#[test]
fn weak_still_requires_class_type_and_instance() {
    // The type rules are unchanged by the ARC work.
    assert!(rejected("func main() { weak var w: Int = 5; }"));
    assert!(rejected("func main() { var x: Int = 5; weak var w: Int = x; }"));
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
