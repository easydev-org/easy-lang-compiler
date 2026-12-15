//! **Direct SSA compiler for the gorn5 / kael5 / dorn5 dialects** — the same
//! surface as `ir::mini`, but it emits the canonical [`crate::ssa::Program`] directly (no
//! intermediate stack IR). This lets the script dialects reach SSA without a stack-IR round trip.
//!
//! It reuses the `FnBuilder` (virtual registers + block params) so `if`/`while`/`for`/
//! `break`/`continue` thread live variables through phis automatically.

use crate::ssa::{BinOp, FnBuilder, Program as SsaProgram, ProgramBuilder, Reg, Ty, VecOp};
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use alloc::rc::Rc;
use core::cell::RefCell;

#[derive(Clone, Debug, PartialEq)]
enum Tk { Int(i64), Str(String), Id(String), Op(String) }

fn lex(src: &str) -> Vec<Tk> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut o = Vec::new();
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() { i += 1; continue; }
        if c == b'#' { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
        if c.is_ascii_digit() {
            let s = i; while i < b.len() && b[i].is_ascii_digit() { i += 1; }
            o.push(Tk::Int(core::str::from_utf8(&b[s..i]).unwrap().parse().unwrap_or(0)));
            continue;
        }
        if c == b'"' { i += 1; let s = i; while i < b.len() && b[i] != b'"' { i += 1; }
            o.push(Tk::Str(core::str::from_utf8(&b[s..i]).unwrap_or("").to_string())); i += 1; continue; }
        if c.is_ascii_alphabetic() || c == b'_' {
            let s = i; while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1; }
            o.push(Tk::Id(core::str::from_utf8(&b[s..i]).unwrap().to_string())); continue;
        }
        if c == b'=' && i + 1 < b.len() && b[i + 1] == b'=' { o.push(Tk::Op("==".into())); i += 2; continue; }
        if c == b'!' && i + 1 < b.len() && b[i + 1] == b'=' { o.push(Tk::Op("!=".into())); i += 2; continue; }
        if c == b'<' && i + 1 < b.len() && b[i + 1] == b'=' { o.push(Tk::Op("<=".into())); i += 2; continue; }
        if c == b'>' && i + 1 < b.len() && b[i + 1] == b'=' { o.push(Tk::Op(">=".into())); i += 2; continue; }
        if c == b'<' && i + 1 < b.len() && b[i + 1] == b'<' { o.push(Tk::Op("<<".into())); i += 2; continue; }
        if c == b'>' && i + 1 < b.len() && b[i + 1] == b'>' { o.push(Tk::Op(">>".into())); i += 2; continue; }
        if c == b'^' { o.push(Tk::Op("^".into())); i += 1; continue; }
        if c == b'&' && i + 1 < b.len() && b[i + 1] == b'&' { o.push(Tk::Op("and".into())); i += 2; continue; }
        if c == b'&' { o.push(Tk::Op("&".into())); i += 1; continue; }
        if c == b'|' && i + 1 < b.len() && b[i + 1] == b'|' { o.push(Tk::Op("or".into())); i += 2; continue; }
        if c == b'|' { o.push(Tk::Op("|".into())); i += 1; continue; }
        if c == b'.' && i + 1 < b.len() && b[i + 1] == b'.' { o.push(Tk::Op("..".into())); i += 2; continue; }
        let one = |o: &mut Vec<Tk>, s: &str, i: &mut usize| { o.push(Tk::Op(s.to_string())); *i += 1; };
        match c {
            b'<' => one(&mut o, "<", &mut i), b'>' => one(&mut o, ">", &mut i),
            b'+' => one(&mut o, "+", &mut i), b'-' => one(&mut o, "-", &mut i),
            b'*' => one(&mut o, "*", &mut i), b'/' => one(&mut o, "/", &mut i),
            b'!' => one(&mut o, "!", &mut i),
            b'%' => one(&mut o, "%", &mut i), b'(' => one(&mut o, "(", &mut i),
            b')' => one(&mut o, ")", &mut i), b'[' => one(&mut o, "[", &mut i),
            b']' => one(&mut o, "]", &mut i), b'.' => one(&mut o, ".", &mut i),
            b'{' => one(&mut o, "{", &mut i), b'}' => one(&mut o, "}", &mut i),
            b';' => one(&mut o, ";", &mut i), b',' => one(&mut o, ",", &mut i),
            b':' if i + 1 < b.len() && b[i + 1] == b'=' => { o.push(Tk::Op(":=".into())); i += 2; }
            b':' => one(&mut o, ":", &mut i),
            b'=' => one(&mut o, "=", &mut i),
            _ => { i += 1; }
        }
    }
    o
}

