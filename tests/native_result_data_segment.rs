// Regression: a program that builds a Result value (`Ok`/`Err`) must get a native data segment.
//
// Result values are 2-word OBJECT-HEAP blocks (`emit_obj_alloc` at data_va+8MiB). A program whose
// ONLY heap use is `Ok`/`Err` (no string literal, no list, no closure) previously had
// `need_data = false`, so the ELF had no data segment and the object-heap write SEGFAULTED.
// Found by the cross-language interp-vs-native probe. Fixed by counting OkNew/ErrNew as needing
// the data segment.
use easy_lang_frontends::{lang0004, ssa_native};

fn native(src: &str, tag: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let p = lang0004::to_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/res_{}_{}_{}.elf", tag, N.fetch_add(1, Ordering::Relaxed), std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(o.status.success(), "native program crashed (no data segment?): {:?}", o.status);
    String::from_utf8_lossy(&o.stdout).lines().collect::<Vec<_>>().join(",")
}

#[test]
fn native_result_ok() {
    // bool prints as 1/0 on native (untyped i64 machine); 42 is the payload via unwrapOr.
    assert_eq!(native("func main() { let r = Ok(42)\nprint(r.isOk())\nprint(r.unwrapOr(0)) }", "ok"), "1,42");
}

#[test]
fn native_result_err() {
    assert_eq!(native("func main() { let r = Err(1)\nprint(r.isErr())\nprint(r.unwrapOr(7)) }", "err"), "1,7");
}

#[test]
fn native_result_unwrap_payload() {
    assert_eq!(native("func main() { let r = Ok(5)\nprint(r.unwrap()) }", "un"), "5");
}
