//! Differential tests: new syntax features checked against the REAL reference language toolchains
//! (javac+java, mcs+mono, node, erlc+erl, g++). Each case runs the same program through our
//! demo frontend -> interpreter AND through the real compiler, comparing stdout.
use easy_lang_frontends::plugin::Language;

fn load(name: &str, ext: &str) -> Option<easy_lang_frontends::wasm::WasmLangPlugin> {
    let bytes = std::fs::read(format!("/root/easy-lang-frontend-demos/target/wasm32-unknown-unknown/release/{}.wasm", name)).ok()?;
    easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, name, ext, easy_lang_frontends::managed::GcPolicy::MarkSweep).ok()
}
fn have(cmd: &str) -> bool {
    std::process::Command::new("sh").arg("-c").arg(format!("command -v {} >/dev/null 2>&1", cmd)).status().map(|s| s.success()).unwrap_or(false)
}
fn tmpdir(tag: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let d = format!("/tmp/demo_sdiff_{tag}_{}_{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed));
    let _ = std::fs::remove_dir_all(&d); std::fs::create_dir_all(&d).unwrap(); d
}
fn norm(s: &str) -> Vec<String> {
    s.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty() && !l.starts_with("Erlang") && !l.starts_with("Eshell")).collect()
}

#[test]
fn jamo_overload_generic_list_annotation_vs_javac() {
    if !have("javac") || !have("java") { eprintln!("skip jamo diff: no javac"); return; }
    let Some(l) = load("jamo", "java") else { return; };
    let cases: &[(&str, &str)] = &[
        // overloaded static methods by arity
        ("class P { static int f(int a) { return a; } static int f(int a, int b) { return a+b; } static void main() { System.out.println(f(1) + f(2,3)); } }",
         "class P { static int f(int a) { return a; } static int f(int a, int b) { return a+b; } public static void main(String[] x) { System.out.println(f(1) + f(2,3)); } }"),
        // generic List<Integer> with ArrayList + size()
        ("class P { static void main() { java.util.List<Integer> xs = new java.util.ArrayList<Integer>(); xs.add(1); xs.add(2); System.out.println(xs.size()); } }",
         "import java.util.*; class P { public static void main(String[] a) { List<Integer> xs = new ArrayList<Integer>(); xs.add(1); xs.add(2); System.out.println(xs.size()); } }"),
        // annotation on a method is ignored
        ("class P { @Override public String toString() { return \"x\"; } static void main() { System.out.println(42); } }",
         "class P { @Override public String toString() { return \"x\"; } public static void main(String[] a) { System.out.println(42); } }"),
    ];
    for (i, (ours, real)) in cases.iter().enumerate() {
        let p = l.lower_ssa(ours).expect("jamo lower");
        let mine = easy_lang_frontends::ssa::Interp::run_program(&p).expect("interp");
        let dir = tmpdir("jamo");
        let jf = format!("{dir}/P.java");
        std::fs::write(&jf, real).unwrap();
        let c = std::process::Command::new("javac").arg("-d").arg(&dir).arg(&jf).output().unwrap();
        assert!(c.status.success(), "javac: {}{}", String::from_utf8_lossy(&c.stdout), String::from_utf8_lossy(&c.stderr));
        let o = std::process::Command::new("java").arg("-cp").arg(&dir).arg("P").output().unwrap();
        let theirs = norm(&String::from_utf8_lossy(&o.stdout));
        assert_eq!(mine, theirs, "jamo case {i}: our output != javac+java\nours:  {ours}\nreal:  {real}");
    }
}

#[test]
fn js_array_methods_vs_node() {
    if !have("node") { return; }
    let Some(l) = load("jsomo", "js") else { return; };
    let cases: &[(&str, &str)] = &[
        ("function main() { const xs = [1,2,3]; const ys = xs.map(x => x * 2); console.log(ys.join(',')); }",
         "const xs = [1,2,3]; const ys = xs.map(x => x * 2); console.log(ys.join(','));"),
        ("function main() { const xs = [1,2,3,4]; const ys = xs.filter(x => x > 2); console.log(ys.join(',')); }",
         "const xs = [1,2,3,4]; const ys = xs.filter(x => x > 2); console.log(ys.join(','));"),
        ("function main() { const s = 'a,b,c'; const p = s.split(','); console.log(p.length); }",
         "const s = 'a,b,c'; const p = s.split(','); console.log(p.length);"),
    ];
    for (i, (ours, real)) in cases.iter().enumerate() {
        let p = l.lower_ssa(ours).expect("jsomo lower");
        let mine = easy_lang_frontends::ssa::Interp::run_program(&p).expect("interp");
        let dir = tmpdir("js");
        let f = format!("{dir}/a.js");
        std::fs::write(&f, real).unwrap();
        let o = std::process::Command::new("node").arg(&f).output().unwrap();
        let theirs = norm(&String::from_utf8_lossy(&o.stdout));
        assert_eq!(mine, theirs, "js case {i}: our output != node");
    }
}