pub struct Dialect { pub print_kw: &'static str }

/// What kind of storage a name refers to.
#[derive(Clone)]
enum Var { Scalar, Array(u16), Vec, StrList, List, ListOfList, Closure, Dict, Record } // Closure = a function value

struct Ci {
    toks: Vec<Tk>,
    /// function name -> index (declaration order)
    fns: BTreeMap<String, u16>,
    /// current function's local kind table
    vars: BTreeMap<String, Var>,
    print_kw: String,
    gens: alloc::collections::BTreeSet<u16>,
    structs: alloc::collections::BTreeMap<String, alloc::vec::Vec<String>>,
    /// Deferred statements (`defer stmt`) registered in the current function, as token ranges, run
    /// LIFO at every `return` and at the end of the function (Go semantics).
    defers: Rc<RefCell<alloc::vec::Vec<alloc::vec::Vec<Tk>>>>,
}

impl Ci {
    fn peek(&self, p: usize) -> Option<&Tk> { self.toks.get(p) }
    fn expect(&self, p: usize, op: &str) -> Result<usize, String> {
        match self.peek(p) { Some(Tk::Op(o)) if o == op => Ok(p + 1), o => Err(alloc::format!("expected `{}`, got {:?}", op, o)) }
    }
}

fn binop_of(op: &str) -> Option<BinOp> {
    Some(match op {
        "+" => BinOp::Add, "-" => BinOp::Sub, "*" => BinOp::Mul, "/" => BinOp::Div, "%" => BinOp::Mod,
        "==" => BinOp::Eq, "!=" => BinOp::Ne, "<" => BinOp::Lt, ">" => BinOp::Gt, "<=" => BinOp::Le, ">=" => BinOp::Ge,
        "&" => BinOp::BitAnd, "|" => BinOp::BitOr, "^" => BinOp::BitXor, "<<" => BinOp::Shl, ">>" => BinOp::Shr,
        _ => return None,
    })
}

/// Parse a full function definition list and compile each to SSA. Entry is `main` (or first).
pub fn compile_program(src: &str, d: &Dialect) -> Result<SsaProgram, String> {
    let toks = lex(src);
    // Pass 1: signatures
    struct Def { name: String, params: Vec<String>, ptypes: Vec<Option<String>>, bs: usize, be: usize, is_gen: bool, is_async: bool }
    let mut defs: Vec<Def> = Vec::new();
    let mut structs: alloc::collections::BTreeMap<String, alloc::vec::Vec<String>> = alloc::collections::BTreeMap::new();
    let mut p = 0usize;
    while p < toks.len() {
        if let Some(Tk::Id(w)) = toks.get(p) {
            if w == "async" && matches!(toks.get(p + 1), Some(Tk::Id(x)) if x == "func" || x == "fn") {
                // async func: parse as a normal func starting at p+1, then mark is_async.
                let mut q = p + 2;
                let name = match toks.get(q) { Some(Tk::Id(n)) => n.clone(), _ => return Err("func name expected".into()) };
                q += 1;
                let mut params = Vec::new();
                if matches!(toks.get(q), Some(Tk::Op(o)) if o == "(") {
                    q += 1;
                    while !matches!(toks.get(q), Some(Tk::Op(o)) if o == ")") { if let Some(Tk::Id(pn)) = toks.get(q) { params.push(pn.clone()); } q += 1; }
                    q += 1;
                }
                while !matches!(toks.get(q), Some(Tk::Op(o)) if o == "{") { if q >= toks.len() { return Err("func body expected".into()); } q += 1; }
                q += 1;
                let bs = q;
                let mut depth = 1;
                while q < toks.len() { match toks.get(q) { Some(Tk::Op(o)) if o == "{" => depth += 1, Some(Tk::Op(o)) if o == "}" => { depth -= 1; if depth == 0 { break; } }, _ => {} } q += 1; }
                let is_gen = (bs..q).any(|t| matches!(toks.get(t), Some(Tk::Id(w)) if w == "yield"));
                let ptypes: alloc::vec::Vec<Option<String>> = params.iter().map(|_| None).collect(); defs.push(Def { name, params, ptypes, bs, be: q, is_gen, is_async: true });
                p = q + 1;
                continue;
            }
            if w == "struct" {
                // `struct Name { f: T, g: U }` — collect field names (types are i64-ish/untyped here).
                let sname = match toks.get(p + 1) { Some(Tk::Id(n)) => n.clone(), _ => return Err("struct name expected".into()) };
                let mut q = p + 2;
                while !matches!(toks.get(q), Some(Tk::Op(o)) if o == "{") { q += 1; }
                q += 1;
                let mut fields: alloc::vec::Vec<String> = alloc::vec::Vec::new();
                // fields separated by `,`/`;`; each `name : type`
                let mut expect_name = true;
                while q < toks.len() {
                    match toks.get(q).cloned() {
                        Some(Tk::Op(o)) if o == "}" => { q += 1; break; }
                        Some(Tk::Op(o)) if o == "," || o == ";" => { expect_name = true; q += 1; }
                        Some(Tk::Id(n)) if expect_name => { fields.push(n); expect_name = false; q += 1; }
                        Some(_) => { q += 1; }
                        None => break,
                    }
                }
                structs.insert(sname, fields);
                p = q;
                continue;
            }
            if w == "func" || w == "fn" {
                let name = match toks.get(p + 1) { Some(Tk::Id(n)) => n.clone(), _ => return Err("func name expected".into()) };
                let mut q = p + 2;
                let mut params = Vec::new();
                let mut ptypes: alloc::vec::Vec<Option<String>> = alloc::vec::Vec::new();
                if matches!(toks.get(q), Some(Tk::Op(o)) if o == "(") {
                    q += 1;
                    while !matches!(toks.get(q), Some(Tk::Op(o)) if o == ")") {
                        if matches!(toks.get(q), Some(Tk::Op(o)) if o == ",") { q += 1; continue; }
                        if let Some(Tk::Id(pn)) = toks.get(q) {
                            // Reserved words are never a parameter name.
                            if matches!(pn.as_str(), "int"|"i64"|"i32"|"f64"|"str"|"string"|"bool"|"ref"|"func"|"fn") { q += 1; continue; }
                            params.push(pn.clone());
                            let mut t = q + 1; let mut ptype: Option<String> = None;
                            if matches!(toks.get(t), Some(Tk::Op(o)) if o == ":") {
                                // Kotlin/Rust-style `name: Type`.
                                t += 1; if matches!(toks.get(t), Some(Tk::Id(r)) if r == "ref") { t += 1; }
                                if let Some(Tk::Id(tn)) = toks.get(t) { ptype = Some(tn.clone()); t += 1; }
                            } else if let Some(Tk::Id(tn)) = toks.get(t).cloned() {
                                // Go-style `name Type` (no colon), e.g. `func fib(n int)`.
                                // The token after `name` is a TYPE iff it is followed by a
                                // delimiter (`,` `)`) — that distinguishes `n int` (int is the
                                // type) from `a, b int` (a and b are both names).
                                let ends_param = matches!(toks.get(t + 1), Some(Tk::Op(o)) if o == "," || o == ")");
                                if ends_param {
                                    ptype = Some(tn); t += 1;
                                }
                            }
                            ptypes.push(ptype);
                            q = t; // skip past `[:] [ref] Type`
                            continue;
                        }
                        q += 1;
                    }
                    q += 1;
                }
                while !matches!(toks.get(q), Some(Tk::Op(o)) if o == "{") { if q >= toks.len() { return Err("func body expected".into()); } q += 1; }
                q += 1;
                let bs = q;
                let mut depth = 1;
                while q < toks.len() {
                    match toks.get(q) { Some(Tk::Op(o)) if o == "{" => depth += 1, Some(Tk::Op(o)) if o == "}" => { depth -= 1; if depth == 0 { break; } }, _ => {} }
                    q += 1;
                }
                let is_gen = (bs..q).any(|t| matches!(toks.get(t), Some(Tk::Id(w)) if w == "yield"));
                defs.push(Def { name, params, ptypes, bs, be: q, is_gen, is_async: false });
                p = q + 1;
                continue;
            }
        }
        p += 1;
    }
    if defs.is_empty() { return Err("no functions".into()); }
    let main_pos = defs.iter().position(|d| d.name == "main").unwrap_or(0);
    defs.swap(0, main_pos);
    let mut fns: BTreeMap<String, u16> = BTreeMap::new();
    for (i, d) in defs.iter().enumerate() { fns.insert(d.name.clone(), i as u16); }

    let dialect_pk = d.print_kw;
    let mut pb = ProgramBuilder::new();
    let gens: alloc::collections::BTreeSet<u16> = defs.iter().enumerate().filter(|(_, d)| d.is_gen).map(|(i, _)| i as u16).collect();
    for d in &defs {
        let params: Vec<(&str, Ty)> = d.params.iter().enumerate().map(|(i, p)| {
            let t = match d.ptypes.get(i).and_then(|t| t.as_ref()).map(|s| s.as_str()) {
                Some("str") | Some("String") | Some("string") => Ty::Str,
                Some("bool") | Some("Bool") => Ty::Bool,
                _ => Ty::I64,
            };
            (p.as_str(), t)
        }).collect();
        let mut b = FnBuilder::new(&d.name, &params);
        b.gens = gens.clone();
        let mut ci = Ci { toks: toks[d.bs..d.be].to_vec(), fns: fns.clone(), vars: BTreeMap::new(), print_kw: dialect_pk.to_string(), gens: gens.clone(), structs: structs.clone(), defers: Rc::new(RefCell::new(alloc::vec::Vec::new())) };
        for (idx, pn) in d.params.iter().enumerate() {
            let is_rec = d.ptypes.get(idx).and_then(|t| t.as_ref()).map(|t| ci.structs.contains_key(t)).unwrap_or(false);
            ci.vars.insert(pn.clone(), if is_rec { Var::Record } else { Var::Scalar });
        }
        let mut q = 0usize;
        while q < ci.toks.len() { q = stmt(&mut b, &mut ci, q)?; }
        // Run any still-registered defers at function end (fall-through / after a trailing return
        // already cleared them). Only emit if the block hasn't terminated.
        if !b.is_terminated() { run_defers(&mut b, &mut ci)?; }
        // fall-through returns 0 (Halt handled by finish)
        pb.add(b.finish());
    }
    pb.build()
}

/// End index (exclusive) of ONE statement (call / method-call / expression) starting at `p`. The
/// lexer drops newlines, so a statement is bounded by: a `;`, a closing `}` at depth 0, OR the end of
/// a balanced `(...)` / `[...]` call chain (method calls `.m(..)` continue the statement).
fn single_stmt_end(toks: &[Tk], p: usize) -> usize {
    let mut q = p;
    let mut depth = 0i32;
    let mut saw_paren = false;
    while q < toks.len() {
        match &toks[q] {
            Tk::Op(o) if o == "(" || o == "[" || o == "{" => { depth += 1; if o == "(" { saw_paren = true; } }
            Tk::Op(o) if o == ")" || o == "]" || o == "}" => {
                if depth == 0 { break; } // stray close: end of this statement
                depth -= 1;
                if depth == 0 && saw_paren {
                    // After the closing paren, continue only across `.method(...)` / `[i]` chains.
                    let mut r = q + 1;
                    if matches!(toks.get(r), Some(Tk::Op(x)) if x == "." || x == "[") { q += 1; continue; }
                    let _ = r; let _ = &mut r;
                    return q + 1;
                }
            }
            Tk::Op(o) if o == ";" && depth == 0 => return q + 1,
            _ => {}
        }
        q += 1;
    }
    q
}

/// End index (exclusive) of a single statement starting at `p`: up to a `;` at depth 0, or a balanced
/// `{ .. }` block (inclusive) for control statements, or a following `}` / end of tokens.
fn stmt_end_index(toks: &[Tk], p: usize) -> Result<usize, String> {
    let mut q = p;
    let mut depth = 0i32;
    let mut saw_brace = false;
    while q < toks.len() {
        match &toks[q] {
            Tk::Op(o) if o == "{" => { depth += 1; saw_brace = true; }
            Tk::Op(o) if o == "}" => {
                if depth == 0 { break; }
                depth -= 1;
                if depth == 0 && saw_brace { q += 1; break; }
            }
            Tk::Op(o) if o == ";" && depth == 0 => { q += 1; break; }
            _ => {}
        }
        q += 1;
    }
    Ok(q)
}

/// Run the function's deferred statements in LIFO order (Go semantics), each on a clone of `ci` so
/// the defer bodies share names/fns but don't disturb the live statement stream.
fn run_defers(b: &mut FnBuilder, ci: &mut Ci) -> Result<(), String> {
    let list: Vec<Vec<Tk>> = ci.defers.borrow().clone();
    if list.is_empty() { return Ok(()); }
    // Run in LIFO order; take a snapshot so re-entrancy does not double-run.
    ci.defers.borrow_mut().clear();
    for toks in list.into_iter().rev() {
        let mut dc = Ci { toks, fns: ci.fns.clone(), vars: ci.vars.clone(), print_kw: ci.print_kw.clone(), gens: ci.gens.clone(), structs: ci.structs.clone(), defers: Rc::new(RefCell::new(alloc::vec::Vec::new())) };
        let mut q = 0usize;
        while q < dc.toks.len() { q = stmt(b, &mut dc, q)?; if q == 0 { break; } }
    }
    Ok(())
}


/// Best-effort root variable name of an expression starting at token `p` (for dict-vs-list checks).
fn extract_root_name(ci: &Ci, p: usize) -> &str {
    match ci.peek(p) { Some(Tk::Id(n)) => n.as_str(), _ => "" }
}

fn gen_sort_inplace(b: &mut FnBuilder, list: Reg) {
    let len = b.coll_op(crate::ssa::CollOp::Len, &[list]);
    let one = b.const_i64(1);
    let oi = b.ref_new(one);
    let _ = b.while_loop(
        |bb| { let o = bb.ref_get(oi); Ok(bb.bin(BinOp::Lt, o, len)) },
        |bb| {
            let o = bb.ref_get(oi);
            // Store the key in a CELL so it survives control flow (a plain reg defined in one block
            // and used in nested-loop blocks is not threaded as a block param by while_loop).
            let key = bb.coll_op(crate::ssa::CollOp::ListGet, &[list, o]);
            let oim = bb.bin(BinOp::Sub, o, one);
            let jc = bb.ref_new(oim);
            let _ = bb.while_loop(
                |cb| {
                    let j = cb.ref_get(jc); let z = cb.const_i64(0);
                    // Short-circuit: only read list[j] when j >= 0 (Bin::And does NOT short-circuit,
                    // and list[-1] would yield Unit -> a runtime type error in the interpreter).
                    let ge = cb.bin(BinOp::Ge, j, z);
                    let res = cb.ref_new(z);
                    cb.if_else(ge, |e| {
                        let jv = e.coll_op(crate::ssa::CollOp::ListGet, &[list, j]);
                        let gt = e.bin(BinOp::Gt, jv, key);
                        e.ref_set(res, gt); Ok(())
                    }, |_| Ok(())).map_err(|_| ()).ok();
                    Ok(cb.ref_get(res))
                },
                |cb| { let j = cb.ref_get(jc); let jv = cb.coll_op(crate::ssa::CollOp::ListGet, &[list, j]); let j1 = cb.bin(BinOp::Add, j, one); cb.coll_op(crate::ssa::CollOp::DictSet, &[list, j1, jv]); let jm = cb.bin(BinOp::Sub, j, one); cb.ref_set(jc, jm); Ok(()) },
            );
            let j = bb.ref_get(jc); let j1 = bb.bin(BinOp::Add, j, one);
            bb.coll_op(crate::ssa::CollOp::DictSet, &[list, j1, key]);
            let no = bb.bin(BinOp::Add, o, one); bb.ref_set(oi, no);
            Ok(())
        },
    );
}

fn stmt(b: &mut FnBuilder, ci: &mut Ci, p: usize) -> Result<usize, String> {
    if matches!(ci.peek(p), Some(Tk::Id(w)) if w == "struct") {
        // skip `struct Name { ... }` inside a block
        let mut q = p + 1;
        while q < ci.toks.len() && !matches!(ci.peek(q), Some(Tk::Op(o)) if o == "{") { q += 1; }
        let mut depth = 0i32;
        while q < ci.toks.len() {
            match ci.peek(q) { Some(Tk::Op(o)) if o == "{" => depth += 1, Some(Tk::Op(o)) if o == "}" => { depth -= 1; if depth == 0 { q += 1; break; } }, _ => {} }
            q += 1;
        }
        return Ok(q);
    }
    match ci.peek(p) {
        Some(Tk::Id(w)) if w == "if" => go_stmt_if(b, ci, p),
        Some(Tk::Id(w)) if w == "defer" => {
            // `defer <stmt>`: capture ONE following statement (a call / method-call / expression —
            // the lexer drops newlines, so bound it structurally by balanced `(...)`), and run it LIFO
            // at each `return` and at the end of the function (Go semantics).
            let stmt_start = p + 1;
            let stmt_end = single_stmt_end(&ci.toks, stmt_start);
            let toks = ci.toks[stmt_start..stmt_end].to_vec();
            ci.defers.borrow_mut().push(toks);
            Ok(stmt_end)
        }
        Some(Tk::Id(w)) if w == "delete" => {
            // `delete(m, key)` — remove a key from a dict in place (Go's delete builtin).
            let mut q = p + 1;
            q = ci.expect(q, "(")?;
            let (dict, nq) = bool_expr(b, ci, q)?; q = nq;
            q = ci.expect(q, ",")?;
            let (key, nq2) = bool_expr(b, ci, q)?; q = nq2;
            q = ci.expect(q, ")")?;
            b.coll_op(crate::ssa::CollOp::DictRemove, &[dict, key]);
            Ok(q)
        }
        Some(Tk::Id(w)) if w == "break" => { b.break_loop().map_err(|e| alloc::format!("{}", e))?; Ok(p + 1) }
        Some(Tk::Id(w)) if w == "continue" => { b.continue_loop().map_err(|e| alloc::format!("{}", e))?; Ok(p + 1) }
        Some(Tk::Id(w)) if w == "switch" => go_stmt_switch(b, ci, p),
        Some(Tk::Id(w)) if w == "while" => {
            let p = p + 1;
            // extract condition tokens up to `{` and body to matching `}`
            let mut q = p;
            while !matches!(ci.peek(q), Some(Tk::Op(o)) if o == "{") { if q >= ci.toks.len() { return Err("while body expected".into()); } q += 1; }
            let cond_toks = ci.toks[p..q].to_vec();
            let body_start = ci.expect(q, "{")?;
            let body_end = match_brace(&ci.toks, body_start)?;
            let body_toks = ci.toks[body_start..body_end].to_vec();
            let vars_snap = ci.vars.clone();
            let fns = ci.fns.clone(); let pk = ci.print_kw.clone();
            let mut cond_ci = Ci { toks: cond_toks, fns: fns.clone(), vars: vars_snap.clone(), print_kw: pk.clone(), gens: ci.gens.clone(), structs: ci.structs.clone(), defers: ci.defers.clone() };
            let mut body_ci = Ci { toks: body_toks, fns: fns, vars: vars_snap, print_kw: pk, gens: ci.gens.clone(), structs: ci.structs.clone(), defers: ci.defers.clone() };
            b.while_loop(
                |bb| {
                    let (c, _) = bool_expr(bb, &mut cond_ci, 0).map_err(crate::ssa::SsaError::Msg)?;
                    Ok(c)
                },
                |bb| {
                    let mut q = 0usize;
                    while q < body_ci.toks.len() { q = stmt(bb, &mut body_ci, q).map_err(crate::ssa::SsaError::Msg)?; }
                    Ok(())
                },
            ).map_err(|e| alloc::format!("{}", e))?;
            Ok(body_end + 1)
        }
        Some(Tk::Id(w)) if w == "for" => go_stmt_for(b, ci, p),
        Some(Tk::Id(w)) if w.as_str() == ci.print_kw.trim() || w == "print" || w == "println" || w == "write" => {
            let mut p = p + 1;
            if matches!(ci.peek(p), Some(Tk::Op(o)) if o == "(") { p += 1; }
            let (r, np) = bool_expr(b, ci, p)?;
            p = np;
            if matches!(ci.peek(p), Some(Tk::Op(o)) if o == ")") { p += 1; }
            b.print(r);
            Ok(p)
        }
        Some(Tk::Id(w)) if w == "let" || w == "var" || w == "val" => {
            let mut p = p + 1;
            // Multi-bind destructuring: `let a, b = f()` where f returns multiple values (a list).
            // Detect a `, name` run before `=`; take the RHS once, bind `a = rhs[0]`, `b = rhs[1]`, ...
            {
                let mut q = p;
                if matches!(ci.peek(q), Some(Tk::Id(_))) {
                    q += 1;
                    let mut names = alloc::vec::Vec::new();
                    let first = match ci.peek(p) { Some(Tk::Id(n)) => n.clone(), _ => unreachable!() };
                    names.push(first);
                    while matches!(ci.peek(q), Some(Tk::Op(o)) if o == ",") && matches!(ci.peek(q + 1), Some(Tk::Id(_))) {
                        if let Some(Tk::Id(n)) = ci.peek(q + 1) { names.push(n.clone()); }
                        q += 2;
                    }
                    if names.len() > 1 && matches!(ci.peek(q), Some(Tk::Op(o)) if o == "=") {
                        let mut rp = q + 1;
                        let (rhs, nrp) = bool_expr(b, ci, rp)?;
                        // The RHS is a NewList [v0, v1, ...]; read each element out.
                        for (i, nm) in names.iter().enumerate() {
                            let idx = b.const_i64(i as i64);
                            let el = b.coll_op(crate::ssa::CollOp::ListGet, &[rhs, idx]);
                            b.define(nm, el);
                            ci.vars.insert(nm.clone(), Var::Scalar);
                        }
                        rp = nrp;
                        return Ok(rp);
                    }
                }
            }
            let name = match ci.peek(p) { Some(Tk::Id(n)) => { p += 1; n.clone() }, _ => return Err("name expected".into()) };
            // array decl `name : [T; N]` — a FIXED array with a compile-time size. Only this form
            // allocates zeros eagerly; `name : [T]` (no `;`, a dynamic list) must fall through so its
            // `= [a, b, c]` initializer is honoured (previously BOTH forms were zero-allocated and
            // the initializer dropped, so `let xs: [i64] = [1,2,3]` became an empty array).
            if matches!(ci.peek(p), Some(Tk::Op(o)) if o == ":") && matches!(ci.peek(p + 1), Some(Tk::Op(o)) if o == "[") {
                let mut q = p + 2;
                while !matches!(ci.peek(q), Some(Tk::Op(o)) if o == ";" || o == "]") { q += 1; }
                if matches!(ci.peek(q), Some(Tk::Op(o)) if o == ";") {
                    let nv = match ci.peek(q + 1) { Some(Tk::Int(v)) => *v as u16, _ => return Err("array size expected".into()) };
                    q += 2;
                    while !matches!(ci.peek(q), Some(Tk::Op(o)) if o == "]") { q += 1; }
                    q += 1;
                    let dim = b.const_i64(nv as i64);
                    let arr = b.zeros(&[dim]);
                    b.define(&name, arr);
                    ci.vars.insert(name, Var::Array(nv));
                    return Ok(q);
                }
                // `[T]` dynamic list: skip the `: [T]` type annotation and continue to the
                // normal `= [literal]` parsing below (don't allocate).
                while !matches!(ci.peek(q), Some(Tk::Op(o)) if o == "]") { q += 1; }
                q += 1; // past `]`
                p = q;
            }
            // `let p: StructName;` or `let p: StructName = ...` — a record local.
            if matches!(ci.peek(p), Some(Tk::Op(o)) if o == ":") {
                if let Some(Tk::Id(tname)) = ci.peek(p + 1).cloned() {
                    if ci.structs.contains_key(&tname) {
                        let fields = ci.structs.get(&tname).cloned().unwrap_or_default();
                        let mut regs: alloc::vec::Vec<(String, Reg)> = alloc::vec::Vec::new();
                        for f in &fields { let z = b.const_i64(0); regs.push((f.clone(), z)); }
                        let refs: alloc::vec::Vec<(&str, Reg)> = regs.iter().map(|(k, r)| (k.as_str(), *r)).collect();
                        let rec = b.new_rec(&refs);
                        let cell = b.ref_new(rec);
                        b.define(&name, cell);
                        ci.vars.insert(name, Var::Record);
                        return Ok(p + 2);
                    }
                }
            }
            // `name: {K: V}` map type annotation — skip it (balanced `{...}`) and continue to the
            // `= {literal}` initializer so the var is classified as a dict (like `[T]` is skipped).
            if matches!(ci.peek(p), Some(Tk::Op(o)) if o == ":") && matches!(ci.peek(p + 1), Some(Tk::Op(o)) if o == "{") {
                let mut q = p + 1;
                let mut depth = 0i32;
                while q < ci.toks.len() {
                    match ci.peek(q) {
                        Some(Tk::Op(o)) if o == "{" => depth += 1,
                        Some(Tk::Op(o)) if o == "}" => { depth -= 1; if depth == 0 { q += 1; break; } }
                        _ => {}
                    }
                    q += 1;
                }
                p = q;
            }
            // `let x: i64 = 5` (or : bool / : str / : someModuleType) — skip a scalar type
            // annotation so the initializer is honoured. (Structured types `[T]`, records, maps
            // were already consumed above.) Without this, `let x: i64 = 5` dropped the init and
            // printed 0.
            if matches!(ci.peek(p), Some(Tk::Op(o)) if o == ":") {
                if let Some(Tk::Id(_)) = ci.peek(p + 1) {
                    p += 2;
                }
            }
            if matches!(ci.peek(p), Some(Tk::Op(o)) if o == "=") { p += 1; }
            // `let f = nameOfFunction` -> a first-class closure value (function pointer).
            if let Some(Tk::Id(fname)) = ci.peek(p).cloned() {
                let next_is_term = matches!(ci.peek(p + 1), Some(Tk::Op(o)) if o == ";" || o == "}");
                if next_is_term {
                    if let Some(&fi) = ci.fns.get(&fname) {
                        let cl = b.make_closure(fi, &[]);
                        b.define(&name, cl);
                        ci.vars.insert(name, Var::Closure);
                        return Ok(p + 1);
                    }
                }
            }
            // Detect `... .split(...)` initialiser -> mark the var as a string-list (so later [i]/.len()
            // use list ops, giving string elements) rather than a numeric array.
            let is_record_lit = { if let (Some(Tk::Id(tn)), Some(Tk::Op(o))) = (ci.peek(p).cloned(), ci.peek(p + 1).cloned()) { o == "{" && ci.structs.contains_key(&tn) } else { false } };
            let is_vec = { let mut q = p; let mut found = false; while let Some(t) = ci.peek(q) { match t { Tk::Op(o) if o == ";" || o == "}" => break, Tk::Id(id) if id == "vec_new" => { found = true; break; }, _ => {} } q += 1; } found };
            let is_split = { let mut q = p; let mut found = false; while let Some(t) = ci.peek(q) { match t { Tk::Op(o) if o == ";" || o == "}" => break, Tk::Id(id) if id == "split" => { found = true; break; }, _ => {} } q += 1; } found };
            let is_list_lit = matches!(ci.peek(p), Some(Tk::Op(o)) if o == "[");
            let is_dict_lit = matches!(ci.peek(p), Some(Tk::Op(o)) if o == "{");
            // Producing methods that yield a list (reversed/sorted) also mark the var as a list.
            let is_gen_call = { if let (Some(Tk::Id(fname)), Some(Tk::Op(o))) = (ci.peek(p).cloned(), ci.peek(p + 1).cloned()) { if o == "(" { ci.fns.get(&fname).map(|fi| ci.gens.contains(fi)).unwrap_or(false) } else { false } } else { false } };
            let is_dict = { let mut q = p; let mut found = false; while let Some(t) = ci.peek(q) { match t { Tk::Op(o) if o == ";" || o == "}" => break, Tk::Id(id) if id == "associateBy" || id == "associateWith" || id == "groupBy" => { found = true; break; }, _ => {} } q += 1; } found };
            let is_listoflist = { let mut q = p; let mut found = false; while let Some(t) = ci.peek(q) { match t { Tk::Op(o) if o == ";" || o == "}" => break, Tk::Id(id) if id == "zip" || id == "enumerate" || id == "chunked" || id == "windowed" || id == "partition" => { found = true; break; }, _ => {} } q += 1; } found };
            let is_list_method = { let mut q = p; let mut found = false; while let Some(t) = ci.peek(q) { match t { Tk::Op(o) if o == ";" || o == "}" => break, Tk::Id(id) if id == "reversed" || id == "reverse" || id == "sorted" || id == "map" || id == "filter" || id == "distinct" || id == "take" || id == "drop" || id == "skip" || id == "zip" || id == "enumerate" || id == "flatten" || id == "flatMap" || id == "zipWith" => { found = true; break; }, _ => {} } q += 1; } found };
            let (r, np) = bool_expr(b, ci, p)?;
            b.define(&name, r);
            ci.vars.insert(name, if is_record_lit { Var::Record } else if is_vec { Var::Vec } else if is_split { Var::StrList } else if is_dict || is_dict_lit { Var::Dict } else if is_listoflist { Var::ListOfList } else if is_list_lit || is_list_method || is_gen_call { Var::List } else { Var::Scalar });
            Ok(np)
        }
        Some(Tk::Id(w)) if w == "send" => {
            let mut p = p + 1;
            let (v, nq) = cmp_expr(b, ci, p)?; p = nq;
            if matches!(ci.peek(p), Some(Tk::Id(k)) if k == "to") { p += 1; }
            let to = match ci.peek(p) { Some(Tk::Int(n)) => { p += 1; *n }, _ => 0 };
            let tor = b.const_i64(to);
            b.send_msg_to(tor, v);
            Ok(p)
        }
        Some(Tk::Id(w)) if w == "recv" => {
            let mut p = p + 1;
            // optional target name: `recv name`
            let r = b.recv_msg();
            if let Some(Tk::Id(name)) = ci.peek(p).cloned() { b.define(&name, r); ci.vars.insert(name, Var::Scalar); p += 1; }
            Ok(p)
        }
        Some(Tk::Id(w)) if w == "yield" => {
            let mut p = p + 1;
            let (r, np) = bool_expr(b, ci, p)?;
            b.yield_val(r);
            Ok(np)
        }
        Some(Tk::Id(w)) if w == "return" => {
            let p = p + 1;
            if matches!(ci.peek(p), Some(Tk::Op(o)) if o == "}") {
                run_defers(b, ci)?;
                let z = b.const_i64(0); b.ret(z); Ok(p)
            } else {
                let (r, mut np) = bool_expr(b, ci, p)?;
                // Multiple return values: `return a, b, c` -> build a list [a, b, c] and return it
                // (callers destructure with `let x, y = f()`). A single value returns as before.
                let mut regs = alloc::vec::Vec::new();
                regs.push(r);
                while matches!(ci.peek(np), Some(Tk::Op(o)) if o == ",") {
                    np += 1;
                    let (rv, nq) = bool_expr(b, ci, np)?;
                    regs.push(rv);
                    np = nq;
                }
                run_defers(b, ci)?;
                if regs.len() == 1 { b.ret(r); } else {
                    let tup = b.coll_op(crate::ssa::CollOp::NewList, &regs);
                    b.ret(tup);
                }
                Ok(np)
            }
        }
        Some(Tk::Id(_)) => {
            // assignment / method-call statement / index-set
            let name = match ci.peek(p) { Some(Tk::Id(n)) => n.clone(), _ => unreachable!() };
            // name[idx] = val
            if matches!(ci.peek(p + 1), Some(Tk::Op(o)) if o == "[") {
                // A list/dict/array variable supports index assignment. Array uses 1-based ArrOp;
                // list/dict use CollOp::DictSet (native dispatches list vs dict at runtime; the
                // interpreter's DictSet handles both a Dict and a List cell).
                let kind = ci.vars.get(&name).cloned();
                let is_array = matches!(kind, Some(Var::Array(_)));
                let is_coll = matches!(kind, Some(Var::List) | Some(Var::Dict) | Some(Var::ListOfList) | Some(Var::StrList));
                if !is_array && !is_coll { return Err(alloc::format!("index-set on non-array/non-collection `{}`", name)); }
                let base = b.load(&name).map_err(|e| alloc::format!("{}", e))?;
                let mut q = p + 2;
                let (idx, nq) = bool_expr(b, ci, q)?; q = nq;
                q = ci.expect(q, "]")?;
                q = ci.expect(q, "=")?;
                let (val, nq2) = bool_expr(b, ci, q)?; q = nq2;
                if is_array {
                    // ArrOp is 1-based; gorn5 arrays are 0-based
                    let one = b.const_i64(1);
                    let idx1 = b.bin(BinOp::Add, idx, one);
                    b.arr_set(&[base, idx1, val]);
                } else {
                    b.coll_op(crate::ssa::CollOp::DictSet, &[base, idx, val]);
                }
                return Ok(q);
            }
            // field-set: `name . field = val` on a record
            if matches!(ci.peek(p + 1), Some(Tk::Op(o)) if o == ".") && matches!(ci.vars.get(&name), Some(Var::Record)) {
                if let Some(Tk::Id(field)) = ci.peek(p + 2).cloned() {
                    if matches!(ci.peek(p + 3), Some(Tk::Op(o)) if o == "=") {
                        let mut q = p + 4;
                        let (v, nq) = bool_expr(b, ci, q)?; q = nq;
                        let cell = b.load(&name).map_err(|e| alloc::format!("{}", e))?;
                        let rec = b.ref_get(cell);
                        let nrec = b.field_set(rec, &field, v);
                        b.ref_set(cell, nrec);
                        return Ok(q);
                    }
                }
            }
            // method statement a.push(v)
            if matches!(ci.peek(p + 1), Some(Tk::Op(o)) if o == ".") {
                let (_, q) = factor(b, ci, p)?;
                return Ok(q);
            }
            // `x = E` and Go-style short declaration `x := E` (the `:=` token is lexed above;
            // compile_gorn bypasses lang0004's `:=`->`let` rewrite, so handle it here).
            if matches!(ci.peek(p + 1), Some(Tk::Op(o)) if o == "=" || o == ":=") {
                let mut q = p + 2;
                let (r, nq) = bool_expr(b, ci, q)?; q = nq;
                b.define(&name, r);
                if !ci.vars.contains_key(&name) { ci.vars.insert(name, Var::Scalar); }
                return Ok(q);
            }
            Ok(p + 1)
        }
        Some(Tk::Op(o)) if o == "{" => { let p = p + 1; block(b, ci, p) }
        Some(Tk::Op(o)) if o == "}" => Ok(p),
        _ => Ok(p + 1),
    }
}

fn block(b: &mut FnBuilder, ci: &mut Ci, p: usize) -> Result<usize, String> {
    let mut q = p;
    while q < ci.toks.len() && !matches!(ci.peek(q), Some(Tk::Op(o)) if o == "}") {
        q = stmt(b, ci, q)?;
    }
    Ok(if matches!(ci.peek(q), Some(Tk::Op(o)) if o == "}") { q + 1 } else { q })
}

/// Given index of `{`, return index of matching `}`.
fn match_brace(toks: &[Tk], open: usize) -> Result<usize, String> {
    // `open` is the index of the first token INSIDE the `{` (depth starts at 1).
    let mut depth = 1i32;
    let mut q = open;
    while q < toks.len() {
        match toks.get(q) { Some(Tk::Op(o)) if o == "{" => depth += 1, Some(Tk::Op(o)) if o == "}" => { depth -= 1; if depth == 0 { return Ok(q); } }, _ => {} }
        q += 1;
    }
    Err("unbalanced braces".into())
}

// ---- expression compilation (produce a Reg) ----

fn bool_expr(b: &mut FnBuilder, ci: &mut Ci, p: usize) -> Result<(Reg, usize), String> { p_or(b, ci, p) }

/// Scan a `p_not`-level operand starting at `p`, returning the index just past it. Stops at
/// depth-0 `and`/`or` and at structural separators, so the RHS of a short-circuit operator
/// can be sliced and lowered *inside* the conditional branch.
fn scan_operand(toks: &[Tk], mut p: usize) -> usize {
    let mut depth = 0i32;
    // Gorn statements are newline-separated with no `;`. Detect a statement boundary inside a
    // short-circuit RHS by "two adjacent operands": if a complete operand (Id/Int/Str/`)`/`]`)
    // is DIRECTLY followed by another operand-start token (Id/Int/Str) with no operator between,
    // the second starts a new statement — stop so `false && x` does not swallow `println(...)`.
    let starts_operand = |t: Option<&Tk>| matches!(t, Some(Tk::Int(_)) | Some(Tk::Str(_)) | Some(Tk::Id(_)));
    let mut prev_ended_operand = false;
    while p < toks.len() {
        let cur = &toks[p];
        if depth == 0 && prev_ended_operand && starts_operand(Some(cur)) {
            return p;
        }
        match cur {
            Tk::Op(o) => match o.as_str() {
                "(" | "[" => { depth += 1; p += 1; }
                ")" | "]" => { if depth == 0 { return p; } depth -= 1; p += 1; }
                "{" | "}" | "," | ";" | ":" | "]" => { if depth == 0 { return p; } p += 1; }
                "and" | "or" if depth == 0 => return p,
                _ => p += 1,
            },
            Tk::Id(w) => {
                if depth == 0 && matches!(w.as_str(), "and" | "or" | "then" | "else" | "to" | "in") {
                    return p;
                }
                p += 1;
            }
            _ => p += 1,
        }
        prev_ended_operand = matches!(&toks[p - 1], Tk::Int(_) | Tk::Str(_) | Tk::Id(_))
            || matches!(&toks[p - 1], Tk::Op(o) if o == ")" || o == "]");
    }
    p
}

fn operand_ci(ci: &Ci, toks: Vec<Tk>) -> Ci {
    Ci { toks, fns: ci.fns.clone(), vars: ci.vars.clone(), print_kw: ci.print_kw.clone(), gens: ci.gens.clone(), structs: ci.structs.clone(), defers: ci.defers.clone() }
}

/// After a list-producing method (map/filter/…), support a DIRECT postfix chain
/// (`xs.map(..).filter(..)`) or index (`zip(..)[0]`) on the result, even though factor normally
/// returns after one method. We bind the result to a temp var (so its list kind is known) and re-enter
/// factor on a synthesized `tmp . <rest>` token stream; the consumed synthetic count maps back to the
/// original token position.
fn chain_method(b: &mut FnBuilder, ci: &mut Ci, value: Reg, kind: Var, q: usize) -> Result<(Reg, usize), String> {
    if !(matches!(ci.peek(q), Some(Tk::Op(o)) if o == ".") || matches!(ci.peek(q), Some(Tk::Op(o)) if o == "[")) {
        return Ok((value, q));
    }
    let tmp = alloc::format!("__chain{}", value);
    b.define(&tmp, value);
    ci.vars.insert(tmp.clone(), kind.clone());
    let mut toks = alloc::vec::Vec::with_capacity(ci.toks.len() - q + 1);
    toks.push(Tk::Id(tmp.clone()));
    toks.extend_from_slice(&ci.toks[q..]);
    let mut ci2 = operand_ci(ci, toks);
    ci2.vars.insert(tmp.clone(), kind);
    let (r, used) = factor(b, &mut ci2, 0)?;
    // synthetic token 0 is `tmp`; tokens 1..used correspond to original q..
    Ok((r, q + (used.saturating_sub(1))))
}

fn p_or(b: &mut FnBuilder, ci: &mut Ci, p: usize) -> Result<(Reg, usize), String> {
    let (mut acc, mut p) = p_and(b, ci, p)?;
    while matches!(ci.peek(p), Some(Tk::Op(o)) if o == "or") || matches!(ci.peek(p), Some(Tk::Id(w)) if w == "or") {
        p += 1;
        let end = scan_operand(&ci.toks, p);
        let rhs_toks = ci.toks[p..end].to_vec();
        let mut else_ci = operand_ci(ci, rhs_toks);
        let tmp = alloc::format!("__sc{}", p);
        b.define(&tmp, acc);
        let a = acc;
        b.if_else(acc,
            |bb| { bb.define(&tmp, a); Ok(()) },
            |bb| { let (r, _) = p_not(bb, &mut else_ci, 0)?; bb.define(&tmp, r); Ok(()) },
        ).map_err(|e| alloc::format!("{}", e))?;
        acc = b.load(&tmp).map_err(|e| alloc::format!("{}", e))?;
        p = end;
    }
    Ok((acc, p))
}

fn p_and(b: &mut FnBuilder, ci: &mut Ci, p: usize) -> Result<(Reg, usize), String> {
    let (mut acc, mut p) = p_not(b, ci, p)?;
    while matches!(ci.peek(p), Some(Tk::Op(o)) if o == "and") || matches!(ci.peek(p), Some(Tk::Id(w)) if w == "and") {
        p += 1;
        let end = scan_operand(&ci.toks, p);
        let rhs_toks = ci.toks[p..end].to_vec();
        let mut then_ci = operand_ci(ci, rhs_toks);
        let tmp = alloc::format!("__sc{}", p);
        b.define(&tmp, acc);
        let a = acc;
        b.if_else(acc,
            |bb| { let (r, _) = p_not(bb, &mut then_ci, 0)?; bb.define(&tmp, r); Ok(()) },
            |bb| { bb.define(&tmp, a); Ok(()) },
        ).map_err(|e| alloc::format!("{}", e))?;
        acc = b.load(&tmp).map_err(|e| alloc::format!("{}", e))?;
        p = end;
    }
    Ok((acc, p))
}

fn p_not(b: &mut FnBuilder, ci: &mut Ci, p: usize) -> Result<(Reg, usize), String> {
    if matches!(ci.peek(p), Some(Tk::Id(w)) if w == "not") || matches!(ci.peek(p), Some(Tk::Op(o)) if o == "!") {
        let (r, q) = p_not(b, ci, p + 1)?;
        Ok((b.not(r), q))
    } else { cmp_expr(b, ci, p) }
}

fn cmp_expr(b: &mut FnBuilder, ci: &mut Ci, p: usize) -> Result<(Reg, usize), String> {
    let (a, mut p) = expr(b, ci, p)?;
    if let Some(Tk::Op(o)) = ci.peek(p) {
        if let Some(op) = binop_of(o) {
            if op.is_compare() {
                p += 1;
                let (c, q) = expr(b, ci, p)?;
                return Ok((b.bin(op, a, c), q));
            }
        }
    }
    Ok((a, p))
}

fn expr(b: &mut FnBuilder, ci: &mut Ci, p: usize) -> Result<(Reg, usize), String> {
    // Precedence (loosest to tightest): | < ^ < & < shift < additive < multiplicative.
    let (mut a, mut p) = bit_or(b, ci, p)?;
    Ok((a, p))
}

fn bit_or(b: &mut FnBuilder, ci: &mut Ci, mut p: usize) -> Result<(Reg, usize), String> {
    let (mut a, mut p) = bit_xor(b, ci, p)?;
    while matches!(ci.peek(p), Some(Tk::Op(o)) if o == "|") { p += 1; let (c, q) = bit_xor(b, ci, p)?; a = b.bin(BinOp::BitOr, a, c); p = q; }
    Ok((a, p))
}
fn bit_xor(b: &mut FnBuilder, ci: &mut Ci, mut p: usize) -> Result<(Reg, usize), String> {
    let (mut a, mut p) = bit_and(b, ci, p)?;
    while matches!(ci.peek(p), Some(Tk::Op(o)) if o == "^") { p += 1; let (c, q) = bit_and(b, ci, p)?; a = b.bin(BinOp::BitXor, a, c); p = q; }
    Ok((a, p))
}
fn bit_and(b: &mut FnBuilder, ci: &mut Ci, mut p: usize) -> Result<(Reg, usize), String> {
    let (mut a, mut p) = bit_shift(b, ci, p)?;
    while matches!(ci.peek(p), Some(Tk::Op(o)) if o == "&") { p += 1; let (c, q) = bit_shift(b, ci, p)?; a = b.bin(BinOp::BitAnd, a, c); p = q; }
    Ok((a, p))
}
fn bit_shift(b: &mut FnBuilder, ci: &mut Ci, mut p: usize) -> Result<(Reg, usize), String> {
    let (mut a, mut p) = add_expr(b, ci, p)?;
    while let Some(Tk::Op(o)) = ci.peek(p) {
        let op = match o.as_str() { "<<" => BinOp::Shl, ">>" => BinOp::Shr, _ => break };
        p += 1; let (c, q) = add_expr(b, ci, p)?; a = b.bin(op, a, c); p = q;
    }
    Ok((a, p))
}

fn add_expr(b: &mut FnBuilder, ci: &mut Ci, mut p: usize) -> Result<(Reg, usize), String> {
    let (mut a, mut np) = term(b, ci, p)?;
    p = np;
    while let Some(Tk::Op(o)) = ci.peek(p) {
        if o == "+" || o == "-" {
            let op = if o == "+" { BinOp::Add } else { BinOp::Sub };
            p += 1;
            let (c, q) = term(b, ci, p)?;
            a = b.bin(op, a, c);
            p = q;
        } else { break; }
        np = p; let _ = np;
    }
    Ok((a, p))
}

fn term(b: &mut FnBuilder, ci: &mut Ci, mut p: usize) -> Result<(Reg, usize), String> {
    let (mut a, mut np) = factor(b, ci, p)?;
    p = np;
    while let Some(Tk::Op(o)) = ci.peek(p) {
        let op = match o.as_str() { "*" => BinOp::Mul, "/" => BinOp::Div, "%" => BinOp::Mod, _ => break };
        p += 1;
        let (c, q) = factor(b, ci, p)?;
        a = b.bin(op, a, c);
        p = q;
        np = p; let _ = np;
    }
    Ok((a, p))
}

fn factor(b: &mut FnBuilder, ci: &mut Ci, p: usize) -> Result<(Reg, usize), String> {
    match ci.peek(p).cloned() {
        Some(Tk::Int(v)) => Ok((b.const_i64(v), p + 1)),
        Some(Tk::Str(s)) => {
            let r = b.const_str(&s);
            // A string literal can take postfix methods/indexing: `"hi".upper()`, `"a,b".split(",")[0]`.
            chain_method(b, ci, r, Var::Scalar, p + 1)
        }
        Some(Tk::Op(o)) if o == "(" => { let (r, q) = bool_expr(b, ci, p + 1)?; let q = ci.expect(q, ")")?; Ok((r, q)) }
        Some(Tk::Op(o)) if o == "-" => { let (r, q) = factor(b, ci, p + 1)?; Ok((b.neg(r), q)) }
        // List literal `[a, b, c]` -> NewList (a real list, so collection builtins apply).
        Some(Tk::Op(o)) if o == "[" => {
            let mut q = p + 1;
            let mut elems: Vec<Reg> = Vec::new();
            while !matches!(ci.peek(q), Some(Tk::Op(o)) if o == "]") {
                let (r, nq) = bool_expr(b, ci, q)?; q = nq; elems.push(r);
                if matches!(ci.peek(q), Some(Tk::Op(o)) if o == ",") { q += 1; }
            }
            q += 1;
            Ok((b.coll_op(crate::ssa::CollOp::NewList, &elems), q))
        }
        // Dict/map literal `{k: v, ...}` -> NewDict then a DictSet per pair. (Previously `{` had no
        // expression rule, so `let m = {1: 10}` fell through and the statement parser HUNG on the
        // leftover tokens.)
        Some(Tk::Op(o)) if o == "{" => {
            let mut q = p + 1;
            let map = b.coll_op(crate::ssa::CollOp::NewDict, &[]);
            while !matches!(ci.peek(q), Some(Tk::Op(o)) if o == "}") {
                let (kk, nq) = bool_expr(b, ci, q)?; q = nq;
                q = ci.expect(q, ":")?;
                let (vv, nq2) = bool_expr(b, ci, q)?; q = nq2;
                let m = b.coll_op(crate::ssa::CollOp::DictSet, &[map, kk, vv]);
                b.define(&alloc::format!("__dictset_{}", q), m);
                if matches!(ci.peek(q), Some(Tk::Op(o)) if o == ",") { q += 1; }
            }
            q += 1;
            Ok((map, q))
        }
        Some(Tk::Id(n)) if n == "await" => {
            // `await f(args)` -> spawn f(args) as a task, then await it.
            let np = p + 1;
            if let Some(Tk::Id(fname)) = ci.peek(np).cloned() {
                if matches!(ci.peek(np + 1), Some(Tk::Op(o)) if o == "(") {
                    if let Some(&fi) = ci.fns.get(&fname) {
                        let mut q = np + 2;
                        let mut args = Vec::new();
                        while !matches!(ci.peek(q), Some(Tk::Op(o)) if o == ")") {
                            let (r, nq) = bool_expr(b, ci, q)?; args.push(r); q = nq;
                            if matches!(ci.peek(q), Some(Tk::Op(o)) if o == ",") { q += 1; }
                        }
                        q += 1;
                        let h = b.spawn_task(fi, &args);
                        return Ok((b.await_task(h), q));
                    }
                }
            }
            // fall through: treat as a plain identifier (unlikely to be reached)
            let (r, q) = bool_expr(b, ci, np)?;
            Ok((r, q))
        }
        Some(Tk::Id(n)) if n == "true" => Ok((b.const_bool(true), p + 1)),
        Some(Tk::Id(n)) if n == "false" => Ok((b.const_bool(false), p + 1)),
        Some(Tk::Id(n)) => factor_ident(b, ci, n, p),
        _ => Ok((b.const_i64(0), p + 1)),
    }
}


/// Compile to a full SSA program with the in-language CORE_STDLIB prepended, and a bare
/// script body wrapped in `func main`. Mirrors `ir::compile_compile_gorn` but emits SSA.
pub fn compile_with_std(src: &str, d: &Dialect) -> Result<SsaProgram, String> {
    let body = ensure_main(src);
    let mut full = alloc::string::String::from(crate::ir::CORE_STDLIB);
    full.push_str(&body);
    compile_program(&full, d)
}

/// The Gorn frontend entry point (one dialect: `print`). (The former `gorn5`/`kael5`/
/// `dorn5` dialects are gone; Gorn needs only this.)
pub fn compile_gorn(src: &str) -> Result<SsaProgram, String> { compile_with_std(src, &Dialect { print_kw: "print" }) }

/// Wrap a bare script (no `func`/`fn`) into `func main { ... }`.
fn ensure_main(src: &str) -> String {
    let has_fn = src.split(|c: char| !(c.is_alphanumeric() || c == '_')).any(|w| w == "func" || w == "fn");
    if has_fn { return String::from(src); }
    let mut out = String::from("func main() {\n");
    out.push_str(src);
    out.push_str("\n}\n");
    out
}

/// The `Some(Tk::Id(n))` arm of `factor` — identifier handling: closure calls, Result ctors,
/// function calls, field reads, struct literals, method chains, indexing, extern calls, variables.
/// (Split out of the very long `factor` for maintainability; same signature as one match arm.)
fn factor_ident(b: &mut FnBuilder, ci: &mut Ci, n: String, p: usize) -> Result<(Reg, usize), String> {
            // closure-value call: `f(args)` where f holds a function value.
            if matches!(ci.vars.get(&n), Some(Var::Closure)) && matches!(ci.peek(p + 1), Some(Tk::Op(o)) if o == "(") {
                let fv = b.load(&n).map_err(|e| alloc::format!("{}", e))?;
                let mut q = p + 2;
                let mut args = Vec::new();
                while !matches!(ci.peek(q), Some(Tk::Op(o)) if o == ")") {
                    let (r, nq) = bool_expr(b, ci, q)?; args.push(r); q = nq;
                    if matches!(ci.peek(q), Some(Tk::Op(o)) if o == ",") { q += 1; }
                }
                q += 1;
                let r = match args.len() {
                    1 => b.call_ind(fv, args[0]),
                    2 => b.call_ind2(fv, args[0], args[1]),
                    _ => return Err("closure call supports 1 or 2 args on the SSA tier".into()),
                };
                return Ok((r, q));
            }
            // Result constructors: Ok(x) / Err(x) -> the shared OkNew/ErrNew builtins.
            if (n == "Ok" || n == "Err") && matches!(ci.peek(p + 1), Some(Tk::Op(o)) if o == "(") {
                let mut q = p + 2;
                let (v, nq) = bool_expr(b, ci, q)?; q = nq;
                q = ci.expect(q, ")")?;
                let r = if n == "Ok" { b.builtin(crate::ir::B::OkNew, &[v], Ty::Unit) } else { b.builtin(crate::ir::B::ErrNew, &[v], Ty::Unit) };
                return Ok((r, q));
            }
            // function call
            if matches!(ci.peek(p + 1), Some(Tk::Op(o)) if o == "(") && ci.fns.contains_key(&n) {
                let fi = ci.fns[&n];
                let mut q = p + 2;
                let mut args = Vec::new();
                while !matches!(ci.peek(q), Some(Tk::Op(o)) if o == ")") {
                    let (r, nq) = bool_expr(b, ci, q)?; args.push(r); q = nq;
                    if matches!(ci.peek(q), Some(Tk::Op(o)) if o == ",") { q += 1; }
                }
                q += 1;
                if b.gens.contains(&fi) {
                    // generator call: collect all yields into a list
                    let gen = b.gen_new(fi, &args);
                    let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                    b.while_loop(
                        |br| { let t = br.const_bool(true); Ok(t) },
                        |br| {
                            let (val, found) = br.gen_step(gen);
                            let zero = br.const_i64(0);
                            let none = br.bin(BinOp::Eq, found, zero);
                            br.if_else(none, |c| { c.break_loop(); Ok(()) }, |c| { c.builtin(crate::ir::B::Append, &[acc, val], crate::ssa::Ty::Unit); Ok(()) })?;
                            Ok(())
                        }).map_err(|e| alloc::format!("{}", e))?;
                    return Ok((acc, q));
                }
                return Ok((b.call(fi, &args, Ty::I64), q));
            }
            // vec_new(cap)
            if n == "vec_new" && matches!(ci.peek(p + 1), Some(Tk::Op(o)) if o == "(") {
                let mut q = p + 2;
                let (_cap, nq) = bool_expr(b, ci, q)?; q = nq;
                q = ci.expect(q, ")")?;
                return Ok((b.vec_op(VecOp::New, &[]), q));
            }
            // field-read: `name . field` (not followed by `(`) on a record
            if matches!(ci.vars.get(&n), Some(Var::Record)) && matches!(ci.peek(p + 1), Some(Tk::Op(o)) if o == ".") {
                if let Some(Tk::Id(field)) = ci.peek(p + 2).cloned() {
                    if !matches!(ci.peek(p + 3), Some(Tk::Op(o)) if o == "(") {
                        let cell = b.load(&n).map_err(|e| alloc::format!("{}", e))?;
                        let rec = b.ref_get(cell);
                        let v = b.field_get(rec, &field);
                        return Ok((v, p + 3));
                    }
                }
            }
            // struct literal: `Name { field: expr, ... }` when Name is a known struct
            if ci.structs.contains_key(&n) && matches!(ci.peek(p + 1), Some(Tk::Op(o)) if o == "{") {
                let fields = ci.structs.get(&n).cloned().unwrap_or_default();
                let mut q = p + 2;
                // default all fields to 0, override by the literal
                let mut vals: alloc::vec::Vec<(String, Reg)> = alloc::vec::Vec::new();
                for f in &fields { let z = b.const_i64(0); vals.push((f.clone(), z)); }
                while !matches!(ci.peek(q), Some(Tk::Op(o)) if o == "}") {
                    if matches!(ci.peek(q), Some(Tk::Op(o)) if o == ";" || o == ",") { q += 1; continue; }
                    let fname = match ci.peek(q) { Some(Tk::Id(f)) => f.clone(), _ => return Err("field name expected".into()) };
                    q += 1; q = ci.expect(q, ":")?;
                    let (v, nq) = bool_expr(b, ci, q)?; q = nq;
                    if let Some(slot) = vals.iter_mut().find(|(k, _)| *k == fname) { slot.1 = v; }
                    if matches!(ci.peek(q), Some(Tk::Op(o)) if o == ",") { q += 1; }
                }
                q += 1;
                let refs: alloc::vec::Vec<(&str, Reg)> = vals.iter().map(|(k, r)| (k.as_str(), *r)).collect();
                let rec = b.new_rec(&refs);
                let cell = b.ref_new(rec);
                return Ok((cell, q));
            }
            // method call
            if let Some(v) = go_method(b, ci, &n, p)? { return Ok(v); }
            // index [i] — supports nesting (`z[0][1]`) and postfix methods on the element, for
            // list-of-list values (zip/enumerate) as well as plain string/number lists.
            if matches!(ci.peek(p + 1), Some(Tk::Op(o)) if o == "[") {
                // One runtime collection model: `x[i]` is a faithful ListGet (handles SVal::List,
                // SVal::Cell(list), str, ...). Only true fixed-numeric arrays ([T;N], Var::Array) keep
                // the 1-based ArrOp address path.
                let is_num_array = matches!(ci.vars.get(&n), Some(Var::Array(_)));
                let is_dict = matches!(ci.vars.get(&n), Some(Var::Dict));
                let listoflist = matches!(ci.vars.get(&n), Some(Var::ListOfList));
                let mut cur = b.load(&n).map_err(|e| alloc::format!("{}", e))?;
                let mut q = p + 1;
                let mut cur_is_list = !is_num_array;      // current value is itself a list (can index further)
                let mut cur_is_strlist = false;
                let mut cur_is_dict = is_dict;            // first `[k]` on a dict is a DictGet
                loop {
                    if matches!(ci.peek(q), Some(Tk::Op(o)) if o == "[") {
                        let mut rq = q + 1;
                        let (idx, nq) = bool_expr(b, ci, rq)?; rq = nq;
                        rq = ci.expect(rq, "]")?;
                        if cur_is_dict {
                            // `m[k]` on a dict -> DictGet; a dict's value may itself be a list
                            // (e.g. {Int:[Int]}), which can be indexed further.
                            cur = b.coll_op(crate::ssa::CollOp::DictGet, &[cur, idx]);
                            cur_is_dict = false;
                            cur_is_list = true;   // assume the value is indexable (list); harmless for scalars
                            cur_is_strlist = false;
                        } else if cur_is_list {
                            cur = b.coll_op(crate::ssa::CollOp::ListGet, &[cur, idx]);
                            // After indexing a list the element MAY itself be a list (list-of-list,
                            // possibly nested >2 deep). Keep it indexable so `xs[i][j][k]` works;
                            // indexing a real scalar out of range just yields Unit on the interpreter
                            // and 0 on native, which is harmless.
                            cur_is_strlist = false;
                            cur_is_list = true;
                        } else {
                            // numeric fixed array: 1-based ArrOp
                            let one = b.const_i64(1);
                            let idx1 = b.bin(BinOp::Add, idx, one);
                            cur = b.arr_index(&[cur, idx1]);
                            cur_is_list = false;
                        }
                        q = rq;
                        continue;
                    }
                    if matches!(ci.peek(q), Some(Tk::Op(o)) if o == ".") {
                        let m = match ci.peek(q + 1).cloned() { Some(Tk::Id(m)) => m, _ => break };
                        let mut rq = q + 2;
                        rq = ci.expect(rq, "(")?;
                        match m.as_str() {
                            "len" | "chars" | "bytes" => { rq = ci.expect(rq, ")")?; cur = b.coll_op(crate::ssa::CollOp::Len, &[cur]); cur_is_list = false; }
                            "sum" => { rq = ci.expect(rq, ")")?; cur = b.builtin(crate::ir::B::Sum, &[cur], crate::ssa::Ty::I64); cur_is_list = false; }
                            "isOk" => { rq = ci.expect(rq, ")")?; cur = b.builtin(crate::ir::B::IsOk, &[cur], crate::ssa::Ty::Bool); cur_is_list = false; }
                            "isErr" => { rq = ci.expect(rq, ")")?; cur = b.builtin(crate::ir::B::IsErr, &[cur], crate::ssa::Ty::Bool); cur_is_list = false; }
                            "unwrap" | "get" if false => {}
                            "unwrap" => { rq = ci.expect(rq, ")")?; cur = b.builtin(crate::ir::B::Unwrap, &[cur], crate::ssa::Ty::I64); cur_is_list = false; }
                            "unwrapOr" | "unwrap_or" | "orElse" => { let (a, nq) = bool_expr(b, ci, rq)?; rq = nq; rq = ci.expect(rq, ")")?; cur = b.builtin(crate::ir::B::UnwrapOr, &[cur, a], crate::ssa::Ty::I64); cur_is_list = false; }
                            "upper" | "uppercase" => { rq = ci.expect(rq, ")")?; cur = b.builtin(crate::ir::B::Upper, &[cur], crate::ssa::Ty::Str); cur_is_list = false; }
                            "lower" | "lowercase" => { rq = ci.expect(rq, ")")?; cur = b.builtin(crate::ir::B::Lower, &[cur], crate::ssa::Ty::Str); cur_is_list = false; }
                            "trim" | "trimSpace" | "strip" => { rq = ci.expect(rq, ")")?; cur = b.builtin(crate::ir::B::Strip, &[cur], crate::ssa::Ty::Str); cur_is_list = false; }
                            "find" => { let (a, nq) = bool_expr(b, ci, rq)?; rq = nq; rq = ci.expect(rq, ")")?; cur = b.builtin(crate::ir::B::Find, &[cur, a], crate::ssa::Ty::I64); cur_is_list = false; }
                            "replace" => { let (a, nq) = bool_expr(b, ci, rq)?; rq = nq; rq = ci.expect(rq, ",")?; let (c2, nq2) = bool_expr(b, ci, rq)?; rq = nq2; rq = ci.expect(rq, ")")?; cur = b.builtin(crate::ir::B::Replace, &[cur, a, c2], crate::ssa::Ty::Str); cur_is_list = false; }
                            _ => break,
                        }
                        q = rq;
                        continue;
                    }
                    break;
                }
                let _ = cur_is_strlist;
                return Ok((cur, q));
            }
            // Unknown function call (after all builtins/methods/arrays): emit a CallExtern so it
            // can be linked to another core language's `export fn` by its plain (unprefixed) name —
            // the unified cross-language import convention.
            if matches!(ci.peek(p + 1), Some(Tk::Op(o)) if o == "(") {
                let mut q = p + 2;
                let mut args = Vec::new();
                while !matches!(ci.peek(q), Some(Tk::Op(o)) if o == ")") {
                    let (r, nq) = bool_expr(b, ci, q)?; args.push(r); q = nq;
                    if matches!(ci.peek(q), Some(Tk::Op(o)) if o == ",") { q += 1; }
                }
                q += 1;
                let r = b.call_extern(&n, &args, crate::ssa::Ty::I64);
                return Ok((r, q));
            }
            // variable
            let r = b.load(&n).unwrap_or_else(|_| b.const_i64(0));
            Ok((r, p + 1))
        
}

/// Method-call dispatch for `factor_ident` (split out): `recv.m(args)` where recv is variable `n`.
/// Returns `None` when the token after `n`/`.` is not a method id (caller falls through).
fn go_method(b: &mut FnBuilder, ci: &mut Ci, n: &str, p: usize) -> Result<Option<(Reg, usize)>, String> {
    let n = n.to_string();
            if matches!(ci.peek(p + 1), Some(Tk::Op(o)) if o == ".") {
                if let Some(Tk::Id(m)) = ci.peek(p + 2).cloned() {
                    let mut q = p + 3;
                    q = ci.expect(q, "(")?;
                    let recv = b.load(&n).unwrap_or_else(|_| b.const_i64(0));
                    match m.as_str() {
                        "len" => { q = ci.expect(q, ")")?; let v = if matches!(ci.vars.get(&n), Some(Var::Vec)) { b.vec_op(VecOp::Len, &[recv]) } else { b.coll_op(crate::ssa::CollOp::Len, &[recv]) }; return Ok(Some(chain_method(b, ci, v, Var::Scalar, q)?)); }
                        "chars" => { q = ci.expect(q, ")")?; return Ok(Some((b.str_char_count(recv), q))); }
                        // String methods (shared SSA builtins): upper/lower/trim/find/replace/split/bytes.
                        "upper" | "uppercase" => { q = ci.expect(q, ")")?; return Ok(Some((b.builtin(crate::ir::B::Upper, &[recv], crate::ssa::Ty::Str), q))); }
                        "lower" | "lowercase" => { q = ci.expect(q, ")")?; return Ok(Some((b.builtin(crate::ir::B::Lower, &[recv], crate::ssa::Ty::Str), q))); }
                        "trim" | "trimSpace" | "strip" => { q = ci.expect(q, ")")?; return Ok(Some((b.builtin(crate::ir::B::Strip, &[recv], crate::ssa::Ty::Str), q))); }
                        "find" => { let (a, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ")")?; return Ok(Some((b.builtin(crate::ir::B::Find, &[recv, a], crate::ssa::Ty::I64), q))); }
                        "lastIndexOf" => { let (a, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ")")?; return Ok(Some((b.builtin(crate::ir::B::LastIndex, &[recv, a], crate::ssa::Ty::I64), q))); }
                        "capitalize" => { return go_capitalize(b, ci, &n, &m, recv, q); }
                        "padStart" | "padEnd" => { return go_pad(b, ci, &n, &m, recv, q); }
                        "capitalize_placeholder" => {}
                        "substring" => { return go_substr(b, ci, &n, &m, recv, q); }
                        "replace" => { let (a, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ",")?; let (c, nq2) = bool_expr(b, ci, q)?; q = nq2; q = ci.expect(q, ")")?; return Ok(Some((b.builtin(crate::ir::B::Replace, &[recv, a, c], crate::ssa::Ty::Str), q))); }
                        "split" => { let (a, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ")")?; let v = b.builtin(crate::ir::B::Split, &[recv, a], crate::ssa::Ty::Unit); return Ok(Some(chain_method(b, ci, v, Var::List, q)?)); }
                        "get" => { let (i, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ")")?; let v = if matches!(ci.vars.get(&n), Some(Var::Dict)) { b.coll_op(crate::ssa::CollOp::DictGet, &[recv, i]) } else if matches!(ci.vars.get(&n), Some(Var::Vec)) { b.vec_op(VecOp::Get, &[recv, i]) } else { b.coll_op(crate::ssa::CollOp::ListGet, &[recv, i]) }; return Ok(Some(chain_method(b, ci, v, Var::List, q)?)); }
                        "sum" => { q = ci.expect(q, ")")?; return Ok(Some((b.builtin(crate::ir::B::Sum, &[recv], crate::ssa::Ty::I64), q))); }
                        "min" => { q = ci.expect(q, ")")?; return Ok(Some((b.builtin(crate::ir::B::MinList, &[recv], crate::ssa::Ty::I64), q))); }
                        "max" => { q = ci.expect(q, ")")?; return Ok(Some((b.builtin(crate::ir::B::MaxList, &[recv], crate::ssa::Ty::I64), q))); }
                        "repeat" => { return go_repeat(b, ci, &n, &m, recv, q); }
                        "hasPrefix" | "hasSuffix" | "startsWith" | "endsWith" => {
                            let (a, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ")")?;
                            let op = if matches!(m.as_str(), "hasPrefix" | "startsWith") { crate::ir::B::StartsWith } else { crate::ir::B::EndsWith };
                            return Ok(Some((b.builtin(op, &[recv, a], crate::ssa::Ty::Bool), q)));
                        }
                        "avg" => { return go_avg(b, ci, &n, &m, recv, q); }
                        "contains" => { let (a, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ")")?; return Ok(Some((b.builtin(crate::ir::B::Contains, &[recv, a], crate::ssa::Ty::Bool), q))); }
                        "indexOf" | "index_of" => { let (a, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ")")?; return Ok(Some((b.builtin(crate::ir::B::IndexOf, &[recv, a], crate::ssa::Ty::I64), q))); }
                        "containsKey" | "hasKey" => { let (k, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ")")?; let ks = b.builtin(crate::ir::B::Keys, &[recv], crate::ssa::Ty::Unit); return Ok(Some((b.builtin(crate::ir::B::Contains, &[ks, k], crate::ssa::Ty::Bool), q))); }
                        "remove" => { return go_remove(b, ci, &n, &m, recv, q); }
                        "containsValue" => { let (v, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ")")?; let vs = b.builtin(crate::ir::B::Values, &[recv], crate::ssa::Ty::Unit); return Ok(Some((b.builtin(crate::ir::B::Contains, &[vs, v], crate::ssa::Ty::Bool), q))); }
                        "entries" => { q = ci.expect(q, ")")?; let v = b.builtin(crate::ir::B::Keys, &[recv], crate::ssa::Ty::Unit); return Ok(Some(chain_method(b, ci, v, Var::List, q)?)); }
                        "keys" => { q = ci.expect(q, ")")?; let v = b.builtin(crate::ir::B::Keys, &[recv], crate::ssa::Ty::Unit); return Ok(Some(chain_method(b, ci, v, Var::List, q)?)); }
                        "values" => { q = ci.expect(q, ")")?; let v = b.builtin(crate::ir::B::Values, &[recv], crate::ssa::Ty::Unit); return Ok(Some(chain_method(b, ci, v, Var::List, q)?)); }
                        "reversed" | "reverse" => { q = ci.expect(q, ")")?; let v = b.builtin(crate::ir::B::Reversed, &[recv], crate::ssa::Ty::Unit); return Ok(Some(chain_method(b, ci, v, Var::List, q)?)); }
                        "sorted" | "sort" => { return go_sorted(b, ci, &n, &m, recv, q); }
                        "sortedDescending" => {
                            q = ci.expect(q, ")")?;
                            gen_sort_inplace(b, recv);
                            let rv = b.builtin(crate::ir::B::Reversed, &[recv], crate::ssa::Ty::Unit);
                            return Ok(Some(chain_method(b, ci, rv, Var::List, q)?));
                        }
                        "enumerate" => { q = ci.expect(q, ")")?; let v = b.builtin(crate::ir::B::Enumerate, &[recv], crate::ssa::Ty::Unit); return Ok(Some(chain_method(b, ci, v, Var::ListOfList, q)?)); }
                        "zip" => { let (a, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ")")?; let v = b.builtin(crate::ir::B::Zip, &[recv, a], crate::ssa::Ty::Unit); return Ok(Some(chain_method(b, ci, v, Var::ListOfList, q)?)); }
                        "distinct" => { return go_distinct(b, ci, &n, &m, recv, q); }
                        "flatten" => { return go_flatten(b, ci, &n, &m, recv, q); }
                        "chunked" => { return go_chunked(b, ci, &n, &m, recv, q); }
                        "windowed" => { return go_windowed(b, ci, &n, &m, recv, q); }
                        "take" | "drop" | "skip" => { return go_takedrop(b, ci, &n, &m, recv, q); }
                        "associateBy" | "associateWith" | "groupBy" => { return go_assoc(b, ci, &n, &m, recv, q); }
                        "partition" => { return go_partition(b, ci, &n, &m, recv, q); }
                        "zipWith" => { return go_zipwith(b, ci, &n, &m, recv, q); }
                        "map" | "filter" | "fold" | "flatMap" | "any" | "all" | "countIf"
                        | "takeWhile" | "dropWhile" | "firstWhere" => {
                            return go_method_lambda(b, ci, &n, &m, recv, q);
                        }
                        "first" => { q = ci.expect(q, ")")?; let z = b.const_i64(0); let v = b.coll_op(crate::ssa::CollOp::ListGet, &[recv, z]); return Ok(Some(chain_method(b, ci, v, Var::List, q)?)); }
                        "firstOrNull" | "lastOrNull" => {
                            q = ci.expect(q, ")")?;
                            let len = b.coll_op(crate::ssa::CollOp::Len, &[recv]);
                            let z = b.const_i64(0);
                            let idxc = b.ref_new(z);
                            if m == "lastOrNull" { let one = b.const_i64(1); let li = b.bin(BinOp::Sub, len, one); b.ref_set(idxc, li); }
                            // guard index in range (avoid -1 / len reads) via if
                            let idx = b.ref_get(idxc);
                            let ok = b.bin(BinOp::Gt, len, z);
                            let nul = b.const_null();
                            let outc = b.ref_new(nul);
                            b.if_else(ok, |c| { let ix = idx; let v = c.coll_op(crate::ssa::CollOp::ListGet, &[recv, ix]); c.ref_set(outc, v); Ok(()) }, |_| Ok(())).map_err(|e| alloc::format!("{}", e))?;
                            return Ok(Some((b.ref_get(outc), q)));
                        }
                        "isEmpty" | "is_empty" => {
                            q = ci.expect(q, ")")?;
                            let len = b.coll_op(crate::ssa::CollOp::Len, &[recv]);
                            let z = b.const_i64(0);
                            return Ok(Some((b.bin(BinOp::Eq, len, z), q)));
                        }
                        "last" => { q = ci.expect(q, ")")?; let one = b.const_i64(1); let ln = b.coll_op(crate::ssa::CollOp::Len, &[recv]); let ix = b.bin(BinOp::Sub, ln, one); let v = b.coll_op(crate::ssa::CollOp::ListGet, &[recv, ix]); return Ok(Some(chain_method(b, ci, v, Var::List, q)?)); }
                        "push" => { let (v, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ")")?; if matches!(ci.vars.get(&n), Some(Var::Vec)) { let h = b.vec_op(VecOp::Push, &[recv, v]); b.define(&n, h); return Ok(Some((h, q))); } b.builtin(crate::ir::B::Append, &[recv, v], crate::ssa::Ty::Unit); return Ok(Some((recv, q))); }
                        "set" => { let (i, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ",")?; let (v, nq2) = bool_expr(b, ci, q)?; q = nq2; q = ci.expect(q, ")")?; if matches!(ci.vars.get(&n), Some(Var::Vec)) { let _ = b.vec_op(VecOp::Set, &[recv, i, v]); } else { let _ = b.coll_op(crate::ssa::CollOp::DictSet, &[recv, i, v]); } return Ok(Some((b.const_i64(0), q))); }
                        "join" => { let (sep, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ")")?; return Ok(Some((b.builtin(crate::ir::B::Join, &[sep, recv], crate::ssa::Ty::Str), q))); }
                        "contains" => { let (a, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ")")?; return Ok(Some((b.builtin(crate::ir::B::Contains, &[recv, a], crate::ssa::Ty::Bool), q))); }
                        "isOk" => { q = ci.expect(q, ")")?; return Ok(Some((b.builtin(crate::ir::B::IsOk, &[recv], crate::ssa::Ty::Bool), q))); }
                        "isErr" => { q = ci.expect(q, ")")?; return Ok(Some((b.builtin(crate::ir::B::IsErr, &[recv], crate::ssa::Ty::Bool), q))); }
                        "unwrap" => { q = ci.expect(q, ")")?; return Ok(Some((b.builtin(crate::ir::B::Unwrap, &[recv], crate::ssa::Ty::I64), q))); }
                        "unwrapOr" | "unwrap_or" | "orElse" => { let (a, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ")")?; return Ok(Some((b.builtin(crate::ir::B::UnwrapOr, &[recv, a], crate::ssa::Ty::I64), q))); }
                        _ => return Err(alloc::format!("unknown method `{}`", m)),
                    }
                }
            }
    Ok(None)
}

/// Lambda-taking list methods (`map`/`filter`/`fold`/`flatMap`/`any`/`all`/...) for Gorn, split
/// out of `go_method`. `q` points just past `(`.
#[allow(clippy::too_many_arguments)]
fn go_method_lambda(b: &mut FnBuilder, ci: &mut Ci, n: &str, m: &str, recv: Reg, q: usize) -> Result<Option<(Reg, usize)>, String> {
    // map/filter/flatMap(|x| expr), fold([init,] |a,x| expr), any/all/countIf(|x| pred).
    // `fold` accepts the init BEFORE the lambda (Gorn/Kotlin form `fold(0, |a,b| ..)`).
    let mut lp = q;
    let mut fold_init_first: Option<Reg> = None;
    if m == "fold" && !matches!(ci.peek(lp), Some(Tk::Op(o)) if o == "|") {
        // init expression up to the ',' then the lambda.
        let (ir, nlp) = bool_expr(b, ci, lp)?; lp = nlp;
        fold_init_first = Some(ir);
        lp = ci.expect(lp, ",")?;
    }
    if !matches!(ci.peek(lp), Some(Tk::Op(o)) if o == "|") { return Err(alloc::format!("`{}` needs a lambda |x| ... (got {:?} at {})", m, ci.peek(lp), lp)); }
    lp += 1;
    let mut params: Vec<String> = Vec::new();
    while !matches!(ci.peek(lp), Some(Tk::Op(o)) if o == "|") {
        match ci.peek(lp).cloned() { Some(Tk::Id(id)) => params.push(id), _ => {} }
        lp += 1;
    }
    lp += 1; // consume closing '|'
    let body_start = lp;
    // body runs until the ',' (for fold's init) or ')' at depth 0.
    let mut depth = 0i32;
    while let Some(t) = ci.peek(lp) {
        match t { Tk::Op(o) if o == "(" || o == "[" || o == "{" => depth += 1, Tk::Op(o) if o == ")" || o == "]" || o == "}" => { if depth == 0 { break; } depth -= 1; }, Tk::Op(o) if o == "," && depth == 0 => break, _ => {} }
        lp += 1;
    }
    let body_end = lp;
    let body_toks: Vec<Tk> = ci.toks[body_start..body_end].to_vec();
    // optional init for fold AFTER the lambda (|a,x| expr, init) — but the
    // common Gorn form has the init BEFORE the lambda (handled above).
    let mut init_reg: Option<Reg> = fold_init_first;
    if m == "fold" && init_reg.is_none() && matches!(ci.peek(lp), Some(Tk::Op(o)) if o == ",") {
        lp += 1;
        let (ir, nlp) = bool_expr(b, ci, lp)?; lp = nlp; init_reg = Some(ir);
    }
    let close = ci.expect(lp, ")")?;
    // any/all/countIf(|x| pred): scan with a boolean/count accumulator.
    if matches!(m, "any" | "all" | "countIf") {
        let len = b.coll_op(crate::ssa::CollOp::Len, &[recv]);
        let z0 = b.const_i64(0);
        let icell = b.ref_new(z0);
        let pn = params.first().cloned().unwrap_or_else(|| "__x".into());
        let body2 = body_toks.clone();
        // any: acc=false, set true when pred; all: acc=true, set false when !pred;
        // countIf: acc=0, +=1 when pred.
        let is_any = m == "any"; let is_all = m == "all";
        let initc = if is_all { b.const_bool(true) } else { b.const_i64(0) };
        let accv = b.ref_new(initc);
        b.while_loop(
            |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
            |bb| {
                let i = bb.ref_get(icell);
                let elem = bb.coll_op(crate::ssa::CollOp::ListGet, &[recv, i]);
                bb.define(&pn, elem);
                let mut ci2 = operand_ci(ci, body2.clone());
                ci2.vars.insert(pn.clone(), Var::Scalar);
                let mut bq = 0usize; let mut res = bb.const_i64(0);
                while bq < ci2.toks.len() { let (r, nq) = bool_expr(bb, &mut ci2, bq).map_err(|e| crate::ssa::SsaError::Msg(e))?; res = r; bq = nq; if nq == bq { break; } }
                if is_any { let cur = bb.ref_get(accv); let o = bb.bin(BinOp::Or, cur, res); bb.ref_set(accv, o); }
                else if is_all { let cur = bb.ref_get(accv); let o = bb.bin(BinOp::And, cur, res); bb.ref_set(accv, o); }
                else { let cur = bb.ref_get(accv); let o = bb.bin(BinOp::Add, cur, res); bb.ref_set(accv, o); }
                let one = bb.const_i64(1); let ni = bb.bin(BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
            },
        ).map_err(|e| alloc::format!("{}", e))?;
        return Ok(Some((b.ref_get(accv), close)));
    }
    // Build the loop over recv (a list).
    let len = b.coll_op(crate::ssa::CollOp::Len, &[recv]);
    let zero = b.const_i64(0);
    let icell = b.ref_new(zero);
    let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
    let recv2 = recv; let recv3 = recv;
    if m == "takeWhile" || m == "dropWhile" || m == "firstWhere" {
        // These need a "decided" flag: takeWhile stops appending after the
        // first false; dropWhile starts appending after the first false;
        // firstWhere records the first matching element and stops.
        let pn0 = params.first().cloned().unwrap_or_else(|| "__x".into());
        let body0 = body_toks.clone();
        // decided: 0 = still deciding, 1 = done deciding
        let z0 = b.const_i64(0);
        let done0 = b.ref_new(z0);
        let found0 = b.ref_new(z0);
        let src0 = recv;
        b.while_loop(
            |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
            |bb| {
                let i = bb.ref_get(icell);
                let elem = bb.coll_op(crate::ssa::CollOp::ListGet, &[src0, i]);
                bb.define(&pn0, elem);
                let mut ci2 = operand_ci(ci, body0.clone());
                ci2.vars.insert(pn0.clone(), Var::Scalar);
                let mut bq = 0usize; let mut pred = bb.const_i64(0);
                while bq < ci2.toks.len() { let (r, nq) = bool_expr(bb, &mut ci2, bq).map_err(|e| crate::ssa::SsaError::Msg(e))?; pred = r; bq = nq; if nq == bq { break; } }
                let decided = bb.ref_get(done0);
                let not_done = { let z = bb.const_i64(0); bb.bin(BinOp::Eq, decided, z) };
                if m == "takeWhile" {
                    // append while pred; once pred false, stop & mark decided
                    let do_it = bb.bin(BinOp::And, not_done, pred);
                    bb.if_else(do_it, |c| { c.builtin(crate::ir::B::Append, &[acc, elem], crate::ssa::Ty::Unit); Ok(()) }, |_| Ok(()))?;
                    bb.if_else(pred, |_| Ok(()), |c| { let one = c.const_i64(1); c.ref_set(done0, one); Ok(()) })?;
                } else if m == "dropWhile" {
                    // skip while pred (still deciding); on first false mark decided and append
                    bb.if_else(pred, |_| Ok(()), |c| { let one = c.const_i64(1); c.ref_set(done0, one); Ok(()) })?;
                    let now_decided = { let z = bb.const_i64(0); let d = bb.ref_get(done0); bb.bin(BinOp::Ne, d, z) };
                    bb.if_else(now_decided, |c| { c.builtin(crate::ir::B::Append, &[acc, elem], crate::ssa::Ty::Unit); Ok(()) }, |_| Ok(()))?;
                } else {
                    // firstWhere: record the first matching element, then stop
                    let hit = bb.bin(BinOp::And, not_done, pred);
                    bb.if_else(hit, |c| { c.ref_set(found0, elem); let one = c.const_i64(1); c.ref_set(done0, one); Ok(()) }, |_| Ok(()))?;
                }
                let one = bb.const_i64(1); let ni = bb.bin(BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
            },
        ).map_err(|e| alloc::format!("{}", e))?;
        if m == "firstWhere" { return Ok(Some((b.ref_get(found0), close))); }
        return Ok(Some((acc, close)));
    }
    if m == "fold" {
        let init = init_reg.unwrap_or_else(|| b.const_i64(0));
        let accv = b.ref_new(init);
        let an = params.first().cloned().unwrap_or_else(|| "__a".into());
        let xn = params.get(1).cloned().unwrap_or_else(|| "__x".into());
        let body2 = body_toks.clone();
        b.while_loop(
            |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
            |bb| {
                let i = bb.ref_get(icell);
                let elem = bb.coll_op(crate::ssa::CollOp::ListGet, &[recv2, i]);
                let cur = bb.ref_get(accv);
                bb.define(&an, cur); bb.define(&xn, elem);
                let mut ci2 = operand_ci(ci, body2.clone());
                ci2.vars.insert(an.clone(), Var::Scalar); ci2.vars.insert(xn.clone(), Var::Scalar);
                let mut bq = 0usize; let mut lr = bb.const_i64(0);
                while bq < ci2.toks.len() { let (r, nq) = bool_expr(bb, &mut ci2, bq).map_err(|e| crate::ssa::SsaError::Msg(e))?; lr = r; bq = nq; if nq == bq { break; } }
                bb.ref_set(accv, lr);
                let one = bb.const_i64(1); let ni = bb.bin(BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
            },
        ).map_err(|e| alloc::format!("{}", e))?;
        return Ok(Some((b.ref_get(accv), close)));
    }
    let pn = params.first().cloned().unwrap_or_else(|| "__x".into());
    let body2 = body_toks.clone();
    let mm = m.clone();
    b.while_loop(
        |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
        |bb| {
            let i = bb.ref_get(icell);
            let elem = bb.coll_op(crate::ssa::CollOp::ListGet, &[recv3, i]);
            bb.define(&pn, elem);
            let mut ci2 = operand_ci(ci, body2.clone());
            ci2.vars.insert(pn.clone(), Var::Scalar);
            let mut bq = 0usize; let mut res = bb.const_i64(0);
            while bq < ci2.toks.len() { let (r, nq) = bool_expr(bb, &mut ci2, bq).map_err(|e| crate::ssa::SsaError::Msg(e))?; res = r; bq = nq; if nq == bq { break; } }
            if mm == "map" { bb.builtin(crate::ir::B::Append, &[acc, res], crate::ssa::Ty::Unit); }
            else if mm == "flatMap" {
                let rlen = bb.coll_op(crate::ssa::CollOp::Len, &[res]);
                let jc = bb.ref_new(zero);
                bb.while_loop(
                    |cc| { let j = cc.ref_get(jc); Ok(cc.bin(BinOp::Lt, j, rlen)) },
                    |cc| { let j = cc.ref_get(jc); let e2 = cc.coll_op(crate::ssa::CollOp::ListGet, &[res, j]); cc.builtin(crate::ir::B::Append, &[acc, e2], crate::ssa::Ty::Unit); let one = cc.const_i64(1); let nj = cc.bin(BinOp::Add, j, one); cc.ref_set(jc, nj); Ok(()) })?;
            }
            else { bb.if_else(res, |c| { c.builtin(crate::ir::B::Append, &[acc, elem], crate::ssa::Ty::Unit); Ok(()) }, |_| Ok(()))?; }
            let one = bb.const_i64(1); let ni = bb.bin(BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
        },
    ).map_err(|e| alloc::format!("{}", e))?;
    return Ok(Some(chain_method(b, ci, acc, Var::List, close)?));
}

/// A Gorn method family ("associateBy"), split out of `go_method`. `q` points just past `(`.
#[allow(clippy::too_many_arguments)]
fn go_assoc(b: &mut FnBuilder, ci: &mut Ci, n: &str, m: &str, recv: Reg, mut q: usize) -> Result<Option<(Reg, usize)>, String> {
    // associateBy(|x| key) / associateWith(|x| v) / groupBy(|x| key) -> dict
    let mut lp = q;
    if !matches!(ci.peek(lp), Some(Tk::Op(o)) if o == "|") { return Err(alloc::format!("`{}` needs a lambda", m)); }
    lp += 1;
    let mut params: Vec<String> = Vec::new();
    while !matches!(ci.peek(lp), Some(Tk::Op(o)) if o == "|") { if let Some(Tk::Id(id)) = ci.peek(lp).cloned() { params.push(id); } lp += 1; }
    lp += 1;
    let body_start = lp;
    let mut depth = 0i32;
    while let Some(t) = ci.peek(lp) { match t { Tk::Op(o) if o == "(" || o == "[" || o == "{" => depth += 1, Tk::Op(o) if o == ")" || o == "]" || o == "}" => { if depth == 0 { break; } depth -= 1; }, _ => {} } lp += 1; }
    let body_toks: Vec<Tk> = ci.toks[body_start..lp].to_vec();
    let close = ci.expect(lp, ")")?;
    let len = b.coll_op(crate::ssa::CollOp::Len, &[recv]);
    let zero = b.const_i64(0);
    let icell = b.ref_new(zero);
    let map = b.coll_op(crate::ssa::CollOp::NewDict, &[]);
    let list = recv;
    let pn = params.first().cloned().unwrap_or_else(|| "__x".into());
    let body2 = body_toks.clone();
    let mm = m.clone();
    b.while_loop(
        |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
        |bb| {
            let i = bb.ref_get(icell);
            let elem = bb.coll_op(crate::ssa::CollOp::ListGet, &[list, i]);
            bb.define(&pn, elem);
            let mut ci2 = operand_ci(ci, body2.clone());
            ci2.vars.insert(pn.clone(), Var::Scalar);
            let mut bq = 0usize; let mut r2 = bb.const_i64(0);
            while bq < ci2.toks.len() { let (r, nq) = bool_expr(bb, &mut ci2, bq).map_err(|e| crate::ssa::SsaError::Msg(e))?; r2 = r; bq = nq; if nq == bq { break; } }
            if mm == "groupBy" {
                let fresh = bb.coll_op(crate::ssa::CollOp::NewList, &[]);
                let grp = bb.coll_op(crate::ssa::CollOp::DictGetOr, &[map, r2, fresh]);
                bb.builtin(crate::ir::B::Append, &[grp, elem], crate::ssa::Ty::Unit);
                bb.coll_op(crate::ssa::CollOp::DictSet, &[map, r2, grp]);
            } else if mm == "associateWith" {
                bb.coll_op(crate::ssa::CollOp::DictSet, &[map, elem, r2]);
            } else {
                bb.coll_op(crate::ssa::CollOp::DictSet, &[map, r2, elem]);
            }
            let one = bb.const_i64(1); let ni = bb.bin(BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
        },
    ).map_err(|e| alloc::format!("{}", e))?;
    return Ok(Some(chain_method(b, ci, map, Var::Dict, close)?));
}

/// A Gorn method family ("zipWith"), split out of `go_method`. `q` points just past `(`.
#[allow(clippy::too_many_arguments)]
fn go_zipwith(b: &mut FnBuilder, ci: &mut Ci, n: &str, m: &str, recv: Reg, mut q: usize) -> Result<Option<(Reg, usize)>, String> {
    // zipWith(other, |a, b| expr) — pair elements up to the shorter length.
    // Parse: first arg = other list expression, then a `|a, b| body` lambda.
    let (other, nq) = bool_expr(b, ci, q)?; let mut lp = nq;
    lp = ci.expect(lp, ",")?;
    if !matches!(ci.peek(lp), Some(Tk::Op(o)) if o == "|") { return Err("zipWith needs a lambda |a, b| ...".into()); }
    lp += 1;
    let mut params: Vec<String> = Vec::new();
    while !matches!(ci.peek(lp), Some(Tk::Op(o)) if o == "|") { if let Some(Tk::Id(id)) = ci.peek(lp).cloned() { params.push(id); } lp += 1; }
    lp += 1;
    let body_start = lp;
    let mut depth = 0i32;
    while let Some(t) = ci.peek(lp) { match t { Tk::Op(o) if o == "(" || o == "[" || o == "{" => depth += 1, Tk::Op(o) if o == ")" || o == "]" || o == "}" => { if depth == 0 { break; } depth -= 1; }, _ => {} } lp += 1; }
    let body_toks: Vec<Tk> = ci.toks[body_start..lp].to_vec();
    let close = ci.expect(lp, ")")?;
    let la = b.coll_op(crate::ssa::CollOp::Len, &[recv]);
    let lb = b.coll_op(crate::ssa::CollOp::Len, &[other]);
    let lt = b.bin(BinOp::Lt, la, lb);
    let endc = b.ref_new(lb);
    b.if_else(lt, |c| { c.ref_set(endc, la); Ok(()) }, |c| { c.ref_set(endc, lb); Ok(()) }).map_err(|e| alloc::format!("{}", e))?;
    let end = b.ref_get(endc);
    let zero = b.const_i64(0);
    let icell = b.ref_new(zero);
    let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
    let a1 = recv; let b1 = other;
    let pa = params.first().cloned().unwrap_or_else(|| "__a".into());
    let pb = params.get(1).cloned().unwrap_or_else(|| "__b".into());
    let body2 = body_toks.clone();
    b.while_loop(
        |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, end)) },
        |bb| {
            let i = bb.ref_get(icell);
            let ea = bb.coll_op(crate::ssa::CollOp::ListGet, &[a1, i]);
            let eb = bb.coll_op(crate::ssa::CollOp::ListGet, &[b1, i]);
            bb.define(&pa, ea); bb.define(&pb, eb);
            let mut ci2 = operand_ci(ci, body2.clone());
            ci2.vars.insert(pa.clone(), Var::Scalar); ci2.vars.insert(pb.clone(), Var::Scalar);
            let mut bq = 0usize; let mut res = bb.const_i64(0);
            while bq < ci2.toks.len() { let (r, nq) = bool_expr(bb, &mut ci2, bq).map_err(|e| crate::ssa::SsaError::Msg(e))?; res = r; bq = nq; if nq == bq { break; } }
            bb.builtin(crate::ir::B::Append, &[acc, res], crate::ssa::Ty::Unit);
            let one = bb.const_i64(1); let ni = bb.bin(BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
        },
    ).map_err(|e| alloc::format!("{}", e))?;
    return Ok(Some((acc, close)));
}

/// A Gorn method family ("partition"), split out of `go_method`. `q` points just past `(`.
#[allow(clippy::too_many_arguments)]
fn go_partition(b: &mut FnBuilder, ci: &mut Ci, n: &str, m: &str, recv: Reg, mut q: usize) -> Result<Option<(Reg, usize)>, String> {
    // partition(|x| pred) -> [matches, nonMatches]
    let mut lp = q;
    if !matches!(ci.peek(lp), Some(Tk::Op(o)) if o == "|") { return Err("partition needs a lambda |x| ...".into()); }
    lp += 1;
    let mut params: Vec<String> = Vec::new();
    while !matches!(ci.peek(lp), Some(Tk::Op(o)) if o == "|") { if let Some(Tk::Id(id)) = ci.peek(lp).cloned() { params.push(id); } lp += 1; }
    lp += 1;
    let body_start = lp;
    let mut depth = 0i32;
    while let Some(t) = ci.peek(lp) { match t { Tk::Op(o) if o == "(" || o == "[" || o == "{" => depth += 1, Tk::Op(o) if o == ")" || o == "]" || o == "}" => { if depth == 0 { break; } depth -= 1; }, _ => {} } lp += 1; }
    let body_toks: Vec<Tk> = ci.toks[body_start..lp].to_vec();
    let close = ci.expect(lp, ")")?;
    let len = b.coll_op(crate::ssa::CollOp::Len, &[recv]);
    let zero = b.const_i64(0);
    let icell = b.ref_new(zero);
    let yes = b.coll_op(crate::ssa::CollOp::NewList, &[]);
    let no = b.coll_op(crate::ssa::CollOp::NewList, &[]);
    let list = recv;
    let pn = params.first().cloned().unwrap_or_else(|| "__x".into());
    let body2 = body_toks.clone();
    b.while_loop(
        |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
        |bb| {
            let i = bb.ref_get(icell);
            let elem = bb.coll_op(crate::ssa::CollOp::ListGet, &[list, i]);
            bb.define(&pn, elem);
            let mut ci2 = operand_ci(ci, body2.clone());
            ci2.vars.insert(pn.clone(), Var::Scalar);
            let mut bq = 0usize; let mut res = bb.const_i64(0);
            while bq < ci2.toks.len() { let (r, nq) = bool_expr(bb, &mut ci2, bq).map_err(|e| crate::ssa::SsaError::Msg(e))?; res = r; bq = nq; if nq == bq { break; } }
            bb.if_else(res, |c| { c.builtin(crate::ir::B::Append, &[yes, elem], crate::ssa::Ty::Unit); Ok(()) }, |c| { c.builtin(crate::ir::B::Append, &[no, elem], crate::ssa::Ty::Unit); Ok(()) })?;
            let one = bb.const_i64(1); let ni = bb.bin(BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
        },
    ).map_err(|e| alloc::format!("{}", e))?;
    let out = b.coll_op(crate::ssa::CollOp::NewList, &[yes, no]);
    return Ok(Some((out, close)));
}

/// A Gorn method family ("distinct"), split out of `go_method`. `q` points just past `(`.
#[allow(clippy::too_many_arguments)]
fn go_distinct(b: &mut FnBuilder, ci: &mut Ci, n: &str, m: &str, recv: Reg, mut q: usize) -> Result<Option<(Reg, usize)>, String> {
    q = ci.expect(q, ")")?;
    let len = b.coll_op(crate::ssa::CollOp::Len, &[recv]);
    let zero = b.const_i64(0);
    let icell = b.ref_new(zero);
    let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
    let list = recv;
    b.while_loop(
        |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
        |bb| {
            let i = bb.ref_get(icell);
            let elem = bb.coll_op(crate::ssa::CollOp::ListGet, &[list, i]);
            let idx = bb.builtin(crate::ir::B::IndexOf, &[acc, elem], crate::ssa::Ty::I64);
            let z = bb.const_i64(0);
            let present = bb.bin(BinOp::Ge, idx, z);
            bb.if_else(present, |_| Ok(()), |c| { c.builtin(crate::ir::B::Append, &[acc, elem], crate::ssa::Ty::Unit); Ok(()) })?;
            let one = bb.const_i64(1); let ni = bb.bin(BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
        },
    ).map_err(|e| alloc::format!("{}", e))?;
    return Ok(Some(chain_method(b, ci, acc, Var::List, q)?));
}

/// A Gorn method family ("flatten"), split out of `go_method`. `q` points just past `(`.
#[allow(clippy::too_many_arguments)]
fn go_flatten(b: &mut FnBuilder, ci: &mut Ci, n: &str, m: &str, recv: Reg, mut q: usize) -> Result<Option<(Reg, usize)>, String> {
    q = ci.expect(q, ")")?;
    let len = b.coll_op(crate::ssa::CollOp::Len, &[recv]);
    let zero = b.const_i64(0);
    let icell = b.ref_new(zero);
    let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
    let list = recv;
    b.while_loop(
        |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
        |bb| {
            let i = bb.ref_get(icell);
            let sub = bb.coll_op(crate::ssa::CollOp::ListGet, &[list, i]);
            let slen = bb.coll_op(crate::ssa::CollOp::Len, &[sub]);
            let jc = bb.ref_new(zero);
            bb.while_loop(
                |c| { let j = c.ref_get(jc); Ok(c.bin(BinOp::Lt, j, slen)) },
                |c| { let j = c.ref_get(jc); let e2 = c.coll_op(crate::ssa::CollOp::ListGet, &[sub, j]); c.builtin(crate::ir::B::Append, &[acc, e2], crate::ssa::Ty::Unit); let one = c.const_i64(1); let nj = c.bin(BinOp::Add, j, one); c.ref_set(jc, nj); Ok(()) },
            ).map_err(|e| alloc::format!("{}", e))?;
            let one = bb.const_i64(1); let ni = bb.bin(BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
        },
    ).map_err(|e| alloc::format!("{}", e))?;
    return Ok(Some((acc, q)));
}

/// A Gorn method family ("chunked"), split out of `go_method`. `q` points just past `(`.
#[allow(clippy::too_many_arguments)]
fn go_chunked(b: &mut FnBuilder, ci: &mut Ci, n: &str, m: &str, recv: Reg, mut q: usize) -> Result<Option<(Reg, usize)>, String> {
    let (n, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ")")?;
    let len = b.coll_op(crate::ssa::CollOp::Len, &[recv]);
    let zero = b.const_i64(0);
    let icell = b.ref_new(zero);
    let out = b.coll_op(crate::ssa::CollOp::NewList, &[]);
    let list = recv;
    b.while_loop(
        |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
        |bb| {
            let i = bb.ref_get(icell);
            let grp = bb.coll_op(crate::ssa::CollOp::NewList, &[]);
            let jcell = bb.ref_new(zero);
            bb.while_loop(
                |c| { let j = c.ref_get(jcell); let inrange = c.bin(BinOp::Lt, j, n); let idx = c.bin(BinOp::Add, i, j); let inb = c.bin(BinOp::Lt, idx, len); Ok(c.bin(BinOp::And, inrange, inb)) },
                |c| { let j = c.ref_get(jcell); let idx = c.bin(BinOp::Add, i, j); let elem = c.coll_op(crate::ssa::CollOp::ListGet, &[list, idx]); c.builtin(crate::ir::B::Append, &[grp, elem], crate::ssa::Ty::Unit); let one = c.const_i64(1); let nj = c.bin(BinOp::Add, j, one); c.ref_set(jcell, nj); Ok(()) })?;
            bb.builtin(crate::ir::B::Append, &[out, grp], crate::ssa::Ty::Unit);
            let ni = bb.bin(BinOp::Add, i, n); bb.ref_set(icell, ni); Ok(())
        }).map_err(|e| alloc::format!("{}", e))?;
    return Ok(Some((out, q)));
}

/// A Gorn method family ("windowed"), split out of `go_method`. `q` points just past `(`.
#[allow(clippy::too_many_arguments)]
fn go_windowed(b: &mut FnBuilder, ci: &mut Ci, n: &str, m: &str, recv: Reg, mut q: usize) -> Result<Option<(Reg, usize)>, String> {
    let (n, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ")")?;
    let len = b.coll_op(crate::ssa::CollOp::Len, &[recv]);
    let zero = b.const_i64(0);
    let icell = b.ref_new(zero);
    let out = b.coll_op(crate::ssa::CollOp::NewList, &[]);
    let list = recv;
    let one0 = b.const_i64(1);
    let last = b.bin(BinOp::Sub, len, n);
    let count = b.bin(BinOp::Add, last, one0);
    b.while_loop(
        |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, count)) },
        |bb| {
            let i = bb.ref_get(icell);
            let grp = bb.coll_op(crate::ssa::CollOp::NewList, &[]);
            let jcell = bb.ref_new(zero);
            bb.while_loop(
                |c| { let j = c.ref_get(jcell); Ok(c.bin(BinOp::Lt, j, n)) },
                |c| { let j = c.ref_get(jcell); let idx = c.bin(BinOp::Add, i, j); let elem = c.coll_op(crate::ssa::CollOp::ListGet, &[list, idx]); c.builtin(crate::ir::B::Append, &[grp, elem], crate::ssa::Ty::Unit); let one = c.const_i64(1); let nj = c.bin(BinOp::Add, j, one); c.ref_set(jcell, nj); Ok(()) })?;
            bb.builtin(crate::ir::B::Append, &[out, grp], crate::ssa::Ty::Unit);
            let one = bb.const_i64(1); let ni = bb.bin(BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
        }).map_err(|e| alloc::format!("{}", e))?;
    return Ok(Some((out, q)));
}

/// A Gorn method family ("take"), split out of `go_method`. `q` points just past `(`.
#[allow(clippy::too_many_arguments)]
fn go_takedrop(b: &mut FnBuilder, ci: &mut Ci, n: &str, m: &str, recv: Reg, mut q: usize) -> Result<Option<(Reg, usize)>, String> {
    let (n, nq) = bool_expr(b, ci, q)?; q = nq; q = ci.expect(q, ")")?;
    let len = b.coll_op(crate::ssa::CollOp::Len, &[recv]);
    let is_take = m == "take";
    let zero = b.const_i64(0);
    let start = if is_take { zero } else { n };
    let list = recv;
    let end_cell = b.ref_new(len);
    if is_take { let lt = b.bin(BinOp::Lt, n, len); b.if_else(lt, |c| { c.ref_set(end_cell, n); Ok(()) }, |c| { c.ref_set(end_cell, len); Ok(()) }).map_err(|e| alloc::format!("{}", e))?; }
    let end = b.ref_get(end_cell);
    let icell = b.ref_new(start);
    let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
    b.while_loop(
        |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, end)) },
        |bb| {
            let i = bb.ref_get(icell);
            let elem = bb.coll_op(crate::ssa::CollOp::ListGet, &[list, i]);
            bb.builtin(crate::ir::B::Append, &[acc, elem], crate::ssa::Ty::Unit);
            let one = bb.const_i64(1); let ni = bb.bin(BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
        },
    ).map_err(|e| alloc::format!("{}", e))?;
    return Ok(Some(chain_method(b, ci, acc, Var::List, q)?));
}

/// A Gorn method family ("substring"), split out of `go_method`. `q` points just past `(`.
#[allow(clippy::too_many_arguments)]
fn go_substr(b: &mut FnBuilder, ci: &mut Ci, n: &str, m: &str, recv: Reg, mut q: usize) -> Result<Option<(Reg, usize)>, String> {
    let (a, nq) = bool_expr(b, ci, q)?; q = nq;
    q = ci.expect(q, ",")?;
    let (c, nq2) = bool_expr(b, ci, q)?; q = nq2;
    q = ci.expect(q, ")")?;
    return Ok(Some((b.coll_op(crate::ssa::CollOp::Slice, &[recv, a, c]), q)));
}

/// A Gorn method family ("repeat"), split out of `go_method`. `q` points just past `(`.
#[allow(clippy::too_many_arguments)]
fn go_repeat(b: &mut FnBuilder, ci: &mut Ci, n: &str, m: &str, recv: Reg, mut q: usize) -> Result<Option<(Reg, usize)>, String> {
    let (cnt, nq) = bool_expr(b, ci, q)?; q = nq;
    q = ci.expect(q, ")")?;
    // out = ""; for k in 0..n { out = out + recv }
    let empty = b.const_str("");
    let oc = b.ref_new(empty);
    let zero = b.const_i64(0);
    let kc = b.ref_new(zero);
    let one = b.const_i64(1);
    let src = recv;
    b.while_loop(
        |bb| { let k = bb.ref_get(kc); Ok(bb.bin(BinOp::Lt, k, cnt)) },
        |bb| { let cur = bb.ref_get(oc); let nv = bb.bin(BinOp::Add, cur, src); bb.ref_set(oc, nv); let k = bb.ref_get(kc); let nk = bb.bin(BinOp::Add, k, one); bb.ref_set(kc, nk); Ok(()) },
    ).map_err(|e| alloc::format!("{}", e))?;
    return Ok(Some((b.ref_get(oc), q)));
}

/// A Gorn method family ("capitalize"), split out of `go_method`. `q` points just past `(`.
#[allow(clippy::too_many_arguments)]
fn go_capitalize(b: &mut FnBuilder, ci: &mut Ci, n: &str, m: &str, recv: Reg, mut q: usize) -> Result<Option<(Reg, usize)>, String> {
    // Upper-case the first byte, keep the rest.
    q = ci.expect(q, ")")?;
    let one = b.const_i64(1);
    let zero0 = b.const_i64(0);
    let head = b.coll_op(crate::ssa::CollOp::Slice, &[recv, zero0, one]);
    let tl = b.coll_op(crate::ssa::CollOp::Len, &[recv]);
    let ln = tl;
    let tail = b.coll_op(crate::ssa::CollOp::Slice, &[recv, one, ln]);
    let hu = b.builtin(crate::ir::B::Upper, &[head], crate::ssa::Ty::Str);
    return Ok(Some((b.bin(BinOp::Add, hu, tail), q)));
}

/// A Gorn method family ("padStart"), split out of `go_method`. `q` points just past `(`.
#[allow(clippy::too_many_arguments)]
fn go_pad(b: &mut FnBuilder, ci: &mut Ci, n: &str, m: &str, recv: Reg, mut q: usize) -> Result<Option<(Reg, usize)>, String> {
    // padStart(n, c): repeat c until len == n, then prepend (start) / append (end).
    let (nreg, nq) = bool_expr(b, ci, q)?; q = nq;
    q = ci.expect(q, ",")?;
    let (creg, nq2) = bool_expr(b, ci, q)?; q = nq2;
    q = ci.expect(q, ")")?;
    let clen = b.coll_op(crate::ssa::CollOp::Len, &[creg]);
    // need = n - len(recv); pad = c repeated ceil(need/clen) times
    let rlen = b.coll_op(crate::ssa::CollOp::Len, &[recv]);
    let need = b.bin(BinOp::Sub, nreg, rlen);
    let empty0 = b.const_str("");
    let outc = b.ref_new(empty0);
    let zero1 = b.const_i64(0);
    let kc = b.ref_new(zero1);
    let one = b.const_i64(1);
    let z = b.const_i64(0);
    b.while_loop(
        |bb| { let cur = bb.ref_get(outc); let curlen = bb.coll_op(crate::ssa::CollOp::Len, &[cur]); Ok(bb.bin(BinOp::Lt, curlen, need)) },
        |bb| { let cur = bb.ref_get(outc); let nv = bb.bin(BinOp::Add, cur, creg); bb.ref_set(outc, nv); let _ = (kc, one, z); Ok(()) },
    ).map_err(|e| alloc::format!("{}", e))?;
    let padding = b.ref_get(outc);
    // truncate padding to exactly `need` bytes
    let pad_trunc = b.coll_op(crate::ssa::CollOp::Slice, &[padding, z, need]);
    let res = if m == "padStart" { b.bin(BinOp::Add, pad_trunc, recv) } else { b.bin(BinOp::Add, recv, pad_trunc) };
    return Ok(Some((res, q)));
}

/// A Gorn method family ("avg"), split out of `go_method`. `q` points just past `(`.
#[allow(clippy::too_many_arguments)]
fn go_avg(b: &mut FnBuilder, ci: &mut Ci, n: &str, m: &str, recv: Reg, mut q: usize) -> Result<Option<(Reg, usize)>, String> {
    // mean of an int list (integer division).
    q = ci.expect(q, ")")?;
    let sm = b.builtin(crate::ir::B::Sum, &[recv], crate::ssa::Ty::I64);
    let ln = b.coll_op(crate::ssa::CollOp::Len, &[recv]);
    return Ok(Some((b.bin(BinOp::Div, sm, ln), q)));
}

/// A Gorn method family ("remove"), split out of `go_method`. `q` points just past `(`.
#[allow(clippy::too_many_arguments)]
fn go_remove(b: &mut FnBuilder, ci: &mut Ci, n: &str, m: &str, recv: Reg, mut q: usize) -> Result<Option<(Reg, usize)>, String> {
    // `m.remove(k)` — remove the key in place, returning its value (or 0 if absent).
    let (k, nq) = bool_expr(b, ci, q)?; q = nq;
    q = ci.expect(q, ")")?;
    let got = b.coll_op(crate::ssa::CollOp::DictGet, &[recv, k]);
    b.coll_op(crate::ssa::CollOp::DictRemove, &[recv, k]);
    return Ok(Some((got, q)));
}

/// A Gorn method family ("sorted"), split out of `go_method`. `q` points just past `(`.
#[allow(clippy::too_many_arguments)]
fn go_sorted(b: &mut FnBuilder, ci: &mut Ci, n: &str, m: &str, recv: Reg, mut q: usize) -> Result<Option<(Reg, usize)>, String> {
    q = ci.expect(q, ")")?;
    gen_sort_inplace(b, recv);
    return Ok(Some(chain_method(b, ci, recv, Var::List, q)?));
}

/// Parse a Gorn `for` statement (split from `stmt`).
fn go_stmt_for(b: &mut FnBuilder, ci: &mut Ci, p: usize) -> Result<usize, String> {
        // Go `for i := range xs { .. }` / `for i, v := range xs { .. }`: rewrite the `:= range`
        // (or `= range`) token pair to the canonical `in` so the existing for-each logic handles
        // it unchanged. Pure surface alias — no new semantics.
        {
            let mut k = p + 1;
            if matches!(ci.peek(k), Some(Tk::Id(x)) if x == "let" || x == "var" || x == "val") { k += 1; }
            // one-name form: `id := range xs` — Go binds the INDEX here (unlike the `in` form
            // which binds the element). Rewrite to a two-name `id, __rng_v := range xs` so the
            // index goes to `id`; the second name is a synthesized discard.
            if matches!(ci.peek(k), Some(Tk::Id(_)))
                && matches!(ci.peek(k+1), Some(Tk::Op(o)) if o == ":=" || o == "=")
                && matches!(ci.peek(k+2), Some(Tk::Id(w)) if w == "range") {
                // Before: [k]=id [k+1]:=[k+2]=range xs...
                // After inserting `,` and `__rng_discard` at k+1: [k]=id [,]=, [k+2]=__rng [k+3]:=[k+4]=range
                ci.toks.insert(k+1, Tk::Op(",".to_string()));
                ci.toks.insert(k+2, Tk::Id("__rng_discard".to_string()));
                ci.toks.remove(k+4);                       // drop `range`
                ci.toks[k+3] = Tk::Id("in".to_string());   // `:=` -> `in`: `id , __rng_discard in xs`
            }
            // two-name form: `k, v := range`
            else if matches!(ci.peek(k), Some(Tk::Id(_)))
                && matches!(ci.peek(k+1), Some(Tk::Op(o)) if o == ",")
                && matches!(ci.peek(k+2), Some(Tk::Id(_)))
                && matches!(ci.peek(k+3), Some(Tk::Op(o)) if o == ":=" || o == "=")
                && matches!(ci.peek(k+4), Some(Tk::Id(w)) if w == "range") {
                ci.toks[k+3] = Tk::Id("in".to_string());
                ci.toks.remove(k+4);
            }
        }
        {
            let mut k = p + 1;
            if matches!(ci.peek(k), Some(Tk::Id(x)) if x == "let" || x == "var" || x == "val") { k += 1; }
            if matches!(ci.peek(k), Some(Tk::Id(x)) if x == "let" || x == "var" || x == "val") { k += 1; }
            // Two-variable range: `for k, v in coll { .. }` (Go: key,value for maps; index,elem
            // for lists). Detect `Id , Id in` before the single-variable form.
            if matches!(ci.peek(k), Some(Tk::Id(_))) && matches!(ci.peek(k+1), Some(Tk::Op(o)) if o == ",") {
                if let (Some(Tk::Id(k1)), Some(Tk::Id(k2)), Some(Tk::Id(kw2))) = (ci.peek(k).cloned(), ci.peek(k+2).cloned(), ci.peek(k+3).cloned()) {
                    if kw2 == "in" {
                        let mut q = k + 4;
                        let (coll_r, nq) = bool_expr(b, ci, q)?; q = nq;
                        let body_start = ci.expect(q, "{")?;
                        let body_end = match_brace(&ci.toks, body_start)?;
                        let body_toks = ci.toks[body_start..body_end].to_vec();
                        let is_dict = matches!(ci.vars.get(extract_root_name(ci, k + 4)), Some(Var::Dict));
                        let len = b.coll_op(crate::ssa::CollOp::Len, &[coll_r]);
                        let zero = b.const_i64(0);
                        let icell = b.ref_new(zero);
                        let mut body_ci = operand_ci(ci, body_toks);
                        body_ci.vars.insert(k1.clone(), Var::Scalar);
                        body_ci.vars.insert(k2.clone(), Var::Scalar);
                        let c2 = coll_r;
                        b.while_loop(
                            |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
                            |bb| {
                                let i = bb.ref_get(icell);
                                let elem = bb.coll_op(crate::ssa::CollOp::ListGet, &[c2, i]);
                                if is_dict {
                                    // dict iteration yields (key, value): key by keys()[i], value by values()[i]
                                    let ks = bb.builtin(crate::ir::B::Keys, &[c2], crate::ssa::Ty::Unit);
                                    let vs = bb.builtin(crate::ir::B::Values, &[c2], crate::ssa::Ty::Unit);
                                    let kk = bb.coll_op(crate::ssa::CollOp::ListGet, &[ks, i]);
                                    let vv = bb.coll_op(crate::ssa::CollOp::ListGet, &[vs, i]);
                                    bb.define(&k1, kk); bb.define(&k2, vv);
                                } else {
                                    // list iteration yields (index, element)
                                    bb.define(&k1, i); bb.define(&k2, elem);
                                }
                                let one = bb.const_i64(1); let ni = bb.bin(BinOp::Add, i, one); bb.ref_set(icell, ni);
                                let mut q2 = 0usize;
                                while q2 < body_ci.toks.len() { q2 = stmt(bb, &mut body_ci, q2).map_err(crate::ssa::SsaError::Msg)?; }
                                Ok(())
                            },
                        ).map_err(|e| alloc::format!("{}", e))?;
                        return Ok(body_end + 1);
                    }
                }
            }
            if let (Some(Tk::Id(_v)), Some(Tk::Id(kw))) = (ci.peek(k).cloned(), ci.peek(k + 1).cloned()) {
                if kw == "in" {
                    let vname = match ci.peek(k) { Some(Tk::Id(n)) => n.clone(), _ => unreachable!() };
                    // Numeric range `for i in lo..hi { .. }` — detect a top-level `..` before `{`.
                    {
                        let mut scan = k + 2;
                        let mut depth = 0i32;
                        let mut range_pos: Option<usize> = None;
                        while scan < ci.toks.len() {
                            match ci.peek(scan) {
                                Some(Tk::Op(o)) if o == "{" => { if depth == 0 { break; } depth += 1; }
                                Some(Tk::Op(o)) if o == "[" || o == "(" => depth += 1,
                                Some(Tk::Op(o)) if o == "]" || o == ")" => depth -= 1,
                                Some(Tk::Op(o)) if o == ".." && depth == 0 => { range_pos = Some(scan); }
                                _ => {}
                            }
                            scan += 1;
                        }
                        if let Some(dp) = range_pos {
                            let lo_toks = ci.toks[k + 2..dp].to_vec();
                            let hi_toks = ci.toks[dp + 1..scan].to_vec();
                            let body_start = ci.expect(scan, "{")?;
                            let body_end = match_brace(&ci.toks, body_start)?;
                            let body_toks = ci.toks[body_start..body_end].to_vec();
                            let lo_r = { let mut lc = operand_ci(ci, lo_toks); let (r, _) = bool_expr(b, &mut lc, 0)?; r };
                            let (hi_r, _) = { let mut hc = operand_ci(ci, hi_toks); bool_expr(b, &mut hc, 0)? };
                            let icell = b.ref_new(lo_r);
                            let mut body_ci = operand_ci(ci, body_toks);
                            body_ci.vars.insert(vname.clone(), Var::Scalar);
                            b.while_loop(
                                |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, hi_r)) },
                                |bb| {
                                    let i = bb.ref_get(icell);
                                    bb.define(&vname, i);
                                    let one = bb.const_i64(1); let ni = bb.bin(BinOp::Add, i, one); bb.ref_set(icell, ni);
                                    let mut q = 0usize;
                                    while q < body_ci.toks.len() { q = stmt(bb, &mut body_ci, q).map_err(crate::ssa::SsaError::Msg)?; }
                                    Ok(())
                                },
                            ).map_err(|e| alloc::format!("{}", e))?;
                            return Ok(body_end + 1);
                        }
                    }
                    // parse the list expression up to '{'
                    let mut q = k + 2; // after `in`
                    let (list_r, nq) = bool_expr(b, ci, q)?; q = nq;
                    let body_start = ci.expect(q, "{")?;
                    let body_end = match_brace(&ci.toks, body_start)?;
                    let body_toks = ci.toks[body_start..body_end].to_vec();
                    let len = b.coll_op(crate::ssa::CollOp::Len, &[list_r]);
                    let zero = b.const_i64(0);
                    let icell = b.ref_new(zero);
                    let mut body_ci = operand_ci(ci, body_toks);
                    body_ci.vars.insert(vname.clone(), Var::Scalar);
                    b.while_loop(
                        |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
                        |bb| {
                            let i = bb.ref_get(icell);
                            let elem = bb.coll_op(crate::ssa::CollOp::ListGet, &[list_r, i]);
                            bb.define(&vname, elem);
                            let one = bb.const_i64(1); let ni = bb.bin(BinOp::Add, i, one); bb.ref_set(icell, ni);
                            let mut q = 0usize;
                            while q < body_ci.toks.len() { q = stmt(bb, &mut body_ci, q).map_err(crate::ssa::SsaError::Msg)?; }
                            Ok(())
                        },
                    ).map_err(|e| alloc::format!("{}", e))?;
                    return Ok(body_end + 1);
                }
            }
        }
        // C-style: `for init; cond; post { body }`  (init: name := expr / = expr / let name = expr)
        let mut p = p + 1;
        let init_is_decl = matches!(ci.peek(p), Some(Tk::Id(k)) if k == "let" || k == "var" || k == "val");
        let mp = if init_is_decl { p + 1 } else { p };
        let iname = match ci.peek(mp) { Some(Tk::Id(n)) => n.clone(), _ => return Err("for init name expected".into()) };
        p = mp + 2; // skip name and := or =
        let (iv, nq) = bool_expr(b, ci, p)?; p = nq;
        b.define(&iname, iv);
        if !ci.vars.contains_key(&iname) { ci.vars.insert(iname.clone(), Var::Scalar); }
        p = ci.expect(p, ";")?;
        // cond tokens up to ';'
        let mut q = p;
        while !matches!(ci.peek(q), Some(Tk::Op(o)) if o == ";") { if q >= ci.toks.len() { return Err("for cond expected".into()); } q += 1; }
        let cond_toks = ci.toks[p..q].to_vec();
        p = q + 1; // skip ';'
        // post tokens up to '{'
        let mut r = p;
        while !matches!(ci.peek(r), Some(Tk::Op(o)) if o == "{") { if r >= ci.toks.len() { return Err("for body expected".into()); } r += 1; }
        let post_toks = ci.toks[p..r].to_vec();
        let body_start = ci.expect(r, "{")?;
        let body_end = match_brace(&ci.toks, body_start)?;
        let body_toks = ci.toks[body_start..body_end].to_vec();
        let vars_snap = ci.vars.clone();
        let fns = ci.fns.clone(); let pk = ci.print_kw.clone();
        let mut cond_ci = Ci { toks: cond_toks, fns: fns.clone(), vars: vars_snap.clone(), print_kw: pk.clone(), gens: ci.gens.clone(), structs: ci.structs.clone(), defers: ci.defers.clone() };
        let mut body_ci = Ci { toks: body_toks, fns: fns.clone(), vars: vars_snap.clone(), print_kw: pk.clone(), gens: ci.gens.clone(), structs: ci.structs.clone(), defers: ci.defers.clone() };
        let mut post_ci = Ci { toks: post_toks, fns, vars: vars_snap, print_kw: pk, gens: ci.gens.clone(), structs: ci.structs.clone(), defers: ci.defers.clone() };
        // `for_loop` puts `post` in a dedicated latch block, so `continue` still runs it.
        b.for_loop(
            |bb| { let (c, _) = bool_expr(bb, &mut cond_ci, 0).map_err(crate::ssa::SsaError::Msg)?; Ok(c) },
            |bb| {
                let mut q = 0usize;
                while q < post_ci.toks.len() { q = stmt(bb, &mut post_ci, q).map_err(crate::ssa::SsaError::Msg)?; }
                Ok(())
            },
            |bb| {
                let mut q = 0usize;
                while q < body_ci.toks.len() { q = stmt(bb, &mut body_ci, q).map_err(crate::ssa::SsaError::Msg)?; }
                Ok(())
            },
        ).map_err(|e| alloc::format!("{}", e))?;
        Ok(body_end + 1)
}

