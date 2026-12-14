//! Graphite (`.gra`) — the family's **ownership/borrow** language (Rust/Nim lineage).
//!
//! Unlike the surface dialects, Graphite has a real **ownership checker** that rejects
//! the classic memory-safety errors before execution:
//!   * use after move (`let b = a; print(a)`),
//!   * double move (`let b = a; let c = a`),
//!   * use after `drop`,
//!   * moving or dropping a value while it is borrowed,
//!   * conflicting borrows (a mutable borrow overlapping any other borrow; a shared
//!     borrow overlapping a mutable one).
//!
//! `str` is the owned (move-semantics) type; `i64`/`bool` are `Copy` (never moved). Borrows
//! (`&x`, `&mut x`) end at the enclosing block's `}`. The evaluator mirrors the checker so
//! accepted programs run with the expected values.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

#[derive(Clone, Debug, PartialEq)]
pub enum Ty { Int, Bool, Str, List(Box<Ty>), Map(Box<Ty>, Box<Ty>), Struct(String), Ref(Box<Ty>), RefMut(Box<Ty>), Result(Box<Ty>, Box<Ty>), Option(Box<Ty>), Tuple(Vec<Ty>) }
impl Ty {
    fn show(&self) -> String {
        match self {
            Ty::Int => "i64".into(), Ty::Bool => "bool".into(), Ty::Str => "str".into(),
            Ty::List(t) => format!("[{}]", t.show()),
            Ty::Map(k, v) => format!("{{{}: {}}}", k.show(), v.show()),
            Ty::Struct(n) => n.clone(),
            Ty::Ref(t) => format!("&{}", t.show()), Ty::RefMut(t) => format!("&mut {}", t.show()),
            Ty::Result(a, b) => format!("Result<{}, {}>", a.show(), b.show()),
            Ty::Option(t) => format!("Option<{}>", t.show()),
            Ty::Tuple(ts) => { let mut s = String::from("("); for (i, t) in ts.iter().enumerate() { if i > 0 { s.push_str(", "); } s.push_str(&t.show()); } s.push(')'); s }
        }
    }
    /// Copy types (moved-by-copy) vs move types.
    fn is_copy(&self) -> bool { matches!(self, Ty::Int | Ty::Bool | Ty::Ref(_) | Ty::RefMut(_)) }
    fn is_owned(&self) -> bool { matches!(self, Ty::Str | Ty::List(_) | Ty::Map(..) | Ty::Result(..) | Ty::Option(_) | Ty::Tuple(_)) }
}

#[derive(Clone, Debug)]
enum Expr {
    Int(i64), Str(String), Bool(bool),
    Var(String),
    Bin(String, Box<Expr>, Box<Expr>),
    Neg(Box<Expr>),
    Call(String, Vec<Expr>),
    /// `recv.method(args)` — string/collection methods (shared SSA builtins).
    Method(Box<Expr>, String, Vec<Expr>),
    /// `[a, b, c]` list literal.
    ListLit(Vec<Expr>),
    /// `{k: v, ...}` map literal.
    MapLit(Vec<(Expr, Expr)>),
    /// `coll[i]` index.
    Index(Box<Expr>, Box<Expr>),
    /// `|x| expr` or `|a, b| expr` — an inline lambda (used by map/filter/fold).
    Lambda(Vec<String>, Box<Expr>),
    /// A lambda lifted to a top-level function (during closure lifting); holds its function index.
    Closure(u16),
    /// `await expr` — run an async call's task to completion and yield its result.
    Await(Box<Expr>),
    /// `Name { field: expr, ... }` — a struct literal.
    StructLit(String, Vec<(String, Expr)>),
    /// `base.field` — struct field access.
    Field(Box<Expr>, String),
    Borrow(String),     // &x  or  &base.field.path (path stored as "base.a.b")
    BorrowMut(String),  // &mut x or &mut base.field.path
    Deref(Box<Expr>),   // *r
    /// `match subj { pat => body, ... }` — literal/`_` wildcard arms, evaluated as an expression.
    Match(Box<Expr>, Vec<(Pat, Option<Expr>, Expr)>),
    /// `Ok(v)` / `Err(v)` — build a `Result` (the family error channel, `B::OkNew`/`B::ErrNew`).
    Ok(Box<Expr>),
    Err(Box<Expr>),
    /// `Some(v)` / `None` — build an `Option` (a `Result`-like channel: `Some`=ok, `None`=empty).
    SomeE(Box<Expr>),
    NoneE,
    /// `expr?` — Rust error propagation: if the operand is `Err`, RETURN it from the enclosing
    /// function; otherwise yield the `Ok` payload. Requires the function to return a Result.
    Try(Box<Expr>),
    /// A block used as an expression (`{ stmts; last }`), yielding the value of a trailing
    /// `expr;`-less statement or 0. Used by if-let desugaring.
    Block(Vec<Stmt>),
    /// `(a, b, ..)` — a tuple value (lowered to a list; `.0`/`.1` read elements).
    Tuple(Vec<Expr>),
    /// `Enum.Variant(args)` — an enum value. Lowered to a record `{__tag, __variant, <payload..>}`.
    EnumLit(String, String, i64, Vec<Expr>),
}

#[derive(Clone, Debug)]
enum Pat {
    Lit(Expr), Wild, Ok(String), Err(String), Some(String), NoneE,
    /// `Enum::Variant(bind)` — matches an enum value's `__tag`; binds payload field p0 if present.
    Enum(String, i64, Vec<String>),
    /// `name` alone binds the whole subject (Rust binding pattern); optional guard refines it.
    Bind(String),
}

#[derive(Clone, Debug)]
enum Stmt {
    Let { name: String, mutable: bool, ty: Ty, init: Expr },
    /// `let (a, b, ..) = expr;` — bind tuple elements (value of a list) to names.
    LetTuple { names: Vec<String>, init: Expr },
    Assign(String, Expr),
    FieldAssign(String, String, Expr), // base.field = value
    Drop(String),
    Return(Expr),
    Print(Expr),
    If { cond: Expr, then: Vec<Stmt>, els: Vec<Stmt> },
    While { cond: Expr, body: Vec<Stmt> },
    Block(Vec<Stmt>),
    /// A bare expression statement, e.g. `xs.push(3);`.
    Expr(Expr),
    /// `yield e;` — suspend the enclosing generator, producing `e`.
    Yield(Expr),
    /// `for var in lo..hi { body }` — exclusive range.
    ForRange { var: String, lo: Expr, hi: Expr, body: Vec<Stmt> },
    /// `for var in list { body }` — iterate list elements.
    ForIn { var: String, list: Expr, body: Vec<Stmt> },
    /// `break;` — exit the innermost loop.
    Break,
    /// `continue;` — next iteration of the innermost loop.
    Continue,
}


fn stmt_has_yield(s: &Stmt) -> bool {
    match s {
        Stmt::Yield(_) => true,
        Stmt::Break | Stmt::Continue => false,
        Stmt::If { then, els, .. } => then.iter().any(stmt_has_yield) || els.iter().any(stmt_has_yield),
        Stmt::While { body, .. } => body.iter().any(stmt_has_yield),
        Stmt::Block(b) => b.iter().any(stmt_has_yield),
        _ => false,
    }
}

#[derive(Clone, Debug)]
struct Func { name: String, params: Vec<(String, Ty)>, ret: Ty, body: Vec<Stmt>, is_gen: bool, is_async: bool }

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
            let kw = matches!(w.as_str(), "fn"|"let"|"mut"|"return"|"if"|"else"|"while"|"loop"|"true"|"false"|"drop"|"print"|"yield"|"async"|"await"|"struct"|"enum"|"impl"|"for"|"in"|"break"|"continue"|"match");
            o.push(if kw { T::Kw(w) } else { T::Id(w) }); continue;
        }
        let two = if i + 1 < b.len() { &src[i..i + 2] } else { "" };
        if two == ".." { o.push(T::Sym("..".into())); i += 2; continue; }
        if two == "::" { o.push(T::Sym("::".into())); i += 2; continue; }
        if matches!(two, "->"|"=="|"!="|"<="|">="|"&&"|"||"|"=>"|"+="|"-="|"*="|"/="|"%=") { o.push(T::Sym(two.to_string())); i += 2; continue; }
        o.push(T::Sym((c as char).to_string())); i += 1;
    }
    Ok(o)
}

// ---------------- Parser ----------------

struct P { t: Vec<T>, i: usize, structs: alloc::collections::BTreeMap<String, Vec<(String, Ty)>>, enums: alloc::collections::BTreeMap<String, Vec<(String, Vec<Ty>)>> }
impl P {
    fn peek(&self) -> Option<&T> { self.t.get(self.i) }
    fn bump(&mut self) -> Option<T> { let v = self.t.get(self.i).cloned(); self.i += 1; v }
    fn eat(&mut self, s: &str) -> Result<(), String> { match self.bump() { Some(T::Sym(x)) if x == s => Ok(()), o => Err(format!("expected `{}`, got {:?}", s, o)) } }
    fn at(&self, s: &str) -> bool { matches!(self.peek(), Some(T::Sym(x)) if x == s) }
    fn atkw(&self, s: &str) -> bool { matches!(self.peek(), Some(T::Kw(x)) if x == s) }

    fn parse_type(&mut self) -> Result<Ty, String> {
        if self.at("&") {
            self.bump();
            let m = if matches!(self.peek(), Some(T::Kw(k)) if k == "mut") { self.bump(); true } else { false };
            let inner = self.parse_type()?;
            return Ok(if m { Ty::RefMut(Box::new(inner)) } else { Ty::Ref(Box::new(inner)) });
        }
        if self.at("[") {
            self.bump();
            let inner = self.parse_type()?;
            self.eat("]")?;
            return Ok(Ty::List(Box::new(inner)));
        }
        if self.at("{") {
            self.bump();
            let k = self.parse_type()?; self.eat(":")?; let v = self.parse_type()?;
            self.eat("}")?;
            return Ok(Ty::Map(Box::new(k), Box::new(v)));
        }
        if self.at("(") {
            self.bump();
            let mut ts = Vec::new();
            while !self.at(")") { ts.push(self.parse_type()?); if self.at(",") { self.bump(); } }
            self.eat(")")?;
            if ts.len() == 1 { return Ok(ts.pop().unwrap()); }
            return Ok(Ty::Tuple(ts));
        }
        match self.bump() {
            Some(T::Id(n)) if n == "i64" => Ok(Ty::Int),
            Some(T::Id(n)) if n == "bool" => Ok(Ty::Bool),
            Some(T::Id(n)) if n == "str" => Ok(Ty::Str),
            Some(T::Id(n)) if n == "Result" && self.at("<") => {
                self.bump(); // <
                let a = self.parse_type()?; self.eat(",")?; let b = self.parse_type()?; self.eat(">")?;
                Ok(Ty::Result(Box::new(a), Box::new(b)))
            }
            Some(T::Id(n)) if n == "Option" && self.at("<") => {
                self.bump(); // <
                let a = self.parse_type()?; self.eat(">")?;
                Ok(Ty::Option(Box::new(a)))
            }
            Some(T::Id(n)) => Ok(Ty::Struct(n)), // a user-declared struct name
            o => Err(format!("expected type, got {:?}", o)),
        }
    }

