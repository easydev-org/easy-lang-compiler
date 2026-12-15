// `distinct` / `distinctBy` are now on the SHARED functional engine
// (`ssa::FnBuilder::emit_distinct` / `emit_distinct_by_with`) instead of three per-frontend loops.
// These tests pin identical semantics across Kael / Ruven / Sylth on interpreter + native.
use easy_lang_frontends::{lang0001, lang0002, lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(p: &easy_lang_frontends::ssa::Program, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let elf = ssa_native::compile_program_elf_for(p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/shared_distinct_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("6").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.contains("live=") && l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn kael_distinct_and_distinct_by() {
    let d = "fun main() { println([1,1,2,3,3].distinct()) }";
    assert_eq!(lang0001::run(d).unwrap(), vec!["[1, 2, 3]"]);
    assert_eq!(native(&lang0001::lower_ssa(d).unwrap(), "kd"), "[1, 2, 3]");
    let db = "fun main() { println([1,2,3,4].distinctBy { it % 2 }.size) }";
    assert_eq!(lang0001::run(db).unwrap(), vec!["2"]);
    assert_eq!(native(&lang0001::lower_ssa(db).unwrap(), "kdb"), "2");
}

#[test]
fn ruven_distinct() {
    let src = "fn main() { let xs: [i64] = [1,1,2,3,3]; let ys: [i64] = xs.distinct(); print(len(ys)); print(ys[2]); }";
    assert_eq!(lang0002::run(src).unwrap(), vec!["3", "3"]);
    assert_eq!(native(&lang0002::lower_ssa(src).unwrap(), "rd"), "3,3");
}

#[test]
fn sylth_distinct() {
    let src = "func main() { let xs: [Int] = [1,1,2,3,3]; let ys: [Int] = xs.distinct(); print(ys.count); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "3");
    assert_eq!(native(&lang0003::lower_ssa(src).unwrap(), "sd"), "3");
}
