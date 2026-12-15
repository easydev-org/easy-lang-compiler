// Kael (Kotlin lineage): str-list provenance across ALL construction paths, plus primitive `is`.
//
// The earlier fix (9fb831c) covered Append/CallInd/Len. This closes the remaining dynamically-built
// string-list paths that still printed raw pointers on the native backend:
//   - a `[str]` RETURNED from a user function (`fun names() -> [str]`) — fixpoint ret_str_list + Call.
//   - a `[str]` PASSED as a parameter (`fun show(xs: [str])`) — str_list_params propagation.
//   - a `[str]` stored in a STRUCT FIELD (`Bag { items: [str] }`) — str_list_fields + FieldGet.
//   - NESTED str lists: `chunked`/`flatten`/`map { listOf(..) }` — ListGet-of-list-of-str-lists and
//     CallInd-returns-str-list; joinToString dispatch per element at runtime (both passes).
// Also: primitive `is` (`x is i64` / `str` / `bool`) decided statically (Kotlin-legal).
// interp==native throughout; i64::MIN printing stays correct (a big negative int must NOT be mistaken
// for a packed string, so the scalar Print path remains static-int when the type is known).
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
    let path = format!("/tmp/kael_slp_{}_{}_{}.elf_", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(out.status.code(), Some(0), "native must exit cleanly (no segfault)");
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

fn both(src: &str, tag: &str, expected: &[&str], nat: &str) {
    assert_eq!(interp(src), expected.to_vec(), "interp mismatch for {tag}");
    assert_eq!(native(src, tag), nat, "native mismatch for {tag}");
}

#[test]
fn str_list_returned_from_function() {
    both(
        "fun names() -> [str] { return listOf(\"a\",\"b\",\"c\") }\nfun main(){ val x = names()\nprintln(x.joinToString(\"-\")) }",
        "fnret", &["a-b-c"], "a-b-c");
}

#[test]
fn str_list_returned_then_indexed() {
    both(
        "fun names() -> [str] { return listOf(\"a\",\"b\") }\nfun main(){ println(names()[1]) }",
        "fnretidx", &["b"], "b");
}

#[test]
fn str_list_passed_as_parameter() {
    both(
        "fun show(xs: [str]) -> str { return xs[0] }\nfun main(){ println(show(listOf(\"hey\"))) }",
        "passparam", &["hey"], "hey");
}

#[test]
fn str_list_param_joined() {
    both(
        "fun show(xs: [str]) -> str { return xs.joinToString(\",\") }\nfun main(){ println(show(listOf(\"a\",\"b\"))) }",
        "passjoin", &["a,b"], "a,b");
}

#[test]
fn str_list_in_struct_field() {
    both(
        "struct Bag { items: [str] }\nfun main(){ val b: Bag = Bag { items: listOf(\"x\",\"y\") }\nprintln(b.items[0]) }",
        "field", &["x"], "x");
}

#[test]
fn str_list_struct_field_join() {
    both(
        "struct Bag { items: [str] }\nfun main(){ val b: Bag = Bag { items: listOf(\"x\",\"y\") }\nprintln(b.items.joinToString(\"-\")) }",
        "fieldjoin", &["x-y"], "x-y");
}

#[test]
fn chunked_str_list_element() {
    // `it.length` on a chunk element and nested index access, no segfault.
    both(
        "fun main(){ val x = listOf(\"a\",\"b\",\"c\",\"d\").chunked(2)\nprintln(x[0][0]); println(x[0].joinToString(\"-\")) }",
        "chunked", &["a", "a-b"], "a,a-b");
}

#[test]
fn flatten_str_list_element() {
    both(
        "fun main(){ val x = listOf(listOf(\"a\",\"b\"), listOf(\"c\"))\nprintln(x.flatten()[0]); println(x.flatten().joinToString(\"-\")) }",
        "flatten", &["a", "a-b-c"], "a,a-b-c");
}

#[test]
fn map_returning_str_list_element() {
    both(
        "fun main(){ val x = listOf(1,2).map { listOf(it.toString()) }\nprintln(x[0][0]); println(x[0].joinToString(\"-\")) }",
        "maplist", &["1", "1"], "1,1");
}

#[test]
fn inner_list_join_from_outer() {
    both(
        "fun main(){ val x = listOf(listOf(\"a\",\"b\"), listOf(\"c\"))\nval inner = x[0]\nprintln(inner.joinToString(\"-\")) }",
        "outerinner", &["a-b"], "a-b");
}

#[test]
fn int_lists_unaffected() {
    both("fun main(){ println(listOf(1,2,3).joinToString(\"-\")) }", "intjoin", &["1-2-3"], "1-2-3");
    both("fun main(){ println(42); println(123456789) }", "intprint", &["42", "123456789"], "42,123456789");
}

#[test]
fn i64_min_still_prints_correctly() {
    // A huge negative integer must not be mistaken for a packed string in the scalar Print path.
    both("fun main(){ println(0 - 9223372036854775807 - 1) }", "i64min",
         &["-9223372036854775808"], "-9223372036854775808");
}

#[test]
fn primitive_is() {
    both("fun main(){ val x = 5\nprintln(x is i64) }", "isint", &["true"], "1");
    both("fun main(){ val s = \"hi\"\nprintln(s is str) }", "isstr", &["true"], "1");
    both("fun main(){ val b = true\nprintln(b is bool) }", "isbool", &["true"], "1");
    // Wrong primitive test -> false.
    both("fun main(){ val x = 5\nprintln(x is str) }", "iswrong", &["false"], "0");
}

#[test]
fn nested_generic_is_rejected_like_kotlin() {
    // Kotlin erases nested type arguments; `x is List<Int>` is not allowed (matches Kotlin).
    let src = "fun main(){ val x = listOf(1,2)\nprintln(x is [i64]) }";
    assert!(lang0001::check(src).is_err(), "`is [i64]` must be rejected (Kotlin erasure)");
}
