// Gorn: string `hasPrefix`/`hasSuffix` and list `avg`.
//
// `"hello".hasPrefix("he")` / `hasSuffix` were unknown methods; they map to the existing
// StartsWith/EndsWith builtins (also exposed as startsWith/endsWith). `xs.avg()` was unknown; it is
// sum/len (integer division, matching the family's integer-first arithmetic).
use easy_lang_compiler::{mini_ssa, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn interp(src: &str) -> Vec<String> {
    let p = mini_ssa::golike_with_std(src).expect("gorn lower");
    ssa::Interp::run_program(&p).expect("run")
}

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = mini_ssa::golike_with_std(src).expect("gorn lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/gorn_prefavg_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn has_prefix_suffix() {
    let src = "func main() { print(\"hello\".hasPrefix(\"he\")); print(\"hello\".hasPrefix(\"x\")); print(\"hello\".hasSuffix(\"lo\")) }";
    assert_eq!(interp(src), vec!["true", "false", "true"]);
    assert_eq!(native(src, "prefix"), "1,0,1");
}

#[test]
fn avg_mean() {
    let src = "func main() { let xs = [2,4,6]\nprint(xs.avg()) }";
    assert_eq!(interp(src), vec!["4"]);
    assert_eq!(native(src, "avg"), "4");
}

#[test]
fn avg_integer_division() {
    // (1+2)/2 = 1 (integer division)
    assert_eq!(native("func main() { let xs = [1,2]\nprint(xs.avg()) }", "floor"), "1");
}
