// Cross-language differential harness: the SAME program SHAPE is written in each of the five core
// languages (with randomized operands) and must agree between the interpreter and native AOT.
//
// The old differential test only covered Kael. This one drives all five via one table of "shapes":
// for each shape we have a per-language template function that produces valid source for that
// language, and the harness asserts interp == native for every language it can build. A shape that
// a language cannot express (syntax) simply doesn't get a template — no false failures. This is the
// long-term net that catches backend divergence across the whole family.
use easy_lang_frontends::{lang0000_ssa, lang0001, lang0002, lang0003, lang0004, ssa, ssa_native};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self { Rng(seed | 1) }
    fn next(&mut self) -> u64 { let mut x = self.0; x ^= x << 13; x ^= x >> 7; x ^= x << 17; self.0 = x; x }
    fn n(&mut self, lo: i64, hi: i64) -> i64 { lo + (self.next() % ((hi - lo + 1) as u64)) as i64 }
    fn list(&mut self, lo: i64, hi: i64, len: usize) -> Vec<i64> { (0..len).map(|_| self.n(lo, hi)).collect() }
}

#[derive(Clone, Copy, PartialEq)]
enum L { Faleth, Kael, Ruven, Sylth, Gorn }
const ALL: &[L] = &[L::Faleth, L::Kael, L::Ruven, L::Sylth, L::Gorn];

fn lower(lang: L, src: &str) -> Result<easy_lang_frontends::ssa::Program, String> {
    match lang {
        L::Faleth => lang0000_ssa::lower_ssa(src).map_err(|e| e.to_string()),
        L::Kael => lang0001::lower_ssa(src).map_err(|e| e.to_string()),
        L::Ruven => lang0002::lower_ssa(src).map_err(|e| e.to_string()),
        L::Sylth => lang0003::lower_ssa(src).map_err(|e| e.to_string()),
        L::Gorn => lang0004::to_ssa(src).map_err(|e| e.to_string()),
    }
}
fn tag(lang: L) -> &'static str {
    match lang { L::Faleth => "fl", L::Kael => "kael", L::Ruven => "rvn", L::Sylth => "syl", L::Gorn => "gorn" }
}

fn interp(lang: L, src: &str) -> Result<String, String> {
    let p = lower(lang, src)?;
    Ok(ssa::Interp::run_program(&p).map_err(|e| e.to_string())?.join(","))
}
fn native(lang: L, src: &str) -> Result<String, String> {
    let p = lower(lang, src)?;
    let elf = ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).map_err(|e| e.to_string())?;
    static N: AtomicUsize = AtomicUsize::new(0);
    let path = format!("/tmp/xdiff_{}_{}_{}.elf", tag(lang), N.fetch_add(1, Ordering::Relaxed), std::process::id());
    std::fs::write(&path, &elf).map_err(|e| e.to_string())?;
    std::process::Command::new("chmod").arg("+x").arg(&path).status().ok();
    let o = std::process::Command::new("timeout").arg("5").arg(&path).output().map_err(|e| e.to_string())?;
    let _ = std::fs::remove_file(&path);
    use std::os::unix::process::ExitStatusExt;
    if o.status.signal().is_some() { return Err(format!("crash signal {:?}", o.status.signal())); }
    Ok(String::from_utf8_lossy(&o.stdout).lines().collect::<Vec<_>>().join(","))
}

/// Normalize a program's observable output so cross-language *display* choices don't count as
/// divergence: bool true/false <-> 1/0, and drop Sylth ARC markers (`deinit`, `live=N`, cycles).
fn norm(s: &str) -> String {
    s.split(',')
        .map(|t| t.trim())
        .filter(|t| *t != "deinit" && !t.starts_with("live=") && !t.starts_with("retain-cycle"))
        .map(|t| match t { "true" => "1", "false" => "0", o => o })
        .collect::<Vec<_>>().join(",")
}

/// One program shape: for each language, produce source (or None if that language can't express it).
type Shape = fn(&mut Rng, L) -> Option<String>;

