// Faleth: fixed-array PARAMETERS are indexable, across a module boundary too.
//
// `fn sum3(xs: ref [i64; 3]) -> i64 { return xs[0] + xs[1] + xs[2]; }` failed to lower with
// "index on unknown `xs`": a fixed-array parameter was `define`d as a scalar but never registered as
// an aggregate, so `xs[i]` could not resolve its base. Array-typed parameters are now registered in
// the aggregate table (Kind::Array with the known length), so element access works.
use easy_lang_frontends::{compile_source_with_modules, lang0000_ssa, ssa, ssa_native};
use easy_elf::Target;

fn interp_ret(src: &str) -> Result<i64, String> {
    let p = lang0000_ssa::lower_ssa(src).map_err(|e| format!("{e}"))?;
    ssa::Interp::run_program_ret(&p).map(|(_o, r)| r).map_err(|e| format!("{e}"))
}

fn native(src: &str, tag: &str) -> i32 {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0000_ssa::lower_ssa(src).expect("faleth lower");
    let elf = ssa_native::compile_program_elf_for(&p, Target::Linux).expect("elf");
    let path = format!("/tmp/faleth_arrparam_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    out.status.code().unwrap_or(-1)
}

fn run_mod(src: &str, mods: &[(&str, &str)]) -> i32 {
    let sources: Vec<(String, String)> = mods.iter().map(|(a, b)| ((*a).to_string(), (*b).to_string())).collect();
    let elf = compile_source_with_modules(src, &sources, Target::Linux).expect("compile");
    let path = format!("/tmp/faleth_arrparam_mod_{}_{}.elf", std::process::id(), elf.len());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let st = std::process::Command::new("timeout").arg("5").arg(&path).status().unwrap();
    let _ = std::fs::remove_file(&path);
    st.code().unwrap_or(-1)
}

const SRC: &str = "fn sum3(xs: ref [i64; 3]) -> i64 { return xs[0] + xs[1] + xs[2]; }\n\
fn main() -> i64 { let a: [i64; 3]; a[0] = 10; a[1] = 20; a[2] = 12; return sum3(a); }";

#[test]
fn array_param_index_interp() {
    assert_eq!(interp_ret(SRC).unwrap(), 42);
}

#[test]
fn array_param_index_native() {
    assert_eq!(native(SRC, "local"), 42);
}

#[test]
fn array_param_across_module() {
    let main = "fn main() -> i64 { let a: [i64; 3]; a[0] = 10; a[1] = 20; a[2] = 12; return lib.sum3(a); }";
    let lib = "export fn sum3(xs: ref [i64; 3]) -> i64 { return xs[0] + xs[1] + xs[2]; }\n";
    assert_eq!(run_mod(main, &[("lib", lib)]), 42);
}
