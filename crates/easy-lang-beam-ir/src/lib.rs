//! **BEAM-target IR** — the Erlang **abstract format** (a structured term tree, exactly what
//! `erl_parse` produces) that the canonical `easy_lang_ir::Program` is lowered into once. This is
//! how Elixir and modern Gleam target BEAM: build abstract forms, hand them to
//! `compile:forms/2`, and get `.beam`. No Erlang *source text* is ever produced.
//!
//! ```text
//!   easy-lang-ir --lower_to_beam--> easy-lang-beam-ir (BeamModule/BeamFun/Form)
//!                --to_abstract_text()--> Erlang terms text
//!                --(erl compile:forms)--> .beam
//! ```
#![no_std]
#![allow(dead_code)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

/// The expression subset of the Erlang abstract format we need.
#[derive(Clone, Debug, PartialEq)]
pub enum Form {
    /// `{integer, Line, V}`
    Integer(i64),
    /// `{var, Line, 'Vn'}` — a local variable.
    Var(String),
    /// `{atom, Line, Name}`
    Atom(String),
    /// `{op, Line, Op, A, B}` for arithmetic/comparison (`'+'`, `'-'`, `'*'`, `'<'`, `'=='`, …).
    BinOp(String, alloc::boxed::Box<Form>, alloc::boxed::Box<Form>),
    /// `{op, Line, '-'/'not', A}` unary.
    UnOp(String, alloc::boxed::Box<Form>),
    /// `{call, Line, {remote,Line,{atom,Line,Mod},{atom,Line,Fun}}, Args}`
    CallRemote(String, String, Vec<Form>),
    /// `{call, Line, {atom,Line,Fun}, Args}` — local function call.
    CallLocal(String, Vec<Form>),
    /// `{tuple, Line, Elems}` — a tuple literal (used for threaded block state).
    Tuple(Vec<Form>),
    /// `{block, Line, Exprs}` — `begin Exprs end`, sequencing side effects and yielding the last.
    Block(Vec<Form>),
    /// `{case, Line, Expr, Clauses}` — clauses are `(pattern, body-exprs)`.
    Case(alloc::boxed::Box<Form>, Vec<(Form, Vec<Form>)>),
    /// `{match, Line, Pattern, Expr}` — bind `Pattern` (usually a var) to `Expr`.
    Match(alloc::boxed::Box<Form>, alloc::boxed::Box<Form>),
    /// `{string, Line, "chars"}` — an Erlang string literal (a char list). Erlang strings are
    /// lists of code points, so `++` concatenates and `length/1` measures them.
    Str(alloc::string::String),
    /// `{cons, Line, H, T}` chains / `{nil, Line}` — a proper list literal (e.g. format args).
    List(Vec<Form>),
    /// `{cons, Line, H, T}` — a single cons cell (for list-construction expressions). `T` may be
    /// `Nil` (which renders as `{nil,1}`).
    Cons(alloc::boxed::Box<Form>, alloc::boxed::Box<Form>),
    /// `{nil, Line}` — the empty list.
    Nil,
    /// `{map, Line, []}` — the empty map literal (Erlang `#{}`).
    EmptyMap,
    /// `{float, Line, Value}` — an Erlang float literal.
    Float(f64),
    /// `{fun, Line, {clauses, [Clause]}}` — an anonymous function (a `fun ... end`), used for the
    /// body of a spawned process (`spawn/1`).
    Fun(Vec<Clause>),
    /// `{receive, Line, Clauses}` — wait for a message matching one of the pattern clauses.
    /// Clauses are `(pattern, body-exprs)` exactly like `Case`.
    Receive(Vec<(Form, Vec<Form>)>),
}

/// One clause of a function: `{clause, Line, Params, Guards, Body}`.
#[derive(Clone, Debug, PartialEq)]
pub struct Clause {
    pub params: Vec<String>,
    pub guards: Vec<Form>,
    pub body: Vec<Form>,
}

