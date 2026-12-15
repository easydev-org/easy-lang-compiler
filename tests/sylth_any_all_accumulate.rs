// Sylth: `any` / `all` / `allSatisfy` must reflect ALL elements (accumulate), not just the last.
//
// Previously Sylth's `any`/`all` reused the result LIST's cell to hold the predicate result with
// `ref_set(acc, res)`, so only the LAST element's predicate survived: `[5,0,0].any { x in x > 0 }`
// returned false and `[1,0,1].all { x in x > 0 }` returned true. Fix: a dedicated boolean cell
// accumulates OR (any, from false) / AND (all/allSatisfy, from true) across every element.
// `allSatisfy` (Swift spelling) is an alias of `all`.
use easy_lang_frontends::{lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("sylth lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/sylth_anyall_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.contains("live=") && l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn any_accumulates_all_elements() {
    // first element satisfies -> true (was false before the fix).
    let first = "func main() { let xs: [Int] = [5,0,0]; print(xs.any { x in x > 0 }); }";
    assert_eq!(lang0003::run(first).unwrap()[0], "true");
    assert_eq!(native(first, "af"), "1");
    let last = "func main() { let xs: [Int] = [0,0,5]; print(xs.any { x in x > 0 }); }";
    assert_eq!(native(last, "al"), "1");
}

#[test]
fn all_accumulates_all_elements() {
    // middle element fails -> false (was true before the fix).
    let src = "func main() { let xs: [Int] = [1,0,1]; print(xs.all { x in x > 0 }); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "false");
    assert_eq!(native(src, "allf"), "0");
    let allt = "func main() { let xs: [Int] = [1,1,1]; print(xs.all { x in x > 0 }); }";
    assert_eq!(native(allt, "allt"), "1");
}

#[test]
fn all_satisfy_alias() {
    assert_eq!(native("func main() { let xs: [Int] = [1,2,3]; print(xs.allSatisfy { x in x > 0 }); }", "ast"), "1");
    assert_eq!(native("func main() { let xs: [Int] = [1,2,3]; print(xs.allSatisfy { x in x > 5 }); }", "asf"), "0");
}
