//! End-to-end matrix for 5 demo languages covering every execution target, with the new
//! architecture: language target declaration (`Language::supported_outputs`) + open foreign
//! symbols (`Callee::Foreign`) + per-backend symbol resolution.
//!
//! The 5 languages cover different platforms:
//!   * jamo   (Java-like)   -> JVM only
//!   * chamo  (C#-like)     -> CLR only (and uses the portable `std/list/sum` builtin; CLR overrides
//!                              it with a real `System.Linq.Enumerable.Sum` call)
//!   * eramo  (Erlang-like) -> BEAM (and the portable targets)
//!   * jsomo  (JS-like)     -> JS (and the portable targets)
//!   * cimo   (C++-like)    -> native (and the portable targets)
//!
//! Every (language, supported target) pair is compiled, assembled and executed with the real
//! toolchain (jasmin+java / ilasm+mono / erlc+erl / node / ELF), and its output is compared with the
//! reference interpreter.
use easy_lang_frontends::plugin::Language;
use easy_lang_frontends::target::Output;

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

fn count_tmp(tag: &str, ext: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    format!("/tmp/demo_e2e_{tag}_{}_{}.{ext}", std::process::id(), N.fetch_add(1, Ordering::Relaxed))
}

fn run_lines(cmd: &str, args: &[&str]) -> Option<Vec<String>> {
    let o = std::process::Command::new(cmd).args(args).output().ok()?;
    if !o.status.success() { return None; }
    let mut v: Vec<String> = String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
    if cmd == "erl" {
        // strip Erlang banner lines ("Erlang/OTP ...", "Eshell V...")
        v.retain(|l| !l.starts_with("Erlang/") && !l.starts_with("Eshell") && !l.starts_with("1>"));
    }
    Some(v)
}

