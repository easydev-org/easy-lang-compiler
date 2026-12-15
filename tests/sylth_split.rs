// Sylth `"a,b,c".split(",")` type-checks as `[Str]` and runs on interpreter AND native AOT.
//
// The checker's string/collection method return-kind table had no `split` entry, so it fell to the
// default `Kind::Int` — `let xs: [Str] = s.split(",")` was rejected ("expected List, got Int") even
// though the lowering (`Builtin(B::Split)`) produces a real string-list. Fix: `split` returns List.
// (Its result is a str-list, so it also prints as text via the str-list whole-print path.)
use easy_lang_frontends::{lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/split_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn split_typechecks_as_list() {
    assert!(lang0003::check("func main() { let xs: [Str] = \"a,b,c\".split(\",\"); print(xs.len()); }").is_ok());
}

#[test]
fn split_length_and_elements_native() {
    let src = "func main() { let xs: [Str] = \"a,b,c\".split(\",\"); print(xs.len()); print(xs[0]); print(xs[2]); }";
    assert_eq!(lang0003::run(src).unwrap()[0..3].to_vec(), vec!["3", "a", "c"]);
    assert_eq!(native(src, "e"), "3,a,c");
}

#[test]
fn split_whole_list_prints_as_text() {
    let src = "func main() { let xs: [Str] = \"a,b\".split(\",\"); print(xs); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "[a, b]");
    assert_eq!(native(src, "w"), "[a, b]");
}

#[test]
fn split_single_element() {
    let src = "func main() { let xs: [Str] = \"solo\".split(\",\"); print(xs.len()); print(xs[0]); }";
    assert_eq!(native(src, "one"), "1,solo");
}

#[test]
fn split_then_iterate_sum_of_lengths() {
    let src = "func main() { let xs: [Str] = \"ab,cde,f\".split(\",\"); var i: Int = 0; var t: Int = 0; while i < xs.len() { t = t + xs[i].len(); i = i + 1; } print(t); }";
    // "ab"=2 + "cde"=3 + "f"=1 = 6
    assert_eq!(lang0003::run(src).unwrap()[0], "6");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
