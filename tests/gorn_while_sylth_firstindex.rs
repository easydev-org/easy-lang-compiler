// Gorn: `takeWhile(|x| ..)`, `dropWhile(|x| ..)`, `firstWhere(|x| ..)`; Sylth: `firstIndex(of: ..)`.
//
// * Gorn takeWhile/dropWhile/firstWhere were unknown. Implemented as frontend SSA scans with a
//   "decided" flag: takeWhile appends while the predicate holds and stops at the first false;
//   dropWhile skips while it holds then appends the rest; firstWhere records the first matching
//   element (0 when none).
// * Sylth `firstIndex(of: x)` (Swift spelling) and `index(of: x)` are aliases of `indexOf` (element
//   index or -1). Swift's `??` nil-coalescing is not part of Sylth (no optional type), so the
//   established -1 miss sentinel is used instead.
use easy_lang_compiler::{lang0005, ssa, lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native_p(p: &easy_lang_compiler::ssa::Program, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let elf = ssa_native::compile_program_elf_for(p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/gorn_while_sylth_idx_{}_{}_{}.elf", tag, n, std::process::id());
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
fn gorn_take_while() {
    let src = "func main() { let xs = [1,2,3,4]\nprint(xs.takeWhile(|x| x < 3)) }";
    assert_eq!(ssa::Interp::run_program(&lang0005::golike_with_std(src).unwrap()).unwrap(), vec!["[1, 2]"]);
    assert_eq!(native_p(&lang0005::golike_with_std(src).unwrap(), "tw"), "[1, 2]");
    let none = "func main() { let xs = [1,2,3]\nprint(xs.takeWhile(|x| x > 9)) }";
    assert_eq!(native_p(&lang0005::golike_with_std(none).unwrap(), "twn"), "[]");
}

#[test]
fn gorn_drop_while() {
    let src = "func main() { let xs = [1,2,3,4]\nprint(xs.dropWhile(|x| x < 3)) }";
    assert_eq!(ssa::Interp::run_program(&lang0005::golike_with_std(src).unwrap()).unwrap(), vec!["[3, 4]"]);
    assert_eq!(native_p(&lang0005::golike_with_std(src).unwrap(), "dw"), "[3, 4]");
    let all = "func main() { let xs = [1,2,3]\nprint(xs.dropWhile(|x| x < 9)) }";
    assert_eq!(native_p(&lang0005::golike_with_std(all).unwrap(), "dwa"), "[]");
}

#[test]
fn gorn_first_where() {
    let src = "func main() { let xs = [1,2,3,4]\nprint(xs.firstWhere(|x| x > 2)) }";
    assert_eq!(ssa::Interp::run_program(&lang0005::golike_with_std(src).unwrap()).unwrap(), vec!["3"]);
    assert_eq!(native_p(&lang0005::golike_with_std(src).unwrap(), "fw"), "3");
    let miss = "func main() { let xs = [1,2]\nprint(xs.firstWhere(|x| x > 9)) }";
    assert_eq!(native_p(&lang0005::golike_with_std(miss).unwrap(), "fwm"), "0");
}

#[test]
fn sylth_first_index() {
    let hit = "func main() { let xs: [Int] = [1,2,3]; print(xs.firstIndex(of: 2)); }";
    assert_eq!(lang0003::run(hit).unwrap()[0], "1");
    assert_eq!(native_p(&lang0003::lower_ssa(hit).unwrap(), "fi"), "1");
    let miss = "func main() { let xs: [Int] = [1,2,3]; print(xs.firstIndex(of: 9)); }";
    assert_eq!(native_p(&lang0003::lower_ssa(miss).unwrap(), "fim"), "-1");
}
