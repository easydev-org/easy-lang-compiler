// Kael / native: printing a LIST OF RECORDS (e.g. the result of `zip`, or `listOf(a to b, ..)`).
//
// On native `println([1,2].zip(listOf(4,5)))` printed `[29360144, 29360160]` — the record base
// pointers rendered as integers — while the interpreter printed `[{first: 1, second: 4}, ..]`. Fix:
// a list whose elements are records (a NewList of records, or an empty NewList that only has record
// values appended) is now recognised and printed element-by-element as `{f: v, ..}` (each element is
// an independent heap copy, deep-copied at Append time, so no aliasing).
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_reclist_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn zip_result_prints_as_records() {
    let src = "fun main() { println([1,2].zip(listOf(4,5))) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[{first: 1, second: 4}, {first: 2, second: 5}]"]);
    assert_eq!(native(src, "zip"), "[{first: 1, second: 4}, {first: 2, second: 5}]");
}

#[test]
fn zip_three_pairs() {
    let src = "fun main() { println([1,2,3].zip(listOf(4,5,6))) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[{first: 1, second: 4}, {first: 2, second: 5}, {first: 3, second: 6}]"]);
    assert_eq!(native(src, "zip3"), "[{first: 1, second: 4}, {first: 2, second: 5}, {first: 3, second: 6}]");
}

#[test]
fn literal_pair_list_prints() {
    let src = "fun main() { val ps = listOf(1 to 10, 2 to 20)\nprintln(ps) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[{first: 1, second: 10}, {first: 2, second: 20}]"]);
    assert_eq!(native(src, "pairs"), "[{first: 1, second: 10}, {first: 2, second: 20}]");
}
