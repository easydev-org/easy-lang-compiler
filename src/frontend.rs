//! Flint frontend (M1 subset) — variables, assignment, `if`/`while`, `return`,
//! comparisons, and function calls.
//!
//! Grammar (M1):
//!   program := item*
//!   item    := "fn" ident "(" params? ")" ("->" type)? block
//!   block   := "{" stmt* "}"
//!   stmt    := "let" ident (":" type)? "=" expr ";"
//!            | ident "=" expr ";"
//!            | "if" expr block ("else" block)?
//!            | "while" expr block
//!            | "return" expr? ";"
//!            | expr ";"
//!   expr    := cmp
//!   cmp     := add (("=="|"!="|"<"|">"|"<="|">=") add)?
//!   add     := mul (("+"|"-") mul)*
//!   mul     := unary (("*"|"/"|"%") unary)*
//!   unary   := "-" unary | primary
//!   primary := int | "true" | "false" | ident "(" args? ")" | ident | "(" expr ")"
//!
//! Types are i64/bool for M1; richer types follow. This module is language-only
//! (the backend and ELF writer are unchanged).

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use alloc::collections::BTreeMap;

#[derive(Clone)]
pub struct Program {
    pub funcs: Vec<Func>,
    /// struct declarations: name -> ordered (field, type-name) where type-name is
    /// "i64"/"bool"/"<Struct>" or "ref <T>" resolved later.
    pub structs: Vec<StructDecl>,
    pub entry_off: u64,
}

#[derive(Clone, Debug)]
pub struct StructDecl {
    pub name: String,
    /// Generic type parameters (`struct Page<T>` -> ["T"]). Empty = non-generic.
    pub params: Vec<String>,
    pub fields: Vec<(String, String)>, // (field, type text like "i64","ref Vec","Pair")
}

fn block_has_yield(b: &Block) -> bool { b.stmts.iter().any(stmt_has_yield_f) }
fn stmt_has_yield_f(s: &Stmt) -> bool {
    match s {
        Stmt::Yield(_) => true,
        Stmt::If { then, els, .. } => block_has_yield(then) || els.as_ref().map(block_has_yield).unwrap_or(false),
        Stmt::While { body, .. } => block_has_yield(body),
        Stmt::Switch { arms, .. } => arms.iter().any(|a| block_has_yield(&a.body)),
        _ => false,
    }
}

