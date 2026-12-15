// Cooperative preemption (`Inst::Tick`): a frontend inserts ticks at loop back-edges so a
// green-thread scheduler can switch coroutines (preemptive-style fairness without an OS timer).
// The instruction is `Tick(hook)` where `hook` is a scheduler fn pointer register:
//   * hook == 0  -> a single compare+branch, no call (no-op). Programs that emit no Tick: zero cost.
//   * hook != 0  -> the backend calls hook() at that point.
// This is the "preemptive tick" primitive from docs/ir-capability-matrix.md; the per-language
// scheduler (fiber runtime) is supplied by the language that wants it, not by the IR.
use easy_lang_ir::{FnBuilder, Program, ProgramBuilder};

fn build(hook_nonzero: bool) -> Program {
    // main (index 0): tick(hook? sched : 0); return 42.  sched (index 1): prints 77.
    let mut f = FnBuilder::new("main", &[]);
    let hook = if hook_nonzero { f.fn_addr(1) } else { f.const_i64(0) };
    f.tick(hook);
    let r = f.const_i64(42);
    f.ret(r);
    let mut h = FnBuilder::new("sched", &[]);
    let v = h.const_i64(77);
    h.print(v);
    let z = h.const_i64(0);
    h.ret(z);
    let mut pb = ProgramBuilder::new();
    pb.add(f.finish());
    pb.add(h.finish());
    pb.build().unwrap()
}

fn run(name: &str, p: &Program) -> (String, i32) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    let elf = easy_lang_backends::ssa_native::compile_program_elf_for(p, easy_elf::Target::Linux).unwrap();
    let path = format!("/tmp/tick_{}_{}_{}.elf_", name, std::process::id(), n);
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let o = std::process::Command::new(&path).output().unwrap();
    let _ = std::fs::remove_file(&path);
    (String::from_utf8_lossy(&o.stdout).trim().to_string(), o.status.code().unwrap_or(-1))
}

#[test]
fn tick_with_zero_hook_is_a_noop() {
    let (out, code) = run("zero", &build(false));
    assert_eq!(out, "", "hook=0 must not call anything");
    assert_eq!(code, 42, "program still returns its value");
}

#[test]
fn tick_with_hook_calls_the_scheduler() {
    let (out, code) = run("sched", &build(true));
    assert_eq!(out, "77", "hook != 0 must call the scheduler at the tick");
    assert_eq!(code, 42);
}

#[test]
fn tick_is_representable_and_roundtrips() {
    // The instruction must survive encode/decode (postcard) — it is appended at the enum end so
    // existing variant tags stay stable.
    let p = build(true);
    let bytes = p.encode().expect("encode");
    let back = Program::decode(&bytes).expect("decode");
    assert_eq!(back, p);
}
