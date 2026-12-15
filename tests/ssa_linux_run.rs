use easy_lang_frontends::{lang0000_ssa, ssa_native};
fn run_linux(src: &str) -> i32 {
    let p = lang0000_ssa::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/ssa_{}.elf_", uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    std::process::Command::new(&path).status().unwrap().code().unwrap_or(-1)
}
#[test]
fn ssa_linux_syscall() { assert_eq!(run_linux(&std::fs::read_to_string("examples/syscall.fl").unwrap()), 0); }


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
