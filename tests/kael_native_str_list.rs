// Kael (Kotlin lineage): dynamically-built STRING lists must print as text on the native backend.
//
// Previously the native backend lost track of a list's element type when it was built dynamically
// (not from a string-literal `NewList`), so printing an element wrote its raw packed-string word
// (`90071992547409921`) instead of the text. Three construction paths were affected:
//   - `mutableListOf<str>().add("a")` / `addAll`  (MutatingList built by Append)
//   - `listOf(1,2,3).map { it.toString() }`       (element from an indirect lambda call)
//   - `listOf("a","bb").map { it + "!" }` / `{ it.upper() }`  (string op on a lambda param)
//
// Fixes in src/ssa_native.rs:
//  1. A list appended with a string element (`Builtin Append`) is a str-list.
//  2. An indirect call (`CallInd`/`CallInd2`/`Apply`) of a closure whose target returns a string
//     yields a string (closure→fn map + ret_str).
//  3. A JOINT fixpoint `functions_str_ret_and_params` types a lambda parameter as a string when its
//     call site passes a string element, so `it + "!"`/`it.upper()`/`it.length` treat it as a string.
//  4. `Len` runtime-dispatches (packed string -> byte length; else list header), and guards the
//     header load so a packed string is never dereferenced as a pointer (that segfaulted
//     `str-list.filter { it.length > 2 }`).
// interp==native throughout.
use easy_lang_frontends::{lang0001, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn interp(src: &str) -> Vec<String> {
    let p = lang0001::lower_ssa(src).expect("kael lower");
    ssa::Interp::run_program(&p).expect("run")
}

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_strlist_{}_{}_{}.elf_", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(out.status.code(), Some(0), "native program must exit cleanly (no segfault)");
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn mutable_str_list_add_prints_text() {
    let src = "fun main(){ val x = mutableListOf<str>()\nx.add(\"a\")\nx.add(\"b\")\nprintln(x.joinToString(\"-\")) }";
    assert_eq!(interp(src), vec!["a-b"]);
    assert_eq!(native(src, "add"), "a-b");
}

#[test]
fn mutable_str_list_add_element_index() {
    let src = "fun main(){ val x = mutableListOf<str>()\nx.add(\"hello\")\nprintln(x[0]) }";
    assert_eq!(interp(src), vec!["hello"]);
    assert_eq!(native(src, "idx"), "hello");
}

#[test]
fn mutable_str_list_add_all() {
    let src = "fun main(){ val x = mutableListOf<str>()\nval y = listOf(\"a\", \"b\", \"c\")\nx.addAll(y)\nprintln(x.joinToString(\"\")) }";
    assert_eq!(interp(src), vec!["abc"]);
    assert_eq!(native(src, "addall"), "abc");
}

#[test]
fn map_to_string_list_prints_text() {
    let src = "fun main(){ val x = listOf(1,2,3).map { it.toString() }\nprintln(x[0]) }";
    assert_eq!(interp(src), vec!["1"]);
    assert_eq!(native(src, "maptostr"), "1");
}

#[test]
fn map_to_string_list_join() {
    let src = "fun main(){ val x = listOf(1,2,3).map { it.toString() }\nprintln(x.joinToString(\",\")) }";
    assert_eq!(interp(src), vec!["1,2,3"]);
    assert_eq!(native(src, "mapjoin"), "1,2,3");
}

#[test]
fn map_concat_string_list() {
    let src = "fun main(){ val x = listOf(\"a\",\"bb\").map { it + \"!\" }\nprintln(x.joinToString(\",\")) }";
    assert_eq!(interp(src), vec!["a!,bb!"]);
    assert_eq!(native(src, "concat"), "a!,bb!");
}

#[test]
fn map_upper_string_list() {
    let src = "fun main(){ val x = listOf(\"a\",\"bb\").map { it.upper() }\nprintln(x[0]) }";
    assert_eq!(interp(src), vec!["A"]);
    assert_eq!(native(src, "upper"), "A");
}

#[test]
fn filter_str_list_by_length_no_segfault() {
    // `it.length` on a str element inside a list-method lambda: previously segfaulted natively
    // (the packed string was dereferenced as a list pointer).
    let src = "fun main(){ val x = listOf(\"aa\",\"bbb\",\"cc\").filter { it.length > 2 }\nprintln(x[0]); println(x.size) }";
    assert_eq!(interp(src), vec!["bbb", "1"]);
    assert_eq!(native(src, "filterlen"), "bbb,1");
}

#[test]
fn filter_str_list_by_upper_length() {
    let src = "fun main(){ val x = listOf(\"aa\",\"bbb\",\"cc\").filter { it.upper().length > 2 }\nprintln(x[0]) }";
    assert_eq!(interp(src), vec!["bbb"]);
    assert_eq!(native(src, "filterup"), "bbb");
}

#[test]
fn int_list_operations_unaffected() {
    // Guard: the str-list provenance work must not disturb integer lists.
    let m = "fun main(){ val x = listOf(1,2,3).map { it * 2 }\nprintln(x.joinToString(\",\")) }";
    assert_eq!(interp(m), vec!["2,4,6"]);
    assert_eq!(native(m, "intmap"), "2,4,6");
    let f = "fun main(){ val x = listOf(1,2,3,4).filter { it > 2 }\nprintln(x.size) }";
    assert_eq!(interp(f), vec!["2"]);
    assert_eq!(native(f, "intfilter"), "2");
}
