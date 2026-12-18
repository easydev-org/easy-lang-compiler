//! **MIR -> BEAM** backend (Erlang abstract forms → `compile:forms/2`).
//!
//! BEAM is immutable/single-assignment and has no loops, so the lowering uses a small state
//! machine: each block becomes a function `fN__bK/1` receiving a state list (one entry per live MIR
//! register); `Jmp`/`Br` rebuild that list with the target block's parameter values. Arithmetic is
//! kept in-range with `band` for `MTy::I32` (BEAM has bignums). Covers the integer/loop subset
//! (Const/Copy/Bin/Cmp/UnOp/Cast/Select/Call direct/PrintI64); memory ops return an error → fallback.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use easy_lang_beam_ir::{BeamFun, BeamModule, Clause, Form};
use easy_lang_mir::ir::*;

pub fn compile_beam(p: &MProgram) -> Result<Vec<u8>, String> {
    let m = lower_program(p)?;
    Ok(m.to_abstract_text().into_bytes())
}

pub fn lower_to_beam_mir(p: &MProgram) -> Result<BeamModule, String> {
    lower_program(p)
}

fn lower_program(p: &MProgram) -> Result<BeamModule, String> {
    let mut funcs: Vec<BeamFun> = Vec::new();
    for (fi, f) in p.funcs.iter().enumerate() {
        lower_func(p, f, fi, &mut funcs)?;
    }
    // entry: main/0 calls f{entry} with default args and prints nothing else
    let e = &p.funcs[p.entry as usize];
    let mut meta = 0i64;
    let mut args = Vec::new();
    for _ in &e.param_tys {
        // state tuple for the entry function's block-0 state of size regs
        args.push(Form::Integer(0));
        meta += 1;
    }
    let _ = meta;
    // Build the initial state list for the entry function: N zeros where N = entry.regs.len()
    let nregs = e.regs.len();
    let mut state0 = Vec::with_capacity(nregs);
    for _ in 0..nregs {
        state0.push(Form::Integer(0));
    }
    let entry_call = Form::CallLocal(format!("f{}__b0", p.entry), alloc::vec![Form::List(state0)]);
    let init_arena = Form::CallRemote(String::from("erlang"), String::from("put"),
        alloc::vec![Form::Atom(String::from("'arena'")), Form::EmptyMap]);
    let init_top = Form::CallRemote(String::from("erlang"), String::from("put"),
        alloc::vec![Form::Atom(String::from("'arenaTop'")), Form::Integer(1024)]);
    funcs.push(BeamFun {
        name: String::from("main"),
        arity: 0,
        clauses: alloc::vec![Clause { params: Vec::new(), guards: Vec::new(), body: alloc::vec![init_arena, init_top, entry_call] }],
    });
    // Dynamic task dispatcher (for Rt::SpawnArgs): __task(Fidx, A0..A5) builds the initial state
    // list for function Fidx (its params from the argument vector, the rest 0) and calls its block 0.
    let uses_tasks = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i,
        MInst::Call { callee: Callee::Runtime(Rt::Spawn | Rt::SpawnArgs | Rt::Await), .. }))));
    if uses_tasks {
        funcs.push(beam_task_dispatcher(p));
    }
    // Dynamic closure dispatcher (for MInst::CallClosure): closure_call(Code, Args) where Args is
    // the flattened [caps..., args...] list; dispatches on Code (function index) to fN__b0.
    let uses_closures = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i, MInst::CallClosure { .. }))));
    if uses_closures {
        funcs.push(beam_closure_dispatcher(p));
        funcs.push(beam_closure_caps_helper());
    }
    // String-join helpers (only when StrJoin appears): convert elements to char lists and read
    // an arena list block into an Erlang list.
    let uses_join = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i,
        MInst::Call { callee: Callee::Runtime(Rt::StrJoin), .. }))));
    if uses_join {
        funcs.push(beam_join_norm());
        funcs.push(beam_join_arena());
    }
    // Exported functions: emit a wrapper `Name(A0..An-1)` that builds the initial state list with
    // the entry block's params filled from the arguments (the rest zero) and calls `fN__b0`.
    let mut exports: Vec<(String, usize)> = alloc::vec![(String::from("main"), 0)];
    for (name, fi) in &p.exports {
        if name == "main" || name.is_empty() { continue; }
        if funcs.iter().any(|f| f.name == *name) { continue; }
        let g = match p.funcs.get(*fi as usize) { Some(g) => g, None => continue };
        let nregs = g.regs.len();
        let b0_params: Vec<VReg> = g.blocks.first().map(|b| b.params.clone()).unwrap_or_default();
        let mut elems: Vec<Form> = Vec::with_capacity(nregs);
        for r in 0..nregs {
            let rr = r as VReg;
            if let Some(k) = b0_params.iter().position(|&pr| pr == rr) {
                if k < g.param_tys.len() && is_ident_args(k) {
                    elems.push(Form::Var(format!("A{}", k)));
                    continue;
                }
            }
            elems.push(Form::Integer(0));
        }
        let call = Form::CallLocal(format!("f{}__b0", *fi), alloc::vec![Form::List(elems)]);
        let params: Vec<String> = (0..g.param_tys.len()).map(|k| format!("A{}", k)).collect();
        funcs.push(BeamFun {
            name: name.clone(),
            arity: g.param_tys.len(),
            clauses: alloc::vec![Clause { params, guards: Vec::new(), body: alloc::vec![call] }],
        });
        if !exports.iter().any(|(n, a)| n == name && *a == g.param_tys.len()) {
            exports.push((name.clone(), g.param_tys.len()));
        }
    }
    // Record marshalling helpers (BEAM records are Erlang lists of field values).
    if !p.exports.is_empty() {
        for (hn, ar) in [("hostrec", 1usize), ("hostrec_new", 1usize), ("hostlist", 1usize), ("hostlist_new", 1usize), ("hoststr", 1usize), ("hoststr_new", 1usize)] {
            if !funcs.iter().any(|f| f.name == hn) {
                let pv: Vec<String> = (0..ar).map(|k| format!("A{}", k)).collect();
                funcs.push(BeamFun { name: String::from(hn), arity: ar,
                    clauses: alloc::vec![Clause { params: pv, guards: Vec::new(), body: alloc::vec![Form::Var(String::from("A0"))] }] });
                if !exports.iter().any(|(n, a)| n == hn && *a == ar) { exports.push((String::from(hn), ar)); }
            }
        }
    }
    Ok(BeamModule {
        name: String::from("easyprog"),
        exports,
        funcs,
    })
}

/// Wrapper parameter identifiers must be valid Erlang variables (uppercase start). Our emitted
/// wrapper uses `A0`, `A1`, ... which are valid; the helper documents this invariant.
fn is_ident_args(_k: usize) -> bool { true }

