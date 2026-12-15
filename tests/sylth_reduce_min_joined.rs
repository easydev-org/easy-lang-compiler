// Sylth: `reduce(init)`, `min()`/`max()`, and `joined(separator:)` / `join(...)`.
//
// These were missing from the checker (the lowering already had `min`/`max`/`join` builtins):
// `reduce(init) { .. }` -> fold; `min()`/`max()` -> MinList/MaxList; `joined(separator: s)` -> Join
// (`joined` is the Swift spelling, `join` the family alias). Verified on interpreter + native.
use easy_lang_frontends::{lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("sylth lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/sylth_reduce_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn reduce_with_init() {
    let src = "func main() { let xs: [Int] = [1,2,3]; print(xs.reduce(0) { a, x in a + x }); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "6");
    assert_eq!(native(src, "reduce"), "6");
}

#[test]
fn min_max_methods() {
    let src = "func main() { let xs: [Int] = [3,1,2]; print(xs.min()); print(xs.max()); }";
    assert_eq!(lang0003::run(src).unwrap()[0..2].to_vec(), vec!["1", "3"]);
    assert_eq!(native(src, "mm"), "1,3");
}

#[test]
fn joined_and_join() {
    let joined = "func main() { let xs: [Str] = [\"a\",\"b\",\"c\"]; print(xs.joined(separator: \",\")); }";
    assert_eq!(native(joined, "joined"), "a,b,c");
    let join = "func main() { let xs: [Str] = [\"a\",\"b\"]; print(xs.join(\"-\")); }";
    assert_eq!(native(join, "join"), "a-b");
}
