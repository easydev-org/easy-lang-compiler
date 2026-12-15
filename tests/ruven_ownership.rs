// Ruven's defining feature: a compile-time OWNERSHIP / BORROW checker that rejects the classic
// memory errors before codegen. Each case asserts accept-vs-reject (a soundness contract).
use easy_lang_frontends::lang0002;
fn errs(src: &str) -> bool { lang0002::run(src).is_err() }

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

#[test]
fn rejects_returning_reference_to_local() {
    // A reference to a stack local must not escape: the local dies at function exit (dangling).
    assert!(errs("fn f() -> &str { let a: str = \"x\"; return &a; }\nfn main() { print(1); }"));
    assert!(errs("fn f() -> &mut str { let mut a: str = \"x\"; return &mut a; }\nfn main() { print(1); }"));
}

#[test]
fn allows_returning_reference_to_parameter() {
    // Returning a ref to a PARAMETER is fine — the caller owns that storage.
    assert!(!errs("fn f(a: &str) -> &str { return a; }\nfn main() { let s: str = \"hi\"; print(*f(&s)); }"));
}

#[test]
fn borrow_ends_at_block_exit_so_later_move_ok() {
    // The borrow lives only for the inner block; moving after the block is legal.
    assert!(!errs("fn main() { let a: str = \"hi\"; { let r: &str = &a; print(*r); } let b: str = a; print(b); }"));
}

#[test]
fn move_in_block_persists_after_block() {
    // A move done inside a block still consumes the outer value.
    assert!(errs("fn main() { let a: str = \"hi\"; { let b: str = a; } print(a); }"));
}

// ---- field-level borrow splitting (`&s.a`) — Rust's per-field borrow, not per-variable ----

#[test]
fn allows_two_shared_borrows_of_different_fields() {
    // Shared borrows of sibling fields coexist (splitting).
    assert!(!errs("struct S { a: str, b: str }\nfn main() { let s: S = S { a: \"x\", b: \"y\" }; let ra: &str = &s.a; let rb: &str = &s.b; print(*ra); print(*rb); }"));
}

#[test]
fn allows_shared_and_mut_borrows_of_different_fields() {
    // &s.a (shared) and &mut s.b (mutable) target different fields -> legal splitting.
    assert!(!errs("struct S { a: str, b: str }\nfn main() { let mut s: S = S { a: \"x\", b: \"y\" }; let ra: &str = &s.a; let rb: &mut str = &mut s.b; print(*ra); print(*rb); }"));
}

#[test]
fn rejects_mut_then_shared_of_same_field() {
    assert!(errs("struct S { a: str, b: str }\nfn main() { let mut s: S = S { a: \"x\", b: \"y\" }; let ra: &mut str = &mut s.a; let rb: &str = &s.a; print(*rb); }"));
}

#[test]
fn rejects_reading_a_field_while_it_is_mutably_borrowed() {
    assert!(errs("struct S { a: str, b: str }\nfn main() { let mut s: S = S { a: \"x\", b: \"y\" }; let ra: &mut str = &mut s.a; print(s.a); }"));
}

#[test]
fn rejects_field_borrow_when_whole_struct_is_borrowed() {
    // A whole-struct borrow overlaps every field path -> a field mut borrow conflicts.
    assert!(errs("struct S { a: str, b: str }\nfn main() { let mut s: S = S { a: \"x\", b: \"y\" }; let r: &S = &s; let f: &mut str = &mut s.a; print(*f); }"));
}

#[test]
fn allows_two_mutable_borrows_of_different_fields() {
    // Two &mut on distinct fields coexist (Rust splits borrows per field).
    assert!(!errs("struct S { a: str, b: str }\nfn main() { let mut s: S = S { a: \"x\", b: \"y\" }; let ra: &mut str = &mut s.a; let rb: &mut str = &mut s.b; print(*ra); print(*rb); }"));
}

#[test]
fn allows_borrow_of_nested_field_path() {
    assert!(!errs("struct Inner { x: str }\nstruct S { inner: Inner, b: str }\nfn main() { let s: S = S { inner: Inner { x: \"q\" }, b: \"y\" }; let r: &str = &s.inner.x; print(*r); }"));
}

// ---- index-level borrow splitting (`&a[0]`) ----

#[test]
fn allows_two_shared_borrows_of_different_indices() {
    assert!(!errs("fn main() { let a: [i64] = [1, 2, 3]; let r0: &i64 = &a[0]; let r1: &i64 = &a[1]; print(*r0 + *r1); }"));
}

#[test]
fn allows_mut_borrow_of_one_index_then_read_another() {
    // &mut a[0] and reading a[1] target different elements -> legal split.
    assert!(!errs("fn main() { let mut a: [i64] = [1, 2, 3]; let r: &mut i64 = &mut a[0]; print(a[1]); }"));
}

#[test]
fn rejects_reading_an_index_while_it_is_mutably_borrowed() {
    assert!(errs("fn main() { let mut a: [i64] = [1, 2, 3]; let r: &mut i64 = &mut a[0]; print(a[0]); }"));
}

#[test]
fn index_borrow_runs_and_reads_the_right_element() {
    assert_eq!(lang0002::run("fn main() { let a: [i64] = [10, 20, 30]; let r: &i64 = &a[1]; print(*r); }").unwrap(), vec!["20"]);
}

// ---- nested field × index borrow combinations ----

#[test]
fn allows_mut_borrow_of_one_index_of_a_struct_array_field_then_read_another() {
    // &mut s.a[0] then reading s.a[1]: different elements of a struct's array field -> legal split.
    assert!(!errs("struct S { a: [i64] }\nfn main() { let mut s: S = S { a: [1, 2, 3] }; let r: &mut i64 = &mut s.a[0]; print(s.a[1]); }"));
}

#[test]
fn rejects_reading_the_same_index_of_a_struct_array_field_while_mutably_borrowed() {
    assert!(errs("struct S { a: [i64] }\nfn main() { let mut s: S = S { a: [1, 2, 3] }; let r: &mut i64 = &mut s.a[0]; print(s.a[0]); }"));
}

#[test]
fn allows_split_borrows_of_sibling_fields_in_a_nested_struct() {
    // &s.a.x (shared) and &mut s.a.y (mutable) target sibling fields of a nested struct -> legal.
    assert!(!errs("struct Inner { x: str, y: str }\nstruct S { a: Inner }\nfn main() { let mut s: S = S { a: Inner { x: \"q\", y: \"r\" } }; let rx: &str = &s.a.x; let ry: &mut str = &mut s.a.y; print(*rx); print(*ry); }"));
}

#[test]
fn nested_field_index_split_runs_and_reads_the_right_element() {
    // The accepted split must also produce correct runtime output (reads element 1 = 2).
    assert_eq!(lang0002::run("struct S { a: [i64] }\nfn main() { let mut s: S = S { a: [1, 2, 3] }; let r: &mut i64 = &mut s.a[0]; print(s.a[1]); }").unwrap(), vec!["2"]);
}
