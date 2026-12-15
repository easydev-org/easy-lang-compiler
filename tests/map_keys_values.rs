// Map `keys()` / `values()` on Sylth: the checker types them as lists (so a typed binding works),
// and int-keyed element access is correct on the interpreter AND native AOT.
//
// The checker's method return-kind table listed reversed/sorted/... as List but OMITTED keys/values,
// so `let ks: [Str] = m.keys()` was rejected ("expected List, got Int") even though the lowering
// produces a real list. Fix: keys/values return Kind::List. (Int-keyed keys/values — the common
// numeric case — index correctly on native; string-key element printing remains a display concern.)
use easy_lang_frontends::{lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/map_kv_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn keys_values_typecheck_as_lists() {
    // A typed list binding of keys()/values() must type-check (previously "expected List, got Int").
    assert!(lang0003::check("func main() { let m: {Str: Int} = {\"a\": 1}; let ks: [Str] = m.keys(); print(ks.len()); }").is_ok());
    assert!(lang0003::check("func main() { let m: {Str: Int} = {\"a\": 1}; let vs: [Int] = m.values(); print(vs.len()); }").is_ok());
}

#[test]
fn int_keys_values_element_access_native() {
    let src = "func main() { let m: {Int: Int} = {1: 10, 2: 20}; let ks: [Int] = m.keys(); print(ks[0]); print(ks[1]); let vs: [Int] = m.values(); print(vs[0]); print(vs[1]); }";
    assert_eq!(lang0003::run(src).unwrap()[0..4].to_vec(), vec!["1", "2", "10", "20"]);
    assert_eq!(native(src, "int"), "1,2,10,20");
}

#[test]
fn keys_values_length_native() {
    let src = "func main() { let m: {Int: Int} = {1: 10, 2: 20, 3: 30}; print(m.keys().len()); print(m.values().len()); }";
    assert_eq!(lang0003::run(src).unwrap()[0..2].to_vec(), vec!["3", "3"]);
    assert_eq!(native(src, "len"), "3,3");
}

#[test]
fn keys_values_length_string_keyed() {
    let src = "func main() { let m: {Str: Int} = {\"a\": 1, \"b\": 2}; print(m.keys().len()); print(m.values().len()); }";
    assert_eq!(lang0003::run(src).unwrap()[0..2].to_vec(), vec!["2", "2"]);
    assert_eq!(native(src, "str"), "2,2");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
