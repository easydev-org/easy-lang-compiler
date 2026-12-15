// Faleth (systems tier) maps: `{k: v}` literals with get/insert/keys/values, plus the aligned list
// combinators distinct/take/drop/zip/enumerate. Verified on the interpreter and native AOT.
use easy_lang_frontends::{lang0000_ssa, ssa, ssa_native};

fn interp(src: &str) -> Vec<String> {
    let p = lang0000_ssa::lower_ssa(src).expect("faleth lower");
    ssa::Interp::run_program(&p).expect("run")
}

fn native_out(src: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0000_ssa::lower_ssa(src).expect("faleth lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/faleth_out_{}_{}.elf_", n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn native_exit(src: &str) -> i32 {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0000_ssa::lower_ssa(src).expect("faleth lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/faleth_map_{}_{}.elf_", n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    out.status.code().unwrap_or(-1)
}

#[test]
fn map_literal_len_get_keys_values() {
    assert_eq!(native_exit("fn main() -> i64 { let m = {1: 10, 2: 20, 3: 30}; return m.len(); }"), 3);
    assert_eq!(native_exit("fn main() -> i64 { let m = {1: 10, 2: 20, 3: 30}; return m.get(2); }"), 20);
    // keys().len()*10 + values().sum() = 30 + 60 = 90
    assert_eq!(native_exit("fn main() -> i64 { let m = {1: 10, 2: 20, 3: 30}; return m.keys().len() * 10 + m.values().sum(); }"), 90);
}

#[test]
fn list_combinators() {
    // distinct dedups: [1,2,2,3,1] -> [1,2,3] (len 3, sum 6)
    assert_eq!(native_exit("fn main() -> i64 { let xs: [i64] = [1, 2, 2, 3, 1]; let d: [i64] = xs.distinct(); return d.len(); }"), 3);
    assert_eq!(native_exit("fn main() -> i64 { let xs: [i64] = [1, 2, 2, 3, 1]; let d: [i64] = xs.distinct(); return d.sum(); }"), 6);
    // take(2) of [10,20,30,40] = [10,20]; sum = 30
    assert_eq!(native_exit("fn main() -> i64 { let xs: [i64] = [10, 20, 30, 40]; let t: [i64] = xs.take(2); return t.sum(); }"), 30);
    // drop(2) = [30,40]; sum = 70
    assert_eq!(native_exit("fn main() -> i64 { let xs: [i64] = [10, 20, 30, 40]; let d: [i64] = xs.drop(2); return d.sum(); }"), 70);
    // zip length = min(3,2) = 2
    assert_eq!(native_exit("fn main() -> i64 { let a: [i64] = [1, 2, 3]; let b: [i64] = [10, 20]; let z = a.zip(b); return z.len(); }"), 2);
    // enumerate length = 2
    assert_eq!(native_exit("fn main() -> i64 { let xs: [i64] = [7, 8]; let e = xs.enumerate(); return e.len(); }"), 2);
}

#[test]
fn interpreter_map_agrees() {
    let v = interp("fn main() -> i64 { let m = {1: 10, 2: 20}; print(m.get(2)); print(m.len()); return 0; }");
    assert_eq!(v, vec!["20", "2"]);
}

#[test]
fn combinator_result_read_twice_in_one_expression() {
    // A combinator result read twice in one compound expression is correct on the interpreter AND
    // native AOT. (Earlier this looked broken only because the exit code truncates to 0..=255; we
    // observe the real value via print instead.)
    let src = "fn main() -> i64 { let xs: [i64] = [1, 2, 2, 3, 1]; let d: [i64] = xs.distinct(); print(d.len() * 100 + d.sum()); return 0; }";
    assert_eq!(native_out(src), "306");
    assert_eq!(interp("fn main() -> i64 { let xs: [i64] = [1, 2, 2, 3, 1]; let d: [i64] = xs.distinct(); print(d.len() * 100 + d.sum()); return 0; }"), vec!["306"]);

    // store-then-reuse also correct
    let src = "fn main() -> i64 { let xs: [i64] = [1, 2, 2, 3, 1]; let d: [i64] = xs.distinct(); let a = d.len(); let b = d.sum(); print(a * 100 + b); return 0; }";
    assert_eq!(native_out(src), "306");
}

#[test]
fn structural_combinators_flatten_chunked_flatmap() {
    // flatten: [[1,2],[3],[4,5]] -> [1,2,3,4,5]
    assert_eq!(native_out("fn main() -> i64 { let xs: [[i64]] = [[1, 2], [3], [4, 5]]; let f: [i64] = xs.flatten(); print(f.len()); print(f[0]); print(f[4]); return 0; }"), "5\n1\n5");
    // chunked(2): [1,2,3,4,5] -> [[1,2],[3,4],[5]] (len 3); inner read via an intermediate var
    assert_eq!(native_out("fn main() -> i64 { let xs: [i64] = [1, 2, 3, 4, 5]; let c: [[i64]] = xs.chunked(2); print(c.len()); print(c[0][0]); print(c[0][1]); print(c[2][0]); return 0; }"), "3\n1\n2\n5");
    // flatMap(|x| [x, x*10]): [1,2,3] -> [1,10,2,20,3,30]
    assert_eq!(native_out("fn main() -> i64 { let xs: [i64] = [1, 2, 3]; let r: [i64] = xs.flatMap(|x| [x, x * 10]); print(r.len()); print(r[1]); print(r[3]); return 0; }"), "6\n10\n20");
}

#[test]
fn windowed_and_zipwith() {
    // windowed(2) of [1,2,3,4] -> len 3; direct nested indexing w[0][1], w[2][1]
    assert_eq!(native_out("fn main() -> i64 { let xs: [i64] = [1, 2, 3, 4]; let w: [[i64]] = xs.windowed(2); print(w.len()); print(w[0][0]); print(w[0][1]); print(w[2][1]); return 0; }"), "3\n1\n2\n4");
    // zipWith([1,2,3],[10,20,30], x+y) -> [11,22,33]
    assert_eq!(native_out("fn main() -> i64 { let a: [i64] = [1, 2, 3]; let b: [i64] = [10, 20, 30]; let r: [i64] = a.zipWith(b, |x, y| x + y); print(r.len()); print(r[0]); print(r[2]); return 0; }"), "3\n11\n33");
}

#[test]
fn partition_evens_and_odds() {
    // partition(|x| x%2==0) of [1..6] -> [[2,4,6],[1,3,5]]
    assert_eq!(native_out("fn main() -> i64 { let xs: [i64] = [1, 2, 3, 4, 5, 6]; let p: [[i64]] = xs.partition(|x| x % 2 == 0); print(p.len()); print(p[0].len()); print(p[1].len()); print(p[0][0]); print(p[1][0]); return 0; }"), "2\n3\n3\n2\n1");
}

#[test]
fn associate_group_combinators() {
    assert_eq!(native_out("fn main() -> i64 { let xs: [i64] = [10, 20, 30]; let m = xs.associateBy(|x| x / 10); print(m.len()); print(m.get(2)); print(m.get(3)); return 0; }"), "3\n20\n30");
    assert_eq!(native_out("fn main() -> i64 { let xs: [i64] = [1, 2, 3]; let m = xs.associateWith(|x| x * 100); print(m.get(2)); return 0; }"), "200");
    assert_eq!(native_out("fn main() -> i64 { let xs: [i64] = [1, 2, 3, 4, 5, 6]; let g = xs.groupBy(|x| x % 2); print(g.len()); print(g.get(0).len()); print(g.get(1).len()); return 0; }"), "2\n3\n3");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
