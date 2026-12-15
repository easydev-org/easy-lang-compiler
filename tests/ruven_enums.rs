// Ruven (lang0002) enums with typed payloads + `match` deconstruction.
//
// Previously `enum E { A(i64) }`, `E::A(5)`, and `match v { E::A(x) => .. }` all failed to parse
// ("unexpected at top level: enum"). Now an enum value is a record `{__tag, __variant, p0, ..}`;
// `E::A(x)` matches by tag and binds `x = payload p0`. Verified interp == native.
use easy_lang_frontends::{lang0002, ssa, ssa_native};

fn interp(src: &str) -> String {
    let p = lang0002::lower_ssa(src).expect("lower");
    ssa::Interp::run_program(&p).expect("interp").join(",")
}
fn native(src: &str, tag: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let p = lang0002::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/rvenum_{}_{}_{}.elf", tag, N.fetch_add(1, Ordering::Relaxed), std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(o.status.success(), "native crashed: {:?}", o.status);
    String::from_utf8_lossy(&o.stdout).lines().collect::<Vec<_>>().join(",")
}

const SHAPES: &str = "enum Shape { Circle(i64), Square(i64), Point }\n\
fn area(s: Shape) -> i64 {\n\
  match s {\n\
    Shape::Circle(r) => { return r * r * 3; },\n\
    Shape::Square(w) => { return w * w; },\n\
    Shape::Point => { return 0; },\n\
  }\n\
}\n\
fn main() {\n\
  print(area(Shape::Circle(2)));\n\
  print(area(Shape::Square(5)));\n\
  print(area(Shape::Point));\n\
}";

#[test]
fn enum_match_payload() {
    assert_eq!(interp(SHAPES), "12,25,0");
    assert_eq!(native(SHAPES, "shapes"), "12,25,0");
}

#[test]
fn enum_unit_variant_only() {
    let src = "enum Color { Red, Green, Blue }\nfn code(c: Color) -> i64 { match c { Color::Red => { return 1; }, Color::Green => { return 2; }, Color::Blue => { return 3; } } }\nfn main() { print(code(Color::Green)); }";
    assert_eq!(interp(src), "2");
    assert_eq!(native(src, "color"), "2");
}

#[test]
fn enum_two_field_payload() {
    // A variant with two payload values; only the first is bound in the tested pattern.
    let src = "enum Pair { Both(i64, i64), One(i64) }\nfn first(p: Pair) -> i64 { match p { Pair::Both(a, b) => { return a + b; }, Pair::One(x) => { return x; } } }\nfn main() { print(first(Pair::Both(3, 4))); print(first(Pair::One(9))); }";
    assert_eq!(interp(src), "7,9");
    assert_eq!(native(src, "pair"), "7,9");
}