    fn parse_program(&mut self) -> Result<Vec<Func>, String> {
        let mut funcs = Vec::new();
        while self.peek().is_some() {
            match self.bump() {
                Some(T::Kw(k)) if k == "async" => {
                    // `async fn name(...) { .. }` (the `async` token is already consumed here)
                    if !matches!(self.bump(), Some(T::Kw(x)) if x == "fn") { return Err("expected `fn` after `async`".into()); }
                    let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("fn name, got {:?}", o)) };
                    self.eat("(")?;
                    let mut params = Vec::new();
                    while !self.at(")") {
                        let pn = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("param name, got {:?}", o)) };
                        self.eat(":")?; let pt = self.parse_type()?; params.push((pn, pt));
                        if self.at(",") { self.bump(); }
                    }
                    self.eat(")")?;
                    let ret = if self.at("->") { self.bump(); self.parse_type()? } else { Ty::Int };
                    self.eat("{")?;
                    let body = self.parse_block()?;
                    let is_gen = body.iter().any(stmt_has_yield);
                    funcs.push(Func { name, params, ret, body, is_gen, is_async: true });
                }
                Some(T::Kw(k)) if k == "enum" => {
                    // `enum Name { A, B(T), C(T, U) }` — variants may carry typed payloads.
                    let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("enum name, got {:?}", o)) };
                    self.eat("{")?;
                    let mut variants: Vec<(String, Vec<Ty>)> = Vec::new();
                    while !self.at("}") {
                        let vn = match self.bump() { Some(T::Id(v)) => v, o => return Err(format!("enum variant, got {:?}", o)) };
                        let mut tys = Vec::new();
                        if self.at("(") {
                            self.bump();
                            while !self.at(")") { tys.push(self.parse_type()?); if self.at(",") { self.bump(); } }
                            self.eat(")")?;
                        }
                        variants.push((vn, tys));
                        if self.at(",") { self.bump(); }
                    }
                    self.eat("}")?;
                    self.enums.insert(name, variants);
                }
                Some(T::Kw(k)) if k == "struct" => {
                    let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("struct name, got {:?}", o)) };
                    self.eat("{")?;
                    let mut fields: Vec<(String, Ty)> = Vec::new();
                    while !self.at("}") {
                        let fname = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("field name, got {:?}", o)) };
                        self.eat(":")?; let fty = self.parse_type()?;
                        fields.push((fname, fty));
                        if self.at(",") { self.bump(); }
                    }
                    self.eat("}")?;
                    self.structs.insert(name, fields);
                }
                Some(T::Kw(k)) if k == "fn" => {
                    let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("fn name, got {:?}", o)) };
                    self.eat("(")?;
                    let mut params = Vec::new();
                    while !self.at(")") {
                        let pn = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("param name, got {:?}", o)) };
                        self.eat(":")?;
                        let pt = self.parse_type()?;
                        params.push((pn, pt));
                        if self.at(",") { self.bump(); }
                    }
                    self.eat(")")?;
                    let ret = if self.at("->") { self.bump(); self.parse_type()? } else { Ty::Int };
                    self.eat("{")?;
                    let body = self.parse_block()?;
                    let is_gen = body.iter().any(stmt_has_yield);
                    funcs.push(Func { name, params, ret, body, is_gen, is_async: false });
                }
                Some(T::Kw(k)) if k == "impl" => {
                    // `impl Type { fn m(&self, args..) -> T { .. } }` — methods are lowered to
                    // top-level functions `Type__m(self, args..)`; call sites `x.m(a)` are rewritten
                    // to `Type__m(x, a)` by the `desugar_methods` pass (using declared var types).
                    let tyname = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("impl type, got {:?}", o)) };
                    self.eat("{")?;
                    while !self.at("}") {
                        if !matches!(self.peek(), Some(T::Kw(f)) if f == "fn") { return Err(format!("expected `fn` in impl, got {:?}", self.peek())); }
                        self.bump(); // fn
                        let mname = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("method name, got {:?}", o)) };
                        self.eat("(")?;
                        let mut params: Vec<(String, Ty)> = Vec::new();
                        let mut seen_self = false;
                        while !self.at(")") {
                            // optional `&self` / `&mut self` / `self`
                            let is_self = matches!(self.peek(), Some(T::Id(x)) if x == "self") || self.at("&");
                            if is_self {
                                if self.at("&") { self.bump(); if matches!(self.peek(), Some(T::Kw(m)) if m == "mut") { self.bump(); } }
                                if matches!(self.bump(), Some(T::Id(x)) if x == "self") { params.push(("self".to_string(), Ty::Struct(tyname.clone()))); seen_self = true; }
                                if self.at(",") { self.bump(); }
                                continue;
                            }
                            let pn = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("param, got {:?}", o)) };
                            self.eat(":")?; let pt = self.parse_type()?; params.push((pn, pt));
                            if self.at(",") { self.bump(); }
                        }
                        self.eat(")")?;
                        let _ = seen_self;
                        let ret = if self.at("->") { self.bump(); self.parse_type()? } else { Ty::Int };
                        self.eat("{")?;
                        let body = self.parse_block()?;
                        let is_gen = body.iter().any(stmt_has_yield);
                        funcs.push(Func { name: alloc::format!("{}__{}", tyname, mname), params, ret, body, is_gen, is_async: false });
                    }
                    self.eat("}")?;
                }
                o => return Err(format!("unexpected at top level: {:?}", o)),
            }
        }
        Ok(funcs)
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>, String> {
        let mut out = Vec::new();
        while !self.at("}") && self.peek().is_some() { if let Some(s) = self.parse_stmt()? { out.push(s); } }
        self.eat("}")?;
        Ok(out)
    }

    fn parse_stmt(&mut self) -> Result<Option<Stmt>, String> {
        match self.peek().cloned() {
            Some(T::Kw(k)) if k == "let" && matches!(self.t.get(self.i + 1), Some(T::Sym(s)) if s == "(") => {
                // Tuple destructuring: `let (a, b, ..) = expr;` -> a hidden tuple var + element binds.
                self.bump(); // let
                self.bump(); // (
                let mut names = Vec::new();
                while !self.at(")") { match self.bump() { Some(T::Id(n)) => names.push(n), o => return Err(format!("tuple binding name, got {:?}", o)) } if self.at(",") { self.bump(); } }
                self.eat(")")?;
                self.eat("=")?;
                let init = self.parse_expr()?;
                self.eat(";")?;
                Ok(Some(Stmt::LetTuple { names, init }))
            }
            Some(T::Kw(k)) if k == "let" => {
                self.bump();
                let mutable = if matches!(self.peek(), Some(T::Kw(m)) if m == "mut") { self.bump(); true } else { false };
                let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("let name, got {:?}", o)) };
                self.eat(":")?;
                let ty = self.parse_type()?;
                self.eat("=")?;
                let init = self.parse_expr()?;
                self.eat(";")?;
                Ok(Some(Stmt::Let { name, mutable, ty, init }))
            }
            Some(T::Kw(k)) if k == "drop" => {
                self.bump(); self.eat("(")?;
                let n = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("drop arg, got {:?}", o)) };
                self.eat(")")?; self.eat(";")?;
                Ok(Some(Stmt::Drop(n)))
            }
            Some(T::Kw(k)) if k == "return" => {
                self.bump(); let e = self.parse_expr()?; self.eat(";")?; Ok(Some(Stmt::Return(e)))
            }
            Some(T::Kw(k)) if k == "yield" => {
                self.bump(); let e = self.parse_expr()?; self.eat(";")?; Ok(Some(Stmt::Yield(e)))
            }
            Some(T::Kw(k)) if k == "print" => {
                self.bump(); self.eat("(")?; let e = self.parse_expr()?; self.eat(")")?; self.eat(";")?;
                Ok(Some(Stmt::Print(e)))
            }
            Some(T::Kw(k)) if k == "if" && matches!(self.t.get(self.i + 1), Some(T::Kw(w)) if w == "let") => {
                // `if let PAT = EXPR { then } else { els }` — desugar to a match expression:
                //   let __ifl = EXPR; match __ifl { PAT => then, _ => els }
                self.bump(); // if
                self.bump(); // let
                let pat = match self.peek().cloned() {
                    Some(T::Id(w)) if w == "Ok" || w == "Err" || w == "Some" => {
                        self.bump(); self.eat("(")?;
                        let n = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("binding, got {:?}", o)) };
                        self.eat(")")?;
                        match w.as_str() { "Ok" => Pat::Ok(n), "Err" => Pat::Err(n), _ => Pat::Some(n) }
                    }
                    Some(T::Id(w)) if w == "None" => { self.bump(); Pat::NoneE }
                    o => return Err(format!("if-let pattern, got {:?}", o)),
                };
                self.eat("=")?;
                let scrut = self.parse_expr()?;
                self.eat("{")?; let then = self.parse_block()?;
                let els = if self.atkw("else") { self.bump(); if self.atkw("if") { return Err("else-if after if-let not supported; use else { if .. }".into()); } self.eat("{")?; self.parse_block()? } else { Vec::new() };
                // Represent then/else as expression blocks so the match yields a value.
                let then_e = Expr::Block(then);
                let els_e = Expr::Block(els);
                let arms = alloc::vec![(pat, None, then_e), (Pat::Wild, None, els_e)];
                Ok(Some(Stmt::Expr(Expr::Match(Box::new(scrut), arms))))
            }
            Some(T::Kw(k)) if k == "if" => {
                self.bump(); let cond = self.parse_expr()?; self.eat("{")?; let then = self.parse_block()?;
                let els = if self.atkw("else") { self.bump(); self.eat("{")?; self.parse_block()? } else { Vec::new() };
                Ok(Some(Stmt::If { cond, then, els }))
            }
            Some(T::Kw(k)) if k == "loop" => {
                // Rust `loop { .. }` — an unconditional loop; exits via `break`. Lowered as
                // `while true { .. }`; `break`/`continue` already target the innermost loop.
                self.bump(); self.eat("{")?; let body = self.parse_block()?;
                Ok(Some(Stmt::While { cond: Expr::Bool(true), body }))
            }
            Some(T::Kw(k)) if k == "match" => {
                // `match expr { .. }` used as a STATEMENT: lower the match expression and discard
                // its value (arm bodies are blocks/exprs). Overflow-safe: wrap in an Expr stmt.
                let m = self.parse_primary()?; // parse_primary already handles `match`
                if self.at(";") { self.bump(); }
                Ok(Some(Stmt::Expr(m)))
            }
            Some(T::Kw(k)) if k == "while" => {
                self.bump(); let cond = self.parse_expr()?; self.eat("{")?; let body = self.parse_block()?;
                Ok(Some(Stmt::While { cond, body }))
            }
            Some(T::Kw(k)) if k == "break" => { self.bump(); self.eat(";")?; Ok(Some(Stmt::Break)) }
            Some(T::Kw(k)) if k == "continue" => { self.bump(); self.eat(";")?; Ok(Some(Stmt::Continue)) }
            Some(T::Kw(k)) if k == "for" => {
                self.bump();
                let var = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("for var, got {:?}", o)) };
                if !matches!(self.bump(), Some(T::Kw(x)) if x == "in") { return Err("expected `in` in for".into()); }
                let first = self.parse_expr()?;
                if self.at("..") {
                    self.bump();
                    let hi = self.parse_expr()?;
                    self.eat("{")?; let body = self.parse_block()?;
                    Ok(Some(Stmt::ForRange { var, lo: first, hi, body }))
                } else {
                    self.eat("{")?; let body = self.parse_block()?;
                    Ok(Some(Stmt::ForIn { var, list: first, body }))
                }
            }
            Some(T::Sym(s)) if s == "{" => {
                self.bump(); let b = self.parse_block()?; Ok(Some(Stmt::Block(b)))
            }
            Some(T::Id(n)) => {
                // `name = expr;` assignment vs a bare expression statement (`xs.push(3);`).
                let next = self.t.get(self.i + 1).cloned();
                let is_assign = matches!(&next, Some(T::Sym(s)) if s == "=");
                let compound_op = match &next { Some(T::Sym(s)) if matches!(s.as_str(), "+="|"-="|"*="|"/="|"%=") => Some(s[..1].to_string()), _ => None };
                if is_assign {
                    self.bump(); self.bump();
                    let e = self.parse_expr()?; self.eat(";")?;
                    Ok(Some(Stmt::Assign(n, e)))
                } else if let Some(op) = compound_op {
                    // `x += e` -> `x = x + e`.
                    self.bump(); self.bump(); // name, op=
                    let e = self.parse_expr()?; self.eat(";")?;
                    let cur = Expr::Var(n.clone());
                    Ok(Some(Stmt::Assign(n, Expr::Bin(op, Box::new(cur), Box::new(e)))))
                } else if matches!(self.t.get(self.i + 1), Some(T::Sym(x)) if x == ".")
                    && matches!(self.t.get(self.i + 2), Some(T::Id(_)))
                    && matches!(self.t.get(self.i + 3), Some(T::Sym(x)) if x == "=") {
                    // `base.field = value;`
                    self.bump(); // base
                    self.bump(); // .
                    let field = match self.bump() { Some(T::Id(f)) => f, o => return Err(format!("field name, got {:?}", o)) };
                    self.bump(); // =
                    let e = self.parse_expr()?; self.eat(";")?;
                    Ok(Some(Stmt::FieldAssign(n, field, e)))
                } else {
                    let e = self.parse_expr()?; self.eat(";")?;
                    Ok(Some(Stmt::Expr(e)))
                }
            }
            Some(_) => { self.bump(); Ok(None) }
            None => Ok(None),
        }
    }

    fn parse_expr(&mut self) -> Result<Expr, String> { self.parse_or() }
    fn parse_or(&mut self) -> Result<Expr, String> { let mut l = self.parse_and()?; while self.at("||") { self.bump(); let r = self.parse_and()?; l = Expr::Bin("||".into(), Box::new(l), Box::new(r)); } Ok(l) }
    fn parse_and(&mut self) -> Result<Expr, String> { let mut l = self.parse_cmp()?; while self.at("&&") { self.bump(); let r = self.parse_cmp()?; l = Expr::Bin("&&".into(), Box::new(l), Box::new(r)); } Ok(l) }
    fn parse_cmp(&mut self) -> Result<Expr, String> {
        let mut l = self.parse_add()?;
        loop { let op = match self.peek() { Some(T::Sym(s)) if matches!(s.as_str(), "=="|"!="|"<"|">"|"<="|">=") => s.clone(), _ => break }; self.bump(); let r = self.parse_add()?; l = Expr::Bin(op, Box::new(l), Box::new(r)); }
        Ok(l)
    }
    fn parse_add(&mut self) -> Result<Expr, String> {
        let mut l = self.parse_mul()?;
        loop { let op = match self.peek() { Some(T::Sym(s)) if s == "+" || s == "-" => s.clone(), _ => break }; self.bump(); let r = self.parse_mul()?; l = Expr::Bin(op, Box::new(l), Box::new(r)); }
        Ok(l)
    }
    fn parse_mul(&mut self) -> Result<Expr, String> {
        let mut l = self.parse_unary()?;
        loop { let op = match self.peek() { Some(T::Sym(s)) if matches!(s.as_str(), "*"|"/"|"%") => s.clone(), _ => break }; self.bump(); let r = self.parse_unary()?; l = Expr::Bin(op, Box::new(l), Box::new(r)); }
        Ok(l)
    }
    fn parse_unary(&mut self) -> Result<Expr, String> {
        if self.at("-") { self.bump(); return Ok(Expr::Neg(Box::new(self.parse_unary()?))); }
        if self.at("&") {
            self.bump();
            let m = if matches!(self.peek(), Some(T::Kw(k)) if k == "mut") { self.bump(); true } else { false };
            let mut path = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("borrow target, got {:?}", o)) };
            // Allow a borrow path of fields (`.f`) and indices (`[i]`): `&a[0]`, `&s.a[2].b`, etc.
            loop {
                if self.at(".") {
                    self.bump();
                    let f = match self.bump() { Some(T::Id(f)) => f, o => return Err(format!("field after `.` in borrow, got {:?}", o)) };
                    path.push('.'); path.push_str(&f);
                } else if self.at("[") {
                    self.bump();
                    // index: a literal integer for splitting; anything else is treated as opaque.
                    let idx = match self.bump() { Some(T::Num(n)) => n.to_string(), _ => return Err("borrow index must be an integer literal".into()) };
                    self.eat("]")?;
                    path.push('['); path.push_str(&idx); path.push(']');
                } else { break; }
            }
            return Ok(if m { Expr::BorrowMut(path) } else { Expr::Borrow(path) });
        }
        if self.at("*") { self.bump(); return Ok(Expr::Deref(Box::new(self.parse_postfix()?))); }
        if matches!(self.peek(), Some(T::Kw(k)) if k == "await") { self.bump(); return Ok(Expr::Await(Box::new(self.parse_postfix()?))); }
        self.parse_postfix()
    }
    /// A primary atom followed by postfix `.method(args)` calls.
    fn parse_postfix(&mut self) -> Result<Expr, String> {
        let mut e = self.parse_primary()?;
        loop {
            if self.at(".") {
                self.bump();
                let m = match self.bump() {
                    Some(T::Id(m)) => m,
                    // `.0` / `.1` / ... — tuple element access (numeric field name).
                    Some(T::Num(n)) => alloc::format!("{}", n),
                    o => return Err(format!("method name, got {:?}", o)),
                };
                if self.at("(") {
                    self.bump();
                    let mut args = Vec::new();
                    while !self.at(")") { args.push(self.parse_expr()?); if self.at(",") { self.bump(); } }
                    self.eat(")")?;
                    e = Expr::Method(Box::new(e), m, args);
                } else {
                    e = Expr::Field(Box::new(e), m); // field access
                }
            } else if self.at("[") {
                self.bump();
                let idx = self.parse_expr()?;
                self.eat("]")?;
                e = Expr::Index(Box::new(e), Box::new(idx));
            } else if self.at("?") {
                self.bump();
                e = Expr::Try(Box::new(e));
            } else { break; }
        }
        Ok(e)
    }
    fn parse_primary(&mut self) -> Result<Expr, String> {
        match self.bump() {
            Some(T::Kw(k)) if k == "match" => {
                let subj = self.parse_expr()?;
                self.eat("{")?;
                let mut arms: Vec<(Pat, Option<Expr>, Expr)> = Vec::new();
                while !self.at("}") {
                    let pat = match self.peek().cloned() {
                        Some(T::Id(w)) if w == "_" => { self.bump(); Pat::Wild }
                        // Result/Option patterns with a bound payload: `Ok(v)`, `Err(e)`, `Some(x)`, `None`.
                        Some(T::Id(w)) if w == "Ok" || w == "Err" || w == "Some" => {
                            self.bump(); self.eat("(")?;
                            let name = match self.bump() { Some(T::Id(n)) => n, o => return Err(format!("binding name, got {:?}", o)) };
                            self.eat(")")?;
                            match w.as_str() { "Ok" => Pat::Ok(name), "Err" => Pat::Err(name), _ => Pat::Some(name) }
                        }
                        Some(T::Id(w)) if w == "None" => { self.bump(); Pat::NoneE }
                        // Enum pattern `E::Variant` / `E::Variant(bind)`.
                        Some(T::Id(w)) if self.enums.contains_key(&w) && matches!(self.t.get(self.i + 1), Some(T::Sym(x)) if x == "::") => {
                            self.bump(); // enum name
                            self.bump(); // ::
                            let vn = match self.bump() { Some(T::Id(v)) => v, o => return Err(format!("enum variant, got {:?}", o)) };
                            let variants = self.enums.get(&w).cloned().unwrap_or_default();
                            let ord = variants.iter().position(|(v, _)| *v == vn).ok_or_else(|| format!("enum `{}` has no variant `{}`", w, vn))? as i64;
                            let mut binds: Vec<String> = Vec::new();
                            if self.at("(") { self.bump(); while !self.at(")") { if let Some(T::Id(bn)) = self.peek().cloned() { self.bump(); binds.push(bn); } if self.at(",") { self.bump(); } } self.eat(")")?; }
                            Pat::Enum(w, ord, binds)
                        }
                        // Binding pattern `name` (Rust) — an identifier followed by `if` or `=>`.
                        Some(T::Id(w)) if !self.enums.contains_key(&w) && (matches!(self.t.get(self.i + 1), Some(T::Kw(x)) if x == "if") || matches!(self.t.get(self.i + 1), Some(T::Sym(x)) if x == "=>")) => {
                            self.bump(); Pat::Bind(w)
                        }
                        _ => Pat::Lit(self.parse_expr()?),
                    };
                    // Optional match guard: `PAT if COND =>`.
                    let guard = if self.atkw("if") { self.bump(); Some(self.parse_expr()?) } else { None };
                    self.eat("=>")?;
                    // An arm body may be a BLOCK (`{ stmts; }`) or an expression.
                    let body = if self.at("{") {
                        self.bump(); let stmts = self.parse_block()?; Expr::Block(stmts)
                    } else if self.atkw("print") {
                        // `print(x)` arm body (statement form) — parse directly; a trailing `,`/`;`
                        // is the arm separator and is consumed by the loop below.
                        self.bump(); self.eat("(")?; let e = self.parse_expr()?; self.eat(")")?;
                        Expr::Block(alloc::vec![Stmt::Print(e)])
                    } else if self.atkw("return") {
                        self.bump(); let e = self.parse_expr()?; self.eat(";")?;
                        Expr::Block(alloc::vec![Stmt::Return(e)])
                    } else { self.parse_expr()? };
                    arms.push((pat, guard, body));
                    if self.at(",") { self.bump(); }
                }
                self.eat("}")?;
                Ok(Expr::Match(Box::new(subj), arms))
            }
            Some(T::Num(n)) => Ok(Expr::Int(n)),
            Some(T::Str(s)) => Ok(Expr::Str(s)),
            Some(T::Kw(k)) if k == "true" => Ok(Expr::Bool(true)),
            Some(T::Kw(k)) if k == "false" => Ok(Expr::Bool(false)),
            Some(T::Id(n)) if n == "Ok" && self.at("(") => {
                self.bump(); let e = self.parse_expr()?; self.eat(")")?; Ok(Expr::Ok(Box::new(e)))
            }
            Some(T::Id(n)) if n == "Err" && self.at("(") => {
                self.bump(); let e = self.parse_expr()?; self.eat(")")?; Ok(Expr::Err(Box::new(e)))
            }
            Some(T::Id(n)) if n == "Some" && self.at("(") => {
                self.bump(); let e = self.parse_expr()?; self.eat(")")?; Ok(Expr::SomeE(Box::new(e)))
            }
            Some(T::Id(n)) if n == "None" && !self.at("(") => Ok(Expr::NoneE),
            Some(T::Id(n)) => {
                // Enum variant `E::Variant` / `E::Variant(args)`.
                if self.at("::") && self.enums.contains_key(&n) {
                    self.bump(); // ::
                    let vn = match self.bump() { Some(T::Id(v)) => v, o => return Err(format!("enum variant, got {:?}", o)) };
                    let variants = self.enums.get(&n).cloned().unwrap_or_default();
                    let ord = variants.iter().position(|(v, _)| *v == vn).ok_or_else(|| format!("enum `{}` has no variant `{}`", n, vn))? as i64;
                    let mut args = Vec::new();
                    if self.at("(") { self.bump(); while !self.at(")") { args.push(self.parse_expr()?); if self.at(",") { self.bump(); } } self.eat(")")?; }
                    return Ok(Expr::EnumLit(n, vn, ord, args));
                }
                if self.at("(") {
                    self.bump(); let mut args = Vec::new();
                    while !self.at(")") { args.push(self.parse_expr()?); if self.at(",") { self.bump(); } }
                    self.eat(")")?; Ok(Expr::Call(n, args))
                } else if self.at("{") && self.structs.contains_key(&n) {
                    self.bump();
                    let mut fields: Vec<(String, Expr)> = Vec::new();
                    let mut base: Option<String> = None;
                    while !self.at("}") {
                        // Struct-update `P { ..other }`: fill remaining fields from `other`.
                        if self.at("..") {
                            self.bump();
                            if let Some(T::Id(b)) = self.bump() { base = Some(b); } else { return Err("struct update base expected after `..`".into()); }
                            if self.at(",") { self.bump(); }
                            continue;
                        }
                        let fname = match self.bump() { Some(T::Id(f)) => f, o => return Err(format!("field name, got {:?}", o)) };
                        self.eat(":")?; let v = self.parse_expr()?;
                        fields.push((fname, v));
                        if self.at(",") { self.bump(); }
                    }
                    self.eat("}")?;
                    if let Some(b) = base {
                        // Expand `P{ a: .., ..base }` -> `P{ a: .., <other fields> = base.<field> }`.
                        let decl = self.structs.get(&n).cloned().unwrap_or_default();
                        let given: alloc::collections::BTreeSet<String> = fields.iter().map(|(f, _)| f.clone()).collect();
                        for (f, _t) in decl {
                            if !given.contains(&f) {
                                let acc = Expr::Field(Box::new(Expr::Var(b.clone())), f.clone());
                                fields.push((f, acc));
                            }
                        }
                    }
                    Ok(Expr::StructLit(n, fields))
                } else { Ok(Expr::Var(n)) }
            }
            Some(T::Sym(s)) if s == "(" => {
                let first = self.parse_expr()?;
                if self.at(",") {
                    let mut items = alloc::vec![first];
                    while self.at(",") { self.bump(); if self.at(")") { break; } items.push(self.parse_expr()?); }
                    self.eat(")")?;
                    Ok(Expr::Tuple(items))
                } else { self.eat(")")?; Ok(first) }
            }
            Some(T::Sym(s)) if s == "[" => {
                let mut items = Vec::new();
                while !self.at("]") { items.push(self.parse_expr()?); if self.at(",") { self.bump(); } }
                self.eat("]")?;
                Ok(Expr::ListLit(items))
            }
            Some(T::Sym(s)) if s == "|" => {
                // `|params| expr`
                let mut params = Vec::new();
                while !self.at("|") {
                    match self.bump() { Some(T::Id(n)) => params.push(n), o => return Err(format!("lambda param, got {:?}", o)) }
                    // optional type annotation `x: T`
                    if self.at(":") { self.bump(); let _ = self.parse_type()?; }
                    if self.at(",") { self.bump(); }
                }
                self.eat("|")?;
                let body = self.parse_expr()?;
                Ok(Expr::Lambda(params, Box::new(body)))
            }
            Some(T::Sym(s)) if s == "{" => {
                let mut items = Vec::new();
                while !self.at("}") {
                    let k = self.parse_expr()?; self.eat(":")?; let v = self.parse_expr()?;
                    items.push((k, v));
                    if self.at(",") { self.bump(); }
                }
                self.eat("}")?;
                Ok(Expr::MapLit(items))
            }
            o => Err(format!("unexpected in expr: {:?}", o)),
        }
    }
}

