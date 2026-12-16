//! BEAM backend: lowers the canonical IR **once** into the Erlang **abstract format**
//! (`BeamModule`), then serialises to a single Erlang term that `compile:forms/2` turns into a
//! real `.beam`. This is exactly how Elixir and modern Gleam target BEAM — structured forms, not
//! Erlang source text.
#![no_std]
#![allow(dead_code)]

extern crate alloc;

use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use easy_lang_backend_core::{Backend, Feature, Output, Tier};
use easy_lang_beam_ir::{BeamFun, BeamModule, Clause, Form};
use easy_lang_ir::{BinOp, Func, Inst, Program, Reg, Term};
use alloc::collections::BTreeMap;

/// The BEAM backend.
pub struct BeamBackend;

impl Backend for BeamBackend {
    fn id(&self) -> &'static str {
        "ssa-beam"
    }
    fn output(&self) -> Output {
        Output::Beam
    }
    fn tier(&self) -> Tier {
        Tier::Aot
    }
    fn supports_program(&self, p: &Program) -> bool {
        ssa_beam_supported(p)
    }
    fn supported_features(&self) -> BTreeSet<Feature> {
        supported()
    }
    /// Returns the **Erlang abstract-format term text**; the driver feeds it to `compile:forms/2`.
    fn compile(&self, program: &Program) -> Result<Vec<u8>, String> {
        let m = lower_to_beam(program)?;
        Ok(m.to_abstract_text().into_bytes())
    }
}

fn supported() -> BTreeSet<Feature> {
    [
        Feature::ScalarArith,
        Feature::ControlFlow,
        Feature::Call,
        Feature::Print,
        Feature::Strings,
        Feature::StringLength,
        Feature::Exceptions,
    ]
    .into_iter()
    .collect()
}

pub fn ssa_beam_supported(p: &Program) -> bool {
    let have = supported();
    easy_lang_backend_core::program_features(p)
        .into_iter()
        .all(|f| have.contains(&f))
}

fn vname(r: Reg) -> String {
    format!("r{}", r)
}

/// Lower the program to a BEAM module. `fN` are functions over integers; `main/0` is exported and
/// prints its result via `erlang:display/1` for parity with the other backends' `Print`.
pub fn lower_to_beam(p: &Program) -> Result<BeamModule, String> {
    if p.funcs.is_empty() {
        return Err("ssa-beam: program has no functions".into());
    }
    for f in &p.funcs {
        for b in &f.blocks {
            for ins in &b.insts {
                match ins {
                    Inst::I64(..) | Inst::Bool(..) | Inst::Copy(..) | Inst::Neg(..) | Inst::Not(..)
                    | Inst::Bin(..) | Inst::Call(..) | Inst::Print(..) | Inst::Str(..) => {}
                    Inst::CollOp(_, easy_lang_ir::CollOp::Len, _) => {}
                    Inst::Raise(..) | Inst::ExcPending(..) | Inst::ExcTakeValue(..) | Inst::ExcTakeTag(..) => {}
                    other => {
                        return Err(format!(
                            "ssa-beam: instruction {:?} not supported on the BEAM backend",
                            other
                        ))
                    }
                }
            }
        }
    }

    let mut funcs = Vec::new();
    for (fi, f) in p.funcs.iter().enumerate() {
        funcs.extend(lower_func(f, fi)?);
    }
    // Export `main/0` as a thin wrapper over the IR entry `f0`, so call sites keep the `fN`
    // naming and the exported name is stable.
    let entry_arity = p.funcs[0].blocks.first().map(|b| b.params.len()).unwrap_or(0);
    let mut main_args = Vec::new();
    for i in 0..entry_arity {
        main_args.push(Form::Integer(0));
        let _ = i;
    }
    funcs.push(BeamFun {
        name: String::from("main"),
        arity: 0,
        clauses: alloc::vec![Clause {
            params: Vec::new(),
            guards: Vec::new(),
            body: alloc::vec![Form::CallLocal(String::from("f0"), main_args)],
        }],
    });

    Ok(BeamModule {
        name: String::from("easyprog"),
        exports: alloc::vec![(String::from("main"), 0)],
        funcs,
    })
}

/// Lower one IR function to one or more BEAM functions.
///
/// BEAM is a single-assignment functional VM, while the IR is mutable SSA with loops, so a
/// straight-line body maps to one function but a multi-block body is lowered to a *chain of local
/// functions*: every block becomes `fN__bK(State)`, where `State` is a tuple holding the value of
/// every IR register at block entry, and each terminator becomes a **tail call** to a successor
/// block function with a freshly built state tuple. Reads of a register that was threaded in from
/// the predecessor become `erlang:element(R+1, State)`. This is a standard CPS/state-threading
/// translation and needs no Erlang source text.
fn lower_func(f: &Func, fi: usize) -> Result<Vec<BeamFun>, String> {
    if f.blocks.len() == 1 {
        return Ok(alloc::vec![lower_single(f, fi)?]);
    }
    lower_multi(f, fi)
}

