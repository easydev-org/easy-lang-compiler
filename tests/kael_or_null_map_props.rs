// Kael: `firstOrNull`/`lastOrNull` on lists and map properties `.keys`/`.values` with `.size`.
//
// `firstOrNull()`/`lastOrNull()` were unknown methods ("only defined on str or list"). Added as
// aliases of first()/last() (returning null on empty). `m.keys.size` / `m.values.size` failed on
// the interpreter ("field access on non-record") because `infer_recv_ty` did not know `mapOf`'s
// type nor that `.keys`/`.values` yield a list — so the `.size` property rewrite didn't fire.
// Both the mapOf inference and the keys/values field inference were added, and the property rewrite
// now runs unconditionally.
use easy_lang_frontends::{lang0001, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn native(src: &str, tag: &str) -> String {
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let p = lang0001::lower_ssa(src).expect("kael lower");
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/kael_or_null_{}_{}_{}.elf", tag, n, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let out = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&out.stdout).lines().filter(|l| l.trim() != "deinit").collect::<Vec<_>>().join(",")
}

#[test]
fn first_or_null() {
    let src = "fun main() { println([1,2,3].firstOrNull()) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["1"]);
    assert_eq!(native(src, "f"), "1");
}

#[test]
fn last_or_null() {
    let src = "fun main() { println([1,2,3].lastOrNull()) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["3"]);
    assert_eq!(native(src, "l"), "3");
}

#[test]
fn map_keys_values_size() {
    let src = "fun main() { val m = mapOf(\"a\", 1, \"b\", 2)\nprintln(m.keys.size)\nprintln(m.values.size) }";
    assert_eq!(lang0001::run(src).unwrap(), vec!["2", "2"]);
    assert_eq!(native(src, "kv"), "2,2");
}
