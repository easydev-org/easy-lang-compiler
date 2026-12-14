//! Quartz (`.qtz`) — the family's **value-semantics + ARC** language (Swift lineage).
//!
//! Its defining mechanism is **automatic reference counting with value semantics**:
//!   * `class` instances are reference types with a real refcount that increments on
//!     copy/assign and decrements at scope exit; when it hits zero the object is
//!     **deinitialized** (observable via `deinit` effects / `alive` counts),
//!   * `struct` values are copied on assignment (value semantics; mutations don't
//!     affect the original),
//!   * `weak` references do not retain and become `nil` when the target is deallocated;
//!     reading a dead weak reference must be handled (we reject the unsound raw use).
//!
//! The checker rejects: assigning a struct to a differently-typed var (static typing),
//! `weak` to a non-class, use of a `weak` ref after its owner is gone (dangling), and
//! calling `deinit` semantics use-after-free. The interpreter tracks refcounts so the
//! observable behaviour (init/deinit ordering, value copies) matches ARC.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind { Int, Bool, Str, List(usize), Map(usize, usize), Class(usize), Struct(usize), TypeVar } // TypeVar = an erased generic type parameter (accepts anything)

// `Kind::List(tag)` carries the ELEMENT kind so `xs[0]` on `[Class]`/`[Struct]` resolves its fields.
// Because `Kind` must stay `Copy`, the element kind is encoded as a `usize` tag:
//   0 = Int/unknown, 1 = Bool, 2 = Str, 3 = Class(i) as `10 + i`, 4 = Struct(i) as `100 + i`.
fn elem_tag(k: Kind) -> usize {
    // Tags: 0=Int/unknown, 1=Bool, 2=Str, 10+i=Class(i), 100+i=Struct(i), 1000+t=List(t).
    // Keeping a DISTINCT List encoding (rather than folding to the element tag) lets a list-valued
    // map/list element stay a list (`{Int:[Int]}` -> m[1] is `[Int]`, not Int).
    match k { Kind::Int | Kind::TypeVar => 0, Kind::Bool => 1, Kind::Str => 2, Kind::Class(i) => 10 + i, Kind::Struct(i) => 100 + i, Kind::List(t) => 1000 + t, Kind::Map(_, _) => 0 }
}
fn tag_elem(t: usize) -> Kind {
    if t >= 1000 { Kind::List(t - 1000) } else if t >= 100 { Kind::Struct(t - 100) } else if t >= 10 { Kind::Class(t - 10) } else { match t { 1 => Kind::Bool, 2 => Kind::Str, _ => Kind::Int } }
}

/// Type compatibility for the checker. An erased generic parameter (`T`) is a wildcard: a value of
/// any type may flow into/out of it (monomorphization is elided; the runtime is dynamically typed).
fn kcompat(a: Kind, b: Kind) -> bool {
    // Lists and maps are compatible regardless of their carried element/key tags: the tag is a
    // best-effort hint for field/element resolution, not a strict type identity (Sylth is a
    // dynamically-typed runtime for collections).
    if matches!(a, Kind::List(_)) && matches!(b, Kind::List(_)) { return true; }
    if matches!(a, Kind::Map(_, _)) && matches!(b, Kind::Map(_, _)) { return true; }
    a == b || matches!(a, Kind::TypeVar) || matches!(b, Kind::TypeVar)
}

#[derive(Clone, Debug)]
struct MethodDef { name: String, params: Vec<(String, Kind)>, body: Vec<Stmt> }
#[derive(Clone, Debug)]
struct ClassDef { name: String, fields: Vec<(String, Kind)>, methods: Vec<MethodDef>, is_actor: bool }
#[derive(Clone, Debug)]
struct StructDef { name: String, fields: Vec<(String, Kind)> }

#[derive(Clone, Debug)]
struct EnumDef { name: String, variants: Vec<(String, Vec<Kind>)> }

#[derive(Clone, Debug)]
enum Expr {
    Int(i64), Bool(bool), Str(String),
    Var(String),
    Bin(String, Box<Expr>, Box<Expr>),
    Field(Box<Expr>, String),
    /// `recv.method(args)` — string/collection methods (shared SSA builtins).
    Method(Box<Expr>, String, Vec<Expr>),
    /// `[a, b, c]` list literal.
    ListLit(Vec<Expr>),
    /// `{k: v, ...}` map literal.
    MapLit(Vec<(Expr, Expr)>),
    /// `{ x in expr }` — an inline lambda (Swift closure-like) used by map/filter/fold.
    Lambda(Vec<String>, Box<Expr>),
    /// A lambda lifted to a top-level function (first-class closure value).
    Closure(u16),
    /// `await expr` — spawn an async call as a task and await its result.
    Await(Box<Expr>),
    /// `coll[i]` index.
    Index(Box<Expr>, Box<Expr>),
    New(String),               // ClassName()
    StructNew(String),         // StructName()
    Call(String, Vec<Expr>),
    /// A string with interpolation: literal text parts and `\(expr)` parts, concatenated.
    Interp(Vec<StrSeg>),
    /// `String(x)` — int/value -> string.
    ToStr(Box<Expr>),
    /// `Int(str)` — string -> int.
    ToInt(Box<Expr>),
    /// `Enum.Variant(args)` — an enum value (record `{__tag, __variant, p0..}`).
    EnumLit(String, String, i64, Vec<Expr>),
    /// `nil` — the absence value (SSA null / Unit).
    Nil,
}

#[derive(Clone, Debug)]
enum StrSeg { Lit(String), Expr(Box<Expr>) }

#[derive(Clone, Debug)]
enum Stmt {
    Var { name: String, kind: Kind, init: Expr, weak: bool },
    Assign(String, Expr),
    FieldSet(Box<Expr>, String, Expr),
    Print(Expr),
    Return(Expr),
    If { cond: Expr, then: Vec<Stmt>, els: Vec<Stmt> },
    While { cond: Expr, body: Vec<Stmt> },
    Scope(Vec<Stmt>),
    Release(String),           // strong release (scope end for a var) — internal
    Yield(Expr),               // yield e; (inside a generator)
    ExprStmt(Expr),            // a bare expression statement, e.g. `bump(a);`
    SyncCall(Box<Expr>, String, Vec<Expr>), // `sync recv.method(args);` — inline (non-deferred) call
    ForRange { var: String, lo: Expr, hi: Expr, body: Vec<Stmt> }, // for v in lo..hi { .. }
    ForIn { var: String, list: Expr, body: Vec<Stmt> },           // for v in list { .. }
    Guard { name: String, opt: Expr, els: Vec<Stmt> }, // `guard let x = opt else { .. };` (transform in parse_block)
    Break,                           // break; (exit the innermost loop)
    Continue,                        // continue; (next iteration)
}

fn q_stmt_has_yield(s: &Stmt) -> bool {
    match s {
        Stmt::Yield(_) => true,
        Stmt::If { then, els, .. } => then.iter().any(q_stmt_has_yield) || els.iter().any(q_stmt_has_yield),
        Stmt::While { body, .. } => body.iter().any(q_stmt_has_yield),
        Stmt::ForRange { body, .. } | Stmt::ForIn { body, .. } => body.iter().any(q_stmt_has_yield),
        Stmt::Scope(b) => b.iter().any(q_stmt_has_yield),
        _ => false,
    }
}

#[derive(Clone, Debug)]
struct Func { name: String, params: Vec<(String, Kind)>, ret: Kind, body: Vec<Stmt>, is_gen: bool, is_async: bool }

// ---------------- Lexer ----------------

#[derive(Clone, Debug, PartialEq)]
enum T { Id(String), Num(i64), Str(String), Sym(String), Kw(String) }

fn lex(src: &str) -> Result<Vec<T>, String> {
    let b = src.as_bytes(); let mut i = 0; let mut o = Vec::new();
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() { i += 1; continue; }
        if c == b'/' && i + 1 < b.len() && b[i + 1] == b'/' { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
        if c == b'#' { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
        if c == b'"' { i += 1; let s = i; while i < b.len() && b[i] != b'"' { i += 1; } o.push(T::Str(core::str::from_utf8(&b[s..i]).unwrap_or("").to_string())); if i < b.len() { i += 1; } continue; }
        if c.is_ascii_digit() { let s = i; while i < b.len() && b[i].is_ascii_digit() { i += 1; } o.push(T::Num(core::str::from_utf8(&b[s..i]).unwrap_or("0").parse().unwrap_or(0))); continue; }
        if c.is_ascii_alphabetic() || c == b'_' {
            let s = i; while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1; }
            let w = core::str::from_utf8(&b[s..i]).unwrap_or("").to_string();
            let kw = matches!(w.as_str(), "class"|"struct"|"enum"|"case"|"var"|"let"|"weak"|"func"|"return"|"if"|"else"|"while"|"switch"|"case"|"default"|"nil"|"guard"|"true"|"false"|"init"|"deinit"|"print"|"in"|"yield"|"async"|"await"|"for"|"actor"|"self"|"sync"|"break"|"continue");
            o.push(if kw { T::Kw(w) } else { T::Id(w) }); continue;
        }
        if c == b'$' && i + 1 < b.len() && b[i + 1].is_ascii_digit() {
            let s0 = i; i += 1; while i < b.len() && b[i].is_ascii_digit() { i += 1; }
            o.push(T::Id(core::str::from_utf8(&b[s0..i]).unwrap_or("$0").to_string())); continue;
        }
        let two = if i + 1 < b.len() { &src[i..i + 2] } else { "" };
        if i + 2 < b.len() && &src[i..i + 3] == "..<" { o.push(T::Sym("..<".into())); i += 3; continue; }
        if i + 2 < b.len() && &src[i..i + 3] == "..." { o.push(T::Sym("...".into())); i += 3; continue; }
        if two == ".." { o.push(T::Sym("..".into())); i += 2; continue; }
        if matches!(two, "->"|"=="|"!="|"<="|">="|"&&"|"||"|"<<"|">>") { o.push(T::Sym(two.to_string())); i += 2; continue; }
        o.push(T::Sym((c as char).to_string())); i += 1;
    }
    Ok(o)
}

// ---------------- Parser ----------------


/// Split an interpolated string `text\(expr)text...` into literal/expr segments. Each `\(..)` body
/// is re-lexed and parsed as an expression in the current (cl/st) scope.

/// Find the maximum `$N` index referenced in an expression (for shorthand-closure params).
fn collect_dollar_max(e: &Expr, m: &mut usize) {
    match e {
        Expr::Var(n) if n.starts_with('$') => { if let Ok(k) = n[1..].parse::<usize>() { if k > *m { *m = k; } } }
        Expr::Bin(_, a, b) | Expr::Index(a, b) => { collect_dollar_max(a, m); collect_dollar_max(b, m); }
        Expr::Await(a) | Expr::ToStr(a) | Expr::ToInt(a) | Expr::Field(a, _) => collect_dollar_max(a, m),
        Expr::Method(r, _, args) => { collect_dollar_max(r, m); for a in args { collect_dollar_max(a, m); } }
        Expr::Call(_, args) => for a in args { collect_dollar_max(a, m); }
        Expr::ListLit(xs) => for x in xs { collect_dollar_max(x, m); },
        Expr::MapLit(kv) => for (k, v) in kv { collect_dollar_max(k, m); collect_dollar_max(v, m); },
        Expr::Interp(segs) => for s in segs { if let StrSeg::Expr(e) = s { collect_dollar_max(e, m); } },
        _ => {}
    }
}

fn split_interp(s: &str, cl: &[String], st: &[String]) -> Result<Vec<StrSeg>, String> {
    let bytes = s.as_bytes();
    let mut segs: Vec<StrSeg> = Vec::new();
    let mut lit = String::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() && bytes[i + 1] == b'(' {
            // find matching close paren (depth-aware, respect nested parens)
            let mut depth = 1; let mut j = i + 2; let start = j;
            while j < bytes.len() && depth > 0 {
                match bytes[j] { b'(' => depth += 1, b')' => depth -= 1, _ => {} }
                if depth > 0 { j += 1; }
            }
            let inner = &s[start..j.min(s.len())];
            if !lit.is_empty() { segs.push(StrSeg::Lit(core::mem::take(&mut lit))); }
            let toks = lex(inner)?;
            let mut sub = P { t: toks, i: 0, tparams: alloc::collections::BTreeSet::new(), enum_variants: alloc::collections::BTreeMap::new() };
            let e = sub.parse_expr(cl, st)?;
            segs.push(StrSeg::Expr(Box::new(e)));
            i = j + 1; // skip ')'
        } else {
            lit.push(bytes[i] as char);
            i += 1;
        }
    }
    if !lit.is_empty() { segs.push(StrSeg::Lit(lit)); }
    Ok(segs)
}

struct P { t: Vec<T>, i: usize, tparams: alloc::collections::BTreeSet<alloc::string::String>, enum_variants: alloc::collections::BTreeMap<String, Vec<String>> }
impl P {
    /// Consume an optional `<T, U, ...>` type-parameter list; return the names (empty if none).
    fn parse_type_params(&mut self) -> Result<alloc::vec::Vec<alloc::string::String>, String> {
        let mut names = alloc::vec::Vec::new();
        if !self.at("<") { return Ok(names); }
        self.bump();
        loop {
            if self.at(">") { break; }
            let n = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("type parameter name, got {:?}", o)) };
            names.push(n);
            if self.at(",") { self.bump(); }
        }
        self.eat(">")?;
        Ok(names)
    }

    fn peek(&self) -> Option<&T> { self.t.get(self.i) }
    fn bump(&mut self) -> Option<T> { let v = self.t.get(self.i).cloned(); self.i += 1; v }
    fn eat(&mut self, s: &str) -> Result<(), String> { match self.bump() { Some(T::Sym(x)) if x == s => Ok(()), o => Err(format!("expected `{}`, got {:?}", s, o)) } }
    fn at(&self, s: &str) -> bool { matches!(self.peek(), Some(T::Sym(x)) if x == s) }
    fn atkw(&self, s: &str) -> bool { matches!(self.peek(), Some(T::Kw(x)) if x == s) }

    fn parse_type(&mut self, classes: &[String], structs: &[String]) -> Result<Kind, String> {
        let k = self.parse_type_inner(classes, structs)?;
        // `T?` optional — erase to base kind (nil-ness is a dynamic value, not a static type here).
        while self.at("?") { self.bump(); }
        Ok(k)
    }
    fn parse_type_inner(&mut self, classes: &[String], structs: &[String]) -> Result<Kind, String> {
        if self.at("[") {
            self.bump();
            let inner = self.parse_type(classes, structs)?;
            self.eat("]")?;
            return Ok(Kind::List(elem_tag(inner)));
        }
        if self.at("{") {
            self.bump();
            let kk = self.parse_type(classes, structs)?; self.eat(":")?; let vv = self.parse_type(classes, structs)?;
            self.eat("}")?;
            return Ok(Kind::Map(elem_tag(kk), elem_tag(vv)));
        }
        match self.bump() {
            Some(T::Id(n)) if n == "Int" || n == "i64" => Ok(Kind::Int),
            Some(T::Id(n)) if n == "Bool" || n == "bool" => Ok(Kind::Bool),
            Some(T::Id(n)) if n == "Str" || n == "str" || n == "String" => Ok(Kind::Str),
            Some(T::Id(n)) if n == "Optional" || n == "Opt" => {
                // `Optional<T>` or bare optional — parse inner, erase to base (nil-ness is dynamic).
                if self.at("<") { self.bump(); let inner = self.parse_type(classes, structs)?; self.eat(">")?; Ok(inner) } else { Ok(Kind::TypeVar) }
            }
            Some(T::Id(n)) => {
                if self.tparams.contains(&n) { Ok(Kind::TypeVar) }
                else if let Some(ix) = classes.iter().position(|c| *c == n) { Ok(Kind::Class(ix)) }
                else if let Some(ix) = structs.iter().position(|c| *c == n) { Ok(Kind::Struct(ix)) }
                else { Err(format!("unknown type `{}`", n)) }
            }
            o => Err(format!("expected type, got {:?}", o)),
        }
    }
}


/// Find (enum name, ordinal) for a variant name across all prescanned enums (Swift `.Variant`).
fn find_enum_variant(p: &P, vn: &str) -> Option<(String, i64)> {
    for (ename, vs) in p.enum_variants.iter() {
        if let Some(ix) = vs.iter().position(|v| v == vn) { return Some((ename.clone(), ix as i64)); }
    }
    None
}