/// Straight-line single-block body: one function, no state threading.
fn lower_single(f: &Func, fi: usize) -> Result<BeamFun, String> {
    let b = &f.blocks[0];
    let mut body: Vec<Form> = Vec::new();
    let mut val: BTreeMap<Reg, Form> = Default::default();
    for ins in &b.insts {
        lower_inst_into(&mut body, &mut val, ins, None, &f.types)?;
    }
    let ret = match &b.term {
        Term::Ret(r) => get(&val, *r)?,
        Term::Halt => Form::Integer(0),
        other => return Err(format!("ssa-beam: unsupported terminator {:?} in single block", other)),
    };
    body.push(ret);
    let params: Vec<String> = b.params.iter().map(|r| vname(*r)).collect();
    Ok(BeamFun {
        name: format!("f{}", fi),
        arity: params.len(),
        clauses: alloc::vec![Clause { params, guards: Vec::new(), body }],
    })
}

/// Multi-block body: one wrapper `fN/arity` plus one function per block (`fN__bK/1`).
fn lower_multi(f: &Func, fi: usize) -> Result<Vec<BeamFun>, String> {
    let nregs = f.types.len();
    // The wrapper: fN(P..) -> fN__b0(State0).
    let entry = &f.blocks[0];
    let wrapper_params: Vec<String> = entry.params.iter().enumerate().map(|(i, _)| format!("P{}", i)).collect();
    let mut st0: Vec<Form> = Vec::new();
    for i in 0..nregs {
        match entry.params.iter().position(|p| *p as usize == i) {
            Some(k) => st0.push(Form::Var(format!("P{}", k))),
            None => st0.push(Form::Atom(String::from("undefined"))),
        }
    }
    let wrapper = BeamFun {
        name: format!("f{}", fi),
        arity: wrapper_params.len(),
        clauses: alloc::vec![Clause {
            params: wrapper_params,
            guards: Vec::new(),
            body: alloc::vec![Form::CallLocal(block_fn(fi, 0), alloc::vec![Form::Tuple(st0)])],
        }],
    };

    let mut out = alloc::vec![wrapper];
    for (bi, b) in f.blocks.iter().enumerate() {
        let state = String::from("State");
        let mut val: BTreeMap<Reg, Form> = Default::default();
        let mut body: Vec<Form> = Vec::new();
        for ins in &b.insts {
            lower_inst_into(&mut body, &mut val, ins, Some(&state), &f.types)?;
        }
        // Read a register: local value if known, else threaded out of the incoming state tuple.
        let rd = |v: &BTreeMap<Reg, Form>, r: Reg| -> Form {
            v.get(&r)
                .cloned()
                .unwrap_or_else(|| state_elem(&state, r))
        };
        // Build the successor state tuple: known values inline, everything else threaded.
        let build_state = |v: &BTreeMap<Reg, Form>, args: &[Reg], target: &[Reg]| -> Vec<Form> {
            let mut elems: Vec<Form> = Vec::with_capacity(nregs);
            for i in 0..nregs {
                if let Some(k) = target.iter().position(|t| *t as usize == i) {
                    elems.push(rd(v, args[k]));
                } else if let Some(e) = v.get(&(i as Reg)) {
                    elems.push(e.clone());
                } else {
                    elems.push(state_elem(&state, i as Reg));
                }
            }
            elems
        };
        let tail = match &b.term {
            Term::Ret(r) => rd(&val, *r),
            Term::Halt => Form::Integer(0),
            Term::Jmp(t, args) => {
                let tb = &f.blocks[*t as usize];
                Form::CallLocal(
                    block_fn(fi, *t as usize),
                    alloc::vec![Form::Tuple(build_state(&val, args, &tb.params))],
                )
            }
            Term::Br(cond, t, targs, fb, fargs) => {
                let tb = &f.blocks[*t as usize];
                let fblk = &f.blocks[*fb as usize];
                let tcall = Form::CallLocal(
                    block_fn(fi, *t as usize),
                    alloc::vec![Form::Tuple(build_state(&val, targs, &tb.params))],
                );
                let fcall = Form::CallLocal(
                    block_fn(fi, *fb as usize),
                    alloc::vec![Form::Tuple(build_state(&val, fargs, &fblk.params))],
                );
                Form::Case(
                    alloc::boxed::Box::new(rd(&val, *cond)),
                    alloc::vec![
                        (Form::Integer(0), alloc::vec![fcall]),
                        (Form::Var(String::from("_")), alloc::vec![tcall]),
                    ],
                )
            }
        };
        body.push(tail);
        out.push(BeamFun {
            name: block_fn(fi, bi),
            arity: 1,
            clauses: alloc::vec![Clause {
                params: alloc::vec![state.clone()],
                guards: Vec::new(),
                body,
            }],
        });
    }
    Ok(out)
}