/// A Gorn statement arm (w == "if"), split from `stmt`.
fn go_stmt_if(b: &mut FnBuilder, ci: &mut Ci, p: usize) -> Result<usize, String> {
        let mut p = p + 1;
        let (cond, np) = bool_expr(b, ci, p)?;
        p = np;
        p = ci.expect(p, "{")?;
        // capture then-tokens & else-tokens as ranges by brace matching
        let then_start = p;
        let then_end = match_brace(&ci.toks, then_start)?;
        // is there `else`?
        let mut after = then_end + 1;
        let mut else_range: Option<(usize, usize)> = None;
        let mut else_if: Option<usize> = None;
        if matches!(ci.peek(after), Some(Tk::Id(k)) if k == "else") {
            after += 1;
            if matches!(ci.peek(after), Some(Tk::Id(k)) if k == "if") {
                else_if = Some(after);
            } else {
                let es = ci.expect(after, "{")?;
                let ee = match_brace(&ci.toks, es)?;
                else_range = Some((es, ee));
                after = ee + 1;
            }
        }
        // We must lower the branches with the SAME token buffer; use a temporary Ci clone
        // sharing fns/vars by cloning the token slice into each arm.
        let base_toks = ci.toks.clone();
        let then_toks = base_toks[then_start..then_end].to_vec();
        let else_toks = else_range.map(|(s, e)| base_toks[s..e].to_vec());
        let else_if_pos = else_if;
        // snapshot vars for each arm
        let vars_snap = ci.vars.clone();
        let fns = ci.fns.clone();
        let pk = ci.print_kw.clone();
        let mut result: Result<(), String> = Ok(());
        // We need two closures; but FnBuilder::if_else takes FnOnce each. Use a shared
        // collected error via the closure return.
        let mut then_ci = Ci { toks: then_toks, fns: fns.clone(), vars: vars_snap.clone(), print_kw: pk.clone(), gens: ci.gens.clone(), structs: ci.structs.clone(), defers: ci.defers.clone() };
        // For else-if, lower the remainder after `else` as a nested if by capturing it.
        let ei_toks = else_if_pos.map(|s| base_toks[s..].to_vec());
        let mut else_ci = Ci {
            toks: match &else_toks { Some(t) => t.clone(), None => ei_toks.clone().unwrap_or_default() },
            fns: fns.clone(), vars: vars_snap.clone(), print_kw: pk.clone(), gens: ci.gens.clone(), structs: ci.structs.clone(), defers: ci.defers.clone(),
        };
        b.if_else(cond,
            |bb| { let mut q = 0usize; while q < then_ci.toks.len() { q = stmt(bb, &mut then_ci, q).map_err(crate::ssa::SsaError::Msg)?; } Ok(()) },
            |bb| { let mut q = 0usize; while q < else_ci.toks.len() { q = stmt(bb, &mut else_ci, q).map_err(crate::ssa::SsaError::Msg)?; } Ok(()) },
        ).map_err(|e| alloc::format!("{}", e))?;
        let _ = &mut result;
        Ok(after)
}

