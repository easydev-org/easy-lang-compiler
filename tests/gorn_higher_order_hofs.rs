// Gorn: higher-order list methods `any` / `all` / `countIf`, and `fold` with the init BEFORE the
// lambda (Gorn/Kotlin form `fold(0, |a, b| a + b)`).
//
// Gorn's lambda HOFs use the pipeline form `|x| body` (a syntactic choice, not a defect). But
// `any`/`all`/`countIf` were missing entirely ("unknown method"), and `fold` only accepted the
// init AFTER the lambda (`fold(|a,b| .., 0)`), so the natural `fold(0, |a,b| ..)` mis-parsed
// ("`fold` needs a lambda |x| ..."). Both fixed here.
use easy_lang_compiler::{lang0005, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn interp(src: &str) -> Vec<String> {
    let p = lang0005::golike_with_std(src).expect("gorn lower");
    ssa::Interp::run_program(&p).expect("run")
}

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0005::golike_with_std(src).expect("gorn lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/gorn_hof_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn any_true_and_false() {
    assert_eq!(interp("func main() { let xs = [1,2,3]\nprint(xs.any(|x| x > 2)) }"), vec!["true"]);
    assert_eq!(native("func main() { let xs = [1,2,3]\nprint(xs.any(|x| x > 2)); print(xs.any(|x| x > 9)) }", "any"), "1,0");
}

#[test]
fn all_true_and_false() {
    assert_eq!(native("func main() { let xs = [1,2,3]\nprint(xs.all(|x| x > 0)); print(xs.all(|x| x > 1)) }", "all"), "1,0");
}

#[test]
fn fold_init_before_lambda() {
    assert_eq!(interp("func main() { let xs = [1,2,3]\nprint(xs.fold(0, |a, b| a + b)) }"), vec!["6"]);
    assert_eq!(native("func main() { let xs = [1,2,3,4]\nprint(xs.fold(100, |a, b| a + b)) }", "fold"), "110");
}

#[test]
fn count_if() {
    assert_eq!(interp("func main() { let xs = [1,2,3,4]\nprint(xs.countIf(|x| x % 2 == 0)) }"), vec!["2"]);
    assert_eq!(native("func main() { let xs = [1,2,3,4]\nprint(xs.countIf(|x| x % 2 == 0)) }", "count"), "2");
}
