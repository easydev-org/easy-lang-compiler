// Backend capability matrix — the single place that pins what each backend supports.
//
// Interpreter (`ssa::Interp`) and native (`ssa_native`) are the reference: for the whole core
// language surface they must agree. `ssa_wasm` is a PORTABLE, secondary backend with a known,
// narrow gap: it lowers scalar/string/control-flow plus a subset of builtins, and its printer does
// not recurse into LIST/DICT values (so printing a whole container yields the raw address). This
// test documents that boundary and guards against silent regressions:
//   * interp == native for the sampled surface (both backends full),
//   * wasm is explicitly checked for the ops it DOES support via element access (not whole print),
//   * wasm unsupported builtins are a clear ERROR (never a wrong value).
use easy_lang_frontends::{lang0001, ssa, ssa_native, ssa_wasm};

fn lower(src: &str) -> easy_lang_frontends::ssa::Program {
    lang0001::lower_ssa(src).expect("lower")
}
fn interp(src: &str) -> String {
    ssa::Interp::run_program(&lower(src)).expect("interp").join(",")
}
fn native(src: &str, tag: &str) -> String {
    let p = lower(src);
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/matrix_n_{}_{}.elf", tag, std::process::id());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    String::from_utf8_lossy(&o.stdout).lines().collect::<Vec<_>>().join(",")
}
fn have_node() -> bool {
    std::process::Command::new("node").arg("--version").output().map(|o| o.status.success()).unwrap_or(false)
}
/// Compile to wasm; Ok(run output) or Err(the backend's message). The harness prints via
/// `print`/`printstr`, so element access works but whole-container printing does not.
fn wasm(src: &str, tag: &str) -> Result<String, String> {
    let p = lower(src);
    let w = ssa_wasm::SsaWasmBackend.compile_ssa(&p).map_err(|e| e)?;
    let path = format!("/tmp/matrix_w_{}_{}.wasm", tag, std::process::id());
    std::fs::write(&path, &w).unwrap();
    let js = r#"
const fs=require('fs');const b=fs.readFileSync(process.argv[2]);let out=[];let inst;
const mod=new WebAssembly.Module(b);
inst=new WebAssembly.Instance(mod,{env:{print:(x)=>out.push(x.toString()),printstr:(p,l)=>{const m=new Uint8Array(inst.exports.memory.buffer);out.push(Buffer.from(m.slice(Number(p),Number(p)+Number(l))).toString());}}});
inst.exports.main();console.log(out.join(','));"#;
    std::fs::write("/tmp/matrix_h.js", js).ok();
    let o = std::process::Command::new("node").arg("/tmp/matrix_h.js").arg(&path).output().map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&path);
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

/// The full surface both reference backends must agree on.
#[test]
fn interp_and_native_agree_on_core_surface() {
    let cases: &[(&str, &str)] = &[
        ("sum", "fun main() { println(listOf(1,2,3).sum()) }"),
        ("map", "fun main() { println(listOf(1,2,3).map { it*2 }) }"),
        ("filter", "fun main() { println(listOf(1,2,3,4).filter { it%2==0 }) }"),
        ("fold", "fun main() { println(listOf(1,2,3).fold(0) { a,b -> a+b }) }"),
        ("distinct", "fun main() { println(listOf(1,1,2,3).distinct()) }"),
        ("sorted", "fun main() { println(listOf(3,1,2).sorted()) }"),
        ("reversed", "fun main() { println(listOf(1,2,3).reversed()) }"),
        ("join", "fun main() { println(listOf(1,2,3).joinToString(\"-\")) }"),
        ("take_drop", "fun main() { println(listOf(1,2,3,4).take(2)); println(listOf(1,2,3,4).drop(2)) }"),
        ("flatMap", "fun main() { println(listOf(1,2).flatMap { listOf(it,it*2) }) }"),
        ("nested", "fun main() { println(listOf(listOf(1,2),listOf(3))) }"),
        ("dict", "fun main() { println(mapOf(1 to 10, 2 to 20)) }"),
        ("keys_vals", "fun main() { println(mapOf(1 to 10).keys.size); println(mapOf(1 to 10).values.size) }"),
        ("string_ops", "fun main() { println(\"abc\".uppercase()); println(\"a,b,c\".split(\",\").size) }"),
    ];
    for (tag, src) in cases {
        let i = interp(src);
        let n = native(src, tag);
        assert_eq!(i, n, "interp vs native mismatch for `{tag}`");
    }
}

/// wasm: element access + scalars work (data is correct even when whole-container *printing* is not).
#[test]
fn wasm_runs_supported_surface_via_element_access() {
    if !have_node() { return; }
    // map/filter produce a list whose ELEMENTS we read back (not the whole list printed).
    let m = "fun main() { val m = [1,2,3].map { x -> x*2 }\nprint(m[0]); print(m[1]); print(m[2]) }";
    assert_eq!(wasm(m, "map").unwrap(), "2,4,6");
    let f = "fun main() { val f = [1,2,3,4].filter { x -> x%2==0 }\nprint(f[0]); print(f[1]) }";
    assert_eq!(wasm(f, "filt").unwrap(), "2,4");
    // scalar fold / sum run fully.
    assert_eq!(wasm("fun main() { print([1,2,3].fold(0) { a,b -> a+b }) }", "fold").unwrap(), "6");
    assert_eq!(wasm("fun main() { print([1,2,3].sum()) }", "sum").unwrap(), "6");
}

/// wasm: an unsupported builtin is a clear compile ERROR, never a silently wrong value.
#[test]
fn wasm_rejects_unsupported_builtins_loudly() {
    // Join / Keys / Values are not implemented in the wasm backend -> must Err.
    for (tag, src) in [
        ("join", "fun main() { println(listOf(1,2,3).joinToString(\"-\")) }"),
        ("keys", "fun main() { println(mapOf(1 to 10).keys.size) }"),
    ] {
        let p = lower(src);
        let r = ssa_wasm::SsaWasmBackend.compile_ssa(&p);
        assert!(r.is_err(), "wasm must reject an unimplemented builtin for `{tag}`, got Ok");
    }
}