fn shape_arith(r: &mut Rng, l: L) -> Option<String> {
    let a = r.n(-20, 20); let b = r.n(-20, 20);
    let body = match l {
        L::Faleth => format!("print({a} + {b} * 3); return 0;"),
        L::Kael => format!("println({a} + {b} * 3)"),
        L::Ruven => format!("print({a} + {b} * 3);"),
        L::Sylth => format!("print({a} + {b} * 3);"),
        L::Gorn => format!("print({a} + {b} * 3)"),
    };
    Some(main_of(l, &body))
}

fn shape_cmp(r: &mut Rng, l: L) -> Option<String> {
    let a = r.n(-20, 20); let b = r.n(-20, 20);
    let body = match l {
        L::Faleth => format!("print({a} > {b}); print({a} == {b}); return 0;"),
        L::Kael => format!("println({a} > {b}); println({a} == {b})"),
        L::Ruven => format!("print({a} > {b}); print({a} == {b});"),
        L::Sylth => format!("print({a} > {b}); print({a} == {b});"),
        L::Gorn => format!("print({a} > {b})\nprint({a} == {b})"),
    };
    Some(main_of(l, &body))
}

fn shape_list_sum(r: &mut Rng, l: L) -> Option<String> {
    let len = r.n(1, 5) as usize; let xs = r.list(-9, 9, len);
    let lit: Vec<String> = xs.iter().map(|x| x.to_string()).collect();
    let body = match l {
        // Faleth has fixed arrays, no sum() — index-add manually.
        L::Faleth => {
            let n = xs.len();
            let mut s = format!("let xs: [i64; {n}];");
            for (i, v) in xs.iter().enumerate() { s.push_str(&format!(" xs[{i}] = {v};")); }
            let mut acc = String::from("xs[0]");
            for i in 1..n { acc.push_str(&format!(" + xs[{i}]")); }
            format!("{s} print({acc}); return 0;")
        }
        L::Kael => format!("println(listOf({}).sum())", lit.join(",")),
        L::Ruven => format!("let xs: [i64] = [{}]; print(xs.sum());", lit.join(",")),
        L::Sylth => format!("let xs: [Int] = [{}]; print(xs.reduce(0) {{ a, x in a + x }});", lit.join(",")),
        L::Gorn => format!("let xs = [{}]\nprint(xs.sum())", lit.join(",")),
    };
    Some(main_of(l, &body))
}

fn shape_list_map(r: &mut Rng, l: L) -> Option<String> {
    let len = r.n(1, 4) as usize; let xs = r.list(-5, 5, len);
    let lit: Vec<String> = xs.iter().map(|x| x.to_string()).collect();
    let body = match l {
        L::Faleth => return None, // no first-class map over dynamic lists in the portable core
        L::Kael => format!("val m = listOf({}).map {{ it * 2 }}\nprintln(m[0])", lit.join(",")),
        L::Ruven => format!("let xs: [i64] = [{}]; print(xs.map(|x| x * 2).sum());", lit.join(",")),
        L::Sylth => format!("let xs: [Int] = [{}]; print(xs.map {{ x in x * 2 }}.reduce(0) {{ a, x in a + x }});", lit.join(",")),
        L::Gorn => format!("let xs = [{}]\nprint(xs.map(|x| x * 2).sum())", lit.join(",")),
    };
    Some(main_of(l, &body))
}

fn shape_str_len(r: &mut Rng, l: L) -> Option<String> {
    let a = r.n(0, 99); let b = r.n(0, 99);
    let s = format!("{a}{b}");
    let body = match l {
        L::Faleth => return None, // string concat of ints not in the portable int core
        L::Kael => format!("println(\"{s}\".length)"),
        L::Ruven => format!("print(\"{s}\".len());"),
        L::Sylth => format!("print(\"{s}\".count);"),
        L::Gorn => format!("print(len(\"{s}\"))"),
    };
    Some(main_of(l, &body))
}

