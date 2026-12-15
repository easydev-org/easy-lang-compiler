// Gorn (Go-like) collection combinators: distinct/take/drop/zip/enumerate, aligned with the other
// core languages, wired to the shared SSA builtins + inline loops so interpreter and native AOT
// agree. (Gorn's untyped IR does not yet track list-of-list element types, so zip/enumerate results
// are covered here via len(); reading a pair's inner element is a documented follow-up.)
use easy_lang_frontends::{lang0004, ssa, ssa_native};

fn interp(src: &str) -> Vec<String> {
    let p = lang0004::to_ssa(src).expect("gorn lower");
    ssa::Interp::run_program(&p).expect("run")
}

fn native(src: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0004::to_ssa(src).expect("gorn lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/gorn_comb_{}_{}.elf_", n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn distinct_dedups() {
    let src = "func main() { let xs = [1, 2, 2, 3, 1]; let d = xs.distinct(); print(d.len()); print(d[0]); print(d[2]) }";
    assert_eq!(interp(src), vec!["3", "1", "3"]);
    assert_eq!(native(src), "3\n1\n3");
}

#[test]
fn take_and_drop() {
    let src = "func main() { let xs = [10, 20, 30, 40]; let t = xs.take(2); print(t.len()); print(t[1]) }";
    assert_eq!(interp(src), vec!["2", "20"]);
    assert_eq!(native(src), "2\n20");

    let src = "func main() { let xs = [10, 20, 30, 40]; let d = xs.drop(2); print(d.len()); print(d[0]) }";
    assert_eq!(interp(src), vec!["2", "30"]);
    assert_eq!(native(src), "2\n30");
}

#[test]
fn zip_and_enumerate() {
    let src = "func main() { let a = [1, 2, 3]; let b = [10, 20]; let z = a.zip(b); print(z.len()); print(z[0][1]) }";
    assert_eq!(interp(src), vec!["2", "10"]);
    assert_eq!(native(src), "2\n10");

    let src = "func main() { let xs = [7, 8]; let e = xs.enumerate(); print(e.len()); print(e[1][0]) }";
    assert_eq!(interp(src), vec!["2", "1"]);
    assert_eq!(native(src), "2\n1");
}

#[test]
fn structural_combinators_flatten_chunked_flatmap() {
    let src = "func main() { let xs = [[1, 2], [3], [4, 5]]; let f = xs.flatten(); print(f.len()); print(f[0]); print(f[4]) }";
    assert_eq!(interp(src), vec!["5", "1", "5"]);
    assert_eq!(native(src), "5\n1\n5");

    let src = "func main() { let xs = [1, 2, 3, 4, 5]; let c = xs.chunked(2); print(c.len()); print(c[0][0]); print(c[2][0]) }";
    assert_eq!(interp(src), vec!["3", "1", "5"]);
    assert_eq!(native(src), "3\n1\n5");

    let src = "func main() { let xs = [1, 2, 3]; let r = xs.flatMap(|x| [x, x * 10]); print(r.len()); print(r[1]); print(r[3]) }";
    assert_eq!(interp(src), vec!["6", "10", "20"]);
    assert_eq!(native(src), "6\n10\n20");
}

#[test]
fn windowed_and_zipwith() {
    let src = "func main() { let xs = [1, 2, 3, 4]; let w = xs.windowed(2); print(w.len()); print(w[0][0]); print(w[2][1]) }";
    assert_eq!(interp(src), vec!["3", "1", "4"]);
    assert_eq!(native(src), "3\n1\n4");

    let src = "func main() { let a = [1, 2, 3]; let b = [10, 20, 30]; let r = a.zipWith(b, |x, y| x + y); print(r.len()); print(r[0]); print(r[2]) }";
    assert_eq!(interp(src), vec!["3", "11", "33"]);
    assert_eq!(native(src), "3\n11\n33");
}

#[test]
fn partition_evens_and_odds() {
    let src = "func main() { let xs = [1, 2, 3, 4, 5, 6]; let p = xs.partition(|x| x % 2 == 0); print(p.len()); print(p[0].len()); print(p[1].len()); print(p[0][0]); print(p[1][0]) }";
    assert_eq!(interp(src), vec!["2", "3", "3", "2", "1"]);
    assert_eq!(native(src), "2\n3\n3\n2\n1");
}

#[test]
fn associate_group_combinators() {
    // associateBy(|x| x/10) -> {1:10,2:20,3:30}
    let src = "func main() { let xs = [10, 20, 30]; let m = xs.associateBy(|x| x / 10); print(m.len()); print(m.get(2)); print(m.get(3)) }";
    assert_eq!(interp(src), vec!["3", "20", "30"]);
    assert_eq!(native(src), "3\n20\n30");

    // associateWith(|x| x*100) -> {1:100,2:200,3:300}
    let src = "func main() { let xs = [1, 2, 3]; let m = xs.associateWith(|x| x * 100); print(m.get(2)) }";
    assert_eq!(interp(src), vec!["200"]);
    assert_eq!(native(src), "200");

    // groupBy(|x| x%2) -> {0:[2,4,6],1:[1,3,5]}; dict-of-lists chaining works uniformly
    let src = "func main() { let xs = [1, 2, 3, 4, 5, 6]; let g = xs.groupBy(|x| x % 2); print(g.len()); print(g.get(0).len()); print(g.get(1).len()); print(g.get(0)[0]) }";
    assert_eq!(interp(src), vec!["2", "3", "3", "2"]);
    assert_eq!(native(src), "2\n3\n3\n2");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
