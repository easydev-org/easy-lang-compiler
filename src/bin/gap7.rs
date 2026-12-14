// Gap probe #7: mature-language idioms not yet probed — string formatting/templates, higher-order
// chains, scoping/shadowing, short-circuit side effects, integer edges, nested closures, enum in
// collections. Reports where a language errors on a standard idiom (feature gap) or diverges
// interp vs native (backend bug).
use easy_lang_compiler::{lang0000_ssa, lang0001, lang0002, lang0003, lang0004, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

fn lower(id: &str, src: &str) -> Result<easy_lang_compiler::ssa::Program, String> {
    match id {
        "lang0000" => lang0000_ssa::lower_ssa(src).map_err(|e| e.to_string()),
        "lang0001" => lang0001::lower_ssa(src).map_err(|e| e.to_string()),
        "lang0002" => lang0002::lower_ssa(src).map_err(|e| e.to_string()),
        "lang0003" => lang0003::lower_ssa(src).map_err(|e| e.to_string()),
        "lang0004" => lang0004::to_ssa(src).map_err(|e| e.to_string()),
        _ => unreachable!(),
    }
}
fn interp(id: &str, src: &str) -> Result<String, String> {
    let p = lower(id, src)?;
    Ok(ssa::Interp::run_program(&p).map_err(|e| e.to_string())?.join(","))
}
fn native(id: &str, src: &str) -> Result<String, String> {
    let p = lower(id, src)?;
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).map_err(|e| e.to_string())?;
    static N: AtomicUsize = AtomicUsize::new(0);
    let path = format!("/tmp/gap7_{}_{}_{}.elf", id, N.fetch_add(1, Ordering::Relaxed), std::process::id());
    std::fs::write(&path, &elf).map_err(|e| e.to_string())?;
    std::process::Command::new("chmod").arg("+x").arg(&path).status().ok();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&path);
    use std::os::unix::process::ExitStatusExt;
    if o.status.signal().is_some() { return Err(format!("crash signal {:?}", o.status.signal())); }
    Ok(String::from_utf8_lossy(&o.stdout).lines().collect::<Vec<_>>().join(","))
}
fn norm(x: &str) -> String {
    x.split(',').map(|t| t.trim()).filter(|t| *t != "deinit" && !t.starts_with("live=") && !t.starts_with("retain-cycle"))
        .map(|t| match t {"true"=>"1","false"=>"0",o=>o}).collect::<Vec<_>>().join(",")
}

fn main() {
    // (label, lang, source). Some are "does it even parse/run" (feature presence), others
    // "interp==native" (backend parity).
    let cases: &[(&str, &str, &str)] = &[
        // ---- scoping / shadowing ----
        ("shadow_kael", "lang0001", "fun main() { val x = 1; if (true) { val x = 2; println(x) }; println(x) }"),
        ("shadow_ruven", "lang0002", "fn main() { let x: i64 = 1; { let x: i64 = 2; print(x); } print(x); }"),
        ("shadow_sylth", "lang0003", "func main() { let x: Int = 1; if true { let x: Int = 2; print(x); }; print(x); }"),
        // ---- short-circuit side effects (RHS must NOT run when short-circuited) ----
        ("shortcircuit_kael", "lang0001", "fun side() -> i64 { println(99); return 1 }\nfun main() { if (false && side() > 0) { println(1) } else { println(0) } }"),
        ("shortcircuit_ruven", "lang0002", "fn side() -> i64 { print(99); return 1; }\nfn main() { if false && side() > 0 { print(1); } else { print(0); } }"),
        // ---- integer edges ----
        ("int_edge_kael", "lang0001", "fun main() { println(2147483647 + 1); println(0 - 2147483648) }"),
        ("int_edge_ruven", "lang0002", "fn main() { print(2147483647 + 1); print(0 - 2147483648); }"),
        ("int_edge_gorn", "lang0004", "func main() { print(2147483647 + 1)\nprint(0 - 2147483648) }"),
        // ---- higher-order chains ----
        ("chain_kael", "lang0001", "fun main() { println((1..5).filter { it % 2 == 0 }.map { it * it }.sum()) }"),
        ("chain_gorn", "lang0004", "func main() { let xs = [1,2,3,4,5]\nprint(xs.filter(|x| x % 2 == 0).map(|x| x * x).sum()) }"),
        // ---- nested closures / captures ----
        ("nested_closure_kael", "lang0001", "fun makeAdd(n: i64): (i64) -> i64 { return { x -> x + n } }\nfun main() { val f = makeAdd(10); println(f(5)) }"),
        // ---- string methods ----
        ("str_methods_ruven", "lang0002", "fn main() { let s: str = \"Hello World\"; print(s.upper()); print(s.len()); }"),
        ("str_methods_gorn", "lang0004", "func main() { let s = \"Hello\"\nprint(s.upper())\nprint(s.lower())\nprint(s.len()) }"),
        // ---- enum/struct in collections ----
        ("enum_coll_ruven", "lang0002", "enum E { A(i64), B }\nfn main() { let xs: [i64] = [1,2]; print(xs.sum()); }"),
        // ---- recursion ----
        ("fib_kael", "lang0001", "fun fib(n: i64): i64 { if (n < 2) { return n }; return fib(n-1) + fib(n-2) }\nfun main() { println(fib(10)) }"),
        ("fib_sylth", "lang0003", "func fib(n: Int) -> Int { if n < 2 { return n; }; return fib(n - 1) + fib(n - 2); }\nfunc main() { print(fib(10)); }"),
        // ---- boolean logic ----
        ("bool_logic", "lang0004", "func main() { print(true && false)\nprint(true || false)\nprint(!false) }"),
        // ---- modulo negative ----
        ("mod_neg_gorn", "lang0004", "func main() { print(0 - 7 % 3)\nprint(7 % (0 - 3)) }"),
        // ---- print multiple / ordering ----
        ("order_kael", "lang0001", "fun main() { println(1); println(2); println(3) }"),
    ];
    let mut feat_gaps = Vec::new(); let mut diverges = Vec::new(); let mut ok = 0;
    for (label, id, src) in cases {
        match (interp(id, src), native(id, src)) {
            (Err(e), _) => { let s = if e.len() > 70 { &e[..70] } else { &e }; feat_gaps.push(format!("[{label}/{id}] ERR: {s}")); }
            (_, Err(e)) => { let s = if e.len() > 70 { &e[..70] } else { &e }; diverges.push(format!("[{label}/{id}] NATIVE ERR: {s}")); }
            (Ok(i), Ok(n)) => { if norm(&i) != norm(&n) { diverges.push(format!("[{label}/{id}] DIVERGE interp={i} native={n}")); } else { ok += 1; } }
        }
    }
    println!("=== FEATURE GAPS ({}) ===", feat_gaps.len());
    for x in &feat_gaps { println!("  {x}"); }
    println!("=== BACKEND DIVERGENCE ({}) ===", diverges.len());
    for x in &diverges { println!("  {x}"); }
    println!("=== {ok} agree ===");
}
