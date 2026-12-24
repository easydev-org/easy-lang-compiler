//! Demo languages declare which output targets they support, and may use target-specific
//! capabilities. Mechanism under test:
//!   * `Language::supported_outputs()` / plugin `easy_targets()` bitmask (`Target::*`),
//!   * `compile_to_for_language`: language target gate, then backend feature gate,
//!   * Open foreign symbols (`Callee::Foreign(String)`): `std/list/sum` is portable and the CLR
//!     backend overrides it with LINQ; unknown `ext/<target>/…` symbols are rejected by targets
//!     that do not implement them. HIR/MIR never mention LINQ.
//!
//! jamo is Java-like -> JVM only; chamo is C#-like -> CLR only (and uses LINQ `xs.Sum()`).
use easy_lang_frontends::plugin::{Language, Target};
use easy_lang_frontends::target::Output;
use easy_lang_backend_core::Feature;

/// Locate a built language plugin `.wasm` (split frontend repos first, legacy demos repo fallback).
fn wasm_file(name: &str) -> String {
    let p = format!("/root/easy-lang-frontend-{}/target/wasm32-unknown-unknown/release/{}.wasm", name, name);
    if std::path::Path::new(&p).exists() { return p; }
    format!("/root/easy-lang-frontend-demos/target/wasm32-unknown-unknown/release/{}.wasm", name)
}


fn load(name: &str, ext: &str) -> Option<easy_lang_frontends::wasm::WasmLangPlugin> {
    let p = wasm_file(name);
    let bytes = std::fs::read(p).ok()?;
    easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, name, ext, easy_lang_frontends::managed::GcPolicy::MarkSweep).ok()
}

fn have(cmd: &str) -> bool {
    std::process::Command::new(cmd).arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
        || std::process::Command::new(cmd).arg("-version").output().map(|o| o.status.success()).unwrap_or(false)
}

#[test]
fn jamo_is_jvm_only_chamo_is_clr_only() {
    let Some(jamo) = load("jamo", "java") else { eprintln!("skip: jamo.wasm not built"); return; };
    assert_eq!(jamo.supported_outputs(), vec![Target::Jvm], "jamo declares JVM only");
    let Some(chamo) = load("chamo", "cs") else { eprintln!("skip: chamo.wasm not built"); return; };
    assert_eq!(chamo.supported_outputs(), vec![Target::Clr], "chamo declares CLR only");
}

#[test]
fn language_target_gate_rejects_unsupported_outputs() {
    let Some(jamo) = load("jamo", "java") else { eprintln!("skip: jamo.wasm not built"); return; };
    let p = jamo.lower_ssa("class P { static void main() { System.out.println(42); } }").unwrap();
    for out in [Output::Native, Output::Wasm, Output::Js, Output::Clr, Output::Beam] {
        let e = easy_lang_frontends::compile_to_for_language(&jamo, &p, out).expect_err("jamo must reject non-JVM target");
        assert!(e.contains("does not support target"), "unexpected error: {e}");
    }
    let Some(chamo) = load("chamo", "cs") else { eprintln!("skip: chamo.wasm not built"); return; };
    let p = chamo.lower_ssa("class P { static void main() { System.Console.WriteLine(42); } }").unwrap();
    for out in [Output::Native, Output::Wasm, Output::Js, Output::Jvm, Output::Beam] {
        let e = easy_lang_frontends::compile_to_for_language(&chamo, &p, out).expect_err("chamo must reject non-CLR target");
        assert!(e.contains("does not support target"), "unexpected error: {e}");
    }
}

