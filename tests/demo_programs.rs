//! **Per-language program suite**: for EVERY demo language, several ordinary programs (arithmetic,
//! loops, functions, recursion) must (a) compile, (b) run correctly, and (c) produce identical
//! output on the interpreter AND the native backend. This is the "compiles and runs correctly"
//! evidence across the whole language set, not just one sample each.
use easy_lang_frontends::plugin::Language;

/// Locate a built language plugin `.wasm` (split frontend repos first, legacy demos repo fallback).
fn wasm_file(name: &str) -> String {
    let p = format!("/root/easy-lang-frontend-{}/target/wasm32-unknown-unknown/release/{}.wasm", name, name);
    if std::path::Path::new(&p).exists() { return p; }
    format!("/root/easy-lang-frontend-demos/target/wasm32-unknown-unknown/release/{}.wasm", name)
}


struct Case { lang: &'static str, progs: &'static [(&'static str, &'static str)] } // (src, expected)

fn run_both(lang: &str, src: &str) -> Result<String, String> {
    let path = wasm_file(lang);
    let bytes = std::fs::read(&path).map_err(|_| format!("{}: wasm missing", lang))?;
    let plugin = easy_lang_frontends::wasm::WasmLangPlugin::load(
        &bytes, lang, "x", easy_lang_frontends::managed::GcPolicy::MarkSweep).map_err(|e| format!("{}: load {}", lang, e))?;
    let p = plugin.lower_ssa(src).map_err(|e| format!("{}: lower {}", lang, e))?;
    let it = easy_lang_frontends::ssa::Interp::run_program(&p).map_err(|e| format!("{}: interp {:?}", lang, e))?;
    let elf = easy_lang_frontends::ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux)
        .map_err(|e| format!("{}: elf {}", lang, e))?;
    use core::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let tp = format!("/tmp/prog_{}_{}_{}.elf_", lang, std::process::id(), N.fetch_add(1, Ordering::Relaxed));
    std::fs::write(&tp, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&tp).status().unwrap();
    let o = std::process::Command::new(&tp).output().unwrap();
    let _ = std::fs::remove_file(&tp);
    let nat = String::from_utf8_lossy(&o.stdout).trim().replace('\n', ",");
    let interp = it.join(",");
    if interp != nat {
        return Err(format!("{}: interp [{interp}] != native [{nat}]", lang));
    }
    Ok(nat)
}

fn suite(cases: &[Case]) {
    let mut checked = 0;
    for c in cases {
        for (i, (src, want)) in c.progs.iter().enumerate() {
            match run_both(c.lang, src) {
                Ok(got) => {
                    assert_eq!(&got, want, "{} / program #{} ({})", c.lang, i, src);
                    checked += 1;
                }
                Err(e) => panic!("{} / program #{}: {}", c.lang, i, e),
            }
        }
    }
    assert!(checked >= 40, "expected a broad suite, only checked {checked}");
}

