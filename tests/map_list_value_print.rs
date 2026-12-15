// Native: printing a whole MAP whose VALUES are lists.
//
// `emit_print_dict` rendered each value via `emit_print_dict_scalar`, which only knew strings
// (packed `ptr<<32|len`) and integers — a LIST value is a bare 64-bit mmap pointer, so it printed as
// a huge decimal (e.g. Kael `groupBy` -> `{1: 134253715542016, 0: ...}`, Sylth `{Int:[Int]}` the
// same). The scalar printer now detects a bare-list pointer (address >= 1<<40 with low-32 bits not a
// small packed-string length) and prints the list recursively (`[e0, e1, ...]`).
use easy_lang_frontends::{lang0001, lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(p: easy_lang_frontends::ssa::Program, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/map_listprint_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn kael_groupby_map_of_list_prints() {
    let src = "fun main() { val g = [1,2,3,4].groupBy { it % 2 }\nprintln(g) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["{1: [1, 3], 0: [2, 4]}"]);
    let n = native(lang0001::lower_ssa(src).expect("lower"), "groupby");
    assert_eq!(n, "{1: [1, 3], 0: [2, 4]}");
}

#[test]
fn sylth_map_of_list_prints() {
    let src = "func main() { let m: {Int: [Int]} = {1: [10,20], 2: [30]}; print(m); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "{1: [10, 20], 2: [30]}");
    let n = native(lang0003::lower_ssa(src).expect("lower"), "sylth");
    assert_eq!(n, "{1: [10, 20], 2: [30]}");
}

#[test]
fn scalar_and_string_value_maps_still_print() {
    // Ordinary int- and str-valued maps are unaffected.
    let ints = "fun main() { val m = mapOf(\"a\", 1, \"b\", 2)\nprintln(m) }";
    assert_eq!(native(lang0001::lower_ssa(ints).expect("lower"), "ints"), "{a: 1, b: 2}");
    let strs = "func main() { let m: {Int: Str} = {1: \"hi\"}; print(m); }";
    assert_eq!(native(lang0003::lower_ssa(strs).expect("lower"), "strs"), "{1: hi}");
}
