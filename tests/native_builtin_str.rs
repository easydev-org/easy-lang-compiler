// Regression: the native AOT backend must implement the `B::Str` builtin (value -> string).
//
// Before the fix, `emit_builtin` had no arm for `B::Str`, so `.toString()` / `str(x)` fell through
// to the catch-all and produced an empty/invalid string on native AOT (the interpreter was correct).
// Kael's `(x).toString()` lowers to `B::Str`, so this pins the native arm via that path.
use easy_lang_compiler::{lang0001, ssa_native};

fn native_str(src: &str, tag: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let p = lang0001::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/str_{}_{}_{}.elf", tag, N.fetch_add(1, Ordering::Relaxed), std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&o.stdout).lines().collect::<Vec<_>>().join(",")
}

#[test]
fn native_int_to_string_kael() {
    assert_eq!(native_str("fun main() { println((42).toString()) }", "k"), "42");
    assert_eq!(native_str("fun main() { println((123).toString().length) }", "k2"), "3");
    assert_eq!(native_str("fun main() { println((0 - 5).toString()) }", "k3"), "-5");
}
