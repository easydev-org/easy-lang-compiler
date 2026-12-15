// Sylth: strings RETURNED from a function must print correctly on the native AOT backend.
//
// The native backend decides print mode (string vs integer) by static register provenance. A string
// LITERAL is known, but a value RETURNED from a function was typed `I64` at the call site, so
// `print(id("hi"))` printed the packed pointer<<32|len as a decimal integer (garbage, e.g.
// 90071992547409922). The frontend now types call results (and parameters) by their DECLARED kind,
// and the backend seeds string-ness from that static type table, so a returned string is recognised.
// Generic returns additionally infer the concrete kind from the argument bound to the type parameter.
use easy_lang_frontends::{lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn interp(src: &str) -> Vec<String> { lang0003::run(src).expect("run") }

fn native(src: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/sylth_strret_{}_{}.elf_", n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn returned_string_prints_on_native() {
    let src = "func id(x: Str) -> Str { return x; }\nfunc main() { print(id(\"hi\")); }";
    assert_eq!(interp(src)[0], "hi");
    assert_eq!(native(src), "hi", "native must print the returned string, not its packed bits");
}

#[test]
fn two_returned_strings_print_in_order() {
    let src = "func id(x: Str) -> Str { return x; }\nfunc main() { print(id(\"x\")); print(id(\"y\")); }";
    assert_eq!(native(src), "x,y");
}

#[test]
fn returned_string_concatenation() {
    let src = "func id(x: Str) -> Str { return x; }\nfunc main() { print(id(\"a\") + \"b\"); }";
    assert_eq!(interp(src)[0], "ab");
    assert_eq!(native(src), "ab");
}

#[test]
fn returned_string_through_nested_calls() {
    let src = "func id(x: Str) -> Str { return x; }\nfunc wrap(x: Str) -> Str { return id(x); }\nfunc main() { print(wrap(\"deep\")); }";
    assert_eq!(native(src), "deep");
}

#[test]
fn generic_string_return_prints_on_native() {
    // The erased generic return adopts the concrete argument kind (Str).
    let src = "func id<T>(x: T) -> T { return x; }\nfunc main() { print(id(\"gg\")); }";
    assert_eq!(native(src), "gg");
}

#[test]
fn generic_int_return_still_prints_as_integer() {
    let src = "func id<T>(x: T) -> T { return x; }\nfunc main() { print(id(5)); }";
    assert_eq!(native(src), "5");
}

#[test]
fn direct_string_literal_still_works() {
    // Baseline: a literal print was already fine; keep it pinned.
    let src = "func main() { print(\"hi\"); }";
    assert_eq!(native(src), "hi");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