fn parse(src: &str) -> Result<(Vec<ClassDef>, Vec<StructDef>, Vec<EnumDef>, Vec<Func>), String> {
    let toks = lex(src)?;
    let mut p = P { t: toks, i: 0, tparams: alloc::collections::BTreeSet::new(), enum_variants: alloc::collections::BTreeMap::new() };

    // Pass 0: pre-scan type names so fields/params can reference them.
    let mut class_names: Vec<String> = Vec::new();
    let mut struct_names: Vec<String> = Vec::new();
    {
        let mut i = 0;
        while i < p.t.len() {
            if let T::Kw(k) = &p.t[i] {
                if (k == "class" || k == "struct" || k == "actor") && i + 1 < p.t.len() {
                    if let T::Id(n) = &p.t[i + 1] {
                        if k == "class" || k == "actor" { class_names.push(n.clone()); } else { struct_names.push(n.clone()); }
                    }
                }
                if k == "enum" && i + 1 < p.t.len() {
                    if let T::Id(n) = &p.t[i + 1] {
                        let ename = n.clone();
                        struct_names.push(ename.clone());
                        let mut names: Vec<String> = Vec::new();
                        let mut j = i + 2;
                        while j < p.t.len() {
                            match &p.t[j] {
                                T::Sym(x) if x == "}" => break,
                                T::Kw(x) if x == "case" => { if let Some(T::Id(v)) = p.t.get(j + 1) { names.push(v.clone()); } }
                                _ => {}
                            }
                            j += 1;
                        }
                        p.enum_variants.insert(ename, names);
                    }
                }
            }
            i += 1;
        }
    }

    let mut classes = Vec::new();
    let mut structs = Vec::new();
    let mut enums: Vec<EnumDef> = Vec::new();
    let mut funcs = Vec::new();

    while p.peek().is_some() {
        match p.bump() {
            Some(T::Kw(k)) if k == "enum" => {
                // `enum E { case A, case B(Int), case C(Int, Int) }` (Swift form).
                let name = match p.bump() { Some(T::Id(n)) => n, o => return Err(format!("enum name, got {:?}", o)) };
                p.eat("{")?;
                let mut variants: Vec<(String, Vec<Kind>)> = Vec::new();
                while !p.at("}") {
                    if matches!(p.peek(), Some(T::Kw(k)) if k == "case") { p.bump(); }
                    if p.at("}") { break; }
                    let vn = match p.bump() { Some(T::Id(v)) => v, o => return Err(format!("enum case, got {:?}", o)) };
                    let mut tyk = Vec::new();
                    if p.at("(") {
                        p.bump();
                        while !p.at(")") { tyk.push(p.parse_type(&class_names, &struct_names)?); if p.at(",") { p.bump(); } }
                        p.eat(")")?;
                    }
                    variants.push((vn, tyk));
                    if p.at(",") || p.at(";") { p.bump(); }
                }
                p.eat("}")?;
                let nf = variants.iter().map(|(_, t)| t.len()).max().unwrap_or(0);
                let mut fields: Vec<(String, Kind)> = alloc::vec![("__tag".to_string(), Kind::Int), ("__variant".to_string(), Kind::Str)];
                for i in 0..nf { fields.push((alloc::format!("p{}", i), Kind::Int)); }
                structs.push(StructDef { name: name.clone(), fields });
                enums.push(EnumDef { name, variants });
            }
            Some(T::Kw(k)) if k == "class" || k == "struct" || k == "actor" => {
                let is_actor = k == "actor";
                let is_class = k == "class" || is_actor; // actors are class-like (reference), with isolation
                let name = match p.bump() { Some(T::Id(n)) => n, o => return Err(format!("type name, got {:?}", o)) };
                let tps = p.parse_type_params()?;
                let saved_tp = core::mem::take(&mut p.tparams);
                for tp in &tps { p.tparams.insert(tp.clone()); }
                p.eat("{")?;
                let mut fields = Vec::new();
                let mut methods: Vec<MethodDef> = Vec::new();
                loop {
                    if p.at("}") { p.bump(); break; }
                    match p.peek().cloned() {
                        Some(T::Kw(f)) if f == "var" || f == "let" => {
                            p.bump();
                            let fnm = match p.bump() { Some(T::Id(n)) => n, o => return Err(format!("field name, got {:?}", o)) };
                            p.eat(":")?;
                            let ft = p.parse_type(&class_names, &struct_names)?;
                            fields.push((fnm, ft));
                        }
                        Some(T::Kw(m)) if m == "func" => {
                            // capture `func name(params) -> R { body }` as a method.
                            p.bump();
                            let mname = match p.bump() { Some(T::Id(n)) => n, o => return Err(format!("method name, got {:?}", o)) };
                            let mtps = p.parse_type_params()?;
                            let saved_tp = core::mem::take(&mut p.tparams);
                            for tp in &mtps { p.tparams.insert(tp.clone()); }
                            p.eat("(")?;
                            let mut mparams = Vec::new();
                            while !p.at(")") {
                                let pn = match p.bump() { Some(T::Id(n)) => n, o => return Err(format!("param name, got {:?}", o)) };
                                p.eat(":")?; let pt = p.parse_type(&class_names, &struct_names)?; mparams.push((pn, pt));
                                if p.at(",") { p.bump(); }
                            }
                            p.eat(")")?;
                            if p.at("->") { p.bump(); let _ = p.parse_type(&class_names, &struct_names)?; }
                            p.eat("{")?;
                            let body = p.parse_block(&class_names, &struct_names)?;
                            p.tparams = saved_tp;
                            methods.push(MethodDef { name: mname, params: mparams, body });
                        }
                        Some(T::Kw(m)) if m == "init" || m == "deinit" => {
                            // skip a method body: consume until balanced braces
                            while !p.at("{") && p.peek().is_some() { p.bump(); }
                            if p.at("{") { let mut d = 0; loop { match p.bump() { Some(T::Sym(s)) if s == "{" => d += 1, Some(T::Sym(s)) if s == "}" => { d -= 1; if d == 0 { break; } }, Some(_) => {}, None => break } } }
                        }
                        Some(_) => { p.bump(); }
                        None => break,
                    }
                }
                p.tparams = saved_tp;
                if is_class { classes.push(ClassDef { name, fields, methods, is_actor }); } else { structs.push(StructDef { name, fields }); }
            }
            Some(T::Kw(k)) if k == "async" => {
                // `async func name(...) { .. }` (the `async` token is already consumed)
                if !matches!(p.bump(), Some(T::Kw(x)) if x == "func") { return Err("expected `func` after `async`".into()); }
                let name = match p.bump() { Some(T::Id(n)) => n, o => return Err(format!("func name, got {:?}", o)) };
                let tps = p.parse_type_params()?;
                let saved_tp = core::mem::take(&mut p.tparams);
                for tp in &tps { p.tparams.insert(tp.clone()); }
                p.eat("(")?;
                let mut params = Vec::new();
                while !p.at(")") {
                    let pn = match p.bump() { Some(T::Id(n)) => n, o => return Err(format!("param name, got {:?}", o)) };
                    p.eat(":")?; let pt = p.parse_type(&class_names, &struct_names)?; params.push((pn, pt));
                    if p.at(",") { p.bump(); }
                }
                p.eat(")")?;
                let ret = if p.at("->") { p.bump(); p.parse_type(&class_names, &struct_names)? } else { Kind::Int };
                p.eat("{")?;
                let body = p.parse_block(&class_names, &struct_names)?;
                p.tparams = saved_tp;
                let is_gen = body.iter().any(q_stmt_has_yield);
                funcs.push(Func { name, params, ret, body, is_gen, is_async: true });
            }
            Some(T::Kw(k)) if k == "func" => {
                let name = match p.bump() { Some(T::Id(n)) => n, o => return Err(format!("func name, got {:?}", o)) };
                let tps = p.parse_type_params()?;
                let saved_tp = core::mem::take(&mut p.tparams);
                for tp in &tps { p.tparams.insert(tp.clone()); }
                p.eat("(")?;
                let mut params = Vec::new();
                while !p.at(")") {
                    let pn = match p.bump() { Some(T::Id(n)) => n, o => return Err(format!("param name, got {:?}", o)) };
                    p.eat(":")?;
                    let pt = p.parse_type(&class_names, &struct_names)?;
                    params.push((pn, pt));
                    if p.at(",") { p.bump(); }
                }
                p.eat(")")?;
                let ret = if p.at("->") { p.bump(); p.parse_type(&class_names, &struct_names)? } else { Kind::Int };
                p.eat("{")?;
                let body = p.parse_block(&class_names, &struct_names)?;
                p.tparams = saved_tp;
                let is_gen = body.iter().any(q_stmt_has_yield);
                funcs.push(Func { name, params, ret, body, is_gen, is_async: false });
            }
            o => return Err(format!("unexpected at top level: {:?}", o)),
        }
    }
    Ok((classes, structs, enums, funcs))
}

