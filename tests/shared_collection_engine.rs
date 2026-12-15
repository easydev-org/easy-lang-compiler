// The SHARED functional-collection engine: `map` / `filter` / `fold` are built once in
// `ssa::FnBuilder::emit_map_with/emit_filter_with/emit_fold_with` from existing low-level IR
// primitives, and each frontend (Kael/Ruven/Sylth) just supplies its lambda body. These tests pin
// that the three languages produce the SAME results through that single engine on both backends.
use easy_lang_frontends::{lang0001, lang0002, lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(p: &easy_lang_frontends::ssa::Program, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let elf = ssa_native::compile_program_elf_for(p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/shared_engine_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("6").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.contains("live=") && l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn kael_shared_engine() {
    let map = "fun main() { println([1,2,3].map { it * 2 }) }";
    assert_eq!(lang0001::run(map).unwrap(), vec!["[2, 4, 6]"]);
    assert_eq!(native(&lang0001::lower_ssa(map).unwrap(), "kmap"), "[2, 4, 6]");
    let filt = "fun main() { println([1,2,3,4].filter { it % 2 == 0 }) }";
    assert_eq!(native(&lang0001::lower_ssa(filt).unwrap(), "kfilt"), "[2, 4]");
    let fold = "fun main() { println([1,2,3].fold(0) { a, b -> a + b }) }";
    assert_eq!(native(&lang0001::lower_ssa(fold).unwrap(), "kfold"), "6");
}

#[test]
fn ruven_shared_engine() {
    let map = "fn main() { let xs: [i64] = [1,2,3]; let ys: [i64] = xs.map(|x| x * 2); print(len(ys)); print(ys[2]); }";
    assert_eq!(lang0002::run(map).unwrap(), vec!["3", "6"]);
    assert_eq!(native(&lang0002::lower_ssa(map).unwrap(), "rmap"), "3,6");
    let filt = "fn main() { let xs: [i64] = [1,2,3,4]; let ys: [i64] = xs.filter(|x| x % 2 == 0); print(len(ys)); }";
    assert_eq!(native(&lang0002::lower_ssa(filt).unwrap(), "rfilt"), "2");
    let fold = "fn main() { let xs: [i64] = [1,2,3]; print(xs.fold(0, |a, x| a + x)); }";
    assert_eq!(native(&lang0002::lower_ssa(fold).unwrap(), "rfold"), "6");
}

#[test]
fn sylth_shared_engine() {
    let map = "func main() { let xs: [Int] = [1,2,3]; let ys: [Int] = xs.map { x in x * 2 }; print(ys.count); }";
    assert_eq!(lang0003::run(map).unwrap()[0], "3");
    assert_eq!(native(&lang0003::lower_ssa(map).unwrap(), "smap"), "3");
    let filt = "func main() { let xs: [Int] = [1,2,3,4]; let ys: [Int] = xs.filter { x in x % 2 == 0 }; print(ys.count); }";
    assert_eq!(native(&lang0003::lower_ssa(filt).unwrap(), "sfilt"), "2");
    let fold = "func main() { let xs: [Int] = [1,2,3]; print(xs.fold(0) { a, x in a + x }); }";
    assert_eq!(native(&lang0003::lower_ssa(fold).unwrap(), "sfold"), "6");
}
