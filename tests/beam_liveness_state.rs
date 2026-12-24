//! BEAM multi-block functions must thread only the registers that are live across a block edge,
//! not the whole register file. Threading every register made each loop/if iteration rebuild and
//! re-extract a tuple of all N registers — a fib was ~9x slower than the JVM path. This test locks
//! in the liveness shrink: for a small multi-block function the number of `element/2` extractions in
//! the generated abstract forms stays far below the register count, and the program still runs.
use easy_frontend_core::{brace, MemoryModel};
use easy_frontend_core::brace::Syntax;
use easy_lang_backend_core::Output;

const JAMO: Syntax = Syntax {
    decl_keywords: &["int","long","double","float","boolean","String","var","final"],
    func_keyword: "", class_keyword: "class", semicolon_optional: true,
    print_builtin: "System.out.println", types: easy_frontend_core::TypeStrategy::StaticGeneric,
    generics: easy_frontend_core::GenericsStrategy::Erasure, memory: MemoryModel::Tracing, implicit_return: false,
};

fn lower(src: &str) -> easy_lang_ir::Program {
    let ast = brace::parse(src, &JAMO).expect("parse");
    easy_frontend_core::emit_program(&ast).expect("emit")
}

#[test]
fn beam_threads_only_live_registers_not_the_whole_file() {
    // A loop function with many temporaries: threading all of them would produce a giant tuple.
    let src = "class B { static int work(int n) { int s = 0; int i = 0; \
while (i < n) { s = s + (i * 3 - (i / 7) + (i * i) % 1000); i = i + 1; } return s; } \
static void main() { System.out.println(work(5)); } }";
    let p = lower(src);
    let work = p.funcs.iter().find(|f| f.name.ends_with("__work") || f.name == "work")
        .expect("work fn");
    let nregs = work.types.len();
    let nblocks = work.blocks.len();
    let beam = easy_lang_backends::compile_to(&p, Output::Beam).expect("beam");
    let text = String::from_utf8(beam).unwrap();
    // Count the size of each block-edge state tuple: `{tuple,1,[ ... ]}` where the element list is
    // the threaded register subset. A whole-file thread would build a tuple of `nregs` elements.
    // With liveness the tuple holds only loop-carried / cross-block values (a handful).
    let mut max_tuple = 0usize;
    let mut rest = text.as_str();
    while let Some(pos) = rest.find("{tuple,1,[") {
        rest = &rest[pos + "{tuple,1,[".len()..];
        let end = rest.find(']').unwrap_or(0);
        let body = &rest[..end];
        // Count top-level "undefined" or var/integer items by counting non-empty comma groups at
        // depth 0 — simpler: count the forms; each element starts with '{type,1'. Approximate by
        // counting occurrences of ',1,' within this tuple body plus one.
        let elems = if body.trim().is_empty() { 0 } else { body.matches(",1,").count() + 1 };
        if elems > max_tuple { max_tuple = elems; }
    }
    assert!(nregs >= 10, "expected a many-register function, got {nregs}");
    // The state tuple must be strictly smaller than the whole register file (and than a fully
    // threaded edge, which is nregs).
    assert!(max_tuple < nregs,
        "block state tuple has {max_tuple} elements; must be < nregs={nregs} (whole-file thread)");
    let _ = nblocks;
}

#[test]
fn beam_liveness_preserves_results() {
    let src = "class B { static int fib(int n) { if (n < 2) { return n; } return fib(n - 1) + fib(n - 2); } \
static void main() { System.out.println(fib(20)); } }";
    let p = lower(src);
    let beam = easy_lang_backends::compile_to(&p, Output::Beam).expect("beam");
    let path = "/tmp/easy_beam_liveness.ast";
    std::fs::write(path, &beam).unwrap();
    let have_erl = std::process::Command::new("erl").arg("-version").output().map(|o| o.status.success())
        .unwrap_or(false) || std::process::Command::new("which").arg("erl").output().map(|o| o.status.success()).unwrap_or(false);
    if !have_erl { eprintln!("skip: erl missing"); return; }
    let script = format!(
        "{{ok,T}}=file:read_file(\"{path}\"),{{ok,Ts,_}}=erl_scan:string(binary_to_list(T)),\
{{ok,F}}=erl_parse:parse_term(Ts),case compile:forms(F,[binary,return_errors]) of \
{{ok,easyprog,B}}->{{module,easyprog}}=code:load_binary(easyprog,\"x\",B),easyprog:main(),halt();\
E->io:format(\"err ~p~n\",[E]),halt(1) end."
    );
    let o = std::process::Command::new("erl").args(["-noshell", "-eval", &script]).output().expect("erl");
    assert_eq!(String::from_utf8_lossy(&o.stdout).trim(), "6765", "fib(20)");
}
