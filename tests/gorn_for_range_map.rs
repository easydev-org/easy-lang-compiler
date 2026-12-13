// Gorn: two-variable range `for k, v in coll { .. }` and dict `m.entries()`.
//
// `for k, v in m` failed to parse ("expected `;`, got `in`"): only single-variable for-in existed.
// Added the Go two-variable form: for a MAP it binds (key, value); for a LIST it binds (index,
// element). `m.entries()` was an unknown method (aliased to keys()).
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
    let path = format!("/tmp/gorn_range_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn for_kv_over_map_sums_values() {
    let src = "func main() { let m = {1: 10, 2: 20, 3: 30}\nvar s = 0\nfor k, v in m { s = s + v }\nprint(s) }";
    assert_eq!(interp(src), vec!["60"]);
    assert_eq!(native(src, "map"), "60");
}

#[test]
fn for_ix_over_list_sums_elements() {
    let src = "func main() { let xs = [10,20,30]\nvar s = 0\nfor i, x in xs { s = s + x }\nprint(s) }";
    assert_eq!(interp(src), vec!["60"]);
    assert_eq!(native(src, "list"), "60");
}

#[test]
fn for_ix_over_list_sums_indices() {
    let src = "func main() { let xs = [5,6,7]\nvar s = 0\nfor i, x in xs { s = s + i }\nprint(s) }";
    assert_eq!(native(src, "idx"), "3");
}

#[test]
fn dict_entries() {
    let src = "func main() { let m = {\"a\": 1, \"b\": 2}\nprint(m.entries().len()) }";
    assert_eq!(interp(src), vec!["2"]);
    assert_eq!(native(src, "entries"), "2");
}
