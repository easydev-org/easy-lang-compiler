use easy_lang_frontends::lang0000_ssa;

fn run_native(src: &str) -> Vec<String> {
    let p = lang0000_ssa::lower_ssa(src).unwrap();
    let elf = easy_lang_frontends::ssa_native::compile_program_elf(&p).unwrap();
    let dir = "/tmp/lang0000_ssa_native";
    let _ = std::fs::create_dir_all(dir);
    let path = format!("{}/prog_{}.elf", dir, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(o.status.code(), Some(0), "program exits cleanly: {:?}", o.status);
    String::from_utf8_lossy(&o.stdout).lines().map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
}

#[test]
fn flint_ssa_native_runs() {
    assert_eq!(run_native("fn main() -> i64 { let s = 0; let i = 1; while i <= 5 { s = s + i; i = i + 1; } return s; }"), vec!["15"]);
    assert_eq!(run_native("fn sq(x: i64) -> i64 { return x * x; } fn main() -> i64 { print(sq(7)); return 0; }"), vec!["49"]);
}