impl P {
    fn parse_block(&mut self, cl: &[String], st: &[String]) -> Result<Vec<Stmt>, String> {
        let mut out = Vec::new();
        while !self.at("}") && self.peek().is_some() {
            let s = match self.parse_stmt(cl, st)? { Some(s) => s, None => continue };
            // `guard let x = opt else { els };` -> { let __g = opt; if __g == nil { els } else { let x = __g; <rest> } }
            if let Stmt::Guard { name, opt, els } = s {
                let mut rest = self.parse_block(cl, st)?;
                let tmp = alloc::format!("__g{}", self.i);
                let cond = Expr::Bin("==".into(), Box::new(Expr::Var(tmp.clone())), Box::new(Expr::Nil));
                let mut then_body = alloc::vec![Stmt::Var { name, kind: Kind::TypeVar, init: Expr::Var(tmp.clone()), weak: false }];
                then_body.append(&mut rest);
                out.push(Stmt::Scope(alloc::vec![
                    Stmt::Var { name: tmp.clone(), kind: Kind::TypeVar, init: opt, weak: false },
                    Stmt::If { cond, then: els, els: then_body },
                ]));
                // `parse_block(rest)` above already consumed the block's closing `}`.
                return Ok(out);
            }
            out.push(s);
        }
        self.eat("}")?;
        Ok(out)
    }
    fn parse_stmt(&mut self, cl: &[String], st: &[String]) -> Result<Option<Stmt>, String> {
        match self.peek().cloned() {
            Some(T::Kw(k)) if k == "weak" => {
                self.bump();
                // expect var/let
                match self.bump() { Some(T::Kw(v)) if v == "var" || v == "let" => {}, o => return Err(format!("weak must precede var/let, got {:?}", o)) }
                let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("var name, got {:?}", o)) };
                self.eat(":")?;
                let kind = self.parse_type(cl, st)?;
                self.eat("=")?;
                let init = self.parse_expr(cl, st)?;
                self.eat(";")?;
                Ok(Some(Stmt::Var { name, kind, init, weak: true }))
            }
            Some(T::Kw(k)) if k == "var" || k == "let" => {
                self.bump();
                let weak = if self.atkw("weak") { self.bump(); true } else { false };
                let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("var name, got {:?}", o)) };
                self.eat(":")?;
                let kind = self.parse_type(cl, st)?;
                self.eat("=")?;
                let init = self.parse_expr(cl, st)?;
                self.eat(";")?;
                Ok(Some(Stmt::Var { name, kind, init, weak }))
            }
            Some(T::Kw(k)) if k == "print" => { self.bump(); self.eat("(")?; let e = self.parse_expr(cl, st)?; self.eat(")")?; self.eat(";")?; Ok(Some(Stmt::Print(e))) }
            Some(T::Kw(k)) if k == "return" => { self.bump(); let e = self.parse_expr(cl, st)?; self.eat(";")?; Ok(Some(Stmt::Return(e))) }
            Some(T::Kw(k)) if k == "yield" => { self.bump(); let e = self.parse_expr(cl, st)?; self.eat(";")?; Ok(Some(Stmt::Yield(e))) }
            Some(T::Kw(k)) if k == "switch" => {
                // `switch subj { case P: ...; ...; default: ... }` -> if/else chain. A case may be:
                //   * an expression (int/str/bool literal)  -> `subj == P`
                //   * an enum pattern `.Variant` / `.Variant(let x)` -> `subj.__tag == ord`, binding x
                //     to the payload field `subj.p0`.
                self.bump();
                let subj = self.parse_expr(cl, st)?;
                self.eat("{")?;
                let mut arms: alloc::vec::Vec<(Expr, alloc::vec::Vec<Stmt>)> = alloc::vec::Vec::new();
                let mut default_body: alloc::vec::Vec<Stmt> = alloc::vec::Vec::new();
                while !self.at("}") {
                    if self.atkw("case") {
                        self.bump();
                        // Enum pattern lead: `.Variant` (Swift) or `Enum.Variant`.
                        let mut bindings: alloc::vec::Vec<Stmt> = alloc::vec::Vec::new();
                        let pat = if self.at(".") {
                            self.bump(); // .
                            let vn = match self.bump() { Some(T::Id(v)) => v, o => return Err(format!("case variant, got {:?}", o)) };
                            // find the enum whose variants include vn, get ordinal
                            let (ename, ord) = find_enum_variant(self, &vn).ok_or_else(|| format!("unknown enum case `.{}`", vn))?;
                            let tagf = Expr::Field(Box::new(subj.clone()), "__tag".to_string());
                            let _ = &ename;
                            if self.at("(") {
                                self.bump(); let mut i = 0usize;
                                while !self.at(")") {
                                    // `let name` binding
                                    if self.atkw("let") { self.bump(); }
                                    if let Some(T::Id(bn)) = self.bump() { let pf = Expr::Field(Box::new(subj.clone()), alloc::format!("p{}", i)); bindings.push(Stmt::Var { name: bn, kind: Kind::Int, init: pf, weak: false }); }
                                    i += 1;
                                    if self.at(",") { self.bump(); }
                                }
                                self.eat(")")?;
                            }
                            Expr::Bin("==".into(), Box::new(tagf), Box::new(Expr::Int(ord))) // already a Bool condition
                        } else {
                            let p = self.parse_expr(cl, st)?;
                            Expr::Bin("==".into(), Box::new(subj.clone()), Box::new(p)) // subj == literal
                        };
                        self.eat(":")?;
                        let mut body = alloc::vec::Vec::new();
                        body.extend(bindings);
                        while !self.atkw("case") && !self.atkw("default") && !self.at("}") {
                            if let Some(s) = self.parse_stmt(cl, st)? { body.push(s); }
                        }
                        arms.push((pat, body));
                    } else if self.atkw("default") {
                        self.bump(); self.eat(":")?;
                        while !self.atkw("case") && !self.at("}") {
                            if let Some(s) = self.parse_stmt(cl, st)? { default_body.push(s); }
                        }
                    } else { self.bump(); }
                }
                self.eat("}")?;
                let mut else_body = default_body;
                for (cond, body) in arms.into_iter().rev() {
                    else_body = alloc::vec![Stmt::If { cond, then: body, els: else_body }];
                }
                Ok(Some(if else_body.len() == 1 { else_body.pop().unwrap() } else { Stmt::Scope(else_body) }))
            }
            Some(T::Kw(k)) if k == "guard" && matches!(self.t.get(self.i + 1), Some(T::Kw(w)) if w == "let") => {
                // `guard let name = opt else { E };` — the rest of the block runs only on success.
                // Emitted as a Guard marker; parse_block stitches the rest into the success branch.
                self.bump(); // guard
                self.bump(); // let
                let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("guard-let binding, got {:?}", o)) };
                self.eat("=")?;
                let opt = self.parse_expr(cl, st)?;
                if !self.atkw("else") { return Err("guard let needs `else`".into()); }
                self.bump(); // else
                self.eat("{")?; let els = self.parse_block(cl, st)?;
                if self.at(";") { self.bump(); }
                Ok(Some(Stmt::Guard { name, opt, els }))
            }
            Some(T::Kw(k)) if k == "if" && matches!(self.t.get(self.i + 1), Some(T::Kw(w)) if w == "let") => {
                // `if let name = opt { then } else { els }` (Swift optional binding):
                //   { let __ifopt = opt; if __ifopt != nil { let name: T = __ifopt; then } else { els } }
                self.bump(); // if
                self.bump(); // let
                let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("if-let binding, got {:?}", o)) };
                self.eat("=")?;
                let opt = self.parse_expr(cl, st)?;
                self.eat("{")?; let then = self.parse_block(cl, st)?;
                let els = if self.atkw("else") { self.bump(); self.eat("{")?; self.parse_block(cl, st)? } else { Vec::new() };
                let tmp = alloc::format!("__ifopt{}", self.i);
                let cond = Expr::Bin("!=".into(), Box::new(Expr::Var(tmp.clone())), Box::new(Expr::Nil));
                let mut inner_then = alloc::vec![Stmt::Var { name, kind: Kind::TypeVar, init: Expr::Var(tmp.clone()), weak: false }];
                inner_then.extend(then);
                Ok(Some(Stmt::Scope(alloc::vec![
                    Stmt::Var { name: tmp.clone(), kind: Kind::TypeVar, init: opt, weak: false },
                    Stmt::If { cond, then: inner_then, els },
                ])))
            }
            Some(T::Kw(k)) if k == "if" => {
                self.bump(); let cond = self.parse_expr(cl, st)?; self.eat("{")?; let then = self.parse_block(cl, st)?;
                let els = if self.atkw("else") { self.bump(); self.eat("{")?; self.parse_block(cl, st)? } else { Vec::new() };
                Ok(Some(Stmt::If { cond, then, els }))
            }
            Some(T::Kw(k)) if k == "while" => {
                self.bump(); let cond = self.parse_expr(cl, st)?; self.eat("{")?; let body = self.parse_block(cl, st)?;
                Ok(Some(Stmt::While { cond, body }))
            }
            Some(T::Kw(k)) if k == "for" => {
                self.bump();
                let var = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("for var, got {:?}", o)) };
                if !matches!(self.bump(), Some(T::Kw(x)) if x == "in") { return Err("expected `in` in for".into()); }
                let first = self.parse_expr(cl, st)?;
                if self.at("..") || self.at("..<") || self.at("...") {
                    let inclusive = self.at("...");
                    self.bump(); // the range operator token
                    let mut hi = self.parse_expr(cl, st)?;
                    if inclusive {
                        // Swift `a...b` is INCLUSIVE: iterate a..=b  -> represent as hi+1 exclusive.
                        hi = Expr::Bin("+".into(), Box::new(hi), Box::new(Expr::Int(1)));
                    }
                    self.eat("{")?; let body = self.parse_block(cl, st)?;
                    Ok(Some(Stmt::ForRange { var, lo: first, hi, body }))
                } else {
                    self.eat("{")?; let body = self.parse_block(cl, st)?;
                    Ok(Some(Stmt::ForIn { var, list: first, body }))
                }
            }
            Some(T::Kw(k)) if k == "break" => { self.bump(); self.eat(";")?; Ok(Some(Stmt::Break)) }
            Some(T::Kw(k)) if k == "continue" => { self.bump(); self.eat(";")?; Ok(Some(Stmt::Continue)) }
            Some(T::Sym(s)) if s == "{" => { self.bump(); let b = self.parse_block(cl, st)?; Ok(Some(Stmt::Scope(b))) }
            Some(T::Kw(k)) if k == "sync" => {
                self.bump();
                let recv = match self.peek().cloned() {
                    Some(T::Kw(x)) if x == "self" => { self.bump(); Expr::Var("self".to_string()) }
                    Some(T::Id(n)) => { self.bump(); Expr::Var(n) }
                    _ => return Err("sync call receiver expected".into()),
                };
                self.eat(".")?;
                let m = match self.bump() { Some(T::Id(f)) => f, o => return Err(format!("method name, got {:?}", o)) };
                self.eat("(")?;
                let mut args = Vec::new();
                while !self.at(")") { args.push(self.parse_expr(cl, st)?); if self.at(",") { self.bump(); } }
                self.eat(")")?; self.eat(";")?;
                return Ok(Some(Stmt::SyncCall(Box::new(recv), m, args)));
            }
            Some(T::Kw(k)) if k == "self" => {
                self.bump();
                // `self.method(args);` or `self.field = e`
                let mut base = Expr::Var("self".to_string());
                loop {
                    self.eat(".")?;
                    let f = match self.bump() { Some(T::Id(f)) => f, o => return Err(format!("field/method name, got {:?}", o)) };
                    if self.at("(") {
                        self.bump();
                        let mut args = Vec::new();
                        while !self.at(")") { args.push(self.parse_expr(cl, st)?); if self.at(",") { self.bump(); } }
                        self.eat(")")?; self.eat(";")?;
                        return Ok(Some(Stmt::ExprStmt(Expr::Method(Box::new(base), f, args))));
                    } else if self.at(".") { base = Expr::Field(Box::new(base), f); }
                    else { self.eat("=")?; let e = self.parse_expr(cl, st)?; self.eat(";")?; return Ok(Some(Stmt::FieldSet(Box::new(base), f, e))); }
                }
            }
            Some(T::Id(n)) => {
                // Bare call statement `foo(args);` — parse as an expression statement.
                if matches!(self.t.get(self.i + 1), Some(T::Sym(s)) if s == "(") {
                    let e = self.parse_expr(cl, st)?;
                    self.eat(";")?;
                    return Ok(Some(Stmt::ExprStmt(e)));
                }
                self.bump();
                // field assign `x.f = e` or nested `x.a.b = e` (receiver is a var or field chain)
                if self.at(".") {
                    // `.name` is a method call if `(` follows, else a field (chain) that ends in `=`.
                    let mut base = Expr::Var(n.clone());
                    loop {
                        self.eat(".")?;
                        let f = match self.bump() { Some(T::Id(f)) => f, o => return Err(format!("field/method name, got {:?}", o)) };
                        if self.at("(") {
                            self.bump();
                            let mut args = Vec::new();
                            while !self.at(")") { args.push(self.parse_expr(cl, st)?); if self.at(",") { self.bump(); } }
                            self.eat(")")?;
                            self.eat(";")?;
                            return Ok(Some(Stmt::ExprStmt(Expr::Method(Box::new(base), f, args))));
                        } else if self.at(".") {
                            base = Expr::Field(Box::new(base), f);
                        } else {
                            self.eat("=")?;
                            let e = self.parse_expr(cl, st)?;
                            self.eat(";")?;
                            return Ok(Some(Stmt::FieldSet(Box::new(base), f, e)));
                        }
                    }
                }
                if self.at("=") { self.bump(); let e = self.parse_expr(cl, st)?; self.eat(";")?; Ok(Some(Stmt::Assign(n, e))) }
                else { Err(format!("unexpected `{}`", n)) }
            }
            Some(_) => { self.bump(); Ok(None) }
            None => Ok(None),
        }
    }
    fn parse_expr(&mut self, cl: &[String], st: &[String]) -> Result<Expr, String> { self.parse_cmp(cl, st) }
    fn parse_cmp(&mut self, cl: &[String], st: &[String]) -> Result<Expr, String> {
        let mut l = self.parse_bitor(cl, st)?;
        loop { let op = match self.peek() { Some(T::Sym(s)) if matches!(s.as_str(), "=="|"!="|"<"|">"|"<="|">=") => s.clone(), _ => break }; self.bump(); let r = self.parse_bitor(cl, st)?; l = Expr::Bin(op, Box::new(l), Box::new(r)); }
        Ok(l)
    }
    fn parse_bitor(&mut self, cl: &[String], st: &[String]) -> Result<Expr, String> {
        let mut l = self.parse_bitxor(cl, st)?;
        loop { let op = match self.peek() { Some(T::Sym(s)) if s == "|" => s.clone(), _ => break }; self.bump(); let r = self.parse_bitxor(cl, st)?; l = Expr::Bin(op, Box::new(l), Box::new(r)); }
        Ok(l)
    }
    fn parse_bitxor(&mut self, cl: &[String], st: &[String]) -> Result<Expr, String> {
        let mut l = self.parse_bitand(cl, st)?;
        loop { let op = match self.peek() { Some(T::Sym(s)) if s == "^" => s.clone(), _ => break }; self.bump(); let r = self.parse_bitand(cl, st)?; l = Expr::Bin(op, Box::new(l), Box::new(r)); }
        Ok(l)
    }
    fn parse_bitand(&mut self, cl: &[String], st: &[String]) -> Result<Expr, String> {
        let mut l = self.parse_shift(cl, st)?;
        loop { let op = match self.peek() { Some(T::Sym(s)) if s == "&" => s.clone(), _ => break }; self.bump(); let r = self.parse_shift(cl, st)?; l = Expr::Bin(op, Box::new(l), Box::new(r)); }
        Ok(l)
    }
    fn parse_shift(&mut self, cl: &[String], st: &[String]) -> Result<Expr, String> {
        let mut l = self.parse_add(cl, st)?;
        loop { let op = match self.peek() { Some(T::Sym(s)) if s == "<<" || s == ">>" => s.clone(), _ => break }; self.bump(); let r = self.parse_add(cl, st)?; l = Expr::Bin(op, Box::new(l), Box::new(r)); }
        Ok(l)
    }
    fn parse_add(&mut self, cl: &[String], st: &[String]) -> Result<Expr, String> {
        let mut l = self.parse_mul(cl, st)?;
        loop { let op = match self.peek() { Some(T::Sym(s)) if s == "+" || s == "-" => s.clone(), _ => break }; self.bump(); let r = self.parse_mul(cl, st)?; l = Expr::Bin(op, Box::new(l), Box::new(r)); }
        Ok(l)
    }
    fn parse_await(&mut self, cl: &[String], st: &[String]) -> Result<Expr, String> {
        if matches!(self.peek(), Some(T::Kw(k)) if k == "await") { self.bump(); return Ok(Expr::Await(Box::new(self.parse_postfix(cl, st)?))); }
        self.parse_postfix(cl, st)
    }
    fn parse_mul(&mut self, cl: &[String], st: &[String]) -> Result<Expr, String> {
        let mut l = self.parse_await(cl, st)?;
        loop { let op = match self.peek() { Some(T::Sym(s)) if matches!(s.as_str(), "*"|"/"|"%") => s.clone(), _ => break }; self.bump(); let r = self.parse_await(cl, st)?; l = Expr::Bin(op, Box::new(l), Box::new(r)); }
        Ok(l)
    }
    fn parse_postfix(&mut self, cl: &[String], st: &[String]) -> Result<Expr, String> {
        let mut e = self.parse_primary(cl, st)?;
        loop {
            if self.at(".") {
                self.bump();
                let f = match self.bump() { Some(T::Id(f)) => f, o => return Err(format!("field, got {:?}", o)) };
                if self.at("(") {
                    self.bump();
                    let mut args = alloc::vec::Vec::new();
                    while !self.at(")") {
                        // Swift argument labels: `sort(by: { .. })` — an `Id :` prefix is the label;
                        // skip it and keep the value positional (labels are documentation here).
                        if matches!(self.peek(), Some(T::Id(_))) && matches!(self.t.get(self.i + 1), Some(T::Sym(x)) if x == ":") {
                            self.bump(); self.bump();
                        }
                        args.push(self.parse_expr(cl, st)?); if self.at(",") { self.bump(); }
                    }
                    self.eat(")")?;
                    // Trailing closure: `xs.fold(0) { a, x in .. }` — a `{` right after `)` whose
                    // contents look like a lambda (params then `in`). Append it as the last argument.
                    if self.at("{") && matches!(self.t.get(self.i + 1), Some(T::Id(n)) if n.starts_with('$')) {
                        // Swift `$0` shorthand trailing closure: `xs.fold(0) { $0 + $1 }`.
                        self.bump(); // {
                        let body = self.parse_expr(cl, st)?;
                        self.eat("}")?;
                        let mut max_i = 0usize;
                        collect_dollar_max(&body, &mut max_i);
                        let params: Vec<String> = (0..=max_i).map(|k| alloc::format!("${}", k)).collect();
                        args.push(Expr::Lambda(params, Box::new(body)));
                    } else if self.at("{") {
                        let is_lam = {
                            let mut j = self.i + 1;
                            let mut ok = false;
                            while let Some(t) = self.t.get(j) {
                                match t {
                                    T::Id(_) => j += 1,
                                    T::Sym(x) if x == "," => j += 1,
                                    T::Kw(k2) if k2 == "in" => { ok = true; break; }
                                    _ => break,
                                }
                            }
                            ok
                        };
                        if is_lam {
                            self.bump(); // {
                            let mut params = alloc::vec::Vec::new();
                            loop {
                                match self.peek().cloned() { Some(T::Id(n)) => { self.bump(); params.push(n); } _ => break }
                                if self.at(",") { self.bump(); } else { break; }
                            }
                            if !self.atkw("in") { return Err("lambda: expected `in`".into()); }
                            self.bump();
                            let body = self.parse_expr(cl, st)?;
                            self.eat("}")?;
                            args.push(Expr::Lambda(params, Box::new(body)));
                        }
                    }
                    e = Expr::Method(Box::new(e), f, args);
                } else if self.at("{") && matches!(self.t.get(self.i + 1), Some(T::Id(n)) if n.starts_with('$')) {
                    // Swift `$0` shorthand trailing closure: `xs.map { $0 * 2 }`.
                    self.bump(); // {
                    let body = self.parse_expr(cl, st)?;
                    self.eat("}")?;
                    let mut max_i = 0usize;
                    collect_dollar_max(&body, &mut max_i);
                    let params: Vec<String> = (0..=max_i).map(|k| alloc::format!("${}", k)).collect();
                    e = Expr::Method(Box::new(e), f, alloc::vec![Expr::Lambda(params, Box::new(body))]);
                } else if self.at("{") {
                    // Trailing closure with NO parentheses: `xs.map { x in .. }`. Only when the
                    // brace contents look like a lambda (`Id .. in`), not a real block.
                    let is_lam = {
                        let mut j = self.i + 1;
                        let mut ok = false;
                        while let Some(t) = self.t.get(j) {
                            match t {
                                T::Id(_) => j += 1,
                                T::Sym(x) if x == "," => j += 1,
                                T::Kw(k2) if k2 == "in" => { ok = true; break; }
                                _ => break,
                            }
                        }
                        ok
                    };
                    if is_lam {
                        self.bump(); // {
                        let mut params = alloc::vec::Vec::new();
                        loop {
                            match self.peek().cloned() { Some(T::Id(n)) => { self.bump(); params.push(n); } _ => break }
                            if self.at(",") { self.bump(); } else { break; }
                        }
                        if !self.atkw("in") { return Err("lambda: expected `in`".into()); }
                        self.bump();
                        let body = self.parse_expr(cl, st)?;
                        self.eat("}")?;
                        e = Expr::Method(Box::new(e), f, alloc::vec![Expr::Lambda(params, Box::new(body))]);
                    } else {
                        e = Expr::Field(Box::new(e), f);
                    }
                } else {
                    e = Expr::Field(Box::new(e), f);
                }
            } else if self.at("[") {
                self.bump();
                let idx = self.parse_expr(cl, st)?;
                self.eat("]")?;
                e = Expr::Index(Box::new(e), Box::new(idx));
            } else { break; }
        }
        Ok(e)
    }
    fn parse_primary(&mut self, cl: &[String], st: &[String]) -> Result<Expr, String> {
        match self.bump() {
            Some(T::Num(n)) => Ok(Expr::Int(n)),
            Some(T::Str(s)) => {
                if s.contains("\\(") {
                    // Swift string interpolation `"...\(expr)..."` -> concatenation of literal
                    // segments and stringified expressions.
                    let segs = split_interp(&s, cl, st)?;
                    Ok(Expr::Interp(segs))
                } else { Ok(Expr::Str(s)) }
            }
            Some(T::Kw(k)) if k == "self" => Ok(Expr::Var("self".to_string())),
            Some(T::Kw(k)) if k == "true" => Ok(Expr::Bool(true)),
            Some(T::Kw(k)) if k == "false" => Ok(Expr::Bool(false)),
            Some(T::Kw(k)) if k == "nil" => Ok(Expr::Nil),
            Some(T::Id(n)) => {
                // Enum construction `E.Variant(args)` (n is an enum name, next is `.`).
                if self.at(".") && self.enum_variants.contains_key(&n) {
                    if let Some(T::Id(vn)) = self.t.get(self.i + 1).cloned() {
                        self.bump(); // .
                        self.bump(); // variant
                        let ord = self.enum_variants.get(&n).and_then(|vs| vs.iter().position(|v| *v == vn)).unwrap_or(0) as i64;
                        let mut args = Vec::new();
                        if self.at("(") { self.bump(); while !self.at(")") { args.push(self.parse_expr(cl, st)?); if self.at(",") { self.bump(); } } self.eat(")")?; }
                        return Ok(Expr::EnumLit(n, vn, ord, args));
                    }
                }
                if self.at("(") {
                    self.bump(); let mut args = Vec::new();
                    while !self.at(")") { args.push(self.parse_expr(cl, st)?); if self.at(",") { self.bump(); } }
                    self.eat(")")?;
                    // `String(x)` / `Int(s)` conversions (Swift core).
                    if n == "String" && args.len() == 1 { return Ok(Expr::ToStr(Box::new(args.pop().unwrap()))); }
                    if n == "Int" && args.len() == 1 { return Ok(Expr::ToInt(Box::new(args.pop().unwrap()))); }
                    if cl.iter().any(|c| *c == n) { Ok(Expr::New(n)) }
                    else if st.iter().any(|c| *c == n) { Ok(Expr::StructNew(n)) }
                    else { Ok(Expr::Call(n, args)) }
                } else { Ok(Expr::Var(n)) }
            }
            Some(T::Sym(s)) if s == "(" => { let e = self.parse_expr(cl, st)?; self.eat(")")?; Ok(e) }
            Some(T::Sym(s)) if s == "[" => {
                let mut items = Vec::new();
                while !self.at("]") { items.push(self.parse_expr(cl, st)?); if self.at(",") { self.bump(); } }
                self.eat("]")?;
                Ok(Expr::ListLit(items))
            }
            Some(T::Sym(s)) if s == "{" => {
                // `{ x in expr }` is a lambda; otherwise a `{k: v}` map literal.
                let is_lambda = {
                    let mut j = self.i;
                    let mut ok = false;
                    while let Some(t) = self.t.get(j) {
                        match t {
                            T::Id(_) => { j += 1; }
                            T::Sym(s) if s == "," => { j += 1; }
                            T::Kw(k2) if k2 == "in" => { ok = true; break; }
                            _ => break,
                        }
                    }
                    ok
                };
                if is_lambda {
                    {
                        let mut params = Vec::new();
                        loop {
                            match self.peek().cloned() { Some(T::Id(n)) => { self.bump(); params.push(n); } _ => break }
                            if self.at(",") { self.bump(); } else { break; }
                        }
                        if !self.atkw("in") { return Err("lambda: expected `in`".into()); }
                        self.bump(); // in
                        let body = self.parse_expr(cl, st)?;
                        self.eat("}")?;
                        return Ok(Expr::Lambda(params, Box::new(body)));
                    }
                }
                // Swift `$0`/`$1` shorthand closure: `{ $0 * 2 }` (no `in`). Detect a body whose
                // first token is `$N`; synthesize params `$0..$max` and bind them to the body.
                if matches!(self.peek(), Some(T::Id(n)) if n.starts_with('$')) {
                    let body = self.parse_expr(cl, st)?;
                    self.eat("}")?;
                    // Collect the max $N index used.
                    let mut max_i = 0usize;
                    collect_dollar_max(&body, &mut max_i);
                    let params: Vec<String> = (0..=max_i).map(|k| alloc::format!("${}", k)).collect();
                    return Ok(Expr::Lambda(params, Box::new(body)));
                }
                let mut items = Vec::new();
                while !self.at("}") { let k = self.parse_expr(cl, st)?; self.eat(":")?; let v = self.parse_expr(cl, st)?; items.push((k, v)); if self.at(",") { self.bump(); } }
                self.eat("}")?;
                Ok(Expr::MapLit(items))
            }
            o => Err(format!("unexpected in expr: {:?}", o)),
        }
    }
}

// ---------------- Checker (static typing + ARC rules) ----------------

#[derive(Clone, Debug)]
pub struct ArcErr(pub String);
impl core::fmt::Display for ArcErr { fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { write!(f, "ARC error: {}", self.0) } }

