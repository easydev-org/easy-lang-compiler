// Native AOT support for builtins that the interpreter implemented but the native backend silently
// returned 0 for — a real divergence (wrong output), the same defect class as the string-list bug.
//
// Fixed by IMPLEMENTING the feasible ones on native:
//   - `Pow` (`2 ** 10`)          — loop multiply
//   - `FloorDiv` (`-7 // 2`)     — Python floor division, sign-correct (-4)
//   - `Abs`  (`abs(-5)`)
//   - `Min` / `Max` (2-arg)      — integer compare
// and by REJECTING the rest at COMPILE time with a clear error instead of silently emitting 0. This
// guard protects probe languages (Opal) and any future feature whose native lowering is missing
// (e.g. `TypeOf`, `Format`, `DictUpdate`, `SetUnion`) from producing wrong output.
//
// The five CORE frontends (Faleth/Kael/Ruven/Sylth/Gorn) only emit builtins the native backend
// handles, so the rejection never affects them (full core suite stays green).
use easy_lang_frontends::{opal, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn interp(src: &str) -> Vec<String> {
    let p = opal::to_ssa(src).expect("opal->ssa");
    ssa::Interp::run_program(&p).expect("interp")
}

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = opal::to_ssa(src).expect("opal->ssa");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/opal_builtin_{}_{}_{}.elf_", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(out.status.code(), Some(0), "native must exit cleanly");
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

fn both(src: &str, tag: &str, expected: &[&str], nat: &str) {
    assert_eq!(interp(src), expected.to_vec(), "interp mismatch {tag}");
    assert_eq!(native(src, tag), nat, "native mismatch {tag}");
}

#[test]
fn pow_native() {
    both("print(2 ** 10)", "pow", &["1024"], "1024");
    both("print(5 ** 0)", "pow0", &["1"], "1");
    both("print(3 ** 4)", "pow34", &["81"], "81");
}

#[test]
fn floordiv_native() {
    both("print(7 // 2)", "f1", &["3"], "3");
    both("print(-7 // 2)", "f2", &["-4"], "-4"); // Python: rounds toward -inf
    both("print(8 // 2)", "f3", &["4"], "4");
    both("print(-8 // 2)", "f4", &["-4"], "-4");
}

#[test]
fn abs_native() {
    both("print(abs(-5))", "a1", &["5"], "5");
    both("print(abs(5))", "a2", &["5"], "5");
    both("print(abs(0 - 42))", "a3", &["42"], "42");
}

#[test]
fn min_max_native() {
    both("print(min(3, 7))", "m1", &["3"], "3");
    both("print(max(3, 7))", "m2", &["7"], "7");
    both("print(min(-5, 5) + max(-5, 5))", "m3", &["0"], "0");
}

#[test]
fn composed_arithmetic_native() {
    both("print((2 ** 3) + abs(-2))", "c1", &["10"], "10");
    both("print((10 // 3) * (2 ** 2))", "c2", &["12"], "12");
}

#[test]
fn unimplemented_builtins_reject_not_silent_zero() {
    // `type()` / `.format()` have no native lowering: the backend must FAIL the compile with a
    // clear error, never silently produce a wrong 0.
    for (tag, src) in [
        ("typeof", "print(type(5))"),
        ("format", "print(\"{}\".format(1))"),
    ] {
        let p = opal::to_ssa(src).expect("lower");
        match ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux) {
            Ok(_) => panic!("{tag}: native must reject an unimplemented builtin, not compile it"),
            Err(e) => assert!(
                e.contains("not implemented") && e.contains("AOT"),
                "{tag}: expected a clear 'not implemented on AOT' error, got: {e}"),
        }
    }
}
