// Ruven: string predicates `starts_with` / `ends_with` / `contains` (and camelCase aliases).
//
// These were unknown methods (only upper/lower/trim/len/find/replace were wired). Added as aliases of
// the shared StartsWith/EndsWith/Contains builtins on both backends.
use easy_lang_frontends::{lang0002, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0002::lower_ssa(src).expect("ruven lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/ruven_strpred_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("6").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn starts_with() {
    let src = "fn main() { let s: str = \"hello\"; print(s.starts_with(\"he\")); print(s.starts_with(\"x\")); }";
    assert_eq!(lang0002::run(src).unwrap(), vec!["true", "false"]);
    assert_eq!(native(src, "sw"), "1,0");
}

#[test]
fn ends_with() {
    let src = "fn main() { let s: str = \"hello\"; print(s.ends_with(\"lo\")); }";
    assert_eq!(lang0002::run(src).unwrap(), vec!["true"]);
    assert_eq!(native(src, "ew"), "1");
}

#[test]
fn contains_substring() {
    let src = "fn main() { let s: str = \"hello\"; print(s.contains(\"ell\")); print(s.contains(\"zzz\")); }";
    assert_eq!(lang0002::run(src).unwrap(), vec!["true", "false"]);
    assert_eq!(native(src, "ct"), "1,0");
}
