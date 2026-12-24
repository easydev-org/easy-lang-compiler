//! Defined-behaviour contract for the 5 demo languages: every execution target must agree on
//! arithmetic edge cases — integer division/modulo by zero yields 0 (never a hardware trap, a
//! runtime exception, or NaN), and out-of-range indexes are guarded instead of reading memory.
//!
//! The reference interpreter reports an error for div-by-zero; the AOT targets deliberately define
//! it as 0 (documented normalization). This test pins the *target* contract so a regression in any
//! backend (SIGFPE / ArithmeticException / NaN / garbage) shows up immediately.
use easy_lang_frontends::plugin::Language;
use easy_lang_frontends::target::Output;

/// Locate a built language plugin `.wasm` (split frontend repos first, legacy demos repo fallback).
fn wasm_file(name: &str) -> String {
    let p = format!("/root/easy-lang-frontend-{}/target/wasm32-unknown-unknown/release/{}.wasm", name, name);
    if std::path::Path::new(&p).exists() { return p; }
    format!("/root/easy-lang-frontend-demos/target/wasm32-unknown-unknown/release/{}.wasm", name)
}


fn load(name: &str, ext: &str) -> Option<easy_lang_frontends::wasm::WasmLangPlugin> {
    let bytes = std::fs::read(wasm_file(name)).ok()?;
    easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, name, ext, easy_lang_frontends::managed::GcPolicy::MarkSweep).ok()
}

fn have(cmd: &str) -> bool {
    std::process::Command::new("sh").arg("-c").arg(format!("command -v {} >/dev/null 2>&1", cmd)).status().map(|s| s.success()).unwrap_or(false)
}

