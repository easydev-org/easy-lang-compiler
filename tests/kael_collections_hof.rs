// Kael: the `collections` module's higher-order list extensions (`minBy`, `maxBy`, `sumOf`,
// `countIf`, `takeWhile`, `dropWhile`, `scan`) with the implicit-`it` lambda, on both backends.
//
// These extensions call the passed function value, so they exercise the same user-HOF / indirect
// call path fixed in `tests/kael_higher_order.rs`: before the fix they failed to parse (implicit
// `it`), failed to check, or crashed the native backend ("Apply on non-static closure"). Now they
// parse, type-check, and run to the same results on interpreter and AOT.
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_coll_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn min_max_by() {
    let src = "import collections\nfun main() { println([3,1,2].minBy { it }); println([3,1,2].maxBy { it }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["1", "3"]);
    assert_eq!(native(src, "minmax"), "1,3");
}

#[test]
fn sum_of_and_count_if() {
    let src = "import collections\nfun main() { println([1,2,3].sumOf { it * 2 }); println([1,2,3].countIf { it > 1 }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["12", "2"]);
    assert_eq!(native(src, "sumcount"), "12,2");
}

#[test]
fn take_drop_while() {
    let src = "import collections\nfun main() { println([1,2,3,4].takeWhile { it < 3 }); println([1,2,3,4].dropWhile { it < 3 }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[1, 2]", "[3, 4]"]);
    assert_eq!(native(src, "takdrop"), "[1, 2],[3, 4]");
}

#[test]
fn scan_running_total() {
    let src = "import collections\nfun main() { println([1,2,3].scan(0) { a, b -> a + b }) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[1, 3, 6]"]);
    assert_eq!(native(src, "scan"), "[1, 3, 6]");
}

#[test]
fn sorted_descending() {
    let src = "import collections\nfun main() { println([3,1,2].sortedDescending()) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[3, 2, 1]"]);
    assert_eq!(native(src, "desc"), "[3, 2, 1]");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