fn shape_min_max(r: &mut Rng, l: L) -> Option<String> {
    let len = r.n(1, 5) as usize; let xs = r.list(-9, 9, len);
    let lit: Vec<String> = xs.iter().map(|x| x.to_string()).collect();
    let body = match l {
        L::Faleth | L::Sylth => return None,
        L::Kael => format!("println(listOf({}).minOrNull()); println(listOf({}).maxOrNull())", lit.join(","), lit.join(",")),
        L::Ruven => format!("let xs: [i64] = [{}]; print(xs.min()); print(xs.max());", lit.join(",")),
        L::Gorn => format!("let xs = [{}]\nprint(xs.min())\nprint(xs.max())", lit.join(",")),
    };
    Some(main_of(l, &body))
}

fn shape_neg_div(r: &mut Rng, l: L) -> Option<String> {
    // Negative division/modulo — a classic interp/native sign trap. Divisor forced non-zero.
    let a = r.n(-30, 30); let d = r.n(1, 9);
    let body = match l {
        L::Faleth => format!("print((0 - {a}) / {d}); print((0 - {a}) % {d}); return 0;"),
        L::Kael => format!("println((0 - {a}) / {d}); println((0 - {a}) % {d})"),
        L::Ruven => format!("print((0 - {a}) / {d}); print((0 - {a}) % {d});"),
        L::Sylth => format!("print((0 - {a}) / {d}); print((0 - {a}) % {d});"),
        L::Gorn => format!("print((0 - {a}) / {d})\nprint((0 - {a}) % {d})"),
    };
    Some(main_of(l, &body))
}

fn shape_while_sum(r: &mut Rng, l: L) -> Option<String> {
    let n = r.n(0, 6);
    let body = match l {
        L::Faleth => format!("let i = 0; let s = 0; while i < {n} {{ s = s + i; i = i + 1; }} print(s); return 0;"),
        L::Kael => format!("var i = 0; var s = 0\nwhile (i < {n}) {{ s = s + i; i = i + 1 }}\nprintln(s)"),
        L::Ruven => format!("let mut i: i64 = 0; let mut s: i64 = 0; while i < {n} {{ s = s + i; i = i + 1; }} print(s);"),
        L::Sylth => format!("var i: Int = 0; var s: Int = 0; while i < {n} {{ s = s + i; i = i + 1; }}; print(s);"),
        L::Gorn => format!("let i = 0\nlet s = 0\nwhile i < {n} {{ s = s + i\ni = i + 1 }}\nprint(s)"),
    };
    Some(main_of(l, &body))
}

fn shape_sorted(r: &mut Rng, l: L) -> Option<String> {
    let len = r.n(1, 5) as usize; let xs = r.list(-9, 9, len);
    let lit: Vec<String> = xs.iter().map(|x| x.to_string()).collect();
    let body = match l {
        L::Faleth => return None, // no dynamic-list sort in the portable core
        L::Kael => format!("println(listOf({}).sorted().joinToString(\",\"))", lit.join(",")),
        L::Ruven => format!("let xs: [i64] = [{}]; print(xs.sorted()[0]);", lit.join(",")),
        L::Sylth => format!("let xs: [Int] = [{}]; let s = xs.sorted(); print(s[0]);", lit.join(",")),
        L::Gorn => format!("let xs = [{}]\nlet s = xs.sorted()\nprintln(s[0])", lit.join(",")),
    };
    Some(main_of(l, &body))
}

fn shape_distinct(r: &mut Rng, l: L) -> Option<String> {
    // Duplicates guaranteed by drawing from a tiny range.
    let len = r.n(2, 6) as usize; let xs = r.list(0, 2, len);
    let lit: Vec<String> = xs.iter().map(|x| x.to_string()).collect();
    let body = match l {
        L::Faleth => return None,
        L::Kael => format!("println(listOf({}).distinct().size)", lit.join(",")),
        L::Ruven => format!("let xs: [i64] = [{}]; print(xs.distinct().len());", lit.join(",")),
        L::Sylth => return None,
        L::Gorn => format!("let xs = [{}]\nprintln(xs.distinct().len())", lit.join(",")),
    };
    Some(main_of(l, &body))
}

