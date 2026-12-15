// Params from each reference language that our counterpart now matches.
//
//  - Rust (Ruven): `impl Type { fn m(&self, ..) }` blocks -> methods callable as `x.m(..)`.
//  - Swift (Sylth): `xs.append(v)` (alias of push).
// Both were "unexpected at top level: impl" / "unknown method append" before.
use easy_lang_frontends::{lang0002, lang0003, ssa, ssa_native};

fn interp2(src: &str) -> String { let p = lang0002::lower_ssa(src).expect("lower"); ssa::Interp::run_program(&p).expect("run").join(",") }
fn native2(src: &str, t: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering}; static N: AtomicUsize = AtomicUsize::new(0);
    let p = lang0002::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/rm_{}_{}_{}.elf", t, N.fetch_add(1, Ordering::Relaxed), std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(o.status.success());
    String::from_utf8_lossy(&o.stdout).lines().collect::<Vec<_>>().join(",")
}
fn interp3(src: &str) -> String { let p = lang0003::lower_ssa(src).expect("lower"); ssa::Interp::run_program(&p).expect("run").join(",") }
fn native3(src: &str, t: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering}; static N: AtomicUsize = AtomicUsize::new(0);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/sy3_{}_{}_{}.elf", t, N.fetch_add(1, Ordering::Relaxed), std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(o.status.success());
    String::from_utf8_lossy(&o.stdout).lines().collect::<Vec<_>>().join(",")
}

const IMPL: &str = "struct P { x: i64, y: i64 }\n\
impl P {\n\
  fn sum(&self) -> i64 { return self.x + self.y; }\n\
  fn scaled(&self, k: i64) -> i64 { return self.sum() * k; }\n\
}\n\
fn main() {\n\
  let p: P = P { x: 3, y: 4 };\n\
  print(p.sum());\n\
  print(p.scaled(10));\n\
}";

#[test]
fn ruven_impl_methods() {
    assert_eq!(interp2(IMPL), "7,70");
    assert_eq!(native2(IMPL, "impl"), "7,70");
}

#[test]
fn sylth_array_append() {
    let src = "func main() { var xs: [Int] = [1]; xs.append(2); xs.append(3); print(xs.count); }";
    assert_eq!(interp3(src), "3");
    assert_eq!(native3(src, "app"), "3");
}
