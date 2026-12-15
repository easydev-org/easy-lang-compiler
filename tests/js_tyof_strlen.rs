//! The JS backend had the same silent-wrong-answer bug as wasm for `TyOf` (it fell through to a
//! generic "unsupported" only at compile time while the *gate* said it could compile, because
//! `TyOf` was bucketed under `Feature::Strings`), and `StrLenBytes`/`StrCharCount` were not in its
//! supported-instruction whitelist. `TyOf` is now its own feature (`TypeTags`) and all three are
//! really implemented on JS. We execute the output with node.
use easy_lang_ir::{FnBuilder, ProgramBuilder};

fn have_node() -> bool {
    std::process::Command::new("node").arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}

fn program() -> easy_lang_ir::Program {
    let mut f = FnBuilder::new("main", &[]);
    let b = f.const_bool(true);
    let tb = f.ty_tag(b);
    f.print(tb); // 1
    let n = f.const_i64(42);
    let tn = f.ty_tag(n);
    f.print(tn); // 0
    let s = f.const_str("hello");
    let bl = f.str_len_bytes(s);
    f.print(bl); // 5
    let cc = f.str_char_count(s);
    f.print(cc); // 5
    let z = f.const_i64(0);
    f.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    pb.build().unwrap()
}

#[test]
fn js_tyof_and_string_len_match_interpreter() {
    let p = program();
    let want = easy_lang_frontends::ssa::Interp::run_program(&p).expect("run");
    assert_eq!(want, ["1", "0", "5", "5"].iter().map(|s| s.to_string()).collect::<Vec<_>>());
    let bytes = easy_lang_backends::compile_to(&p, easy_lang_backend_core::Output::Js)
        .expect("js compile");
    if !have_node() {
        eprintln!("skip: node unavailable");
        return;
    }
    let path = format!("/tmp/js_tyof_{}.js", std::process::id());
    std::fs::write(&path, &bytes).unwrap();
    let o = std::process::Command::new("node").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    let got: Vec<String> = String::from_utf8_lossy(&o.stdout)
        .lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect();
    assert_eq!(got, want, "node stdout must equal the interpreter");
}
