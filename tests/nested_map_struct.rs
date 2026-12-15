// Nested map/struct printing on the native AOT backend.
//
// Two defects:
//  1. A struct's MAP field (`p.m["a"]`, `print(p.m)`) crashed / printed a heap pointer — a
//     `FieldGet` of a map-valued field wasn't recognised as a dict, so `DictGet` dereferenced a
//     non-dict. Fix: a program-wide `global_dict_fields` marks fields that receive a dict; a
//     FieldGet/ObjGet of such a field is a dict.
//  2. A LIST stored as a map value (`print(m[1])` for `{Int:[Int]}`) printed the raw pointer.
//     Fix: a DictGet of a dict whose VALUES are lists is a list (print-only set), so it renders
//     `[10, 20]`.
use easy_lang_frontends::{lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/nest_ms_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn struct_map_field_lookup_works() {
    let src = "struct P { var m: {Str: Int}; var n: Int; }\nfunc main() { var p: P = P(); p.m = {\"a\": 1, \"b\": 2}; p.n = 9; print(p.m[\"a\"]); print(p.n); }";
    assert_eq!(lang0003::run(src).unwrap()[0..2].to_vec(), vec!["1", "9"]);
    assert_eq!(native(src, "lookup"), "1,9");
}

#[test]
fn struct_map_field_whole_prints_as_dict() {
    let src = "struct P { var m: {Str: Int}; }\nfunc main() { var p: P = P(); p.m = {\"a\": 1}; print(p.m); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "{a: 1}");
    assert_eq!(native(src, "whole"), "{a: 1}");
}

#[test]
fn list_stored_as_map_value_prints_as_list() {
    let src = "func main() { let m: {Int: [Int]} = {1: [10, 20]}; print(m[1][0]); print(m[1]); }";
    assert_eq!(lang0003::run(src).unwrap()[0..2].to_vec(), vec!["10", "[10, 20]"]);
    assert_eq!(native(src, "mval"), "10,[10, 20]");
}

#[test]
fn scalar_map_value_still_scalar() {
    // Int-valued map must not be misread as a list.
    let src = "func main() { let m: {Int: Int} = {1: 10, 2: 20}; print(m[1]); }";
    assert_eq!(native(src, "scalar"), "10");
}

#[test]
fn struct_map_field_element_in_arithmetic() {
    let src = "struct P { var m: {Int: Int}; }\nfunc main() { var p: P = P(); p.m = {1: 40, 2: 2}; print(p.m[1] + p.m[2]); }";
    assert_eq!(native(src, "arith"), "42");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
