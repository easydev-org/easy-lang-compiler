use easy_lang_frontends::spinel;

fn run_native(src: &str) -> Vec<String> {
    let p = spinel::lower_ssa(src).expect("lower");
    let elf = easy_lang_frontends::ssa_native::compile_program_elf(&p).expect("native");
    let dir = "/tmp/ssa_native_rec";
    let _ = std::fs::create_dir_all(dir);
    let path = format!("{}/prog_{}.elf", dir, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(o.status.code(), Some(0));
    String::from_utf8_lossy(&o.stdout).lines().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
}

#[test]
fn native_recursion_fib_10_is_55() {
    let src = "fn fib(n: Int) -> Int {\nif n < 2 { return n }\nreturn fib(n - 1) + fib(n - 2)\n}\nfn main() -> Int {\nprintln(fib(10))\nreturn 0\n}";
    assert_eq!(run_native(src), vec!["55"], "native recursion must compute fib(10)=55");
}

#[test]
fn native_call_sq() {
    let src = "fn sq(x: Int) -> Int {\nreturn x * x\n}\nfn main() -> Int {\nprintln(sq(7))\nreturn 0\n}";
    assert_eq!(run_native(src), vec!["49"]);
}