struct Ck<'a> {
    classes: &'a [ClassDef],
    structs: &'a [StructDef],
    sigs: BTreeMap<String, (Vec<Kind>, Kind)>,
    vars: BTreeMap<String, (Kind, bool)>, // kind, is_weak
    cur_ret: Kind,
    err: Option<String>,
}
impl<'a> Ck<'a> {
    fn fail(&mut self, m: String) { if self.err.is_none() { self.err = Some(m); } }
    fn field_kind(&self, k: Kind, f: &str) -> Option<Kind> {
        match k {
            Kind::Class(i) => self.classes.get(i).and_then(|c| c.fields.iter().find(|(n, _)| n == f).map(|(_, t)| *t)),
            Kind::Struct(i) => self.structs.get(i).and_then(|c| c.fields.iter().find(|(n, _)| n == f).map(|(_, t)| *t)),
            _ => None,
        }
    }
    fn check_expr(&mut self, e: &Expr) -> Kind {
        match e {
            Expr::Interp(segs) => { for sg in segs { if let StrSeg::Expr(e) = sg { let _ = self.check_expr(e); } } Kind::Str }
            Expr::ListLit(items) => {
                let mut tag = 0usize;
                for (i, it) in items.iter().enumerate() { let k = self.check_expr(it); if i == 0 { tag = elem_tag(k); } }
                Kind::List(tag)
            }
            Expr::MapLit(items) => {
                let mut kt = 0usize; let mut vt = 0usize;
                for (i, (k, v)) in items.iter().enumerate() { let kk = self.check_expr(k); let vk = self.check_expr(v); if i == 0 { kt = elem_tag(kk); vt = elem_tag(vk); } }
                Kind::Map(kt, vt)
            }
            Expr::Lambda(params, body) => {
                let saved: alloc::vec::Vec<(String, bool)> = params.iter().map(|p| (p.clone(), self.vars.contains_key(p))).collect();
                for p in params { self.vars.insert(p.clone(), (Kind::Int, false)); }
                let _ = self.check_expr(body);
                for (p, had) in saved { if !had { self.vars.remove(&p); } }
                Kind::Int
            }
            Expr::Closure(_) => Kind::Int,
            Expr::Await(inner) => {
                let _ = self.check_expr(inner);
                if let Expr::Call(name, _) = &**inner { if let Some((_, ret)) = self.sigs.get(name).cloned() { return ret; } }
                Kind::Int
            }
            Expr::Index(c, i) => {
                let ck = self.check_expr(c); let _ = self.check_expr(i);
                match ck { Kind::List(t) => tag_elem(t), Kind::Map(_, vt) => tag_elem(vt), _ => Kind::Int }
            }
            Expr::ToStr(e) => { let _ = self.check_expr(e); Kind::Str }
            Expr::ToInt(e) => { let _ = self.check_expr(e); Kind::Int }
            Expr::EnumLit(ename, _vname, _ord, args) => {
                for a in args { let _ = self.check_expr(a); }
                match self.structs.iter().position(|s| s.name == *ename) { Some(i) => Kind::Struct(i), None => Kind::Int }
            }
            Expr::Nil => Kind::TypeVar,
            Expr::Int(_) => Kind::Int,
            Expr::Bool(_) => Kind::Bool,
            Expr::Str(_) => Kind::Str,
            Expr::Var(n) => match self.vars.get(n) { Some((k, _)) => *k, None => { self.fail(format!("unknown variable `{}`", n)); Kind::Int } },
            Expr::New(cn) => {
                match self.classes.iter().position(|c| c.name == *cn) { Some(i) => Kind::Class(i), None => { self.fail(format!("unknown class `{}`", cn)); Kind::Int } }
            }
            Expr::StructNew(cn) => {
                match self.structs.iter().position(|c| c.name == *cn) { Some(i) => Kind::Struct(i), None => { self.fail(format!("unknown struct `{}`", cn)); Kind::Int } }
            }
            Expr::Field(r, f) => {
                let rk = self.check_expr(r);
                if let Kind::Class(ci) = rk {
                    if self.classes.get(ci).map(|c| c.is_actor).unwrap_or(false) {
                        self.fail(format!("cannot access actor field `{}` from outside: actors are isolated (use a method)", f));
                        return Kind::Int;
                    }
                }
                // Swift-style collection properties: `xs.count` (Int), `xs.first` / `xs.last`
                // (element, optional in Swift; here its value, or 0/nil-ish when empty).
                if matches!(f.as_str(), "count" | "length") {
                    if matches!(rk, Kind::List(_) | Kind::Str | Kind::Map(_, _)) { return Kind::Int; }
                }
                if matches!(f.as_str(), "first" | "last") {
                    if let Kind::List(t) = rk { return tag_elem(t); }
                }
                // Swift-style map properties: `m.keys` / `m.values` are lists.
                if f == "keys" || f == "values" {
                    if matches!(rk, Kind::Map(_, _)) { return Kind::List(0); }
                }
                match self.field_kind(rk, f) { Some(t) => t, None => { self.fail(format!("no field `{}` on type {:?}", f, rk)); Kind::Int } }
            }
            Expr::Method(r, m, args) => {
                let recv_k = self.check_expr(r);
                // Actor / class method call — type-check the method body with self+fields+params.
                if let Kind::Class(ci) = recv_k {
                    if let Some(meth) = self.classes.get(ci).and_then(|c| c.methods.iter().find(|mm| mm.name == *m)).cloned() {
                        let fields: alloc::vec::Vec<(String, Kind)> = self.classes[ci].fields.clone();
                        let saved: Vec<(String, Option<(Kind, bool)>)> = fields.iter().map(|(f, _)| (f.clone(), self.vars.get(f).cloned())).collect();
                        let psaved: Vec<(String, Option<(Kind, bool)>)> = meth.params.iter().map(|(p, _)| (p.clone(), self.vars.get(p).cloned())).collect();
                        for (f, k) in &fields { self.vars.insert(f.clone(), (*k, false)); }
                        for (p, k) in &meth.params { self.vars.insert(p.clone(), (*k, false)); }
                        let sp = self.vars.insert("self".to_string(), (Kind::Class(ci), false));
                        for a in args { let _ = self.check_expr(a); }
                        self.check_stmts(&meth.body);
                        // restore `self` (may have been set by an enclosing method frame)
                        match sp { Some(prev) => { self.vars.insert("self".to_string(), prev); }, None => { self.vars.remove("self"); } }
                        for (f, old) in saved { match old { Some(v) => { self.vars.insert(f, v); }, None => { self.vars.remove(&f); } } }
                        for (p, old) in psaved { match old { Some(v) => { self.vars.insert(p, v); }, None => { self.vars.remove(&p); } } }
                        return Kind::Int;
                    }
                }
                if matches!(m.as_str(), "map" | "filter" | "fold" | "reduce" | "forEach" | "any" | "all" | "allSatisfy" | "zipWith" | "partition" | "associateBy" | "associateWith" | "groupBy") {
                    if let Some(li) = args.iter().position(|a| matches!(a, Expr::Lambda(..))) {
                        if let Expr::Lambda(params, body) = &args[li] {
                            let saved: Vec<(String, bool)> = params.iter().map(|p| (p.clone(), self.vars.contains_key(p))).collect();
                            for p in params { self.vars.insert(p.clone(), (Kind::Int, false)); }
                            let _ = self.check_expr(body);
                            for (p, had) in saved { if !had { self.vars.remove(&p); } }
                        }
                        for (i, a) in args.iter().enumerate() { if i != li { let _ = self.check_expr(a); } }
                        return match m.as_str() {
                            "map" | "filter" | "zipWith" | "partition" => Kind::List(0),
                            "associateBy" | "associateWith" | "groupBy" => Kind::Map(0, 0),
                            "any" | "all" | "allSatisfy" => Kind::Bool,
                            _ => Kind::Int,
                        };
                    }
                }
                for a in args { let _ = self.check_expr(a); }
                // String/collection methods: case/trim/replace return Str; len/find/bytes/index-of Int.
                match m.as_str() {
                    "reversed" | "reverse" | "sorted" | "enumerate" | "distinct" | "take" | "drop" | "skip" | "zip" | "flatten" | "chunked" | "flatMap" | "windowed" | "zipWith" | "partition" | "prefix" | "suffix" | "dropFirst" | "dropLast" => Kind::List(0),
                    "sort" => Kind::List(0),
                    "split" | "bytes" => Kind::List(2),
                    "keys" => match recv_k { Kind::Map(kt, _) => Kind::List(kt), _ => Kind::List(0) },
                    "values" => Kind::List(0),
                    "containsKey" | "hasKey" => Kind::Bool,
                    // String-returning methods.
                    "upper" | "uppercase" | "uppercased" | "lower" | "lowercase" | "lowercased" | "trim" | "trimmed" | "replace" | "replacing" | "join" | "joined" => Kind::Str,
                    "hasPrefix" | "has_prefix" | "hasSuffix" | "has_suffix" => Kind::Bool,
                    _ => Kind::Int,
                }
            }
            Expr::Bin(op, a, b) => {
                let ta = self.check_expr(a); let tb = self.check_expr(b);
                match op.as_str() {
                    "+" if (ta == Kind::Str || tb == Kind::Str) => {
                        // String concatenation: both operands must be Str (or erased TypeVar).
                        if !kcompat(ta, Kind::Str) || !kcompat(tb, Kind::Str) { self.fail(format!("`+` on a Str needs Str operands, got {:?} and {:?}", ta, tb)); }
                        Kind::Str
                    }
                    "+"|"-"|"*"|"/"|"%"|"&"|"|"|"^"|"<<"|">>" => { if !(kcompat(ta, Kind::Int) && ta != Kind::Str) || !(kcompat(tb, Kind::Int) && tb != Kind::Str) { self.fail(format!("`{}` needs Int operands", op)); } Kind::Int }
                    "=="|"!="|"<"|">"|"<="|">=" => { if !kcompat(ta, tb) { self.fail(format!("cannot compare {:?} with {:?}", ta, tb)); } Kind::Bool }
                    _ => Kind::Int,
                }
            }
            Expr::Call(name, args) => {
                // Cross-domain messaging on the shared EarthVM runtime.
                if name == "send" || name == "recv" {
                    for a in args { let _ = self.check_expr(a); }
                    return Kind::Int;
                }
                if self.vars.contains_key(name) && !self.sigs.contains_key(name) {
                    for a in args { let _ = self.check_expr(a); }
                    return Kind::Int;
                }
                let (ps, ret) = match self.sigs.get(name).cloned() {
                    Some(x) => x,
                    None => { for a in args { let _ = self.check_expr(a); } return Kind::Int; }
                };
                if ps.len() != args.len() { self.fail(format!("`{}` expects {} args, got {}", name, ps.len(), args.len())); }
                for (i, a) in args.iter().enumerate() { let at = self.check_expr(a); if let Some(pt) = ps.get(i) { if !kcompat(at, *pt) { self.fail(format!("arg {} of `{}`: expected {:?}, got {:?}", i + 1, name, pt, at)); } } }
                ret
            }
        }
    }
    fn check_stmts(&mut self, s: &[Stmt]) { for x in s { self.check_stmt(x); if self.err.is_some() { return; } } }
    fn check_stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Guard { .. } => { /* transformed in parse_block; unreachable here */ }
            Stmt::Var { name, kind, init, weak } => {
                let it = self.check_expr(init);
                // `weak` only valid for class-typed vars, and the initializer must be a class
                if *weak {
                    if !matches!(kind, Kind::Class(_)) { self.fail(format!("`weak` variable `{}` must have class type", name)); }
                    if !matches!(it, Kind::Class(_)) { self.fail(format!("`weak` initializer for `{}` must be a class instance", name)); }
                } else if !kcompat(it, *kind) {
                    self.fail(format!("cannot init `{}`: expected {:?}, got {:?}", name, kind, it));
                }
                self.vars.insert(name.clone(), (*kind, *weak));
            }
            Stmt::Assign(name, e) => {
                let t = self.check_expr(e);
                match self.vars.get(name).cloned() {
                    Some((k, _)) if kcompat(k, t) => {}
                    Some((k, _)) => self.fail(format!("cannot assign {:?} to `{}` of type {:?}", t, name, k)),
                    None => self.fail(format!("assign to unknown `{}`", name)),
                }
            }
            Stmt::FieldSet(r, f, e) => {
                let rk = self.check_expr(r);
                // Isolation: writing an actor's field from outside is not allowed.
                if let Kind::Class(ci) = rk {
                    if self.classes.get(ci).map(|c| c.is_actor).unwrap_or(false) {
                        // Allow when the receiver is `self` (inside the actor's own method).
                        let is_self = matches!(&**r, Expr::Var(n) if n == "self");
                        if !is_self { self.fail(format!("cannot write actor field `{}` from outside: actors are isolated (use a method)", f)); }
                    }
                }
                let ft = self.field_kind(rk, f);
                let et = self.check_expr(e);
                match ft { Some(t) if kcompat(t, et) => {}, Some(t) => self.fail(format!("field `{}` expected {:?}, got {:?}", f, t, et)), None => self.fail(format!("no field `{}`", f)) }
            }
            Stmt::Print(e) => { self.check_expr(e); }
            Stmt::Return(e) => { let t = self.check_expr(e); if !kcompat(t, self.cur_ret) { self.fail(format!("return {:?} != {:?}", t, self.cur_ret)); } }
            Stmt::If { cond, then, els } => { let c = self.check_expr(cond); if c != Kind::Bool { self.fail("if cond must be Bool".into()); } self.check_stmts(then); self.check_stmts(els); }
            Stmt::While { cond, body } => { let c = self.check_expr(cond); if c != Kind::Bool { self.fail("while cond must be Bool".into()); } self.check_stmts(body); }
            Stmt::ForIn { var, list, body } => {
                let _ = self.check_expr(list);
                let prev = self.vars.insert(var.clone(), (Kind::Int, false));
                self.check_stmts(body);
                match prev { Some(p) => { self.vars.insert(var.clone(), p); }, None => { self.vars.remove(var); } }
            }
            Stmt::ForRange { var, lo, hi, body } => {
                let _ = self.check_expr(lo); let _ = self.check_expr(hi);
                let prev = self.vars.insert(var.clone(), (Kind::Int, false));
                self.check_stmts(body);
                match prev { Some(p) => { self.vars.insert(var.clone(), p); }, None => { self.vars.remove(var); } }
            }
            Stmt::Break | Stmt::Continue => {}
            Stmt::Scope(b) => { self.check_stmts(b); }
            Stmt::Release(_) => {}
            Stmt::Yield(e) => { let _ = self.check_expr(e); }
            Stmt::ExprStmt(e) => { let _ = self.check_expr(e); }
            Stmt::SyncCall(r, m, args) => { let _ = self.check_expr(&Expr::Method(r.clone(), m.clone(), args.clone())); }
        }
    }
}

pub fn check(src: &str) -> Result<(), ArcErr> {
    let (classes, structs, enums, funcs) = parse(src).map_err(ArcErr)?;
    let mut sigs = BTreeMap::new();
    for f in &funcs { let ret = if f.is_gen { Kind::List(0) } else { f.ret }; sigs.insert(f.name.clone(), (f.params.iter().map(|(_, k)| *k).collect(), ret)); }
    for f in &funcs {
        let mut ck = Ck { classes: &classes, structs: &structs, sigs: sigs.clone(), vars: BTreeMap::new(), cur_ret: f.ret, err: None };
        for (n, k) in &f.params { ck.vars.insert(n.clone(), (*k, false)); }
        ck.check_stmts(&f.body);
        if let Some(e) = ck.err.take() { return Err(ArcErr(format!("in fn `{}`: {}", f.name, e))); }
    }
    Ok(())
}

/// Check then run `main`. Returns printed lines; the ARC deinit log is appended as
/// `deinit#N` markers so tests can observe lifetime behaviour.
pub fn run(src: &str) -> Result<Vec<String>, String> {
    let prog = lower_ssa(src)?;
    let mut it = crate::ssa::Interp::run_program_full(&prog).map_err(|e| format!("{}", e))?;
    // Actor message phase (async-by-default): deferred actor-method messages are delivered to the
    // per-actor mailbox (schedule queue) and run serialized here, in FIFO order, after main.
    it.drain_microtasks(&prog).map_err(|e| format!("{}", e))?;
    // main's locals are released at scope exit — report the observable live count after.
    let mut out = it.output.clone();
    out.push(format!("live={}", it.live_objects()));
    // ARC retain-cycle diagnostic: reference counting cannot reclaim a cycle, so any live objects
    // left after the program ends that sit on a reference cycle are a leak. Report it explicitly
    // rather than letting tests silently see a nonzero live count with no explanation.
    let cyc = it.cycle_leak_roots();
    if !cyc.is_empty() {
        out.push(format!("retain-cycle: {} object(s) leaked ({}); break the cycle with `weak`", cyc.len(), alloc::format!("{:?}", cyc)));
    }
    Ok(out)
}

// Language plugin (see src/plugin.rs).
crate::plugin_ssa_lang!(crate::lang0003::lower_ssa, crate::lang0003::check, crate::lang0003::run, QuartzLang, "lang0003", "qtz", crate::managed::GcPolicy::RefcountCycle);

// ---------------- Unified lowering: Quartz -> canonical SSA IR ----------------
//
// Classes -> SSA identity objects (NewObj/ObjGet/ObjSet) that display as obj#N; structs ->
// SSA records held in a **cell** (so `var b = a` copies and field-set mutates the copy);
// object locals are released at function exit (ObjRelease) to reproduce ARC `live=`.
// The evaluator appends `live=N`; the CLI/SSA runner derives it from live identity objects.

use crate::ssa::{BinOp, FnBuilder as Sb, Program as SP, ProgramBuilder as SPB, Reg, Ty as STy};

/// Static kind of a variable/expression, enough to pick object- vs value-field ops.
#[derive(Clone, Copy, PartialEq)]
enum K { Int, Str, Class(usize), Struct(usize), List(usize), Map(usize) }

fn kind_of(e: &Expr, classes: &[ClassDef], structs: &[StructDef]) -> K {
    match e {
        Expr::New(cn) => classes.iter().position(|c| c.name == *cn).map(K::Class).unwrap_or(K::Class(0)),
        Expr::StructNew(sn) => structs.iter().position(|s| s.name == *sn).map(K::Struct).unwrap_or(K::Struct(0)),
        Expr::Int(_) => K::Int,
        _ => K::Int,
    }
}

struct QCtx<'a> {
    fns: &'a alloc::collections::BTreeMap<String, u16>,
    classes: &'a [ClassDef],
    structs: &'a [StructDef],
    rets: &'a alloc::collections::BTreeMap<String, Kind>,
    /// Per-function parameter kinds (for TypeVar return inference at call sites).
    param_kinds: &'a alloc::collections::BTreeMap<String, alloc::vec::Vec<Kind>>,
}