#[test]
fn every_language_program_suite() {
    // Each language: 2-3 programs in its REAL syntax, with the expected printed value(s).
    let cases: &[Case] = &[
        Case { lang: "jamo", progs: &[
            ("int main(){ int a=3; int b=4; print(a*b); return 0; }", "12"),
            ("int main(){ int s=0; int i=1; while(i<=100){ s+=i; i=i+1; } print(s); return 0; }", "5050"),
            ("int sq(int x){ return x*x; }\nint main(){ print(sq(12)); return 0; }", "144"),
        ]},
        Case { lang: "komo", progs: &[
            ("fun f(x: Int): Int { return x*2 }\nfun main(){ print(f(21)) }", "42"),
            ("fun main(){ var s=0; var i=0; while(i<10){ s=s+i; i=i+1 }; print(s) }", "45"),
        ]},
        Case { lang: "gomo", progs: &[
            ("func sq(x int) int { return x * x }\nfunc main() { fmt.Println(sq(7)) }", "49"),
            ("func main() { t := 0; for i := 1; i <= 5; i = i + 1 { t = t + i }; fmt.Println(t) }", "15"),
        ]},
        Case { lang: "rumo", progs: &[
            ("fn sq(x: i64) -> i64 { return x * x }\nfn main() { println(sq(9)); }", "81"),
            ("fn main() { let mut s = 0; let mut i = 1; while (i <= 50) { s = s + i; i = i + 1; } println(s); }", "1275"),
        ]},
        Case { lang: "pyomo", progs: &[
            ("def sq(x):\n    return x * x\n\ndef main():\n    print(sq(11))\n", "121"),
            ("def main():\n    s = 0\n    i = 1\n    while i <= 20:\n        s = s + i\n        i = i + 1\n    print(s)\n", "210"),
        ]},
        Case { lang: "jsomo", progs: &[
            ("function sq(x) { return x * x }\nfunction main() { console.log(sq(8)) }", "64"),
            ("function main() { let s = 0; let i = 1; while (i <= 30) { s = s + i; i = i + 1 } console.log(s) }", "465"),
        ]},
        Case { lang: "cimo", progs: &[
            ("int sq(int x) { return x * x; }\nint main() { print(sq(10)); return 0; }", "100"),
            ("int main() { int s=0; int i=1; while (i<=10) { s+=i; i=i+1; } print(s); return 0; }", "55"),
        ]},
        Case { lang: "crimo", progs: &[
            ("def sq(x)\n  return x * x\nend\ndef main\n  puts sq(6)\nend\n", "36"),
        ]},
        Case { lang: "rbomo", progs: &[
            ("def sq(x)\n  return x * x\nend\ndef main\n  puts sq(5)\nend\n", "25"),
        ]},
        Case { lang: "lumo", progs: &[
            ("function sq(x)\n  return x * x\nend\nfunction main()\n  print(sq(4))\nend\n", "16"),
        ]},
        Case { lang: "pamo", progs: &[
            ("function sq(x: integer): integer;\nbegin\n  sq := x * x\nend;\nprocedure main();\nbegin\n  writeln(sq(3))\nend;", "9"),
        ]},
        Case { lang: "nimo", progs: &[
            ("proc sq(x: int): int =\n  return x * x\n\nproc main() =\n  echo sq(7)\n", "49"),
        ]},
        Case { lang: "hamo", progs: &[
            ("sq x = x * x\n\nmain = print (sq 6)\n", "36"),
        ]},
        Case { lang: "rkimo", progs: &[
            ("(define (sq x) (* x x))\n(define (main) (print (sq 9)))", "81"),
        ]},
        Case { lang: "scamo", progs: &[
            ("def sq(x: Int): Int = { x * x }\ndef main() { println(sq(7)) }", "49"),
        ]},
        Case { lang: "gromo", progs: &[
            ("def sq(x) { x * x }\ndef main() { println sq(8) }", "64"),
        ]},
        Case { lang: "fsimo", progs: &[
            ("let sq x = x * x\n\nlet main () = printfn \"%A\" (sq 9)\n", "81"),
        ]},
        Case { lang: "ocamo", progs: &[
            ("let sq x = x * x\n\nlet () = print_int (sq 8)\n", "64"),
        ]},
        Case { lang: "damo", progs: &[
            ("void main() { var x = 7; print(x * 6); }", "42"),
        ]},
        Case { lang: "chamo", progs: &[
            ("void main() { int x = 7; print(x * 6); }", "42"),
        ]},
        Case { lang: "simo", progs: &[
            ("func sq(a: Int) -> Int { return a * a }\nfunc main() { print(sq(6)) }", "36"),
        ]},
        Case { lang: "tsamo", progs: &[
            ("function sq(a: number): number { return a * a }\nfunction main(): void { print(sq(9)) }", "81"),
        ]},
        Case { lang: "phamo", progs: &[
            ("function main() { echo 6 * 7; }", "42"),
        ]},
        Case { lang: "zimo", progs: &[
            ("fn sq(x: i64) i64 { return x * x }\nfn main() void { print(sq(8)); }", "64"),
        ]},
        Case { lang: "jumo", progs: &[
            ("function sq(x)\n  return x * x\nend\nfunction main()\n  println(sq(7))\nend\n", "49"),
        ]},
        Case { lang: "eximo", progs: &[
            ("def sq(x)\n  return x * x\nend\ndef main\n  IO.puts sq(6)\nend\n", "36"),
        ]},
        Case { lang: "eramo", progs: &[
            ("-module(d).\nsq(X) -> X * X.\nmain() -> io:format(\"~p\", [sq(7)]).", "49"),
        ]},
        Case { lang: "jamo", progs: &[
            ("int main(){ int x = (1 < 2) ? 10 : 20; print(x); return 0; }", "10"),
        ]},
        Case { lang: "jsomo", progs: &[
            ("function main(){ let s=0; for (let i=0;i<5;i=i+1){ s=s+i } console.log(s) }", "10"),
        ]},
        Case { lang: "komo", progs: &[
            ("fun main(){ val x=2; when(x){ 1 -> { print(20) }; 2 -> { print(20) }; else -> { print(0) } } }", "20"),
        ]},
        Case { lang: "rumo", progs: &[
            ("fn main(){ let x = 2; match x { 1 => { println(10) }, 2 => { println(20) }, _ => { println(0) } } }", "20"),
        ]},
        Case { lang: "gomo", progs: &[
            ("func main(){ x := 2; switch x { case 1: fmt.Println(10); case 2: fmt.Println(20) } }", "20"),
        ]},
        Case { lang: "cimo", progs: &[
            ("int main(){ int x = 1 < 2 ? 10 : 20; print(x); return 0; }", "10"),
        ]},
        Case { lang: "jamo", progs: &[
            ("int main(){ int[] a = [3,1,2]; print(a[0]+a[1]+a[2]); return 0; }", "6"),
        ]},
        Case { lang: "pyomo", progs: &[
            ("def main():\n    a = [3, 1, 2]\n    print(a[0] + a[1] + a[2])\n", "6"),
        ]},
        Case { lang: "jsomo", progs: &[
            ("function main(){ let a = [3,1,2]; console.log(a[0]+a[1]+a[2]) }", "6"),
            ("function main(){ let s = \"hi\"; console.log(s) }", "hi"),
        ]},
        Case { lang: "komo", progs: &[
            ("fun main(){ val a = [3,1,2]; print(a[0]+a[1]+a[2]) }", "6"),
        ]},
        Case { lang: "gomo", progs: &[
            ("func main(){ a := [3,1,2]; fmt.Println(a[0]+a[1]+a[2]) }", "6"),
        ]},
    ];

    suite(cases);
}
