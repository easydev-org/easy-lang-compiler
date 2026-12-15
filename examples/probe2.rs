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
      ("gomo", "func add(a int, b int) int { return a + b }"),
      ("gomo", "func main() { x := 42; print(x) }"),
      ("gomo", "func main() { print(42) }"),
      ("jamo", "class Main { public static void main() { int x = 5; System.out.println(x); } }"),
      ("jamo", "int main() { int x = 5; System.out.println(x); }"),
      ("phamo", "function main() { echo 42; }"),
      ("phamo", "function main() { $x = 42; echo $x; }"),
      ("zimo", "pub fn main() void { print(42) }"),
      ("zimo", "fn main() void { print(42) }"),
      ("scamo", "def main() { println(42) }"),
      ("crimo", "def main\n  42\nend"),
      ("fsimo", "let main () = printfn \"42\""),
      ("ocamo", "let () = print_int 42"),
      ("gromo", "def main() { println 42 }"),
    ];
    for (n,s) in cases { println!("{:8} {:50} => {}", n, s, run(n,s)); }
}
