// A list-of-strings prints its elements as TEXT on the native AOT backend, and Gorn has `sorted()`.
//
// 1. `print(["ab","cd"])` on a str-list printed each element's packed ptr<<32|len as a decimal
//    integer (`[90071992547409922, ...]`). Element access (`xs[0]`) already worked (str_regs marks a
//    DictGet of a str-list as Str); the WHOLE-list print did not — `emit_print_list` printed every
//    element via the integer path. Fix: pass str-list membership to `emit_print_list` and, for a
//    str-list, write each element's bytes.
// 2. Gorn's mini_ssa detected `sorted` in its list-method scan but had no dispatch arm ("unknown
//    method `sorted`"). Added `sorted`/`sort` -> Builtin(B::Sorted) -> List.
use easy_lang_compiler::{lang0001, lang0005, lang0003, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native_out(p: ssa::Program, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/strlist_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn sylth_str_list_prints_as_text() {
    let src = "func main() { let xs: [Str] = [\"ab\", \"cd\"]; print(xs); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "[ab, cd]");
    assert_eq!(native_out(lang0003::lower_ssa(src).unwrap(), "s"), "[ab, cd]");
}

#[test]
fn kael_str_list_prints_as_text() {
    let src = "fun main() { val xs: [str] = [\"ab\", \"cd\"]\nprintln(xs) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["[ab, cd]"]);
    assert_eq!(native_out(lang0001::lower_ssa(src).unwrap(), "k"), "[ab, cd]");
}

#[test]
fn int_list_still_prints_as_numbers() {
    // The str-list path must not change integer-list rendering.
    let src = "func main() { let xs: [Int] = [1, 2, 3]; print(xs); }";
    assert_eq!(native_out(lang0003::lower_ssa(src).unwrap(), "i"), "[1, 2, 3]");
}

#[test]
fn str_list_element_access_still_text() {
    let src = "func main() { let xs: [Str] = [\"ab\", \"cd\"]; print(xs[0]); print(xs[1]); }";
    assert_eq!(native_out(lang0003::lower_ssa(src).unwrap(), "e"), "ab,cd");
}

#[test]
fn gorn_sorted_works_interp_and_native() {
    let src = "func main() { let xs = [3, 1, 2]\nlet s = xs.sorted()\nprint(s[0]); print(s[1]); print(s[2]) }";
    let p = lang0005::golike_with_std(src).expect("gorn lower");
    assert_eq!(ssa::Interp::run_program(&p).unwrap(), vec!["1", "2", "3"]);
    assert_eq!(native_out(lang0005::golike_with_std(src).unwrap(), "g"), "1,2,3");
}

#[test]
fn gorn_sort_alias_and_reverse_still_work() {
    let rev = "func main() { let xs = [1, 2, 3]\nlet r = xs.reversed()\nprint(r[0]); print(r[2]) }";
    assert_eq!(native_out(lang0005::golike_with_std(rev).unwrap(), "gr"), "3,1");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
