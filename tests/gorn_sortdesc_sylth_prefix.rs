// Gorn: `sortedDescending()` and Sylth: `prefix(n)`.
//
// * Gorn `xs.sortedDescending()` was unknown: it sorts (the existing lexicographic/ numeric sort)
//   then reverses, so `[1,3,2]` -> `[3, 2, 1]` and `["b","a","c"]` -> `[c, b, a]`.
// * Sylth `xs.prefix(n)` was unknown: a Swift alias of `take(n)` (first n elements).
use easy_lang_compiler::{lang0005, ssa, lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native_p(p: &easy_lang_compiler::ssa::Program, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let elf = ssa_native::compile_program_elf_for(p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/sortdesc_prefix_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.contains("live=") && l.trim() != "deinit")
        .collect::<Vec<_>>()
        .join(",")
}

#[test]
fn gorn_sorted_descending_ints() {
    let src = "func main() { let xs = [1,3,2]\nprint(xs.sortedDescending()) }";
    assert_eq!(ssa::Interp::run_program(&lang0005::golike_with_std(src).unwrap()).unwrap(), vec!["[3, 2, 1]"]);
    assert_eq!(native_p(&lang0005::golike_with_std(src).unwrap(), "ints"), "[3, 2, 1]");
}

#[test]
fn gorn_sorted_descending_strings() {
    let src = "func main() { let xs = [\"b\",\"a\",\"c\"]\nprint(xs.sortedDescending()) }";
    assert_eq!(ssa::Interp::run_program(&lang0005::golike_with_std(src).unwrap()).unwrap(), vec!["[c, b, a]"]);
    assert_eq!(native_p(&lang0005::golike_with_std(src).unwrap(), "strs"), "[c, b, a]");
}

#[test]
fn sylth_prefix_is_take() {
    let src = "func main() { let xs: [Int] = [1,2,3,4]; let ys: [Int] = xs.prefix(2); print(ys.count); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "2");
    assert_eq!(native_p(&lang0003::lower_ssa(src).unwrap(), "prefix"), "2");
}
