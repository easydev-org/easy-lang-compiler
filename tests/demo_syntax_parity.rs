//! Syntax-parity coverage for the 5 demo languages: everyday constructs of each reference
//! language (loops, foreach, string/array properties, static library helpers, multi-clause
//! functions, case, format/stream printing) lower and evaluate to the reference result.
use easy_lang_frontends::plugin::Language;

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

fn run(lang: &str, ext: &str, src: &str) -> String {
    let l = load(lang, ext).unwrap_or_else(|| panic!("{lang}.wasm not built"));
    let p = l.lower_ssa(src).unwrap_or_else(|e| panic!("{lang} lower failed: {e}\n{src}"));
    easy_lang_frontends::ssa::Interp::run_program(&p).unwrap_or_else(|e| panic!("{lang} run failed: {e}\n{src}")).join(",")
}

#[test]
fn jamo_syntax_parity() {
    assert_eq!(run("jamo", "java", "int main(){ int s=0; for(int i=1;i<=10;i++){ s=s+i; } print(s); return 0; }"), "55");
    assert_eq!(run("jamo", "java", "int main(){ int[] a=[1,2,3]; int s=0; for(int x : a){ s=s+x; } print(s); return 0; }"), "6");
    assert_eq!(run("jamo", "java", "int main(){ int x=5; print(x > 3 ? 10 : 20); return 0; }"), "10");
    assert_eq!(run("jamo", "java", "int main(){ int x=2; switch(x){ case 1: print(10); break; case 2: print(20); break; default: print(0); } return 0; }"), "20");
    assert_eq!(run("jamo", "java", "int main(){ String a=\"x\"; String b=\"x\"; if (a.equals(b)) { print(1); } return 0; }"), "1");
    assert_eq!(run("jamo", "java", "int main(){ String s=\"abc\"; print(s.length()); print(s.substring(1,2)); return 0; }"), "3,b");
    assert_eq!(run("jamo", "java", "int main(){ print(Math.max(3, 5)); print(Math.abs(-4)); return 0; }"), "5,4");
    assert_eq!(run("jamo", "java", "int main(){ int x = Integer.parseInt(\"42\"); print(x + 1); return 0; }"), "43");
    // Java user generic class + invoked generic construction.
    assert_eq!(run("jamo", "java", "class Box<T> { T v; }\nint main() { Box<Integer> b = new Box<Integer>(); b.v = 42; print(b.v); return 0; }"), "42");
    // Overloaded static methods by arity.
    assert_eq!(run("jamo", "java", "class P { static int f(int a) { return a; } static int f(int a, int b) { return a+b; } static void main() { System.out.println(f(1) + f(2,3)); } }"), "6");
}

#[test]
fn chamo_syntax_parity() {
    assert_eq!(run("chamo", "cs", "class P { static void Main() { string[] n = {\"a\",\"b\"}; foreach (string s in n) { System.Console.WriteLine(s); } } }"), "a,b");
    assert_eq!(run("chamo", "cs", "class P { static void Main() { int[] n = {1,2,3}; int s = 0; foreach (int x in n) { s = s + x; } System.Console.WriteLine(s); } }"), "6");
    assert_eq!(run("chamo", "cs", "class P { static void Main() { System.Console.WriteLine(System.Math.Max(3, 5)); } }"), "5");
    assert_eq!(run("chamo", "cs", "class P { static void Main() { string s = \"abc\"; System.Console.WriteLine(s.Length); System.Console.WriteLine(s.ToUpper()); } }"), "3,ABC");
    // C# LINQ query expression + lambda; async Task<int> + .Result.
    assert_eq!(run("chamo", "cs", "using System; using System.Linq; class P { static void Main() { int[] xs = {1,2,3}; var q = from x in xs where x > 1 select x * 2; System.Console.WriteLine(q.Sum()); } }"), "10");
    assert_eq!(run("chamo", "cs", "using System.Threading.Tasks; class P { static async Task<int> f() { return 42; } static void Main() { System.Console.WriteLine(f().Result); } }"), "42");
}

