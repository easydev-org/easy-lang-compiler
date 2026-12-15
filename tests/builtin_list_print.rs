// Whole-value printing of BUILTIN list results (map.keys()/values()/sorted()/reversed()/split()) on
// the native AOT backend.
//
// These builtins return real list pointers but were not in the `list_set` that Print consults, so
// `print(m.keys())` / `print(xs.sorted())` rendered the raw heap pointer as a decimal integer
// (garbage). Adding them to `list_set` directly BROKE element access: `list_regs` seeds a list's
// DictGet/ListGet element as a list too, so a flat list's scalar elements printed via the list path
// (empty). Fix: (a) remove that over-eager element seeding (a flat list's element is not a list), and
// (b) use a PRINT-ONLY set (`builtin_list_regs`) so only Print treats builtin results as lists —
// element access and Bin-Add semantics are untouched.
use easy_lang_frontends::{lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/bprint_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn sorted_result_prints_as_list() {
    let src = "func main() { let xs: [Int] = [3, 1, 2]; print(xs.sorted()); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "[1, 2, 3]");
    assert_eq!(native(src, "s"), "[1, 2, 3]");
}

#[test]
fn map_keys_and_values_print_as_lists() {
    let src = "func main() { let m: {Int: Int} = {1: 10, 2: 20}; print(m.keys()); print(m.values()); }";
    let out = lang0003::run(src).unwrap();
    assert_eq!(out[0], "[1, 2]");
    assert_eq!(out[1], "[10, 20]");
    assert_eq!(native(src, "kv"), "[1, 2],[10, 20]");
}

#[test]
fn builtin_result_element_access_still_works() {
    // The print-only change must not break indexing into a builtin result.
    let s = "func main() { let xs: [Int] = [3, 1, 2]; let s: [Int] = xs.sorted(); print(s[0]); print(s[2]); }";
    assert_eq!(native(s, "se"), "1,3");
    let k = "func main() { let m: {Int: Int} = {1: 10, 2: 20}; let ks: [Int] = m.keys(); print(ks[0]); print(ks[1]); }";
    assert_eq!(native(k, "ke"), "1,2");
}

#[test]
fn reversed_result_prints_as_list() {
    let src = "func main() { let xs: [Int] = [1, 2, 3]; print(xs.reversed()); }";
    assert_eq!(native(src, "r"), "[3, 2, 1]");
}

#[test]
fn plain_list_and_nested_still_print() {
    assert_eq!(native("func main() { let xs: [Int] = [10, 20, 30]; print(xs); }", "p"), "[10, 20, 30]");
    assert_eq!(native("func main() { var m: [[Int]] = [[1, 2], [3]]; print(m); }", "n"), "[[1, 2], [3]]");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