fn block_fn(fi: usize, bi: usize) -> String {
    format!("f{}__b{}", fi, bi)
}

fn state_elem(state: &str, r: Reg) -> Form {
    Form::CallRemote(
        String::from("erlang"),
        String::from("element"),
        alloc::vec![Form::Integer(r as i64 + 1), Form::Var(String::from(state))],
    )
}

/// Lower one instruction: push any side-effecting call onto `body` and bind `dst` in `val`.
fn lower_inst_into(
    body: &mut Vec<Form>,
    val: &mut BTreeMap<Reg, Form>,
    ins: &Inst,
    state: Option<&str>,
    types: &[easy_lang_ir::Ty],
) -> Result<(), String> {
    // Reading a register falls back to the threaded state tuple when the value was produced in a
    // predecessor block (multi-block mode).
    let rd = |v: &BTreeMap<Reg, Form>, r: Reg| -> Result<Form, String> {
        match v.get(&r) {
            Some(e) => Ok(e.clone()),
            None => match state {
                Some(st) => Ok(state_elem(st, r)),
                None => Err(format!("ssa-beam: register {} used before definition", r)),
            },
        }
    };
    match ins {
        Inst::I64(r, n) => {
            val.insert(*r, Form::Integer(*n));
        }
        Inst::Bool(r, v) => {
            val.insert(*r, Form::Integer(if *v { 1 } else { 0 }));
        }
        Inst::Copy(r, a) => {
            let e = rd(val, *a)?;
            val.insert(*r, e);
        }
        Inst::Neg(r, a) => {
            let e = rd(val, *a)?;
            val.insert(*r, Form::UnOp(String::from("-"), alloc::boxed::Box::new(e)));
        }
        Inst::Not(r, a) => {
            // Truthiness: 0 -> 1, anything else -> 0 (matches the other backends' Int/Bool model).
            let e = rd(val, *a)?;
            val.insert(*r, truthy_not(e));
        }
        Inst::Str(r, text) => {
            val.insert(*r, Form::Str(text.clone()));
        }
        Inst::Bin(r, op, a, bb) => {
            let ea = rd(val, *a)?;
            let eb = rd(val, *bb)?;
            // String concatenation: `+` on strings is Erlang `++` (both are char lists).
            if matches!(op, easy_lang_ir::BinOp::Add)
                && (matches!(&ea, Form::Str(_)) || matches!(&eb, Form::Str(_)))
            {
                val.insert(*r, Form::BinOp(String::from("++"), alloc::boxed::Box::new(ea), alloc::boxed::Box::new(eb)));
                return Ok(());
            }
            let form = if op.is_compare() {
                // Normalise boolean atoms to integer 1/0 so printing and branching agree with
                // the JVM/CLR/native backends.
                bool_to_int(Form::BinOp(
                    String::from(erl_op(*op)),
                    alloc::boxed::Box::new(ea),
                    alloc::boxed::Box::new(eb),
                ))
            } else {
                Form::BinOp(
                    String::from(erl_op(*op)),
                    alloc::boxed::Box::new(ea),
                    alloc::boxed::Box::new(eb),
                )
            };
            val.insert(*r, form);
        }
        Inst::Call(r, target, args) => {
            // Bind EAGERLY via Match: a call may have side effects (e.g. raising, or a later
            // ExcPending read), so it must run at this point in the instruction stream, not be
            // deferred as a lazy expression into a successor's argument tuple.
            let a: Vec<Form> = args.iter().map(|x| rd(val, *x)).collect::<Result<_, _>>()?;
            let call = Form::CallLocal(format!("f{}", target), a);
            let name = format!("__call_{}", r);
            body.push(Form::Match(alloc::boxed::Box::new(Form::Var(name.clone())), alloc::boxed::Box::new(call)));
            val.insert(*r, Form::Var(name));
        }
        Inst::Print(reg) => {
            let e = rd(val, *reg)?;
            let is_str = matches!(types.get(*reg as usize), Some(easy_lang_ir::Ty::Str));
            if is_str {
                // Print a string followed by a newline (matches PrintStream.println / WriteLine).
                // io:format/2 takes (Format, Args) where Args is a LIST of format arguments.
                body.push(Form::CallRemote(
                    String::from("io"),
                    String::from("format"),
                    alloc::vec![Form::Str(String::from("~s~n")), Form::List(alloc::vec![e])],
                ));
            } else {
                body.push(Form::CallRemote(
                    String::from("erlang"),
                    String::from("display"),
                    alloc::vec![e],
                ));
            }
        }
        Inst::CollOp(r, easy_lang_ir::CollOp::Len, args) => {
            let e = rd(val, args[0])?;
            val.insert(*r, Form::CallRemote(String::from("erlang"), String::from("length"), alloc::vec![e]));
        }
        Inst::Raise(v, tag) => {
            let _ = v;
            let one = Form::Integer(1);
            let t = rd(val, *tag)?;
            // put('$exc_pending', 1), put('$exc_tag', Tag) — process dictionary persists across
            // calls within one process, giving cross-function exception state on BEAM.
            body.push(Form::CallRemote(String::from("erlang"), String::from("put"),
                alloc::vec![Form::Atom(String::from("'$exc_pending'")), one]));
            body.push(Form::CallRemote(String::from("erlang"), String::from("put"),
                alloc::vec![Form::Atom(String::from("'$exc_tag'")), t]));
        }
        Inst::ExcPending(r) => {
            // EAGER read (a side effect follows in ExcTakeValue which clears the flag): bind a
            // fresh variable now so the pending state is sampled at this point in the sequence.
            let g = Form::CallRemote(String::from("erlang"), String::from("get"),
                alloc::vec![Form::Atom(String::from("'$exc_pending'"))]);
            let norm = Form::Case(alloc::boxed::Box::new(g), alloc::vec![
                (Form::Integer(1), alloc::vec![Form::Integer(1)]),
                (Form::Var(String::from("_")), alloc::vec![Form::Integer(0)]),
            ]);
            let v = format!("__pend_{}", r);
            body.push(Form::Match(alloc::boxed::Box::new(Form::Var(v.clone())), alloc::boxed::Box::new(norm)));
            val.insert(*r, Form::Var(v));
        }
        Inst::ExcTakeValue(r) => {
            // clear pending, yield 0 (payload not needed by tag-based handlers).
            body.push(Form::CallRemote(String::from("erlang"), String::from("put"),
                alloc::vec![Form::Atom(String::from("'$exc_pending'")), Form::Integer(0)]));
            val.insert(*r, Form::Integer(0));
        }
        Inst::ExcTakeTag(r) => {
            // EAGER read: bind now, before ExcTakeValue clears pending.
            let g = Form::CallRemote(String::from("erlang"), String::from("get"),
                alloc::vec![Form::Atom(String::from("'$exc_tag'"))]);
            let v = format!("__etag_{}", r);
            body.push(Form::Match(alloc::boxed::Box::new(Form::Var(v.clone())), alloc::boxed::Box::new(g)));
            val.insert(*r, Form::Var(v));
        }
        other => return Err(format!("ssa-beam: instruction {:?} unsupported", other)),
    }
    Ok(())
}

