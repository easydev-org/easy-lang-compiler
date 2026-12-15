// Regression: the native AOT backend must print i64::MIN correctly.
//
// Before the fix, the integer printer took `ineg(v)` to get the absolute value; for i64::MIN
// that negation overflows and wraps back to itself (still negative), so the signed div/rem digit
// extraction produced negative digits -> control bytes -> garbled output. The fix extracts digits
// with UNSIGNED div/rem (the abs bit-pattern of MIN is 2^63 unsigned). This test pins it.
//
// It also checks the i64::MIN -> string conversion path (`emit_int_to_str`) which shared the bug.
use easy_lang_frontends::{lang0001, ssa, ssa_native};

fn native(src: &str, tag: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let p = lang0001::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/i64min_{}_{}_{}.elf", tag, N.fetch_add(1, Ordering::Relaxed), std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&o.stdout).lines().collect::<Vec<_>>().join(",")
}

fn interp(src: &str) -> String {
    let p = lang0001::lower_ssa(src).expect("lower");
    ssa::Interp::run_program(&p).expect("interp").join(",")
}

#[test]
fn native_prints_i64_min() {
    // 0 - MAX - 1 == i64::MIN
    let src = "fun main() { println(0 - 9223372036854775807 - 1) }";
    assert_eq!(interp(src), "-9223372036854775808");
    assert_eq!(native(src, "print"), "-9223372036854775808");
}

#[test]
fn native_int_to_string_i64_min() {
    // The int->str conversion path must also render MIN correctly, not garbage.
    let src = "fun main() { val s = (0 - 9223372036854775807 - 1).toString(); println(s.length) }";
    // "-9223372036854775808" has 20 characters.
    assert_eq!(native(src, "tostr"), "20");
}

#[test]
fn native_prints_ordinary_integers() {
    for (src, want) in [
        ("fun main() { println(0) }", "0"),
        ("fun main() { println(-100) }", "-100"),
        ("fun main() { println(9223372036854775807) }", "9223372036854775807"),
    ] {
        assert_eq!(native(src, "ord"), want, "src={src}");
    }
}
