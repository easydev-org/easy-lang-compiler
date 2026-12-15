// Native map/dict literal construction must DEDUPLICATE repeated keys, exactly like the interpreter.
//
// `mapOf(3 to 18, 3 to 59)` / `{3: 18, 3: 59}` has ONE entry (the last value wins: 59), so `.size` /
// `.keys()` is 1. The interpreter did this, but the native backend's NewDict stored every pair
// blindly, so a literal with a repeated key counted TWO entries (wrong `.size`, wrong `.keys()`),
// even though lookup `m[3]` still returned the last value. Found by a randomized map/dict differential
// sweep (8/80 divergences).
//
// Fix (src/ssa_native.rs): NewDict now allocates an EMPTY dict (count=0) and inserts each pair
// through `emit_dict_insert` — the same dedup-by-key path DictSet uses (find key -> update; else
// append). So literal construction and incremental DictSet agree, and both match the interpreter.
// interp==native for duplicate and distinct keys, Kael and Gorn.
use easy_lang_frontends::{lang0001, lang0004, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn kael_interp(src: &str) -> Vec<String> {
    let p = lang0001::lower_ssa(src).expect("kael lower");
    ssa::Interp::run_program(&p).expect("run")
}
fn gorn_interp(src: &str) -> Vec<String> {
    let p = lang0004::to_ssa(src).expect("gorn lower");
    ssa::Interp::run_program(&p).expect("run")
}

fn native(prog: &ssa::Program, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let elf = ssa_native::compile_program_elf_for(prog, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/dict_dedup_{}_{}_{}.elf_", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(out.status.code(), Some(0), "native must exit cleanly");
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn kael_duplicate_keys_dedup() {
    let src = "fun main(){ val m = mapOf(3 to 18, 3 to 59)\nprintln(m.size); println(m[3]) }";
    assert_eq!(kael_interp(src), vec!["1", "59"]);
    let p = lang0001::lower_ssa(src).unwrap();
    assert_eq!(native(&p, "kdup"), "1,59");
}

#[test]
fn kael_three_duplicates_dedup() {
    let src = "fun main(){ val m = mapOf(1 to 10, 2 to 20, 1 to 30)\nprintln(m.size); println(m[1]); println(m[2]) }";
    assert_eq!(kael_interp(src), vec!["2", "30", "20"]);
    let p = lang0001::lower_ssa(src).unwrap();
    assert_eq!(native(&p, "ktri"), "2,30,20");
}

#[test]
fn kael_distinct_keys_unaffected() {
    let src = "fun main(){ val m = mapOf(1 to 5, 2 to 6, 3 to 7)\nprintln(m.size); println(m[1] + m[2] + m[3]) }";
    assert_eq!(kael_interp(src), vec!["3", "18"]);
    let p = lang0001::lower_ssa(src).unwrap();
    assert_eq!(native(&p, "kdist"), "3,18");
}

#[test]
fn kael_string_keys_duplicate() {
    let src = "fun main(){ val m = mapOf(\"a\" to 1, \"a\" to 9, \"b\" to 2)\nprintln(m.size); println(m[\"a\"]) }";
    assert_eq!(kael_interp(src), vec!["2", "9"]);
    let p = lang0001::lower_ssa(src).unwrap();
    assert_eq!(native(&p, "kstr"), "2,9");
}

#[test]
fn gorn_duplicate_keys_dedup() {
    let src = "func main(){ let m = {1: 1, 1: 2}\nprintln(m.keys().len())\nprintln(m[1]) }";
    assert_eq!(gorn_interp(src), vec!["1", "2"]);
    let p = lang0004::to_ssa(src).unwrap();
    assert_eq!(native(&p, "gdup"), "1,2");
}

#[test]
fn gorn_distinct_keys_unaffected() {
    let src = "func main(){ let m = {1: 10, 2: 20}\nprintln(m.keys().len())\nprintln(m[2]) }";
    assert_eq!(gorn_interp(src), vec!["2", "20"]);
    let p = lang0004::to_ssa(src).unwrap();
    assert_eq!(native(&p, "gdist"), "2,20");
}

#[test]
fn gorn_dict_set_after_literal_still_works() {
    // Literal + incremental insert: dedup applies across both construction paths.
    let src = "func main(){ let m = {1: 10}\nm[1] = 99\nm[2] = 20\nprintln(m.keys().len())\nprintln(m[1]) }";
    assert_eq!(gorn_interp(src), vec!["2", "99"]);
    let p = lang0004::to_ssa(src).unwrap();
    assert_eq!(native(&p, "gset"), "2,99");
}
