// Faleth: fixed-array `[i64; N]` safety — bounds checking on the native AOT backend.
//
// The interpreter bounds-checks array access via the array's shape. The native AOT backend lowered
// `[i64; N]` to raw MemLoad/MemStore at `base + idx*8` with NO bounds check, so an out-of-range
// index read arbitrary memory (silently returning garbage) and an out-of-range write corrupted
// adjacent memory. Both are memory-safety holes. The frontend now threads the known length to
// `ArrOp::IndexBounded`/`SetBounded`, and native guards `1 <= idx <= N`: an OOB read yields 0 and an
// OOB write is a no-op. The interpreter still raises an explicit "index out of bounds" error.
use easy_lang_frontends::{lang0000_ssa, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn interp_ret(src: &str) -> Result<i64, String> {
    let p = lang0000_ssa::lower_ssa(src).map_err(|e| format!("{e}"))?;
    ssa::Interp::run_program_ret(&p).map(|(_o, r)| r).map_err(|e| format!("{e}"))
}

fn native(src: &str) -> (i32, String) {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0000_ssa::lower_ssa(src).expect("faleth lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/faleth_array_bounds_{}_{}.elf_", n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).to_string())
}

#[test]
fn in_bounds_runtime_index_reads_correctly_on_both_backends() {
    let src = "fn main() -> i64 { let a: [i64; 5]; let i = 0; while i < 5 { a[i] = i * i; i = i + 1; } return a[0] + a[1] + a[2] + a[3] + a[4]; }";
    assert_eq!(interp_ret(src).unwrap(), 30, "interpreter in-bounds sum");
    assert_eq!(native(src).0, 30, "native in-bounds sum");
}

#[test]
fn in_bounds_dynamic_index_reads_the_right_element() {
    let src = "fn main() -> i64 { let a: [i64; 3]; let n = 2; a[0]=1; a[1]=2; a[2]=30; return a[n]; }";
    assert_eq!(interp_ret(src).unwrap(), 30);
    assert_eq!(native(src).0, 30, "native dynamic in-bounds index");
}

#[test]
fn out_of_bounds_read_does_not_read_garbage_native() {
    // The interpreter rejects with an explicit error; native must not return garbage — it yields 0.
    let src = "fn main() -> i64 { let a: [i64; 3]; let n = 3; a[0]=1; a[1]=2; a[2]=3; return a[n]; }";
    assert!(interp_ret(src).is_err(), "interpreter rejects OOB read");
    assert_eq!(native(src).0, 0, "native OOB read is guarded to 0, not garbage");
}

#[test]
fn out_of_bounds_write_does_not_corrupt_memory_native() {
    // a[10] = 99 on a 3-element array must be a no-op; the valid elements stay 5+6+7 = 18.
    let src = "fn main() -> i64 { let a: [i64; 3]; a[0]=5; a[1]=6; a[2]=7; let n = 10; a[n] = 99; return a[0] + a[1] + a[2]; }";
    assert!(interp_ret(src).is_err(), "interpreter rejects OOB write");
    assert_eq!(native(src).0, 18, "native OOB write is a no-op (no memory corruption)");
}

#[test]
fn negative_index_is_rejected_on_both_backends() {
    let src = "fn main() -> i64 { let a: [i64; 3]; a[0] = 1; return a[0 - 1]; }";
    assert!(interp_ret(src).is_err(), "interpreter rejects negative index");
    assert_eq!(native(src).0, 0, "native negative index guarded (no crash, no OOB read)");
}

#[test]
fn element_read_is_a_value_copy_not_a_reference() {
    // `let x = a[1]; a[1] = 99;` -> x keeps its captured value (elements are values).
    let src = "fn main() -> i64 { let a: [i64; 3]; a[0] = 1; a[1] = 2; a[2] = 3; let x = a[1]; a[1] = 99; return x; }";
    assert_eq!(interp_ret(src).unwrap(), 2);
    assert_eq!(native(src).0, 2, "array element read is a copy on native too");
}

#[test]
fn writes_then_reads_roundtrip_through_loop_bounds() {
    // Fill and read with a runtime range [1,3): sum of a[1]+a[2] = 20+30 = 50.
    let src = "fn main() -> i64 { let a: [i64; 4]; a[0]=10; a[1]=20; a[2]=30; a[3]=40; let s=1; let e=3; let t=0; let i=s; while i < e { t = t + a[i]; i = i + 1; } return t; }";
    assert_eq!(interp_ret(src).unwrap(), 50);
    assert_eq!(native(src).0, 50);
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