// ---------------- Ownership / borrow checker ----------------

#[derive(Clone, Copy, PartialEq)]
enum St { Owned, Moved, Dropped }

/// One active borrow: a path within the base variable (`""` = whole var, `"a"` = field `a`, ...)
/// and whether it is mutable. Field paths enable borrow SPLITTING: `&s.a` and `&mut s.b` coexist.
#[derive(Clone, PartialEq)]
struct Loan { path: alloc::string::String, is_mut: bool }

#[derive(Clone)]
struct VarInfo { ty: Ty, mutable: bool, st: St, loans: alloc::vec::Vec<Loan> }

impl VarInfo {
    fn new(ty: Ty, mutable: bool) -> Self { VarInfo { ty, mutable, st: St::Owned, loans: alloc::vec::Vec::new() } }
    /// Does any active loan conflict with a new access at `path`? A loan at an ancestor/descendant
    /// path conflicts; disjoint sibling paths (splitting) do not. Shared loans conflict only with
    /// mutable access; a mutable loan conflicts with everything.
    fn conflicts(&self, path: &str, want_mut: bool) -> Option<Loan> {
        for l in &self.loans {
            if paths_overlap(&l.path, path) && (l.is_mut || want_mut) { return Some(l.clone()); }
        }
        None
    }
}

/// Two field paths overlap if one is a prefix of the other at a `.` boundary (or either is "").
fn paths_overlap(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() { return true; }
    if a == b { return true; }
    // A segment boundary is `.` (field) or `[` (index). `a` overlaps `b` if one is a strict
    // prefix of the other cut at such a boundary; `a[0]` and `a[1]` diverge earlier, so disjoint.
    fn is_boundary(c: u8) -> bool { c == b'.' || c == b'[' }
    let ap = a.len() < b.len() && b.starts_with(a) && b.as_bytes().get(a.len()).map(|c| is_boundary(*c)).unwrap_or(false);
    let bp = b.len() < a.len() && a.starts_with(b) && a.as_bytes().get(b.len()).map(|c| is_boundary(*c)).unwrap_or(false);
    ap || bp
}

/// Split a borrow path "s.a.b" into (base="s", rest="a.b"). A bare "s" yields ("s", "").
/// Canonical loan path: strip a leading `.` (field separator); keep a leading `[` (index segment).
fn norm_path(p: &str) -> alloc::string::String {
    if let Some(rest) = p.strip_prefix('.') { alloc::string::String::from(rest) } else { alloc::string::String::from(p) }
}

/// Flatten an lvalue expression into (base variable, dotted field path prefix). `Var(s)` -> ("s","");
/// `Field(Field(s,a),x)` -> ("s","a.x"). Returns None if the base is not a plain var/field chain.
fn lvalue_base(e: &Expr) -> Option<(alloc::string::String, alloc::string::String)> {
    match e {
        Expr::Var(n) => Some((n.clone(), alloc::string::String::new())),
        Expr::Field(b, f) => {
            let (base, mut path) = lvalue_base(b)?;
            if !path.is_empty() { path.push('.'); }
            path.push_str(f);
            Some((base, path))
        }
        _ => None,
    }
}

fn split_path(p: &str) -> (&str, &str) {
    // Split at the first boundary, keeping the boundary char in the remainder so `field_ty` and
    // `paths_overlap` see the full structure: "s.a" -> ("s", ".a"); "a[0]" -> ("a", "[0]");
    // bare "a" -> ("a", "").
    match p.find(|c| c == '.' || c == '[') { Some(i) => (&p[..i], &p[i..]), None => (p, "") }
}

/// Resolve the type at `path` (dotted field path within a struct type). `""` = the type itself.
fn field_ty<'a>(base: &'a Ty, path: &str, structs: &'a alloc::collections::BTreeMap<String, alloc::vec::Vec<(String, Ty)>>) -> Option<&'a Ty> {
    if path.is_empty() { return Some(base); }
    let mut cur = base;
    // Tokenize into field segments (between `.`) and index segments (`[...]`, ignored for type).
    let mut buf = alloc::string::String::new();
    let mut segs: alloc::vec::Vec<alloc::string::String> = alloc::vec::Vec::new();
    let mut in_index = false;
    for ch in path.chars() {
        match ch {
            '[' => { if !buf.is_empty() { segs.push(core::mem::take(&mut buf)); } in_index = true; }
            ']' => { if in_index { segs.push(alloc::string::String::from("[]")); in_index = false; } }
            '.' => { if !in_index && !buf.is_empty() { segs.push(core::mem::take(&mut buf)); } }
            c => { if !in_index { buf.push(c); } } // index contents (the number) are ignored for type
        }
    }
    if !buf.is_empty() { segs.push(buf); }
    for seg in segs {
        if seg == "[]" {
            // Index: step into the list's element type. A non-list index yields no type info.
            cur = match cur { Ty::List(elem) => elem, _ => return None };
            continue;
        }
        let sn = match cur { Ty::Struct(n) => n, _ => return None };
        let fields = structs.get(sn)?;
        let (_, t) = fields.iter().find(|(n, _)| n == &seg)?;
        cur = t;
    }
    Some(cur)
}

#[derive(Clone, Debug)]
pub struct OwErr(pub String);
impl core::fmt::Display for OwErr { fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result { write!(f, "ownership error: {}", self.0) } }

struct Ck {
    vars: BTreeMap<String, VarInfo>,
    /// Names bound by `let` inside the current function (function-local, stack/owner-owned). A
    /// reference to one of these must NOT escape via `return` (it would dangle: the local is
    /// destroyed at function exit). Parameters are NOT in this set (the caller owns them).
    locals: alloc::collections::BTreeSet<String>,
    sigs: BTreeMap<String, (Vec<Ty>, Ty)>,
    structs: BTreeMap<String, Vec<(String, Ty)>>,
    enums: BTreeMap<String, Vec<(String, Vec<Ty>)>>,
    cur_ret: Ty,
    err: Option<String>,
}
impl Ck {
    fn fail(&mut self, m: String) { if self.err.is_none() { self.err = Some(m); } }

    fn lookup(&mut self, n: &str) -> Option<VarInfo> {
        match self.vars.get(n).cloned() { Some(v) => Some(v), None => { self.fail(format!("unknown variable `{}`", n)); None } }
    }

    /// Use a variable as a *value operand*. Reading a moved/dropped value is an error.
    /// Reading an owned value that is borrowed is fine (shared), but reading mutably-borrowed
    /// owned value is a conflict only for mutation; plain reads are allowed for shared.
    fn use_read(&mut self, n: &str) -> Ty {
        match self.lookup(n) {
            Some(v) => {
                match v.st {
                    St::Moved => self.fail(format!("use of moved value `{}`", n)),
                    St::Dropped => self.fail(format!("use of dropped value `{}`", n)),
                    St::Owned => {}
                }
                // Reading the whole value conflicts with any mutable loan that overlaps the whole var.
                if v.conflicts("", false).is_some() && v.loans.iter().any(|l| l.is_mut && paths_overlap(&l.path, "")) {
                    self.fail(format!("cannot read `{}` while it is mutably borrowed", n));
                }
                v.ty
            }
            None => Ty::Int,
        }
    }

    /// Move a variable out (by-value use of an owned type). Forbidden if borrowed; owned
    /// non-Copy type becomes Moved.
    fn move_out(&mut self, n: &str) {
        if let Some(v) = self.vars.get(n).cloned() {
            if !v.loans.is_empty() { self.fail(format!("cannot move `{}` while it is borrowed", n)); }
            match v.st {
                St::Moved => self.fail(format!("use of moved value `{}`", n)),
                St::Dropped => self.fail(format!("use of dropped value `{}`", n)),
                St::Owned => {}
            }
            if v.ty.is_owned() {
                if let Some(x) = self.vars.get_mut(n) { x.st = St::Moved; }
            }
        }
    }