fn shape_filter(r: &mut Rng, l: L) -> Option<String> {
    let len = r.n(1, 5) as usize; let xs = r.list(-9, 9, len);
    let t = r.n(-8, 8);
    let lit: Vec<String> = xs.iter().map(|x| x.to_string()).collect();
    let body = match l {
        L::Faleth => return None,
        L::Kael => format!("println(listOf({}).filter {{ it > {t} }}.size)", lit.join(",")),
        L::Ruven => format!("let xs: [i64] = [{}]; print(xs.filter(|x| x > {t}).len());", lit.join(",")),
        L::Sylth => format!("let xs: [Int] = [{}]; print(xs.filter {{ x in x > {t} }}.count)", lit.join(",")),
        L::Gorn => format!("let xs = [{}]\nprintln(xs.filter(|x| x > {t}).len())", lit.join(",")),
    };
    Some(main_of(l, &body))
}

fn shape_fold(r: &mut Rng, l: L) -> Option<String> {
    let len = r.n(1, 5) as usize; let xs = r.list(-9, 9, len);
    let init = r.n(-5, 5);
    let lit: Vec<String> = xs.iter().map(|x| x.to_string()).collect();
    let body = match l {
        L::Faleth => return None,
        L::Kael => format!("println(listOf({}).fold({init}) {{ a, b -> a + b }})", lit.join(",")),
        L::Ruven => format!("let xs: [i64] = [{}]; print(xs.fold({init}, |a, b| a + b));", lit.join(",")),
        L::Sylth => format!("let xs: [Int] = [{}]; print(xs.reduce({init}) {{ a, x in a + x }})", lit.join(",")),
        L::Gorn => format!("let xs = [{}]\nprintln(xs.fold({init}, |a, b| a + b))", lit.join(",")),
    };
    Some(main_of(l, &body))
}

fn shape_index_of(r: &mut Rng, l: L) -> Option<String> {
    let len = r.n(1, 5) as usize; let xs = r.list(0, 9, len);
    let needle = r.n(0, 9);
    let t = r.n(0, 9);
    let _ = t;
    let lit: Vec<String> = xs.iter().map(|x| x.to_string()).collect();
    let body = match l {
        L::Faleth => return None,
        L::Kael => format!("println(listOf({}).indexOf({needle}))", lit.join(",")),
        L::Ruven => return None,
        L::Sylth => return None,
        L::Gorn => format!("let xs = [{}]\nprintln(xs.indexOf({needle}))", lit.join(",")),
    };
    Some(main_of(l, &body))
}

fn shape_str_case(r: &mut Rng, l: L) -> Option<String> {
    let a = r.n(0, 25);
    let s = format!("{}abc", (b'a' + (a as u8) % 26) as char);
    let body = match l {
        L::Faleth => return None,
        L::Kael => format!("println(\"{s}\".upper()); println(\"{s}\".lower())"),
        L::Ruven => return None,
        L::Sylth => format!("print(\"{s}\".upper()); print(\"{s}\".lower())"),
        L::Gorn => format!("println(\"{s}\".upper())\nprintln(\"{s}\".lower())"),
    };
    Some(main_of(l, &body))
}

fn shape_reversed(r: &mut Rng, l: L) -> Option<String> {
    let len = r.n(1, 5) as usize; let xs = r.list(-9, 9, len);
    let lit: Vec<String> = xs.iter().map(|x| x.to_string()).collect();
    let body = match l {
        L::Faleth => return None,
        L::Kael => format!("println(listOf({}).reversed().joinToString(\",\"))", lit.join(",")),
        L::Ruven => format!("let xs: [i64] = [{}]; print(xs.reversed()[0]);", lit.join(",")),
        L::Sylth => format!("let xs: [Int] = [{}]; let r = xs.reversed(); print(r[0]);", lit.join(",")),
        L::Gorn => format!("let xs = [{}]\nlet r = xs.reversed()\nprintln(r[0])", lit.join(",")),
    };
    Some(main_of(l, &body))
}

fn shape_contains(r: &mut Rng, l: L) -> Option<String> {
    let len = r.n(1, 5) as usize; let xs = r.list(0, 9, len);
    let needle = r.n(0, 9);
    let lit: Vec<String> = xs.iter().map(|x| x.to_string()).collect();
    let body = match l {
        L::Faleth => return None,
        L::Kael => format!("println(listOf({}).contains({needle}))", lit.join(",")),
        L::Ruven => return None,
        L::Sylth => return None,
        L::Gorn => format!("let xs = [{}]\nprintln(xs.contains({needle}))", lit.join(",")),
    };
    Some(main_of(l, &body))
}

