//! JVM backend: lowers the canonical `easy_lang_ir::Program` **once** into the JVM-target IR
//! (`easy_lang_jvm_ir::JvmClass`) and hands the serialisation (Jasmin `.j` assembly) to the
//! official JVM assembler. We never write class-file bytes ourselves — no constant pool, no
//! branch-offset patching, no StackMapTable. That work belongs to `jasmin`, exactly as the native
//! backend hands machine-code encoding to the ELF/assembler layer.
//!
//! ```text
//!   easy-lang-ir (canonical SSA)
//!      │ lower_to_jvm()   ← the only semantic mapping we maintain
//!      ▼
//!   easy-lang-jvm-ir  (JvmClass / JvmMethod / JOp)
//!      │ to_jasmin()
//!      ▼
//!   .j text ──jasmin──▶ .class bytecode
//! ```
#![no_std]
#![allow(dead_code)]

extern crate alloc;

use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use easy_lang_backend_core::{Backend, Feature, Output, Tier};
use easy_lang_ir::{BinOp, Func, Inst, Program, Reg, Term};
use easy_lang_jvm_ir::{JOp, JvmClass, JvmMethod, SlotAlloc};

const CLASS_NAME: &str = "EasyProgram";
const OBJECT: &str = "java/lang/Object";
const SYSTEM: &str = "java/lang/System";
const PRINT_STREAM: &str = "java/io/PrintStream";

/// The JVM backend.
pub struct JvmBackend;

impl Backend for JvmBackend {
    fn id(&self) -> &'static str {
        "ssa-jvm"
    }
    fn output(&self) -> Output {
        Output::Jvm
    }
    fn tier(&self) -> Tier {
        Tier::Aot
    }
    fn supports_program(&self, p: &Program) -> bool {
        ssa_jvm_supported(p)
    }
    fn supported_features(&self) -> BTreeSet<Feature> {
        supported()
    }
    /// Produces **Jasmin `.j` assembly text** (bytes of UTF-8). The driver runs `jasmin` to get
    /// the `.class` file.
    fn compile(&self, program: &Program) -> Result<Vec<u8>, String> {
        let class = lower_to_jvm(program)?;
        Ok(class.to_jasmin().into_bytes())
    }
}

fn supported() -> BTreeSet<Feature> {
    [
        Feature::ScalarArith,
        Feature::ControlFlow,
        Feature::Call,
        Feature::Print,
    ]
    .into_iter()
    .collect()
}

/// Programs within the JVM backend's feature subset.
pub fn ssa_jvm_supported(p: &Program) -> bool {
    let have = supported();
    easy_lang_backend_core::program_features(p)
        .into_iter()
        .all(|f| have.contains(&f))
}

/// Lower a whole program to a single JVM class. Function `fN` is a static method returning `long`;
/// `main([Ljava/lang/String;)V` calls `f0` and discards its result.
pub fn lower_to_jvm(p: &Program) -> Result<JvmClass, String> {
    if p.funcs.is_empty() {
        return Err("ssa-jvm: program has no functions".into());
    }
    // Reject unsupported instructions up front, never miscompile.
    for f in &p.funcs {
        for b in &f.blocks {
            for ins in &b.insts {
                match ins {
                    Inst::I64(..) | Inst::Bool(..) | Inst::Copy(..) | Inst::Neg(..) | Inst::Not(..)
                    | Inst::Bin(..) | Inst::Select(..) | Inst::Call(..) | Inst::Print(..) => {}
                    other => {
                        return Err(format!(
                            "ssa-jvm: instruction {:?} not supported on the JVM backend",
                            other
                        ))
                    }
                }
            }
        }
    }

    let mut methods = Vec::new();
    for (fi, f) in p.funcs.iter().enumerate() {
        methods.push(lower_func(f, fi)?);
    }
    // Entry stub: main(String[]) { f0(); return; }
    let mut entry = JvmMethod {
        name: String::from("main"),
        desc: String::from("([Ljava/lang/String;)V"),
        is_static: true,
        max_locals: 1,
        max_stack: 4,
        code: Vec::new(),
    };
    // f0 takes parameters only in unusual cases; pass 0 for each (matches existing backends).
    for _ in &p.funcs[0].blocks[0].params {
        entry.code.push(JOp::Const(0));
    }
    entry.code.push(JOp::InvokeStatic(
        String::from(CLASS_NAME),
        String::from("f0"),
        func_desc(&p.funcs[0]),
    ));
    entry.code.push(JOp::Pop);
    entry.code.push(JOp::Return);
    methods.push(entry);

    Ok(JvmClass {
        name: String::from(CLASS_NAME),
        super_name: String::from(OBJECT),
        methods,
    })
}

