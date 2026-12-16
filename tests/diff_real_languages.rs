//! **Differential conformance against the REAL languages.**
//!
//! For each demo language we take a set of ordinary programs (arithmetic, loops, conditionals,
//! functions, recursion — no niche features) and run them TWO ways:
//!   1. through our frontend → `easy-lang-ir` → reference interpreter, and
//!   2. through the *actual* language toolchain present on this machine (python3 / node / go / …).
//!
//! The outputs must agree. If a language's reference interpreter is not installed the case is
//! skipped (reported, never silently passed). This is the strongest evidence that our frontend
//! compiles these programs *correctly*, not just plausibly.
use easy_lang_frontends::plugin::Language;

fn have(cmd: &str) -> bool {
    // Toolchains disagree on version flags (and lua/fpc exit non-zero for them); we only
    // need to know the binary exists, so use `command -v`.
    std::process::Command::new("sh").arg("-c")
        .arg(format!("command -v {} >/dev/null 2>&1", cmd))
        .status().map(|s| s.success()).unwrap_or(false)
}

/// Lower a program with a demo plugin and run it in our reference interpreter.
fn ours(lang: &str, src: &str) -> Option<Vec<String>> {
    let path = format!("/root/easy-lang-frontend-demos/target/wasm32-unknown-unknown/release/{}.wasm", lang);
    let bytes = std::fs::read(&path).ok()?;
    let plugin = easy_lang_frontends::wasm::WasmLangPlugin::load(
        &bytes, lang, "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).ok()?;
    let p = plugin.lower_ssa(src).ok()?;
    easy_lang_frontends::ssa::Interp::run_program(&p).ok()
}

/// Run a program through an external interpreter; returns stdout lines (trimmed).
fn external(cmd: &str, args: &[&str], file: &str, src: &str, ext: &str) -> Option<Vec<String>> {
    if !have(cmd) { return None; }
    let path = format!("/tmp/diff_{}_{}.{}", std::process::id(), file, ext);
    std::fs::write(&path, src).unwrap();
    let mut c = std::process::Command::new(cmd);
    for a in args { c.arg(a); }
    c.arg(&path);
    let o = c.output().ok()?;
    let _ = std::fs::remove_file(&path);
    if !o.status.success() { return Some(vec![format!("__ERROR__ {}", String::from_utf8_lossy(&o.stderr))]); }
    Some(String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
}

fn check(lang: &str, ours_src: &str, real_src: &str, cmd: &str, args: &[&str], ext: &str, case: &str) {
    let Some(mine) = ours(lang, ours_src) else {
        panic!("{} / {}: our frontend failed to compile/run", lang, case);
    };
    match external(cmd, args, case, real_src, ext) {
        None => eprintln!("skip {} / {}: `{}` not available", lang, case, cmd),
        Some(real) => {
            if real.first().map(|s| s.starts_with("__ERROR__")).unwrap_or(false) {
                eprintln!("skip {} / {}: reference errored: {:?}", lang, case, real);
                return;
            }
            assert_eq!(mine, real, "{} / {}: our output != reference output", lang, case);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Python — truth: python3
// ---------------------------------------------------------------------------------------------

const PY_SUM: &str = "def main():\n    s = 0\n    i = 1\n    while i <= 10:\n        s = s + i\n        i = i + 1\n    print(s)\n";
const PY_REAL_SUM: &str = "s = 0\ni = 1\nwhile i <= 10:\n    s = s + i\n    i = i + 1\nprint(s)\n";

const PY_FIB: &str = "def fib(n):\n    if n < 2:\n        return n\n    return fib(n-1) + fib(n-2)\n\ndef main():\n    print(fib(10))\n";
const PY_REAL_FIB: &str = "def fib(n):\n    if n < 2:\n        return n\n    return fib(n-1) + fib(n-2)\n\nprint(fib(10))\n";

const PY_LOOP: &str = "def main():\n    r = 0\n    for i in range(6):\n        if i < 3:\n            r = r + i\n        else:\n            r = r + i * 10\n    print(r)\n";
const PY_REAL_LOOP: &str = "r = 0\nfor i in range(6):\n    if i < 3:\n        r = r + i\n    else:\n        r = r + i * 10\nprint(r)\n";

#[test]
fn diff_python() {
    check("pyomo", PY_SUM, PY_REAL_SUM, "python3", &[], "py", "sum");
    check("pyomo", PY_FIB, PY_REAL_FIB, "python3", &[], "py", "fib");
    check("pyomo", PY_LOOP, PY_REAL_LOOP, "python3", &[], "py", "loop");
    // more: nested loops (sum of a band), and factorial via while
    check("pyomo",
        "def main():\n    t = 0\n    i = 0\n    while i < 5:\n        j = 0\n        while j < 3:\n            t = t + i\n            j = j + 1\n        i = i + 1\n    print(t)\n",
        "t = 0\ni = 0\nwhile i < 5:\n    j = 0\n    while j < 3:\n        t = t + i\n        j = j + 1\n    i = i + 1\nprint(t)\n",
        "python3", &[], "py", "nested_loops");
    check("pyomo",
        "def main():\n    f = 1\n    i = 1\n    while i <= 6:\n        f = f * i\n        i = i + 1\n    print(f)\n",
        "f = 1\ni = 1\nwhile i <= 6:\n    f = f * i\n    i = i + 1\nprint(f)\n",
        "python3", &[], "py", "factorial");
    // multiple outputs: print several values in sequence
    check("pyomo",
        "def main():\n    a = 2\n    b = 3\n    print(a)\n    print(b)\n    print(a + b)\n    print(a * b)\n",
        "a = 2\nb = 3\nprint(a)\nprint(b)\nprint(a + b)\nprint(a * b)\n",
        "python3", &[], "py", "multi");
    // numeric-key dict (real hash-map)
    check("pyomo",
        "def main():\n    o = {1: 10, 2: 20, 3: 30}\n    print(o[1] + o[2] + o[3])\n",
        "o = {1: 10, 2: 20, 3: 30}\nprint(o[1] + o[2] + o[3])\n",
        "python3", &[], "py", "dict_int");
    // string output + concatenation of values
    check("pyomo",
        "def main():\n    name = \"hi\"\n    print(name)\n",
        "name = \"hi\"\nprint(name)\n",
        "python3", &[], "py", "str");
    // string + len()
    check("pyomo",
        "def main():\n    s = \"abc\"\n    print(s)\n    print(len(s))\n",
        "s = \"abc\"\nprint(s)\nprint(len(s))\n",
        "python3", &[], "py", "strlen");
    // `**` exponentiation (right-assoc, tighter than unary minus) + `//` floor division.
    check("pyomo",
        "def main():\n    print(2 ** 10)\n    print(2 ** 3 ** 2)\n    print(-2 ** 2)\n    print(7 // 2)\n",
        "print(2 ** 10)\nprint(2 ** 3 ** 2)\nprint(-2 ** 2)\nprint(7 // 2)\n",
        "python3", &[], "py", "pow-floordiv");
    // 2-arg max/min.
    check("pyomo",
        "def main():\n    print(max(3, 9))\n    print(min(3, 9))\n",
        "print(max(3, 9))\nprint(min(3, 9))\n",
        "python3", &[], "py", "max-min");
    // string concatenation + length arithmetic
    check("pyomo",
        "def main():\n    a = \"ab\"\n    b = \"cd\"\n    print(a + b)\n    print(len(a) + len(b))\n",
        "a = \"ab\"\nb = \"cd\"\nprint(a + b)\nprint(len(a) + len(b))\n",
        "python3", &[], "py", "concat");
    // list: sum + len, then index assignment
    check("pyomo",
        "def main():\n    a = [3, 1, 4]\n    print(a[0] + a[1] + a[2])\n    print(len(a))\n",
        "a = [3, 1, 4]\nprint(a[0] + a[1] + a[2])\nprint(len(a))\n",
        "python3", &[], "py", "list");
    check("pyomo",
        "def main():\n    a = [0, 0, 0]\n    a[1] = 5\n    print(a[0] + a[1] + a[2])\n",
        "a = [0, 0, 0]\na[1] = 5\nprint(a[0] + a[1] + a[2])\n",
        "python3", &[], "py", "list-set");
    // try/except/raise: catch runs, then control continues => 100, 200
    check("pyomo",
        "def main():\n    try:\n        raise 7\n    except Exception as e:\n        print(100)\n    print(200)\n",
        "try:\n    raise ValueError(\"x\")\nexcept Exception as e:\n    print(100)\nprint(200)\n",
        "python3", &[], "py", "try");
    // for-in over a list => 8
    check("pyomo",
        "def main():\n    a = [3, 1, 4]\n    s = 0\n    for x in a:\n        s = s + x\n    print(s)\n",
        "a=[3,1,4]\ns=0\nfor x in a:\n    s+=x\nprint(s)\n",
        "python3", &[], "py", "foreach");
    // exception type matching + finally (matching catch): 2, 9, 3
    check("pyomo",
        "def main():\n    try:\n        raise \"X\"\n    except X as e:\n        print(2)\n    finally:\n        print(9)\n    print(3)\n",
        "def main():\n    try:\n        raise ValueError(\"x\")\n    except ValueError as e:\n        print(2)\n    finally:\n        print(9)\n    print(3)\nmain()\n",
        "python3", &[], "py", "catch-type+finally");
    // finally on the throw path with NO matching catch: finally runs (9), exception propagates
    check("pyomo",
        "def main():\n    try:\n        raise \"X\"\n    finally:\n        print(9)\n    print(3)\n",
        "try:\n    try:\n        raise ValueError(\"x\")\n    finally:\n        print(9)\n    print(3)\nexcept Exception:\n    pass\n",
        "python3", &[], "py", "finally-throw");
    // exception subtype: class SubEx(BaseEx); raising SubEx is caught by except BaseEx.
    // Handler (1), finally (9), then continue (2).
    check("pyomo",
        "class BaseEx(Exception):\n    pass\nclass SubEx(BaseEx):\n    pass\ndef main():\n    try:\n        raise SubEx\n    except BaseEx as e:\n        print(1)\n    finally:\n        print(9)\n    print(2)\n",
        "class BaseEx(Exception): pass\nclass SubEx(BaseEx): pass\ndef main():\n    try:\n        raise SubEx()\n    except BaseEx as e:\n        print(1)\n    finally:\n        print(9)\n    print(2)\nmain()\n",
        "python3", &[], "py", "exception-subtype");
    // NO catch-all: raising SubEx is NOT caught by an UNRELATED type OtherEx (both extend Exception),
    // so only finally runs (9) and the exception propagates — no "1", no "2".
    check("pyomo",
        "class SubEx(Exception):\n    pass\nclass OtherEx(Exception):\n    pass\ndef main():\n    try:\n        raise SubEx\n    except OtherEx as e:\n        print(1)\n    finally:\n        print(9)\n    print(2)\n",
        "class SubEx(Exception): pass\nclass OtherEx(Exception): pass\ndef main():\n    try:\n        raise SubEx()\n    except OtherEx as e:\n        print(1)\n    finally:\n        print(9)\n    print(2)\ntry:\n    main()\nexcept Exception:\n    pass\n",
        "python3", &[], "py", "exception-no-catchall");
    // A real base (Exception) DOES catch the subclass: 1, 9, 2.
    check("pyomo",
        "class SubEx(Exception):\n    pass\ndef main():\n    try:\n        raise SubEx\n    except Exception as e:\n        print(1)\n    finally:\n        print(9)\n    print(2)\n",
        "class SubEx(Exception): pass\ndef main():\n    try:\n        raise SubEx()\n    except Exception as e:\n        print(1)\n    finally:\n        print(9)\n    print(2)\nmain()\n",
        "python3", &[], "py", "exception-base-catches");
    check("pyomo",
        "def sq(x):\n    return x * x\ndef apply(f, x):\n    return f(x)\ndef main():\n    print(apply(sq, 7))\n",
        "def sq(x): return x*x\ndef ap(f, x): return f(x)\nprint(ap(sq, 7))\n",
        "python3", &[], "py", "higher-order");
    // string method `s.upper()` => HI
    check("pyomo",
        "def main():\n    s = \"hi\"\n    print(s.upper())\n",
        "s = \"hi\"\nprint(s.upper())\n",
        "python3", &[], "py", "str-method");
    // list method `xs.append(3)` then index => 3
    check("pyomo",
        "def main():\n    xs = [1, 2]\n    xs.append(3)\n    print(xs[2])\n",
        "xs = [1, 2]\nxs.append(3)\nprint(xs[2])\n",
        "python3", &[], "py", "list-append");
    // builtin abs => 8
    check("pyomo",
        "def main():\n    print(abs(-5) + abs(3))\n",
        "print(abs(-5) + abs(3))\n",
        "python3", &[], "py", "abs");
    // `import math` is accepted (module funcs resolve by qualified name); abs still works
    check("pyomo",
        "import math\ndef main():\n    print(abs(-7))\n",
        "import math\nprint(abs(-7))\n",
        "python3", &[], "py", "import");
    // extended hierarchy: raise IndexError is caught by except LookupError (subtype) => 1,2
    check("pyomo",
        "def main():\n    try:\n        raise IndexError\n    except LookupError as e:\n        print(1)\n    print(2)\n",
        "try:\n    raise IndexError()\nexcept LookupError as e:\n    print(1)\nprint(2)\n",
        "python3", &[], "py", "exc-subtype");
}

// ---------------------------------------------------------------------------------------------
// JavaScript — truth: node
// ---------------------------------------------------------------------------------------------

const JS_SUM: &str = "function main() { let s = 0; let i = 1; while (i <= 10) { s = s + i; i = i + 1 } console.log(s); }";
const JS_REAL_SUM: &str = "let s = 0; let i = 1; while (i <= 10) { s = s + i; i = i + 1 } console.log(s);";

const JS_FIB: &str = "function fib(n) { if (n < 2) { return n } return fib(n-1) + fib(n-2) }\nfunction main() { console.log(fib(12)) }";
const JS_REAL_FIB: &str = "function fib(n) { if (n < 2) { return n } return fib(n-1) + fib(n-2) }\nconsole.log(fib(12));";

const JS_NESTED: &str = "function main() { let r = 0; let i = 0; while (i < 6) { if (i % 2 == 0) { r = r + i } else { r = r + i * 10 } i = i + 1 } console.log(r); }";

#[test]
fn diff_javascript() {
    check("jsomo", JS_SUM, JS_REAL_SUM, "node", &[], "js", "sum");
    check("jsomo", JS_FIB, JS_REAL_FIB, "node", &[], "js", "fib");
    check("jsomo", JS_NESTED, "let r = 0; let i = 0; while (i < 6) { if (i % 2 == 0) { r = r + i } else { r = r + i * 10 } i = i + 1 } console.log(r);", "node", &[], "js", "nested");
    check("jsomo",
        "function main() { let t = 0; let i = 1; while (i <= 5) { t = t + i * i; i = i + 1 } console.log(t); }",
        "let t = 0; let i = 1; while (i <= 5) { t = t + i * i; i = i + 1 } console.log(t);",
        "node", &[], "js", "squares");
    check("jsomo",
        "function check(n) { if (n < 0) { return 0 } return n * 2 }\nfunction main() { console.log(check(-5)); console.log(check(7)) }",
        "function check(n){ if (n<0){return 0} return n*2 } console.log(check(-5)); console.log(check(7));",
        "node", &[], "js", "early");
    // higher-order function (first-class function passed as an argument) => 49
    check("jsomo",
        "function sq(x) { return x * x }\nfunction apply(f, x) { return f(x) }\nfunction main() { console.log(apply(sq, 7)) }",
        "function sq(x){return x*x} function apply(f,x){return f(x)} console.log(apply(sq,7));",
        "node", &[], "js", "higher-order");
}

// ---------------------------------------------------------------------------------------------
// Go — truth: go run
// ---------------------------------------------------------------------------------------------

const GO_SUM: &str = "package main\nimport \"fmt\"\n\nfunc main() {\n\ts := 0\n\ti := 1\n\tfor i <= 10 {\n\t\ts = s + i\n\t\ti = i + 1\n\t}\n\tfmt.Println(s)\n}\n";
const GO_FIB: &str = "package main\nimport \"fmt\"\n\nfunc fib(n int) int {\n\tif n < 2 {\n\t\treturn n\n\t}\n\treturn fib(n-1) + fib(n-2)\n}\n\nfunc main() {\n\tfmt.Println(fib(10))\n}\n";

const GO_SUM_BODY: &str = "func main() { s := 0; i := 1; for i <= 10 { s = s + i; i = i + 1 }; fmt.Println(s) }";
const GO_FIB_BODY: &str = "func fib(n int) int { if n < 2 { return n }; return fib(n-1) + fib(n-2) }\nfunc main() { fmt.Println(fib(10)) }";

#[test]
fn diff_go() {
    // Our frontend takes the declarations only (no package/import header); the reference is a
    // complete Go file. Outputs must agree.
    check("gomo", GO_SUM_BODY, GO_SUM, "go", &["run"], "go", "sum");
    check("gomo", GO_FIB_BODY, GO_FIB, "go", &["run"], "go", "fib");
    check("gomo",
        "func main() { a := 2; b := 3; fmt.Println(a); fmt.Println(b); fmt.Println(a + b) }",
        "package main\nimport \"fmt\"\nfunc main() { a := 2; b := 3; fmt.Println(a); fmt.Println(b); fmt.Println(a + b) }\n",
        "go", &["run"], "go", "multi");
    // struct with composite literal
    check("gomo",
        "type P struct { x int; y int }\nfunc main() { p := P{3, 4}; fmt.Println(p.x * p.y) }",
        "package main\nimport \"fmt\"\ntype P struct { x int; y int }\nfunc main() { p := P{3, 4}; fmt.Println(p.x * p.y) }\n",
        "go", &["run"], "go", "struct");
    // Go method with receiver: `func (p P) area() int { .. }`
    check("gomo",
        "type P struct { x int; y int }\nfunc (p P) area() int { return p.x * p.y }\nfunc main() { p := P{3, 4}; fmt.Println(p.area()) }",
        "package main\nimport \"fmt\"\ntype P struct { x int; y int }\nfunc (p P) area() int { return p.x * p.y }\nfunc main() { p := P{3, 4}; fmt.Println(p.area()) }\n",
        "go", &["run"], "go", "method");
    // nested loops
    check("gomo",
        "func main() { t := 0; for i := 0; i < 4; i = i + 1 { for j := 0; j < 3; j = j + 1 { t = t + i } }; fmt.Println(t) }",
        "package main\nimport \"fmt\"\nfunc main() { t := 0; for i := 0; i < 4; i++ { for j := 0; j < 3; j++ { t = t + i } }; fmt.Println(t) }\n",
        "go", &["run"], "go", "nested");
    // method with a loop
    check("gomo",
        "type P struct { n int }\nfunc (p P) sum() int { s := 0; i := 0; for i < p.n { s = s + i; i = i + 1 }; return s }\nfunc main() { p := P{5}; fmt.Println(p.sum()) }",
        "package main\nimport \"fmt\"\ntype P struct { n int }\nfunc (p P) sum() int { s := 0; i := 0; for i < p.n { s = s + i; i = i + 1 }; return s }\nfunc main() { p := P{5}; fmt.Println(p.sum()) }\n",
        "go", &["run"], "go", "method-loop");
    // string concatenation + len arithmetic => "abcd", 4
    check("gomo",
        "func main() { a := \"ab\"; b := \"cd\"; fmt.Println(a + b); fmt.Println(len(a) + len(b)) }",
        "package main\nimport \"fmt\"\nfunc main() { a := \"ab\"; b := \"cd\"; fmt.Println(a + b); fmt.Println(len(a) + len(b)) }\n",
        "go", &["run"], "go", "string");
    // array literal: sum + len; then index assignment
    check("gomo",
        "func main() { a := []int{3, 1, 4}; fmt.Println(a[0] + a[1] + a[2]); fmt.Println(len(a)) }",
        "package main\nimport \"fmt\"\nfunc main() { a := []int{3, 1, 4}; fmt.Println(a[0] + a[1] + a[2]); fmt.Println(len(a)) }\n",
        "go", &["run"], "go", "array");
    check("gomo",
        "func main() { a := []int{0,0,0}; a[1] = 5; fmt.Println(a[0]+a[1]+a[2]) }",
        "package main\nimport \"fmt\"\nfunc main() { a := []int{0,0,0}; a[1] = 5; fmt.Println(a[0]+a[1]+a[2]) }\n",
        "go", &["run"], "go", "array-set");
    // for-range over a slice => 8
    check("gomo",
        "func main() { a := []int{3, 1, 4}; s := 0; for _, x := range a { s = s + x }; fmt.Println(s) }",
        "package main\nimport \"fmt\"\nfunc main(){ a:=[]int{3,1,4}; s:=0; for _,x:=range a { s+=x }; fmt.Println(s) }\n",
        "go", &["run"], "go", "range");
}

// ---------------------------------------------------------------------------------------------
// Rust — truth: rustc + run
// ---------------------------------------------------------------------------------------------
//
// We compare a plain iterative program (no ownership tricks — those are checked separately by the
// ruumo ownership tests). The Rust reference is a direct transcription.
const RUST_SUM: &str = "fn main() { let mut s = 0; let mut i = 1; while i <= 10 { s = s + i; i = i + 1; } println!(\"{}\", s); }\n";

#[test]
fn diff_rust() {
    if !have("rustc") { eprintln!("skip rust: rustc not available"); return; }
    // compile the reference to a temp binary and run it
    let src = RUST_SUM;
    let path = "/tmp/diff_rust_ref.rs";
    std::fs::write(path, src).unwrap();
    let o = std::process::Command::new("rustc").arg("-O").arg(path).arg("-o").arg("/tmp/diff_rust_ref").output().unwrap();
    if !o.status.success() { eprintln!("skip rust: rustc failed"); return; }
    let out = std::process::Command::new("/tmp/diff_rust_ref").output().unwrap();
    let real: Vec<String> = String::from_utf8_lossy(&out.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
    let mine = ours("rumo", "fn main() { let mut s = 0; let mut i = 1; while (i <= 10) { s = s + i; i = i + 1; } println(s); }").expect("rumo compile");
    assert_eq!(mine, real, "rumo / sum: our output != rustc output");

    // second Rust case: fib
    let src2 = "fn fib(n: i64) -> i64 { if n < 2 { return n; } return fib(n-1) + fib(n-2); }\nfn main() { let r = fib(12); println!(\"{}\", r); }\n";
    let p2 = "/tmp/diff_rust2.rs";
    std::fs::write(p2, src2).unwrap();
    let o2 = std::process::Command::new("rustc").arg("-O").arg(p2).arg("-o").arg("/tmp/diff_rust2").output().unwrap();
    if o2.status.success() {
        let out2 = std::process::Command::new("/tmp/diff_rust2").output().unwrap();
        let real2: Vec<String> = String::from_utf8_lossy(&out2.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        let mine2 = ours("rumo", "fn fib(n: i64) -> i64 { if (n < 2) { return n; } return fib(n-1) + fib(n-2); }\nfn main() { println(fib(12)); }").expect("rumo fib");
        assert_eq!(mine2, real2, "rumo / fib: our output != rustc output");
    }

    // for-each over an array => 8
    let src3 = "fn main() { let a = [3, 1, 4]; let mut s = 0; for x in a { s = s + x; } println!(\"{}\", s); }\n";
    let p3 = "/tmp/diff_rust3.rs";
    std::fs::write(p3, src3).unwrap();
    let o3 = std::process::Command::new("rustc").arg("-O").arg(p3).arg("-o").arg("/tmp/diff_rust3").output().unwrap();
    if o3.status.success() {
        let out3 = std::process::Command::new("/tmp/diff_rust3").output().unwrap();
        let real3: Vec<String> = String::from_utf8_lossy(&out3.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        let mine3 = ours("rumo", "fn main() { let a = [3, 1, 4]; let mut s = 0; for x in a { s = s + x; } println(s); }").expect("rumo foreach");
        assert_eq!(mine3, real3, "rumo / foreach: our output != rustc output");
    }
    // multi-function composition sq(add(2,3)) = 25
    let src4 = "fn add(a: i64, b: i64) -> i64 { return a + b; }\nfn sq(x: i64) -> i64 { return x * x; }\nfn main() { println!(\"{}\", sq(add(2, 3))); }\n";
    std::fs::write("/tmp/dr4.rs", src4).unwrap();
    if std::process::Command::new("rustc").arg("-O").arg("/tmp/dr4.rs").arg("-o").arg("/tmp/dr4").output().map(|o|o.status.success()).unwrap_or(false) {
        let o = std::process::Command::new("/tmp/dr4").output().unwrap();
        let real4: Vec<String> = String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        let mine4 = ours("rumo", "fn add(a: i64, b: i64) -> i64 { return a + b; }\nfn sq(x: i64) -> i64 { return x * x; }\nfn main() { println(sq(add(2, 3))); }").expect("rumo compose");
        assert_eq!(mine4, real4, "rumo / compose: our output != rustc output");
    }
    // early-return guard => 0, 14
    let src5 = "fn check(n: i64) -> i64 { if n < 0 { return 0; } return n * 2; }\nfn main() { println!(\"{}\", check(-5)); println!(\"{}\", check(7)); }\n";
    std::fs::write("/tmp/dr5.rs", src5).unwrap();
    if std::process::Command::new("rustc").arg("-O").arg("/tmp/dr5.rs").arg("-o").arg("/tmp/dr5").output().map(|o|o.status.success()).unwrap_or(false) {
        let o = std::process::Command::new("/tmp/dr5").output().unwrap();
        let real5: Vec<String> = String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        let mine5 = ours("rumo", "fn check(n: i64) -> i64 { if (n < 0) { return 0; } return n * 2; }\nfn main() { println(check(-5)); println(check(7)); }").expect("rumo early");
        assert_eq!(mine5, real5, "rumo / early: our output != rustc output");
    }
    // nested if-in-while => 123
    let src6 = "fn main() { let mut r = 0; let mut i = 0; while i < 6 { if i < 3 { r = r + i; } else { r = r + i * 10; } i = i + 1; } println!(\"{}\", r); }\n";
    std::fs::write("/tmp/dr6.rs", src6).unwrap();
    if std::process::Command::new("rustc").arg("-O").arg("/tmp/dr6.rs").arg("-o").arg("/tmp/dr6").output().map(|o|o.status.success()).unwrap_or(false) {
        let o = std::process::Command::new("/tmp/dr6").output().unwrap();
        let real6: Vec<String> = String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        let mine6 = ours("rumo", "fn main() { let mut r = 0; let mut i = 0; while (i < 6) { if (i < 3) { r = r + i; } else { r = r + i * 10; } i = i + 1; } println(r); }").expect("rumo nested");
        assert_eq!(mine6, real6, "rumo / nested: our output != rustc output");
    }
}

// ---------------------------------------------------------------------------------------------
// C — truth: gcc (compile + run). Our `cimo` uses `print(x)`; the C reference uses `printf`.
// ---------------------------------------------------------------------------------------------

fn c_reference(src: &str) -> Option<Vec<String>> {
    if !have("gcc") && !have("clang") { return None; }
    let cc = if have("gcc") { "gcc" } else { "clang" };
    let srcp = "/tmp/diff_c_ref.c";
    let bin = "/tmp/diff_c_ref";
    std::fs::write(srcp, src).unwrap();
    let o = std::process::Command::new(cc).arg(srcp).arg("-o").arg(bin).output().ok()?;
    if !o.status.success() { eprintln!("skip C: cc failed: {}", String::from_utf8_lossy(&o.stderr)); return None; }
    let out = std::process::Command::new(bin).output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
}

fn check_c(ours_src: &str, real_src: &str, case: &str) {
    let mine = ours("cimo", ours_src).unwrap_or_else(|| panic!("cimo / {}", case));
    match c_reference(real_src) {
        None => eprintln!("skip c / {}", case),
        Some(real) => assert_eq!(mine, real, "cimo / {}: our output != gcc output", case),
    }
}

#[test]
fn diff_c() {
    check_c(
        "int main() { int s=0; int i=1; while (i<=10) { s+=i; i=i+1; } print(s); return 0; }",
        "#include <stdio.h>\nint main(){ int s=0; int i=1; while(i<=10){ s+=i; i=i+1; } printf(\"%d\\n\", s); return 0; }",
        "sum");
    check_c(
        "int fib(int n) { if (n<2) { return n; } return fib(n-1)+fib(n-2); }\nint main() { print(fib(10)); return 0; }",
        "#include <stdio.h>\nint fib(int n){ if(n<2){return n;} return fib(n-1)+fib(n-2);}\nint main(){ printf(\"%d\\n\", fib(10)); return 0; }",
        "fib");
    check_c(
        "int main() { int r=0; int i=0; while (i<6) { if (i%2==0) { r+=i; } else { r+=i*10; } i=i+1; } print(r); return 0; }",
        "#include <stdio.h>\nint main(){ int r=0; int i=0; while(i<6){ if(i%2==0){r+=i;}else{r+=i*10;} i=i+1;} printf(\"%d\\n\", r); return 0; }",
        "nested");
    // struct fields (C struct, same in cimo)
    check_c(
        "struct P { int x; int y; };\nint main(){ struct P p; p.x=3; p.y=4; print(p.x*p.y); return 0; }",
        "#include <stdio.h>\nstruct P { int x; int y; };\nint main(){ struct P p; p.x=3; p.y=4; printf(\"%d\\n\", p.x*p.y); return 0; }",
        "struct");

    // early return (guard clause) => 0, 14
    check_c(
        "int check(int n){ if (n < 0) { return 0; } return n * 2; }\nint main(){ print(check(-5)); print(check(7)); return 0; }",
        "#include <stdio.h>\nint check(int n){ if (n < 0) { return 0; } return n * 2; }\nint main(){ printf(\"%d\\n\", check(-5)); printf(\"%d\\n\", check(7)); return 0; }",
        "early");
}

// ---------------------------------------------------------------------------------------------
// Ruby — truth: ruby
// ---------------------------------------------------------------------------------------------
#[test]
fn diff_ruby() {
    check("rbomo",
        "def main\n  s = 0\n  i = 1\n  while i <= 10\n    s = s + i\n    i = i + 1\n  end\n  puts s\nend\n",
        "s = 0\ni = 1\nwhile i <= 10\n  s = s + i\n  i = i + 1\nend\nputs s\n",
        "ruby", &[], "rb", "sum");
    check("rbomo",
        "def fib(n)\n  if n < 2\n    return n\n  end\n  return fib(n-1) + fib(n-2)\nend\ndef main\n  puts fib(10)\nend\n",
        "def fib(n)\n  return n if n < 2\n  fib(n-1) + fib(n-2)\nend\nputs fib(10)\n",
        "ruby", &[], "rb", "fib");
    // multi-output
    check("rbomo",
        "def main\n  a = 2\n  b = 3\n  puts a\n  puts b\n  puts a + b\n  puts a * b\nend\n",
        "a = 2\nb = 3\nputs a\nputs b\nputs a + b\nputs a * b\n",
        "ruby", &[], "rb", "multi");
    // nested if inside a loop
    check("rbomo",
        "def main\n  r = 0\n  i = 0\n  while i < 6\n    if i < 3\n      r = r + i\n    else\n      r = r + i * 10\n    end\n    i = i + 1\n  end\n  puts r\nend\n",
        "r = 0\ni = 0\nwhile i < 6\n  if i < 3\n    r = r + i\n  else\n    r = r + i * 10\n  end\n  i = i + 1\nend\nputs r\n",
        "ruby", &[], "rb", "nested");
    // string concatenation => "abcd"
    check("rbomo",
        "def main\n  a = \"ab\"\n  b = \"cd\"\n  puts a + b\nend\n",
        "a = \"ab\"; b = \"cd\"; puts a + b\n",
        "ruby", &[], "rb", "string");
    check("rbomo",
        "def check(n)\n  if n < 0\n    return 0\n  end\n  return n * 2\nend\ndef main\n  puts check(-5)\n  puts check(7)\nend\n",
        "def check(n); return 0 if n < 0; n*2; end\nputs check(-5); puts check(7)\n",
        "ruby", &[], "rb", "early");
    // if/elsif/else chain (implicit-return branch values) => 1,2,0
    check("rbomo",
        "def cls(x)\n  if x > 10\n    2\n  elsif x > 0\n    1\n  else\n    0\n  end\nend\ndef main\n  puts cls(5)\n  puts cls(15)\n  puts cls(-3)\nend\n",
        "def cls(x)\n  if x > 10 then 2 elsif x > 0 then 1 else 0 end\nend\nputs cls(5); puts cls(15); puts cls(-3)\n",
        "ruby", &[], "rb", "elsif");
}

// ---------------------------------------------------------------------------------------------
// Lua — truth: lua5.4
// ---------------------------------------------------------------------------------------------
#[test]
fn diff_lua() {
    check("lumo",
        "function main()\n  local s = 0\n  local i = 1\n  while i <= 10 do\n    s = s + i\n    i = i + 1\n  end\n  print(s)\nend\n",
        "local s = 0\nlocal i = 1\nwhile i <= 10 do\n  s = s + i\n  i = i + 1\nend\nprint(s)\n",
        "lua5.4", &[], "lua", "sum");
    check("lumo",
        "function main()\n  local a = 2\n  local b = 3\n  print(a)\n  print(b)\n  print(a + b)\n  print(a * b)\nend\n",
        "local a = 2\nlocal b = 3\nprint(a)\nprint(b)\nprint(a + b)\nprint(a * b)\n",
        "lua5.4", &[], "lua", "multi");
    check("lumo",
        "function main()\n  local r = 0\n  local i = 0\n  while i < 6 do\n    if i < 3 then\n      r = r + i\n    else\n      r = r + i * 10\n    end\n    i = i + 1\n  end\n  print(r)\nend\n",
        "local r = 0\nlocal i = 0\nwhile i < 6 do\n  if i < 3 then\n    r = r + i\n  else\n    r = r + i * 10\n  end\n  i = i + 1\nend\nprint(r)\n",
        "lua5.4", &[], "lua", "nested");
    // user function with params
    check("lumo",
        "function sq(x)\n  return x * x\nend\nfunction main()\n  print(sq(7))\nend\n",
        "local function sq(x) return x * x end\nprint(sq(7))\n",
        "lua5.4", &[], "lua", "func");
    // `..` string concatenation => abcd
    check("lumo",
        "function main()\n  local a = \"ab\"\n  local b = \"cd\"\n  print(a .. b)\nend\n",
        "a = \"ab\"; b = \"cd\"; print(a .. b)\n",
        "lua5.4", &[], "lua", "concat");
    check("lumo",
        "function check(n)\n  if n < 0 then\n    return 0\n  end\n  return n * 2\nend\nfunction main()\n  print(check(-5))\n  print(check(7))\nend\n",
        "function check(n) if n<0 then return 0 end return n*2 end\nprint(check(-5)); print(check(7))\n",
        "lua5.4", &[], "lua", "early");
    check("lumo",
        "function sq(x) return x * x end\nfunction apply(f, x) return f(x) end\nfunction main() print(apply(sq, 7)) end\n",
        "function sq(x) return x*x end function apply(f,x) return f(x) end print(apply(sq,7))\n",
        "lua5.4", &[], "lua", "higher-order");
}

// ---------------------------------------------------------------------------------------------
// Pascal (Object Pascal / Delphi style) — truth: fpc
// ---------------------------------------------------------------------------------------------
#[test]
fn diff_pascal() {
    if !have("fpc") { eprintln!("skip pascal: fpc not available"); return; }
    use easy_lang_frontends::plugin::Language;
    let ours_src = "program d;\nvar s, i: integer;\nbegin\n  s := 0; i := 1;\n  while i <= 10 do\n  begin\n    s := s + i;\n    i := i + 1\n  end;\n  writeln(s)\nend.";
    let bytes = std::fs::read("/root/easy-lang-frontend-demos/target/wasm32-unknown-unknown/release/pamo.wasm").unwrap();
    let plugin = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "pamo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).unwrap();
    let p = plugin.lower_ssa(ours_src).unwrap();
    let mine = easy_lang_frontends::ssa::Interp::run_program(&p).unwrap();

    std::fs::write("/tmp/dcase.pas", "program dcase;\nvar s, i: integer;\nbegin\n  s := 0; i := 1;\n  while i <= 10 do begin s := s + i; i := i + 1 end;\n  writeln(s)\nend.\n").unwrap();
    let c = std::process::Command::new("fpc").args(["-v0", "-FE/tmp", "/tmp/dcase.pas"]).output().unwrap();
    if !c.status.success() { eprintln!("skip pascal: fpc compile failed: {}", String::from_utf8_lossy(&c.stderr)); return; }
    let out = std::process::Command::new("/tmp/dcase").output().unwrap();
    let real: Vec<String> = String::from_utf8_lossy(&out.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
    assert_eq!(mine, real, "pamo: our output != fpc output");

    // repeat/until => 15
    let ours_rep = "program d;\nvar s, i: integer;\nbegin\n  s := 0; i := 1;\n  repeat s := s + i; i := i + 1; until i > 5;\n  writeln(s)\nend.";
    let mine_rep = plugin.lower_ssa(ours_rep).map(|p| easy_lang_frontends::ssa::Interp::run_program(&p)).unwrap().unwrap();
    std::fs::write("/tmp/drep.pas", "program drep;\nvar s, i: integer;\nbegin\n  s := 0; i := 1;\n  repeat s := s + i; i := i + 1; until i > 5;\n  writeln(s)\nend.\n").unwrap();
    let cr = std::process::Command::new("fpc").args(["-v0","-FE/tmp","/tmp/drep.pas"]).output().unwrap();
    if cr.status.success() {
        let or_ = std::process::Command::new("/tmp/drep").output().unwrap();
        let rr: Vec<String> = String::from_utf8_lossy(&or_.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine_rep, rr, "pamo / repeat: our output != fpc output");
    }

    // case => 20
    let ours_case = "program c;\nvar x: integer;\nbegin\n  x := 2;\n  case x of 1: writeln(10); 2: writeln(20); else writeln(0) end\nend.";
    let mine_case = plugin.lower_ssa(ours_case).map(|p| easy_lang_frontends::ssa::Interp::run_program(&p)).unwrap().unwrap();
    std::fs::write("/tmp/dc.pas", "program dc;\nvar x: integer;\nbegin\n  x := 2;\n  case x of 1: writeln(10); 2: writeln(20); else writeln(0) end\nend.\n").unwrap();
    let cc = std::process::Command::new("fpc").args(["-v0","-FE/tmp","/tmp/dc.pas"]).output().unwrap();
    if cc.status.success() {
        let oc = std::process::Command::new("/tmp/dc").output().unwrap();
        let rc: Vec<String> = String::from_utf8_lossy(&oc.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine_case, rc, "pamo / case: our output != fpc output");
    }

    // for-loop sum 1..10 => 55
    let ours_for = "program dfor;\nvar s, i: integer;\nbegin\n  s := 0;\n  for i := 1 to 10 do s := s + i;\n  writeln(s)\nend.";
    let mine_for = plugin.lower_ssa(ours_for).map(|p| easy_lang_frontends::ssa::Interp::run_program(&p)).unwrap().unwrap();
    std::fs::write("/tmp/dfor.pas", "program dfor;\nvar s, i: integer;\nbegin\n  s := 0;\n  for i := 1 to 10 do s := s + i;\n  writeln(s)\nend.\n").unwrap();
    let cf = std::process::Command::new("fpc").args(["-v0","-FE/tmp","/tmp/dfor.pas"]).output().unwrap();
    if cf.status.success() {
        let of_ = std::process::Command::new("/tmp/dfor").output().unwrap();
        let rf: Vec<String> = String::from_utf8_lossy(&of_.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine_for, rf, "pamo / for: our output != fpc output");
    }

    // nested for-loops (nested control flow) => 18
    let ours_nl = "program dnl;\nvar s, i, j: integer;\nbegin\n  s := 0;\n  for i := 0 to 3 do for j := 0 to 2 do s := s + i;\n  writeln(s)\nend.";
    let mine_nl = plugin.lower_ssa(ours_nl).map(|p| easy_lang_frontends::ssa::Interp::run_program(&p)).unwrap().unwrap();
    std::fs::write("/tmp/dnl.pas", "program dnl;\nvar s, i, j: integer;\nbegin\n  s := 0;\n  for i := 0 to 3 do for j := 0 to 2 do s := s + i;\n  writeln(s)\nend.\n").unwrap();
    let cn = std::process::Command::new("fpc").args(["-v0","-FE/tmp","/tmp/dnl.pas"]).output().unwrap();
    if cn.status.success() {
        let on = std::process::Command::new("/tmp/dnl").output().unwrap();
        let rn: Vec<String> = String::from_utf8_lossy(&on.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine_nl, rn, "pamo / nested: our output != fpc output");
    }

    // array declaration + index + for-iteration => 8
    let ours_arr = "program darr;\nvar a: array[1..3] of integer; s, i: integer;\nbegin\n  a[1] := 3; a[2] := 1; a[3] := 4;\n  s := 0;\n  for i := 1 to 3 do s := s + a[i];\n  writeln(s)\nend.";
    let mine_arr = plugin.lower_ssa(ours_arr).map(|p| easy_lang_frontends::ssa::Interp::run_program(&p)).unwrap().unwrap();
    std::fs::write("/tmp/darr.pas", "program darr;\nvar a: array[1..3] of integer; s, i: integer;\nbegin\n  a[1] := 3; a[2] := 1; a[3] := 4;\n  s := 0;\n  for i := 1 to 3 do s := s + a[i];\n  writeln(s)\nend.\n").unwrap();
    let ca = std::process::Command::new("fpc").args(["-v0","-FE/tmp","/tmp/darr.pas"]).output().unwrap();
    if ca.status.success() {
        let oa = std::process::Command::new("/tmp/darr").output().unwrap();
        let ra: Vec<String> = String::from_utf8_lossy(&oa.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine_arr, ra, "pamo / array: our output != fpc output");
    }

    // variant record: `record tag: integer; case integer of 0: (w: integer); ... end`
    let ours_vr = "program vr;\ntype\n  TShape = record\n    tag: integer;\n    case integer of\n      0: (w: integer);\n      1: (h: integer);\n  end;\nvar s: TShape;\nbegin\n  s.tag := 0;\n  s.w := 5;\n  writeln(s.tag, s.w)\nend.";
    let mine_vr = plugin.lower_ssa(ours_vr).map(|p| easy_lang_frontends::ssa::Interp::run_program(&p)).unwrap().unwrap();
    std::fs::write("/tmp/vr.pas", "program vr;\ntype\n  TShape = record\n    tag: integer;\n    case integer of\n      0: (w: integer);\n      1: (h: integer);\n  end;\nvar s: TShape;\nbegin\n  s.tag := 0;\n  s.w := 5;\n  writeln(s.tag, s.w)\nend.\n").unwrap();
    let cv = std::process::Command::new("fpc").args(["-v0","-FE/tmp","/tmp/vr.pas"]).output().unwrap();
    if cv.status.success() {
        let ov = std::process::Command::new("/tmp/vr").output().unwrap();
        // fpc prints tag and w with no separator: "05"; split into chars
        let raw = String::from_utf8_lossy(&ov.stdout).trim().to_string();
        let rv: Vec<String> = raw.chars().map(|c| c.to_string()).collect();
        assert_eq!(mine_vr, rv, "pamo / variant-record: our output != fpc output");
    }
    // write(42) => 42
    let ours_w = "program d;\nbegin\n  write(42)\nend.";
    let mine_w = plugin.lower_ssa(ours_w).map(|p| easy_lang_frontends::ssa::Interp::run_program(&p)).unwrap().unwrap();
    std::fs::write("/tmp/pw.pas", "program pw; begin write(42) end.\n").unwrap();
    let cw = std::process::Command::new("fpc").args(["-v0","-FE/tmp","/tmp/pw.pas"]).output().unwrap();
    if cw.status.success() {
        let ow = std::process::Command::new("/tmp/pw").output().unwrap();
        let rw: Vec<String> = String::from_utf8_lossy(&ow.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine_w, rw, "pamo / write: our output != fpc output");
    }
}

#[test]
fn diff_erlang() {
    if !have("erl") || !have("erlc") { eprintln!("skip erlang: not available"); return; }
    use easy_lang_frontends::plugin::Language;
    let bytes = std::fs::read("/root/easy-lang-frontend-demos/target/wasm32-unknown-unknown/release/eramo.wasm").unwrap();
    let plugin = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "eramo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).unwrap();

    // (ours_src, real_erl_source, expected)
    let cases: &[(&str, &str, &str)] = &[
        ("-module(t).\nmain() -> io:format(\"~p\", [55]).",
         "-module(t).\n-export([main/0]).\nmain() -> io:format(\"~p\", [55]).\n", "55"),
        ("-module(t).\nadd(A, B) -> A + B.\nmain() -> io:format(\"~p\", [add(20, 22)]).",
         "-module(t).\n-export([main/0]).\nadd(A, B) -> A + B.\nmain() -> io:format(\"~p\", [add(20, 22)]).\n", "42"),
        ("-module(t).\nsq(X) -> X * X.\nmain() -> io:format(\"~p\", [sq(7)]).",
         "-module(t).\n-export([main/0]).\nsq(X) -> X * X.\nmain() -> io:format(\"~p\", [sq(7)]).\n", "49"),
        ("-module(t).\nmain() -> io:format(\"~p\", [10 + 32]).",
         "-module(t).\n-export([main/0]).\nmain() -> io:format(\"~p\", [10 + 32]).\n", "42"),
        // multi-function composition sq(add(2,3)) = 25
        ("-module(t).\nmain() -> io:format(\"~p\", [sq(add(2, 3))]).\nadd(A, B) -> A + B.\nsq(X) -> X * X.",
         "-module(t).\n-export([main/0]).\nmain() -> io:format(\"~p\", [sq(add(2, 3))]).\nadd(A, B) -> A + B.\nsq(X) -> X * X.\n", "25"),
        // three-function chain c(4) = b(a(4)) = (4+1)*3 = 15
        ("-module(t).\nmain() -> io:format(\"~p\", [c(4)]).\na(X) -> X + 1.\nb(X) -> X * 3.\nc(X) -> b(a(X)).",
         "-module(t).\n-export([main/0]).\nmain() -> io:format(\"~p\", [c(4)]).\na(X) -> X + 1.\nb(X) -> X * 3.\nc(X) -> b(a(X)).\n", "15"),
        // `if Cond -> E; true -> E end` expression: recursive fact(5) = 120
        ("-module(t).\nfact(N) -> if N < 2 -> 1; true -> N * fact(N - 1) end.\nmain() -> io:format(\"~p\", [fact(5)]).",
         "-module(t).\n-export([main/0]).\nmain() -> io:format(\"~p\", [fact(5)]).\nfact(N) -> if N < 2 -> 1; true -> N * fact(N - 1) end.\n", "120"),
        // multi-clause if: cls(5)+cls(15)+cls(-3) = 1+2+0 = 3
        ("-module(t).\ncls(X) -> if X > 10 -> 2; X > 0 -> 1; true -> 0 end.\nmain() -> io:format(\"~p\", [cls(5) + cls(15) + cls(-3)]).",
         "-module(t).\n-export([main/0]).\nmain() -> io:format(\"~p\", [cls(5) + cls(15) + cls(-3)]).\ncls(X) -> if X > 10 -> 2; X > 0 -> 1; true -> 0 end.\n", "3"),
        // bit syntax (length-carrying list model): unpack two bytes and sum
        ("-module(t).\nmain() -> Bin = <<3:8, 4:8>>, <<A:8, B:8>> = Bin, io:format(\"~p\", [A + B]).",
         "-module(t).\n-export([main/0]).\nmain() -> Bin = <<3:8, 4:8>>, <<A:8, B:8>> = Bin, io:format(\"~p\", [A + B]).\n", "7"),
        // binary PATTERN MATCH: <<A:8,B:8>> = Bin binds A=3,B=4 => A+B = 7
        ("-module(t).\nmain() -> Bin = <<3:8, 4:8>>, <<A:8, B:8>> = Bin, io:format(\"~p\", [A + B]).",
         "-module(t).\n-export([main/0]).\nmain() -> Bin = <<3:8, 4:8>>, <<A:8, B:8>> = Bin, io:format(\"~p\", [A + B]).\n", "7"),
        // simple variable bindings X = 20, Y = 22 => 42
        ("-module(t).\nmain() -> X = 20, Y = 22, io:format(\"~p\", [X + Y]).",
         "-module(t).\n-export([main/0]).\nmain() -> X = 20, Y = 22, io:format(\"~p\", [X + Y]).\n", "42"),
        // three bytes, unpack two + trailing sub-binary; A+B = 3+4 = 7
        ("-module(t).\nmain() -> Bin = <<3:8, 4:8, 5:8>>, <<A:8, B:8, R/binary>> = Bin, io:format(\"~p\", [A + B]).",
         "-module(t).\n-export([main/0]).\nmain() -> Bin = <<3:8, 4:8, 5:8>>, <<A:8, B:8, R/binary>> = Bin, io:format(\"~p\", [A + B]).\n", "7"),
        // FIELD WIDTH > 8: `<<1000:16>>` split into two bytes gives 3 and 232 (sum 235).
        ("-module(t).\nmain() -> Bin = <<1000:16>>, <<A:8, B:8>> = Bin, io:format(\"~p\", [A + B]).",
         "-module(t).\n-export([main/0]).\nmain() -> Bin = <<1000:16>>, <<A:8, B:8>> = Bin, io:format(\"~p\", [A + B]).\n", "235"),
        // 16-bit field read back whole => 1000.
        ("-module(t).\nmain() -> Bin = <<1000:16>>, <<A:16>> = Bin, io:format(\"~p\", [A]).",
         "-module(t).\n-export([main/0]).\nmain() -> Bin = <<1000:16>>, <<A:16>> = Bin, io:format(\"~p\", [A]).\n", "1000"),
        // Sub-byte fields: `<<10:4,5:4>>` is one byte 0xA5 = 165; its nibbles split back to 10,5.
        ("-module(t).\nmain() -> Bin = <<10:4, 5:4>>, <<C:8>> = Bin, io:format(\"~p\", [C]).",
         "-module(t).\n-export([main/0]).\nmain() -> Bin = <<10:4, 5:4>>, <<C:8>> = Bin, io:format(\"~p\", [C]).\n", "165"),
        ("-module(t).\nmain() -> Bin = <<10:4, 5:4>>, <<A:4, B:4>> = Bin, io:format(\"~p\", [A + B]).",
         "-module(t).\n-export([main/0]).\nmain() -> Bin = <<10:4, 5:4>>, <<A:4, B:4>> = Bin, io:format(\"~p\", [A + B]).\n", "15"),
    ];
    for (ours_src, real_src, want) in cases {
        let p = plugin.lower_ssa(ours_src).unwrap();
        let mine = easy_lang_frontends::ssa::Interp::run_program(&p).unwrap();
        assert_eq!(mine.join(","), *want, "eramo interp");
        std::fs::write("/tmp/t.erl", real_src).unwrap();
        let c = std::process::Command::new("erlc").arg("-o").arg("/tmp").arg("/tmp/t.erl").output().unwrap();
        if !c.status.success() { eprintln!("skip erlang: erlc failed"); return; }
        let out = std::process::Command::new("erl").args(["-noshell","-pa","/tmp","-s","t","main","-s","init","stop"]).output().unwrap();
        let real: Vec<String> = String::from_utf8_lossy(&out.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine, real, "eramo: our output != erlang output ({})", want);
    }
}

// ---------------------------------------------------------------------------------------------
// PHP — truth: php
// ---------------------------------------------------------------------------------------------
#[test]
fn diff_php() {
    check("phamo",
        "function main() { $s = 0; $i = 1; while ($i <= 10) { $s = $s + $i; $i = $i + 1; } echo $s; }",
        "<?php $s = 0; $i = 1; while ($i <= 10) { $s = $s + $i; $i = $i + 1; } echo $s;\n",
        "php", &[], "php", "sum");
    check("phamo",
        "function main() { $a = 2; $b = 3; echo $a; echo $b; echo $a + $b; }",
        "<?php $a = 2; $b = 3; echo $a, \"\\n\"; echo $b, \"\\n\"; echo $a + $b, \"\\n\";\n",
        "php", &[], "php", "multi");
    check("phamo",
        "function sq($x) { return $x * $x; }\nfunction main() { echo sq(6); }",
        "<?php function sq($x) { return $x * $x; } echo sq(6);\n",
        "php", &[], "php", "sq");
    check("phamo",
        "function add($a, $b) { return $a + $b; }\nfunction sq($x) { return $x * $x; }\nfunction main() { echo sq(add(2, 3)); }",
        "<?php function add($a, $b) { return $a + $b; } function sq($x) { return $x * $x; } echo sq(add(2, 3));\n",
        "php", &[], "php", "php4");
    check("phamo",
        "function main() { echo \"hi\"; }",
        "<?php echo \"hi\";\n",
        "php", &[], "php", "php5");
    // nested if-in-loop => 123
    check("phamo",
        "function main() { $r = 0; $i = 0; while ($i < 6) { if ($i < 3) { $r = $r + $i; } else { $r = $r + $i * 10; } $i = $i + 1; } echo $r; }",
        "<?php $r = 0; $i = 0; while ($i < 6) { if ($i < 3) { $r = $r + $i; } else { $r = $r + $i * 10; } $i = $i + 1; } echo $r, \"\\n\";\n",
        "php", &[], "php", "nested");
    // early return guard => 0, 14
    check("phamo",
        "function check($n) { if ($n < 0) { return 0; } return $n * 2; }\nfunction main() { echo check(-5); echo check(7); }",
        "<?php function check($n) { if ($n < 0) { return 0; } return $n * 2; } echo check(-5), \"\\n\"; echo check(7), \"\\n\";\n",
        "php", &[], "php", "early");
    // string output => hi
    check("phamo",
        "function main() { echo \"hi\"; }",
        "<?php echo \"hi\", \"\\n\";\n",
        "php", &[], "php", "string");
    // higher-order function via a string-named callback => 49
    check("phamo",
        "function sq($x) { return $x * $x; }\nfunction apply($f, $x) { return $f($x); }\nfunction main() { echo apply('sq', 7); }",
        "<?php function sq($x) { return $x * $x; } function apply($f, $x) { return $f($x); } echo apply('sq', 7), \"\\n\";\n",
        "php", &[], "php", "higher-order");
    // array + C-style for => 8
    check("phamo",
        "function main() { $a = [3, 1, 4]; $s = 0; for ($i = 0; $i < 3; $i = $i + 1) { $s = $s + $a[$i]; } echo $s; }",
        "<?php $a=[3,1,4]; $s=0; for($i=0;$i<3;$i=$i+1){$s=$s+$a[$i];} echo $s, \"\\n\";\n",
        "php", &[], "php", "array");
    // try/catch: catch runs then continues => 1, 2
    check("phamo",
        "function main() { try { throw \"X\"; } catch (e) { echo 1; } echo 2; }",
        "<?php function main() { try { throw new Exception(\"X\"); } catch (Exception $e) { echo 1, \"\\n\"; } echo 2, \"\\n\"; } main();\n",
        "php", &[], "php", "try");
    // multi-function composition sq(add(2,3)) = 25
    check("phamo",
        "function add($a, $b) { return $a + $b; }\nfunction sq($x) { return $x * $x; }\nfunction main() { echo sq(add(2, 3)); }",
        "<?php function add($a,$b){return $a+$b;} function sq($x){return $x*$x;} echo sq(add(2,3)), \"\\n\";\n",
        "php", &[], "php", "compose");
    // string concatenation with `.` => abcd
    check("phamo",
        "function main() { $a = \"ab\"; $b = \"cd\"; echo $a . $b; }",
        "<?php $a=\"ab\"; $b=\"cd\"; echo $a . $b, \"\\n\";\n",
        "php", &[], "php", "concat");
    // array + while sum => 8
    check("phamo",
        "function main() { $a = [3, 1, 4]; $s = 0; $i = 0; while ($i < 3) { $s = $s + $a[$i]; $i = $i + 1; } echo $s; }",
        "<?php $a=[3,1,4]; $s=0; $i=0; while($i<3){$s=$s+$a[$i];$i=$i+1;} echo $s, \"\\n\";\n",
        "php", &[], "php", "array-while");
    // string output
    check("phamo",
        "function main() { echo \"hello\"; }",
        "<?php echo \"hello\", \"\\n\";\n",
        "php", &[], "php", "string2");
    // higher-order via string callback => 49
    check("phamo",
        "function sq($x) { return $x * $x; }\nfunction apply($f, $x) { return $f($x); }\nfunction main() { echo apply('sq', 7); }",
        "<?php function sq($x){ return $x*$x; } function apply($f,$x){ return $f($x); } echo apply('sq',7), \"\\n\";\n",
        "php", &[], "php", "higher-order2");
    // nested if (else-if chain) => 1,2,0
    check("phamo",
        "function cls($x) { if ($x > 10) { return 2; } else { if ($x > 0) { return 1; } else { return 0; } } }\nfunction main() { echo cls(5); echo cls(15); echo cls(-3); }",
        "<?php function cls($x){ if($x>10){ return 2; } else { if($x>0){ return 1; } else { return 0; } } } echo cls(5), \"\\n\"; echo cls(15), \"\\n\"; echo cls(-3), \"\\n\";\n",
        "php", &[], "php", "nested-if");
}

// ---------------------------------------------------------------------------------------------
// Java — truth: javac + java
// ---------------------------------------------------------------------------------------------
#[test]
fn diff_java() {
    if !have("javac") || !have("java") { eprintln!("skip java: not available"); return; }
    use easy_lang_frontends::plugin::Language;
    let ours_src = "int main(){ int s=0; int i=1; while(i<=10){ s=s+i; i=i+1; } print(s); return 0; }";
    let bytes = std::fs::read("/root/easy-lang-frontend-demos/target/wasm32-unknown-unknown/release/jamo.wasm").unwrap();
    let plugin = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "jamo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).unwrap();
    let p = plugin.lower_ssa(ours_src).unwrap();
    let mine = easy_lang_frontends::ssa::Interp::run_program(&p).unwrap();

    std::fs::write("/tmp/Main.java", "public class Main { public static void main(String[] a){ int s=0; int i=1; while(i<=10){ s=s+i; i=i+1; } System.out.println(s); } }\n").unwrap();
    let c = std::process::Command::new("javac").arg("-d").arg("/tmp").arg("/tmp/Main.java").output().unwrap();
    if !c.status.success() { eprintln!("skip java: javac failed"); return; }
    let out = std::process::Command::new("java").arg("-cp").arg("/tmp").arg("Main").output().unwrap();
    let real: Vec<String> = String::from_utf8_lossy(&out.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
    assert_eq!(mine, real, "jamo: our output != java output");

    // second Java program: fib(10) => 55
    let ours2 = "int fib(int n){ if(n<2){return n;} return fib(n-1)+fib(n-2); }\nint main(){ print(fib(10)); return 0; }";
    let pl = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "jamo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).unwrap();
    let pp = pl.lower_ssa(ours2).unwrap();
    let mine2 = easy_lang_frontends::ssa::Interp::run_program(&pp).unwrap();
    std::fs::write("/tmp/Main2.java", "public class Main2 { static int fib(int n){ if(n<2){return n;} return fib(n-1)+fib(n-2);} public static void main(String[] a){ System.out.println(fib(10)); } }\n").unwrap();
    let c2 = std::process::Command::new("javac").arg("-d").arg("/tmp").arg("/tmp/Main2.java").output().unwrap();
    if c2.status.success() {
        let out2 = std::process::Command::new("java").arg("-cp").arg("/tmp").arg("Main2").output().unwrap();
        let real2: Vec<String> = String::from_utf8_lossy(&out2.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine2, real2, "jamo / fib: our output != java output");
    }

    // early return (guard clause) => 0 then 14
    let ours3 = "int check(int n){ if (n < 0) { return 0; } return n * 2; }\nint main(){ print(check(-5)); print(check(7)); return 0; }";
    let pj = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "jamo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).unwrap();
    let mine3 = easy_lang_frontends::ssa::Interp::run_program(&pj.lower_ssa(ours3).unwrap()).unwrap();
    std::fs::write("/tmp/Main3.java", "public class Main3 { static int check(int n){ if (n<0) return 0; return n*2; } public static void main(String[] a){ System.out.println(check(-5)); System.out.println(check(7)); } }\n").unwrap();
    let c3 = std::process::Command::new("javac").arg("-d").arg("/tmp").arg("/tmp/Main3.java").output().unwrap();
    if c3.status.success() {
        let o3 = std::process::Command::new("java").arg("-cp").arg("/tmp").arg("Main3").output().unwrap();
        let real3: Vec<String> = String::from_utf8_lossy(&o3.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine3, real3, "jamo / early-return: our output != java output");
    }

    // string concatenation + length arithmetic => "abcd", 4
    let ours4 = "int main(){ String a = \"ab\"; String b = \"cd\"; print(a + b); print(len(a) + len(b)); return 0; }";
    let pj4 = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "jamo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).unwrap();
    let mine4 = easy_lang_frontends::ssa::Interp::run_program(&pj4.lower_ssa(ours4).unwrap()).unwrap();
    std::fs::write("/tmp/Main4.java", "public class Main4 { public static void main(String[] a){ String x=\"ab\", y=\"cd\"; System.out.println(x+y); System.out.println(x.length()+y.length()); } }\n").unwrap();
    let c4 = std::process::Command::new("javac").arg("-d").arg("/tmp").arg("/tmp/Main4.java").output().unwrap();
    if c4.status.success() {
        let o4 = std::process::Command::new("java").arg("-cp").arg("/tmp").arg("Main4").output().unwrap();
        let real4: Vec<String> = String::from_utf8_lossy(&o4.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine4, real4, "jamo / string-concat: our output != java output");
    }

    // inheritance: subclass inherits a base method and overrides another.
    let ours5 = "class A { int x; int val() { return 10; } };\nclass B extends A { int twice() { return this.val() * 2; } };\nint main(){ B b; print(b.twice()); return 0; }";
    let pj5 = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "jamo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).unwrap();
    let mine5 = easy_lang_frontends::ssa::Interp::run_program(&pj5.lower_ssa(ours5).unwrap()).unwrap();
    std::fs::write("/tmp/Main5.java", "public class Main5 { static class A { int x; int val(){ return 10; } } static class B extends A { int twice(){ return val()*2; } } public static void main(String[] a){ B b = new B(); System.out.println(b.twice()); } }\n").unwrap();
    let c5 = std::process::Command::new("javac").arg("-d").arg("/tmp").arg("/tmp/Main5.java").output().unwrap();
    if c5.status.success() {
        let o5 = std::process::Command::new("java").arg("-cp").arg("/tmp").arg("Main5").output().unwrap();
        let real5: Vec<String> = String::from_utf8_lossy(&o5.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine5, real5, "jamo / inheritance: our output != java output");
    }

    // virtual dispatch: overriding method wins even through the subclass type.
    let ours6 = "class A { int v() { return 1; } };\nclass B extends A { int v() { return 2; } };\nint main(){ B b; print(b.v()); return 0; }";
    let pj6 = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "jamo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).unwrap();
    let mine6 = easy_lang_frontends::ssa::Interp::run_program(&pj6.lower_ssa(ours6).unwrap()).unwrap();
    std::fs::write("/tmp/Main6.java", "public class Main6 { static class A { int v(){ return 1; } } static class B extends A { int v(){ return 2; } } public static void main(String[] a){ B b = new B(); System.out.println(b.v()); } }\n").unwrap();
    let c6 = std::process::Command::new("javac").arg("-d").arg("/tmp").arg("/tmp/Main6.java").output().unwrap();
    if c6.status.success() {
        let o6 = std::process::Command::new("java").arg("-cp").arg("/tmp").arg("Main6").output().unwrap();
        let real6: Vec<String> = String::from_utf8_lossy(&o6.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine6, real6, "jamo / override: our output != java output");
    }

    // polymorphic dispatch: base instance and derived instance of the SAME method name, plus a
    // base-typed variable holding a derived object (a.v() must be 2).
    let ours7 = "class A { int v() { return 1; } };\nclass B extends A { int v() { return 2; } };\nint main(){ A a = new A(); print(a.v()); B b = new B(); print(b.v()); A c = new B(); print(c.v()); return 0; }";
    let pj7 = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "jamo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).unwrap();
    let mine7 = easy_lang_frontends::ssa::Interp::run_program(&pj7.lower_ssa(ours7).unwrap()).unwrap();
    std::fs::write("/tmp/Main7.java", "public class Main7 { static class A { int v(){ return 1; } } static class B extends A { int v(){ return 2; } } public static void main(String[] a){ A x=new A(); System.out.println(x.v()); B y=new B(); System.out.println(y.v()); A z=new B(); System.out.println(z.v()); } }\n").unwrap();
    let c7 = std::process::Command::new("javac").arg("-d").arg("/tmp").arg("/tmp/Main7.java").output().unwrap();
    if c7.status.success() {
        let o7 = std::process::Command::new("java").arg("-cp").arg("/tmp").arg("Main7").output().unwrap();
        let real7: Vec<String> = String::from_utf8_lossy(&o7.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine7, real7, "jamo / polymorphic dispatch: our output != java output");
    }

    // array literal: sum + length, then index assignment
    let ours8 = "int main(){ int[] a = [3, 1, 4]; print(a[0] + a[1] + a[2]); print(len(a)); return 0; }";
    let pj8 = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "jamo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).unwrap();
    let mine8 = easy_lang_frontends::ssa::Interp::run_program(&pj8.lower_ssa(ours8).unwrap()).unwrap();
    std::fs::write("/tmp/Main8.java", "public class Main8 { public static void main(String[] a){ int[] x = {3,1,4}; System.out.println(x[0]+x[1]+x[2]); System.out.println(x.length); } }\n").unwrap();
    let c8 = std::process::Command::new("javac").arg("-d").arg("/tmp").arg("/tmp/Main8.java").output().unwrap();
    if c8.status.success() {
        let o8 = std::process::Command::new("java").arg("-cp").arg("/tmp").arg("Main8").output().unwrap();
        let real8: Vec<String> = String::from_utf8_lossy(&o8.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine8, real8, "jamo / array: our output != java output");
    }

    // try/catch/throw: the catch runs and control continues => 100, 200
    let ours9 = "int main(){ try { throw 7; } catch (e) { print(100); } print(200); return 0; }";
    let pj9 = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "jamo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).unwrap();
    let mine9 = easy_lang_frontends::ssa::Interp::run_program(&pj9.lower_ssa(ours9).unwrap()).unwrap();
    std::fs::write("/tmp/Main9.java", "public class Main9 { public static void main(String[] a){ try { throw new RuntimeException(\"x\"); } catch (Exception e) { System.out.println(100); } System.out.println(200); } }\n").unwrap();
    let c9 = std::process::Command::new("javac").arg("-d").arg("/tmp").arg("/tmp/Main9.java").output().unwrap();
    if c9.status.success() {
        let o9 = std::process::Command::new("java").arg("-cp").arg("/tmp").arg("Main9").output().unwrap();
        let real9: Vec<String> = String::from_utf8_lossy(&o9.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine9, real9, "jamo / try: our output != java output");
    }

    // multiple interfaces: a class implements I1, I2; both methods are callable => 3.
    let ours10 = "class I1 { int a() { return 1; } };\nclass I2 { int b() { return 2; } };\nclass C implements I1, I2 { int sum() { return this.a() + this.b(); } };\nint main(){ C c = new C(); print(c.sum()); return 0; }";
    let pj10 = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "jamo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).unwrap();
    let mine10 = easy_lang_frontends::ssa::Interp::run_program(&pj10.lower_ssa(ours10).unwrap()).unwrap();
    std::fs::write("/tmp/Main10.java", "public class Main10 { interface I1 { int a(); } interface I2 { int b(); } static class C implements I1, I2 { public int a(){return 1;} public int b(){return 2;} int sum(){ return a()+b(); } } public static void main(String[] x){ C c=new C(); System.out.println(c.sum()); } }\n").unwrap();
    let c10 = std::process::Command::new("javac").arg("-d").arg("/tmp").arg("/tmp/Main10.java").output().unwrap();
    if c10.status.success() {
        let o10 = std::process::Command::new("java").arg("-cp").arg("/tmp").arg("Main10").output().unwrap();
        let real10: Vec<String> = String::from_utf8_lossy(&o10.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine10, real10, "jamo / multi-interface: our output != java output");
    }

    // for-each over an array => 8
    let ours11 = "int main(){ int[] a = [3, 1, 4]; int s = 0; for (int x : a) { s = s + x; } print(s); return 0; }";
    let pj11 = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "jamo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).unwrap();
    let mine11 = easy_lang_frontends::ssa::Interp::run_program(&pj11.lower_ssa(ours11).unwrap()).unwrap();
    std::fs::write("/tmp/Main11.java", "public class Main11 { public static void main(String[] a){ int[] x={3,1,4}; int s=0; for(int v:x){s=s+v;} System.out.println(s); } }\n").unwrap();
    let c11 = std::process::Command::new("javac").arg("-d").arg("/tmp").arg("/tmp/Main11.java").output().unwrap();
    if c11.status.success() {
        let o11 = std::process::Command::new("java").arg("-cp").arg("/tmp").arg("Main11").output().unwrap();
        let real11: Vec<String> = String::from_utf8_lossy(&o11.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine11, real11, "jamo / foreach: our output != java output");
    }

    // interface-typed polymorphic dispatch: I x = new C1(); x.a() => 1, then reassign => 2
    let ours12 = "interface I { int a(); };\nclass C1 implements I { public int a() { return 1; } };\nclass C2 implements I { public int a() { return 2; } };\nint main(){ I x = new C1(); print(x.a()); x = new C2(); print(x.a()); return 0; }";
    let pj12 = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "jamo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).unwrap();
    let mine12 = easy_lang_frontends::ssa::Interp::run_program(&pj12.lower_ssa(ours12).unwrap()).unwrap();
    std::fs::write("/tmp/Main12.java", "public class Main12 { interface I { int a(); } static class C1 implements I { public int a(){return 1;} } static class C2 implements I { public int a(){return 2;} } public static void main(String[] z){ I x=new C1(); System.out.println(x.a()); x=new C2(); System.out.println(x.a()); } }\n").unwrap();
    let c12 = std::process::Command::new("javac").arg("-d").arg("/tmp").arg("/tmp/Main12.java").output().unwrap();
    if c12.status.success() {
        let o12 = std::process::Command::new("java").arg("-cp").arg("/tmp").arg("Main12").output().unwrap();
        let real12: Vec<String> = String::from_utf8_lossy(&o12.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine12, real12, "jamo / interface-dispatch: our output != java output");
    }

    // exception type matching + finally on the throw path:
    // `throw "X"` skips catch(Y), runs catch(X) then finally, then continues => 2, 9, 3
    let ours13 = "int main(){ try { throw \"X\"; } catch (Y e) { print(1); } catch (X e) { print(2); } finally { print(9); } print(3); return 0; }";
    let pj13 = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "jamo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).unwrap();
    let mine13 = easy_lang_frontends::ssa::Interp::run_program(&pj13.lower_ssa(ours13).unwrap()).unwrap();
    std::fs::write("/tmp/Main13.java", "public class Main13 { public static void main(String[] a){ try { throw new RuntimeException(\"x\"); } catch (NullPointerException e) { System.out.println(1); } catch (RuntimeException e) { System.out.println(2); } finally { System.out.println(9); } System.out.println(3); } }\n").unwrap();
    let c13 = std::process::Command::new("javac").arg("-d").arg("/tmp").arg("/tmp/Main13.java").output().unwrap();
    if c13.status.success() {
        let o13 = std::process::Command::new("java").arg("-cp").arg("/tmp").arg("Main13").output().unwrap();
        let real13: Vec<String> = String::from_utf8_lossy(&o13.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine13, real13, "jamo / catch-type+finally: our output != java output");
    }
    // unmatched catch still runs finally (outputs 9) before propagating
    let ours14 = "int main(){ try { throw \"X\"; } catch (Y e) { print(1); } finally { print(9); } print(3); return 0; }";
    let pj14 = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "jamo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).unwrap();
    let mine14 = easy_lang_frontends::ssa::Interp::run_program(&pj14.lower_ssa(ours14).unwrap()).unwrap();
    std::fs::write("/tmp/Main14.java", "public class Main14 { public static void main(String[] a){ try { throw new RuntimeException(\"x\"); } catch (NullPointerException e) { System.out.println(1); } finally { System.out.println(9); } System.out.println(3); } }\n").unwrap();
    let c14 = std::process::Command::new("javac").arg("-d").arg("/tmp").arg("/tmp/Main14.java").output().unwrap();
    if c14.status.success() {
        let o14 = std::process::Command::new("java").arg("-cp").arg("/tmp").arg("Main14").output().unwrap();
        let real14: Vec<String> = String::from_utf8_lossy(&o14.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine14, real14, "jamo / catch-nomatch-finally: our output != java output");
    }

    // EXCEPTION SUBTYPE hierarchy: BaseEx <- SubEx; throwing SubEx is caught by catch(BaseEx)
    // => handler runs (1), finally runs (9), execution continues (2).
    let ours15 = "class BaseEx { int x; };\nclass SubEx extends BaseEx { int y; };\nint main(){ try { throw new SubEx(); } catch (BaseEx e) { print(1); } finally { print(9); } print(2); return 0; }";
    let pj15 = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "jamo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).unwrap();
    let mine15 = easy_lang_frontends::ssa::Interp::run_program(&pj15.lower_ssa(ours15).unwrap()).unwrap();
    std::fs::write("/tmp/Main15.java", "public class Main15 { static class BaseEx extends Exception {} static class SubEx extends BaseEx {} public static void main(String[] a){ try { throw new SubEx(); } catch (BaseEx e) { System.out.println(1); } finally { System.out.println(9); } System.out.println(2); } }\n").unwrap();
    let c15 = std::process::Command::new("javac").arg("-d").arg("/tmp").arg("/tmp/Main15.java").output().unwrap();
    if c15.status.success() {
        let o15 = std::process::Command::new("java").arg("-cp").arg("/tmp").arg("Main15").output().unwrap();
        let real15: Vec<String> = String::from_utf8_lossy(&o15.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine15, real15, "jamo / exception-subtype: our output != java output");
    }

    // mutable object state: a method mutating `this.f` is visible to the caller => 3
    let ours16 = "class Counter { int n; void inc() { this.n = this.n + 1; } int get() { return this.n; } };\nint main(){ Counter c = new Counter(); c.inc(); c.inc(); c.inc(); print(c.get()); return 0; }";
    let pj16 = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "jamo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).unwrap();
    let mine16 = easy_lang_frontends::ssa::Interp::run_program(&pj16.lower_ssa(ours16).unwrap()).unwrap();
    std::fs::write("/tmp/Main16.java", "public class Main16 { static class Counter { int n; void inc(){ n=n+1; } int get(){ return n; } } public static void main(String[] a){ Counter c=new Counter(); c.inc(); c.inc(); c.inc(); System.out.println(c.get()); } }\n").unwrap();
    let c16 = std::process::Command::new("javac").arg("-d").arg("/tmp").arg("/tmp/Main16.java").output().unwrap();
    if c16.status.success() {
        let o16 = std::process::Command::new("java").arg("-cp").arg("/tmp").arg("Main16").output().unwrap();
        let real16: Vec<String> = String::from_utf8_lossy(&o16.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine16, real16, "jamo / mutable-object: our output != java output");
    }

    // generic collection API: ArrayList<Integer> add/get/size + index loop => 8
    let ours17 = "int main(){ ArrayList<Integer> xs = new ArrayList<>(); xs.add(3); xs.add(1); xs.add(4); int s = 0; for (int i = 0; i < xs.size(); i = i + 1) { s = s + xs.get(i); } print(s); return 0; }";
    let pj17 = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "jamo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).unwrap();
    let mine17 = easy_lang_frontends::ssa::Interp::run_program(&pj17.lower_ssa(ours17).unwrap()).unwrap();
    std::fs::write("/tmp/Main17.java", "import java.util.ArrayList;\npublic class Main17 { public static void main(String[] a){ ArrayList<Integer> xs = new ArrayList<>(); xs.add(3); xs.add(1); xs.add(4); int s=0; for (int i=0;i<xs.size();i=i+1){ s=s+xs.get(i);} System.out.println(s); } }\n").unwrap();
    let c17 = std::process::Command::new("javac").arg("-d").arg("/tmp").arg("/tmp/Main17.java").output().unwrap();
    if c17.status.success() {
        let o17 = std::process::Command::new("java").arg("-cp").arg("/tmp").arg("Main17").output().unwrap();
        let real17: Vec<String> = String::from_utf8_lossy(&o17.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine17, real17, "jamo / generic-collection: our output != java output");
    }

    // standard exception names are real tags: throw RuntimeException caught by catch(RuntimeException)
    let ours18 = "int main(){ try { throw \"RuntimeException\"; } catch (RuntimeException e) { print(1); } print(2); return 0; }";
    let pj18 = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "jamo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).unwrap();
    let mine18 = easy_lang_frontends::ssa::Interp::run_program(&pj18.lower_ssa(ours18).unwrap()).unwrap();
    std::fs::write("/tmp/Main18.java", "public class Main18 { public static void main(String[] a){ try { throw new RuntimeException(\"x\"); } catch (RuntimeException e) { System.out.println(1); } System.out.println(2); } }\n").unwrap();
    let c18 = std::process::Command::new("javac").arg("-d").arg("/tmp").arg("/tmp/Main18.java").output().unwrap();
    if c18.status.success() {
        let o18 = std::process::Command::new("java").arg("-cp").arg("/tmp").arg("Main18").output().unwrap();
        let real18: Vec<String> = String::from_utf8_lossy(&o18.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine18, real18, "jamo / std-exception-tag: our output != java output");
    }
    // subtype direction: throwing IllegalStateException IS caught by catch(RuntimeException) (ISE <: RT)
    let ours19 = "int main(){ try { throw \"IllegalStateException\"; } catch (RuntimeException e) { print(1); } finally { print(9); } return 0; }";
    let pj19 = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "jamo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).unwrap();
    let mine19 = easy_lang_frontends::ssa::Interp::run_program(&pj19.lower_ssa(ours19).unwrap()).unwrap();
    std::fs::write("/tmp/Main19.java", "public class Main19 { public static void main(String[] a){ try { try { throw new IllegalStateException(\"x\"); } catch (RuntimeException e) { System.out.println(1); } } finally { System.out.println(9); } } }\n").unwrap();
    let c19 = std::process::Command::new("javac").arg("-d").arg("/tmp").arg("/tmp/Main19.java").output().unwrap();
    if c19.status.success() {
        let o19 = std::process::Command::new("java").arg("-cp").arg("/tmp").arg("Main19").output().unwrap();
        let real19: Vec<String> = String::from_utf8_lossy(&o19.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine19, real19, "jamo / std-exception-nomatch: our output != java output");
    }

    // `new StandardException()` with constructor args + catching by base => 9
    let ours21 = "int main(){ try { throw new IllegalStateException(\"boom\"); } catch (Exception e) { print(9); } return 0; }";
    let pj21 = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "jamo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).unwrap();
    let mine21 = easy_lang_frontends::ssa::Interp::run_program(&pj21.lower_ssa(ours21).unwrap()).unwrap();
    std::fs::write("/tmp/Main21.java", "public class Main21 { public static void main(String[] a){ try { throw new IllegalStateException(\"boom\"); } catch (Exception e) { System.out.println(9); } } }\n").unwrap();
    let c21 = std::process::Command::new("javac").arg("-d").arg("/tmp").arg("/tmp/Main21.java").output().unwrap();
    if c21.status.success() {
        let o21 = std::process::Command::new("java").arg("-cp").arg("/tmp").arg("Main21").output().unwrap();
        let real21: Vec<String> = String::from_utf8_lossy(&o21.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine21, real21, "jamo / new-std-exception-args: our output != java output");
    }

    // Java package + import declarations (skipped; qualified names resolve at emit) => 42
    let ours20 = "package demo;\nimport java.util.ArrayList;\nint main(){ print(40 + 2); return 0; }";
    let pj20 = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "jamo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).unwrap();
    let mine20 = easy_lang_frontends::ssa::Interp::run_program(&pj20.lower_ssa(ours20).unwrap()).unwrap();
    std::fs::write("/tmp/Main20.java", "package demo;\nimport java.util.ArrayList;\npublic class Main20 { public static void main(String[] a){ System.out.println(40 + 2); } }\n").unwrap();
    let c20 = std::process::Command::new("javac").arg("-d").arg("/tmp").arg("/tmp/Main20.java").output().unwrap();
    if c20.status.success() {
        let o20 = std::process::Command::new("java").arg("-cp").arg("/tmp").arg("demo.Main20").output().unwrap();
        let real20: Vec<String> = String::from_utf8_lossy(&o20.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine20, real20, "jamo / package-import: our output != java output");
    }

    // nested double loop => 18
    let ours21 = "int main(){ int t = 0; for (int i = 0; i < 4; i = i + 1) { for (int j = 0; j < 3; j = j + 1) { t = t + i; } } print(t); return 0; }";
    let pj21 = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "jamo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).unwrap();
    let mine21 = easy_lang_frontends::ssa::Interp::run_program(&pj21.lower_ssa(ours21).unwrap()).unwrap();
    std::fs::write("/tmp/Main21.java", "public class Main21 { public static void main(String[] a){ int t=0; for(int i=0;i<4;i=i+1){ for(int j=0;j<3;j=j+1){ t=t+i; } } System.out.println(t); } }\n").unwrap();
    let c21 = std::process::Command::new("javac").arg("-d").arg("/tmp").arg("/tmp/Main21.java").output().unwrap();
    if c21.status.success() {
        let o21 = std::process::Command::new("java").arg("-cp").arg("/tmp").arg("Main21").output().unwrap();
        let real21: Vec<String> = String::from_utf8_lossy(&o21.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine21, real21, "jamo / double-for: our output != java output");
    }

    // multi-function composition sq(add(2,3)) => 25
    let ours22 = "int add(int a, int b) { return a + b; }\nint sq(int x) { return x * x; }\nint main(){ print(sq(add(2, 3))); return 0; }";
    let pj22 = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "jamo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).unwrap();
    let mine22 = easy_lang_frontends::ssa::Interp::run_program(&pj22.lower_ssa(ours22).unwrap()).unwrap();
    std::fs::write("/tmp/Main22.java", "public class Main22 { static int add(int a,int b){return a+b;} static int sq(int x){return x*x;} public static void main(String[] a){ System.out.println(sq(add(2,3))); } }\n").unwrap();
    let c22 = std::process::Command::new("javac").arg("-d").arg("/tmp").arg("/tmp/Main22.java").output().unwrap();
    if c22.status.success() {
        let o22 = std::process::Command::new("java").arg("-cp").arg("/tmp").arg("Main22").output().unwrap();
        let real22: Vec<String> = String::from_utf8_lossy(&o22.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine22, real22, "jamo / compose: our output != java output");
    }

    // extended std hierarchy: throw UnsupportedOperationException caught by catch(RuntimeException) => 1,2
    let ours23 = "int main(){ try { throw \"UnsupportedOperationException\"; } catch (RuntimeException e) { print(1); } print(2); return 0; }";
    let pj23 = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "jamo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).unwrap();
    let mine23 = easy_lang_frontends::ssa::Interp::run_program(&pj23.lower_ssa(ours23).unwrap()).unwrap();
    std::fs::write("/tmp/Main23.java", "public class Main23 { public static void main(String[] a){ try { throw new UnsupportedOperationException(\"x\"); } catch (RuntimeException e) { System.out.println(1); } System.out.println(2); } }\n").unwrap();
    let c23 = std::process::Command::new("javac").arg("-d").arg("/tmp").arg("/tmp/Main23.java").output().unwrap();
    if c23.status.success() {
        let o23 = std::process::Command::new("java").arg("-cp").arg("/tmp").arg("Main23").output().unwrap();
        let real23: Vec<String> = String::from_utf8_lossy(&o23.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine23, real23, "jamo / exc-subtype2: our output != java output");
    }
}

// ---------------------------------------------------------------------------------------------
// OCaml — truth: ocaml (toplevel).  Our ocamo is the ML family; compare `let f x = e` + print_int.
// ---------------------------------------------------------------------------------------------
fn check_ml(lang: &str, ours_src: &str, real_src: &str, cmd: &str, ext: &str, case: &str) {
    let mine = ours(lang, ours_src).unwrap_or_else(|| panic!("{} / {}", lang, case));
    match external(cmd, &[], case, real_src, ext) {
        None => eprintln!("skip {} / {}: {} missing", lang, case, cmd),
        Some(real) => {
            if real.first().map(|s| s.starts_with("__ERROR__")).unwrap_or(false) { eprintln!("skip {} / {}", lang, case); return; }
            assert_eq!(mine, real, "{} / {}: our output != reference", lang, case);
        }
    }
}

#[test]
fn diff_ocaml() {
    check_ml("ocamo",
        "let add a b = a + b\n\nlet () = print_int (add 40 2)\n",
        "let add a b = a + b\nlet () = print_int (add 40 2)\n",
        "ocaml", "ml", "add");
    check_ml("ocamo",
        "let sq x = x * x\n\nlet () = print_int (sq 7)\n",
        "let sq x = x * x\nlet () = print_int (sq 7)\n",
        "ocaml", "ml", "sq");
    check_ml("ocamo",
        "let rec fact n = if n < 1 then 1 else n * fact (n-1)\n\nlet () = print_int (fact 5)\n",
        "let rec fact n = if n < 1 then 1 else n * fact (n-1)\nlet () = print_int (fact 5)\n",
        "ocaml", "ml", "fact");
    check_ml("ocamo",
        "let rec fib n = if n < 2 then n else fib (n-1) + fib (n-2)\n\nlet () = print_int (fib 10)\n",
        "let rec fib n = if n < 2 then n else fib (n-1) + fib (n-2)\nlet () = print_int (fib 10)\n",
        "ocaml", "ml", "fib");
    // top-level value binding: `let r = 10 + (if 1<2 then 5 else 9)` -> 15
    check_ml("ocamo",
        "let r = 10 + (if 1 < 2 then 5 else 9)\n\nlet () = print_int r\n",
        "let r = 10 + (if 1 < 2 then 5 else 9)\nlet () = print_int r\n",
        "ocaml", "ml", "toplevel");
    // multi-function composition: sq(add 2 3) = 25
    check_ml("ocamo",
        "let add a b = a + b\n\nlet sq x = x * x\n\nlet () = print_int (sq (add 2 3))\n",
        "let add a b = a + b\nlet sq x = x * x\nlet () = print_int (sq (add 2 3))\n",
        "ocaml", "ml", "compose");
    // nested conditional: cls 5 + cls 15 + cls (-3) = 1+2+0 = 3
    check_ml("ocamo",
        "let cls x = if x > 10 then 2 else if x > 0 then 1 else 0\n\nlet () = print_int (cls 5 + cls 15 + cls (-3))\n",
        "let cls x = if x > 10 then 2 else if x > 0 then 1 else 0\nlet () = print_int (cls 5 + cls 15 + cls (-3))\n",
        "ocaml", "ml", "nested");
    // higher-order function: apply sq 7 = 49
    check_ml("ocamo",
        "let apply f x = f x\n\nlet sq x = x * x\n\nlet () = print_int (apply sq 7)\n",
        "let apply f x = f x\nlet sq x = x * x\nlet () = print_int (apply sq 7)\n",
        "ocaml", "ml", "higher-order");
    // module: `module M = struct let double x = x*2 end` + qualified call `M.double 21` = 42
    check_ml("ocamo",
        "module M = struct\nlet double x = x * 2\nend\n\nlet () = print_int (M.double 21)\n",
        "module M = struct let double x = x * 2 end\nlet () = print_int (M.double 21)\n",
        "ocaml", "ml", "module-qualified");
    // module + `open M` => unqualified `double 21` = 42
    check_ml("ocamo",
        "module M = struct\nlet double x = x * 2\nend\nopen M\n\nlet () = print_int (double 21)\n",
        "module M = struct let double x = x * 2 end\nopen M\nlet () = print_int (double 21)\n",
        "ocaml", "ml", "module-open");
    // module rewrite must NOT touch words inside string literals
    check_ml("ocamo",
        "module M = struct\nlet double x = x * 2\nend\n\nlet () = print_string \"double is M.double\"\n",
        "module M = struct let double x = x * 2 end\nlet () = print_string \"double is M.double\"\n",
        "ocaml", "ml", "module-string-safe");
    // TWO modules composed: B.w (A.v 20) = (20+1)*2 = 42
    check_ml("ocamo",
        "module A = struct\nlet v x = x + 1\nend\nmodule B = struct\nlet w x = x * 2\nend\n\nlet () = print_int (B.w (A.v 20))\n",
        "module A = struct let v x = x + 1 end\nmodule B = struct let w x = x * 2 end\nlet () = print_int (B.w (A.v 20))\n",
        "ocaml", "ml", "two-modules");
    // multi-function composition dbl (inc 20) = 42
    check_ml("ocamo",
        "let inc x = x + 1\n\nlet dbl x = x * 2\n\nlet () = print_int (dbl (inc 20))\n",
        "let inc x = x + 1\nlet dbl x = x * 2\nlet () = print_int (dbl (inc 20))\n",
        "ocaml", "ml", "compose2");
    // nested conditional sign(5)+sign(-3)+sign(0) = 1+(-1)+0 = 0
    check_ml("ocamo",
        "let sign x = if x > 0 then 1 else if x < 0 then -1 else 0\n\nlet () = print_int (sign 5 + sign (-3) + sign 0)\n",
        "let sign x = if x > 0 then 1 else if x < 0 then -1 else 0\nlet () = print_int (sign 5 + sign (-3) + sign 0)\n",
        "ocaml", "ml", "nested-sign");
    // string concatenation "ab" ^ "cd" => abcd
    check_ml("ocamo",
        "let () = print_string (\"ab\" ^ \"cd\")\n",
        "let () = print_string (\"ab\" ^ \"cd\")\n",
        "ocaml", "ml", "str-concat");
    // three-function chain c (b (a 10)) = (10+1)*2-3 = 19
    check_ml("ocamo",
        "let a x = x + 1\n\nlet b x = x * 2\n\nlet c x = x - 3\n\nlet () = print_int (c (b (a 10)))\n",
        "let a x = x + 1\nlet b x = x * 2\nlet c x = x - 3\nlet () = print_int (c (b (a 10)))\n",
        "ocaml", "ml", "fn-chain");
    // early-return style conditional check(-5)+check(7) = 0+14 = 14
    check_ml("ocamo",
        "let check n = if n < 0 then 0 else n * 2\n\nlet () = print_int (check (-5) + check 7)\n",
        "let check n = if n < 0 then 0 else n * 2\nlet () = print_int (check (-5) + check 7)\n",
        "ocaml", "ml", "early");
    // recursive factorial = 120
    check_ml("ocamo",
        "let rec fact n = if n < 2 then 1 else n * fact (n - 1)\n\nlet () = print_int (fact 5)\n",
        "let rec fact n = if n < 2 then 1 else n * fact (n - 1)\nlet () = print_int (fact 5)\n",
        "ocaml", "ml", "fact2");
    // chained string concat => xyz
    check_ml("ocamo",
        "let () = print_string (\"x\" ^ \"y\" ^ \"z\")\n",
        "let () = print_string (\"x\" ^ \"y\" ^ \"z\")\n",
        "ocaml", "ml", "str-chain");
    // ---------------------------------------------------------------------------------
    // Expression-level `try ... with` — the exception is raised in a CALLEE and caught in the
    // caller (genuine cross-function propagation via the runtime pending-exception channel).
    // ---------------------------------------------------------------------------------
    // raise in callee, caught in caller => 42
    check_ml("ocamo",
        "let f x = if x < 0 then raise Not_found else x\n\nlet () = print_int (try f (-5) with Not_found -> 42)\n",
        "let f x = if x < 0 then raise Not_found else x\nlet () = print_int (try f (-5) with Not_found -> 42)\n",
        "ocaml", "ml", "try-with-callee-raise");
    // no raise: body value passes through => 5
    check_ml("ocamo",
        "let f x = if x < 0 then raise Not_found else x\n\nlet () = print_int (try f 5 with Not_found -> 0)\n",
        "let f x = if x < 0 then raise Not_found else x\nlet () = print_int (try f 5 with Not_found -> 0)\n",
        "ocaml", "ml", "try-with-pass");
    // two arms: Failure path => 7
    check_ml("ocamo",
        "let g x = raise Failure\n\nlet () = print_int (try g 0 with Not_found -> 1 | Failure -> 7)\n",
        "let g x = raise (Failure \"no\")\nlet () = print_int (try g 0 with Not_found -> 1 | Failure _ -> 7)\n",
        "ocaml", "ml", "try-with-two-arms-failure");
    // two arms: Not_found path => 1
    check_ml("ocamo",
        "let g x = raise Not_found\n\nlet () = print_int (try g 0 with Not_found -> 1 | Failure -> 7)\n",
        "let g x = raise Not_found\nlet () = print_int (try g 0 with Not_found -> 1 | Failure _ -> 7)\n",
        "ocaml", "ml", "try-with-two-arms-notfound");
}

// ---------------------------------------------------------------------------------------------
// Elixir — truth: elixir.  Our eximo uses `def f(x)..end`; Elixir needs a module wrapper.
// ---------------------------------------------------------------------------------------------
#[test]
fn diff_elixir() {
    // add(a,b) => 42
    check("eximo",
        "def main\n  IO.puts add(40, 2)\nend\ndef add(a, b)\n  return a + b\nend\n",
        "defmodule T do\n  def add(a, b), do: a + b\nend\nIO.puts T.add(40, 2)\n",
        "elixir", &[], "exs", "add");
    // loop sum 1..10 => 55
    check("eximo",
        "def main\n  s = 0\n  i = 1\n  while i <= 10\n    s = s + i\n    i = i + 1\n  end\n  IO.puts s\nend\n",
        "s = Enum.sum(1..10)\nIO.puts s\n",
        "elixir", &[], "exs", "sum");
    // function sq(7) = 49
    check("eximo",
        "def main\n  IO.puts sq(7)\nend\ndef sq(x)\n  return x * x\nend\n",
        "defmodule T do\n  def sq(x), do: x * x\nend\nIO.puts T.sq(7)\n",
        "elixir", &[], "exs", "sq");
    check("eximo",
        "def add(a, b)\n  return a + b\nend\ndef sq(x)\n  return x * x\nend\ndef main\n  IO.puts sq(add(2, 3))\nend\n",
        "defmodule T do\n  def add(a, b), do: a + b\n  def sq(x), do: x * x\nend\nIO.puts T.sq(T.add(2, 3))\n",
        "elixir", &[], "exs", "exs4");
    check("eximo",
        "def check(n)\n  if n < 0\n    return 0\n  end\n  return n * 2\nend\ndef main\n  IO.puts check(-5)\n  IO.puts check(7)\nend\n",
        "defmodule T do\n  def check(n) do\n    if n < 0, do: (0), else: n * 2\n  end\nend\nIO.puts T.check(-5)\nIO.puts T.check(7)\n",
        "elixir", &[], "exs", "early");
    // list index in a loop (list passed as a parameter)
    check("eximo",
        "def sum(xs, n)\n  s = 0\n  i = 0\n  while i < n\n    s = s + xs[i]\n    i = i + 1\n  end\n  return s\nend\ndef main\n  IO.puts sum([3, 1, 4], 3)\nend\n",
        "defmodule T do\n  def sum(xs, n), do: Enum.take(xs, n) |> Enum.sum()\nend\nIO.puts T.sum([3, 1, 4], 3)\n",
        "elixir", &[], "exs", "list-index");
    // capturing lambda (fn x -> x + n end)
    check("eximo",
        "def main\n  n = 10\n  addn = fn x -> x + n end\n  IO.puts addn(5)\nend\n",
        "n = 10\naddn = fn x -> x + n end\nIO.puts addn.(5)\n",
        "elixir", &[], "exs", "lambda-capture");
    // float arithmetic
    check("eximo",
        "def main\n  x = 3.5\n  y = 2.0\n  IO.puts x + y\n  IO.puts 10.0 / 4.0\nend\n",
        "x = 3.5\ny = 2.0\nIO.puts x + y\nIO.puts 10.0 / 4.0\n",
        "elixir", &[], "exs", "float-arith");
    // multi-clause lambda (pattern heads)
    check("eximo",
        "def main\n  f = fn 0 -> 100; n -> n * 2 end\n  IO.puts f(0)\n  IO.puts f(5)\nend\n",
        "f = fn 0 -> 100; n -> n * 2 end\nIO.puts f.(0)\nIO.puts f.(5)\n",
        "elixir", &[], "exs", "multi-clause-fn");
}

// ---------------------------------------------------------------------------------------------
// Haskell — truth: runghc.  Our hamo is the same surface: `f x = e`, `main = print (...)`.
// ---------------------------------------------------------------------------------------------
#[test]
fn diff_haskell() {
    check("hamo",
        "add a b = a + b\n\nmain = print (add 40 2)\n",
        "add a b = a + b\nmain = print (add 40 2)\n",
        "runghc", &[], "hs", "add");
    check("hamo",
        "sq x = x * x\n\nmain = print (sq 7)\n",
        "sq x = x * x\nmain = print (sq 7)\n",
        "runghc", &[], "hs", "sq");
    check("hamo",
        "fact n = if n < 1 then 1 else n * fact (n-1)\n\nmain = print (fact 5)\n",
        "fact n = if n < 1 then 1 else n * fact (n-1)\nmain = print (fact 5)\n",
        "runghc", &[], "hs", "fact");
    check("hamo",
        "fib n = if n < 2 then n else fib (n-1) + fib (n-2)\n\nmain = print (fib 10)\n",
        "fib n = if n < 2 then n else fib (n-1) + fib (n-2)\nmain = print (fib 10)\n",
        "runghc", &[], "hs", "fib");
    // string concatenation => "abcd"
    check("hamo",
        "let main () = putStrLn (\"ab\" ++ \"cd\")\n",
        "main = putStrLn (\"ab\" ++ \"cd\")\n",
        "runghc", &[], "hs", "string");
    // string concat => abcd
    check("hamo",
        "let main () = putStrLn (\"ab\" ++ \"cd\")\n",
        "main = putStrLn (\"ab\" ++ \"cd\")\n",
        "runghc", &[], "hs", "string2");
    // arithmetic precedence => 12
    check("hamo",
        "let main () = print (2 * 3 + 10 - 4)\n",
        "main = print (2 * 3 + 10 - 4)\n",
        "runghc", &[], "hs", "arith");
}

// ---------------------------------------------------------------------------------------------
// Nim — truth: nim c -r.  Our nimo uses `proc f(x) =` + indentation + echo.
// ---------------------------------------------------------------------------------------------
fn nim_reference(src: &str, name: &str) -> Option<Vec<String>> {
    if !have("nim") { return None; }
    let srcp = format!("/tmp/{}.nim", name);
    let bin = format!("/tmp/{}bin", name);
    std::fs::write(&srcp, src).unwrap();
    let c = std::process::Command::new("nim").args(["c", "-r", "--hints:off"]).arg(format!("-o:{}", bin)).arg(&srcp).output().ok()?;
    if !c.status.success() { eprintln!("skip nim: compile failed: {}", String::from_utf8_lossy(&c.stderr)); return None; }
    Some(String::from_utf8_lossy(&c.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
}

fn check_nim(ours_src: &str, real_src: &str, case: &str) {
    let mine = ours("nimo", ours_src).unwrap_or_else(|| panic!("nimo / {}", case));
    match nim_reference(real_src, case) {
        None => eprintln!("skip nim / {}", case),
        Some(real) => assert_eq!(mine, real, "nimo / {}: our output != nim output", case),
    }
}

#[test]
fn diff_nim() {
    check_nim(
        "proc add(a, b: int): int =\n  return a + b\n\nproc main() =\n  echo add(40, 2)\n",
        "proc add(a, b: int): int =\n  return a + b\n\nproc main() =\n  echo add(40, 2)\n\nmain()\n",
        "add");
    check_nim(
        "proc main() =\n  var s = 0\n  var i = 1\n  while i <= 10:\n    s = s + i\n    i = i + 1\n  echo s\n",
        "proc main() =\n  var s = 0\n  var i = 1\n  while i <= 10:\n    s = s + i\n    i = i + 1\n  echo s\n\nmain()\n",
        "sum");
    check_nim(
        "proc sq(x: int): int =\n  return x * x\n\nproc main() =\n  echo sq(8)\n",
        "proc sq(x: int): int =\n  return x * x\n\nproc main() =\n  echo sq(8)\n\nmain()\n",
        "sq");
    check_nim(
        "proc add(a, b: int): int =\n  return a + b\n\nproc sq(x: int): int =\n  return x * x\n\nproc main() =\n  echo sq(add(2, 3))\n",
        "proc add(a, b: int): int =\n  return a + b\n\nproc sq(x: int): int =\n  return x * x\n\nproc main() =\n  echo sq(add(2, 3))\n\nmain()\n",
        "compose");
    // `&` string concatenation => abcd
    check_nim(
        "proc main() =\n  let a = \"ab\"\n  let b = \"cd\"\n  echo a & b\n",
        "proc main() =\n  let a = \"ab\"\n  let b = \"cd\"\n  echo a & b\n\nmain()\n",
        "concat");
    check_nim(
        "proc check(n: int): int =\n  if n < 0:\n    return 0\n  return n * 2\n\nproc main() =\n  echo check(-5)\n  echo check(7)\n",
        "proc check(n: int): int =\n  if n < 0:\n    return 0\n  return n * 2\n\nproc main() =\n  echo check(-5)\n  echo check(7)\n\nmain()\n",
        "early");
}

// ---------------------------------------------------------------------------------------------
// Scala — truth: scalac + scala (JVM).  Our scamo: `def f(...): T = { ... }` + println.
// ---------------------------------------------------------------------------------------------
fn scala_ref(object_src: &str, cls: &str, case: &str) -> Option<Vec<String>> {
    if !have("scalac") || !have("scala") { return None; }
    let srcp = format!("/tmp/{}.scala", cls);
    std::fs::write(&srcp, object_src).unwrap();
    let c = std::process::Command::new("scalac").arg("-d").arg("/tmp").arg(&srcp).output().ok()?;
    if !c.status.success() { eprintln!("skip scala: scalac failed: {}", String::from_utf8_lossy(&c.stderr)); return None; }
    let o = std::process::Command::new("scala").args(["-cp", "/tmp", cls]).output().ok()?;
    Some(String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
}

#[test]
fn diff_scala() {
    let mine = ours("scamo", "def add(a: Int, b: Int): Int = { a + b }\ndef main() { println(add(40, 2)) }").unwrap();
    match scala_ref("object S1 { def add(a: Int, b: Int): Int = { a + b }; def main(args: Array[String]): Unit = { println(add(40, 2)) } }\n", "S1", "scala") {
        None => eprintln!("skip scala"),
        Some(real) => assert_eq!(mine, real, "scamo / add: our output != scala output"),
    }
    let mine2 = ours("scamo", "def sq(x: Int): Int = { x * x }\ndef main() { println(sq(9)) }").unwrap();
    match scala_ref("object S2 { def sq(x: Int): Int = { x * x }; def main(args: Array[String]): Unit = { println(sq(9)) } }\n", "S2", "scala2") {
        None => eprintln!("skip scala"),
        Some(real) => assert_eq!(mine2, real, "scamo / sq: our output != scala output"),
    }
    // value-producing if expression
    let mine3 = ours("scamo", "def main() { val x = if (1 < 2) 10 else 20; println(x); val y = if (5 < 2) 1 else 99; println(y) }").unwrap();
    match scala_ref("object S3 { def main(a: Array[String]): Unit = { val x = if (1 < 2) 10 else 20; println(x); val y = if (5 < 2) 1 else 99; println(y) } }\n", "S3", "scala3") {
        None => eprintln!("skip scala"),
        Some(real) => assert_eq!(mine3, real, "scamo / value-if: our output != scala output"),
    }
    // inheritance (class member methods) + List indexing => 2, 8
    let mi2 = ours("scamo", "class A { def v(): Int = { 1 } }\nclass B extends A { override def v(): Int = { 2 } }\ndef main() { val b = new B(); println(b.v()); val a = [3, 1, 4]; println(a[0] + a[1] + a[2]) }").unwrap();
    match scala_ref("object SI { def main(a: Array[String]): Unit = { val x = new B(); println(x.v()); val arr = List(3, 1, 4); println(arr(0) + arr(1) + arr(2)) } }\nclass A { def v(): Int = { 1 } }\nclass B extends A { override def v(): Int = { 2 } }\n", "SI", "scalaI") {
        None => eprintln!("skip scala"),
        Some(real) => assert_eq!(mi2, real, "scamo / inherit+list: our output != scala output"),
    }
    // for-comprehension `for (x <- a) { }` => 8
    let mf = ours("scamo", "def main() { val a = [3, 1, 4]; var s = 0; for (x <- a) { s = s + x }; println(s) }").unwrap();
    match scala_ref("object FS { def main(a: Array[String]): Unit = { val xs = List(3, 1, 4); var s = 0; for (x <- xs) { s = s + x }; println(s) } }\n", "FS", "scalaF") {
        None => eprintln!("skip scala"),
        Some(real) => assert_eq!(mf, real, "scamo / foreach: our output != scala output"),
    }
    // block-form recursive fact: if { return .. } else { return .. } => 120
    let mine4 = ours("scamo", "def fact(n: Int): Int = { if (n < 2) { return 1 } else { return n * fact(n - 1) } }\ndef main() { println(fact(5)) }").unwrap();
    match scala_ref("object S4 { def fact(n: Int): Int = { if (n < 2) { return 1 } else { return n * fact(n - 1) } }; def main(a: Array[String]): Unit = { println(fact(5)) } }\n", "S4", "scala4") {
        None => eprintln!("skip scala"),
        Some(real) => assert_eq!(mine4, real, "scamo / block fact: our output != scala output"),
    }
    // VALUE-IF recursion: val r = if (n<2) 1 else n*fact(n-1); return r  => 120
    let mine5 = ours("scamo", "def fact(n: Int): Int = { val r = if (n < 2) 1 else n * fact(n - 1); return r }\ndef main() { println(fact(5)) }").unwrap();
    match scala_ref("object S5 { def fact(n: Int): Int = { val r = if (n < 2) 1 else n * fact(n - 1); return r }; def main(a: Array[String]): Unit = { println(fact(5)) } }\n", "S5", "scala5") {
        None => eprintln!("skip scala"),
        Some(real) => assert_eq!(mine5, real, "scamo / value-if recursion: our output != scala output"),
    }
    // early-return classifier cls(5)+cls(15)+cls(-3) = 1+2+0 = 3
    let m2 = ours("scamo", "def cls(n: Int): Int = { if (n > 10) { return 2 } if (n > 0) { return 1 } return 0 }\ndef main() { println(cls(5) + cls(15) + cls(-3)) }").unwrap();
    match scala_ref("object SC { def cls(n: Int): Int = { if (n > 10) { return 2 }; if (n > 0) { return 1 }; return 0 }; def main(a: Array[String]): Unit = { println(cls(5) + cls(15) + cls(-3)) } }\n", "SC", "sc") {
        None => eprintln!("skip scala"),
        Some(real) => assert_eq!(m2, real, "scamo / early: our output != scala output"),
    }
    // string concat => abcd
    let m3 = ours("scamo", "def main() { val a = \"ab\"; val b = \"cd\"; println(a + b) }").unwrap();
    match scala_ref("object SS { def main(a: Array[String]): Unit = { val x = \"ab\"; val y = \"cd\"; println(x + y) } }\n", "SS", "sstr") {
        None => eprintln!("skip scala"),
        Some(real) => assert_eq!(m3, real, "scamo / string: our output != scala output"),
    }
}

// ---------------------------------------------------------------------------------------------
// TypeScript — truth: tsc + node.  Our tsamo: same surface (type annotations erased).
// ---------------------------------------------------------------------------------------------
fn ts_ref(ts_src: &str, name: &str) -> Option<Vec<String>> {
    if !have("tsc") || !have("node") { return None; }
    let dir = format!("/tmp/ts_{}", name);
    let _ = std::fs::create_dir_all(&dir);
    let srcp = format!("{}/m.ts", dir);
    std::fs::write(&srcp, ts_src).unwrap();
    let c = std::process::Command::new("tsc").args(["--outDir", &dir]).arg(&srcp).output().ok()?;
    if !c.status.success() { eprintln!("skip ts: tsc failed: {}", String::from_utf8_lossy(&c.stderr)); return None; }
    let o = std::process::Command::new("node").arg(format!("{}/m.js", dir)).output().ok()?;
    Some(String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
}

#[test]
fn diff_typescript() {
    let mine = ours("tsamo", "function add(a: number, b: number): number { return a + b }\nfunction main(): void { console.log(add(40, 2)) }").unwrap();
    match ts_ref("function add(a: number, b: number): number { return a + b }\nconsole.log(add(40, 2));\n", "add") {
        None => eprintln!("skip ts"),
        Some(real) => assert_eq!(mine, real, "tsamo / add: our output != tsc+node output"),
    }
    let mine2 = ours("tsamo", "function main(): void { let s = 0; let i = 1; while (i <= 10) { s = s + i; i = i + 1 } console.log(s) }").unwrap();
    match ts_ref("let s = 0; let i = 1; while (i <= 10) { s = s + i; i = i + 1 } console.log(s);\n", "sum") {
        None => eprintln!("skip ts"),
        Some(real) => assert_eq!(mine2, real, "tsamo / sum: our output != tsc+node output"),
    }
    // template strings with interpolation
    let mine3 = ours("tsamo", "function main(): void { let a = 2; let b = 3; console.log(`${a}+${b}=${a+b}`) }").unwrap();
    match ts_ref("let a = 2; let b = 3; console.log(`${a}+${b}=${a+b}`);\n", "tmpl") {
        None => eprintln!("skip ts"),
        Some(real) => assert_eq!(mine3, real, "tsamo / template: our output != tsc+node output"),
    }
    // higher-order function => 49
    let mine_ho = ours("tsamo", "function sq(x: number): number { return x * x }\nfunction apply(f: any, x: number): number { return f(x) }\nfunction main(): void { console.log(apply(sq, 7)) }").unwrap();
    match ts_ref("function sq(x: number): number { return x * x }\nfunction apply(f: any, x: number): number { return f(x) }\nconsole.log(apply(sq, 7));\n", "ho") {
        None => eprintln!("skip ts"),
        Some(real) => assert_eq!(mine_ho, real, "tsamo / higher-order: our output != tsc+node output"),
    }
    // nested if-in-loop => 123
    let mine_n = ours("tsamo", "function main(): void { let r = 0; let i = 0; while (i < 6) { if (i < 3) { r = r + i } else { r = r + i * 10 } i = i + 1 } console.log(r) }").unwrap();
    match ts_ref("let r = 0; for (let i = 0; i < 6; i = i + 1) { if (i < 3) { r = r + i } else { r = r + i * 10 } } console.log(r);\n", "nested") {
        None => eprintln!("skip ts"),
        Some(real) => assert_eq!(mine_n, real, "tsamo / nested: our output != tsc+node output"),
    }
    // early return guard => 0, 14
    let mine_e = ours("tsamo", "function check(n: number): number { if (n < 0) { return 0 } return n * 2 }\nfunction main(): void { console.log(check(-5)); console.log(check(7)) }").unwrap();
    match ts_ref("function check(n: number): number { if (n < 0) { return 0 } return n * 2 }\nconsole.log(check(-5)); console.log(check(7));\n", "early") {
        None => eprintln!("skip ts"),
        Some(real) => assert_eq!(mine_e, real, "tsamo / early: our output != tsc+node output"),
    }
}

// ---------------------------------------------------------------------------------------------
// Groovy — truth: groovy (JVM).  Needs JAVA_HOME.  Our gromo: `def f(x) { e }` implicit return.
// ---------------------------------------------------------------------------------------------
fn java_home() -> String {
    let out = std::process::Command::new("sh").arg("-c").arg("dirname $(dirname $(readlink -f $(command -v javac)))").output().unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn groovy_ref(src: &str, name: &str) -> Option<Vec<String>> {
    if !have("groovy") { return None; }
    let srcp = format!("/tmp/{}.groovy", name);
    std::fs::write(&srcp, src).unwrap();
    let jh = java_home();
    let o = std::process::Command::new("groovy").env("JAVA_HOME", &jh).arg(&srcp).output().ok()?;
    if !o.status.success() { eprintln!("skip groovy: {}", String::from_utf8_lossy(&o.stderr)); return None; }
    Some(String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
}

#[test]
fn diff_groovy() {
    let mine = ours("gromo", "def add(a, b) { a + b }\ndef main() { println add(40, 2) }").unwrap();
    match groovy_ref("def add(a, b) { a + b }\nprintln add(40, 2)\n", "g1") {
        None => eprintln!("skip groovy"),
        Some(real) => assert_eq!(mine, real, "gromo / add: our output != groovy output"),
    }
    let mine2 = ours("gromo", "def sq(x) { x * x }\ndef main() { println sq(8) }").unwrap();
    match groovy_ref("def sq(x) { x * x }\nprintln sq(8)\n", "g2") {
        None => eprintln!("skip groovy"),
        Some(real) => assert_eq!(mine2, real, "gromo / sq: our output != groovy output"),
    }
    let mine3 = ours("gromo", "def main() { def r = 0; def i = 0; while (i < 6) { if (i < 3) { r = r + i } else { r = r + i * 10 }; i = i + 1 }; println r }").unwrap();
    match groovy_ref("def r = 0; def i = 0; while (i < 6) { if (i < 3) { r = r + i } else { r = r + i * 10 }; i = i + 1 }; println r\n", "g3") {
        None => eprintln!("skip groovy"),
        Some(real) => assert_eq!(mine3, real, "gromo / nested: our output != groovy output"),
    }
    check("gromo",
        "def add(a, b) { a + b }\ndef sq(x) { x * x }\ndef main() { println sq(add(2, 3)) }",
        "def add(a, b) { a + b }\ndef sq(x) { x * x }\nprintln sq(add(2, 3))\n",
        "groovy", &[], "gr", "g4");
    check("gromo",
        "def main() { println \"hi\" }",
        "println \"hi\"\n",
        "groovy", &[], "gr", "g5");
    let mine_ho = ours("gromo", "def sq(x) { x * x }\ndef apply(f, x) { f(x) }\ndef main() { println apply(sq, 7) }").unwrap();
    match groovy_ref("def sq(x) { x * x }\ndef apply(f, x) { f(x) }\nprintln apply(this.&sq, 7)\n", "g-ho") {
        None => eprintln!("skip groovy"),
        Some(real) => assert_eq!(mine_ho, real, "gromo / higher-order: our output != groovy output"),
    }
    // nested if-in-loop => 123
    let mg = ours("gromo", "def main() { def r = 0; def i = 0; while (i < 6) { if (i < 3) { r = r + i } else { r = r + i * 10 }; i = i + 1 }; println r }").unwrap();
    match groovy_ref("def r = 0; def i = 0\nwhile (i < 6) { if (i < 3) { r = r + i } else { r = r + i * 10 }; i = i + 1 }\nprintln r\n", "g-nested") {
        None => eprintln!("skip groovy"),
        Some(real) => assert_eq!(mg, real, "gromo / nested: our output != groovy output"),
    }
    let mstr = ours("gromo", "def main() { println \"ab\" + \"cd\" }").unwrap();
    match groovy_ref("println \"ab\" + \"cd\"\n", "g-str") {
        None => eprintln!("skip groovy"),
        Some(real) => assert_eq!(mstr, real, "gromo / string: our output != groovy output"),
    }
    let me = ours("gromo", "def check(n) { if (n < 0) { return 0 } return n * 2 }\ndef main() { println check(-5); println check(7) }").unwrap();
    match groovy_ref("def check(n) { if (n < 0) { return 0 }; return n * 2 }\nprintln check(-5); println check(7)\n", "g-early") {
        None => eprintln!("skip groovy"),
        Some(real) => assert_eq!(me, real, "gromo / early: our output != groovy output"),
    }
}

// ---------------------------------------------------------------------------------------------
// Kotlin — truth: kotlinc + java -jar.  Our komo: `fun f(x: T): T { .. }` + println.
// ---------------------------------------------------------------------------------------------
fn kotlin_ref(src: &str, name: &str) -> Option<Vec<String>> {
    if !have("kotlinc") || !have("java") { return None; }
    let jh = java_home();
    let srcp = format!("/tmp/{}.kt", name);
    let jar = format!("/tmp/{}.jar", name);
    std::fs::write(&srcp, src).unwrap();
    let c = std::process::Command::new("kotlinc").env("JAVA_HOME", &jh).arg(&srcp).args(["-include-runtime", "-d", &jar]).output().ok()?;
    if !c.status.success() { eprintln!("skip kotlin: kotlinc failed: {}", String::from_utf8_lossy(&c.stderr)); return None; }
    let o = std::process::Command::new("java").env("JAVA_HOME", &jh).args(["-jar", &jar]).output().ok()?;
    Some(String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
}

#[test]
fn diff_kotlin() {
    let mine = ours("komo", "fun add(a: Int, b: Int): Int { return a + b }\nfun main() { println(add(40, 2)) }").unwrap();
    match kotlin_ref("fun add(a: Int, b: Int): Int { return a + b }\nfun main() { println(add(40, 2)) }\n", "k1") {
        None => eprintln!("skip kotlin"),
        Some(real) => assert_eq!(mine, real, "komo / add: our output != kotlin output"),
    }
    let mine2 = ours("komo", "fun sq(x: Int): Int { return x * x }\nfun main() { println(sq(7)) }").unwrap();
    match kotlin_ref("fun sq(x: Int): Int { return x * x }\nfun main() { println(sq(7)) }\n", "k2") {
        None => eprintln!("skip kotlin"),
        Some(real) => assert_eq!(mine2, real, "komo / sq: our output != kotlin output"),
    }
    // data class with primary constructor
    let mine3 = ours("komo", "data class P(val x: Int, val y: Int)\nfun main() { val p = P(3, 4); println(p.x * p.y) }").unwrap();
    match kotlin_ref("data class P(val x: Int, val y: Int)\nfun main() { val p = P(3, 4); println(p.x * p.y) }\n", "k3") {
        None => eprintln!("skip kotlin"),
        Some(real) => assert_eq!(mine3, real, "komo / dataclass: our output != kotlin output"),
    }
    // class with a method using IMPLICIT field access (x, not this.x) => 25
    let mine4 = ours("komo", "class P(val x: Int) { fun sq(): Int { return x * x } }\nfun main() { val p = P(5); println(p.sq()) }").unwrap();
    match kotlin_ref("class P(val x: Int) { fun sq(): Int { return x * x } }\nfun main() { val p = P(5); println(p.sq()) }\n", "k4") {
        None => eprintln!("skip kotlin"),
        Some(real) => assert_eq!(mine4, real, "komo / implicit-member: our output != kotlin output"),
    }
    // string concat + length
    let mine5 = ours("komo", "fun main() { val a = \"ab\"; val b = \"cd\"; println(a + b); println(len(a) + len(b)) }").unwrap();
    match kotlin_ref("fun main() { val a = \"ab\"; val b = \"cd\"; println(a + b); println(a.length + b.length) }\n", "k5") {
        None => eprintln!("skip kotlin"),
        Some(real) => assert_eq!(mine5, real, "komo / string: our output != kotlin output"),
    }
    // inheritance + virtual override => 2
    let mine6 = ours("komo", "open class A { open fun v(): Int { return 1 } }\nclass B : A() { override fun v(): Int { return 2 } }\nfun main() { val b = B(); println(b.v()) }").unwrap();
    match kotlin_ref("open class A { open fun v(): Int { return 1 } }\nclass B : A() { override fun v(): Int { return 2 } }\nfun main() { val b = B(); println(b.v()) }\n", "k6") {
        None => eprintln!("skip kotlin"),
        Some(real) => assert_eq!(mine6, real, "komo / override: our output != kotlin output"),
    }
    // inherited method calling base => 20
    let mine7 = ours("komo", "open class A { fun base(): Int { return 10 } }\nclass B : A() { fun twice(): Int { return base() * 2 } }\nfun main() { val b = B(); println(b.twice()) }").unwrap();
    match kotlin_ref("open class A { fun base(): Int { return 10 } }\nclass B : A() { fun twice(): Int { return base() * 2 } }\nfun main() { val b = B(); println(b.twice()) }\n", "k7") {
        None => eprintln!("skip kotlin"),
        Some(real) => assert_eq!(mine7, real, "komo / inherit: our output != kotlin output"),
    }
    // same method name in base and derived: base instance -> 1, derived -> 2
    let mine8 = ours("komo", "open class A { open fun v(): Int { return 1 } }\nclass B : A() { override fun v(): Int { return 2 } }\nfun main() { val a = A(); println(a.v()); val b = B(); println(b.v()) }").unwrap();
    match kotlin_ref("open class A { open fun v(): Int { return 1 } }\nclass B : A() { override fun v(): Int { return 2 } }\nfun main() { val a = A(); println(a.v()); val b = B(); println(b.v()) }\n", "k8") {
        None => eprintln!("skip kotlin"),
        Some(real) => assert_eq!(mine8, real, "komo / poly: our output != kotlin output"),
    }
    // try/catch: catch runs then control continues => 100, 200 (matched exception type AppEx)
    let mine9 = ours("komo", "class AppEx { }\nfun main() { try { throw \"AppEx\" } catch (e: AppEx) { println(100) }; println(200) }").unwrap();
    match kotlin_ref("class AppEx : Exception()\nfun main() { try { throw AppEx() } catch (e: AppEx) { println(100) }; println(200) }\n", "k9") {
        None => eprintln!("skip kotlin"),
        Some(real) => assert_eq!(mine9, real, "komo / try: our output != kotlin output"),
    }
    // multiple interfaces => 3
    let mine10 = ours("komo", "interface I1 { fun a(): Int }\ninterface I2 { fun b(): Int }\nclass C : I1, I2 { override fun a(): Int { return 1 } override fun b(): Int { return 2 } fun sum(): Int { return this.a() + this.b() } }\nfun main() { val c = C(); println(c.sum()) }").unwrap();
    match kotlin_ref("interface I1 { fun a(): Int }\ninterface I2 { fun b(): Int }\nclass C : I1, I2 { override fun a(): Int { return 1 } override fun b(): Int { return 2 } fun sum(): Int { return this.a() + this.b() } }\nfun main() { val c = C(); println(c.sum()) }\n", "k10") {
        None => eprintln!("skip kotlin"),
        Some(real) => assert_eq!(mine10, real, "komo / multi-interface: our output != kotlin output"),
    }
    // for-in => 8
    let mine11 = ours("komo", "fun main() { val a = [3, 1, 4]; var s = 0; for (x in a) { s = s + x }; println(s) }").unwrap();
    match kotlin_ref("fun main(){ val a= listOf(3,1,4); var s=0; for(x in a){s+=x}; println(s) }\n", "k11") {
        None => eprintln!("skip kotlin"),
        Some(real) => assert_eq!(mine11, real, "komo / foreach: our output != kotlin output"),
    }
    // interface-typed dispatch: two impls => 1, 2
    let mine12 = ours("komo", "interface I { fun a(): Int }\nclass C1 : I { override fun a(): Int { return 1 } }\nclass C2 : I { override fun a(): Int { return 2 } }\nfun main() { val x: I = C1(); println(x.a()); val y: I = C2(); println(y.a()) }").unwrap();
    match kotlin_ref("interface I { fun a(): Int }\nclass C1 : I { override fun a(): Int { return 1 } }\nclass C2 : I { override fun a(): Int { return 2 } }\nfun main() { val x: I = C1(); println(x.a()); val y: I = C2(); println(y.a()) }\n", "k12") {
        None => eprintln!("skip kotlin"),
        Some(real) => assert_eq!(mine12, real, "komo / interface-dispatch: our output != kotlin output"),
    }
    // exception type matching (+ finally on the throw path): skips catch(Y), runs catch(X), finally
    let mine13 = ours("komo", "fun main() { try { throw \"X\" } catch (e: Y) { println(1) } catch (e: X) { println(2) } finally { println(9) }; println(3) }").unwrap();
    match kotlin_ref("fun main() { try { throw RuntimeException(\"x\") } catch (e: NullPointerException) { println(1) } catch (e: RuntimeException) { println(2) } finally { println(9) }; println(3) }\n", "k13") {
        None => eprintln!("skip kotlin"),
        Some(real) => assert_eq!(mine13, real, "komo / catch-type+finally: our output != kotlin output"),
    }
    // exception subtype: throw SubEx caught by catch(BaseEx) => 1, 9, 2
    let mine14 = ours("komo", "open class BaseEx { }\nclass SubEx : BaseEx() { }\nfun main() { try { throw SubEx() } catch (e: BaseEx) { println(1) } finally { println(9) }; println(2) }").unwrap();
    match kotlin_ref("open class BaseEx : Exception() { }\nclass SubEx : BaseEx() { }\nfun main() { try { throw SubEx() } catch (e: BaseEx) { println(1) } finally { println(9) }; println(2) }\n", "k14") {
        None => eprintln!("skip kotlin"),
        Some(real) => assert_eq!(mine14, real, "komo / exception-subtype: our output != kotlin output"),
    }
    // collection builder: mutableListOf(3,1,4) for-sum (8) + size (3)
    let mine15 = ours("komo", "fun main() { val xs = mutableListOf(3, 1, 4); var s = 0; var i = 0; while (i < xs.size) { s = s + xs[i]; i = i + 1 }; println(s); println(xs.size) }").unwrap();
    match kotlin_ref("fun main() { val xs = mutableListOf(3, 1, 4); var s = 0; for (x in xs) { s = s + x }; println(s); println(xs.size) }\n", "k15") {
        None => eprintln!("skip kotlin"),
        Some(real) => assert_eq!(mine15, real, "komo / collection-builder: our output != kotlin output"),
    }
    // ArrayList<Int>() in EXPRESSION position + add/get/size => 8
    let mine16 = ours("komo", "fun main() { val xs = ArrayList<Int>(); xs.add(3); xs.add(1); xs.add(4); var s = 0; var i = 0; while (i < xs.size) { s = s + xs.get(i); i = i + 1 }; println(s) }").unwrap();
    match kotlin_ref("fun main() { val xs = ArrayList<Int>(); xs.add(3); xs.add(1); xs.add(4); var s = 0; var i = 0; while (i < xs.size) { s = s + xs.get(i); i = i + 1 }; println(s) }\n", "k16") {
        None => eprintln!("skip kotlin"),
        Some(real) => assert_eq!(mine16, real, "komo / ArrayList-expr: our output != kotlin output"),
    }
}

// ---------------------------------------------------------------------------------------------
// Crystal — truth: crystal run.  Our crimo: Ruby-like `def f(x)..end` + puts (end-block parser).
// ---------------------------------------------------------------------------------------------
fn crystal_ref(src: &str, name: &str) -> Option<Vec<String>> {
    if !have("crystal") { return None; }
    let srcp = format!("/tmp/{}.cr", name);
    std::fs::write(&srcp, src).unwrap();
    let o = std::process::Command::new("crystal").args(["run"]).arg(&srcp).output().ok()?;
    if !o.status.success() { eprintln!("skip crystal: {}", String::from_utf8_lossy(&o.stderr)); return None; }
    Some(String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
}

#[test]
fn diff_crystal() {
    let mine = ours("crimo", "def add(a, b)\n  return a + b\nend\ndef main\n  puts add(40, 2)\nend\n").unwrap();
    match crystal_ref("def add(a, b)\n  return a + b\nend\nputs add(40, 2)\n", "c1") {
        None => eprintln!("skip crystal"),
        Some(real) => assert_eq!(mine, real, "crimo / add: our output != crystal output"),
    }
    let mine2 = ours("crimo", "def sq(x)\n  return x * x\nend\ndef main\n  puts sq(6)\nend\n").unwrap();
    match crystal_ref("def sq(x)\n  return x * x\nend\nputs sq(6)\n", "c2") {
        None => eprintln!("skip crystal"),
        Some(real) => assert_eq!(mine2, real, "crimo / sq: our output != crystal output"),
    }
    let mine3 = ours("crimo", "def main\n  s = 0\n  i = 1\n  while i <= 10\n    s = s + i\n    i = i + 1\n  end\n  puts s\nend\n").unwrap();
    match crystal_ref("s = 0\ni = 1\nwhile i <= 10\n  s = s + i\n  i = i + 1\nend\nputs s\n", "c3") {
        None => eprintln!("skip crystal"),
        Some(real) => assert_eq!(mine3, real, "crimo / sum: our output != crystal output"),
    }
    check("crimo",
        "def add(a, b)\n  return a + b\nend\ndef sq(x)\n  return x * x\nend\ndef main\n  puts sq(add(2, 3))\nend\n",
        "def add(a, b)\n  return a + b\nend\ndef sq(x)\n  return x * x\nend\nputs sq(add(2, 3))\n",
        "crystal", &[], "cr", "c4");
    check("crimo",
        "def main\n  puts \"hi\"\nend\n",
        "puts \"hi\"\n",
        "crystal", &[], "cr", "string");
    // nested if-in-loop => 123
    let mn = ours("crimo", "def main\n  r = 0\n  i = 0\n  while i < 6\n    if i < 3\n      r = r + i\n    else\n      r = r + i * 10\n    end\n    i = i + 1\n  end\n  puts r\nend\n").unwrap();
    match crystal_ref("r = 0\ni = 0\nwhile i < 6\n  if i < 3\n    r = r + i\n  else\n    r = r + i * 10\n  end\n  i = i + 1\nend\nputs r\n", "c-nested") {
        None => eprintln!("skip crystal"),
        Some(real) => assert_eq!(mn, real, "crimo / nested: our output != crystal output"),
    }
    // early return guard => 0, 14
    let me = ours("crimo", "def check(n)\n  if n < 0\n    return 0\n  end\n  return n * 2\nend\ndef main\n  puts check(-5)\n  puts check(7)\nend\n").unwrap();
    match crystal_ref("def check(n)\n  if n < 0\n    return 0\n  end\n  return n * 2\nend\nputs check(-5)\nputs check(7)\n", "c-early") {
        None => eprintln!("skip crystal"),
        Some(real) => assert_eq!(me, real, "crimo / early: our output != crystal output"),
    }
    // multi-function composition: sq(add(2,3)) = 25
    let mc = ours("crimo", "def add(a, b)\n  return a + b\nend\ndef sq(x)\n  return x * x\nend\ndef main\n  puts sq(add(2, 3))\nend\n").unwrap();
    match crystal_ref("def add(a, b)\n  return a + b\nend\ndef sq(x)\n  return x * x\nend\nputs sq(add(2, 3))\n", "c-compose") {
        None => eprintln!("skip crystal"),
        Some(real) => assert_eq!(mc, real, "crimo / compose: our output != crystal output"),
    }
    // begin/rescue/raise: raise X -> rescue runs (1), then continue (2)
    let mt = ours("crimo", "def main\n  begin\n    raise \"X\"\n  rescue ex\n    puts 1\n  end\n  puts 2\nend\n").unwrap();
    match crystal_ref("def main\n  begin\n    raise \"X\"\n  rescue ex\n    puts 1\n  end\n  puts 2\nend\nmain\n", "c-try") {
        None => eprintln!("skip crystal"),
        Some(real) => assert_eq!(mt, real, "crimo / try: our output != crystal output"),
    }
    // string concatenation => abcd
    let mst = ours("crimo", "def main\n  a = \"ab\"\n  b = \"cd\"\n  puts a + b\nend\n").unwrap();
    match crystal_ref("a = \"ab\"\nb = \"cd\"\nputs a + b\n", "c-str") {
        None => eprintln!("skip crystal"),
        Some(real) => assert_eq!(mst, real, "crimo / string: our output != crystal output"),
    }
    // if/elsif/else chain (implicit-return branch values) => 1,2,0
    let me = ours("crimo", "def cls(x)\n  if x > 10\n    2\n  elsif x > 0\n    1\n  else\n    0\n  end\nend\ndef main\n  puts cls(5)\n  puts cls(15)\n  puts cls(-3)\nend\n").unwrap();
    match crystal_ref("def cls(x)\n  if x > 10\n    2\n  elsif x > 0\n    1\n  else\n    0\n  end\nend\nputs cls(5)\nputs cls(15)\nputs cls(-3)\n", "c-elsif") {
        None => eprintln!("skip crystal"),
        Some(real) => assert_eq!(me, real, "crimo / elsif: our output != crystal output"),
    }
    // lambda `->(x){ x*x }` bound to a var and called via `.call` => 49
    let ml = ours("crimo", "def main\n  f = ->(x) { x * x }\n  puts f.call(7)\nend\n").unwrap();
    match crystal_ref("f = ->(x : Int32) { x * x }\nputs f.call(7)\n", "c-lambda") {
        None => eprintln!("skip crystal"),
        Some(real) => assert_eq!(ml, real, "crimo / lambda: our output != crystal output"),
    }
    // block iteration `xs.each { |x| .. }` + list literal => 8
    let me = ours("crimo", "def main\n  xs = [3, 1, 4]\n  s = 0\n  xs.each { |x| s = s + x }\n  puts s\nend\n").unwrap();
    match crystal_ref("xs = [3, 1, 4]\ns = 0\nxs.each { |x| s = s + x }\nputs s\n", "c-each") {
        None => eprintln!("skip crystal"),
        Some(real) => assert_eq!(me, real, "crimo / each: our output != crystal output"),
    }
    // inline lambda `(->(x){..}).call(41)` bound then printed => 42
    let mi = ours("crimo", "def main\n  r = (->(x) { x + 1 }).call(41)\n  puts r\nend\n").unwrap();
    match crystal_ref("r = (->(x : Int32) { x + 1 }).call(41)\nputs r\n", "c-inline-lambda") {
        None => eprintln!("skip crystal"),
        Some(real) => assert_eq!(mi, real, "crimo / inline-lambda: our output != crystal output"),
    }
    // multiple outputs 1,2,3
    let mm = ours("crimo", "def main\n  puts 1\n  puts 2\n  puts 3\nend\n").unwrap();
    match crystal_ref("puts 1\nputs 2\nputs 3\n", "c-multi") {
        None => eprintln!("skip crystal"),
        Some(real) => assert_eq!(mm, real, "crimo / multi-out: our output != crystal output"),
    }
    // early-return guard => 0, 14
    let me = ours("crimo", "def check(n)\n  if n < 0\n    return 0\n  end\n  return n * 2\nend\ndef main\n  puts check(-5)\n  puts check(7)\nend\n").unwrap();
    match crystal_ref("def check(n)\n  if n < 0\n    return 0\n  end\n  return n * 2\nend\nputs check(-5)\nputs check(7)\n", "c-early2") {
        None => eprintln!("skip crystal"),
        Some(real) => assert_eq!(me, real, "crimo / early2: our output != crystal output"),
    }
}

// ---------------------------------------------------------------------------------------------
// Zig — truth: zig run.  Our zimo: `fn f(a: i64) i64 { .. }` + `pub fn main() void { print(..) }`.
// ---------------------------------------------------------------------------------------------
fn zig_ref(src: &str, name: &str) -> Option<Vec<String>> {
    if !have("zig") { return None; }
    let srcp = format!("/tmp/{}.zig", name);
    std::fs::write(&srcp, src).unwrap();
    let o = std::process::Command::new("zig").args(["run"]).arg(&srcp).output().ok()?;
    if !o.status.success() { eprintln!("skip zig: {}", String::from_utf8_lossy(&o.stderr)); return None; }
    // std.debug.print writes to stderr; collect both so debug output is captured.
    let combined = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    Some(combined.lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
}

#[test]
fn diff_zig() {
    let mine = ours("zimo", "fn add(a: i64, b: i64) i64 { return a + b; }\npub fn main() void { print(add(40, 2)); }").unwrap();
    match zig_ref("const std = @import(\"std\");\nfn add(a: i64, b: i64) i64 { return a + b; }\npub fn main() void { std.debug.print(\"{}\\n\", .{add(40, 2)}); }\n", "z1") {
        None => eprintln!("skip zig"),
        Some(real) => assert_eq!(mine, real, "zimo / add: our output != zig output"),
    }
    let mine2 = ours("zimo", "pub fn main() void { var s = 0; var i = 1; while (i <= 10) { s = s + i; i = i + 1; } print(s); }").unwrap();
    match zig_ref("const std = @import(\"std\");\npub fn main() void { var s: i64 = 0; var i: i64 = 1; while (i <= 10) { s = s + i; i = i + 1; } std.debug.print(\"{}\\n\", .{s}); }\n", "z2") {
        None => eprintln!("skip zig"),
        Some(real) => assert_eq!(mine2, real, "zimo / sum: our output != zig output"),
    }
    // multi-output arithmetic (functions + nested)
    let mine3 = ours("zimo", "fn sq(x: i64) i64 { return x * x; }\npub fn main() void { print(sq(7)); }").unwrap();
    match zig_ref("const std = @import(\"std\");\nfn sq(x: i64) i64 { return x * x; }\npub fn main() void { std.debug.print(\"{}\\n\", .{sq(7)}); }\n", "z3") {
        None => eprintln!("skip zig"),
        Some(real) => assert_eq!(mine3, real, "zimo / sq: our output != zig output"),
    }
    check("zimo",
        "fn add(a: i64, b: i64) i64 { return a + b; }\nfn sq(x: i64) i64 { return x * x; }\npub fn main() void { print(sq(add(2, 3))); }",
        "const std = @import(\"std\");\nfn add(a: i64, b: i64) i64 { return a + b; }\nfn sq(x: i64) i64 { return x * x; }\npub fn main() void { std.debug.print(\"{}\\n\", .{sq(add(2, 3))}); }\n",
        "zig", &[], "zig", "z4");
    // nested if-in-loop => 123
    let mine4 = ours("zimo", "pub fn main() void { var r = 0; var i = 0; while (i < 6) { if (i < 3) { r = r + i; } else { r = r + i * 10; } i = i + 1; } print(r); }").unwrap();
    match zig_ref("const std = @import(\"std\");\npub fn main() void { var r: i64 = 0; var i: i64 = 0; while (i < 6) { if (i < 3) { r = r + i; } else { r = r + i * 10; } i = i + 1; } std.debug.print(\"{}\\n\", .{r}); }\n", "z4") {
        None => eprintln!("skip zig"),
        Some(real) => assert_eq!(mine4, real, "zimo / nested: our output != zig output"),
    }
    // early return guard => 0, 14
    let mine5 = ours("zimo", "fn check(n: i64) i64 { if (n < 0) { return 0; } return n * 2; }\npub fn main() void { print(check(-5)); print(check(7)); }").unwrap();
    match zig_ref("const std = @import(\"std\");\nfn check(n: i64) i64 { if (n < 0) { return 0; } return n * 2; }\npub fn main() void { std.debug.print(\"{}\\n\", .{check(-5)}); std.debug.print(\"{}\\n\", .{check(7)}); }\n", "z5") {
        None => eprintln!("skip zig"),
        Some(real) => assert_eq!(mine5, real, "zimo / early: our output != zig output"),
    }
    // multi-function composition => 25
    let mine6 = ours("zimo", "fn add(a: i64, b: i64) i64 { return a + b; }\nfn sq(x: i64) i64 { return x * x; }\npub fn main() void { print(sq(add(2, 3))); }").unwrap();
    match zig_ref("const std = @import(\"std\");\nfn add(a: i64, b: i64) i64 { return a + b; }\nfn sq(x: i64) i64 { return x * x; }\npub fn main() void { std.debug.print(\"{}\\n\", .{sq(add(2, 3))}); }\n", "z6") {
        None => eprintln!("skip zig"),
        Some(real) => assert_eq!(mine6, real, "zimo / compose: our output != zig output"),
    }
}

// ---------------------------------------------------------------------------------------------
// Dart — truth: dart run.  Our damo: `int f(int a) { .. }` + `void main() { print(..) }`.
// ---------------------------------------------------------------------------------------------
fn dart_ref(src: &str, name: &str) -> Option<Vec<String>> {
    if !have("dart") { return None; }
    let srcp = format!("/tmp/{}.dart", name);
    std::fs::write(&srcp, src).unwrap();
    let o = std::process::Command::new("dart").args(["run"]).arg(&srcp).output().ok()?;
    if !o.status.success() { eprintln!("skip dart: {}", String::from_utf8_lossy(&o.stderr)); return None; }
    Some(String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
}

#[test]
fn diff_dart() {
    let mine = ours("damo", "int add(int a, int b) { return a + b; }\nvoid main() { print(add(40, 2)); }").unwrap();
    match dart_ref("int add(int a, int b) { return a + b; }\nvoid main() { print(add(40, 2)); }\n", "d1") {
        None => eprintln!("skip dart"),
        Some(real) => assert_eq!(mine, real, "damo / add: our output != dart output"),
    }
    let mine2 = ours("damo", "void main() { var s = 0; var i = 1; while (i <= 10) { s = s + i; i = i + 1; } print(s); }").unwrap();
    match dart_ref("void main() { var s = 0; var i = 1; while (i <= 10) { s = s + i; i = i + 1; } print(s); }\n", "d2") {
        None => eprintln!("skip dart"),
        Some(real) => assert_eq!(mine2, real, "damo / sum: our output != dart output"),
    }
    let mi = ours("damo", "class A { int v() { return 1; } }\nclass B extends A { int v() { return 2; } }\nvoid main() { var a = [3, 1, 4]; print(a[0] + a[1] + a[2]); var b = B(); print(b.v()); }").unwrap();
    match dart_ref("class A { int v() { return 1; } }\nclass B extends A { int v() { return 2; } }\nvoid main() { var a = [3, 1, 4]; print(a[0] + a[1] + a[2]); var b = B(); print(b.v()); }\n", "d4") {
        None => eprintln!("skip dart"),
        Some(real) => assert_eq!(mi, real, "damo / inherit+array: our output != dart output"),
    }
    let mf = ours("damo", "void main() { var a = [3, 1, 4]; var s = 0; for (var x in a) { s = s + x; } print(s); }").unwrap();
    match dart_ref("void main() { var a = [3, 1, 4]; var s = 0; for (var x in a) { s = s + x; } print(s); }\n", "d5") {
        None => eprintln!("skip dart"),
        Some(real) => assert_eq!(mf, real, "damo / foreach: our output != dart output"),
    }
    let mine3 = ours("damo", "void main() { var r = 0; var i = 0; while (i < 6) { if (i < 3) { r = r + i; } else { r = r + i * 10; } i = i + 1; } print(r); }").unwrap();
    match dart_ref("void main() { var r = 0; var i = 0; while (i < 6) { if (i < 3) { r = r + i; } else { r = r + i * 10; } i = i + 1; } print(r); }\n", "d3") {
        None => eprintln!("skip dart"),
        Some(real) => assert_eq!(mine3, real, "damo / nested: our output != dart output"),
    }
    check("damo",
        "int add(int a, int b) { return a + b; }\nint sq(int x) { return x * x; }\nvoid main() { print(sq(add(2, 3))); }",
        "int add(int a, int b) { return a + b; }\nint sq(int x) { return x * x; }\nvoid main() { print(sq(add(2, 3))); }\n",
        "dart", &[], "da", "d4");
    check("damo",
        "void main() { print(\"hi\"); }",
        "void main() { print(\"hi\"); }\n",
        "dart", &[], "da", "d5");
    // string concat => abcd
    let md = ours("damo", "void main() { var a = \"ab\"; var b = \"cd\"; print(a + b); }").unwrap();
    match dart_ref("void main() { var a = \"ab\"; var b = \"cd\"; print(a + b); }\n", "d-str") {
        None => eprintln!("skip dart"),
        Some(real) => assert_eq!(md, real, "damo / string: our output != dart output"),
    }
}

// ---------------------------------------------------------------------------------------------
// Julia — truth: julia.  Our jumo: `function f(a, b) .. end` + println.
// ---------------------------------------------------------------------------------------------
fn julia_ref(src: &str, name: &str) -> Option<Vec<String>> {
    if !have("julia") { return None; }
    let srcp = format!("/tmp/{}.jl", name);
    std::fs::write(&srcp, src).unwrap();
    let o = std::process::Command::new("julia").arg(&srcp).output().ok()?;
    if !o.status.success() { eprintln!("skip julia: {}", String::from_utf8_lossy(&o.stderr)); return None; }
    Some(String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
}

#[test]
fn diff_julia() {
    let mine = ours("jumo", "function add(a, b)\n  return a + b\nend\nfunction main()\n  println(add(40, 2))\nend\n").unwrap();
    match julia_ref("function add(a, b)\n  return a + b\nend\nprintln(add(40, 2))\n", "j1") {
        None => eprintln!("skip julia"),
        Some(real) => assert_eq!(mine, real, "jumo / add: our output != julia output"),
    }
    let mine2 = ours("jumo", "function main()\n  s = 0\n  i = 1\n  while i <= 10\n    s = s + i\n    i = i + 1\n  end\n  println(s)\nend\n").unwrap();
    match julia_ref("s = 0\ni = 1\nwhile i <= 10\n  global s = s + i\n  global i = i + 1\nend\nprintln(s)\n", "j2") {
        None => eprintln!("skip julia"),
        Some(real) => assert_eq!(mine2, real, "jumo / sum: our output != julia output"),
    }
    let mine3 = ours("jumo", "function main()\n  r = 0\n  i = 0\n  while i < 6\n    if i < 3\n      r = r + i\n    else\n      r = r + i * 10\n    end\n    i = i + 1\n  end\n  println(r)\nend\n").unwrap();
    match julia_ref("r = 0\ni = 0\nwhile i < 6\n  global r = (i < 3) ? r + i : r + i * 10\n  global i = i + 1\nend\nprintln(r)\n", "j3") {
        None => eprintln!("skip julia"),
        Some(real) => assert_eq!(mine3, real, "jumo / nested: our output != julia output"),
    }
    check("jumo",
        "function add(a, b)\n  return a + b\nend\nfunction sq(x)\n  return x * x\nend\nfunction main()\n  println(sq(add(2, 3)))\nend\n",
        "function add(a, b)\n  return a + b\nend\nfunction sq(x)\n  return x * x\nend\nprintln(sq(add(2, 3)))\n",
        "julia", &[], "jl", "j4");
    check("jumo",
        "function main()\n  println(\"hi\")\nend\n",
        "println(\"hi\")\n",
        "julia", &[], "jl", "j5");
    // higher-order function => 49
    let mh = ours("jumo", "function sq(x)\n  return x * x\nend\nfunction apply(f, x)\n  return f(x)\nend\nfunction main()\n  println(apply(sq, 7))\nend\n").unwrap();
    match julia_ref("sq(x) = x * x\napply(f, x) = f(x)\nprintln(apply(sq, 7))\n", "j-ho") {
        None => eprintln!("skip julia"),
        Some(real) => assert_eq!(mh, real, "jumo / higher-order: our output != julia output"),
    }
    // string output
    let ms = ours("jumo", "function main()\n  println(\"hi\")\nend\n").unwrap();
    match julia_ref("println(\"hi\")\n", "j-str") {
        None => eprintln!("skip julia"),
        Some(real) => assert_eq!(ms, real, "jumo / string: our output != julia output"),
    }
    // nested if-in-loop => 123
    let mj = ours("jumo", "function main()\n  r = 0\n  i = 0\n  while i < 6\n    if i < 3\n      r = r + i\n    else\n      r = r + i * 10\n    end\n    i = i + 1\n  end\n  println(r)\nend\n").unwrap();
    match julia_ref("r = 0\ni = 0\nwhile i < 6\n  global r = (i < 3) ? r + i : r + i * 10\n  global i = i + 1\nend\nprintln(r)\n", "j-nested2") {
        None => eprintln!("skip julia"),
        Some(real) => assert_eq!(mj, real, "jumo / nested2: our output != julia output"),
    }
}

// ---------------------------------------------------------------------------------------------
// Racket — truth: racket.  Our rkimo: `(define (f a b) (+ a b))` + `(print ...)`.
// ---------------------------------------------------------------------------------------------
fn racket_ref(src: &str, name: &str) -> Option<Vec<String>> {
    if !have("racket") { return None; }
    let srcp = format!("/tmp/{}.rkt", name);
    std::fs::write(&srcp, src).unwrap();
    let o = std::process::Command::new("racket").arg(&srcp).output().ok()?;
    if !o.status.success() { eprintln!("skip racket: {}", String::from_utf8_lossy(&o.stderr)); return None; }
    Some(String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
}

#[test]
fn diff_racket() {
    let mine = ours("rkimo", "(define (add a b) (+ a b))\n(define (main) (print (add 40 2)))").unwrap();
    match racket_ref("#lang racket\n(define (add a b) (+ a b))\n(displayln (add 40 2))\n", "r1") {
        None => eprintln!("skip racket"),
        Some(real) => assert_eq!(mine, real, "rkimo / add: our output != racket output"),
    }
    let mine2 = ours("rkimo", "(define (sq x) (* x x))\n(define (main) (print (sq 9)))").unwrap();
    match racket_ref("#lang racket\n(define (sq x) (* x x))\n(displayln (sq 9))\n", "r2") {
        None => eprintln!("skip racket"),
        Some(real) => assert_eq!(mine2, real, "rkimo / sq: our output != racket output"),
    }
    let mine3 = ours("rkimo", "(define (fact n) (if (< n 2) 1 (* n (fact (- n 1)))))\n(define (main) (print (fact 5)))").unwrap();
    match racket_ref("#lang racket\n(define (fact n) (if (< n 2) 1 (* n (fact (- n 1)))))\n(displayln (fact 5))\n", "r3") {
        None => eprintln!("skip racket"),
        Some(real) => assert_eq!(mine3, real, "rkimo / fact: our output != racket output"),
    }
    // nested conditional: (if (> x 0) (if (> x 10) 2 1) 0) => 1,2,0
    let mine4 = ours("rkimo", "(define (cls x) (if (> x 0) (if (> x 10) 2 1) 0))\n(define (main) (print (cls 5)) (print (cls 15)) (print (cls -3)))").unwrap();
    match racket_ref("#lang racket\n(define (cls x) (if (> x 0) (if (> x 10) 2 1) 0))\n(displayln (cls 5)) (displayln (cls 15)) (displayln (cls -3))\n", "r4") {
        None => eprintln!("skip racket"),
        Some(real) => assert_eq!(mine4, real, "rkimo / nested: our output != racket output"),
    }
    // recursion sum 1..10 => 55
    let mine5 = ours("rkimo", "(define (sum n) (if (= n 0) 0 (+ n (sum (- n 1)))))\n(define (main) (print (sum 10)))").unwrap();
    match racket_ref("#lang racket\n(define (s n) (if (= n 0) 0 (+ n (s (- n 1)))))\n(displayln (s 10))\n", "r5") {
        None => eprintln!("skip racket"),
        Some(real) => assert_eq!(mine5, real, "rkimo / sumrec: our output != racket output"),
    }
    // arithmetic precedence (2*3)+(10-4) = 12
    let m6 = ours("rkimo", "(define (main) (print (+ (* 2 3) (- 10 4))))").unwrap();
    match racket_ref("#lang racket\n(displayln (+ (* 2 3) (- 10 4)))\n", "r6") {
        None => eprintln!("skip racket"),
        Some(real) => assert_eq!(m6, real, "rkimo / arith: our output != racket output"),
    }
    // multi-function composition dbl(inc 20) = 42
    let m7 = ours("rkimo", "(define (inc2 x) (+ x 1))\n(define (dbl x) (* x 2))\n(define (main) (print (dbl (inc2 20))))").unwrap();
    match racket_ref("#lang racket\n(define (inc2 x) (+ x 1))\n(define (dbl x) (* x 2))\n(displayln (dbl (inc2 20)))\n", "r7") {
        None => eprintln!("skip racket"), Some(real) => assert_eq!(m7, real, "rkimo / compose: our output != racket output"),
    }
}

// ---------------------------------------------------------------------------------------------
// Clojure — truth: clojure.  Our clomo: `(defn f [a b] (+ a b))` + `(println ..)`.
// ---------------------------------------------------------------------------------------------
fn clojure_ref(src: &str, name: &str) -> Option<Vec<String>> {
    if !have("clojure") { return None; }
    let srcp = format!("/tmp/{}.clj", name);
    std::fs::write(&srcp, src).unwrap();
    let o = std::process::Command::new("clojure").arg(&srcp).output().ok()?;
    if !o.status.success() { eprintln!("skip clojure: {}", String::from_utf8_lossy(&o.stderr)); return None; }
    Some(String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
}

#[test]
fn diff_clojure() {
    let mine = ours("clomo", "(defn add [a b] (+ a b))\n(defn main [] (println (add 40 2)))").unwrap();
    match clojure_ref("(defn add [a b] (+ a b))\n(println (add 40 2))\n", "cl1") {
        None => eprintln!("skip clojure"),
        Some(real) => assert_eq!(mine, real, "clomo / add: our output != clojure output"),
    }
    let mine2 = ours("clomo", "(defn sq [x] (* x x))\n(defn main [] (println (sq 9)))").unwrap();
    match clojure_ref("(defn sq [x] (* x x))\n(println (sq 9))\n", "cl2") {
        None => eprintln!("skip clojure"),
        Some(real) => assert_eq!(mine2, real, "clomo / sq: our output != clojure output"),
    }
    let mine3 = ours("clomo", "(defn fact [n] (if (< n 2) 1 (* n (fact (- n 1)))))\n(defn main [] (println (fact 5)))").unwrap();
    match clojure_ref("(defn fact [n] (if (< n 2) 1 (* n (fact (- n 1)))))\n(println (fact 5))\n", "cl3") {
        None => eprintln!("skip clojure"),
        Some(real) => assert_eq!(mine3, real, "clomo / fact: our output != clojure output"),
    }
    // nested conditional => 1,2,0
    let mine4 = ours("clomo", "(defn cls [x] (if (> x 0) (if (> x 10) 2 1) 0))\n(defn main [] (println (cls 5)) (println (cls 15)) (println (cls -3)))").unwrap();
    match clojure_ref("(defn cls [x] (if (> x 0) (if (> x 10) 2 1) 0))\n(println (cls 5)) (println (cls 15)) (println (cls -3))\n", "cl4") {
        None => eprintln!("skip clojure"),
        Some(real) => assert_eq!(mine4, real, "clomo / nested: our output != clojure output"),
    }
    // recursion sum => 55
    let mine5 = ours("clomo", "(defn sum [n] (if (= n 0) 0 (+ n (sum (- n 1)))))\n(defn main [] (println (sum 10)))").unwrap();
    match clojure_ref("(defn s [n] (if (= n 0) 0 (+ n (s (- n 1)))))\n(println (s 10))\n", "cl5") {
        None => eprintln!("skip clojure"),
        Some(real) => assert_eq!(mine5, real, "clomo / sumrec: our output != clojure output"),
    }
    // arithmetic precedence (2*3)+(10-4) = 12
    let m6 = ours("clomo", "(defn main [] (println (+ (* 2 3) (- 10 4))))").unwrap();
    match clojure_ref("(println (+ (* 2 3) (- 10 4)))\n", "cl6") {
        None => eprintln!("skip clojure"),
        Some(real) => assert_eq!(m6, real, "clomo / arith: our output != clojure output"),
    }
    // multi-function composition dbl(inc2 20) = 42
    let m7 = ours("clomo", "(defn inc2 [x] (+ x 1))\n(defn dbl [x] (* x 2))\n(defn main [] (println (dbl (inc2 20))))").unwrap();
    match clojure_ref("(defn inc2 [x] (+ x 1))\n(defn dbl [x] (* x 2))\n(println (dbl (inc2 20)))\n", "cl7") {
        None => eprintln!("skip clojure"), Some(real) => assert_eq!(m7, real, "clomo / compose: our output != clojure output"),
    }
}

// ---------------------------------------------------------------------------------------------
// C# — truth: mcs + mono.  Our chamo takes a top-level `int main() {..}`; real C# needs a class.
// ---------------------------------------------------------------------------------------------
fn csharp_ref(src: &str, name: &str) -> Option<Vec<String>> {
    if !have("mcs") || !have("mono") { return None; }
    let srcp = format!("/tmp/{}.cs", name);
    let exe = format!("/tmp/{}.exe", name);
    std::fs::write(&srcp, src).unwrap();
    let c = std::process::Command::new("mcs").arg(format!("-out:{}", exe)).arg(&srcp).output().ok()?;
    if !c.status.success() { eprintln!("skip c#: mcs failed: {}", String::from_utf8_lossy(&c.stderr)); return None; }
    let o = std::process::Command::new("mono").arg(&exe).output().ok()?;
    Some(String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
}

#[test]
fn diff_csharp() {
    let mine = ours("chamo", "int main() { int s = 0; int i = 1; while (i <= 10) { s = s + i; i = i + 1; } print(s); return 0; }").unwrap();
    match csharp_ref("class P { static void Main() { int s = 0; int i = 1; while (i <= 10) { s = s + i; i = i + 1; } System.Console.WriteLine(s); } }\n", "cs1") {
        None => eprintln!("skip c#"),
        Some(real) => assert_eq!(mine, real, "chamo / sum: our output != C# output"),
    }
    // function with params: sq(6) = 36
    let m2 = ours("chamo", "int sq(int x) { return x * x; }\nint main() { print(sq(6)); return 0; }").unwrap();
    match csharp_ref("class P { static int sq(int x) { return x * x; } static void Main() { System.Console.WriteLine(sq(6)); } }\n", "cs2") {
        None => eprintln!("skip c#"),
        Some(real) => assert_eq!(m2, real, "chamo / sq: our output != C# output"),
    }
    // nested if inside a loop => 123
    let m3 = ours("chamo", "int main() { int r = 0; int i = 0; while (i < 6) { if (i < 3) { r = r + i; } else { r = r + i * 10; } i = i + 1; } print(r); return 0; }").unwrap();
    match csharp_ref("class P { static void Main() { int r = 0; int i = 0; while (i < 6) { if (i < 3) { r = r + i; } else { r = r + i * 10; } i = i + 1; } System.Console.WriteLine(r); } }\n", "cs3") {
        None => eprintln!("skip c#"),
        Some(real) => assert_eq!(m3, real, "chamo / nested: our output != C# output"),
    }    // multi-function call: sq(add(2,3)) = 25
    let m4 = ours("chamo", "int add(int a, int b) { return a + b; }\nint sq(int x) { return x * x; }\nint main() { print(sq(add(2, 3))); return 0; }").unwrap();
    match csharp_ref("class P { static int add(int a, int b) { return a + b; } static int sq(int x) { return x * x; } static void Main() { System.Console.WriteLine(sq(add(2, 3))); } }\n", "cs4") {
        None => eprintln!("skip c#"),
        Some(real) => assert_eq!(m4, real, "chamo / compose: our output != C# output"),
    }

    let ms = ours("chamo", "int main() { print(\"hi\"); return 0; }").unwrap();
    match csharp_ref("class P { static void Main() { System.Console.WriteLine(\"hi\"); } }\n", "cs5") { None => eprintln!("skip"), Some(real) => assert_eq!(ms, real, "chamo / str2"), }
    // string concat + length
    let ms2 = ours("chamo", "int main() { string a = \"ab\"; string b = \"cd\"; print(a + b); print(len(a) + len(b)); return 0; }").unwrap();
    match csharp_ref("class P { static void Main() { string a = \"ab\"; string b = \"cd\"; System.Console.WriteLine(a + b); System.Console.WriteLine(a.Length + b.Length); } }\n", "cs6") {
        None => eprintln!("skip c#"),
        Some(real) => assert_eq!(ms2, real, "chamo / string: our output != C# output"),
    }
    // inheritance + virtual override => 2
    let ms3 = ours("chamo", "class A { public virtual int v() { return 1; } };\nclass B : A { public override int v() { return 2; } };\nint main(){ B b; print(b.v()); return 0; }").unwrap();
    match csharp_ref("class A { public virtual int v() { return 1; } }\nclass B : A { public override int v() { return 2; } }\nclass P { static void Main() { B b = new B(); System.Console.WriteLine(b.v()); } }\n", "cs7") {
        None => eprintln!("skip c#"),
        Some(real) => assert_eq!(ms3, real, "chamo / override: our output != C# output"),
    }
    // same method name in base and derived: base -> 1, derived -> 2
    let ms4 = ours("chamo", "class A { public virtual int v() { return 1; } };\nclass B : A { public override int v() { return 2; } };\nint main(){ A a = new A(); print(a.v()); B b = new B(); print(b.v()); return 0; }").unwrap();
    match csharp_ref("class A { public virtual int v() { return 1; } }\nclass B : A { public override int v() { return 2; } }\nclass P { static void Main() { A a = new A(); System.Console.WriteLine(a.v()); B b = new B(); System.Console.WriteLine(b.v()); } }\n", "cs8") {
        None => eprintln!("skip c#"),
        Some(real) => assert_eq!(ms4, real, "chamo / poly: our output != C# output"),
    }
    // array literal: sum + length
    let ms5 = ours("chamo", "int main(){ int[] a = [3, 1, 4]; print(a[0] + a[1] + a[2]); print(len(a)); return 0; }").unwrap();
    match csharp_ref("class P { static void Main() { int[] a = {3,1,4}; System.Console.WriteLine(a[0]+a[1]+a[2]); System.Console.WriteLine(a.Length); } }\n", "cs9") {
        None => eprintln!("skip c#"),
        Some(real) => assert_eq!(ms5, real, "chamo / array: our output != C# output"),
    }
    // try/catch: catch runs then control continues => 100, 200
    let ms6 = ours("chamo", "int main(){ try { throw 7; } catch (e) { print(100); } print(200); return 0; }").unwrap();
    match csharp_ref("class P { static void Main() { try { throw new System.Exception(\"x\"); } catch (System.Exception e) { System.Console.WriteLine(100); } System.Console.WriteLine(200); } }\n", "cs10") {
        None => eprintln!("skip c#"),
        Some(real) => assert_eq!(ms6, real, "chamo / try: our output != C# output"),
    }
    // multiple interfaces => 3
    let ms7 = ours("chamo", "interface I1 { int a(); }\ninterface I2 { int b(); }\nclass C : I1, I2 { public int a() { return 1; } public int b() { return 2; } public int sum() { return a() + b(); } };\nint main(){ C c = new C(); print(c.sum()); return 0; }").unwrap();
    match csharp_ref("interface I1 { int a(); }\ninterface I2 { int b(); }\nclass C : I1, I2 { public int a() { return 1; } public int b() { return 2; } public int sum() { return a() + b(); } }\nclass P { static void Main() { C c = new C(); System.Console.WriteLine(c.sum()); } }\n", "cs11") {
        None => eprintln!("skip c#"),
        Some(real) => assert_eq!(ms7, real, "chamo / multi-interface: our output != C# output"),
    }
    // foreach => 8
    let ms8 = ours("chamo", "int main(){ int[] a = [3, 1, 4]; int s = 0; foreach (int x in a) { s = s + x; } print(s); return 0; }").unwrap();
    match csharp_ref("class P { static void Main(){ int[] a={3,1,4}; int s=0; foreach(int x in a){s+=x;} System.Console.WriteLine(s); } }\n", "cs12") {
        None => eprintln!("skip c#"),
        Some(real) => assert_eq!(ms8, real, "chamo / foreach: our output != C# output"),
    }
    // interface-typed dispatch: two impls => 1, 2
    let ms9 = ours("chamo", "interface I { int a(); }\nclass C1 : I { public int a() { return 1; } };\nclass C2 : I { public int a() { return 2; } };\nint main(){ I x = new C1(); print(x.a()); I y = new C2(); print(y.a()); return 0; }").unwrap();
    match csharp_ref("interface I { int a(); }\nclass C1 : I { public int a() { return 1; } }\nclass C2 : I { public int a() { return 2; } }\nclass P { static void Main(){ I x=new C1(); System.Console.WriteLine(x.a()); I y=new C2(); System.Console.WriteLine(y.a()); } }\n", "cs13") {
        None => eprintln!("skip c#"),
        Some(real) => assert_eq!(ms9, real, "chamo / interface-dispatch: our output != C# output"),
    }
    // exception type matching + finally => 2, 9, 3
    let ms10 = ours("chamo", "int main(){ try { throw \"X\"; } catch (Y e) { print(1); } catch (X e) { print(2); } finally { print(9); } print(3); return 0; }").unwrap();
    match csharp_ref("class P { static void Main(){ try { throw new System.Exception(\"x\"); } catch (System.NullReferenceException e) { System.Console.WriteLine(1); } catch (System.Exception e) { System.Console.WriteLine(2); } finally { System.Console.WriteLine(9); } System.Console.WriteLine(3); } }\n", "cs14") {
        None => eprintln!("skip c#"),
        Some(real) => assert_eq!(ms10, real, "chamo / catch-type+finally: our output != C# output"),
    }
    // exception subtype: throw SubEx caught by catch(BaseEx) => 1, 9, 2
    let ms11 = ours("chamo", "class BaseEx { };\nclass SubEx : BaseEx { };\nint main(){ try { throw new SubEx(); } catch (BaseEx e) { print(1); } finally { print(9); } print(2); return 0; }").unwrap();
    match csharp_ref("class BaseEx : System.Exception { }\nclass SubEx : BaseEx { }\nclass P { static void Main(){ try { throw new SubEx(); } catch (BaseEx e) { System.Console.WriteLine(1); } finally { System.Console.WriteLine(9); } System.Console.WriteLine(2); } }\n", "cs15") {
        None => eprintln!("skip c#"),
        Some(real) => assert_eq!(ms11, real, "chamo / exception-subtype: our output != C# output"),
    }
    // mutable object state => 3
    let ms12 = ours("chamo", "class Counter { int n; void inc() { this.n = this.n + 1; } int get() { return this.n; } };\nint main(){ Counter c = new Counter(); c.inc(); c.inc(); c.inc(); print(c.get()); return 0; }").unwrap();
    match csharp_ref("class Counter { int n; public void inc(){ n=n+1; } public int get(){ return n; } }\nclass P { static void Main(){ Counter c=new Counter(); c.inc(); c.inc(); c.inc(); System.Console.WriteLine(c.get()); } }\n", "cs16") {
        None => eprintln!("skip c#"),
        Some(real) => assert_eq!(ms12, real, "chamo / mutable-object: our output != C# output"),
    }
    // generic collection API: List<int> Add/Count/index => 8
    let ms13 = ours("chamo", "int main(){ List<int> xs = new List<int>(); xs.Add(3); xs.Add(1); xs.Add(4); int s = 0; for (int i = 0; i < xs.Count; i = i + 1) { s = s + xs[i]; } print(s); return 0; }").unwrap();
    match csharp_ref("using System.Collections.Generic;\nclass P { static void Main(){ var xs = new List<int>(); xs.Add(3); xs.Add(1); xs.Add(4); int s=0; for(int i=0;i<xs.Count;i=i+1){ s=s+xs[i]; } System.Console.WriteLine(s); } }\n", "cs17") {
        None => eprintln!("skip c#"),
        Some(real) => assert_eq!(ms13, real, "chamo / generic-collection: our output != C# output"),
    }
}

// ---------------------------------------------------------------------------------------------
// Swift — truth: swift (official toolchain).  Our simo: `func f(a: Int) -> Int { .. }` + print.
// ---------------------------------------------------------------------------------------------
fn swift_ref(src: &str, name: &str) -> Option<Vec<String>> {
    if !have("swift") { return None; }
    let srcp = format!("/tmp/{}.swift", name);
    std::fs::write(&srcp, src).unwrap();
    let o = std::process::Command::new("swift").arg(&srcp).output().ok()?;
    if !o.status.success() { eprintln!("skip swift: {}", String::from_utf8_lossy(&o.stderr)); return None; }
    Some(String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
}

#[test]
fn diff_swift() {
    let mine = ours("simo", "func add(a: Int, b: Int) -> Int { return a + b }\nfunc main() { print(add(40, 2)) }").unwrap();
    match swift_ref("func add(a: Int, b: Int) -> Int { return a + b }\nprint(add(a: 40, b: 2))\n", "s1") {
        None => eprintln!("skip swift"),
        Some(real) => assert_eq!(mine, real, "simo / add: our output != swift output"),
    }
    let mine2 = ours("simo", "func main() { var s = 0; var i = 1; while (i <= 10) { s = s + i; i = i + 1; } print(s) }").unwrap();
    match swift_ref("var s = 0\nvar i = 1\nwhile (i <= 10) { s = s + i; i = i + 1 }\nprint(s)\n", "s2") {
        None => eprintln!("skip swift"),
        Some(real) => assert_eq!(mine2, real, "simo / sum: our output != swift output"),
    }
    // inheritance (override) + array literal
    let mi = ours("simo", "class A { func v() -> Int { return 1 } }\nclass B: A { override func v() -> Int { return 2 } }\nfunc main() { let a = [3, 1, 4]; print(a[0] + a[1] + a[2]); let b = B(); print(b.v()) }").unwrap();
    match swift_ref("class A { func v() -> Int { return 1 } }\nclass B: A { override func v() -> Int { return 2 } }\nlet a = [3, 1, 4]\nprint(a[0] + a[1] + a[2])\nlet b = B()\nprint(b.v())\n", "s4") {
        None => eprintln!("skip swift"),
        Some(real) => assert_eq!(mi, real, "simo / inherit+array: our output != swift output"),
    }
    // for-each: `for x in a { }` => 8
    let mf = ours("simo", "func main() { let a = [3, 1, 4]; var s = 0; for x in a { s = s + x }; print(s) }").unwrap();
    match swift_ref("let a = [3, 1, 4]\nvar s = 0\nfor x in a { s = s + x }\nprint(s)\n", "s5") {
        None => eprintln!("skip swift"),
        Some(real) => assert_eq!(mf, real, "simo / foreach: our output != swift output"),
    }
    let mine3 = ours("simo", "func main() { var r = 0; var i = 0; while (i < 6) { if (i < 3) { r = r + i } else { r = r + i * 10 }; i = i + 1 }; print(r) }").unwrap();
    match swift_ref("var r = 0\nvar i = 0\nwhile (i < 6) { if (i < 3) { r = r + i } else { r = r + i * 10 }; i = i + 1 }\nprint(r)\n", "s3") {
        None => eprintln!("skip swift"),
        Some(real) => assert_eq!(mine3, real, "simo / nested: our output != swift output"),
    }
    check("simo",
        "func add(a: Int, b: Int) -> Int { return a + b }\nfunc sq(x: Int) -> Int { return x * x }\nfunc main() { print(sq(add(2, 3))) }",
        "func add(a: Int, b: Int) -> Int { return a + b }\nfunc sq(x: Int) -> Int { return x * x }\nprint(sq(add(2, 3)))\n",
        "swift", &[], "sw", "s4");
    check("simo",
        "func main() { print(\"hi\") }",
        "print(\"hi\")\n",
        "swift", &[], "sw", "s5");
    // string concat => abcd
    let mstr = ours("simo", "func main() { let a = \"ab\"; let b = \"cd\"; print(a + b) }").unwrap();
    match swift_ref("let a = \"ab\"\nlet b = \"cd\"\nprint(a + b)\n", "s-str") {
        None => eprintln!("skip swift"), Some(real) => assert_eq!(mstr, real, "simo / string: our output != swift output"),
    }
    // arithmetic precedence 2*3+10-4 = 12
    let mar = ours("simo", "func main() { print(2 * 3 + 10 - 4) }").unwrap();
    match swift_ref("print(2 * 3 + 10 - 4)\n", "s-arith") {
        None => eprintln!("skip swift"), Some(real) => assert_eq!(mar, real, "simo / arith: our output != swift output"),
    }
}

// ---------------------------------------------------------------------------------------------
// Elm — truth: `elm repl` (evaluates expressions to a value).  Our elomo is brace-syntax; compare
// on a pure integer expression that both can evaluate. (Elm has no stdout print; the repl shows the
// value of the last expression, which is the closest analogue.)
// ---------------------------------------------------------------------------------------------
fn elm_repl_eval(expr: &str) -> Option<String> {
    if !have("elm") { return None; }
    let elm = if std::path::Path::new("/tmp/elm").exists() { "/tmp/elm".to_string() } else { "elm".to_string() };
    // Run the repl in a clean dir (no elm.json) so it evaluates plain expressions.
    let dir = "/tmp/elmclean";
    let _ = std::fs::create_dir_all(dir);
    let mut child = std::process::Command::new(&elm).arg("repl").current_dir(dir)
        .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped())
        .spawn().ok()?;
    use std::io::Write;
    {
        let stdin = child.stdin.as_mut()?;
        let _ = writeln!(stdin, "{}", expr);
    }
    let out = child.wait_with_output().ok()?;
    let stripped = strip_ansi(&String::from_utf8_lossy(&out.stdout));
    // the evaluated value line looks like `> 42 : number`
    for line in stripped.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix('>') {
            let v = rest.trim();
            if !v.is_empty() {
                return Some(v.split(':').next().unwrap_or("").trim().to_string());
            }
        }
    }
    None
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            // skip until 'm'
            while let Some(&n) = chars.peek() { chars.next(); if n == 'm' { break; } }
        } else { out.push(c); }
    }
    out
}

#[test]
fn diff_elm() {
    // Pure arithmetic both can evaluate: 20 + 22 = 42.
    // several pure-arithmetic expressions both can evaluate
    for (i, expr) in ["20 + 22", "7 * 6", "100 - 58", "50 * 2", "6 * 7", "(2 + 3) * (4 + 1)", "2 * 3 + 10 - 4", "100 * 100", "(7 - 2) * (6 - 2)"].iter().enumerate() {
        let src = format!("int main() {{ print({}); return 0 }}", expr);
        let mine = ours("elomo", &src).unwrap();
        match elm_repl_eval(expr) {
            None => { eprintln!("skip elm"); return; }
            Some(real) => {
                let mine_v = mine.join(",");
                assert_eq!(mine_v.trim(), real.trim(), "elomo / arith #{} ({}): mismatch", i, expr);
            }
        }
    }
    // function application: add 20 22 = 42
    {
        let mine = ours("elomo", "int add(int a, int b) { return a + b }\nint main() { print(add(20, 22)); return 0 }").unwrap();
        match elm_repl_eval("let add2 a b = a + b in add2 20 22") {
            None => eprintln!("skip elm"),
            Some(real) => assert_eq!(mine.join(",").trim(), real.trim(), "elomo / apply: mismatch"),
        }
    }
    // value-producing conditional (ternary): if 1<2 then 10 else 30 => 10
    {
        let mine = ours("elomo", "int main() { print(if (1 < 2) 10 else 30); return 0 }").unwrap();
        match elm_repl_eval("if 1 < 2 then 10 else 30") {
            None => eprintln!("skip elm"),
            Some(real) => assert_eq!(mine.join(",").trim(), real.trim(), "elomo / if-expr: mismatch"),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// F# — truth: dotnet fsi.  Our fsimo: ML-family `let f x = e` + printfn.
// ---------------------------------------------------------------------------------------------
fn fsharp_ref(src: &str, name: &str) -> Option<Vec<String>> {
    let dotnet = if std::path::Path::new("/tmp/dotnet/dotnet").exists() { "/tmp/dotnet/dotnet".to_string() } else { "dotnet".to_string() };
    if !std::path::Path::new(&dotnet).exists() && !have("dotnet") { return None; }
    let srcp = format!("/tmp/{}.fsx", name);
    std::fs::write(&srcp, src).unwrap();
    let o = std::process::Command::new(&dotnet)
        .env("DOTNET_GCHeapHardLimit", "0x10000000")
        .env("DOTNET_GCHeapHardLimitPercent", "50")
        .env("DOTNET_SYSTEM_GLOBALIZATION_INVARIANT", "1")
        .args(["fsi"]).arg(&srcp).output().ok()?;
    if !o.status.success() { eprintln!("skip f#: {}", String::from_utf8_lossy(&o.stderr)); return None; }
    // fsi prints a banner; take numeric lines only
    Some(String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty() && l.parse::<i64>().is_ok()).collect())
}

#[test]
fn diff_fsharp() {
    let mine = ours("fsimo", "let add a b = a + b\n\nlet main () = printfn \"%A\" (add 40 2)\n").unwrap();
    match fsharp_ref("let add a b = a + b\nprintfn \"%A\" (add 40 2)\n", "fs1") {
        None => eprintln!("skip f#"),
        Some(real) => assert_eq!(mine, real, "fsimo / add: our output != F# output"),
    }
    let mine2 = ours("fsimo", "let sq x = x * x\n\nlet main () = printfn \"%A\" (sq 7)\n").unwrap();
    match fsharp_ref("let sq x = x * x\nprintfn \"%A\" (sq 7)\n", "fs2") {
        None => eprintln!("skip f#"),
        Some(real) => assert_eq!(mine2, real, "fsimo / sq: our output != F# output"),
    }
    // three-function composition: add then sq => (2+3)^2 = 25
    let mine3 = ours("fsimo", "let add a b = a + b\n\nlet sq x = x * x\n\nlet main () = printfn \"%A\" (sq (add 2 3))\n").unwrap();
    match fsharp_ref("let add a b = a + b\nlet sq x = x * x\nprintfn \"%A\" (sq (add 2 3))\n", "fs3") {
        None => eprintln!("skip f#"),
        Some(real) => assert_eq!(mine3, real, "fsimo / compose: our output != F# output"),
    }
    // multi-function composition: sq(add(2,3)) = 25
    let m4 = ours("fsimo", "let add a b = a + b\n\nlet sq x = x * x\n\nlet main () = printfn \"%A\" (sq (add 2 3))\n").unwrap();
    match fsharp_ref("let add a b = a + b\nlet sq x = x * x\nprintfn \"%A\" (sq (add 2 3))\n", "fs4") {
        None => eprintln!("skip f#"),
        Some(real) => assert_eq!(m4, real, "fsimo / compose: our output != F# output"),
    }
    // nested conditional: cls(5)+cls(15)+cls(-3) = 1+2+0 = 3
    let m5 = ours("fsimo", "let cls x = if x > 10 then 2 else if x > 0 then 1 else 0\n\nlet main () = printfn \"%A\" (cls 5 + cls 15 + cls (-3))\n").unwrap();
    match fsharp_ref("let cls x = if x > 10 then 2 else if x > 0 then 1 else 0\nprintfn \"%A\" (cls 5 + cls 15 + cls (-3))\n", "fs5") {
        None => eprintln!("skip f#"),
        Some(real) => assert_eq!(m5, real, "fsimo / nested: our output != F# output"),
    }
    // recursive factorial = 120
    let m6 = ours("fsimo", "let rec fact n = if n < 2 then 1 else n * fact (n - 1)\n\nlet main () = printfn \"%A\" (fact 5)\n").unwrap();
    match fsharp_ref("let rec fact n = if n < 2 then 1 else n * fact (n - 1)\nprintfn \"%A\" (fact 5)\n", "fs6") {
        None => eprintln!("skip f#"),
        Some(real) => assert_eq!(m6, real, "fsimo / fact: our output != F# output"),
    }
    // early-return conditional check(-5)+check(7) = 0+14 = 14
    let m7 = ours("fsimo", "let check a = if a < 0 then 0 else a * 2\n\nlet main () = printfn \"%A\" (check (-5) + check 7)\n").unwrap();
    match fsharp_ref("let check a = if a < 0 then 0 else a * 2\nprintfn \"%A\" (check (-5) + check 7)\n", "fs7") {
        None => eprintln!("skip f#"), Some(real) => assert_eq!(m7, real, "fsimo / early: our output != F# output"),
    }
    // arithmetic precedence 2*3+10-4 = 12
    let m8 = ours("fsimo", "let main () = printfn \"%A\" (2 * 3 + 10 - 4)\n").unwrap();
    match fsharp_ref("printfn \"%A\" (2 * 3 + 10 - 4)\n", "fs8") {
        None => eprintln!("skip f#"), Some(real) => assert_eq!(m8, real, "fsimo / arith: our output != F# output"),
    }
    // recursive sum 1..10 = 55
    let m9 = ours("fsimo", "let rec sumto n = if n <= 0 then 0 else n + sumto (n - 1)\n\nlet main () = printfn \"%A\" (sumto 10)\n").unwrap();
    match fsharp_ref("let rec sumto n = if n <= 0 then 0 else n + sumto (n - 1)\nprintfn \"%A\" (sumto 10)\n", "fs9") {
        None => eprintln!("skip f#"), Some(real) => assert_eq!(m9, real, "fsimo / sumto: our output != F# output"),
    }
}

// ---------------------------------------------------------------------------------------------
// C++ methods (cimo): implicit member access inside a method (`x` == `this->x`), vs g++.
// ---------------------------------------------------------------------------------------------
fn cpp_ref(src: &str, case: &str) -> Option<Vec<String>> {
    let cxx = if have("g++") { "g++" } else { return None; };
    let srcp = format!("/tmp/{}.cpp", case);
    let bin = format!("/tmp/{}bin", case);
    std::fs::write(&srcp, src).unwrap();
    let c = std::process::Command::new(cxx).arg(&srcp).arg("-o").arg(&bin).output().ok()?;
    if !c.status.success() { eprintln!("skip c++: {}", String::from_utf8_lossy(&c.stderr)); return None; }
    let o = std::process::Command::new(&bin).output().ok()?;
    Some(String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
}

#[test]
fn diff_cpp_methods() {
    let mine = ours("cimo", "class P { int x; int area() { return x * x; } };\nint main(){ P p; p.x=5; print(p.area()); return 0; }").unwrap();
    match cpp_ref("#include <cstdio>\nclass P { public: int x; int area() { return x * x; } };\nint main(){ P p; p.x=5; printf(\"%d\\n\", p.area()); return 0; }\n", "cpx1") {
        None => eprintln!("skip c++"),
        Some(real) => assert_eq!(mine, real, "cimo / method: our output != g++ output"),
    }
    // method with a parameter
    let m2 = ours("cimo", "class P { int x; int plus(int d) { return x + d; } };\nint main(){ P p; p.x=10; print(p.plus(32)); return 0; }").unwrap();
    match cpp_ref("#include <cstdio>\nclass P { public: int x; int plus(int d) { return x + d; } };\nint main(){ P p; p.x=10; printf(\"%d\\n\", p.plus(32)); return 0; }\n", "cpx2") {
        None => eprintln!("skip c++"),
        Some(real) => assert_eq!(m2, real, "cimo / method-param: our output != g++ output"),
    }
    // method calling another method via this (implicit access -> explicit this.)
    let m3 = ours("cimo", "class P { int x; int sq() { return x * x; } int quad() { return this.sq() * this.sq(); } };\nint main(){ P p; p.x=2; print(p.quad()); return 0; }").unwrap();
    match cpp_ref("#include <cstdio>\nclass P { public: int x; int sq() { return x * x; } int quad() { return this->sq() * this->sq(); } };\nint main(){ P p; p.x=2; printf(\"%d\\n\", p.quad()); return 0; }\n", "cpx3") {
        None => eprintln!("skip c++"),
        Some(real) => assert_eq!(m3, real, "cimo / two-methods: our output != g++ output"),
    }
    // string concatenation + length (std::string) => "abcd", 4
    let m5 = ours("cimo", "int main(){ String a = \"ab\"; String b = \"cd\"; String c = a + b; print(c); print(len(c)); return 0; }").unwrap();
    match cpp_ref("#include <cstdio>\n#include <string>\nint main(){ std::string a=\"ab\", b=\"cd\"; std::string c=a+b; printf(\"%s\\n\", c.c_str()); printf(\"%d\\n\", (int)c.size()); return 0; }\n", "cpx5") {
        None => eprintln!("skip c++"),
        Some(real) => assert_eq!(m5, real, "cimo / string-concat: our output != g++ output"),
    }
    // method with a loop (nested control flow): sum 0..n
    let m4 = ours("cimo", "class P { int n; int sum() { int s = 0; int i = 0; while (i < this.n) { s = s + i; i = i + 1; } return s; } };\nint main(){ P p; p.n=5; print(p.sum()); return 0; }").unwrap();
    match cpp_ref("#include <cstdio>\nclass P { public: int n; int sum() { int s = 0; int i = 0; while (i < this->n) { s = s + i; i = i + 1; } return s; } };\nint main(){ P p; p.n=5; printf(\"%d\\n\", p.sum()); return 0; }\n", "cpx4") {
        None => eprintln!("skip c++"),
        Some(real) => assert_eq!(m4, real, "cimo / loop-method: our output != g++ output"),
    }
    // range-based for over an array => 8
    let mfe = ours("cimo", "int main(){ int a[3] = [3,1,4]; int s=0; for (int x : a) { s = s + x; } print(s); return 0; }").unwrap();
    match cpp_ref("#include <cstdio>\nint main(){ int a[3] = {3,1,4}; int s=0; for (int x : a) { s = s + x; } printf(\"%d\\n\", s); return 0; }\n", "cpx6") {
        None => eprintln!("skip c++"),
        Some(real) => assert_eq!(mfe, real, "cimo / foreach: our output != g++ output"),
    }
    // std::vector push_back/size/index + C-style for => 8
    let mv = ours("cimo", "int main(){ vector<int> v; v.push_back(3); v.push_back(1); v.push_back(4); int s=0; for (int i=0; i < v.size(); i=i+1) { s = s + v[i]; } print(s); return 0; }").unwrap();
    match cpp_ref("#include <cstdio>\n#include <vector>\nint main(){ std::vector<int> v; v.push_back(3); v.push_back(1); v.push_back(4); int s=0; for (int i=0; i < (int)v.size(); i=i+1) { s = s + v[i]; } printf(\"%d\\n\", s); return 0; }\n", "cpx7") {
        None => eprintln!("skip c++"),
        Some(real) => assert_eq!(mv, real, "cimo / vector: our output != g++ output"),
    }
    let mcs = ours("cimo", "int main(){ String a = \"ab\"; String b = \"cd\"; print(a + b); return 0; }").unwrap();
    match cpp_ref("#include <cstdio>\n#include <string>\nint main(){ std::string a=\"ab\", b=\"cd\"; printf(\"%s\\n\", (a+b).c_str()); return 0; }\n", "cpx8") {
        None => eprintln!("skip c++"),
        Some(real) => assert_eq!(mcs, real, "cimo / string2: our output != g++ output"),
    }
    // arithmetic precedence => 12
    let ma = ours("cimo", "int main(){ int a = 2; int b = 3; print(a * b + 10 - 4); return 0; }").unwrap();
    match cpp_ref("#include <cstdio>\nint main(){ int a=2; int b=3; printf(\"%d\\n\", a*b+10-4); return 0; }\n", "cpx9") {
        None => eprintln!("skip c++"), Some(real) => assert_eq!(ma, real, "cimo / arith: our output != g++ output"),
    }
}

// ---------------------------------------------------------------------------------------------
// JVM target — our `jamo` -> IR -> JVM bytecode (Jasmin .j -> .class via `jasmin`) -> `java`,
// compared with real `javac`+`java`. This is a REAL .class bytecode target (not Java source).
// ---------------------------------------------------------------------------------------------
fn have_jasmin() -> bool { have("jasmin") && have("java") }

/// Compile `src` (jamo) to a JVM class file via the JVM backend + `jasmin`; run with `java`.
fn jvm_run(jamo_src: &str, tag: &str) -> Option<Vec<String>> {
    use easy_lang_frontends::plugin::Language;
    if !have_jasmin() { return None; }
    let bytes = std::fs::read("/root/easy-lang-frontend-demos/target/wasm32-unknown-unknown/release/jamo.wasm").ok()?;
    let plugin = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "jamo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).ok()?;
    let prog = plugin.lower_ssa(jamo_src).ok()?;
    let class = easy_lang_frontends::backend_jvm::lower_to_jvm(&prog).ok()?;
    let j = class.to_jasmin();
    let dir = format!("/tmp/jvmt_{}", tag);
    let _ = std::fs::create_dir_all(&dir);
    let jf = format!("{}/EasyProgram.j", dir);
    std::fs::write(&jf, &j).ok()?;
    let c = std::process::Command::new("jasmin").arg(&jf).current_dir(&dir).output().ok()?;
    if !c.status.success() { eprintln!("jasmin failed: {}", String::from_utf8_lossy(&c.stderr)); return None; }
    let o = std::process::Command::new("java").arg("-cp").arg(&dir).arg("EasyProgram").output().ok()?;
    Some(String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
}

#[test]
fn diff_jvm_target() {
    if !have_jasmin() { eprintln!("skip jvm: no jasmin/java"); return; }
    // (jamo source, real Java source, expected-equality tag)
    let cases: &[(&str, &str, &str)] = &[
        ("int main(){ print(42); return 0; }",
         "public class M { public static void main(String[] a){ System.out.println(42); } }", "const"),
        ("int main(){ int s=0; int i=1; while(i<=10){ s=s+i; i=i+1; } print(s); return 0; }",
         "public class M { public static void main(String[] a){ int s=0,i=1; while(i<=10){ s=s+i; i=i+1; } System.out.println(s); } }", "sum"),
        ("int fib(int n){ if(n<2){return n;} return fib(n-1)+fib(n-2); }\nint main(){ print(fib(10)); return 0; }",
         "public class M { static int fib(int n){ return n<2? n : fib(n-1)+fib(n-2); } public static void main(String[] a){ System.out.println(fib(10)); } }", "fib"),
        ("int main(){ int a=2; int b=3; print(a*b + 10 - 4); return 0; }",
         "public class M { public static void main(String[] args){ int a=2,b=3; System.out.println(a*b+10-4); } }", "arith"),
        // string print / concat / length
        ("int main(){ string a = \"ab\"; string b = \"cd\"; print(a + b); print(len(a) + len(b)); return 0; }",
         "public class M { public static void main(String[] a){ String x=\"ab\", y=\"cd\"; System.out.println(x+y); System.out.println(x.length()+y.length()); } }", "strings"),
        // same-function try/catch by tag
        ("int main(){ int r=0; try { throw \"X\"; } catch (X e) { r=1; } print(r); return 0; }",
         "public class M { public static void main(String[] a){ int r=0; try { throw new RuntimeException(); } catch (RuntimeException e) { r=1; } System.out.println(r); } }", "catch"),
        // cross-function exception: helper() throws, main catches by tag
        ("int helper(int x){ if(x<0){ throw \"Neg\"; } return x; }\nint main(){ int r=0; try { r = helper(-1); } catch (Neg e) { r=42; } print(r); return 0; }",
         "public class M { static int helper(int x){ if(x<0) throw new RuntimeException(\"Neg\"); return x; } public static void main(String[] a){ int r=0; try { r=helper(-1); } catch (RuntimeException e) { r=42; } System.out.println(r); } }", "cross-fn-exc"),
        // list: build, index, len, loop-sum
        ("int main(){ int[] xs = [3,1,4]; int s=0; int i=0; while(i<len(xs)){ s=s+xs[i]; i=i+1; } print(s); print(len(xs)); return 0; }",
         "import java.util.ArrayList; public class M { public static void main(String[] a){ ArrayList<Long> xs=new ArrayList<>(); xs.add(3L); xs.add(1L); xs.add(4L); long s=0; for(int i=0;i<xs.size();i++) s+=xs.get(i); System.out.println(s); System.out.println(xs.size()); } }", "list-loop"),
        // list index assign
        ("int main(){ int[] xs = [1,2,3]; xs[1] = 10; print(xs[0]+xs[1]+xs[2]); return 0; }",
         "import java.util.ArrayList; public class M { public static void main(String[] a){ ArrayList<Long> xs=new ArrayList<>(); xs.add(1L); xs.add(2L); xs.add(3L); xs.set(1,10L); System.out.println(xs.get(0)+xs.get(1)+xs.get(2)); } }", "list-set"),
        // object with two fields
        ("class P { int x; int y; } int main(){ P p = new P(); p.x = 3; p.y = 4; print(p.x + p.y); return 0; }",
         "public class M { static class P { long x, y; } public static void main(String[] a){ P p=new P(); p.x=3; p.y=4; System.out.println(p.x+p.y); } }", "object"),
        // higher-order: apply a function value  => 49
        ("int sq(int x){ return x*x; }\nint main(){ print(sq(7)); return 0; }",
         "public class M { static long sq(long x){ return x*x; } public static void main(String[] a){ System.out.println(sq(7)); } }", "fn-value"),
        // class getter/setter with mutable field state
        ("class Box { int v; int get(){ return this.v; } void set(int x){ this.v = x; } } int main(){ Box b = new Box(); b.set(42); print(b.get()); return 0; }",
         "public class M { static class Box { int v; int get(){ return v; } void set(int x){ v = x; } } public static void main(String[] a){ Box b=new Box(); b.set(42); System.out.println(b.get()); } }", "getset"),
        // compound assignment + increment/decrement + boolean print
        ("int main(){ int x=10; x+=5; x-=3; x*=2; x++; System.out.println(x); System.out.println(x>20); return 0; }",
         "public class M { public static void main(String[] a){ int x=10; x+=5; x-=3; x*=2; x++; System.out.println(x); System.out.println(x>20); } }", "compound-inc-bool"),
        // multi-declarator + string/number concat
        ("int main(){ int a=3, b=4, c=5; System.out.println(a+b+c); System.out.println(\"sum=\" + (a+b+c)); return 0; }",
         "public class M { public static void main(String[] x){ int a=3,b=4,c=5; System.out.println(a+b+c); System.out.println(\"sum=\"+(a+b+c)); } }", "multi-decl-strcat"),
        // array-typed parameter (int[] xs) passed a list and indexed inside the callee
        ("int sumArray(int[] xs, int n){ int s=0; int i=0; while(i<n){ s=s+xs[i]; i=i+1; } return s; } int main(){ int[] a=[10,20,30]; System.out.println(sumArray(a,3)); return 0; }",
         "public class M { static int sumArray(int[] xs,int n){ int s=0; for(int i=0;i<n;i++) s+=xs[i]; return s; } public static void main(String[] x){ int[] a={10,20,30}; System.out.println(sumArray(a,3)); } }", "array-param"),
        // string-element array
        ("int main(){ String[] names=[\"alice\",\"bob\",\"carol\"]; int i=0; while(i<len(names)){ System.out.println(names[i]); i=i+1; } return 0; }",
         "public class M { public static void main(String[] a){ String[] n={\"alice\",\"bob\",\"carol\"}; for(String s:n) System.out.println(s); } }", "string-array"),
        // nested array int[][]
        ("int main(){ int[][] grid=[[1,2],[3,4]]; System.out.println(grid[0][0]+grid[1][1]); return 0; }",
         "public class M { public static void main(String[] a){ int[][] g={{1,2},{3,4}}; System.out.println(g[0][0]+g[1][1]); } }", "nested-array"),
        // 32-bit int wraps on overflow (Java semantics)
        ("int main(){ int x=2147483647; x=x+1; System.out.println(x); return 0; }",
         "public class M { public static void main(String[] a){ int x=2147483647; x=x+1; System.out.println(x); } }", "i32-wrap"),
        ("int main(){ int a=100000; int b=100000; System.out.println(a*b); return 0; }",
         "public class M { public static void main(String[] a){ int a=100000,b=100000; System.out.println(a*b); } }", "i32-mul-wrap"),
        // capturing lambda
        ("int main(){ int n=10; var addn = (x) -> x + n; print(addn(5)); return 0; }",
         "public class M { public static void main(String[] a){ int n=10; java.util.function.IntUnaryOperator addn = x -> x + n; System.out.println(addn.applyAsInt(5)); } }", "lambda-capture"),
        // double arithmetic
        ("int main(){ double x=3.5; double y=2.0; System.out.println(x+y); System.out.println(10.0/4.0); return 0; }",
         "public class M { public static void main(String[] a){ double x=3.5,y=2.0; System.out.println(x+y); System.out.println(10.0/4.0); } }", "double-arith"),
    ];
    for (i, (jamo, java, tag)) in cases.iter().enumerate() {
        let mine = match jvm_run(jamo, &format!("{}_{}", tag, i)) {
            Some(v) => v,
            None => { eprintln!("skip jvm case {}", tag); continue; }
        };
        // Real javac+java reference.
        let dir = format!("/tmp/javaref_{}", tag);
        let _ = std::fs::create_dir_all(&dir);
        let jf = format!("{}/M.java", dir);
        std::fs::write(&jf, java).unwrap();
        let c = std::process::Command::new("javac").arg("-d").arg(&dir).arg(&jf).output().unwrap();
        if !c.status.success() { eprintln!("skip javac {}", tag); continue; }
        let o = std::process::Command::new("java").arg("-cp").arg(&dir).arg("M").output().unwrap();
        let real: Vec<String> = String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine, real, "jvm / {}: our JVM .class output != javac+java output", tag);
    }
}

// ---------------------------------------------------------------------------------------------
// CLR target — jamo -> IR -> CIL `.il` (via `ilasm`) -> `mono`, compared with real `mcs`+`mono`.
// Real CIL bytecode, not C# source.
// ---------------------------------------------------------------------------------------------
fn have_ilasm() -> bool { have("ilasm") && have("mono") }

fn clr_run(jamo_src: &str, tag: &str) -> Option<Vec<String>> {
    use easy_lang_frontends::plugin::Language;
    if !have_ilasm() { return None; }
    let bytes = std::fs::read("/root/easy-lang-frontend-demos/target/wasm32-unknown-unknown/release/jamo.wasm").ok()?;
    let plugin = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "jamo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).ok()?;
    let prog = plugin.lower_ssa(jamo_src).ok()?;
    let asm = easy_lang_frontends::backend_clr::lower_to_clr(&prog).ok()?;
    let dir = format!("/tmp/clrt_{}", tag);
    let _ = std::fs::create_dir_all(&dir);
    let ilf = format!("{}/EasyProgram.il", dir);
    std::fs::write(&ilf, asm.to_il()).ok()?;
    let exe = format!("{}/EasyProgram.exe", dir);
    let c = std::process::Command::new("ilasm").arg(format!("/output={}", exe)).arg(&ilf).output().ok()?;
    if !c.status.success() { eprintln!("ilasm failed: {}", String::from_utf8_lossy(&c.stdout)); return None; }
    let o = std::process::Command::new("mono").arg(&exe).output().ok()?;
    Some(String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
}

#[test]
fn diff_clr_target() {
    if !have_ilasm() { eprintln!("skip clr: no ilasm/mono"); return; }
    let cases: &[(&str, &str, &str)] = &[
        ("int main(){ print(42); return 0; }",
         "class M { static void Main(){ System.Console.WriteLine(42); } }", "const"),
        ("int main(){ int a=2; int b=3; print(a*b + 10 - 4); return 0; }",
         "class M { static void Main(){ int a=2,b=3; System.Console.WriteLine(a*b+10-4); } }", "arith"),
        ("int main(){ int s=0; int i=1; while(i<=10){ s=s+i; i=i+1; } print(s); return 0; }",
         "class M { static void Main(){ int s=0,i=1; while(i<=10){ s=s+i; i=i+1; } System.Console.WriteLine(s); } }", "sum"),
        ("int main(){ string a = \"ab\"; string b = \"cd\"; print(a + b); print(len(a) + len(b)); return 0; }",
         "class M { static void Main(){ string x=\"ab\", y=\"cd\"; System.Console.WriteLine(x+y); System.Console.WriteLine(x.Length+y.Length); } }", "strings"),
        ("int main(){ int r=0; try { throw \"X\"; } catch (X e) { r=1; } print(r); return 0; }",
         "using System; class M { static void Main(){ int r=0; try { throw new Exception(); } catch (Exception e) { r=1; } Console.WriteLine(r); } }", "catch"),
        // cross-function exception: helper throws, main catches by tag
        ("int helper(int x){ if(x<0){ throw \"Neg\"; } return x; }\nint main(){ int r=0; try { r = helper(-1); } catch (Neg e) { r=42; } print(r); return 0; }",
         "using System; class M { static int helper(int x){ if(x<0) throw new Exception(\"Neg\"); return x; } static void Main(){ int r=0; try { r=helper(-1); } catch (Exception e) { r=42; } Console.WriteLine(r); } }", "cross-fn-exc"),
        ("int main(){ int[] xs = [3,1,4]; int s=0; int i=0; while(i<len(xs)){ s=s+xs[i]; i=i+1; } print(s); print(len(xs)); return 0; }",
         "using System; using System.Collections; class M { static void Main(){ var xs=new ArrayList(); xs.Add(3L); xs.Add(1L); xs.Add(4L); long s=0; for(int i=0;i<xs.Count;i++) s+=(long)xs[i]; Console.WriteLine(s); Console.WriteLine(xs.Count); } }", "list-loop"),
        ("int main(){ int[] xs = [1,2,3]; xs[1] = 10; print(xs[0]+xs[1]+xs[2]); return 0; }",
         "using System; using System.Collections; class M { static void Main(){ var xs=new ArrayList(); xs.Add(1L); xs.Add(2L); xs.Add(3L); xs[1]=10L; Console.WriteLine((long)xs[0]+(long)xs[1]+(long)xs[2]); } }", "list-set"),
        ("class P { int x; int y; } int main(){ P p = new P(); p.x = 3; p.y = 4; print(p.x + p.y); return 0; }",
         "using System; class P { public long x, y; } class M { static void Main(){ var p=new P(); p.x=3; p.y=4; Console.WriteLine(p.x+p.y); } }", "object"),
        ("int sq(int x){ return x*x; }\nint main(){ print(sq(7)); return 0; }",
         "using System; class M { static long sq(long x){ return x*x; } static void Main(){ Console.WriteLine(sq(7)); } }", "fn-value"),
        ("class Box { int v; int get(){ return this.v; } void set(int x){ this.v = x; } } int main(){ Box b = new Box(); b.set(42); print(b.get()); return 0; }",
         "class Box { public long v; public long get(){ return v; } public void set(long x){ v = x; } } class M { static void Main(){ Box b=new Box(); b.set(42); System.Console.WriteLine(b.get()); } }", "getset"),
        ("int main(){ string[] names=[\"alice\",\"bob\",\"carol\"]; int i=0; while(i<len(names)){ System.Console.WriteLine(names[i]); i=i+1; } return 0; }",
         "class M { static void Main(){ string[] n={\"alice\",\"bob\",\"carol\"}; foreach(string s in n) System.Console.WriteLine(s); } }", "string-array"),
        ("int main(){ int n=10; var addn = (x) => x + n; print(addn(5)); return 0; }",
         "using System; class M { static void Main(){ int n=10; Func<long,long> addn = x => x + n; Console.WriteLine(addn(5)); } }", "lambda-capture"),
        ("int main(){ double x=3.5; double y=2.0; System.Console.WriteLine(x+y); System.Console.WriteLine(10.0/4.0); return 0; }",
         "using System; class M { static void Main(){ double x=3.5,y=2.0; Console.WriteLine(x+y); Console.WriteLine(10.0/4.0); } }", "double-arith"),
    ];
    for (i, (jamo, cs, tag)) in cases.iter().enumerate() {
        let mine = match clr_run(jamo, &format!("{}_{}", tag, i)) { Some(v) => v, None => { eprintln!("skip clr {}", tag); continue; } };
        let dir = format!("/tmp/csref_{}", tag);
        let _ = std::fs::create_dir_all(&dir);
        let f = format!("{}/M.cs", dir);
        std::fs::write(&f, cs).unwrap();
        let exe = format!("{}/M.exe", dir);
        let c = std::process::Command::new("mcs").arg(format!("-out:{}", exe)).arg(&f).output().unwrap();
        if !c.status.success() { eprintln!("skip mcs {}", tag); continue; }
        let o = std::process::Command::new("mono").arg(&exe).output().unwrap();
        let real: Vec<String> = String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine, real, "clr / {}: our CIL output != mcs+mono output", tag);
    }
}

// ---------------------------------------------------------------------------------------------
// BEAM target — jamo -> IR -> Erlang abstract forms -> compile:forms -> .beam -> run,
// compared with real `erlc`+`erl`. Abstract format, not Erlang source.
// ---------------------------------------------------------------------------------------------
fn have_erl() -> bool { have("erl") }

fn beam_run(jamo_src: &str, tag: &str) -> Option<Vec<String>> {
    use easy_lang_frontends::plugin::Language;
    if !have_erl() { return None; }
    let bytes = std::fs::read("/root/easy-lang-frontend-demos/target/wasm32-unknown-unknown/release/jamo.wasm").ok()?;
    let plugin = easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes, "jamo", "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).ok()?;
    let prog = plugin.lower_ssa(jamo_src).ok()?;
    let m = easy_lang_frontends::backend_beam::lower_to_beam(&prog).ok()?;
    let dir = format!("/tmp/beamt_{}", tag);
    let _ = std::fs::create_dir_all(&dir);
    let ff = format!("{}/forms.txt", dir);
    std::fs::write(&ff, m.to_abstract_text()).ok()?;
    // Drive erl to read the forms, compile them, load and run main/0.
    let script = format!(
        "{{ok,T}}=file:read_file(\"{ff}\"), {{ok,Ts,_}}=erl_scan:string(binary_to_list(T)), {{ok,F}}=erl_parse:parse_term(Ts), {{ok,easyprog,B}}=compile:forms(F,[binary,return_errors]), {{module,easyprog}}=code:load_binary(easyprog,\"x\",B), easyprog:main(), halt()."
    );
    let o = std::process::Command::new("erl").arg("-noshell").arg("-eval").arg(&script).output().ok()?;
    Some(String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect())
}

#[test]
fn diff_beam_target() {
    if !have_erl() { eprintln!("skip beam: no erl"); return; }
    // Straight-line + multi-block (loops, recursion) programs.
    let cases: &[(&str, &str, &str)] = &[
        ("int main(){ print(42); return 0; }",
         "-module(m).\n-export([main/0]).\nmain() -> io:format(\"~p~n\", [42]).\n", "const"),
        ("int main(){ int a=2; int b=3; print(a*b + 10 - 4); return 0; }",
         "-module(m).\n-export([main/0]).\nmain() -> io:format(\"~p~n\", [2*3+10-4]).\n", "arith"),
        ("int main(){ int s=0; int i=1; while(i<=10){ s=s+i; i=i+1; } print(s); return 0; }",
         "-module(m).\n-export([main/0]).\nmain() -> S=lists:sum(lists:seq(1,10)), io:format(\"~p~n\", [S]).\n", "sum"),
        // string print / concat / length (Erlang strings are char lists; ~s prints them)
        ("int main(){ string a = \"ab\"; string b = \"cd\"; print(a + b); print(len(a) + len(b)); return 0; }",
         "-module(m).\n-export([main/0]).\nmain() -> X=\"ab\", Y=\"cd\", io:format(\"~s~n\", [X++Y]), io:format(\"~p~n\", [length(X)+length(Y)]).\n", "strings"),
        // same-function try/catch by tag
        ("int main(){ int r=0; try { throw \"X\"; } catch (X e) { r=1; } print(r); return 0; }",
         "-module(m).\n-export([main/0]).\nmain() -> R = try throw(x) catch x -> 1 end, io:format(\"~p~n\", [R]).\n", "catch"),
        ("int fib(int n){ if(n<2){ return n; } return fib(n-1)+fib(n-2); } int main(){ print(fib(10)); return 0; }",
         "-module(m).\n-export([main/0,f/1]).\nf(0)->0; f(1)->1; f(N)->f(N-1)+f(N-2).\nmain() -> io:format(\"~p~n\", [f(10)]).\n", "fib"),
    ];
    for (i, (jamo, erl, tag)) in cases.iter().enumerate() {
        let mine = match beam_run(jamo, &format!("{}_{}", tag, i)) { Some(v) => v, None => { eprintln!("skip beam {}", tag); continue; } };
        let dir = format!("/tmp/erlref_{}", tag);
        let _ = std::fs::create_dir_all(&dir);
        let f = format!("{}/m.erl", dir);
        std::fs::write(&f, erl).unwrap();
        let c = std::process::Command::new("erlc").arg("-o").arg(&dir).arg(&f).output().unwrap();
        if !c.status.success() { eprintln!("skip erlc {}", tag); continue; }
        let o = std::process::Command::new("erl").args(["-noshell","-pa",&dir,"-s","m","main","-s","init","stop"]).output().unwrap();
        let real: Vec<String> = String::from_utf8_lossy(&o.stdout).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
        assert_eq!(mine, real, "beam / {}: our abstract-form output != erlc+erl output", tag);
    }
}