    fn check_expr(&mut self, e: &Expr) -> Ty {
        match e {
            Expr::Block(stmts) => {
                self.check_stmts(stmts);
                match stmts.last() { Some(Stmt::Expr(e)) => self.check_expr(e), _ => Ty::Int }
            }
            Expr::Match(subj, arms) => {
                let subj_ty = self.check_expr(subj);
                let mut t = Ty::Int;
                for (pat, guard, body) in arms {
                    // Bind payload/binding names FIRST (guards and bodies reference them).
                    let mut bound: alloc::vec::Vec<String> = alloc::vec::Vec::new();
                    match pat {
                        Pat::Lit(pe) => { let _ = self.check_expr(pe); }
                        Pat::Ok(n) | Pat::Some(n) => bound.push(n.clone()),
                        Pat::Err(n) => bound.push(n.clone()),
                        Pat::Enum(_, _, ns) => bound.extend(ns.iter().cloned()),
                        Pat::Bind(n) => bound.push(n.clone()),
                        Pat::NoneE | Pat::Wild => {}
                    }
                    let is_bind = matches!(pat, Pat::Bind(_));
                    for n in bound {
                        let pt = match &subj_ty {
                            Ty::Result(o, _) | Ty::Option(o) => (**o).clone(),
                            Ty::Struct(_) if is_bind => subj_ty.clone(), // `x if ..` binds the whole value
                            _ => Ty::Int,                                // enum/result payload -> int
                        };
                        self.vars.insert(n, VarInfo::new(pt, false));
                    }
                    if let Some(g) = guard { let gt = self.check_expr(g); if gt != Ty::Bool { self.fail("match guard must be bool".into()); } }
                    t = self.check_expr(body);
                }
                t
            }
            Expr::Method(r, m, args) => {
                let recv_ty = self.check_expr(r);
                // map/filter/fold take a lambda: bind its params while checking the body.
                let lam_ix = if matches!(m.as_str(), "map" | "filter" | "fold" | "forEach" | "any" | "all" | "flatMap") {
                    args.iter().position(|a| matches!(a, Expr::Lambda(..)))
                } else { None };
                if let Some(li) = lam_ix {
                    let elem_ty = match &recv_ty { Ty::List(e) => (**e).clone(), _ => Ty::Int };
                    if let Expr::Lambda(params, body) = &args[li] {
                        let saved: Vec<(String, Option<VarInfo>)> = params.iter().map(|p| (p.clone(), self.vars.get(p).cloned())).collect();
                        for p in params { self.vars.insert(p.clone(), VarInfo::new(elem_ty.clone(), false)); }
                        let _ = self.check_expr(body);
                        for (p, old) in saved { match old { Some(v) => { self.vars.insert(p, v); }, None => { self.vars.remove(&p); } } }
                    }
                    for (i, a) in args.iter().enumerate() { if i != li { let _ = self.check_expr(a); } }
                    return match m.as_str() {
                        "map" | "filter" | "flatMap" => Ty::List(Box::new(elem_ty)),
                        "any" | "all" => Ty::Bool,
                        _ => elem_ty,
                    };
                }
                for a in args { let _ = self.check_expr(a); }
                // string methods: upper/lower/trim/replace return str; len/find/get return i64.
                // collection: len/get/push/set are int-returning/void.
                // Result/Option accessors: is* -> bool, unwrap -> payload type, unwrapOr -> payload.
                let recv_ty2 = recv_ty.clone();
                match m.as_str() {
                    "isOk" | "isErr" | "isSome" | "isNone" => return Ty::Bool,
                    "unwrap" | "expect" => return match &recv_ty2 {
                        Ty::Result(o, _) | Ty::Option(o) => (**o).clone(),
                        _ => Ty::Int,
                    },
                    "unwrapOr" | "okOr" | "unwrap_or" => return match &recv_ty2 {
                        Ty::Result(o, _) | Ty::Option(o) => (**o).clone(),
                        _ => Ty::Int,
                    },
                    "to_string" | "to_str" | "toString" => return Ty::Str,
                    _ => {}
                }
                match m.as_str() {
                    // int-returning: length, search, numeric aggregates
                    "len" | "find" | "get" | "push" | "set" | "sum" | "first" | "last"
                    | "min" | "max" | "indexOf" | "index_of" | "count" | "insert" | "put" => Ty::Int,
                    // bool-returning: membership / predicates
                    "contains" | "any" | "all" | "isEmpty" | "is_empty" => Ty::Bool,
                    // list-returning: transforms
                    "reverse" | "reversed" | "sorted" | "enumerate" | "keys" | "values" | "distinct" | "take" | "drop" | "skip" | "zip" | "flatten" | "chunked" | "flatMap" | "windowed" | "zipWith" | "partition" => Ty::List(Box::new(Ty::Int)),
                    "isEmpty" => Ty::Bool,
                    // str-returning: case/trim/replace/join
                    _ => Ty::Str,
                }
            }
            Expr::Await(inner) => {
                let _ = self.check_expr(inner);
                // `await f(args)` yields f's declared return type; default Int.
                if let Expr::Call(name, _) = &**inner { if let Some((_, ret)) = self.sigs.get(name).cloned() { return ret; } }
                Ty::Int
            }
            Expr::Lambda(params, body) => {
                // Bind lambda params as i64 while checking the body (capture-free closures).
                let saved: alloc::vec::Vec<(String, Option<VarInfo>)> = params.iter().map(|p| (p.clone(), self.vars.get(p).cloned())).collect();
                for p in params { self.vars.insert(p.clone(), VarInfo::new(Ty::Int, false)); }
                let _ = self.check_expr(body);
                for (p, old) in saved { match old { Some(v) => { self.vars.insert(p, v); }, None => { self.vars.remove(&p); } } }
                Ty::Int
            }
            Expr::Closure(_) => Ty::Int, // a function handle
            Expr::MapLit(items) => {
                let (mut kt, mut vt) = (Ty::Int, Ty::Int);
                for (k, v) in items { kt = self.check_expr(k); vt = self.check_expr(v); }
                Ty::Map(Box::new(kt), Box::new(vt))
            }
            Expr::ListLit(items) => {
                let elem = if let Some(f) = items.first() { self.check_expr(f) } else { Ty::Int };
                for it in items.iter().skip(1) {
                    let t = self.check_expr(it);
                    if t != elem && !(elem.is_owned() && t.is_owned()) { self.fail(format!("list elements must share a type: `{}` vs `{}`", elem.show(), t.show())); }
                }
                Ty::List(Box::new(elem))
            }
            Expr::Index(coll, idx) => {
                // Path-aware read: reading `<base>[k]` conflicts only with a MUTABLE loan whose path
                // overlaps element `k`. The base may be a plain var or a field chain
                // (`s.a[1]` -> base "s", prefix "a"): the composite path is `a[1]`, so a loan on
                // `a[0]` does NOT conflict (index splitting inside a struct field).
                let idxlit = if let Expr::Int(n) = &**idx { Some(*n) } else { None };
                if let (Some((vn, prefix)), Some(k)) = (lvalue_base(coll), idxlit) {
                    if let Some(v) = self.vars.get(&vn).cloned() {
                        match v.st { St::Moved => self.fail(format!("use of moved value `{}`", vn)), St::Dropped => self.fail(format!("use of dropped value `{}`", vn)), St::Owned => {} }
                        let elem_path = if prefix.is_empty() { alloc::format!("[{}]", k) } else { alloc::format!("{}[{}]", prefix, k) };
                        if v.loans.iter().any(|l| l.is_mut && paths_overlap(&l.path, &elem_path)) {
                            self.fail(format!("cannot read `{}` while it is mutably borrowed", elem_path));
                        }
                        let it = self.check_expr(idx);
                        // Type: resolve through the field prefix then index into it.
                        let ct0 = field_ty(&v.ty, &prefix, &self.structs).cloned().unwrap_or(v.ty.clone());
                        return match ct0 {
                            Ty::List(e) => { if it != Ty::Int { self.fail(format!("list index must be i64, got `{}`", it.show())); } *e }
                            Ty::Map(kk, vv) => { if it != *kk && !(kk.is_owned() && it.is_owned()) { self.fail("map key mismatch".into()); } *vv }
                            other => { self.fail(format!("index on non-list/map `{}`", other.show())); Ty::Int }
                        };
                    }
                }
                let ct = self.check_expr(coll);
                let it = self.check_expr(idx);
                match ct {
                    Ty::List(e) => { if it != Ty::Int { self.fail(format!("list index must be i64, got `{}`", it.show())); } *e }
                    Ty::Map(k, v) => { if it != *k && !(k.is_owned() && it.is_owned()) { self.fail(format!("map key `{}` vs `{}`", it.show(), k.show())); } *v }
                    other => { self.fail(format!("index on non-list/map `{}`", other.show())); Ty::Int }
                }
            }
            Expr::StructLit(name, fields) => {
                let decl = self.structs.get(name).cloned();
                let decl = match decl { Some(d) => d, None => { self.fail(format!("unknown struct `{}`", name)); return Ty::Struct(name.clone()); } };
                for (f, e) in fields { let _ = self.check_expr(e); if !decl.iter().any(|(df, _)| df == f) { self.fail(format!("no field `{}` on struct `{}`", f, name)); } }
                Ty::Struct(name.clone())
            }
            Expr::Field(base, field) => {
                // Path-aware read: a shared loan on a sibling field must not block reading this
                // field (borrow splitting). Handle arbitrary field chains: `s.a.x` -> base "s",
                // path "a.x"; the loan on `a.y` does not conflict.
                if let Some((vn, prefix)) = lvalue_base(base) {
                    if let Some(v) = self.vars.get(&vn).cloned() {
                        match v.st { St::Moved => self.fail(format!("use of moved value `{}`", vn)), St::Dropped => self.fail(format!("use of dropped value `{}`", vn)), St::Owned => {} }
                        let full = if prefix.is_empty() { field.clone() } else { alloc::format!("{}.{}", prefix, field) };
                        if v.loans.iter().any(|l| l.is_mut && paths_overlap(&l.path, &full)) {
                            self.fail(format!("cannot read `{}.{}` while it is mutably borrowed", vn, full));
                        }
                        let ft = field_ty(&v.ty, &full, &self.structs).cloned();
                        return match ft { Some(t) => t, None => Ty::Int };
                    }
                }
                let bt = self.check_expr(base);
                match &bt {
                    Ty::Struct(sname) => {
                        match self.structs.get(sname).and_then(|fs| fs.iter().find(|(f, _)| f == field).map(|(_, t)| t.clone())) {
                            Some(t) => t,
                            None => { self.fail(format!("no field `{}` on `{}`", field, sname)); Ty::Int }
                        }
                    }
                    _ => { self.fail(format!("field access `.{}` on non-struct", field)); Ty::Int }
                }
            }
            Expr::Try(x) => {
                let t = self.check_expr(x);
                match &t {
                    Ty::Result(ok, err) => {
                        // The enclosing function must itself return a Result whose error type admits
                        // (is compatible with) this one, else `?` cannot propagate.
                        match &self.cur_ret {
                            Ty::Result(_, ret_err) => {
                                if !ret_err.is_owned() && !err.is_owned() && **ret_err != **err && ret_err.show() != err.show() {
                                    self.fail(format!("`?` error type `{}` does not match function's `{}`", err.show(), ret_err.show()));
                                }
                            }
                            other => self.fail(format!("cannot use `?` in a function returning `{}` (must return Result)", other.show())),
                        }
                        (**ok).clone()
                    }
                    Ty::Option(ok) => (**ok).clone(),
                    other => { self.fail(format!("`?` needs a Result or Option, got `{}`", other.show())); Ty::Int }
                }
            }
            Expr::Ok(x) => { let t = self.check_expr(x); Ty::Result(Box::new(t), Box::new(Ty::Str)) }
            Expr::Err(x) => { let t = self.check_expr(x); Ty::Result(Box::new(Ty::Int), Box::new(t)) }
            Expr::SomeE(x) => { let t = self.check_expr(x); Ty::Option(Box::new(t)) }
            Expr::NoneE => Ty::Option(Box::new(Ty::Int)),
            Expr::Tuple(items) => Ty::Tuple(items.iter().map(|e| self.check_expr(e)).collect()),
            Expr::EnumLit(ename, vname, _, args) => {
                for a in args { let _ = self.check_expr(a); }
                if let Some(variants) = self.enums.get(ename).cloned() {
                    if let Some((_, tys)) = variants.iter().find(|(v, _)| v == vname) {
                        if tys.len() != args.len() { self.fail(format!("enum variant `{}::{}` expects {} arg(s), got {}", ename, vname, tys.len(), args.len())); }
                    }
                }
                Ty::Struct(ename.clone())
            }
            Expr::Int(_) => Ty::Int,
            Expr::Str(_) => Ty::Str,
            Expr::Bool(_) => Ty::Bool,
            Expr::Var(n) => self.use_read(n),
            Expr::Neg(x) => { let t = self.check_expr(x); if t != Ty::Int { self.fail("neg on non-int".into()); } Ty::Int }
            Expr::Bin(op, a, b) => {
                let ta = self.check_expr(a); let tb = self.check_expr(b);
                match op.as_str() {
                    "+"|"-"|"*"|"/"|"%" => {
                        if op == "+" && ta == Ty::Str && tb == Ty::Str { return Ty::Str; }
                        if ta != Ty::Int || tb != Ty::Int { self.fail(format!("`{}` needs i64 operands, got `{}` and `{}`", op, ta.show(), tb.show())); }
                        Ty::Int
                    }
                    "=="|"!="|"<"|">"|"<="|">=" => { if ta != tb { self.fail(format!("cannot compare `{}` with `{}`", ta.show(), tb.show())); } Ty::Bool }
                    "&&"|"||" => { if ta != Ty::Bool || tb != Ty::Bool { self.fail("bool operands needed".into()); } Ty::Bool }
                    _ => Ty::Int,
                }
            }
            Expr::Call(name, args) => {
                // Cross-domain messaging on the shared EarthVM runtime.
                if name == "send" || name == "recv" {
                    for a in args { let _ = self.check_expr(a); }
                    return Ty::Int;
                }
                // Calling a closure-valued local variable f(args): treat as int-returning.
                if self.vars.contains_key(name) && !self.sigs.contains_key(name) {
                    for a in args { let _ = self.check_expr(a); }
                    return Ty::Int;
                }
                let (ps, ret) = match self.sigs.get(name).cloned() {
                    Some(x) => x,
                    None => { for a in args { let _ = self.check_expr(a); } return Ty::Int; }
                };
                if ps.len() != args.len() { self.fail(format!("`{}` expects {} args, got {}", name, ps.len(), args.len())); }
                for (i, a) in args.iter().enumerate() {
                    // passing an owned value by value MOVES it
                    if let Expr::Var(v) = a {
                        if let Some(pt) = ps.get(i) { if pt.is_owned() { self.move_out(v); } }
                    }
                    let at = self.check_expr(a);
                    if let Some(pt) = ps.get(i) { if at != *pt && !(pt.is_owned() && at.is_owned()) { self.fail(format!("arg {} of `{}`: expected `{}`, got `{}`", i + 1, name, pt.show(), at.show())); } }
                }
                ret
            }
            Expr::Borrow(path) => {
                let (base, fpath) = split_path(path);
                if let Some(v) = self.vars.get(base).cloned() {
                    match v.st { St::Moved => self.fail(format!("cannot borrow moved value `{}`", base)), St::Dropped => self.fail(format!("cannot borrow dropped value `{}`", base)), St::Owned => {} }
                    // Field splitting: conflict only with a MUTABLE loan that overlaps this path.
                    let np = norm_path(fpath);
                    if let Some(l) = v.loans.iter().find(|l| l.is_mut && paths_overlap(&l.path, &np)) {
                        self.fail(format!("cannot shared-borrow `{}`: `{}` is mutably borrowed", path, l.path));
                    }
                    if let Some(x) = self.vars.get_mut(base) { x.loans.push(Loan { path: np, is_mut: false }); }
                    // Reference type: the field's type if a path, else the var's type.
                    let ft = field_ty(&v.ty, fpath, &self.structs).cloned().unwrap_or(v.ty.clone());
                    Ty::Ref(Box::new(ft))
                } else { self.fail(format!("unknown variable `{}`", base)); Ty::Int }
            }
            Expr::BorrowMut(path) => {
                let (base, fpath) = split_path(path);
                if let Some(v) = self.vars.get(base).cloned() {
                    if !v.mutable { self.fail(format!("cannot mutably borrow immutable `{}`", base)); }
                    match v.st { St::Moved => self.fail(format!("cannot borrow moved value `{}`", base)), St::Dropped => self.fail(format!("cannot borrow dropped value `{}`", base)), St::Owned => {} }
                    let np = norm_path(fpath);
                    if let Some(l) = v.loans.iter().find(|l| paths_overlap(&l.path, &np)) {
                        self.fail(format!("cannot mutably borrow `{}`: `{}` is already borrowed", path, l.path));
                    }
                    if let Some(x) = self.vars.get_mut(base) { x.loans.push(Loan { path: np, is_mut: true }); }
                    let ft = field_ty(&v.ty, fpath, &self.structs).cloned().unwrap_or(v.ty.clone());
                    Ty::RefMut(Box::new(ft))
                } else { self.fail(format!("unknown variable `{}`", base)); Ty::Int }
            }
            Expr::Deref(r) => { let t = self.check_expr(r); match t { Ty::Ref(i) | Ty::RefMut(i) => *i, other => { self.fail(format!("cannot deref non-reference `{}`", other.show())); Ty::Int } } }
        }
    }

    fn check_stmts(&mut self, stmts: &[Stmt]) {
        for s in stmts { self.check_stmt(s); if self.err.is_some() { return; } }
    }

