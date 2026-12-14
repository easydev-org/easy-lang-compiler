// Gorn (Go-like) user-defined structs on the SSA path (previously rejected as "use the Flint
// backend"): declaration, `let p: Point;` + field set/read, struct literals `Point{x:3,y:4}`, and
// `ref` struct parameters. Lowered to SSA records (new_rec/field_get/field_set in a ref cell).
// Verified on the interpreter and native AOT.
use easy_lang_compiler::{lang0004, ssa, ssa_native};

fn interp(src: &str) -> Vec<String> {
    let p = lang0004::to_ssa(src).expect("gorn lower");
    ssa::Interp::run_program(&p).expect("run")
}

fn native(src: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0004::to_ssa(src).expect("gorn lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/gorn_struct_{}_{}.elf_", n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn struct_decl_set_read_fields() {
    let src = "struct Point { x: i64, y: i64 }\nfunc main() { let p: Point\n p.x = 3\n p.y = 4\n print(p.x + p.y) }";
    assert_eq!(interp(src), vec!["7"]);
    assert_eq!(native(src), "7");
}

#[test]
fn struct_literal() {
    let src = "struct Point { x: i64, y: i64 }\nfunc main() { let p = Point{x: 3, y: 4}; print(p.x + p.y) }";
    assert_eq!(interp(src), vec!["7"]);
    assert_eq!(native(src), "7");
}

#[test]
fn struct_field_mutation() {
    let src = "struct P { v: i64 }\nfunc main() { let p = P{v: 1}; p.v = p.v + 10; print(p.v) }";
    assert_eq!(interp(src), vec!["11"]);
    assert_eq!(native(src), "11");
}

#[test]
fn struct_ref_param_function() {
    // pass a struct to a function whose param is `ref Point`, summing fields inside
    let src = "struct Point { x: i64, y: i64 }\nfunc sum(p: ref Point) -> i64 { return p.x + p.y }\nfunc main() { let p = Point{x: 20, y: 22}; print(sum(p)) }";
    assert_eq!(interp(src), vec!["42"]);
    assert_eq!(native(src), "42");
}

#[test]
fn full_struct_example() {
    // the shipped example: structs + a ref-param function, both if-checks must pass -> ok == 3
    let src = std::fs::read_to_string("examples/basalt_structs.bas").unwrap()
        .replace("return ok", "print(ok)\n  return ok");
    assert_eq!(interp(&src), vec!["3"]);
    assert_eq!(native(&src), "3");
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
