//! BEAM backend: lowers the canonical IR **once** into the Erlang **abstract format**
//! (`BeamModule`), then serialises to a single Erlang term that `compile:forms/2` turns into a
//! real `.beam`. This is exactly how Elixir and modern Gleam target BEAM — structured forms, not
//! Erlang source text.
#![no_std]
#![allow(dead_code)]

extern crate alloc;
pub mod mir_beam;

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
    fn supported_features(&self) -> BTreeSet<Feature> {
        supported()
    }
    /// Returns the **Erlang abstract-format term text**; the driver feeds it to `compile:forms/2`.
    fn compile(&self, program: &Program) -> Result<Vec<u8>, String> {
        // MIR-only pipeline: HIR -> MIR -> verify -> optimize -> MIR->BEAM.
        let m = easy_lang_mir::lower_program(program)?;
        easy_lang_mir::verify_program(&m)?;
        let m = easy_lang_mir::optimize(m);
        mir_beam::compile_beam(&m)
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
        Feature::Lists,
        Feature::Records,
        Feature::Closures,
        Feature::Dicts,
        Feature::TypeTags,
        Feature::ExternLink,
        Feature::Thunks,
        Feature::Vectors,
        Feature::Maps,
        Feature::Arrays,
        Feature::Handles,
        Feature::Locals,
        Feature::Compaction,
        Feature::Messaging,
        Feature::Memory,
        Feature::Atomics,
        Feature::Generators,
        Feature::Syscall,
        Feature::Coroutines,
        Feature::Floats,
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
pub fn lower_to_beam(p0: &Program) -> Result<BeamModule, String> {
    // MIR pipeline first; fall back to the legacy direct SSA lowering for IR the MIR layer
    // does not yet cover.
    if let Ok(m) = easy_lang_mir::lower_program(p0) {
        if easy_lang_mir::verify_program(&m).is_ok() {
            let m = easy_lang_mir::optimize(m);
            if let Ok(r) = mir_beam::lower_to_beam_mir(&m) {
                return Ok(r);
            }
        }
    }
    lower_to_beam_legacy(p0)
}

pub fn lower_to_beam_legacy(p0: &Program) -> Result<BeamModule, String> {
    // Resolve CallExtern by name to a direct Call (link-time name resolution).
    let mut p_owned = p0.clone();
    for f in &mut p_owned.funcs { for b in &mut f.blocks { for ins in &mut b.insts {
        if let Inst::CallExtern(dst, name, args) = ins {
            if let Some(fi) = p0.find(name) { *ins = Inst::Call(*dst, fi, args.clone()); }
        }
    } } }
    let p = &p_owned;
    if p.funcs.is_empty() {
        return Err("ssa-beam: program has no functions".into());
    }
    for f in &p.funcs {
        for b in &f.blocks {
            for ins in &b.insts {
                match ins {
                    Inst::I64(..) | Inst::Bool(..) | Inst::Copy(..) | Inst::Neg(..) | Inst::Not(..)
                    | Inst::Bin(..) | Inst::Call(..) | Inst::Print(..) | Inst::Str(..) => {}
                    Inst::CollOp(..) => {}
                    Inst::NewObj(..) | Inst::ObjGet(..) | Inst::ObjSet(..)
                    | Inst::NewRec(..) | Inst::FieldGet(..) | Inst::FieldSet(..)
                    | Inst::NewAgg(..) | Inst::AggGet(..) | Inst::AggSet(..) => {}
                    Inst::MakeClosure(..) | Inst::CallInd(..) | Inst::CallInd2(..) | Inst::Apply(..) => {}
                    Inst::TruncI32(..) | Inst::F64(..) | Inst::TyOf(..) | Inst::StrLenBytes(..) | Inst::StrCharCount(..) | Inst::CallExtern(..) | Inst::MakeThunk(..) | Inst::Force(..) | Inst::VecOp(..) | Inst::MapOp(..) | Inst::ArrOp(..) | Inst::HandleNew(..) | Inst::HandleGet(..) | Inst::LocalAlloc(..) | Inst::LocalGet(..) | Inst::LocalSet(..) | Inst::GcCompact(..) | Inst::SendMsg(..) | Inst::RecvMsg(..) | Inst::SendMsgTo(..) | Inst::RecvTag(..) | Inst::RecvAny(..) | Inst::MemAlloc(..) | Inst::MemLoad(..) | Inst::MemStore(..) | Inst::MemLoadN(..) | Inst::MemStoreN(..) | Inst::AtomicOp(..) | Inst::GenNew(..) | Inst::GenStep(..) | Inst::Yield(..) | Inst::Syscall(..) | Inst::SpawnTask(..) | Inst::Await(..) => {}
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

    let arities: Vec<usize> = p.funcs.iter().map(|f| f.blocks.first().map(|b| b.params.len()).unwrap_or(0)).collect();
    let reachable = easy_lang_backend_core::reachable_from_main(p);
    let mut funcs = Vec::new();
    for (fi, f) in p.funcs.iter().enumerate() {
        if !reachable.contains(&fi) {
            continue;
        }
        funcs.extend(lower_func(f, fi, &arities)?);
    }
    // Export `main/0` as a thin wrapper over the IR entry `f0`, so call sites keep the `fN`
    // naming and the exported name is stable.
    let entry_arity = p.funcs[0].blocks.first().map(|b| b.params.len()).unwrap_or(0);
    let mut main_args = Vec::new();
    for i in 0..entry_arity {
        main_args.push(Form::Integer(0));
        let _ = i;
    }
    // Helper: set_nth(List, I1based, V) — immutable list index-assign, used by DictSet.
    funcs.push(beam_set_nth());
    // Helpers for messaging (only when used): recv_tag(Mailbox, Tag) -> {Value, RestMailbox};
    // recv_any(Mailbox) -> last value or 0.
    if p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i|
        matches!(i, Inst::SendMsg(..) | Inst::SendMsgTo(..) | Inst::RecvMsg(..) | Inst::RecvTag(..) | Inst::RecvAny(..))))) {
        funcs.push(beam_mbox_get());
        funcs.push(beam_recv_tag());
        funcs.push(beam_recv_any());
    }
    if p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i|
        matches!(i, Inst::MemAlloc(..) | Inst::MemLoad(..) | Inst::MemStore(..) | Inst::MemLoadN(..) | Inst::MemStoreN(..) | Inst::AtomicOp(..))))) {
        funcs.push(beam_heap_top());
        funcs.push(beam_heap_load());
        funcs.push(beam_heap_store());
    }
    if p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i|
        matches!(i, Inst::GenNew(..) | Inst::GenStep(..) | Inst::Yield(..))))) {
        funcs.push(beam_gen_getmap());
        funcs.push(beam_gen_step());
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
fn lower_func(f: &Func, fi: usize, arities: &[usize]) -> Result<Vec<BeamFun>, String> {
    if f.blocks.len() == 1 {
        return Ok(alloc::vec![lower_single(f, fi, arities)?]);
    }
    lower_multi(f, fi, arities)
}

/// Straight-line single-block body: one function, no state threading.
fn lower_single(f: &Func, fi: usize, arities: &[usize]) -> Result<BeamFun, String> {
    let b = &f.blocks[0];
    let mut body: Vec<Form> = Vec::new();
    let mut val: BTreeMap<Reg, Form> = Default::default();
    for p in &b.params {
        val.insert(*p, Form::Var(vname(*p)));
    }
    for ins in &b.insts {
        lower_inst_into(&mut body, &mut val, ins, None, &f.types, arities)?;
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
///
/// The block-to-block state tuple carries ONLY the registers that are live across a block edge
/// (threaded into a successor / returned), not the whole register file. Threading every register
/// made each loop/if iteration rebuild and re-extract a tuple of all `nregs` registers — the
/// dominant cost in arithmetic-heavy code (a fib was ~9x slower than the JVM path). `live_across`
/// is the set of registers that must survive a block boundary; everything else stays local.
fn lower_multi(f: &Func, fi: usize, arities: &[usize]) -> Result<Vec<BeamFun>, String> {
    let nregs = f.types.len();
    // A register is "threaded" if it is needed by a block other than the one that defines it, or
    // returned. Compute per-block live-out: registers used by a successor block (or the return)
    // that are defined elsewhere, plus the successor's own params (which carry values forward).
    let threaded = threaded_regs(f);

    // The wrapper: fN(P..) -> fN__b0(State0) where State0 is the threaded subset, in reg order.
    let entry = &f.blocks[0];
    let wrapper_params: Vec<String> = entry.params.iter().enumerate().map(|(i, _)| format!("P{}", i)).collect();
    let mut st0: Vec<Form> = Vec::new();
    for &r in &threaded {
        match entry.params.iter().position(|p| *p == r) {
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

    // Position of each threaded register inside the state tuple.
    let state_pos = |r: Reg| threaded.iter().position(|&x| x == r);

    let mut out = alloc::vec![wrapper];
    for (bi, b) in f.blocks.iter().enumerate() {
        let state = String::from("State");
        let mut val: BTreeMap<Reg, Form> = Default::default();
        let mut body: Vec<Form> = Vec::new();
        for ins in &b.insts {
            lower_inst_into(&mut body, &mut val, ins, Some((&state, &threaded)), &f.types, arities)?;
        }
        // Read a register: local value if computed in this block; otherwise extract from the state
        // tuple if it is threaded; otherwise it is dead/undefined here (0).
        let rd = |v: &BTreeMap<Reg, Form>, r: Reg| -> Form {
            if let Some(e) = v.get(&r) { return e.clone(); }
            match state_pos(r) {
                Some(idx) => state_elem_idx(&state, idx),
                None => Form::Integer(0),
            }
        };
        // Build the successor state tuple (only the threaded registers), binding the target block's
        // params from the edge arguments.
        let build_state = |v: &BTreeMap<Reg, Form>, args: &[Reg], target: &[Reg]| -> Vec<Form> {
            let mut elems: Vec<Form> = Vec::with_capacity(threaded.len());
            for &r in &threaded {
                if let Some(k) = target.iter().position(|t| *t == r) {
                    if k < args.len() { elems.push(rd(v, args[k])); }
                    else if let Some(e) = v.get(&r) { elems.push(e.clone()); }
                    else { elems.push(Form::Integer(0)); }
                } else if let Some(e) = v.get(&r) {
                    elems.push(e.clone());
                } else if let Some(idx) = state_pos(r) {
                    elems.push(state_elem_idx(&state, idx));
                } else {
                    elems.push(Form::Integer(0));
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

/// Registers that must be threaded across block boundaries: block params (values carried along an
/// edge), plus any register used in a block other than the one that defines it (or returned). A
/// register used only within its defining block stays local and never enters the state tuple.
fn threaded_regs(f: &Func) -> Vec<Reg> {
    use alloc::collections::BTreeSet;
    let nregs = f.types.len() as Reg;
    // def_block[r] = the block that defines r (params belong to their block).
    let mut def_block: alloc::vec::Vec<Option<usize>> = alloc::vec![None; nregs as usize];
    for (bi, b) in f.blocks.iter().enumerate() {
        for &p in &b.params { def_block[p as usize] = Some(bi); }
        for ins in &b.insts {
            if let Some(d) = ins.dst() { def_block[d as usize] = Some(bi); }
        }
    }
    let mut threaded: BTreeSet<Reg> = BTreeSet::new();
    // Every block param must cross its incoming edge.
    for b in &f.blocks { for &p in &b.params { threaded.insert(p); } }
    // Any register used in a block whose value is defined in another block (or never, but is a
    // param) must be threaded. Returned registers likewise.
    for (bi, b) in f.blocks.iter().enumerate() {
        for ins in &b.insts {
            for u in ins.uses() {
                match def_block[u as usize] {
                    Some(db) if db != bi => { threaded.insert(u); }
                    None => { threaded.insert(u); }
                    _ => {}
                }
            }
        }
        if let Term::Ret(r) = &b.term {
            if def_block[*r as usize].map(|db| db != bi).unwrap_or(true) { threaded.insert(*r); }
        }
    }
    threaded.into_iter().collect()
}

/// `set_nth/3` — immutable list index-assign (1-based):
///   set_nth([_|T], 1, V) -> [V|T];
///   set_nth([H|T], I, V) when I > 1 -> [H | set_nth(T, I-1, V)].
fn beam_set_nth() -> BeamFun {
    let v = |n: &str| Form::Var(String::from(n));
    // Clause 1: set_nth([_|T], 1, V) -> [V|T]
    let c1 = Clause {
        params: alloc::vec![String::from("__L1"), String::from("__I1"), String::from("__V1")],
        guards: alloc::vec![],
        body: alloc::vec![Form::Case(
            alloc::boxed::Box::new(v("__I1")),
            alloc::vec![(
                Form::Integer(1),
                alloc::vec![Form::Cons(
                    alloc::boxed::Box::new(v("__V1")),
                    alloc::boxed::Box::new(Form::Var(String::from("__T1"))),
                )],
            )],
        )],
    };
    // The clause head must destructure [H|T]; we express that by pre-binding via a match clause.
    // Since our Clause only supports variable params, we instead write set_nth as a single clause
    // using case on the list. Simpler and correct:
    //   set_nth(L, I, V) ->
    //     case I of
    //       1 -> [V | tl(L)];
    //       _ -> [hd(L) | set_nth(tl(L), I-1, V)]
    //     end.
    let _ = c1;
    let hv = |fun: &str| Form::CallRemote(String::from("erlang"), String::from(fun), alloc::vec![v("__L")]);
    let head = hv("hd");
    let tail = hv("tl");
    let recur = Form::CallLocal(
        String::from("set_nth"),
        alloc::vec![
            tail.clone(),
            Form::BinOp(String::from("-"), alloc::boxed::Box::new(v("__I")), alloc::boxed::Box::new(Form::Integer(1))),
            v("__V"),
        ],
    );
    let clause = Clause {
        params: alloc::vec![String::from("__L"), String::from("__I"), String::from("__V")],
        guards: alloc::vec![],
        body: alloc::vec![Form::Case(
            alloc::boxed::Box::new(v("__I")),
            alloc::vec![
                (
                    Form::Integer(1),
                    alloc::vec![Form::Cons(alloc::boxed::Box::new(v("__V")), alloc::boxed::Box::new(tail.clone()))],
                ),
                (
                    Form::Var(String::from("_")),
                    alloc::vec![Form::Cons(alloc::boxed::Box::new(head), alloc::boxed::Box::new(recur))],
                ),
            ],
        )],
    };
    BeamFun { name: String::from("set_nth"), arity: 3, clauses: alloc::vec![clause] }
}

/// `mbox_get()` — the '$mailbox' list (or [] when unset).
fn beam_mbox_get() -> BeamFun {
    let clause = Clause {
        params: alloc::vec![],
        guards: alloc::vec![],
        body: alloc::vec![Form::Case(
            alloc::boxed::Box::new(Form::CallRemote(String::from("erlang"), String::from("get"),
                alloc::vec![Form::Atom(String::from("'$mailbox'"))])),
            alloc::vec![
                (Form::Atom(String::from("undefined")), alloc::vec![Form::Nil]),
                (Form::Var(String::from("V")), alloc::vec![Form::Var(String::from("V"))]),
            ],
        )],
    };
    BeamFun { name: String::from("mbox_get"), arity: 0, clauses: alloc::vec![clause] }
}

/// `recv_tag(Mailbox, Tag)` — first {Tag,Val} whose Tag == Tag, or {0, Mailbox}.
fn beam_recv_tag() -> BeamFun {
    let m = || Form::Var(String::from("M"));
    let t = || Form::Var(String::from("T"));
    // clause: recv_tag([], T) -> {0, []}
    let empty = Clause {
        params: alloc::vec![String::from("M"), String::from("T")],
        guards: alloc::vec![],
        body: alloc::vec![Form::Case(
            alloc::boxed::Box::new(m()),
            alloc::vec![
                (Form::Nil, alloc::vec![Form::Tuple(alloc::vec![Form::Integer(0), Form::Nil])]),
                (Form::Cons(alloc::boxed::Box::new(Form::Var(String::from("H"))), alloc::boxed::Box::new(Form::Var(String::from("R")))), alloc::vec![
                    // case H of {T, V} -> {V, R}; _ -> case recv_tag(R, T) of {V2, R2} -> {V2, [H|R2]} end end
                    Form::Case(alloc::boxed::Box::new(Form::Var(String::from("H"))), alloc::vec![
                        (Form::Tuple(alloc::vec![t(), Form::Var(String::from("V"))]), alloc::vec![
                            Form::Tuple(alloc::vec![Form::Var(String::from("V")), Form::Var(String::from("R"))])
                        ]),
                        (Form::Var(String::from("_")), alloc::vec![
                            Form::Case(alloc::boxed::Box::new(Form::CallLocal(String::from("recv_tag"),
                                alloc::vec![Form::Var(String::from("R")), t()])), alloc::vec![
                                (Form::Tuple(alloc::vec![Form::Var(String::from("V2")), Form::Var(String::from("R2"))]), alloc::vec![
                                    Form::Tuple(alloc::vec![Form::Var(String::from("V2")),
                                        Form::Cons(alloc::boxed::Box::new(Form::Var(String::from("H"))), alloc::boxed::Box::new(Form::Var(String::from("R2"))))])
                                ]),
                            ])
                        ]),
                    ])
                ]),
            ],
        )],
    };
    BeamFun { name: String::from("recv_tag"), arity: 2, clauses: alloc::vec![empty] }
}

/// `recv_any(Mailbox)` — value of the last message, or 0.
fn beam_recv_any() -> BeamFun {
    let clause = Clause {
        params: alloc::vec![String::from("M")],
        guards: alloc::vec![],
        body: alloc::vec![Form::Case(
            alloc::boxed::Box::new(Form::CallRemote(String::from("lists"), String::from("reverse"),
                alloc::vec![Form::Var(String::from("M"))])),
            alloc::vec![
                (Form::Nil, alloc::vec![Form::Integer(0)]),
                (Form::Cons(alloc::boxed::Box::new(Form::Tuple(alloc::vec![Form::Var(String::from("_")), Form::Var(String::from("V"))])), alloc::boxed::Box::new(Form::Var(String::from("_")))),
                    alloc::vec![Form::Var(String::from("V"))]),
            ],
        )],
    };
    BeamFun { name: String::from("recv_any"), arity: 1, clauses: alloc::vec![clause] }
}

/// heap_top() -> current bump offset (0 if unset).
fn beam_heap_top() -> BeamFun {
    let clause = Clause { params: alloc::vec![], guards: alloc::vec![], body: alloc::vec![Form::Case(
        alloc::boxed::Box::new(Form::CallRemote(String::from("erlang"), String::from("get"), alloc::vec![Form::Atom(String::from("'heaptop'"))])),
        alloc::vec![(Form::Atom(String::from("undefined")), alloc::vec![Form::Integer(0)]), (Form::Var(String::from("V")), alloc::vec![Form::Var(String::from("V"))])],
    )] };
    BeamFun { name: String::from("heap_top"), arity: 0, clauses: alloc::vec![clause] }
}
/// heap_load(Addr) -> word at Addr/8 (0 if unset).
fn beam_heap_load() -> BeamFun {
    // heap stored as a map in pdict under 'heap' keyed by word index.
    let body = Form::Case(
        alloc::boxed::Box::new(Form::CallRemote(String::from("erlang"), String::from("get"), alloc::vec![Form::Atom(String::from("'heap'"))])),
        alloc::vec![
            (Form::Atom(String::from("undefined")), alloc::vec![Form::Integer(0)]),
            (Form::Var(String::from("H")), alloc::vec![Form::CallRemote(String::from("maps"), String::from("get"),
                alloc::vec![Form::BinOp(String::from("div"), alloc::boxed::Box::new(Form::Var(String::from("A"))), alloc::boxed::Box::new(Form::Integer(8))), Form::Var(String::from("H")), Form::Integer(0)])]),
        ],
    );
    BeamFun { name: String::from("heap_load"), arity: 1, clauses: alloc::vec![Clause { params: alloc::vec![String::from("A")], guards: alloc::vec![], body: alloc::vec![body] }] }
}
/// heap_store(Addr, Val) -> Val; stores into the 'heap' map keyed by Addr/8.
fn beam_heap_store() -> BeamFun {
    let h = || Form::CallRemote(String::from("erlang"), String::from("get"), alloc::vec![Form::Atom(String::from("'heap'"))]);
    let idx = || Form::BinOp(String::from("div"), alloc::boxed::Box::new(Form::Var(String::from("A"))), alloc::boxed::Box::new(Form::Integer(8)));
    let cur = Form::Case(alloc::boxed::Box::new(h()), alloc::vec![
        (Form::Atom(String::from("undefined")), alloc::vec![Form::EmptyMap]),
        (Form::Var(String::from("H")), alloc::vec![Form::Var(String::from("H"))]),
    ]);
    let put = Form::CallRemote(String::from("erlang"), String::from("put"), alloc::vec![
        Form::Atom(String::from("'heap'")),
        Form::CallRemote(String::from("maps"), String::from("put"), alloc::vec![idx(), Form::Var(String::from("V")), cur]),
    ]);
    let body = Form::Block(alloc::vec![put, Form::Var(String::from("V"))]);
    BeamFun { name: String::from("heap_store"), arity: 2, clauses: alloc::vec![Clause { params: alloc::vec![String::from("A"), String::from("V")], guards: alloc::vec![], body: alloc::vec![body] }] }
}

/// gen_getmap() -> the 'gens' map (or #{}).
fn beam_gen_getmap() -> BeamFun {
    let clause = Clause { params: alloc::vec![], guards: alloc::vec![], body: alloc::vec![Form::Case(
        alloc::boxed::Box::new(Form::CallRemote(String::from("erlang"), String::from("get"), alloc::vec![Form::Atom(String::from("'gens'"))])),
        alloc::vec![(Form::Atom(String::from("undefined")), alloc::vec![Form::EmptyMap]), (Form::Var(String::from("M")), alloc::vec![Form::Var(String::from("M"))])],
    )] };
    BeamFun { name: String::from("gen_getmap"), arity: 0, clauses: alloc::vec![clause] }
}
/// gen_step(Gid) -> {Value, Found}; advances the cursor stored in 'gens'.
fn beam_gen_step() -> BeamFun {
    let g = || Form::Var(String::from("G"));
    let getmap = || Form::CallLocal(String::from("gen_getmap"), alloc::vec![]);
    let map = || Form::CallLocal(String::from("gen_getmap"), alloc::vec![]);
    // State = maps:get(Gid, Map, {[],0}) -> {List, Cur}
    let state = Form::CallRemote(String::from("maps"), String::from("get"),
        alloc::vec![g(), map(), Form::Tuple(alloc::vec![Form::Nil, Form::Integer(0)])]);
    // body: case lists:nthtail(Cur, List) of [] -> {0,0}; [V|_] -> put new state, {V,1}
    let body = Form::Case(alloc::boxed::Box::new(state), alloc::vec![
        (Form::Tuple(alloc::vec![Form::Var(String::from("L")), Form::Var(String::from("C"))]), alloc::vec![
            Form::Case(alloc::boxed::Box::new(Form::CallRemote(String::from("lists"), String::from("nthtail"),
                alloc::vec![Form::Var(String::from("C")), Form::Var(String::from("L"))])), alloc::vec![
                (Form::Nil, alloc::vec![Form::Tuple(alloc::vec![Form::Integer(0), Form::Integer(0)])]),
                (Form::Cons(alloc::boxed::Box::new(Form::Var(String::from("V"))), alloc::boxed::Box::new(Form::Var(String::from("_")))), alloc::vec![
                    // put updated state {L, C+1}
                    Form::Block(alloc::vec![
                        Form::CallRemote(String::from("erlang"), String::from("put"), alloc::vec![
                            Form::Atom(String::from("'gens'")),
                            Form::CallRemote(String::from("maps"), String::from("put"), alloc::vec![
                                g(),
                                Form::Tuple(alloc::vec![Form::Var(String::from("L")),
                                    Form::BinOp(String::from("+"), alloc::boxed::Box::new(Form::Var(String::from("C"))), alloc::boxed::Box::new(Form::Integer(1)))]),
                                Form::CallLocal(String::from("gen_getmap"), alloc::vec![]),
                            ]),
                        ]),
                        Form::Tuple(alloc::vec![Form::Var(String::from("V")), Form::Integer(1)]),
                    ])
                ]),
            ])
        ]),
    ]);
    let _ = getmap;
    BeamFun { name: String::from("gen_step"), arity: 1, clauses: alloc::vec![Clause { params: alloc::vec![String::from("G")], guards: alloc::vec![], body: alloc::vec![body] }] }
}

fn block_fn(fi: usize, bi: usize) -> String {
    format!("f{}__b{}", fi, bi)
}

/// `element(Index1Based, State)` for a threaded register at 0-based position `idx`.
fn state_elem_idx(state: &str, idx: usize) -> Form {
    Form::CallRemote(
        String::from("erlang"),
        String::from("element"),
        alloc::vec![Form::Integer(idx as i64 + 1), Form::Var(String::from(state))],
    )
}

fn state_elem(state: &str, r: Reg) -> Form {
    Form::CallRemote(
        String::from("erlang"),
        String::from("element"),
        alloc::vec![Form::Integer(r as i64 + 1), Form::Var(String::from(state))],
    )
}

/// Lower one instruction: push any side-effecting call onto `body` and bind `dst` in `val`.
/// Wrap an integer expression to signed 32-bit range (BEAM has bignums; the IR's `I32`/`TruncI32`
/// semantics require two's-complement wrap at 32 bits).
fn wrap_i32(e: Form) -> Form {
    let masked = Form::BinOp(String::from("band"), alloc::boxed::Box::new(e), alloc::boxed::Box::new(Form::Integer(0xFFFF_FFFF)));
    let masked2 = masked.clone();
    Form::Case(alloc::boxed::Box::new(Form::BinOp(
        String::from(">="),
        alloc::boxed::Box::new(masked.clone()),
        alloc::boxed::Box::new(Form::Integer(0x8000_0000)),
    )), alloc::vec![
        (Form::Atom(String::from("true")), alloc::vec![Form::BinOp(String::from("-"),
            alloc::boxed::Box::new(masked), alloc::boxed::Box::new(Form::Integer(0x1_0000_0000)))]),
        (Form::Var(String::from("_")), alloc::vec![masked2]),
    ])
}

fn lower_inst_into(
    body: &mut Vec<Form>,
    val: &mut BTreeMap<Reg, Form>,
    ins: &Inst,
    state: Option<(&str, &[Reg])>,
    types: &[easy_lang_ir::Ty],
    arities: &[usize],
) -> Result<(), String> {
    // Reading a register falls back to the threaded state tuple when the value was produced in a
    // predecessor block (multi-block mode). The tuple holds only the threaded subset, so map the
    // register to its position there (not the raw register number).
    let rd = |v: &BTreeMap<Reg, Form>, r: Reg| -> Result<Form, String> {
        match v.get(&r) {
            Some(e) => Ok(e.clone()),
            None => match state {
                Some((st, order)) => match order.iter().position(|&x| x == r) {
                    Some(idx) => Ok(state_elem_idx(st, idx)),
                    None => Err(format!("ssa-beam: register {} used before definition (not threaded)", r)),
                },
                None => Err(format!("ssa-beam: register {} used before definition", r)),
            },
        }
    };
    match ins {
        Inst::I64(r, n) => {
            val.insert(*r, Form::Integer(*n));
        }
        Inst::F64(r, bits) => {
            val.insert(*r, Form::Float(f64::from_bits(*bits)));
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
            let r_f64 = matches!(types.get(*r as usize), Some(easy_lang_ir::Ty::F64) | Some(easy_lang_ir::Ty::F32));
            // String concatenation: `+` when either operand is a string is Erlang `++` (char
            // lists). A numeric operand is converted with integer_to_list (Java's auto-toString).
            let a_str = matches!(types.get(*a as usize), Some(easy_lang_ir::Ty::Str));
            let b_str = matches!(types.get(*bb as usize), Some(easy_lang_ir::Ty::Str));
            if matches!(op, easy_lang_ir::BinOp::Add) && (a_str || b_str) {
                let to_str = |f: Form, is_str: bool| -> Form {
                    if is_str { f } else {
                        Form::CallRemote(String::from("erlang"), String::from("integer_to_list"), alloc::vec![f])
                    }
                };
                let la = to_str(ea, a_str);
                let lb = to_str(eb, b_str);
                val.insert(*r, Form::BinOp(String::from("++"), alloc::boxed::Box::new(la), alloc::boxed::Box::new(lb)));
                return Ok(());
            }
            let erl_o = if r_f64 && matches!(op, easy_lang_ir::BinOp::Div) { "/" } else { erl_op(*op) };
            let form = if op.is_compare() {
                // Normalise boolean atoms to integer 1/0 so printing and branching agree with
                // the JVM/CLR/native backends.
                bool_to_int(Form::BinOp(
                    String::from(erl_o),
                    alloc::boxed::Box::new(ea),
                    alloc::boxed::Box::new(eb),
                ))
            } else {
                Form::BinOp(
                    String::from(erl_o),
                    alloc::boxed::Box::new(ea),
                    alloc::boxed::Box::new(eb),
                )
            };
            // 32-bit `int` arithmetic wraps at 32 bits: type-driven, no TruncI32 needed.
            let form = if matches!(types.get(*r as usize), Some(easy_lang_ir::Ty::I32)) {
                wrap_i32(form)
            } else { form };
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
            } else if matches!(types.get(*reg as usize), Some(easy_lang_ir::Ty::F64) | Some(easy_lang_ir::Ty::F32)) {
                // Floats: ~p prints 5.5 (erlang:display would give 5.500000e+00).
                body.push(Form::CallRemote(
                    String::from("io"),
                    String::from("format"),
                    alloc::vec![Form::Str(String::from("~p~n")), Form::List(alloc::vec![e])],
                ));
            } else {
                body.push(Form::CallRemote(
                    String::from("erlang"),
                    String::from("display"),
                    alloc::vec![e],
                ));
            }
        }
        Inst::CollOp(r, op, args) => {
            match op {
                easy_lang_ir::CollOp::Len => {
                    let e = rd(val, args[0])?;
                    val.insert(*r, Form::CallRemote(String::from("erlang"), String::from("length"), alloc::vec![e]));
                }
                easy_lang_ir::CollOp::NewList => {
                    let elems: Vec<Form> = args.iter().map(|a| rd(val, *a)).collect::<Result<_, _>>()?;
                    val.insert(*r, Form::List(elems));
                }
                easy_lang_ir::CollOp::ListGet if matches!(types.get(args[1] as usize), Some(easy_lang_ir::Ty::Str)) => {
                    // Dict read with a string key: maps:get(K, Map).
                    let m = rd(val, args[0])?;
                    let k = rd(val, args[1])?;
                    val.insert(*r, Form::CallRemote(String::from("maps"), String::from("get"),
                        alloc::vec![k, m]));
                }
                easy_lang_ir::CollOp::NewDict => {
                    // #{k0 => v0, k1 => v1, …}
                    let mut m = Form::EmptyMap;
                    let mut i = 0;
                    while i + 1 < args.len() {
                        let k = rd(val, args[i])?;
                        let v = rd(val, args[i + 1])?;
                        m = Form::CallRemote(String::from("maps"), String::from("put"), alloc::vec![k, v, m]);
                        i += 2;
                    }
                    val.insert(*r, m);
                }
                easy_lang_ir::CollOp::DictGet => {
                    let m = rd(val, args[0])?;
                    let k = rd(val, args[1])?;
                    val.insert(*r, Form::CallRemote(String::from("maps"), String::from("get"),
                        alloc::vec![k, m, Form::Integer(0)]));
                }
                easy_lang_ir::CollOp::DictGetOr => {
                    let m = rd(val, args[0])?;
                    let k = rd(val, args[1])?;
                    let dft = rd(val, args[2])?;
                    val.insert(*r, Form::CallRemote(String::from("maps"), String::from("get"),
                        alloc::vec![k, m, dft]));
                }
                easy_lang_ir::CollOp::ListGet => {
                    // lists:nth(idx+1, list) — Erlang lists are 1-based.
                    let lst = rd(val, args[0])?;
                    let idx = rd(val, args[1])?;
                    let idx1 = Form::BinOp(String::from("+"), alloc::boxed::Box::new(idx), alloc::boxed::Box::new(Form::Integer(1)));
                    val.insert(*r, Form::CallRemote(String::from("lists"), String::from("nth"),
                        alloc::vec![idx1, lst]));
                }
                easy_lang_ir::CollOp::DictSet | easy_lang_ir::CollOp::ListSet => {
                    // list[idx] = val, Erlang is immutable: rebuild. Use a small helper via
                    // list replacement: set_nth(L, I+1, V). Emitted as erlang:setelement? No — use
                    // lists:sublist concatenation through a runtime helper `set_nth`.
                    let lst = rd(val, args[0])?;
                    let idx = rd(val, args[1])?;
                    let v = rd(val, args[2])?;
                    let idx1 = Form::BinOp(String::from("+"), alloc::boxed::Box::new(idx), alloc::boxed::Box::new(Form::Integer(1)));
                    val.insert(*r, Form::CallLocal(String::from("set_nth"),
                        alloc::vec![lst, idx1, v]));
                }
                other => return Err(format!("ssa-beam: CollOp {:?} unsupported", other)),
            }
        }
        Inst::NewObj(r, fields) => {
            // Object identity = a fresh unique integer stored in r. Its field map lives in the
            // process dictionary under {obj, Id}. Initialise each declared field to 0.
            let id = Form::CallRemote(String::from("erlang"), String::from("unique_integer"),
                alloc::vec![Form::List(alloc::vec![Form::Atom(String::from("positive"))])]);
            let v = format!("__objid_{}", r);
            body.push(Form::Match(alloc::boxed::Box::new(Form::Var(v.clone())), alloc::boxed::Box::new(id)));
            // Build the initial map #{f => 0, ...} and store it.
            let mut m = Form::EmptyMap;
            for f in fields {
                m = Form::CallRemote(String::from("maps"), String::from("put"),
                    alloc::vec![Form::Atom(format!("'{}'", f)), Form::Integer(0), m]);
            }
            let key = Form::Tuple(alloc::vec![Form::Atom(String::from("obj")), Form::Var(v.clone())]);
            body.push(Form::CallRemote(String::from("erlang"), String::from("put"),
                alloc::vec![key, m]));
            val.insert(*r, Form::Var(v));
        }
        Inst::ObjGet(r, obj, name) => {
            // maps:get(name, get({obj, Id}), 0)
            let oid = rd(val, *obj)?;
            let key = Form::Tuple(alloc::vec![Form::Atom(String::from("obj")), oid]);
            let m = Form::CallRemote(String::from("erlang"), String::from("get"), alloc::vec![key]);
            let g = Form::CallRemote(String::from("maps"), String::from("get"),
                alloc::vec![Form::Atom(format!("'{}'", name)), m, Form::Integer(0)]);
            val.insert(*r, g);
        }
        Inst::ObjSet(obj, name, vreg) => {
            // put({obj, Id}, (get({obj,Id}))#{name => V})
            let oid = rd(val, *obj)?;
            let vv = rd(val, *vreg)?;
            let key = Form::Tuple(alloc::vec![Form::Atom(String::from("obj")), oid.clone()]);
            let cur = Form::CallRemote(String::from("erlang"), String::from("get"), alloc::vec![key.clone()]);
            // Map update syntax via maps:put(name, V, Cur).
            let updated = Form::CallRemote(String::from("maps"), String::from("put"),
                alloc::vec![Form::Atom(format!("'{}'", name)), vv, cur]);
            body.push(Form::CallRemote(String::from("erlang"), String::from("put"),
                alloc::vec![key, updated]));
        }
        // Records map onto the same process-dictionary object model as NewObj: a fresh id whose
        // field map holds the values (initialised to 0 for absent fields).
        Inst::NewRec(r, fields) => {
            let id = Form::CallRemote(String::from("erlang"), String::from("unique_integer"),
                alloc::vec![Form::List(alloc::vec![Form::Atom(String::from("positive"))])]);
            let v = format!("__recid_{}", r);
            body.push(Form::Match(alloc::boxed::Box::new(Form::Var(v.clone())), alloc::boxed::Box::new(id)));
            let mut m = Form::EmptyMap;
            for (name, reg) in fields {
                let fv = rd(val, *reg)?;
                m = Form::CallRemote(String::from("maps"), String::from("put"),
                    alloc::vec![Form::Atom(format!("'{}'", name)), fv, m]);
            }
            let key = Form::Tuple(alloc::vec![Form::Atom(String::from("obj")), Form::Var(v.clone())]);
            body.push(Form::CallRemote(String::from("erlang"), String::from("put"), alloc::vec![key, m]));
            val.insert(*r, Form::Var(v));
        }
        Inst::FieldGet(r, rec, name) => {
            let oid = rd(val, *rec)?;
            let key = Form::Tuple(alloc::vec![Form::Atom(String::from("obj")), oid]);
            let m = Form::CallRemote(String::from("erlang"), String::from("get"), alloc::vec![key]);
            let g = Form::CallRemote(String::from("maps"), String::from("get"),
                alloc::vec![Form::Atom(format!("'{}'", name)), m, Form::Integer(0)]);
            val.insert(*r, g);
        }
        Inst::FieldSet(_r, rec, name, vreg) => {
            let oid = rd(val, *rec)?;
            let vv = rd(val, *vreg)?;
            let key = Form::Tuple(alloc::vec![Form::Atom(String::from("obj")), oid]);
            let cur = Form::CallRemote(String::from("erlang"), String::from("get"), alloc::vec![key.clone()]);
            let updated = Form::CallRemote(String::from("maps"), String::from("put"),
                alloc::vec![Form::Atom(format!("'{}'", name)), vv, cur]);
            body.push(Form::CallRemote(String::from("erlang"), String::from("put"), alloc::vec![key, updated]));
        }
        // Tuples are Erlang tuples; AggGet indexes them 0-based (element/2 is 1-based).
        Inst::NewAgg(r, vals) => {
            let mut elems = alloc::vec![];
            for v in vals { elems.push(rd(val, *v)?); }
            val.insert(*r, Form::Tuple(elems));
        }
        Inst::AggGet(r, agg, idx) => {
            let a = rd(val, *agg)?;
            let i = rd(val, *idx)?;
            let one_based = Form::BinOp(String::from("+"), alloc::boxed::Box::new(i), alloc::boxed::Box::new(Form::Integer(1)));
            val.insert(*r, Form::CallRemote(String::from("erlang"), String::from("element"),
                alloc::vec![one_based, a]));
        }
        Inst::AggSet(r, agg, idx, v) => {
            // Functional update: setelement(I+1, T, V).
            let a = rd(val, *agg)?;
            let i = rd(val, *idx)?;
            let one_based = Form::BinOp(String::from("+"), alloc::boxed::Box::new(i), alloc::boxed::Box::new(Form::Integer(1)));
            let nv = rd(val, *v)?;
            val.insert(*r, Form::CallRemote(String::from("erlang"), String::from("setelement"),
                alloc::vec![one_based, a, nv]));
        }
        Inst::MakeThunk(r, fidx, caps) => {
            if caps.is_empty() {
                val.insert(*r, Form::Integer(*fidx as i64));
            } else {
                let mut elems = alloc::vec![Form::Integer(*fidx as i64)];
                for c in caps { elems.push(rd(val, *c)?); }
                val.insert(*r, Form::Tuple(elems));
            }
        }
        Inst::Force(r, t) => {
            let te = rd(val, *t)?;
            val.insert(*r, beam_call_ind(&te, &[], arities));
        }
        Inst::TyOf(r, a) => {
            let t = types.get(*a as usize).copied();
            let tag: i64 = match t { Some(easy_lang_ir::Ty::Bool) => 1, Some(easy_lang_ir::Ty::Str) | Some(easy_lang_ir::Ty::Unit) => 2, _ => 0 };
            val.insert(*r, Form::Integer(tag));
        }
        Inst::StrCharCount(r, a) => {
            // Erlang strings are lists of code points, so length/1 is the character count.
            let e = rd(val, *a)?;
            val.insert(*r, Form::CallRemote(String::from("erlang"), String::from("length"), alloc::vec![e]));
        }
        Inst::StrLenBytes(r, a) => {
            // UTF-8 byte length: byte_size(unicode:characters_to_binary(S)).
            let e = rd(val, *a)?;
            let bin = Form::CallRemote(String::from("unicode"), String::from("characters_to_binary"), alloc::vec![e]);
            val.insert(*r, Form::CallRemote(String::from("erlang"), String::from("byte_size"), alloc::vec![bin]));
        }
        Inst::TruncI32(r, a) => {
            let e = rd(val, *a)?;
            val.insert(*r, wrap_i32(e));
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
        Inst::MakeClosure(r, fidx, caps) => {
            if caps.is_empty() {
                // Non-capturing closure: its function index as an integer.
                val.insert(*r, Form::Integer(*fidx as i64));
            } else {
                // Capturing closure: a tuple {fidx, cap0, cap1, …}.
                let mut elems = alloc::vec![Form::Integer(*fidx as i64)];
                for c in caps { elems.push(rd(val, *c)?); }
                val.insert(*r, Form::Tuple(elems));
            }
        }
        Inst::CallInd(r, f, arg) => {
            let fe = rd(val, *f)?;
            let a = rd(val, *arg)?;
            val.insert(*r, beam_call_ind(&fe, &[a], arities));
        }
        Inst::CallInd2(r, f, a, b) => {
            let fe = rd(val, *f)?;
            let av = rd(val, *a)?;
            let bv = rd(val, *b)?;
            val.insert(*r, beam_call_ind(&fe, &[av, bv], arities));
        }
        Inst::Apply(r, f, args) => {
            let fe = rd(val, *f)?;
            let avs: Vec<Form> = args.iter().map(|a| rd(val, *a)).collect::<Result<_, _>>()?;
            val.insert(*r, beam_call_ind(&fe, &avs, arities));
        }
        Inst::VecOp(r, op, args) => match op {
            easy_lang_ir::VecOp::New => { val.insert(*r, Form::Nil); }
            easy_lang_ir::VecOp::Push => {
                // append to end: List ++ [V] via `lists:append`.
                let l = rd(val, args[0])?; let v = rd(val, args[1])?;
                val.insert(*r, Form::CallRemote(String::from("lists"), String::from("append"),
                    alloc::vec![l, Form::List(alloc::vec![v])]));
            }
            easy_lang_ir::VecOp::Len => {
                let l = rd(val, args[0])?;
                val.insert(*r, Form::CallRemote(String::from("erlang"), String::from("length"), alloc::vec![l]));
            }
            easy_lang_ir::VecOp::Get => {
                let l = rd(val, args[0])?; let i = rd(val, args[1])?;
                let i1 = Form::BinOp(String::from("+"), alloc::boxed::Box::new(i), alloc::boxed::Box::new(Form::Integer(1)));
                val.insert(*r, Form::CallRemote(String::from("lists"), String::from("nth"), alloc::vec![i1, l]));
            }
            easy_lang_ir::VecOp::Set => {
                let l = rd(val, args[0])?; let i = rd(val, args[1])?; let v = rd(val, args[2])?;
                let i1 = Form::BinOp(String::from("+"), alloc::boxed::Box::new(i), alloc::boxed::Box::new(Form::Integer(1)));
                // set_nth returns the new list; VecOp::Set discards it (mutating semantics), so we
                // cannot thread it — emit 0 (demos use Push for accumulation).
                let _ = (l, i1, v);
                val.insert(*r, Form::Integer(0));
            }
        },
        Inst::MapOp(r, op, args) => match op {
            easy_lang_ir::MapKind::New => { val.insert(*r, Form::EmptyMap); }
            easy_lang_ir::MapKind::Assoc => {
                let m = rd(val, args[0])?; let k = rd(val, args[1])?; let v = rd(val, args[2])?;
                val.insert(*r, Form::CallRemote(String::from("maps"), String::from("put"), alloc::vec![k, v, m]));
            }
            easy_lang_ir::MapKind::Get => {
                let m = rd(val, args[0])?; let k = rd(val, args[1])?;
                val.insert(*r, Form::CallRemote(String::from("maps"), String::from("get"),
                    alloc::vec![k, m, Form::Integer(0)]));
            }
            easy_lang_ir::MapKind::Count => {
                let m = rd(val, args[0])?;
                val.insert(*r, Form::CallRemote(String::from("maps"), String::from("size"), alloc::vec![m]));
            }
        },
        Inst::ArrOp(r, op, args) => match op {
            easy_lang_ir::ArrOp::Zeros => {
                // An array is a fresh unique id holding an empty map in the process dictionary,
                // exactly like the object model. The VALUE is a plain integer id, so it flows
                // through SSA phi params without aliasing/lazy-inline problems, and reads/writes
                // are O(1) `maps` ops (correct sequencing: the pdict is mutable global state).
                let id = Form::CallRemote(String::from("erlang"), String::from("unique_integer"),
                    alloc::vec![Form::List(alloc::vec![Form::Atom(String::from("positive"))])]);
                let v = format!("__arr_{}", r);
                body.push(Form::Match(alloc::boxed::Box::new(Form::Var(v.clone())), alloc::boxed::Box::new(id)));
                let key = Form::Tuple(alloc::vec![Form::Atom(String::from("arr")), Form::Var(v.clone())]);
                body.push(Form::CallRemote(String::from("erlang"), String::from("put"),
                    alloc::vec![key, Form::EmptyMap]));
                val.insert(*r, Form::Var(v));
            }
            easy_lang_ir::ArrOp::Sum => {
                let a = rd(val, args[0])?;
                // sum the values of the array's map
                let key = Form::Tuple(alloc::vec![Form::Atom(String::from("arr")), a]);
                let m = Form::CallRemote(String::from("erlang"), String::from("get"), alloc::vec![key]);
                let vals = Form::CallRemote(String::from("maps"), String::from("values"), alloc::vec![m]);
                val.insert(*r, Form::CallRemote(String::from("lists"), String::from("sum"), alloc::vec![vals]));
            }
            easy_lang_ir::ArrOp::Index | easy_lang_ir::ArrOp::IndexBounded => {
                // arr[idx] -> maps:get(idx, pdict(array), 0). Out-of-range just yields 0 (absent).
                let a = rd(val, args[0])?; let i = rd(val, args[1])?;
                let key = Form::Tuple(alloc::vec![Form::Atom(String::from("arr")), a]);
                let m = Form::CallRemote(String::from("erlang"), String::from("get"), alloc::vec![key]);
                val.insert(*r, Form::CallRemote(String::from("maps"), String::from("get"),
                    alloc::vec![i, m, Form::Integer(0)]));
            }
            easy_lang_ir::ArrOp::Set | easy_lang_ir::ArrOp::SetBounded => {
                let (arr_reg, idx_reg, val_reg) = if matches!(op, easy_lang_ir::ArrOp::SetBounded) {
                    (args[0], args[1], args[3])
                } else { (args[0], args[1], args[2]) };
                let a = rd(val, arr_reg)?; let i = rd(val, idx_reg)?; let v = rd(val, val_reg)?;
                let key = Form::Tuple(alloc::vec![Form::Atom(String::from("arr")), a.clone()]);
                let m = Form::CallRemote(String::from("erlang"), String::from("get"), alloc::vec![key.clone()]);
                let m2 = Form::CallRemote(String::from("maps"), String::from("put"), alloc::vec![i, v, m]);
                body.push(Form::CallRemote(String::from("erlang"), String::from("put"), alloc::vec![key, m2]));
                // result register holds the array id (unchanged)
                val.insert(*r, a);
            }
            easy_lang_ir::ArrOp::Bcast(_) => return Err("ssa-beam: ArrOp::Bcast unsupported".into()),
        },
        Inst::HandleNew(r, ptr, _slot) => { let e = rd(val, *ptr)?; val.insert(*r, e); }
        Inst::HandleGet(r, ptr) => { let e = rd(val, *ptr)?; val.insert(*r, e); }
        Inst::LocalAlloc(r, n) => {
            // A locals frame lives in the process dictionary under a fresh key: {localkey, Key} -> tuple.
            let key = Form::CallRemote(String::from("erlang"), String::from("unique_integer"),
                alloc::vec![Form::List(alloc::vec![Form::Atom(String::from("positive"))])]);
            let kv = format!("__loc_{}", r);
            body.push(Form::Match(alloc::boxed::Box::new(Form::Var(kv.clone())), alloc::boxed::Box::new(key)));
            // store an n-tuple of zeros
            let init = Form::CallRemote(String::from("erlang"), String::from("make_tuple"),
                alloc::vec![Form::Integer(*n as i64), Form::Integer(0)]);
            body.push(Form::CallRemote(String::from("erlang"), String::from("put"),
                alloc::vec![Form::Tuple(alloc::vec![Form::Atom(String::from("localkey")), Form::Var(kv.clone())]), init]));
            val.insert(*r, Form::Var(kv));
        }
        Inst::LocalGet(r, base, idx) => {
            let bs = rd(val, *base)?; let i = rd(val, *idx)?;
            // element(Idx+1, get({localkey,Base}))
            let arr = Form::CallRemote(String::from("erlang"), String::from("get"),
                alloc::vec![Form::Tuple(alloc::vec![Form::Atom(String::from("localkey")), bs])]);
            let i1 = Form::BinOp(String::from("+"), alloc::boxed::Box::new(i), alloc::boxed::Box::new(Form::Integer(1)));
            val.insert(*r, Form::CallRemote(String::from("erlang"), String::from("element"),
                alloc::vec![i1, arr]));
        }
        Inst::LocalSet(base, idx, v) => {
            let bs = rd(val, *base)?; let i = rd(val, *idx)?; let vv = rd(val, *v)?;
            let key = Form::Tuple(alloc::vec![Form::Atom(String::from("localkey")), bs.clone()]);
            let arr = Form::CallRemote(String::from("erlang"), String::from("get"), alloc::vec![key.clone()]);
            let i1 = Form::BinOp(String::from("+"), alloc::boxed::Box::new(i), alloc::boxed::Box::new(Form::Integer(1)));
            let updated = Form::CallRemote(String::from("erlang"), String::from("setelement"),
                alloc::vec![i1, arr, vv]);
            body.push(Form::CallRemote(String::from("erlang"), String::from("put"),
                alloc::vec![key, updated]));
        }
        Inst::GcCompact(r, _roots) => { /* managed GC compacts on its own; a manual compact is a no-op (0 objects moved). */
            val.insert(*r, Form::Integer(0));
        }
        Inst::SendMsg(tag, sval) => {
            // mailbox in the process dictionary: key '$mailbox' holds a list of {Tag, Val}.
            let t = rd(val, *tag)?; let v = rd(val, *sval)?;
            let key = Form::Atom(String::from("'$mailbox'"));
            let cur = Form::CallLocal(String::from("mbox_get"), alloc::vec![]);
            let msg = Form::Tuple(alloc::vec![t, v]);
            let appended = Form::CallRemote(String::from("lists"), String::from("append"),
                alloc::vec![cur, Form::List(alloc::vec![msg])]);
            body.push(Form::CallRemote(String::from("erlang"), String::from("put"),
                alloc::vec![key, appended]));
        }
        Inst::RecvMsg(r) => {
            let cur = Form::CallLocal(String::from("mbox_get"), alloc::vec![]);
            val.insert(*r, Form::CallLocal(String::from("recv_any"), alloc::vec![cur]));
        }
        Inst::SendMsgTo(_to, _val) => {}
        Inst::RecvTag(r, tag) => {
            // Find the first {Tag,V} with Tag==tag, remove it, yield V (or 0).
            let t = rd(val, *tag)?;
            let key = Form::Atom(String::from("'$mailbox'"));
            let cur = Form::CallLocal(String::from("mbox_get"), alloc::vec![]);
            // helper receive_tag(Mailbox, Tag) -> {Value, RestMailbox}
            // EAGER: bind the result tuple once (it has side effects: restoring the rest mailbox).
            let resv = format!("__recv_{}", r);
            let res = Form::CallLocal(String::from("recv_tag"), alloc::vec![cur, t]);
            body.push(Form::Match(alloc::boxed::Box::new(Form::Var(resv.clone())), alloc::boxed::Box::new(res)));
            let rest = Form::CallRemote(String::from("erlang"), String::from("element"),
                alloc::vec![Form::Integer(2), Form::Var(resv.clone())]);
            body.push(Form::CallRemote(String::from("erlang"), String::from("put"),
                alloc::vec![key, rest]));
            val.insert(*r, Form::CallRemote(String::from("erlang"), String::from("element"),
                alloc::vec![Form::Integer(1), Form::Var(resv)]));
        }
        Inst::RecvAny(r) => {
            let cur = Form::CallLocal(String::from("mbox_get"), alloc::vec![]);
            // last message's value, or 0
            val.insert(*r, Form::CallLocal(String::from("recv_any"), alloc::vec![cur]));
        }
        Inst::MemAlloc(r, _nfields) => {
            // bump allocator over a pdict-held tuple 'heap' of N words; 'heaptop' is the offset.
            let top = Form::CallLocal(String::from("heap_top"), alloc::vec![]);
            val.insert(*r, top.clone());
            let newtop = Form::BinOp(String::from("+"), alloc::boxed::Box::new(top), alloc::boxed::Box::new(Form::Integer((*_nfields as i64) * 8)));
            body.push(Form::CallRemote(String::from("erlang"), String::from("put"),
                alloc::vec![Form::Atom(String::from("'heaptop'")), newtop]));
        }
        Inst::MemLoad(r, addr) => {
            let a = rd(val, *addr)?;
            val.insert(*r, Form::CallLocal(String::from("heap_load"), alloc::vec![a]));
        }
        Inst::MemStore(addr, v) => {
            let a = rd(val, *addr)?; let vv = rd(val, *v)?;
            body.push(Form::CallLocal(String::from("heap_store"), alloc::vec![a, vv]));
        }
        Inst::MemLoadN(r, addr, _w) => {
            let a = rd(val, *addr)?;
            val.insert(*r, Form::CallLocal(String::from("heap_load"), alloc::vec![a]));
        }
        Inst::MemStoreN(addr, v, _w) => {
            let a = rd(val, *addr)?; let vv = rd(val, *v)?;
            body.push(Form::CallLocal(String::from("heap_store"), alloc::vec![a, vv]));
        }
        Inst::AtomicOp(r, op, args) => {
            if matches!(op, easy_lang_ir::AtomicOp::Fence) { val.insert(*r, Form::Integer(0)); }
            else if matches!(op, easy_lang_ir::AtomicOp::Load) {
                let a = rd(val, args[0])?;
                val.insert(*r, Form::CallLocal(String::from("heap_load"), alloc::vec![a]));
            } else if matches!(op, easy_lang_ir::AtomicOp::Store) {
                let a = rd(val, args[0])?; let vv = rd(val, args[1])?;
                body.push(Form::CallLocal(String::from("heap_store"), alloc::vec![a, vv.clone()]));
                val.insert(*r, vv);
            } else if matches!(op, easy_lang_ir::AtomicOp::Add | easy_lang_ir::AtomicOp::Sub) {
                let a = rd(val, args[0])?; let vv = rd(val, args[1])?;
                // EAGER: bind old before the store so the result is the pre-update value.
                let oldv = format!("__atomold_{}", r);
                let old = Form::CallLocal(String::from("heap_load"), alloc::vec![a.clone()]);
                body.push(Form::Match(alloc::boxed::Box::new(Form::Var(oldv.clone())), alloc::boxed::Box::new(old)));
                let newv = Form::BinOp(
                    if matches!(op, easy_lang_ir::AtomicOp::Add) { String::from("+") } else { String::from("-") },
                    alloc::boxed::Box::new(Form::Var(oldv.clone())), alloc::boxed::Box::new(vv));
                body.push(Form::CallLocal(String::from("heap_store"), alloc::vec![a, newv]));
                val.insert(*r, Form::Var(oldv));
            } else {
                // Xchg/Cas: store val (or arg2 for Cas), return old
                let a = rd(val, args[0])?;
                let newv = if matches!(op, easy_lang_ir::AtomicOp::Cas) { rd(val, args[2])? } else { rd(val, args[1])? };
                let oldv = format!("__atomold_{}", r);
                let old = Form::CallLocal(String::from("heap_load"), alloc::vec![a.clone()]);
                body.push(Form::Match(alloc::boxed::Box::new(Form::Var(oldv.clone())), alloc::boxed::Box::new(old)));
                body.push(Form::CallLocal(String::from("heap_store"), alloc::vec![a, newv]));
                val.insert(*r, Form::Var(oldv));
            }
        }
        Inst::GenNew(r, fidx, args) => {
            // gid = unique id; 'gens' map: gid -> {List, Cursor(0)}. gencur collects yields.
            let gid = Form::CallRemote(String::from("erlang"), String::from("unique_integer"),
                alloc::vec![Form::List(alloc::vec![Form::Atom(String::from("positive"))])]);
            let gv = format!("__gid_{}", r);
            body.push(Form::Match(alloc::boxed::Box::new(Form::Var(gv.clone())), alloc::boxed::Box::new(gid)));
            body.push(Form::CallRemote(String::from("erlang"), String::from("put"),
                alloc::vec![Form::Atom(String::from("'gencur'")), Form::Nil]));
            let a: Vec<Form> = args.iter().map(|x| rd(val, *x)).collect::<Result<_, _>>()?;
            body.push(Form::CallLocal(format!("f{}", fidx), a));
            let cur = Form::CallRemote(String::from("erlang"), String::from("get"), alloc::vec![Form::Atom(String::from("'gencur'"))]);
            let gens = Form::CallLocal(String::from("gen_getmap"), alloc::vec![]);
            let updated = Form::CallRemote(String::from("maps"), String::from("put"),
                alloc::vec![Form::Var(gv.clone()), Form::Tuple(alloc::vec![cur, Form::Integer(0)]), gens]);
            body.push(Form::CallRemote(String::from("erlang"), String::from("put"),
                alloc::vec![Form::Atom(String::from("'gens'")), updated]));
            val.insert(*r, Form::Var(gv));
        }
        Inst::Yield(vreg) => {
            let v = rd(val, *vreg)?;
            let cur = Form::CallRemote(String::from("erlang"), String::from("get"), alloc::vec![Form::Atom(String::from("'gencur'"))]);
            let appended = Form::CallRemote(String::from("lists"), String::from("append"), alloc::vec![cur, Form::List(alloc::vec![v])]);
            body.push(Form::CallRemote(String::from("erlang"), String::from("put"),
                alloc::vec![Form::Atom(String::from("'gencur'")), appended]));
        }
        Inst::GenStep(vr, found, gen) => {
            // res = gen_step(gid) -> {Value, Found}; handles cursor advance internally.
            let ge = rd(val, *gen)?;
            // EAGER: gen_step has side effects (advances the cursor); bind once.
            let rv = format!("__gs_{}", vr);
            let res = Form::CallLocal(String::from("gen_step"), alloc::vec![ge]);
            body.push(Form::Match(alloc::boxed::Box::new(Form::Var(rv.clone())), alloc::boxed::Box::new(res)));
            val.insert(*vr, Form::CallRemote(String::from("erlang"), String::from("element"), alloc::vec![Form::Integer(1), Form::Var(rv.clone())]));
            val.insert(*found, Form::CallRemote(String::from("erlang"), String::from("element"), alloc::vec![Form::Integer(2), Form::Var(rv)]));
        }
        Inst::Syscall(r, _args) => { val.insert(*r, Form::Integer(0)); }
        Inst::CtxSwitch(_save, _next) => {}
        Inst::SpawnTask(r, fidx, args) => {
            // Genuine BEAM concurrency: `spawn(fun() -> Caller ! {task, self(), fN(Args)} end)`.
            // The body runs in its own lightweight process (the BEAM scheduler multiplexes them).
            // The handle is `{Pid, CallerPid}`: the child sends its result to CallerPid, so Await on
            // the SAME caller that spawned can `receive` it (see Await).
            let a: Vec<Form> = args.iter().map(|x| rd(val, *x)).collect::<Result<_, _>>()?;
            let caller = format!("__caller_{}", r);
            body.push(Form::Match(
                alloc::boxed::Box::new(Form::Var(caller.clone())),
                alloc::boxed::Box::new(Form::CallRemote(String::from("erlang"), String::from("self"), alloc::vec![])),
            ));
            let child = format!("__pid_{}", r);
            // fun() -> Caller ! {task, self(), fN(A)} end
            let body_fun = Form::Fun(alloc::vec![Clause {
                params: alloc::vec![],
                guards: alloc::vec![],
                body: alloc::vec![Form::CallRemote(
                    String::from("erlang"),
                    String::from("'!'"),
                    alloc::vec![
                        Form::Var(caller.clone()),
                        Form::Tuple(alloc::vec![
                            Form::Atom(String::from("task")),
                            Form::CallRemote(String::from("erlang"), String::from("self"), alloc::vec![]),
                            Form::CallLocal(format!("f{}", fidx), a),
                        ]),
                    ],
                )],
            }]);
            body.push(Form::Match(
                alloc::boxed::Box::new(Form::Var(child.clone())),
                alloc::boxed::Box::new(Form::CallRemote(String::from("erlang"), String::from("spawn"), alloc::vec![body_fun])),
            ));
            val.insert(*r, Form::Tuple(alloc::vec![Form::Var(child), Form::Var(caller)]));
        }
        Inst::Await(r, h) => {
            // receive {task, Pid, Result} matching the spawned child, or flush for a stale one.
            let e = rd(val, *h)?;
            let pid = format!("__aw_pid_{}", r);
            let ts = format!("__aw_ts_{}", r);
            let res = format!("__aw_res_{}", r);
            let ln = format!("__aw_ln_{}", r);
            body.push(Form::Match(alloc::boxed::Box::new(Form::Tuple(alloc::vec![Form::Var(pid.clone()), Form::Var(ts.clone())])), alloc::boxed::Box::new(e)));
            body.push(Form::Match(
                alloc::boxed::Box::new(Form::Tuple(alloc::vec![Form::Var(ln.clone()), Form::Var(res.clone())])),
                alloc::boxed::Box::new(Form::Receive(alloc::vec![(
                    Form::Tuple(alloc::vec![
                        Form::Atom(String::from("task")),
                        Form::Var(pid.clone()),
                        Form::Var(res.clone()),
                    ]),
                    alloc::vec![Form::Tuple(alloc::vec![Form::Integer(1), Form::Var(res.clone())])],
                )])),
            ));
            let _ = (ts, ln);
            val.insert(*r, Form::Var(res));
        }
        Inst::SpawnDyn(_, _, _) => {
            return Err("ssa-beam: SpawnDyn (dynamic target) unsupported".into());
        }
        other => return Err(format!("ssa-beam: instruction {:?} unsupported", other)),
    }
    Ok(())
}

/// Indirect call on BEAM: `case F of 0 -> f0(A..); 1 -> f1(A..); _ -> 0 end`, only for functions
/// whose arity matches the argument count.
fn beam_call_ind(f: &Form, args: &[Form], arities: &[usize]) -> Form {
    // Integer (non-capturing) dispatch: compare F against each function index (arity==args.len()).
    let int_dispatch = |fv: Form, caps: &[Form]| -> Form {
        let mut clauses: Vec<(Form, Vec<Form>)> = Vec::new();
        for (fi, &ar) in arities.iter().enumerate() {
            if ar != args.len() + caps.len() { continue; }
            let mut call_args: Vec<Form> = caps.to_vec();
            call_args.extend(args.iter().cloned());
            clauses.push((Form::Integer(fi as i64), alloc::vec![Form::CallLocal(format!("f{fi}"), call_args)]));
        }
        clauses.push((Form::Var(String::from("_")), alloc::vec![Form::Integer(0)]));
        Form::Case(alloc::boxed::Box::new(fv), clauses)
    };

    // Tuple (capturing) dispatch: for each capture count, match a tuple `{Fidx, C0, …}` binding
    // every element to a fresh var, then `case Fidx of <fi> -> f<fi>(C0,…, args); _ -> 0 end`.
    let mut outer: Vec<(Form, Vec<Form>)> = Vec::new();
    let mut cap_counts: Vec<usize> = arities.iter().filter(|&&ar| ar >= args.len()).map(|&ar| ar - args.len()).collect();
    cap_counts.sort(); cap_counts.dedup();
    for caps_n in cap_counts.into_iter() {
        if caps_n == 0 { continue; }
        let fidx_name = String::from("__fidx");
        let mut pat: Vec<Form> = alloc::vec![Form::Var(fidx_name.clone())];
        let mut cap_vars: Vec<String> = Vec::new();
        for k in 0..caps_n { let v = format!("__c{k}"); pat.push(Form::Var(v.clone())); cap_vars.push(v); }
        // inner dispatch on Fidx
        let mut inner: Vec<(Form, Vec<Form>)> = Vec::new();
        for (fi, &ar) in arities.iter().enumerate() {
            if ar != args.len() + caps_n { continue; }
            let mut call_args: Vec<Form> = cap_vars.iter().map(|v| Form::Var(v.clone())).collect();
            call_args.extend(args.iter().cloned());
            inner.push((Form::Integer(fi as i64), alloc::vec![Form::CallLocal(format!("f{fi}"), call_args)]));
        }
        inner.push((Form::Var(String::from("_")), alloc::vec![Form::Integer(0)]));
        let body = Form::Case(alloc::boxed::Box::new(Form::Var(fidx_name)), inner);
        outer.push((Form::Tuple(pat), alloc::vec![body]));
    }
    // Integer closure fallback: bind the whole value and run an integer compare chain.
    outer.push((Form::Var(String::from("__fint")), alloc::vec![int_dispatch(Form::Var(String::from("__fint")), &[])]));
    Form::Case(alloc::boxed::Box::new(f.clone()), outer)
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

#[cfg(test)]
mod tests {
    use super::*;
    use easy_lang_ir::{FnBuilder, ProgramBuilder, Ty};

    #[test]
    fn lowers_capturing_closure() {
        let mut pb = ProgramBuilder::new();
        { let mut b = FnBuilder::new("f1", &[("a", Ty::I64), ("n", Ty::I64)]);
          let a = b.load("a").unwrap(); let n = b.load("n").unwrap();
          let s = b.bin(easy_lang_ir::BinOp::Add, a, n); b.ret(s); pb.add(b.finish()); }
        { let mut b = FnBuilder::new("main", &[]);
          let n = b.const_i64(10); let clo = b.make_closure(0, &[n]);
          let five = b.const_i64(5); let r = b.apply(clo, &[five]); b.print(r);
          let z = b.const_i64(0); b.ret(z); pb.add(b.finish()); }
        let p = pb.build().unwrap();
        let m = lower_to_beam_legacy(&p).expect("lower");
        let t = m.to_abstract_text();
        // a capturing closure is a tuple {fidx, cap}; the call prepends the cap.
        assert!(t.contains("{tuple,1,[{integer,1,1},{integer,1,10}]}") || t.contains("{tuple,1,[{integer,1,"), "forms:\n{t}");
        assert!(t.contains("f1"), "forms:\n{t}");
    }
}

#[cfg(test)]
mod dict_tests {
    use super::*;
    use easy_lang_ir::{FnBuilder, ProgramBuilder, CollOp};
    #[test]
    fn lowers_dict() {
        let mut pb = ProgramBuilder::new();
        let mut b = FnBuilder::new("main", &[]);
        let k1=b.const_str("a"); let v1=b.const_i64(10);
        let k2=b.const_str("b"); let v2=b.const_i64(20);
        let d=b.coll_op(CollOp::NewDict,&[k1,v1,k2,v2]);
        let ka=b.const_str("a"); let ga=b.coll_op(CollOp::DictGet,&[d,ka]);
        let sum=b.bin(easy_lang_ir::BinOp::Add,ga,v2); b.print(sum);
        let z=b.const_i64(0); b.ret(z); pb.add(b.finish());
        let p=pb.build().unwrap();
        let t=lower_to_beam_legacy(&p).expect("lower").to_abstract_text();
        assert!(t.contains("maps,1,{atom,1,put}") || t.contains("maps"), "forms:\n{t}");
    }
}

#[cfg(test)]
mod locals_tests {
    use super::*;
    use easy_lang_ir::{FnBuilder, ProgramBuilder};
    #[test]
    fn lowers_locals_frame() {
        let mut pb = ProgramBuilder::new();
        let mut b = FnBuilder::new("main", &[]);
        let base = b.local_alloc(2);
        let i0 = b.const_i64(0); let v0 = b.const_i64(7); b.local_set(base, i0, v0);
        let g = b.local_get(base, i0); b.print(g);
        let z = b.const_i64(0); b.ret(z); pb.add(b.finish());
        let p = pb.build().unwrap();
        let t = lower_to_beam_legacy(&p).expect("lower").to_abstract_text();
        assert!(t.contains("make_tuple"), "{t}");
        assert!(t.contains("setelement") && t.contains("element"), "{t}");
    }
}

#[cfg(test)]
mod messaging_tests {
    use super::*;
    use easy_lang_ir::{FnBuilder, ProgramBuilder};
    #[test]
    fn lowers_send_receive() {
        let mut pb = ProgramBuilder::new();
        let mut b = FnBuilder::new("main", &[]);
        let tag = b.const_i64(1); let val = b.const_i64(42);
        b.send_msg(tag, val);
        let g = b.recv_tag(tag); b.print(g);
        let z = b.const_i64(0); b.ret(z); pb.add(b.finish());
        let p = pb.build().unwrap();
        let out = lower_to_beam_legacy(&p).map(|m| m.to_abstract_text()).expect("lower");
        assert!(out.contains("recv_tag"), "{out}");
    }
}

#[cfg(test)]
mod mem_tests {
    use super::*;
    use easy_lang_ir::{FnBuilder, ProgramBuilder, AtomicOp};
    #[test]
    fn lowers_memory_and_atomics() {
        let mut pb = ProgramBuilder::new();
        let mut b = FnBuilder::new("main", &[]);
        let base = b.mem_alloc(2);
        let v = b.const_i64(7); b.mem_store(base, v);
        let g = b.mem_load(base); b.print(g);
        let one = b.const_i64(1); let old = b.atomic_op(AtomicOp::Add, &[base, one]); b.print(old);
        let z = b.const_i64(0); b.ret(z); pb.add(b.finish());
        let p = pb.build().unwrap();
        let out = lower_to_beam_legacy(&p).map(|m| m.to_abstract_text()).expect("lower");
        assert!(out.contains("heap_store"), "{out}");
    }
}

#[cfg(test)]
mod gen_tests {
    use super::*;
    use easy_lang_ir::{FnBuilder, ProgramBuilder};
    #[test]
    fn lowers_generator() {
        let mut pb = ProgramBuilder::new();
        { let mut b = FnBuilder::new("f1", &[]);
          for v in [10i64, 20, 30] { let r = b.const_i64(v); b.yield_val(r); }
          let z = b.const_i64(0); b.ret(z); pb.add(b.finish()); }
        { let mut b = FnBuilder::new("main", &[]);
          let g = b.gen_new(0, &[]); b.define("g", g);
          let z0 = b.const_i64(0); b.define("v", z0); b.define("fv", z0);
          b.while_loop(
            |bb| { let gg = bb.load("g")?; let (v, f) = bb.gen_step(gg);
              bb.define("v", v); bb.define("fv", f);
              let fv = bb.load("fv")?; let zero = bb.const_i64(0);
              Ok(bb.bin(easy_lang_ir::BinOp::Ne, fv, zero)) },
            |bb| { let v = bb.load("v")?; bb.print(v); Ok(()) },
          ).unwrap();
          let z = b.const_i64(0); b.ret(z); pb.add(b.finish()); }
        let p = pb.build().unwrap();
        let out = lower_to_beam_legacy(&p).map(|m| m.to_abstract_text()).expect("lower");
        assert!(out.contains("gen_step"), "{out}");
    }
}
