// Kael: trailing lambdas with an IMPLICIT `it` parameter, and user-defined higher-order functions
// (a function-typed parameter called inside the callee) on the native AOT backend.
//
// Two defects:
//  * `xs.map { it * 2 }` (no `->`) failed to parse ("lambda param, got `*`"): only the explicit
//    `{ x -> .. }` form existed. Added implicit single-parameter lambdas — a `{ .. }` with no
//    top-level `->` becomes `Lambda(["it"], body)`.
//  * Native codegen placed function absolute addresses with a 120-byte header base, but the ELF
//    written when a data segment is present uses TWO program headers (code at 176). Every baked
//    function pointer (fn_addr sentinels, closure values, indirect calls) was therefore 56 bytes
//    off — any call through a function value (a user HOF calling its `f` parameter) segfaulted
//    ("Apply on non-static closure" before the dynamic-call path, then SIGSEGV). Fixed by using the
//    176-byte base for Linux and always emitting the data-segment layout; the dynamic call path now
//    uses an indirect call through the code pointer.
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_hof_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn implicit_it_lambda_map_filter() {
    let src = "fun main() { println([1,2,3].map { it * 2 }); println([1,2,3,4].filter { it % 2 == 0 }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[2, 4, 6]", "[2, 4]"]);
    assert_eq!(native(src, "it"), "[2, 4, 6],[2, 4]");
}

#[test]
fn implicit_it_any_all() {
    let src = "fun main() { println([1,2,3].any { it > 2 }); println([1,2,3].all { it > 0 }) }";
    assert_eq!(native(src, "anyall"), "1,1");
}

#[test]
fn explicit_lambda_still_works() {
    let src = "fun main() { println([1,2,3].fold(0) { a, b -> a + b }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["6"]);
    assert_eq!(native(src, "fold"), "6");
}

#[test]
fn user_hof_native() {
    let src = "fun ap(f: (i64) -> i64, x: i64) -> i64 { return f(x) }\nfun main() { println(ap({ n -> n * 3 }, 5)) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["15"]);
    assert_eq!(native(src, "hof"), "15");
}

#[test]
fn user_hof_implicit_it_native() {
    let src = "fun ap(f: (i64) -> i64, x: i64) -> i64 { return f(x) }\nfun main() { println(ap({ it * 7 }, 3)) }";
    assert_eq!(native(src, "hofit"), "21");
}

#[test]
fn chained_implicit_lambdas() {
    let src = "fun main() { println([1,2,3].map { it * it }.filter { it > 2 }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[4, 9]"]);
    assert_eq!(native(src, "chain"), "[4, 9]");
}

#[test]
fn if_block_is_not_a_lambda() {
    // A block after a method call (not a lambda) must still parse as a block.
    let src = "fun main() { val xs = [1,2,3]\nif xs.contains(2) { println(99) } }";
    assert_eq!(native(src, "block"), "99");
}

#[test]
fn capturing_closure_crosses_a_function_boundary() {
    // A capturing closure passed to a user HOF: the callee must prepend the captured env. The
    // closure VALUE is a heap block [code_ptr][ncaps][caps...] so a dynamic call site knows how many
    // captures to prepend — previously this returned 10 (the arg alone) because the code pointer
    // carried no capture count. Now 5 + 100 = 105.
    let src = "fun ap(f: (i64) -> i64, x: i64) -> i64 { return f(x) }\nfun main() { val k = 100\nprintln(ap({ n -> n + k }, 5)) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["105"]);
    assert_eq!(native(src, "cap1"), "105");
}

#[test]
fn capturing_closure_with_two_captures_crosses_boundary() {
    // Two captured variables -> ncaps = 2 -> 5 + 10 + 20 = 35.
    let src = "fun ap(f: (i64) -> i64, x: i64) -> i64 { return f(x) }\nfun main() { val a = 10\nval b = 20\nprintln(ap({ n -> n + a + b }, 5)) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["35"]);
    assert_eq!(native(src, "cap2"), "35");
}

#[test]
fn five_captures_cross_boundary() {
    // >4 captures used to fall back to the 4-capture case (wrong args). Now unrolled up to 16.
    let src = "fun ap(f: (i64) -> i64, x: i64) -> i64 { return f(x) }\nfun main() { val a=1\nval b=2\nval c=3\nval d=4\nval e=5\nprintln(ap({ n -> n + a + b + c + d + e }, 10)) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["25"]);
    assert_eq!(native(src, "cap5"), "25");
}

#[test]
fn ten_captures_cross_boundary() {
    let src = "fun ap(f: (i64) -> i64, x: i64) -> i64 { return f(x) }\nfun main() { val a=1\nval b=2\nval c=3\nval d=4\nval e=5\nval g=6\nval h=7\nval i=8\nval j=9\nval l=10\nprintln(ap({ n -> n + a+b+c+d+e+g+h+i+j+l }, 0)) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["55"]);
    assert_eq!(native(src, "cap10"), "55");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
