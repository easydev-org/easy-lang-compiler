use easy_lang_frontends::plugin::Language;
fn run(name:&str, src:&str)->String{
    let path=format!("/root/easy-lang-frontend-demos/target/wasm32-unknown-unknown/release/{}.wasm",name);
    let bytes=match std::fs::read(&path){Ok(b)=>b,Err(_)=>return "no wasm".into()};
    let lang=match easy_lang_frontends::wasm::WasmLangPlugin::load(&bytes,name,"x",easy_lang_frontends::managed::GcPolicy::MarkSweep){Ok(l)=>l,Err(e)=>return format!("load {}",e)};
    match lang.lower_ssa(src){
        Ok(p)=>match easy_lang_frontends::ssa::Interp::run_program(&p){Ok(o)=>format!("OK {:?}",o),Err(e)=>format!("run {:?}",e)},
        Err(e)=>format!("REJECT {}",e),
    }
}
fn main(){
    let cases: &[(&str,&str)] = &[
      ("jamo", "class Main { public static void main() { int x = 5; System.out.println(x); } }"),
      ("komo", "fun add(a: Int, b: Int): Int { return a + b }\nfun main() { print(add(40, 2)) }"),
      ("gomo", "func add(a int, b int) int { return a + b }\nfunc main() { x := add(40, 2); print(x) }"),
      ("rumo", "fn add(a: i64, b: i64) -> i64 { return a + b }\nfn main() { let x = add(40, 2); println(x) }"),
      ("simo", "func add(a: Int, b: Int) -> Int { return a + b }\nfunc main() { print(add(40, 2)) }"),
      ("chamo", "class C { void Main() { int x = 5; System.Console.WriteLine(x); } }"),
      ("phamo", "function main() { $x = 5; echo $x; }"),
      ("zimo", "fn add(a: i64, b: i64) i64 { return a + b }\npub fn main() void { print(add(40, 2)); }"),
      ("scamo", "def add(a: Int, b: Int): Int = { a + b }\ndef main() { println(add(40, 2)) }"),
      ("crimo", "def add(a : Int32, b : Int32) : Int32\n  a + b\nend\ndef main\n  puts add(40, 2)\nend"),
      ("fsimo", "let add (a: int) (b: int) = a + b\nlet main () = printfn \"%A\" (add 40 2)"),
      ("ocamo", "let add a b = a + b\nlet () = print_int (add 40 2)"),
      ("gromo", "def add(a, b) { a + b }\ndef main() { println add(40, 2) }"),
      ("damo", "void main() { var x = 5; print(x); }"),
      ("tsamo", "function add(a: number, b: number): number { return a + b }\nfunction main(): void { print(add(40, 2)) }"),
      ("jsomo", "function add(a, b) { return a + b }\nfunction main() { console.log(add(40, 2)) }"),
    ];
    for (n,s) in cases { println!("{:8} {}", n, run(n,s)); }
}