fn lower_func(p: &MProgram, f: &MFunc, fi: usize, out: &mut Vec<BeamFun>) -> Result<(), String> {
    let nregs = f.regs.len();
    let st = String::from("St");
    // state element: lists:nth(K+1, St)
    let get = |r: VReg| -> Form {
        Form::CallRemote(String::from("lists"), String::from("nth"), alloc::vec![Form::Integer(r as i64 + 1), Form::Var(st.clone())])
    };
    for (bi, b) in f.blocks.iter().enumerate() {
        let mut body: Vec<Form> = Vec::new();
        // local values: reg -> Form (lazy expressions bound into state via let-like match)
        let mut val: alloc::collections::BTreeMap<VReg, Form> = alloc::collections::BTreeMap::new();
        // bind params from state
        for (k, &pr) in b.params.iter().enumerate() {
            val.insert(pr, get(pr));
            let _ = k;
        }
        for ins in &b.insts {
            lower_inst(&mut body, &mut val, ins, f, p, fi, &st)?;
        }
        // terminator: build the successor state (one entry per reg) and call the target block fn.
        let build_state = |v: &alloc::collections::BTreeMap<VReg, Form>, args: &[VReg]| -> Form {
            let mut elems = Vec::with_capacity(nregs);
            for r in 0..nregs {
                elems.push(v.get(&(r as VReg)).cloned().unwrap_or_else(|| get(r as VReg)));
            }
            let _ = args;
            Form::List(elems)
        };
        match &b.term {
            MTerm::Jmp { target, args } => {
                // bind the target params' values into the state at the target's param positions
                let tb = &f.blocks[*target as usize];
                let mut elems = Vec::with_capacity(nregs);
                for r in 0..nregs {
                    let rr = r as VReg;
                    if let Some(k) = tb.params.iter().position(|&p| p == rr) {
                        if k < args.len() {
                            elems.push(val.get(&args[k]).cloned().unwrap_or_else(|| get(args[k])));
                            continue;
                        }
                    }
                    elems.push(val.get(&rr).cloned().unwrap_or_else(|| get(rr)));
                }
                body.push(Form::CallLocal(format!("f{}__b{}", fi, target), alloc::vec![Form::List(elems)]));
            }
            MTerm::Br { cond, t, targs, f: fb, fargs } => {
                let condf = val.get(cond).cloned().unwrap_or_else(|| get(*cond));
                let mk = |target: BlockId, args: &[VReg]| -> Form {
                    let tb = &f.blocks[target as usize];
                    let mut elems = Vec::with_capacity(nregs);
                    for r in 0..nregs {
                        let rr = r as VReg;
                        if let Some(k) = tb.params.iter().position(|&p| p == rr) {
                            if k < args.len() {
                                elems.push(val.get(&args[k]).cloned().unwrap_or_else(|| get(args[k])));
                                continue;
                            }
                        }
                        elems.push(val.get(&rr).cloned().unwrap_or_else(|| get(rr)));
                    }
                    Form::CallLocal(format!("f{}__b{}", fi, target), alloc::vec![Form::List(elems)])
                };
                let tcall = mk(*t, targs);
                let fcall = mk(*fb, fargs);
                body.push(Form::Case(Box::new(condf), alloc::vec![
                    (Form::Integer(0), alloc::vec![fcall]),
                    (Form::Var(String::from("_")), alloc::vec![tcall]),
                ]));
            }
            MTerm::Ret { val: v } => {
                let e = val.get(v).cloned().unwrap_or_else(|| get(*v));
                body.push(e);
            }
            MTerm::Unreachable => {
                body.push(Form::Integer(0));
            }
        }
        let _ = &build_state;
        out.push(BeamFun {
            name: format!("f{}__b{}", fi, bi),
            arity: 1,
            clauses: alloc::vec![Clause {
                params: alloc::vec![String::from("St")],
                guards: Vec::new(),
                body,
            }],
        });
    }
    Ok(())
}

