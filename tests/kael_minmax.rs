// Kael: list `minOrNull` / `maxOrNull` (and `min` / `max` aliases).
//
// `[3,1,2].minOrNull()` was unknown. It lowers to the shared MinList/MaxList builtins (nullable
// result; an empty list gives the null/0 marker). `min`/`max` are accepted as aliases.
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_minmax_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn min_max_or_null() {
    let src = "fun main() { println([3,1,2].minOrNull()); println([3,1,2].maxOrNull()) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["1", "3"]);
    assert_eq!(native(src, "minmax"), "1,3");
}

#[test]
fn min_max_aliases() {
    assert_eq!(native("fun main() { println([5,2,8].min()); println([5,2,8].max()) }", "alias"), "2,8");
}
