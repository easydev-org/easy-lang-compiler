// List `sorted()` works on the native AOT backend.
//
// `xs.sorted()` lowers to `Builtin(B::Sorted, [list])`, but the native backend implemented Reversed
// / Enumerate / Keys and NOT Sorted — so it fell through to the "emit 0" default and the following
// `s[0]` indexing dereferenced a null pointer (SIGSEGV, empty output). Fix: `emit_list_sorted_native`
// copies the input into a fresh heap list then insertion-sorts it ascending, so `s[0..]` indexes a
// real sorted list. Works for Sylth (and Kael, whose `.sorted()` also reaches this builtin).
use easy_lang_frontends::{lang0001, lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/sorted_{}_{}_{}.elf", tag, n, elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn sylth_sorted_prints_ascending_on_native() {
    let src = "func main() { let xs: [Int] = [3, 1, 2]; let s: [Int] = xs.sorted(); print(s[0]); print(s[1]); print(s[2]); }";
    assert_eq!(lang0003::run(src).unwrap()[0..3].to_vec(), vec!["1", "2", "3"]);
    assert_eq!(native(src, "s"), "1,2,3");
}

#[test]
fn sylth_sorted_handles_negatives() {
    let src = "func main() { let a: Int = 0 - 5; let xs: [Int] = [a, 9, 1]; let s: [Int] = xs.sorted(); print(s[0]); print(s[2]); }";
    assert_eq!(lang0003::run(src).unwrap()[0..2].to_vec(), vec!["-5", "9"]);
    assert_eq!(native(src, "neg"), "-5,9");
}

#[test]
fn sylth_sorted_elements_via_loop() {
    // Index the sorted result in a loop (element access is the core guarantee; a whole-list print of
    // the sorted builtin result needs extra list-provenance work).
    let src = "func main() { let xs: [Int] = [3, 1, 2]; let s: [Int] = xs.sorted(); var i: Int = 0; while i < s.len() { print(s[i]); i = i + 1; } }";
    assert_eq!(native(src, "loop"), "1,2,3");
}

#[test]
fn kael_sorted_indexes_on_native() {
    let _p = format!("/tmp/sorted_kael_{}.elf", uniq_tmp());
    let src = "fun main() { val xs: [i64] = [3, 1, 2]\nval s = xs.sorted()\nprintln(s[0]); println(s[2]) }";
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = &_p;
    std::fs::write(path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(path).output().unwrap();
    let _ = std::fs::remove_file(path);
    let txt = String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",");
    assert_eq!(txt, "1,3");
}

#[test]
fn sorted_single_element_and_empty() {
    let one = "func main() { let xs: [Int] = [7]; let s: [Int] = xs.sorted(); print(s[0]); }";
    assert_eq!(native(one, "one"), "7");
    let empty = "func main() { let xs: [Int] = []; let s: [Int] = xs.sorted(); print(s.len()); }";
    assert_eq!(native(empty, "empty"), "0");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
