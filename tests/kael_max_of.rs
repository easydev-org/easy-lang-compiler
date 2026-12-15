// Kael: `maxOf { sel }` / `minOf { sel }` — the max/min of a selector lambda across a list.
//
// Both were unknown ("only defined on str or list"). Implemented as frontend SSA scans: seed the
// accumulator with sel(first), then keep sel(e) when it is greater (maxOf) / smaller (minOf).
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_maxof_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn max_of_selector() {
    let src = "fun main() { println([1,2,3].maxOf { it * 2 }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["6"]);
    assert_eq!(native(src, "max"), "6");
}

#[test]
fn min_of_selector() {
    let src = "fun main() { println([5,2,8].minOf { it }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["2"]);
    assert_eq!(native(src, "min"), "2");
}

#[test]
fn max_of_negative_key() {
    // sel = -it : the max is at it=1 -> -1
    let src = "fun main() { println([1,2,3].maxOf { 0 - it }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["-1"]);
    assert_eq!(native(src, "neg"), "-1");
}
