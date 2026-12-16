//! Locks the correct concurrency-capability model:
//!
//!   * **Coroutines** = stackless async/await (`spawn`/`await`). Every target maps it to its own
//!     primitive (JS Promise, JVM virtual threads/Executor, CLR Task, BEAM process, native thread),
//!     so it is available on ALL targets.
//!   * **Fibers** = a *stackful* raw stack-pointer switch (`CtxSwitch`). A managed VM cannot swap
//!     the machine stack, so it is native-only.
//!
//! This guards against the earlier modelling bug where `spawn/await` was mislabeled as a
//! native-only "fiber".
use easy_lang_backend_core::Output;
use easy_lang_ir::*;

fn spawn_prog() -> Program {
    let mut pb = ProgramBuilder::new();
    { let mut b = FnBuilder::new("f1", &[]); let v = b.const_i64(42); b.ret(v); pb.add(b.finish()); }
    { let mut b = FnBuilder::new("main", &[]);
      let h = b.spawn_task(0, &[]); let r = b.await_task(h); b.print(r);
      let z = b.const_i64(0); b.ret(z); pb.add(b.finish()); }
    pb.build().unwrap()
}
fn ctx_prog() -> Program {
    let mut b = FnBuilder::new("main", &[]);
    let s = b.const_i64(0); let n = b.const_i64(0); b.ctx_switch(s, n);
    let z = b.const_i64(0); b.ret(z);
    let mut pb = ProgramBuilder::new(); pb.add(b.finish()); pb.build().unwrap()
}

#[test]
fn coroutines_supported_everywhere() {
    let set = easy_lang_backends::default_set();
    let p = spawn_prog();
    for o in [Output::Native, Output::Jvm, Output::Clr, Output::Beam, Output::Js] {
        assert!(set.select(o, &p).is_some(), "coroutines (spawn/await) must be supported on {:?}", o);
    }
}

#[test]
fn stackful_fibers_are_native_only() {
    let set = easy_lang_backends::default_set();
    let p = ctx_prog();
    assert!(set.select(Output::Native, &p).is_some(), "raw CtxSwitch is native-only but native must accept it");
    for o in [Output::Jvm, Output::Clr, Output::Beam, Output::Js] {
        assert!(set.select(o, &p).is_none(), "raw CtxSwitch (stackful fiber) must NOT be accepted on {:?}", o);
    }
}
