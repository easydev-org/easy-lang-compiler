// Sylth: dict `containsKey` / `hasKey`.
//
// `m.containsKey(k)` was an unknown method ("unknown method `containsKey`"). Added it (lowers to
// `keys().contains(k)`), plus `hasKey`. Works on interpreter and native AOT.
use easy_lang_frontends::{lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/sylth_dh_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn contains_key_str() {
    let src = "func main() { let m: {Str: Int} = {\"a\": 7}; print(m.containsKey(\"a\")); print(m.containsKey(\"z\")); }";
    assert_eq!(lang0003::run(src).unwrap()[0..2].to_vec(), vec!["true", "false"]);
    assert_eq!(native(src, "str"), "1,0");
}

#[test]
fn contains_key_int() {
    let src = "func main() { let m: {Int: Int} = {1: 5, 2: 6}; print(m.containsKey(2)); print(m.containsKey(9)); }";
    assert_eq!(native(src, "int"), "1,0");
}

#[test]
fn has_key_alias() {
    let src = "func main() { let m: {Str: Int} = {\"a\": 1}; print(m.hasKey(\"a\")); }";
    assert_eq!(native(src, "alias"), "1");
}

#[test]
fn dict_of_list_element_access() {
    // A dict whose VALUE is a list: `m[k]` yields the list, indexable. Verified on both backends
    // (whole-map printing of a map-of-list is a separate native limitation, not tested here).
    let src = "func main() { let m: {Int: [Int]} = {1: [10,20,30]}; let xs: [Int] = m[1]; print(xs[0]); print(xs.count); }";
    assert_eq!(lang0003::run(src).unwrap()[0..2].to_vec(), vec!["10", "3"]);
    assert_eq!(native(src, "mapof"), "10,3");
}

#[test]
fn dict_of_list_value_typed() {
    // `{Int:[Int]}`: `m[k]` must yield a LIST, not Int (the value type is now tracked).
    let src = "func main() { let m: {Int: [Int]} = {1: [10,20,30]}; let xs: [Int] = m[1]; print(xs[0]); print(xs.count); }";
    assert_eq!(lang0003::run(src).unwrap()[0..2].to_vec(), vec!["10", "3"]);
    assert_eq!(native(src, "dlist"), "10,3");
}

#[test]
fn nested_list_of_list_typed() {
    let src = "func main() { let xs: [[Int]] = [[1,2],[3,4]]; print(xs[1][0]); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "3");
    assert_eq!(native(src, "lol"), "3");
}