fn lower_inst(
    body: &mut Vec<Form>,
    val: &mut alloc::collections::BTreeMap<VReg, Form>,
    ins: &MInst,
    f: &MFunc,
    p: &MProgram,
    fi: usize,
    st: &str,
) -> Result<(), String> {
    let get = |val: &alloc::collections::BTreeMap<VReg, Form>, r: VReg| -> Form {
        val.get(&r).cloned().unwrap_or_else(|| {
            Form::CallRemote(String::from("lists"), String::from("nth"), alloc::vec![Form::Integer(r as i64 + 1), Form::Var(String::from(st))])
        })
    };
    let w = |r: VReg| f.regs.get(r as usize).copied().unwrap_or(MTy::I64);
    let i32wrap = |e: Form| -> Form {
        // signed 32-bit wrap via band + sign fix
        let masked = Form::BinOp(String::from("band"), Box::new(e), Box::new(Form::Integer(0xFFFF_FFFF)));
        let m2 = masked.clone();
        Form::Case(Box::new(Form::BinOp(String::from(">="), Box::new(masked.clone()), Box::new(Form::Integer(0x8000_0000)))), alloc::vec![
            (Form::Atom(String::from("true")), alloc::vec![Form::BinOp(String::from("-"), Box::new(masked), Box::new(Form::Integer(0x1_0000_0000)))]),
            (Form::Var(String::from("_")), alloc::vec![m2]),
        ])
    };
    match ins {
        MInst::Const { dst, ty, val: v } => {
            let frm = if matches!(ty, MTy::I32 | MTy::I8 | MTy::I16) {
                i32wrap(Form::Integer(*v))
            } else if matches!(ty, MTy::F64 | MTy::F32) {
                Form::Float(f64::from_bits(*v as u64))
            } else {
                Form::Integer(*v)
            };
            val.insert(*dst, frm);
        }
        MInst::Copy { dst, src } => {
            let e = get(val, *src);
            val.insert(*dst, e);
        }
        MInst::UnOp { dst, op, ty, a } => {
            let e = get(val, *a);
            let r = match op {
                MUn::Neg => Form::UnOp(String::from("-"), Box::new(e)),
                MUn::Not => Form::Case(Box::new(e), alloc::vec![(Form::Integer(0), alloc::vec![Form::Integer(1)]), (Form::Var(String::from("_")), alloc::vec![Form::Integer(0)])]),
            };
            let r = if matches!(ty, MTy::I32) && matches!(op, MUn::Neg) { i32wrap(r) } else { r };
            val.insert(*dst, r);
        }
        MInst::Bin { dst, op, ty, a, b } => {
            let ea = get(val, *a);
            let eb = get(val, *b);
            let o = match op {
                MBin::Add => "+", MBin::Sub => "-", MBin::Mul => "*",
                MBin::DivS | MBin::DivU => "div", MBin::RemS | MBin::RemU => "rem",
                MBin::And => "band", MBin::Or => "bor", MBin::Xor => "bxor",
                MBin::Shl => "bsl", MBin::ShrS | MBin::ShrU => "bsr",
            };
            let r = Form::BinOp(String::from(o), Box::new(ea), Box::new(eb));
            let r = if matches!(ty, MTy::I32 | MTy::I8 | MTy::I16) { i32wrap(r) } else { r };
            val.insert(*dst, r);
        }
        MInst::Cmp { dst, pred, ty, a, b } => {
            let ea = get(val, *a);
            let eb = get(val, *b);
            let o = match pred {
                MCmp::Eq => "==", MCmp::Ne => "/=",
                MCmp::LtS | MCmp::LtU => "<", MCmp::LeS | MCmp::LeU => "=<",
                MCmp::GtS | MCmp::GtU => ">", MCmp::GeS | MCmp::GeU => ">=",
            };
            let _ = ty;
            let cmp = Form::BinOp(String::from(o), Box::new(ea), Box::new(eb));
            let r = Form::Case(Box::new(cmp), alloc::vec![
                (Form::Atom(String::from("true")), alloc::vec![Form::Integer(1)]),
                (Form::Var(String::from("_")), alloc::vec![Form::Integer(0)]),
            ]);
            val.insert(*dst, r);
        }
        MInst::Cast { dst, to, src, .. } => {
            let e = get(val, *src);
            let r = if matches!(to, MTy::I32 | MTy::I8 | MTy::I16) { i32wrap(e) } else { e };
            val.insert(*dst, r);
        }
        MInst::Select { dst, cond, a, b, .. } => {
            let c = get(val, *cond);
            let ea = get(val, *a);
            let eb = get(val, *b);
            let r = Form::Case(Box::new(c), alloc::vec![
                (Form::Integer(0), alloc::vec![eb]),
                (Form::Var(String::from("_")), alloc::vec![ea]),
            ]);
            val.insert(*dst, r);
        }
        MInst::Call { dst, callee, args } => match callee {
            Callee::Direct(fi2) => {
                let g = &p.funcs[*fi2 as usize];
                // Host-facing list values: on BEAM a list passed in from Erlang is a real Erlang
                // list (not an arena block). The rtlib's `__rt_list_sum` / `__rt_list_len` expect
                // an arena block, so when the argument is an Erlang list, use the builtin directly.
                if (g.name == "__rt_list_sum" || g.name == "__rt_list_len") && !args.is_empty() {
                    let a0 = get(val, args[0]);
                    let is_list = Form::CallRemote(String::from("erlang"), String::from("is_list"), alloc::vec![a0.clone()]);
                    let builtin = if g.name == "__rt_list_sum" {
                        Form::CallRemote(String::from("lists"), String::from("sum"), alloc::vec![a0.clone()])
                    } else {
                        Form::CallRemote(String::from("erlang"), String::from("length"), alloc::vec![a0.clone()])
                    };
                    // fallback to the arena-block path: build the state list as usual
                    let mut elems = Vec::with_capacity(g.regs.len());
                    for (k, _r) in g.regs.iter().enumerate() {
                        if let Some(&a) = args.get(k) { elems.push(get(val, a)); } else { elems.push(Form::Integer(0)); }
                    }
                    let arena_call = Form::CallLocal(format!("f{}__b0", fi2), alloc::vec![Form::List(elems)]);
                    let r = Form::Case(Box::new(is_list), alloc::vec![
                        (Form::Atom(String::from("true")), alloc::vec![builtin]),
                        (Form::Var(String::from("_")), alloc::vec![arena_call]),
                    ]);
                    let name = format!("__call_{}", dst.unwrap_or(0));
                    body.push(Form::Match(Box::new(Form::Var(name.clone())), Box::new(r)));
                    if let Some(d) = dst { val.insert(*d, Form::Var(name)); }
                    return Ok(());
                }
                // our functions take the full state list; callee expects fN__b0/1 with a state list.
                let mut elems = Vec::with_capacity(g.regs.len());
                for (k, r) in g.regs.iter().enumerate() {
                    if let Some(&a) = args.get(k) {
                        elems.push(get(val, a));
                    } else {
                        elems.push(Form::Integer(0));
                    }
                    let _ = r;
                }
                let call = Form::CallLocal(format!("f{}__b0", fi2), alloc::vec![Form::List(elems)]);
                let name = format!("__call_{}", dst.unwrap_or(0));
                body.push(Form::Match(Box::new(Form::Var(name.clone())), Box::new(call)));
                if let Some(d) = dst {
                    val.insert(*d, Form::Var(name));
                }
            }
            Callee::Runtime(Rt::Tick) => {}
            Callee::Runtime(Rt::GcCompact) => {
                if let Some(d) = dst { val.insert(*d, Form::Integer(0)); }
            }
            Callee::Runtime(Rt::PrintF64) => {
                let e = get(val, args[0]);
                body.push(Form::CallRemote(String::from("erlang"), String::from("display"), alloc::vec![e]));
                if let Some(d) = dst {
                    val.insert(*d, Form::Integer(0));
                }
            }
            Callee::Runtime(Rt::PrintI64) => {
                let e = get(val, args[0]);
                body.push(Form::CallRemote(String::from("erlang"), String::from("display"), alloc::vec![e]));
                if let Some(d) = dst {
                    val.insert(*d, Form::Integer(0));
                }
            }
            Callee::Runtime(Rt::Alloc) => {
                // ARENA bump allocator in the process dictionary: 'arenaTop' (byte address) and
                // 'arena' (map word-index (addr div 8) -> value). Result is the byte address of
                // the block, matching MIR's 8-byte word convention (Gep scale 8).
                let size = get(val, args[0]);
                let top = Form::CallRemote(String::from("erlang"), String::from("get"),
                    alloc::vec![Form::Atom(String::from("'arenaTop'"))]);
                let topn = Form::Case(Box::new(top), alloc::vec![
                    (Form::Atom(String::from("undefined")), alloc::vec![Form::Integer(1024)]),
                    (Form::Var(format!("T_{}", dst.unwrap_or(0))), alloc::vec![Form::Var(format!("T_{}", dst.unwrap_or(0)))]),
                ]);
                let name = format!("__alloc_{}", dst.unwrap_or(0));
                body.push(Form::Match(Box::new(Form::Var(name.clone())), Box::new(topn)));
                // arenaTop = top + size (bytes), 8-byte aligned
                let plus7 = Form::BinOp(String::from("+"), Box::new(size), Box::new(Form::Integer(7)));
                let aligned = Form::BinOp(String::from("band"), Box::new(plus7), Box::new(Form::Integer(-8)));
                let ntop = Form::BinOp(String::from("+"), Box::new(Form::Var(name.clone())), Box::new(aligned));
                body.push(Form::CallRemote(String::from("erlang"), String::from("put"),
                    alloc::vec![Form::Atom(String::from("'arenaTop'")), ntop]));
                if let Some(d) = dst {
                    val.insert(*d, Form::Var(name));
                }
            }
            Callee::Runtime(Rt::SpawnArgs) => {
                // args: [fidx, argc, a0..a5]. erlang:spawn(fun() -> Caller ! {task, self(), __task(Fidx, A0..A5)} end)
                let fidx = get(val, args[0]);
                let mut av: Vec<Form> = Vec::new();
                for k in 0..6usize {
                    av.push(match args.get(2 + k) { Some(&a) => get(val, a), None => Form::Integer(0) });
                }
                let caller = format!("__mcaller_{}", dst.unwrap_or(0));
                body.push(Form::Match(
                    Box::new(Form::Var(caller.clone())),
                    Box::new(Form::CallRemote(String::from("erlang"), String::from("self"), Vec::new())),
                ));
                let pid = format!("__mpid_{}", dst.unwrap_or(0));
                let mut call_args = alloc::vec![fidx];
                call_args.extend(av);
                let body_fun = Form::Fun(alloc::vec![Clause {
                    params: Vec::new(),
                    guards: Vec::new(),
                    body: alloc::vec![Form::CallRemote(
                        String::from("erlang"),
                        String::from("'!'"),
                        alloc::vec![
                            Form::Var(caller.clone()),
                            Form::Tuple(alloc::vec![
                                Form::Atom(String::from("task")),
                                Form::CallRemote(String::from("erlang"), String::from("self"), Vec::new()),
                                Form::CallLocal(String::from("task_dispatch"), call_args),
                            ]),
                        ],
                    )],
                }]);
                body.push(Form::Match(
                    Box::new(Form::Var(pid.clone())),
                    Box::new(Form::CallRemote(String::from("erlang"), String::from("spawn"), alloc::vec![body_fun])),
                ));
                if let Some(d) = dst {
                    val.insert(*d, Form::Tuple(alloc::vec![Form::Var(pid), Form::Var(caller)]));
                }
            }
            Callee::Runtime(Rt::Await) => {
                let e = get(val, args[0]);
                let pid = format!("__mapid_{}", dst.unwrap_or(0));
                let ts = format!("__mts_{}", dst.unwrap_or(0));
                let res = format!("__mres_{}", dst.unwrap_or(0));
                let ln = format!("__mln_{}", dst.unwrap_or(0));
                body.push(Form::Match(
                    Box::new(Form::Tuple(alloc::vec![Form::Var(pid.clone()), Form::Var(ts.clone())])),
                    Box::new(e),
                ));
                body.push(Form::Match(
                    Box::new(Form::Tuple(alloc::vec![Form::Var(ln.clone()), Form::Var(res.clone())])),
                    Box::new(Form::Receive(alloc::vec![(
                        Form::Tuple(alloc::vec![
                            Form::Atom(String::from("task")),
                            Form::Var(pid.clone()),
                            Form::Var(res.clone()),
                        ]),
                        alloc::vec![Form::Tuple(alloc::vec![Form::Integer(1), Form::Var(res.clone())])],
                    )])),
                ));
                let _ = (ts, ln);
                if let Some(d) = dst { val.insert(*d, Form::Var(res)); }
            }
            Callee::Runtime(Rt::PrintVal) => {
                let e = get(val, args[0]);
                body.push(Form::CallRemote(String::from("erlang"), String::from("display"), alloc::vec![e]));
                if let Some(d) = dst { val.insert(*d, Form::Integer(0)); }
            }
            Callee::Runtime(Rt::PrintBool) => {
                let e = get(val, args[0]);
                let pb = Form::Case(Box::new(Form::BinOp(String::from("=="), Box::new(e), Box::new(Form::Integer(0)))),
                    alloc::vec![
                        (Form::Atom(String::from("true")), alloc::vec![Form::Str(String::from("false"))]),
                        (Form::Atom(String::from("false")), alloc::vec![Form::Str(String::from("true"))]),
                    ]);
                body.push(Form::CallRemote(String::from("io"), String::from("format"),
                    alloc::vec![Form::Str(String::from("~s~n")), Form::List(alloc::vec![pb])]));
                if let Some(d) = dst { val.insert(*d, Form::Integer(0)); }
            }
            Callee::Runtime(Rt::PrintStr) => {
                // print a string followed by a newline (io:format ~s~n, matching the legacy
                // BEAM backend; erlang:display would quote the string as "abcd").
                let e = get(val, args[0]);
                body.push(Form::CallRemote(String::from("io"), String::from("format"),
                    alloc::vec![Form::Str(String::from("~s~n")), Form::List(alloc::vec![e])]));
                if let Some(d) = dst { val.insert(*d, Form::Integer(0)); }
            }
            Callee::Runtime(Rt::StrLenBytes) => {
                let e = get(val, args[0]);
                let r = Form::CallRemote(String::from("string"), String::from("length"), alloc::vec![e]);
                if let Some(d) = dst { val.insert(*d, r); }
            }
            Callee::Runtime(Rt::StrCharCount) => {
                let e = get(val, args[0]);
                let r = Form::CallRemote(String::from("length"), String::from("length"), alloc::vec![e]);
                if let Some(d) = dst { val.insert(*d, r); }
            }
            Callee::Runtime(Rt::StrConcat) => {
                let a = get(val, args[0]);
                let b = get(val, args[1]);
                let r = Form::BinOp(String::from("++"), Box::new(a), Box::new(b));
                if let Some(d) = dst { val.insert(*d, r); }
            }
            Callee::Runtime(Rt::StrEq) => {
                let a = get(val, args[0]);
                let b = get(val, args[1]);
                let cmp = Form::BinOp(String::from("=="), Box::new(a), Box::new(b));
                let r = Form::Case(Box::new(cmp), alloc::vec![
                    (Form::Atom(String::from("true")), alloc::vec![Form::Integer(1)]),
                    (Form::Var(String::from("_")), alloc::vec![Form::Integer(0)]),
                ]);
                if let Some(d) = dst { val.insert(*d, r); }
            }
            Callee::Runtime(Rt::StrJoin) => {
                // sep (char list), list: BEAM list values may be either a real Erlang list
                // (host-facing) or an arena block [len][cap][data]. Use lists:join on the
                // elements, converting integer elements via integer_to_list.
                let sep = get(val, args[0]);
                let lst = get(val, args[1]);
                let is_list = Form::CallRemote(String::from("erlang"), String::from("is_list"), alloc::vec![lst.clone()]);
                // arena path: read [len][cap][data] from the process-dictionary arena map.
                let len = {
                    let a = get(val, args[1]);
                    let w = Form::BinOp(String::from("div"), Box::new(a), Box::new(Form::Integer(8)));
                    let map = Form::CallRemote(String::from("erlang"), String::from("get"), alloc::vec![Form::Atom(String::from("'arena'"))]);
                    Form::CallRemote(String::from("maps"), String::from("get"), alloc::vec![w, map, Form::Integer(0)])
                };
                let data = {
                    let a = get(val, args[1]);
                    let w = Form::BinOp(String::from("div"), Box::new(Form::BinOp(String::from("+"), Box::new(a), Box::new(Form::Integer(16)))), Box::new(Form::Integer(8)));
                    let map = Form::CallRemote(String::from("erlang"), String::from("get"), alloc::vec![Form::Atom(String::from("'arena'"))]);
                    Form::CallRemote(String::from("maps"), String::from("get"), alloc::vec![w, map, Form::Integer(0)])
                };
                // Build the element list from the arena with a helper: join_arena(Data, N, Arena) -> [chars]
                let arena = Form::CallRemote(String::from("erlang"), String::from("get"), alloc::vec![Form::Atom(String::from("'arena'"))]);
                let elems = Form::CallLocal(String::from("join_arena"), alloc::vec![data, len, arena]);
                let joined = Form::CallRemote(String::from("lists"), String::from("flatten"),
                    alloc::vec![Form::CallRemote(String::from("lists"), String::from("join"), alloc::vec![sep.clone(), Form::CallLocal(String::from("join_norm"), alloc::vec![elems])])]);
                let r = Form::Case(Box::new(is_list), alloc::vec![
                    (Form::Atom(String::from("true")), alloc::vec![Form::CallRemote(String::from("lists"), String::from("flatten"), alloc::vec![Form::CallRemote(String::from("lists"), String::from("join"), alloc::vec![sep, Form::CallLocal(String::from("join_norm"), alloc::vec![lst])])])]),
                    (Form::Var(String::from("_")), alloc::vec![joined]),
                ]);
                if let Some(d) = dst { val.insert(*d, r); }
            }
            Callee::Runtime(Rt::StrSlice) => {
                let e = get(val, args[0]);
                let st = get(val, args[1]);
                let len = get(val, args[2]);
                // lists:sublist(L, Start, Len) — 1-based start
                let st1 = Form::BinOp(String::from("+"), Box::new(st.clone()), Box::new(Form::Integer(1)));
                let n = Form::BinOp(String::from("-"), Box::new(len), Box::new(st));
                let r = Form::CallRemote(String::from("lists"), String::from("sublist"), alloc::vec![e, st1, n]);
                if let Some(d) = dst { val.insert(*d, r); }
            }
            Callee::Runtime(Rt::IntToStr) => {
                // On BEAM a "string handle" IS the char list, so an operand that is already a
                // list (e.g. a string-typed parameter) passes through unchanged.
                let e = get(val, args[0]);
                let is_int = Form::CallRemote(String::from("erlang"), String::from("is_integer"), alloc::vec![e.clone()]);
                let r = Form::Case(Box::new(is_int), alloc::vec![
                    (Form::Atom(String::from("true")), alloc::vec![Form::CallRemote(String::from("erlang"), String::from("integer_to_list"), alloc::vec![e.clone()])]),
                    (Form::Var(String::from("_")), alloc::vec![e.clone()]),
                ]);
                if let Some(d) = dst { val.insert(*d, r); }
            }
            Callee::Runtime(Rt::StrToInt) => {
                let e = get(val, args[0]);
                let r = Form::CallRemote(String::from("erlang"), String::from("list_to_integer"), alloc::vec![e]);
                if let Some(d) = dst { val.insert(*d, r); }
            }
            Callee::Runtime(Rt::Raise) => {
                let v = get(val, args[0]);
                let t = get(val, args[1]);
                body.push(Form::CallRemote(String::from("erlang"), String::from("put"),
                    alloc::vec![Form::Atom(String::from("'exc'")), Form::Tuple(alloc::vec![v, t])]));
            }
            Callee::Runtime(Rt::ExcPending) => {
                let cur = Form::CallRemote(String::from("erlang"), String::from("get"),
                    alloc::vec![Form::Atom(String::from("'exc'"))]);
                let r = Form::Case(Box::new(cur), alloc::vec![
                    (Form::Atom(String::from("undefined")), alloc::vec![Form::Integer(0)]),
                    (Form::Var(String::from("_E")), alloc::vec![Form::Integer(1)]),
                ]);
                if let Some(d) = dst { val.insert(*d, r); }
            }
            Callee::Runtime(Rt::ExcTakeValue) => {
                let cur = Form::CallRemote(String::from("erlang"), String::from("get"),
                    alloc::vec![Form::Atom(String::from("'exc'"))]);
                let r = Form::Case(Box::new(cur), alloc::vec![
                    (Form::Tuple(alloc::vec![Form::Var(String::from("V1")), Form::Var(String::from("_T1"))]), alloc::vec![Form::Var(String::from("V1"))]),
                    (Form::Var(String::from("_")), alloc::vec![Form::Integer(0)]),
                ]);
                body.push(Form::CallRemote(String::from("erlang"), String::from("erase"),
                    alloc::vec![Form::Atom(String::from("'exc'"))]));
                if let Some(d) = dst { val.insert(*d, r); }
            }
            Callee::Runtime(Rt::ExcTakeTag) => {
                let cur = Form::CallRemote(String::from("erlang"), String::from("get"),
                    alloc::vec![Form::Atom(String::from("'exc'"))]);
                let r = Form::Case(Box::new(cur), alloc::vec![
                    (Form::Tuple(alloc::vec![Form::Var(String::from("_V2")), Form::Var(String::from("T2"))]), alloc::vec![Form::Var(String::from("T2"))]),
                    (Form::Var(String::from("_")), alloc::vec![Form::Integer(0)]),
                ]);
                if let Some(d) = dst { val.insert(*d, r); }
            }
            Callee::Runtime(Rt::MsgSend) | Callee::Runtime(Rt::MsgSendTo) => {
                // mailbox in process dictionary as a list of {tag, val} pairs (newest first)
                let tag = get(val, args[0]);
                let v = get(val, args[1]);
                let cur = Form::CallRemote(String::from("erlang"), String::from("get"),
                    alloc::vec![Form::Atom(String::from("'mbox'"))]);
                let uniq = format!("MBOX_{}", dst.unwrap_or(0));
                let cur = Form::Case(Box::new(cur), alloc::vec![
                    (Form::Atom(String::from("undefined")), alloc::vec![Form::Nil]),
                    (Form::Var(uniq.clone()), alloc::vec![Form::Var(uniq)]),
                ]);
                let nm = Form::Cons(Box::new(Form::Tuple(alloc::vec![tag, v])), Box::new(cur));
                body.push(Form::CallRemote(String::from("erlang"), String::from("put"),
                    alloc::vec![Form::Atom(String::from("'mbox'")), nm]));
                if let Some(d) = dst { val.insert(*d, Form::Integer(0)); }
            }
            Callee::Runtime(Rt::MsgRecv) => {
                let get_box = |dst: &Option<VReg>| -> Form {
                    let cur = Form::CallRemote(String::from("erlang"), String::from("get"),
                        alloc::vec![Form::Atom(String::from("'mbox'"))]);
                    let uniq = format!("MBX_{}", dst.unwrap_or(0));
                    Form::Case(Box::new(cur), alloc::vec![
                        (Form::Atom(String::from("undefined")), alloc::vec![Form::Nil]),
                        (Form::Var(uniq.clone()), alloc::vec![Form::Var(uniq)]),
                    ])
                };
                let n = format!("__mbn_{}", dst.unwrap_or(0));
                body.push(Form::Match(Box::new(Form::Var(n.clone())), Box::new(get_box(dst))));
                let r = Form::Case(Box::new(Form::Var(n.clone())), alloc::vec![
                    (Form::Cons(Box::new(Form::Tuple(alloc::vec![Form::Var(format!("_T_{}", dst.unwrap_or(0))), Form::Var(format!("__mbv_{}", dst.unwrap_or(0)))])), Box::new(Form::Var(format!("_L_{}", dst.unwrap_or(0))))), alloc::vec![Form::Var(format!("__mbv_{}", dst.unwrap_or(0)))]),
                    (Form::Var(format!("_E_{}", dst.unwrap_or(0))), alloc::vec![Form::Integer(0)]),
                ]);
                let rest = Form::Case(Box::new(Form::Var(n.clone())), alloc::vec![
                    (Form::Cons(Box::new(Form::Var(format!("_H_{}", dst.unwrap_or(0)))), Box::new(Form::Var(format!("_R_{}", dst.unwrap_or(0))))), alloc::vec![Form::Var(format!("_R_{}", dst.unwrap_or(0)))]),
                    (Form::Var(format!("_Z_{}", dst.unwrap_or(0))), alloc::vec![Form::Nil]),
                ]);
                body.push(Form::CallRemote(String::from("erlang"), String::from("put"),
                    alloc::vec![Form::Atom(String::from("'mbox'")), rest]));
                if let Some(d) = dst { val.insert(*d, r); }
            }
            Callee::Runtime(Rt::MsgRecvTag) => {
                let tag = get(val, args[0]);
                let cur = Form::CallRemote(String::from("erlang"), String::from("get"),
                    alloc::vec![Form::Atom(String::from("'mbox'"))]);
                let uniq = format!("MBT_{}", dst.unwrap_or(0));
                let cur = Form::Case(Box::new(cur), alloc::vec![
                    (Form::Atom(String::from("undefined")), alloc::vec![Form::Nil]),
                    (Form::Var(uniq.clone()), alloc::vec![Form::Var(uniq)]),
                ]);
                let n = format!("__mbt_{}", dst.unwrap_or(0));
                body.push(Form::Match(Box::new(Form::Var(n.clone())), Box::new(cur)));
                let r = Form::Case(Box::new(Form::Var(n.clone())), alloc::vec![
                    (Form::Cons(Box::new(Form::Tuple(alloc::vec![tag, Form::Var(format!("__mbv2_{}", dst.unwrap_or(0)))])), Box::new(Form::Var(format!("_L2_{}", dst.unwrap_or(0))))), alloc::vec![Form::Var(format!("__mbv2_{}", dst.unwrap_or(0)))]),
                    (Form::Var(format!("_E2_{}", dst.unwrap_or(0))), alloc::vec![Form::Integer(0)]),
                ]);
                if let Some(d) = dst { val.insert(*d, r); }
            }
            // Numeric key equality / comparison (wasm-like BEAM values are numbers or lists):
            // word equality for numbers, structural equality for lists/strings when they are
            // BEAM lists. `KeyEq` uses Erlang's `==` (which compares lists structurally).
            Callee::Runtime(Rt::KeyEq) => {
                let a = get(val, args[0]);
                let b = get(val, args[1]);
                let cmp = Form::BinOp(String::from("=="), Box::new(a), Box::new(b));
                let r = Form::Case(Box::new(cmp), alloc::vec![
                    (Form::Atom(String::from("true")), alloc::vec![Form::Integer(1)]),
                    (Form::Var(String::from("_")), alloc::vec![Form::Integer(0)]),
                ]);
                if let Some(d) = dst { val.insert(*d, r); }
            }
            Callee::Runtime(Rt::KeyCmp) => {
                let a = get(val, args[0]);
                let b = get(val, args[1]);
                // -1 if a < b, 1 if a > b, else 0 (works for numbers and lists/strings).
                let r = Form::Case(Box::new(Form::BinOp(String::from("<"), Box::new(a.clone()), Box::new(b.clone()))), alloc::vec![
                    (Form::Atom(String::from("true")), alloc::vec![Form::Integer(-1)]),
                    (Form::Var(String::from("_")), alloc::vec![
                        Form::Case(Box::new(Form::BinOp(String::from(">"), Box::new(a), Box::new(b))), alloc::vec![
                            (Form::Atom(String::from("true")), alloc::vec![Form::Integer(1)]),
                            (Form::Var(String::from("_")), alloc::vec![Form::Integer(0)]),
                        ])
                    ]),
                ]);
                if let Some(d) = dst { val.insert(*d, r); }
            }
            // Dynamic length: BEAM strings are lists of codepoints and our lists are lists too,
            // so `length/1` works for both; integers fall back to 0.
            Callee::Runtime(Rt::LenDyn) => {
                // Real Erlang list -> length/1; arena block ([len][cap][data]) -> word at
                // address/8 in the process-dictionary arena map.
                let a = get(val, args[0]);
                let is_list = Form::CallRemote(String::from("erlang"), String::from("is_list"), alloc::vec![a.clone()]);
                let w = Form::BinOp(String::from("div"), Box::new(a.clone()), Box::new(Form::Integer(8)));
                let map = Form::CallRemote(String::from("erlang"), String::from("get"),
                    alloc::vec![Form::Atom(String::from("'arena'"))]);
                let arena_len = Form::CallRemote(String::from("maps"), String::from("get"),
                    alloc::vec![w, map, Form::Integer(0)]);
                let r = Form::Case(Box::new(is_list), alloc::vec![
                    (Form::Atom(String::from("true")), alloc::vec![Form::CallRemote(String::from("erlang"), String::from("length"), alloc::vec![a.clone()])]),
                    (Form::Var(String::from("_")), alloc::vec![arena_len]),
                ]);
                if let Some(d) = dst { val.insert(*d, r); }
            }
            // ValToStr: strings are already lists of chars; numbers become their decimal char list.
            // (Emits a `case` on the expression position; the form must be a valid expression.)
            Callee::Runtime(Rt::ValToStr) => {
                let a = get(val, args[0]);
                let is_int = Form::CallRemote(String::from("erlang"), String::from("is_integer"), alloc::vec![a.clone()]);
                let r = Form::Case(Box::new(is_int), alloc::vec![
                    (Form::Atom(String::from("true")), alloc::vec![Form::CallRemote(String::from("erlang"), String::from("integer_to_list"), alloc::vec![a.clone()])]),
                    (Form::Var(String::from("_")), alloc::vec![a.clone()]),
                ]);
                if let Some(d) = dst { val.insert(*d, r); }
            }
            // List length: BEAM lists (and strings, which are lists of chars).
            Callee::Runtime(Rt::ListLen) => {
                let a = get(val, args[0]);
                let r = Form::CallRemote(String::from("erlang"), String::from("length"), alloc::vec![a]);
                if let Some(d) = dst { val.insert(*d, r); }
            }
            Callee::Runtime(Rt::Retain) | Callee::Runtime(Rt::Release) | Callee::Runtime(Rt::Free) | Callee::Runtime(Rt::GcRoot) | Callee::Runtime(Rt::GcUnroot) => {
                if let Some(d) = dst { val.insert(*d, Form::Integer(0)); }
            }
            // Host-facing BEAM record marshalling: records are represented as ordered lists of
            // field values; `__hostrec`/`__hostrec_new` are the identity at the Erlang boundary.
            Callee::Runtime(Rt::Syscall) | Callee::Runtime(Rt::Atomic) => {
                if let Some(d) = dst { val.insert(*d, Form::Integer(0)); }
            }
            Callee::Foreign(name) => {
                // Target-specific foreign symbol for Erlang/BEAM interop:
                // `ext/beam/<module>:<function>/<arity>` calls `module:function(args...)`.
                if let Some(rest) = name.strip_prefix("ext/beam/") {
                    let (mf, _arity) = rest.rsplit_once('/').unwrap_or((rest, ""));
                    let (m, f) = mf.split_once(':').ok_or_else(|| format!("mir-beam: bad ext/beam symbol `{}` (need module:function/arity)", name))?;
                    let mut cargs = Vec::new();
                    for a in args { cargs.push(get(val, *a)); }
                    let call = Form::CallRemote(String::from(m), String::from(f), cargs);
                    if let Some(d) = dst {
                        let nm = format!("__ext_{}", d);
                        body.push(Form::Match(Box::new(Form::Var(nm.clone())), Box::new(call)));
                        val.insert(*d, Form::Var(nm));
                    } else {
                        body.push(Form::Match(Box::new(Form::Var(String::from("_"))), Box::new(call)));
                    }
                    return Ok(());
                }
                return Err(format!("mir-beam: foreign symbol `{}` is not supported by this target", name));
            }
            other => {
                return Err(format!("mir-beam: call {:?} not implemented (fallback)", other));
            }
        },
        MInst::Gep { dst, base, idx, scale } => {
            let b = get(val, *base);
            let i = get(val, *idx);
            let r = if *scale == 1 {
                Form::BinOp(String::from("+"), Box::new(b), Box::new(i))
            } else {
                let m = Form::BinOp(String::from("*"), Box::new(i), Box::new(Form::Integer(*scale as i64)));
                Form::BinOp(String::from("+"), Box::new(b), Box::new(m))
            };
            val.insert(*dst, r);
        }
        MInst::Load { dst, ty, addr } => {
            // word index = addr >> 2; arena map get(word, 0)
            let a = get(val, *addr);
            let word = Form::BinOp(String::from("div"), Box::new(a), Box::new(Form::Integer(8)));
            let map = Form::CallRemote(String::from("erlang"), String::from("get"),
                alloc::vec![Form::Atom(String::from("'arena'"))]);
            let v = Form::CallRemote(String::from("maps"), String::from("get"),
                alloc::vec![word, map, Form::Integer(0)]);
            let v = if matches!(ty, MTy::I32 | MTy::I8 | MTy::I16) { i32wrap(v) } else { v };
            val.insert(*dst, v);
        }
        MInst::Store { ty: _, addr, val: v } => {
            let a = get(val, *addr);
            let vv = get(val, *v);
            let word = Form::BinOp(String::from("div"), Box::new(a), Box::new(Form::Integer(8)));
            let map = Form::CallRemote(String::from("erlang"), String::from("get"),
                alloc::vec![Form::Atom(String::from("'arena'"))]);
            let nm = Form::CallRemote(String::from("maps"), String::from("put"),
                alloc::vec![word, vv, map]);
            body.push(Form::CallRemote(String::from("erlang"), String::from("put"),
                alloc::vec![Form::Atom(String::from("'arena'")), nm]));
        }
        MInst::AddrOf { dst, global } => {
            // A string global: use the literal text directly as the value (BEAM strings are
            // immutable lists of codepoints, so every "handle" is just the string itself).
            let g = &p.globals[*global as usize];
            let mut text = String::from_utf8_lossy(&g.bytes).into_owned();
            if text.ends_with('\0') { text.pop(); }
            val.insert(*dst, Form::Str(text));
        }
        MInst::FuncAddr { dst, func } => {
            val.insert(*dst, Form::Integer(*func as i64));
        }
        MInst::CallClosure { dst, clo, args } => {
            // closure block in the arena: byte offset `clo`; word index w0 = clo/4:
            //   maps:get(W0, Arena) = code (function index)
            //   maps:get(W0+2, Arena) = ncaps
            //   caps live at words W0+4, W0+6, ... (8-byte words = 2 arena indices)
            let ch = get(val, *clo);
            let w0 = Form::BinOp(String::from("div"), Box::new(ch.clone()), Box::new(Form::Integer(8)));
            let arena = Form::CallRemote(String::from("erlang"), String::from("get"),
                alloc::vec![Form::Atom(String::from("'arena'"))]);
            let code = Form::CallRemote(String::from("maps"), String::from("get"),
                alloc::vec![w0.clone(), arena.clone(), Form::Integer(0)]);
            let ncaps = Form::CallRemote(String::from("maps"), String::from("get"),
                alloc::vec![Form::BinOp(String::from("+"), Box::new(w0.clone()), Box::new(Form::Integer(1))), arena.clone(), Form::Integer(0)]);
            let caps = Form::CallLocal(String::from("closure_caps"),
                alloc::vec![Form::Integer(0), ncaps, w0.clone(), arena.clone()]);
            let mut elems: Vec<Form> = Vec::new();
            for &a in args { elems.push(get(val, a)); }
            let all_args = Form::BinOp(String::from("++"), Box::new(caps), Box::new(Form::List(elems)));
            let call = Form::CallLocal(String::from("closure_call"), alloc::vec![code, all_args]);
            let name = format!("__clo_{}", dst.unwrap_or(0));
            body.push(Form::Match(Box::new(Form::Var(name.clone())), Box::new(call)));
            if let Some(d) = dst { val.insert(*d, Form::Var(name)); }
        }
        MInst::Safepoint { .. } => {}
    }
    let _ = fi;
    Ok(())
}

