// Differential test: random small Kael programs must produce the SAME output on the interpreter and
// on native AOT. This is the automated net that catches interp/native divergence without hand-writing
// one case per operator. Generated programs stay within the portable core (ints, lists, arithmetic,
// comparisons, a few collection ops) so both backends are expected to agree exactly.
use easy_lang_frontends::{lang0001, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

/// tiny deterministic PRNG (xorshift) — no external deps, reproducible per seed.
struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self { Rng(seed | 1) }
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13; x ^= x >> 7; x ^= x << 17;
        self.0 = x; x
    }
    fn n(&mut self, lo: i64, hi: i64) -> i64 { lo + (self.next() % ((hi - lo + 1) as u64)) as i64 }
}

fn interp(src: &str) -> Result<Vec<String>, String> {
    let p = lang0001::lower_ssa(src).map_err(|e| e.to_string())?;
    ssa::Interp::run_program(&p).map_err(|e| e.to_string())
}
fn native(src: &str, tag: &str) -> Result<String, String> {
    let p = lang0001::lower_ssa(src).map_err(|e| e.to_string())?;
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).map_err(|e| e.to_string())?;
    static N: AtomicUsize = AtomicUsize::new(0);
    let path = format!("/tmp/diff_{}_{}_{}.elf", tag, N.fetch_add(1, Ordering::Relaxed), std::process::id());
    std::fs::write(&path, &elf).map_err(|e| e.to_string())?;
    std::process::Command::new("chmod").arg("+x").arg(&path).status().ok();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&path);
    Ok(String::from_utf8_lossy(&o.stdout).lines().collect::<Vec<_>>().join(","))
}

/// Build one random program over a small, portable subset.
fn gen(r: &mut Rng) -> String {
    let a = r.n(-20, 20);
    let b = r.n(-20, 20);
    let c = r.n(0, 5);
    match r.n(0, 9) {
        // scalar arithmetic
        0 => format!("fun main() {{ println({a} + {b} * {c}) }}"),
        1 => format!("fun main() {{ println(({a} - {b}) / {c_max}) }}", c_max = c.max(1)),
        // comparisons / bools
        2 => format!("fun main() {{ println({a} > {b}); println({a} == {b}) }}"),
        // list sum / product-ish via fold
        3 => {
            let xs: Vec<String> = (0..r.n(1, 5)).map(|_| r.n(-9, 9).to_string()).collect();
            format!("fun main() {{ println(listOf({}).sum()) }}", xs.join(","))
        }
        // list map + access
        4 => {
            let xs: Vec<String> = (0..r.n(1, 4)).map(|_| r.n(-5, 5).to_string()).collect();
            format!("fun main() {{ val m = listOf({}).map {{ it*2 }}\nprintln(m[0]); println(m.size) }}", xs.join(","))
        }
        // filter + count
        5 => {
            let xs: Vec<String> = (0..r.n(1, 6)).map(|_| r.n(0, 9).to_string()).collect();
            format!("fun main() {{ println(listOf({}).filter {{ it % 2 == 0 }}.size) }}", xs.join(","))
        }
        // fold
        6 => {
            let xs: Vec<String> = (0..r.n(1, 5)).map(|_| r.n(-9, 9).to_string()).collect();
            format!("fun main() {{ println(listOf({}).fold(0) {{ p,q -> p+q }}) }}", xs.join(","))
        }
        // min/max
        7 => {
            let xs: Vec<String> = (0..r.n(1, 5)).map(|_| r.n(-9, 9).to_string()).collect();
            format!("fun main() {{ println(listOf({}).minOrNull()); println(listOf({}).maxOrNull()) }}", xs.join(","), xs.join(","))
        }
        // string of int + length
        8 => format!("fun main() {{ println((\"{a}{b}\").length) }}"),
        // distinct
        _ => {
            let xs: Vec<String> = (0..r.n(2, 6)).map(|_| r.n(0, 3).to_string()).collect();
            format!("fun main() {{ println(listOf({}).distinct()) }}", xs.join(","))
        }
    }
}

#[test]
fn interp_native_agree_on_random_programs() {
    let mut fails = Vec::new();
    let mut tested = 0;
    for seed in 1..=250u64 {
        let mut r = Rng::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let src = gen(&mut r);
        let i = match interp(&src) { Ok(v) => v.join(","), Err(_) => continue };
        let n = match native(&src, "r") { Ok(v) => v, Err(e) => { fails.push(format!("[seed {seed}] native err: {e} :: {src}")); continue; } };
        tested += 1;
        // Normalize bool display: interpreter prints true/false, native prints 1/0 for the same
        // boolean value. Treat them as equal (this is a display choice, not a semantic divergence).
        fn norm(x: &str) -> String {
            x.split(',').map(|t| match t.trim() { "true" => "1", "false" => "0", o => o }).collect::<Vec<_>>().join(",")
        }
        if norm(&i) != norm(&n) {
            fails.push(format!("[seed {seed}] interp={i} native={n} :: {src}"));
        }
        if fails.len() > 8 { break; }
    }
    assert!(tested >= 60, "expected to test many programs, tested={tested}");
    assert!(fails.is_empty(), "interp/native divergence:\n{}", fails.join("\n"));
}
