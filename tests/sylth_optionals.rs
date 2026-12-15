// Sylth (lang0003) Swift optionality + closure shorthand.
//
//  - `nil` + `T?` optionals (`Int?` erases to the base kind; nil is the SSA null value).
//  - `if let x = opt { } else { }` — bind x on the non-nil path.
//  - `guard let x = opt else { E }; REST` — REST runs only when opt is non-nil.
//  - `$0`/`$1` shorthand closures: `xs.map { $0 * 2 }`, `xs.reduce(0) { $0 + $1 }`.
// All interp==native.
use easy_lang_frontends::{lang0003, ssa, ssa_native};

fn interp(src: &str) -> String { let p = lang0003::lower_ssa(src).expect("lower"); ssa::Interp::run_program(&p).expect("run").join(",") }
fn native(src: &str, t: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering}; static N: AtomicUsize = AtomicUsize::new(0);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/syopt_{}_{}_{}.elf", t, N.fetch_add(1, Ordering::Relaxed), std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(o.status.success());
    String::from_utf8_lossy(&o.stdout).lines().collect::<Vec<_>>().join(",")
}
fn norm(x: &str) -> String { x.split(',').filter(|t| *t != "deinit" && !t.starts_with("live=")).map(|t| match t.trim() {"true"=>"1","false"=>"0",o=>o}).collect::<Vec<_>>().join(",") }

#[test]
fn nil_comparison() {
    let src = "func main() { let o: Int? = nil; print(o == nil); let x: Int? = 5; print(x == nil); }";
    assert_eq!(norm(&interp(src)), "1,0");
    assert_eq!(norm(&native(src, "n")), "1,0");
}

#[test]
fn if_let_some_and_none() {
    let src = "func main() { let o: Int? = 5; if let x = o { print(x + 1); } else { print(0); } let p: Int? = nil; if let y = p { print(y); } else { print(77); } }";
    assert_eq!(interp(src), "6,77");
    assert_eq!(native(src, "if"), "6,77");
}

#[test]
fn guard_let() {
    let src = "func classify(o: Int?) -> Int { guard let x = o else { return 0; }; return x * 2; }\nfunc main() { print(classify(5)); print(classify(nil)); }";
    assert_eq!(interp(src), "10,0");
    assert_eq!(native(src, "g"), "10,0");
}

#[test]
fn dollar_shorthand_closures() {
    let src = "func main() { let xs: [Int] = [1,2,3]; print(xs.map { $0 * 2 }.reduce(0) { $0 + $1 }); }";
    assert_eq!(interp(src), "12");
    assert_eq!(native(src, "d"), "12");
}
