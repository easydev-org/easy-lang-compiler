// String-keyed maps: `m.keys()` elements and whole-print render as TEXT on native AOT.
//
// For a {Str: Int} map, `m.keys()` returns a list of PACKED STRINGS, but native printed each key's
// packed ptr<<32|len as a decimal integer (`print(m.keys())` -> `[90071992547409921, ...]`, and
// `ks[0]` -> `90071992547409921`) while the interpreter gave `[a, b]` / `a`. The `Keys(dict)` result
// was not recognised as a str-list, because a map literal lowers to `NewDict(dest, [k0,v0,...])` with
// keys at even operand positions — not `DictSet`. Fix: `str_list_regs` marks `Keys(dict)` as a
// str-list when the dict was built (`NewDict` dest reg) with string keys, and a fixpoint resolves the
// mutual dependency between `str_set` (a str-list's element is Str) and `str_list_set`.
use easy_lang_frontends::{lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/skeys_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn string_key_map_keys_element_prints_as_text() {
    let src = "func main() { let m: {Str: Int} = {\"a\": 1, \"b\": 2}; let ks: [Str] = m.keys(); print(ks[0]); print(ks[1]); }";
    assert_eq!(lang0003::run(src).unwrap()[0..2].to_vec(), vec!["a", "b"]);
    assert_eq!(native(src, "e"), "a,b");
}

#[test]
fn string_key_map_keys_whole_prints_as_text() {
    let src = "func main() { let m: {Str: Int} = {\"a\": 1, \"b\": 2}; print(m.keys()); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "[a, b]");
    assert_eq!(native(src, "w"), "[a, b]");
}

#[test]
fn int_key_map_keys_still_print_as_numbers() {
    // The str-keyed detection must not turn int-keyed maps into strings.
    let src = "func main() { let m: {Int: Int} = {1: 10, 2: 20}; print(m.keys()); print(m.values()); }";
    assert_eq!(native(src, "i"), "[1, 2],[10, 20]");
}

#[test]
fn split_str_list_element_still_text() {
    // The str_list_set fixpoint must not regress plain split() element printing.
    let src = "func main() { let xs: [Str] = \"x,y\".split(\",\"); print(xs[0]); print(xs); }";
    assert_eq!(native(src, "s"), "x,[x, y]");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