/// `__task(Fidx, A0..A5)` — dynamic task entry: builds the target function's initial state list
/// (its params from the argument vector, the rest 0) and calls `f{Fidx}__b0(State)`.
fn beam_task_dispatcher(p: &MProgram) -> BeamFun {
    let mut clauses: Vec<Clause> = Vec::new();
    for (fi, g) in p.funcs.iter().enumerate() {
        let nregs = g.regs.len();
        let nparams = g.param_tys.len().min(6);
        // state list: reg 0.. = params get A0..An; everything else 0.
        let mut elems: Vec<Form> = Vec::with_capacity(nregs);
        let b0_params: Vec<VReg> = g.blocks.first().map(|b| b.params.clone()).unwrap_or_default();
        for r in 0..nregs {
            if let Some(k) = b0_params.iter().position(|&pr| pr as usize == r) {
                if k < nparams {
                    elems.push(Form::Var(format!("A{}", k)));
                    continue;
                }
            }
            elems.push(Form::Integer(0));
        }
        let call = Form::CallLocal(format!("f{}__b0", fi), alloc::vec![Form::List(elems)]);
        clauses.push(Clause {
            params: alloc::vec![
                String::from("Fidx"), String::from("A0"), String::from("A1"), String::from("A2"),
                String::from("A3"), String::from("A4"), String::from("A5"),
            ],
            guards: alloc::vec![Form::BinOp(
                String::from("=="),
                Box::new(Form::Var(String::from("Fidx"))),
                Box::new(Form::Integer(fi as i64)),
            )],
            body: alloc::vec![call],
        });
    }
    clauses.push(Clause {
        params: alloc::vec![
            String::from("_F"), String::from("_A0"), String::from("_A1"), String::from("_A2"),
            String::from("_A3"), String::from("_A4"), String::from("_A5"),
        ],
        guards: Vec::new(),
        body: alloc::vec![Form::Integer(0)],
    });
    BeamFun { name: String::from("task_dispatch"), arity: 7, clauses }
}

