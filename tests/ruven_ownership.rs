// Ruven's defining feature: a compile-time OWNERSHIP / BORROW checker that rejects the classic
// memory errors before codegen. Each case asserts accept-vs-reject (a soundness contract).
use easy_lang_compiler::graphite;
fn errs(src: &str) -> bool { graphite::run(src).is_err() }

#[test]
fn rejects_use_after_move() {
    assert!(errs("fn main() { let a: str = \"hi\"; let b: str = a; print(a); }"));
}
#[test]
fn rejects_double_move() {
    assert!(errs("fn main() { let a: str = \"hi\"; let b: str = a; let c: str = a; print(b); }"));
}
#[test]
fn rejects_use_after_drop() {
    assert!(errs("fn main() { let a: str = \"hi\"; drop(a); print(a); }"));
}
#[test]
fn allows_copy_types() {
    // i64 is Copy: use after "copy" is fine.
    assert!(!errs("fn main() { let a: i64 = 5; let b: i64 = a; print(a + b); }"));
}
#[test]
fn rejects_move_while_borrowed() {
    assert!(errs("fn main() { let a: str = \"hi\"; let r: &str = &a; let b: str = a; print(b); }"));
}
#[test]
fn rejects_two_mutable_borrows() {
    assert!(errs("fn main() { let mut a: str = \"hi\"; let m1: &mut str = &mut a; let m2: &mut str = &mut a; print(*m1); }"));
}
#[test]
fn rejects_mut_then_shared_borrow() {
    assert!(errs("fn main() { let mut a: str = \"hi\"; let m: &mut str = &mut a; let r: &str = &a; print(*r); }"));
}
#[test]
fn rejects_read_while_mutably_borrowed() {
    // reading the owner while a &mut exists is a conflict (this was a real hole, now closed).
    assert!(errs("fn main() { let mut a: str = \"hi\"; let m: &mut str = &mut a; print(a); }"));
}
#[test]
fn allows_shared_borrows() {
    assert!(!errs("fn main() { let a: str = \"hi\"; let r1: &str = &a; let r2: &str = &a; print(*r1); print(*r2); }"));
}
#[test]
fn allows_read_through_mut_borrow() {
    assert!(!errs("fn main() { let mut a: str = \"hi\"; let m: &mut str = &mut a; print(*m); }"));
}
#[test]
fn rejects_conditional_move_then_use() {
    assert!(errs("fn main() { let a: str = \"hi\"; if 1 < 2 { let b: str = a; } print(a); }"));
}
#[test]
fn rejects_move_in_loop() {
    assert!(errs("fn main() { let a: str = \"hi\"; let i = 0; while i < 2 { let b: str = a; i = i + 1; } }"));
}