#[test]
fn std_list_sum_is_portable_and_clr_overrides_with_linq() {
    // HIR `B::Sum` lowers to the open foreign symbol `std/list/sum` (never a backend enum).
    use easy_lang_ir::*;
    let mut f = FnBuilder::new("main", &[]);
    let a = f.const_i64(1); let b = f.const_i64(2); let c = f.const_i64(3);
    let l = f.coll_op(CollOp::NewList, &[a, b, c]);
    let s = f.builtin(B::Sum, &[l], Ty::I64);
    f.print(s);
    let z = f.const_i64(0); f.ret(z);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish());
    let p = pb.build().unwrap();

    // HIR/MIR: the sum is a portable `std/list/sum` foreign symbol, no LINQ/feature in the IR.
    let m = easy_lang_mir::lower_program_unlinked(&p).expect("lower");
    easy_lang_mir::verify_program(&m).expect("verify");
    let mut saw_std_sum = false;
    for f in &m.funcs { for b in &f.blocks { for i in &b.insts {
        if let easy_lang_mir::ir::MInst::Call { callee: easy_lang_mir::ir::Callee::Foreign(n), .. } = i {
            if n == "std/list/sum" { saw_std_sum = true; }
            assert!(!n.contains("linq"), "LINQ must not appear in the IR: {n}");
        }
    }}}
    assert!(saw_std_sum, "B::Sum must lower to the portable foreign symbol std/list/sum");
    let rtlist = format!("{:?}", easy_lang_mir::ir::Callee::Foreign("std/list/sum".into()));
    assert!(rtlist.contains("std/list/sum"));

    // Core feature classification: Sum is an ordinary list builtin (no target-specific feature).
    let feats = easy_lang_backend_core::program_features(&p);
    assert!(feats.contains(&easy_lang_backend_core::Feature::Lists));
    assert_eq!(feats.iter().map(|f| f.name()).filter(|n| n.contains("linq")).count(), 0);

    // Portable semantics: every backend can accept or reject by its own runtime capability, not
    // because of a "LINQ-only" gate. CLR emits a real LINQ call; it is an implementation choice.
    assert!(easy_lang_backends::compile_to(&p, Output::Clr).is_ok(), "CLR compiles std/list/sum");
    let il = String::from_utf8(easy_lang_backends::compile_to(&p, Output::Clr).unwrap()).unwrap();
    assert!(il.contains("System.Linq.Enumerable::Sum"), "CLR implements std/list/sum via LINQ");
}

#[test]
fn target_specific_ext_symbol_is_rejected_by_other_targets() {
    // A target-specific `ext/<target>/...` call is just a name in the IR; targets that do not
    // implement it reject the program by symbol resolution — HIR/MIR are unchanged.
    use easy_lang_ir::*;
    let mut f = FnBuilder::new("main", &[]);
    let x = f.const_i64(3);
    let r = f.call_extern("ext/clr/linq/identity", &[x], Ty::I64);
    f.print(r);
    let z = f.const_i64(0); f.ret(z);
    let mut pb = ProgramBuilder::new(); pb.add(f.finish());
    let p = pb.build().unwrap();
    for out in [Output::Native, Output::Wasm, Output::Js, Output::Jvm, Output::Beam] {
        let e = easy_lang_backends::compile_to(&p, out).expect_err("unimplemented ext symbol must be rejected");
        assert!(e.contains("ext/clr/linq/identity") || e.contains("not supported"), "unexpected error for {out:?}: {e}");
    }
}

#[test]
fn chamo_linq_sum_runs_on_clr() {
    if !have("ilasm") || !have("mono") { eprintln!("skip: ilasm/mono missing"); return; }
    let Some(chamo) = load("chamo", "cs") else { eprintln!("skip: chamo.wasm not built"); return; };
    let src = "using System.Linq;\nclass Prog { static void main() { int[] xs = [1,2,3,4]; System.Console.WriteLine(xs.Sum()); } }";
    let p = chamo.lower_ssa(src).expect("lower");
    assert_eq!(easy_lang_frontends::ssa::Interp::run_program(&p).unwrap(), vec!["10".to_string()], "interpreter");
    let il = easy_lang_frontends::compile_to_for_language(&chamo, &p, Output::Clr).expect("clr");
    let d = "/tmp/demo_clr_linq";
    std::fs::create_dir_all(d).unwrap();
    std::fs::write(format!("{d}/EasyProgram.il"), &il).unwrap();
    let o = std::process::Command::new("ilasm").arg(format!("/output={d}/EasyProgram.exe")).arg(format!("{d}/EasyProgram.il")).output().unwrap();
    assert!(o.status.success(), "ilasm: {}\n{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    let o = std::process::Command::new("mono").arg(format!("{d}/EasyProgram.exe")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "10", "CLR LINQ Sum via System.Linq.Enumerable");
    assert!(String::from_utf8_lossy(&il).contains("System.Linq.Enumerable::Sum"), "must emit a real LINQ call, not a hand loop");
}
