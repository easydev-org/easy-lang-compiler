// Kael (Kotlin lineage): `.size` / `.length` on the RESULT of a list-returning method.
//
// `xs.intersect(ys).size`, `xs.distinct().size`, `xs.filter { .. }.size`, `xs.sorted().size`, etc.
// previously failed on the interpreter with "field access on non-record": `.size`/`.length` are
// rewritten to the `.len()` method only when the receiver's type is known to be a list, and
// `infer_recv_ty` did not know these methods return a list, so `.size` was left as a struct-field
// read (which fails on a list value). Fixed by teaching `infer_recv_ty` that the list-preserving /
// list-producing method family returns a list.
//
// (Intriguingly the native backend compiled it anyway — its `.size` handling differed — so this was
// an interp/native behavioral split, now closed.)
use easy_lang_frontends::{lang0001, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn interp(src: &str) -> Vec<String> {
    let p = lang0001::lower_ssa(src).expect("kael lower");
    ssa::Interp::run_program(&p).expect("run")
}

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_size_{}_{}_{}.elf_", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn size_after_intersect() {
    let src = "fun main(){ val a = setOf(1,2,3)\nval b = setOf(3,4)\nprintln(a.intersect(b).size) }";
    assert_eq!(interp(src), vec!["1"]);
    assert_eq!(native(src, "int"), "1");
}

#[test]
fn size_after_union_and_subtract() {
    let u = "fun main(){ val a = setOf(1,2,3)\nval b = setOf(3,4)\nprintln(a.union(b).size) }";
    assert_eq!(interp(u), vec!["4"]);
    assert_eq!(native(u, "union"), "4");
    let s = "fun main(){ val a = listOf(1,2,3,4)\nval b = listOf(2,4)\nprintln(a.subtract(b).size) }";
    assert_eq!(interp(s), vec!["2"]);
    assert_eq!(native(s, "sub"), "2");
}

#[test]
fn size_after_distinct() {
    let src = "fun main(){ val a = listOf(1,2,2,3)\nprintln(a.distinct().size) }";
    assert_eq!(interp(src), vec!["3"]);
    assert_eq!(native(src, "distinct"), "3");
}

#[test]
fn size_after_filter_and_sorted() {
    let f = "fun main(){ val a = listOf(1,2,3,4)\nprintln(a.filter { it > 2 }.size) }";
    assert_eq!(interp(f), vec!["2"]);
    assert_eq!(native(f, "filter"), "2");
    let s = "fun main(){ val a = listOf(3,1,2)\nprintln(a.sorted().size) }";
    assert_eq!(interp(s), vec!["3"]);
    assert_eq!(native(s, "sorted"), "3");
}

#[test]
fn length_after_reversed() {
    let src = "fun main(){ val a = listOf(1,2,3)\nprintln(a.reversed().length) }";
    assert_eq!(interp(src), vec!["3"]);
    assert_eq!(native(src, "rev"), "3");
}

#[test]
fn size_after_take_drop() {
    let t = "fun main(){ val a = listOf(1,2,3,4,5)\nprintln(a.take(2).size) }";
    assert_eq!(interp(t), vec!["2"]);
    assert_eq!(native(t, "take"), "2");
    let d = "fun main(){ val a = listOf(1,2,3,4,5)\nprintln(a.drop(2).size) }";
    assert_eq!(interp(d), vec!["3"]);
    assert_eq!(native(d, "drop"), "3");
}