/// Dispatcher for dynamic closure calls: `closure_call(Code, Args)` where `Code` is the target
/// function index and `Args` is the flattened `[captures..., explicit args...]` list.
fn beam_closure_dispatcher(p: &MProgram) -> BeamFun {
    let mut clauses: Vec<Clause> = Vec::new();
    for (fi, g) in p.funcs.iter().enumerate() {
        let nregs = g.regs.len();
        let b0_params: Vec<VReg> = g.blocks.first().map(|b| b.params.clone()).unwrap_or_default();
        // bind Args to a local via a match-free approach: use an auxiliary helper that binds the
        // list to a variable. Simpler: build the state using an inner function call with the args.
        // We emit: fN__b0(State) where State[i] = nth(k+1, Args) for param regs k, else 0.
        let mut elems: Vec<Form> = Vec::with_capacity(nregs);
        for r in 0..nregs {
            if let Some(k) = b0_params.iter().position(|&pr| pr as usize == r) {
                elems.push(Form::CallRemote(String::from("lists"), String::from("nth"),
                    alloc::vec![Form::Integer(k as i64 + 1), Form::Var(String::from("Args"))]));
            } else {
                elems.push(Form::Integer(0));
            }
        }
        let call = Form::CallLocal(format!("f{}__b0", fi), alloc::vec![Form::List(elems)]);
        clauses.push(Clause {
            params: alloc::vec![String::from("Code"), String::from("Args")],
            guards: alloc::vec![Form::BinOp(
                String::from("=="),
                Box::new(Form::Var(String::from("Code"))),
                Box::new(Form::Integer(fi as i64)),
            )],
            body: alloc::vec![call],
        });
    }
    clauses.push(Clause {
        params: alloc::vec![String::from("_C"), String::from("_A")],
        guards: Vec::new(),
        body: alloc::vec![Form::Integer(0)],
    });
    BeamFun { name: String::from("closure_call"), arity: 2, clauses }
}