fn q_expr(b: &mut Sb, e: &Expr, cx: &QCtx, vars: &alloc::collections::BTreeMap<String, (Reg, K)>) -> Result<(Reg, K), String> {
    Ok(match e {
        Expr::Interp(segs) => {
            let mut acc = b.const_str("");
            for sg in segs {
                match sg {
                    StrSeg::Lit(t) => { let r = b.const_str(t); acc = crate::ssa::FnBuilder::bin(b, crate::ssa::BinOp::Add, acc, r); }
                    StrSeg::Expr(e) => { let (r, _k) = q_expr(b, e, cx, vars)?; let s = b.builtin(crate::ir::B::Str, &[r], crate::ssa::Ty::Str); acc = crate::ssa::FnBuilder::bin(b, crate::ssa::BinOp::Add, acc, s); }
                }
            }
            (acc, K::Str)
        }
        Expr::ToStr(e) => { let (r, _) = q_expr(b, e, cx, vars)?; (b.builtin(crate::ir::B::Str, &[r], crate::ssa::Ty::Str), K::Str) }
        Expr::ToInt(e) => { let (r, _) = q_expr(b, e, cx, vars)?; (b.builtin(crate::ir::B::StrToInt, &[r], crate::ssa::Ty::I64), K::Int) }
        Expr::EnumLit(ename, vname, ord, args) => {
            let mut regs: alloc::vec::Vec<(String, Reg)> = alloc::vec::Vec::new();
            regs.push(("__tag".to_string(), b.const_i64(*ord)));
            regs.push(("__variant".to_string(), b.const_str(vname)));
            for (i, a) in args.iter().enumerate() { let (r, _) = q_expr(b, a, cx, vars)?; regs.push((alloc::format!("p{}", i), r)); }
            let refs: alloc::vec::Vec<(&str, Reg)> = regs.iter().map(|(k, r)| (k.as_str(), *r)).collect();
            let rec = b.new_rec(&refs);
            let ix = cx.structs.iter().position(|s| s.name == *ename).unwrap_or(0);
            (b.ref_new(rec), K::Struct(ix))
        }
        Expr::Nil => (b.const_null(), K::Int),
        Expr::Int(i) => (b.const_i64(*i), K::Int),
        Expr::Bool(v) => (b.const_bool(*v), K::Int),
        Expr::Str(s) => (b.const_str(s), K::Str),
        Expr::ListLit(items) => {
            let mut regs = alloc::vec::Vec::new();
            let mut tag = 0usize;
            for (idx, it) in items.iter().enumerate() {
                let (r, k) = q_expr(b, it, cx, vars)?;
                if idx == 0 { tag = match k { K::Str => 2, K::Class(i) => 10 + i, K::Struct(i) => 100 + i, K::List(t) => 1000 + t, _ => 0 }; }
                regs.push(r);
            }
            (b.coll_op(crate::ssa::CollOp::NewList, &regs), K::List(tag))
        }
        Expr::MapLit(items) => {
            let mut regs = alloc::vec::Vec::new();
            let mut vt = 0usize;
            for (i, (k, v)) in items.iter().enumerate() {
                let kr = q_expr(b, k, cx, vars)?.0;
                let (vr, vk) = q_expr(b, v, cx, vars)?;
                if i == 0 { vt = match vk { K::Str => 2, K::Class(x) => 10 + x, K::Struct(x) => 100 + x, K::List(t) => 1000 + t, _ => 0 }; }
                regs.push(kr); regs.push(vr);
            }
            (b.coll_op(crate::ssa::CollOp::NewDict, &regs), K::Map(vt))
        }
        Expr::Lambda(_, _) => return Err("sylth: a lambda is only valid as a map/filter/fold argument".into()),
        Expr::Closure(fi) => (b.make_closure(*fi, &[]), K::Int),
        Expr::Await(inner) => {
            if let Expr::Call(name, args) = &**inner {
                if let Some(fi) = cx.fns.get(name).copied() {
                    let mut regs = alloc::vec::Vec::new();
                    for a in args { regs.push(q_expr(b, a, cx, vars)?.0); }
                    let h = b.spawn_task(fi, &regs);
                    return Ok((b.await_task(h), K::Int));
                }
            }
            q_expr(b, inner, cx, vars)?
        }
        Expr::Index(c, i) => {
            let (cv, ck) = q_expr(b, c, cx, vars)?;
            let iv = q_expr(b, i, cx, vars)?.0;
            let ek = match ck { K::List(t) => match tag_elem(t) { Kind::Str => K::Str, Kind::Class(ci) => K::Class(ci), Kind::Struct(si) => K::Struct(si), _ => K::Int }, K::Map(vt) => match tag_elem(vt) { Kind::Str => K::Str, Kind::Class(ci) => K::Class(ci), Kind::Struct(si) => K::Struct(si), Kind::List(t) => K::List(t), _ => K::Int }, _ => K::Int };
            (b.coll_op(crate::ssa::CollOp::DictGet, &[cv, iv]), ek)
        }
        Expr::Var(n) => {
            match vars.get(n) {
                Some((r, k)) => (b.load(n).unwrap_or(*r), *k),
                None => (b.load(n).map_err(|e| format!("{}", e))?, K::Int), // lambda-bound param lives only in the builder env
            }
        }
        Expr::New(cn) => {
            let c = cx.classes.iter().find(|c| c.name == *cn).ok_or_else(|| format!("no class {}", cn))?;
            let fs: alloc::vec::Vec<&str> = c.fields.iter().map(|(f, _)| f.as_str()).collect();
            let ix = cx.classes.iter().position(|x| x.name == *cn).unwrap_or(0);
            (b.new_obj(&fs), K::Class(ix))
        }
        Expr::StructNew(sn) => {
            let s = cx.structs.iter().find(|s| s.name == *sn).ok_or_else(|| format!("no struct {}", sn))?;
            let mut regs: alloc::vec::Vec<(String, Reg)> = alloc::vec::Vec::new();
            for (f, _) in &s.fields { let z = b.const_i64(0); regs.push((f.clone(), z)); }
            let refs: alloc::vec::Vec<(&str, Reg)> = regs.iter().map(|(k, r)| (k.as_str(), *r)).collect();
            let rec = b.new_rec(&refs);
            // hold struct value in a mutable cell so field-set mutates the copy
            let ix = cx.structs.iter().position(|s| s.name == *sn).unwrap_or(0);
            (b.ref_new(rec), K::Struct(ix))
        }
        Expr::Field(r, f) => {
            let (rv, k) = q_expr(b, r, cx, vars)?;
            if matches!(f.as_str(), "count" | "length") {
                return Ok((b.coll_op(crate::ssa::CollOp::Len, &[rv]), K::Int));
            }
            if f == "keys" || f == "values" {
                let op = if f == "keys" { crate::ir::B::Keys } else { crate::ir::B::Values };
                return Ok((b.builtin(op, &[rv], STy::Unit), K::List(0)));
            }
            if f == "first" || f == "last" {
                if let K::List(_) = k {
                    let zero = b.const_i64(0);
                    let idx = if f == "first" { zero } else {
                        let len = b.coll_op(crate::ssa::CollOp::Len, &[rv]);
                        let one = b.const_i64(1);
                        b.bin(crate::ssa::BinOp::Sub, len, one)
                    };
                    let elem = b.coll_op(crate::ssa::CollOp::DictGet, &[rv, idx]);
                    let ek = match k { K::List(t) => match tag_elem(t) { Kind::Str => K::Str, Kind::Class(ci) => K::Class(ci), Kind::Struct(si) => K::Struct(si), _ => K::Int }, _ => K::Int };
                    return Ok((elem, ek));
                }
            }
            // The field's declared kind drives how the value is represented and chained: a
            // struct-valued field holds the inner struct's cell (so `o.i.v` does ref_get then
            // field_get), while scalar fields are plain values.
            let fk = field_kind(cx, &k, f);
            match k {
                K::Class(_) => (b.obj_get(rv, f), K::Int),
                K::Struct(_) => {
                    let rec = b.ref_get(rv);
                    let v = b.field_get(rec, f);
                    match fk {
                        Some(Kind::Struct(ix2)) => (v, K::Struct(ix2)), // inner struct cell, chainable
                        Some(Kind::Class(ix2)) => (v, K::Class(ix2)),
                        _ => (v, K::Int),
                    }
                }
                K::Int | K::Str | K::List(_) | K::Map(_) => (b.obj_get(rv, f), K::Int),
            }
        }
        Expr::Method(r, m, args) => { let (rv, rk) = q_expr(b, r, cx, vars)?; q_method(b, rv, rk, m, args, cx, vars)? },
        Expr::Bin(op, x, y) => {
            let (a, _) = q_expr(b, x, cx, vars)?;
            let (c, _) = q_expr(b, y, cx, vars)?;
            let o = match op.as_str() {
                "+" => BinOp::Add, "-" => BinOp::Sub, "*" => BinOp::Mul, "/" => BinOp::Div,
                "%" => BinOp::Mod, "==" => BinOp::Eq, "!=" => BinOp::Ne, "<" => BinOp::Lt,
                ">" => BinOp::Gt, "<=" => BinOp::Le, ">=" => BinOp::Ge, "&&" => BinOp::And, "||" => BinOp::Or,
                "&" => BinOp::BitAnd, "|" => BinOp::BitOr, "^" => BinOp::BitXor, "<<" => BinOp::Shl, ">>" => BinOp::Shr,
                o => return Err(format!("sylth ssa: bad op {}", o)),
            };
            (b.bin(o, a, c), K::Int)
        }
        Expr::Call(name, args) => {
            let mut regs = alloc::vec::Vec::new();
            let mut arg_kinds = alloc::vec::Vec::new();
            for a in args { let (rg, kk) = q_expr(b, a, cx, vars)?; regs.push(rg); arg_kinds.push(kk); }
            if name == "send" {
                let v = regs.get(1).copied().unwrap_or_else(|| b.const_i64(0));
                let to = regs.first().copied().unwrap_or_else(|| b.const_i64(0));
                b.send_msg_to(to, v);
                return Ok((v, K::Int));
            }
            if name == "recv" { return Ok((b.recv_msg(), K::Int)); }
            if let Some(&(fv, _)) = vars.get(name) {
                if regs.len() == 1 { return Ok((b.call_ind(fv, regs[0]), K::Int)); }
                if regs.len() >= 2 { return Ok((b.call_ind2(fv, regs[0], regs[1]), K::Int)); }
                return Ok((fv, K::Int));
            }
            if let Some(fi) = cx.fns.get(name).copied() {
                if b.gens.contains(&fi) {
                    let gen = b.gen_new(fi, &regs);
                    let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                    b.while_loop(
                        |br| { let t = br.const_bool(true); Ok(t) },
                        |br| {
                            let (val, found) = br.gen_step(gen);
                            let zero = br.const_i64(0);
                            let none = br.bin(crate::ssa::BinOp::Eq, found, zero);
                            br.if_else(none, |c| { c.break_loop(); Ok(()) }, |c| { c.builtin(crate::ir::B::Append, &[acc, val], STy::Unit); Ok(()) })?;
                            Ok(())
                        }).map_err(|e| format!("{}", e))?;
                    return Ok((acc, K::Int));
                }
            }
            // The effective return kind: declared kind, but if it is an erased generic parameter
            // (TypeVar) infer it from the argument bound to a TypeVar parameter at this call site
            // (e.g. `id<T>(x: T) -> T` called with a Str yields Str). This keeps the concrete kind
            // for the native backend's static print/typing.
            let mut eff_kind = cx.rets.get(name).copied().unwrap_or(Kind::Int);
            if matches!(eff_kind, Kind::TypeVar) {
                if let Some(sig) = cx.param_kinds.get(name) {
                    for (i, pk) in sig.iter().enumerate() {
                        if matches!(pk, Kind::TypeVar) {
                            if let Some(ak) = arg_kinds.get(i).copied() {
                                eff_kind = match ak { K::Str => Kind::Str, K::Class(ix) => Kind::Class(ix), K::Struct(ix) => Kind::Struct(ix), _ => Kind::Int };
                            }
                            break;
                        }
                    }
                }
            }
            let ret_sty = sty_of(&eff_kind);
            let r = match cx.fns.get(name) {
                Some(fi) => b.call(*fi, &regs, ret_sty),
                None => b.call_extern(name, &regs, ret_sty),
            };
            let rk = match eff_kind {
                Kind::Struct(ix) => K::Struct(ix),
                Kind::Class(ix) => K::Class(ix),
                Kind::Str => K::Str,
                _ => K::Int,
            };
            (r, rk)
        }
    })
}

fn field_kind<'a>(cx: &'a QCtx, base_kind: &K, f: &str) -> Option<Kind> {
    match base_kind {
        K::Class(ix) => {
            if let Some(c) = cx.classes.get(*ix) {
                if let Some((_, k)) = c.fields.iter().find(|(n, _)| n == f) { return Some(*k); }
            }
        }
        K::Struct(ix) => {
            if let Some(c) = cx.structs.get(*ix) {
                if let Some((_, k)) = c.fields.iter().find(|(n, _)| n == f) { return Some(*k); }
            }
        }
        _ => {}
    }
    None
}

/// Emit an object field store, with ARC when the field is reference-typed: retain the new value
/// (unless it is a fresh temporary whose +1 transfers to the field) and release the object the field
/// previously held. Scalar fields are a plain store. This keeps the SSA backend-neutral: the native
/// AOT backend cannot tell an object from a scalar at a store site, so the frontend decides.
fn emit_field_store_obj(b: &mut Sb, obj: Reg, f: &str, val: Reg, fk: &Option<Kind>, release_temp: bool) {
    let is_obj_field = matches!(fk, Some(Kind::Class(_)));
    if is_obj_field {
        // The field will own exactly one strong ref to `val`.
        // - fresh temp (`P()`): its +1 TRANSFERS to the field -> don't retain, don't release it here.
        // - existing binding: the field adds its own ref -> retain (the binding keeps its ref).
        if !release_temp { b.obj_retain(val); }
        let old = b.obj_get(obj, f);
        b.obj_set(obj, f, val);
        b.obj_release(old); // drop the ref the field previously held
    } else {
        b.obj_set(obj, f, val);
        // scalar field: a fresh temporary object stored into a SCALAR field (only possible for a
        // mis-typed value) is dropped; normally scalars aren't objects, so nothing to do.
        let _ = release_temp;
    }
}

fn q_stmts(b: &mut Sb, stmts: &[Stmt], cx: &QCtx, vars: &mut alloc::collections::BTreeMap<String, (Reg, K)>) -> Result<(), crate::ssa::SsaError> {
    macro_rules! qf { ($e:expr) => { q_expr(b, $e, cx, vars).map_err(crate::ssa::SsaError::Msg)? }; }
    for s in stmts {
        match s {
            Stmt::Guard { .. } => {}
            Stmt::Var { name, init, weak, .. } => q_stmt_var(b, name, init, *weak, cx, vars)?,
            Stmt::Assign(n, e) => {
                let (r, k) = qf!(e);
                // if assigning into an existing cell-backed struct, update the cell
                if let Some((old, K::Struct(_))) = vars.get(n).cloned() {
                    b.ref_set(old, r);
                } else {
                    // ARC reassignment of a class-typed var: release the OLD value it held, then take
                    // ownership of the new one (retain unless it's a fresh allocation). This makes a
                    // weak reference to the old value correctly observe it as nil afterwards.
                    if matches!(k, K::Class(_)) {
                        if let Some((old, K::Class(_))) = vars.get(n).cloned() {
                            b.obj_release(old);
                        }
                        if !matches!(e, Expr::New(_)) && !matches!(e, Expr::Call(_, _)) {
                            b.obj_retain(r);
                        }
                    }
                    b.define(n, r);
                    vars.insert(n.clone(), (r, k));
                }
            }
            Stmt::FieldSet(rbase, f, e) => {
                // Resolve the base to a mutable cell handle. For a plain var it's the var's cell;
                // for a nested field `a.i` we need the sub-record stored in field `i` of `a`, held in
                // its own cell so `a.i.v = x` can mutate it independently (value semantics).
                let ev0 = qf!(e);
                // A fresh allocation stored directly into a field must transfer its +1 to the field
                // (the object is a temporary with no binding); obj_set retains, so drop the temp ref.
                let release_temp = matches!(e, Expr::New(_));
                match &**rbase {
                    Expr::Field(outer, subfield) => {
                        // `outer.subfield.f = e`. inner-base = outer; if outer is a struct the
                        // sub-record lives in a cell (value semantics); if outer is a class/object,
                        // `outer.subfield` is a reference, so read it and set `.f` ON THAT OBJECT.
                        let (ov, ok) = qf!(outer);
                        match ok {
                            K::Struct(oix) => {
                                let orec = b.ref_get(ov);
                                let subcell = b.field_get(orec, subfield);
                                let evr = ev0.0;
                                let sub_now = b.ref_get(subcell);
                                let nr = b.field_set(sub_now, f, evr);
                                b.ref_set(subcell, nr);
                                let _ = oix;
                            }
                            _ => {
                                // Object field: get the object held in `outer.subfield`, then set
                                // its field `f`. (Previously this wrongly did `outer.subfield = e`.)
                                let sub_obj = b.obj_get(ov, subfield);
                                // Determine the target field's type (of the sub-object's class) so we
                                // can emit object-field ARC for reference-typed fields.
                                let sub_kind = cx.classes.iter().position(|c| c.fields.iter().any(|(n, _)| n == subfield)).map(K::Class).unwrap_or(K::Int);
                                let fk = field_kind(cx, &sub_kind, f);
                                emit_field_store_obj(b, sub_obj, f, ev0.0, &fk, release_temp);
                            }
                        }
                    }
                    _ => {
                        let (rv, k) = qf!(rbase);
                        let ev = ev0.0;
                        match k {
                            K::Struct(_) => { let rec = b.ref_get(rv); let nr = b.field_set(rec, f, ev); b.ref_set(rv, nr); }
                            _ => {
                                let fk = field_kind(cx, &k, f);
                                emit_field_store_obj(b, rv, f, ev, &fk, release_temp);
                            }
                        }
                    }
                }
            }
            Stmt::Print(e) => { let (r, _) = qf!(e); b.print(r); }
            Stmt::Return(e) => { let (r, _) = qf!(e); b.ret(r); }
            Stmt::If { cond, then, els } => {
                let (c, _) = qf!(cond);
                let then2 = then.clone(); let els2 = els.clone();
                let snap = vars.clone();
                b.if_else(c,
                    |bb| { let mut v = snap.clone(); q_stmts(bb, &then2, cx, &mut v) },
                    |bb| { let mut v = snap.clone(); q_stmts(bb, &els2, cx, &mut v) },
                )?;
            }
            Stmt::While { cond, body } => {
                let cond2 = cond.clone(); let body2 = body.clone();
                let snap = vars.clone();
                b.while_loop(
                    |bb| { let v = snap.clone(); Ok(q_expr(bb, &cond2, cx, &v).map_err(crate::ssa::SsaError::Msg)?.0) },
                    |bb| { let mut v = snap.clone(); q_stmts(bb, &body2, cx, &mut v) },
                )?;
            }
            Stmt::Break => { b.break_loop()?; }
            Stmt::Continue => { b.continue_loop()?; }
            Stmt::Scope(body) => { q_stmts(b, body, cx, vars)?; }
            Stmt::Release(_) => {}
            Stmt::Yield(e) => { let (r, _) = qf!(e); b.yield_val(r); }
            Stmt::SyncCall(recv, m, args) => {
                // Opt-in synchronous actor call: inline `Class_method(self, args..)`.
                let (rv, _) = qf!(recv);
                let mut regs = alloc::vec::Vec::new();
                regs.push(rv);
                for a in args { regs.push(qf!(a).0); }
                if let Some(cls) = cx.classes.iter().find(|c| c.methods.iter().any(|mm| mm.name == *m)) {
                    let fname = alloc::format!("{}_{}", cls.name, m);
                    if let Some(fi) = cx.fns.get(&fname).copied() { let _ = b.call(fi, &regs, STy::I64); }
                }
            }
            Stmt::ExprStmt(e) => {
                // ASYNC BY DEFAULT for fire-and-forget actor messages: a bare `obj.m(args);` statement
                // on an actor (receiver != self) is delivered to the actor's mailbox (scheduled
                // microtask) and runs serialized in the message phase. `sync obj.m();` opts into an
                // inline call; value-position calls (`print(obj.get())`) also stay synchronous.
                let mut deferred = false;
                if let Expr::Method(recv, m, args) = e {
                    let is_self = matches!(&**recv, Expr::Var(n) if n == "self");
                    // Determine the receiver's class precisely when known, so a non-actor class that
                    // happens to share a method name is NOT deferred.
                    let recv_cix = match &**recv {
                        Expr::New(cn) => cx.classes.iter().position(|c| c.name == *cn),
                        Expr::Var(n) => vars.get(n).and_then(|(_, k)| if let K::Class(ix) = k { Some(*ix) } else { None }),
                        _ => None,
                    };
                    let actor_cls = match recv_cix {
                        Some(ix) => cx.classes.get(ix).filter(|c| c.is_actor && c.methods.iter().any(|mm| mm.name == *m)),
                        None => cx.classes.iter().find(|c| c.is_actor && c.methods.iter().any(|mm| mm.name == *m)),
                    };
                    if !is_self && actor_cls.is_some() {
                        let cls = actor_cls.unwrap();
                        let fname = alloc::format!("{}_{}", cls.name, m);
                        if let Some(fi) = cx.fns.get(&fname).copied() {
                            let (rv, _) = qf!(recv);
                            let mut regs = alloc::vec::Vec::new();
                            regs.push(rv);
                            for a in args { regs.push(qf!(a).0); }
                            let clo = b.make_closure(fi, &regs);
                            b.schedule(clo);
                            deferred = true;
                        }
                    }
                }
                // In-place collection mutators on a variable: `xs.sort()` / `xs.reverse()`.
                // Sylth lists are SSA values, so mutate by rebinding the variable to the new list.
                if let Expr::Method(recv, m, args) = e {
                    if args.is_empty() && matches!(m.as_str(), "sort" | "reverse") {
                        if let Expr::Var(n) = &**recv {
                            if let Some((old_r, K::List(_))) = vars.get(n).cloned() {
                                let new_r = if m == "sort" { b.builtin(crate::ir::B::Sorted, &[old_r], STy::Unit) }
                                            else { b.builtin(crate::ir::B::Reversed, &[old_r], STy::Unit) };
                                b.define(n, new_r);
                                vars.insert(n.clone(), (new_r, K::List(0)));
                                deferred = true;
                            }
                        }
                    }
                }
                if !deferred { let _ = qf!(e); }
            }
            Stmt::ForIn { var, list, body } => {
                let (list_r, _) = qf!(list);
                let len = b.coll_op(crate::ssa::CollOp::Len, &[list_r]);
                let zero = b.const_i64(0);
                let icell = b.ref_new(zero);
                let body2 = body.clone(); let var2 = var.clone();
                b.while_loop(
                    |bb| { let i = bb.ref_get(icell); Ok(bb.bin(crate::ssa::BinOp::Lt, i, len)) },
                    |bb| {
                        let i = bb.ref_get(icell);
                        let elem = bb.coll_op(crate::ssa::CollOp::ListGet, &[list_r, i]);
                        bb.define(&var2, elem);
                        let one = bb.const_i64(1); let ni = bb.bin(crate::ssa::BinOp::Add, i, one); bb.ref_set(icell, ni);
                        q_stmts(bb, &body2, cx, vars)
                    })?;
            }
            Stmt::ForRange { var, lo, hi, body } => {
                let (lo_r, _) = qf!(lo); let (hi_r, _) = qf!(hi);
                let icell = b.ref_new(lo_r);
                let body2 = body.clone(); let var2 = var.clone();
                b.while_loop(
                    |bb| { let i = bb.ref_get(icell); Ok(bb.bin(crate::ssa::BinOp::Lt, i, hi_r)) },
                    |bb| {
                        let i = bb.ref_get(icell);
                        bb.define(&var2, i);
                        let one = bb.const_i64(1); let ni = bb.bin(crate::ssa::BinOp::Add, i, one); bb.ref_set(icell, ni);
                        q_stmts(bb, &body2, cx, vars)
                    })?;
            }
        }
    }
    Ok(())
}