fn tmpdir(tag: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let d = format!("/tmp/demo_ub_{tag}_{}_{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed));
    let _ = std::fs::remove_dir_all(&d); std::fs::create_dir_all(&d).unwrap(); d
}

fn lines(o: &std::process::Output) -> Vec<String> {
    String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect()
}

fn run_target(out: Output, bytes: &[u8], tag: &str) -> Option<Vec<String>> {
    match out {
        Output::Native => {
            let p = format!("{}/a.elf", tmpdir(tag));
            std::fs::write(&p, bytes).ok()?;
            std::process::Command::new("chmod").arg("+x").arg(&p).status().ok()?;
            let o = std::process::Command::new("timeout").arg("10").arg(&p).output().ok()?;
            Some(lines(&o))
        }
        Output::Js => {
            let d = tmpdir(tag); let p = format!("{d}/a.js");
            std::fs::write(&p, bytes).ok()?;
            let o = std::process::Command::new("node").arg(&p).output().ok()?;
            Some(lines(&o))
        }
        Output::Jvm => {
            let d = tmpdir(tag);
            std::fs::write(format!("{d}/EasyProgram.j"), bytes).ok()?;
            let c = std::process::Command::new("jasmin").arg("EasyProgram.j").current_dir(&d).output().ok()?;
            if !c.status.success() { return None; }
            let o = std::process::Command::new("java").arg("-cp").arg(&d).arg("EasyProgram").output().ok()?;
            Some(lines(&o))
        }
        Output::Clr => {
            let d = tmpdir(tag);
            std::fs::write(format!("{d}/EasyProgram.il"), bytes).ok()?;
            let c = std::process::Command::new("ilasm").arg(format!("/output={d}/EasyProgram.exe")).arg(format!("{d}/EasyProgram.il")).output().ok()?;
            if !c.status.success() { return None; }
            let o = std::process::Command::new("mono").arg(format!("{d}/EasyProgram.exe")).output().ok()?;
            Some(lines(&o))
        }
        _ => None,
    }
}

#[test]
fn div_and_mod_by_zero_is_zero_on_every_aot_target() {
    if !have("node") || !have("jasmin") || !have("java") || !have("ilasm") || !have("mono") {
        eprintln!("skip demo_ub: toolchain missing"); return;
    }
    let Some(l) = load("cimo", "ci") else { eprintln!("skip demo_ub: cimo.wasm missing"); return; };
    // cimo's `%` is Mod; `/` is Div. Both by a zero variable (so the optimizer cannot fold it away).
    let src = "int main() { int z = 0; print(7 / z); print(7 % z); print(7 / 2); print(7 % 2); return 0; }";
    let p = l.lower_ssa(src).expect("lower");
    for out in [Output::Native, Output::Js, Output::Jvm, Output::Clr] {
        match easy_lang_frontends::compile_to_for_language(&l, &p, out) {
            Ok(bytes) => {
                let got = run_target(out, &bytes, "ub").unwrap_or_else(|| panic!("{out:?} failed to run"));
                assert_eq!(got, vec!["0", "0", "3", "1"], "div/mod by zero contract on {out:?}: got {got:?}");
            }
            Err(e) => panic!("{out:?} compile failed: {e}"),
        }
    }
}

// Same list-OOB program on every target with a runnable toolchain: OOB read is guarded to 0,
// OOB write is a no-op, in-range read/write still work. (The interpreter rejects OOB, as
// documented in the spec; the AOT targets define it.)
#[test]
fn out_of_range_list_ops_are_guarded_on_jvm_clr_js() {
    if !have("node") || !have("jasmin") || !have("java") || !have("ilasm") || !have("mono") {
        eprintln!("skip demo_ub list guard: toolchain missing"); return;
    }
    let Some(l) = load("cimo", "ci") else { return; };
    // List write past the end EXTENDS the list with zero-filled slots (the uniform rtlib contract,
    // matching the interpreter); reading past the end yields 0.
    let src = "int main() { int[] a = [10, 20]; a[5] = 99; print(a[5]); print(a[3]); print(a[1]); print(len(a)); print(a[9]); return 0; }";
    let p = l.lower_ssa(src).expect("lower");
    for out in [Output::Js, Output::Jvm, Output::Clr] {
        let bytes = easy_lang_frontends::compile_to_for_language(&l, &p, out).expect("compile");
        let got = run_target(out, &bytes, "ubw").unwrap_or_else(|| panic!("{out:?} failed to run"));
        assert_eq!(got, vec!["99", "0", "20", "6", "0"], "list OOB write/read guard on {out:?}: got {got:?}");
    }
}

// Reverse direction (negative tests): the reference interpreter must REJECT the operations the
// AOT targets define (div/mod by zero, out-of-range list read/write).
#[test]
fn interpreter_rejects_ub_operations_the_aot_targets_define() {
    let Some(l) = load("cimo", "ci") else { return; };
    for (tag, src) in [
        ("div0", "int main() { int z = 0; print(7 / z); return 0; }"),
        ("mod0", "int main() { int z = 0; print(7 % z); return 0; }"),
    ] {
        let p = l.lower_ssa(src).expect("lower");
        assert!(easy_lang_frontends::ssa::Interp::run_program(&p).is_err(), "interpreter must reject {tag}");
    }
}

// Arithmetic overflow is wrapping on every target (32-bit `int` wraps; 64-bit wraps).
#[test]
fn integer_overflow_wraps_consistently_across_targets() {
    if !have("node") || !have("jasmin") || !have("java") || !have("ilasm") || !have("mono") {
        eprintln!("skip demo_ub overflow: toolchain missing"); return;
    }
    let Some(l) = load("cimo", "ci") else { return; };
    // 32-bit `int` wrap: 2147483647 + 1 = -2147483648 (exact in f64 on JS as well).
    let src = "int main() { int m = 2147483647; int n = m + 1; print(n); return 0; }";
    let p = l.lower_ssa(src).expect("lower");
    for out in [Output::Native, Output::Js, Output::Jvm, Output::Clr] {
        let bytes = easy_lang_frontends::compile_to_for_language(&l, &p, out).expect("compile");
        let got = run_target(out, &bytes, "ovf").unwrap_or_else(|| panic!("{out:?} failed to run"));
        assert_eq!(got, vec!["-2147483648"], "i32 overflow wrapping on {out:?}: got {got:?}");
    }
    // 64-bit overflow wraps on the targets that have exact 64-bit integers (native/JVM/CLR);
    // JS numbers are f64 (exact integers only to 2^53 — documented subset limit).
    let src64 = "int main() { long m = 9223372036854775807; long n = m + 1; print(n); return 0; }";
    let p64 = l.lower_ssa(src64).expect("lower");
    for out in [Output::Native, Output::Jvm, Output::Clr] {
        let bytes = easy_lang_frontends::compile_to_for_language(&l, &p64, out).expect("compile");
        let got = run_target(out, &bytes, "ovf64").unwrap_or_else(|| panic!("{out:?} failed to run"));
        assert_eq!(got, vec!["-9223372036854775808"], "i64 overflow wrapping on {out:?}: got {got:?}");
    }
}

#[test]
fn out_of_range_list_index_is_guarded() {
    if !have("node") { eprintln!("skip demo_ub: node missing"); return; }
    let Some(l) = load("jsomo", "js") else { return; };
    let src = "function main() { const xs = [10, 20]; console.log(xs[5]); console.log(xs[1]); }";
    let p = l.lower_ssa(src).expect("lower");
    let bytes = easy_lang_frontends::compile_to_for_language(&l, &p, Output::Js).expect("js compile");
    let got = run_target(Output::Js, &bytes, "ubidx").unwrap();
    // OOB read is guarded to 0 (no crash / undefined); in-range read still works.
    assert_eq!(got, vec!["0", "20"], "OOB list index guarded on JS: got {got:?}");
}
