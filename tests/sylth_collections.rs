// Sylth (Swift-like) collections: list literals `[a, b, c]`, indexing `xs[i]`, and methods
// len/get/first/last/sum/min/max/contains/indexOf/reversed, lowered to the shared SSA
// CollOp/Append builtins so the ARC interpreter and native AOT agree.
use easy_lang_frontends::{lang0003, ssa_native};

fn interp(src: &str) -> Vec<String> {
    lang0003::run(src).expect("run")
}

fn native(src: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/sylth_coll_{}_{}.elf_", n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn list_literal_len_and_index() {
    let src = "func main() { let xs: [Int] = [10, 20, 30]; print(xs.len()); print(xs[1]); }";
    assert_eq!(interp(src)[0..2].to_vec(), vec!["3", "20"]);
    assert_eq!(native(src), "3\n20");

    let src = "func main() { let xs: [Int] = [10, 20, 30]; print(xs.get(2)); print(xs.first()); print(xs.last()); }";
    assert_eq!(interp(src)[0..3].to_vec(), vec!["30", "10", "30"]);
    assert_eq!(native(src), "30\n10\n30");
}

#[test]
fn list_iteration_sum() {
    let src = "func main() { let xs: [Int] = [1, 2, 3, 4]; var i: Int = 0; var s: Int = 0; while i < xs.len() { s = s + xs[i]; i = i + 1; } print(s); }";
    assert_eq!(interp(src)[0], "10");
    assert_eq!(native(src), "10");
}

#[test]
fn numeric_aggregates_and_search() {
    let src = "func main() { let xs: [Int] = [5, 2, 9, 1]; print(xs.sum()); print(xs.min()); print(xs.max()); }";
    assert_eq!(interp(src)[0..3].to_vec(), vec!["17", "1", "9"]);
    assert_eq!(native(src), "17\n1\n9");

    let src = "func main() { let xs: [Int] = [5, 2, 9]; print(xs.contains(9)); print(xs.indexOf(2)); }";
    assert_eq!(interp(src)[0..2].to_vec(), vec!["true", "1"]);
    assert_eq!(native(src), "1\n1");
}

#[test]
fn reversed_list() {
    let src = "func main() { let xs: [Int] = [1, 2, 3]; let r: [Int] = xs.reversed(); print(r[0]); print(r[2]); }";
    assert_eq!(interp(src)[0..2].to_vec(), vec!["3", "1"]);
    assert_eq!(native(src), "3\n1");
}

#[test]
fn list_of_strings() {
    let src = "func main() { let ss: [Str] = [\"ab\", \"cde\"]; print(ss.len()); print(ss[1].len()); print(ss[1].upper()); }";
    assert_eq!(interp(src)[0..3].to_vec(), vec!["2", "3", "CDE"]);
    assert_eq!(native(src), "2\n3\nCDE");
}

#[test]
fn map_literal_len_get_index() {
    let src = "func main() { let m: {Str: Int} = {\"a\": 1, \"b\": 2}; print(m.len()); print(m.get(\"b\")); print(m[\"a\"]); }";
    assert_eq!(interp(src)[0..3].to_vec(), vec!["2", "2", "1"]);
    assert_eq!(native(src), "2\n2\n1");
}

#[test]
fn map_keys_values() {
    let src = "func main() { let m: {Str: Int} = {\"a\": 1, \"b\": 2}; print(m.keys().len()); print(m.values().len()); }";
    assert_eq!(interp(src)[0..2].to_vec(), vec!["2", "2"]);
    assert_eq!(native(src), "2\n2");
}

