// Kael (Kotlin-lineage) MutatingList API: `add`/`append`/`push` (append one element in place) and
// `addAll`/`appendAll` (append every element of another list). Kotlin's `MutableList` exposes
// `add`/`addAll`; Kael had NO mutating list method, so `mutableListOf(..).add(x)` was a compile
// error ("method `add` is only defined on str or list"). This fills that gap.
//
// Also covers typed-empty collection constructors `listOf<T>()` / `mutableListOf<T>()` /
// `mapOf<K,V>()`: previously `.size` on such a value failed with "field access on non-record"
// because the explicit type argument (a `CallTy`) was not used for the element type.
//
// Scope note: dynamically-built STRING lists (`mutableListOf<str>().add("a")`, or
// `map { it.toString() }`) print/compare correctly on the interpreter but the native backend does
// not yet track their element type for printing (a pre-existing str-list-provenance limitation in
// the native backend, independent of this feature). Integer lists are exact on both backends.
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
    let path = format!("/tmp/kael_add_{}_{}_{}.elf_", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn add_grows_list() {
    let src = "fun main(){ val x = mutableListOf<i64>()\nx.add(5); x.add(7)\nprintln(x.size); println(x[0] + x[1]) }";
    assert_eq!(interp(src), vec!["2", "12"]);
    assert_eq!(native(src, "grow"), "2,12");
}

#[test]
fn append_alias_and_append_to_nonempty() {
    let src = "fun main(){ val x = mutableListOf<i64>(1, 2)\nx.append(3)\nprintln(x.size); println(x[2]) }";
    assert_eq!(interp(src), vec!["3", "3"]);
    assert_eq!(native(src, "append"), "3,3");
}

#[test]
fn add_all_appends_every_element() {
    let src = "fun main(){ val x = mutableListOf<i64>(1)\nval y = listOf(2, 3, 4)\nx.addAll(y)\nprintln(x.size); println(x[3]) }";
    assert_eq!(interp(src), vec!["4", "4"]);
    assert_eq!(native(src, "addall"), "4,4");
}

#[test]
fn empty_typed_list_size() {
    // `listOf<T>()` with no elements: `.size` must work (previously "field access on non-record").
    let src = "fun main(){ val x = listOf<i64>()\nprintln(x.size); println(x.isEmpty()) }";
    assert_eq!(interp(src), vec!["0", "true"]);
    assert_eq!(native(src, "emptysize"), "0,1");
}

#[test]
fn empty_typed_str_list_size() {
    let src = "fun main(){ val x = mutableListOf<str>()\nprintln(x.size) }";
    assert_eq!(interp(src), vec!["0"]);
    assert_eq!(native(src, "emptystr"), "0");
}

#[test]
fn empty_typed_map_size() {
    let src = "fun main(){ val m = mutableMapOf<str, i64>()\nprintln(m.size) }";
    assert_eq!(interp(src), vec!["0"]);
    assert_eq!(native(src, "emptymap"), "0");
}

#[test]
fn add_type_mismatch_rejected() {
    let src = "fun main(){ val x = mutableListOf<i64>()\nx.add(\"nope\")\nprintln(x.size) }";
    assert!(lang0001::check(src).is_err(), "adding a str to an [i64] must be rejected");
}

#[test]
fn add_then_iterate() {
    // `0..3` is inclusive in Kael -> 0,1,2,3 => 0+1+4+9 = 14.
    let src = "fun main(){ val x = mutableListOf<i64>()\nfor i in 0..3 { x.add(i * i) }\nvar s = 0\nfor e in x { s = s + e }\nprintln(s) }";
    assert_eq!(interp(src), vec!["14"]);
    assert_eq!(native(src, "iter"), "14");
}