#[test]
fn erlang_receive_record_vs_erlc() {
    if !have("erl") || !have("erlc") { eprintln!("skip erlang diff: no toolchain"); return; }
    let Some(l) = load("eramo", "erl") else { return; };
    let cases: &[(&str, &str)] = &[
        ("-module(d).\n-record(p, {x = 1, y = 2}).\nmain() -> R = #p{x = 10}, io:format(\"~p\", [R#p.x + R#p.y]).",
         "-module(m).\n-record(p, {x = 1, y = 2}).\nmain() -> R = #p{x = 10}, io:format(\"~p~n\", [R#p.x + R#p.y]).\n"),
        ("-module(d).\nmain() -> self() ! hello, receive hello -> io:format(\"~p\", [1]) end.",
         "-module(m).\nmain() -> self() ! hello, receive hello -> io:format(\"~p~n\", [1]) end.\n"),
    ];
    for (i, (ours, real)) in cases.iter().enumerate() {
        let p = l.lower_ssa(ours).expect("eramo lower");
        let mine = easy_lang_frontends::ssa::Interp::run_program(&p).expect("interp");
        let dir = tmpdir("erl");
        let f = format!("{dir}/m.erl");
        let mut real_full = String::from(*real);
        real_full = real_full.replace("main()", "\nmain()");
        real_full = real_full.replace("-module(m).", "-module(m).\n-export([main/0]).");
        std::fs::write(&f, real_full).unwrap();
        let c = std::process::Command::new("erlc").arg("-o").arg(&dir).arg(&f).output().unwrap();
        if !c.status.success() { eprintln!("skip erl case {i}: erlc failed: {}", String::from_utf8_lossy(&c.stderr)); continue; }
        let o = std::process::Command::new("erl").args(["-noshell", "-pa", &dir, "-s", "m", "main", "-s", "init", "stop"]).output().unwrap();
        let theirs = norm(&String::from_utf8_lossy(&o.stdout));
        assert_eq!(mine, theirs, "erlang case {i}: our output != erlc+erl");
    }
}

#[test]
fn cpp_namespace_enum_vector_vs_gpp() {
    if !have("g++") { eprintln!("skip cpp diff: no g++"); return; }
    let Some(l) = load("cimo", "ci") else { return; };
    let cases: &[(&str, &str)] = &[
        ("int main() { std::vector<int> v = {1,2,3}; int s=0; for (int x : v) { s += x; } print(s); return 0; }",
         "#include <vector>\n#include <cstdio>\nint main() { std::vector<int> v = {1,2,3}; int s=0; for (int x : v) { s += x; } printf(\"%d\\n\", s); return 0; }"),
        ("enum Color { RED, GREEN, BLUE };\nint main() { print(GREEN); return 0; }",
         "#include <cstdio>\nenum Color { RED, GREEN, BLUE };\nint main() { printf(\"%d\\n\", GREEN); return 0; }"),
        ("namespace ns { int add(int a, int b) { return a + b; } }\nint main() { print(ns::add(20, 22)); return 0; }",
         "#include <cstdio>\nnamespace ns { int add(int a, int b) { return a + b; } }\nint main() { printf(\"%d\\n\", ns::add(20, 22)); return 0; }"),
    ];
    for (i, (ours, real)) in cases.iter().enumerate() {
        let p = l.lower_ssa(ours).expect("cimo lower");
        let mine = easy_lang_frontends::ssa::Interp::run_program(&p).expect("interp");
        let dir = tmpdir("cpp");
        let cf = format!("{dir}/a.cpp");
        let binf = format!("{dir}/a.out");
        std::fs::write(&cf, real).unwrap();
        let c = std::process::Command::new("g++").arg("-std=c++17").arg(&cf).arg("-o").arg(&binf).output().unwrap();
        if !c.status.success() { eprintln!("skip cpp case {i}: g++ failed: {}", String::from_utf8_lossy(&c.stderr)); continue; }
        let o = std::process::Command::new(&binf).output().unwrap();
        let theirs = norm(&String::from_utf8_lossy(&o.stdout));
        assert_eq!(mine, theirs, "cimo case {i}: our output != g++");
    }
}
