//! MIR->native string printing (NUL-terminated string globals + PrintStr/StrLenBytes).
use easy_lang_ir::*;
#[test]
fn mir_native_print_str() {
    let p = {
        let mut b = FnBuilder::new("main", &[]);
        let s = b.const_str("hello, MIR");
        b.print(s);
        let z = b.const_i64(0); b.ret(z);
        let mut pb = ProgramBuilder::new(); pb.add(b.finish()); pb.build().unwrap()
    };
    let m = easy_lang_mir::lower_program(&p).unwrap();
    easy_lang_mir::verify_program(&m).unwrap();
    let m = easy_lang_mir::optimize(m);
    let elf = easy_lang_backends::mir_native::compile_program_elf(&m).unwrap();
    std::fs::write("/tmp/strtest.elf", &elf).unwrap();
    let _ = std::process::Command::new("chmod").arg("+x").arg("/tmp/strtest.elf").status();
    let o = std::process::Command::new("/tmp/strtest.elf").output().unwrap();
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "hello, MIR");
}
