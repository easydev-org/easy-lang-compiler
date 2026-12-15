// Sylth: Swift-spelled string methods — `uppercased` / `lowercased` / `hasPrefix` / `hasSuffix` /
// `replacing(_:with:)` / `trimmed`.
//
// These were unknown (only the family aliases `upper`/`lower`/`trim`/`replace`/`startsWith`/... were
// wired). Added the Swift spellings as aliases of the existing builtins on both backends.
use easy_lang_frontends::{lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("sylth lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/sylth_str_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.contains("live=") && l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn uppercased_lowercased() {
    assert_eq!(native("func main() { print(\"abc\".uppercased()); }", "up"), "ABC");
    assert_eq!(native("func main() { print(\"ABC\".lowercased()); }", "lo"), "abc");
}

#[test]
fn has_prefix_suffix() {
    let p = "func main() { print(\"hello\".hasPrefix(\"he\")); print(\"hello\".hasPrefix(\"x\")); }";
    assert_eq!(lang0003::run(p).unwrap()[0..2].to_vec(), vec!["true", "false"]);
    assert_eq!(native(p, "pre"), "1,0");
    assert_eq!(native("func main() { print(\"hello\".hasSuffix(\"lo\")); }", "suf"), "1");
}

#[test]
fn replacing_and_trimmed() {
    assert_eq!(native("func main() { print(\"a-b\".replacing(\"-\", \"+\")); }", "rep"), "a+b");
    assert_eq!(native("func main() { print(\"  x  \".trimmed()); }", "trim"), "x");
}
