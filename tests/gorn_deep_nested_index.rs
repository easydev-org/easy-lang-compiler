// Gorn / native: 4-level mixed nesting indexing — `m[k][i][k][j]` (dict -> list -> dict -> list).
//
// `{1: [{2: [3,4]}]}` then `m[1][0][2][1]` printed 0 (or crashed): the intermediate value's kind
// (list vs dict) at a chained index is not statically inferable in general, so native emitted a
// plain list-index read at a point where the base was actually a dict (reading the dict's key slot
// as an "element"). Fix: native `ListGet`/`DictGet` now DISPATCH AT RUNTIME — a dict carries the -2
// tag in its cap slot (offset 8, written by NewDict); if the base is a bare pointer whose +8 word is
// -2 it is a dict lookup, otherwise a list index. This resolves arbitrarily nested dict/list chains
// correctly without static type inference.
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
    let path = format!("/tmp/gorn_deep4_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn dict_list_dict_index() {
    let src = "func main() { let m = {1: [{2: 3}]}\nprint(m[1][0][2]) }";
    assert_eq!(interp(src), vec!["3"]);
    assert_eq!(native(src, "dld"), "3");
}

#[test]
fn dict_list_dict_list_index() {
    let src = "func main() { let m = {1: [{2: [3,4]}]}\nprint(m[1][0][2][1]) }";
    assert_eq!(interp(src), vec!["4"]);
    assert_eq!(native(src, "dldl"), "4");
}

#[test]
fn ordinary_list_and_dict_list_unaffected() {
    assert_eq!(native("func main() { let xs = [10,20,30]\nprint(xs[1]) }", "list"), "20");
    assert_eq!(native("func main() { let m = {1: [10,20]}\nprint(m[1][1]) }", "dlist"), "20");
    assert_eq!(native("func main() { let xs = [[1,2],[3,4]]\nprint(xs[1][0]) }", "lol"), "3");
    assert_eq!(native("func main() { let xs = [\"a\",\"b\"]\nprint(xs[1]) }", "str"), "b");
}
