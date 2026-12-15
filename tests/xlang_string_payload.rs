// Cross-language string payload across an `export fn` boundary (Faleth ↔ Faleth module).
//
// Two defects found by probing string VALUES crossing the boundary:
//  * A string LITERAL was typed `i64` (lang0000_str::expand rewrote every literal to a
//    `__fl_lit__N() -> i64` helper), so passing `"abcd"` to a `str` parameter was rejected
//    ("expected `str`, got `i64`"). The helper now declares `-> str`, and the checker permits
//    str<->int (a Faleth string is one 8-byte word).
//  * The string runtime (`str_len`, `str_get`, ...) was only injected when the program had its OWN
//    string literal, so `str_len(lib.greet())` — measuring a string RETURNED from a module, with no
//    literal in the caller — failed with "undefined function `str_len`". The runtime is now injected
//    whenever the program references any `str_`/`fl_str_` helper.
use easy_lang_frontends::compile_source_with_modules;
use easy_elf::Target;

fn run(src: &str, mods: &[(&str, &str)]) -> i32 {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let sources: Vec<(String, String)> = mods.iter().map(|(a, b)| ((*a).to_string(), (*b).to_string())).collect();
    let elf = compile_source_with_modules(src, &sources, Target::Linux).expect("compile");
    let path = format!("/tmp/xlang_strpay_{}_{}.elf_", n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let st = std::process::Command::new("timeout").arg("5").arg(&path).status().unwrap();
    let _ = std::fs::remove_file(&path);
    st.code().unwrap_or(-1)
}

const LIB_STR: &str = "export fn greet() -> str { return \"hello\"; }\n\
export fn strlen2(s: str) -> i64 { return str_len(s); }\n";

#[test]
fn string_literal_passes_to_str_param() {
    // A string literal as a `str` argument across the boundary (previously a type error).
    assert_eq!(run("fn main() -> i64 { return lib.strlen2(\"abcd\"); }", &[("lib", LIB_STR)]), 4);
}

#[test]
fn measure_returned_string() {
    // A string RETURNED from a module, measured by the caller (no literal in the caller).
    assert_eq!(run("fn main() -> i64 { let s: str = lib.greet(); return str_len(s); }", &[("lib", LIB_STR)]), 5);
    assert_eq!(run("fn main() -> i64 { return str_len(lib.greet()); }", &[("lib", LIB_STR)]), 5);
}

#[test]
fn nested_string_roundtrip() {
    // Module returns a string; caller passes it straight back to another module fn that measures it.
    assert_eq!(run("fn main() -> i64 { return lib.strlen2(lib.greet()); }", &[("lib", LIB_STR)]), 5);
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