#[test]
fn combinators_distinct_take_drop_zip_enumerate() {
    let src = "func main() { let xs: [Int] = [1, 2, 2, 3, 1]; let d: [Int] = xs.distinct(); print(d.len()); print(d[0]); print(d[2]); }";
    assert_eq!(interp(src)[0..3].to_vec(), vec!["3", "1", "3"]);
    assert_eq!(native(src), "3\n1\n3");

    let src = "func main() { let xs: [Int] = [10, 20, 30, 40]; let t: [Int] = xs.take(2); print(t.len()); print(t[1]); }";
    assert_eq!(interp(src)[0..2].to_vec(), vec!["2", "20"]);
    assert_eq!(native(src), "2\n20");

    let src = "func main() { let xs: [Int] = [10, 20, 30, 40]; let d: [Int] = xs.drop(2); print(d.len()); print(d[0]); }";
    assert_eq!(interp(src)[0..2].to_vec(), vec!["2", "30"]);
    assert_eq!(native(src), "2\n30");

    let src = "func main() { let a: [Int] = [1, 2, 3]; let b: [Int] = [10, 20]; let z: [[Int]] = a.zip(b); print(z.len()); print(z[0][1]); }";
    assert_eq!(interp(src)[0..2].to_vec(), vec!["2", "10"]);
    assert_eq!(native(src), "2\n10");

    let src = "func main() { let xs: [Int] = [7, 8]; let e: [[Int]] = xs.enumerate(); print(e.len()); print(e[1][0]); }";
    assert_eq!(interp(src)[0..2].to_vec(), vec!["2", "1"]);
    assert_eq!(native(src), "2\n1");
}

#[test]
fn structural_combinators_flatten_chunked_flatmap() {
    let src = "func main() { let xs: [[Int]] = [[1, 2], [3], [4, 5]]; let f: [Int] = xs.flatten(); print(f.len()); print(f[0]); print(f[4]); }";
    assert_eq!(interp(src)[0..3].to_vec(), vec!["5", "1", "5"]);
    assert_eq!(native(src), "5\n1\n5");

    let src = "func main() { let xs: [Int] = [1, 2, 3, 4, 5]; let c: [[Int]] = xs.chunked(2); print(c.len()); print(c[0][0]); print(c[2][0]); }";
    assert_eq!(interp(src)[0..3].to_vec(), vec!["3", "1", "5"]);
    assert_eq!(native(src), "3\n1\n5");

    let src = "func main() { let xs: [Int] = [1, 2, 3]; let r: [Int] = xs.flatMap({ x in [x, x * 10] }); print(r.len()); print(r[1]); print(r[3]); }";
    assert_eq!(interp(src)[0..3].to_vec(), vec!["6", "10", "20"]);
    assert_eq!(native(src), "6\n10\n20");
}

#[test]
fn windowed_and_zipwith() {
    let src = "func main() { let xs: [Int] = [1, 2, 3, 4]; let w: [[Int]] = xs.windowed(2); print(w.len()); print(w[0][0]); print(w[2][1]); }";
    assert_eq!(interp(src)[0..3].to_vec(), vec!["3", "1", "4"]);
    assert_eq!(native(src), "3\n1\n4");

    let src = "func main() { let a: [Int] = [1, 2, 3]; let b: [Int] = [10, 20, 30]; let r: [Int] = a.zipWith(b, { x, y in x + y }); print(r.len()); print(r[0]); print(r[2]); }";
    assert_eq!(interp(src)[0..3].to_vec(), vec!["3", "11", "33"]);
    assert_eq!(native(src), "3\n11\n33");
}

#[test]
fn partition_evens_and_odds() {
    let src = "func main() { let xs: [Int] = [1, 2, 3, 4, 5, 6]; let p: [[Int]] = xs.partition({ x in x % 2 == 0 }); print(p.len()); print(p[0].len()); print(p[1].len()); print(p[0][0]); print(p[1][0]); }";
    assert_eq!(interp(src)[0..5].to_vec(), vec!["2", "3", "3", "2", "1"]);
    assert_eq!(native(src), "2\n3\n3\n2\n1");
}

#[test]
fn associate_group_combinators() {
    let src = "func main() { let xs: [Int] = [10, 20, 30]; let m: {Int: Int} = xs.associateBy({ x in x / 10 }); print(m.len()); print(m.get(2)); print(m.get(3)); }";
    assert_eq!(interp(src)[0..3].to_vec(), vec!["3", "20", "30"]);
    assert_eq!(native(src), "3\n20\n30");

    let src = "func main() { let xs: [Int] = [1, 2, 3]; let m: {Int: Int} = xs.associateWith({ x in x * 100 }); print(m.get(2)); }";
    assert_eq!(interp(src)[0], "200");
    assert_eq!(native(src), "200");

    let src = "func main() { let xs: [Int] = [1, 2, 3, 4, 5, 6]; let g: {Int: [Int]} = xs.groupBy({ x in x % 2 }); print(g.len()); print(g.get(0).len()); print(g.get(1).len()); }";
    assert_eq!(interp(src)[0..3].to_vec(), vec!["2", "3", "3"]);
    assert_eq!(native(src), "2\n3\n3");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