    fn check_stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::LetTuple { names, init } => {
                let _ = self.check_expr(init);
                for n in names { self.vars.insert(n.clone(), VarInfo::new(Ty::Int, false)); self.locals.insert(n.clone()); }
            }
            Stmt::Let { name, mutable, ty, init } => {
                let it = self.check_expr(init);
                // move semantics: `let b: str = a` moves a
                if let Expr::Var(src) = init { if it.is_owned() { self.move_out(src); } }
                if it != *ty && !(ty.is_owned() && it.is_owned()) {
                    self.fail(format!("cannot init `{}` of type `{}` with `{}`", name, ty.show(), it.show()));
                }
                self.vars.insert(name.clone(), VarInfo::new(ty.clone(), *mutable));
                self.locals.insert(name.clone());
            }
            Stmt::Assign(name, e) => {
                let t = self.check_expr(e);
                if let Expr::Var(src) = e { if t.is_owned() { self.move_out(src); } }
                match self.vars.get(name).cloned() {
                    Some(v) => {
                        if !v.mutable { self.fail(format!("cannot assign to immutable `{}`", name)); }
                        if !v.loans.is_empty() { self.fail(format!("cannot assign to `{}` while borrowed", name)); }
                        if t != v.ty && !(v.ty.is_owned() && t.is_owned()) { self.fail(format!("cannot assign `{}` to `{}`", t.show(), name)); }
                        if let Some(x) = self.vars.get_mut(name) { x.st = St::Owned; }
                    }
                    None => self.fail(format!("assignment to unknown `{}`", name)),
                }
            }
            Stmt::FieldAssign(base, _field, e) => {
                let _ = self.check_expr(e);
                match self.vars.get(base).cloned() {
                    Some(v) => { if !v.mutable { self.fail(format!("cannot mutate field of immutable `{}`", base)); } }
                    None => self.fail(format!("assignment to unknown `{}`", base)),
                }
            }
            Stmt::Drop(name) => {
                if let Some(v) = self.vars.get(name).cloned() {
                    if !v.loans.is_empty() { self.fail(format!("cannot drop `{}` while borrowed", name)); }
                    match v.st { St::Moved => self.fail(format!("cannot drop moved value `{}`", name)), St::Dropped => self.fail(format!("double drop of `{}`", name)), St::Owned => {} }
                    if let Some(x) = self.vars.get_mut(name) { x.st = St::Dropped; }
                } else { self.fail(format!("drop of unknown `{}`", name)); }
            }
            Stmt::Return(e) => {
                // Dangling-reference check: returning a reference to a function-LOCAL value would
                // outlive the storage (the local dies at function exit). Reject it. Returning a
                // reference to a parameter is fine — the caller owns that storage.
                if let Expr::Borrow(n) | Expr::BorrowMut(n) = e {
                    if self.locals.contains(n) {
                        self.fail(format!("cannot return a reference to local `{}` (it would dangle after the function returns)", n));
                    }
                }
                let t = self.check_expr(e);
                if let Expr::Var(v) = e { if t.is_owned() { self.move_out(v); } }
                if t != self.cur_ret && !(self.cur_ret.is_owned() && t.is_owned()) { self.fail(format!("return `{}` != declared `{}`", t.show(), self.cur_ret.show())); }
            }
            Stmt::Print(e) => { self.check_expr(e); }
            Stmt::If { cond, then, els } => {
                let ct = self.check_expr(cond); if ct != Ty::Bool { self.fail("if cond must be bool".into()); }
                let save = self.vars.clone();
                self.check_stmts(then);
                let after_then = self.vars.clone();
                self.vars = save.clone();
                self.check_stmts(els);
                // conservatively: after the if, a var is Moved if moved on either branch
                let after_else = self.vars.clone();
                self.vars = save;
                for (n, v) in self.vars.clone() {
                    let mt = matches!(after_then.get(&n).map(|x| x.st), Some(St::Moved));
                    let me = matches!(after_else.get(&n).map(|x| x.st), Some(St::Moved));
                    if mt || me { if let Some(x) = self.vars.get_mut(&n) { x.st = St::Moved; } let _ = v; }
                }
            }
            Stmt::While { cond, body } => {
                let ct = self.check_expr(cond); if ct != Ty::Bool { self.fail("while cond must be bool".into()); }
                let save = self.vars.clone();
                self.check_stmts(body);
                // a var moved in the loop might be moved on next iteration
                let after = self.vars.clone();
                self.vars = save;
                for (n, _) in self.vars.clone() { if matches!(after.get(&n).map(|x| x.st), Some(St::Moved)) { if let Some(x) = self.vars.get_mut(&n) { x.st = St::Moved; } } }
            }
            Stmt::Expr(e) => { let _ = self.check_expr(e); }
            Stmt::Yield(e) => { let _ = self.check_expr(e); }
            Stmt::Break | Stmt::Continue => {}
            Stmt::ForIn { var, list, body } => {
                let _lt = self.check_expr(list);
                let prev = self.vars.insert(var.clone(), VarInfo::new(Ty::Int, false));
                self.check_stmts(body);
                match prev { Some(p) => { self.vars.insert(var.clone(), p); }, None => { self.vars.remove(var); } }
            }
            Stmt::ForRange { var, lo, hi, body } => {
                let lt = self.check_expr(lo); let ht = self.check_expr(hi);
                if lt != Ty::Int || ht != Ty::Int { self.fail("for-range bounds must be i64".into()); }
                let prev = self.vars.insert(var.clone(), VarInfo::new(Ty::Int, false));
                self.check_stmts(body);
                match prev { Some(p) => { self.vars.insert(var.clone(), p); }, None => { self.vars.remove(var); } }
            }
            Stmt::Break | Stmt::Continue => {}
            Stmt::Block(body) => {
                let save = self.vars.clone();
                self.check_stmts(body);
                // borrows and let-bindings inside the block end at its close
                let inner = self.vars.clone();
                self.vars = save;
                // but moves of *outer* vars persist
                for (n, v) in self.vars.clone() {
                    if matches!(inner.get(&n).map(|x| x.st), Some(St::Moved)) { if let Some(x) = self.vars.get_mut(&n) { x.st = St::Moved; } }
                    let _ = v;
                }
            }
        }
    }
}

/// Type-check + ownership-check a Graphite program.
pub fn check(src: &str) -> Result<(), OwErr> {
    let mut p = P { t: lex(src).map_err(OwErr)?, i: 0, structs: alloc::collections::BTreeMap::new(), enums: alloc::collections::BTreeMap::new() };
    let funcs = p.parse_program().map_err(OwErr)?;
    let mut sigs = BTreeMap::new();
    for f in &funcs {
        let ret = if f.is_gen { Ty::List(Box::new(Ty::Int)) } else { f.ret.clone() };
        sigs.insert(f.name.clone(), (f.params.iter().map(|(_, t)| t.clone()).collect(), ret));
    }
    for f in &funcs {
        let mut ck = Ck { vars: BTreeMap::new(), locals: alloc::collections::BTreeSet::new(), sigs: sigs.clone(), structs: p.structs.clone(), enums: p.enums.clone(), cur_ret: f.ret.clone(), err: None };
        for (n, t) in &f.params { ck.vars.insert(n.clone(), VarInfo::new(t.clone(), false)); }
        ck.check_stmts(&f.body);
        if let Some(e) = ck.err.take() { return Err(OwErr(format!("in fn `{}`: {}", f.name, e))); }
    }
    Ok(())
}

/// Type+ownership check, then run `main`.
pub fn run(src: &str) -> Result<Vec<String>, String> {
    let prog = lower_ssa(src)?;
    crate::ssa::Interp::run_program(&prog).map_err(|e| format!("{}", e))
}

// ---------------- AOT path: ownership-check → lower to Flint → native ELF ----------------
//
// Graphite targets Rust (systems, compiled). Rather than interpret, we *check* ownership
// (the defining mechanism) and then **lower to the shared Flint backend**, which type-checks
// again and emits a native ELF. So Graphite programs run as compiled machine code, sharing
// the same backend/ELF machinery as Flint/Basalt — not a tree-walking interpreter.

/// Lower a Graphite program (already parsed) to Flint source. `str` maps to `str` (Flint's
/// heap string), `i64`/`bool` are native. Borrows `&x`/`&mut x`/`*r` are erased to `x`/`r`
/// for codegen (ownership was already verified).
fn lower_to_flint(src: &str) -> Result<String, String> {
    fn ty_s(t: &Ty) -> &'static str { match t { Ty::Int => "i64", Ty::Bool => "bool", Ty::Str => "str", Ty::List(_) => "i64", Ty::Map(..) => "i64", Ty::Struct(_) => "i64", Ty::Ref(_) => "i64", Ty::RefMut(_) => "i64", Ty::Result(_, _) => "i64", Ty::Option(_) => "i64", Ty::Tuple(_) => "i64" } }
    fn ex(e: &Expr, out: &mut String) {
        match e {
            Expr::Int(i) => out.push_str(&alloc::format!("{}", i)),
            Expr::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Expr::Str(s) => { out.push('"'); out.push_str(s); out.push('"'); }
            Expr::Var(n) => out.push_str(n),
            Expr::Borrow(n) | Expr::BorrowMut(n) => { let base = split_path(n).0; out.push_str(base); } // erased (borrow -> base value)
            Expr::Match(_, _) => out.push_str("0"), // legacy text path only; SSA lowers it structurally
            Expr::Block(_) => out.push_str("0"), // legacy text path only
            Expr::EnumLit(_, _, _, _) => out.push_str("0"), // legacy text path only
            Expr::Tuple(items) => { out.push('('); for (i, it) in items.iter().enumerate() { if i > 0 { out.push_str(", "); } ex(it, out); } out.push(')'); }
            Expr::Ok(x) => { out.push_str("Ok("); ex(x, out); out.push(')'); }
            Expr::Err(x) => { out.push_str("Err("); ex(x, out); out.push(')'); }
            Expr::SomeE(x) => { out.push_str("Ok("); ex(x, out); out.push(')'); }
            Expr::Try(x) => { ex(x, out); out.push_str(".unwrap()"); } // legacy text path only
            Expr::NoneE => out.push_str("Err(0)"),
            Expr::Deref(r) => ex(r, out),                            // erased
            Expr::Neg(x) => { out.push_str("(0 - "); ex(x, out); out.push(')'); }
            Expr::Bin(op, a, b) => { out.push('('); ex(a, out); out.push(' '); out.push_str(op); out.push(' '); ex(b, out); out.push(')'); }
            // Calls: str compare/len helpers map to Flint builtins; others user fns.
            Expr::Call(name, args) => {
                out.push_str(name); out.push('(');
                for (i, a) in args.iter().enumerate() { if i > 0 { out.push_str(", "); } ex(a, out); }
                out.push(')');
            }
            Expr::ListLit(items) => {
                out.push('[');
                for (i, a) in items.iter().enumerate() { if i > 0 { out.push_str(", "); } ex(a, out); }
                out.push(']');
            }
            Expr::Lambda(_, _) => out.push_str("0"), // lambdas are lowered inline for map/filter
            Expr::Closure(_) => out.push_str("0"),   // lifted closures are not on the Flint path
            Expr::Await(inner) => ex(inner, out),
            Expr::StructLit(_, _) => out.push_str("0"),
            Expr::Field(b, _) => ex(b, out),
            Expr::MapLit(items) => {
                out.push('{');
                for (i, (k, v)) in items.iter().enumerate() { if i > 0 { out.push_str(", "); } ex(k, out); out.push_str(": "); ex(v, out); }
                out.push('}');
            }
            Expr::Index(c, i) => { ex(c, out); out.push('['); ex(i, out); out.push(']'); }
            Expr::Method(r, m, args) => {
                // str methods -> Flint str_* helpers; e.g. s.upper() -> str_upper(s)
                let fname = match m.as_str() {
                    "upper" | "uppercase" => "str_upper", "lower" | "lowercase" => "str_lower",
                    "trim" => "str_trim", "len" => "str_len", "find" => "str_find",
                    "replace" => "str_replace",
                    "starts_with" | "startsWith" => "str_starts_with",
                    "ends_with" | "endsWith" => "str_ends_with",
                    "contains" => "str_contains", other => other,
                };
                out.push_str(fname); out.push('('); ex(r, out);
                for a in args { out.push_str(", "); ex(a, out); }
                out.push(')');
            }
        }
    }
    fn st(s: &Stmt, out: &mut String, ind: usize) {
        let pad: alloc::string::String = core::iter::repeat(' ').take(ind).collect();
        match s {
            Stmt::Let { name, ty, init, .. } => { out.push_str(&pad); out.push_str("let "); out.push_str(name); out.push_str(": "); out.push_str(ty_s(ty)); out.push_str(" = "); ex(init, out); out.push_str(";\n"); }
            Stmt::LetTuple { init, .. } => { let _ = ex; ex(init, out); out.push_str(";\n"); }
            Stmt::Assign(n, e) => { out.push_str(&pad); out.push_str(n); out.push_str(" = "); ex(e, out); out.push_str(";\n"); }
            Stmt::FieldAssign(n, f, e) => { out.push_str(&pad); out.push_str(n); out.push_str("."); out.push_str(f); out.push_str(" = "); ex(e, out); out.push_str(";\n"); }
            Stmt::Drop(_n) => { /* erased: ownership already proven; no explicit free in Flint core */ }
            Stmt::Return(e) => { out.push_str(&pad); out.push_str("return "); ex(e, out); out.push_str(";\n"); }
            // `print(x)` lowers to returning-side-effect: we accumulate into `__out` local
            // (Flint has no print; we expose the last printed value via the exit code guard).
            Stmt::Print(e) => { out.push_str(&pad); out.push_str("__last = "); ex(e, out); out.push_str(";\n"); }
            Stmt::If { cond, then, els } => {
                out.push_str(&pad); out.push_str("if "); ex(cond, out); out.push_str(" {\n");
                for s in then { st(s, out, ind + 2); }
                out.push_str(&pad); out.push('}');
                if !els.is_empty() { out.push_str(" else {\n"); for s in els { st(s, out, ind + 2); } out.push_str(&pad); out.push('}'); }
                out.push('\n');
            }
            Stmt::While { cond, body } => { out.push_str(&pad); out.push_str("while "); ex(cond, out); out.push_str(" {\n"); for s in body { st(s, out, ind + 2); } out.push_str(&pad); out.push_str("}\n"); }
            Stmt::Block(b) => { for s in b { st(s, out, ind); } }
            Stmt::Expr(e) => { out.push_str(&pad); ex(e, out); out.push_str(";\n"); }
            Stmt::Yield(e) => { out.push_str(&pad); out.push_str("__last = "); ex(e, out); out.push_str(";\n"); }
            Stmt::ForRange { .. } | Stmt::ForIn { .. } => { out.push_str(&pad); out.push_str(";\n"); }
            Stmt::Break => { out.push_str(&pad); out.push_str("break;\n"); }
            Stmt::Continue => { out.push_str(&pad); out.push_str("continue;\n"); }
        }
    }
    let mut p = P { t: lex(src)?, i: 0, structs: alloc::collections::BTreeMap::new(), enums: alloc::collections::BTreeMap::new() };
    let funcs = p.parse_program()?;
    let mut out = alloc::string::String::new();
    for f in &funcs {
        out.push_str("fn "); out.push_str(&f.name); out.push('(');
        for (i, (pn, pt)) in f.params.iter().enumerate() { if i > 0 { out.push_str(", "); } out.push_str(pn); out.push_str(": "); out.push_str(ty_s(pt)); }
        out.push_str(") -> i64 {\n");
        out.push_str("  let __last: i64 = 0;\n");
        for s in &f.body { st(s, &mut out, 2); }
        // if the function is main, return the last printed value (so tests can observe it)
        if f.name == "main" { out.push_str("  return __last;\n"); }
        else { out.push_str("  return __last;\n"); }
        out.push_str("}\n");
    }
    Ok(out)
}

/// The AOT entry: ownership-check, then lower to Flint and compile to a native ELF image
/// for `target`. Graphite is a compiled language — there is no interpreter on this path.
pub fn compile(src: &str, target: easy_elf::Target) -> Result<Vec<u8>, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let flint_src = lower_to_flint(src)?;
    crate::compile_source_for(&flint_src, target)
}

/// Expose the lowered Flint text (for debugging / `--ruven-faleth`).
pub fn to_flint(src: &str) -> Result<String, String> {
    check(src).map_err(|e| format!("{}", e))?;
    lower_to_flint(src)
}

// ---------------- Language plugin impl (see src/plugin.rs) ----------------

/// Graphite as a `Language` plugin: Rust-like ownership, **compiled to native ELF**.
pub struct GraphiteLang;

