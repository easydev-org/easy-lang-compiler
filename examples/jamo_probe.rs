use demos_core::{brace, MemoryModel};
use demos_core::brace::Syntax;
use easy_lang_backends::compile_to;
use easy_lang_backend_core::Output;
const JAMO: Syntax = Syntax {
    decl_keywords: &["int","long","double","float","boolean","String","var","final"],
    func_keyword: "", class_keyword: "class", semicolon_optional: true,
    print_builtin: "System.out.println", types: demos_core::TypeStrategy::StaticGeneric,
    generics: demos_core::GenericsStrategy::Erasure, memory: MemoryModel::Tracing, implicit_return: false,
};
const CHAMO: Syntax = Syntax {
    decl_keywords: &["var","int","long","double","float","bool","string","let","const"],
    func_keyword: "", class_keyword: "class", semicolon_optional: false,
    print_builtin: "System.Console.WriteLine", types: demos_core::TypeStrategy::StaticGeneric,
    generics: demos_core::GenericsStrategy::Mono, memory: MemoryModel::Tracing, implicit_return: false,
};
fn main(){
    let a: Vec<String> = std::env::args().collect();
    let lang = a.get(1).map(|s|s.as_str()).unwrap_or("jamo");
    let path = a.get(2).expect("file");
    let outname = a.get(3).map(|s|s.as_str()).unwrap_or("native");
    let src = std::fs::read_to_string(path).unwrap();
    let syn = if lang=="chamo" { &CHAMO } else { &JAMO };
    let ast = match brace::parse(&src,syn){Ok(x)=>x,Err(e)=>{println!("PARSE-ERR {e}");return;}};
    let p = match demos_core::emit_program(&ast){Ok(x)=>x,Err(e)=>{println!("EMIT-ERR {e}");return;}};
    let out = match outname {"native"=>Output::Native,"jvm"=>Output::Jvm,"clr"=>Output::Clr,"beam"=>Output::Beam,"js"=>Output::Js,o=>{println!("bad {o}");return;}};
    match compile_to(&p,out){ Ok(b)=>{ let ext=match out{Output::Native=>"elf",Output::Jvm=>"j",Output::Clr=>"il",Output::Beam=>"ast",_=>"js"}; let f=format!("/tmp/jamo_out.{ext}"); std::fs::write(&f,&b).unwrap(); println!("OK {f} ({} bytes)",b.len()); }, Err(e)=>println!("COMPILE-ERR {e}") }
}
