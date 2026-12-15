// Regression: native list indexing must be bounds-clamped to a defined value (0), not read
// out-of-range memory.
//
// Before the fix, the native ListGet lower emitted a raw `load [base + idx*8 + 16]` with no bounds
// check. A negative index read the list's `cap` word (e.g. 4096) and an over-large index read past
// the allocation — undefined garbage. The interpreter yields Unit (null) for out-of-range; the
// documented native contract is "bounds-clamped -> 0". This pins that contract and that in-range
// reads are unchanged.
use easy_lang_frontends::{lang0001, ssa_native};

fn native(src: &str, tag: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let p = lang0001::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/bounds_{}_{}_{}.elf", tag, N.fetch_add(1, Ordering::Relaxed), std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(o.status.success(), "native crashed: {:?}", o.status);
    String::from_utf8_lossy(&o.stdout).lines().collect::<Vec<_>>().join(",")
}

#[test]
fn in_range_index_unchanged() {
    assert_eq!(native("fun main() { val xs = listOf(1,2,3)\nprintln(xs[0]); println(xs[1]); println(xs[2]) }", "in"), "1,2,3");
}

#[test]
fn out_of_range_index_yields_zero() {
    // 10 >= len(3): must be 0, never a wild value from beyond the allocation.
    assert_eq!(native("fun main() { val xs = listOf(1,2,3)\nprintln(xs[10]) }", "hi"), "0");
}

#[test]
fn negative_index_yields_zero() {
    // -1 used to read the cap word (4096); now clamped to 0.
    assert_eq!(native("fun main() { val xs = listOf(1,2,3)\nprintln(xs[0 - 1]) }", "neg"), "0");
}
