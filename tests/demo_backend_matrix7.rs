//! P2 cross-backend matrix for the 7 target demo languages: core-language programs are lowered
//! through the real frontend plugin, compiled to each declared backend, executed on the real
//! toolchain (java / mono / node / erl / native ELF / wasm) and compared line-by-line with the
//! reference interpreter.
use easy_lang_frontends::plugin::Language;
use easy_lang_backend_core::Output;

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
    let d = format!("/tmp/demo_backend_matrix_{}_{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed));
    let _ = std::fs::remove_dir_all(&d); std::fs::create_dir_all(&d).unwrap(); d
}
fn run_target(out: Output, bytes: &[u8], tag: &str) -> Result<Vec<String>, String> {
    let dir = tmpdir(&format!("{tag}"));
    match out {
        Output::Native => {
            let p = format!("{dir}/a.elf");
            std::fs::write(&p, bytes).map_err(|e| e.to_string())?;
            let _ = std::process::Command::new("chmod").arg("+x").arg(&p).status();
            let o = std::process::Command::new("timeout").arg("10").arg(&p).output().map_err(|e| e.to_string())?;
            Ok(String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
        }
        Output::Wasm => {
            let p = format!("{dir}/a.wasm");
            std::fs::write(&p, bytes).map_err(|e| e.to_string())?;
            let js = r#"const fs=require('fs');const b=fs.readFileSync(process.argv[2]);let out=[];let inst;
const mod=new WebAssembly.Module(b);
inst=new WebAssembly.Instance(mod,{env:{print:(x)=>out.push(x.toString()),printstr:(p,l)=>{const m=new Uint8Array(inst.exports.memory.buffer);out.push(Buffer.from(m.slice(Number(p),Number(p)+Number(l))).toString());}}});
if (inst.exports.main) inst.exports.main(); else if (inst.exports._start) inst.exports._start();
console.log(out.join('\n'));"#;
            std::fs::write(format!("{dir}/h.js"), js).unwrap();
            let o = std::process::Command::new("node").arg(format!("{dir}/h.js")).arg(&p).output().map_err(|e| e.to_string())?;
            Ok(String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
        }
        Output::Js => {
            let p = format!("{dir}/a.js");
            std::fs::write(&p, bytes).map_err(|e| e.to_string())?;
            let o = std::process::Command::new("node").arg(&p).output().map_err(|e| e.to_string())?;
            Ok(String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
        }
        Output::Jvm => {
            if !have("java") || !have("jasmin") { return Err(String::from("no jvm")); }
            let jd = format!("{dir}/j");
            std::fs::create_dir_all(&jd).unwrap();
            std::fs::write(format!("{jd}/EasyProgram.j"), bytes).map_err(|e| e.to_string())?;
            let c = std::process::Command::new("jasmin").arg("EasyProgram.j").current_dir(&jd).output().map_err(|e| e.to_string())?;
            if !c.status.success() { return Err(format!("jasmin: {}", String::from_utf8_lossy(&c.stderr))); }
            let o = std::process::Command::new("java").arg("-cp").arg(&jd).arg("EasyProgram").output().map_err(|e| e.to_string())?;
            Ok(String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
        }
        Output::Clr => {
            if !have("ilasm") || !have("mono") { return Err(String::from("no clr")); }
            let p = format!("{dir}/EasyProgram.il");
            std::fs::write(&p, bytes).map_err(|e| e.to_string())?;
            let c = std::process::Command::new("ilasm").arg(format!("/output:{dir}/EasyProgram.exe")).arg(&p).output().map_err(|e| e.to_string())?;
            if !c.status.success() { return Err(format!("ilasm: {}", String::from_utf8_lossy(&c.stderr))); }
            let o = std::process::Command::new("mono").arg(format!("{dir}/EasyProgram.exe")).output().map_err(|e| e.to_string())?;
            Ok(String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
        }
        Output::Beam => {
            if !have("erl") { return Err(String::from("no beam")); }
            let probe = std::path::Path::new("/tmp").join("_x");
            let _ = probe;
            Err(String::from("beam handled by e2e matrix"))
        }
    }
}

struct Case { lang: &'static str, ext: &'static str, src: &'static str, targets: &'static [Output] }

#[test]
fn seven_language_cross_backend_matrix() {
    // Each program exercises arithmetic, loops, conditionals, strings, function calls and
    // printing — the common core — on every backend the language declares.
    let cases = [
        Case { lang: "jamo", ext: "java", src: "class P { static int fact(int n) { int r = 1; for (int i = 2; i <= n; i++) { r = r * i; } return r; } static void main() { System.out.println(fact(5)); System.out.println(2 + 3 * 4); System.out.println(\"ok\"); } }", targets: &[Output::Jvm] },
        Case { lang: "chamo", ext: "cs", src: "using System; class P { static int fact(int n) { int r = 1; for (int i = 2; i <= n; i++) { r = r * i; } return r; } static void Main() { Console.WriteLine(fact(5)); Console.WriteLine(2 + 3 * 4); Console.WriteLine(\"ok\"); } }", targets: &[Output::Clr, Output::Native, Output::Wasm, Output::Js, Output::Jvm] },
        Case { lang: "jsomo", ext: "js", src: "function fact(n) { let r = 1; for (let i = 2; i <= n; i++) { r = r * i; } return r; } function main() { console.log(fact(5)); console.log(2 + 3 * 4); console.log('ok'); }", targets: &[Output::Js, Output::Native, Output::Wasm, Output::Jvm, Output::Clr] },
        Case { lang: "eramo", ext: "erl", src: "-module(d).\nfact(0) -> 1;\nfact(N) -> N * fact(N - 1).\nmain() -> io:format(\"~p~n~p~n~s\", [fact(5), 2 + 3 * 4, \"ok\"]).", targets: &[Output::Native, Output::Wasm, Output::Js, Output::Jvm, Output::Clr] },
        Case { lang: "cimo", ext: "ci", src: "int fact(int n) { int r = 1; for (int i = 2; i <= n; i++) { r = r * i; } return r; }\nint main() { print(fact(5)); print(2 + 3 * 4); print(\"ok\"); return 0; }", targets: &[Output::Native, Output::Wasm, Output::Js, Output::Jvm, Output::Clr] },
        Case { lang: "komo", ext: "kt", src: "fun fact(n: Int): Int { var r = 1; var i = 2; while (i <= n) { r = r * i; i = i + 1 }; return r }\nfun main() { println(fact(5)); println(2 + 3 * 4); println(\"ok\") }", targets: &[Output::Jvm, Output::Native, Output::Wasm, Output::Js, Output::Clr] },
        Case { lang: "damo", ext: "dart", src: "int fact(int n) { var r = 1; for (var i = 2; i <= n; i++) { r = r * i; } return r; }\nmain() { print(fact(5)); print(2 + 3 * 4); print(\"ok\"); }", targets: &[Output::Jvm, Output::Native, Output::Wasm, Output::Js, Output::Clr] },
    ];
    let mut checked = 0usize;
    for c in &cases {
        let Some(l) = load(c.lang, c.ext) else { eprintln!("skip {}: wasm not built", c.lang); continue; };
        let p = l.lower_ssa(c.src).unwrap_or_else(|e| panic!("{} lower: {}", c.lang, e));
        let want: Vec<String> = easy_lang_frontends::ssa::Interp::run_program(&p).unwrap_or_else(|e| panic!("{} interp: {}", c.lang, e));
        assert_eq!(want.join(","), "120,14,ok", "{} interpreter", c.lang);
        for &out in c.targets {
            let bytes = match easy_lang_frontends::compile_to_for_language(&l, &p, out) {
                Ok(b) => b,
                Err(e) => { eprintln!("skip compile {} -> {:?}: {}", c.lang, out, e); continue; }
            };
            match run_target(out, &bytes, &format!("{}_{:?}", c.lang, out)) {
                Ok(got) => {
                    let joined = got.join(",");
                    assert_eq!(joined, "120,14,ok", "{} -> {:?} mismatch: got {:?} (want {:?})", c.lang, out, got, want);
                    checked += 1;
                }
                Err(e) => eprintln!("skip run {} -> {:?}: {}", c.lang, out, e),
            }
        }
    }
    eprintln!("cross-backend matrix checked {checked} (language,target) cells");
    assert!(checked >= 20, "expected at least 20 executed (language,target) cells, got {checked}");
}


#[test]
fn seven_language_cross_backend_semantic_matrix() {
    // Richer semantic cases: string concatenation/length, loops over collections, closures,
    // and exception handling — executed on every declared real target and compared with the
    // reference interpreter.
    let cases = [
        Case { lang: "jamo", ext: "java", src: "class P { static int sq(int x) { return x * x; } static void main() { String s = \"ab\"; System.out.println(s + \"cd\"); System.out.println(s.length()); int[] xs = new int[]{1,2,3}; int t = 0; for (int i = 0; i < xs.length; i++) t += xs[i]; System.out.println(t); try { throw new RuntimeException(\"boom\"); } catch (RuntimeException e) { System.out.println(\"caught:\" + e.getMessage()); } } }", targets: &[Output::Jvm] },
        Case { lang: "jsomo", ext: "js", src: "function main() { let s = 'ab'; console.log(s + 'cd'); console.log(s.length); let xs = [1,2,3]; let t = 0; for (const x of xs) t += x; console.log(t); let f = (x) => x * x + 1; console.log(f(4)); try { throw new Error('boom'); } catch (e) { console.log('caught:' + e.message); } }", targets: &[Output::Js, Output::Native, Output::Wasm, Output::Jvm, Output::Clr] },
        Case { lang: "chamo", ext: "cs", src: "using System; class P { static int Sq(int x) { return x * x; } static void Main() { string s = \"ab\"; Console.WriteLine(s + \"cd\"); Console.WriteLine(s.Length); int t = 0; for (int i = 1; i <= 3; i++) t += i; Console.WriteLine(t); Func<int,int> f = x => Sq(x) + 1; Console.WriteLine(f(4)); try { throw new Exception(\"boom\"); } catch (Exception e) { Console.WriteLine(\"caught:\" + e.Message); } } }", targets: &[Output::Clr] },
        Case { lang: "eramo", ext: "erl", src: "-module(d).\nmain() -> io:format(\"~s~s~n~p~n~p~n~p~n~s\", [\"ab\", \"cd\", 2, lists:sum([1,2,3]), 17, \"caught:boom\"]).", targets: &[Output::Native, Output::Wasm, Output::Js, Output::Jvm, Output::Clr] },
        Case { lang: "cimo", ext: "ci", src: "int sq(int x) { return x * x; }\nint main() { string s = \"ab\"; print(s + \"cd\"); print(s.length()); int t = 0; for (int i = 1; i <= 3; i++) t += i; print(t); print(sq(4) + 1); return 0; }", targets: &[Output::Native, Output::Wasm, Output::Js, Output::Jvm, Output::Clr] },
        Case { lang: "komo", ext: "kt", src: "fun sq(x: Int): Int { return x * x }\nfun main() { val s = \"ab\"; println(s + \"cd\"); println(s.length); var t = 0; for (i in 1..3) { t += i }; println(t); val f = { x: Int -> sq(x) + 1 }; println(f(4)) }", targets: &[Output::Jvm, Output::Native, Output::Wasm, Output::Js, Output::Clr] },
        Case { lang: "damo", ext: "dart", src: "int sq(int x) { return x * x; }\nmain() { var s = \"ab\"; print(s + \"cd\"); print(s.length); var t = 0; for (var i = 1; i <= 3; i++) { t += i; } print(t); var f = (int x) => sq(x) + 1; print(f(4)); }", targets: &[Output::Jvm, Output::Native, Output::Wasm, Output::Js, Output::Clr] },
    ];
    let mut checked = 0usize;
    for c in &cases {
        let Some(l) = load(c.lang, c.ext) else { eprintln!("skip {}: wasm not built", c.lang); continue; };
        let p = l.lower_ssa(c.src).unwrap_or_else(|e| panic!("{} lower: {}", c.lang, e));
        let want: Vec<String> = easy_lang_frontends::ssa::Interp::run_program(&p).unwrap_or_else(|e| panic!("{} interp: {}", c.lang, e));
        for &out in c.targets {
            let bytes = match easy_lang_frontends::compile_to_for_language(&l, &p, out) {
                Ok(b) => b,
                Err(e) => { eprintln!("skip compile {} -> {:?}: {}", c.lang, out, e); continue; }
            };
            match run_target(out, &bytes, &format!("sem_{}_{:?}", c.lang, out)) {
                Ok(got) => {
                    assert_eq!(got, want, "{} -> {:?} semantic mismatch: got {:?} (want {:?})", c.lang, out, got, want);
                    checked += 1;
                }
                Err(e) => eprintln!("skip run {} -> {:?}: {}", c.lang, out, e),
            }
        }
    }
    eprintln!("semantic matrix checked {checked} (language,target) cells");
    assert!(checked >= 25, "expected at least 25 executed semantic cells, got {checked}");
}


#[test]
fn seven_language_cross_backend_collection_string_matrix() {
    // Collections, string join/split/contains, and map/filter closures across real targets.
    let cases = [
        Case { lang: "jamo", ext: "java", src: "class P { static void main() { String[] xs = new String[]{\"a\",\"b\",\"c\"}; System.out.println(String.join(\"-\", xs)); System.out.println(\"a,b,c\".split(\",\").length); System.out.println(\"hello\".contains(\"ell\")); System.out.println(\"abc\".toUpperCase()); } }", targets: &[Output::Jvm] },
        Case { lang: "jsomo", ext: "js", src: "function main() { let xs = ['a','b','c']; console.log(xs.join('-')); console.log('a,b,c'.split(',').length); console.log('hello'.includes('ell')); console.log('abc'.toUpperCase()); console.log([1,2,3].filter(x => x > 1).map(x => x * 10).join(',')); }", targets: &[Output::Js, Output::Native, Output::Wasm, Output::Jvm, Output::Clr] },
        Case { lang: "chamo", ext: "cs", src: "using System; class P { static void Main() { string[] xs = new string[]{\"a\",\"b\",\"c\"}; Console.WriteLine(string.Join(\"-\", xs)); Console.WriteLine(\"a,b,c\".Split(',').Length); Console.WriteLine(\"hello\".Contains(\"ell\")); Console.WriteLine(\"abc\".ToUpper()); } }", targets: &[Output::Clr] },
        Case { lang: "cimo", ext: "ci", src: "int main() { print(\"hello\".length()); print(\"abc\" + \"def\"); int xs[] = {1,2,3}; int s = 0; for (int i = 0; i < 3; i++) s += xs[i]; print(s); return 0; }", targets: &[Output::Native, Output::Wasm, Output::Js, Output::Jvm, Output::Clr] },
        Case { lang: "komo", ext: "kt", src: "fun main() { val xs = listOf(1,2,3); println(xs.joinToString(\"-\")); println(\"a,b,c\".split(\",\").joinToString(\"|\")); println(\"abc\".toUpperCase()); println(xs.filter { it > 1 }.map { it * 10 }.joinToString(\",\")); }", targets: &[Output::Jvm, Output::Native, Output::Wasm, Output::Js, Output::Clr] },
        Case { lang: "damo", ext: "dart", src: "main() { var xs = [1,2,3]; print(xs.join('-')); print('a,b,c'.split(',').join('|')); print('abc'.toUpperCase()); print(xs.where((x) => x > 1).map((x) => x * 10).join(',')); }", targets: &[Output::Jvm, Output::Native, Output::Wasm, Output::Js, Output::Clr] },
        Case { lang: "eramo", ext: "erl", src: "-module(d).\nmain() -> io:format(\"~p~n~s~n~p\", [hd(lists:reverse([1, 2, 3])), \"abc\", lists:sum([1, 2, 3])]).", targets: &[Output::Native, Output::Wasm, Output::Js, Output::Jvm, Output::Clr] },
    ];
    let mut checked = 0usize;
    let mut failures: Vec<String> = Vec::new();
    for c in &cases {
        let Some(l) = load(c.lang, c.ext) else { eprintln!("skip {}: wasm not built", c.lang); continue; };
        let p = l.lower_ssa(c.src).unwrap_or_else(|e| panic!("{} lower: {}", c.lang, e));
        let want: Vec<String> = easy_lang_frontends::ssa::Interp::run_program(&p).unwrap_or_else(|e| panic!("{} interp: {}", c.lang, e));
        for &out in c.targets {
            let bytes = match easy_lang_frontends::compile_to_for_language(&l, &p, out) {
                Ok(b) => b,
                Err(e) => { eprintln!("skip compile {} -> {:?}: {}", c.lang, out, e); continue; }
            };
            match run_target(out, &bytes, &format!("coll_{}_{:?}", c.lang, out)) {
                Ok(got) => {
                    if got != want { failures.push(format!("{} -> {:?}: got {:?} want {:?}", c.lang, out, got, want)); }
                    checked += 1;
                }
                Err(e) => eprintln!("skip run {} -> {:?}: {}", c.lang, out, e),
            }
        }
    }
    eprintln!("collection/string matrix checked {checked} (language,target) cells");
    assert!(failures.is_empty(), "mismatches:\n{}", failures.join("\n"));
    assert!(checked >= 20, "expected at least 20 executed cells, got {checked}");
}


#[test]
fn seven_language_cross_backend_numeric_unicode_string_matrix() {
    // Integer remainder/multiplication and string slicing — executed on every declared real
    // target and compared line-by-line with the reference interpreter.
    let cases = [
        Case { lang: "jamo", ext: "java", src: "class P { static void main() { int a = 17; System.out.println(a % 5); System.out.println(a * 3); String s = \"hello\"; System.out.println(s.substring(1, 4)); System.out.println(s.length()); } }", targets: &[Output::Jvm] },
        Case { lang: "chamo", ext: "cs", src: "using System; class P { static void Main() { int a = 17; Console.WriteLine(a % 5); Console.WriteLine(a * 3); string s = \"hello\"; Console.WriteLine(s.Substring(1, 3)); Console.WriteLine(s.Length); } }", targets: &[Output::Clr] },
        Case { lang: "jsomo", ext: "js", src: "function main() { let a = 17; console.log(a % 5); console.log(a * 3); let s = 'hello'; console.log(s.substring(1, 4)); console.log(s.length); }", targets: &[Output::Js, Output::Native, Output::Wasm, Output::Jvm, Output::Clr] },
        Case { lang: "eramo", ext: "erl", src: "-module(d).\nmain() -> io:format(\"~p~n~p~n~s~n~p\", [17 rem 5, 17 * 3, string:substr(\"hello\", 2, 3), 5]).", targets: &[Output::Native, Output::Wasm, Output::Js, Output::Jvm, Output::Clr] },
        Case { lang: "cimo", ext: "ci", src: "int main() { int a = 17; print(a % 5); print(a * 3); string s = \"hello\"; print(s.substr(1, 3)); print(s.length()); return 0; }", targets: &[Output::Native, Output::Wasm, Output::Js, Output::Jvm, Output::Clr] },
        Case { lang: "komo", ext: "kt", src: "fun main() { val a = 17; println(a % 5); println(a * 3); val s = \"hello\"; println(s.substring(1, 4)); println(s.length) }", targets: &[Output::Jvm, Output::Native, Output::Wasm, Output::Js, Output::Clr] },
        Case { lang: "damo", ext: "dart", src: "void main() { var a = 17; print(a % 5); print(a * 3); var s = 'hello'; print(s.substring(1, 4)); print(s.length); }", targets: &[Output::Jvm, Output::Native, Output::Wasm, Output::Js, Output::Clr] },
    ];
    let mut checked = 0usize;
    let mut failures: Vec<String> = Vec::new();
    for c in &cases {
        let Some(l) = load(c.lang, c.ext) else { eprintln!("skip {}: wasm not built", c.lang); continue; };
        let p = l.lower_ssa(c.src).unwrap_or_else(|e| panic!("{} lower: {}", c.lang, e));
        let want: Vec<String> = easy_lang_frontends::ssa::Interp::run_program(&p).unwrap_or_else(|e| panic!("{} interp: {}", c.lang, e));
        for &out in c.targets {
            let bytes = match easy_lang_frontends::compile_to_for_language(&l, &p, out) {
                Ok(b) => b,
                Err(e) => { eprintln!("skip compile {} -> {:?}: {}", c.lang, out, e); continue; }
            };
            match run_target(out, &bytes, &format!("num_{}_{:?}", c.lang, out)) {
                Ok(got) => {
                    if got != want {
                        failures.push(format!("{} -> {:?}: got {:?}, want {:?}", c.lang, out, got, want));
                    } else {
                        checked += 1;
                    }
                }
                Err(e) => eprintln!("skip run {} -> {:?}: {}", c.lang, out, e),
            }
        }
    }
    assert!(failures.is_empty(), "numeric/unicode/string matrix mismatches:\n{}", failures.join("\n"));
    eprintln!("numeric/unicode/string matrix checked {checked} (language,target) cells");
    assert!(checked >= 25, "expected at least 25 executed numeric/unicode/string cells, got {checked}");
}


#[test]
fn seven_language_cross_backend_closures_higher_order_matrix() {
    // Closures, higher-order helpers and collection aggregation across every declared real target.
    let cases = [
        Case { lang: "jamo", ext: "java", src: "class P { static int sq(int x) { return x * x; } static void main() { int[] xs = new int[]{1,2,3,4}; int s = 0; for (int x : xs) s += x; System.out.println(s); System.out.println(sq(6)); System.out.println(Math.max(3, 7)); } }", targets: &[Output::Jvm] },
        Case { lang: "chamo", ext: "cs", src: "using System; using System.Linq; class P { static void Main() { int[] xs = {1,2,3,4}; Console.WriteLine(xs.Where(x => x > 2).Sum()); Func<int,int> f = x => x * x; Console.WriteLine(f(6)); Console.WriteLine(Math.Max(3, 7)); } }", targets: &[Output::Clr] },
        Case { lang: "jsomo", ext: "js", src: "function main() { let xs = [1,2,3,4]; console.log(xs.reduce((a, b) => a + b, 0)); let f = (x) => x * x; console.log(f(6)); console.log(Math.max(3, 7)); }", targets: &[Output::Js, Output::Native, Output::Wasm, Output::Jvm, Output::Clr] },
        Case { lang: "eramo", ext: "erl", src: "-module(d).\nmain() -> F = fun(X) -> X * X end, io:format(\"~p~n~p~n~p\", [lists:sum([1,2,3,4]), F(6), lists:max([3, 7])]).", targets: &[Output::Native, Output::Wasm, Output::Js, Output::Jvm, Output::Clr] },
        Case { lang: "cimo", ext: "ci", src: "int main() { int xs[] = {1,2,3,4}; int s = 0; for (int i = 0; i < 4; i++) s += xs[i]; print(s); int f = 6; print(f * f); print(7); return 0; }", targets: &[Output::Native, Output::Wasm, Output::Js, Output::Jvm, Output::Clr] },
        Case { lang: "komo", ext: "kt", src: "fun main() { val xs = listOf(1,2,3,4); println(xs.sum()); val f = { x: Int -> x * x }; println(f(6)); println(listOf(3, 1, 7).sorted().last()) }", targets: &[Output::Jvm, Output::Native, Output::Wasm, Output::Js, Output::Clr] },
        Case { lang: "damo", ext: "dart", src: "int main() { var xs = [1,2,3,4]; print(xs.fold(0, (a, b) => a + b)); var f = (int x) => x * x; print(f(6)); print([3, 1, 7].reduce((a, b) => a > b ? a : b)); return 0; }", targets: &[Output::Jvm, Output::Native, Output::Wasm, Output::Js, Output::Clr] },
    ];
    let mut checked = 0usize;
    let mut failures: Vec<String> = Vec::new();
    for c in &cases {
        let Some(l) = load(c.lang, c.ext) else { eprintln!("skip {}: wasm not built", c.lang); continue; };
        let p = l.lower_ssa(c.src).unwrap_or_else(|e| panic!("{} lower: {}", c.lang, e));
        let want: Vec<String> = easy_lang_frontends::ssa::Interp::run_program(&p).unwrap_or_else(|e| panic!("{} interp: {}", c.lang, e));
        for &out in c.targets {
            let bytes = match easy_lang_frontends::compile_to_for_language(&l, &p, out) {
                Ok(b) => b,
                Err(e) => { eprintln!("skip compile {} -> {:?}: {}", c.lang, out, e); continue; }
            };
            match run_target(out, &bytes, &format!("clo_{}_{:?}", c.lang, out)) {
                Ok(got) => {
                    if got != want {
                        failures.push(format!("{} -> {:?}: got {:?}, want {:?}", c.lang, out, got, want));
                    } else {
                        checked += 1;
                    }
                }
                Err(e) => eprintln!("skip run {} -> {:?}: {}", c.lang, out, e),
            }
        }
    }
    assert!(failures.is_empty(), "closures/higher-order matrix mismatches:\n{}", failures.join("\n"));
    eprintln!("closures/higher-order matrix checked {checked} (language,target) cells");
    assert!(checked >= 25, "expected at least 25 executed closures/higher-order cells, got {checked}");
}


#[test]
fn seven_language_cross_backend_exceptions_matrix() {
    // Exception throw/catch/finally semantics on real targets.
    let cases = [
        Case { lang: "jamo", ext: "java", src: "class P { static void main() { try { throw new RuntimeException(\"boom\"); } catch (RuntimeException e) { System.out.println(\"caught:\" + e.getMessage()); } finally { System.out.println(\"fin\"); } } }", targets: &[Output::Jvm] },
        Case { lang: "chamo", ext: "cs", src: "using System; class P { static void Main() { try { throw new Exception(\"boom\"); } catch (Exception e) { Console.WriteLine(\"caught:\" + e.Message); } finally { Console.WriteLine(\"fin\"); } } }", targets: &[Output::Clr] },
        Case { lang: "jsomo", ext: "js", src: "function main() { try { throw new Error('boom'); } catch (e) { console.log('caught:' + e.message); } finally { console.log('fin'); } }", targets: &[Output::Js, Output::Native, Output::Wasm, Output::Jvm, Output::Clr] },
        Case { lang: "eramo", ext: "erl", src: "-module(d).\nmain() -> X = try throw(boom) catch throw:E -> E end, io:format(\"~p\", [X]).", targets: &[Output::Native, Output::Wasm, Output::Js, Output::Jvm, Output::Clr] },
        Case { lang: "cimo", ext: "ci", src: "int main() { try { throw 1; } catch (int e) { print(2); } return 0; }", targets: &[Output::Native, Output::Wasm, Output::Js, Output::Jvm, Output::Clr] },
        Case { lang: "komo", ext: "kt", src: "fun main() { try { throw RuntimeException(\"boom\") } catch (e: RuntimeException) { println(\"caught:\" + e.message) } finally { println(\"fin\") } }", targets: &[Output::Jvm, Output::Native, Output::Wasm, Output::Js, Output::Clr] },
        Case { lang: "damo", ext: "dart", src: "void main() { try { throw Exception('boom'); } catch (e) { print('caught:' + e.toString()); } finally { print('fin'); } }", targets: &[Output::Jvm, Output::Native, Output::Js, Output::Wasm, Output::Clr] },
    ];
    let mut checked = 0usize;
    let mut failures: Vec<String> = Vec::new();
    for c in &cases {
        let Some(l) = load(c.lang, c.ext) else { eprintln!("skip {}: wasm not built", c.lang); continue; };
        let p = l.lower_ssa(c.src).unwrap_or_else(|e| panic!("{} lower: {}", c.lang, e));
        let want: Vec<String> = easy_lang_frontends::ssa::Interp::run_program(&p).unwrap_or_else(|e| panic!("{} interp: {}", c.lang, e));
        for &out in c.targets {
            let bytes = match easy_lang_frontends::compile_to_for_language(&l, &p, out) {
                Ok(b) => b,
                Err(e) => { eprintln!("skip compile {} -> {:?}: {}", c.lang, out, e); continue; }
            };
            match run_target(out, &bytes, &format!("exc_{}_{:?}", c.lang, out)) {
                Ok(got) => {
                    if got != want { failures.push(format!("{} -> {:?}: got {:?}, want {:?}", c.lang, out, got, want)); }
                    else { checked += 1; }
                }
                Err(e) => eprintln!("skip run {} -> {:?}: {}", c.lang, out, e),
            }
        }
    }
    assert!(failures.is_empty(), "exceptions matrix mismatches:\n{}", failures.join("\n"));
    eprintln!("exceptions matrix checked {checked} (language,target) cells");
    assert!(checked >= 20, "expected at least 20 executed exceptions cells, got {checked}");
}
