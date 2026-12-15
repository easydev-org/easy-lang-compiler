// Sylth: `m.keys` / `m.values` as map PROPERTIES (Swift-style), not only methods.
//
// `let vs: [Int] = m.values` failed ("no field `values` on type Map"). The checker/lowering only
// knew `m.values()`/`m.keys()` as methods. Added property forms returning a list (so `.count`,
// indexing, etc. compose). `sum()` remains a method.
use easy_lang_frontends::{lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("sylth lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/sylth_map_props_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.contains("live=") && l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn values_property() {
    let src = "func main() { let m: {Str: Int} = {\"a\": 1, \"b\": 2}; let vs: [Int] = m.values; print(vs.count); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "2");
    assert_eq!(native(src, "vals"), "2");
}

#[test]
fn keys_property() {
    let src = "func main() { let m: {Str: Int} = {\"a\": 1}; let ks: [Str] = m.keys; print(ks.count); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "1");
    assert_eq!(native(src, "keys"), "1");
}

#[test]
fn values_sum_method() {
    let src = "func main() { let m: {Int: Int} = {1: 10, 2: 20}; print(m.values.sum()); }";
    assert_eq!(native(src, "sum"), "30");
}
