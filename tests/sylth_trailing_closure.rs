// Sylth: trailing closures WITHOUT parentheses — `xs.map { x in .. }` / `xs.filter { .. }` /
// `xs.flatMap { .. }`.
//
// These failed to parse ("expected `;`, got `{`"): the parser accepted a trailing closure only
// after parentheses (`xs.map({ .. })` or `xs.fold(0) { .. }`), not directly after the method name.
// Now `recv.method { params in body }` (a brace whose contents are `ids in`) parses as a call with
// the closure as the sole argument — while a real block after a call (`if xs.contains(2) { .. }`,
// `while c { .. }`) is still a block (the brace does not look like a lambda).
use easy_lang_frontends::{lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/sylth_tc_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn bare_trailing_map() {
    let src = "func main() { let xs: [Int] = [1,2,3]; let ys: [Int] = xs.map { x in x * 2 }; print(ys[0]); print(ys[2]); }";
    assert_eq!(lang0003::run(src).unwrap()[0..2].to_vec(), vec!["2", "6"]);
    assert_eq!(native(src, "map"), "2,6");
}

#[test]
fn bare_trailing_filter() {
    let src = "func main() { let xs: [Int] = [1,2,3,4]; let ys: [Int] = xs.filter { x in x % 2 == 0 }; print(ys.count); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "2");
    assert_eq!(native(src, "filter"), "2");
}

#[test]
fn bare_trailing_flatmap() {
    let src = "func main() { let xs: [Int] = [1,2]; let ys: [Int] = xs.flatMap { x in [x, x * 10] }; print(ys.count); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "4");
    assert_eq!(native(src, "flatmap"), "4");
}

#[test]
fn real_blocks_still_blocks() {
    // A brace after a call/condition that is NOT a lambda must still parse as a block.
    let src = "func main() { var x: Int = 5; if x > 0 { print(9); } else { print(0); } var i: Int = 0; while i < 2 { print(i); i = i + 1; } }";
    assert_eq!(native(src, "blocks"), "9,0,1");
}
