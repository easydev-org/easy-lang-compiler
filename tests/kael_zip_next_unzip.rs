// Kael: `zipWithNext { lambda }` (transform form) and `unzip`.
//
// * `zipWithNext { a, b -> .. }` (with a lambda) was rejected ("zipWithNext() takes no args"): only
//   the no-arg pair form existed. Added the transform form (results of f(self[i], self[i+1])).
// * `unzip()` on a list of pairs / 2-element lists was unknown. Added: [[a,b], ...] ->
//   [[a...], [b...]].
//
// A loop-built list of records is deep-copied per element on native, so `p[0]`/`p[1]` refer to
// distinct pairs (previously all elements aliased the last-built stack record).
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_zip_next_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn zip_with_next_lambda() {
    let src = "fun main() { println([1,2,3].zipWithNext { a, b -> a + b }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[3, 5]"]);
    assert_eq!(native(src, "lam"), "[3, 5]");
}

#[test]
fn zip_with_next_no_arg_pairs() {
    // The no-arg form yields (n-1) pairs; each pair is an INDEPENDENT record (a loop-built list of
    // records is deep-copied per element on native — previously every element aliased the last pair).
    let src = "fun main() { val p = [1,2,3].zipWithNext()\nprintln(p.size)\nprintln(p[0].first)\nprintln(p[0].second)\nprintln(p[1].first)\nprintln(p[1].second) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["2", "1", "2", "2", "3"]);
    assert_eq!(native(src, "pairs"), "2,1,2,2,3");
}

#[test]
fn unzip_pairs() {
    let src = "fun main() { val ps = listOf(1,10,2,20).chunked(2)\nprintln(ps.unzip()) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[[1, 2], [10, 20]]"]);
    assert_eq!(native(src, "unzip"), "[[1, 2], [10, 20]]");
}