/// Collect a closure's captured words from the arena map: `closure_caps(I, N, W0, Arena)` returns
/// `[map[W0 + (I+2)*2] for I in 0..N]` (each word is 8 bytes = 2 arena indices).
fn beam_closure_caps_helper() -> BeamFun {
    let end_clause = Clause {
        params: alloc::vec![String::from("I"), String::from("N"), String::from("_W0"), String::from("_Arena")],
        guards: alloc::vec![Form::BinOp(String::from("=="), Box::new(Form::Var(String::from("I"))), Box::new(Form::Var(String::from("N"))))],
        body: alloc::vec![Form::List(Vec::new())],
    };
    let idx = Form::BinOp(String::from("+"),
        Box::new(Form::Var(String::from("W0"))),
        Box::new(Form::BinOp(String::from("+"), Box::new(Form::Var(String::from("I"))), Box::new(Form::Integer(2)))));
    let v = Form::CallRemote(String::from("maps"), String::from("get"),
        alloc::vec![idx, Form::Var(String::from("Arena")), Form::Integer(0)]);
    let rest = Form::CallLocal(String::from("closure_caps"), alloc::vec![
        Form::BinOp(String::from("+"), Box::new(Form::Var(String::from("I"))), Box::new(Form::Integer(1))),
        Form::Var(String::from("N")), Form::Var(String::from("W0")), Form::Var(String::from("Arena")),
    ]);
    let rec_clause = Clause {
        params: alloc::vec![String::from("I"), String::from("N"), String::from("W0"), String::from("Arena")],
        guards: Vec::new(),
        body: alloc::vec![Form::BinOp(String::from("++"), Box::new(Form::List(alloc::vec![v])), Box::new(rest))],
    };
    BeamFun { name: String::from("closure_caps"), arity: 4, clauses: alloc::vec![end_clause, rec_clause] }
}

