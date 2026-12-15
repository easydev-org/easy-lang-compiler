// Kael: string methods that were missing on the native AOT backend (and camelCase aliases).
//
// Several problems:
//  * `substring(a, b)` lowered to CollOp::Slice, which the native backend did not implement (empty
//    output); now native slices a packed string (clamped start/end) and the slice of a str is typed str.
//  * `startsWith` / `endsWith` were unknown methods; now accepted (camelCase aliases) and lowered to the
//    StartsWith/EndsWith builtins, which the native backend now implements (via find == 0 / == len-n).
//  * `toLong` (alias of `to_int`) parsed but the native `StrToInt` builtin was unimplemented (returned
//    0/1); now native parses a packed string as i64 (optional sign, stops at first non-digit, 0 if none).
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_strm_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn substring_native() {
    let src = "fun main() { println(\"hello\".substring(1, 3)); println(\"hello\".substring(0, 5)) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["el", "hello"]);
    assert_eq!(native(src, "sub"), "el,hello");
}

#[test]
fn starts_ends_with_native() {
    let src = "fun main() { println(\"hello\".startsWith(\"he\")); println(\"hello\".startsWith(\"xx\")); println(\"hello\".endsWith(\"lo\")); println(\"hello\".endsWith(\"xx\")) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["true", "false", "true", "false"]);
    assert_eq!(native(src, "sw"), "1,0,1,0");
}

#[test]
fn to_long_alias_native() {
    let src = "fun main() { println(\"42\".toLong() + 1); println(\"0\".to_int() - 5) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["43", "-5"]);
    assert_eq!(native(src, "tolong"), "43,-5");
}

#[test]
fn to_int_strict_parse_matches_interpreter() {
    // Strict parse (like the interpreter's `.parse()`): a trailing non-digit -> 0.
    let src = "fun main() { println(\"123\".to_int()); println(\"99x\".to_int()) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["123", "0"]);
    assert_eq!(native(src, "parse"), "123,0");
}

#[test]
fn split_size_and_element() {
    let src = "fun main() { val xs = \"a,b,c\".split(\",\")\nprintln(xs.size)\nprintln(xs[1]) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["3", "b"]);
    assert_eq!(native(src, "split"), "3,b");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
