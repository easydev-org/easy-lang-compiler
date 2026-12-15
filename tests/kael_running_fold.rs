// Kael: `runningFold(init, f)` (a.k.a. `scan(init, f)`) — the running accumulator prefix.
//
// `[1,2,3].runningFold(0) { a, b -> a + b }` was unknown. It returns [init, f(init,x0),
// f(..,x1), ...] (len+1 elements): -> [0, 1, 3, 6]. `scan` is accepted as an alias. An empty list
// yields just [init].
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_runningfold_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn running_fold_sum() {
    let src = "fun main() { println([1,2,3].runningFold(0) { a, b -> a + b }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[0, 1, 3, 6]"]);
    assert_eq!(native(src, "sum"), "[0, 1, 3, 6]");
}

#[test]
fn running_fold_product() {
    let src = "fun main() { println([2,3,4].runningFold(1) { a, b -> a * b }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[1, 2, 6, 24]"]);
    assert_eq!(native(src, "prod"), "[1, 2, 6, 24]");
}

#[test]
fn running_fold_empty_and_scan_alias() {
    assert_eq!(native("fun main() { println(listOf<Int>().runningFold(5) { a, b -> a + b }) }", "empty"), "[5]");
    let scan = "fun main() { println([1,2,3].scan(0) { a, b -> a + b }) }";
    assert_eq!(lang0001::run(scan).unwrap(), vec!["[0, 1, 3, 6]"]);
    assert_eq!(native(scan, "scan"), "[0, 1, 3, 6]");
}
