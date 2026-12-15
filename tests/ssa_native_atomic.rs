use easy_lang_frontends::{lang0000_ssa, ssa_native};
#[test]
fn flint_atomic_on_ssa_native() {
    let _p = format!("/tmp/at_native_{}.elf", uniq_tmp());
    let src = std::fs::read_to_string("examples/atomic.fl").unwrap();
    let p = lang0000_ssa::lower_ssa(&src).unwrap();
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).unwrap();
    std::fs::write(&_p, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&_p).status().unwrap();
    let st = std::process::Command::new(&_p).status().unwrap();
    assert_eq!(st.code(), Some(4), "atomic store/add/load/cas on SSA native = 4");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
