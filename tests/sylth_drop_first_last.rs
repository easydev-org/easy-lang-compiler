// Sylth: `dropFirst()` / `dropLast()` — all but the first / last element.
//
// Both were unknown. `dropFirst()` returns elements [1..len); `dropLast()` returns [0..len-1)
// (empty when the source is empty). Built with an Append loop like take/drop — the native Slice op
// only handles strings, so slicing through it produced empty results on native.
use easy_lang_frontends::{lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("sylth lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/sylth_drop_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("6").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| !l.contains("live=") && l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn drop_first() {
    let src = "func main() { let xs: [Int] = [9,8,7]; let ys: [Int] = xs.dropFirst(); print(ys.count); print(ys[0]); }";
    assert_eq!(lang0003::run(src).unwrap()[0..2].to_vec(), vec!["2", "8"]);
    assert_eq!(native(src, "df"), "2,8");
}

#[test]
fn drop_last() {
    let src = "func main() { let xs: [Int] = [1,2,3]; let ys: [Int] = xs.dropLast(); print(ys.count); print(ys[1]); }";
    assert_eq!(lang0003::run(src).unwrap()[0..2].to_vec(), vec!["2", "2"]);
    assert_eq!(native(src, "dl"), "2,2");
}

#[test]
fn drop_last_empty() {
    assert_eq!(native("func main() { let xs: [Int] = []; let ys: [Int] = xs.dropLast(); print(ys.count); }", "empty"), "0");
}