fn run_target(out: Output, bytes: &[u8], tag: &str) -> Option<Vec<String>> {
    match out {
        Output::Native => {
            let p = count_tmp(tag, "elf");
            std::fs::write(&p, bytes).ok()?;
            std::process::Command::new("chmod").arg("+x").arg(&p).status().ok()?;
            let o = std::process::Command::new("timeout").arg("10").arg(&p).output().ok()?;
            let _ = std::fs::remove_file(&p);
            Some(String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
        }
        Output::Wasm => {
            if !have("node") { return None; }
            let p = count_tmp(tag, "wasm");
            std::fs::write(&p, bytes).ok()?;
            let js = r#"
const fs=require('fs');const b=fs.readFileSync(process.argv[2]);let out=[];let inst;
const mod=new WebAssembly.Module(b);
inst=new WebAssembly.Instance(mod,{env:{print:(x)=>out.push(x.toString())}});
inst.exports.main(); console.log(out.join('\n'));"#;
            let jsp = count_tmp(tag, "wasm.js");
            std::fs::write(&jsp, js).ok()?;
            let r = run_lines("node", &[&jsp, &p]);
            let _ = std::fs::remove_file(&p); let _ = std::fs::remove_file(&jsp);
            r
        }
        Output::Js => {
            if !have("node") { return None; }
            let p = count_tmp(tag, "js");
            std::fs::write(&p, bytes).ok()?;
            let o = std::process::Command::new("node").arg(&p).output().ok()?;
            let _ = std::fs::remove_file(&p);
            Some(String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
        }
        Output::Jvm => {
            if !have("jasmin") || !have("java") { return None; }
            let dir = format!("/tmp/demo_e2e_jvm_{tag}_{}", std::process::id());
            let _ = std::fs::create_dir_all(&dir);
            let jf = format!("{dir}/EasyProgram.j");
            std::fs::write(&jf, bytes).ok()?;
            let c = std::process::Command::new("jasmin").arg("EasyProgram.j").current_dir(&dir).output().ok()?;
            if !c.status.success() { eprintln!("jasmin failed: {}", String::from_utf8_lossy(&c.stderr)); return None; }
            let r = run_lines("java", &["-cp", &dir, "EasyProgram"]);
            let _ = std::fs::remove_dir_all(&dir);
            r
        }
        Output::Clr => {
            if !have("ilasm") || !have("mono") { return None; }
            let dir = format!("/tmp/demo_e2e_clr_{tag}_{}", std::process::id());
            let _ = std::fs::create_dir_all(&dir);
            let il = format!("{dir}/EasyProgram.il");
            std::fs::write(&il, bytes).ok()?;
            let c = std::process::Command::new("ilasm").arg(format!("/output={dir}/EasyProgram.exe")).arg(&il).output().ok()?;
            if !c.status.success() { eprintln!("ilasm failed: {}", String::from_utf8_lossy(&c.stdout)); return None; }
            let r = run_lines("mono", &[&format!("{dir}/EasyProgram.exe")]);
            let _ = std::fs::remove_dir_all(&dir);
            r
        }
        Output::Beam => {
            if !have("erl") { return None; }
            let dir = format!("/tmp/demo_e2e_beam_{tag}_{}", std::process::id());
            let _ = std::fs::create_dir_all(&dir);
            let ff = format!("{dir}/forms.txt");
            std::fs::write(&ff, bytes).ok()?;
            let script = format!(
                "{{ok,T}}=file:read_file(\"{ff}\"),{{ok,Ts,_}}=erl_scan:string(binary_to_list(T)),\
                 {{ok,F}}=erl_parse:parse_term(Ts),case compile:forms(F,[binary,return_errors]) of \
                 {{ok,easyprog,B}}->{{module,easyprog}}=code:load_binary(easyprog,\"x\",B),easyprog:main(),halt();\
                 E->io:format(\"err ~p~n\",[E]),halt(1) end."
            );
            let o = std::process::Command::new("erl").args(["-noshell", "-eval", &script]).output().ok()?;
            let _ = std::fs::remove_dir_all(&dir);
            if !o.status.success() { eprintln!("erl beam failed: {}", String::from_utf8_lossy(&o.stdout)); return None; }
            Some(String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
        }
    }
}

struct Case { lang: &'static str, ext: &'static str, src: &'static str, want: &'static str, targets: &'static [Output] }

fn interp(l: &easy_lang_frontends::wasm::WasmLangPlugin, src: &str) -> Vec<String> {
    let p = l.lower_ssa(src).expect("lower");
    easy_lang_frontends::ssa::Interp::run_program(&p).expect("interp")
}

#[test]
fn five_demo_languages_e2e_all_supported_targets() {
    let cases = [
        Case {
            lang: "jamo", ext: "java", want: "42", targets: &[Output::Jvm],
            src: "class P { static int add(int a, int b) { return a + b; } static void main() { System.out.println(add(20, 22)); } }",
        },
        Case {
            lang: "chamo", ext: "cs", want: "10", targets: &[Output::Clr],
            src: "using System.Linq;\nclass P { static void main() { int[] xs = [1,2,3,4]; System.Console.WriteLine(xs.Sum()); } }",
        },
        Case {
            lang: "eramo", ext: "erl", want: "42", targets: &[Output::Beam, Output::Jvm, Output::Clr, Output::Native, Output::Wasm, Output::Js],
            src: "-module(d).\nadd(A, B) -> A + B.\nmain() -> io:format(\"~p\", [add(20, 22)]).",
        },
        Case {
            lang: "jsomo", ext: "js", want: "42", targets: &[Output::Js, Output::Jvm, Output::Clr, Output::Native, Output::Wasm, Output::Beam],
            src: "function add(a, b) { return a + b }\nfunction main() { console.log(add(20, 22)) }",
        },
        Case {
            lang: "cimo", ext: "ci", want: "42", targets: &[Output::Native, Output::Jvm, Output::Clr, Output::Wasm, Output::Js, Output::Beam],
            src: "int add(int a, int b) { return a + b; }\nint main() { print(add(20, 22)); return 0; }",
        },
    ];
    let mut checked = 0;
    for c in &cases {
        let Some(l) = load(c.lang, c.ext) else { eprintln!("skip {}: wasm not built", c.lang); continue; };
        // language target gate: only declared targets allowed
        let p = l.lower_ssa(c.src).expect("lower");
        let want = interp(&l, c.src);
        assert_eq!(want.join(","), c.want, "{} interpreter", c.lang);
        for &out in c.targets {
            assert!(l.supported_outputs().contains(&match out {
                Output::Native => easy_lang_frontends::plugin::Target::Native,
                Output::Wasm => easy_lang_frontends::plugin::Target::Wasm,
                Output::Js => easy_lang_frontends::plugin::Target::Js,
                Output::Jvm => easy_lang_frontends::plugin::Target::Jvm,
                Output::Clr => easy_lang_frontends::plugin::Target::Clr,
                Output::Beam => easy_lang_frontends::plugin::Target::Beam,
            }), "{} must declare {out:?}", c.lang);
            let bytes = match easy_lang_frontends::compile_to_for_language(&l, &p, out) {
                Ok(b) => b,
                Err(e) => panic!("{} -> {:?} compile failed: {}", c.lang, out, e),
            };
            assert!(!bytes.is_empty(), "{} -> {:?} empty output", c.lang, out);
            let got = run_target(out, &bytes, c.lang);
            match got {
                Some(lines) => {
                    let joined = lines.join(",");
                    assert_eq!(joined, c.want, "{} -> {:?} output (got {:?})", c.lang, out, lines);
                    checked += 1;
                }
                None => eprintln!("skip run {} -> {:?}: toolchain unavailable/failed to assemble", c.lang, out),
            }
        }
        // every non-declared target must be rejected by the language gate
        for out in [Output::Native, Output::Wasm, Output::Js, Output::Jvm, Output::Clr, Output::Beam] {
            if !c.targets.contains(&out) {
                let e = easy_lang_frontends::compile_to_for_language(&l, &p, out).expect_err("unsupported target must be rejected");
                assert!(e.contains("does not support target"), "{} -> {:?}: {e}", c.lang, out);
            }
        }
    }
    assert!(checked >= 20, "expected at least 20 executed (language,target) pairs, got {checked}");
}