/// A function: `{function, Line, Name, Arity, Clauses}`.
#[derive(Clone, Debug)]
pub struct BeamFun {
    pub name: String,
    pub arity: usize,
    pub clauses: Vec<Clause>,
}

/// A whole module with its exports.
#[derive(Clone, Debug)]
pub struct BeamModule {
    pub name: String,
    pub exports: Vec<(String, usize)>,
    pub funcs: Vec<BeamFun>,
}

impl BeamModule {
    /// Render the module as Erlang abstract-format term text (a list of forms). This text is a
    /// single Erlang term — `erl -eval` can read it with `erl_scan`/`erl_parse:parse_term` and pass
    /// it straight to `compile:forms/2`.
    pub fn to_abstract_text(&self) -> String {
        let mut forms = Vec::new();
        // {attribute,1,module,Name}
        forms.push(format!(
            "{{attribute,1,module,{}}}",
            self.name
        ));
        // {attribute,1,export,[{f,Arity},...]}
        let exps: Vec<String> = self
            .exports
            .iter()
            .map(|(n, a)| format!("{{{},{}}}", n, a))
            .collect();
        forms.push(format!("{{attribute,1,export,[{}]}}", exps.join(",")));
        for f in &self.funcs {
            let clauses: Vec<String> = f
                .clauses
                .iter()
                .map(|c| {
                    let ps: Vec<String> = c.params.iter().map(|p| var(p)).collect();
                    let gs: Vec<String> = c.guards.iter().map(form).collect();
                    let body: Vec<String> = c.body.iter().map(form).collect();
                    let guard_part = if gs.is_empty() {
                        String::from("[]")
                    } else {
                        format!("[[{}]]", gs.join(","))
                    };
                    format!(
                        "{{clause,1,[{}],{},[{}]}}",
                        ps.join(","),
                        guard_part,
                        body.join(",")
                    )
                })
                .collect();
            forms.push(format!(
                "{{function,1,{},{},[{}]}}",
                f.name,
                f.arity,
                clauses.join(",")
            ));
        }
        // Erlang terms need a trailing `.` when parsed as a term file.
        format!("[{}].", forms.join(","))
    }
}

fn var(name: &str) -> String {
    // An Erlang variable must start with an UPPERCASE letter or `_` followed by an uppercase
    // letter/digit. `__pend` (underscore + lowercase) is NOT a variable, so we always prefix `V`
    // unless the name already starts with an uppercase letter. We keep a leading `_` only when what
    // follows is uppercase/underscore, otherwise we fall back to the `V` prefix.
    // A bare `_` is Erlang's anonymous variable — keep it exactly.
    if name == "_" {
        return String::from("{var,1,'_'}");
    }
    let sanitized: alloc::string::String = name
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() || ch == '_' { ch } else { '_' })
        .collect();
    let valid_start = sanitized
        .chars()
        .next()
        .map(|c| c.is_ascii_uppercase())
        .unwrap_or(false);
    let s = if valid_start {
        sanitized
    } else {
        // `_foo`/`__foo`/`foo` all become `V_foo`/`V__foo`/`Vfoo` — always a valid variable.
        format!("V{}", sanitized)
    };
    format!("{{var,1,'{}'}}", s)
}