impl crate::plugin::Language for GraphiteLang {
    fn id(&self) -> &'static str { "lang0002" }
    fn runtime(&self) -> crate::plugin::RuntimeSpec {
        // No GC: ownership is discharged at compile time; native codegen.
        crate::plugin::RuntimeSpec { gc: crate::managed::GcPolicy::MarkSweep, kind: crate::plugin::ExecKind::NativeAot }
    }
    fn check(&self, src: &str) -> Result<(), crate::plugin::LangError> {
        check(src).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::Ownership, alloc::format!("{}", e)))
    }
    fn lower_ssa(&self, src: &str) -> Result<crate::ssa::Program, crate::plugin::LangError> {
        lower_ssa(src).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::Lower, e))
    }
    fn lower(&self, src: &str) -> Result<crate::ssa::Program, crate::plugin::LangError> {
        // AOT languages don't run on the shared IR; they go straight to native via compile_aot.
        let _ = src;
        Err(crate::plugin::LangError::new(crate::plugin::Phase::Lower, "ruven is AOT-only (see compile_aot)"))
    }
    fn compile_aot(&self, src: &str, target: easy_elf::Target) -> Result<alloc::vec::Vec<u8>, crate::plugin::LangError> {
        compile(src, target).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::Lower, e))
    }
    fn run_typed(&self, src: &str) -> Result<alloc::vec::Vec<alloc::string::String>, crate::plugin::LangError> {
        run(src).map_err(|e| crate::plugin::LangError::new(crate::plugin::Phase::Runtime, e))
    }
}

pub fn plugin() -> alloc::boxed::Box<dyn crate::plugin::Language> { alloc::boxed::Box::new(GraphiteLang) }

// ---------------- Unified lowering: Graphite -> canonical SSA IR ----------------
//
// Graphite is ownership-checked (check() already rejects use-after-move etc). At runtime its
// values are int/bool/str and `&x` is a *copy* wrapped as a ref (deref unwraps). SSA
// expresses this directly: str is the SSA Str value, `&x` copies, `*r` is identity, `drop`
// is a no-op at IR level (ownership is a static property, not a runtime effect). This
// retires the graphine->Flint-text transpilation for runtime execution.

use crate::ssa::{BinOp, FnBuilder as Sb, Program as SP, ProgramBuilder as SPB, Reg, Ty as STy};

fn g_expr(b: &mut Sb, e: &Expr, fns: &alloc::collections::BTreeMap<String, u16>, vars: &alloc::collections::BTreeMap<String, Reg>) -> Result<Reg, String> {
    Ok(match e {
        Expr::Match(subj, arms) => {
            // Subject evaluated once; FIRST matching arm wins (literal equality or `_` wildcard).
            // Nested if/else: arm[i]'s else branch is arm[i+1]'s test. Result through a ref cell.
            fn build(b: &mut Sb, sv: Reg, out: Reg, arms: &[(Pat, Option<Expr>, Expr)], i: usize,
                     fns: &alloc::collections::BTreeMap<String, u16>,
                     vars: &alloc::collections::BTreeMap<String, Reg>) -> Result<(), String> {
                if i >= arms.len() { return Ok(()); }
                let (pat, guard, body) = &arms[i];
                let body2 = body.clone();
                let vars2 = vars.clone();
                match pat {
                    Pat::Wild => {
                        if let Some(g) = guard {
                            let gv = g_expr(b, g, fns, vars)?;
                            let later = arms.to_vec();
                            let fnsc = fns.clone();
                            b.if_else(gv,
                                |cb| { let v = g_expr(cb, &body2, fns, &vars2).map_err(crate::ssa::SsaError::Msg)?; cb.ref_set(out, v); Ok(()) },
                                |cb| { let vc = vars2.clone(); build(cb, sv, out, &later, i + 1, &fnsc, &vc).map_err(crate::ssa::SsaError::Msg) },
                            ).map_err(|x| format!("{}", x))
                        } else { let v = g_expr(b, &body2, fns, &vars2)?; b.ref_set(out, v); Ok(()) }
                    }
                    Pat::Bind(nm) => {
                        let nm = nm.clone();
                        b.define(&nm, sv);
                        let mut vc = vars2.clone(); vc.insert(nm.clone(), sv);
                        if let Some(g) = guard {
                            let gv = g_expr(b, g, fns, &vc)?;
                            let later = arms.to_vec();
                            let fnsc = fns.clone();
                            b.if_else(gv,
                                |cb| { let v = g_expr(cb, &body2, fns, &vc).map_err(crate::ssa::SsaError::Msg)?; cb.ref_set(out, v); Ok(()) },
                                |cb| { let vcc = vars2.clone(); build(cb, sv, out, &later, i + 1, &fnsc, &vcc).map_err(crate::ssa::SsaError::Msg) },
                            ).map_err(|x| format!("{}", x))
                        } else { let v = g_expr(b, &body2, fns, &vc)?; b.ref_set(out, v); Ok(()) }
                    }
                    Pat::Lit(pe) => {
                        let pv = g_expr(b, pe, fns, vars)?;
                        let mut c = b.bin(BinOp::Eq, sv, pv);
                        if let Some(g) = guard { let gv = g_expr(b, g, fns, vars)?; c = b.bin(BinOp::And, c, gv); }
                        let later = arms.to_vec();
                        let fnsc = fns.clone();
                        b.if_else(c,
                            |cb| { let v = g_expr(cb, &body2, fns, &vars2).map_err(crate::ssa::SsaError::Msg)?; cb.ref_set(out, v); Ok(()) },
                            |cb| { let vc = vars2.clone(); build(cb, sv, out, &later, i + 1, &fnsc, &vc).map_err(crate::ssa::SsaError::Msg) },
                        ).map_err(|x| format!("{}", x))
                    }
                    // Result/Option patterns: test the tag, bind the payload into `vars` for the body.
                    Pat::Ok(nm) | Pat::Err(nm) | Pat::Some(nm) => {
                        let is_ok = b.builtin(crate::ir::B::IsOk, &[sv], STy::Bool);
                        let want_ok = !matches!(pat, Pat::Err(_));
                        let c = if want_ok { is_ok } else { { let t = b.const_bool(true); b.bin(BinOp::Sub, t, is_ok) } };
                        // Ok/Some take the success payload; Err takes the failure payload.
                        let payload = if matches!(pat, Pat::Err(_)) {
                            b.builtin(crate::ir::B::UnwrapErr, &[sv], STy::I64)
                        } else {
                            b.builtin(crate::ir::B::Unwrap, &[sv], STy::I64)
                        };
                        let nm = nm.clone();
                        let later = arms.to_vec();
                        let fnsc = fns.clone();
                        b.if_else(c,
                            |cb| { cb.define(&nm, payload); let mut vc = vars2.clone(); vc.insert(nm.clone(), payload); let v = g_expr(cb, &body2, fns, &vc).map_err(crate::ssa::SsaError::Msg)?; cb.ref_set(out, v); Ok(()) },
                            |cb| { let vc = vars2.clone(); build(cb, sv, out, &later, i + 1, &fnsc, &vc).map_err(crate::ssa::SsaError::Msg) },
                        ).map_err(|x| format!("{}", x))
                    }
                    Pat::NoneE => {
                        let is_ok = b.builtin(crate::ir::B::IsOk, &[sv], STy::Bool);
                        let t = b.const_bool(true); let c = b.bin(BinOp::Sub, t, is_ok);
                        let later = arms.to_vec();
                        let fnsc = fns.clone();
                        b.if_else(c,
                            |cb| { let v = g_expr(cb, &body2, fns, &vars2).map_err(crate::ssa::SsaError::Msg)?; cb.ref_set(out, v); Ok(()) },
                            |cb| { let vc = vars2.clone(); build(cb, sv, out, &later, i + 1, &fnsc, &vc).map_err(crate::ssa::SsaError::Msg) },
                        ).map_err(|x| format!("{}", x))
                    }
                    Pat::Enum(_ename, ord, binds) => {
                        // Match when `sv.__tag == ord`; bind each `sv.p{i}` to binds[i].
                        let tag = b.field_get(sv, "__tag");
                        let ordr = b.const_i64(*ord);
                        let mut c = b.bin(BinOp::Eq, tag, ordr);
                        if let Some(g) = guard { let gv = g_expr(b, g, fns, vars)?; c = b.bin(BinOp::And, c, gv); }
                        let payloads: alloc::vec::Vec<Reg> = binds.iter().enumerate().map(|(i, _)| b.field_get(sv, &alloc::format!("p{}", i))).collect();
                        let bindsc = binds.clone();
                        let later = arms.to_vec();
                        let fnsc = fns.clone();
                        b.if_else(c,
                            |cb| {
                                let mut vc = vars2.clone();
                                for (nm, pr) in bindsc.iter().zip(payloads.iter()) { cb.define(nm, *pr); vc.insert(nm.clone(), *pr); }
                                let v = g_expr(cb, &body2, fns, &vc).map_err(crate::ssa::SsaError::Msg)?; cb.ref_set(out, v); Ok(())
                            },
                            |cb| { let vc = vars2.clone(); build(cb, sv, out, &later, i + 1, &fnsc, &vc).map_err(crate::ssa::SsaError::Msg) },
                        ).map_err(|x| format!("{}", x))
                    }
                }
            }
            let sv = g_expr(b, subj, fns, vars)?;
            let z0 = b.const_i64(0);
            let out = b.ref_new(z0);
            let arms2 = arms.to_vec();
            build(b, sv, out, &arms2, 0, fns, vars)?;
            b.ref_get(out)
        }
        Expr::Int(i) => b.const_i64(*i),
        Expr::Bool(v) => b.const_bool(*v),
        Expr::Str(s) => b.const_str(s),
        Expr::Tuple(items) => {
            let mut regs = alloc::vec::Vec::new();
            for it in items { regs.push(g_expr(b, it, fns, vars)?); }
            b.coll_op(crate::ssa::CollOp::NewList, &regs)
        }
        Expr::ListLit(items) => {
            let mut regs = alloc::vec::Vec::new();
            for it in items { regs.push(g_expr(b, it, fns, vars)?); }
            b.coll_op(crate::ssa::CollOp::NewList, &regs)
        }
        Expr::MapLit(items) => {
            let mut regs = alloc::vec::Vec::new();
            for (k, v) in items { regs.push(g_expr(b, k, fns, vars)?); regs.push(g_expr(b, v, fns, vars)?); }
            b.coll_op(crate::ssa::CollOp::NewDict, &regs)
        }
        Expr::Index(c, i) => {
            let cv = g_expr(b, c, fns, vars)?;
            let iv = g_expr(b, i, fns, vars)?;
            // DictGet faithfully reads dicts, lists and strings alike in the interpreter/native.
            b.coll_op(crate::ssa::CollOp::DictGet, &[cv, iv])
        }
        Expr::Var(n) => b.load(n).or_else(|_| vars.get(n).copied().ok_or_else(|| format!("ruven ssa: undefined `{}`", n)))?,
        Expr::Neg(x) => { let a = g_expr(b, x, fns, vars)?; b.neg(a) }
        Expr::Borrow(path) | Expr::BorrowMut(path) => {
            // Borrows are erased to a value copy at codegen (ownership already checked). The path
            // `&s.a[2].b` is walked: load base, then field_get / index for each segment.
            let base = split_path(path).0;
            let mut reg = *vars.get(base).ok_or_else(|| format!("borrow undefined `{}`", base))?;
            let mut seg = alloc::string::String::new();
            for ch in path.chars().skip(base.len()) {
                match ch {
                    '.' | '[' => { if !seg.is_empty() { reg = b.field_get(reg, &seg); seg.clear(); } }
                    ']' => { if !seg.is_empty() { let iv = b.const_i64(seg.parse::<i64>().unwrap_or(0)); reg = b.coll_op(crate::ssa::CollOp::DictGet, &[reg, iv]); seg.clear(); } }
                    c => seg.push(c),
                }
            }
            if !seg.is_empty() { reg = b.field_get(reg, &seg); }
            reg
        }
        Expr::Deref(r) => g_expr(b, r, fns, vars)?, // *ref = identity (ref is a copy)
        Expr::Bin(op, x, y) => {
            let a = g_expr(b, x, fns, vars)?;
            let c = g_expr(b, y, fns, vars)?;
            let o = match op.as_str() {
                "+" => BinOp::Add, "-" => BinOp::Sub, "*" => BinOp::Mul, "/" => BinOp::Div,
                "%" => BinOp::Mod, "==" => BinOp::Eq, "!=" => BinOp::Ne, "<" => BinOp::Lt,
                ">" => BinOp::Gt, "<=" => BinOp::Le, ">=" => BinOp::Ge, "&&" => BinOp::And, "||" => BinOp::Or,
                o => return Err(format!("ruven ssa: bad op {}", o)),
            };
            b.bin(o, a, c)
        }
        Expr::Lambda(_, _) => return Err("ruven ssa: a lambda is only valid as a map/filter/fold argument".into()),
        Expr::Closure(fi) => b.make_closure(*fi, &[]),
        Expr::EnumLit(_ename, vname, ord, args) => {
            // Represent an enum value as a record: {__tag: ordinal, __variant: name, p0: arg0, ...}.
            let mut regs: alloc::vec::Vec<(String, Reg)> = alloc::vec::Vec::new();
            let tag = b.const_i64(*ord);
            let nm = b.const_str(vname);
            regs.push(("__tag".to_string(), tag));
            regs.push(("__variant".to_string(), nm));
            for (i, a) in args.iter().enumerate() { let r = g_expr(b, a, fns, vars)?; regs.push((alloc::format!("p{}", i), r)); }
            let refs: alloc::vec::Vec<(&str, Reg)> = regs.iter().map(|(k, r)| (k.as_str(), *r)).collect();
            b.new_rec(&refs)
        }
        Expr::StructLit(_name, fields) => {
            // Build an SSA record (name-indexed fields).
            let mut regs: alloc::vec::Vec<(String, Reg)> = alloc::vec::Vec::new();
            for (fname, fe) in fields { let r = g_expr(b, fe, fns, vars)?; regs.push((fname.clone(), r)); }
            let refs: alloc::vec::Vec<(&str, Reg)> = regs.iter().map(|(k, r)| (k.as_str(), *r)).collect();
            b.new_rec(&refs)
        }
        Expr::Field(base, field) => {
            let br = g_expr(b, base, fns, vars)?;
            if let Ok(ix) = field.parse::<i64>() {
                // Tuple element access `t.0` / `t.1` -> list element read.
                let iv = b.const_i64(ix);
                b.coll_op(crate::ssa::CollOp::ListGet, &[br, iv])
            } else { b.field_get(br, field) }
        }
        Expr::Await(inner) => {
            // `await f(args)` -> spawn f(args) as a task, then await its result.
            if let Expr::Call(name, args) = &**inner {
                if let Some(fi) = fns.get(name).copied() {
                    let mut regs = alloc::vec::Vec::new();
                    for a in args { regs.push(g_expr(b, a, fns, vars)?); }
                    let h = b.spawn_task(fi, &regs);
                    return Ok(b.await_task(h));
                }
            }
            g_expr(b, inner, fns, vars)?
        }
        Expr::Ok(x) => { let v = g_expr(b, x, fns, vars)?; b.builtin(crate::ir::B::OkNew, &[v], STy::Unit) }
        Expr::Err(x) => { let v = g_expr(b, x, fns, vars)?; b.builtin(crate::ir::B::ErrNew, &[v], STy::Unit) }
        Expr::Block(stmts) => {
            // Run every statement but a trailing bare expression; the trailing one yields the block
            // value. (If-let desugaring uses this so both arms produce a value.)
            if stmts.is_empty() { b.const_i64(0) } else {
                let (body, last) = stmts.split_at(stmts.len() - 1);
                let mut lv = vars.clone();
                g_stmts(b, body, fns, &mut lv).map_err(|e| format!("{}", e))?;
                match &last[0] {
                    Stmt::Expr(e) => g_expr(b, e, fns, &lv)?,
                    other => { g_stmts(b, alloc::slice::from_ref(other), fns, &mut lv).map_err(|e| format!("{}", e))?; b.const_i64(0) }
                }
            }
        }
        Expr::Try(x) => {
            // `expr?`: if the operand is Err, return it from this fn; else yield the Ok payload.
            let r = g_expr(b, x, fns, vars)?;
            let is_err = b.builtin(crate::ir::B::IsErr, &[r], STy::Bool);
            b.define("__try", r);
            b.if_else(
                is_err,
                |bb| { let rv = bb.load("__try").map_err(|e| crate::ssa::SsaError::Msg(format!("{}", e)))?; bb.ret(rv); Ok(()) },
                |bb| { let rv = bb.load("__try").map_err(|e| crate::ssa::SsaError::Msg(format!("{}", e)))?; let u = bb.builtin(crate::ir::B::Unwrap, &[rv], STy::I64); bb.define("__try", u); Ok(()) },
            ).map_err(|e| format!("{}", e))?;
            b.load("__try").map_err(|e| format!("{}", e))?
        }
        Expr::SomeE(x) => { let v = g_expr(b, x, fns, vars)?; b.builtin(crate::ir::B::OkNew, &[v], STy::Unit) }
        Expr::NoneE => { let v = b.const_null(); b.builtin(crate::ir::B::ErrNew, &[v], STy::Unit) }
        Expr::Method(r, m, args) => { let rv = g_expr(b, r, fns, vars)?; g_method(b, rv, m, args, fns, vars)? },
        Expr::Call(name, args) => {
            let mut regs = alloc::vec::Vec::new();
            for a in args { regs.push(g_expr(b, a, fns, vars)?); }
            if name == "send" {
                let v = regs.get(1).copied().unwrap_or_else(|| b.const_i64(0));
                let to = regs.first().copied().unwrap_or_else(|| b.const_i64(0));
                b.send_msg_to(to, v);
                return Ok(v);
            }
            if name == "recv" { return Ok(b.recv_msg()); }
            // `len(x)` / `str_len(x)` -> the length op (works for str and collections).
            if name == "len" || name == "str_len" {
                let a = regs.first().copied().unwrap_or_else(|| b.const_i64(0));
                return Ok(b.coll_op(crate::ssa::CollOp::Len, &[a]));
            }
            // A callee that is a local variable holds a closure value -> indirect call.
            if let Some(&fv) = vars.get(name) {
                if regs.len() == 1 { return Ok(b.call_ind(fv, regs[0])); }
                if regs.len() >= 2 {
                    // fold extra args by chaining call_ind2/apply where possible; support 2 args.
                    return Ok(b.call_ind2(fv, regs[0], regs[1]));
                }
                return Ok(fv);
            }
            match fns.get(name) {
                Some(fi) if b.gens.contains(fi) => {
                    // Generator call: collect all yields into a list.
                    let fi = *fi;
                    let gen = b.gen_new(fi, &regs);
                    let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                    b.while_loop(
                        |br| { let t = br.const_bool(true); Ok(t) },
                        |br| {
                            let (val, found) = br.gen_step(gen);
                            let zero = br.const_i64(0);
                            let none = br.bin(BinOp::Eq, found, zero);
                            br.if_else(none,
                                |c| { c.break_loop(); Ok(()) },
                                |c| { c.builtin(crate::ir::B::Append, &[acc, val], STy::Unit); Ok(()) })?;
                            Ok(())
                        }).map_err(|e| format!("{}", e))?;
                    acc
                }
                Some(fi) => b.call(*fi, &regs, STy::I64),
                None => b.call_extern(name, &regs, STy::I64),
            }
        }
    })
}

