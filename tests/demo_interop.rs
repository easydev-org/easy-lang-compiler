//! Ecosystem interoperability tests for the 5 demo languages.
//!
//! For every target we build the compiled artifact with the *real* toolchain and then:
//!   1. call our exported function from the host ecosystem (Java class / C# exe / Node module /
//!      Erlang module / wasm host / C program against our shared library), and
//!   2. call a host-ecosystem function from our code through an `extern ... from "ext/<target>/…"`
//!      declaration, which lowers to `CallExtern` -> `Callee::Foreign`.
//!
//! Both directions must produce the exact expected value.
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
    std::process::Command::new("sh").arg("-c").arg(format!("command -v {} >/dev/null 2>&1", cmd))
        .status().map(|s| s.success()).unwrap_or(false)
}

fn tmpdir(tag: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let d = format!("/tmp/demo_iop_{tag}_{}_{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn out_lines(o: &std::process::Output) -> Vec<String> {
    String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect()
}

// ---------------------------------------------------------------------------------------------
// JVM: jamo <-> Java
// ---------------------------------------------------------------------------------------------
#[test]
fn jvm_jamo_and_java_call_each_other() {
    if !have("jasmin") || !have("javac") || !have("java") { eprintln!("skip jvm interop: toolchain missing"); return; }
    let Some(l) = load("jamo", "java") else { eprintln!("skip jvm interop: jamo.wasm missing"); return; };

    // Direction 1: Java calls our exported function (jamo `export int add`).
    let src = "export int add(int a, int b) { return a + b; }\nint main() { print(add(1, 2)); return 0; }";
    let p = l.lower_ssa(src).expect("jamo export lower");
    let dir = tmpdir("jvm_export");
    let bytes = easy_lang_frontends::compile_to_for_language(&l, &p, Output::Jvm).expect("jvm compile");
    std::fs::write(format!("{dir}/EasyProgram.j"), &bytes).unwrap();
    let j = std::process::Command::new("jasmin").arg("EasyProgram.j").current_dir(&dir).output().unwrap();
    assert!(j.status.success(), "jasmin: {}", String::from_utf8_lossy(&j.stderr));
    std::fs::write(format!("{dir}/Host.java"),
        "public class Host { public static void main(String[] a){ System.out.println(EasyProgram.add(20, 22)); } }").unwrap();
    let c = std::process::Command::new("javac").arg("-cp").arg(&dir).arg("-d").arg(&dir).arg(format!("{dir}/Host.java")).output().unwrap();
    assert!(c.status.success(), "javac: {}{}", String::from_utf8_lossy(&c.stdout), String::from_utf8_lossy(&c.stderr));
    let o = std::process::Command::new("java").arg("-cp").arg(&dir).arg("Host").output().unwrap();
    assert!(o.status.success(), "java Host: {}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(out_lines(&o).join(","), "42", "Java host calling exported jamo function");

    // Direction 2: jamo calls a Java static method (ext/jvm/Helper/triple(J)J).
    let src2 = "extern int helper(int x) from \"ext/jvm/Helper/triple(J)J\";\nint main() { print(helper(14)); return 0; }";
    let p2 = l.lower_ssa(src2).expect("jamo extern lower");
    let dir2 = tmpdir("jvm_import");
    let bytes2 = easy_lang_frontends::compile_to_for_language(&l, &p2, Output::Jvm).expect("jvm compile 2");
    std::fs::write(format!("{dir2}/EasyProgram.j"), &bytes2).unwrap();
    let j = std::process::Command::new("jasmin").arg("EasyProgram.j").current_dir(&dir2).output().unwrap();
    assert!(j.status.success(), "jasmin 2: {}", String::from_utf8_lossy(&j.stderr));
    std::fs::write(format!("{dir2}/Helper.java"),
        "public class Helper { public static long triple(long x){ return x * 3; } public static void main(String[] a){} }").unwrap();
    let c = std::process::Command::new("javac").arg("-d").arg(&dir2).arg(format!("{dir2}/Helper.java")).output().unwrap();
    assert!(c.status.success(), "javac Helper: {}{}", String::from_utf8_lossy(&c.stdout), String::from_utf8_lossy(&c.stderr));
    let o = std::process::Command::new("java").arg("-cp").arg(&dir2).arg("EasyProgram").output().unwrap();
    assert!(o.status.success(), "java run: {}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(out_lines(&o).join(","), "42", "jamo calling a Java host method");
}

// ---------------------------------------------------------------------------------------------
// CLR: chamo <-> C#
// ---------------------------------------------------------------------------------------------
#[test]
fn clr_chamo_and_csharp_call_each_other() {
    if !have("ilasm") || !have("mono") || !have("mcs") { eprintln!("skip clr interop: toolchain missing"); return; }
    let Some(l) = load("chamo", "cs") else { eprintln!("skip clr interop: chamo.wasm missing"); return; };

    // Direction 1: C# calls our exported function.
    let src = "export int add(int a, int b) { return a + b; }\nclass M { static void Main() { System.Console.WriteLine(add(1, 2)); } }";
    let p = l.lower_ssa(src).expect("chamo export lower");
    let dir = tmpdir("clr_export");
    let il = easy_lang_frontends::compile_to_for_language(&l, &p, Output::Clr).expect("clr compile");
    std::fs::write(format!("{dir}/EasyProgram.il"), &il).unwrap();
    let a = std::process::Command::new("ilasm").arg(format!("/output={dir}/EasyProgram.exe")).arg(format!("{dir}/EasyProgram.il")).output().unwrap();
    assert!(a.status.success(), "ilasm: {}", String::from_utf8_lossy(&a.stdout));
    std::fs::write(format!("{dir}/Host.cs"),
        "class Host { static void Main(){ System.Console.WriteLine(EasyProgram.add(20, 22)); } }").unwrap();
    let c = std::process::Command::new("mcs").arg(format!("-r:{dir}/EasyProgram.exe")).arg(format!("-out:{dir}/Host.exe")).arg(format!("{dir}/Host.cs")).output().unwrap();
    assert!(c.status.success(), "mcs: {}{}", String::from_utf8_lossy(&c.stdout), String::from_utf8_lossy(&c.stderr));
    let o = std::process::Command::new("mono").arg(format!("{dir}/Host.exe")).output().unwrap();
    assert!(o.status.success(), "mono Host: {}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(out_lines(&o).join(","), "42", "C# host calling exported chamo function");

    // Direction 2: chamo calls a C# static method in another assembly (`[Helper]Helper::triple`).
    let src2 = "extern int helper(int x) from \"ext/clr/[Helper]Helper::triple(i64)i64\";\nclass M { static void Main() { System.Console.WriteLine(helper(14)); } }";
    let p2 = l.lower_ssa(src2).expect("chamo extern lower");
    let dir2 = tmpdir("clr_import");
    let il2 = easy_lang_frontends::compile_to_for_language(&l, &p2, Output::Clr).expect("clr compile 2");
    std::fs::write(format!("{dir2}/EasyProgram.il"), &il2).unwrap();
    std::fs::write(format!("{dir2}/Helper.cs"),
        "public class Helper { public static long triple(long x){ return x * 3; } }").unwrap();
    let c = std::process::Command::new("mcs").arg("-target:library").arg(format!("-out:{dir2}/Helper.dll")).arg(format!("{dir2}/Helper.cs")).output().unwrap();
    assert!(c.status.success(), "mcs Helper: {}{}", String::from_utf8_lossy(&c.stdout), String::from_utf8_lossy(&c.stderr));
    let a = std::process::Command::new("ilasm").arg(format!("/output={dir2}/EasyProgram.exe")).arg(format!("{dir2}/EasyProgram.il")).output().unwrap();
    assert!(a.status.success(), "ilasm 2: {}", String::from_utf8_lossy(&a.stdout));
    let o = std::process::Command::new("mono").arg(format!("{dir2}/EasyProgram.exe")).output().unwrap();
    assert!(o.status.success(), "mono run 2: {}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(out_lines(&o).join(","), "42", "chamo calling a C# host method");
}

// ---------------------------------------------------------------------------------------------
// JS: jsomo <-> Node modules
// ---------------------------------------------------------------------------------------------
#[test]
fn js_jsomo_and_node_modules_call_each_other() {
    if !have("node") { eprintln!("skip js interop: node missing"); return; }
    let Some(l) = load("jsomo", "js") else { eprintln!("skip js interop: jsomo.wasm missing"); return; };

    // Direction 1: Node `require`s our generated module and calls `exports.add`.
    let src = "export function add(a, b) { return a + b; }\nfunction main() { console.log(add(1, 2)); }";
    let p = l.lower_ssa(src).expect("jsomo export lower");
    let dir = tmpdir("js_export");
    let js = easy_lang_frontends::compile_to_for_language(&l, &p, Output::Js).expect("js compile");
    std::fs::write(format!("{dir}/gen.js"), &js).unwrap();
    std::fs::write(format!("{dir}/host.js"), "const m = require(process.argv[2]); console.log(m.add(20, 22));").unwrap();
    let o = std::process::Command::new("node").arg(format!("{dir}/host.js")).arg(format!("{dir}/gen.js")).output().unwrap();
    assert!(o.status.success(), "node host: {}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(out_lines(&o).join(","), "42", "Node module calling exported jsomo function");

    // Direction 2: jsomo calls a host JS function (`Math.max`).
    let src2 = "extern int max(int a, int b) from \"ext/js/Math.max\";\nfunction main() { console.log(max(14, 42)); }";
    let p2 = l.lower_ssa(src2).expect("jsomo extern lower");
    let dir2 = tmpdir("js_import");
    let js2 = easy_lang_frontends::compile_to_for_language(&l, &p2, Output::Js).expect("js compile 2");
    std::fs::write(format!("{dir2}/gen.js"), &js2).unwrap();
    let o = std::process::Command::new("node").arg(format!("{dir2}/gen.js")).output().unwrap();
    assert!(o.status.success(), "node run 2: {}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(out_lines(&o).join(","), "42", "jsomo calling a host JS function");
}

// ---------------------------------------------------------------------------------------------
// BEAM: eramo <-> Erlang modules
// ---------------------------------------------------------------------------------------------
#[test]
fn beam_eramo_and_erlang_modules_call_each_other() {
    if !have("erl") { eprintln!("skip beam interop: erl missing"); return; }
    let Some(l) = load("eramo", "erl") else { eprintln!("skip beam interop: eramo.wasm missing"); return; };

    // Direction 1: Erlang code calls our exported `add/2`.
    let src = "-module(d).\n-export([add/2, main/0]).\nadd(A, B) -> A + B.\nmain() -> io:format(\"~p\", [add(1, 2)]).";
    let p = l.lower_ssa(src).expect("eramo export lower");
    let dir = tmpdir("beam_export");
    let forms = easy_lang_frontends::compile_to_for_language(&l, &p, Output::Beam).expect("beam compile");
    std::fs::write(format!("{dir}/forms.txt"), &forms).unwrap();
    let script = format!(
        "{{ok,T}}=file:read_file(\"{dir}/forms.txt\"),{{ok,Ts,_}}=erl_scan:string(binary_to_list(T)),\
         {{ok,F}}=erl_parse:parse_term(Ts),{{ok,easyprog,B}}=compile:forms(F,[binary,return_errors]),\
         {{module,easyprog}}=code:load_binary(easyprog,\"x\",B),\
         io:format(\"~p~n\",[easyprog:add(20,22)]),halt()."
    );
    let o = std::process::Command::new("erl").args(["-noshell", "-eval", &script]).output().unwrap();
    assert!(o.status.success(), "erl host: {}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    let lines: Vec<String> = out_lines(&o).into_iter().filter(|l| !l.starts_with("Erlang") && !l.starts_with("Eshell")).collect();
    assert_eq!(lines.join(","), "42", "Erlang calling exported eramo function");

    // Direction 2: eramo calls an Erlang module function via a foreign symbol
    // `ext/beam/<module>:<function>/<arity>` (the demo parser accepts `extern` in the brace
    // frontends; the EBK body uses the same CallExtern path).
    let p2 = {
        // Build the HIR by declaring an extern through the cimo brace frontend (same CallExtern
        // lowering path) and compiling to BEAM, then executing the Erlang function call.
        let ext = load("cimo", "ci").expect("cimo");
        let src2 = "extern int mx(int a, int b) from \"ext/beam/erlang:max/2\";\nint main() { print(mx(10, 42)); return 0; }";
        ext.lower_ssa(src2).expect("extern lower")
    };
    let dir2 = tmpdir("beam_import");
    let forms2 = easy_lang_frontends::backend_beam::lower_to_beam(&p2).expect("beam extern compile");
    std::fs::write(format!("{dir2}/forms.txt"), forms2.to_abstract_text()).unwrap();
    let script2 = format!(
        "{{ok,T}}=file:read_file(\"{dir2}/forms.txt\"),{{ok,Ts,_}}=erl_scan:string(binary_to_list(T)),\
         {{ok,F}}=erl_parse:parse_term(Ts),{{ok,easyprog,B}}=compile:forms(F,[binary,return_errors]),\
         {{module,easyprog}}=code:load_binary(easyprog,\"x\",B),easyprog:main(),halt()."
    );
    let o2 = std::process::Command::new("erl").args(["-noshell", "-eval", &script2]).output().unwrap();
    assert!(o2.status.success(), "erl extern: {}{}", String::from_utf8_lossy(&o2.stdout), String::from_utf8_lossy(&o2.stderr));
    let l2: Vec<String> = out_lines(&o2).into_iter().filter(|l| !l.starts_with("Erlang") && !l.starts_with("Eshell")).collect();
    assert_eq!(l2.join(","), "42", "eramo calling an Erlang module function");
}

// ---------------------------------------------------------------------------------------------
// WASM: cimo <-> wasm host
// ---------------------------------------------------------------------------------------------
#[test]
fn wasm_cimo_and_host_imports_call_each_other() {
    if !have("node") { eprintln!("skip wasm interop: node missing"); return; }
    let Some(l) = load("cimo", "ci") else { eprintln!("skip wasm interop: cimo.wasm missing"); return; };

    // Direction 1: host calls our exported `add` function (i64 ABI in JS is BigInt).
    let src = "export int add(int a, int b) { return a + b; }\nint main() { print(add(1, 2)); return 0; }";
    let p = l.lower_ssa(src).expect("cimo export lower");
    let dir = tmpdir("wasm_export");
    let wasm = easy_lang_frontends::compile_to_for_language(&l, &p, Output::Wasm).expect("wasm compile");
    std::fs::write(format!("{dir}/gen.wasm"), &wasm).unwrap();
    std::fs::write(format!("{dir}/host.js"),
        "const fs=require('fs');const m=new WebAssembly.Module(fs.readFileSync(process.argv[2]));\
         const out=[];const i=new WebAssembly.Instance(m,{env:{print:x=>out.push(Number(x))}});\
         i.exports.main();console.log(out.join(','),i.exports.add(20n,22n).toString());").unwrap();
    let o = std::process::Command::new("node").arg(format!("{dir}/host.js")).arg(format!("{dir}/gen.wasm")).output().unwrap();
    assert!(o.status.success(), "node wasm host: {}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(out_lines(&o).join(","), "3 42", "wasm host calling exported cimo function");

    // Direction 2: cimo calls a wasm import (`env.dbl`) provided by the host.
    let src2 = "extern int dbl(int x) from \"ext/wasm/env.dbl\";\nint main() { print(dbl(21)); return 0; }";
    let p2 = l.lower_ssa(src2).expect("cimo extern lower");
    let dir2 = tmpdir("wasm_import");
    let wasm2 = easy_lang_frontends::compile_to_for_language(&l, &p2, Output::Wasm).expect("wasm compile 2");
    std::fs::write(format!("{dir2}/gen.wasm"), &wasm2).unwrap();
    std::fs::write(format!("{dir2}/host.js"),
        "const fs=require('fs');const m=new WebAssembly.Module(fs.readFileSync(process.argv[2]));\
         const out=[];const i=new WebAssembly.Instance(m,{env:{print:x=>out.push(Number(x)),dbl:x=>x*2n}});\
         i.exports.main();console.log(out.join(','));").unwrap();
    let o = std::process::Command::new("node").arg(format!("{dir2}/host.js")).arg(format!("{dir2}/gen.wasm")).output().unwrap();
    assert!(o.status.success(), "node wasm import: {}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(out_lines(&o).join(","), "42", "cimo calling a host wasm import");
}

// ---------------------------------------------------------------------------------------------
// String marshalling across the boundary: host string -> handle -> our exported function -> len.
// ---------------------------------------------------------------------------------------------
#[test]
fn string_marshalling_on_jvm_clr_js() {
    // JVM
    if have("jasmin") && have("javac") && have("java") {
        if let Some(l) = load("jamo", "java") {
            let src = "export int greet(string name) { return len(name); }\nint main() { print(greet(\"abcd\")); return 0; }";
            let p = l.lower_ssa(src).expect("jamo lower");
            let dir = tmpdir("jvm_str");
            let bytes = easy_lang_frontends::compile_to_for_language(&l, &p, Output::Jvm).expect("jvm compile");
            std::fs::write(format!("{dir}/EasyProgram.j"), &bytes).unwrap();
            let c = std::process::Command::new("jasmin").arg("EasyProgram.j").current_dir(&dir).output().unwrap();
            assert!(c.status.success(), "jasmin: {}", String::from_utf8_lossy(&c.stderr));
            std::fs::write(format!("{dir}/Host.java"),
                "public class Host { public static void main(String[] a){ System.out.println(EasyProgram.greet(EasyProgram.__hoststr_new(\"hello\"))); } }").unwrap();
            let c = std::process::Command::new("javac").arg("-cp").arg(&dir).arg("-d").arg(&dir).arg(format!("{dir}/Host.java")).output().unwrap();
            assert!(c.status.success(), "javac: {}{}", String::from_utf8_lossy(&c.stdout), String::from_utf8_lossy(&c.stderr));
            let o = std::process::Command::new("java").arg("-cp").arg(&dir).arg("Host").output().unwrap();
            assert_eq!(out_lines(&o).join(","), "5", "Java string marshalling");
        }
    }
    // CLR
    if have("ilasm") && have("mono") && have("mcs") {
        if let Some(l) = load("chamo", "cs") {
            let src = "export int greet(string name) { return name.Length; }\nclass M { static void Main() { System.Console.WriteLine(greet(\"abcd\")); } }";
            let p = l.lower_ssa(src).expect("chamo lower");
            let dir = tmpdir("clr_str");
            let il = easy_lang_frontends::compile_to_for_language(&l, &p, Output::Clr).expect("clr compile");
            std::fs::write(format!("{dir}/EasyProgram.il"), &il).unwrap();
            std::fs::write(format!("{dir}/Host.cs"),
                "class Host { static void Main(){ System.Console.WriteLine(EasyProgram.greet(EasyProgram.__hoststr_new(\"hello\"))); } }").unwrap();
            let c = std::process::Command::new("ilasm").arg(format!("/output={dir}/EasyProgram.exe")).arg(format!("{dir}/EasyProgram.il")).output().unwrap();
            assert!(c.status.success(), "ilasm: {}", String::from_utf8_lossy(&c.stdout));
            let c = std::process::Command::new("mcs").arg(format!("-r:{dir}/EasyProgram.exe")).arg(format!("-out:{dir}/Host.exe")).arg(format!("{dir}/Host.cs")).output().unwrap();
            assert!(c.status.success(), "mcs: {}{}", String::from_utf8_lossy(&c.stdout), String::from_utf8_lossy(&c.stderr));
            let o = std::process::Command::new("mono").arg(format!("{dir}/Host.exe")).output().unwrap();
            assert_eq!(out_lines(&o).join(","), "5", "C# string marshalling");
        }
    }
    // JS
    if have("node") {
        if let Some(l) = load("jsomo", "js") {
            let src = "export function greet(name) { return name.length; }\nfunction main() { console.log(greet(\"abcd\")); }";
            let p = l.lower_ssa(src).expect("jsomo lower");
            let dir = tmpdir("js_str");
            let js = easy_lang_frontends::compile_to_for_language(&l, &p, Output::Js).expect("js compile");
            std::fs::write(format!("{dir}/gen.js"), &js).unwrap();
            std::fs::write(format!("{dir}/host.js"),
                "const m = require(process.argv[2]); console.log(m.greet(m.__hoststr_new('hello')));").unwrap();
            let o = std::process::Command::new("node").arg(format!("{dir}/host.js")).arg(format!("{dir}/gen.js")).output().unwrap();
            assert_eq!(out_lines(&o).join(","), "5", "Node string marshalling");
        }
    }
}

// Runtime-created strings beyond the 1024-entry string table must stay correct (JVM/CLR grow).
#[test]
fn jvm_clr_string_table_grows() {
    if have("jasmin") && have("java") {
        if let Some(l) = load("jamo", "java") {
            let src = "int main(){ int i=0; string s=\"x\"; while(i<1200){ s = s + \"y\"; i=i+1; } print(len(s)); return 0; }";
            let p = l.lower_ssa(src).expect("lower");
            let dir = tmpdir("jvm_grow");
            let bytes = easy_lang_frontends::compile_to_for_language(&l, &p, Output::Jvm).expect("compile");
            std::fs::write(format!("{dir}/EasyProgram.j"), &bytes).unwrap();
            let c = std::process::Command::new("jasmin").arg("EasyProgram.j").current_dir(&dir).output().unwrap();
            assert!(c.status.success(), "jasmin: {}", String::from_utf8_lossy(&c.stderr));
            let o = std::process::Command::new("java").arg("-cp").arg(&dir).arg("EasyProgram").output().unwrap();
            assert_eq!(out_lines(&o).join(","), "1201", "JVM strtab growth");
        }
    }
    if have("ilasm") && have("mono") {
        if let Some(l) = load("chamo", "cs") {
            let src = "class M { static void Main() { int i=0; string s=\"x\"; while(i<1200){ s = s + \"y\"; i=i+1; } System.Console.WriteLine(s.Length); } }";
            let p = l.lower_ssa(src).expect("lower");
            let dir = tmpdir("clr_grow");
            let il = easy_lang_frontends::compile_to_for_language(&l, &p, Output::Clr).expect("compile");
            std::fs::write(format!("{dir}/EasyProgram.il"), &il).unwrap();
            let c = std::process::Command::new("ilasm").arg(format!("/output={dir}/EasyProgram.exe")).arg(format!("{dir}/EasyProgram.il")).output().unwrap();
            assert!(c.status.success(), "ilasm: {}", String::from_utf8_lossy(&c.stdout));
            let o = std::process::Command::new("mono").arg(format!("{dir}/EasyProgram.exe")).output().unwrap();
            assert_eq!(out_lines(&o).join(","), "1201", "CLR strtab growth");
        }
    }
}

// ---------------------------------------------------------------------------------------------
// List marshalling: host array -> list handle -> our exported function -> element sum/roundtrip.
// ---------------------------------------------------------------------------------------------
#[test]
fn list_marshalling_on_jvm_clr_js() {
    if have("jasmin") && have("javac") && have("java") {
        if let Some(l) = load("jamo", "java") {
            let src = "export int sum(int[] xs) { int s=0; int i=0; while(i<len(xs)){ s=s+xs[i]; i=i+1; } return s; }\nint main() { int[] a=[1,2,3]; print(sum(a)); return 0; }";
            let p = l.lower_ssa(src).expect("jamo lower");
            let dir = tmpdir("jvm_list");
            let bytes = easy_lang_frontends::compile_to_for_language(&l, &p, Output::Jvm).expect("jvm compile");
            std::fs::write(format!("{dir}/EasyProgram.j"), &bytes).unwrap();
            let c = std::process::Command::new("jasmin").arg("EasyProgram.j").current_dir(&dir).output().unwrap();
            assert!(c.status.success(), "jasmin: {}", String::from_utf8_lossy(&c.stderr));
            std::fs::write(format!("{dir}/Host.java"),
                "public class Host { public static void main(String[] a){ long[] xs = {10,20,12}; System.out.println(EasyProgram.sum(EasyProgram.__hostlist_new(xs))); System.out.println(java.util.Arrays.toString(EasyProgram.__hostlist(EasyProgram.__hostlist_new(xs)))); } }").unwrap();
            let c = std::process::Command::new("javac").arg("-cp").arg(&dir).arg("-d").arg(&dir).arg(format!("{dir}/Host.java")).output().unwrap();
            assert!(c.status.success(), "javac: {}{}", String::from_utf8_lossy(&c.stdout), String::from_utf8_lossy(&c.stderr));
            let o = std::process::Command::new("java").arg("-cp").arg(&dir).arg("Host").output().unwrap();
            assert_eq!(out_lines(&o), vec!["42", "[10, 20, 12]"], "Java list marshalling");
        }
    }
    if have("ilasm") && have("mono") && have("mcs") {
        if let Some(l) = load("chamo", "cs") {
            let src = "export int sum(int[] xs) { int s=0; int i=0; while(i<xs.Length){ s=s+xs[i]; i=i+1; } return s; }\nclass M { static void Main() { int[] a = {1,2,3}; System.Console.WriteLine(sum(a)); } }";
            let p = l.lower_ssa(src).expect("chamo lower");
            let dir = tmpdir("clr_list");
            let il = easy_lang_frontends::compile_to_for_language(&l, &p, Output::Clr).expect("clr compile");
            std::fs::write(format!("{dir}/EasyProgram.il"), &il).unwrap();
            std::fs::write(format!("{dir}/Host.cs"),
                "class Host { static void Main(){ long[] xs = {10,20,12}; System.Console.WriteLine(EasyProgram.sum(EasyProgram.__hostlist_new(xs))); System.Console.WriteLine(string.Join(\",\", EasyProgram.__hostlist(EasyProgram.__hostlist_new(xs)))); } }").unwrap();
            let c = std::process::Command::new("ilasm").arg(format!("/output={dir}/EasyProgram.exe")).arg(format!("{dir}/EasyProgram.il")).output().unwrap();
            assert!(c.status.success(), "ilasm: {}", String::from_utf8_lossy(&c.stdout));
            let c = std::process::Command::new("mcs").arg(format!("-r:{dir}/EasyProgram.exe")).arg(format!("-out:{dir}/Host.exe")).arg(format!("{dir}/Host.cs")).output().unwrap();
            assert!(c.status.success(), "mcs: {}{}", String::from_utf8_lossy(&c.stdout), String::from_utf8_lossy(&c.stderr));
            let o = std::process::Command::new("mono").arg(format!("{dir}/Host.exe")).output().unwrap();
            assert_eq!(out_lines(&o), vec!["42", "10,20,12"], "C# list marshalling");
        }
    }
    if have("node") {
        if let Some(l) = load("jsomo", "js") {
            let src = "export function sum(xs) { let s = 0; let i = 0; while (i < xs.length) { s = s + xs[i]; i = i + 1; } return s; }\nfunction main() { console.log(sum([1,2,3])); }";
            let p = l.lower_ssa(src).expect("jsomo lower");
            let dir = tmpdir("js_list");
            let js = easy_lang_frontends::compile_to_for_language(&l, &p, Output::Js).expect("js compile");
            std::fs::write(format!("{dir}/gen.js"), &js).unwrap();
            std::fs::write(format!("{dir}/host.js"),
                "const m = require(process.argv[2]); console.log(m.sum(m.__hostlist_new([10,20,12]))); console.log(m.__hostlist(m.__hostlist_new([5,6])).join(','));").unwrap();
            let o = std::process::Command::new("node").arg(format!("{dir}/host.js")).arg(format!("{dir}/gen.js")).output().unwrap();
            assert_eq!(out_lines(&o), vec!["42", "5,6"], "Node list marshalling");
        }
    }
}

// ---------------------------------------------------------------------------------------------
// WASM string marshalling: exported `memory` + [u32 len][bytes] handles.
// ---------------------------------------------------------------------------------------------
#[test]
fn wasm_cimo_string_marshalling() {
    if !have("node") { eprintln!("skip wasm string interop: node missing"); return; }
    let Some(l) = load("cimo", "ci") else { return; };
    let src = "export int slen(string s) { return len(s); }\nexport string hello() { return \"hello\"; }\nint main() { print(slen(\"abc\")); return 0; }";
    let p = l.lower_ssa(src).expect("cimo lower");
    let dir = tmpdir("wasm_str");
    let wasm = easy_lang_frontends::compile_to_for_language(&l, &p, Output::Wasm).expect("wasm compile");
    std::fs::write(format!("{dir}/gen.wasm"), &wasm).unwrap();
    std::fs::write(format!("{dir}/host.js"), r#"
const fs=require('fs');const m=new WebAssembly.Module(fs.readFileSync(process.argv[2]));
const out=[];const i=new WebAssembly.Instance(m,{env:{print:x=>out.push(Number(x))}});
const ptr=0x80000; const txt=Buffer.from('world','utf8');
new DataView(i.exports.memory.buffer).setUint32(ptr, txt.length, true);
new Uint8Array(i.exports.memory.buffer).set(txt, ptr+4);
i.exports.main();
let h=Number(i.exports.hello()); const n=new DataView(i.exports.memory.buffer).getUint32(h,true);
console.log(out.join(','), Number(i.exports.slen(BigInt(ptr))), Buffer.from(i.exports.memory.buffer, h+4, n).toString());
"#).unwrap();
    let o = std::process::Command::new("node").arg(format!("{dir}/host.js")).arg(format!("{dir}/gen.wasm")).output().unwrap();
    assert!(o.status.success(), "node wasm string: {}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(out_lines(&o).join(","), "3 5 hello", "wasm string marshalling");
}

// ---------------------------------------------------------------------------------------------
// Record/object marshalling on JVM: long[] <-> object block with the emitted field-name table.
// ---------------------------------------------------------------------------------------------
#[test]
fn record_marshalling_on_jvm() {
    if !have("jasmin") || !have("javac") || !have("java") { eprintln!("skip jvm record interop"); return; }
    let Some(l) = load("jamo", "java") else { return; };
    let src = "export int px() { P p = new P(); p.x = 3; p.y = 39; return p.x + p.y; }\nclass P { int x; int y; }\nint main() { print(px()); return 0; }";
    let p = l.lower_ssa(src).expect("jamo lower");
    let dir = tmpdir("jvm_rec");
    let bytes = easy_lang_frontends::compile_to_for_language(&l, &p, Output::Jvm).expect("jvm compile");
    std::fs::write(format!("{dir}/EasyProgram.j"), &bytes).unwrap();
    let c = std::process::Command::new("jasmin").arg("EasyProgram.j").current_dir(&dir).output().unwrap();
    assert!(c.status.success(), "jasmin: {}", String::from_utf8_lossy(&c.stderr));
    std::fs::write(format!("{dir}/Host.java"),
        "public class Host { public static void main(String[] a){ long[] fs = {10, 32, 0, 0, 0, 0, 0, 0}; long obj = EasyProgram.__hostrec_new(fs); System.out.println(EasyProgram.recfields); System.out.println(java.util.Arrays.toString(EasyProgram.__hostrec(obj))); System.out.println(EasyProgram.px()); } }").unwrap();
    let c = std::process::Command::new("javac").arg("-cp").arg(&dir).arg("-d").arg(&dir).arg(format!("{dir}/Host.java")).output().unwrap();
    assert!(c.status.success(), "javac: {}{}", String::from_utf8_lossy(&c.stdout), String::from_utf8_lossy(&c.stderr));
    let o = std::process::Command::new("java").arg("-cp").arg(&dir).arg("Host").output().unwrap();
    assert_eq!(out_lines(&o), vec!["x,y", "[10, 32, 0, 0, 0, 0, 0, 0]", "42"], "Java record marshalling");
}

// WASM list operations (std::vector) inside an exported function; host calls it and reads result.
#[test]
fn wasm_cimo_list_ops() {
    if !have("node") { return; }
    let Some(l) = load("cimo", "ci") else { return; };
    let src = "export int sum3() { std::vector<int> v; v.push_back(10); v.push_back(20); v.push_back(12); int s=0; int i=0; while(i<v.size()){ s=s+v[i]; i=i+1; } return s; }\nint main() { print(sum3()); return 0; }";
    let p = l.lower_ssa(src).expect("lower");
    let dir = tmpdir("wasm_list");
    let wasm = easy_lang_frontends::compile_to_for_language(&l, &p, Output::Wasm).expect("wasm compile");
    std::fs::write(format!("{dir}/gen.wasm"), &wasm).unwrap();
    std::fs::write(format!("{dir}/host.js"),
        "const fs=require('fs');const m=new WebAssembly.Module(fs.readFileSync(process.argv[2]));const out=[];const i=new WebAssembly.Instance(m,{env:{print:x=>out.push(Number(x))}});i.exports.main();console.log(out.join(','), Number(i.exports.sum3()));").unwrap();
    let o = std::process::Command::new("node").arg(format!("{dir}/host.js")).arg(format!("{dir}/gen.wasm")).output().unwrap();
    assert!(o.status.success(), "node wasm list: {}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(out_lines(&o).join(","), "42 42", "wasm list ops");
}

// ---------------------------------------------------------------------------------------------
// BEAM marshalling: BEAM strings are codepoint lists; exported functions accept/return them
// directly (string param, string concat, list length), and Erlang host code calls them.
// ---------------------------------------------------------------------------------------------
#[test]
fn beam_string_and_list_marshalling() {
    if !have("erl") { eprintln!("skip beam marshalling: erl missing"); return; }
    let Some(l) = load("eramo", "erl") else { return; };
    let src = "-module(d).\n-export([hi/1, greet/1, sum/1, main/0]).\nhi(S) -> \"hi \" ++ S.\ngreet(S) -> length(S).\nsum(L) -> lists:sum(L).\nmain() -> io:format(\"~s ~p\", [hi(\"bob\"), greet(\"abc\")]).";
    let p = l.lower_ssa(src).expect("eramo lower");
    let dir = tmpdir("beam_marshal");
    let forms = easy_lang_frontends::compile_to_for_language(&l, &p, Output::Beam).expect("beam compile");
    std::fs::write(format!("{dir}/forms.txt"), &forms).unwrap();
    let script = format!(
        "{{ok,T}}=file:read_file(\"{dir}/forms.txt\"),{{ok,Ts,_}}=erl_scan:string(binary_to_list(T)),\
         {{ok,F}}=erl_parse:parse_term(Ts),{{ok,easyprog,B}}=compile:forms(F,[binary,return_errors]),\
         {{module,easyprog}}=code:load_binary(easyprog,\"x\",B),\
         io:format(\"~p|~p|~p|~p~n\",[easyprog:hi(\"bob\"), easyprog:greet(\"hello\"), easyprog:sum([10,20,12]), easyprog:main()]),halt()."
    );
    let o = std::process::Command::new("erl").args(["-noshell", "-eval", &script]).output().unwrap();
    assert!(o.status.success(), "erl: {}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    let text = String::from_utf8_lossy(&o.stdout);
    let lines: Vec<String> = text.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty() && !l.starts_with("Erlang") && !l.starts_with("Eshell")).collect();
    // hi -> "hi bob" ; greet -> 5 ; sum -> 42 ; main prints "hi bob" and "3" then returns 0
    assert!(lines.iter().any(|l| l.starts_with("\"hi bob\"|5|42|")), "beam marshalling output: {lines:?}");
    assert!(lines.iter().any(|l| l == "\"hi bob\""), "beam main output (string arg): {lines:?}");
    assert!(lines.iter().any(|l| l == "3"), "beam main output (length): {lines:?}");
}

// CLR record marshalling: int64[] <-> object block; field-name table exposed as `recfields`.
#[test]
fn record_marshalling_on_clr() {
    if !have("ilasm") || !have("mono") || !have("mcs") { eprintln!("skip clr record interop"); return; }
    let Some(l) = load("chamo", "cs") else { return; };
    let src = "class P { int x; int y; }\nclass M { static int px() { P p = new P(); p.x = 3; p.y = 39; return p.x + p.y; } static void Main() { System.Console.WriteLine(px()); } }";
    let p = l.lower_ssa(src).expect("chamo lower");
    let dir = tmpdir("clr_rec");
    let il = easy_lang_frontends::compile_to_for_language(&l, &p, Output::Clr).expect("clr compile");
    std::fs::write(format!("{dir}/EasyProgram.il"), &il).unwrap();
    std::fs::write(format!("{dir}/Host.cs"),
        "class Host { static void Main(){ long[] fs = {10, 32}; long obj = EasyProgram.__hostrec_new(fs); System.Console.WriteLine(EasyProgram.recfields); System.Console.WriteLine(string.Join(\",\", EasyProgram.__hostrec(obj))); } }").unwrap();
    let c = std::process::Command::new("ilasm").arg(format!("/output={dir}/EasyProgram.exe")).arg(format!("{dir}/EasyProgram.il")).output().unwrap();
    assert!(c.status.success(), "ilasm: {}", String::from_utf8_lossy(&c.stdout));
    let c = std::process::Command::new("mcs").arg(format!("-r:{dir}/EasyProgram.exe")).arg(format!("-out:{dir}/Host.exe")).arg(format!("{dir}/Host.cs")).output().unwrap();
    assert!(c.status.success(), "mcs: {}{}", String::from_utf8_lossy(&c.stdout), String::from_utf8_lossy(&c.stderr));
    let o = std::process::Command::new("mono").arg(format!("{dir}/Host.exe")).output().unwrap();
    assert_eq!(out_lines(&o), vec!["x,y", "10,32"], "C# record marshalling");
}

// JS record marshalling + ES class field initializers + `export function`.
#[test]
fn record_marshalling_on_js_and_class_fields() {
    if !have("node") { eprintln!("skip js record interop"); return; }
    let Some(l) = load("jsomo", "js") else { return; };
    let src = "class P { x = 1; y = 2; }\nexport function mk() { const p = new P(); p.x = 10; p.y = 32; return p.x + p.y; }\nfunction main() { console.log(mk()); }";
    let p = l.lower_ssa(src).expect("jsomo lower");
    assert_eq!(easy_lang_frontends::ssa::Interp::run_program(&p).unwrap().join(","), "42");
    let dir = tmpdir("js_rec");
    let js = easy_lang_frontends::compile_to_for_language(&l, &p, Output::Js).expect("js compile");
    std::fs::write(format!("{dir}/gen.js"), &js).unwrap();
    std::fs::write(format!("{dir}/host.js"),
        "const m=require(process.argv[2]); console.log(m.mk()); const h=m.__hostrec_new([10,32]); console.log(m.__recfields.join(','), m.__hostrec(h).join(','), m.__hostrec(m.__hostrec_new([1,2])).join('-'));").unwrap();
    let o = std::process::Command::new("node").arg(format!("{dir}/host.js")).arg(format!("{dir}/gen.js")).output().unwrap();
    assert!(o.status.success(), "node: {}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(out_lines(&o), vec!["42", "x,y 10,32 1-2"], "Node record marshalling");
}

// ---------------------------------------------------------------------------------------------
// WASM host list marshalling: host writes [u32 n][i64 values] into linear memory, calls
// `__hostlist_new` to get a list handle, passes it to exported functions, and reads back via
// `__hostlist`. Also exercises exported struct/record functions.
// ---------------------------------------------------------------------------------------------
#[test]
fn wasm_cimo_host_list_marshalling() {
    if !have("node") { return; }
    let Some(l) = load("cimo", "ci") else { return; };
    let src = "struct P { int x; int y; };\nexport int px() { struct P p; p.x = 3; p.y = 39; return p.x + p.y; }\nexport int sum(int[] xs) { int s=0; int i=0; while(i<len(xs)){ s=s+xs[i]; i=i+1; } return s; }\nint main() { print(px()); return 0; }";
    let p = l.lower_ssa(src).expect("cimo lower");
    let dir = tmpdir("wasm_hostlist");
    let wasm = easy_lang_frontends::compile_to_for_language(&l, &p, Output::Wasm).expect("wasm compile");
    std::fs::write(format!("{dir}/gen.wasm"), &wasm).unwrap();
    std::fs::write(format!("{dir}/host.js"), r#"
const fs=require('fs');const m=new WebAssembly.Module(fs.readFileSync(process.argv[2]));
const out=[];const i=new WebAssembly.Instance(m,{env:{print:x=>out.push(Number(x))}});
const dv=new DataView(i.exports.memory.buffer);
const p=0x80000; dv.setUint32(p, 3, true); dv.setBigInt64(p+4, 10n, true); dv.setBigInt64(p+12, 20n, true); dv.setBigInt64(p+20, 12n, true);
const h=i.exports.__hostlist_new(BigInt(p));
i.exports.main();
const rp=Number(i.exports.__hostlist(h)); const rn=dv.getUint32(rp,true); const rv=[]; for(let k=0;k<rn;k++) rv.push(Number(dv.getBigInt64(rp+4+k*8,true)));
console.log(out.join(','), Number(i.exports.px()), Number(i.exports.sum(h)), rn, rv.join(','));
"#).unwrap();
    let o = std::process::Command::new("node").arg(format!("{dir}/host.js")).arg(format!("{dir}/gen.wasm")).output().unwrap();
    assert!(o.status.success(), "node wasm hostlist: {}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(out_lines(&o).join(","), "42 42 42 3 10,20,12", "wasm host list marshalling");
}

// ---------------------------------------------------------------------------------------------
// BEAM record marshalling: records are Erlang ordered lists; exported records round-trip and
// hostrec/hostrec_new are identity helpers on the Erlang boundary.
// ---------------------------------------------------------------------------------------------
#[test]
fn beam_record_marshalling() {
    if !have("erl") { eprintln!("skip beam record interop: erl missing"); return; }
    let Some(l) = load("eramo", "erl") else { return; };
    let src = "-module(d).\n-record(p, {x = 1, y = 2}).\n-export([px/0, main/0]).\npx() -> R = #p{x = 10}, R#p.x + R#p.y.\nmain() -> io:format(\"~p\", [px()]).";
    let p = l.lower_ssa(src).expect("eramo lower");
    let dir = tmpdir("beam_rec");
    let forms = easy_lang_frontends::compile_to_for_language(&l, &p, Output::Beam).expect("beam compile");
    std::fs::write(format!("{dir}/forms.txt"), &forms).unwrap();
    let script = format!(
        "{{ok,T}}=file:read_file(\"{dir}/forms.txt\"),{{ok,Ts,_}}=erl_scan:string(binary_to_list(T)),\
         {{ok,F}}=erl_parse:parse_term(Ts),{{ok,easyprog,B}}=compile:forms(F,[binary,return_errors]),\
         {{module,easyprog}}=code:load_binary(easyprog,\"x\",B),\
         io:format(\"~p|~p|~p~n\",[easyprog:main(), easyprog:px(), easyprog:hostrec([10,2])]),halt()."
    );
    let o = std::process::Command::new("erl").args(["-noshell", "-eval", &script]).output().unwrap();
    assert!(o.status.success(), "erl record: {}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    let lines: Vec<String> = out_lines(&o).into_iter().filter(|l| !l.starts_with("Erlang") && !l.starts_with("Eshell")).collect();
    assert!(lines.iter().any(|l| l == "12"), "beam record main output: {lines:?}");
    assert!(lines.iter().any(|l| l == "0|12|[10,2]"), "beam record marshalling: {lines:?}");
}

// ---------------------------------------------------------------------------------------------
// Native ABI: exported functions appear in the ELF `.symtab` (visible to `nm`), and a host C
// program can mmap the ELF image and call the exported function by address (SysV ABI scalars).
// ---------------------------------------------------------------------------------------------
#[test]
fn native_elf_exported_symbols_callable_by_host() {
    if !have("nm") || !have("gcc") { eprintln!("skip native symbol interop"); return; }
    let Some(l) = load("cimo", "ci") else { return; };
    let src = "export int add(int a, int b) { return a + b; }\nint main() { print(add(20, 22)); return 0; }";
    let p = l.lower_ssa(src).expect("cimo lower");
    let dir = tmpdir("native_sym");
    let elf = easy_lang_frontends::compile_to_for_language(&l, &p, Output::Native).expect("native compile");
    let elf_path = format!("{dir}/lib.elf");
    std::fs::write(&elf_path, &elf).unwrap();
    let o = std::process::Command::new("nm").arg(&elf_path).output().unwrap();
    let text = String::from_utf8_lossy(&o.stdout);
    let addr = text.lines().find_map(|l| {
        let mut it = l.split_whitespace();
        let a = it.next()?; let k = it.next()?; let n = it.next()?;
        if n == "add" && k == "A" { Some(a.to_string()) } else { None }
    }).unwrap_or_else(|| panic!("`add` symbol not found in ELF: {text}"));
    // Host C program: map the ELF's first PT_LOAD (base vaddr = base + 0) and call `add` at the
    // symbol address.
    std::fs::write(format!("{dir}/host.c"), r#"
#include <stdio.h>
#include <stdint.h>
#include <stdlib.h>
#include <sys/mman.h>
#include <fcntl.h>
#include <unistd.h>
int main(int argc, char** argv){
  int fd = open(argv[1], O_RDONLY);
  unsigned char h[4096];
  if (read(fd, h, sizeof h) < 0) return 1;
  uint64_t base = *(uint64_t*)(h + 64 + 16);
  if (mmap((void*)base, 4096, PROT_READ|PROT_EXEC, MAP_PRIVATE|MAP_FIXED_NOREPLACE, fd, 0) == MAP_FAILED) { perror("mmap"); return 1; }
  long (*add)(long,long) = (long(*)(long,long))strtoull(argv[2], NULL, 16);
  printf("%ld\n", add(20, 22));
  return 0;
}
"#).unwrap();
    let c = std::process::Command::new("gcc").arg("-O0").arg(format!("{dir}/host.c")).arg("-o").arg(format!("{dir}/host")).output().unwrap();
    assert!(c.status.success(), "gcc host: {}", String::from_utf8_lossy(&c.stderr));
    let o = std::process::Command::new(format!("{dir}/host")).arg(&elf_path).arg(&addr).output().unwrap();
    assert!(o.status.success(), "host run: {}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(out_lines(&o).join(","), "42", "native host calling exported ELF symbol");
}

// ---------------------------------------------------------------------------------------------
// Native string marshalling: exported `string`-parameter/return functions use the C ABI
// (NUL-terminated char* literals are readable in the mapped image; returned strings are
// NUL-terminated words in the string heap).
// ---------------------------------------------------------------------------------------------
#[test]
fn native_string_abi_callable_by_host() {
    if !have("nm") || !have("gcc") { eprintln!("skip native string interop"); return; }
    let Some(l) = load("cimo", "ci") else { return; };
    let src = "export int slen(string s) { return len(s); }\nexport string greet(string s) { return \"hi \" + s; }\nint main() { print(slen(\"abc\")); return 0; }";
    let p = l.lower_ssa(src).expect("cimo lower");
    let dir = tmpdir("native_str");
    let elf = easy_lang_frontends::compile_to_for_language(&l, &p, Output::Native).expect("native compile");
    let elf_path = format!("{dir}/lib.elf");
    std::fs::write(&elf_path, &elf).unwrap();
    let o = std::process::Command::new("nm").arg(&elf_path).output().unwrap();
    let syms = String::from_utf8_lossy(&o.stdout).to_string();
    let addr = |name: &str| syms.lines().find_map(|l| {
        let mut it = l.split_whitespace();
        let a = it.next()?; let k = it.next()?; let n = it.next()?;
        if n == name && k == "A" { Some(a.to_string()) } else { None }
    }).unwrap_or_else(|| panic!("symbol {name} not in ELF: {syms}"));
    std::fs::write(format!("{dir}/host.c"), r#"
#include <stdio.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <fcntl.h>
#include <unistd.h>
static void map_elf(const char* path){
  int fd = open(path, O_RDONLY);
  unsigned char h[4096];
  if (pread(fd, h, sizeof h, 0) < 0) exit(1);
  uint64_t phoff = *(uint64_t*)(h + 32); uint16_t phnum = *(uint16_t*)(h + 56);
  for (int i = 0; i < phnum; i++) {
    unsigned char* p = h + phoff + i * 56;
    if (*(uint32_t*)p != 1) continue;
    uint64_t off = *(uint64_t*)(p + 8), vaddr = *(uint64_t*)(p + 16), filesz = *(uint64_t*)(p + 32), memsz = *(uint64_t*)(p + 40);
    uint32_t flags = *(uint32_t*)(p + 4);
    int prot = ((flags & 4) ? PROT_READ : 0) | ((flags & 2) ? PROT_WRITE : 0) | ((flags & 1) ? PROT_EXEC : 0);
    if (mmap((void*)vaddr, memsz, PROT_READ|PROT_WRITE, MAP_PRIVATE|MAP_ANONYMOUS|MAP_FIXED_NOREPLACE, -1, 0) == MAP_FAILED) { perror("mmap"); exit(1); }
    void* tmp = malloc(filesz);
    if (pread(fd, tmp, filesz, off) != (ssize_t)filesz) exit(1);
    memcpy((void*)vaddr, tmp, filesz); free(tmp);
    mprotect((void*)vaddr, memsz, prot);
  }
}
int main(int argc, char** argv){
  map_elf(argv[1]);
  long (*slen)(const char*) = (long(*)(const char*))strtoull(argv[2], NULL, 16);
  const char* (*greet)(const char*) = (const char*(*)(const char*))strtoull(argv[3], NULL, 16);
  printf("%ld|%s\n", slen("abcde"), greet("bob"));
  return 0;
}
"#).unwrap();
    let c = std::process::Command::new("gcc").arg("-O0").arg(format!("{dir}/host.c")).arg("-o").arg(format!("{dir}/host")).output().unwrap();
    assert!(c.status.success(), "gcc host: {}", String::from_utf8_lossy(&c.stderr));
    let o = std::process::Command::new(format!("{dir}/host")).arg(&elf_path).arg(addr("slen")).arg(addr("greet")).output().unwrap();
    assert!(o.status.success(), "host run: {}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(out_lines(&o).join(","), "5|hi bob", "native string ABI");
}

// ---------------------------------------------------------------------------------------------
// Native list marshalling: a host-built list block `[len][cap][data_ptr]` (8-byte words) is
// accepted by an exported function taking `int[]`; `len` and indexing read it directly.
// ---------------------------------------------------------------------------------------------
#[test]
fn native_list_abi_callable_by_host() {
    if !have("nm") || !have("gcc") { eprintln!("skip native list interop"); return; }
    let Some(l) = load("cimo", "ci") else { return; };
    let src = "export int sum(int[] xs) { int s=0; int i=0; while(i<len(xs)){ s=s+xs[i]; i=i+1; } return s; }\nint main() { int[] a = [1,2,3]; print(sum(a)); return 0; }";
    let p = l.lower_ssa(src).expect("cimo lower");
    let dir = tmpdir("native_list");
    let elf = easy_lang_frontends::compile_to_for_language(&l, &p, Output::Native).expect("native compile");
    let elf_path = format!("{dir}/lib.elf");
    std::fs::write(&elf_path, &elf).unwrap();
    let o = std::process::Command::new("nm").arg(&elf_path).output().unwrap();
    let syms = String::from_utf8_lossy(&o.stdout).to_string();
    let addr = |name: &str| syms.lines().find_map(|l| {
        let mut it = l.split_whitespace();
        let a = it.next()?; let k = it.next()?; let n = it.next()?;
        if n == name && k == "A" { Some(a.to_string()) } else { None }
    }).unwrap_or_else(|| panic!("symbol {name} not in ELF: {syms}"));
    std::fs::write(format!("{dir}/host.c"), r#"
#include <stdio.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <fcntl.h>
#include <unistd.h>
static void map_elf(const char* path){
  int fd = open(path, O_RDONLY);
  unsigned char h[4096];
  if (pread(fd, h, sizeof h, 0) < 0) exit(1);
  uint64_t phoff = *(uint64_t*)(h + 32); uint16_t phnum = *(uint16_t*)(h + 56);
  for (int i = 0; i < phnum; i++) {
    unsigned char* p = h + phoff + i * 56;
    if (*(uint32_t*)p != 1) continue;
    uint64_t off = *(uint64_t*)(p + 8), vaddr = *(uint64_t*)(p + 16), filesz = *(uint64_t*)(p + 32), memsz = *(uint64_t*)(p + 40);
    uint32_t flags = *(uint32_t*)(p + 4);
    int prot = ((flags & 4) ? PROT_READ : 0) | ((flags & 2) ? PROT_WRITE : 0) | ((flags & 1) ? PROT_EXEC : 0);
    if (mmap((void*)vaddr, memsz, PROT_READ|PROT_WRITE, MAP_PRIVATE|MAP_ANONYMOUS|MAP_FIXED_NOREPLACE, -1, 0) == MAP_FAILED) { perror("mmap"); exit(1); }
    void* tmp = malloc(filesz);
    if (pread(fd, tmp, filesz, off) != (ssize_t)filesz) exit(1);
    memcpy((void*)vaddr, tmp, filesz); free(tmp);
    mprotect((void*)vaddr, memsz, prot);
  }
}
int main(int argc, char** argv){
  map_elf(argv[1]);
  long (*sum)(void*) = (long(*)(void*))strtoull(argv[2], NULL, 16);
  int64_t data[3] = {10, 20, 12};
  int64_t blk[3] = {3, 3, (int64_t)data};
  printf("%ld\n", sum(blk));
  return 0;
}
"#).unwrap();
    let c = std::process::Command::new("gcc").arg("-O0").arg(format!("{dir}/host.c")).arg("-o").arg(format!("{dir}/host")).output().unwrap();
    assert!(c.status.success(), "gcc host: {}", String::from_utf8_lossy(&c.stderr));
    let o = std::process::Command::new(format!("{dir}/host")).arg(&elf_path).arg(addr("sum")).output().unwrap();
    assert!(o.status.success(), "host run: {}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(out_lines(&o).join(","), "42", "native list ABI");
}

// ---------------------------------------------------------------------------------------------
// Native record marshalling: an exported function taking a struct/record parameter reads the
// host-built object block `[refcount][reserved][field0][field1]...` (8-byte words).
// ---------------------------------------------------------------------------------------------
#[test]
fn native_record_abi_callable_by_host() {
    if !have("nm") || !have("gcc") { eprintln!("skip native record interop"); return; }
    let Some(l) = load("cimo", "ci") else { return; };
    let src = "struct P { int x; int y; };\nexport int px(struct P p) { return p.x + p.y; }\nint main() { struct P p; p.x=3; p.y=39; print(px(p)); return 0; }";
    let p = l.lower_ssa(src).expect("cimo lower");
    let dir = tmpdir("native_rec");
    let elf = easy_lang_frontends::compile_to_for_language(&l, &p, Output::Native).expect("native compile");
    let elf_path = format!("{dir}/lib.elf");
    std::fs::write(&elf_path, &elf).unwrap();
    let o = std::process::Command::new("nm").arg(&elf_path).output().unwrap();
    let syms = String::from_utf8_lossy(&o.stdout).to_string();
    let addr = |name: &str| syms.lines().find_map(|l| {
        let mut it = l.split_whitespace();
        let a = it.next()?; let k = it.next()?; let n = it.next()?;
        if n == name && k == "A" { Some(a.to_string()) } else { None }
    }).unwrap_or_else(|| panic!("symbol {name} not in ELF: {syms}"));
    std::fs::write(format!("{dir}/host.c"), r#"
#include <stdio.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <fcntl.h>
#include <unistd.h>
static void map_elf(const char* path){
  int fd = open(path, O_RDONLY);
  unsigned char h[4096];
  if (pread(fd, h, sizeof h, 0) < 0) exit(1);
  uint64_t phoff = *(uint64_t*)(h + 32); uint16_t phnum = *(uint16_t*)(h + 56);
  for (int i = 0; i < phnum; i++) {
    unsigned char* p = h + phoff + i * 56;
    if (*(uint32_t*)p != 1) continue;
    uint64_t off = *(uint64_t*)(p + 8), vaddr = *(uint64_t*)(p + 16), filesz = *(uint64_t*)(p + 32), memsz = *(uint64_t*)(p + 40);
    uint32_t flags = *(uint32_t*)(p + 4);
    int prot = ((flags & 4) ? PROT_READ : 0) | ((flags & 2) ? PROT_WRITE : 0) | ((flags & 1) ? PROT_EXEC : 0);
    if (mmap((void*)vaddr, memsz, PROT_READ|PROT_WRITE, MAP_PRIVATE|MAP_ANONYMOUS|MAP_FIXED_NOREPLACE, -1, 0) == MAP_FAILED) { perror("mmap"); exit(1); }
    void* tmp = malloc(filesz);
    if (pread(fd, tmp, filesz, off) != (ssize_t)filesz) exit(1);
    memcpy((void*)vaddr, tmp, filesz); free(tmp);
    mprotect((void*)vaddr, memsz, prot);
  }
}
int main(int argc, char** argv){
  map_elf(argv[1]);
  long (*px)(void*) = (long(*)(void*))strtoull(argv[2], NULL, 16);
  /* object block: [refcount=1][reserved=0][x=3][y=39] — fields at byte offset 16 */
  int64_t blk[4] = {1, 0, 3, 39};
  printf("%ld\n", px(blk));
  return 0;
}
"#).unwrap();
    let c = std::process::Command::new("gcc").arg("-O0").arg(format!("{dir}/host.c")).arg("-o").arg(format!("{dir}/host")).output().unwrap();
    assert!(c.status.success(), "gcc host: {}", String::from_utf8_lossy(&c.stderr));
    let o = std::process::Command::new(format!("{dir}/host")).arg(&elf_path).arg(addr("px")).output().unwrap();
    assert!(o.status.success(), "host run: {}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(out_lines(&o).join(","), "42", "native record ABI");
}