#[derive(Clone)]
pub struct Func {
    pub name: String,
    /// (param name, type text) — type text like "i64", "ref Vec".
    pub params: Vec<(String, String)>,
    /// declared return type text ("i64" default, "ref T", "Struct", "[T; N]").
    pub ret_ty: String,
    /// generic type parameters (`fn f<T>(x: T)` -> ["T"]). Empty = non-generic.
    pub type_params: Vec<String>,
    pub body: Block,
    /// True if this function contains a `yield` (a generator).
    pub is_gen: bool,
    /// True if this function is declared `async fn`.
    pub is_async: bool,
    /// `export fn` — part of the library's typed-ABI surface (linkable by other
    /// easy languages with zero marshalling).
    pub is_export: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub stmts: Vec<Stmt>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Stmt {
    Let { name: String, ty: Option<String>, init: Expr },
    /// `let name: Type;` — declared local (struct slots zero-initialized; scalars 0).
    LetDecl { name: String, ty: String },
    Assign { name: String, value: Expr },
    /// `base.field = value;` (base may be a ref; auto-deref)
    FieldAssign { base: Expr, field: String, value: Expr },
    /// `base[idx] = value;`
    IndexAssign { base: Expr, idx: Expr, value: Expr },
    If { cond: Expr, then: Block, els: Option<Block> },
    While { cond: Expr, body: Block },
    Return(Option<Expr>),
    /// `yield e;` — suspend the enclosing generator, producing `e`.
    Yield(Expr),
    Expr(Expr),
    /// `defer <stmt>;` — runs at block exit and on return (LIFO).
    Defer(alloc::boxed::Box<Stmt>),
    /// A nested block statement `{ ... }`.
    Block(Block),
    /// `break;` / `continue;` inside a loop.
    Break,
    Continue,
    /// `switch v { case k {..} case a..=b {..} case a..b {..} default {..} }`
    Switch { subject: Expr, arms: Vec<SwitchArm> },
    /// `for i in a..b { .. }` (exclusive) / `for i in a..=b { .. }` (inclusive).
    For { var: String, start: Expr, end: Expr, inclusive: bool, body: Block },
    /// `for x in list { body }` — iterate list elements.
    ForIn { var: String, list: Expr, body: Block },
    /// `import name;` — bring another module (same language) into scope.
    Import { name: String },
}

#[derive(Clone, Debug, PartialEq)]
pub struct SwitchArm {
    /// `None` = default arm.
    pub pat: Option<SwitchPat>,
    pub body: Block,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SwitchPat {
    One(Expr),
    /// `a..b` / `a..=b`
    Range { lo: Expr, hi: Expr, inclusive: bool },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Int(i64),
    Bool(bool),
    /// A string literal `"..."` (Faleth string).
    Str(String),
    Var(String),
    Call { name: String, args: Vec<Expr> },
    Binary { op: BinOp, lhs: alloc::boxed::Box<Expr>, rhs: alloc::boxed::Box<Expr> },
    Unary { neg: bool, e: alloc::boxed::Box<Expr> },
    /// `base.field` — auto-deref if base is a ref.
    Field { base: alloc::boxed::Box<Expr>, field: String },
    /// `&expr` — explicit address-of (usually inserted automatically).
    AddrOf(alloc::boxed::Box<Expr>),
    /// `base[i]` — indexing (base is an array local or ref-to-array).
    Index { base: alloc::boxed::Box<Expr>, idx: alloc::boxed::Box<Expr> },
    /// `module.func(args)` — a call into an imported module (module is a language-
    /// neutral IR module; this is the surface form shared by the whole family).
    PathCall { module: String, func: String, args: Vec<Expr> },
    /// `[a, b, c]` — a list literal (dynamic length, heap list like every other language).
    ArrayLit(Vec<Expr>),
    /// `recv.method(args)` — collection/string methods (shared SSA builtins).
    Method { recv: alloc::boxed::Box<Expr>, name: String, args: Vec<Expr> },
    /// `|x| expr` / `|a, x| expr` — an inline lambda for map/filter/fold.
    Lambda(Vec<String>, alloc::boxed::Box<Expr>),
    /// A lambda lifted to a top-level function (first-class closure value); holds its index.
    Closure(u16),
    /// `{k: v, ...}` — a map literal (in expression position).
    MapLit(Vec<(Expr, Expr)>),
    /// `await expr` — spawn an async call as a task and await its result.
    Await(alloc::boxed::Box<Expr>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp { Add, Sub, Mul, Div, Rem, Eq, Ne, Lt, Gt, Le, Ge, BitAnd, BitOr, BitXor, Shl, Shr }

// ---------------- lexer ----------------
#[derive(Clone, PartialEq, Debug)]
enum Tok {
    Fn, Let, If, Else, While, Return, Yield, Async, Await, True, False, Struct, Ref, Export, Defer,
    Switch, Case, Default, For, Break, Continue, As, Import, Const, Enum,
    Ident(String), Int(i64), Str(String),
    LParen, RParen, LBrace, RBrace, LBracket, RBracket, Semi, Comma, Colon, Arrow,
    Plus, Minus, Star, Slash, Percent, Assign, Dot, Amp, Pipe, Caret, Shl, Shr,
    EqEq, Ne, Lt, Gt, Le, Ge,
    DotDot, DotDotEq,
}

fn lex(src: &str) -> Result<Vec<Tok>, String> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    while i < b.len() {
        let c = b[i];
        match c {
            b' ' | b'\t' | b'\n' | b'\r' => i += 1,
            b'/' if i + 1 < b.len() && b[i + 1] == b'/' => { while i < b.len() && b[i] != b'\n' { i += 1; } }
            b'(' => { out.push(Tok::LParen); i += 1; }
            b')' => { out.push(Tok::RParen); i += 1; }
            b'{' => { out.push(Tok::LBrace); i += 1; }
            b'[' => { out.push(Tok::LBracket); i += 1; }
            b']' => { out.push(Tok::RBracket); i += 1; }
            b'}' => { out.push(Tok::RBrace); i += 1; }
            b';' => { out.push(Tok::Semi); i += 1; }
            b',' => { out.push(Tok::Comma); i += 1; }
            b':' => { out.push(Tok::Colon); i += 1; }
            b'+' => { out.push(Tok::Plus); i += 1; }
            b'*' => { out.push(Tok::Star); i += 1; }
            b'%' => { out.push(Tok::Percent); i += 1; }
            b'.' if i + 2 < b.len() && b[i + 1] == b'.' && b[i + 2] == b'=' => { out.push(Tok::DotDotEq); i += 3; }
            b'.' if i + 1 < b.len() && b[i + 1] == b'.' => { out.push(Tok::DotDot); i += 2; }
            b'.' => { out.push(Tok::Dot); i += 1; }
            b'&' => { out.push(Tok::Amp); i += 1; }
            b'|' => { out.push(Tok::Pipe); i += 1; }
            b'^' => { out.push(Tok::Caret); i += 1; }
            b'<' if i + 1 < b.len() && b[i + 1] == b'<' => { out.push(Tok::Shl); i += 2; }
            b'-' if i + 1 < b.len() && b[i + 1] == b'>' => { out.push(Tok::Arrow); i += 2; }
            b'-' => { out.push(Tok::Minus); i += 1; }
            b'/' => { out.push(Tok::Slash); i += 1; }
            b'=' if i + 1 < b.len() && b[i + 1] == b'=' => { out.push(Tok::EqEq); i += 2; }
            b'=' => { out.push(Tok::Assign); i += 1; }
            b'!' if i + 1 < b.len() && b[i + 1] == b'=' => { out.push(Tok::Ne); i += 2; }
            b'<' if i + 1 < b.len() && b[i + 1] == b'=' => { out.push(Tok::Le); i += 2; }
            b'>' if i + 1 < b.len() && b[i + 1] == b'=' => { out.push(Tok::Ge); i += 2; }
            b'<' => { out.push(Tok::Lt); i += 1; }
            b'>' => { out.push(Tok::Gt); i += 1; }
            b'"' => {
                i += 1;
                let mut buf = alloc::string::String::new();
                while i < b.len() && b[i] != b'"' {
                    if b[i] == b'\\' && i + 1 < b.len() {
                        i += 1;
                        let esc = match b[i] { b'n' => '\n', b't' => '\t', b'r' => '\r', b'"' => '"', b'\\' => '\\', other => other as char };
                        buf.push(esc);
                    } else { buf.push(b[i] as char); }
                    i += 1;
                }
                if i >= b.len() { return Err("faleth: unterminated string literal".to_string()); }
                i += 1;
                out.push(Tok::Str(buf));
            }
            b'0'..=b'9' => {
                let s = i;
                while i < b.len() && b[i].is_ascii_digit() { i += 1; }
                out.push(Tok::Int(core::str::from_utf8(&b[s..i]).unwrap().parse().map_err(|_| "faleth: bad int".to_string())?));
            }
            b'a'..=b'z' | b'A'..=b'Z' | b'_' => {
                let s = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1; }
                let w = core::str::from_utf8(&b[s..i]).unwrap();
                out.push(match w {
                    "export" => Tok::Export, "defer" => Tok::Defer, "fn" => Tok::Fn, "let" => Tok::Let, "var" => Tok::Let, "if" => Tok::If, "else" => Tok::Else,
                    "while" => Tok::While, "return" => Tok::Return, "yield" => Tok::Yield, "async" => Tok::Async, "await" => Tok::Await,
                    "switch" => Tok::Switch, "case" => Tok::Case, "default" => Tok::Default,
                    "for" => Tok::For, "break" => Tok::Break, "continue" => Tok::Continue,
                    "as" => Tok::As, "import" => Tok::Import, "const" => Tok::Const, "enum" => Tok::Enum,
                    "true" => Tok::True, "false" => Tok::False,
                    "struct" => Tok::Struct, "ref" => Tok::Ref,
                    _ => Tok::Ident(w.to_string()),
                });
            }
            _ => return Err(alloc::format!("faleth: unexpected byte 0x{:02x}", c)),
        }
    }
    Ok(out)
}

struct P { t: Vec<Tok>, i: usize }
impl P {
    fn peek(&self) -> Option<&Tok> { self.t.get(self.i) }
    fn bump(&mut self) -> Option<Tok> { let t = self.t.get(self.i).cloned(); self.i += 1; t }
    fn eat(&mut self, w: &Tok) -> Result<(), String> {
        if self.peek() == Some(w) { self.i += 1; Ok(()) }
        else { Err(alloc::format!("faleth: expected {:?}, got {:?}", w, self.peek())) }
    }
    fn ident(&mut self) -> Result<String, String> {
        match self.bump() {
            Some(Tok::Ident(s)) => Ok(s),
            o => Err(alloc::format!("faleth: expected ident, got {:?}", o)),
        }
    }
}

/// Parse Flint source into a Program.

fn parse_type_text(p: &mut P) -> Result<String, String> {
    if let Some(Tok::Ref) = p.peek() {
        p.i += 1;
        let inner = parse_type_text(p)?;
        return Ok(alloc::format!("ref {}", inner));
    }
    if let Some(Tok::LBracket) = p.peek() {
        p.i += 1;
        let elem = parse_type_text(p)?;
        // `[T]` is a dynamic list; `[T; N]` is a fixed array.
        if let Some(Tok::Semi) = p.peek() {
            p.i += 1;
            let n = match p.bump() { Some(Tok::Int(v)) => v, o => return Err(alloc::format!("faleth: array size, got {:?}", o)) };
            p.eat(&Tok::RBracket)?;
            return Ok(alloc::format!("[{}; {}]", elem, n));
        }
        p.eat(&Tok::RBracket)?;
        return Ok(alloc::format!("[{}]", elem));
    }
    let n = p.ident()?;
    // generic type application `Name<A, B>` -> text "Name<A,B>" (monomorphized later)
    if let Some(Tok::Lt) = p.peek() {
        p.i += 1;
        let mut args: Vec<String> = Vec::new();
        while p.peek() != Some(&Tok::Gt) {
            args.push(parse_type_text(p)?);
            if let Some(Tok::Comma) = p.peek() { p.i += 1; }
        }
        p.eat(&Tok::Gt)?;
        return Ok(alloc::format!("{}<{}>", n, args.join(",")));
    }
    Ok(n)
}

pub fn parse(src: &str) -> Result<Program, String> {
    let toks = lex(src)?;
    let mut p = P { t: toks, i: 0 };
    let mut funcs = Vec::new();
    let mut structs = Vec::new();
    let mut consts: BTreeMap<String, i64> = BTreeMap::new();
    // C-style enums: `enum Name { V0, V1, ... }` — variants get ordinals 0,1,2,...
    // and every `Name.Vi` use site is rewritten to the integer ordinal (a plain i64 tag,
    // exactly the ABI's `enum E : { tag: u32 }`; no runtime overhead, no new AST/SSA node).
    let mut enums: BTreeMap<String, BTreeMap<String, i64>> = BTreeMap::new();
    while p.peek().is_some() {
        if let Some(Tok::Enum) = p.peek() {
            p.i += 1;
            let name = p.ident()?;
            p.eat(&Tok::LBrace)?;
            let mut variants: BTreeMap<String, i64> = BTreeMap::new();
            let mut ord: i64 = 0;
            while p.peek() != Some(&Tok::RBrace) {
                let v = p.ident()?;
                variants.insert(v, ord);
                ord += 1;
                if let Some(Tok::Comma) = p.peek() { p.i += 1; }
            }
            p.eat(&Tok::RBrace)?;
            let _ = p.eat(&Tok::Semi); // optional trailing semicolon
            enums.insert(name, variants);
            continue;
        }
        if let Some(Tok::Const) = p.peek() {
            // `const NAME = <int-expr>;` — a compile-time integer constant.
            p.i += 1;
            let name = p.ident()?;
            p.eat(&Tok::Assign)?;
            let e = parse_expr(&mut p)?;
            p.eat(&Tok::Semi)?;
            let v = const_eval(&e, &consts).ok_or_else(|| alloc::format!("faleth: const `{}` is not an integer constant expression", name))?;
            consts.insert(name, v);
            continue;
        }
        if let Some(Tok::Import) = p.peek() {
            p.i += 1;
            let _name = p.ident()?;
            p.eat(&Tok::Semi)?;
            continue;
        }
        if let Some(Tok::Struct) = p.peek() {
            p.i += 1;
            let name = p.ident()?;
            let mut params: Vec<String> = Vec::new();
            if let Some(Tok::Lt) = p.peek() {
                p.i += 1;
                while p.peek() != Some(&Tok::Gt) {
                    params.push(p.ident()?);
                    if let Some(Tok::Comma) = p.peek() { p.i += 1; }
                }
                p.eat(&Tok::Gt)?;
            }
            p.eat(&Tok::LBrace)?;
            let mut fields = Vec::new();
            while p.peek() != Some(&Tok::RBrace) {
                let f = p.ident()?;
                p.eat(&Tok::Colon)?;
                let ty = parse_type_text(&mut p)?;
                fields.push((f, ty));
                if let Some(Tok::Comma) = p.peek() { p.i += 1; }
            }
            p.eat(&Tok::RBrace)?;
            structs.push(StructDecl { name, params, fields });
            continue;
        }
        let is_export = if let Some(Tok::Export) = p.peek() { p.i += 1; true } else { false };
        let mut is_async = false;
        if let Some(Tok::Async) = p.peek() { p.i += 1; is_async = true; }
        p.eat(&Tok::Fn)?;
        let name = p.ident()?;
        let mut type_params: Vec<String> = Vec::new();
        if let Some(Tok::Lt) = p.peek() {
            p.i += 1;
            while p.peek() != Some(&Tok::Gt) {
                type_params.push(p.ident()?);
                if let Some(Tok::Comma) = p.peek() { p.i += 1; }
            }
            p.eat(&Tok::Gt)?;
        }
        p.eat(&Tok::LParen)?;
        let mut params = Vec::new();
        while p.peek() != Some(&Tok::RParen) {
            let pn = p.ident()?;
            let ty = if let Some(Tok::Colon) = p.peek() { p.i += 1; parse_type_text(&mut p)? } else { "i64".into() };
            params.push((pn, ty));
            if let Some(Tok::Comma) = p.peek() { p.i += 1; }
        }
        p.eat(&Tok::RParen)?;
        let ret_ty = if let Some(Tok::Arrow) = p.peek() { p.i += 1; parse_type_text(&mut p)? } else { "i64".into() };
        let body = parse_block(&mut p)?;
        let is_gen = block_has_yield(&body);
        funcs.push(Func { name, params, ret_ty, type_params, body, is_export, is_gen, is_async });
    }
    if funcs.is_empty() { return Err("faleth: no functions".to_string()); }
    if !consts.is_empty() || !enums.is_empty() { for f in &mut funcs { subst_block(&mut f.body, &consts, &enums); } }
    Ok(Program { funcs, structs, entry_off: 0 })
}

fn parse_block(p: &mut P) -> Result<Block, String> {
    p.eat(&Tok::LBrace)?;
    let mut stmts = Vec::new();
    while p.peek() != Some(&Tok::RBrace) {
        stmts.push(parse_stmt(p)?);
    }
    p.eat(&Tok::RBrace)?;
    Ok(Block { stmts })
}


fn assign_from_lvalue(lhs: Expr, value: Expr) -> Stmt {
    match lhs {
        Expr::Var(name) => Stmt::Assign { name, value },
        Expr::Field { base, field } => Stmt::FieldAssign { base: *base, field, value },
        Expr::Index { base, idx } => Stmt::IndexAssign { base: *base, idx: *idx, value },
        _ => Stmt::Expr(value), // fallback (shouldn't happen)
    }
}

fn parse_stmt(p: &mut P) -> Result<Stmt, String> {
    match p.peek().cloned() {
        Some(Tok::Defer) => {
            p.i += 1;
            let inner = parse_stmt(p)?;
            return Ok(Stmt::Defer(alloc::boxed::Box::new(inner)));
        }
        Some(Tok::LBrace) => {
            let b = parse_block(p)?;
            return Ok(Stmt::Block(b));
        }
        Some(Tok::Let) => {
            p.i += 1;
            let name = p.ident()?;
            let mut decl_ty: Option<String> = None;
            if let Some(Tok::Colon) = p.peek() { p.i += 1; decl_ty = Some(parse_type_text(p)?); }
            // `let x: T;` (no initializer) => declared slot
            if let Some(Tok::Semi) = p.peek() {
                let ty = decl_ty.ok_or_else(|| "faleth: let without initializer needs a type".to_string())?;
                p.i += 1;
                return Ok(Stmt::LetDecl { name, ty });
            }
            p.eat(&Tok::Assign)?;
            let init = parse_expr(p)?;
            p.eat(&Tok::Semi)?;
            Ok(Stmt::Let { name, ty: decl_ty, init })
        }
        Some(Tok::If) => {
            p.i += 1;
            let cond = parse_expr(p)?;
            let then = parse_block(p)?;
            let els = if let Some(Tok::Else) = p.peek() {
                p.i += 1;
                if let Some(Tok::If) = p.peek() {
                    // else if -> nested if in a block
                    let nested = parse_stmt(p)?;
                    Some(Block { stmts: alloc::vec![nested] })
                } else {
                    Some(parse_block(p)?)
                }
            } else { None };
            Ok(Stmt::If { cond, then, els })
        }
        Some(Tok::While) => {
            p.i += 1;
            let cond = parse_expr(p)?;
            let body = parse_block(p)?;
            Ok(Stmt::While { cond, body })
        }
        Some(Tok::As) => unreachable!("'as' is not a statement"),
        Some(Tok::Import) => {
            p.i += 1;
            let name = p.ident()?;
            p.eat(&Tok::Semi)?;
            Ok(Stmt::Import { name })
        }
        Some(Tok::Break) => { p.i += 1; p.eat(&Tok::Semi)?; Ok(Stmt::Break) }
        Some(Tok::Continue) => { p.i += 1; p.eat(&Tok::Semi)?; Ok(Stmt::Continue) }
        Some(Tok::For) => {
            p.i += 1;
            let var = p.ident()?;
            match p.bump() {
                Some(Tok::Ident(k)) if k == "in" => {}
                o => return Err(alloc::format!("faleth: expected 'in' in for, got {:?}", o)),
            }
            let start = parse_expr(p)?;
            match p.peek() {
                Some(Tok::DotDotEq) | Some(Tok::DotDot) => {
                    let inclusive = matches!(p.bump(), Some(Tok::DotDotEq));
                    let end = parse_expr(p)?;
                    let body = parse_block(p)?;
                    Ok(Stmt::For { var, start, end, inclusive, body })
                }
                _ => {
                    // for-each: the first expr is the list
                    let body = parse_block(p)?;
                    Ok(Stmt::ForIn { var, list: start, body })
                }
            }
        }
        Some(Tok::Switch) => {
            p.i += 1;
            let subject = parse_expr(p)?;
            p.eat(&Tok::LBrace)?;
            let mut arms: Vec<SwitchArm> = Vec::new();
            while p.peek() != Some(&Tok::RBrace) {
                let pat = match p.peek() {
                    Some(Tok::Case) => {
                        p.i += 1;
                        let lo = parse_expr(p)?;
                        let pat = match p.peek() {
                            Some(Tok::DotDot) => { p.i += 1; let hi = parse_expr(p)?; SwitchPat::Range { lo, hi, inclusive: false } }
                            Some(Tok::DotDotEq) => { p.i += 1; let hi = parse_expr(p)?; SwitchPat::Range { lo, hi, inclusive: true } }
                            _ => SwitchPat::One(lo),
                        };
                        Some(pat)
                    }
                    Some(Tok::Default) => { p.i += 1; None }
                    o => return Err(alloc::format!("faleth: expected case/default in switch, got {:?}", o)),
                };
                let body = parse_block(p)?;
                arms.push(SwitchArm { pat, body });
            }
            p.eat(&Tok::RBrace)?;
            Ok(Stmt::Switch { subject, arms })
        }
        Some(Tok::Return) => {
            p.i += 1;
            let e = if let Some(Tok::Semi) = p.peek() { None } else { Some(parse_expr(p)?) };
            p.eat(&Tok::Semi)?;
            Ok(Stmt::Return(e))
        }
        Some(Tok::Yield) => {
            p.i += 1;
            let e = parse_expr(p)?;
            p.eat(&Tok::Semi)?;
            Ok(Stmt::Yield(e))
        }
        // assignment: ident "=" ...   (lookahead: ident followed by '=')
        Some(Tok::Ident(_)) => {
            // Parse an expression first; if an '=' follows, it's an assignment to
            // an lvalue (var / field / index).
            let lhs = parse_expr(p)?;
            if let Some(Tok::Assign) = p.peek() {
                p.i += 1;
                let value = parse_expr(p)?;
                p.eat(&Tok::Semi)?;
                return Ok(assign_from_lvalue(lhs, value));
            }
            p.eat(&Tok::Semi)?;
            return Ok(Stmt::Expr(lhs));
            let e = parse_expr(p)?;
            p.eat(&Tok::Semi)?;
            Ok(Stmt::Expr(e))
        }
        _ => {
            let e = parse_expr(p)?;
            p.eat(&Tok::Semi)?;
            Ok(Stmt::Expr(e))
        }
    }
}

fn parse_expr(p: &mut P) -> Result<Expr, String> { parse_cmp(p) }

fn parse_cmp(p: &mut P) -> Result<Expr, String> {
    let lhs = parse_bitor(p)?;
    let op = match p.peek() {
        Some(Tok::EqEq) => Some(BinOp::Eq), Some(Tok::Ne) => Some(BinOp::Ne),
        Some(Tok::Lt) => Some(BinOp::Lt), Some(Tok::Gt) => Some(BinOp::Gt),
        Some(Tok::Le) => Some(BinOp::Le), Some(Tok::Ge) => Some(BinOp::Ge),
        _ => None,
    };
    if let Some(op) = op {
        p.i += 1;
        let rhs = parse_bitor(p)?;
        Ok(Expr::Binary { op, lhs: lhs.into(), rhs: rhs.into() })
    } else {
        Ok(lhs)
    }
}

fn parse_bitor(p: &mut P) -> Result<Expr, String> {
    let mut lhs = parse_bitxor(p)?;
    loop { let op = match p.peek() { Some(Tok::Pipe) => BinOp::BitOr, _ => break }; p.i += 1; let rhs = parse_bitxor(p)?; lhs = Expr::Binary { op, lhs: lhs.into(), rhs: rhs.into() }; }
    Ok(lhs)
}
fn parse_bitxor(p: &mut P) -> Result<Expr, String> {
    let mut lhs = parse_bitand(p)?;
    loop { let op = match p.peek() { Some(Tok::Caret) => BinOp::BitXor, _ => break }; p.i += 1; let rhs = parse_bitand(p)?; lhs = Expr::Binary { op, lhs: lhs.into(), rhs: rhs.into() }; }
    Ok(lhs)
}
fn parse_bitand(p: &mut P) -> Result<Expr, String> {
    let mut lhs = parse_shift(p)?;
    loop { let op = match p.peek() { Some(Tok::Amp) => BinOp::BitAnd, _ => break }; p.i += 1; let rhs = parse_shift(p)?; lhs = Expr::Binary { op, lhs: lhs.into(), rhs: rhs.into() }; }
    Ok(lhs)
}
fn parse_shift(p: &mut P) -> Result<Expr, String> {
    let mut lhs = parse_add(p)?;
    loop {
        // `<<` is a single Shl token; `>>` is two adjacent `Gt` tokens (kept split so nested generic
        // close `Pair<Box<i64>>` still parses). Recognize both here in expression position.
        let op = match (p.t.get(p.i), p.t.get(p.i + 1)) {
            (Some(Tok::Shl), _) => { p.i += 1; BinOp::Shl }
            (Some(Tok::Gt), Some(Tok::Gt)) => { p.i += 2; BinOp::Shr }
            _ => break,
        };
        let rhs = parse_add(p)?;
        lhs = Expr::Binary { op, lhs: lhs.into(), rhs: rhs.into() };
    }
    Ok(lhs)
}

fn parse_add(p: &mut P) -> Result<Expr, String> {
    let mut lhs = parse_mul(p)?;
    loop {
        let op = match p.peek() { Some(Tok::Plus) => BinOp::Add, Some(Tok::Minus) => BinOp::Sub, _ => break };
        p.i += 1;
        let rhs = parse_mul(p)?;
        lhs = Expr::Binary { op, lhs: lhs.into(), rhs: rhs.into() };
    }
    Ok(lhs)
}

fn parse_mul(p: &mut P) -> Result<Expr, String> {
    let mut lhs = parse_unary(p)?;
    loop {
        let op = match p.peek() {
            Some(Tok::Star) => BinOp::Mul, Some(Tok::Slash) => BinOp::Div, Some(Tok::Percent) => BinOp::Rem,
            _ => break,
        };
        p.i += 1;
        let rhs = parse_unary(p)?;
        lhs = Expr::Binary { op, lhs: lhs.into(), rhs: rhs.into() };
    }
    Ok(lhs)
}

fn parse_unary(p: &mut P) -> Result<Expr, String> {
    if let Some(Tok::Await) = p.peek() {
        p.i += 1;
        let e = parse_unary(p)?;
        return Ok(Expr::Await(alloc::boxed::Box::new(e)));
    }
    if let Some(Tok::Minus) = p.peek() {
        p.i += 1;
        let e = parse_unary(p)?;
        return Ok(Expr::Unary { neg: true, e: e.into() });
    }
    if let Some(Tok::Amp) = p.peek() {
        p.i += 1;
        let e = parse_unary(p)?;
        return Ok(Expr::AddrOf(e.into()));
    }
    parse_primary(p)
}

fn parse_primary(p: &mut P) -> Result<Expr, String> {
    let base = parse_primary_atom(p)?;
    Ok(parse_field_chain(p, base))
}

fn parse_field_chain(p: &mut P, mut base: Expr) -> Expr {
    loop {
        match p.peek() {
            Some(Tok::Dot) => {
                p.i += 1;
                match p.peek().cloned() {
                    Some(Tok::Ident(f)) => {
                        p.i += 1;
                        // `.name(args)` is a method call; a bare `.name` is field access.
                        if let Some(Tok::LParen) = p.peek() {
                            p.i += 1;
                            let mut args = Vec::new();
                            while p.peek() != Some(&Tok::RParen) {
                                match parse_expr(p) { Ok(a) => args.push(a), Err(_) => break }
                                if let Some(Tok::Comma) = p.peek() { p.i += 1; }
                            }
                            let _ = p.eat(&Tok::RParen);
                            base = Expr::Method { recv: base.into(), name: f, args };
                        } else {
                            base = Expr::Field { base: base.into(), field: f };
                        }
                    }
                    _ => break,
                }
            }
            Some(Tok::LBracket) => {
                p.i += 1;
                match parse_expr(p) {
                    Ok(idx) => {
                        if p.eat(&Tok::RBracket).is_err() { break; }
                        base = Expr::Index { base: base.into(), idx: idx.into() };
                    }
                    Err(_) => break,
                }
            }
            _ => break,
        }
    }
    base
}

fn parse_primary_atom(p: &mut P) -> Result<Expr, String> {
    match p.bump() {
        Some(Tok::Int(v)) => Ok(Expr::Int(v)),
        Some(Tok::Str(v)) => Ok(Expr::Str(v)),
        Some(Tok::True) => Ok(Expr::Bool(true)),
        Some(Tok::False) => Ok(Expr::Bool(false)),
        Some(Tok::LParen) => { let e = parse_expr(p)?; p.eat(&Tok::RParen)?; Ok(e) }
        Some(Tok::Pipe) => {
            // `|params| expr` lambda
            let mut params = Vec::new();
            while let Some(Tok::Ident(n)) = p.peek().cloned() {
                p.i += 1; params.push(n);
                if let Some(Tok::Comma) = p.peek() { p.i += 1; }
            }
            p.eat(&Tok::Pipe)?;
            let body = parse_expr(p)?;
            Ok(Expr::Lambda(params, alloc::boxed::Box::new(body)))
        }
        Some(Tok::LBrace) => {
            // `{k: v, ...}` map literal in expression position (blocks are only after control kw).
            let mut items = Vec::new();
            while p.peek() != Some(&Tok::RBrace) {
                let k = parse_expr(p)?; p.eat(&Tok::Colon)?; let v = parse_expr(p)?;
                items.push((k, v));
                if let Some(Tok::Comma) = p.peek() { p.i += 1; }
            }
            p.eat(&Tok::RBrace)?;
            Ok(Expr::MapLit(items))
        }
        Some(Tok::LBracket) => {
            // `[a, b, c]` list literal (a fixed `[T; N]` only appears in type position).
            let mut items = Vec::new();
            while p.peek() != Some(&Tok::RBracket) {
                items.push(parse_expr(p)?);
                if let Some(Tok::Comma) = p.peek() { p.i += 1; }
            }
            p.eat(&Tok::RBracket)?;
            Ok(Expr::ArrayLit(items))
        }
        Some(Tok::Ident(name)) => {
            // `module.func(args)` — a cross-module call (family IR). Distinguish
            // from field access `base.field` by the `(` after the second ident.
            if let (Some(Tok::Dot), Some(Tok::Ident(_))) = (p.peek(), p.t.get(p.i + 1)) {
                if let Some(Tok::LParen) = p.t.get(p.i + 2) {
                    p.i += 1; // '.'
                    let func = p.ident()?;
                    p.eat(&Tok::LParen)?;
                    let mut args = Vec::new();
                    while p.peek() != Some(&Tok::RParen) {
                        args.push(parse_expr(p)?);
                        if let Some(Tok::Comma) = p.peek() { p.i += 1; }
                    }
                    p.eat(&Tok::RParen)?;
                    return Ok(Expr::PathCall { module: name, func, args });
                }
            }
            if let Some(Tok::LParen) = p.peek() {
                p.i += 1;
                let mut args = Vec::new();
                while p.peek() != Some(&Tok::RParen) {
                    args.push(parse_expr(p)?);
                    if let Some(Tok::Comma) = p.peek() { p.i += 1; }
                }
                p.eat(&Tok::RParen)?;
                Ok(Expr::Call { name, args })
            } else {
                Ok(Expr::Var(name))
            }
        }
        o => Err(alloc::format!("faleth: expected expression, got {:?}", o)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    #[test]
    fn parses_fn_with_params_and_return() {
        let p = parse("fn add(a: i64, b: i64) -> i64 { return a + b; }").unwrap();
        assert_eq!(p.funcs.len(), 1);
        assert_eq!(p.funcs[0].name, "add");
        assert_eq!(p.funcs[0].params, vec![("a".to_string(), "i64".to_string()), ("b".to_string(), "i64".to_string())]);
    }

    #[test]
    fn parses_let_if_while() {
        let p = parse("fn f() -> i64 { let x = 1; let y = 2; while x < y { x = x + 1; } if x == y { return x; } else { return 0; } }").unwrap();
        assert_eq!(p.funcs[0].body.stmts.len(), 4); // let, let, while, if
    }

    #[test]
    fn parses_calls_and_operators() {
        let p = parse("fn f() -> i64 { return g(1, 2) * 3 - 4 % 2; }").unwrap();
        match &p.funcs[0].body.stmts[0] {
            Stmt::Return(Some(Expr::Binary { op: BinOp::Sub, .. })) => {}
            s => panic!("unexpected: {:?}", s),
        }
    }

    #[test]
    fn precedence() {
        // 1 + 2 * 3 parses as 1 + (2*3)
        let p = parse("fn f() -> i64 { return 1 + 2 * 3; }").unwrap();
        match &p.funcs[0].body.stmts[0] {
            Stmt::Return(Some(Expr::Binary { op: BinOp::Add, rhs, .. })) => {
                assert!(matches!(**rhs, Expr::Binary { op: BinOp::Mul, .. }));
            }
            s => panic!("bad: {:?}", s),
        }
    }

    #[test]
    fn parses_switch_for_break_continue() {
        let p = parse("fn f(x: i64) -> i64 { switch x { case 0 { return 1; } case 1..=3 { return 2; } default { return 0; } } }").unwrap();
        assert!(matches!(p.funcs[0].body.stmts[0], Stmt::Switch { .. }));
        let p2 = parse("fn g() -> i64 { for i in 0..10 { if i == 3 { continue; } if i == 5 { break; } } return 0; }").unwrap();
        match &p2.funcs[0].body.stmts[0] {
            Stmt::For { var, inclusive, .. } => { assert_eq!(var, "i"); assert!(!inclusive); }
            s => panic!("unexpected {:?}", s),
        }
    }

    #[test]
    fn parses_typed_let() {
        let p = parse("fn f() -> i64 { let x: ref [i64; 8] = a; return 0; }").unwrap();
        match &p.funcs[0].body.stmts[0] {
            Stmt::Let { ty: Some(t), .. } => assert_eq!(t, "ref [i64; 8]"),
            s => panic!("unexpected: {:?}", s),
        }
    }

    #[test]
    fn parses_defer() {
        let p = parse("fn f() -> i64 { defer g(); return 1; }").unwrap();
        assert!(matches!(p.funcs[0].body.stmts[0], Stmt::Defer(_)));
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse("fn f( {").is_err());
        assert!(parse("").is_err());
    }
}

/// Evaluate a compile-time integer constant expression against the consts seen so far.
fn const_eval(e: &Expr, consts: &BTreeMap<String, i64>) -> Option<i64> {
    match e {
        Expr::Int(n) => Some(*n),
        Expr::Var(n) => consts.get(n).copied(),
        Expr::Unary { neg, e } => { let v = const_eval(e, consts)?; Some(if *neg { -v } else { v }) }
        Expr::Binary { op, lhs, rhs } => {
            let a = const_eval(lhs, consts)?; let b = const_eval(rhs, consts)?;
            use BinOp::*;
            Some(match op {
                Add => a.wrapping_add(b), Sub => a.wrapping_sub(b), Mul => a.wrapping_mul(b),
                Div => if b != 0 { a / b } else { return None }, Rem => if b != 0 { a % b } else { return None },
                BitAnd => a & b, BitOr => a | b, BitXor => a ^ b, Shl => a.wrapping_shl(b as u32), Shr => a.wrapping_shr(b as u32),
                Eq | Ne | Lt | Gt | Le | Ge => return None,
            })
        }
        _ => None,
    }
}

/// Replace `Var(name)` with `Int(value)` (const substitution) and `Enum.Variant` with `Int(ordinal)`
/// (C-style enum members become plain integer tags) throughout a block.
fn subst_block(b: &mut Block, consts: &BTreeMap<String, i64>, enums: &BTreeMap<String, BTreeMap<String, i64>>) {
    for s in &mut b.stmts { subst_stmt(s, consts, enums); }
}
fn subst_stmt(s: &mut Stmt, consts: &BTreeMap<String, i64>, enums: &BTreeMap<String, BTreeMap<String, i64>>) {
    match s {
        Stmt::Let { init, .. } | Stmt::Assign { value: init, .. } | Stmt::Expr(init) | Stmt::Yield(init) => subst_expr(init, consts, enums),
        Stmt::Return(e) => { if let Some(e) = e { subst_expr(e, consts, enums); } }
        Stmt::FieldAssign { base, value, .. } => { subst_expr(base, consts, enums); subst_expr(value, consts, enums); }
        Stmt::IndexAssign { base, idx, value } => { subst_expr(base, consts, enums); subst_expr(idx, consts, enums); subst_expr(value, consts, enums); }
        Stmt::If { cond, then, els } => { subst_expr(cond, consts, enums); subst_block(then, consts, enums); if let Some(e) = els { subst_block(e, consts, enums); } }
        Stmt::While { cond, body } => { subst_expr(cond, consts, enums); subst_block(body, consts, enums); }
        Stmt::Switch { subject, arms } => { subst_expr(subject, consts, enums); for a in arms { subst_block(&mut a.body, consts, enums); } }
        Stmt::For { start, end, body, .. } => { subst_expr(start, consts, enums); subst_expr(end, consts, enums); subst_block(body, consts, enums); }
        Stmt::ForIn { list, body, .. } => { subst_expr(list, consts, enums); subst_block(body, consts, enums); }
        Stmt::Defer(inner) => subst_stmt(inner, consts, enums),
        Stmt::Block(b) => subst_block(b, consts, enums),
        _ => {}
    }
}
fn subst_expr(e: &mut Expr, consts: &BTreeMap<String, i64>, enums: &BTreeMap<String, BTreeMap<String, i64>>) {
    // `Enum.Variant` (a Field on a bare enum-type name) -> integer ordinal.
    if let Expr::Field { base, field } = e {
        if let Expr::Var(n) = &**base {
            if let Some(vs) = enums.get(n) {
                if let Some(ord) = vs.get(field) { *e = Expr::Int(*ord); return; }
            }
        }
    }
    match e {
        Expr::Var(n) => { if let Some(v) = consts.get(n) { *e = Expr::Int(*v); } }
        Expr::Binary { lhs, rhs, .. } => { subst_expr(lhs, consts, enums); subst_expr(rhs, consts, enums); }
        Expr::Unary { e: inner, .. } | Expr::AddrOf(inner) | Expr::Await(inner) => subst_expr(inner, consts, enums),
        Expr::Field { base, .. } => subst_expr(base, consts, enums),
        Expr::Index { base, idx } => { subst_expr(base, consts, enums); subst_expr(idx, consts, enums); }
        Expr::Call { args, .. } => for a in args { subst_expr(a, consts, enums); },
        Expr::Method { recv, args, .. } => { subst_expr(recv, consts, enums); for a in args { subst_expr(a, consts, enums); } }
        Expr::PathCall { args, .. } => for a in args { subst_expr(a, consts, enums); },
        Expr::ArrayLit(xs) => for x in xs { subst_expr(x, consts, enums); },
        Expr::MapLit(kv) => for (k, v) in kv { subst_expr(k, consts, enums); subst_expr(v, consts, enums); },
        Expr::Lambda(_, body) => subst_expr(body, consts, enums),
        _ => {}
    }
}
