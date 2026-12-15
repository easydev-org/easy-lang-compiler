// Sylth (lang0003) numeric<->string conversions `String(x)` / `Int(s)` — Swift's core coercions.
//
// Previously `String(42)` failed ("no field `count` on type Int" — it didn't stringify) and
// `Int(s)` was an unknown call. Now `String(x)` -> B::Str, `Int(s)` -> B::StrToInt, on interp+native.
use easy_lang_frontends::{lang0003, ssa, ssa_native};

fn interp(src: &str) -> String {
    let p = lang0003::lower_ssa(src).expect("lower");
    ssa::Interp::run_program(&p).expect("interp").join(",")
}
fn native(src: &str, tag: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/syconv_{}_{}_{}.elf", tag, N.fetch_add(1, Ordering::Relaxed), std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(o.status.success(), "native crashed: {:?}", o.status);
    String::from_utf8_lossy(&o.stdout).lines().collect::<Vec<_>>().join(",")
}

#[test]
fn string_of_int() {
    let src = "func main() { let n: Int = 42; print(String(n).count); }";
    assert_eq!(interp(src), "2");
    assert_eq!(native(src, "s"), "2");
}

#[test]
fn int_of_string() {
    let src = "func main() { let s: Str = \"9\"; let x: Int = Int(s); print(x + 1); }";
    assert_eq!(interp(src), "10");
    assert_eq!(native(src, "i"), "10");
}

#[test]
fn conversion_roundtrip() {
    let src = "func main() { let n: Int = 123; let s: Str = String(n); print(Int(s)); }";
    assert_eq!(interp(src), "123");
    assert_eq!(native(src, "r"), "123");
}