fn func_desc(f: &Func) -> String {
    let n = f.blocks.first().map(|b| b.params.len()).unwrap_or(0);
    let mut d = String::from("(");
    for _ in 0..n {
        d.push('J');
    }
    d.push_str(")J");
    d
}

/// Lower one IR function to a static JVM method.
///
/// Slot assignment: the first `nparams` long slots are the parameters; every IR register gets a
/// dedicated long slot after that (so `Reg r` → slot `param_base + 2*r`, since a long is 2 slots).
fn lower_func(f: &Func, fi: usize) -> Result<JvmMethod, String> {
    let nparams = f.blocks.first().map(|b| b.params.len()).unwrap_or(0) as u16;

    // Assign a long slot per register, plus scratch slots for phi copies at block edges.
    let mut alloc = SlotAlloc::new();
    for _ in 0..nparams {
        alloc.alloc_long();
    }
    let mut reg_slot: Vec<u16> = Vec::with_capacity(f.types.len());
    for _ in 0..f.types.len() {
        reg_slot.push(alloc.alloc_long());
    }
    // Scratch slots used to stage phi arguments before writing block params (avoids overlap).
    let max_phi = f
        .blocks
        .iter()
        .map(|b| match &b.term {
            Term::Jmp(_, a) => a.len(),
            Term::Br(_, _, ta, _, fa) => ta.len().max(fa.len()),
            _ => 0,
        })
        .max()
        .unwrap_or(0);
    let scratch_base = alloc.next();
    alloc.reserve(max_phi as u16 * 2);
    // Two more scratch longs for comparison/select temporaries.
    alloc.reserve(4);

    let slot = |r: Reg| reg_slot[r as usize];
    let mut code: Vec<JOp> = Vec::new();
    // Prologue: copy the method's incoming long arguments into the block-0 param registers' slots
    // (JVM args live at slots 0,2,4,…; IR block params are registers).
    if let Some(b0) = f.blocks.first() {
        for (k, pref) in b0.params.iter().enumerate() {
            code.push(JOp::Load((k as u16) * 2)); // incoming arg slot for the k-th long
            code.push(JOp::Store(reg_slot[*pref as usize]));
        }
    }
    // Each block param also needs a slot; reuse the register slot when the param register is known,
    // otherwise give it a dedicated slot. In practice block params ARE registers, so slot(p) works.

    for (bi, b) in f.blocks.iter().enumerate() {
        code.push(JOp::Label(block_label(bi)));
        for ins in &b.insts {
            lower_inst(&mut code, ins, &slot)?;
        }
        // Terminator.
        match &b.term {
            Term::Ret(r) => {
                code.push(JOp::Load(slot(*r)));
                code.push(JOp::LReturn);
            }
            Term::Halt => {
                code.push(JOp::Const(0));
                code.push(JOp::LReturn);
            }
            Term::Jmp(target, args) => {
                emit_phi_args(&mut code, args, &f.blocks[*target as usize].params, &slot, scratch_base, 0)?;
                code.push(JOp::Goto(block_label(*target as usize)));
            }
            Term::Br(cond, t_blk, t_args, f_blk, f_args) => {
                // Evaluate the condition, branch to the else arm, run the then arm, then goto.
                let l_else = format!("br_else_{}", bi);
                code.push(JOp::Load(slot(*cond)));
                code.push(JOp::Const(0));
                code.push(JOp::LCmp);
                code.push(JOp::IfEq(l_else.clone()));
                // then arm
                emit_phi_args(&mut code, t_args, &f.blocks[*t_blk as usize].params, &slot, scratch_base, 0)?;
                code.push(JOp::Goto(block_label(*t_blk as usize)));
                // else arm
                code.push(JOp::Label(l_else));
                emit_phi_args(&mut code, f_args, &f.blocks[*f_blk as usize].params, &slot, scratch_base, 0)?;
                code.push(JOp::Goto(block_label(*f_blk as usize)));
            }
        }
    }

    Ok(JvmMethod {
        name: format!("f{}", fi),
        desc: func_desc(f),
        is_static: true,
        max_locals: alloc.next(),
        // Conservative upper bound: each `Const`/`Load` pushes a long (2 slots); nested
        // InvokeStatic arguments add up. 32 longs of headroom is plenty for this subset.
        max_stack: 64,
        code,
    })
}

