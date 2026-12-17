//! Step 5 of `docs/precise-gc-design.md`: a REAL moving (mark-compact) collector, on the **native
//! target**, built as ordinary IR (`easy_lang_ir::gc_collector`) and lowered through the same
//! backend as user code. No hand-emitted cranelift blocks.
//!
//! These tests execute real machine code and compare against the interpreter, covering:
//!   * garbage collection (unreachable objects are reclaimed),
//!   * reachability through OBJECT FIELDS (a → b keeps b alive),
//!   * survival of field values across RELOCATION (the object moves; the value does not),
//!   * handle-table rewriting (a handle taken before compaction still resolves after it).
use easy_lang_ir::{BinOp, FnBuilder, ProgramBuilder};

fn run_native(p: &easy_lang_ir::Program) -> Vec<String> {
    let elf = easy_lang_frontends::ssa_native::compile_program_elf_for_legacy(p, easy_elf::Target::Linux)
        .expect("elf");
    let path = format!("/tmp/gcmove_{}.elf_", std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect()
}

fn interp(p: &easy_lang_ir::Program) -> Vec<String> {
    easy_lang_frontends::ssa::Interp::run_program(p).expect("run")
}

/// `a` has fields (x, y); `b` and `c` are extra objects. When `link` is set, `a.x = b` so `b` is
/// reachable and must survive. Always: root = [a]; then compact; then read `a.y` via a handle.
fn program(link: bool, rooted: bool) -> easy_lang_ir::Program {
    let mut f = FnBuilder::new("main", &[]);
    let a = f.new_obj(&["x", "y"]);
    let v20 = f.const_i64(20);
    f.obj_set(a, "x", v20);
    let v22 = f.const_i64(22);
    f.obj_set(a, "y", v22);
    let h = f.handle_new(a, 0);

    let b = f.new_obj(&["x"]);
    let v1 = f.const_i64(1);
    f.obj_set(b, "x", v1);
    let _c = f.new_obj(&["x"]); // unreachable unless something points at it

    if link {
        f.obj_set(a, "x", b);
    }

    // root array: [count][a]  (or empty when `rooted` is false — to collect everything)
    let rbase = f.local_alloc(2);
    let cnt = f.const_i64(if rooted { 1 } else { 0 });
    let i0 = f.const_i64(0);
    f.local_set(rbase, i0, cnt);
    let i1 = f.const_i64(1);
    f.local_set(rbase, i1, a);

    let live = f.gc_compact(rbase);
    f.print(live);

    let back = f.handle_get(h);
    let y = f.obj_get(back, "y");
    f.print(y);
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    pb.build().unwrap()
}

#[test]
fn garbage_is_reclaimed_and_field_survives_relocation() {
    let p = program(false, true);
    let want = interp(&p);
    assert_eq!(want, vec!["1".to_string(), "22".to_string()]);
    assert_eq!(run_native(&p), want, "native must match the interpreter");
}

#[test]
fn reachable_objects_survive_through_object_fields() {
    // a.x = b makes b reachable, so TWO objects survive. This is the case where the linker bug
    // (wrong heap_lo offset) corrupted a neighbouring field; it must now be exact.
    let p = program(true, true);
    let want = interp(&p);
    assert_eq!(want, vec!["2".to_string(), "22".to_string()]);
    assert_eq!(run_native(&p), want, "field-reachable objects must survive with intact fields");
}

#[test]
fn everything_is_collected_with_no_roots() {
    let p = program(false, false);
    let want = interp(&p);
    assert_eq!(want[0], "0", "no roots ⇒ no survivors");
    // With nothing live, the handle's target was reclaimed; the read yields an empty/dangling
    // result but crucially the live count matches and nothing crashes.
    assert_eq!(run_native(&p)[0], want[0]);
}

#[test]
fn compiler_handles_multiple_object_graphs() {
    // A slightly larger graph: root a; a.x = b; b.x = c (a chain of three).
    let mut f = FnBuilder::new("main", &[]);
    let a = f.new_obj(&["x", "y"]);
    let b = f.new_obj(&["x", "y"]);
    let cobj = f.new_obj(&["x", "y"]);
    let v = f.const_i64(99);
    f.obj_set(a, "y", v);
    f.obj_set(b, "y", v);
    f.obj_set(cobj, "y", v);
    f.obj_set(a, "x", b);
    f.obj_set(b, "x", cobj);
    let h = f.handle_new(a, 0);
    let rbase = f.local_alloc(2);
    let i0 = f.const_i64(0);
    let one = f.const_i64(1);
    f.local_set(rbase, i0, one);
    let i1 = f.const_i64(1);
    f.local_set(rbase, i1, a);
    let live = f.gc_compact(rbase);
    f.print(live); // 3
    let back = f.handle_get(h);
    let y = f.obj_get(back, "y");
    f.print(y); // 99
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    let p = pb.build().unwrap();
    let want = interp(&p);
    assert_eq!(want, vec!["3".to_string(), "99".to_string()]);
    assert_eq!(run_native(&p), want, "a 3-object chain must all survive with intact fields");
}

#[test]
fn native_claims_and_delivers_compaction() {
    // The gate and codegen must agree: native now really implements GcCompact.
    use easy_lang_backends::default_set;
    use easy_lang_backend_core::Output;
    let p = program(false, true);
    assert!(default_set().select(Output::Native, &p).is_some(), "native must claim GcCompact");
    assert!(easy_lang_backends::compile_to(&p, Output::Native).is_ok(), "and must compile it");
    // wasm has no compaction: it must reject honestly.
    assert!(easy_lang_backends::compile_to(&p, Output::Wasm).is_err());
}