fn form(f: &Form) -> String {
    match f {
        Form::Integer(v) => format!("{{integer,1,{}}}", v),
        Form::Var(n) => var(n),
        Form::Atom(a) => format!("{{atom,1,{}}}", a),
        Form::BinOp(op, a, b) => format!(
            "{{op,1,'{}',{}, {}}}",
            op,
            form(a),
            form(b)
        )
        .replace(", ", ","),
        Form::UnOp(op, a) => format!("{{op,1,'{}',{}}}", op, form(a)),
        Form::CallRemote(m, fun, args) => {
            let a: Vec<String> = args.iter().map(form).collect();
            format!(
                "{{call,1,{{remote,1,{{atom,1,{}}},{{atom,1,{}}}}},[{}]}}",
                m,
                fun,
                a.join(",")
            )
        }
        Form::CallLocal(fun, args) => {
            let a: Vec<String> = args.iter().map(form).collect();
            format!("{{call,1,{{atom,1,{}}},[{}]}}", fun, a.join(","))
        }
        Form::Tuple(elems) => {
            let e: Vec<String> = elems.iter().map(form).collect();
            format!("{{tuple,1,[{}]}}", e.join(","))
        }
        Form::Block(exprs) => {
            let e: Vec<String> = exprs.iter().map(form).collect();
            format!("{{block,1,[{}]}}", e.join(","))
        }
        Form::Match(pat, expr) => format!(
            "{{match,1,{}, {}}}",
            form(pat),
            form(expr)
        )
        .replace(", ", ","),
        Form::Str(text) => {
            // `{string,1,"..."}` — escape quotes/backslashes for the Erlang term lexer.
            let esc = text.replace('\\', "\\\\").replace('"', "\\\"");
            format!("{{string,1,\"{esc}\"}}")
        }
        Form::Cons(h, t) => format!("{{cons,1,{}, {}}}", form(h), form(t)).replace(", ", ","),
        Form::Nil => String::from("{nil,1}"),
        Form::EmptyMap => String::from("{map,1,[]}"),
        Form::Float(v) => {
            let mut lit = format!("{v}");
            if !lit.contains('.') && !lit.contains('e') && !lit.contains('E') { lit.push_str(".0"); }
            format!("{{float,1,{lit}}}")
        }
        Form::List(elems) => {
            // Build a proper list `[e1, e2, …]` as nested cons cells ending in nil.
            let mut acc = String::from("{nil,1}");
            for e in elems.iter().rev() {
                acc = format!("{{cons,1,{}, {}}}", form(e), acc).replace(", ", ",");
            }
            acc
        }
        Form::Case(expr, clauses) => {
            let cs: Vec<String> = clauses
                .iter()
                .map(|(pat, body)| {
                    let b: Vec<String> = body.iter().map(form).collect();
                    format!("{{clause,1,[{}],[],[{}]}}", form(pat), b.join(","))
                })
                .collect();
            format!("{{'case',1,{},[{}]}}", form(expr), cs.join(","))
        }
        Form::Fun(clauses) => {
            let cs: Vec<String> = clauses
                .iter()
                .map(|c| {
                    let ps: Vec<String> = c.params.iter().map(|p| var(p)).collect();
                    let body: Vec<String> = c.body.iter().map(form).collect();
                    format!("{{clause,1,[{}],[],[{}]}}", ps.join(","), body.join(","))
                })
                .collect();
            format!("{{'fun',1,{{clauses,[{}]}}}}", cs.join(","))
        }
        Form::Receive(clauses) => {
            let cs: Vec<String> = clauses
                .iter()
                .map(|(pat, body)| {
                    let b: Vec<String> = body.iter().map(form).collect();
                    format!("{{clause,1,[{}],[],[{}]}}", form(pat), b.join(","))
                })
                .collect();
            format!("{{'receive',1,[{}]}}", cs.join(","))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emits_abstract_forms_with_module_and_export() {
        let m = BeamModule {
            name: "easyprog".into(),
            exports: alloc::vec![(String::from("main"), 0)],
            funcs: alloc::vec![BeamFun {
                name: String::from("main"),
                arity: 0,
                clauses: alloc::vec![Clause {
                    params: alloc::vec![],
                    guards: alloc::vec![],
                    body: alloc::vec![Form::CallRemote(
                        String::from("erlang"),
                        String::from("display"),
                        alloc::vec![Form::Integer(42)],
                    )],
                }],
            }],
        };
        let t = m.to_abstract_text();
        assert!(t.starts_with("[{attribute,1,module,easyprog}"));
        assert!(t.contains("{attribute,1,export,[{main,0}]}"));
        assert!(t.contains("{call,1,{remote,1,{atom,1,erlang},{atom,1,display}},[{integer,1,42}]}"));
        assert!(t.ends_with("]."));
    }
}