fn g_stmts(b: &mut Sb, stmts: &[Stmt], fns: &alloc::collections::BTreeMap<String, u16>, vars: &mut alloc::collections::BTreeMap<String, Reg>) -> Result<(), crate::ssa::SsaError> {
    macro_rules! gf { ($e:expr) => { g_expr(b, $e, fns, vars).map_err(crate::ssa::SsaError::Msg)? }; }
    for s in stmts {
        match s {
            Stmt::Let { name, init, .. } => { let r = gf!(init); b.define(name, r); vars.insert(name.clone(), r); }
            Stmt::LetTuple { names, init } => {
                let r = gf!(init);
                for (i, nm) in names.iter().enumerate() {
                    let iv = b.const_i64(i as i64);
                    let el = b.coll_op(crate::ssa::CollOp::ListGet, &[r, iv]);
                    b.define(nm, el); vars.insert(nm.clone(), el);
                }
            }
            Stmt::Assign(n, e) => { let r = gf!(e); b.define(n, r); vars.insert(n.clone(), r); }
            Stmt::FieldAssign(base, field, e) => {
                // The struct variable holds a record base pointer directly (not a cell); field_get
                // reads it directly, so field_set writes the same base and we rebind the var.
                let val = gf!(e);
                let rec = b.load(base).map_err(|x| alloc::format!("{}", x))?;
                let nrec = b.field_set(rec, field, val);
                b.define(base, nrec);
                vars.insert(base.clone(), nrec);
            }
            Stmt::Drop(_n) => { /* ownership is static; no runtime effect */ }
            Stmt::Print(e) => { let r = gf!(e); b.print(r); }
            Stmt::Return(e) => { let r = gf!(e); b.ret(r); }
            Stmt::If { cond, then, els } => {
                let c = gf!(cond);
                let then2 = then.clone(); let els2 = els.clone();
                let snap = vars.clone();
                b.if_else(c,
                    |bb| { let mut v = snap.clone(); g_stmts(bb, &then2, fns, &mut v) },
                    |bb| { let mut v = snap.clone(); g_stmts(bb, &els2, fns, &mut v) },
                )?;
            }
            Stmt::While { cond, body } => {
                let cond2 = cond.clone(); let body2 = body.clone();
                let snap = vars.clone();
                b.while_loop(
                    |bb| { let v = snap.clone(); g_expr(bb, &cond2, fns, &v).map_err(crate::ssa::SsaError::Msg) },
                    |bb| { let mut v = snap.clone(); g_stmts(bb, &body2, fns, &mut v) },
                )?;
            }
            Stmt::Block(inner) => { g_stmts(b, inner, fns, vars)?; }
            Stmt::Expr(e) => { let _ = gf!(e); }
            Stmt::Yield(e) => { let r = gf!(e); b.yield_val(r); }
            Stmt::ForRange { var, lo, hi, body } => {
                let lo_r = gf!(lo); let hi_r = gf!(hi);
                let icell = b.ref_new(lo_r);
                let body2 = body.clone(); let var2 = var.clone();
                b.while_loop(
                    |bb| { let i = bb.ref_get(icell); Ok(bb.bin(crate::ssa::BinOp::Lt, i, hi_r)) },
                    |bb| {
                        let i = bb.ref_get(icell);
                        bb.define(&var2, i);
                        let one = bb.const_i64(1); let ni = bb.bin(crate::ssa::BinOp::Add, i, one); bb.ref_set(icell, ni);
                        g_stmts(bb, &body2, fns, vars)
                    })?;
            }
            Stmt::Break => { b.break_loop()?; }
            Stmt::Continue => { b.continue_loop()?; }
            Stmt::ForIn { var, list, body } => {
                let list_r = gf!(list);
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
                        g_stmts(bb, &body2, fns, vars)
                    })?;
            }
        }
    }
    Ok(())
}

/// Lower a Graphite program to the canonical SSA IR.

/// Build a language-independent ABI surface from a Graphite module. Functions named `export_*` are
/// exported (prefix stripped). Graphite's `Ty` maps to the shared `types::Type`; `&T`/`&mut T` are
/// borrowed refs (by pointer). Graphite has no struct declarations in its core, so the TypeEnv is
/// empty (scalar/str/ref signatures produce a valid, cross-language-comparable descriptor).
pub fn abi_surface(src: &str) -> Result<crate::library::AbiSurface, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let mut p = P { t: lex(src)?, i: 0, structs: alloc::collections::BTreeMap::new(), enums: alloc::collections::BTreeMap::new() };
    let funcs = p.parse_program()?;
    let env = crate::types::TypeEnv::new();
    let mut exports = alloc::vec::Vec::new();
    for f in &funcs {
        let Some(abi_name) = f.name.strip_prefix("export_") else { continue };
        let mut params = alloc::vec::Vec::new();
        let mut param_refs = alloc::vec::Vec::new();
        for (pn, pt) in &f.params {
            let (ty, is_ref) = g_ty_to_shared(pt);
            params.push((pn.clone(), ty));
            param_refs.push(is_ref);
        }
        let (ret, ret_ref) = g_ty_to_shared(&f.ret);
        exports.push(crate::library::AbiExport { name: abi_name.to_string(), params, ret, param_refs, ret_ref });
    }
    Ok(crate::library::AbiSurface { exports, types: env })
}

fn g_ty_to_shared(t: &Ty) -> (crate::types::Type, bool) {
    use crate::types::Type as T;
    match t {
        Ty::Int => (T::I64, false),
        Ty::Bool => (T::Bool, false),
        Ty::Str => (T::Str, false),
        Ty::List(e) => (T::List(alloc::boxed::Box::new(g_ty_to_shared(e).0)), false),
        Ty::Map(_, _) => (T::Named("Map".into()), false), // maps cross as an opaque handle
        Ty::Struct(n) => (T::Named(n.clone()), false),
        Ty::Ref(i) => (g_ty_to_shared(i).0, true),
        Ty::RefMut(i) => (g_ty_to_shared(i).0, true),
        Ty::Result(_, _) | Ty::Option(_) | Ty::Tuple(_) => (T::I64, false), // Result/Option/Tuple cross as an i64 handle
    }
}


/// Lift every `let name = |params| body;` closure binding into a top-level function and replace the
/// initializer with `Expr::Closure(func_idx)`. Also rewrite `name(args)` calls to indirect calls via
/// a synthesised `call_closure(name, arg)`. This gives first-class closures (assign/call/pass) for
/// capture-free lambdas. Returns the name->(func_idx, arity) map of closure variables.
fn lift_closures(funcs: &mut alloc::vec::Vec<Func>) -> alloc::collections::BTreeMap<String, (u16, usize)> {
    let mut lifted: alloc::vec::Vec<Func> = alloc::vec::Vec::new();
    let mut clos: alloc::collections::BTreeMap<String, (u16, usize)> = alloc::collections::BTreeMap::new();
    // First pass: within each function body, lift `let f = lambda`.
    let base = funcs.len();
    for f in funcs.iter_mut() {
        let body = core::mem::replace(&mut f.body, alloc::vec::Vec::new());
        let mut newbody = alloc::vec::Vec::new();
        for st in body {
            match st {
                Stmt::Let { name, mutable, ty, init: Expr::Lambda(params, body_expr) } => {
                    let fidx = (base + lifted.len()) as u16;
                    let fparams: alloc::vec::Vec<(String, Ty)> = params.iter().map(|p| (p.clone(), Ty::Int)).collect();
                    let lf = Func { name: alloc::format!("__closure_{}_{}", f.name, name), params: fparams, ret: Ty::Int, body: alloc::vec![Stmt::Return(*body_expr)], is_gen: false, is_async: false };
                    lifted.push(lf);
                    clos.insert(name.clone(), (fidx, params.len()));
                    newbody.push(Stmt::Let { name, mutable, ty, init: Expr::Closure(fidx) });
                }
                other => newbody.push(other),
            }
        }
        f.body = newbody;
    }
    funcs.extend(lifted);
    clos
}


/// Rewrite `recv.method(args)` -> `Type__method(recv, args)` when `recv`'s declared type is a struct
/// that has that method (from an `impl` block, lowered to `Type__method`). Tracks `let x: T` types
/// in a block scope; nested blocks inherit. Purely syntactic (types come from the `let` annotations,
/// which Ruven requires).
fn desugar_methods(funcs: &mut [Func]) {
    use alloc::collections::BTreeMap;
    // Which (type, method) pairs exist as `Type__method` functions.
    let methods: alloc::collections::BTreeSet<(String, String)> = funcs.iter().filter_map(|f| {
        let (t, m) = f.name.split_once("__")?;
        Some((t.to_string(), m.to_string()))
    }).collect();
    if methods.is_empty() { return; }
    for f in funcs.iter_mut() {
        let mut env: BTreeMap<String, Ty> = BTreeMap::new();
        // params are typed
        for (n, t) in &f.params { env.insert(n.clone(), t.clone()); }
        fix_block(&mut f.body, &mut env, &methods);
    }
}

fn fix_block(stmts: &mut [Stmt], env: &mut alloc::collections::BTreeMap<String, Ty>, methods: &alloc::collections::BTreeSet<(String, String)>) {
    for s in stmts.iter_mut() {
        match s {
            Stmt::Let { name, ty, init, .. } => { fix_expr(init, env, methods); env.insert(name.clone(), ty.clone()); }
            Stmt::Assign(_, e) | Stmt::Return(e) | Stmt::Print(e) | Stmt::Expr(e) | Stmt::Yield(e) => fix_expr(e, env, methods),
            Stmt::Expr(e) => fix_expr(e, env, methods),
            Stmt::If { cond, then, els } => { fix_expr(cond, env, methods); let mut e2 = env.clone(); fix_block(then, &mut e2, methods); let mut e3 = env.clone(); fix_block(els, &mut e3, methods); }
            Stmt::While { cond, body } => { fix_expr(cond, env, methods); let mut e = env.clone(); fix_block(body, &mut e, methods); }
            Stmt::ForRange { lo, hi, body, .. } => { fix_expr(lo, env, methods); fix_expr(hi, env, methods); let mut e = env.clone(); fix_block(body, &mut e, methods); }
            Stmt::ForIn { list, body, .. } => { fix_expr(list, env, methods); let mut e = env.clone(); fix_block(body, &mut e, methods); }
            Stmt::Block(b) => { let mut e = env.clone(); fix_block(b, &mut e, methods); }
            _ => {}
        }
    }
}

fn fix_expr(e: &mut Expr, env: &alloc::collections::BTreeMap<String, Ty>, methods: &alloc::collections::BTreeSet<(String, String)>) {
    // Recurse first.
    match e {
        Expr::Method(r, m, args) => {
            fix_expr(r, env, methods);
            for a in args.iter_mut() { fix_expr(a, env, methods); }
            // If recv is a var of a struct type that has this method, rewrite to Type__m(recv, ..).
            if let Expr::Var(v) = &**r {
                if let Some(Ty::Struct(t)) = env.get(v) {
                    if methods.contains(&(t.clone(), m.clone())) {
                        let mut newargs = alloc::vec![Expr::Var(v.clone())];
                        newargs.extend(args.iter().cloned());
                        *e = Expr::Call(alloc::format!("{}__{}", t, m), newargs);
                    }
                }
            }
        }
        Expr::Bin(_, a, b) => { fix_expr(a, env, methods); fix_expr(b, env, methods); }
        Expr::Neg(a) | Expr::Await(a) | Expr::Deref(a) => fix_expr(a, env, methods),
        Expr::Field(b, _) => fix_expr(b, env, methods),
        Expr::Index(a, b) => { fix_expr(a, env, methods); fix_expr(b, env, methods); }
        Expr::Call(_, args) => for a in args.iter_mut() { fix_expr(a, env, methods); },
        Expr::ListLit(xs) => for x in xs.iter_mut() { fix_expr(x, env, methods); },
        Expr::MapLit(kv) => for (k, v) in kv.iter_mut() { fix_expr(k, env, methods); fix_expr(v, env, methods); },
        Expr::StructLit(_, fs) => for (_, v) in fs.iter_mut() { fix_expr(v, env, methods); },
        Expr::Ok(a) | Expr::Err(a) | Expr::SomeE(a) | Expr::Try(a) => fix_expr(a, env, methods),
        _ => {}
    }
}

pub fn lower_ssa(src: &str) -> Result<SP, String> {
    check(src).map_err(|e| format!("{}", e))?;
    let mut p = P { t: lex(src)?, i: 0, structs: alloc::collections::BTreeMap::new(), enums: alloc::collections::BTreeMap::new() };
    let mut funcs = p.parse_program()?;
    // Struct methods (`impl Type { fn m(&self) }`) -> `Type__m(self)` calls.
    desugar_methods(&mut funcs);
    // First-class closures: lift `let f = |x| ..` to a top-level fn; `f(..)` becomes an indirect call.
    let closure_vars = lift_closures(&mut funcs);
    let mut order: alloc::vec::Vec<&Func> = funcs.iter().collect();
    if let Some(pos) = order.iter().position(|f| f.name == "main") { order.swap(0, pos); }
    let mut idx: alloc::collections::BTreeMap<String, u16> = alloc::collections::BTreeMap::new();
    for (i, f) in order.iter().enumerate() { idx.insert(f.name.clone(), i as u16); }
    // Generator function indices: a call to one collects its yields into a list.
    let gens: alloc::collections::BTreeSet<u16> = order.iter().enumerate().filter(|(_, f)| f.is_gen).map(|(i, _)| i as u16).collect();
    let mut pb = SPB::new();
    for f in &order {
        let params: alloc::vec::Vec<(&str, STy)> = f.params.iter().map(|(n, _)| (n.as_str(), STy::I64)).collect();
        let mut b = Sb::new(&f.name, &params);
        b.gens = gens.clone();
        let mut vars: alloc::collections::BTreeMap<String, Reg> = alloc::collections::BTreeMap::new();
        for (i, (n, _)) in f.params.iter().enumerate() { vars.insert(n.clone(), i as Reg); }
        g_stmts(&mut b, &f.body, &idx, &mut vars).map_err(|e| format!("{}", e))?;
        pb.add(b.finish());
    }
    pb.build()
}