#[test]
fn jsomo_syntax_parity() {
    assert_eq!(run("jsomo", "js", "function main() { let s = 0; for (let i = 1; i <= 10; i++) { s += i; } console.log(s); }"), "55");
    assert_eq!(run("jsomo", "js", "function main() { const xs = [1,2,3]; console.log(xs.length); }"), "3");
    assert_eq!(run("jsomo", "js", "function main() { const s = \"abc\"; console.log(s.length); console.log(s.toUpperCase()); }"), "3,ABC");
    assert_eq!(run("jsomo", "js", "function main() { const add = (a, b) => a + b; console.log(add(1, 2)); }"), "3");
    assert_eq!(run("jsomo", "js", "function main() { const x = 5; console.log(`x=${x}`); }"), "x=5");
    assert_eq!(run("jsomo", "js", "function main() { const xs = [1,2]; xs.push(3); console.log(xs.length); console.log(xs[2]); }"), "3,3");
    // Promise / async-await subset.
    assert_eq!(run("jsomo", "js", "async function main() { const x = await Promise.resolve(42); console.log(x); }"), "42");
    assert_eq!(run("jsomo", "js", "function main() { Promise.resolve(21).then(x => console.log(x * 2)); }"), "42");
}

#[test]
fn cimo_syntax_parity() {
    assert_eq!(run("cimo", "ci", "int main() { int s = 0; for (int i = 1; i <= 10; i++) { s += i; } print(s); return 0; }"), "55");
    assert_eq!(run("cimo", "ci", "int main() { printf(\"%d\\n\", 42); return 0; }"), "42\n");
    assert_eq!(run("cimo", "ci", "int main() { int s = 0; for (int i = 1; i <= 10; i++) { s += i; } printf(\"%d\\n\", s); return 0; }"), "55\n");
    assert_eq!(run("cimo", "ci", "int main() { std::cout << 42 << std::endl; return 0; }"), "42");
    assert_eq!(run("cimo", "ci", "int main() { double x = 3.5; double y = 2.0; print(x + y); return 0; }"), "5.5");
    assert_eq!(run("cimo", "ci", "int main() { std::string s = \"hi\"; print(s); return 0; }"), "hi");
    assert_eq!(run("cimo", "ci", "int main() { int a[3]; a[0]=1; a[1]=2; a[2]=3; print(a[0]+a[1]+a[2]); return 0; }"), "6");
    assert_eq!(run("cimo", "ci", "int main() { int x = 5; int* p = &x; print(*p); return 0; }"), "5");
    // C++ #define macro, inheritance, full template specialization.
    assert_eq!(run("cimo", "ci", "#define N 42\nint main() { print(N); return 0; }"), "42");
    assert_eq!(run("cimo", "ci", "class A { public: int v() { return 1; } };\nclass B : public A { public: int w() { return v() + 1; } };\nint main() { B b; print(b.w()); return 0; }"), "2");
    assert_eq!(run("cimo", "ci", "template<typename T> T id(T a) { return a; }\ntemplate<> int id<int>(int a) { return a + 1; }\nint main() { print(id<int>(41)); return 0; }"), "42");
}

#[test]
fn eramo_syntax_parity() {
    assert_eq!(run("eramo", "erl", "-module(d).\nfact(0) -> 1;\nfact(N) -> N * fact(N - 1).\nmain() -> io:format(\"~p\", [fact(5)])."), "120");
    assert_eq!(run("eramo", "erl", "-module(d).\nfib(0) -> 0;\nfib(1) -> 1;\nfib(N) -> fib(N-1) + fib(N-2).\nmain() -> io:format(\"~p\", [fib(10)])."), "55");
    assert_eq!(run("eramo", "erl", "-module(d).\ncls(X) -> case X of 0 -> 10; 1 -> 20; _ -> 30 end.\nmain() -> io:format(\"~p\", [cls(1)])."), "20");
    assert_eq!(run("eramo", "erl", "-module(d).\nmain() -> S = \"ab\" ++ \"cd\", io:format(\"~s\", [S])."), "abcd");
    assert_eq!(run("eramo", "erl", "-module(d).\nmain() -> io:format(\"~p\", [lists:sum([1,2,3])])."), "6");
    assert_eq!(run("eramo", "erl", "-module(d).\nmain() -> S = \"abcd\", io:format(\"~p\", [length(S)])."), "4");
}

