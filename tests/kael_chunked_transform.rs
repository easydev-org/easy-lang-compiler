// Kael: `chunked(n) { transform }` — chunk then map each chunk through a lambda.
//
// Two defects:
//  * the lambda-body heuristic in the parser misread an expression starting with an index
//    (`it[0] + it[1]`) as an index-assignment statement ("expected `=`"). It now scans past the
//    balanced `[...]` and only treats `name[...] =` (a `=` after the `]`) as a statement.
//  * `chunked(n)` had no transform overload, and the lambda parameter was bound to the ELEMENT type
//    instead of the CHUNK (list) type. Added the overload (map each chunk through the lambda) and
//    bind the lambda parameter to `List<elem>`.
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_chunkedtx_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn chunked_transform_pair_sum() {
    let src = "fun main() { println([1,2,3,4].chunked(2) { it[0] + it[1] }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[3, 7]"]);
    assert_eq!(native(src, "sum"), "[3, 7]");
}

#[test]
fn chunked_transform_first_each() {
    let src = "fun main() { println([1,2,3,4,5].chunked(2) { it[0] }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[1, 3, 5]"]);
    assert_eq!(native(src, "first"), "[1, 3, 5]");
}

#[test]
fn chunked_plain_still_works() {
    let src = "fun main() { println([1,2,3,4,5].chunked(2)) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[[1, 2], [3, 4], [5]]"]);
    assert_eq!(native(src, "plain"), "[[1, 2], [3, 4], [5]]");
}

#[test]
fn index_assign_in_lambda_still_works() {
    // A real index-assignment statement inside a lambda body must still parse as a statement.
    let src = "fun main() { var xs = [0,0]\nxs.forEach { xs[0] = 5 }\nprintln(xs[0]) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["5"]);
    assert_eq!(native(src, "assign"), "5");
}

#[test]
fn chunked_transform_chunk_size() {
    // The lambda parameter is a CHUNK list, so `it.size` resolves on both backends.
    let src = "fun main() { println([1,2,3].chunked(2) { it.size }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[2, 1]"]);
    assert_eq!(native(src, "csize"), "[2, 1]");
}
