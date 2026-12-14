// Gorn: `dict.keys()` / `dict.values()` return lists of the dict's keys / values.
//
// These methods were unimplemented (\"unknown method `keys`\" / `values`). They now lower to the shared
// `Keys` / `Values` builtins (returning a list), so element access, `.len()`, `.sum()`, etc. all work on
// the interpreter and native AOT — mirroring the other languages' map key/value access.
use easy_lang_compiler::{lang0005, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn interp(src: &str) -> Vec<String> {
    let p = lang0005::golike_with_std(src).expect("gorn lower");
    ssa::Interp::run_program(&p).expect("run")
}

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0005::golike_with_std(src).expect("gorn lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/gorn_kv_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn dict_values_is_a_list() {
    let src = "func main() { let m = {1: 10, 2: 20}\nlet vs = m.values()\nprint(vs.len())\nprint(vs[0])\nprint(vs[1]) }";
    assert_eq!(interp(src), vec!["2", "10", "20"]);
    assert_eq!(native(src, "vals"), "2,10,20");
}

#[test]
fn dict_keys_is_a_list() {
    let src = "func main() { let m = {1: 10, 2: 20, 3: 30}\nlet ks = m.keys()\nprint(ks.len())\nprint(ks[0]) }";
    assert_eq!(interp(src), vec!["3", "1"]);
    assert_eq!(native(src, "keys"), "3,1");
}

#[test]
fn values_support_aggregates() {
    let src = "func main() { let m = {1: 10, 2: 20}\nprint(m.values().sum()) }";
    assert_eq!(interp(src), vec!["30"]);
    assert_eq!(native(src, "sum"), "30");
}

#[test]
fn keys_and_values_paired() {
    let src = "func main() { let m = {5: 50}\nlet ks = m.keys()\nlet vs = m.values()\nprint(ks[0])\nprint(vs[0]) }";
    assert_eq!(native(src, "pair"), "5,50");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
