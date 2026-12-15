// Gorn: a TYPED list declaration `let xs: [i64] = [a, b, c]` must keep its elements.
//
// The lang0005 lowering treated ANY `let name: [ ... ]` as a FIXED array declaration and allocated
// zeros eagerly, then returned — dropping the `= [a, b, c]` initializer. For the dynamic-list type
// `[T]` (no `; N`) this produced a zero-length array, so `let xs: [i64] = [1,2,3]` became `[]`
// (interpreter) / garbage (native). Only `[T; N]` (with a size) should be zero-allocated; `[T]`
// must fall through to parse its list-literal initializer.
use easy_lang_frontends::{lang0004, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn interp(src: &str) -> Vec<String> {
    let p = lang0004::to_ssa(src).expect("gorn lower");
    ssa::Interp::run_program(&p).expect("run")
}

fn native(src: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0004::to_ssa(src).expect("gorn lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/gorn_typed_list_{}_{}.elf_", n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn typed_list_literal_keeps_elements_interp_and_native() {
    let src = "func main() { let xs: [i64] = [1, 2, 3]\nprint(xs) }";
    assert_eq!(interp(src), vec!["[1, 2, 3]"]);
    assert_eq!(native(src), "[1, 2, 3]");
}

#[test]
fn typed_list_indexing_reads_the_right_element() {
    let src = "func main() { let xs: [i64] = [10, 20, 30]\nprint(xs[1]) }";
    assert_eq!(interp(src), vec!["20"]);
    assert_eq!(native(src), "20");
}

#[test]
fn typed_list_length_is_the_literal_length() {
    let src = "func main() { let xs: [i64] = [1, 2, 3, 4]\nprint(xs.len()) }";
    assert_eq!(interp(src), vec!["4"]);
}

#[test]
fn typed_list_sum_and_methods_work() {
    let src = "func main() { let xs: [i64] = [1, 2, 3, 4]\nprint(xs.sum()) }";
    assert_eq!(interp(src), vec!["10"]);
}

#[test]
fn fixed_array_declaration_still_zero_allocates() {
    // `[T; N]` (with a size) is still a zero-initialised fixed array; writing/reading works.
    let src = "func main() { let xs: [i64; 3]\nxs[0] = 7\nprint(xs[0]) }";
    assert_eq!(interp(src), vec!["7"]);
}

#[test]
fn untyped_list_still_works() {
    let src = "func main() { let xs = [1, 2, 3]\nprint(xs) }";
    assert_eq!(interp(src), vec!["[1, 2, 3]"]);
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