#[test]
fn extended_syntax_parity() {
    // jamo: do-while, break/continue in C-style for (post must run on continue)
    assert_eq!(run("jamo", "java", "int main(){ int i=0; int s=0; do { s=s+i; i=i+1; } while (i<5); print(s); return 0; }"), "10");
    assert_eq!(run("jamo", "java", "int main(){ int s=0; for(int i=0;i<10;i++){ if(i==3){continue;} if(i==6){break;} s=s+i; } print(s); return 0; }"), "12");
    // chamo: do-while
    assert_eq!(run("chamo", "cs", "class P { static void Main() { int i=0; int s=0; do { s=s+i; i=i+1; } while (i<5); System.Console.WriteLine(s); } }"), "10");
    // jsomo: for-of, do-while, strict equality, break/continue
    assert_eq!(run("jsomo", "js", "function main() { const xs = [1,2,3]; let s = 0; for (const x of xs) { s += x; } console.log(s); }"), "6");
    assert_eq!(run("jsomo", "js", "function main() { let i = 0; let s = 0; do { s += i; i++; } while (i < 5); console.log(s); }"), "10");
    assert_eq!(run("jsomo", "js", "function main() { const x = 5; console.log(x === 5); console.log(x !== 5); }"), "true,false");
    // cimo: #include / using namespace / bare cout / single-statement bodies / vector init / namespace / enum / break-continue
    assert_eq!(run("cimo", "ci", "#include <iostream>\nusing namespace std;\nint main() { cout << 42 << endl; return 0; }"), "42");
    assert_eq!(run("cimo", "ci", "int main() { std::vector<int> v = {1,2,3}; int s=0; for (int x : v) { s += x; } print(s); return 0; }"), "6");
    assert_eq!(run("cimo", "ci", "namespace ns { int add(int a, int b) { return a + b; } }\nint main() { print(ns::add(20, 22)); return 0; }"), "42");
    assert_eq!(run("cimo", "ci", "enum Color { RED, GREEN, BLUE };\nint main() { print(GREEN); return 0; }"), "1");
    assert_eq!(run("cimo", "ci", "int main() { int s=0; for (int i=0;i<10;i++) { if (i==3) continue; if (i==6) break; s+=i; } print(s); return 0; }"), "12");
    // eramo: fun, begin/end block, tuple pattern, lists:map closure, guard
    assert_eq!(run("eramo", "erl", "-module(d).\nmain() -> F = fun(X) -> X * 2 end, io:format(\"~p\", [F(21)])."), "42");
    assert_eq!(run("eramo", "erl", "-module(d).\nmain() -> R = begin X = 3, X * 4 end, io:format(\"~p\", [R])."), "12");
    assert_eq!(run("eramo", "erl", "-module(d).\nmain() -> T = {1, 2}, {A, B} = T, io:format(\"~p\", [A + B])."), "3");
    assert_eq!(run("eramo", "erl", "-module(d).\nmain() -> io:format(\"~p\", [lists:map(fun(X) -> X * 2 end, [1,2,3])])."), "[2, 4, 6]");
    assert_eq!(run("eramo", "erl", "-module(d).\nf(X) when X > 0 -> 1;\nf(_) -> 0.\nmain() -> io:format(\"~p\", [f(5)])."), "1");
}


/// HIR/MIR type-metadata preservation: the frontend's semantic type definitions (user class +
/// fields/methods, hosted external types) and the memory model survive into HIR and MIR, and
/// lowering annotates heap load/store sites with alignment/non-null metadata for the optimizer.
#[test]
fn jamo_type_metadata_preserved_into_mir() {
    let src = "class P { int v; int get() { return this.v; } static void main() { P p = new P(); p.v = 7; System.out.println(p.get()); } }";
    let l = load("jamo", "java").expect("jamo wasm");
    let p = l.lower_ssa(src).expect("lower");
    assert_eq!(p.memory, easy_lang_ir::MemoryKind::Gc, "frontend memory model recorded in HIR");
    let td = p.types.iter().find(|t| t.name == "P").expect("HIR preserves user type P");
    assert_eq!(td.fields.len(), 1);
    assert_eq!(td.fields[0].0, "v");
    assert!(td.methods.iter().any(|(n, _)| n == "get"), "HIR preserves method metadata");
    let m = easy_lang_mir::lower_program(&p).expect("mir");
    let mt = m.types.iter().find(|t| t.name == "P").expect("MIR carries type metadata");
    assert_eq!(mt.fields.len(), 1);
    assert_eq!(m.memory, easy_lang_ir::MemoryKind::Gc);
    assert!(!m.mem_info.is_empty(), "lowering annotates heap load/store memory info");
    assert!(m.mem_info.values().any(|mi| mi.align >= 8 && mi.nonnull), "alignment/non-null facts present");
}
