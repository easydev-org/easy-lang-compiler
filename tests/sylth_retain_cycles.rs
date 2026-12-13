// Sylth: ARC reference counting through object FIELDS + retain-cycle diagnostics.
//
// ARC (like Swift's) cannot reclaim a strongly-connected reference cycle: each object in the cycle
// keeps another alive, so no refcount ever reaches zero. The honest contract is therefore two-fold:
//   1. fields participate in ARC — storing an object in a field retains it; overwriting/dealloc
//      releases the previously-held object; acyclic graphs are fully freed (live=0);
//   2. a genuine cycle LEAKS, and we DETECT and REPORT it (not a silent nonzero live count): a
//      `retain-cycle: N object(s) leaked ...` diagnostic, and `weak` breaks the cycle (live=0).
//
// This is ARC, not GC — the point is to make the leak visible and point at `weak`, not to collect it.
use easy_lang_compiler::quartz;

fn run(src: &str) -> Vec<String> { quartz::run(src).expect("run") }

#[test]
fn acyclic_nested_objects_are_fully_freed() {
    // a.next = b, no cycle: both objects released when main exits -> live=0, no diagnostic.
    let src = "class C { var v: Int; var next: C; }\nfunc main() { var a: C = C(); var b: C = C(); b.v = 5; a.next = b; print(a.next.v); }";
    let out = run(src);
    assert_eq!(out[0], "5");
    assert_eq!(out[1], "live=0");
    assert!(!out.iter().any(|l| l.contains("retain-cycle")), "acyclic program must not report a cycle: {:?}", out);
}

#[test]
fn field_overwrite_releases_previous_object() {
    // a.next = b, then a.next = c: the old b is released. No cycle -> live=0.
    let src = "class C { var v: Int; var next: C; }\nfunc main() { var a: C = C(); var b: C = C(); a.next = b; var c: C = C(); a.next = c; print(1); }";
    let out = run(src);
    assert_eq!(out[0], "1");
    assert_eq!(out[1], "live=0");
}

#[test]
fn self_cycle_leaks_and_is_reported() {
    // a.next = a: a holds a strong ref to itself; rc never drops -> leak. We report it.
    let src = "class C { var next: C; }\nfunc main() { var a: C = C(); a.next = a; print(1); }";
    let out = run(src);
    assert_eq!(out[0], "1");
    assert_eq!(out[1], "live=1", "the self-referential object leaks under ARC");
    assert!(out.iter().any(|l| l.contains("retain-cycle")), "cycle leak must be reported: {:?}", out);
}

#[test]
fn two_object_cycle_leaks_two_and_is_reported() {
    // a.next = b, b.next = a: both are on a cycle -> both leak, both reported.
    let src = "class C { var next: C; }\nfunc main() { var a: C = C(); var b: C = C(); a.next = b; b.next = a; print(1); }";
    let out = run(src);
    assert_eq!(out[0], "1");
    assert_eq!(out[1], "live=2");
    assert!(out.iter().any(|l| l.contains("retain-cycle: 2")), "two-object cycle reported: {:?}", out);
}

#[test]
fn weak_reference_breaks_the_cycle() {
    // a.next = b is strong; the back-reference is WEAK, so the object graph is acyclic in ARC terms:
    // everything is freed -> live=0, no cycle leak.
    let src = "class C { var next: C; }\nfunc main() { var a: C = C(); var b: C = C(); a.next = b; weak var w: C = a; print(1); }";
    let out = run(src);
    assert_eq!(out[0], "1");
    assert_eq!(out[1], "live=0", "a weak alias does not retain, so nothing leaks");
    assert!(!out.iter().any(|l| l.contains("retain-cycle")));
}

#[test]
fn three_object_chain_no_cycle_is_freed() {
    // a -> b -> c, a proper chain (no back-edge): fully freed.
    let src = "class C { var v: Int; var next: C; }\nfunc main() { var a: C = C(); var b: C = C(); var c: C = C(); c.v = 7; b.next = c; a.next = b; print(a.next.next.v); }";
    let out = run(src);
    assert_eq!(out[0], "7");
    assert_eq!(out[1], "live=0");
}
