//! jamo (Java-like) and chamo (C#-like) demo frontends lower to the shared IR and run on the
//! managed targets (JVM / CLR) — not just native. This locks in two real fixes:
//!
//!   * `static main` is the program ENTRY (emitted as `main`, moved to funcs[0]), not a mangled
//!     `Class__main` member with a bogus `this` — the earlier bug that made every managed backend
//!     treat the wrong function as entry and fail verification.
//!   * the emitted IR is correct arithmetic (int = 32-bit, matching Java/C#), verified by execution.
use easy_frontend_core::{brace, MemoryModel};
use easy_frontend_core::brace::Syntax;
use easy_lang_backend_core::Output;

const JAMO: Syntax = Syntax {
    decl_keywords: &["int","long","double","float","boolean","String","var","final"],
    func_keyword: "", class_keyword: "class", semicolon_optional: true,
    print_builtin: "System.out.println", types: easy_frontend_core::TypeStrategy::StaticGeneric,
    generics: easy_frontend_core::GenericsStrategy::Erasure, memory: MemoryModel::Tracing, implicit_return: false, host_jvm: true, host_clr: false, host_js: false, kotlin: false, dart: false,
};
const CHAMO: Syntax = Syntax {
    decl_keywords: &["var","int","long","double","float","bool","string","let","const"],
    func_keyword: "", class_keyword: "class", semicolon_optional: false,
    print_builtin: "System.Console.WriteLine", types: easy_frontend_core::TypeStrategy::StaticGeneric,
    generics: easy_frontend_core::GenericsStrategy::Mono, memory: MemoryModel::Tracing, implicit_return: false, host_jvm: false, host_clr: true, host_js: false, kotlin: false, dart: false,
};

fn lower(src: &str, syn: &Syntax) -> easy_lang_ir::Program {
    let ast = brace::parse(src, syn).expect("parse");
    let p = easy_frontend_core::emit_program(&ast).expect("emit");
    // The entry must be `main` at funcs[0] after static-main handling + ProgramBuilder reorder.
    assert_eq!(p.funcs[0].name, "main", "static main must become the entry at funcs[0]");
    p
}

fn have(cmd: &str) -> bool {
    std::process::Command::new(cmd).arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
        || std::process::Command::new(cmd).arg("-version").output().map(|o| o.status.success()).unwrap_or(false)
}

const SRC: &str = "class Prog { static int add(int a, int b) { return a + b; } \
static void main() { System.out.println(add(20, 22)); } }";
const CSRC: &str = "class Prog { static int add(int a, int b) { return a + b; } \
static void main() { System.Console.WriteLine(add(20, 22)); } }";

#[test]
fn jamo_tight_loop_is_32bit_and_correct() {
    // int arithmetic is 32-bit: 200M iterations overflow exactly like native Java/C# `int`.
    let src = "class L { static int loop(int n) { int s = 0; int i = 0; \
while (i < n) { s = s + (i * 3 - (i / 7) + (i * i) % 1000); i = i + 1; } return s; } \
static void main() { System.out.println(loop(2000000)); } }";
    let p = lower(src, &JAMO);
    // Execute on native (fast, no VM startup) and assert the 32-bit result.
    let elf = easy_lang_backends::ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = "/tmp/jamo_chamo_loop.elf";
    std::fs::write(path, &elf).unwrap();
    let _ = std::process::Command::new("chmod").arg("+x").arg(path).status();
    let o = std::process::Command::new("timeout").arg("20").arg(path).output().expect("run");
    let got = String::from_utf8_lossy(&o.stdout).trim().to_string();
    // The IR truncates to i32 after EVERY arithmetic step (int = 32-bit), and `s` is i32, so each
    // partial result wraps to 32 bits. Mirror that exactly to compute the expected value.
    let to32 = |x: i64| (x as i32) as i64;
    let mut exp: i64 = 0;
    for i in 0..2_000_000i64 {
        let m1 = to32(to32(i * 3) - to32(i / 7));
        let sq = to32(i * i);
        let md = to32(sq % 1000);
        let v = to32(m1 + md);
        exp = to32(exp + v);
    }
    assert_eq!(got, exp.to_string(), "jamo 32-bit loop result");
}

#[test]
fn jamo_runs_on_jvm() {
    if !have("jasmin") || !have("java") { eprintln!("skip: jasmin/java missing"); return; }
    let p = lower(SRC, &JAMO);
    let j = easy_lang_backends::compile_to(&p, Output::Jvm).expect("jvm");
    let d = "/tmp/jamo_chamo_jvm"; std::fs::create_dir_all(d).unwrap();
    std::fs::write(format!("{d}/EasyProgram.j"), &j).unwrap();
    let _ = std::process::Command::new("jasmin").arg("EasyProgram.j").current_dir(d).output();
    let o = std::process::Command::new("java").args(["-cp", d, "EasyProgram"]).output().expect("java");
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "42");
}

#[test]
fn chamo_runs_on_clr() {
    if !have("ilasm") || !have("mono") { eprintln!("skip: ilasm/mono missing"); return; }
    let p = lower(CSRC, &CHAMO);
    let il = easy_lang_backends::compile_to(&p, Output::Clr).expect("clr");
    let d = "/tmp/jamo_chamo_clr"; std::fs::create_dir_all(d).unwrap();
    std::fs::write(format!("{d}/EasyProgram.il"), &il).unwrap();
    let _ = std::process::Command::new("ilasm")
        .arg(format!("/output={d}/EasyProgram.exe")).arg(format!("{d}/EasyProgram.il")).output();
    let o = std::process::Command::new("mono").arg(format!("{d}/EasyProgram.exe")).output().expect("mono");
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "42");
}

#[test]
fn jamo_and_chamo_run_on_native() {
    for (label, src, syn) in [("jamo", SRC, &JAMO), ("chamo", CSRC, &CHAMO)] {
        let p = lower(src, syn);
        let elf = easy_lang_backends::ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
        let path = format!("/tmp/{label}_native.elf");
        std::fs::write(&path, &elf).unwrap();
        let _ = std::process::Command::new("chmod").arg("+x").arg(&path).status();
        let o = std::process::Command::new("timeout").arg("10").arg(&path).output().expect("run");
        assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "42", "{label} native");
    }
}