fn block_label(bi: usize) -> String {
    // A simple, collision-free label per block.
    let mut s = String::from("b");
    push_usize(&mut s, bi);
    s
}

fn push_usize(s: &mut String, mut n: usize) {
    if n == 0 {
        s.push('0');
        return;
    }
    let mut digits = [0u8; 20];
    let mut i = 0;
    while n > 0 {
        digits[i] = b'0' + (n % 10) as u8;
        n /= 10;
        i += 1;
    }
    while i > 0 {
        i -= 1;
        s.push(digits[i] as char);
    }
}

/// Emit `Jmp`-style phi copies: load each arg, store into the corresponding param register slot.
fn emit_phi_args(
    code: &mut Vec<JOp>,
    args: &[Reg],
    params: &[Reg],
    slot: &impl Fn(Reg) -> u16,
    scratch_base: u16,
    offset: usize,
) -> Result<(), String> {
    // Stage into scratch first so parallel assignment is safe, then commit.
    for (k, a) in args.iter().enumerate() {
        let tmp = scratch_base + ((offset + k) as u16) * 2;
        code.push(JOp::Load(slot(*a)));
        code.push(JOp::Store(tmp));
    }
    for (k, p) in params.iter().enumerate() {
        if k >= args.len() {
            break;
        }
        let tmp = scratch_base + ((offset + k) as u16) * 2;
        code.push(JOp::Load(tmp));
        code.push(JOp::Store(slot(*p)));
    }
    Ok(())
}