/// Lower a Quartz program to the canonical SSA IR.

/// Build a language-independent ABI surface from a Quartz module. Functions named `export_*` are
/// exported (prefix stripped). Quartz `Kind` maps to the shared `types::Type`; `Struct(i)` becomes a
/// named struct in the TypeEnv (so its canonical size/passing is computed the same as every language).
/// ARC `class` objects would cross as opaque handles in practice, so they are not exported here.
pub fn abi_surface(src: &str) -> Result<crate::library::AbiSurface, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let (_classes, structs, _enums, funcs) = parse(src)?;
    // struct name list for Kind::Struct(i) -> name
    let struct_names: alloc::vec::Vec<String> = structs.iter().map(|s| s.name.clone()).collect();
    let mut env = crate::types::TypeEnv::new();
    for sd in &structs {
        let fields: alloc::vec::Vec<(String, crate::types::Type)> =
            sd.fields.iter().map(|(n, k)| (n.clone(), q_kind_to_shared(k, &struct_names))).collect();
        if !fields.is_empty() { let _ = env.define(&sd.name, crate::types::TypeDef::Struct { params: Vec::new(), fields }); }
    }
    let mut exports = alloc::vec::Vec::new();
    for f in &funcs {
        let Some(abi_name) = f.name.strip_prefix("export_") else { continue };
        let params: alloc::vec::Vec<(String, crate::types::Type)> =
            f.params.iter().map(|(n, k)| (n.clone(), q_kind_to_shared(k, &struct_names))).collect();
        let param_refs = alloc::vec![false; params.len()];
        let ret = q_kind_to_shared(&f.ret, &struct_names);
        exports.push(crate::library::AbiExport { name: abi_name.to_string(), params, ret, param_refs, ret_ref: false });
    }
    Ok(crate::library::AbiSurface { exports, types: env })
}

fn sty_of(k: &Kind) -> STy {
    match k { Kind::Str => STy::Str, Kind::Bool => STy::Bool, _ => STy::I64 }
}

fn q_kind_to_shared(k: &Kind, struct_names: &[String]) -> crate::types::Type {
    use crate::types::Type as T;
    match k {
        Kind::Int => T::I64,
        Kind::Bool => T::Bool,
        Kind::Str => T::Str,
        Kind::List(_) => T::I64, // lists cross as an opaque handle/index at the ABI boundary
        Kind::Map(_, _) => T::Handle, // maps cross as an opaque handle
        Kind::Struct(i) => T::Named(struct_names.get(*i).cloned().unwrap_or_else(|| "Struct".into())),
        Kind::Class(_) => T::Handle, // ARC objects cross as opaque handles
        Kind::TypeVar => T::Handle, // erased generic param crosses as an opaque handle
    }
}


/// Lift `let f: Int = { x in .. };` closures to top-level functions; `f(..)` becomes an indirect
/// call. Returns name -> (func_idx, arity). Capture-free (matches Ruven's scope).
fn lift_closures(funcs: &mut alloc::vec::Vec<Func>) -> alloc::collections::BTreeMap<String, (u16, usize)> {
    let mut lifted: alloc::vec::Vec<Func> = alloc::vec::Vec::new();
    let mut clos: alloc::collections::BTreeMap<String, (u16, usize)> = alloc::collections::BTreeMap::new();
    let base = funcs.len();
    for f in funcs.iter_mut() {
        let body = core::mem::replace(&mut f.body, alloc::vec::Vec::new());
        let mut nb = alloc::vec::Vec::new();
        for st in body {
            match st {
                Stmt::Var { name, kind, init: Expr::Lambda(params, body_expr), weak } => {
                    let fidx = (base + lifted.len()) as u16;
                    let fparams: alloc::vec::Vec<(String, Kind)> = params.iter().map(|p| (p.clone(), Kind::Int)).collect();
                    lifted.push(Func { name: alloc::format!("__closure_{}_{}", f.name, name), params: fparams, ret: Kind::Int, body: alloc::vec![Stmt::Return(*body_expr)], is_gen: false, is_async: false });
                    clos.insert(name.clone(), (fidx, params.len()));
                    nb.push(Stmt::Var { name, kind, init: Expr::Closure(fidx), weak });
                }
                other => nb.push(other),
            }
        }
        f.body = nb;
    }
    funcs.extend(lifted);
    clos
}


/// Rewrite a method body so references to the class's OWN fields become `self.field`.
fn rewrite_self_fields_expr(e: &mut Expr, fields: &[String]) {
    match e {
        Expr::Var(n) if fields.iter().any(|f| f == n) => {
            let name = n.clone();
            *e = Expr::Field(Box::new(Expr::Var("self".to_string())), name);
        }
        Expr::Field(b, _) => rewrite_self_fields_expr(b, fields),
        Expr::Bin(_, a, b) => { rewrite_self_fields_expr(a, fields); rewrite_self_fields_expr(b, fields); }
        Expr::Method(r, _, args) => { rewrite_self_fields_expr(r, fields); for a in args { rewrite_self_fields_expr(a, fields); } }
        Expr::Index(a, b) => { rewrite_self_fields_expr(a, fields); rewrite_self_fields_expr(b, fields); }
        Expr::ListLit(xs) => { for x in xs { rewrite_self_fields_expr(x, fields); } }
        Expr::MapLit(kv) => { for (k, v) in kv { rewrite_self_fields_expr(k, fields); rewrite_self_fields_expr(v, fields); } }
        Expr::Call(_, args) => { for a in args { rewrite_self_fields_expr(a, fields); } }
        Expr::Await(x) => rewrite_self_fields_expr(x, fields),
        Expr::New(_) | Expr::StructNew(_) | Expr::Closure(_) | Expr::Int(_) | Expr::Bool(_) | Expr::Str(_) | Expr::Lambda(..) => {}
        _ => {}
    }
}
fn rewrite_self_fields_stmt(st: &mut Stmt, fields: &[String]) {
    match st {
        Stmt::Var { name, init, .. } => {
            // A `var` inside a method that shadows a field name stays a local; don't rewrite its name.
            rewrite_self_fields_expr(init, fields);
            let _ = name;
        }
        Stmt::Assign(n, e) => { rewrite_self_fields_expr(e, fields); if fields.iter().any(|f| f == n) { *st = Stmt::Assign(n.clone(), e.clone()); /* handled below */ } }
        Stmt::Print(e) | Stmt::Return(e) | Stmt::Yield(e) | Stmt::ExprStmt(e) => rewrite_self_fields_expr(e, fields),
        Stmt::SyncCall(r, _, args) => { rewrite_self_fields_expr(r, fields); for a in args { rewrite_self_fields_expr(a, fields); } }
        Stmt::FieldSet(b, _, e) => { rewrite_self_fields_expr(b, fields); rewrite_self_fields_expr(e, fields); }
        Stmt::If { cond, then, els } => { rewrite_self_fields_expr(cond, fields); for s in then { rewrite_self_fields_stmt(s, fields); } for s in els { rewrite_self_fields_stmt(s, fields); } }
        Stmt::While { cond, body } => { rewrite_self_fields_expr(cond, fields); for s in body { rewrite_self_fields_stmt(s, fields); } }
        Stmt::ForIn { list, body, .. } => { rewrite_self_fields_expr(list, fields); for s in body { rewrite_self_fields_stmt(s, fields); } }
        Stmt::ForRange { lo, hi, body, .. } => { rewrite_self_fields_expr(lo, fields); rewrite_self_fields_expr(hi, fields); for s in body { rewrite_self_fields_stmt(s, fields); } }
        Stmt::Break | Stmt::Continue => {}
        Stmt::Scope(bs) => { for s in bs { rewrite_self_fields_stmt(s, fields); } }
        _ => {}
    }
}

/// Lift each class/actor method to a top-level SSA function `Class_method(self, params..)`.

/// Names returned by `return <var>;` (at any nesting). Their scope-exit release is skipped (the
/// returned object's ownership transfers to the caller instead of being dropped on return).
fn collect_returned_names(stmts: &[Stmt], out: &mut alloc::collections::BTreeSet<String>) {
    for st in stmts {
        match st {
            Stmt::Return(Expr::Var(n)) => { out.insert(n.clone()); }
            Stmt::If { then, els, .. } => { collect_returned_names(then, out); collect_returned_names(els, out); }
            Stmt::While { body, .. } => collect_returned_names(body, out),
            Stmt::ForIn { body, .. } => collect_returned_names(body, out),
            Stmt::ForRange { body, .. } => collect_returned_names(body, out),
            Stmt::Scope(b) => collect_returned_names(b, out),
            _ => {}
        }
    }
}

fn collect_weak_names(stmts: &[Stmt], out: &mut alloc::collections::BTreeSet<String>) {
    for st in stmts {
        match st {
            Stmt::Var { name, weak: true, .. } => { out.insert(name.clone()); }
            Stmt::If { then, els, .. } => { collect_weak_names(then, out); collect_weak_names(els, out); }
            Stmt::While { body, .. } => collect_weak_names(body, out),
            Stmt::ForIn { body, .. } => collect_weak_names(body, out),
            Stmt::ForRange { body, .. } => collect_weak_names(body, out),
            Stmt::Break | Stmt::Continue => {}
            Stmt::Scope(b) => collect_weak_names(b, out),
            _ => {}
        }
    }
}

fn lift_methods(classes: &[ClassDef], funcs: &mut alloc::vec::Vec<Func>) {
    for (ci, c) in classes.iter().enumerate() {
        let fnames: alloc::vec::Vec<String> = c.fields.iter().map(|(f, _)| f.clone()).collect();
        for m in &c.methods {
            let mut body = m.body.clone();
            // assignments to a field: `field = e` -> `self.field = e`
            for st in body.iter_mut() { fix_field_assign(st, &fnames); }
            for st in body.iter_mut() { rewrite_self_fields_stmt(st, &fnames); }
            let mut params: alloc::vec::Vec<(String, Kind)> = alloc::vec![("self".to_string(), Kind::Class(ci))];
            params.extend(m.params.iter().cloned());
            funcs.push(Func { name: alloc::format!("{}_{}", c.name, m.name), params, ret: Kind::Int, body, is_gen: false, is_async: false });
        }
    }
}
/// Rewrite a statement `field = e` (field is an own field) into `self.field = e`.
fn fix_field_assign(st: &mut Stmt, fields: &[String]) {
    match st {
        Stmt::Assign(n, e) if fields.iter().any(|f| f == n) => {
            let nm = n.clone();
            *st = Stmt::FieldSet(Box::new(Expr::Var("self".to_string())), nm, e.clone());
        }
        Stmt::If { then, els, .. } => { for s in then { fix_field_assign(s, fields); } for s in els { fix_field_assign(s, fields); } }
        Stmt::While { body, .. } => for s in body { fix_field_assign(s, fields); },
        Stmt::ForIn { body, .. } => for s in body { fix_field_assign(s, fields); },
        Stmt::ForRange { body, .. } => for s in body { fix_field_assign(s, fields); },
        Stmt::Break | Stmt::Continue => {}
        Stmt::Scope(bs) => for s in bs { fix_field_assign(s, fields); },
        _ => {}
    }
}

pub fn lower_ssa(src: &str) -> Result<SP, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let (classes, structs, enums, mut funcs) = parse(src)?;
    lift_methods(&classes, &mut funcs);
    let _closure_vars = lift_closures(&mut funcs);
    let mut order: alloc::vec::Vec<&Func> = funcs.iter().collect();
    if let Some(pos) = order.iter().position(|f| f.name == "main") { order.swap(0, pos); }
    let mut idx: alloc::collections::BTreeMap<String, u16> = alloc::collections::BTreeMap::new();
    for (i, f) in order.iter().enumerate() { idx.insert(f.name.clone(), i as u16); }
    let gens: alloc::collections::BTreeSet<u16> = order.iter().enumerate().filter(|(_, f)| f.is_gen).map(|(i, _)| i as u16).collect();
    let rets: alloc::collections::BTreeMap<String, Kind> = order.iter().map(|f| (f.name.clone(), f.ret)).collect();
    let param_kinds: alloc::collections::BTreeMap<String, alloc::vec::Vec<Kind>> = order.iter().map(|f| (f.name.clone(), f.params.iter().map(|(_, k)| *k).collect())).collect();
    let cx = QCtx { fns: &idx, classes: &classes, structs: &structs, rets: &rets, param_kinds: &param_kinds };
    let mut pb = SPB::new();
    for f in &order {
        let params: alloc::vec::Vec<(&str, STy)> = f.params.iter().map(|(n, k)| (n.as_str(), sty_of(k))).collect();
        let mut b = Sb::new(&f.name, &params);
        b.gens = gens.clone();
        let mut vars: alloc::collections::BTreeMap<String, (Reg, K)> = alloc::collections::BTreeMap::new();
        for (i, (n, k)) in f.params.iter().enumerate() {
            let kind = match k { Kind::Class(ix) => K::Class(*ix), Kind::Struct(_) => K::Struct(0), Kind::Str => K::Str, _ => K::Int };
            if let Kind::Struct(ix0) = k {
                // VALUE semantics: copy the incoming struct record into a fresh cell in THIS frame,
                // so mutations in the callee never affect the caller's value.
                let ix = *ix0;
                let rec = b.ref_get(i as Reg);
                let fields = &cx.structs[ix].fields;
                let mut pairs: alloc::vec::Vec<(String, Reg)> = alloc::vec::Vec::new();
                for (fname, _) in fields { let v = b.field_get(rec, fname); pairs.push((fname.clone(), v)); }
                let refs: alloc::vec::Vec<(&str, Reg)> = pairs.iter().map(|(kk, r)| (kk.as_str(), *r)).collect();
                let nrec = b.new_rec(&refs);
                let fresh = b.ref_new(nrec);
                b.define(n, fresh);
                vars.insert(n.clone(), (fresh, K::Struct(ix)));
            } else {
                // ARC: a class-typed parameter aliases the caller's object, so it retains on entry.
                // The scope-exit release below balances it — without this, the callee's release
                // would over-release the caller's object (use-after-free after the call returns).
                if matches!(kind, K::Class(_)) { b.obj_retain(i as Reg); }
                vars.insert(n.clone(), (i as Reg, kind));
            }
        }
        q_stmts(&mut b, &f.body, &cx, &mut vars).map_err(|e| format!("{}", e))?;
        // ARC: release object locals at function exit (reproduces live=0 at main exit).
        // A WEAK reference does not retain, so it must NOT be released (doing so would over-release
        // the owner's object) — skip weak vars here.
        let mut weak_names: alloc::collections::BTreeSet<String> = alloc::collections::BTreeSet::new();
        collect_weak_names(&f.body, &mut weak_names);
        let mut returned: alloc::collections::BTreeSet<String> = alloc::collections::BTreeSet::new();
        collect_returned_names(&f.body, &mut returned);
        for (n, (r, k)) in vars.iter() {
            if !matches!(*k, K::Class(_)) || weak_names.contains(n) { continue; }
            if returned.contains(n) {
                // The returned object's ownership transfers to the caller: retain one extra ref so it
                // survives the callee's scope-exit release (which is emitted below for its +1).
                b.obj_retain(*r);
            }
            b.obj_release(*r);
        }
        pb.add(b.finish());
    }
    pb.build()
}

