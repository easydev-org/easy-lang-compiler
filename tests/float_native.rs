// Real IEEE-754 float codegen in the native AOT backend (no external runtime).
//
// The IR now has `Inst::F64(reg, bits)`; a `Ty::F64` register holds the bit pattern as an i64 word,
// and the backend bitcasts to f64 for SSE arithmetic (`fadd/fmul/fsub/fdiv`), float comparisons
// (`fcmp`), and prints via a no_std fixed-point formatter. This is the "real float" gap from
// docs/ir-capability-matrix.md §2b-i — closed for the native backend.
use easy_lang_ir::{BinOp, FnBuilder, ProgramBuilder};

fn run(build: impl Fn(&mut FnBuilder)) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let mut f = FnBuilder::new("main", &[]);
    build(&mut f);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    let p = pb.build().unwrap();
    let elf = easy_lang_backends::ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).unwrap();
    let path = format!("/tmp/float_{}_{}.elf_", std::process::id(), n);
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn float_add_and_print() {
    // 3.5 + 1.25 = 4.75
    assert_eq!(run(|f| { let a = f.const_f64(3.5); let b = f.const_f64(1.25); let s = f.bin(BinOp::Add, a, b); f.print(s); }), "4.75");
}

#[test]
fn float_all_arithmetic() {
    assert_eq!(run(|f| { let a = f.const_f64(2.5); let b = f.const_f64(4.0); let s = f.bin(BinOp::Mul, a, b); f.print(s); }), "10.0");
    assert_eq!(run(|f| { let a = f.const_f64(7.0); let b = f.const_f64(2.0); let s = f.bin(BinOp::Div, a, b); f.print(s); }), "3.5");
    assert_eq!(run(|f| { let a = f.const_f64(10.25); let b = f.const_f64(0.5); let s = f.bin(BinOp::Sub, a, b); f.print(s); }), "9.75");
}

#[test]
fn float_negative_and_whole() {
    assert_eq!(run(|f| { let a = f.const_f64(-7.5); f.print(a); }), "-7.5");
    assert_eq!(run(|f| { let a = f.const_f64(3.0); f.print(a); }), "3.0");
}

#[test]
fn float_comparisons_return_bool() {
    assert_eq!(run(|f| { let a = f.const_f64(1.5); let b = f.const_f64(2.5); let c = f.bin(BinOp::Lt, a, b); f.print(c); }), "1");
    assert_eq!(run(|f| { let a = f.const_f64(1.5); let b = f.const_f64(2.5); let c = f.bin(BinOp::Gt, a, b); f.print(c); }), "0");
    assert_eq!(run(|f| { let a = f.const_f64(2.5); let b = f.const_f64(2.5); let c = f.bin(BinOp::Eq, a, b); f.print(c); }), "1");
}

#[test]
fn interpreter_agrees_with_native_on_floats() {
    // The interpreter carries SVal::Float and must agree with the AOT result.
    use easy_lang_frontends::ssa::Interp;
    let mut f = FnBuilder::new("main", &[]);
    let a = f.const_f64(3.5);
    let b = f.const_f64(1.25);
    let s = f.bin(BinOp::Add, a, b);
    f.print(s);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    let p = pb.build().unwrap();
    assert_eq!(Interp::run_program(&p).unwrap(), vec!["4.75".to_string()]);
}
