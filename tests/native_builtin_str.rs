// Regression: the native AOT backend must implement the `B::Str` builtin (value -> string) AND
// emit a data segment for programs that only need a string at runtime.
//
// Two real native-AOT defects, both found by an interp-vs-native probe across the five core
// languages:
//
// 1. `emit_builtin` had no arm for `B::Str`, so `.toString()` / `str(x)` fell through to the
//    catch-all and produced an empty string (the interpreter was correct).
// 2. Even after adding the arm, a program whose ONLY string operation is a runtime int->string
//    conversion has no `Inst::Str` literal, so the ELF `need_data` check falsely concluded "no
//    data segment needed" and omitted it — then `emit_int_to_str` wrote to an unmapped string heap
//    and the binary SEGFAULTED. Fixed by counting `B::Str` as needing the data segment.
use easy_lang_frontends::{lang0001, lang0002, ssa_native};

fn native(id: &str, src: &str, tag: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let p = match id {
        "lang0001" => lang0001::lower_ssa(src),
        "lang0002" => lang0002::lower_ssa(src),
        _ => unreachable!(),
    }
    .expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/str_{}_{}_{}.elf", tag, N.fetch_add(1, Ordering::Relaxed), std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(o.status.success(), "native program crashed: {:?}", o.status);
    String::from_utf8_lossy(&o.stdout).lines().collect::<Vec<_>>().join(",")
}

#[test]
fn native_int_to_string_kael() {
    assert_eq!(native("lang0001", "fun main() { println((42).toString()) }", "k"), "42");
    assert_eq!(native("lang0001", "fun main() { println((123).toString().length) }", "k2"), "3");
    assert_eq!(native("lang0001", "fun main() { println((0 - 5).toString()) }", "k3"), "-5");
}

#[test]
fn native_int_to_string_ruven_needs_data_segment() {
    // No string literal anywhere — only a runtime int->string conversion. This used to segfault
    // because the ELF had no data segment for `emit_int_to_str` to write its output into.
    assert_eq!(native("lang0002", "fn main() { print(42.to_string()); }", "r"), "42");
    assert_eq!(native("lang0002", "fn main() { print(42.to_string().len()); }", "r2"), "2");
    assert_eq!(native("lang0002", "fn main() { let n: i64 = 1234.to_string().len(); print(n); }", "r3"), "4");
}