/// A Gorn statement arm (w == "switch"), split from `stmt`.
fn go_stmt_switch(b: &mut FnBuilder, ci: &mut Ci, p: usize) -> Result<usize, String> {
        // `switch scrut { case C: body... default: body }` — match on equality against each case,
        // running exactly one body (NO fallthrough; a case body ends at the next `case`/`default`/`}`).
        let mut q = p + 1;
        // scrutinee tokens up to `{`
        let scr_start = q;
        while !matches!(ci.peek(q), Some(Tk::Op(o)) if o == "{") { if q >= ci.toks.len() { return Err("switch body expected".into()); } q += 1; }
        let scr_toks = ci.toks[scr_start..q].to_vec();
        let body_open = ci.expect(q, "{")?;
        let body_close = match_brace(&ci.toks, body_open)?;
        // Parse the arms: sequence of (label position, label kind, body token range).
        // label kind: Case(tokens) or Default.
        let mut pos = body_open;
        let mut arms: alloc::vec::Vec<(Option<alloc::vec::Vec<Tk>>, alloc::vec::Vec<Tk>)> = alloc::vec::Vec::new();
        let mut cur_label: Option<Option<alloc::vec::Vec<Tk>>> = None; // None = not started
        let mut cur_body_start = body_open;
        // helper to find the next top-level `{` after a case label (the body starts after `:` or `{`)
        while pos < body_close {
            match ci.peek(pos) {
                Some(Tk::Id(x)) if x == "case" || x == "default" => {
                    // close the previous arm's body (from cur_body_start to pos)
                    if let Some(lbl) = cur_label.take() {
                        arms.push((lbl, ci.toks[cur_body_start..pos].to_vec()));
                    }
                    pos += 1;
                    if x == "default" {
                        cur_label = Some(None);
                        // optional `:` after default
                        if matches!(ci.peek(pos), Some(Tk::Op(o)) if o == ":") { pos += 1; }
                        cur_body_start = pos;
                    } else {
                        // case <expr> :  (label expr tokens up to `:` or `{`)
                        let lab_start = pos;
                        while pos < body_close && !matches!(ci.peek(pos), Some(Tk::Op(o)) if o == ":" || o == "{") { pos += 1; }
                        let lab_toks = ci.toks[lab_start..pos].to_vec();
                        if matches!(ci.peek(pos), Some(Tk::Op(o)) if o == ":") { pos += 1; }
                        cur_label = Some(Some(lab_toks));
                        cur_body_start = pos;
                    }
                }
                _ => { pos += 1; }
            }
        }
        if let Some(lbl) = cur_label.take() { arms.push((lbl, ci.toks[cur_body_start..body_close].to_vec())); }

        // Lower: evaluate scrutinee once, then chain if/else comparing against each case; default is
        // the final else. Each body runs in its own Ci. `break` inside a switch exits the switch:
        // we model it as a one-iteration while_loop wrapper so break_loop targets the switch.
        let scr_r = { let mut sc = operand_ci(ci, scr_toks); let (r, _) = bool_expr(b, &mut sc, 0)?; r };
        let fns = ci.fns.clone(); let pk = ci.print_kw.clone(); let vars_snap = ci.vars.clone();
        // Pre-clone each body into a Ci (reused across the recursive lowering closure calls).
        let mut bodies: alloc::vec::Vec<(Option<alloc::vec::Vec<Tk>>, Ci)> = alloc::vec::Vec::new();
        for (lbl, body_toks) in arms.into_iter() {
            let mut bc = Ci { toks: body_toks, fns: fns.clone(), vars: vars_snap.clone(), print_kw: pk.clone(), gens: ci.gens.clone(), structs: ci.structs.clone(), defers: ci.defers.clone() };
            bodies.push((lbl, bc));
        }
        // Build a recursive chain. Index into bodies; the last `default` (label None) becomes the
        // else of the deepest if; cases without a following default simply fall through to nil.
        fn lower_switch(b: &mut FnBuilder, scr: Reg, bodies: &mut [(Option<alloc::vec::Vec<Tk>>, Ci)], fns: &BTreeMap<String,u16>) -> Result<(), String> {
            if bodies.is_empty() { return Ok(()); }
            let (first, rest) = bodies.split_first_mut().unwrap();
            let (lbl, body_ci) = first;
            match lbl.clone() {
                None => { // default: run it (and stop)
                    let mut q = 0usize; while q < body_ci.toks.len() { q = stmt(b, body_ci, q)?; if q == 0 { break; } }
                    Ok(())
                }
                Some(lab) => {
                    let cond = { let mut lc = operand_ci(body_ci, lab); let (r, _) = bool_expr(b, &mut lc, 0)?; b.bin(BinOp::Eq, scr, r) };
                    b.if_else(cond,
                        |bb| { let mut q = 0usize; while q < body_ci.toks.len() { q = stmt(bb, body_ci, q).map_err(crate::ssa::SsaError::Msg)?; if q == 0 { break; } } Ok(()) },
                        |eb| lower_switch(eb, scr, rest, fns).map_err(crate::ssa::SsaError::Msg),
                    ).map_err(|e| alloc::format!("{}", e))
                }
            }
        }
        lower_switch(b, scr_r, &mut bodies, &fns)?;
        Ok(body_close + 1)
}
