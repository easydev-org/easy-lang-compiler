use easy_lang_frontends::lang0000_ssa;

#[test]
fn native_real_syscall() {
    // syscall.fl: mmap RW then munmap -> 0 (requires the real syscall trampoline)
    let src = std::fs::read_to_string("examples/syscall.fl").unwrap();
    let p = lang0000_ssa::lower_ssa(&src).unwrap();
    let elf = easy_lang_frontends::ssa_native::compile_program_elf(&p).unwrap();
    let dir = "/tmp/ssa_native_syscall";
    let _ = std::fs::create_dir_all(dir);
    let path = format!("{}/prog_{}.elf", dir, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(o.status.code(), Some(0), "mmap+munmap syscall returns 0");
}