/// `join_norm(L)`: map each element to a char list (`integer_to_list` for integers).
fn beam_join_norm() -> BeamFun {
    // join_norm(L) -> case L of [H|T] -> [norm(H) | join_norm(T)]; [] -> [] end
    let norm_h = Form::Case(
        Box::new(Form::CallRemote(String::from("erlang"), String::from("is_integer"), alloc::vec![Form::Var(String::from("H"))])),
        alloc::vec![
            (Form::Atom(String::from("true")), alloc::vec![Form::CallRemote(String::from("erlang"), String::from("integer_to_list"), alloc::vec![Form::Var(String::from("H"))])]),
            (Form::Var(String::from("_")), alloc::vec![Form::Var(String::from("H"))]),
        ],
    );
    let cons_body = Form::Cons(
        Box::new(norm_h),
        Box::new(Form::CallLocal(String::from("join_norm"), alloc::vec![Form::Var(String::from("T"))])),
    );
    let body = Form::Case(
        Box::new(Form::Var(String::from("L"))),
        alloc::vec![
            (Form::Cons(Box::new(Form::Var(String::from("H"))), Box::new(Form::Var(String::from("T")))), alloc::vec![cons_body]),
            (Form::Nil, alloc::vec![Form::Nil]),
        ],
    );
    BeamFun {
        name: String::from("join_norm"),
        arity: 1,
        clauses: alloc::vec![Clause { params: alloc::vec![String::from("L")], guards: Vec::new(), body: alloc::vec![body] }],
    }
}