/// Sylth method lowering (split from `q_expr`): a block expression whose tail yields
/// `(Reg, K)`; early `return Ok/Err` exit this function. `rv`/`rk` are the lowered receiver.
fn q_method(b: &mut Sb, rv: Reg, rk: K, m: &str, args: &[Expr], cx: &QCtx, vars: &alloc::collections::BTreeMap<String, (Reg, K)>) -> Result<(Reg, K), String> {
    let v = {
            
            // Actor/class method call -> call to the lifted `Class_method(self, args..)`.
            if let K::Class(rcix) = rk {
                // Resolve against the receiver's static class first; fall back to a name match only
                // when the index is unavailable (e.g. Class(0) from a helper return).
                let cls_opt = cx.classes.get(rcix).filter(|c| c.methods.iter().any(|mm| mm.name == *m))
                    .or_else(|| cx.classes.iter().find(|c| c.methods.iter().any(|mm| mm.name == *m)));
                if let Some(cls) = cls_opt {
                    let fname = alloc::format!("{}_{}", cls.name, m);
                    if let Some(fi) = cx.fns.get(&fname).copied() {
                        let mut regs = alloc::vec::Vec::new();
                        regs.push(rv);
                        for a in args { regs.push(q_expr(b, a, cx, vars)?.0); }
                        return Ok((b.call(fi, &regs, STy::I64), K::Int));
                    }
                }
            }
            // map/filter/fold take an inline lambda `{ x in ... }` — lowered as a loop.
            // `sorted(by:)` / `sort(by:)` with a comparator closure: a custom bubble sort.
            if let Some(v) = q_sorted(b, rv, rk, m, args, cx, vars)? { return Ok(v); }
            let lam_ix = if matches!(m, "map" | "filter" | "fold" | "reduce" | "forEach" | "any" | "all" | "allSatisfy") {
                args.iter().position(|a| matches!(a, Expr::Lambda(..)))
            } else { None };
            if let Some(li) = lam_ix {
                let (params, body) = match &args[li] { Expr::Lambda(p, b2) => (p.clone(), (**b2).clone()), _ => unreachable!() };
                let len = b.coll_op(crate::ssa::CollOp::Len, &[rv]);
                let zero = b.const_i64(0);
                let icell = b.ref_new(zero);
                let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                let r2 = rv; let r3 = rv;
                if m == "fold" || m == "reduce" {
                    // SHARED functional engine (inline-lambda form).
                    let init_ix = if li == 0 { 1 } else { 0 };
                    let (init, _) = q_expr(b, args.get(init_ix).ok_or("fold needs an initial value")?, cx, vars)?;
                    let an = params.first().cloned().unwrap_or_else(|| "__a".to_string());
                    let xn = params.get(1).cloned().unwrap_or_else(|| "__x".to_string());
                    let body2 = body.clone();
                    let inner0 = vars.clone();
                    let res = b.emit_fold_with(r2, init, |bb, cur, elem| {
                        let mut inner = inner0.clone();
                        bb.define(&an, cur); bb.define(&xn, elem);
                        inner.insert(an.clone(), (cur, K::Int)); inner.insert(xn.clone(), (elem, K::Int));
                        let (r3v, _) = q_expr(bb, &body2, cx, &inner).map_err(crate::ssa::SsaError::Msg)?;
                        Ok(r3v)
                    }).map_err(|e| format!("{}", e))?;
                    return Ok((res, K::Int));
                }
                // any/all/allSatisfy: accumulate a boolean (any: OR from false; all/allSatisfy: AND
                // from true). A separate bool cell is used so the result reflects ALL elements.
                if matches!(m, "any" | "all" | "allSatisfy") {
                    let pn = params.first().cloned().unwrap_or_else(|| "__x".to_string());
                    let body2 = body.clone();
                    let mut inner = vars.clone();
                    let is_any = m == "any";
                    let initb = b.const_bool(!is_any);
                    let accb = b.ref_new(initb);
                    b.while_loop(
                        |bb| { let i = bb.ref_get(icell); Ok(bb.bin(crate::ssa::BinOp::Lt, i, len)) },
                        |bb| {
                            let i = bb.ref_get(icell);
                            let elem = bb.coll_op(crate::ssa::CollOp::ListGet, &[r3, i]);
                            bb.define(&pn, elem);
                            inner.insert(pn.clone(), (elem, K::Int));
                            let (res, _) = q_expr(bb, &body2, cx, &inner).map_err(crate::ssa::SsaError::Msg)?;
                            let cur = bb.ref_get(accb);
                            let nv = if is_any { bb.bin(crate::ssa::BinOp::Or, cur, res) } else { bb.bin(crate::ssa::BinOp::And, cur, res) };
                            bb.ref_set(accb, nv);
                            let one = bb.const_i64(1); let ni = bb.bin(crate::ssa::BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
                        },
                    ).map_err(|e| format!("{}", e))?;
                    return Ok((b.ref_get(accb), K::Int));
                }
                let pn = params.first().cloned().unwrap_or_else(|| "__x".to_string());
                let body2 = body.clone();
                let inner0 = vars.clone();
                let mk = |bb: &mut crate::ssa::FnBuilder, elem: crate::ssa::Reg| -> Result<crate::ssa::Reg, crate::ssa::SsaError> {
                    let mut inner = inner0.clone();
                    bb.define(&pn, elem);
                    inner.insert(pn.clone(), (elem, K::Int));
                    let (res, _) = q_expr(bb, &body2, cx, &inner).map_err(crate::ssa::SsaError::Msg)?;
                    Ok(res)
                };
                let res = if m == "map" {
                    b.emit_map_with(r3, mk).map_err(|e| format!("{}", e))?
                } else if m == "filter" {
                    b.emit_filter_with(r3, mk, false).map_err(|e| format!("{}", e))?
                } else {
                    // forEach: effect-only.
                    let len2 = b.coll_op(crate::ssa::CollOp::Len, &[r3]);
                    let zero2 = b.const_i64(0);
                    let ic2 = b.ref_new(zero2);
                    b.while_loop(|bb| { let i = bb.ref_get(ic2); Ok(bb.bin(crate::ssa::BinOp::Lt, i, len2)) },
                        |bb| { let i = bb.ref_get(ic2); let e = bb.coll_op(crate::ssa::CollOp::ListGet, &[r3, i]); let _ = mk(bb, e)?; let one = bb.const_i64(1); let ni = bb.bin(crate::ssa::BinOp::Add, i, one); bb.ref_set(ic2, ni); Ok(()) }).map_err(|e| format!("{}", e))?;
                    b.const_i64(0)
                };
                return Ok((res, K::Int));
            }
            if let Some(v) = q_assoc(b, rv, rk, m, args, cx, vars)? { return Ok(v); }
            if let Some(v) = q_partition(b, rv, rk, m, args, cx, vars)? { return Ok(v); }
            if let Some(v) = q_zipwith(b, rv, rk, m, args, cx, vars)? { return Ok(v); }
            let mut aregs = alloc::vec::Vec::new();
            for a in args { if matches!(a, Expr::Lambda(..)) { continue; } aregs.push(q_expr(b, a, cx, vars)?.0); }
            // String/collection methods -> shared SSA builtins (same as every language).
            use crate::ir::B;
            let out = match m {
                "len" => b.coll_op(crate::ssa::CollOp::Len, &[rv]),
                "get" => b.coll_op(crate::ssa::CollOp::DictGet, &[rv, aregs[0]]),
                "insert" | "put" => { b.coll_op(crate::ssa::CollOp::DictSet, &[rv, aregs[0], aregs[1]]); rv }
                "keys" => b.builtin(B::Keys, &[rv], STy::Unit),
                "values" => b.builtin(B::Values, &[rv], STy::Unit),
                "containsKey" | "hasKey" => { let ks = b.builtin(B::Keys, &[rv], STy::Unit); b.builtin(B::Contains, &[ks, aregs[0]], STy::Bool) }
                "push" | "append" => { b.builtin(B::Append, &[rv, aregs[0]], STy::Unit); rv }
                "first" => { let z = b.const_i64(0); b.coll_op(crate::ssa::CollOp::ListGet, &[rv, z]) }
                "last" => { let ln = b.coll_op(crate::ssa::CollOp::Len, &[rv]); let one = b.const_i64(1); let ix = b.bin(crate::ssa::BinOp::Sub, ln, one); b.coll_op(crate::ssa::CollOp::ListGet, &[rv, ix]) }
                "sum" => b.builtin(B::Sum, &[rv], STy::I64),
                "min" => b.builtin(B::MinList, &[rv], STy::I64),
                "max" => b.builtin(B::MaxList, &[rv], STy::I64),
                "contains" => b.builtin(B::Contains, &[rv, aregs[0]], STy::Bool),
                "indexOf" | "index_of" | "index" | "firstIndex" => b.builtin(B::IndexOf, &[rv, aregs[0]], STy::I64),
                "reversed" | "reverse" => b.builtin(B::Reversed, &[rv], STy::Unit),
                "enumerate" => b.builtin(B::Enumerate, &[rv], STy::Unit),
                "zip" => b.builtin(B::Zip, &[rv, aregs[0]], STy::Unit),
                "distinct" => b.emit_distinct(rv).map_err(|e| format!("{}", e))?,
                "flatten" => {
                    let len = b.coll_op(crate::ssa::CollOp::Len, &[rv]);
                    let zero = b.const_i64(0);
                    let icell = b.ref_new(zero);
                    let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                    let list = rv;
                    b.while_loop(
                        |bb| { let i = bb.ref_get(icell); Ok(bb.bin(crate::ssa::BinOp::Lt, i, len)) },
                        |bb| {
                            let i = bb.ref_get(icell);
                            let sub = bb.coll_op(crate::ssa::CollOp::ListGet, &[list, i]);
                            let slen = bb.coll_op(crate::ssa::CollOp::Len, &[sub]);
                            let jc = bb.ref_new(zero);
                            bb.while_loop(
                                |c| { let j = c.ref_get(jc); Ok(c.bin(crate::ssa::BinOp::Lt, j, slen)) },
                                |c| {
                                    let j = c.ref_get(jc);
                                    let e2 = c.coll_op(crate::ssa::CollOp::ListGet, &[sub, j]);
                                    c.builtin(crate::ir::B::Append, &[acc, e2], STy::Unit);
                                    let one = c.const_i64(1); let nj = c.bin(crate::ssa::BinOp::Add, j, one); c.ref_set(jc, nj); Ok(())
                                },
                            ).map_err(|e| format!("{}", e))?;
                            let one = bb.const_i64(1); let ni = bb.bin(crate::ssa::BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
                        },
                    ).map_err(|e| format!("{}", e))?;
                    acc
                }
                "chunked" => {
                    let n = aregs[0];
                    let len = b.coll_op(crate::ssa::CollOp::Len, &[rv]);
                    let zero = b.const_i64(0);
                    let icell = b.ref_new(zero);
                    let out = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                    let list = rv;
                    b.while_loop(
                        |bb| { let i = bb.ref_get(icell); Ok(bb.bin(crate::ssa::BinOp::Lt, i, len)) },
                        |bb| {
                            let i = bb.ref_get(icell);
                            let grp = bb.coll_op(crate::ssa::CollOp::NewList, &[]);
                            let jcell = bb.ref_new(zero);
                            bb.while_loop(
                                |c| { let j = c.ref_get(jcell); let inrange = c.bin(crate::ssa::BinOp::Lt, j, n); let idx = c.bin(crate::ssa::BinOp::Add, i, j); let inb = c.bin(crate::ssa::BinOp::Lt, idx, len); Ok(c.bin(crate::ssa::BinOp::And, inrange, inb)) },
                                |c| {
                                    let j = c.ref_get(jcell);
                                    let idx = c.bin(crate::ssa::BinOp::Add, i, j);
                                    let elem = c.coll_op(crate::ssa::CollOp::ListGet, &[list, idx]);
                                    c.builtin(crate::ir::B::Append, &[grp, elem], STy::Unit);
                                    let one = c.const_i64(1); let nj = c.bin(crate::ssa::BinOp::Add, j, one); c.ref_set(jcell, nj); Ok(())
                                })?;
                            bb.builtin(crate::ir::B::Append, &[out, grp], STy::Unit);
                            let ni = bb.bin(crate::ssa::BinOp::Add, i, n); bb.ref_set(icell, ni); Ok(())
                        }).map_err(|e| format!("{}", e))?;
                    out
                }
                "flatMap" => {
                    let (params, body) = match &args[0] { Expr::Lambda(p, b2) => (p.clone(), (**b2).clone()), _ => return Err("sylth: flatMap needs a lambda".into()) };
                    let len = b.coll_op(crate::ssa::CollOp::Len, &[rv]);
                    let zero = b.const_i64(0);
                    let icell = b.ref_new(zero);
                    let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                    let list = rv;
                    let pn = params.first().cloned().unwrap_or_else(|| "__x".to_string());
                    let inner = vars.clone();
                    let body2 = body.clone();
                    b.while_loop(
                        |bb| { let i = bb.ref_get(icell); Ok(bb.bin(crate::ssa::BinOp::Lt, i, len)) },
                        |bb| {
                            let i = bb.ref_get(icell);
                            let elem = bb.coll_op(crate::ssa::CollOp::ListGet, &[list, i]);
                            bb.define(&pn, elem);
                            let (r2, _) = q_expr(bb, &body2, cx, &inner).map_err(crate::ssa::SsaError::Msg)?;
                            let slen = bb.coll_op(crate::ssa::CollOp::Len, &[r2]);
                            let jc = bb.ref_new(zero);
                            bb.while_loop(
                                |c| { let j = c.ref_get(jc); Ok(c.bin(crate::ssa::BinOp::Lt, j, slen)) },
                                |c| {
                                    let j = c.ref_get(jc);
                                    let e2 = c.coll_op(crate::ssa::CollOp::ListGet, &[r2, j]);
                                    c.builtin(crate::ir::B::Append, &[acc, e2], STy::Unit);
                                    let one = c.const_i64(1); let nj = c.bin(crate::ssa::BinOp::Add, j, one); c.ref_set(jc, nj); Ok(())
                                })?;
                            let one = bb.const_i64(1); let ni = bb.bin(crate::ssa::BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
                        },
                    ).map_err(|e| format!("{}", e))?;
                    acc
                }
                "windowed" => {
                    let n = aregs[0];
                    let len = b.coll_op(crate::ssa::CollOp::Len, &[rv]);
                    let zero = b.const_i64(0);
                    let icell = b.ref_new(zero);
                    let out = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                    let list = rv;
                    let one0 = b.const_i64(1);
                    let last = b.bin(crate::ssa::BinOp::Sub, len, n);
                    let count = b.bin(crate::ssa::BinOp::Add, last, one0);
                    b.while_loop(
                        |bb| { let i = bb.ref_get(icell); Ok(bb.bin(crate::ssa::BinOp::Lt, i, count)) },
                        |bb| {
                            let i = bb.ref_get(icell);
                            let grp = bb.coll_op(crate::ssa::CollOp::NewList, &[]);
                            let jcell = bb.ref_new(zero);
                            bb.while_loop(
                                |c| { let j = c.ref_get(jcell); Ok(c.bin(crate::ssa::BinOp::Lt, j, n)) },
                                |c| { let j = c.ref_get(jcell); let idx = c.bin(crate::ssa::BinOp::Add, i, j); let elem = c.coll_op(crate::ssa::CollOp::ListGet, &[list, idx]); c.builtin(crate::ir::B::Append, &[grp, elem], STy::Unit); let one = c.const_i64(1); let nj = c.bin(crate::ssa::BinOp::Add, j, one); c.ref_set(jcell, nj); Ok(()) })?;
                            bb.builtin(crate::ir::B::Append, &[out, grp], STy::Unit);
                            let one = bb.const_i64(1); let ni = bb.bin(crate::ssa::BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
                        }).map_err(|e| format!("{}", e))?;
                    out
                }
                "dropFirst" | "dropLast" => {
                    // dropFirst() -> all but the first; dropLast() -> all but the last.
                    // Built with an Append loop (the native Slice op only handles strings).
                    let len = b.coll_op(crate::ssa::CollOp::Len, &[rv]);
                    let one = b.const_i64(1);
                    let is_first = m == "dropFirst";
                    let endc = b.ref_new(len);
                    if !is_first {
                        let lm1 = b.bin(crate::ssa::BinOp::Sub, len, one);
                        let z = b.const_i64(0);
                        let neg = b.bin(crate::ssa::BinOp::Lt, lm1, z);
                        b.if_else(neg, |c| { c.ref_set(endc, z); Ok(()) }, |c| { c.ref_set(endc, lm1); Ok(()) }).map_err(|e| format!("{}", e))?;
                    }
                    let end = b.ref_get(endc);
                    let start = if is_first { one } else { b.const_i64(0) };
                    let list = rv;
                    let icell = b.ref_new(start);
                    let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                    b.while_loop(
                        |bb| { let i = bb.ref_get(icell); Ok(bb.bin(crate::ssa::BinOp::Lt, i, end)) },
                        |bb| {
                            let i = bb.ref_get(icell);
                            let elem = bb.coll_op(crate::ssa::CollOp::ListGet, &[list, i]);
                            bb.builtin(crate::ir::B::Append, &[acc, elem], STy::Unit);
                            let one2 = bb.const_i64(1); let ni = bb.bin(crate::ssa::BinOp::Add, i, one2); bb.ref_set(icell, ni); Ok(())
                        },
                    ).map_err(|e| format!("{}", e))?;
                    acc
                }
                "prefix" | "suffix" | "take" | "drop" | "skip" => {
                    // prefix/suffix are Swift aliases of take/ from-head / from-tail.
                    let n = aregs[0];
                    let len = b.coll_op(crate::ssa::CollOp::Len, &[rv]);
                    let is_take = m == "take" || m == "prefix";
                    let zero = b.const_i64(0);
                    let start = if is_take { zero } else { n };
                    let list = rv;
                    let end_cell = b.ref_new(len);
                    if is_take { let lt = b.bin(crate::ssa::BinOp::Lt, n, len); b.if_else(lt, |c| { c.ref_set(end_cell, n); Ok(()) }, |c| { c.ref_set(end_cell, len); Ok(()) }).map_err(|e| format!("{}", e))?; }
                    let end = b.ref_get(end_cell);
                    let icell = b.ref_new(start);
                    let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                    b.while_loop(
                        |bb| { let i = bb.ref_get(icell); Ok(bb.bin(crate::ssa::BinOp::Lt, i, end)) },
                        |bb| {
                            let i = bb.ref_get(icell);
                            let elem = bb.coll_op(crate::ssa::CollOp::ListGet, &[list, i]);
                            bb.builtin(crate::ir::B::Append, &[acc, elem], STy::Unit);
                            let one = bb.const_i64(1); let ni = bb.bin(crate::ssa::BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
                        },
                    ).map_err(|e| format!("{}", e))?;
                    acc
                }
                "sorted" => b.builtin(B::Sorted, &[rv], STy::Unit),
                "isEmpty" | "is_empty" => { let ln = b.coll_op(crate::ssa::CollOp::Len, &[rv]); let z = b.const_i64(0); b.bin(crate::ssa::BinOp::Eq, ln, z) }
                "join" | "joined" => b.builtin(B::Join, &[aregs[0], rv], STy::Str),
                "upper" | "uppercase" | "uppercased" => b.builtin(B::Upper, &[rv], STy::Str),
                "lower" | "lowercase" | "lowercased" => b.builtin(B::Lower, &[rv], STy::Str),
                "trim" | "trimmed" => b.builtin(B::Strip, &[rv], STy::Str),
                "hasPrefix" | "has_prefix" => b.builtin(B::StartsWith, &[rv, aregs[0]], STy::Bool),
                "hasSuffix" | "has_suffix" => b.builtin(B::EndsWith, &[rv, aregs[0]], STy::Bool),
                "find" => b.builtin(B::Find, &[rv, aregs[0]], STy::I64),
                "replace" | "replacing" => b.builtin(B::Replace, &[rv, aregs[0], aregs[1]], STy::Str),
                "split" => b.builtin(B::Split, &[rv, aregs[0]], STy::Unit),
                other => return Err(format!("sylth: unknown method `{}`", other)),
            };
            (out, K::Int)
        
    };
    Ok(v)
}

/// A q_method branch (split out); returns None if not applicable.
fn q_sorted(b: &mut Sb, rv: Reg, rk: K, m: &str, args: &[Expr], cx: &QCtx, vars: &alloc::collections::BTreeMap<String, (Reg, K)>) -> Result<Option<(Reg, K)>, String> {
            if matches!(m, "sorted" | "sort") {
                if let Some((params, body)) = args.iter().find_map(|a| if let Expr::Lambda(p, b2) = a { Some((p.clone(), (**b2).clone())) } else { None }) {
                    let (an, bn) = (params.first().cloned().unwrap_or_else(|| "__a".into()), params.get(1).cloned().unwrap_or_else(|| "__b".into()));
                    // Copy the list into a mutable working list.
                    let len = b.coll_op(crate::ssa::CollOp::Len, &[rv]);
                    let work = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                    let zc = b.const_i64(0); let ccell = b.ref_new(zc);
                    b.while_loop(|bb| { let i = bb.ref_get(ccell); Ok(bb.bin(crate::ssa::BinOp::Lt, i, len)) },
                        |bb| { let i = bb.ref_get(ccell); let e = bb.coll_op(crate::ssa::CollOp::ListGet, &[rv, i]); bb.builtin(crate::ir::B::Append, &[work, e], STy::Unit); let one = bb.const_i64(1); let ni = bb.bin(crate::ssa::BinOp::Add, i, one); bb.ref_set(ccell, ni); Ok(()) }).map_err(|e| format!("{}", e))?;
                    // Bubble sort: outer i in 0..len, inner j in 0..len-1-i.
                    let outerc = b.ref_new(zc);
                    b.while_loop(|bb| { let i = bb.ref_get(outerc); Ok(bb.bin(crate::ssa::BinOp::Lt, i, len)) },
                        |bb| {
                            let i = bb.ref_get(outerc);
                            let one = bb.const_i64(1);
                            let lim = bb.bin(crate::ssa::BinOp::Sub, len, i);
                            let lim = bb.bin(crate::ssa::BinOp::Sub, lim, one);
                            let jc = bb.ref_new(zc);
                            bb.while_loop(|cc| { let j = cc.ref_get(jc); Ok(cc.bin(crate::ssa::BinOp::Lt, j, lim)) },
                                |cc| {
                                    let j = cc.ref_get(jc);
                                    let a = cc.coll_op(crate::ssa::CollOp::ListGet, &[work, j]);
                                    let one = cc.const_i64(1);
                                    let j1 = cc.bin(crate::ssa::BinOp::Add, j, one);
                                    let bv = cc.coll_op(crate::ssa::CollOp::ListGet, &[work, j1]);
                                    let mut inner = vars.clone();
                                    inner.insert(an.clone(), (a, K::Int)); inner.insert(bn.clone(), (bv, K::Int));
                                    // Swift `by:` is "areInIncreasingOrder": cmp(a,bv)==true means a
                                    // belongs before bv (already ordered) -> do NOT swap; swap when false.
                                    let (ordered, _) = q_expr(cc, &body, cx, &inner).map_err(crate::ssa::SsaError::Msg)?;
                                    let swap = cc.not(ordered);
                                    cc.if_else(swap, |dd| { dd.coll_op(crate::ssa::CollOp::DictSet, &[work, j, bv]); dd.coll_op(crate::ssa::CollOp::DictSet, &[work, j1, a]); Ok(()) }, |_| Ok(())).map_err(|e| format!("{}", e))?;
                                    cc.ref_set(jc, j1); Ok(())
                                }).map_err(|e| format!("{}", e))?;
                            let one = bb.const_i64(1); let ni = bb.bin(crate::ssa::BinOp::Add, i, one); bb.ref_set(outerc, ni); Ok(())
                        }).map_err(|e| format!("{}", e))?;
                    return Ok(Some((work, K::List(0))));
                }
            }
    Ok(None)
}

/// A q_method branch (split out); returns None if not applicable.
fn q_assoc(b: &mut Sb, rv: Reg, rk: K, m: &str, args: &[Expr], cx: &QCtx, vars: &alloc::collections::BTreeMap<String, (Reg, K)>) -> Result<Option<(Reg, K)>, String> {
            if m == "associateBy" || m == "associateWith" || m == "groupBy" {
                if let Some(li) = args.iter().position(|a| matches!(a, Expr::Lambda(..))) {
                    let (params, body) = match &args[li] { Expr::Lambda(p, b2) => (p.clone(), (**b2).clone()), _ => return Err("sylth: need a lambda".into()) };
                    let len = b.coll_op(crate::ssa::CollOp::Len, &[rv]);
                    let zero = b.const_i64(0);
                    let icell = b.ref_new(zero);
                    let map = b.coll_op(crate::ssa::CollOp::NewDict, &[]);
                    let list = rv;
                    let pn = params.first().cloned().unwrap_or_else(|| "__x".to_string());
                    let mut inner = vars.clone();
                    let body2 = body.clone();
                    let mm = m.clone();
                    b.while_loop(
                        |bb| { let i = bb.ref_get(icell); Ok(bb.bin(crate::ssa::BinOp::Lt, i, len)) },
                        |bb| {
                            let i = bb.ref_get(icell);
                            let elem = bb.coll_op(crate::ssa::CollOp::ListGet, &[list, i]);
                            bb.define(&pn, elem); inner.insert(pn.clone(), (elem, K::Int));
                            let (r2, _) = q_expr(bb, &body2, cx, &inner).map_err(crate::ssa::SsaError::Msg)?;
                            if mm == "groupBy" {
                                let fresh = bb.coll_op(crate::ssa::CollOp::NewList, &[]);
                                let grp = bb.coll_op(crate::ssa::CollOp::DictGetOr, &[map, r2, fresh]);
                                bb.builtin(crate::ir::B::Append, &[grp, elem], STy::Unit);
                                bb.coll_op(crate::ssa::CollOp::DictSet, &[map, r2, grp]);
                            } else if mm == "associateWith" {
                                bb.coll_op(crate::ssa::CollOp::DictSet, &[map, elem, r2]);
                            } else {
                                bb.coll_op(crate::ssa::CollOp::DictSet, &[map, r2, elem]);
                            }
                            let one = bb.const_i64(1); let ni = bb.bin(crate::ssa::BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
                        },
                    ).map_err(|e| format!("{}", e))?;
                    return Ok(Some((map, K::Int)));
                }
                return Err("sylth: need a lambda".into());
            }
    Ok(None)
}

/// A q_method branch (split out); returns None if not applicable.
fn q_partition(b: &mut Sb, rv: Reg, rk: K, m: &str, args: &[Expr], cx: &QCtx, vars: &alloc::collections::BTreeMap<String, (Reg, K)>) -> Result<Option<(Reg, K)>, String> {
            if m == "partition" {
                if let Some(li) = args.iter().position(|a| matches!(a, Expr::Lambda(..))) {
                    let (params, body) = match &args[li] { Expr::Lambda(p, b2) => (p.clone(), (**b2).clone()), _ => return Err("sylth: partition needs a lambda".into()) };
                    let len = b.coll_op(crate::ssa::CollOp::Len, &[rv]);
                    let zero = b.const_i64(0);
                    let icell = b.ref_new(zero);
                    let yes = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                    let no = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                    let list = rv;
                    let pn = params.first().cloned().unwrap_or_else(|| "__x".to_string());
                    let mut inner = vars.clone();
                    let body2 = body.clone();
                    b.while_loop(
                        |bb| { let i = bb.ref_get(icell); Ok(bb.bin(crate::ssa::BinOp::Lt, i, len)) },
                        |bb| {
                            let i = bb.ref_get(icell);
                            let elem = bb.coll_op(crate::ssa::CollOp::ListGet, &[list, i]);
                            bb.define(&pn, elem);
                            inner.insert(pn.clone(), (elem, K::Int));
                            let (res, _) = q_expr(bb, &body2, cx, &inner).map_err(crate::ssa::SsaError::Msg)?;
                            bb.if_else(res,
                                |c| { c.builtin(crate::ir::B::Append, &[yes, elem], STy::Unit); Ok(()) },
                                |c| { c.builtin(crate::ir::B::Append, &[no, elem], STy::Unit); Ok(()) })?;
                            let one = bb.const_i64(1); let ni = bb.bin(crate::ssa::BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
                        },
                    ).map_err(|e| format!("{}", e))?;
                    let out = b.coll_op(crate::ssa::CollOp::NewList, &[yes, no]);
                    return Ok(Some((out, K::Int)));
                }
                return Err("sylth: partition needs a lambda".into());
            }
    Ok(None)
}

/// A q_method branch (split out); returns None if not applicable.
fn q_zipwith(b: &mut Sb, rv: Reg, rk: K, m: &str, args: &[Expr], cx: &QCtx, vars: &alloc::collections::BTreeMap<String, (Reg, K)>) -> Result<Option<(Reg, K)>, String> {
            if m == "zipWith" {
                if let Some(li) = args.iter().position(|a| matches!(a, Expr::Lambda(..))) {
                    let (params, body) = match &args[li] { Expr::Lambda(p, b2) => (p.clone(), (**b2).clone()), _ => return Err("sylth: zipWith needs a lambda".into()) };
                    let other_ix = if li == 0 { 1 } else { 0 };
                    let (other, _) = q_expr(b, args.get(other_ix).ok_or("zipWith needs another list")?, cx, vars)?;
                    let la = b.coll_op(crate::ssa::CollOp::Len, &[rv]);
                    let lb = b.coll_op(crate::ssa::CollOp::Len, &[other]);
                    let lt = b.bin(crate::ssa::BinOp::Lt, la, lb);
                    let endc = b.ref_new(lb);
                    b.if_else(lt, |c| { c.ref_set(endc, la); Ok(()) }, |c| { c.ref_set(endc, lb); Ok(()) }).map_err(|e| format!("{}", e))?;
                    let end = b.ref_get(endc);
                    let zero = b.const_i64(0);
                    let icell = b.ref_new(zero);
                    let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                    let a1 = rv; let b1 = other;
                    let pa = params.first().cloned().unwrap_or_else(|| "__a".to_string());
                    let pb = params.get(1).cloned().unwrap_or_else(|| "__b".to_string());
                    let mut inner = vars.clone();
                    let body2 = body.clone();
                    b.while_loop(
                        |bb| { let i = bb.ref_get(icell); Ok(bb.bin(crate::ssa::BinOp::Lt, i, end)) },
                        |bb| {
                            let i = bb.ref_get(icell);
                            let ea = bb.coll_op(crate::ssa::CollOp::ListGet, &[a1, i]);
                            let eb = bb.coll_op(crate::ssa::CollOp::ListGet, &[b1, i]);
                            bb.define(&pa, ea); bb.define(&pb, eb);
                            inner.insert(pa.clone(), (ea, K::Int)); inner.insert(pb.clone(), (eb, K::Int));
                            let (res, _) = q_expr(bb, &body2, cx, &inner).map_err(crate::ssa::SsaError::Msg)?;
                            bb.builtin(crate::ir::B::Append, &[acc, res], STy::Unit);
                            let one = bb.const_i64(1); let ni = bb.bin(crate::ssa::BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
                        },
                    ).map_err(|e| format!("{}", e))?;
                    return Ok(Some((acc, K::Int)));
                }
                return Err("sylth: zipWith needs a lambda".into());
            }
    Ok(None)
}

/// Lower a Sylth `let`/`var` binding (split from `q_stmts`).
fn q_stmt_var(b: &mut Sb, name: &str, init: &Expr, weak: bool, cx: &QCtx, vars: &mut alloc::collections::BTreeMap<String, (Reg, K)>) -> Result<(), crate::ssa::SsaError> {
            // A list/map literal whose CLASS-typed element is a fresh CALL RESULT owns that
            // element's +1 (the callee transferred it) but the container only borrows. Lower such
            // literals element-by-element and hoist each such element into a hidden local so the
            // function-exit ARC release drops it (no leak) while the element stays alive for the
            // field reads in between.
            let (r, k) = if let Expr::ListLit(items) = init {
                let mut regs = alloc::vec::Vec::new();
                let mut tag = 0usize;
                let mut hoisted: alloc::vec::Vec<(String, Reg)> = alloc::vec::Vec::new();
                for (idx, it) in items.iter().enumerate() {
                    let (ir, ik) = q_expr(b, it, cx, vars).map_err(crate::ssa::SsaError::Msg)?;
                    if idx == 0 { tag = match ik { K::Str => 2, K::Class(i) => 10 + i, K::Struct(i) => 100 + i, K::List(t) => 1000 + t, _ => 0 }; }
                    if matches!(ik, K::Class(_)) && matches!(it, Expr::Call(_, _)) {
                        let hid = alloc::format!("__tmp_obj_{}_{}", name, idx);
                        hoisted.push((hid, ir));
                    }
                    regs.push(ir);
                }
                let lst = b.coll_op(crate::ssa::CollOp::NewList, &regs);
                for (hid, ir) in hoisted { vars.insert(hid, (ir, K::Class(0))); }
                (lst, K::List(tag))
            } else {
                q_expr(b, init, cx, vars).map_err(crate::ssa::SsaError::Msg)?
            };
            // A struct value is cell-backed; copying it into a new var must copy the
            // record (value semantics), not share the cell.
            if let K::Struct(ix) = k {
                // Deep-copy the struct record: read each field and build a fresh record so the
                // copy is independent (value semantics) on every backend, not just the interp.
                let rec = b.ref_get(r);
                let fields = &cx.structs[ix].fields;
                let mut pairs: alloc::vec::Vec<(String, Reg)> = alloc::vec::Vec::new();
                for (fname, _) in fields { let v = b.field_get(rec, fname); pairs.push((fname.clone(), v)); }
                let refs: alloc::vec::Vec<(&str, Reg)> = pairs.iter().map(|(k, r)| (k.as_str(), *r)).collect();
                let nrec = b.new_rec(&refs);
                let fresh = b.ref_new(nrec);
                b.define(name, fresh);
                vars.insert(name.to_string(), (fresh, K::Struct(ix)));
            } else {
                // ARC: a class-typed ALIAS binding (`var b = a`) retains; a fresh allocation
                // (`var a = C()`) transfers its initial +1 to this binding, so it does not retain.
                // A `weak` binding NEVER retains (it must not keep the target alive).
                // The scope-exit release (below) balances exactly one strong binding.
                // A fresh allocation (`C()`) and a function-call RESULT already carry an owned +1
                // (the callee transfers ownership of a returned object); only an ALIAS of an
                // existing binding retains. So retain only for a plain variable alias.
                if matches!(k, K::Class(_)) && !weak && !matches!(init, Expr::New(_)) && !matches!(init, Expr::Call(_, _)) {
                    b.obj_retain(r);
                }
                // A `weak` binding never owns a fresh temporary (`weak var w = C()`): the
                // allocation's +1 has no strong holder, so drop it here -> w observes nil.
                if weak && matches!(init, Expr::New(_)) {
                    b.obj_release(r);
                }
                b.define(name, r);
                vars.insert(name.to_string(), (r, k));
            }
    Ok(())

}
