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
pub mod mir_jvm;

use alloc::collections::BTreeSet;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use easy_lang_backend_core::{Backend, Feature, Output, Tier};
use easy_lang_ir::{BinOp, Func, Inst, Program, Reg, Term, Ty};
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
    fn supported_features(&self) -> BTreeSet<Feature> {
        supported()
    }
    /// Produces **Jasmin `.j` assembly text** (bytes of UTF-8). The driver runs `jasmin` to get
    /// the `.class` file.
    fn compile(&self, program: &Program) -> Result<Vec<u8>, String> {
        // MIR-only pipeline: HIR -> MIR -> verify -> resolve foreign symbols/rtlib -> optimize -> JVM.
        let m = easy_lang_mir::lower_program_unlinked(program)?;
        easy_lang_mir::verify_program(&m)?;
        let m = resolve_foreign(&m)?;
        let m = easy_lang_mir::optimize(m);
        mir_jvm::compile_jvm(&m)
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

/// Programs within the JVM backend's feature subset.
pub fn ssa_jvm_supported(p: &Program) -> bool {
    let have = supported();
    easy_lang_backend_core::program_features(p)
        .into_iter()
        .all(|f| have.contains(&f))
}

/// Lower a whole program to a single JVM class. Function `fN` is a static method returning `long`;
/// `main([Ljava/lang/String;)V` calls `f0` and discards its result.
pub fn lower_to_jvm(p0: &Program) -> Result<JvmClass, String> {
    // MIR-only pipeline: HIR -> MIR -> verify -> optimize -> MIR -> target IR.
    let m = easy_lang_mir::lower_program(p0)?;
    easy_lang_mir::verify_program(&m)?;
    let m = easy_lang_mir::optimize(m);
    mir_jvm::lower_to_jvm_mir(&m)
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
        assert!(j.contains("java/lang/String/valueOf(J)Ljava/lang/String;"), "assembly:\n{}", j);
        assert!(j.contains("invokevirtual java/io/PrintStream/println(Ljava/lang/String;)V"), "assembly:\n{}", j);
    }

    #[test]
    fn lowers_capturing_closure() {
        // f1(a, n) = a + n ; main: n=10; apply(MakeClosure(f1,[n]), 5)
        use easy_lang_ir::{FnBuilder, ProgramBuilder, Ty};
        let mut pb = ProgramBuilder::new();
        { let mut b = FnBuilder::new("f1", &[("a", Ty::I64), ("n", Ty::I64)]);
          let a = b.load("a").unwrap(); let n = b.load("n").unwrap();
          let s = b.bin(BinOp::Add, a, n); b.ret(s); pb.add(b.finish()); }
        { let mut b = FnBuilder::new("main", &[]);
          let n = b.const_i64(10); let clo = b.make_closure(0, &[n]);
          let five = b.const_i64(5); let r = b.apply(clo, &[five]); b.print(r);
          let z = b.const_i64(0); b.ret(z); pb.add(b.finish()); }
        let p = pb.build().unwrap();
        let class = lower_to_jvm(&p).expect("lower");
        let j = class.to_jasmin();
        // static closure dispatch: f1 is called directly with the captured value
        assert!(j.contains("invokestatic EasyProgram/f1(JJ)J"), "assembly:\n{j}");
        assert!(j.contains("ldc2_w 10"), "captured value 10 materialised:\n{j}");
    }

    #[test]
    fn lowers_dict() {
        use easy_lang_ir::{FnBuilder, ProgramBuilder, CollOp};
        let mut pb = ProgramBuilder::new();
        let mut b = FnBuilder::new("main", &[]);
        let k1=b.const_str("a"); let v1=b.const_i64(10);
        let k2=b.const_str("b"); let v2=b.const_i64(20);
        let d=b.coll_op(CollOp::NewDict,&[k1,v1,k2,v2]);
        let ka=b.const_str("a"); let ga=b.coll_op(CollOp::DictGet,&[d,ka]);
        let sum=b.bin(BinOp::Add,ga,v2); b.print(sum);
        let z=b.const_i64(0); b.ret(z); pb.add(b.finish());
        let p=pb.build().unwrap();
        let j=lower_to_jvm(&p).expect("lower").to_jasmin();
        // tagged collection runtime on the arena (dict tag = -2)
        assert!(j.contains("ldc2_w -2"), "dict tag present:\n{j}");
        assert!(j.contains("getstatic EasyProgram/arena8 [J"), "arena-backed collections:\n{j}");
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
        let j = lower_to_jvm(&p).expect("lower").to_jasmin();
        assert!(j.contains("newarray int"), "{j}");
        assert!(j.contains("laload"), "{j}");
        assert!(j.contains("lastore"), "{j}");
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
        let out = lower_to_jvm(&p).map(|c| c.to_jasmin()).expect("lower");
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
        let out = lower_to_jvm(&p).map(|c| c.to_jasmin()).expect("lower");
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
        let out = lower_to_jvm(&p).map(|c| c.to_jasmin()).expect("lower");
        assert!(out.contains(".field static arena8 [J"), "{out}");
        assert!(out.matches(".method public static").count() >= 5, "{out}");
    }
}

/// Resolve portable foreign symbols (`std/…`), link the MIR runtime library, and reject symbols
/// this target does not implement.
fn resolve_foreign(p: &easy_lang_mir::MProgram) -> Result<easy_lang_mir::MProgram, String> {
    let mut m = p.clone();
    easy_lang_mir::rtlib::resolve_foreign_default(&mut m, &[]);
    let left = easy_lang_mir::rtlib::unresolved_foreign_for_target(&m, "jvm");
    if !left.is_empty() {
        return Err(alloc::format!("program uses foreign symbols not supported by this target: [{}]", left.join(", ")));
    }
    easy_lang_mir::rtlib::link_rtlib(&mut m);
    Ok(m)
}
