// Sylth: a list's ELEMENT type is tracked, so `xs[0].v` on a `[Class]` / `[Struct]` list resolves the
// element's fields.
//
// `Kind::List` carried no element type, so `Expr::Index` always yielded `Kind::Int`; `xs[0].v` then
// failed ("no field `v` on type Int") and (in lowering) read the field via the wrong path. The list kind
// now carries an element tag (`Kind::List(tag)`, tag: 0=Int, 1=Bool, 2=Str, 3=Class, 4=Struct), the
// checker propagates it from the annotated list type / list literals / `split` (a str-list), and both the
// checker (`Expr::Index` -> element kind) and lowering (`K::List` -> element `K`) use it.
use easy_lang_frontends::{lang0003, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/sylth_elem_{}_{}_{}.elf_", tag, n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn class_list_element_field_access() {
    let src = "class Item { var v: Int; }\nfunc main() { var a: Item = Item(); a.v = 5; var b: Item = Item(); b.v = 6; var xs: [Item] = [a, b]; print(xs[0].v); print(xs[1].v); }";
    assert!(lang0003::check(src).is_ok());
    assert_eq!(lang0003::run(src).unwrap()[0..2].to_vec(), vec!["5", "6"]);
    assert_eq!(native(src, "class"), "5,6");
}

#[test]
fn struct_list_element_field_access() {
    let src = "struct P { var x: Int; var y: Int; }\nfunc main() { var p: P = P(); p.x = 3; p.y = 4; var xs: [P] = [p]; print(xs[0].x); }";
    assert!(lang0003::check(src).is_ok());
    assert_eq!(native(src, "struct"), "3");
}

#[test]
fn struct_list_element_into_var() {
    let src = "struct P { var x: Int; }\nfunc main() { var p: P = P(); p.x = 9; var xs: [P] = [p]; var q: P = xs[0]; print(q.x); }";
    assert_eq!(native(src, "into"), "9");
}

#[test]
fn class_list_element_from_named_call_result() {
    // A class returned from a function, stored through a named local, then placed in a list — its
    // field resolves. (Returning a class transfers ownership; the caller's binding then owns it.)
    let src = "class Item { var v: Int; }\nfunc mk() -> Item { var a: Item = Item(); a.v = 7; return a; }\nfunc main() { var a: Item = mk(); var xs: [Item] = [a]; print(xs[0].v); }";
    assert_eq!(lang0003::run(src).unwrap()[0], "7");
    assert_eq!(native(src, "named"), "7");
}

#[test]
fn split_str_list_element_still_prints() {
    // The element tag also makes a `[Str]` (from split) print/type its elements correctly.
    let src = "func main() { let xs: [Str] = \"a,b\".split(\",\"); print(xs.len()); print(xs[0]); }";
    assert!(lang0003::check(src).is_ok());
    assert_eq!(native(src, "split"), "2,a");
}

#[test]
fn inline_call_result_element_no_leak() {
    // A list literal whose element is a FRESH call result (`[mk()]`) owns that element's +1; the
    // element is hoisted into a hidden local released at function exit, so it neither leaks nor dies
    // before the field read. Previously this left `live=1`.
    let src = "class Item { var v: Int; }\nfunc mk() -> Item { var a: Item = Item(); a.v = 7; return a; }\nfunc main() { var xs: [Item] = [mk()]; print(xs[0].v); }";
    let out = lang0003::run(src).unwrap();
    assert_eq!(out[0], "7");
    assert_eq!(out.last().map(|s| s.as_str()), Some("live=0"), "inline call-result element must not leak");
    assert_eq!(native(src, "inline"), "7");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
