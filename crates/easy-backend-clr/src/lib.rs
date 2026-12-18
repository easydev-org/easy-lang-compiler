//! CLR backend: lowers the canonical IR **once** into the CLR-target IR (`ClrAssembly`), then
//! serialises to CIL `.il` assembly which `ilasm` assembles into a real PE/CIL assembly. We never
//! emit C# source and never write PE bytes ourselves.
//!
//! ```text
//!   easy-lang-ir --lower_to_clr--> easy-lang-clr-ir (ClrAssembly/ClrMethod/CilOp)
//!                --to_il()-------> .il --ilasm--> .exe (real CIL)
//! ```
#![no_std]
#![allow(dead_code)]

extern crate alloc;
pub mod mir_clr;

use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use easy_lang_backend_core::{Backend, Feature, Output, Tier};
use easy_lang_clr_ir::{CilOp, ClrAssembly, ClrMethod};
use easy_lang_ir::{BinOp, Func, Inst, Program, Reg, Term, Ty};

const ASSEMBLY: &str = "EasyProgram";
const WRITELINE: &str = "void [mscorlib]System.Console::WriteLine(int64)";
const WRITELINE_STR: &str = "void [mscorlib]System.Console::WriteLine(string)";
/// The generic list of int64 used to model language list values.
const LIST_REF: &str = "class [mscorlib]System.Collections.ArrayList";
const I8: &str = "[mscorlib]System.Int64";
const HASHTABLE: &str = "[mscorlib]System.Collections.Hashtable";

/// CLR type of an IR register (int64 for everything numeric, `string` for `Ty::Str`).
fn is_f64_ty(types: &[Ty], r: Reg) -> bool { matches!(types.get(r as usize), Some(Ty::F64) | Some(Ty::F32)) }

/// Push a boxed object from a register for Hashtable keys/values.
fn push_boxed_clr(code: &mut Vec<CilOp>, types: &[Ty], r: Reg) {
    code.push(CilOp::Ldloc(format!("L{}", r)));
    if types.get(r as usize) != Some(&Ty::Str) && !matches!(types.get(r as usize), Some(Ty::Unit)) {
        code.push(CilOp::Box(String::from(I8)));
    }
}

fn clr_ty(t: Ty) -> &'static str {
    match t {
        Ty::Str => "string",
        // Aggregates (lists/objects) are heterogeneous references; declared `object` and cast at use.
        Ty::Unit => "object",
        Ty::F64 | Ty::F32 => "float64",
        _ => "int64",
    }
}

/// The CLR backend.
pub struct ClrBackend;

impl Backend for ClrBackend {
    fn id(&self) -> &'static str {
        "ssa-clr"
    }
    fn output(&self) -> Output {
        Output::Clr
    }
    fn tier(&self) -> Tier {
        Tier::Aot
    }
    fn supported_features(&self) -> BTreeSet<Feature> {
        supported()
    }
    /// Returns **CIL `.il` assembly text**; the driver runs `ilasm` to produce the `.exe`.
    fn compile(&self, program: &Program) -> Result<Vec<u8>, String> {
        // MIR-only pipeline: HIR -> MIR -> verify -> CLR symbol resolution (LINQ overrides) -> optimize -> CLR.
        let m = easy_lang_mir::lower_program_unlinked(program)?;
        easy_lang_mir::verify_program(&m)?;
        let m = mir_clr::link_for_clr(&m)?;
        let m = easy_lang_mir::optimize(m);
        mir_clr::compile_clr(&m)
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

pub fn ssa_clr_supported(p: &Program) -> bool {
    let have = supported();
    easy_lang_backend_core::program_features(p)
        .into_iter()
        .all(|f| have.contains(&f))
}

fn local_name(r: Reg) -> String {
    format!("L{}", r)
}

/// Lower a program to a CLR assembly. `fN` are static methods over int64; `Main` is the entry.
pub fn lower_to_clr(p0: &Program) -> Result<ClrAssembly, String> {
    // MIR-only pipeline: HIR -> MIR -> verify -> optimize -> MIR -> target IR.
    let m = easy_lang_mir::lower_program(p0)?;
    easy_lang_mir::verify_program(&m)?;
    let m = easy_lang_mir::optimize(m);
    mir_clr::lower_to_clr_mir(&m)
}
#[cfg(test)]
mod tests {
    use super::*;
    use easy_lang_ir::{FnBuilder, ProgramBuilder, Ty};

    #[test]
    fn lowers_capturing_closure() {
        // f1(a, n) = a + n ; main: apply(MakeClosure(f1,[10]), 5)
        let mut pb = ProgramBuilder::new();
        { let mut b = FnBuilder::new("f1", &[("a", Ty::I64), ("n", Ty::I64)]);
          let a = b.load("a").unwrap(); let n = b.load("n").unwrap();
          let s = b.bin(easy_lang_ir::BinOp::Add, a, n); b.ret(s); pb.add(b.finish()); }
        { let mut b = FnBuilder::new("main", &[]);
          let n = b.const_i64(10); let clo = b.make_closure(0, &[n]);
          let five = b.const_i64(5); let r = b.apply(clo, &[five]); b.print(r);
          let z = b.const_i64(0); b.ret(z); pb.add(b.finish()); }
        let p = pb.build().unwrap();
        let asm = lower_to_clr(&p).expect("lower");
        let il = asm.to_il();
        assert!(il.contains("newarr int64"), "il:\n{il}");
        assert!(il.contains("::f1(int64, int64)"), "il:\n{il}");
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
        let il=lower_to_clr(&p).expect("lower").to_il();
        assert!(il.contains("ldc.i8 -2"), "dict tag present:\n{il}");
        assert!(il.contains("int64[] EasyProgram::arena8"), "arena-backed collections:\n{il}");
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
        let il = lower_to_clr(&p).expect("lower").to_il();
        assert!(il.contains("newarr int64"), "{il}");
        assert!(il.contains("ldelem.i8"), "{il}");
        assert!(il.contains("stelem.i8"), "{il}");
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
        let out = lower_to_clr(&p).map(|c| c.to_il()).expect("lower");
        assert!(out.contains("mbox"), "{out}");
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
        let out = lower_to_clr(&p).map(|c| c.to_il()).expect("lower");
        assert!(out.contains("arena8"), "{out}");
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
        let out = lower_to_clr(&p).map(|c| c.to_il()).expect("lower");
        assert!(out.contains(".field public static int64[] arena8"), "{out}");
        assert!(out.matches(".method public static int64").count() >= 5, "{out}");
    }
}