fn shape_nested_sum(r: &mut Rng, l: L) -> Option<String> {
    let a = r.n(0, 9); let b = r.n(0, 9); let c = r.n(0, 9); let d = r.n(0, 9);
    let body = match l {
        L::Faleth => return None,
        L::Kael => format!("val m = listOf(listOf({a},{b}), listOf({c},{d}))\nprintln(m[0][0] + m[1][1])"),
        L::Ruven => return None,
        L::Sylth => format!("let m: [[Int]] = [[{a},{b}],[{c},{d}]]\nprint(m[0][0] + m[1][1])"),
        L::Gorn => format!("let m = [[{a},{b}],[{c},{d}]]\nprintln(m[0][0] + m[1][1])"),
    };
    Some(main_of(l, &body))
}

fn shape_map_dedup(r: &mut Rng, l: L) -> Option<String> {
    // Duplicate keys drawn from a tiny range force the dedup path.
    let k1 = r.n(0, 2); let v1 = r.n(0, 50); let k2 = r.n(0, 2); let v2 = r.n(0, 50);
    let body = match l {
        L::Faleth => return None,
        L::Kael => format!("val m = mapOf({k1} to {v1}, {k2} to {v2})\nprintln(m.size); println(m[{k1}])"),
        L::Ruven => return None,
        L::Sylth => return None,
        L::Gorn => format!("let m = {{{k1}: {v1}, {k2}: {v2}}}\nprintln(m.keys().len())\nprintln(m[{k1}])"),
    };
    Some(main_of(l, &body))
}

fn main_of(l: L, body: &str) -> String {
    match l {
        L::Faleth => format!("fn main() -> i64 {{ {body} }}"),
        L::Kael => format!("fun main() {{ {body} }}"),
        L::Ruven => format!("fn main() {{ {body} }}"),
        L::Sylth => format!("func main() {{ {body} }}"),
        L::Gorn => format!("func main() {{ {body} }}"),
    }
}

const SHAPES: &[(&str, Shape)] = &[
    ("arith", shape_arith),
    ("cmp", shape_cmp),
    ("list_sum", shape_list_sum),
    ("list_map", shape_list_map),
    ("str_len", shape_str_len),
    ("min_max", shape_min_max),
    ("neg_div", shape_neg_div),
    ("while_sum", shape_while_sum),
    ("sorted", shape_sorted),
    ("distinct", shape_distinct),
    ("filter", shape_filter),
    ("fold", shape_fold),
    ("index_of", shape_index_of),
    ("str_case", shape_str_case),
    ("reversed", shape_reversed),
    ("contains", shape_contains),
    ("nested_sum", shape_nested_sum),
    ("map_dedup", shape_map_dedup),
];

#[test]
fn all_languages_interp_equals_native() {
    let mut fails = Vec::new();
    let mut tested = 0usize;
    for seed in 1..=40u64 {
        for (sname, shape) in SHAPES {
            for &lang in ALL {
                let mut r = Rng::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (tag(lang).len() as u64));
                let Some(src) = shape(&mut r, lang) else { continue };
                let i = match interp(lang, &src) { Ok(v) => v, Err(_) => continue }; // unsupported: skip
                let n = match native(lang, &src) { Ok(v) => v, Err(e) => { fails.push(format!("[{sname}/{}] native err: {e}\n   src={src}", tag(lang))); continue; } };
                tested += 1;
                if norm(&i) != norm(&n) {
                    fails.push(format!("[{sname}/{}] interp={i} native={n}\n   src={src}", tag(lang)));
                }
                if fails.len() > 10 { break; }
            }
        }
        if fails.len() > 10 { break; }
    }
    eprintln!("xdiff: tested={tested} combos");
    assert!(tested >= 400, "expected to test many (lang,shape) combos, tested={tested}");
    assert!(fails.is_empty(), "cross-language interp/native divergence:\n{}", fails.join("\n"));
}