/// Ruven method lowering (split from `g_expr`): a block expression whose tail yields `Reg`;
/// early `return Ok/Err` exit this function. `rv` is the already-lowered receiver.
fn g_method(b: &mut Sb, rv: Reg, m: &str, args: &[Expr], fns: &alloc::collections::BTreeMap<String, u16>, vars: &alloc::collections::BTreeMap<String, Reg>) -> Result<Reg, String> {
    let v = {
            
            // map/filter/fold take a lambda: lowered INLINE (no closure machinery) so both the
            // interpreter and native AOT run them. Element binds to the lambda's param in `vars`.
            let lam_ix_l = if matches!(m, "map" | "filter" | "fold" | "forEach" | "any" | "all") {
                args.iter().position(|a| matches!(a, Expr::Lambda(..)))
            } else { None };
            if let Some(li) = lam_ix_l {
                let (params, body) = match &args[li] { Expr::Lambda(p, b2) => (p.clone(), (**b2).clone()), _ => unreachable!() };
                let pname = params.first().cloned().unwrap_or_else(|| "__x".to_string());
                let r2 = rv;
                if m == "fold" {
                    // fold(init, |acc, x| body): second arg is the init value. SHARED engine.
                    let init_ix = if li == 0 { 1 } else { 0 };
                    let init = g_expr(b, args.get(init_ix).ok_or("fold needs an initial value")?, fns, vars)?;
                    let aname = params.first().cloned().unwrap_or_else(|| "__a".to_string());
                    let xname = params.get(1).cloned().unwrap_or_else(|| "__x".to_string());
                    let body2 = body.clone();
                    let inner0 = vars.clone();
                    let an = aname.clone(); let xn = xname.clone();
                    let res = b.emit_fold_with(r2, init, |bb, cur, elem| {
                        let mut inner = inner0.clone();
                        bb.define(&an, cur); bb.define(&xn, elem);
                        inner.insert(an.clone(), cur); inner.insert(xn.clone(), elem);
                        g_expr(bb, &body2, fns, &inner).map_err(crate::ssa::SsaError::Msg)
                    }).map_err(|e| format!("{}", e))?;
                    return Ok(res);
                }
                let body2 = body.clone();
                let inner0 = vars.clone();
                let pn = pname.clone();
                let res = if m == "map" {
                    b.emit_map_with(r2, |bb, elem| {
                        let mut inner = inner0.clone();
                        bb.define(&pn, elem); inner.insert(pn.clone(), elem);
                        g_expr(bb, &body2, fns, &inner).map_err(crate::ssa::SsaError::Msg)
                    }).map_err(|e| format!("{}", e))?
                } else if m == "filter" {
                    b.emit_filter_with(r2, |bb, elem| {
                        let mut inner = inner0.clone();
                        bb.define(&pn, elem); inner.insert(pn.clone(), elem);
                        g_expr(bb, &body2, fns, &inner).map_err(crate::ssa::SsaError::Msg)
                    }, false).map_err(|e| format!("{}", e))?
                } else {
                    // any/all keep their own accumulation semantics (last-element overwrite is a
                    // separate concern); fall through to the original inline loop.
                    let len = b.coll_op(crate::ssa::CollOp::Len, &[r2]);
                    let zero = b.const_i64(0);
                    let icell = b.ref_new(zero);
                    let acc = b.coll_op(crate::ssa::CollOp::NewList, &[]);
                    b.while_loop(
                        |bb| { let i = bb.ref_get(icell); Ok(bb.bin(crate::ssa::BinOp::Lt, i, len)) },
                        |bb| {
                            let i = bb.ref_get(icell);
                            let elem = bb.coll_op(crate::ssa::CollOp::ListGet, &[r2, i]);
                            let mut inner = inner0.clone();
                            bb.define(&pn, elem); inner.insert(pn.clone(), elem);
                            let r3v = g_expr(bb, &body2, fns, &inner).map_err(crate::ssa::SsaError::Msg)?;
                            bb.ref_set(acc, r3v);
                            let one = bb.const_i64(1); let ni = bb.bin(crate::ssa::BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
                        },
                    ).map_err(|e| format!("{}", e))?;
                    return Ok(b.ref_get(acc));
                };
                return Ok(res);
            }
            // partition(|x| pred) -> [matches, nonMatches] (a 2-element list of lists).
            // associateBy(|x| key) -> map(key -> elem). Inline lambda.
            if let Some(v) = g_assoc(b, rv, m, args, fns, vars)? { return Ok(v); }
            if let Some(v) = g_partition(b, rv, m, args, fns, vars)? { return Ok(v); }
            // zipWith(other, |a, b| ..) -> [f(a_i, b_i)] up to the shorter length. Inline lambda.
            if let Some(v) = g_zipwith(b, rv, m, args, fns, vars)? { return Ok(v); }
            let mut aregs = alloc::vec::Vec::new();
            for a in args { if matches!(a, Expr::Lambda(..)) { continue; } aregs.push(g_expr(b, a, fns, vars)?); }
            use crate::ir::B;
            match m {
                // Result/Option accessors (shared SSA builtins).
                "isOk" => b.builtin(B::IsOk, &[rv], STy::Bool),
                "isErr" => b.builtin(B::IsErr, &[rv], STy::Bool),
                "isSome" => b.builtin(B::IsOk, &[rv], STy::Bool),
                "isNone" => b.builtin(B::IsErr, &[rv], STy::Bool),
                "unwrap" | "expect" => b.builtin(B::Unwrap, &[rv], STy::I64),
                "unwrapOr" | "okOr" | "unwrap_or" => b.builtin(B::UnwrapOr, &[rv, aregs[0]], STy::I64),
                // int/value -> string (Rust `to_string`); shared B::Str builtin.
                "to_string" | "to_str" | "toString" => b.builtin(B::Str, &[rv], STy::Str),
                "len" => b.coll_op(crate::ssa::CollOp::Len, &[rv]),
                "get" => b.coll_op(crate::ssa::CollOp::DictGet, &[rv, aregs[0]]),
                "insert" | "put" => { b.coll_op(crate::ssa::CollOp::DictSet, &[rv, aregs[0], aregs[1]]); rv }
                "keys" => b.builtin(B::Keys, &[rv], STy::Unit),
                "values" => b.builtin(B::Values, &[rv], STy::Unit),
                "push" => { b.builtin(B::Append, &[rv, aregs[0]], STy::Unit); rv }
                "first" => { let z = b.const_i64(0); b.coll_op(crate::ssa::CollOp::ListGet, &[rv, z]) }
                "last" => { let ln = b.coll_op(crate::ssa::CollOp::Len, &[rv]); let one = b.const_i64(1); let ix = b.bin(crate::ssa::BinOp::Sub, ln, one); b.coll_op(crate::ssa::CollOp::ListGet, &[rv, ix]) }
                "sum" => b.builtin(B::Sum, &[rv], STy::I64),
                "min" => b.builtin(B::MinList, &[rv], STy::I64),
                "max" => b.builtin(B::MaxList, &[rv], STy::I64),
                "count" => { if aregs.is_empty() { b.coll_op(crate::ssa::CollOp::Len, &[rv]) } else { b.builtin(B::Count, &[rv, aregs[0]], STy::I64) } }
                "contains" => b.builtin(B::Contains, &[rv, aregs[0]], STy::Bool),
                "indexOf" | "index_of" => b.builtin(B::IndexOf, &[rv, aregs[0]], STy::I64),
                "any" => b.builtin(B::Any, &[rv], STy::Bool),
                "all" => b.builtin(B::All, &[rv], STy::Bool),
                "reverse" | "reversed" => b.builtin(B::Reversed, &[rv], STy::Unit),
                "sorted" => b.builtin(B::Sorted, &[rv], STy::Unit),
                "enumerate" => b.builtin(B::Enumerate, &[rv], STy::Unit),
                "distinct" => b.emit_distinct(rv).map_err(|e| format!("{}", e))?,
                "flatten" => {
                    // [[T]] -> [T]: concatenate each inner list.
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
                    // [[T]]: consecutive groups of `n` elements; a final short chunk is kept.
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
                                |c| {
                                    let j = c.ref_get(jcell);
                                    let inrange = c.bin(crate::ssa::BinOp::Lt, j, n);
                                    let idx = c.bin(crate::ssa::BinOp::Add, i, j);
                                    let inb = c.bin(crate::ssa::BinOp::Lt, idx, len);
                                    Ok(c.bin(crate::ssa::BinOp::And, inrange, inb))
                                },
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
                    // flatMap(|x| [..]) — map each element to a list, then concatenate.
                    if let Some(li) = args.iter().position(|a| matches!(a, Expr::Lambda(..))) {
                        let (params, body) = match &args[li] { Expr::Lambda(p, b2) => (p.clone(), (**b2).clone()), _ => unreachable!() };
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
                                let r2 = g_expr(bb, &body2, fns, &inner).map_err(crate::ssa::SsaError::Msg)?;
                                // concat: append each element of r2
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
                        return Ok(acc);
                    }
                    return Err("ruven: flatMap needs a lambda".into());
                }
                "windowed" => {
                    // [[T]]: sliding windows of size n (step 1).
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
                "take" | "drop" | "skip" => {
                    let n = aregs[0];
                    let len = b.coll_op(crate::ssa::CollOp::Len, &[rv]);
                    let is_take = m == "take";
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
                "zip" => b.builtin(B::Zip, &[rv, aregs[0]], STy::Unit),
                "isEmpty" | "is_empty" => { let ln = b.coll_op(crate::ssa::CollOp::Len, &[rv]); let z = b.const_i64(0); b.bin(crate::ssa::BinOp::Eq, ln, z) }
                "join" => b.builtin(B::Join, &[aregs[0], rv], STy::Str),
                "keys" => b.builtin(B::Keys, &[rv], STy::Unit),
                "values" => b.builtin(B::Values, &[rv], STy::Unit),
                "upper" | "uppercase" => b.builtin(B::Upper, &[rv], STy::Str),
                "lower" | "lowercase" => b.builtin(B::Lower, &[rv], STy::Str),
                "trim" => b.builtin(B::Strip, &[rv], STy::Str),
                "find" => b.builtin(B::Find, &[rv, aregs[0]], STy::I64),
                "starts_with" | "startsWith" => b.builtin(B::StartsWith, &[rv, aregs[0]], STy::Bool),
                "ends_with" | "endsWith" => b.builtin(B::EndsWith, &[rv, aregs[0]], STy::Bool),
                "contains" => b.builtin(B::Contains, &[rv, aregs[0]], STy::Bool),
                "replace" => b.builtin(B::Replace, &[rv, aregs[0], aregs[1]], STy::Str),
                "split" => b.builtin(B::Split, &[rv, aregs[0]], STy::Unit),
                other => return Err(format!("ruven: unknown method `{}`", other)),
            }
        
    };
    Ok(v)
}

/// A g_method branch (split out); returns None if not applicable.
fn g_assoc(b: &mut Sb, rv: Reg, m: &str, args: &[Expr], fns: &alloc::collections::BTreeMap<String, u16>, vars: &alloc::collections::BTreeMap<String, Reg>) -> Result<Option<Reg>, String> {
            if m == "associateBy" || m == "associateWith" || m == "groupBy" {
                if let Some(li) = args.iter().position(|a| matches!(a, Expr::Lambda(..))) {
                    let (params, body) = match &args[li] { Expr::Lambda(p, b2) => (p.clone(), (**b2).clone()), _ => unreachable!() };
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
                            bb.define(&pn, elem); inner.insert(pn.clone(), elem);
                            let r2 = g_expr(bb, &body2, fns, &inner).map_err(crate::ssa::SsaError::Msg)?;
                            if mm == "groupBy" {
                                // key = body; value = list of elements sharing the key
                                let fresh = bb.coll_op(crate::ssa::CollOp::NewList, &[]);
                                let grp = bb.coll_op(crate::ssa::CollOp::DictGetOr, &[map, r2, fresh]);
                                bb.builtin(crate::ir::B::Append, &[grp, elem], STy::Unit);
                                bb.coll_op(crate::ssa::CollOp::DictSet, &[map, r2, grp]);
                            } else if mm == "associateWith" {
                                // key = elem; value = body
                                bb.coll_op(crate::ssa::CollOp::DictSet, &[map, elem, r2]);
                            } else {
                                // associateBy: key = body; value = elem
                                bb.coll_op(crate::ssa::CollOp::DictSet, &[map, r2, elem]);
                            }
                            let one = bb.const_i64(1); let ni = bb.bin(crate::ssa::BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
                        },
                    ).map_err(|e| format!("{}", e))?;
                    return Ok(Some(map));
                }
                return Err("ruven: associateBy/groupBy/associateWith need a lambda".into());
            }
    Ok(None)
}

/// A g_method branch (split out); returns None if not applicable.
fn g_partition(b: &mut Sb, rv: Reg, m: &str, args: &[Expr], fns: &alloc::collections::BTreeMap<String, u16>, vars: &alloc::collections::BTreeMap<String, Reg>) -> Result<Option<Reg>, String> {
            if m == "partition" {
                if let Some(li) = args.iter().position(|a| matches!(a, Expr::Lambda(..))) {
                    let (params, body) = match &args[li] { Expr::Lambda(p, b2) => (p.clone(), (**b2).clone()), _ => unreachable!() };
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
                            inner.insert(pn.clone(), elem);
                            let res = g_expr(bb, &body2, fns, &inner).map_err(crate::ssa::SsaError::Msg)?;
                            bb.if_else(res,
                                |c| { c.builtin(crate::ir::B::Append, &[yes, elem], STy::Unit); Ok(()) },
                                |c| { c.builtin(crate::ir::B::Append, &[no, elem], STy::Unit); Ok(()) })?;
                            let one = bb.const_i64(1); let ni = bb.bin(crate::ssa::BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
                        },
                    ).map_err(|e| format!("{}", e))?;
                    let out = b.coll_op(crate::ssa::CollOp::NewList, &[yes, no]);
                    return Ok(Some(out));
                }
                return Err("ruven: partition needs a lambda".into());
            }
    Ok(None)
}

/// A g_method branch (split out); returns None if not applicable.
fn g_zipwith(b: &mut Sb, rv: Reg, m: &str, args: &[Expr], fns: &alloc::collections::BTreeMap<String, u16>, vars: &alloc::collections::BTreeMap<String, Reg>) -> Result<Option<Reg>, String> {
            if m == "zipWith" {
                if let Some(li) = args.iter().position(|a| matches!(a, Expr::Lambda(..))) {
                    let (params, body) = match &args[li] { Expr::Lambda(p, b2) => (p.clone(), (**b2).clone()), _ => unreachable!() };
                    let other_ix = if li == 0 { 1 } else { 0 };
                    let other = g_expr(b, args.get(other_ix).ok_or("zipWith needs another list")?, fns, vars)?;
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
                            inner.insert(pa.clone(), ea); inner.insert(pb.clone(), eb);
                            let res = g_expr(bb, &body2, fns, &inner).map_err(crate::ssa::SsaError::Msg)?;
                            bb.builtin(crate::ir::B::Append, &[acc, res], STy::Unit);
                            let one = bb.const_i64(1); let ni = bb.bin(crate::ssa::BinOp::Add, i, one); bb.ref_set(icell, ni); Ok(())
                        },
                    ).map_err(|e| format!("{}", e))?;
                    return Ok(Some(acc));
                }
                return Err("ruven: zipWith needs a lambda".into());
            }
    Ok(None)
}