fn lower_inst(
    code: &mut Vec<JOp>,
    ins: &Inst,
    slot: &impl Fn(Reg) -> u16,
) -> Result<(), String> {
    match ins {
        Inst::I64(r, v) => {
            code.push(JOp::Const(*v));
            code.push(JOp::Store(slot(*r)));
        }
        Inst::Bool(r, v) => {
            code.push(JOp::Const(if *v { 1 } else { 0 }));
            code.push(JOp::Store(slot(*r)));
        }
        Inst::Copy(r, a) => {
            code.push(JOp::Load(slot(*a)));
            code.push(JOp::Store(slot(*r)));
        }
        Inst::Neg(r, a) => {
            code.push(JOp::Load(slot(*a)));
            code.push(JOp::LNeg);
            code.push(JOp::Store(slot(*r)));
        }
        Inst::Not(r, a) => {
            // !a  ==  (a == 0) as long
            code.push(JOp::Load(slot(*a)));
            code.push(JOp::Const(0));
            code.push(JOp::LCmp);
            code.push(JOp::IfEq(format!("nottrue_{}", r)));
            code.push(JOp::Const(0));
            code.push(JOp::Goto(format!("notdone_{}", r)));
            code.push(JOp::Label(format!("nottrue_{}", r)));
            code.push(JOp::Const(1));
            code.push(JOp::Label(format!("notdone_{}", r)));
            code.push(JOp::Store(slot(*r)));
        }
        Inst::Bin(r, op, a, b) => {
            match op {
                BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::BitAnd
                | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr => {
                    code.push(JOp::Load(slot(*a)));
                    code.push(JOp::Load(slot(*b)));
                    code.push(match op {
                        BinOp::Add => JOp::LAdd,
                        BinOp::Sub => JOp::LSub,
                        BinOp::Mul => JOp::LMul,
                        BinOp::Div => JOp::LDiv,
                        BinOp::Mod => JOp::LRem,
                        BinOp::BitAnd => JOp::LAnd,
                        BinOp::BitOr => JOp::LOr,
                        BinOp::BitXor => JOp::LXor,
                        BinOp::Shl => JOp::LShl,
                        BinOp::Shr => JOp::LShr,
                        _ => unreachable!(),
                    });
                    code.push(JOp::Store(slot(*r)));
                }
                BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                    code.push(JOp::Load(slot(*a)));
                    code.push(JOp::Load(slot(*b)));
                    code.push(JOp::LCmp);
                    let t = format!("cmp_{}", r);
                    let d = format!("cmpdone_{}", r);
                    code.push(match op {
                        BinOp::Eq => JOp::IfEq(t.clone()),
                        BinOp::Ne => JOp::IfNe(t.clone()),
                        BinOp::Lt => JOp::IfLt(t.clone()),
                        BinOp::Le => JOp::IfLe(t.clone()),
                        BinOp::Gt => JOp::IfGt(t.clone()),
                        BinOp::Ge => JOp::IfGe(t.clone()),
                        _ => unreachable!(),
                    });
                    code.push(JOp::Const(0));
                    code.push(JOp::Goto(d.clone()));
                    code.push(JOp::Label(t));
                    code.push(JOp::Const(1));
                    code.push(JOp::Label(d));
                    code.push(JOp::Store(slot(*r)));
                }
                other => return Err(format!("ssa-jvm: BinOp {:?} unsupported", other)),
            }
        }
        Inst::Select(r, c, a, b) => {
            code.push(JOp::Load(slot(*c)));
            code.push(JOp::Const(0));
            code.push(JOp::LCmp);
            let el = format!("sel_else_{}", r);
            let dn = format!("sel_done_{}", r);
            code.push(JOp::IfEq(el.clone()));
            code.push(JOp::Load(slot(*a)));
            code.push(JOp::Goto(dn.clone()));
            code.push(JOp::Label(el));
            code.push(JOp::Load(slot(*b)));
            code.push(JOp::Label(dn));
            code.push(JOp::Store(slot(*r)));
        }
        Inst::Call(r, target, args) => {
            for a in args {
                code.push(JOp::Load(slot(*a)));
            }
            let mut desc = String::from("(");
            for _ in args {
                desc.push('J');
            }
            desc.push_str(")J");
            code.push(JOp::InvokeStatic(
                String::from(CLASS_NAME),
                format!("f{}", target),
                desc,
            ));
            code.push(JOp::Store(slot(*r)));
        }
        Inst::Print(reg) => {
            code.push(JOp::GetStatic(
                String::from(SYSTEM),
                String::from("out"),
                String::from("Ljava/io/PrintStream;"),
            ));
            code.push(JOp::Load(slot(*reg)));
            code.push(JOp::InvokeVirtual(
                String::from(PRINT_STREAM),
                String::from("println"),
                String::from("(J)V"),
            ));
        }
        other => return Err(format!("ssa-jvm: instruction {:?} unsupported", other)),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lowers_print_42() {
        // Build a tiny program by hand: print(42).
        use easy_lang_ir::{Block, Func, Program, Ty};
        let f = Func {
            name: String::from("main"),
            types: alloc::vec![Ty::I64],
            blocks: alloc::vec![Block {
                params: alloc::vec![],
                insts: alloc::vec![
                    Inst::I64(0, 42),
                    Inst::Print(0),
                ],
                term: Term::Ret(0),
            }],
        };
        let p = Program {
            funcs: alloc::vec![f],
            ..Default::default()
        };
        let class = lower_to_jvm(&p).expect("lower");
        let j = class.to_jasmin();
        assert!(j.contains(".class public EasyProgram"));
        assert!(j.contains("ldc2_w 42"), "assembly:\n{}", j);
        assert!(j.contains("invokevirtual java/io/PrintStream/println(J)V"));
    }
}