fn bool_to_int(e: Form) -> Form {
    Form::Case(
        alloc::boxed::Box::new(e),
        alloc::vec![
            (Form::Atom(String::from("true")), alloc::vec![Form::Integer(1)]),
            (Form::Atom(String::from("false")), alloc::vec![Form::Integer(0)]),
        ],
    )
}

fn truthy_not(e: Form) -> Form {
    Form::Case(
        alloc::boxed::Box::new(e),
        alloc::vec![
            (Form::Integer(0), alloc::vec![Form::Integer(1)]),
            (Form::Var(String::from("_")), alloc::vec![Form::Integer(0)]),
        ],
    )
}

fn get(val: &BTreeMap<Reg, Form>, r: Reg) -> Result<Form, String> {
    val.get(&r)
        .cloned()
        .ok_or_else(|| format!("ssa-beam: register {} used before definition", r))
}

fn erl_op(op: BinOp) -> &'static str {
    match op {
        BinOp::Add => "+",
        BinOp::Sub => "-",
        BinOp::Mul => "*",
        BinOp::Div => "div",
        BinOp::Mod => "rem",
        BinOp::Eq => "==",
        BinOp::Ne => "/=",
        BinOp::Lt => "<",
        BinOp::Le => "=<",
        BinOp::Gt => ">",
        BinOp::Ge => ">=",
        BinOp::BitAnd => "band",
        BinOp::BitOr => "bor",
        BinOp::BitXor => "bxor",
        BinOp::Shl => "bsl",
        BinOp::Shr => "bsr",
        _ => "==",
    }
}
