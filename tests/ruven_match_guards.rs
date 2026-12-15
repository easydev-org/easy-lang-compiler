// Ruven (lang0002) match guards `PAT if COND =>` and binding patterns `x if .. =>`.
// Rust's guard form previously failed ("expected `=>`, got `if`"). Now a bare identifier pattern
// `x` binds the whole subject, and the optional `if COND` guard refines the match: the arm is taken
// only when the guard holds; otherwise fall-through to the next arm. interp==native.
use easy_lang_frontends::{lang0002, ssa, ssa_native};

fn interp(src: &str) -> String { let p = lang0002::lower_ssa(src).expect("lower"); ssa::Interp::run_program(&p).expect("run").join(",") }
fn native(src: &str, t: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering}; static N: AtomicUsize = AtomicUsize::new(0);
    let p = lang0002::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/mg_{}_{}_{}.elf", t, N.fetch_add(1, Ordering::Relaxed), std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(o.status.success());
    String::from_utf8_lossy(&o.stdout).lines().collect::<Vec<_>>().join(",")
}

const CLASSIFY: &str = "fn classify(n: i64) -> str {\n\
  match n {\n\
    x if x > 100 => { return \"big\"; }\n\
    x if x > 10 => { return \"medium\"; }\n\
    0 => { return \"zero\"; }\n\
    _ => { return \"small\"; }\n\
  }\n\
}\n\
fn main() {\n\
  print(classify(200)); print(classify(50)); print(classify(0)); print(classify(3));\n\
}";

#[test]
fn match_guards() {
    assert_eq!(interp(CLASSIFY), "big,medium,zero,small");
    assert_eq!(native(CLASSIFY, "g"), "big,medium,zero,small");
}
