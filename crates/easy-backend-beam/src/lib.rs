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
        // MIR-only pipeline: HIR -> MIR -> verify -> resolve foreign symbols/rtlib -> optimize -> BEAM.
        let m = easy_lang_mir::lower_program_unlinked(program)?;
        easy_lang_mir::verify_program(&m)?;
        let m = resolve_foreign(&m)?;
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
    // MIR-only pipeline: HIR -> MIR -> verify -> optimize -> MIR -> target IR.
    let m = easy_lang_mir::lower_program(p0)?;
    easy_lang_mir::verify_program(&m)?;
    let m = easy_lang_mir::optimize(m);
    mir_beam::lower_to_beam_mir(&m)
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
        let m = lower_to_beam(&p).expect("lower");
        let t = m.to_abstract_text();
        // static closure dispatch: f1's body is emitted and called with the captured value.
        assert!(t.contains("f1__b0"), "forms:\n{t}");
        assert!(t.contains("{integer,1,10}"), "captured value 10:\n{t}");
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
        let t=lower_to_beam(&p).expect("lower").to_abstract_text();
        assert!(t.contains("{atom,1,maps},{atom,1,put}"), "arena map put:\n{t}");
        assert!(t.contains("{atom,1,erlang},{atom,1,get}"), "arena map get:\n{t}");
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
        let t = lower_to_beam(&p).expect("lower").to_abstract_text();
        assert!(t.contains("arenaTop"), "{t}");
        assert!(t.contains("{atom,1,erlang},{atom,1,get}"), "{t}");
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
        let out = lower_to_beam(&p).map(|m| m.to_abstract_text()).expect("lower");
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
        let out = lower_to_beam(&p).map(|m| m.to_abstract_text()).expect("lower");
        assert!(out.contains("arenaTop"), "{out}");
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
        let out = lower_to_beam(&p).map(|m| m.to_abstract_text()).expect("lower");
        assert!(out.contains("f1__b0"), "{out}");
        assert!(out.matches("{function,1,").count() >= 5, "{out}");
    }
}

/// Resolve portable foreign symbols (`std/…`), link the MIR runtime library, and reject symbols
/// this target does not implement.
fn resolve_foreign(p: &easy_lang_mir::MProgram) -> Result<easy_lang_mir::MProgram, String> {
    let mut m = p.clone();
    easy_lang_mir::rtlib::resolve_foreign_default(&mut m, &[]);
    let left = easy_lang_mir::rtlib::unresolved_foreign_for_target(&m, "beam");
    if !left.is_empty() {
        return Err(alloc::format!("program uses foreign symbols not supported by this target: [{}]", left.join(", ")));
    }
    easy_lang_mir::rtlib::link_rtlib(&mut m);
    Ok(m)
}
