// Sylth (lang0003) enums with associated values + `switch` deconstruction.
//
// Previously `enum E { case A(Int) }`, `.A(x)` cases, and `Shape.Circle(5)` all failed. Now:
//   - `enum E { case A, case B(Int), case C(Int, Int) }` parses (registered as a struct with
//     fields __tag/__variant/p0..pN so field reads reuse existing machinery);
//   - `E.Variant(args)` builds the record;
//   - `switch v { case .Variant(let x): ... }` matches on __tag and binds x = v.p0.
// Verified interp == native.
use easy_lang_frontends::{lang0003, ssa, ssa_native};

fn interp(src: &str) -> String {
    let p = lang0003::lower_ssa(src).expect("lower");
    ssa::Interp::run_program(&p).expect("interp").join(",")
}
fn native(src: &str, tag: &str) -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let p = lang0003::lower_ssa(src).expect("lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/syen_{}_{}_{}.elf", tag, N.fetch_add(1, Ordering::Relaxed), std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(o.status.success(), "native crashed: {:?}", o.status);
    String::from_utf8_lossy(&o.stdout).lines().collect::<Vec<_>>().join(",")
}

const SHAPES: &str = "enum Shape {\n\
  case Circle(Int)\n\
  case Square(Int)\n\
  case Point\n\
}\n\
func area(s: Shape) -> Int {\n\
  switch s {\n\
  case .Circle(let r):\n\
    return r * r * 3;\n\
  case .Square(let w):\n\
    return w * w;\n\
  case .Point:\n\
    return 0;\n\
  }\n\
  return 99;\n\
}\n\
func main() {\n\
  print(area(Shape.Circle(2)));\n\
  print(area(Shape.Square(5)));\n\
  print(area(Shape.Point));\n\
}";

#[test]
fn enum_switch_payload() {
    assert_eq!(interp(SHAPES), "12,25,0");
    assert_eq!(native(SHAPES, "shapes"), "12,25,0");
}

#[test]
fn enum_case_tag_ordinal() {
    let src = "enum Color { case Red\n case Green\n case Blue }\nfunc main() { let c: Color = Color.Blue; print(c.__tag); }";
    assert_eq!(interp(src), "2");
    assert_eq!(native(src, "ord"), "2");
}
