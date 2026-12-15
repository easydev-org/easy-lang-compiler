// Cross-language bitwise ABI: a Gorn caller calls a Faleth `export fn` that returns a bitwise
// result, then applies its own bitwise operators to the value — one static ELF, scalars by value.
//
// Probing this surfaced that Gorn itself had no bitwise operators (so the caller half of the
// round-trip didn't even parse). With Gorn's `& | ^ << >>` now implemented, values pass through the
// typed boundary unchanged and combine correctly on both sides.
use easy_lang_frontends::{lang0004, compile_source_with_modules};
use easy_elf::Target;

fn run(src: &str, mods: &[(&str, &str)]) -> i32 {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let sources: Vec<(String, String)> = mods.iter().map(|(a, b)| ((*a).to_string(), (*b).to_string())).collect();
    let elf = compile_source_with_modules(src, &sources, Target::Linux).expect("compile");
    let path = format!("/tmp/xlang_bits_{}_{}.elf_", n, uniq_tmp());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let st = std::process::Command::new("timeout").arg("5").arg(&path).status().unwrap();
    let _ = std::fs::remove_file(&path);
    st.code().unwrap_or(-1)
}

const FAL_LIB: &str = "export fn mask(a: i64, b: i64) -> i64 { return a & b; }\n\
export fn xor_mask(x: i64, k: i64) -> i64 { return (x ^ k); }\n\
export fn bits(a: i64) -> i64 { return (a & 255) | (1 << 9); }\n";

#[test]
fn gorn_calls_faleth_bitwise() {
    assert_eq!(run(&lang0004::to_flint("func main() -> i64 { return lib.mask(12, 10) }").unwrap(), &[("lib", FAL_LIB)]), 8);
    assert_eq!(run(&lang0004::to_flint("func main() -> i64 { return lib.xor_mask(5, 3) }").unwrap(), &[("lib", FAL_LIB)]), 6);
}

#[test]
fn gorn_combines_own_bitwise_with_faleth_result() {
    // Faleth computes (100^45); Gorn XORs it back with 45 -> 100.
    let g = "func main() -> i64 { return lib.xor_mask(100, 45) ^ 45 }";
    assert_eq!(run(&lang0004::to_flint(g).unwrap(), &[("lib", FAL_LIB)]), 100);
}

#[test]
fn nested_calls_through_boundary() {
    // lib.bits(lib.xor_mask(300,0)) & 255 -> ((300&255)|512)&255 = 44.
    let g = "func main() -> i64 { return lib.bits(lib.xor_mask(300, 0)) & 255 }";
    assert_eq!(run(&lang0004::to_flint(g).unwrap(), &[("lib", FAL_LIB)]), 44);
}


#[allow(dead_code)]
fn uniq_tmp() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}
