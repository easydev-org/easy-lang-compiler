// Sylth: Swift-style collection ergonomics — trailing closures and collection properties.
//
// Three defects found by probing:
//  * `xs.fold(0) { a, x in a + x }` failed to parse ("expected `)`, got `{`"): method calls only
//    accepted parenthesized args, not a trailing closure. Added trailing-closure parsing (a `{`
//    right after `)` whose contents are `params in body` becomes the last argument).
//  * `xs.count` / `str.count` failed ("no field `count`"): Swift exposes length as a property.
//    Added `.count`/`.length` -> length for list/str/map.
//  * `xs.first` / `xs.last` failed for lists: added element properties (first element / last).
use easy_lang_frontends::{lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/sylth_coll_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn trailing_closure_fold() {
    let src = "func main() { let xs: [Int] = [1,2,3]; print(xs.fold(0) { a, x in a + x }); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "6");
    assert_eq!(native(src, "fold"), "6");
}

#[test]
fn trailing_closure_map() {
    let src = "func main() { let xs: [Int] = [1,2,3]; let ys: [Int] = xs.map() { x in x * 2 }; for y in ys { print(y); } }";
    assert_eq!(lang0003::run(src).unwrap()[0..3].to_vec(), vec!["2", "4", "6"]);
    assert_eq!(native(src, "map"), "2,4,6");
}

#[test]
fn count_property() {
    let src = "func main() { let xs: [Int] = [3,1,2]; print(xs.count); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "3");
    assert_eq!(native(src, "count"), "3");
}

#[test]
fn string_count_property() {
    let src = "func main() { let s: Str = \"hello\"; print(s.count); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "5");
    assert_eq!(native(src, "scount"), "5");
}

#[test]
fn first_last_properties() {
    let src = "func main() { let xs: [Int] = [3,1,2]; print(xs.first); print(xs.last); }";
    assert_eq!(lang0003::run(src).unwrap()[0..2].to_vec(), vec!["3", "2"]);
    assert_eq!(native(src, "firstlast"), "3,2");
}

#[test]
fn in_place_sort() {
    // Swift `xs.sort()` mutates in place; Sylth lists are SSA values, so the statement rebinds the
    // variable to the sorted list. Previously "unknown method `sort`".
    let src = "func main() { var xs: [Int] = [3,1,2]; xs.sort(); for x in xs { print(x); } }";
    assert_eq!(lang0003::run(src).unwrap()[0..3].to_vec(), vec!["1", "2", "3"]);
    assert_eq!(native(src, "sort"), "1,2,3");
}

#[test]
fn in_place_reverse() {
    let src = "func main() { var xs: [Int] = [1,2,3]; xs.reverse(); for x in xs { print(x); } }";
    assert_eq!(lang0003::run(src).unwrap()[0..3].to_vec(), vec!["3", "2", "1"]);
    assert_eq!(native(src, "rev"), "3,2,1");
}

#[test]
fn sort_then_index_and_count() {
    let src = "func main() { var xs: [Int] = [3,1,2]; xs.sort(); print(xs[0]); print(xs.count); }";
    assert_eq!(lang0003::run(src).unwrap()[0..2].to_vec(), vec!["1", "3"]);
    assert_eq!(native(src, "sortc"), "1,3");
}

#[test]
fn sorted_by_custom_comparator() {
    // Swift `xs.sorted(by:)` — the closure is "areInIncreasingOrder". Ascending and descending.
    let asc = "func main() { let xs: [Int] = [3,1,2]; let ys: [Int] = xs.sorted(by: { a, b in a < b }); for y in ys { print(y); } }";
    assert_eq!(lang0003::run(asc).unwrap()[0..3].to_vec(), vec!["1", "2", "3"]);
    assert_eq!(native(asc, "asc"), "1,2,3");
    let desc = "func main() { let xs: [Int] = [3,1,2]; let ys: [Int] = xs.sorted(by: { a, b in a > b }); for y in ys { print(y); } }";
    assert_eq!(native(desc, "desc"), "3,2,1");
}

#[test]
fn sorted_by_five_elements() {
    let src = "func main() { let xs: [Int] = [5,3,9,1,7]; let ys: [Int] = xs.sorted(by: { a, b in a < b }); for y in ys { print(y); } }";
    assert_eq!(native(src, "five"), "1,3,5,7,9");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