/// `join_arena(Data, N, Arena)`: read words `Data/8 + i` (i in 0..N) from the arena map.
fn beam_join_arena() -> BeamFun {
    let rec = Clause {
        params: alloc::vec![String::from("D"), String::from("N"), String::from("A")],
        guards: alloc::vec![Form::BinOp(String::from(">"), Box::new(Form::Var(String::from("N"))), Box::new(Form::Integer(0)))],
        body: alloc::vec![Form::Cons(
            Box::new(Form::CallRemote(String::from("maps"), String::from("get"),
                alloc::vec![
                    Form::BinOp(String::from("div"), Box::new(Form::Var(String::from("D"))), Box::new(Form::Integer(8))),
                    Form::Var(String::from("A")), Form::Integer(0)])),
            Box::new(Form::CallLocal(String::from("join_arena"), alloc::vec![
                Form::BinOp(String::from("+"), Box::new(Form::Var(String::from("D"))), Box::new(Form::Integer(8))),
                Form::BinOp(String::from("-"), Box::new(Form::Var(String::from("N"))), Box::new(Form::Integer(1))),
                Form::Var(String::from("A"))])),
        )],
    };
    let end = Clause {
        params: alloc::vec![String::from("_D"), String::from("_N"), String::from("_A")],
        guards: Vec::new(),
        body: alloc::vec![Form::Nil],
    };
    BeamFun { name: String::from("join_arena"), arity: 3, clauses: alloc::vec![rec, end] }
}
