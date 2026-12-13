// Gorn / native: printing a map whose VALUES are themselves maps (nested dicts).
//
// `{1: {2: 3}}` printed `{1: [2]}` on native: emit_print_dict_scalar only knew strings and (bare)
// lists, so an inner dict pointer was rendered as a list (its first slot, the key, shown as an
// element). Dicts and lists are both bare mmap pointers with no type tag, so the printer could not
// tell them apart. Fix: NewDict now writes the never-read cap slot (offset 8) with a sentinel -2;
// the scalar printer, when it sees a bare pointer, probes that tag — a -2 means "dict", so it
// recurses as `{k: v}` (depth-limited). Packed strings are excluded because a bare pointer's low
// word is >= 4096 whereas a packed string's low word is a byte length < 4096.
use easy_lang_compiler::{mini_ssa, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn interp(src: &str) -> Vec<String> {
    let p = mini_ssa::golike_with_std(src).expect("gorn lower");
    ssa::Interp::run_program(&p).expect("run")
}

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = mini_ssa::golike_with_std(src).expect("gorn lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/gorn_nestprint_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn nested_dict_prints() {
    let src = "func main() { let m = {1: {2: 3}, 4: {5: 6}}\nprint(m) }";
    assert_eq!(interp(src), vec!["{1: {2: 3}, 4: {5: 6}}"]);
    assert_eq!(native(src, "nest"), "{1: {2: 3}, 4: {5: 6}}");
}

#[test]
fn mixed_containers_print() {
    // list value, dict value, and scalar together in one map.
    let src = "func main() { let m = {1: [10,20], 2: {3: 4}, 5: 99}\nprint(m) }";
    assert_eq!(native(src, "mixed"), "{1: [10, 20], 2: {3: 4}, 5: 99}");
}

#[test]
fn string_key_and_value_maps_unaffected() {
    assert_eq!(native("func main() { let m = {\"a\": 1, \"b\": 2}\nprint(m) }", "sk"), "{a: 1, b: 2}");
    assert_eq!(native("func main() { let m = {1: \"hi\", 2: \"bye\"}\nprint(m) }", "sv"), "{1: hi, 2: bye}");
}

#[test]
fn list_value_map_unaffected() {
    assert_eq!(native("func main() { let m = {1: [10,20]}\nprint(m) }", "ml"), "{1: [10, 20]}");
}
