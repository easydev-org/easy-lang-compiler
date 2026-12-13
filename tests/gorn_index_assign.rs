// Gorn: index assignment into a LIST and a DICT — `xs[i] = v` / `m[k] = v`.
//
// These were rejected ("index-set on non-array"). Only fixed arrays (`[T; N]`, 1-based ArrOp) were
// assignable. Lists/dicts now lower to CollOp::DictSet: the interpreter's DictSet mutates a Dict
// (update or append) or a List (set element), and native dispatches list-write vs dict-write at
// runtime (a dict carries the -2 cap-slot tag). Fixed-array assignment is unchanged.
use easy_lang_compiler::{mini_ssa, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = mini_ssa::golike_with_std(src).expect("gorn lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/gorn_idxset_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn list_index_assignment() {
    let src = "func main() { var xs = [1,2,3]\nxs[1] = 20\nprint(xs) }";
    assert_eq!(ssa::Interp::run_program(&mini_ssa::golike_with_std(src).unwrap()).unwrap(), vec!["[1, 20, 3]"]);
    assert_eq!(native(src, "list"), "[1, 20, 3]");
}

#[test]
fn dict_index_assignment_new_and_update() {
    let new = "func main() { var m = {1: 10}\nm[2] = 20\nprint(m[2]) }";
    assert_eq!(ssa::Interp::run_program(&mini_ssa::golike_with_std(new).unwrap()).unwrap(), vec!["20"]);
    assert_eq!(native(new, "new"), "20");
    let upd = "func main() { var m = {1: 10}\nm[1] = 99\nprint(m[1]) }";
    assert_eq!(native(upd, "upd"), "99");
}

#[test]
fn fixed_array_assignment_unchanged() {
    // A fixed array `[i64; 3]` still uses the 1-based ArrOp path.
    let src = "func main() { let xs: [i64; 3]\nxs[0] = 7\nprint(xs[0]) }";
    assert_eq!(native(src, "arr"), "7");
}
