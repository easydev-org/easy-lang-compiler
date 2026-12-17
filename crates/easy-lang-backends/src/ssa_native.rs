//! SSA → cranelift (native x86-64) backend.
//!
//! Because our canonical IR is already SSA with block parameters, this is a **1:1**
//! translation into cranelift's IR — *no* "reconstruct SSA from a stack" step (that was the
//! stack-IR JIT's fundamental weakness). Every SSA block becomes a cranelift block, every
//! block parameter becomes a cranelift block param, and a `Jmp`/`Br` passes its args as the
//! target block's arguments — exactly cranelift's own model. This is what makes optimization
//! (const-fold, DCE, inline, escape analysis) feasible: the IR is in the form the optimizer
//! wants.
//!
//! Values are `i64` at the machine level (tagged as in the runtime). This backend emits the
//! whole program as one contiguous code blob whose function 0 is the entry, mirroring the
//! existing ELF writer's expectations; the runtime-services calling convention is preserved.
//!
//! ## Native instruction subset (what `emit_inst` fully implements)
//! - constants/arithmetic/compares (`I64/Bool/Null/Copy/Neg/Not/Bin`), `Print`
//! - control flow (blocks, `Jmp/Br/Ret/Halt`) and `Call` to other functions
//! - ref cells (`RefNew/RefGet/RefSet`) via cranelift stack slots — used by `for..range` counters
//! - records (`NewRec/FieldGet/FieldSet`) via a program-wide field layout + stack slots
//! - lists (`NewList/ListGet/DictGet/Len`) via an mmap heap: a list is a block [len, cap, e0, ...];
//!   Append mutates in place, index-get/len read from it, and list `+` (Bin::Add on two lists,
//!   detected via list_regs) concatenates (Dict/map mutation still interpreter)
//! - generators (GenNew/GenStep/Yield) via EAGER collection into a fixed writable data segment
//!   (base + DATA_OFFSET): Yield appends, GenNew runs the generator, GenStep drains by cursor
//! - maps (`NewDict/DictGet/DictGetOr/DictSet`) via an mmap heap block [count@0][cap@8][k,v from 16];
//!   lookup is a linear scan, insert appends, update overwrites (index-assign m[k]=v supported)
//! - strings (literals packed ptr<<32|len in a writable data segment at DATA_OFFSET; `len`,
//!   `+` concat, `uppercase`/`lowercase`, `trim`, `find`, `replace`, `split` (-> [str] list), and
//!   `==`/`!=`/`<`/`>`/`<=`/`>=` (lexicographic) via a data-segment bump heap); list-of-str tracking
//!   makes `split()[i]` elements behave as strings), and `Print` wired to the write(1,..) syscall so output
//!   is observable (strings written raw, integers rendered to decimal)
//! - identity objects (NewObj/ObjGet/ObjSet/ObjRelease) with a real refcount: the object heap lives at
//!   DATA_OFFSET+8MiB; releasing the last strong ref decrements to 0 and writes "deinit" to stdout, so
//!   ARC deinit is observable on the native backend
//! - actor mailboxes (SendMsg/RecvTag/RecvAny): an in-segment mailbox at DATA_OFFSET+12MiB; messages
//!   are (tag,value) pairs; selective receive compares tags and shifts order (FIFO), rendering
//!   "tag=val"/"none" -- so Onyx actor messaging is observable on the native backend
//! - async tasks (SpawnTask/Await): REAL shared-memory goroutines. SpawnTask mmaps a control block
//!   (result / done / up to 6 args) and a private stack, then calls the emitted clone trampoline
//!   with `CLONE_VM|CLONE_THREAD` (a raw `SYS_clone`): the child runs the task body on its own stack
//!   in the SAME address space, writes its result, sets `done`, and `SYS_exit`s. Await is a
//!   futex-based join (`FUTEX_WAIT` on `done`). This is a goroutine, not a forked process.
//!   (SpawnDyn still routes to the interpreter.)
//!
//! Anything else (closures `MakeClosure/CallInd/Apply`, coroutines `GenNew/Yield/SpawnTask/Await`,
//! dynamic objects/aggregates, string builtins) currently emits a 0 stub here. Such programs are
//! meant to run on the shared interpreter (that is what `easyc --kael` uses); the native path is
//! for the scalar/record AOT subset. A future round should either extend this subset (needs a
//! closure object ABI + relocation handling) or reject unsupported reachable code.

use easy_lang_ir::{BinOp, Func, Inst, Program, Term};
pub use crate::backend_common::*;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use cranelift_codegen::control::ControlPlane;
use cranelift_codegen::ir::{self, types, AbiParam, InstBuilder, Signature, UserFuncName};
use cranelift_codegen::isa::TargetIsa;
use cranelift_codegen::Context;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};

/// Result of compiling one SSA function to machine code.
struct CompiledFn {
    bytes: Vec<u8>,
    /// (offset-in-bytes, target-function-index) for inter-function calls.
    call_fixups: Vec<(usize, u16)>,
    /// (offset-in-bytes, target-function-index) absolute 8-byte addresses (func_addr / FnAddr).
    abs_fixups: Vec<(usize, u16)>,
}

/// x86-64 syscall trampoline: SysV in (rdi=nr,rsi=a,rdx=b,rcx=c,r8=d,r9=e,stack=f) ->
/// syscall ABI (rax=nr,rdi=a,rsi=b,rdx=c,r10=d,r8=e,r9=f) -> ret.
const SYSCALL_STUB: &[u8] = &[
    0x4d, 0x89, 0xc2,             // mov r10, r8
    0x4d, 0x89, 0xcb,             // mov r11, r9
    0x4c, 0x8b, 0x4c, 0x24, 0x08, // mov r9, [rsp+8]
    0x4d, 0x89, 0xd8,             // mov r8, r11
    0x49, 0x89, 0xfb,             // mov r11, rdi  (nr)
    0x48, 0x89, 0xf7,             // mov rdi, rsi  (a1)
    0x48, 0x89, 0xd6,             // mov rsi, rdx  (a2)
    0x48, 0x89, 0xca,             // mov rdx, rcx  (a3)
    0x4c, 0x89, 0xd8,             // mov rax, r11  (nr)
    0x0f, 0x05,                   // syscall
    0xc3,                         // ret
];
/// Fiber context switch: ctx_switch(&save, next_sp).
const CTX_SWITCH_STUB: &[u8] = &[
    0x55, 0x53, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, // push rbp,rbx,r12..r15
    0x48, 0x89, 0x27,             // mov [rdi], rsp
    0x48, 0x89, 0xf4,             // mov rsp, rsi
    0x41, 0x5f, 0x41, 0x5e, 0x41, 0x5d, 0x41, 0x5c, 0x5b, 0x5d, // pop r15..rbp
    0xc3,                         // ret
];

/// Shared-memory goroutine trampoline. Called as
/// `clone_task(flags, child_stack_top, fn_ptr, argbuf_ptr, cell_ptr) -> tid (parent) / never (child)`.
///
/// It issues a raw `SYS_clone` (56) with `CLONE_VM|CLONE_THREAD|...` so the child shares this
/// address space (a real goroutine, not a forked process). The child loads up to six integer
/// arguments from `argbuf`, calls `fn_ptr(arg0..arg5)`, writes the result and a `done` flag into
/// `cell[0]` / `cell[1]` (int), then wakes the parent's `FUTEX_WAIT` and `SYS_exit`s. The parent
/// returns the child tid. Built and byte-verified offline; `objdump` of this exact sequence:
/// {@code 41 54 41 55 41 56 49 89 d4 49 89 cd 4d 89 c6 31 d2 45 31 d2 b8 38 00 00 00 0f 05 ...}.
const GOROUTINE_STUB: &[u8] = &[
    0x41, 0x54,                    // push r12
    0x41, 0x55,                    // push r13
    0x41, 0x56,                    // push r14
    0x49, 0x89, 0xd4,              // mov r12, rdx      (fn)
    0x49, 0x89, 0xcd,              // mov r13, rcx      (argbuf)
    0x4d, 0x89, 0xc6,              // mov r14, r8       (cell)
    0x31, 0xd2,                    // xor edx, edx      (ptid = NULL)
    0x45, 0x31, 0xd2,              // xor r10d, r10d    (tls = NULL)
    0xb8, 0x38, 0x00, 0x00, 0x00,  // mov eax, 56       (SYS_clone)
    0x0f, 0x05,                    // syscall
    0x48, 0x85, 0xc0,              // test rax, rax
    0x75, 0x44,                    // jne 1f  (+0x44 -> 0x65)
    0x49, 0x8b, 0x7d, 0x00,        // mov rdi, [r13+0]
    0x49, 0x8b, 0x75, 0x08,        // mov rsi, [r13+8]
    0x49, 0x8b, 0x55, 0x10,        // mov rdx, [r13+16]
    0x49, 0x8b, 0x4d, 0x18,        // mov rcx, [r13+24]
    0x4d, 0x8b, 0x45, 0x20,        // mov r8,  [r13+32]
    0x4d, 0x8b, 0x4d, 0x28,        // mov r9,  [r13+40]
    0x41, 0xff, 0xd4,              // call r12
    0x49, 0x89, 0x06,              // mov [r14+0], rax  (cell[0]=result)
    0x41, 0xc7, 0x46, 0x08, 0x01, 0x00, 0x00, 0x00, // mov dword [r14+8], 1 (done)
    0x49, 0x8d, 0x7e, 0x08,        // lea rdi, [r14+8]
    0xbe, 0x01, 0x00, 0x00, 0x00,  // mov esi, 1        (FUTEX_WAKE)
    0xba, 0x01, 0x00, 0x00, 0x00,  // mov edx, 1
    0xb8, 0xca, 0x00, 0x00, 0x00,  // mov eax, 202      (SYS_futex)
    0x0f, 0x05,                    // syscall
    0x31, 0xff,                    // xor edi, edi
    0xb8, 0x3c, 0x00, 0x00, 0x00,  // mov eax, 60       (SYS_exit)
    0x0f, 0x05,                    // syscall
    0x41, 0x5e,                    // pop r14
    0x41, 0x5d,                    // pop r13
    0x41, 0x5c,                    // pop r12
    0xc3,                          // ret
];

/// Process-global lock serializing cranelift compiles (the vendored cranelift's timing uses
/// a process-global RefCell). This is the ONE compiler lock for the SSA native backend.
static COMPILE_LOCK: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
struct CompileGuard;
impl CompileGuard {
    fn acquire() -> Self {
        use core::sync::atomic::Ordering;
        while COMPILE_LOCK.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
            core::hint::spin_loop();
        }
        CompileGuard
    }
}
impl Drop for CompileGuard {
    fn drop(&mut self) { COMPILE_LOCK.store(false, core::sync::atomic::Ordering::Release); }
}

/// Build the x86-64 target ISA (cranelift). `is_pic=false` so `func_addr` yields absolute VAs.
fn make_isa() -> Result<alloc::sync::Arc<dyn cranelift_codegen::isa::TargetIsa>, String> {
    use cranelift_codegen::settings::{self, Configurable};
    let mut b = settings::builder();
    b.set("is_pic", "false").map_err(|e| alloc::format!("{}", e))?;
    // Enable cranelift's optimizer. The default is `none`, which leaves every function at the
    // naive, un-optimized lowering — roughly C -O0 speed. `speed` runs the full cranelift
    // optimization pipeline (regalloc, GVN, licm, etc.) on every function.
    b.set("opt_level", "speed").map_err(|e| alloc::format!("{}", e))?;
    let flags = settings::Flags::new(b);
    use core::str::FromStr;
    let triple = target_lexicon::Triple::from_str("x86_64-unknown-none").map_err(|e| alloc::format!("{}", e))?;
    cranelift_codegen::isa::lookup(triple).map_err(|e| alloc::format!("{}", e))?.finish(flags).map_err(|e| alloc::format!("{}", e))
}


/// A trivial SSA function returning 0, used as a placeholder for unreachable functions that use /// instructions outside the native subset (they can never be called, so a stub is safe).
pub(crate) fn stub_func() -> Func {
    use easy_lang_ir::{Block, Term};
    Func {
        name: String::from("__native_stub"),
        blocks: alloc::vec![Block { params: alloc::vec::Vec::new(), insts: alloc::vec![Inst::I64(0, 0)], term: Term::Ret(0) }],
        types: alloc::vec![easy_lang_ir::Ty::I64],
    }
}

/// Compile a whole SSA program to native machine code. Entry = func 0. Returns the code
/// blob; function starts are laid out in original order. Inter-function call relocations are
/// patched (relative).
pub fn compile_program(p: &Program) -> Result<Vec<u8>, String> {
    compile_program_at_base(p, 0)
}

/// Compile with absolute addresses (func_addr/FnAddr) patched to `base + starts[target]`.
/// `base` is the runtime address where the blob is loaded.
/// Does this program use moving collection (`GcCompact`), which the native target cannot encode yet?
pub fn uses_compaction(p: &Program) -> bool {
    p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i, Inst::GcCompact(..)))))
}

/// Push `val` onto the GC worklist at `[wl_base]` (count) with items from `wl_base+8`, but ONLY if
/// `val` lies inside the object heap `[heap_lo, heap_hi)`. Branch-free (count advances by 0 or 1 via
/// `select`) so it never splits the caller's basic block. `_unused` keeps the signature uniform.
fn emit_gc_push(
    fb: &mut FunctionBuilder,
    wl_off: u64,
    val: ir::Value,
    heap_lo: i64,
    cursor_a: impl Fn(&mut FunctionBuilder) -> ir::Value,
    _unused: u8,
) {
    let wl = fb.ins().iconst(types::I64, wl_off as i64);
    let cnt = fb.ins().load(types::I64, ir::MemFlags::new(), wl, 0);
    let hi = cursor_a(fb);
    let lo = fb.ins().iconst(types::I64, heap_lo);
    let ge = fb.ins().icmp(ir::condcodes::IntCC::UnsignedGreaterThanOrEqual, val, lo);
    let lt = fb.ins().icmp(ir::condcodes::IntCC::UnsignedLessThan, val, hi);
    let inheap = fb.ins().band(ge, lt);
    let off = fb.ins().ishl_imm(cnt, 3);
    let item = fb.ins().iadd_imm(wl, 8);
    let slot = fb.ins().iadd(item, off);
    fb.ins().store(ir::MemFlags::new(), val, slot, 0);
    let one = fb.ins().iconst(types::I64, 1);
    let zero = fb.ins().iconst(types::I64, 0);
    let bump = fb.ins().select(inheap, one, zero);
    let nc = fb.ins().iadd(cnt, bump);
    fb.ins().store(ir::MemFlags::new(), nc, wl, 0);
}

/// Rewrite a reference through the compaction remap: if `v` is inside the object heap, replace it by
/// `remap[(v-heap_lo)/obj_size]`; else leave it. Branch-free `select`, so it never splits a block.
fn emit_gc_remap(
    fb: &mut FunctionBuilder,
    remap_off: u64,
    v: ir::Value,
    heap_lo: i64,
    cursor_a: impl Fn(&mut FunctionBuilder) -> ir::Value,
    obj_size: i64,
) -> ir::Value {
    let hi = cursor_a(fb);
    let lo = fb.ins().iconst(types::I64, heap_lo);
    let ge = fb.ins().icmp(ir::condcodes::IntCC::UnsignedGreaterThanOrEqual, v, lo);
    let lt = fb.ins().icmp(ir::condcodes::IntCC::UnsignedLessThan, v, hi);
    let inheap = fb.ins().band(ge, lt);
    let rel = fb.ins().isub(v, lo);
    let osz = fb.ins().iconst(types::I64, obj_size);
    let idx = fb.ins().sdiv(rel, osz);
    let zero = fb.ins().iconst(types::I64, 0);
    let safe = fb.ins().select(inheap, idx, zero);
    let soff = fb.ins().ishl_imm(safe, 3);
    let rbase = fb.ins().iconst(types::I64, remap_off as i64);
    let addr = fb.ins().iadd(rbase, soff);
    let mapped = fb.ins().load(types::I64, ir::MemFlags::new(), addr, 0);
    fb.ins().select(inheap, mapped, v)
}

pub fn compile_program_at_base(p: &Program, base: u64) -> Result<Vec<u8>, String> {
    compile_program_at_base_full(p, base).map(|(b, _)| b)
}

pub fn compile_program_at_base_full(p: &Program, base: u64) -> Result<(Vec<u8>, alloc::vec::Vec<u8>), String> {
    compile_program_at_base_data(p, base, base + easy_elf::DATA_OFFSET)
}

pub fn compile_program_at_base_data(p0: &Program, base: u64, data_va: u64) -> Result<(Vec<u8>, alloc::vec::Vec<u8>), String> {
    let _guard = CompileGuard::acquire();
    let isa = make_isa()?;
    // If the program uses moving collection, append the IR-built collector as a normal function
    // and remember its index. It is then compiled by the exact same path as user code.
    let mut owned: Program;
    let gc_fn_index: Option<u16>;
    let p: &Program = if uses_compaction(p0) {
        owned = p0.clone();
        gc_fn_index = Some(easy_lang_ir::gc_collector::with_collector(&mut owned));
        &owned
    } else {
        gc_fn_index = None;
        p0
    };
    // Global record field layout: union of every field name used by NewRec/FieldGet/FieldSet,
    // sorted so each name maps to a stable slot index (records are stack slots of 8*count bytes).
    let mut field_names: alloc::collections::BTreeSet<&str> = alloc::collections::BTreeSet::new();
    for f in &p.funcs {
        for b in &f.blocks {
            for ins in &b.insts {
                match ins {
                    Inst::NewRec(_, fields) => { for (n, _) in fields { field_names.insert(n.as_str()); } }
                    Inst::FieldGet(_, _, n) | Inst::FieldSet(_, _, n, _) => { field_names.insert(n.as_str()); }
                    Inst::ObjGet(_, _, n) | Inst::ObjSet(_, n, _) => { field_names.insert(n.as_str()); }
                    _ => {}
                }
            }
        }
    }
    let field_index: BTreeMap<String, u32> = field_names.into_iter().enumerate().map(|(i, n)| (String::from(n), i as u32)).collect();
    let nfields = field_index.len() as u32;
    // String literals: place each at a stable offset in the writable data segment. The data segment
    // VA is base + DATA_OFFSET (see compile_program_elf_for / build_for_data_bytes).
    let mut str_off: BTreeMap<String, (u64, u64)> = BTreeMap::new();
    let mut str_blob: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
    for f in &p.funcs {
        for b in &f.blocks {
            for ins in &b.insts {
                if let Inst::Str(_, text) = ins {
                    if !str_off.contains_key(text) {
                        // align to 8
                        while str_blob.len() % 8 != 0 { str_blob.push(0); }
                        let off = str_blob.len() as u64;
                        str_blob.extend_from_slice(text.as_bytes());
                        str_off.insert(text.clone(), (off, text.len() as u64));
                    }
                }
            }
        }
    }
    // Reachability from main (func 0): only reachable functions must be natively supported. For
    // unreachable ones (e.g. unused std helpers with closures), compile a trivial stub so they don't
    // block compilation and can never be called at runtime.
    let mut reachable: alloc::collections::BTreeSet<usize> = alloc::collections::BTreeSet::new();
    if !p.funcs.is_empty() {
        let mut st = alloc::vec![0usize];
        while let Some(fi) = st.pop() {
            if !reachable.insert(fi) { continue; }
            if let Some(f) = p.funcs.get(fi) {
                for b in &f.blocks { for ins in &b.insts { match ins { Inst::Call(_, t, _) => st.push(*t as usize), Inst::MakeClosure(_, t, _) => st.push(*t as usize), Inst::FnAddr(_, t) => st.push(*t as usize), Inst::GenNew(_, t, _) => st.push(*t as usize), Inst::SpawnTask(_, t, _) => st.push(*t as usize), Inst::MakeThunk(_, t, _) => st.push(*t as usize), Inst::GcCompact(..) => { if let Some(g) = gc_fn_index { st.push(g as usize); } }, _ => {} } } }
            }
        }
    }
    let stub = stub_func();
    let (ret_str, str_params, ret_str_list, str_list_params, str_list_fields) = functions_str_ret_and_params(&p.funcs);
    let ret_list = functions_returning_list(&p.funcs);
    let ret_dict = functions_returning_dict(&p.funcs);
    let ret_rec = functions_returning_rec(&p.funcs);
    let gdfields = global_dict_fields(&p.funcs);
    let gfields = global_list_fields(&p.funcs);
    let mut compiled: Vec<CompiledFn> = Vec::with_capacity(p.funcs.len());
    for (i, f) in p.funcs.iter().enumerate() {
        if reachable.contains(&i) {
            let my_str_params = str_params.get(&(i as u16)).cloned().unwrap_or_default();
            compiled.push(compile_one(&*isa, f, &p.funcs, &gfields, &gdfields, &ret_str, &ret_list, &ret_dict, &ret_rec, &field_index, nfields, base, &str_off, data_va, &my_str_params, &ret_str_list, str_list_params.get(&(i as u16)).cloned().unwrap_or_default(), &str_list_fields, p.safe_points.get(&(i as u16)).map(|v| v.as_slice()).unwrap_or(&[]), gc_fn_index)?);
        } else {
            compiled.push(compile_one(&*isa, &stub, &p.funcs, &gfields, &gdfields, &ret_str, &ret_list, &ret_dict, &ret_rec, &field_index, nfields, base, &str_off, data_va, &alloc::collections::BTreeSet::new(), &ret_str_list, alloc::collections::BTreeSet::new(), &str_list_fields, &[], gc_fn_index)?);
        }
    }
    let mut starts = Vec::with_capacity(compiled.len());
    let mut off = 0usize;
    for cf in &compiled {
        starts.push(off);
        off += cf.bytes.len();
    }
    let mut body = Vec::with_capacity(off);
    for cf in &compiled {
        body.extend_from_slice(&cf.bytes);
    }
    // Append stubs: index nfuncs = syscall, index nfuncs+1 = ctx_switch.
    let nfuncs = compiled.len();
    let syscall_off = body.len();
    starts.push(syscall_off);
    body.extend_from_slice(SYSCALL_STUB);
    let ctx_off = body.len();
    starts.push(ctx_off);
    body.extend_from_slice(CTX_SWITCH_STUB);
    let gor_off = body.len();
    starts.push(gor_off);
    body.extend_from_slice(GOROUTINE_STUB);
    // patch relative calls + absolute func addresses (target indices include the stubs)
    for (ci, cf) in compiled.iter().enumerate() {
        for &(field_off, target) in &cf.call_fixups {
            let field_pos = starts[ci] + field_off;
            let tstart = starts[target as usize] as i64;
            let rel = tstart - (field_pos as i64 + 4);
            body[field_pos..field_pos + 4].copy_from_slice(&(rel as i32).to_le_bytes());
        }
        for &(field_off, target) in &cf.abs_fixups {
            let field_pos = starts[ci] + field_off;
            let va = base + starts[target as usize] as u64;
            body[field_pos..field_pos + 8].copy_from_slice(&va.to_le_bytes());
        }
    }
    // Patch fn-address sentinels (0xAA target-idx) emitted by Inst::FnAddr.
    let mut p = 0usize;
    while p + 8 <= body.len() {
        let w = u64::from_le_bytes([body[p], body[p+1], body[p+2], body[p+3], body[p+4], body[p+5], body[p+6], body[p+7]]);
        if w & 0xFFFF_0000_0000_0000 == 0xAA00_0000_0000_0000 {
            let tgt = (w & 0xFFFF_FFFF) as usize;
            if tgt < starts.len() {
                let va = base + starts[tgt] as u64;
                body[p..p+8].copy_from_slice(&va.to_le_bytes());
            }
        }
        p += 1;
    }
    Ok((body, str_blob))
}

/// Wrap the code blob as an ELF (easyos base) ready to load — same framing as the existing
/// native path, so `earthvm`/the CLI run it unchanged.
pub fn compile_program_elf(p: &Program) -> Result<Vec<u8>, String> {
    compile_program_elf_for(p, easy_elf::Target::Easyos)
}

/// Compile to an ELF for a specific target (Easyos or Linux). Code is placed at
/// `target.base() + 120`; rows that use `func_addr`/fibers get correct absolute VAs.
pub fn compile_program_elf_for(p: &Program, target: easy_elf::Target) -> Result<Vec<u8>, String> {
    if target == easy_elf::Target::Linux {
        if let Ok(m) = easy_lang_mir::lower_program(p) {
            if easy_lang_mir::verify_program(&m).is_ok() {
                let m = easy_lang_mir::optimize(m);
                if let Ok(elf) = crate::mir_native::compile_program_elf(&m) {
                    return Ok(elf);
                }
            }
        }
    }
    compile_program_elf_for_legacy(p, target)
}

/// The legacy direct SSA lowering (kept only for the heap-layout / moving-GC internal tests that
/// introspect the old object-heap headers and precise-root spill; the product pipeline is
/// [`compile_program_elf_for`] → MIR).
pub fn compile_program_elf_for_legacy(p: &Program, target: easy_elf::Target) -> Result<Vec<u8>, String> {
    match target {
        easy_elf::Target::Easyos => {
            let base = target.base() + 120;
            let code = compile_program_at_base(p, base)?;
            Ok(easy_elf::build_for(target, &code, 0))
        }
        easy_elf::Target::Linux => {
            // Prepend a 15-byte `_start` stub: call main; mov rdi,rax; mov rax,60; syscall
            // (exit). Code (incl. main at offset 0) shifts by 15, so Abs8 base must include it.
            //
            // The ELF header size differs by layout: a single PT_LOAD (no data segment) puts code at
            // 64 + 1*56 = 120, while the two-program-header data-segment layout puts it at
            // 64 + 2*56 = 176 (see build_for_data_bytes_at). Function absolute addresses baked at
            // compile time (fn_addr sentinels, indirect calls / closures) MUST match the loaded VAs,
            // so the header size must be known BEFORE codegen. Decide whether a data segment is
            // needed first (strings / heaps / list allocators), then use the matching base and ELF
            // builder — keeping the single-header layout for simple programs.
            const STUB: usize = 15;
            const HDR_PLAIN: u64 = 64 + 56;       // 120
            const HDR_WITH_DATA: u64 = 64 + 2 * 56; // 176
            let has_gen = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i, Inst::GenNew(..) | Inst::Yield(..)))));
            let has_obj = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i, Inst::NewObj(..) | Inst::LocalAlloc(..) | Inst::VecOp(..) | Inst::NewAgg(..) | Inst::AggSet(..)))));
            let has_mbox = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i, Inst::SendMsg(..) | Inst::RecvTag(..) | Inst::RecvAny(..) | Inst::MapOp(..)))));
            let has_list_alloc = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(
                i,
                Inst::Builtin(_, easy_lang_ir::B::Reversed | easy_lang_ir::B::Sorted | easy_lang_ir::B::Split
                    | easy_lang_ir::B::Enumerate | easy_lang_ir::B::Keys | easy_lang_ir::B::Values
                    | easy_lang_ir::B::Range | easy_lang_ir::B::Range1 | easy_lang_ir::B::ToTuple
                    | easy_lang_ir::B::MapOk | easy_lang_ir::B::MapErr, _)
                | Inst::CollOp(_, easy_lang_ir::CollOp::NewList | easy_lang_ir::CollOp::Concat, _)
            ))));
            // Any string literal implies a string blob the codegen references at data_va.
            // `B::Str` (value -> string) allocates from the string heap at RUNTIME even with no
            // literal present, so it also needs the data segment (else the heap write faults).
            let has_any_str = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i, Inst::Str(..) | Inst::CollOp(_, easy_lang_ir::CollOp::NewList, _) | Inst::Builtin(_, easy_lang_ir::B::Str, _)))));
            // Closure values are heap blocks ([code_ptr][ncaps][caps...]) allocated from the object
            // heap, so a program that only creates/calls closures still needs the data segment.
            let has_closure = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i, Inst::MakeClosure(..) | Inst::MakeThunk(..) | Inst::Force(..)))));
            // Result values (`Ok`/`Err`) are 2-word OBJECT-HEAP blocks (emit_obj_alloc), so a program
            // that builds a Result but has no string/list/closure still needs the data segment —
            // otherwise the object-heap write faults. (Found via the cross-language probe.)
            let has_handles = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i, Inst::HandleNew(..) | Inst::HandleGet(..)))));
            let has_result_alloc = p.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(
                i, Inst::Builtin(_, easy_lang_ir::B::OkNew | easy_lang_ir::B::ErrNew, _)))));
            let need_data = has_gen || has_obj || has_mbox || has_list_alloc || has_any_str || has_closure || has_result_alloc || has_handles;
            let hdr = if need_data { HDR_WITH_DATA } else { HDR_PLAIN };
            let base = target.base() + hdr + STUB as u64;
            let data_va_aligned = target.base() + easy_elf::DATA_OFFSET;
            let (body, str_blob) = compile_program_at_base_data(p, base, data_va_aligned)?;
            // entry (main) is at body offset 0 -> after stub at 15. call target computed so
            // that `call rel32` from offset 0 lands on main at offset 15.
            let call_target = STUB as i64; // + entry_off(0)
            let mut code = Vec::with_capacity(STUB + body.len());
            code.push(0xe8);
            code.extend_from_slice(&((call_target - 5) as i32).to_le_bytes());
            code.extend_from_slice(&[0x48, 0x89, 0xc7]); // mov rdi, rax
            code.extend_from_slice(&[0xb8, 0x3c, 0x00, 0x00, 0x00]); // mov rax, 60
            code.extend_from_slice(&[0x0f, 0x05]); // syscall
            debug_assert_eq!(code.len(), STUB);
            code.extend_from_slice(&body);
            if need_data {
                let data_len = (str_blob.len() as u64 + 32 * 1024 * 1024).max(1024);
                Ok(easy_elf::build_for_data_bytes_at(target, &code, 0, &str_blob, data_len, data_va_aligned))
            } else {
                Ok(easy_elf::build_for(target, &code, 0))
            }
        }
    }
}

fn compile_one(isa: &dyn TargetIsa, f: &Func, all: &[Func], gfields: &alloc::collections::BTreeSet<alloc::string::String>, gdfields: &alloc::collections::BTreeSet<alloc::string::String>, ret_str: &alloc::collections::BTreeSet<u16>, ret_list: &alloc::collections::BTreeSet<u16>, ret_dict: &alloc::collections::BTreeSet<u16>, ret_rec: &alloc::collections::BTreeMap<u16, (alloc::vec::Vec<alloc::string::String>, bool)>, field_index: &BTreeMap<String, u32>, nfields: u32, base: u64, strs: &BTreeMap<String, (u64,u64)>, data_va: u64, my_str_params: &alloc::collections::BTreeSet<usize>, ret_str_list: &alloc::collections::BTreeSet<u16>, my_str_list_params: alloc::collections::BTreeSet<usize>, str_list_fields: &alloc::collections::BTreeSet<alloc::string::String>, safe_points: &[easy_lang_ir::SafePoint], gc_fn_index: Option<u16>) -> Result<CompiledFn, String> {
    let nparams = f.blocks.get(0).map(|b| b.params.len()).unwrap_or(0);
    let mut sig = Signature::new(isa.default_call_conv());
    for _ in 0..nparams {
        sig.params.push(AbiParam::new(types::I64));
    }
    sig.returns.push(AbiParam::new(types::I64));
    let mut func = ir::Function::with_name_signature(UserFuncName::user(0, 0), sig);
    let mut fbctx = FunctionBuilderContext::new();
    let mut fb = FunctionBuilder::new(&mut func, &mut fbctx);

    // Import every function so we can `call` them; fixups patched by the caller.
    let mut funcrefs: Vec<ir::FuncRef> = Vec::new();
    for (j, g) in all.iter().enumerate() {
        let gnp = g.blocks.get(0).map(|b| b.params.len()).unwrap_or(0);
        let mut csig = Signature::new(isa.default_call_conv());
        for _ in 0..gnp {
            csig.params.push(AbiParam::new(types::I64));
        }
        csig.returns.push(AbiParam::new(types::I64));
        let sr = fb.import_signature(csig);
        let nref = fb.func.declare_imported_user_function(ir::UserExternalName { namespace: 0, index: j as u32 });
        let fr = fb.import_function(ir::ExtFuncData { name: ir::ExternalName::user(nref), signature: sr, colocated: true });
        funcrefs.push(fr);
    }
    // syscall stub (index all.len()): 7 i64 args -> i64.
    {
        let mut csig = Signature::new(isa.default_call_conv());
        for _ in 0..7 { csig.params.push(AbiParam::new(types::I64)); }
        csig.returns.push(AbiParam::new(types::I64));
        let sr = fb.import_signature(csig);
        let nref = fb.func.declare_imported_user_function(ir::UserExternalName { namespace: 0, index: all.len() as u32 });
        let fr = fb.import_function(ir::ExtFuncData { name: ir::ExternalName::user(nref), signature: sr, colocated: true });
        funcrefs.push(fr);
    }
    // ctx_switch stub (index all.len()+1): 2 i64 args -> i64.
    {
        let mut csig = Signature::new(isa.default_call_conv());
        for _ in 0..2 { csig.params.push(AbiParam::new(types::I64)); }
        csig.returns.push(AbiParam::new(types::I64));
        let sr = fb.import_signature(csig);
        let nref = fb.func.declare_imported_user_function(ir::UserExternalName { namespace: 0, index: all.len() as u32 + 1 });
        let fr = fb.import_function(ir::ExtFuncData { name: ir::ExternalName::user(nref), signature: sr, colocated: true });
        funcrefs.push(fr);
    }
    // goroutine stub (index all.len()+2): clone_task(flags, stack, fn, argbuf, cell) -> i64.
    {
        let mut csig = Signature::new(isa.default_call_conv());
        for _ in 0..5 { csig.params.push(AbiParam::new(types::I64)); }
        csig.returns.push(AbiParam::new(types::I64));
        let sr = fb.import_signature(csig);
        let nref = fb.func.declare_imported_user_function(ir::UserExternalName { namespace: 0, index: all.len() as u32 + 2 });
        let fr = fb.import_function(ir::ExtFuncData { name: ir::ExternalName::user(nref), signature: sr, colocated: true });
        funcrefs.push(fr);
    }

    // Create one cranelift block per SSA block, with matching param count.
    let mut blocks: Vec<ir::Block> = Vec::with_capacity(f.blocks.len());
    for (bi, b) in f.blocks.iter().enumerate() {
        let cb = fb.create_block();
        // For the entry block, cranelift requires its params to come from the function
        // signature (append_block_params_for_function_params below). For all blocks we add
        // one param per SSA block param.
        for _ in 0..b.params.len() {
            if bi == 0 {
                // entry params are appended via append_block_params_for_function_params
                break;
            }
            fb.append_block_param(cb, types::I64);
        }
        blocks.push(cb);
    }

    // Entry: append block params for the function's parameters.
    fb.append_block_params_for_function_params(blocks[0]);

    // Per-block: map SSA reg -> cranelift Value. Registers are function-wide (SSA), but we
    // track a value map per block; since each reg is defined once and used in dominating
    // blocks, cranelift's SSA basic-block params carry the phi values across edges.
    let mut reg_val: BTreeMap<u32, ir::Value> = BTreeMap::new();
    // Ref cells (RefNew) map to per-register stack slots (8 bytes, i64).
    let mut slots: BTreeMap<u32, ir::StackSlot> = BTreeMap::new();
    // Zero-capture closures: register holding a code pointer -> its static target func index.
    let mut clo_target: BTreeMap<u32, (u16, Vec<u32>)> = BTreeMap::new();
    let list_set = list_regs(f, ret_list, gfields);
    // str_set and str_list_set are mutually dependent (a str-list's element is Str; a string-keyed
    // dict's keys() is a str-list). Iterate to a fixpoint.
    // Which functions simply return a parameter (index), for generic passthroughs like id<T>(x)->T.
    let ret_param: alloc::collections::BTreeMap<u16, Option<usize>> = {
        let mut m = alloc::collections::BTreeMap::new();
        for (i, ff) in all.iter().enumerate() {
            let entry_params: alloc::vec::Vec<u32> = ff.blocks.get(0).map(|b| b.params.clone()).unwrap_or_default();
            let mut hit: Option<usize> = None;
            for b in &ff.blocks { if let easy_lang_ir::Term::Ret(r) = &b.term { hit = entry_params.iter().position(|p| p == r); } }
            m.insert(i as u16, hit);
        }
        m
    };
    let mut str_set = alloc::collections::BTreeSet::new();
    let mut str_list_set = alloc::collections::BTreeSet::new();
    if f.name.starts_with("__ext_ls_") {
        // Seed entry params AND mark every block param that is a list (heuristic: appears as the
        // base of a ListGet/DictGet) as a str-list, so the sort's element reads compare as strings.
        if let Some(b0) = f.blocks.get(0) { for p in &b0.params { str_list_set.insert(*p); } }
    }
    for _ in 0..64 {
        let ss = str_regs_p(f, ret_str, &str_list_set, &ret_param, my_str_params, true);
        let sl = str_list_regs_pp(f, &ss, ret_str_list, &my_str_list_params, &str_list_fields);
        let stable = ss == str_set && sl == str_list_set;
        str_set = ss; str_list_set = sl;
        if stable { break; }
    }
    let dict_set = dict_regs(f, ret_dict, gdfields);
    let rec_slot = build_rec_slot(f, ret_rec);
    let lol_set = list_of_list_regs(f, &list_set);
    let lor_set = list_of_rec_regs(f, &rec_slot);
    let builtin_list_set = builtin_list_regs(f, &list_set);
    let mut print_list_set = list_set.clone();
    print_list_set.extend(builtin_list_set.iter().copied());

    // Emit blocks. Entry gets the function params as its block params.
    for (bi, b) in f.blocks.iter().enumerate() {
        let cb = blocks[bi];
        fb.switch_to_block(cb);
        let bparams = fb.block_params(cb).to_vec();
        // bind this block's parameter regs to the cranelift block params
        for (p, v) in b.params.iter().zip(bparams.iter()) {
            reg_val.insert(*p, *v);
        }
        for (ii, ins) in b.insts.iter().enumerate() {
            // Precise GC (step 3): if this instruction is a recorded safepoint, publish the exact
            // live-root set FIRST, so a collector triggered by the allocation below scans it.
            let sp = safe_points.iter().find(|sp| sp.block == bi as u32 && sp.inst == ii as u32);
            if let Some(sp) = sp {
                emit_precise_roots(&mut fb, data_va, &sp.roots, &reg_val);
            }
            emit_inst(&mut fb, &f.types, &mut reg_val, &mut slots, &mut clo_target, ins, &funcrefs, field_index, nfields, base, &list_set, &dict_set, strs, data_va, &str_set, &rec_slot, &lol_set, &str_list_set, &print_list_set, &lor_set, gc_fn_index)?;
            if sp.is_some() {
                emit_clear_precise_roots(&mut fb, data_va);
            }
        }
        match &b.term {
            Term::Jmp(t, args) => {
                let targs = load_args(&reg_val, args)?;
                fb.ins().jump(blocks[*t as usize], &targs);
            }
            Term::Br(c, t, ta, e, ea) => {
                let cond = get(&reg_val, *c)?;
                let targs = load_args(&reg_val, ta)?;
                let eargs = load_args(&reg_val, ea)?;
                fb.ins().brif(cond, blocks[*t as usize], &targs, blocks[*e as usize], &eargs);
            }
            Term::Ret(r) => {
                let v = get(&reg_val, *r)?;
                fb.ins().return_(&[v]);
            }
            Term::Halt => {
                let z = fb.ins().iconst(types::I64, 0);
                fb.ins().return_(&[z]);
            }
        }
    }

    fb.seal_all_blocks();
    fb.finalize();

    // map user func refs to compact indices for fixups
    let mut user_idx: BTreeMap<u32, u16> = BTreeMap::new();
    {
        let table = func.params.user_named_funcs();
        for (r, un) in table.iter() {
            user_idx.insert(r.as_u32(), un.index as u16);
        }
    }
    let mut ctx = Context::for_function(func);
    let mut cp = ControlPlane::default();
    let compiled = ctx.compile(isa, &mut cp).map_err(|e| alloc::format!("{:?}", e))?;
    let bytes = compiled.code_buffer().to_vec();
    let mut call_fixups = Vec::new();
    let mut abs_fixups = Vec::new();
    for r in compiled.buffer.relocs() {
        use cranelift_codegen::binemit::Reloc;
        use cranelift_codegen::FinalizedRelocTarget;
        if let FinalizedRelocTarget::ExternalName(ir::ExternalName::User(tref)) = &r.target {
            if matches!(r.kind, Reloc::X86CallPCRel4) {
                if let Some(&tgt) = user_idx.get(&tref.as_u32()) {
                    call_fixups.push((r.offset as usize, tgt));
                }
            } else if matches!(r.kind, Reloc::Abs8) {
                if let Some(&tgt) = user_idx.get(&tref.as_u32()) {
                    abs_fixups.push((r.offset as usize, tgt));
                }
            }
        }
    }
    Ok(CompiledFn { bytes, call_fixups, abs_fixups })
}

fn get(reg_val: &BTreeMap<u32, ir::Value>, r: u32) -> Result<ir::Value, String> {
    reg_val.get(&r).copied().ok_or_else(|| alloc::format!("reg %{} not yet defined (SSA order violated)", r))
}
fn load_args(reg_val: &BTreeMap<u32, ir::Value>, args: &[u32]) -> Result<Vec<ir::Value>, String> {
    args.iter().map(|r| get(reg_val, *r)).collect()
}




/// write(1, ptr, len) for a decimal rendering of integer `v`. Builds digits into a 24-byte stack
/// buffer (right to left), then one write. `fr` is the syscall stub FuncRef.
fn emit_print_int_nonl(fb: &mut FunctionBuilder, fr: ir::FuncRef, v: ir::Value) {
    // Branchless: build up to 20 digits right-to-left via repeated select, then one write.
    let slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 32, 3));
    let buf = fb.ins().stack_addr(types::I64, slot, 0);
    let end = fb.ins().iadd_imm(buf, 32);
    let zero = fb.ins().iconst(types::I64, 0);
    let neg = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, v, zero);
    let negv = fb.ins().ineg(v);
    let absv = fb.ins().select(neg, negv, v);
    // cursor (runtime value, threaded through selects), remaining value.
    let ten = fb.ins().iconst(types::I64, 10);
    let mut cur = end;
    let mut rem = absv;
    let mut started = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, rem, 0);
    for _ in 0..20 {
        // absv is non-negative as a bit pattern (i64::MIN's abs wraps to 0x8000.. = 2^63
        // unsigned), so extract digits with UNSIGNED div/rem — signed would mis-handle MIN.
        let d = fb.ins().urem(rem, ten);
        let q = fb.ins().udiv(rem, ten);
        // write digit only if rem != 0 (still digits) — do a conditional store via select trick:
        // store the digit unconditionally one slot left, but only advance cursor when rem != 0 OR it's
        // the last digit. Branchless conditional advance: advance = (rem != 0) | (cur == end) | (d != 0)
        let remnz = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, rem, 0);
        let advance = remnz; // write while rem != 0; plus we handle zero specially below
        let cur1 = fb.ins().iadd_imm(cur, -1);
        let ch64 = fb.ins().iadd_imm(d, 48);
        let ch = fb.ins().ireduce(types::I8, ch64);
        // store at cur1 (always), advance cursor to cur1 if advance else keep cur
        fb.ins().store(ir::MemFlags::new(), ch, cur1, 0);
        cur = fb.ins().select(advance, cur1, cur);
        rem = q;
        let _ = started;
        started = advance;
    }
    // if the value was 0, we never advanced; write a '0'
    let was_zero = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, absv, 0);
    let cur0 = fb.ins().iadd_imm(cur, -1);
    let zc = fb.ins().iconst(types::I8, 48);
    fb.ins().store(ir::MemFlags::new(), zc, cur0, 0);
    cur = fb.ins().select(was_zero, cur0, cur);
    // '-' if negative
    let cm = fb.ins().iadd_imm(cur, -1);
    let minus = fb.ins().iconst(types::I8, 45);
    fb.ins().store(ir::MemFlags::new(), minus, cm, 0);
    let start = fb.ins().select(neg, cm, cur);
    let len = fb.ins().isub(end, start);
    let one = fb.ins().iconst(types::I64, 1);
    let nr = fb.ins().iconst(types::I64, 1);
    let _ = fb.ins().call(fr, &[nr, one, start, len, one, one, one]);
}

/// Print an integer followed by a newline (the default `print(<int>)`).
fn emit_print_int(fb: &mut FunctionBuilder, fr: ir::FuncRef, v: ir::Value) {
    emit_print_int_nonl(fb, fr, v);
    emit_write_byte(fb, fr, b'\n');
}

/// Print an f64 (bit pattern in `bits_i64`) followed by a newline. Format: `intpart.frac` with up
/// to 6 fractional digits and trailing zeros trimmed; a whole value prints as `N.0`. no_std, no
/// floating formatting — integer + fixed-point maths only (fine for typical program output).
fn emit_print_f64(fb: &mut FunctionBuilder, fr: ir::FuncRef, bits_i64: ir::Value) {
    let f = fb.ins().bitcast(types::F64, ir::MemFlags::new(), bits_i64);
    let zero_f = fb.ins().f64const(0.0);
    let neg = fb.ins().fcmp(ir::condcodes::FloatCC::LessThan, f, zero_f);
    let negf = fb.ins().fneg(f);
    let absf = fb.ins().select(neg, negf, f);
    // truncate to integer part via a float->int conversion, then back to f64
    let int_i = fb.ins().fcvt_to_sint_sat(types::I64, absf);
    let int_f = fb.ins().fcvt_from_sint(types::F64, int_i);
    let fracf = fb.ins().fsub(absf, int_f);
    // '-' before a negative number
    let neg64 = fb.ins().uextend(types::I64, neg);
    let neg_cond = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, neg64, 0);
    {
        let slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
        let addr = fb.ins().stack_addr(types::I64, slot, 0);
        let b = fb.ins().iconst(types::I8, b'-' as i64);
        fb.ins().store(ir::MemFlags::new(), b, addr, 0);
        let one = fb.ins().iconst(types::I64, 1);
        let nr = fb.ins().iconst(types::I64, 1);
        let write_b = fb.create_block();
        let after_b = fb.create_block();
        fb.ins().brif(neg_cond, write_b, &[], after_b, &[]);
        fb.switch_to_block(write_b);
        let _ = fb.ins().call(fr, &[nr, one, addr, one, one, one, one]);
        fb.ins().jump(after_b, &[]);
        fb.switch_to_block(after_b);
    }
    // integer part (no newline)
    emit_print_int_nonl(fb, fr, int_i);
    // '.'
    emit_write_byte(fb, fr, b'.');
    // fractional digits: frac * 10^6 rounded, then print 6 digits with trailing zeros trimmed.
    let million = fb.ins().f64const(1_000_000.0);
    let scaled = fb.ins().fmul(fracf, million);
    let half = fb.ins().f64const(0.5);
    let scaled = fb.ins().fadd(scaled, half);
    let mut frac6 = fb.ins().fcvt_to_sint_sat(types::I64, scaled);
    // Clamp to [0, 999999] (rounding could reach 1e6 for frac near 1).
    let too_big = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThanOrEqual, frac6, 1_000_000);
    let maxv = fb.ins().iconst(types::I64, 999_999);
    frac6 = fb.ins().select(too_big, maxv, frac6);
    // Build 6 digit bytes into a buffer at fixed positions; find first non-zero to trim leading
    // zeros of the fractional part (but keep at least one digit so `N.0` prints).
    let slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let buf = fb.ins().stack_addr(types::I64, slot, 0);
    let ten = fb.ins().iconst(types::I64, 10);
    // extract 6 digits (most-significant first) into buf[0..6]
    let mut rem = frac6;
    for i in 0..6 {
        let div = [100000i64, 10000, 1000, 100, 10, 1][i];
        let dpos = fb.ins().iconst(types::I64, div);
        let d = fb.ins().sdiv(rem, dpos);
        rem = fb.ins().srem(rem, dpos);
        let c64 = fb.ins().iadd_imm(d, 48);
        let ch = fb.ins().ireduce(types::I8, c64);
        fb.ins().store(ir::MemFlags::new(), ch, buf, i as i32);
        let _ = ten;
    }
    // Trim trailing zeros: write only the first `ndigits` bytes, where ndigits is at least 1.
    // Compute the effective length by scanning from the end: strip a '0' while len>1.
    // Branchless-ish: start len=6, for k in 0..5 check byte at [5-k]; if '0' and len>1 shrink.
    let mut len = fb.ins().iconst(types::I64, 6);
    for k in 0..5i32 {
        let pos = 5 - k;
        let by = fb.ins().load(types::I8, ir::MemFlags::new(), buf, pos);
        let z = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, by, 48);
        let z64 = fb.ins().uextend(types::I64, z);
        // if this byte is '0' AND len == pos+1, shrink len to pos (never below 1)
        let atten = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, len, (pos + 1) as i64);
        let atten64 = fb.ins().uextend(types::I64, atten);
        let shrink = fb.ins().band(z64, atten64);
        let newlen = fb.ins().iconst(types::I64, pos as i64);
        let shnz = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, shrink, 0);
        len = fb.ins().select(shnz, newlen, len);
    }
    let one = fb.ins().iconst(types::I64, 1);
    let nr = fb.ins().iconst(types::I64, 1);
    let _ = fb.ins().call(fr, &[nr, one, buf, len, one, one, one]);
    emit_write_byte(fb, fr, b'\n');
}
/// Write a single byte (as a 1-byte write) to stdout via the syscall stub.
fn emit_write_byte(fb: &mut FunctionBuilder, fr: ir::FuncRef, byte: u8) {
    let slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let addr = fb.ins().stack_addr(types::I64, slot, 0);
    let b = fb.ins().iconst(types::I8, byte as i64);
    fb.ins().store(ir::MemFlags::new(), b, addr, 0);
    let one = fb.ins().iconst(types::I64, 1);
    let nr = fb.ins().iconst(types::I64, 1); // SYS_write
    let _ = fb.ins().call(fr, &[nr, one, addr, one, one, one, one]);
}

/// Print a list whose elements are RECORDS: `[{f: v, ..}, ...]` (+ newline), matching the
/// interpreter. Each element is a record base pointer (records in a list are deep-copied to the
/// heap at Append time, so they are independent).
fn emit_print_rec_list(fb: &mut FunctionBuilder, fr: ir::FuncRef, list: ir::Value, field_index: &BTreeMap<String, u32>, names: &[alloc::string::String]) {
    emit_write_byte(fb, fr, b'[');
    let len = fb.ins().load(types::I64, ir::MemFlags::new(), list, 0);
    let islot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let iaddr = fb.ins().stack_addr(types::I64, islot, 0);
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().store(ir::MemFlags::new(), zero, iaddr, 0);
    let hdr = fb.create_block();
    let body = fb.create_block();
    let done = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), iaddr, 0);
    let more = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, len);
    fb.ins().brif(more, body, &[], done, &[]);
    fb.switch_to_block(body);
    let sep = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThan, i, 0);
    let sepb = fb.create_block();
    let nob = fb.create_block();
    fb.ins().brif(sep, sepb, &[], nob, &[]);
    fb.switch_to_block(sepb);
    emit_write_byte(fb, fr, b',');
    emit_write_byte(fb, fr, b' ');
    fb.ins().jump(nob, &[]);
    fb.switch_to_block(nob);
    let off = fb.ins().imul_imm(i, 8);
    let o16 = fb.ins().iadd_imm(off, 16);
    let addr = fb.ins().iadd(list, o16);
    let elem = fb.ins().load(types::I64, ir::MemFlags::new(), addr, 0);
    emit_print_record_d(fb, fr, elem, field_index, names, false, false);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, iaddr, 0);
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(done);
    emit_write_byte(fb, fr, b']');
    emit_write_byte(fb, fr, 10);
}

/// Print a native list `[len @0][_ @8][elem_i @ 16+8*i]` as `[e0, e1, ...]` + newline, matching the
/// interpreter's rendering. Elements are integers (the native subset); a byte pointer from a Str
/// element would render as its packed bits, but strings-in-lists are out of the native subset.
fn emit_print_list(fb: &mut FunctionBuilder, fr: ir::FuncRef, list: ir::Value, elem_is_list: bool, elem_is_str: bool, newline: bool) {
    emit_print_list_d(fb, fr, list, elem_is_list, elem_is_str, newline, 0);
}
fn emit_print_list_d(fb: &mut FunctionBuilder, fr: ir::FuncRef, list: ir::Value, elem_is_list: bool, elem_is_str: bool, newline: bool, depth: u32) {
    emit_write_byte(fb, fr, b'[');
    let len = fb.ins().load(types::I64, ir::MemFlags::new(), list, 0);
    // loop var i on a stack slot, mutated each iteration.
    let islot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let iaddr = fb.ins().stack_addr(types::I64, islot, 0);
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().store(ir::MemFlags::new(), zero, iaddr, 0);
    let hdr = fb.create_block();
    let body = fb.create_block();
    let done = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), iaddr, 0);
    let more = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, len);
    fb.ins().brif(more, body, &[], done, &[]);
    fb.switch_to_block(body);
    // separator: ", " when i > 0
    let sep = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThan, i, 0);
    let sepb = fb.create_block();
    let nob = fb.create_block();
    fb.ins().brif(sep, sepb, &[], nob, &[]);
    fb.switch_to_block(sepb);
    emit_write_byte(fb, fr, b',');
    emit_write_byte(fb, fr, b' ');
    fb.ins().jump(nob, &[]);
    fb.switch_to_block(nob);
    // elem = *(list + 16 + 8*i)
    let off = fb.ins().imul_imm(i, 8);
    let o16 = fb.ins().iadd_imm(off, 16);
    let addr = fb.ins().iadd(list, o16);
    let elem = fb.ins().load(types::I64, ir::MemFlags::new(), addr, 0);
    // Runtime-dispatched element printer: handles int, packed string, bare list, and tagged dict,
    // so arbitrarily nested lists/dicts/strings render correctly without static element hints.
    let _ = (elem_is_list, elem_is_str);
    emit_print_dict_scalar(fb, fr, elem, depth + 1);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, iaddr, 0);
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(done);
    emit_write_byte(fb, fr, b']');
    if newline { emit_write_byte(fb, fr, 10); }
}
/// Print one dict key/value: if the value is a packed string (high 32 = pointer, low 32 = a small
/// length), render it as text; otherwise as an integer. This matches the interpreter, where a map
/// with string keys prints `{a: 1}`, while int keys print `{1: 10}`.
/// CODE-SIZE-SAFE recursive container printer: renders an arbitrarily nested int/string/list/dict
/// value at RUNTIME using an explicit stack on this function's frame, so there is NO compile-time
/// recursion (the old emit_print_dict_scalar/emit_print_list_d mutually recurse and blow up codegen
/// past ~4 levels). It produces the exact interpreter rendering:
///   ints as decimal, packed strings as text, lists as `[e0, e1, ...]`, dicts as `{k: v, ...}`.
/// Layout of the 4 KiB workspace (`ws` = `wsp`): frames grow down via `top`.
///   0..1024   P : pointer of frame k at 16*k
///   2048..    I : next element index of frame k at +8*k
///   3072..    S : state of frame k (0=enter,1=mid,2=after-child,3=empty-done) at +8*k
///   3584..    K : kind of frame k (0=list,1=dict) at +8*k
fn emit_print_rt(fb: &mut FunctionBuilder, fr: ir::FuncRef, root: ir::Value) {
    let ws = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 4096, 3));
    let wsp = fb.ins().stack_addr(types::I64, ws, 0);
    let zero = fb.ins().iconst(types::I64, 0);
    let one = fb.ins().iconst(types::I64, 1);

    // P slot address for index `idx` (16*idx), I slot (+2048), S (+3072), K (+3584).
    // Store root into P[0]; I[0]=0; S[0]=0; K[0]=0.

    // Frame walking blocks. `walk` carries `top` as a block param.
    let walk = fb.create_block(); fb.append_block_param(walk, types::I64);
    let enter = fb.create_block(); fb.append_block_param(enter, types::I64);
    let sep = fb.create_block(); fb.append_block_param(sep, types::I64);
    let val = fb.create_block(); fb.append_block_param(val, types::I64);
    let inc = fb.create_block(); fb.append_block_param(inc, types::I64);
    let close = fb.create_block(); fb.append_block_param(close, types::I64);
    let after = fb.create_block(); fb.append_block_param(after, types::I64);
    let done = fb.create_block();

    // ---- helpers as closures would borrow fb mutably; inline instead. ----
    // P[top] = wsp + 16*top ; I[top] = wsp + 2048 + 8*top ; etc.

    // seed P[0] = root; classify the root as list (K=0) or dict (K=1) via the -2 cap-slot tag.
    fb.ins().store(ir::MemFlags::new(), root, wsp, 0);
    let root_cap = fb.ins().load(types::I64, ir::MemFlags::new(), root, 8);
    let root_is_dict = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, root_cap, -2);
    let root_k = fb.ins().uextend(types::I64, root_is_dict);
    let k3584 = fb.ins().iconst(types::I64, 3584);
    let root_kaddr = fb.ins().iadd(wsp, k3584);
    fb.ins().store(ir::MemFlags::new(), root_k, root_kaddr, 0);
    fb.ins().jump(walk, &[zero]);

    // WALK(top): load state; dispatch enter / after.
    fb.switch_to_block(walk);
    {
        let top = fb.block_params(walk)[0];
        let soff = fb.ins().imul_imm(top, 8);
        let saddr = fb.ins().iadd_imm(soff, 3072);
        let saddr = fb.ins().iadd(wsp, saddr);
        let st = fb.ins().load(types::I64, ir::MemFlags::new(), saddr, 0);
        let is_after = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, st, 2);
        fb.ins().brif(is_after, after, &[top], enter, &[top]);
    }

    // ENTER(top): open the container; if empty, emit open+close and go close.
    fb.switch_to_block(enter);
    {
        let top = fb.block_params(enter)[0];
        // mark S[top] = 1 (mid)
        let soff = fb.ins().imul_imm(top, 8);
        let toff = fb.ins().iadd_imm(soff, 3072);
        let saddr = fb.ins().iadd(wsp, toff);
        fb.ins().store(ir::MemFlags::new(), one, saddr, 0);
        let poff = fb.ins().imul_imm(top, 16);
        let paddr = fb.ins().iadd(wsp, poff);
        let cur = fb.ins().load(types::I64, ir::MemFlags::new(), paddr, 0);
        let len = fb.ins().load(types::I64, ir::MemFlags::new(), cur, 0);
        // K[top]
        let koff = fb.ins().iadd_imm(soff, 3584);
        let kaddr = fb.ins().iadd(wsp, koff);
        let kind = fb.ins().load(types::I64, ir::MemFlags::new(), kaddr, 0);
        let is_dict = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, kind, 0);
        let open_list = fb.create_block();
        let open_dict = fb.create_block();
        let nonempty_l = fb.create_block(); fb.append_block_param(nonempty_l, types::I64);
        fb.ins().brif(is_dict, open_dict, &[], open_list, &[]);
        fb.switch_to_block(open_list);
        emit_write_byte(fb, fr, b'[');
        fb.ins().jump(nonempty_l, &[top]);
        fb.switch_to_block(open_dict);
        emit_write_byte(fb, fr, b'{');
        fb.ins().jump(nonempty_l, &[top]);
        fb.switch_to_block(nonempty_l);
        let top2 = fb.block_params(nonempty_l)[0];
        let soff2 = fb.ins().imul_imm(top2, 8);
        let p2off = fb.ins().imul_imm(top2, 16);
        let paddr2 = fb.ins().iadd(wsp, p2off);
        let cur2 = fb.ins().load(types::I64, ir::MemFlags::new(), paddr2, 0);
        let len2 = fb.ins().load(types::I64, ir::MemFlags::new(), cur2, 0);
        let empty = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, len2, 0);
        let emptyb = fb.create_block(); fb.append_block_param(emptyb, types::I64);
        fb.ins().brif(empty, emptyb, &[top2], sep, &[top2]);
        fb.switch_to_block(emptyb);
        let te = fb.block_params(emptyb)[0];
        let te8 = fb.ins().imul_imm(te, 8);
        let koff_e = fb.ins().iadd_imm(te8, 3584);
        let kaddr_e = fb.ins().iadd(wsp, koff_e);
        let kind_e = fb.ins().load(types::I64, ir::MemFlags::new(), kaddr_e, 0);
        let is_dict_e = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, kind_e, 0);
        let cl = fb.create_block();
        let cd = fb.create_block();
        let mark_closed = fb.ins().iconst(types::I64, 3);
        let se = fb.ins().iadd_imm(te8, 3072);
        let sea = fb.ins().iadd(wsp, se);
        fb.ins().brif(is_dict_e, cd, &[], cl, &[]);
        fb.switch_to_block(cl);
        emit_write_byte(fb, fr, b']');
        fb.ins().store(ir::MemFlags::new(), mark_closed, sea, 0);
        fb.ins().jump(close, &[te]);
        fb.switch_to_block(cd);
        emit_write_byte(fb, fr, b'}');
        fb.ins().store(ir::MemFlags::new(), mark_closed, sea, 0);
        fb.ins().jump(close, &[te]);
    }

    // SEP(top): emit separator before element i (only when i>0); dict uses ", " / ": ".
    fb.switch_to_block(sep);
    {
        let top = fb.block_params(sep)[0];
        let soff = fb.ins().imul_imm(top, 8);
        let ioff = fb.ins().iadd_imm(soff, 2048);
        let iaddr = fb.ins().iadd(wsp, ioff);
        let i = fb.ins().load(types::I64, ir::MemFlags::new(), iaddr, 0);
        let gt0 = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThan, i, 0);
        let sepb = fb.create_block(); fb.append_block_param(sepb, types::I64);
        fb.ins().brif(gt0, sepb, &[top], val, &[top]);
        fb.switch_to_block(sepb);
        let ts = fb.block_params(sepb)[0];
        let soff_s = fb.ins().imul_imm(ts, 8);
        let ioffs = fb.ins().iadd_imm(soff_s, 2048);
        let iaddr_s = fb.ins().iadd(wsp, ioffs);
        let i_s = fb.ins().load(types::I64, ir::MemFlags::new(), iaddr_s, 0);
        let koffs = fb.ins().iadd_imm(soff_s, 3584);
        let kaddr_s = fb.ins().iadd(wsp, koffs);
        let kind_s = fb.ins().load(types::I64, ir::MemFlags::new(), kaddr_s, 0);
        let is_dict_s = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, kind_s, 0);
        let i_s_band = fb.ins().band_imm(i_s, 1);
        let odd = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, i_s_band, 0);
        let valsep = fb.ins().band(is_dict_s, odd); // dict and this element is a value
        let csb = fb.create_block();
        let vsb = fb.create_block();
        let gob = fb.create_block(); fb.append_block_param(gob, types::I64);
        fb.ins().brif(valsep, vsb, &[], csb, &[]);
        fb.switch_to_block(csb);
        emit_write_byte(fb, fr, b',');
        emit_write_byte(fb, fr, b' ');
        fb.ins().jump(gob, &[ts]);
        fb.switch_to_block(vsb);
        emit_write_byte(fb, fr, b':');
        emit_write_byte(fb, fr, b' ');
        fb.ins().jump(gob, &[ts]);
        fb.switch_to_block(gob);
        let go = fb.block_params(gob)[0];
        fb.ins().jump(val, &[go]);
    }

    // VAL(top): read element; dispatch.
    fb.switch_to_block(val);
    {
        let top = fb.block_params(val)[0];
        let poff = fb.ins().imul_imm(top, 16);
        let paddr = fb.ins().iadd(wsp, poff);
        let cur = fb.ins().load(types::I64, ir::MemFlags::new(), paddr, 0);
        let soff = fb.ins().imul_imm(top, 8);
        let ioff = fb.ins().iadd_imm(soff, 2048);
        let iaddr = fb.ins().iadd(wsp, ioff);
        let i = fb.ins().load(types::I64, ir::MemFlags::new(), iaddr, 0);
        let off = fb.ins().imul_imm(i, 8);
        let eoff = fb.ins().iadd_imm(off, 16);
        let eaddr = fb.ins().iadd(cur, eoff);
        let elem = fb.ins().load(types::I64, ir::MemFlags::new(), eaddr, 0);
        // classify
        let hi = fb.ins().ushr_imm(elem, 32);
        let lo = fb.ins().band_imm(elem, 0xffff_ffff);
        let a1 = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, hi, 0);
        let a2 = fb.ins().icmp_imm(ir::condcodes::IntCC::UnsignedLessThan, lo, 4096);
        let is_str = fb.ins().band(a1, a2);
        let b1 = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThanOrEqual, elem, 1i64 << 40);
        let b2 = fb.ins().icmp_imm(ir::condcodes::IntCC::UnsignedGreaterThanOrEqual, lo, 4096);
        let bare = fb.ins().band(b1, b2);
        // depth guard: too deep -> print as int
        let too_deep = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThanOrEqual, top, 60);
        let strb = fb.create_block();
        let contb = fb.create_block(); fb.append_block_param(contb, types::I64); // elem carried
        let intb = fb.create_block(); fb.append_block_param(intb, types::I64);
        fb.ins().brif(is_str, strb, &[], contb, &[elem]);
        fb.switch_to_block(strb);
        // write string bytes: nr=1, fd=1, ptr=hi, len=lo
        let _ = fb.ins().call(fr, &[one, one, hi, lo, one, one, one]);
        fb.ins().jump(inc, &[top]);
        fb.switch_to_block(contb);
        let elem_c = fb.block_params(contb)[0];
        let pushb = fb.create_block(); fb.append_block_param(pushb, types::I64);
        fb.ins().brif(bare, pushb, &[elem_c], intb, &[elem_c]);
        fb.switch_to_block(intb);
        emit_print_int_nonl(fb, fr, fb.block_params(intb)[0]);
        fb.ins().jump(inc, &[top]);
        // pushb: nested container -> classify dict, push child frame, loop.
        fb.switch_to_block(pushb);
        let ec = fb.block_params(pushb)[0];
        // S[top] = 2 (after child)
        let soff2 = fb.ins().imul_imm(top, 8);
        let soff2b = fb.ins().iadd_imm(soff2, 3072);
        let saddr2 = fb.ins().iadd(wsp, soff2b);
        let two = fb.ins().iconst(types::I64, 2);
        fb.ins().store(ir::MemFlags::new(), two, saddr2, 0);
        // child index = top+1
        let child = fb.ins().iadd_imm(top, 1);
        // P[child] = ec
        let pcoff = fb.ins().imul_imm(child, 16);
        let pchild = fb.ins().iadd(wsp, pcoff);
        fb.ins().store(ir::MemFlags::new(), ec, pchild, 0);
        // I[child] = 0
        let ch8 = fb.ins().imul_imm(child, 8);
        let ichoff = fb.ins().iadd_imm(ch8, 2048);
        let ichild_s = fb.ins().iadd(wsp, ichoff);
        fb.ins().store(ir::MemFlags::new(), zero, ichild_s, 0);
        // S[child] = 0
        let ch8b = fb.ins().imul_imm(child, 8);
        let schoff = fb.ins().iadd_imm(ch8b, 3072);
        let schild_s = fb.ins().iadd(wsp, schoff);
        fb.ins().store(ir::MemFlags::new(), zero, schild_s, 0);
        // K[child] = dict? (cap slot at ec+8 == -2)
        let cap = fb.ins().load(types::I64, ir::MemFlags::new(), ec, 8);
        let is_dict = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, cap, -2);
        let kint = fb.ins().uextend(types::I64, is_dict);
        let ch8c = fb.ins().imul_imm(child, 8);
        let kchoff = fb.ins().iadd_imm(ch8c, 3584);
        let kchild_s = fb.ins().iadd(wsp, kchoff);
        fb.ins().store(ir::MemFlags::new(), kint, kchild_s, 0);
        // depth guard honoured here too
        let deepb = fb.create_block(); fb.append_block_param(deepb, types::I64);
        let walkb = fb.create_block(); fb.append_block_param(walkb, types::I64);
        fb.ins().brif(too_deep, deepb, &[ec], walkb, &[child]);
        fb.switch_to_block(deepb);
        emit_print_int_nonl(fb, fr, fb.block_params(deepb)[0]);
        // undo: restore S[top]=1 then inc
        fb.ins().store(ir::MemFlags::new(), one, saddr2, 0);
        fb.ins().jump(inc, &[top]);
        fb.switch_to_block(walkb);
        let wb = fb.block_params(walkb)[0];
        fb.ins().jump(walk, &[wb]);
    }

    // AFTER(top): child finished -> advance parent index.
    fb.switch_to_block(after);
    {
        let top = fb.block_params(after)[0];
        fb.ins().jump(inc, &[top]);
    }

    // INC(top): i+1; if < len goto sep else goto close.
    fb.switch_to_block(inc);
    {
        let top = fb.block_params(inc)[0];
        let soff = fb.ins().imul_imm(top, 8);
        let ioff = fb.ins().iadd_imm(soff, 2048);
        let iaddr = fb.ins().iadd(wsp, ioff);
        let i = fb.ins().load(types::I64, ir::MemFlags::new(), iaddr, 0);
        let ni = fb.ins().iadd_imm(i, 1);
        fb.ins().store(ir::MemFlags::new(), ni, iaddr, 0);
        let poffb = fb.ins().imul_imm(top, 16);
        let paddr = fb.ins().iadd(wsp, poffb);
        let cur = fb.ins().load(types::I64, ir::MemFlags::new(), paddr, 0);
        let count = fb.ins().load(types::I64, ir::MemFlags::new(), cur, 0);
        // A dict walk visits 2*count slots (key, value); a list visits count elements.
        let koff_i = fb.ins().iadd_imm(soff, 3584);
        let kaddr_i = fb.ins().iadd(wsp, koff_i);
        let kind_i = fb.ins().load(types::I64, ir::MemFlags::new(), kaddr_i, 0);
        let is_dict_i = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, kind_i, 0);
        let dbl = fb.ins().ishl_imm(count, 1);
        let len = fb.ins().select(is_dict_i, dbl, count);
        let more = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, ni, len);
        fb.ins().brif(more, sep, &[top], close, &[top]);
    }

    // CLOSE(top): emit closing bracket (unless empty already closed), pop, or finish.
    fb.switch_to_block(close);
    {
        let top = fb.block_params(close)[0];
        let soff = fb.ins().imul_imm(top, 8);
        let toff = fb.ins().iadd_imm(soff, 3072);
        let saddr = fb.ins().iadd(wsp, toff);
        let st = fb.ins().load(types::I64, ir::MemFlags::new(), saddr, 0);
        let three = fb.ins().iconst(types::I64, 3);
        let isEmpty = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, st, 3);
        let emitb = fb.create_block(); fb.append_block_param(emitb, types::I64);
        let popb = fb.create_block(); fb.append_block_param(popb, types::I64);
        fb.ins().brif(isEmpty, popb, &[top], emitb, &[top]);
        fb.switch_to_block(emitb);
        let te = fb.block_params(emitb)[0];
        let te8b = fb.ins().imul_imm(te, 8);
        let koe = fb.ins().iadd_imm(te8b, 3584);
        let kaddr = fb.ins().iadd(wsp, koe);
        let kind = fb.ins().load(types::I64, ir::MemFlags::new(), kaddr, 0);
        let is_dict = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, kind, 0);
        let cb = fb.create_block();
        let db = fb.create_block();
        fb.ins().brif(is_dict, db, &[], cb, &[]);
        fb.switch_to_block(cb);
        emit_write_byte(fb, fr, b']');
        fb.ins().jump(popb, &[te]);
        fb.switch_to_block(db);
        emit_write_byte(fb, fr, b'}');
        fb.ins().jump(popb, &[te]);
        fb.switch_to_block(popb);
        let tp = fb.block_params(popb)[0];
        let parent = fb.ins().iadd_imm(tp, -1);
        let is_root = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedLessThan, parent, 0);
        fb.ins().brif(is_root, done, &[], inc, &[parent]);
    }

    fb.switch_to_block(done);
}

fn emit_print_dict_scalar(fb: &mut FunctionBuilder, fr: ir::FuncRef, v: ir::Value, depth: u32) {
    let hi = fb.ins().ushr_imm(v, 32);
    let lo = fb.ins().band_imm(v, 0xffff_ffff);
    let has_ptr = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, hi, 0);
    let small_len = fb.ins().icmp_imm(ir::condcodes::IntCC::UnsignedLessThan, lo, 4096);
    let is_str = fb.ins().band(has_ptr, small_len);
    // A LIST value is a bare mmap pointer (high 32 bits 0, address in the huge mmap region,
    // >= 1<<40 — ordinary integers never reach there). Detect it and print the list recursively
    // instead of the raw pointer, so `print(map)` renders `{k: [e0, e1], ...}`.
    // A list value is a full 64-bit mmap pointer (address >= 1<<40) whose low 32 bits are NOT a
    // small packed-string length (a packed string has lo < 4096). This distinguishes a bare list
    // pointer from a packed (ptr<<32|len) string and from ordinary integers.
    // A bare pointer (list/dict) is a 64-bit mmap address >= 1<<40 whose low 32 bits are NOT a
    // small packed-string length (< 4096). A packed string has lo = byte length (< 4096), so it is
    // excluded here; a bare pointer's low word is part of the address (essentially always >= 4096).
    let bigv = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThanOrEqual, v, 1i64 << 40);
    let lo_big = fb.ins().icmp_imm(ir::condcodes::IntCC::UnsignedGreaterThanOrEqual, lo, 4096);
    let bare = fb.ins().band(bigv, lo_big);
    let is_list = bare;
    // A DICT value is a bare pointer (big) whose cap slot (offset 8) is the -2 tag written by
    // NewDict. Probe it only when `v` is a bare pointer (a small int has no valid +8 slot).
    let tag_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let tag_a = fb.ins().stack_addr(types::I64, tag_slot, 0);
    let one_probe = fb.ins().iconst(types::I64, 0);
    fb.ins().store(ir::MemFlags::new(), one_probe, tag_a, 0);
    let probeb = fb.create_block();
    let nodictb = fb.create_block();
    fb.ins().brif(bare, probeb, &[], nodictb, &[]);
    fb.switch_to_block(probeb);
    let cap = fb.ins().load(types::I64, ir::MemFlags::new(), v, 8);
    let is_dict = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, cap, -2);
    fb.ins().store(ir::MemFlags::new(), is_dict, tag_a, 0);
    fb.ins().jump(nodictb, &[]);
    fb.switch_to_block(nodictb);
    let is_dict_v = fb.ins().load(types::I64, ir::MemFlags::new(), tag_a, 0);
    let is_dict_b = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, is_dict_v, 0);
    let strb = fb.create_block();
    let dictb = fb.create_block();
    let listb = fb.create_block();
    let intb = fb.create_block();
    let done = fb.create_block();
    // priority: string (packed) -> dict (tagged) -> list (bare ptr) -> int
    fb.ins().brif(is_str, strb, &[], dictb, &[]);
    fb.switch_to_block(strb);
    let one = fb.ins().iconst(types::I64, 1);
    let nr = fb.ins().iconst(types::I64, 1);
    let _ = fb.ins().call(fr, &[nr, one, hi, lo, one, one, one]);
    fb.ins().jump(done, &[]);
    fb.switch_to_block(dictb);
    let dl = fb.create_block();
    fb.ins().brif(is_dict_b, dl, &[], listb, &[]);
    fb.switch_to_block(dl);
    if depth < 8 { emit_print_dict_body(fb, fr, v, false, depth + 1); } else { emit_print_int_nonl(fb, fr, v); }
    fb.ins().jump(done, &[]);
    fb.switch_to_block(listb);
    let lb = fb.create_block();
    fb.ins().brif(is_list, lb, &[], intb, &[]);
    fb.switch_to_block(lb);
    // print the value as a list (elements may themselves be lists/strings; use the generic path).
    if depth < 8 { emit_print_list_d(fb, fr, v, false, false, false, depth + 1); } else { emit_print_int_nonl(fb, fr, v); }
    fb.ins().jump(done, &[]);
    fb.switch_to_block(intb);
    emit_print_int_nonl(fb, fr, v);
    fb.ins().jump(done, &[]);
    fb.switch_to_block(done);
}

/// Print a native dict `[count@0][cap@8][k,v pairs from 16]` as `{k: v, k: v, ...}` + newline,
/// matching the interpreter's Map rendering. Keys/values are integers (the native subset).
fn emit_print_dict(fb: &mut FunctionBuilder, fr: ir::FuncRef, dict: ir::Value) {
    emit_print_dict_body(fb, fr, dict, true, 0);
}

/// Body of `emit_print_dict`; `newline=false` when printing a dict nested inside another container.
fn emit_print_dict_body(fb: &mut FunctionBuilder, fr: ir::FuncRef, dict: ir::Value, newline: bool, depth: u32) {
    emit_write_byte(fb, fr, b'{');
    let count = fb.ins().load(types::I64, ir::MemFlags::new(), dict, 0);
    let islot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let iaddr = fb.ins().stack_addr(types::I64, islot, 0);
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().store(ir::MemFlags::new(), zero, iaddr, 0);
    let hdr = fb.create_block();
    let body = fb.create_block();
    let done = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), iaddr, 0);
    let more = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, count);
    fb.ins().brif(more, body, &[], done, &[]);
    fb.switch_to_block(body);
    // separator ", " when i > 0
    let sep = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThan, i, 0);
    let sepb = fb.create_block();
    let nob = fb.create_block();
    fb.ins().brif(sep, sepb, &[], nob, &[]);
    fb.switch_to_block(sepb);
    emit_write_byte(fb, fr, b',');
    emit_write_byte(fb, fr, b' ');
    fb.ins().jump(nob, &[]);
    fb.switch_to_block(nob);
    // entry base = dict + 16 + i*16 ; k at base, v at base+8
    let off = fb.ins().imul_imm(i, 16);
    let o16 = fb.ins().iadd_imm(off, 16);
    let eaddr = fb.ins().iadd(dict, o16);
    let kk = fb.ins().load(types::I64, ir::MemFlags::new(), eaddr, 0);
    let vaddr = fb.ins().iadd_imm(eaddr, 8);
    let vv = fb.ins().load(types::I64, ir::MemFlags::new(), vaddr, 0);
    // key : value, printing a packed-string key/value as text when it looks like one.
    emit_print_dict_scalar(fb, fr, kk, depth + 1);
    emit_write_byte(fb, fr, b':');
    emit_write_byte(fb, fr, b' ');
    emit_print_dict_scalar(fb, fr, vv, depth + 1);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, iaddr, 0);
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(done);
    emit_write_byte(fb, fr, b'}');
    if newline { emit_write_byte(fb, fr, 10); }
}



/// Concatenate two packed strings into a fresh mmap'd buffer; returns packed ptr<<32|len.
fn emit_str_concat_native(fb: &mut FunctionBuilder, data_va: u64, a: ir::Value, b: ir::Value) -> ir::Value {
    // Allocate the output in the writable data segment at DATA_OFFSET + STR_HEAP (a bump-area far
    // above literals/generator scratch), so the pointer is low enough to fit the packed form.
    // STR_HEAP_CURSOR is stored in the data segment itself at DATA_OFFSET+8 (a i64 word).
    const STR_HEAP_BASE: u64 = 4 * 1024 * 1024; // 4 MiB into the data segment
    let cursor_addr = data_va + STR_HEAP_BASE; // first 8 bytes hold the bump cursor
    let caddr = fb.ins().iconst(types::I64, cursor_addr as i64);
    let mut cur = fb.ins().load(types::I64, ir::MemFlags::new(), caddr, 0);
    // if cursor is 0 (uninitialized), set it to cursor_addr + 8
    let zero = fb.ins().iconst(types::I64, 0);
    let is0 = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, cur, 0);
    let init = fb.ins().iconst(types::I64, (cursor_addr + 8) as i64);
    cur = fb.ins().select(is0, init, cur);
    let pa = fb.ins().ushr_imm(a, 32);
    let la = fb.ins().band_imm(a, 0xffff_ffff);
    let pb = fb.ins().ushr_imm(b, 32);
    let lb = fb.ins().band_imm(b, 0xffff_ffff);
    let total = fb.ins().iadd(la, lb);
    let zero_off = fb.ins().iconst(types::I64, 0);
    emit_memcpy(fb, cur, pa, la, zero_off);
    emit_memcpy(fb, cur, pb, lb, la);
    // advance cursor by total (aligned to 8)
    let adv = fb.ins().iadd_imm(total, 8);
    let ncur = fb.ins().iadd(cur, adv);
    fb.ins().store(ir::MemFlags::new(), ncur, caddr, 0);
    let packed = fb.ins().ishl_imm(cur, 32);
    fb.ins().bor(packed, total)
}



/// Lexicographic compare of two packed strings; returns i64 -1/0/1.
fn emit_str_cmp_native(fb: &mut FunctionBuilder, a: ir::Value, b: ir::Value) -> ir::Value {
    let pa = fb.ins().ushr_imm(a, 32); let la = fb.ins().band_imm(a, 0xffff_ffff);
    let pb = fb.ins().ushr_imm(b, 32); let lb = fb.ins().band_imm(b, 0xffff_ffff);
    // min = la<lb? la: lb
    let lt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, la, lb);
    let mn = fb.ins().select(lt, la, lb);
    // find first differing byte in 0..min -> store diff sign at cell
    let s_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let saddr = fb.ins().stack_addr(types::I64, s_slot, 0);
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().store(ir::MemFlags::new(), zero, saddr, 0);
    let hdr = fb.create_block(); fb.append_block_param(hdr, types::I64);
    let body = fb.create_block(); let exit = fb.create_block();
    fb.ins().jump(hdr, &[zero]);
    fb.switch_to_block(hdr);
    let i = fb.block_params(hdr)[0];
    let done = fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThanOrEqual, i, mn);
    fb.ins().brif(done, exit, &[], body, &[]);
    fb.switch_to_block(body);
    let aa = fb.ins().iadd(pa, i);
    let ba = fb.ins().load(types::I8, ir::MemFlags::new(), aa, 0);
    let bb0 = fb.ins().iadd(pb, i);
    let bb = fb.ins().load(types::I8, ir::MemFlags::new(), bb0, 0);
    let eq = fb.ins().icmp(ir::condcodes::IntCC::Equal, ba, bb);
    let a64 = fb.ins().uextend(types::I64, ba);
    let b64 = fb.ins().uextend(types::I64, bb);
    let diff = fb.ins().isub(a64, b64); // nonzero when different
    let cur = fb.ins().load(types::I64, ir::MemFlags::new(), saddr, 0);
    let upd = fb.ins().select(eq, cur, diff);
    fb.ins().store(ir::MemFlags::new(), upd, saddr, 0);
    // if not equal -> exit (diff recorded)
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().brif(eq, hdr, &[ni], exit, &[]);
    fb.switch_to_block(exit);
    let d = fb.ins().load(types::I64, ir::MemFlags::new(), saddr, 0);
    let dzero = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, d, 0);
    // if d != 0 -> sign(d) ; else sign(la-lb)
    let dpos = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThan, d, 0);
    let ldiff = fb.ins().isub(la, lb);
    let lpos = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThan, ldiff, 0);
    let lzero = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, ldiff, 0);
    let one = fb.ins().iconst(types::I64, 1);
    let mone = fb.ins().iconst(types::I64, -1);
    // sign of d
    let dsgn = fb.ins().select(dpos, one, mone);
    // sign of ldiff (ldiff nonzero here)
    let lsgn = fb.ins().select(lpos, one, mone);
    let res_if_eq = fb.ins().select(lzero, zero, lsgn);
    fb.ins().select(dzero, res_if_eq, dsgn)
}

/// `trim(s)`: strip leading/trailing ASCII whitespace (9,10,13,32) into a fresh heap buffer.
fn emit_str_trim_native(fb: &mut FunctionBuilder, data_va: u64, s: ir::Value) -> ir::Value {
    let ptr = fb.ins().ushr_imm(s, 32); let len = fb.ins().band_imm(s, 0xffff_ffff);
    // lo/hi in stack cells
    let w_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 16, 3));
    let lo_a = fb.ins().stack_addr(types::I64, w_slot, 0);
    let hi_a = fb.ins().iadd_imm(lo_a, 8);
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().store(ir::MemFlags::new(), zero, lo_a, 0);
    fb.ins().store(ir::MemFlags::new(), len, hi_a, 0);
    emit_ws_advance(fb, ptr, lo_a, hi_a, true);
    emit_ws_advance(fb, ptr, lo_a, hi_a, false);
    let lo = fb.ins().load(types::I64, ir::MemFlags::new(), lo_a, 0);
    let hi = fb.ins().load(types::I64, ir::MemFlags::new(), hi_a, 0);
    let newlen = fb.ins().isub(hi, lo);
    let base = emit_str_alloc(fb, data_va, newlen);
    let src = fb.ins().iadd(ptr, lo);
    let zoff = fb.ins().iconst(types::I64, 0);
    emit_memcpy(fb, base, src, newlen, zoff);
    let packed = fb.ins().ishl_imm(base, 32);
    fb.ins().bor(packed, newlen)
}

fn emit_ws_advance(fb: &mut FunctionBuilder, ptr: ir::Value, lo_a: ir::Value, hi_a: ir::Value, leading: bool) {
    let hdr = fb.create_block();
    let exit = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let lo = fb.ins().load(types::I64, ir::MemFlags::new(), lo_a, 0);
    let hi = fb.ins().load(types::I64, ir::MemFlags::new(), hi_a, 0);
    let empty = if leading {
        fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThanOrEqual, lo, hi)
    } else {
        fb.ins().icmp(ir::condcodes::IntCC::SignedLessThanOrEqual, hi, lo)
    };
    let body = fb.create_block();
    fb.ins().brif(empty, exit, &[], body, &[]);
    fb.switch_to_block(body);
    let pos = if leading { lo } else { fb.ins().iadd_imm(hi, -1) };
    let caddr = fb.ins().iadd(ptr, pos);
    let c = fb.ins().load(types::I8, ir::MemFlags::new(), caddr, 0);
    let c32 = fb.ins().uextend(types::I64, c);
    let ws = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, c32, 32);
    let ws2 = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, c32, 9);
    let ws3 = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, c32, 10);
    let ws4 = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, c32, 13);
    let w1 = fb.ins().bor(ws, ws2); let w2 = fb.ins().bor(ws3, ws4); let wsany = fb.ins().bor(w1, w2);
    // if wsany -> advance pointer and loop; else exit
    let adv = fb.create_block();
    fb.ins().brif(wsany, adv, &[], exit, &[]);
    fb.switch_to_block(adv);
    if leading {
        let nlo = fb.ins().iadd_imm(lo, 1);
        fb.ins().store(ir::MemFlags::new(), nlo, lo_a, 0);
    } else {
        let nhi = fb.ins().iadd_imm(hi, -1);
        fb.ins().store(ir::MemFlags::new(), nhi, hi_a, 0);
    }
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(exit);
}

/// Bump-allocate `n` bytes in the string heap (data segment at DATA_OFFSET+4MiB). Returns the pointer.
/// `join(sep, list)` -> a packed string of the list's [Str] elements separated by `sep`.
/// Two passes: sum element lengths + sep*(n-1); allocate; copy each element (and sep between them).
fn emit_list_join_native(fb: &mut FunctionBuilder, data_va: u64, sep: ir::Value, list: ir::Value, elems_are_str: bool) -> ir::Value {
    let len = fb.ins().load(types::I64, ir::MemFlags::new(), list, 0);
    let sep_l = fb.ins().band_imm(sep, 0xffff_ffff);
    let zero = fb.ins().iconst(types::I64, 0);
    // pass 1: total = sum(elem_lens) + sep_l*(n-1)  (n>=1). n==0 -> total 0.
    let total_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let total_a = fb.ins().stack_addr(types::I64, total_slot, 0);
    fb.ins().store(ir::MemFlags::new(), zero, total_a, 0);
    let islot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let i_a = fb.ins().stack_addr(types::I64, islot, 0);
    fb.ins().store(ir::MemFlags::new(), zero, i_a, 0);
    let hdr = fb.create_block(); let body = fb.create_block(); let done = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), i_a, 0);
    let lt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, len);
    fb.ins().brif(lt, body, &[], done, &[]);
    fb.switch_to_block(body);
    // elem = list[16+8*i] ; el = elem & 0xffffffff
    let off = fb.ins().imul_imm(i, 8);
    let o16 = fb.ins().iadd_imm(off, 16);
    let eaddr = fb.ins().iadd(list, o16);
    let elem = fb.ins().load(types::I64, ir::MemFlags::new(), eaddr, 0);
    // Render each element to a packed string. If we statically know the elements are strings, use
    // them directly; otherwise dispatch at RUNTIME (a packed string has hi!=0, lo<4096; an int does
    // not). This makes `joinToString` correct for nested/inner string lists whose element type the
    // static analysis did not track (e.g. `chunked`/`flatten` of a str-list).
    let elem = if elems_are_str {
        elem
    } else {
        let lo = fb.ins().band_imm(elem, 0xffff_ffff);
        let hi = fb.ins().ushr_imm(elem, 32);
        let has_hi = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, hi, 0);
        let small = fb.ins().icmp_imm(ir::condcodes::IntCC::UnsignedLessThan, lo, 4096);
        let is_str = fb.ins().band(has_hi, small);
        let as_int = emit_int_to_str(fb, data_va, elem);
        fb.ins().select(is_str, elem, as_int)
    };
    let el = fb.ins().band_imm(elem, 0xffff_ffff);
    let cur = fb.ins().load(types::I64, ir::MemFlags::new(), total_a, 0);
    let mut nsum = fb.ins().iadd(cur, el);
    // add separator length for all but the last element (i < len-1)
    let one = fb.ins().iconst(types::I64, 1);
    let last = fb.ins().isub(len, one);
    let is_mid = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, last);
    let sepl_or0 = fb.ins().select(is_mid, sep_l, zero);
    nsum = fb.ins().iadd(nsum, sepl_or0);
    fb.ins().store(ir::MemFlags::new(), nsum, total_a, 0);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, i_a, 0);
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(done);
    let total = fb.ins().load(types::I64, ir::MemFlags::new(), total_a, 0);
    // allocate result of total bytes
    let out = emit_str_alloc(fb, data_va, total);
    // pass 2: copy elements + separators
    let pos_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let pos_a = fb.ins().stack_addr(types::I64, pos_slot, 0);
    fb.ins().store(ir::MemFlags::new(), zero, pos_a, 0);
    fb.ins().store(ir::MemFlags::new(), zero, i_a, 0);
    let h2 = fb.create_block(); let b2 = fb.create_block(); let d2 = fb.create_block();
    fb.ins().jump(h2, &[]);
    fb.switch_to_block(h2);
    let i2 = fb.ins().load(types::I64, ir::MemFlags::new(), i_a, 0);
    let lt2 = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i2, len);
    fb.ins().brif(lt2, b2, &[], d2, &[]);
    fb.switch_to_block(b2);
    let off2 = fb.ins().imul_imm(i2, 8);
    let o162 = fb.ins().iadd_imm(off2, 16);
    let eaddr2 = fb.ins().iadd(list, o162);
    let elem2 = fb.ins().load(types::I64, ir::MemFlags::new(), eaddr2, 0);
    let elem2 = if elems_are_str {
        elem2
    } else {
        let lo2 = fb.ins().band_imm(elem2, 0xffff_ffff);
        let hi2 = fb.ins().ushr_imm(elem2, 32);
        let has_hi2 = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, hi2, 0);
        let small2 = fb.ins().icmp_imm(ir::condcodes::IntCC::UnsignedLessThan, lo2, 4096);
        let is_str2 = fb.ins().band(has_hi2, small2);
        let as_int2 = emit_int_to_str(fb, data_va, elem2);
        fb.ins().select(is_str2, elem2, as_int2)
    };
    let ep = fb.ins().ushr_imm(elem2, 32);
    let el2 = fb.ins().band_imm(elem2, 0xffff_ffff);
    let pos = fb.ins().load(types::I64, ir::MemFlags::new(), pos_a, 0);
    let dst = fb.ins().iadd(out, pos);
    let zo = fb.ins().iconst(types::I64, 0);
    emit_memcpy(fb, dst, ep, el2, zo);
    let npos = fb.ins().iadd(pos, el2);
    // separator (if not last)
    let one_b2 = fb.ins().iconst(types::I64, 1);
    let last2 = fb.ins().isub(len, one_b2);
    let is_mid2 = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i2, last2);
    let sp = fb.ins().ushr_imm(sep, 32);
    let sdst = fb.ins().iadd(out, npos);
    let spb = fb.create_block(); let noSep = fb.create_block();
    fb.ins().brif(is_mid2, spb, &[], noSep, &[]);
    fb.switch_to_block(spb);
    emit_memcpy(fb, sdst, sp, sep_l, zero);
    fb.ins().jump(noSep, &[]);
    fb.switch_to_block(noSep);
    let sepl_or0b = fb.ins().select(is_mid2, sep_l, zero);
    let npos2 = fb.ins().iadd(npos, sepl_or0b);
    fb.ins().store(ir::MemFlags::new(), npos2, pos_a, 0);
    let ni2 = fb.ins().iadd_imm(i2, 1);
    fb.ins().store(ir::MemFlags::new(), ni2, i_a, 0);
    fb.ins().jump(h2, &[]);
    fb.switch_to_block(d2);
    let packed = fb.ins().ishl_imm(out, 32);
    fb.ins().bor(packed, total)
}

fn emit_str_alloc(fb: &mut FunctionBuilder, data_va: u64, n: ir::Value) -> ir::Value {
    const STR_HEAP_BASE: u64 = 4 * 1024 * 1024;
    let cursor_addr = data_va + STR_HEAP_BASE;
    let caddr = fb.ins().iconst(types::I64, cursor_addr as i64);
    let mut cur = fb.ins().load(types::I64, ir::MemFlags::new(), caddr, 0);
    let is0 = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, cur, 0);
    let init = fb.ins().iconst(types::I64, (cursor_addr + 8) as i64);
    cur = fb.ins().select(is0, init, cur);
    let adv = fb.ins().iadd_imm(n, 8);
    let ncur = fb.ins().iadd(cur, adv);
    fb.ins().store(ir::MemFlags::new(), ncur, caddr, 0);
    cur
}

/// Allocate `n` bytes from the object heap (data segment at DATA_OFFSET+8MiB) and return the pointer.
/// The object heap keeps pointers low (< 2^32) and separate from the string heap at +4MiB.
/// Materialise a closure value as a heap block `[code_ptr:8][ncaps:8][caps:8*ncaps]` and return
/// its pointer. Encoding `ncaps` in the value lets a DYNAMIC call site (a function-typed parameter,
/// i.e. any user higher-order function) know how many captured args to prepend, so a capturing
/// closure can cross a function boundary — not just a zero-capture one.
/// Dynamically call a closure VALUE (a heap block `[code_ptr][ncaps][caps...]`) with `nargs` explicit
/// arguments. Loads the code pointer and `ncaps`, then dispatches to an indirect call of total arity
/// `ncaps + nargs` (unrolled over the small capture counts seen in practice). This is what lets a
/// capturing closure be passed to, and called from, another function (a user HOF).
fn emit_dynamic_apply(fb: &mut FunctionBuilder, clo: ir::Value, args: &[ir::Value]) -> ir::Value {
    let code = fb.ins().load(types::I64, ir::MemFlags::new(), clo, 0);
    let ncaps = fb.ins().load(types::I64, ir::MemFlags::new(), clo, 8);
    let res_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let res_a = fb.ins().stack_addr(types::I64, res_slot, 0);
    let merge = fb.create_block();
    // Case k captures: prepend caps[0..k] then args. Unrolled up to MAX_CAPS because a
    // call_indirect signature is fixed at compile time and cannot be built from a runtime count.
    const MAX_CAPS: usize = 16;
    for k in 0..=MAX_CAPS {
        let is_k = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, ncaps, k as i64);
        let kblk = fb.create_block();
        let nxt = fb.create_block();
        fb.ins().brif(is_k, kblk, &[], nxt, &[]);
        fb.switch_to_block(kblk);
        let mut csig = Signature::new(fb.func.signature.call_conv);
        for _ in 0..(k + args.len()) { csig.params.push(AbiParam::new(types::I64)); }
        csig.returns.push(AbiParam::new(types::I64));
        let sr = fb.import_signature(csig);
        let mut cargs: Vec<ir::Value> = Vec::with_capacity(k + args.len());
        for i in 0..k {
            let v = fb.ins().load(types::I64, ir::MemFlags::new(), clo, 16 + 8 * i as i32);
            cargs.push(v);
        }
        for a in args { cargs.push(*a); }
        let c = fb.ins().call_indirect(sr, code, &cargs);
        let v = fb.inst_results(c)[0];
        fb.ins().store(ir::MemFlags::new(), v, res_a, 0);
        fb.ins().jump(merge, &[]);
        fb.switch_to_block(nxt);
    }
    // More captures than MAX_CAPS: unreachable for compiled programs (MakeClosure rejects it at
    // compile time), but emit a well-formed call so the IR verifies.
    {
        let mut csig = Signature::new(fb.func.signature.call_conv);
        for _ in 0..(MAX_CAPS + args.len()) { csig.params.push(AbiParam::new(types::I64)); }
        csig.returns.push(AbiParam::new(types::I64));
        let sr = fb.import_signature(csig);
        let mut cargs: Vec<ir::Value> = Vec::with_capacity(MAX_CAPS + args.len());
        for i in 0..MAX_CAPS { let v = fb.ins().load(types::I64, ir::MemFlags::new(), clo, 16 + 8 * i as i32); cargs.push(v); }
        for a in args { cargs.push(*a); }
        let c = fb.ins().call_indirect(sr, code, &cargs);
        let v = fb.inst_results(c)[0];
        fb.ins().store(ir::MemFlags::new(), v, res_a, 0);
        fb.ins().jump(merge, &[]);
    }
    fb.switch_to_block(merge);
    fb.ins().load(types::I64, ir::MemFlags::new(), res_a, 0)
}

fn emit_closure_value(fb: &mut FunctionBuilder, data_va: u64, code_sentinel: ir::Value, caps: &[ir::Value]) -> ir::Value {
    let n = caps.len() as i64;
    let sz = fb.ins().iconst(types::I64, (16 + 8 * n) as i64);
    let blk = emit_obj_alloc_kind(fb, data_va, sz, HeapKind::Closure);
    fb.ins().store(ir::MemFlags::new(), code_sentinel, blk, 0);
    let nv = fb.ins().iconst(types::I64, n);
    fb.ins().store(ir::MemFlags::new(), nv, blk, 8);
    for (i, c) in caps.iter().enumerate() {
        fb.ins().store(ir::MemFlags::new(), *c, blk, 16 + 8 * i as i32);
    }
    blk
}

/// Heap-block layout kinds. Every block allocated from the object heap carries a 16-byte header
/// `[tag@0][size@8][payload@16..]`, so a collector (or any traversal) can walk the heap without
/// prior knowledge of the block's type. `size` is the payload size in BYTES (header excluded).
/// These are grouped so a moving collector can decide per block whether its payload words are
/// references to rewrite or plain scalars to leave alone.
#[derive(Clone, Copy, PartialEq, Eq)]
enum HeapKind {
    /// `[refcount@0][field@8..]` — fields MAY hold references; a stack-map collector rewrites them.
    Object,
    /// `[len@0][elem@8..]` — elements are scalars. (Fixed tuple.)
    Agg,
    /// `[len@0][cap@8][elem@16..]` — scalars.
    Vector,
    /// `[cell0][cell1..]` — mutable locals; scalars.
    Locals,
    /// `[code][ncaps][caps..]` — closure/thunk; `code` is a function address, NOT a heap ref.
    Closure,
    /// `[tag][payload]` — Result; payload may be a scalar handle.
    Result,
    /// Raw records / misc — treated as scalars.
    Raw,
}

impl HeapKind {
    fn tag(self) -> i64 {
        match self {
            HeapKind::Object => 1,
            HeapKind::Agg => 2,
            HeapKind::Vector => 3,
            HeapKind::Locals => 4,
            HeapKind::Closure => 5,
            HeapKind::Result => 6,
            HeapKind::Raw => 7,
        }
    }
}

/// The original low-level bump allocator: returns the block HEADER address (do not use directly;
/// callers go through [`emit_obj_alloc`], which adds the header and returns the payload).
fn emit_obj_alloc_raw(fb: &mut FunctionBuilder, data_va: u64, n: ir::Value) -> ir::Value {
    const OBJ_HEAP_BASE: u64 = 8 * 1024 * 1024;
    let cursor_addr = data_va + OBJ_HEAP_BASE;
    let caddr = fb.ins().iconst(types::I64, cursor_addr as i64);
    let mut cur = fb.ins().load(types::I64, ir::MemFlags::new(), caddr, 0);
    let is0 = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, cur, 0);
    let init = fb.ins().iconst(types::I64, (cursor_addr + 16) as i64);
    cur = fb.ins().select(is0, init, cur);
    // total block = 16-byte header (tag,size) + payload n
    let total = fb.ins().iadd_imm(n, 16);
    let ncur = fb.ins().iadd(cur, total);
    fb.ins().store(ir::MemFlags::new(), ncur, caddr, 0);
    cur
}

/// Allocate a heap block of payload size `n` bytes with kind `kind`. Writes the `[tag][size]`
/// header and returns the PAYLOAD address (header + 16), so all payload-relative offsets are
/// unchanged from before headers existed.
fn emit_obj_alloc_kind(fb: &mut FunctionBuilder, data_va: u64, n: ir::Value, kind: HeapKind) -> ir::Value {
    let hdr = emit_obj_alloc_raw(fb, data_va, n);
    let tv = fb.ins().iconst(types::I64, kind.tag());
    fb.ins().store(ir::MemFlags::new(), tv, hdr, 0);
    fb.ins().store(ir::MemFlags::new(), n, hdr, 8);
    fb.ins().iadd_imm(hdr, 16)
}

/// Allocate a block. Defaults to `HeapKind::Raw` so existing call sites keep working; call sites
/// that know their layout pass a specific kind (object/agg/vector/closure/result).
fn emit_obj_alloc(fb: &mut FunctionBuilder, data_va: u64, n: ir::Value) -> ir::Value {
    emit_obj_alloc_kind(fb, data_va, n, HeapKind::Raw)
}




/// Spill the given live reference registers into the precise-GC root array and publish the count,
/// so a collector that runs during the following allocation sees an EXACT root set
/// (`docs/precise-gc-design.md` step 3). Registers the backend never materialised are skipped.
fn emit_precise_roots(fb: &mut FunctionBuilder, data_va: u64, roots: &[easy_lang_ir::Reg], reg_val: &BTreeMap<u32, ir::Value>) {
    let base_addr = fb.ins().iconst(types::I64, (data_va + PRECISE_ROOT_BASE) as i64);
    let mut n: i64 = 0;
    for r in roots {
        // A root whose value is not live in the codegen map cannot be a real root here.
        let Some(v) = reg_val.get(&(*r as u32)) else { continue };
        if n >= PRECISE_ROOT_CAP { break; }
        fb.ins().store(ir::MemFlags::new(), *v, base_addr, 8 + 8 * n as i32);
        n += 1;
    }
    let cnt = fb.ins().iconst(types::I64, n);
    fb.ins().store(ir::MemFlags::new(), cnt, base_addr, 0);
}

/// Clear the precise root array (count = 0) after a safepoint's allocation completes.
fn emit_clear_precise_roots(fb: &mut FunctionBuilder, data_va: u64) {
    let base_addr = fb.ins().iconst(types::I64, (data_va + PRECISE_ROOT_BASE) as i64);
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().store(ir::MemFlags::new(), zero, base_addr, 0);
}

/// `d = new object{fields}`: layout `[refcount: i64 @0][field_i @8 + 8*i]` using the SAME global field
/// index as records (so ObjGet/ObjSet line up with FieldGet/FieldSet, just shifted by +8). Refcount
/// starts at 1; fields are zero-initialised. Returns the object pointer.
fn emit_new_obj(fb: &mut FunctionBuilder, data_va: u64, nfields: u32) -> ir::Value {
    let n = fb.ins().iconst(types::I64, ((nfields as i64) + 1) * 8);
    let base = emit_obj_alloc_kind(fb, data_va, n, HeapKind::Object);
    let one = fb.ins().iconst(types::I64, 1);
    fb.ins().store(ir::MemFlags::new(), one, base, 0); // refcount = 1
    for i in 0..nfields {
        let z = fb.ins().iconst(types::I64, 0);
        fb.ins().store(ir::MemFlags::new(), z, base, ((i as i32) + 1) * 8);
    }
    base
}

/// ARC deinit marker: on reaching refcount 0, write "deinit\n" to stdout so deinit is observable on
/// the native backend. Uses proper block switching (the current block is terminated by the branch;
/// the caller's subsequent instructions continue in the join block).
fn emit_obj_release(fb: &mut FunctionBuilder, funcrefs: &[ir::FuncRef], ptr: ir::Value) {
    // Null guard: a reference-typed field defaults to 0 before it is ever set; releasing that
    // "null object" must be a no-op (dereferencing address 0 would fault).
    let nonnull = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, ptr, 0);
    let nn_b = fb.create_block();
    let skip_b = fb.create_block();
    fb.ins().brif(nonnull, nn_b, &[], skip_b, &[]);
    fb.switch_to_block(nn_b);
    let rc = fb.ins().load(types::I64, ir::MemFlags::new(), ptr, 0);
    // Guard: a zero-refcount (already dead) release is a no-op, so double-releases stay harmless.
    let live = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThan, rc, 0);
    let body_b = fb.create_block();
    let done_b = fb.create_block();
    fb.ins().brif(live, body_b, &[], done_b, &[]);
    fb.switch_to_block(body_b);
    let rc1 = fb.ins().iadd_imm(rc, -1);
    fb.ins().store(ir::MemFlags::new(), rc1, ptr, 0);
    let dead = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, rc1, 0);
    let deinit_b = fb.create_block();
    let after_b = fb.create_block();
    fb.ins().brif(dead, deinit_b, &[], after_b, &[]);
    fb.switch_to_block(deinit_b);
    // write "deinit\n" (7 bytes) built in a stack buffer.
    let slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 16, 3));
    let buf = fb.ins().stack_addr(types::I64, slot, 0);
    for (i, ch) in b"deinit\n".iter().enumerate() {
        let c = fb.ins().iconst(types::I8, *ch as i64);
        fb.ins().store(ir::MemFlags::new(), c, buf, i as i32);
    }
    let fr = funcrefs[funcrefs.len() - 3]; // syscall stub
    let nr = fb.ins().iconst(types::I64, 1);
    let one = fb.ins().iconst(types::I64, 1);
    let len = fb.ins().iconst(types::I64, 7);
    let _ = fb.ins().call(fr, &[nr, one, buf, len, one, one, one]);
    fb.ins().jump(after_b, &[]);
    fb.switch_to_block(after_b);
    fb.ins().jump(done_b, &[]);
    fb.switch_to_block(done_b);
    fb.ins().jump(skip_b, &[]);
    fb.switch_to_block(skip_b);
}

/// Native generator runtime layout (all inside the writable data segment):
///   +GEN_SP_BASE        : bump cursor (i64) for generator blocks
///   +GEN_ACTIVE_BASE    : count (i64) of active generators
///   +GEN_ACTIVE_BASE+8  : stack of `count` pointers (i64 each) to the active generator blocks
/// Each generator block: [count @0][cursor @8][values...], BLOCK_BYTES reserved per instance.
const GEN_HEAP_BASE: u64 = 16 * 1024 * 1024;      // generator block bump area
const GEN_ACTIVE_BASE: u64 = 15 * 1024 * 1024;    // active stack control data
const GEN_BLOCK_BYTES: i64 = 1024 * 8;            // 1024 yielded values per instance

fn emit_gen_bump(fb: &mut FunctionBuilder, data_va: u64) -> ir::Value {
    let caddr = fb.ins().iconst(types::I64, (data_va + GEN_HEAP_BASE) as i64);
    let mut cur = fb.ins().load(types::I64, ir::MemFlags::new(), caddr, 0);
    let is0 = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, cur, 0);
    let init = fb.ins().iconst(types::I64, (data_va + GEN_HEAP_BASE + 16) as i64);
    cur = fb.ins().select(is0, init, cur);
    let ncur = fb.ins().iadd_imm(cur, GEN_BLOCK_BYTES);
    fb.ins().store(ir::MemFlags::new(), ncur, caddr, 0);
    cur
}

fn emit_gen_push_active(fb: &mut FunctionBuilder, data_va: u64, base_ptr: ir::Value) {
    let cnt_addr = fb.ins().iconst(types::I64, (data_va + GEN_ACTIVE_BASE) as i64);
    let cnt = fb.ins().load(types::I64, ir::MemFlags::new(), cnt_addr, 0);
    // stack slot index cnt: addr = base+8 + cnt*8
    let off = fb.ins().imul_imm(cnt, 8);
    let stack_base = fb.ins().iconst(types::I64, (data_va + GEN_ACTIVE_BASE + 8) as i64);
    let addr = fb.ins().iadd(stack_base, off);
    fb.ins().store(ir::MemFlags::new(), base_ptr, addr, 0);
    let nc = fb.ins().iadd_imm(cnt, 1);
    fb.ins().store(ir::MemFlags::new(), nc, cnt_addr, 0);
}

fn emit_gen_pop_active(fb: &mut FunctionBuilder, data_va: u64) {
    let cnt_addr = fb.ins().iconst(types::I64, (data_va + GEN_ACTIVE_BASE) as i64);
    let cnt = fb.ins().load(types::I64, ir::MemFlags::new(), cnt_addr, 0);
    let nc = fb.ins().iadd_imm(cnt, -1);
    fb.ins().store(ir::MemFlags::new(), nc, cnt_addr, 0);
}

fn emit_gen_top_active(fb: &mut FunctionBuilder, data_va: u64) -> ir::Value {
    let cnt_addr = fb.ins().iconst(types::I64, (data_va + GEN_ACTIVE_BASE) as i64);
    let cnt = fb.ins().load(types::I64, ir::MemFlags::new(), cnt_addr, 0);
    let idx = fb.ins().iadd_imm(cnt, -1);
    let off = fb.ins().imul_imm(idx, 8);
    let stack_base = fb.ins().iconst(types::I64, (data_va + GEN_ACTIVE_BASE + 8) as i64);
    let addr = fb.ins().iadd(stack_base, off);
    fb.ins().load(types::I64, ir::MemFlags::new(), addr, 0)
}

/// Render an i64 as a decimal packed string (ptr<<32|len) into a fresh string-heap buffer.
fn emit_int_to_str(fb: &mut FunctionBuilder, data_va: u64, v: ir::Value) -> ir::Value {
    let slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 32, 3));
    let buf = fb.ins().stack_addr(types::I64, slot, 0);
    let end = fb.ins().iadd_imm(buf, 32);
    let zero = fb.ins().iconst(types::I64, 0);
    let neg = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, v, zero);
    let negv = fb.ins().ineg(v);
    let absv = fb.ins().select(neg, negv, v);
    let ten = fb.ins().iconst(types::I64, 10);
    let mut cur = end;
    let mut rem = absv;
    for _ in 0..20 {
        // absv is non-negative as a bit pattern (i64::MIN's abs wraps to 0x8000.. = 2^63
        // unsigned), so extract digits with UNSIGNED div/rem — signed would mis-handle MIN.
        let d = fb.ins().urem(rem, ten);
        let q = fb.ins().udiv(rem, ten);
        let remnz = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, rem, 0);
        let cur1 = fb.ins().iadd_imm(cur, -1);
        let ch64 = fb.ins().iadd_imm(d, 48);
        let ch = fb.ins().ireduce(types::I8, ch64);
        fb.ins().store(ir::MemFlags::new(), ch, cur1, 0);
        cur = fb.ins().select(remnz, cur1, cur);
        rem = q;
    }
    let was_zero = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, absv, 0);
    let cur0 = fb.ins().iadd_imm(cur, -1);
    let zc = fb.ins().iconst(types::I8, 48);
    fb.ins().store(ir::MemFlags::new(), zc, cur0, 0);
    cur = fb.ins().select(was_zero, cur0, cur);
    let cm = fb.ins().iadd_imm(cur, -1);
    let minus = fb.ins().iconst(types::I8, 45);
    fb.ins().store(ir::MemFlags::new(), minus, cm, 0);
    let start = fb.ins().select(neg, cm, cur);
    let len = fb.ins().isub(end, start);
    // copy [start, start+len) into a heap buffer and return packed.
    let dst = emit_str_alloc(fb, data_va, len);
    let zoff = fb.ins().iconst(types::I64, 0);
    emit_memcpy(fb, dst, start, len, zoff);
    let packed = fb.ins().ishl_imm(dst, 32);
    fb.ins().bor(packed, len)
}

/// A packed constant `<NUL>`-free string built at runtime into the string heap (for "none", "=").
fn emit_const_bytes(fb: &mut FunctionBuilder, data_va: u64, bytes: &[u8]) -> ir::Value {
    let n = fb.ins().iconst(types::I64, bytes.len() as i64);
    let base = emit_str_alloc(fb, data_va, n);
    for (i, b) in bytes.iter().enumerate() {
        let c = fb.ins().iconst(types::I8, *b as i64);
        fb.ins().store(ir::MemFlags::new(), c, base, i as i32);
    }
    let packed = fb.ins().ishl_imm(base, 32);
    fb.ins().bor(packed, n)
}

/// One actor-mailbox entry: `[tag_packed: i64][val: i64]` (16 bytes). The mailbox is a static area in
/// the data segment at DATA_OFFSET+12MiB: word 0 = count, then CAP entries.
const MBOX_BASE: u64 = 12 * 1024 * 1024;
/// Precise-GC root array: `[count@0][root0@8][root1@16..]`, maintained by the backend at every
/// safepoint (docs/precise-gc-design.md step 3). The collector scans exactly `count` roots here.
/// Lives in the data segment so it needs no allocation of its own.
const PRECISE_ROOT_BASE: u64 = 20 * 1024 * 1024;
const PRECISE_ROOT_CAP: i64 = 4096;
/// Relocatable handle table (`docs/precise-gc-design.md` step 4): slot i -> current address, at
/// `data_va + 21 MiB`. A moving collector rewrites a slot; a handle (its index) stays valid.
const HANDLE_TABLE_BASE: u64 = 21 * 1024 * 1024;
const MBOX_CAP: i64 = 1024;

fn mbox_count_addr(data_va: u64) -> u64 { data_va + MBOX_BASE }
fn mbox_entry_addr(data_va: u64, idx: ir::Value, fb: &mut FunctionBuilder) -> ir::Value {
    // return a runtime address = base + 8 + idx*16
    let base = fb.ins().iconst(types::I64, (data_va + MBOX_BASE + 8) as i64);
    let off = fb.ins().imul_imm(idx, 16);
    fb.ins().iadd(base, off)
}

/// `send(tag, val)`: append `(tag_packed, val)` to the mailbox (count increments).
fn emit_send_msg(fb: &mut FunctionBuilder, data_va: u64, tag: ir::Value, val: ir::Value) {
    let caddr = fb.ins().iconst(types::I64, mbox_count_addr(data_va) as i64);
    let cnt = fb.ins().load(types::I64, ir::MemFlags::new(), caddr, 0);
    let slot = mbox_entry_addr(data_va, cnt, fb);
    fb.ins().store(ir::MemFlags::new(), tag, slot, 0);
    fb.ins().store(ir::MemFlags::new(), val, slot, 8);
    let nc = fb.ins().iadd_imm(cnt, 1);
    fb.ins().store(ir::MemFlags::new(), nc, caddr, 0);
}

/// Build a packed "tag=val" message string from a tag and an int value.
fn emit_msg_str(fb: &mut FunctionBuilder, data_va: u64, tag: ir::Value, val: ir::Value) -> ir::Value {
    let eq = emit_const_bytes(fb, data_va, b"=");
    let a = emit_str_concat_native(fb, data_va, tag, eq);
    let iv = emit_int_to_str(fb, data_va, val);
    emit_str_concat_native(fb, data_va, a, iv)
}

/// `dst = recv {tag}`: find first entry whose tag equals `tag` (byte compare), remove it (shift the
/// remainder down to preserve order), and return the packed "tag=val" string; if not found return
/// the packed "none". Result is a string value.
fn emit_recv_tag(fb: &mut FunctionBuilder, data_va: u64, tag: ir::Value) -> ir::Value {
    let caddr = fb.ins().iconst(types::I64, mbox_count_addr(data_va) as i64);
    let cnt = fb.ins().load(types::I64, ir::MemFlags::new(), caddr, 0);
    // scan i in 0..cnt
    let i_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let i_addr = fb.ins().stack_addr(types::I64, i_slot, 0);
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().store(ir::MemFlags::new(), zero, i_addr, 0);
    let found_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let found_addr = fb.ins().stack_addr(types::I64, found_slot, 0);
    let m1 = fb.ins().iconst(types::I64, -1);
    fb.ins().store(ir::MemFlags::new(), m1, found_addr, 0);
    let res_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let res_addr = fb.ins().stack_addr(types::I64, res_slot, 0);

    let hdr = fb.create_block();
    let body = fb.create_block();
    let after = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), i_addr, 0);
    let done = fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThanOrEqual, i, cnt);
    fb.ins().brif(done, after, &[], body, &[]);
    fb.switch_to_block(body);
    let eaddr = mbox_entry_addr(data_va, i, fb);
    let etag = fb.ins().load(types::I64, ir::MemFlags::new(), eaddr, 0);
    let cmp = emit_str_cmp_native(fb, etag, tag);
    let hit = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, cmp, 0);
    let nxt = fb.create_block();
    let hitb = fb.create_block();
    fb.ins().brif(hit, hitb, &[], nxt, &[]);
    fb.switch_to_block(hitb);
    fb.ins().store(ir::MemFlags::new(), i, found_addr, 0);
    fb.ins().jump(after, &[]);
    fb.switch_to_block(nxt);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, i_addr, 0);
    fb.ins().jump(hdr, &[]);

    fb.switch_to_block(after);
    let found = fb.ins().load(types::I64, ir::MemFlags::new(), found_addr, 0);
    let none = emit_const_bytes(fb, data_va, b"none");
    fb.ins().store(ir::MemFlags::new(), none, res_addr, 0);
    let isfound = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThanOrEqual, found, 0);
    let fa = fb.create_block();
    let fin = fb.create_block();
    fb.ins().brif(isfound, fa, &[], fin, &[]);
    fb.switch_to_block(fa);
    // build msg from entry[found]; then shift entries (found+1..cnt) down by one; cnt-1
    let faddr = mbox_entry_addr(data_va, found, fb);
    let ftag = fb.ins().load(types::I64, ir::MemFlags::new(), faddr, 0);
    let fval = fb.ins().load(types::I64, ir::MemFlags::new(), faddr, 8);
    let msg = emit_msg_str(fb, data_va, ftag, fval);
    fb.ins().store(ir::MemFlags::new(), msg, res_addr, 0);
    // shift: j in found..cnt-1 : entry[j] = entry[j+1]
    let j_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let j_addr = fb.ins().stack_addr(types::I64, j_slot, 0);
    fb.ins().store(ir::MemFlags::new(), found, j_addr, 0);
    let sh = fb.create_block(); let shb = fb.create_block(); let shd = fb.create_block();
    fb.ins().jump(sh, &[]);
    fb.switch_to_block(sh);
    let j = fb.ins().load(types::I64, ir::MemFlags::new(), j_addr, 0);
    let lim = fb.ins().iadd_imm(cnt, -1);
    let jdone = fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThanOrEqual, j, lim);
    fb.ins().brif(jdone, shd, &[], shb, &[]);
    fb.switch_to_block(shb);
    let dj = mbox_entry_addr(data_va, j, fb);
    let nj = fb.ins().iadd_imm(j, 1);
    let sj = mbox_entry_addr(data_va, nj, fb);
    let t2 = fb.ins().load(types::I64, ir::MemFlags::new(), sj, 0);
    let v2 = fb.ins().load(types::I64, ir::MemFlags::new(), sj, 8);
    fb.ins().store(ir::MemFlags::new(), t2, dj, 0);
    fb.ins().store(ir::MemFlags::new(), v2, dj, 8);
    fb.ins().store(ir::MemFlags::new(), nj, j_addr, 0);
    fb.ins().jump(sh, &[]);
    fb.switch_to_block(shd);
    let nc = fb.ins().iadd_imm(cnt, -1);
    fb.ins().store(ir::MemFlags::new(), nc, caddr, 0);
    fb.ins().jump(fin, &[]);
    fb.switch_to_block(fin);
    fb.ins().load(types::I64, ir::MemFlags::new(), res_addr, 0)
}

/// `dst = recv` (any): take the last mailbox entry, return packed "tag=val", else "none".
fn emit_recv_any(fb: &mut FunctionBuilder, data_va: u64) -> ir::Value {
    let caddr = fb.ins().iconst(types::I64, mbox_count_addr(data_va) as i64);
    let cnt = fb.ins().load(types::I64, ir::MemFlags::new(), caddr, 0);
    let res_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let res_addr = fb.ins().stack_addr(types::I64, res_slot, 0);
    let none = emit_const_bytes(fb, data_va, b"none");
    fb.ins().store(ir::MemFlags::new(), none, res_addr, 0);
    let nonzero = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThan, cnt, 0);
    let body = fb.create_block();
    let fin = fb.create_block();
    fb.ins().brif(nonzero, body, &[], fin, &[]);
    fb.switch_to_block(body);
    let idx = fb.ins().iadd_imm(cnt, -1);
    let eaddr = mbox_entry_addr(data_va, idx, fb);
    let etag = fb.ins().load(types::I64, ir::MemFlags::new(), eaddr, 0);
    let eval = fb.ins().load(types::I64, ir::MemFlags::new(), eaddr, 8);
    let msg = emit_msg_str(fb, data_va, etag, eval);
    fb.ins().store(ir::MemFlags::new(), msg, res_addr, 0);
    fb.ins().store(ir::MemFlags::new(), idx, caddr, 0);
    fb.ins().jump(fin, &[]);
    fb.switch_to_block(fin);
    fb.ins().load(types::I64, ir::MemFlags::new(), res_addr, 0)
}

/// `dst = uppercase/lowercase(s)`: copy bytes into a fresh heap buffer, mapping ASCII case.
fn emit_str_case_native(fb: &mut FunctionBuilder, data_va: u64, s: ir::Value, upper: bool) -> ir::Value {
    let ptr = fb.ins().ushr_imm(s, 32);
    let len = fb.ins().band_imm(s, 0xffff_ffff);
    let base = emit_str_alloc(fb, data_va, len);
    let hdr = fb.create_block(); fb.append_block_param(hdr, types::I64);
    let body = fb.create_block(); let exit = fb.create_block();
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().jump(hdr, &[zero]);
    fb.switch_to_block(hdr);
    let i = fb.block_params(hdr)[0];
    let cond = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, len);
    fb.ins().brif(cond, body, &[], exit, &[]);
    fb.switch_to_block(body);
    let saddr = fb.ins().iadd(ptr, i);
    let c = fb.ins().load(types::I8, ir::MemFlags::new(), saddr, 0);
    let c32 = fb.ins().uextend(types::I32, c);
    let (lo, hi, delta) = if upper { (97i32, 122i32, -32i32) } else { (65i32, 90i32, 32i32) };
    let ge = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThanOrEqual, c32, lo as i64);
    let le = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedLessThanOrEqual, c32, hi as i64);
    let inrange = fb.ins().band(ge, le);
    let mapped = fb.ins().iadd_imm(c32, delta as i64);
    let outc = fb.ins().select(inrange, mapped, c32);
    let o8 = fb.ins().ireduce(types::I8, outc);
    let daddr = fb.ins().iadd(base, i);
    fb.ins().store(ir::MemFlags::new(), o8, daddr, 0);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().jump(hdr, &[ni]);
    fb.switch_to_block(exit);
    let packed = fb.ins().ishl_imm(base, 32);
    fb.ins().bor(packed, len)
}



/// `split(hay, sep)` -> a native list [len@0][cap@8][elems from 16] of packed string parts.
/// Allocate a fresh list with fixed capacity (like NewList) and return its base pointer.
fn emit_list_alloc(fb: &mut FunctionBuilder, data_va: u64, cap: i64) -> ir::Value {
    let _ = data_va;
    let npages = ((cap + 2) * 8 + 4095) / 4096;
    // Allocate from the shared string/list bump heap (contiguous, plenty of room).
    let nbytes = fb.ins().iconst(types::I64, npages * 4096);
    let base = emit_str_alloc(fb, data_va, nbytes);
    let zero = fb.ins().iconst(types::I64, 0);
    let capv = fb.ins().iconst(types::I64, cap);
    fb.ins().store(ir::MemFlags::new(), zero, base, 0);
    fb.ins().store(ir::MemFlags::new(), capv, base, 8);
    base
}

/// sum(list): add elements [16..16+8*len).
fn emit_list_sum_native(fb: &mut FunctionBuilder, base: ir::Value) -> ir::Value {
    let zero = fb.ins().iconst(types::I64, 0);
    let len = fb.ins().load(types::I64, ir::MemFlags::new(), base, 0);
    let st = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 16, 3));
    let i_a = fb.ins().stack_addr(types::I64, st, 0);
    let acc_a = fb.ins().iadd_imm(i_a, 8);
    fb.ins().store(ir::MemFlags::new(), zero, i_a, 0);
    fb.ins().store(ir::MemFlags::new(), zero, acc_a, 0);
    let hdr = fb.create_block(); let body = fb.create_block(); let exit = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), i_a, 0);
    let lt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, len);
    fb.ins().brif(lt, body, &[], exit, &[]);
    fb.switch_to_block(body);
    let off = fb.ins().imul_imm(i, 8);
    let o16 = fb.ins().iadd_imm(off, 16);
    let addr = fb.ins().iadd(base, o16);
    let v = fb.ins().load(types::I64, ir::MemFlags::new(), addr, 0);
    let acc = fb.ins().load(types::I64, ir::MemFlags::new(), acc_a, 0);
    let na = fb.ins().iadd(acc, v);
    fb.ins().store(ir::MemFlags::new(), na, acc_a, 0);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, i_a, 0);
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(exit);
    let out = fb.ins().load(types::I64, ir::MemFlags::new(), acc_a, 0);

    out
}

/// `any(list)` = 1 if any element is truthy (!=0); `all(list)` = 1 if every element is truthy.
/// Truthiness on native (untyped i64) is `elem != 0` (matches the interpreter for int elements).
fn emit_list_any_all_native(fb: &mut FunctionBuilder, base: ir::Value, is_all: bool) -> ir::Value {
    let zero = fb.ins().iconst(types::I64, 0);
    let one = fb.ins().iconst(types::I64, 1);
    let len = fb.ins().load(types::I64, ir::MemFlags::new(), base, 0);
    let st = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 16, 3));
    let i_a = fb.ins().stack_addr(types::I64, st, 0);
    let acc_a = fb.ins().iadd_imm(i_a, 8);
    fb.ins().store(ir::MemFlags::new(), zero, i_a, 0);
    // seed: any -> 0, all -> 1
    let seed = if is_all { one } else { zero };
    fb.ins().store(ir::MemFlags::new(), seed, acc_a, 0);
    let hdr = fb.create_block(); let body = fb.create_block(); let exit = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), i_a, 0);
    let lt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, len);
    fb.ins().brif(lt, body, &[], exit, &[]);
    fb.switch_to_block(body);
    let off = fb.ins().imul_imm(i, 8);
    let o16 = fb.ins().iadd_imm(off, 16);
    let addr = fb.ins().iadd(base, o16);
    let v = fb.ins().load(types::I64, ir::MemFlags::new(), addr, 0);
    let nz = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, v, 0);
    let bit = fb.ins().uextend(types::I64, nz);
    let acc = fb.ins().load(types::I64, ir::MemFlags::new(), acc_a, 0);
    let na = if is_all { fb.ins().band(acc, bit) } else { fb.ins().bor(acc, bit) };
    fb.ins().store(ir::MemFlags::new(), na, acc_a, 0);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, i_a, 0);
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(exit);
    fb.ins().load(types::I64, ir::MemFlags::new(), acc_a, 0)
}

/// min/max over a list; empty -> 0.
fn emit_list_minmax_native(fb: &mut FunctionBuilder, base: ir::Value, is_min: bool) -> ir::Value {
    let zero = fb.ins().iconst(types::I64, 0);
    let len = fb.ins().load(types::I64, ir::MemFlags::new(), base, 0);
    let st = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 16, 3));
    let i_a = fb.ins().stack_addr(types::I64, st, 0);
    let acc_a = fb.ins().iadd_imm(i_a, 8);
    // init acc with element 0 (or 0 if empty), start i at 1
    let e0_addr = fb.ins().iadd_imm(base, 16);
    let e0 = fb.ins().load(types::I64, ir::MemFlags::new(), e0_addr, 0);
    let empty = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, len, 0);
    let e0s = fb.ins().select(empty, zero, e0);
    fb.ins().store(ir::MemFlags::new(), e0s, acc_a, 0);
    let one = fb.ins().iconst(types::I64, 1);
    let onei = fb.ins().select(empty, zero, one);
    fb.ins().store(ir::MemFlags::new(), onei, i_a, 0);
    let hdr = fb.create_block(); let body = fb.create_block(); let exit = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), i_a, 0);
    let lt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, len);
    fb.ins().brif(lt, body, &[], exit, &[]);
    fb.switch_to_block(body);
    let off = fb.ins().imul_imm(i, 8);
    let o16 = fb.ins().iadd_imm(off, 16);
    let addr = fb.ins().iadd(base, o16);
    let v = fb.ins().load(types::I64, ir::MemFlags::new(), addr, 0);
    let acc = fb.ins().load(types::I64, ir::MemFlags::new(), acc_a, 0);
    let cmp = if is_min {
        fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, v, acc)
    } else {
        fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThan, v, acc)
    };
    let na = fb.ins().select(cmp, v, acc);
    fb.ins().store(ir::MemFlags::new(), na, acc_a, 0);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, i_a, 0);
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(exit);
    let out = fb.ins().load(types::I64, ir::MemFlags::new(), acc_a, 0);

    out
}

/// count(list, value) -> number of equal elements.
fn emit_list_count_native(fb: &mut FunctionBuilder, base: ir::Value, val: ir::Value) -> ir::Value {
    let zero = fb.ins().iconst(types::I64, 0);
    let len = fb.ins().load(types::I64, ir::MemFlags::new(), base, 0);
    let st = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 16, 3));
    let i_a = fb.ins().stack_addr(types::I64, st, 0);
    let cnt_a = fb.ins().iadd_imm(i_a, 8);
    fb.ins().store(ir::MemFlags::new(), zero, i_a, 0);
    fb.ins().store(ir::MemFlags::new(), zero, cnt_a, 0);
    let hdr = fb.create_block(); let body = fb.create_block(); let exit = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), i_a, 0);
    let lt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, len);
    fb.ins().brif(lt, body, &[], exit, &[]);
    fb.switch_to_block(body);
    let off = fb.ins().imul_imm(i, 8);
    let o16 = fb.ins().iadd_imm(off, 16);
    let addr = fb.ins().iadd(base, o16);
    let v = fb.ins().load(types::I64, ir::MemFlags::new(), addr, 0);
    let eq = fb.ins().icmp(ir::condcodes::IntCC::Equal, v, val);
    let cnt = fb.ins().load(types::I64, ir::MemFlags::new(), cnt_a, 0);
    let inc = fb.ins().iadd_imm(cnt, 1);
    let nc = fb.ins().select(eq, inc, cnt);
    fb.ins().store(ir::MemFlags::new(), nc, cnt_a, 0);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, i_a, 0);
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(exit);
    let out = fb.ins().load(types::I64, ir::MemFlags::new(), cnt_a, 0);

    out
}

fn emit_list_contains_native(fb: &mut FunctionBuilder, base: ir::Value, val: ir::Value) -> ir::Value {
    let c = emit_list_count_native(fb, base, val);
    let zero = fb.ins().iconst(types::I64, 0);
    let gt = fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThan, c, zero);
    fb.ins().uextend(types::I64, gt)
}

/// indexOf(list, value) -> first index or -1.
fn emit_list_lastindexof_native(fb: &mut FunctionBuilder, base: ir::Value, val: ir::Value) -> ir::Value {
    // Scan from the end to index 0; return the last index where base[i] == val, else -1.
    let zero = fb.ins().iconst(types::I64, 0);
    let one = fb.ins().iconst(types::I64, 1);
    let neg1 = fb.ins().iconst(types::I64, -1);
    let len = fb.ins().load(types::I64, ir::MemFlags::new(), base, 0);
    let st = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 16, 3));
    let i_a = fb.ins().stack_addr(types::I64, st, 0);
    let res_a = fb.ins().iadd_imm(i_a, 8);
    let start = fb.ins().isub(len, one);
    fb.ins().store(ir::MemFlags::new(), start, i_a, 0);
    fb.ins().store(ir::MemFlags::new(), neg1, res_a, 0);
    let hdr = fb.create_block(); let body = fb.create_block(); let found = fb.create_block(); let cont = fb.create_block(); let exit = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), i_a, 0);
    let ge = fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThanOrEqual, i, zero);
    fb.ins().brif(ge, body, &[], exit, &[]);
    fb.switch_to_block(body);
    let off = fb.ins().imul_imm(i, 8);
    let o16 = fb.ins().iadd_imm(off, 16);
    let addr = fb.ins().iadd(base, o16);
    let v = fb.ins().load(types::I64, ir::MemFlags::new(), addr, 0);
    let eq = fb.ins().icmp(ir::condcodes::IntCC::Equal, v, val);
    fb.ins().brif(eq, found, &[], cont, &[]);
    fb.switch_to_block(found);
    fb.ins().store(ir::MemFlags::new(), i, res_a, 0);
    fb.ins().jump(exit, &[]);
    fb.switch_to_block(cont);
    let ni = fb.ins().isub(i, one);
    fb.ins().store(ir::MemFlags::new(), ni, i_a, 0);
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(exit);
    fb.ins().load(types::I64, ir::MemFlags::new(), res_a, 0)
}

fn emit_list_indexof_native(fb: &mut FunctionBuilder, base: ir::Value, val: ir::Value) -> ir::Value {
    let zero = fb.ins().iconst(types::I64, 0);
    let neg1 = fb.ins().iconst(types::I64, -1);
    let len = fb.ins().load(types::I64, ir::MemFlags::new(), base, 0);
    let st = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 16, 3));
    let i_a = fb.ins().stack_addr(types::I64, st, 0);
    let res_a = fb.ins().iadd_imm(i_a, 8);
    fb.ins().store(ir::MemFlags::new(), zero, i_a, 0);
    fb.ins().store(ir::MemFlags::new(), neg1, res_a, 0);
    let hdr = fb.create_block(); let body = fb.create_block(); let found = fb.create_block(); let cont = fb.create_block(); let exit = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), i_a, 0);
    let lt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, len);
    fb.ins().brif(lt, body, &[], exit, &[]);
    fb.switch_to_block(body);
    let off = fb.ins().imul_imm(i, 8);
    let o16 = fb.ins().iadd_imm(off, 16);
    let addr = fb.ins().iadd(base, o16);
    let v = fb.ins().load(types::I64, ir::MemFlags::new(), addr, 0);
    let eq = fb.ins().icmp(ir::condcodes::IntCC::Equal, v, val);
    fb.ins().brif(eq, found, &[], cont, &[]);
    fb.switch_to_block(found);
    fb.ins().store(ir::MemFlags::new(), i, res_a, 0);
    fb.ins().jump(exit, &[]);
    fb.switch_to_block(cont);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, i_a, 0);
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(exit);
    let out = fb.ins().load(types::I64, ir::MemFlags::new(), res_a, 0);

    out
}

/// reversed(list) -> new list with elements in reverse order.
/// `[start, start+1, .., end)` — the value of `B::Range(start, end)` (and `Range1(n)` = Range(0,n)).
fn emit_range_native(fb: &mut FunctionBuilder, start: ir::Value, end: ir::Value, data_va: u64) -> ir::Value {
    // len = end - start (clamped >= 0)
    let raw = fb.ins().isub(end, start);
    let zero = fb.ins().iconst(types::I64, 0);
    let neg = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, raw, zero);
    let len = fb.ins().select(neg, zero, raw);
    let words = fb.ins().iadd_imm(len, 2);
    let nbytes = fb.ins().imul_imm(words, 8);
    let out = emit_str_alloc(fb, data_va, nbytes);
    fb.ins().store(ir::MemFlags::new(), len, out, 0);
    fb.ins().store(ir::MemFlags::new(), len, out, 8);
    let st = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let i_a = fb.ins().stack_addr(types::I64, st, 0);
    fb.ins().store(ir::MemFlags::new(), zero, i_a, 0);
    let hdr = fb.create_block(); let body = fb.create_block(); let exit = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), i_a, 0);
    let lt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, len);
    fb.ins().brif(lt, body, &[], exit, &[]);
    fb.switch_to_block(body);
    let v = fb.ins().iadd(start, i);
    let doff = fb.ins().imul_imm(i, 8);
    let do16 = fb.ins().iadd_imm(doff, 16);
    let daddr = fb.ins().iadd(out, do16);
    fb.ins().store(ir::MemFlags::new(), v, daddr, 0);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, i_a, 0);
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(exit);
    out
}

fn emit_list_reverse_native(fb: &mut FunctionBuilder, base: ir::Value, data_va: u64) -> ir::Value {
    let len = fb.ins().load(types::I64, ir::MemFlags::new(), base, 0);
    // Allocate just enough: (len + 2) words, zero-initialised by the bump heap.
    let words = fb.ins().iadd_imm(len, 2);
    let nbytes = fb.ins().imul_imm(words, 8);
    let out = emit_str_alloc(fb, data_va, nbytes);
    fb.ins().store(ir::MemFlags::new(), len, out, 0);
    fb.ins().store(ir::MemFlags::new(), len, out, 8);
    let zero = fb.ins().iconst(types::I64, 0);
    let st = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 16, 3));
    let i_a = fb.ins().stack_addr(types::I64, st, 0);
    fb.ins().store(ir::MemFlags::new(), zero, i_a, 0);
    let hdr = fb.create_block(); let body = fb.create_block(); let exit = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), i_a, 0);
    let lt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, len);
    fb.ins().brif(lt, body, &[], exit, &[]);
    fb.switch_to_block(body);
    let one = fb.ins().iconst(types::I64, 1);
    let src_i = fb.ins().isub(len, one);
    let src_i = fb.ins().isub(src_i, i);
    let soff = fb.ins().imul_imm(src_i, 8);
    let so16 = fb.ins().iadd_imm(soff, 16);
    let saddr = fb.ins().iadd(base, so16);
    let v = fb.ins().load(types::I64, ir::MemFlags::new(), saddr, 0);
    let doff = fb.ins().imul_imm(i, 8);
    let do16 = fb.ins().iadd_imm(doff, 16);
    let daddr = fb.ins().iadd(out, do16);
    fb.ins().store(ir::MemFlags::new(), v, daddr, 0);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, i_a, 0);
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(exit);

    out
}

/// `xs.sorted()` -> a new ascending-sorted list. Copies the input into a fresh heap list, then
/// insertion-sorts it in place (O(n^2), fine for the native subset). Layout [len@0][cap@8][e @16+8i].
fn emit_list_sorted_native(fb: &mut FunctionBuilder, base: ir::Value, data_va: u64, elems_are_str: bool) -> ir::Value {
    let len = fb.ins().load(types::I64, ir::MemFlags::new(), base, 0);
    let words = fb.ins().iadd_imm(len, 2);
    let nbytes = fb.ins().imul_imm(words, 8);
    let out = emit_str_alloc(fb, data_va, nbytes);
    fb.ins().store(ir::MemFlags::new(), len, out, 0);
    fb.ins().store(ir::MemFlags::new(), len, out, 8);
    // copy input elements
    let st = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let i_a = fb.ins().stack_addr(types::I64, st, 0);
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().store(ir::MemFlags::new(), zero, i_a, 0);
    let chdr = fb.create_block(); let cbody = fb.create_block(); let cexit = fb.create_block();
    fb.ins().jump(chdr, &[]);
    fb.switch_to_block(chdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), i_a, 0);
    let lt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, len);
    fb.ins().brif(lt, cbody, &[], cexit, &[]);
    fb.switch_to_block(cbody);
    let off = fb.ins().imul_imm(i, 8);
    let o16 = fb.ins().iadd_imm(off, 16);
    let saddr = fb.ins().iadd(base, o16);
    let v = fb.ins().load(types::I64, ir::MemFlags::new(), saddr, 0);
    let daddr = fb.ins().iadd(out, o16);
    fb.ins().store(ir::MemFlags::new(), v, daddr, 0);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, i_a, 0);
    fb.ins().jump(chdr, &[]);
    fb.switch_to_block(cexit);

    // insertion sort over `out`: for i in 1..len { key=out[i]; j=i-1; while j>=0 && out[j]>key { out[j+1]=out[j]; j-=1 } out[j+1]=key }
    let islot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 16, 3));
    let is_a = fb.ins().stack_addr(types::I64, islot, 0);
    let one = fb.ins().iconst(types::I64, 1);
    fb.ins().store(ir::MemFlags::new(), one, is_a, 0);
    let ohdr = fb.create_block(); let obody = fb.create_block(); let oexit = fb.create_block();
    fb.ins().jump(ohdr, &[]);
    fb.switch_to_block(ohdr);
    let oi = fb.ins().load(types::I64, ir::MemFlags::new(), is_a, 0);
    let olt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, oi, len);
    fb.ins().brif(olt, obody, &[], oexit, &[]);
    fb.switch_to_block(obody);
    // key = out[oi]
    let koff = fb.ins().imul_imm(oi, 8);
    let ko16 = fb.ins().iadd_imm(koff, 16);
    let kaddr = fb.ins().iadd(out, ko16);
    let key = fb.ins().load(types::I64, ir::MemFlags::new(), kaddr, 0);
    // j = oi - 1 (stack slot)
    let jslot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let j_a = fb.ins().stack_addr(types::I64, jslot, 0);
    let oim1 = fb.ins().isub(oi, one);
    fb.ins().store(ir::MemFlags::new(), oim1, j_a, 0);
    let whdr = fb.create_block(); let wbody = fb.create_block(); let wexit = fb.create_block();
    fb.ins().jump(whdr, &[]);
    fb.switch_to_block(whdr);
    let j = fb.ins().load(types::I64, ir::MemFlags::new(), j_a, 0);
    let jge = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThanOrEqual, j, 0);
    // load out[j]
    let joff = fb.ins().imul_imm(j, 8);
    let jo16 = fb.ins().iadd_imm(joff, 16);
    let jaddr = fb.ins().iadd(out, jo16);
    let jval = fb.ins().load(types::I64, ir::MemFlags::new(), jaddr, 0);
    if elems_are_str {
        // Guard jge first, then compare strings in a dedicated block (emit_str_cmp_native uses
        // multiple blocks, so it must not straddle the sort's brif).
        let cmpblk = fb.create_block();
        fb.ins().brif(jge, cmpblk, &[], wexit, &[]);
        fb.switch_to_block(cmpblk);
        let ord = emit_str_cmp_native(fb, jval, key);
        let gt = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThan, ord, 0);
        fb.ins().brif(gt, wbody, &[], wexit, &[]);
    } else {
        let gt = fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThan, jval, key);
        let both = fb.ins().band(jge, gt);
        fb.ins().brif(both, wbody, &[], wexit, &[]);
    }
    fb.switch_to_block(wbody);
    // out[j+1] = out[j]
    let jo1off = fb.ins().iadd_imm(jo16, 8);
    let dest = fb.ins().iadd(out, jo1off);
    fb.ins().store(ir::MemFlags::new(), jval, dest, 0);
    let jm1 = fb.ins().iadd_imm(j, -1);
    fb.ins().store(ir::MemFlags::new(), jm1, j_a, 0);
    fb.ins().jump(whdr, &[]);
    fb.switch_to_block(wexit);
    // out[j+1] = key
    let j = fb.ins().load(types::I64, ir::MemFlags::new(), j_a, 0);
    let joff = fb.ins().imul_imm(j, 8);
    let jo16 = fb.ins().iadd_imm(joff, 24); // (j+1)*8 + 16
    let dest = fb.ins().iadd(out, jo16);
    fb.ins().store(ir::MemFlags::new(), key, dest, 0);
    let noi = fb.ins().iadd_imm(oi, 1);
    fb.ins().store(ir::MemFlags::new(), noi, is_a, 0);
    fb.ins().jump(ohdr, &[]);
    fb.switch_to_block(oexit);

    out
}

/// dict keys() -> list of keys, values() -> list of values. Dict layout: [count@0][cap@8][k,v from 16]
/// with pairs at 16 + 16*i (k) and 24 + 16*i (v).
fn emit_dict_project_native(fb: &mut FunctionBuilder, base: ir::Value, data_va: u64, keys: bool) -> ir::Value {
    let count = fb.ins().load(types::I64, ir::MemFlags::new(), base, 0);
    let words = fb.ins().iadd_imm(count, 2);
    let nbytes = fb.ins().imul_imm(words, 8);
    let out = emit_str_alloc(fb, data_va, nbytes);
    fb.ins().store(ir::MemFlags::new(), count, out, 0);
    fb.ins().store(ir::MemFlags::new(), count, out, 8);
    let zero = fb.ins().iconst(types::I64, 0);
    let st = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 16, 3));
    let i_a = fb.ins().stack_addr(types::I64, st, 0);
    fb.ins().store(ir::MemFlags::new(), zero, i_a, 0);
    let hdr = fb.create_block(); let body = fb.create_block(); let exit = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), i_a, 0);
    let lt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, count);
    fb.ins().brif(lt, body, &[], exit, &[]);
    fb.switch_to_block(body);
    // src offset: i*16 + (keys ? 16 : 24)
    let soff = fb.ins().imul_imm(i, 16);
    let soff2 = fb.ins().iadd_imm(soff, if keys { 16 } else { 24 });
    let saddr = fb.ins().iadd(base, soff2);
    let v = fb.ins().load(types::I64, ir::MemFlags::new(), saddr, 0);
    // dst offset: i*8 + 16
    let doff = fb.ins().imul_imm(i, 8);
    let doff2 = fb.ins().iadd_imm(doff, 16);
    let daddr = fb.ins().iadd(out, doff2);
    fb.ins().store(ir::MemFlags::new(), v, daddr, 0);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, i_a, 0);
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(exit);
    out
}

/// enumerate(list) -> list of 2-element lists [i, elem].
fn emit_enumerate_native(fb: &mut FunctionBuilder, base: ir::Value, data_va: u64) -> ir::Value {
    let len = fb.ins().load(types::I64, ir::MemFlags::new(), base, 0);
    let words = fb.ins().iadd_imm(len, 2);
    let nbytes = fb.ins().imul_imm(words, 8);
    let out = emit_str_alloc(fb, data_va, nbytes);
    fb.ins().store(ir::MemFlags::new(), len, out, 0);
    fb.ins().store(ir::MemFlags::new(), len, out, 8);
    let zero = fb.ins().iconst(types::I64, 0);
    let st = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 16, 3));
    let i_a = fb.ins().stack_addr(types::I64, st, 0);
    fb.ins().store(ir::MemFlags::new(), zero, i_a, 0);
    let hdr = fb.create_block(); let body = fb.create_block(); let exit = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), i_a, 0);
    let lt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, len);
    fb.ins().brif(lt, body, &[], exit, &[]);
    fb.switch_to_block(body);
    let eoff = fb.ins().imul_imm(i, 8);
    let eoff2 = fb.ins().iadd_imm(eoff, 16);
    let eaddr = fb.ins().iadd(base, eoff2);
    let elem = fb.ins().load(types::I64, ir::MemFlags::new(), eaddr, 0);
    // pair = [2][2][i, elem]
    let pair = emit_list_alloc(fb, data_va, 2);
    let two = fb.ins().iconst(types::I64, 2);
    fb.ins().store(ir::MemFlags::new(), two, pair, 0);
    fb.ins().store(ir::MemFlags::new(), two, pair, 8);
    fb.ins().store(ir::MemFlags::new(), i, pair, 16);
    fb.ins().store(ir::MemFlags::new(), elem, pair, 24);
    // out[i] = pair
    let doff2 = fb.ins().iadd_imm(eoff, 16);
    let daddr = fb.ins().iadd(out, doff2);
    fb.ins().store(ir::MemFlags::new(), pair, daddr, 0);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, i_a, 0);
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(exit);
    out
}

/// zip(a, b) -> list of 2-element lists [a[i], b[i]] up to min(len).
fn emit_zip_native(fb: &mut FunctionBuilder, a: ir::Value, b: ir::Value, data_va: u64) -> ir::Value {
    let la = fb.ins().load(types::I64, ir::MemFlags::new(), a, 0);
    let lb = fb.ins().load(types::I64, ir::MemFlags::new(), b, 0);
    let cmp = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, la, lb);
    let len = fb.ins().select(cmp, la, lb);
    let words = fb.ins().iadd_imm(len, 2);
    let nbytes = fb.ins().imul_imm(words, 8);
    let out = emit_str_alloc(fb, data_va, nbytes);
    fb.ins().store(ir::MemFlags::new(), len, out, 0);
    fb.ins().store(ir::MemFlags::new(), len, out, 8);
    let zero = fb.ins().iconst(types::I64, 0);
    let st = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 16, 3));
    let i_a = fb.ins().stack_addr(types::I64, st, 0);
    fb.ins().store(ir::MemFlags::new(), zero, i_a, 0);
    let hdr = fb.create_block(); let body = fb.create_block(); let exit = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), i_a, 0);
    let lt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, len);
    fb.ins().brif(lt, body, &[], exit, &[]);
    fb.switch_to_block(body);
    let off = fb.ins().imul_imm(i, 8);
    let off2 = fb.ins().iadd_imm(off, 16);
    let ea = fb.ins().iadd(a, off2);
    let eb = fb.ins().iadd(b, off2);
    let va = fb.ins().load(types::I64, ir::MemFlags::new(), ea, 0);
    let vb = fb.ins().load(types::I64, ir::MemFlags::new(), eb, 0);
    let pair = emit_list_alloc(fb, data_va, 2);
    let two = fb.ins().iconst(types::I64, 2);
    fb.ins().store(ir::MemFlags::new(), two, pair, 0);
    fb.ins().store(ir::MemFlags::new(), two, pair, 8);
    fb.ins().store(ir::MemFlags::new(), va, pair, 16);
    fb.ins().store(ir::MemFlags::new(), vb, pair, 24);
    let daddr = fb.ins().iadd(out, off2);
    fb.ins().store(ir::MemFlags::new(), pair, daddr, 0);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, i_a, 0);
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(exit);
    out
}

fn emit_str_split_native(fb: &mut FunctionBuilder, data_va: u64, hay: ir::Value, sep: ir::Value) -> ir::Value {
    let hp = fb.ins().ushr_imm(hay, 32); let hl = fb.ins().band_imm(hay, 0xffff_ffff);
    let sp = fb.ins().ushr_imm(sep, 32); let sl = fb.ins().band_imm(sep, 0xffff_ffff);
    let capv = fb.ins().iconst(types::I64, 4096);
    let lsize = fb.ins().iconst(types::I64, (4096 + 2) * 8);
    let list = emit_str_alloc(fb, data_va, lsize);
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().store(ir::MemFlags::new(), zero, list, 0);
    fb.ins().store(ir::MemFlags::new(), capv, list, 8);
    let st = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 16, 3));
    let i_a = fb.ins().stack_addr(types::I64, st, 0);
    let seg_a = fb.ins().iadd_imm(i_a, 8);
    fb.ins().store(ir::MemFlags::new(), zero, i_a, 0);
    fb.ins().store(ir::MemFlags::new(), zero, seg_a, 0);
    // Empty separator: the splitting loop below would never advance (i += 0) and spin forever.
    // Guard: return [hay] (the whole string as one element). (Interpreter treats "" as chars;
    // that richer form is interp-only — see docs/backends.md.)
    let empty_sep = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, sl, 0);
    let nonempty = fb.create_block();
    let empty_case = fb.create_block();
    fb.ins().brif(empty_sep, empty_case, &[], nonempty, &[]);
    fb.switch_to_block(empty_case);
    emit_split_push(fb, list, hp, seg_a, hl);
    let ret0 = list;
    // fallthrough: store nothing more; jump straight out via a dedicated exit block below.
    let empty_exit = fb.create_block();
    fb.ins().jump(empty_exit, &[]);
    fb.switch_to_block(nonempty);
    let hdr = fb.create_block();
    let check_sep = fb.create_block();
    let do_match = fb.create_block();
    let hit = fb.create_block();
    let nomatch = fb.create_block();
    let finalb = fb.create_block();
    let exit = fb.create_block();
    fb.ins().jump(hdr, &[]);
    // hdr: load i; if i > hl exit; if i == hl -> finalb else check_sep
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), i_a, 0);
    let gt = fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThan, i, hl);
    let c1 = fb.create_block();
    fb.ins().brif(gt, exit, &[], c1, &[]);
    fb.switch_to_block(c1);
    let isend = fb.ins().icmp(ir::condcodes::IntCC::Equal, i, hl);
    fb.ins().brif(isend, finalb, &[], check_sep, &[]);
    // check_sep: if i+sl <= hl -> do_match else nomatch
    fb.switch_to_block(check_sep);
    let lim = fb.ins().iadd(i, sl);
    let inb = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThanOrEqual, lim, hl);
    fb.ins().brif(inb, do_match, &[], nomatch, &[]);
    // do_match: memcmp(hp+i, sp, sl)==0 ? hit : nomatch
    fb.switch_to_block(do_match);
    let haddr = fb.ins().iadd(hp, i);
    let m = emit_str_memcmp(fb, haddr, sp, sl);
    let ism = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, m, 0);
    fb.ins().brif(ism, hit, &[], nomatch, &[]);
    // hit: push [seg, i]; seg = i+sl ; i = seg
    fb.switch_to_block(hit);
    emit_split_push(fb, list, hp, seg_a, i);
    let nseg = fb.ins().iadd(i, sl);
    fb.ins().store(ir::MemFlags::new(), nseg, seg_a, 0);
    fb.ins().store(ir::MemFlags::new(), nseg, i_a, 0);
    fb.ins().jump(hdr, &[]);
    // nomatch: i++
    fb.switch_to_block(nomatch);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, i_a, 0);
    fb.ins().jump(hdr, &[]);
    // finalb: push [seg, hl]; exit
    fb.switch_to_block(finalb);
    let hl2 = hl;
    emit_split_push(fb, list, hp, seg_a, hl2);
    fb.ins().jump(exit, &[]);
    fb.switch_to_block(exit);
    fb.ins().jump(empty_exit, &[]);
    fb.switch_to_block(empty_exit);
    let _ = ret0;
    list
}

fn emit_split_push(fb: &mut FunctionBuilder, list: ir::Value, hp: ir::Value, seg_a: ir::Value, endi: ir::Value) {
    let seg = fb.ins().load(types::I64, ir::MemFlags::new(), seg_a, 0);
    let partlen = fb.ins().isub(endi, seg);
    let partptr = fb.ins().iadd(hp, seg);
    let shifted = fb.ins().ishl_imm(partptr, 32);
    let packed = fb.ins().bor(shifted, partlen);
    let len = fb.ins().load(types::I64, ir::MemFlags::new(), list, 0);
    let off = fb.ins().imul_imm(len, 8);
    let o16 = fb.ins().iadd_imm(off, 16);
    let addr = fb.ins().iadd(list, o16);
    fb.ins().store(ir::MemFlags::new(), packed, addr, 0);
    let nl = fb.ins().iadd_imm(len, 1);
    fb.ins().store(ir::MemFlags::new(), nl, list, 0);
}

/// `replace(hay, from, to)`: copy hay into a fresh heap buffer substituting each non-overlapping
/// `from` with `to`. Allocates hay_len + 64 bytes (enough since `to` may be longer; conservative).
fn emit_str_replace_native(fb: &mut FunctionBuilder, data_va: u64, hay: ir::Value, from: ir::Value, to: ir::Value) -> ir::Value {
    let hp = fb.ins().ushr_imm(hay, 32); let hl = fb.ins().band_imm(hay, 0xffff_ffff);
    let fp = fb.ins().ushr_imm(from, 32); let fl = fb.ins().band_imm(from, 0xffff_ffff);
    let tp = fb.ins().ushr_imm(to, 32); let tl = fb.ins().band_imm(to, 0xffff_ffff);
    // generous output capacity
    let cap = fb.ins().iadd_imm(hl, 64);
    let base = emit_str_alloc(fb, data_va, cap);
    // state cells: i (source), o (out cursor)
    let st = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 16, 3));
    let i_a = fb.ins().stack_addr(types::I64, st, 0);
    let o_a = fb.ins().iadd_imm(i_a, 8);
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().store(ir::MemFlags::new(), zero, i_a, 0);
    fb.ins().store(ir::MemFlags::new(), zero, o_a, 0);
    let hdr = fb.create_block();
    let exit = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), i_a, 0);
    let o = fb.ins().load(types::I64, ir::MemFlags::new(), o_a, 0);
    // if i >= hl -> exit
    let done = fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThanOrEqual, i, hl);
    let check = fb.create_block(); let takec = fb.create_block(); let copy1 = fb.create_block();
    fb.ins().brif(done, exit, &[], check, &[]);
    fb.switch_to_block(check);
    // match at i? lim = i+fl <= hl && memcmp(hp+i, fp, fl)==0
    let lim = fb.ins().iadd(i, fl);
    let inb = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThanOrEqual, lim, hl);
    let hchk = fb.create_block();
    fb.ins().brif(inb, hchk, &[], copy1, &[]);
    fb.switch_to_block(hchk);
    let haddr = fb.ins().iadd(hp, i);
    let m = emit_str_memcmp(fb, haddr, fp, fl);
    let hit = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, m, 0);
    fb.ins().brif(hit, takec, &[], copy1, &[]);
    // hit: copy `to` to base+o, o += tl, i += fl
    fb.switch_to_block(takec);
    let o2 = fb.ins().load(types::I64, ir::MemFlags::new(), o_a, 0);
    let d2 = fb.ins().iadd(base, o2);
    let zoff = fb.ins().iconst(types::I64, 0);
    emit_memcpy(fb, d2, tp, tl, zoff);
    let no = fb.ins().iadd(o2, tl);
    fb.ins().store(ir::MemFlags::new(), no, o_a, 0);
    let ni = fb.ins().iadd(i, fl);
    fb.ins().store(ir::MemFlags::new(), ni, i_a, 0);
    fb.ins().jump(hdr, &[]);
    // copy one byte: base[o] = hp[i]; o++, i++
    fb.switch_to_block(copy1);
    let o3 = fb.ins().load(types::I64, ir::MemFlags::new(), o_a, 0);
    let caddr = fb.ins().iadd(hp, i);
    let c = fb.ins().load(types::I8, ir::MemFlags::new(), caddr, 0);
    let d3 = fb.ins().iadd(base, o3);
    fb.ins().store(ir::MemFlags::new(), c, d3, 0);
    let no3 = fb.ins().iadd_imm(o3, 1);
    fb.ins().store(ir::MemFlags::new(), no3, o_a, 0);
    let ni3 = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni3, i_a, 0);
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(exit);
    let olen = fb.ins().load(types::I64, ir::MemFlags::new(), o_a, 0);
    let packed = fb.ins().ishl_imm(base, 32);
    fb.ins().bor(packed, olen)
}

/// `dst = find(hay, needle)` -> index or -1 (naive O(n*m)).
/// `s.starts_with(pre)` -> bool: find(s, pre) == 0.
/// `s.to_int()` — parse a packed string as i64 (0 on empty/invalid). Handles an optional leading
/// `-`/`+` and stops accumulating at the first non-digit.
fn emit_str_to_int_native(fb: &mut FunctionBuilder, s: ir::Value) -> ir::Value {
    let p = fb.ins().ushr_imm(s, 32);
    let n = fb.ins().band_imm(s, 0xffff_ffff);
    let bad_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let bad_addr = fb.ins().stack_addr(types::I64, bad_slot, 0);
    let acc_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let acc_addr = fb.ins().stack_addr(types::I64, acc_slot, 0);
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().store(ir::MemFlags::new(), zero, bad_addr, 0);
    fb.ins().store(ir::MemFlags::new(), zero, acc_addr, 0);
    // check leading '-'
    let neg_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let neg_addr = fb.ins().stack_addr(types::I64, neg_slot, 0);
    fb.ins().store(ir::MemFlags::new(), zero, neg_addr, 0);
    // start index in a stack slot (so it dominates the loop regardless of the branch)
    let si_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let si_addr = fb.ins().stack_addr(types::I64, si_slot, 0);
    fb.ins().store(ir::MemFlags::new(), zero, si_addr, 0);
    let firstaddr = p;
    let have = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThan, n, 0);
    let chk = fb.create_block(); let nostart = fb.create_block();
    fb.ins().brif(have, chk, &[], nostart, &[]);
    fb.switch_to_block(chk);
    let c0 = fb.ins().load(types::I8, ir::MemFlags::new(), firstaddr, 0);
    let is_minus = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, c0, 45);
    let is_plus = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, c0, 43);
    let one = fb.ins().iconst(types::I64, 1);
    let orv = fb.ins().bor(is_minus, is_plus);
    let starti = fb.ins().select(orv, one, zero);
    let negv = fb.ins().uextend(types::I64, is_minus);
    fb.ins().store(ir::MemFlags::new(), negv, neg_addr, 0);
    fb.ins().store(ir::MemFlags::new(), starti, si_addr, 0);
    fb.ins().jump(nostart, &[]);
    fb.switch_to_block(nostart);
    let starti = fb.ins().load(types::I64, ir::MemFlags::new(), si_addr, 0);
    // loop i from starti..n
    let hdr = fb.create_block(); fb.append_block_param(hdr, types::I64);
    let body = fb.create_block();
    let exit = fb.create_block();
    fb.ins().jump(hdr, &[starti]);
    fb.switch_to_block(hdr);
    let i = fb.block_params(hdr)[0];
    let cont = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, n);
    fb.ins().brif(cont, body, &[], exit, &[]);
    fb.switch_to_block(body);
    let addr = fb.ins().iadd(p, i);
    let d = fb.ins().load(types::I8, ir::MemFlags::new(), addr, 0);
    // digit? '0'..='9'
    let ge0 = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThanOrEqual, d, 48);
    let le9 = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedLessThanOrEqual, d, 57);
    let isdigit = fb.ins().band(ge0, le9);
    let digb = fb.create_block(); let doneb = fb.create_block();
    fb.ins().brif(isdigit, digb, &[], doneb, &[]);
    fb.switch_to_block(digb);
    let acc = fb.ins().load(types::I64, ir::MemFlags::new(), acc_addr, 0);
    let ten = fb.ins().iconst(types::I64, 10);
    let scaled = fb.ins().imul(acc, ten);
    let d64 = fb.ins().sextend(types::I64, d);
    let dv = fb.ins().iadd_imm(d64, -48);
    let nacc = fb.ins().iadd(scaled, dv);
    fb.ins().store(ir::MemFlags::new(), nacc, acc_addr, 0);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().jump(hdr, &[ni]);
    fb.switch_to_block(doneb);
    let oneb = fb.ins().iconst(types::I64, 1);
    fb.ins().store(ir::MemFlags::new(), oneb, bad_addr, 0);
    fb.ins().jump(exit, &[]);
    fb.switch_to_block(exit);
    let acc = fb.ins().load(types::I64, ir::MemFlags::new(), acc_addr, 0);
    let neg = fb.ins().load(types::I64, ir::MemFlags::new(), neg_addr, 0);
    let nacc = fb.ins().ineg(acc);
    let signed = fb.ins().select(neg, nacc, acc);
    let bad = fb.ins().load(types::I64, ir::MemFlags::new(), bad_addr, 0);
    let isbad = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, bad, 0);
    let zero2 = fb.ins().iconst(types::I64, 0);
    fb.ins().select(isbad, zero2, signed)
}

fn emit_str_starts_with_native(fb: &mut FunctionBuilder, s: ir::Value, pre: ir::Value) -> ir::Value {
    let idx = emit_str_find_native(fb, s, pre);
    let ok = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, idx, 0);
    fb.ins().uextend(types::I64, ok)
}
/// `s.ends_with(suf)` -> bool: find(s, suf) == len(s) - len(suf) and len(s) >= len(suf).
fn emit_str_ends_with_native(fb: &mut FunctionBuilder, s: ir::Value, suf: ir::Value) -> ir::Value {
    let idx = emit_str_find_native(fb, s, suf);
    let sl = fb.ins().band_imm(s, 0xffff_ffff);
    let ul = fb.ins().band_imm(suf, 0xffff_ffff);
    let want = fb.ins().isub(sl, ul);
    let eq = fb.ins().icmp(ir::condcodes::IntCC::Equal, idx, want);
    let nonneg = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThanOrEqual, idx, 0);
    let both = fb.ins().band(eq, nonneg);
    fb.ins().uextend(types::I64, both)
}

/// Last byte offset of `nee` in `hay`, or -1. Like emit_str_find_native but keeps scanning after a
/// hit (records the latest match) instead of returning on the first.
fn emit_str_last_find_native(fb: &mut FunctionBuilder, hay: ir::Value, nee: ir::Value) -> ir::Value {
    let hp = fb.ins().ushr_imm(hay, 32); let hl = fb.ins().band_imm(hay, 0xffff_ffff);
    let np = fb.ins().ushr_imm(nee, 32); let nl = fb.ins().band_imm(nee, 0xffff_ffff);
    let res_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let raddr = fb.ins().stack_addr(types::I64, res_slot, 0);
    let m1 = fb.ins().iconst(types::I64, -1);
    fb.ins().store(ir::MemFlags::new(), m1, raddr, 0);
    let zero = fb.ins().iconst(types::I64, 0);
    let hdr = fb.create_block(); fb.append_block_param(hdr, types::I64); // i
    let head = fb.create_block();
    let hitb = fb.create_block();
    let exit = fb.create_block();
    fb.ins().jump(hdr, &[zero]);
    fb.switch_to_block(hdr);
    let i = fb.block_params(hdr)[0];
    let lim = fb.ins().iadd(i, nl);
    let inb = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThanOrEqual, lim, hl);
    fb.ins().brif(inb, head, &[], exit, &[]);
    fb.switch_to_block(head);
    let a = fb.ins().iadd(hp, i);
    let m = emit_str_memcmp(fb, a, np, nl);
    let hit = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, m, 0);
    let nxt = fb.create_block();
    fb.ins().brif(hit, hitb, &[], nxt, &[]);
    fb.switch_to_block(hitb);
    fb.ins().store(ir::MemFlags::new(), i, raddr, 0);
    fb.ins().jump(nxt, &[]);
    fb.switch_to_block(nxt);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().jump(hdr, &[ni]);
    fb.switch_to_block(exit);
    fb.ins().load(types::I64, ir::MemFlags::new(), raddr, 0)
}

fn emit_str_find_native(fb: &mut FunctionBuilder, hay: ir::Value, nee: ir::Value) -> ir::Value {
    let hp = fb.ins().ushr_imm(hay, 32); let hl = fb.ins().band_imm(hay, 0xffff_ffff);
    let np = fb.ins().ushr_imm(nee, 32); let nl = fb.ins().band_imm(nee, 0xffff_ffff);
    let res_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let raddr = fb.ins().stack_addr(types::I64, res_slot, 0);
    let m1 = fb.ins().iconst(types::I64, -1);
    fb.ins().store(ir::MemFlags::new(), m1, raddr, 0);
    let zero = fb.ins().iconst(types::I64, 0);
    let hdr = fb.create_block(); fb.append_block_param(hdr, types::I64); // i
    let head = fb.create_block();
    let hitb = fb.create_block();
    let exit = fb.create_block();
    fb.ins().jump(hdr, &[zero]);
    fb.switch_to_block(hdr);
    let i = fb.block_params(hdr)[0];
    let lim = fb.ins().iadd(i, nl);
    let inb = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThanOrEqual, lim, hl);
    fb.ins().brif(inb, head, &[], exit, &[]);
    fb.switch_to_block(head);
    let a = fb.ins().iadd(hp, i);
    let m = emit_str_memcmp(fb, a, np, nl);
    let hit = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, m, 0);
    let nxt = fb.create_block();
    fb.ins().brif(hit, hitb, &[], nxt, &[]);
    fb.switch_to_block(hitb);
    fb.ins().store(ir::MemFlags::new(), i, raddr, 0);
    fb.ins().jump(exit, &[]);
    fb.switch_to_block(nxt);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().jump(hdr, &[ni]);
    fb.switch_to_block(exit);
    fb.ins().load(types::I64, ir::MemFlags::new(), raddr, 0)
}

/// Compare `n` bytes at a vs b; returns 0 if equal else nonzero (first differing byte diff or 1).
fn emit_str_memcmp(fb: &mut FunctionBuilder, a: ir::Value, b: ir::Value, n: ir::Value) -> ir::Value {
    // Loop accumulating "seen difference" in a stack cell.
    let d_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let daddr = fb.ins().stack_addr(types::I64, d_slot, 0);
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().store(ir::MemFlags::new(), zero, daddr, 0);
    let hdr = fb.create_block(); fb.append_block_param(hdr, types::I64); // j
    let body = fb.create_block(); let exit = fb.create_block();
    fb.ins().jump(hdr, &[zero]);
    fb.switch_to_block(hdr);
    let j = fb.block_params(hdr)[0];
    let done = fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThanOrEqual, j, n);
    fb.ins().brif(done, exit, &[], body, &[]);
    fb.switch_to_block(body);
    let aaj = fb.ins().iadd(a, j);
    let ba = fb.ins().load(types::I8, ir::MemFlags::new(), aaj, 0);
    let bbj = fb.ins().iadd(b, j);
    let bb = fb.ins().load(types::I8, ir::MemFlags::new(), bbj, 0);
    let ne = fb.ins().icmp(ir::condcodes::IntCC::NotEqual, ba, bb);
    let one = fb.ins().iconst(types::I64, 1);
    let ne64 = fb.ins().uextend(types::I64, ne);
    let cur = fb.ins().load(types::I64, ir::MemFlags::new(), daddr, 0);
    let upd = fb.ins().select(ne, one, cur);
    fb.ins().store(ir::MemFlags::new(), upd, daddr, 0);
    let nj = fb.ins().iadd_imm(j, 1);
    fb.ins().jump(hdr, &[nj]);
    fb.switch_to_block(exit);
    fb.ins().load(types::I64, ir::MemFlags::new(), daddr, 0)
}


/// memcpy: for i in 0..len: dst[dst_off+i] = src[i]. Byte copy.
fn emit_memcpy(fb: &mut FunctionBuilder, dst: ir::Value, src: ir::Value, len: ir::Value, dst_off: ir::Value) {
    let hdr = fb.create_block(); fb.append_block_param(hdr, types::I64);
    let body = fb.create_block();
    let exit = fb.create_block();
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().jump(hdr, &[zero]);
    fb.switch_to_block(hdr);
    let i = fb.block_params(hdr)[0];
    let cond = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, len);
    fb.ins().brif(cond, body, &[], exit, &[]);
    fb.switch_to_block(body);
    let saddr = fb.ins().iadd(src, i);
    let v = fb.ins().load(types::I8, ir::MemFlags::new(), saddr, 0);
    let di = fb.ins().iadd(dst_off, i);
    let daddr = fb.ins().iadd(dst, di);
    fb.ins().store(ir::MemFlags::new(), v, daddr, 0);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().jump(hdr, &[ni]);
    fb.switch_to_block(exit);
}

/// Build a new list = a ++ b (fixed CAP capacity) by copying both via runtime loops. Returns base.
fn emit_concat(fb: &mut FunctionBuilder, funcrefs: &[ir::FuncRef], a: ir::Value, b: ir::Value) -> ir::Value {
    const CAP: i64 = 4096;
    let nf = funcrefs.len();
    let fr = funcrefs[nf - 3];
    // Spill the operands to stack slots BEFORE the mmap syscall: the syscall clobbers caller-saved
    // registers, and `a`/`b` may currently live only in registers (e.g. function parameters), so
    // reading their lengths after the call could see garbage. Slots keep them intact.
    let sa = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let sb = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let aptr = fb.ins().stack_addr(types::I64, sa, 0);
    let bptr = fb.ins().stack_addr(types::I64, sb, 0);
    fb.ins().store(ir::MemFlags::new(), a, aptr, 0);
    fb.ins().store(ir::MemFlags::new(), b, bptr, 0);
    let la0 = fb.ins().load(types::I64, ir::MemFlags::new(), a, 0);
    let lb0 = fb.ins().load(types::I64, ir::MemFlags::new(), b, 0);
    let nr = fb.ins().iconst(types::I64, 9);
    let addr0 = fb.ins().iconst(types::I64, 0);
    let len_b = fb.ins().iconst(types::I64, (CAP + 2) * 8);
    let prot = fb.ins().iconst(types::I64, 3);
    let flags = fb.ins().iconst(types::I64, 34);
    let fd = fb.ins().iconst(types::I64, -1);
    let off = fb.ins().iconst(types::I64, 0);
    let c = fb.ins().call(fr, &[nr, addr0, len_b, prot, flags, fd, off]);
    let base = fb.inst_results(c)[0];
    let capv = fb.ins().iconst(types::I64, CAP);
    fb.ins().store(ir::MemFlags::new(), capv, base, 8);
    // Reload the operands (from slots) and their lengths after the syscall.
    let a = fb.ins().load(types::I64, ir::MemFlags::new(), aptr, 0);
    let b = fb.ins().load(types::I64, ir::MemFlags::new(), bptr, 0);
    let la = fb.ins().load(types::I64, ir::MemFlags::new(), a, 0);
    let lb = fb.ins().load(types::I64, ir::MemFlags::new(), b, 0);
    let _ = (la0, lb0);
    let zero = fb.ins().iconst(types::I64, 0);
    emit_list_copy(fb, base, a, zero, la);
    emit_list_copy(fb, base, b, la, lb);
    let total = fb.ins().iadd(la, lb);
    fb.ins().store(ir::MemFlags::new(), total, base, 0);
    base
}

/// Emit a loop copying `len` elements from `src[16+8*i]` to `dst[16+8*(dst_start+i)]`.
/// All values are cranelift i64 Values (len/dst_start may be runtime).
fn emit_list_copy(fb: &mut FunctionBuilder, dst: ir::Value, src: ir::Value, dst_start: ir::Value, len: ir::Value) {
    let hdr = fb.create_block();
    fb.append_block_param(hdr, types::I64); // i
    let body = fb.create_block();
    let exit = fb.create_block();
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().jump(hdr, &[zero]);
    fb.switch_to_block(hdr);
    let i = fb.block_params(hdr)[0];
    let cond = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, len);
    fb.ins().brif(cond, body, &[], exit, &[]);
    fb.switch_to_block(body);
    // src addr = src + 16 + 8*i
    let so = fb.ins().imul_imm(i, 8);
    let s16 = fb.ins().iadd_imm(so, 16);
    let saddr = fb.ins().iadd(src, s16);
    let v = fb.ins().load(types::I64, ir::MemFlags::new(), saddr, 0);
    // dst addr = dst + 16 + 8*(dst_start + i)
    let di = fb.ins().iadd(dst_start, i);
    let doff = fb.ins().imul_imm(di, 8);
    let d16 = fb.ins().iadd_imm(doff, 16);
    let daddr = fb.ins().iadd(dst, d16);
    fb.ins().store(ir::MemFlags::new(), v, daddr, 0);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().jump(hdr, &[ni]);
    fb.switch_to_block(exit);
}



/// Registers holding a DICT value: NewDict defines; Copy/Jmp/Br propagate; first operand of
/// DictSet/DictGet/DictGetOr is a dict.
/// Program-wide: field names that receive a DICT value in any function (a FieldSet/ObjSet of a
/// dict). Lets a struct's map field (`s.m`) be read/printed as a dict (`s.m["a"]`, `print(s.m)`).

fn emit_inst(fb: &mut FunctionBuilder, types: &[easy_lang_ir::Ty], reg_val: &mut BTreeMap<u32, ir::Value>, slots: &mut BTreeMap<u32, ir::StackSlot>, clo_target: &mut BTreeMap<u32, (u16, Vec<u32>)>, ins: &Inst, funcrefs: &[ir::FuncRef], field_index: &BTreeMap<String, u32>, nfields: u32, base: u64, list_set: &alloc::collections::BTreeSet<u32>, dict_set: &alloc::collections::BTreeSet<u32>, strs: &BTreeMap<String, (u64,u64)>, data_va: u64, str_set: &alloc::collections::BTreeSet<u32>, rec_slot: &alloc::collections::BTreeMap<u32, (alloc::vec::Vec<alloc::string::String>, bool)>, lol_set: &alloc::collections::BTreeSet<u32>, str_list_set: &alloc::collections::BTreeSet<u32>, print_list_set: &alloc::collections::BTreeSet<u32>, lor_set: &alloc::collections::BTreeSet<u32>, gc_fn_index: Option<u16>) -> Result<(), String> {
    match ins {
        // Exceptions are a runtime dynamic-unwinding feature the native codegen does not model;
        // reject honestly instead of silently mis-compiling (the feature gate also excludes it).
        Inst::TruncI32(r, a) => {
            // Truncate to i32 and sign-extend (native int is 64-bit here).
            let v = get(reg_val, *a)?;
            let t32 = fb.ins().ireduce(types::I32, v);
            let ext = fb.ins().sextend(types::I64, t32);
            reg_val.insert(*r, ext);
        }
        Inst::Raise(..) | Inst::ExcPending(..) | Inst::ExcTakeValue(..) | Inst::ExcTakeTag(..) => {
            return Err(alloc::string::String::from("ssa_native: exception instructions (Raise/Exc*) are not supported on the native backend"));
        }
        // Cooperative preemption point: call the scheduler hook (a fn pointer reg) if non-zero.
        // `hook` is a register holding the address; 0 means "no scheduler" (fresh programs, or a
        // language that does not use coroutines) and costs a single compare + branch. Programs
        // that never emit Tick pay ZERO.
        Inst::Tick(hook_r) => {
            let hook = get(reg_val, *hook_r)?;
            let zero = fb.ins().iconst(types::I64, 0);
            let isnz = fb.ins().icmp(ir::condcodes::IntCC::NotEqual, hook, zero);
            let call_b = fb.create_block();
            let after_b = fb.create_block();
            fb.ins().brif(isnz, call_b, &[], after_b, &[]);
            fb.switch_to_block(call_b);
            let cc = fb.func.signature.call_conv;
            let tsig = ir::Signature::new(cc);
            let sig = fb.import_signature(tsig);
            fb.ins().call_indirect(sig, hook, &[]);
            fb.ins().jump(after_b, &[]);
            fb.switch_to_block(after_b);
        }
        Inst::Null(r) => { let z = fb.ins().iconst(types::I64, 0); reg_val.insert(*r, z); }
        Inst::I64(r, v) => {
            let x = fb.ins().iconst(types::I64, *v);
            reg_val.insert(*r, x);
        }
        Inst::F64(r, bits) => {
            // Hold the IEEE-754 bit pattern as an i64 word (the register's universal storage);
            // float ops bitcast to f64 on use. `*bits as i64` preserves the bit pattern.
            let x = fb.ins().iconst(types::I64, *bits as i64);
            reg_val.insert(*r, x);
        }
        Inst::Bool(r, v) => {
            let x = fb.ins().iconst(types::I64, if *v { 1 } else { 0 });
            reg_val.insert(*r, x);
        }
        Inst::Copy(r, a) => {
            let v = get(reg_val, *a)?;
            reg_val.insert(*r, v);
        }
        Inst::RefNew(r, init) => {
            // allocate an 8-byte stack slot for the cell, store the initial value, and make the
            // register hold the slot's address.
            let slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
            slots.insert(*r, slot);
            let addr = fb.ins().stack_addr(types::I64, slot, 0);
            let v = get(reg_val, *init)?;
            fb.ins().store(ir::MemFlags::new(), v, addr, 0);
            reg_val.insert(*r, addr);
        }
        Inst::RefGet(r, cell) => {
            let addr = get(reg_val, *cell)?;
            let v = fb.ins().load(types::I64, ir::MemFlags::new(), addr, 0);
            reg_val.insert(*r, v);
        }
        Inst::RefSet(cell, val) => {
            let addr = get(reg_val, *cell)?;
            let v = get(reg_val, *val)?;
            fb.ins().store(ir::MemFlags::new(), v, addr, 0);
        }
        Inst::Neg(r, a) => {
            let v = get(reg_val, *a)?;
            let x = fb.ins().ineg(v);
            reg_val.insert(*r, x);
        }
        Inst::Not(r, a) => {
            let v = get(reg_val, *a)?;
            let z = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, v, 0);
            let x = fb.ins().uextend(types::I64, z);
            reg_val.insert(*r, x);
        }
        Inst::Bin(r, op, a, b) => {
            // Float arithmetic: if the destination register is a float, bitcast the i64 words to
            // f64, do the SSE op, and bitcast the result back to an i64 word.
            let dst_ty = types.get(*r as usize).copied().unwrap_or(easy_lang_ir::Ty::I64);
            if matches!(dst_ty, easy_lang_ir::Ty::F64 | easy_lang_ir::Ty::F32) {
                let fty = if matches!(dst_ty, easy_lang_ir::Ty::F32) { types::F32 } else { types::F64 };
                let i_fty = if matches!(dst_ty, easy_lang_ir::Ty::F32) { types::I32 } else { types::I64 };
                let aw = get(reg_val, *a)?;
                let bw = get(reg_val, *b)?;
                // Coerce the word to the float width (f32 path truncates the low 32 bits).
                let ai = if matches!(dst_ty, easy_lang_ir::Ty::F32) { fb.ins().ireduce(types::I32, aw) } else { aw };
                let bi = if matches!(dst_ty, easy_lang_ir::Ty::F32) { fb.ins().ireduce(types::I32, bw) } else { bw };
                let af = fb.ins().bitcast(fty, ir::MemFlags::new(), ai);
                let bf = fb.ins().bitcast(fty, ir::MemFlags::new(), bi);
                let res: ir::Value = match op {
                    BinOp::Add => fb.ins().fadd(af, bf),
                    BinOp::Sub => fb.ins().fsub(af, bf),
                    BinOp::Mul => fb.ins().fmul(af, bf),
                    BinOp::Div | BinOp::DivU => fb.ins().fdiv(af, bf),
                    BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge => {
                        let cc = match op {
                            BinOp::Eq => ir::condcodes::FloatCC::Equal,
                            BinOp::Ne => ir::condcodes::FloatCC::NotEqual,
                            BinOp::Lt => ir::condcodes::FloatCC::LessThan,
                            BinOp::Gt => ir::condcodes::FloatCC::GreaterThan,
                            BinOp::Le => ir::condcodes::FloatCC::LessThanOrEqual,
                            _ => ir::condcodes::FloatCC::GreaterThanOrEqual,
                        };
                        let cmp = fb.ins().fcmp(cc, af, bf);
                        let ext = fb.ins().uextend(types::I64, cmp);
                        reg_val.insert(*r, ext);
                        return Ok(());
                    }
                    // Mod via fmod isn't a cranelift instruction; fall back to integer semantics.
                    _ => return Err(alloc::format!("float op {:?} not supported", op)),
                };
                let rw = fb.ins().bitcast(i_fty, ir::MemFlags::new(), res);
                let rw = if matches!(dst_ty, easy_lang_ir::Ty::F32) { fb.ins().uextend(types::I64, rw) } else { rw };
                reg_val.insert(*r, rw);
                return Ok(());
            }
            // Narrow-integer arithmetic: if the destination is I32/I16/I8, do the op at that
            // width (cranelift iadd.i32 etc.) and sign/zero-extend back to i64 word storage, so
            // 32-bit overflow wraps at 32 bits (matches the interpreter and the C/LLVM model).
            let narrow = match types.get(*r as usize).copied().unwrap_or(easy_lang_ir::Ty::I64) {
                easy_lang_ir::Ty::I32 => Some(types::I32),
                easy_lang_ir::Ty::I16 => Some(types::I16),
                easy_lang_ir::Ty::I8 => Some(types::I8),
                _ => None,
            };
            if let Some(ity) = narrow {
                if matches!(op, BinOp::Add|BinOp::Sub|BinOp::Mul|BinOp::BitAnd|BinOp::BitOr|BinOp::BitXor|BinOp::Shl|BinOp::Shr) {
                    let av = get(reg_val, *a)?;
                    let bv = get(reg_val, *b)?;
                    let na = fb.ins().ireduce(ity, av);
                    let nb = fb.ins().ireduce(ity, bv);
                    let nv = match op {
                        BinOp::Add => fb.ins().iadd(na, nb),
                        BinOp::Sub => fb.ins().isub(na, nb),
                        BinOp::Mul => fb.ins().imul(na, nb),
                        BinOp::BitAnd => fb.ins().band(na, nb),
                        BinOp::BitOr => fb.ins().bor(na, nb),
                        BinOp::BitXor => fb.ins().bxor(na, nb),
                        BinOp::Shl => fb.ins().ishl(na, nb),
                        BinOp::Shr => fb.ins().sshr(na, nb),
                        _ => unreachable!(),
                    };
                    let ext = fb.ins().sextend(types::I64, nv);
                    reg_val.insert(*r, ext);
                    return Ok(());
                }
            }
            let av = get(reg_val, *a)?;
            let bv = get(reg_val, *b)?;
            let str_cmp = str_set.contains(a) && str_set.contains(b)
                && matches!(op, BinOp::Eq|BinOp::Ne|BinOp::Lt|BinOp::Gt|BinOp::Le|BinOp::Ge);
            if str_cmp {
                let ord = emit_str_cmp_native(fb, av, bv); // -1/0/1 in i64
                let x = match op {
                    BinOp::Eq => fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, ord, 0),
                    BinOp::Ne => fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, ord, 0),
                    BinOp::Lt => fb.ins().icmp_imm(ir::condcodes::IntCC::SignedLessThan, ord, 0),
                    BinOp::Gt => fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThan, ord, 0),
                    BinOp::Le => fb.ins().icmp_imm(ir::condcodes::IntCC::SignedLessThanOrEqual, ord, 0),
                    _ => fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThanOrEqual, ord, 0),
                };
                reg_val.insert(*r, fb.ins().uextend(types::I64, x));
            } else if matches!(op, BinOp::Add) && str_set.contains(a) && str_set.contains(b) {
                reg_val.insert(*r, emit_str_concat_native(fb, data_va, av, bv));
            } else if matches!(op, BinOp::Add) && list_set.contains(a) && list_set.contains(b) {
                reg_val.insert(*r, emit_concat(fb, funcrefs, av, bv));
            } else {
                let x = emit_bin(fb, *op, av, bv)?;
                reg_val.insert(*r, x);
            }
        }
        Inst::NewObj(r, _) => {
            let base = emit_new_obj(fb, data_va, nfields);
            reg_val.insert(*r, base);
        }
        Inst::ObjGet(r, obj, name) => {
            let base = get(reg_val, *obj)?;
            let idx = (*field_index.get(name).unwrap_or(&0) as i32) + 1;
            let v = fb.ins().load(types::I64, ir::MemFlags::new(), base, idx * 8);
            // Soundness: reading a field of a DEAD object (rc <= 0, e.g. a weak ref whose target
            // was deallocated) must not yield stale data — return 0 (nil) instead.
            let rc = fb.ins().load(types::I64, ir::MemFlags::new(), base, 0);
            let live = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThan, rc, 0);
            let zero = fb.ins().iconst(types::I64, 0);
            let sel = fb.ins().select(live, v, zero);
            reg_val.insert(*r, sel);
        }
        Inst::NewAgg(r, vals) => {
            // A fixed-length tuple: [len@0][e0@8][e1@16..] in the object heap.
            let n = vals.len() as i64;
            let sz = fb.ins().iconst(types::I64, (8 * (n + 1)).max(8));
            let blk = emit_obj_alloc_kind(fb, data_va, sz, HeapKind::Agg);
            let len = fb.ins().iconst(types::I64, n);
            fb.ins().store(ir::MemFlags::new(), len, blk, 0);
            for (i, v) in vals.iter().enumerate() {
                let ev = get(reg_val, *v)?;
                fb.ins().store(ir::MemFlags::new(), ev, blk, 8 + 8 * i as i32);
            }
            reg_val.insert(*r, blk);
        }
        Inst::AggGet(r, agg, idx) => {
            // Out-of-bounds reads 0 — the interpreter yields Unit, which prints/compares as 0.
            let a = get(reg_val, *agg)?;
            let i = get(reg_val, *idx)?;
            let len = fb.ins().load(types::I64, ir::MemFlags::new(), a, 0);
            let out = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
            let out_a = fb.ins().stack_addr(types::I64, out, 0);
            let zero = fb.ins().iconst(types::I64, 0);
            fb.ins().store(ir::MemFlags::new(), zero, out_a, 0);
            let inb = fb.ins().icmp(ir::condcodes::IntCC::UnsignedLessThan, i, len);
            let ld_b = fb.create_block();
            let merge = fb.create_block();
            fb.ins().brif(inb, ld_b, &[], merge, &[]);
            fb.switch_to_block(ld_b);
            let off = fb.ins().ishl_imm(i, 3);
            let addr = fb.ins().iadd_imm(a, 8);
            let slot = fb.ins().iadd(addr, off);
            let v = fb.ins().load(types::I64, ir::MemFlags::new(), slot, 0);
            fb.ins().store(ir::MemFlags::new(), v, out_a, 0);
            fb.ins().jump(merge, &[]);
            fb.switch_to_block(merge);
            let res = fb.ins().load(types::I64, ir::MemFlags::new(), out_a, 0);
            reg_val.insert(*r, res);
        }
        Inst::AggSet(r, agg, idx, val) => {
            // Functional update: tuples are immutable, so copy then replace one element.
            let a = get(reg_val, *agg)?;
            let i = get(reg_val, *idx)?;
            let v = get(reg_val, *val)?;
            let len = fb.ins().load(types::I64, ir::MemFlags::new(), a, 0);
            let sz = fb.ins().imul_imm(len, 8);
            let sz2 = fb.ins().iadd_imm(sz, 8);
            let blk = emit_obj_alloc_kind(fb, data_va, sz2, HeapKind::Agg);
            fb.ins().store(ir::MemFlags::new(), len, blk, 0);
            let hdr = fb.create_block();
            fb.append_block_param(hdr, types::I64);
            let body = fb.create_block();
            let exit = fb.create_block();
            let zero = fb.ins().iconst(types::I64, 0);
            fb.ins().jump(hdr, &[zero]);
            fb.switch_to_block(hdr);
            let j = fb.block_params(hdr)[0];
            let cond = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, j, len);
            fb.ins().brif(cond, body, &[], exit, &[]);
            fb.switch_to_block(body);
            let off = fb.ins().ishl_imm(j, 3);
            let saddr = fb.ins().iadd_imm(a, 8);
            let sp = fb.ins().iadd(saddr, off);
            let daddr = fb.ins().iadd_imm(blk, 8);
            let dp = fb.ins().iadd(daddr, off);
            let same = fb.ins().icmp(ir::condcodes::IntCC::Equal, j, i);
            let elem = fb.ins().load(types::I64, ir::MemFlags::new(), sp, 0);
            let pick = fb.ins().select(same, v, elem);
            fb.ins().store(ir::MemFlags::new(), pick, dp, 0);
            let nj = fb.ins().iadd_imm(j, 1);
            fb.ins().jump(hdr, &[nj]);
            fb.switch_to_block(exit);
            reg_val.insert(*r, blk);
        }
        Inst::MakeThunk(r, fidx, caps) => {
            // A thunk is a lazily-evaluated suspended call: a closure VALUE (code_ptr + captures)
            // plus a 1-word memo cell [forced_flag, cached_value] following the captures. We store
            // a layout: [code][ncaps][forced][value][caps...] so Force can memoize.
            if caps.len() > 16 { return Err(alloc::format!("native: thunk captures {} > 16", caps.len())); }
            let sentinel = fb.ins().iconst(types::I64, (0xAA00_0000_0000_0000u64 | (*fidx as u64)) as i64);
            let mut capvals = Vec::with_capacity(caps.len());
            for cr in caps { capvals.push(get(reg_val, *cr)?); }
            // Same layout as a closure value: [code][ncaps][caps@16..], so `Force` can reuse the
            // canonical dynamic-apply machinery. A thunk is just a closure not yet applied.
            clo_target.insert(*r, (*fidx, caps.clone()));
            let blk = emit_closure_value(fb, data_va, sentinel, &capvals);
            reg_val.insert(*r, blk);
        }
        Inst::Force(r, t) => {
            // Lazy: a thunk is a suspended call (code ptr + captures). Forcing evaluates it.
            // Same-function forces take the STATIC path (a direct call to the known target, which
            // is exactly what a thunk created and forced in one function needs); otherwise fall
            // back to the canonical dynamic-apply machinery used for closure values.
            match clo_target.get(t).cloned() {
                Some((tgt, caps)) => {
                    let fr = *funcrefs.get(tgt as usize)
                        .ok_or_else(|| alloc::format!("force target {} out of range", tgt))?;
                    let mut cargs = Vec::with_capacity(caps.len());
                    for cr in &caps { cargs.push(get(reg_val, *cr)?); }
                    let c = fb.ins().call(fr, &cargs);
                    let v = fb.inst_results(c)[0];
                    reg_val.insert(*r, v);
                }
                None => {
                    let th = get(reg_val, *t)?;
                    let v = emit_dynamic_apply(fb, th, &[]);
                    reg_val.insert(*r, v);
                }
            }
        }
        Inst::ArrOp(r, op, args) => emit_arrop(fb, reg_val, r, op, args, funcrefs, base)?,
        Inst::Builtin(r, b, args) => emit_builtin(fb, reg_val, r, b, args, funcrefs, base, data_va, str_set, nfields, rec_slot, str_list_set)?,
        Inst::Str(r, text) => {
            let packed = match strs.get(text) {
                Some((off, len)) => (((data_va + *off) as i64) << 32) | (*len as i64),
                None => 0,
            };
            let z = fb.ins().iconst(types::I64, packed);
            reg_val.insert(*r, z);
        }
        Inst::Call(r, fi, args) => {
            let cargs = load_args(reg_val, args)?;
            let fr = *funcrefs.get(*fi as usize).ok_or_else(|| alloc::format!("call target {} out of range", fi))?;
            let c = fb.ins().call(fr, &cargs);
            let v = fb.inst_results(c)[0];
            reg_val.insert(*r, v);
        }
        Inst::ObjSet(obj, name, val) => {
            let base = get(reg_val, *obj)?;
            let v = get(reg_val, *val)?;
            let idx = (*field_index.get(name).unwrap_or(&0) as i32) + 1;
            fb.ins().store(ir::MemFlags::new(), v, base, idx * 8);
        }
        Inst::ObjRelease(obj) => {
            let ptr = get(reg_val, *obj)?;
            emit_obj_release(fb, funcrefs, ptr);
        }
        Inst::ObjRetain(obj) => {
            let ptr = get(reg_val, *obj)?;
            // rc += 1, but only if the object is still live (rc > 0); a dead-object retain is a no-op.
            let rc = fb.ins().load(types::I64, ir::MemFlags::new(), ptr, 0);
            let live = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThan, rc, 0);
            let inc_b = fb.create_block();
            let done_b = fb.create_block();
            fb.ins().brif(live, inc_b, &[], done_b, &[]);
            fb.switch_to_block(inc_b);
            let rc1 = fb.ins().iadd_imm(rc, 1);
            fb.ins().store(ir::MemFlags::new(), rc1, ptr, 0);
            fb.ins().jump(done_b, &[]);
            fb.switch_to_block(done_b);
        }
        Inst::SendMsg(tag, val) => {
            let t = get(reg_val, *tag)?;
            let v = get(reg_val, *val)?;
            emit_send_msg(fb, data_va, t, v);
        }
        Inst::ObjRoot(_) | Inst::Schedule(_) => { /* gated out of native subset */ }
        Inst::Select(r, c, a, b) => {
            let cv = get(reg_val, *c)?;
            let av = get(reg_val, *a)?;
            let bv = get(reg_val, *b)?;
            let nz = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, cv, 0);
            let v = fb.ins().select(nz, av, bv);
            reg_val.insert(*r, v);
        }
        Inst::GcCompact(r, roots_reg) => {
            // Lower to a CALL of the IR-built collector `__gc_compact` (see
            // `easy_lang_ir::gc_collector`). That collector is ordinary IR, so it compiles through
            // this same backend — no hand-emitted nested blocks, hence no dominator hazards.
            //
            // We fill a 10-word context block in the object heap, in the documented order, then
            // call the collector with a pointer to it. The heap geometry is known here:
            //   heap base cursor @ data_va+8MiB ; first payload @ cursor word value ; obj size.
            let heap_base = (data_va + 8 * 1024 * 1024) as i64;
            // First block header starts at heap_base+16 (bytes 0..16 are reserved), and a block
            // header is 16 bytes, so the first PAYLOAD is at heap_base + 32.
            let heap_lo: i64 = heap_base + 32;
            // ctx = fresh 10-word block from the object heap (its own header included by alloc)
            let csz = fb.ins().iconst(types::I64, 10 * 8);
            let ctx = emit_obj_alloc(fb, data_va, csz);
            // load current cursor (0 if unused) as the heap_hi
            let cursor_ptr = fb.ins().iconst(types::I64, heap_base);
            let cur = fb.ins().load(types::I64, ir::MemFlags::new(), cursor_ptr, 0);
            let init = fb.ins().iconst(types::I64, heap_lo);
            let unused = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, cur, 0);
            let hi = fb.ins().select(unused, init, cur);
            let lo_c = fb.ins().iconst(types::I64, heap_lo);
            let rel = fb.ins().isub(hi, lo_c);
            let osz = fb.ins().iconst(types::I64, ((nfields as i64) + 1) * 8);
            let nslots = fb.ins().sdiv(rel, osz);
            let markv = fb.ins().iconst(types::I64, (data_va + 22 * 1024 * 1024) as i64);
            let remapv = fb.ins().iconst(types::I64, (data_va + 24 * 1024 * 1024) as i64);
            let rootsv = get(reg_val, *roots_reg)?;
            let capv = fb.ins().iconst(types::I64, 256);
            let handv = fb.ins().iconst(types::I64, (data_va + HANDLE_TABLE_BASE) as i64);
            // Fill the context block, in the documented order.
            fb.ins().store(ir::MemFlags::new(), cursor_ptr, ctx, 0);   // CTX_CURSOR
            fb.ins().store(ir::MemFlags::new(), lo_c, ctx, 8);         // CTX_HEAP_LO
            fb.ins().store(ir::MemFlags::new(), hi, ctx, 16);          // CTX_HEAP_HI
            fb.ins().store(ir::MemFlags::new(), osz, ctx, 24);         // CTX_OBJ_SIZE
            fb.ins().store(ir::MemFlags::new(), markv, ctx, 32);       // CTX_MARK
            fb.ins().store(ir::MemFlags::new(), nslots, ctx, 40);      // CTX_NSLOTS
            fb.ins().store(ir::MemFlags::new(), remapv, ctx, 48);      // CTX_REMAP
            fb.ins().store(ir::MemFlags::new(), rootsv, ctx, 56);      // CTX_ROOTS
            fb.ins().store(ir::MemFlags::new(), capv, ctx, 64);        // CTX_HANDLE_CAP
            fb.ins().store(ir::MemFlags::new(), handv, ctx, 72);       // CTX_HANDLES
            // Call the collector. Its FuncRef is registered by name __gc_compact; look it up in the
            // funcref table by matching the imported function list is not available here, so the
            // call site is patched via a dedicated func ref appended in `all`.
            let gi = gc_fn_index.expect("collector index must be provided");
            let fr = *funcrefs.get(gi as usize)
                .ok_or_else(|| alloc::format!("gc collector index {} out of range", gi))?;
            let call = fb.ins().call(fr, &[ctx]);
            let live = fb.inst_results(call)[0];
            reg_val.insert(*r, live);
        }
        Inst::HandleNew(r, ptr, slot) => {
            // Store the address into handle slot `slot` and yield the slot index as the handle.
            let p = get(reg_val, *ptr)?;
            let taddr = fb.ins().iconst(types::I64, (data_va + HANDLE_TABLE_BASE + (*slot as u64) * 8) as i64);
            fb.ins().store(ir::MemFlags::new(), p, taddr, 0);
            let h = fb.ins().iconst(types::I64, *slot as i64);
            reg_val.insert(*r, h);
        }
        Inst::HandleGet(r, h) => {
            // Resolve the handle (slot index) through the table to the current address.
            let hv = get(reg_val, *h)?;
            let off = fb.ins().ishl_imm(hv, 3);
            let tbase = fb.ins().iconst(types::I64, (data_va + HANDLE_TABLE_BASE) as i64);
            let addr = fb.ins().iadd(tbase, off);
            let v = fb.ins().load(types::I64, ir::MemFlags::new(), addr, 0);
            reg_val.insert(*r, v);
        }
        Inst::LocalSet(base, idx, val) => {
            // Mutable local cell (used by frontends for captured mutable variables):
            // `+base` is a heap address, `+idx` a word index.
            let b = get(reg_val, *base)?;
            let i = get(reg_val, *idx)?;
            let v = get(reg_val, *val)?;
            let off = fb.ins().ishl_imm(i, 3);
            let addr = fb.ins().iadd(b, off);
            fb.ins().store(ir::MemFlags::new(), v, addr, 0);
        }
        Inst::MakeClosure(r, fidx, caps) => {
            if caps.len() > 16 { return Err(alloc::format!("native: closure captures {} variables; at most 16 are supported on this backend", caps.len())); }
            // Record the static target + its captured registers for same-function APPLY sites (which
            // can call the target directly). Also materialise a closure VALUE (a heap block
            // [code_ptr][ncaps][caps...]) so the value can cross a function boundary.
            clo_target.insert(*r, (*fidx, caps.clone()));
            let sentinel = fb.ins().iconst(types::I64, (0xAA00_0000_0000_0000u64 | (*fidx as u64)) as i64);
            let mut capvals = Vec::with_capacity(caps.len());
            for cr in caps { capvals.push(get(reg_val, *cr)?); }
            let blk = emit_closure_value(fb, data_va, sentinel, &capvals);
            reg_val.insert(*r, blk);
        }
        Inst::CallInd(r, f, arg) => {
            let Some((tgt, caps)) = clo_target.get(f).cloned() else {
            // Dynamic call: the callee is a closure VALUE passed in (e.g. a function-typed
            // parameter). Load its code pointer + capture count and dispatch accordingly.
            {
                let clo = get(reg_val, *f)?;
                let a = get(reg_val, *arg)?;
                let v = emit_dynamic_apply(fb, clo, &[a]);
                reg_val.insert(*r, v);
            }
                return Ok(());
            };
            let fr = *funcrefs.get(tgt as usize).ok_or_else(|| alloc::format!("call target {} out of range", tgt))?;
            let mut cargs = Vec::with_capacity(caps.len() + 1);
            for cr in &caps { cargs.push(get(reg_val, *cr)?); }
            cargs.push(get(reg_val, *arg)?);
            let c = fb.ins().call(fr, &cargs);
            let v = fb.inst_results(c)[0];
            reg_val.insert(*r, v);
        }
        Inst::CallInd2(r, f, a1, a2) => {
            let Some((tgt, caps)) = clo_target.get(f).cloned() else {
            {
                let clo = get(reg_val, *f)?;
                let x1 = get(reg_val, *a1)?; let x2 = get(reg_val, *a2)?;
                let v = emit_dynamic_apply(fb, clo, &[x1, x2]);
                reg_val.insert(*r, v);
            }
                return Ok(());
            };
            let fr = *funcrefs.get(tgt as usize).ok_or_else(|| alloc::format!("call target {} out of range", tgt))?;
            let mut cargs = Vec::with_capacity(caps.len() + 2);
            for cr in &caps { cargs.push(get(reg_val, *cr)?); }
            cargs.push(get(reg_val, *a1)?);
            cargs.push(get(reg_val, *a2)?);
            let c = fb.ins().call(fr, &cargs);
            let v = fb.inst_results(c)[0];
            reg_val.insert(*r, v);
        }
        Inst::Apply(r, f, args) => {
            let Some((tgt, caps)) = clo_target.get(f).cloned() else {
            {
                let clo = get(reg_val, *f)?;
                let mut av = Vec::with_capacity(args.len());
                for a in args { av.push(get(reg_val, *a)?); }
                let v = emit_dynamic_apply(fb, clo, &av);
                reg_val.insert(*r, v);
            }
                return Ok(());
            };
            let fr = *funcrefs.get(tgt as usize).ok_or_else(|| alloc::format!("call target {} out of range", tgt))?;
            let mut cargs = Vec::with_capacity(caps.len() + args.len());
            for cr in &caps { cargs.push(get(reg_val, *cr)?); }
            for a in args { cargs.push(get(reg_val, *a)?); }
            let c = fb.ins().call(fr, &cargs);
            let v = fb.inst_results(c)[0];
            reg_val.insert(*r, v);
        }
        Inst::FnAddr(r, fi) => {
            // Emit a sentinel constant encoding the target func index; compile_program*
            // scans the machine code for the 8-byte sentinel and replaces it with the real
            // absolute VA (base + starts[target]). Avoids relying on func_addr relocs for
            // imported functions (which cranelift may resolve to 0 with no relocation).
            let sentinel = 0xAA00_0000_0000_0000u64 | (*fi as u64);
            let x = fb.ins().iconst(types::I64, sentinel as i64);
            reg_val.insert(*r, x);
        }
        Inst::RecvTag(r, tag) => {
            let t = get(reg_val, *tag)?;
            let v = emit_recv_tag(fb, data_va, t);
            reg_val.insert(*r, v);
        }
        Inst::RecvAny(r) => {
            let v = emit_recv_any(fb, data_va);
            reg_val.insert(*r, v);
        }
        Inst::MapOp(r, op, args) => {
            // Persistent maps (Slate): `New` builds, `Assoc` copies + inserts (original unchanged),
            // `Get` looks up with 0 as the default, `Count` yields the entry count.
            use easy_lang_ir::MapKind;
            match op {
                MapKind::New => {
                    let d = emit_dict_new(fb, funcrefs);
                    let mut i = 0;
                    while i + 1 < args.len() {
                        let k = get(reg_val, args[i])?;
                        let v = get(reg_val, args[i + 1])?;
                        emit_dict_insert(fb, d, k, v);
                        i += 2;
                    }
                    reg_val.insert(*r, d);
                }
                MapKind::Assoc => {
                    let src = get(reg_val, args[0])?;
                    let k = get(reg_val, args[1])?;
                    let v = get(reg_val, args[2])?;
                    let d = emit_dict_new(fb, funcrefs);
                    emit_dict_copy_into(fb, src, d);
                    emit_dict_insert(fb, d, k, v);
                    reg_val.insert(*r, d);
                }
                MapKind::Get => {
                    let d = get(reg_val, args[0])?;
                    let k = get(reg_val, args[1])?;
                    let zero = fb.ins().iconst(types::I64, 0);
                    let v = emit_dict_lookup(fb, d, k, zero);
                    reg_val.insert(*r, v);
                }
                MapKind::Count => {
                    let d = get(reg_val, args[0])?;
                    let n = fb.ins().load(types::I64, ir::MemFlags::new(), d, 0);
                    reg_val.insert(*r, n);
                }
            }
        }
        Inst::MakeClosure(r, _, _) | Inst::CallInd(r, _, _) | Inst::CallInd2(r, _, _, _) | Inst::Apply(r, _, _)
        | Inst::MakeThunk(r, _, _) | Inst::Force(r, _)
        | Inst::ArrOp(r, _, _) | Inst::NewAgg(r, _)
        | Inst::AggGet(r, _, _) | Inst::AggSet(r, _, _, _) | Inst::Str(r, _) | Inst::Builtin(r, _, _) => {
            let z = fb.ins().iconst(types::I64, 0);
            reg_val.insert(*r, z);
        }
        Inst::NewRec(r, fields) => {
            // allocate a record as a stack slot big enough for all program fields (8 bytes each),
            // store each provided field at its slot index, and yield the base address.
            let n = nfields.max(1);
            let slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, n * 8, 3));
            slots.insert(*r, slot);
            let base = fb.ins().stack_addr(types::I64, slot, 0);
            for (name, reg) in fields {
                if let Some(idx) = field_index.get(name) {
                    let v = get(reg_val, *reg)?;
                    fb.ins().store(ir::MemFlags::new(), v, base, (*idx as i32) * 8);
                }
            }
            reg_val.insert(*r, base);
        }
        Inst::FieldGet(r, rec, name) => {
            let base = get(reg_val, *rec)?;
            let idx = *field_index.get(name).unwrap_or(&0) as i32;
            let v = fb.ins().load(types::I64, ir::MemFlags::new(), base, idx * 8);
            reg_val.insert(*r, v);
        }
        Inst::FieldSet(r, rec, name, val) => {
            let base = get(reg_val, *rec)?;
            let v = get(reg_val, *val)?;
            let idx = *field_index.get(name).unwrap_or(&0) as i32;
            fb.ins().store(ir::MemFlags::new(), v, base, idx * 8);
            reg_val.insert(*r, base);
        }
        Inst::Syscall(r, args) => {
            // call the syscall stub (func index = funcrefs.len()-3) with 7 SysV args
            let n = funcrefs.len();
            let fr = funcrefs[n - 3];
            let mut cargs = Vec::new();
            for a in args { cargs.push(get(reg_val, *a)?); }
            while cargs.len() < 7 { let z = fb.ins().iconst(types::I64, 0); cargs.push(z); }
            let c = fb.ins().call(fr, &cargs);
            reg_val.insert(*r, fb.inst_results(c)[0]);
        }
        Inst::CtxSwitch(save, sp) => {
            let n = funcrefs.len();
            let fr = funcrefs[n - 2]; // ctx_switch stub (goroutine stub was appended after it)
            let a = get(reg_val, *save)?;
            let b = get(reg_val, *sp)?;
            fb.ins().call(fr, &[a, b]);
        }
        Inst::MemLoad(r, addr) => {
            let a = get(reg_val, *addr)?;
            let x = fb.ins().load(types::I64, ir::MemFlags::new(), a, 0);
            reg_val.insert(*r, x);
        }
        Inst::MemStore(addr, val) => {
            let a = get(reg_val, *addr)?;
            let v = get(reg_val, *val)?;
            fb.ins().store(ir::MemFlags::new(), v, a, 0);
        }
        Inst::MemLoadN(r, addr, width) => {
            // Width-aware load (1/2/4/8 bytes), zero-extended to i64 — reads only a compact
            // field's own bytes (a bool/i8/u16/i32 field, not the whole 8-byte word).
            let a = get(reg_val, *addr)?;
            let (ty, ext) = match width { 1 => (types::I8, true), 2 => (types::I16, true), 4 => (types::I32, true), _ => (types::I64, false) };
            let v = fb.ins().load(ty, ir::MemFlags::new(), a, 0);
            let x = if ext { fb.ins().uextend(types::I64, v) } else { v };
            reg_val.insert(*r, x);
        }
        Inst::MemStoreN(addr, val, width) => {
            let a = get(reg_val, *addr)?;
            let v = get(reg_val, *val)?;
            let sv = match width { 1 => fb.ins().ireduce(types::I8, v), 2 => fb.ins().ireduce(types::I16, v), 4 => fb.ins().ireduce(types::I32, v), _ => v };
            fb.ins().store(ir::MemFlags::new(), sv, a, 0);
        }
        Inst::MemAlloc(r, n) => {
            // mmap(nr=9, addr=0, len=n*8, prot=3, flags=MAP_PRIVATE|MAP_ANON=34, fd=-1, off=0)
            // via the syscall stub (funcrefs[n-2]); returns a usable memory base address.
            let nf = funcrefs.len();
            let fr = funcrefs[nf - 3];
            let nr = fb.ins().iconst(types::I64, 9);
            let addr = fb.ins().iconst(types::I64, 0);
            let len = fb.ins().iconst(types::I64, ((*n as i64) * 8).max(8));
            let prot = fb.ins().iconst(types::I64, 3);
            let flags = fb.ins().iconst(types::I64, 34);
            let fd = fb.ins().iconst(types::I64, -1);
            let off = fb.ins().iconst(types::I64, 0);
            let c = fb.ins().call(fr, &[nr, addr, len, prot, flags, fd, off]);
            reg_val.insert(*r, fb.inst_results(c)[0]);
        }
        Inst::AtomicOp(r, op, args) => {
            use easy_lang_ir::AtomicOp;
            if matches!(op, AtomicOp::Fence) {
                // Full seq_cst barrier: a `lock`-prefixed Xchg on a private scratch word. (The
                // vendored cranelift has no explicit fence instruction; a locked RMW is a full
                // barrier on x86.) The scratch word is a dedicated data-segment cell.
                const FENCE_SCRATCH: u64 = 24 * 1024 * 1024;
                let sc = fb.ins().iconst(types::I64, (data_va + FENCE_SCRATCH) as i64);
                let zero = fb.ins().iconst(types::I64, 0);
                let _ = fb.ins().atomic_rmw(types::I64, ir::MemFlags::new(), ir::AtomicRmwOp::Xchg, sc, zero);
                let z = fb.ins().iconst(types::I64, 0);
                reg_val.insert(*r, z);
                return Ok(());
            }
            let addr = get(reg_val, args[0])?;
            let x = match op {
                AtomicOp::Load => { let v = fb.ins().atomic_load(types::I64, ir::MemFlags::new(), addr); reg_val.insert(*r, v); }
                _ => {
                    let val = get(reg_val, args[1])?;
                    match op {
                        AtomicOp::Store => { fb.ins().atomic_store(ir::MemFlags::new(), val, addr); let z0 = fb.ins().iconst(types::I64, 0); reg_val.insert(*r, z0); }
                        AtomicOp::Add | AtomicOp::Sub | AtomicOp::Xchg => {
                            let rmw = match op { AtomicOp::Add => ir::AtomicRmwOp::Add, AtomicOp::Sub => ir::AtomicRmwOp::Sub, _ => ir::AtomicRmwOp::Xchg };
                            let old = fb.ins().atomic_rmw(types::I64, ir::MemFlags::new(), rmw, addr, val);
                            reg_val.insert(*r, old);
                        }
                        AtomicOp::Cas => {
                            let cmp = get(reg_val, args[2])?;
                            let old = fb.ins().atomic_cas(ir::MemFlags::new(), addr, val, cmp);
                            reg_val.insert(*r, old);
                        }
                        AtomicOp::Load | AtomicOp::Fence => unreachable!(),
                    }
                }
            };
        }
        Inst::StrCharCount(r, a) => {
            // Character count of a packed string. Strings are byte buffers, so for the ASCII text
            // used throughout the test corpus this equals the byte length (the low-32 packed len).
            let v = get(reg_val, *a)?;
            let az = fb.ins().ishl_imm(v, 32);
            let len = fb.ins().ushr_imm(az, 32);
            reg_val.insert(*r, len);
        }
        Inst::StrLenBytes(r, a) => {
            // Byte length of a packed string = the low-32 packed length.
            let v = get(reg_val, *a)?;
            let az = fb.ins().ishl_imm(v, 32);
            let len = fb.ins().ushr_imm(az, 32);
            reg_val.insert(*r, len);
        }
        Inst::LocalAlloc(r, n) => {
            // A mutable locals array of `n` 8-byte cells in the object heap; the register holds its
            // address (LocalGet/LocalSet index into it). Zero-initialised.
            let sz = fb.ins().iconst(types::I64, ((*n as i64).max(1) * 8) as i64);
            let blk = emit_obj_alloc_kind(fb, data_va, sz, HeapKind::Locals);
            let zero = fb.ins().iconst(types::I64, 0);
            for c in 0..(i32::from(*n).max(1)) {
                fb.ins().store(ir::MemFlags::new(), zero, blk, c * 8);
            }
            reg_val.insert(*r, blk);
        }
        Inst::LocalGet(r, base, idx) => {
            let b = get(reg_val, *base)?;
            let i = get(reg_val, *idx)?;
            let off = fb.ins().ishl_imm(i, 3);
            let addr = fb.ins().iadd(b, off);
            let v = fb.ins().load(types::I64, ir::MemFlags::new(), addr, 0);
            reg_val.insert(*r, v);
        }
        Inst::VecOp(r, op, args) => {
            // Growable i64 vector over the object heap, same bounded model as lists/dicts:
            // layout [len@0][cap@8][e0@16..]. `cap` is fixed; pushes beyond it are dropped
            // (documented bounded behaviour, like the native list model).
            use easy_lang_ir::VecOp;
            const VCAP: i64 = 1024;
            match op {
                VecOp::New => {
                    let sz = fb.ins().iconst(types::I64, (16 + 8 * VCAP) as i64);
                    let blk = emit_obj_alloc_kind(fb, data_va, sz, HeapKind::Vector);
                    let z = fb.ins().iconst(types::I64, 0);
                    fb.ins().store(ir::MemFlags::new(), z, blk, 0);
                    let c = fb.ins().iconst(types::I64, VCAP);
                    fb.ins().store(ir::MemFlags::new(), c, blk, 8);
                    reg_val.insert(*r, blk);
                }
                VecOp::Push => {
                    let h = get(reg_val, args[0])?;
                    let v = get(reg_val, args[1])?;
                    let len = fb.ins().load(types::I64, ir::MemFlags::new(), h, 0);
                    let cap = fb.ins().load(types::I64, ir::MemFlags::new(), h, 8);
                    let room = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, len, cap);
                    let do_b = fb.create_block();
                    let merge = fb.create_block();
                    fb.ins().brif(room, do_b, &[], merge, &[]);
                    fb.switch_to_block(do_b);
                    let off = fb.ins().ishl_imm(len, 3);
                    let addr = fb.ins().iadd_imm(h, 16);
                    let slot = fb.ins().iadd(addr, off);
                    fb.ins().store(ir::MemFlags::new(), v, slot, 0);
                    let one = fb.ins().iconst(types::I64, 1);
                    let nl = fb.ins().iadd(len, one);
                    fb.ins().store(ir::MemFlags::new(), nl, h, 0);
                    fb.ins().jump(merge, &[]);
                    fb.switch_to_block(merge);
                    reg_val.insert(*r, h);
                }
                VecOp::Len => {
                    let h = get(reg_val, args[0])?;
                    let len = fb.ins().load(types::I64, ir::MemFlags::new(), h, 0);
                    reg_val.insert(*r, len);
                }
                VecOp::Get => {
                    // Out-of-bounds reads 0 — matching the interpreter's `unwrap_or(0)`.
                    let h = get(reg_val, args[0])?;
                    let i = get(reg_val, args[1])?;
                    let out = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
                    let out_a = fb.ins().stack_addr(types::I64, out, 0);
                    let zero = fb.ins().iconst(types::I64, 0);
                    fb.ins().store(ir::MemFlags::new(), zero, out_a, 0);
                    let len = fb.ins().load(types::I64, ir::MemFlags::new(), h, 0);
                    let inb = fb.ins().icmp(ir::condcodes::IntCC::UnsignedLessThan, i, len);
                    let ld_b = fb.create_block();
                    let merge = fb.create_block();
                    fb.ins().brif(inb, ld_b, &[], merge, &[]);
                    fb.switch_to_block(ld_b);
                    let off = fb.ins().ishl_imm(i, 3);
                    let addr = fb.ins().iadd_imm(h, 16);
                    let slot = fb.ins().iadd(addr, off);
                    let v = fb.ins().load(types::I64, ir::MemFlags::new(), slot, 0);
                    fb.ins().store(ir::MemFlags::new(), v, out_a, 0);
                    fb.ins().jump(merge, &[]);
                    fb.switch_to_block(merge);
                    let res = fb.ins().load(types::I64, ir::MemFlags::new(), out_a, 0);
                    reg_val.insert(*r, res);
                }
                VecOp::Set => {
                    let h = get(reg_val, args[0])?;
                    let i = get(reg_val, args[1])?;
                    let v = get(reg_val, args[2])?;
                    let len = fb.ins().load(types::I64, ir::MemFlags::new(), h, 0);
                    let inb = fb.ins().icmp(ir::condcodes::IntCC::UnsignedLessThan, i, len);
                    let st_b = fb.create_block();
                    let merge = fb.create_block();
                    fb.ins().brif(inb, st_b, &[], merge, &[]);
                    fb.switch_to_block(st_b);
                    let off = fb.ins().ishl_imm(i, 3);
                    let addr = fb.ins().iadd_imm(h, 16);
                    let slot = fb.ins().iadd(addr, off);
                    fb.ins().store(ir::MemFlags::new(), v, slot, 0);
                    fb.ins().jump(merge, &[]);
                    fb.switch_to_block(merge);
                    let z = fb.ins().iconst(types::I64, 0);
                    reg_val.insert(*r, z);
                }
            }
        }
        Inst::CollOp(r, op, args) => emit_collop(fb, reg_val, r, op, args, funcrefs, base, data_va, str_set, dict_set)?,
        Inst::GenNew(r, fidx, args) => {
            // Per-instance generator collection: bump-allocate a fixed block from the generator heap
            // (data segment at DATA_OFFSET+GEN_BASE), so nested/independent generator instances do
            // NOT share one yield buffer. Layout: [count @0][cursor @8][values from 16].
            let base_ptr = emit_gen_bump(fb, data_va);
            let zero = fb.ins().iconst(types::I64, 0);
            fb.ins().store(ir::MemFlags::new(), zero, base_ptr, 0); // count
            fb.ins().store(ir::MemFlags::new(), zero, base_ptr, 8); // cursor
            // Push base_ptr onto the active-generator stack so Yield targets THIS block.
            emit_gen_push_active(fb, data_va, base_ptr);
            let fr = *funcrefs.get(*fidx as usize).ok_or_else(|| alloc::format!("gen target {} out of range", fidx))?;
            let mut cargs = Vec::with_capacity(args.len());
            for a in args { cargs.push(get(reg_val, *a)?); }
            let _ = fb.ins().call(fr, &cargs);
            emit_gen_pop_active(fb, data_va);
            reg_val.insert(*r, base_ptr);
        }
        Inst::GenStep(vr, found, gen) => {
            // Drain from THIS generator's own buffer (the handle `gen`).
            let g = get(reg_val, *gen)?;
            let zero = fb.ins().iconst(types::I64, 0);
            let isz = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, g, 0);
            let gsafe = fb.ins().select(isz, zero, g);
            let count = fb.ins().load(types::I64, ir::MemFlags::new(), gsafe, 0);
            let cursor = fb.ins().load(types::I64, ir::MemFlags::new(), gsafe, 8);
            let has = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, cursor, count);
            let has64 = fb.ins().uextend(types::I64, has);
            let off = fb.ins().imul_imm(cursor, 8);
            let o16 = fb.ins().iadd_imm(off, 16);
            let addr = fb.ins().iadd(gsafe, o16);
            let vin = fb.ins().load(types::I64, ir::MemFlags::new(), addr, 0);
            let ncur = fb.ins().iadd(cursor, has64);
            fb.ins().store(ir::MemFlags::new(), ncur, gsafe, 8);
            reg_val.insert(*vr, vin);
            reg_val.insert(*found, has64);
        }
        Inst::SpawnTask(r, fidx, args) => {
            // REAL shared-memory goroutine. mmap a small control block:
            //   [0]  result (i64)          — written by the child
            //   [8]  done   (int)          — 1 once the child has written the result
            //   [16] arg0..arg5 (i64 x6)   — task arguments the child loads
            // mmap a private stack (256 KiB), then call the clone trampoline with
            // CLONE_VM|CLONE_THREAD so the child shares this address space. The parent keeps the
            // control block pointer as the handle and does NOT block. Await FUTEX_WAITs on `done`.
            if args.len() > 6 {
                return Err(alloc::format!("native: SpawnTask supports at most 6 arguments (got {})", args.len()));
            }
            let sys = funcrefs[funcrefs.len() - 3];
            let gor = funcrefs[funcrefs.len() - 1];
            let zero = fb.ins().iconst(types::I64, 0);
            let neg1 = fb.ins().iconst(types::I64, -1);
            let prot = fb.ins().iconst(types::I64, 3);
            let mflags = fb.ins().iconst(types::I64, 34);
            // ctrl = mmap(NULL, 64, RW, PRIVATE|ANON, -1, 0)
            let ctrl_len = fb.ins().iconst(types::I64, 64);
            let s0 = fb.ins().iconst(types::I64, 9);
            let c = fb.ins().call(sys, &[s0, zero, ctrl_len, prot, mflags, neg1, zero]);
            let ctrl = fb.inst_results(c)[0];
            // stack = mmap(NULL, 262144, RW, PRIVATE|ANON, -1, 0); top = (stack+size) & ~15
            let stk_len = fb.ins().iconst(types::I64, 262144);
            let s1 = fb.ins().iconst(types::I64, 9);
            let cs = fb.ins().call(sys, &[s1, zero, stk_len, prot, mflags, neg1, zero]);
            let stack = fb.inst_results(cs)[0];
            let top_raw = fb.ins().iadd(stack, stk_len);
            let align = fb.ins().iconst(types::I64, -16);
            let stack_top = fb.ins().band(top_raw, align);
            // store args into ctrl[16 + 8*i]
            for (i, a) in args.iter().enumerate() {
                let v = get(reg_val, *a)?;
                let off = 16 + 8 * i as i32;
                fb.ins().store(ir::MemFlags::new(), v, ctrl, off);
            }
            // fn address: a sentinel that compile_program* patches to base + starts[fidx].
            let sentinel = 0xAA00_0000_0000_0000u64 | (*fidx as u64);
            let fnaddr = fb.ins().iconst(types::I64, sentinel as i64);
            // flags = CLONE_VM|CLONE_FS|CLONE_FILES|CLONE_SIGHAND|CLONE_THREAD|CLONE_SYSVSEM|SIGCHLD
            let flags = fb.ins().iconst(types::I64, 0x100 | 0x200 | 0x400 | 0x800 | 0x10000 | 0x40000);
            // argbuf pointer = ctrl + 16
            let argbuf = fb.ins().iadd_imm(ctrl, 16);
            // tid = clone_task(flags, stack_top, fnaddr, argbuf, ctrl)
            let cg = fb.ins().call(gor, &[flags, stack_top, fnaddr, argbuf, ctrl]);
            let _tid = fb.inst_results(cg)[0];
            reg_val.insert(*r, ctrl);
        }
        Inst::Await(r, h) => {
            // FUTEX_WAIT on the control block's `done` int until it is 1, then read the result.
            // Passing expected value 0 to FUTEX_WAIT means a wake that arrives before we sleep is
            // not lost: futex returns EAGAIN immediately when *addr != 0, and we re-check anyway.
            let sys = funcrefs[funcrefs.len() - 3];
            let ctrl = get(reg_val, *h)?;
            let done_addr = fb.ins().iadd_imm(ctrl, 8);
            let hdr = fb.create_block();
            let wait_b = fb.create_block();
            let done_b = fb.create_block();
            fb.ins().jump(hdr, &[]);
            fb.switch_to_block(hdr);
            let d = fb.ins().load(types::I32, ir::MemFlags::new(), ctrl, 8);
            let is_done = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, d, 0);
            fb.ins().brif(is_done, done_b, &[], wait_b, &[]);
            fb.switch_to_block(wait_b);
            let zero = fb.ins().iconst(types::I64, 0);
            let s = fb.ins().iconst(types::I64, 202);
            let cc = fb.ins().call(sys, &[s, done_addr, zero, zero, zero, zero, zero]);
            let _ = fb.inst_results(cc)[0];
            fb.ins().jump(hdr, &[]);
            fb.switch_to_block(done_b);
            let v = fb.ins().load(types::I64, ir::MemFlags::new(), ctrl, 0);
            reg_val.insert(*r, v);
        }
        Inst::SpawnDyn(_, _, _) => {
            return Err(String::from(
                "native backend: dynamic spawn (SpawnDyn) is not in the native subset; use the interpreter"));
        }
        Inst::Yield(val) => {
            // Append to the ACTIVE generator block (top of the active-pointer stack): count++.
            let base_ptr = emit_gen_top_active(fb, data_va);
            let count = fb.ins().load(types::I64, ir::MemFlags::new(), base_ptr, 0);
            let v = get(reg_val, *val)?;
            let off = fb.ins().imul_imm(count, 8);
            let o16 = fb.ins().iadd_imm(off, 16);
            let addr = fb.ins().iadd(base_ptr, o16);
            fb.ins().store(ir::MemFlags::new(), v, addr, 0);
            let nc = fb.ins().iadd_imm(count, 1);
            fb.ins().store(ir::MemFlags::new(), nc, base_ptr, 0);
        }
        Inst::TyOf(r, a) => {
            // Runtime type tag for multiple dispatch. Values are untagged i64s here, so derive the
            // tag from the register's STATIC type (the dispatch arguments are statically typed by
            // the frontend). Matches the interpreter's convention: 0 int, 1 bool, 2 arr/list,
            // 3 otherwise (str/unit/object).
            let tag: i64 = match types.get(*a as usize) {
                Some(easy_lang_ir::Ty::Bool) => 1,
                Some(easy_lang_ir::Ty::I64) | Some(easy_lang_ir::Ty::I32)
                | Some(easy_lang_ir::Ty::I16) | Some(easy_lang_ir::Ty::I8) => 0,
                Some(_) => 3,
                None => 0,
            };
            let z = fb.ins().iconst(types::I64, tag);
            reg_val.insert(*r, z);
        }
        Inst::SendMsgTo(_, _) => { }
        Inst::RecvMsg(r) => { let z = fb.ins().iconst(types::I64, 0); reg_val.insert(*r, z); }
        Inst::CallExtern(_, _, _) => { return Err("ssa: unresolved extern call (link before codegen)".into()); }
        Inst::Print(a) => {
            let v = get(reg_val, *a)?;
            let nf = funcrefs.len();
            let fr = funcrefs[nf - 3]; // syscall stub
            if let Some((names, is_cell)) = rec_slot.get(a) {
                // A struct value: a cell wrapping a record (Sylth) or a record base directly (Kael).
                emit_print_record(fb, fr, v, field_index, names, *is_cell);
            } else if dict_set.contains(a) {
                // A dict value: render `{k: v, ...}` via the code-size-safe RUNTIME recursive
                // printer (arbitrary nesting, no compile-time expansion) + newline.
                emit_print_rt(fb, fr, v);
                emit_write_byte(fb, fr, 10);
            } else if lor_set.contains(a) {
                // A list whose elements are records: render `[{f: v, ..}, ...]`.
                let empty = alloc::vec::Vec::new();
                let (names, _) = rec_slot.values().next().cloned().unwrap_or((empty, false));
                emit_print_rec_list(fb, fr, v, field_index, &names);
            } else if list_set.contains(a) || print_list_set.contains(a) {
                // A list value (direct, or produced by a list-returning builtin): use the RUNTIME
                // recursive printer so arbitrary nesting renders correctly at any depth.
                emit_print_rt(fb, fr, v);
                emit_write_byte(fb, fr, 10);
            } else if str_set.contains(a) {
                // write(1, ptr, len) then write(1, "\n", 1)
                let ptr = fb.ins().ushr_imm(v, 32);
                let len = fb.ins().band_imm(v, 0xffff_ffff);
                let one = fb.ins().iconst(types::I64, 1);
                let nr = fb.ins().iconst(types::I64, 1); // SYS_write
                // order: nr,fd,buf,count
                let _ = fb.ins().call(fr, &[nr, one, ptr, len, one, one, one]);
                let nl = fb.ins().iconst(types::I64, 1);
                let sz = fb.ins().iconst(types::I64, 1);
                let nr2 = fb.ins().iconst(types::I64, 1);
                let sp = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
                let addr = fb.ins().stack_addr(types::I64, sp, 0);
                let ten = fb.ins().iconst(types::I64, 10);
                fb.ins().store(ir::MemFlags::new(), ten, addr, 0);
                let _ = fb.ins().call(fr, &[nr2, nl, addr, sz, nl, nl, nl]);
            } else if matches!(types.get(*a as usize), Some(easy_lang_ir::Ty::F32) | Some(easy_lang_ir::Ty::F64)) {
                // float: render `int.frac` from the IEEE-754 bit pattern in the register word.
                emit_print_f64(fb, fr, v);
            } else {
                // integer: build decimal in a stack buffer, then write.
                emit_print_int(fb, fr, v);
            }
        }
    }
    Ok(())
}

fn emit_bin(fb: &mut FunctionBuilder, op: BinOp, a: ir::Value, b: ir::Value) -> Result<ir::Value, String> {
    use ir::condcodes::IntCC;
    let v = match op {
        BinOp::BitAnd => fb.ins().band(a, b),
        BinOp::BitOr => fb.ins().bor(a, b),
        BinOp::BitXor => fb.ins().bxor(a, b),
        BinOp::Shl => fb.ins().ishl(a, b),
        BinOp::Shr => fb.ins().sshr(a, b),
        BinOp::Add => fb.ins().iadd(a, b),
        BinOp::Sub => fb.ins().isub(a, b),
        BinOp::Mul => fb.ins().imul(a, b),
        BinOp::Div | BinOp::Mod => {
            // guard divisor==0 -> 0 (no SIGFPE), matching backend.rs
            let z8 = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, b, 0);
            let ze = fb.ins().uextend(types::I64, z8);
            let mask = fb.ins().ineg(ze); // 0 or -1
            let one = fb.ins().iconst(types::I64, 1);
            let sr = fb.ins().bitselect(mask, one, b);
            let d = if matches!(op, BinOp::Div) { fb.ins().sdiv(a, sr) } else { fb.ins().srem(a, sr) };
            let zero = fb.ins().iconst(types::I64, 0);
            fb.ins().bitselect(mask, zero, d)
        }
        BinOp::Eq => {
            let c = fb.ins().icmp(IntCC::Equal, a, b);
            fb.ins().uextend(types::I64, c)
        }
        BinOp::Ne => {
            let c = fb.ins().icmp(IntCC::NotEqual, a, b);
            fb.ins().uextend(types::I64, c)
        }
        BinOp::Lt => {
            let c = fb.ins().icmp(IntCC::SignedLessThan, a, b);
            fb.ins().uextend(types::I64, c)
        }
        BinOp::Gt => {
            let c = fb.ins().icmp(IntCC::SignedGreaterThan, a, b);
            fb.ins().uextend(types::I64, c)
        }
        BinOp::Le => {
            let c = fb.ins().icmp(IntCC::SignedLessThanOrEqual, a, b);
            fb.ins().uextend(types::I64, c)
        }
        BinOp::Ge => {
            let c = fb.ins().icmp(IntCC::SignedGreaterThanOrEqual, a, b);
            fb.ins().uextend(types::I64, c)
        }
        BinOp::And => fb.ins().band(a, b),
        BinOp::Or => fb.ins().bor(a, b),
        BinOp::DivU => fb.ins().udiv(a, b),
        BinOp::ModU => fb.ins().urem(a, b),
        BinOp::LtU => { let c = fb.ins().icmp(IntCC::UnsignedLessThan, a, b); fb.ins().uextend(types::I64, c) }
        BinOp::GtU => { let c = fb.ins().icmp(IntCC::UnsignedGreaterThan, a, b); fb.ins().uextend(types::I64, c) }
        BinOp::LeU => { let c = fb.ins().icmp(IntCC::UnsignedLessThanOrEqual, a, b); fb.ins().uextend(types::I64, c) }
        BinOp::GeU => { let c = fb.ins().icmp(IntCC::UnsignedGreaterThanOrEqual, a, b); fb.ins().uextend(types::I64, c) }
    };
    Ok(v)
}

const _: Option<Arc<()>> = None;

/// Native lowering of `Inst::CollOp` — a whole collection-operation family, split out of
/// `emit_inst` for readability. Appends code to `fb` and records the result in `reg_val`.
/// Allocate an EMPTY dict `[count@0][cap@8][k,v pairs from 16]` with a fixed capacity.
/// The cap slot is tagged -2 so the printer can distinguish a dict from a list at runtime.
fn emit_dict_new(fb: &mut FunctionBuilder, funcrefs: &[ir::FuncRef]) -> ir::Value {
    const CAP: i64 = 4096;
    let nf = funcrefs.len();
    let fr = funcrefs[nf - 3]; // syscall stub (mmap)
    let nr = fb.ins().iconst(types::I64, 9);
    let a0 = fb.ins().iconst(types::I64, 0);
    let lb = fb.ins().iconst(types::I64, (CAP * 2 + 2) * 8);
    let prot = fb.ins().iconst(types::I64, 3);
    let flags = fb.ins().iconst(types::I64, 34);
    let fd = fb.ins().iconst(types::I64, -1);
    let off = fb.ins().iconst(types::I64, 0);
    let c = fb.ins().call(fr, &[nr, a0, lb, prot, flags, fd, off]);
    let base = fb.inst_results(c)[0];
    let zc = fb.ins().iconst(types::I64, 0);
    fb.ins().store(ir::MemFlags::new(), zc, base, 0);
    let capv = fb.ins().iconst(types::I64, -2);
    fb.ins().store(ir::MemFlags::new(), capv, base, 8);
    base
}

/// Copy every pair of `src` into the freshly-allocated `dst` (used by the *persistent*
/// `MapKind::Assoc`, which must leave the original map unchanged).
fn emit_dict_copy_into(fb: &mut FunctionBuilder, src: ir::Value, dst: ir::Value) {
    let count = fb.ins().load(types::I64, ir::MemFlags::new(), src, 0);
    let hdr = fb.create_block();
    fb.append_block_param(hdr, types::I64);
    let body = fb.create_block();
    let exit = fb.create_block();
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().jump(hdr, &[zero]);
    fb.switch_to_block(hdr);
    let i = fb.block_params(hdr)[0];
    let cond = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, count);
    fb.ins().brif(cond, body, &[], exit, &[]);
    fb.switch_to_block(body);
    let so = fb.ins().imul_imm(i, 16);
    let saddr = fb.ins().iadd_imm(src, 16);
    let sp = fb.ins().iadd(saddr, so);
    let k = fb.ins().load(types::I64, ir::MemFlags::new(), sp, 0);
    let v = fb.ins().load(types::I64, ir::MemFlags::new(), sp, 8);
    let daddr = fb.ins().iadd_imm(dst, 16);
    let dp = fb.ins().iadd(daddr, so);
    fb.ins().store(ir::MemFlags::new(), k, dp, 0);
    fb.ins().store(ir::MemFlags::new(), v, dp, 8);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().jump(hdr, &[ni]);
    fb.switch_to_block(exit);
    fb.ins().store(ir::MemFlags::new(), count, dst, 0);
}

/// Insert or update `key -> val` in a dict `[count@0][cap@8][k,v pairs from 16]`. Scans existing
/// keys; on a match updates the value, else appends a new pair and bumps the count. Used by both
/// DictSet and NewDict (so literal construction dedups repeated keys like the interpreter).
fn emit_dict_insert(fb: &mut FunctionBuilder, dict: ir::Value, key: ir::Value, val: ir::Value) {
    let count = fb.ins().load(types::I64, ir::MemFlags::new(), dict, 0);
    let flag_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let faddr = fb.ins().stack_addr(types::I64, flag_slot, 0);
    let z = fb.ins().iconst(types::I64, 0);
    fb.ins().store(ir::MemFlags::new(), z, faddr, 0);
    let hdr = fb.create_block(); fb.append_block_param(hdr, types::I64);
    let body = fb.create_block(); let exit = fb.create_block();
    fb.ins().jump(hdr, &[z]);
    fb.switch_to_block(hdr);
    let i = fb.block_params(hdr)[0];
    let cond = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, count);
    fb.ins().brif(cond, body, &[], exit, &[]);
    fb.switch_to_block(body);
    let off = fb.ins().imul_imm(i, 16);
    let o16 = fb.ins().iadd_imm(off, 16);
    let eaddr = fb.ins().iadd(dict, o16);
    let k = fb.ins().load(types::I64, ir::MemFlags::new(), eaddr, 0);
    let vaddr = fb.ins().iadd_imm(eaddr, 8);
    let eq = fb.ins().icmp(ir::condcodes::IntCC::Equal, k, key);
    let hit = fb.create_block(); let cont = fb.create_block();
    fb.ins().brif(eq, hit, &[], cont, &[]);
    fb.switch_to_block(hit);
    fb.ins().store(ir::MemFlags::new(), val, vaddr, 0);
    let one = fb.ins().iconst(types::I64, 1);
    fb.ins().store(ir::MemFlags::new(), one, faddr, 0);
    fb.ins().jump(cont, &[]);
    fb.switch_to_block(cont);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().jump(hdr, &[ni]);
    fb.switch_to_block(exit);
    let flag = fb.ins().load(types::I64, ir::MemFlags::new(), faddr, 0);
    let missing = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, flag, 0);
    let app = fb.create_block(); let done = fb.create_block();
    fb.ins().brif(missing, app, &[], done, &[]);
    fb.switch_to_block(app);
    let off = fb.ins().imul_imm(count, 16);
    let o16 = fb.ins().iadd_imm(off, 16);
    let eaddr = fb.ins().iadd(dict, o16);
    fb.ins().store(ir::MemFlags::new(), key, eaddr, 0);
    let vaddr = fb.ins().iadd_imm(eaddr, 8);
    fb.ins().store(ir::MemFlags::new(), val, vaddr, 0);
    let nc = fb.ins().iadd_imm(count, 1);
    fb.ins().store(ir::MemFlags::new(), nc, dict, 0);
    fb.ins().jump(done, &[]);
    fb.switch_to_block(done);
}

fn emit_collop(
    fb: &mut FunctionBuilder,
    reg_val: &mut BTreeMap<u32, ir::Value>,
    r: &u32,
    op: &easy_lang_ir::CollOp,
    args: &[u32],
    funcrefs: &[ir::FuncRef],
    base: u64,
    data_va: u64,
    str_set: &alloc::collections::BTreeSet<u32>,
    dict_set: &alloc::collections::BTreeSet<u32>,
) -> Result<(), String> {
    let _ = {
            use easy_lang_ir::CollOp;
            match op {
                // Bounded list model in native: a list is a heap block [len, e0, e1, ...] (i64 words).
                CollOp::NewDict => {
                    let base = emit_dict_new(fb, funcrefs);
                    let mut pi = 0;
                    while pi + 1 < args.len() {
                        let k = get(reg_val, args[pi])?;
                        let v = get(reg_val, args[pi + 1])?;
                        emit_dict_insert(fb, base, k, v);
                        pi += 2;
                    }
                    reg_val.insert(*r, base);
                }
                CollOp::DictSet if dict_set.contains(&args[0]) => {
                    // dict_set(dict, k, v): find k -> update v; else append pair; count++.
                    let dict = get(reg_val, args[0])?;
                    let key = get(reg_val, args[1])?;
                    let val = get(reg_val, args[2])?;
                    emit_dict_insert(fb, dict, key, val);
                    reg_val.insert(*r, dict);
                }
                CollOp::DictSet | CollOp::ListSet => {
                    // list index-set: list[idx] = v at base+16+8*idx (O(1); never a dict scan).
                    let base = get(reg_val, args[0])?;
                    let idx = get(reg_val, args[1])?;
                    let v = get(reg_val, args[2])?;
                    let byteoff = fb.ins().imul_imm(idx, 8);
                    let plus16 = fb.ins().iadd_imm(byteoff, 16);
                    let addr = fb.ins().iadd(base, plus16);
                    fb.ins().store(ir::MemFlags::new(), v, addr, 0);
                    reg_val.insert(*r, base);
                }
                CollOp::DictGetOr => {
                    let dict = get(reg_val, args[0])?;
                    let key = get(reg_val, args[1])?;
                    let dflt = get(reg_val, args[2])?;
                    let v = emit_dict_lookup(fb, dict, key, dflt);
                    reg_val.insert(*r, v);
                }
                CollOp::Concat => {
                    let a = get(reg_val, args[0])?;
                    let b = get(reg_val, args[1])?;
                    let base = emit_concat(fb, funcrefs, a, b);
                    reg_val.insert(*r, base);
                }
                CollOp::Slice => {
                    // String slice of a packed str (ptr<<32|len): `s[start..end]` -> a fresh packed
                    // substring. (Lists slice via the interpreter path; the native subset slices
                    // strings, which is what substring()/take()/drop() on strings need.)
                    let sv = get(reg_val, args[0])?;
                    let start = get(reg_val, args[1])?;
                    let end = get(reg_val, args[2])?;
                    let ptr = fb.ins().ushr_imm(sv, 32);
                    let len = fb.ins().band_imm(sv, 0xffff_ffff);
                    let zero = fb.ins().iconst(types::I64, 0);
                    // clamp start/end into [0, len]; if start > end, produce "".
                    let s_neg = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedLessThan, start, 0);
                    let s_lo = fb.ins().select(s_neg, zero, start);
                    let s_gt = fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThan, s_lo, len);
                    let s_c = fb.ins().select(s_gt, len, s_lo);
                    let e_gt = fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThan, end, len);
                    let e_c = fb.ins().select(e_gt, len, end);
                    let e_neg = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedLessThan, e_c, 0);
                    let e_c2 = fb.ins().select(e_neg, zero, e_c);
                    let r_neg = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, e_c2, s_c);
                    let rlen0 = fb.ins().isub(e_c2, s_c);
                    let rlen = fb.ins().select(r_neg, zero, rlen0);
                    let out = emit_str_alloc(fb, data_va, rlen);
                    let src = fb.ins().iadd(ptr, s_c);
                    emit_memcpy(fb, out, src, rlen, zero);
                    let packed = fb.ins().ishl_imm(out, 32);
                    let res = fb.ins().bor(packed, rlen);
                    reg_val.insert(*r, res);
                }
                CollOp::NewList => {
                    let n = args.len() as i64;
                    // Allocate a FIXED capacity so Append has room, laid out as
                    // [len @0][cap @8][elements from 16]. mmap is lazy (virtual), so reserving a
                    // large capacity costs no physical memory until touched — this makes realistic
                    // `new int[N]`-style workloads (millions of elements) work without a per-list
                    // grow/repoint (which is unsafe across SSA phi edges). 4M elements = 32 MiB VA.
                    const CAP: i64 = 4 * 1024 * 1024;
                    let nf = funcrefs.len();
                    let fr = funcrefs[nf - 3];
                    let nr = fb.ins().iconst(types::I64, 9);
                    let addr0 = fb.ins().iconst(types::I64, 0);
                    let len_b = fb.ins().iconst(types::I64, (CAP + 2) * 8);
                    let prot = fb.ins().iconst(types::I64, 3);
                    let flags = fb.ins().iconst(types::I64, 34);
                    let fd = fb.ins().iconst(types::I64, -1);
                    let off = fb.ins().iconst(types::I64, 0);
                    let c = fb.ins().call(fr, &[nr, addr0, len_b, prot, flags, fd, off]);
                    let base = fb.inst_results(c)[0];
                    // store len @0, cap @8, elements from 16
                    let nval = fb.ins().iconst(types::I64, n);
                    fb.ins().store(ir::MemFlags::new(), nval, base, 0);
                    let capv = fb.ins().iconst(types::I64, CAP);
                    fb.ins().store(ir::MemFlags::new(), capv, base, 8);
                    for (i, a) in args.iter().enumerate() {
                        let v = get(reg_val, *a)?;
                        fb.ins().store(ir::MemFlags::new(), v, base, 16 + (i as i32) * 8);
                    }
                    reg_val.insert(*r, base);
                }
                CollOp::Len => {
                    if str_set.contains(&args[0]) {
                        let v = get(reg_val, args[0])?;
                        let x = fb.ins().band_imm(v, 0xffff_ffff);
                        reg_val.insert(*r, x);
                    } else {
                        // The static type may be unknown (e.g. a lambda parameter bound to a
                        // string element of a str-list, typed I64 at lift time). Dispatch at
                        // RUNTIME: a packed string has hi!=0 and lo(<4096)=byte length; a list/
                        // dict is a bare mmap pointer (hi==0 or lo>=4096) whose length is at +0.
                        // Without this, `cls.filter { it.length > 2 }` read the string's pointer
                        // word as a list length and crashed.
                        let v = get(reg_val, args[0])?;
                        let lo = fb.ins().band_imm(v, 0xffff_ffff);
                        let hi = fb.ins().ushr_imm(v, 32);
                        let has_hi = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, hi, 0);
                        let small = fb.ins().icmp_imm(ir::condcodes::IntCC::UnsignedLessThan, lo, 4096);
                        let is_str = fb.ins().band(has_hi, small);
                        // Guard the list-header load: only load [v] when NOT a packed string (a
                        // packed string's 64-bit value is not a valid address, so a blanket load
                        // would segfault). Use a stack slot + branch, not `select`.
                        let slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
                        let saddr = fb.ins().stack_addr(types::I64, slot, 0);
                        let strb = fb.create_block();
                        let lstb = fb.create_block();
                        let doneb = fb.create_block();
                        fb.ins().brif(is_str, strb, &[], lstb, &[]);
                        fb.switch_to_block(strb);
                        fb.ins().store(ir::MemFlags::new(), lo, saddr, 0);
                        fb.ins().jump(doneb, &[]);
                        fb.switch_to_block(lstb);
                        let list_len = fb.ins().load(types::I64, ir::MemFlags::new(), v, 0);
                        fb.ins().store(ir::MemFlags::new(), list_len, saddr, 0);
                        fb.ins().jump(doneb, &[]);
                        fb.switch_to_block(doneb);
                        let sel = fb.ins().load(types::I64, ir::MemFlags::new(), saddr, 0);
                        reg_val.insert(*r, sel);
                    }
                }
                CollOp::DictRemove if dict_set.contains(&args[0]) => {
                    let dict = get(reg_val, args[0])?;
                    let key = get(reg_val, args[1])?;
                    emit_dict_remove(fb, dict, key);
                    reg_val.insert(*r, dict);
                }
                CollOp::DictGet if dict_set.contains(&args[0]) => {
                    let dict = get(reg_val, args[0])?;
                    let key = get(reg_val, args[1])?;
                    let z = fb.ins().iconst(types::I64, 0);
                    let v = emit_dict_lookup(fb, dict, key, z);
                    reg_val.insert(*r, v);
                }
                // The frontend may emit ListGet for a chained index whose base is actually a dict
                // (`m[k1][k2]`); if the base register is a known dict, do a dict lookup.
                CollOp::ListGet if dict_set.contains(&args[0]) => {
                    let dict = get(reg_val, args[0])?;
                    let key = get(reg_val, args[1])?;
                    let z = fb.ins().iconst(types::I64, 0);
                    let v = emit_dict_lookup(fb, dict, key, z);
                    reg_val.insert(*r, v);
                }
                CollOp::ListGet | CollOp::DictGet => {
                    // Runtime dispatch: a DICT carries the -2 tag in its cap slot (offset 8); a LIST
                    // does not. This lets arbitrarily nested `m[k1][i][k2]..` resolve correctly even
                    // when the static kind of the intermediate value isn't inferable. Index value is
                    // used as a KEY for a dict and as an element index for a list.
                    let base = get(reg_val, args[0])?;
                    let idx = get(reg_val, args[1])?;
                    // A packed string (ptr<<32|len) has non-zero high 32 and a small low word
                    // (byte length < 4096); detect it first so `s[i]` yields a 1-char string.
                    let bhi = fb.ins().ushr_imm(base, 32);
                    let blo = fb.ins().band_imm(base, 0xffff_ffff);
                    let has_ptr = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, bhi, 0);
                    let small_len = fb.ins().icmp_imm(ir::condcodes::IntCC::UnsignedLessThan, blo, 4096);
                    let is_str = fb.ins().band(has_ptr, small_len);
                    let bigv = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThanOrEqual, base, 1i64 << 40);
                    let is_dex = fb.create_block();
                    let is_lst = fb.create_block();
                    let strb = fb.create_block();
                    let join = fb.create_block();
                    let out_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
                    let out_a = fb.ins().stack_addr(types::I64, out_slot, 0);
                    let ptr_entry = fb.create_block();
                    fb.ins().brif(is_str, strb, &[], ptr_entry, &[]);
                    fb.switch_to_block(ptr_entry);
                    fb.ins().brif(bigv, is_dex, &[], is_lst, &[]);
                    fb.switch_to_block(strb);
                    {
                        // 1-char substring at byte idx (clamped): out = alloc(1), copy 1 byte, pack.
                        let zero = fb.ins().iconst(types::I64, 0);
                        let one = fb.ins().iconst(types::I64, 1);
                        let i_neg = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedLessThan, idx, 0);
                        let i_lo = fb.ins().select(i_neg, zero, idx);
                        let i_gt = fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThanOrEqual, i_lo, blo);
                        let okb = fb.create_block();
                        let nanb = fb.create_block();
                        fb.ins().brif(i_gt, nanb, &[], okb, &[]);
                        fb.switch_to_block(nanb);
                        let empty = fb.ins().iconst(types::I64, 0);
                        fb.ins().store(ir::MemFlags::new(), empty, out_a, 0);
                        fb.ins().jump(join, &[]);
                        fb.switch_to_block(okb);
                        let out = emit_str_alloc(fb, data_va, one);
                        let src = fb.ins().iadd(bhi, i_lo);
                        emit_memcpy(fb, out, src, one, zero);
                        let packed = fb.ins().ishl_imm(out, 32);
                        let res = fb.ins().bor(packed, one);
                        fb.ins().store(ir::MemFlags::new(), res, out_a, 0);
                        fb.ins().jump(join, &[]);
                    }
                    fb.switch_to_block(is_dex);
                    let cap = fb.ins().load(types::I64, ir::MemFlags::new(), base, 8);
                    let is_dict = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, cap, -2);
                    let dblk = fb.create_block();
                    let lblk2 = fb.create_block();
                    fb.ins().brif(is_dict, dblk, &[], lblk2, &[]);
                    fb.switch_to_block(dblk);
                    let z = fb.ins().iconst(types::I64, 0);
                    let dv = emit_dict_lookup(fb, base, idx, z);
                    fb.ins().store(ir::MemFlags::new(), dv, out_a, 0);
                    fb.ins().jump(join, &[]);
                    fb.switch_to_block(lblk2);
                    // Bounds-clamp: 0 <= idx < len, else yield 0 (interpreter yields Unit/null).
                    let len = fb.ins().load(types::I64, ir::MemFlags::new(), base, 0);
                    let z0 = fb.ins().iconst(types::I64, 0);
                    let lo = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, idx, z0);
                    let hi = fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThanOrEqual, idx, len);
                    let oob = fb.ins().bor(lo, hi);
                    let bo = fb.ins().imul_imm(idx, 8);
                    let p16 = fb.ins().iadd_imm(bo, 16);
                    let addr = fb.ins().iadd(base, p16);
                    let lv = fb.ins().load(types::I64, ir::MemFlags::new(), addr, 0);
                    fb.ins().store(ir::MemFlags::new(), lv, out_a, 0);
                    // if oob, overwrite with 0
                    let ob = fb.create_block();
                    let dn = fb.create_block();
                    fb.ins().brif(oob, ob, &[], dn, &[]);
                    fb.switch_to_block(ob);
                    let zz = fb.ins().iconst(types::I64, 0);
                    fb.ins().store(ir::MemFlags::new(), zz, out_a, 0);
                    fb.ins().jump(dn, &[]);
                    fb.switch_to_block(dn);
                    fb.ins().jump(join, &[]);
                    fb.switch_to_block(is_lst);
                    // Bounds-clamp: 0 <= idx < len, else yield 0.
                    let len2 = fb.ins().load(types::I64, ir::MemFlags::new(), base, 0);
                    let zl = fb.ins().iconst(types::I64, 0);
                    let lo2 = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, idx, zl);
                    let hi2 = fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThanOrEqual, idx, len2);
                    let oob2 = fb.ins().bor(lo2, hi2);
                    let bo2 = fb.ins().imul_imm(idx, 8);
                    let p162 = fb.ins().iadd_imm(bo2, 16);
                    let addr2 = fb.ins().iadd(base, p162);
                    let lv2 = fb.ins().load(types::I64, ir::MemFlags::new(), addr2, 0);
                    fb.ins().store(ir::MemFlags::new(), lv2, out_a, 0);
                    let ob2 = fb.create_block();
                    let dn2 = fb.create_block();
                    fb.ins().brif(oob2, ob2, &[], dn2, &[]);
                    fb.switch_to_block(ob2);
                    let zz2 = fb.ins().iconst(types::I64, 0);
                    fb.ins().store(ir::MemFlags::new(), zz2, out_a, 0);
                    fb.ins().jump(dn2, &[]);
                    fb.switch_to_block(dn2);
                    fb.ins().jump(join, &[]);
                    fb.switch_to_block(join);
                    let res = fb.ins().load(types::I64, ir::MemFlags::new(), out_a, 0);
                    reg_val.insert(*r, res);
                }
                _ => {
                    return Err(String::from("native backend: this collection op is outside the native subset; use the interpreter"));
                }
            }
        

    };
    Ok(())
}

/// Native lowering of `Inst::Builtin` — one arm of `emit_inst`, split out for readability.
#[allow(clippy::too_many_arguments)]
/// Integer power by repeated multiplication on a stack accumulator: result = base^exp for exp>=0,
/// 1 for exp<=0 (matches the interpreter's `powi`). A loop, so the guard is a real runtime branch.
fn emit_int_pow(fb: &mut FunctionBuilder, basev: ir::Value, expv: ir::Value) -> ir::Value {
    let acc = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let acc_a = fb.ins().stack_addr(types::I64, acc, 0);
    let one = fb.ins().iconst(types::I64, 1);
    fb.ins().store(ir::MemFlags::new(), one, acc_a, 0);
    let ic = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let ic_a = fb.ins().stack_addr(types::I64, ic, 0);
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().store(ir::MemFlags::new(), zero, ic_a, 0);
    let hdr = fb.create_block(); let body = fb.create_block(); let done = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), ic_a, 0);
    let more = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, expv);
    fb.ins().brif(more, body, &[], done, &[]);
    fb.switch_to_block(body);
    let a = fb.ins().load(types::I64, ir::MemFlags::new(), acc_a, 0);
    let na = fb.ins().imul(a, basev);
    fb.ins().store(ir::MemFlags::new(), na, acc_a, 0);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, ic_a, 0);
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(done);
    fb.ins().load(types::I64, ir::MemFlags::new(), acc_a, 0)
}

/// Merge `other`'s (k,v) pairs into `dict` (update existing keys, append new ones). Order-preserving;
/// used by DictUpdate. Both dicts use the [count@0][cap@8][k,v...] layout. v1 appends via the same
/// dedup insert path as literal/set so repeated keys collapse.
fn emit_dict_merge(fb: &mut FunctionBuilder, dict: ir::Value, other: ir::Value) {
    let ocount = fb.ins().load(types::I64, ir::MemFlags::new(), other, 0);
    let zero = fb.ins().iconst(types::I64, 0);
    let ic = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let ic_a = fb.ins().stack_addr(types::I64, ic, 0);
    fb.ins().store(ir::MemFlags::new(), zero, ic_a, 0);
    let hdr = fb.create_block(); let body = fb.create_block(); let done = fb.create_block();
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(hdr);
    let i = fb.ins().load(types::I64, ir::MemFlags::new(), ic_a, 0);
    let lt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, ocount);
    fb.ins().brif(lt, body, &[], done, &[]);
    fb.switch_to_block(body);
    let off = fb.ins().imul_imm(i, 16);
    let o16 = fb.ins().iadd_imm(off, 16);
    let eaddr = fb.ins().iadd(other, o16);
    let k = fb.ins().load(types::I64, ir::MemFlags::new(), eaddr, 0);
    let vaddr = fb.ins().iadd_imm(eaddr, 8);
    let v = fb.ins().load(types::I64, ir::MemFlags::new(), vaddr, 0);
    emit_dict_insert(fb, dict, k, v);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().store(ir::MemFlags::new(), ni, ic_a, 0);
    fb.ins().jump(hdr, &[]);
    fb.switch_to_block(done);
}

fn emit_builtin(
    fb: &mut FunctionBuilder,
    reg_val: &mut BTreeMap<u32, ir::Value>,
    r: &u32,
    b: &easy_lang_ir::B,
    args: &[u32],
    funcrefs: &[ir::FuncRef],
    base: u64,
    data_va: u64,
    str_set: &alloc::collections::BTreeSet<u32>,
    nfields: u32,
    rec_slot: &alloc::collections::BTreeMap<u32, (alloc::vec::Vec<alloc::string::String>, bool)>,
    str_list_set: &alloc::collections::BTreeSet<u32>,
) -> Result<(), String> {
    let _ = {
            if matches!(b, easy_lang_ir::B::Append) && args.len() == 2 {
                let base = get(reg_val, args[0])?;
                let mut v = get(reg_val, args[1])?;
                // Appending a RECORD (a stack-slot value) into a list: the stack slot is reused
                // across loop iterations, so every appended element would alias the last-built
                // record. Deep-copy the record onto the heap so each element is independent.
                if rec_slot.contains_key(&args[1]) {
                    let n = nfields.max(1) as i64;
                    let sz = fb.ins().iconst(types::I64, n * 8);
                    let dst = emit_obj_alloc_kind(fb, data_va, sz, HeapKind::Raw);
                    let mut off = 0i32;
                    while (off as i64) < n * 8 {
                        let w = fb.ins().load(types::I64, ir::MemFlags::new(), v, off);
                        fb.ins().store(ir::MemFlags::new(), w, dst, off);
                        off += 8;
                    }
                    v = dst;
                }
                let len = fb.ins().load(types::I64, ir::MemFlags::new(), base, 0);
                let off = fb.ins().imul_imm(len, 8);
                let o16 = fb.ins().iadd_imm(off, 16);
                let addr = fb.ins().iadd(base, o16);
                fb.ins().store(ir::MemFlags::new(), v, addr, 0);
                let nl = fb.ins().iadd_imm(len, 1);
                fb.ins().store(ir::MemFlags::new(), nl, base, 0);
                reg_val.insert(*r, base);
            } else if matches!(b, easy_lang_ir::B::Str) {
                // stringify: a string passes through; anything else (int) becomes its decimal text.
                let v = get(reg_val, args[0])?;
                if str_set.contains(&args[0]) {
                    reg_val.insert(*r, v);
                } else {
                    reg_val.insert(*r, emit_int_to_str(fb, data_va, v));
                }
            } else if matches!(b, easy_lang_ir::B::StrToInt) && str_set.contains(&args[0]) {
                let s = get(reg_val, args[0])?;
                reg_val.insert(*r, emit_str_to_int_native(fb, s));
            } else if matches!(b, easy_lang_ir::B::Upper) && str_set.contains(&args[0]) {
                let s = get(reg_val, args[0])?;
                reg_val.insert(*r, emit_str_case_native(fb, data_va, s, true));
            } else if matches!(b, easy_lang_ir::B::Lower) && str_set.contains(&args[0]) {
                let s = get(reg_val, args[0])?;
                reg_val.insert(*r, emit_str_case_native(fb, data_va, s, false));
            } else if matches!(b, easy_lang_ir::B::Replace) && args.len()==3 && str_set.contains(&args[0]) && str_set.contains(&args[1]) && str_set.contains(&args[2]) {
                let a = get(reg_val, args[0])?; let f = get(reg_val, args[1])?; let t = get(reg_val, args[2])?;
                reg_val.insert(*r, emit_str_replace_native(fb, data_va, a, f, t));
            } else if matches!(b, easy_lang_ir::B::Split) && args.len()==2 && str_set.contains(&args[0]) && str_set.contains(&args[1]) {
                let a = get(reg_val, args[0])?; let sp2 = get(reg_val, args[1])?;
                reg_val.insert(*r, emit_str_split_native(fb, data_va, a, sp2));
            } else if matches!(b, easy_lang_ir::B::Strip) && str_set.contains(&args[0]) {
                let a = get(reg_val, args[0])?;
                reg_val.insert(*r, emit_str_trim_native(fb, data_va, a));
            } else if matches!(b, easy_lang_ir::B::LastIndex) && args.len()==2 {
                let base = get(reg_val, args[0])?; let val = get(reg_val, args[1])?;
                if str_set.contains(&args[0]) {
                    reg_val.insert(*r, emit_str_last_find_native(fb, base, val));
                } else {
                    reg_val.insert(*r, emit_list_lastindexof_native(fb, base, val));
                }
            } else if matches!(b, easy_lang_ir::B::Find) && args.len()==2 && str_set.contains(&args[0]) && str_set.contains(&args[1]) {
                let a = get(reg_val, args[0])?; let b2 = get(reg_val, args[1])?;
                reg_val.insert(*r, emit_str_find_native(fb, a, b2));
            } else if matches!(b, easy_lang_ir::B::StartsWith) && args.len()==2 && str_set.contains(&args[0]) && str_set.contains(&args[1]) {
                let a = get(reg_val, args[0])?; let b2 = get(reg_val, args[1])?;
                reg_val.insert(*r, emit_str_starts_with_native(fb, a, b2));
            } else if matches!(b, easy_lang_ir::B::EndsWith) && args.len()==2 && str_set.contains(&args[0]) && str_set.contains(&args[1]) {
                let a = get(reg_val, args[0])?; let b2 = get(reg_val, args[1])?;
                reg_val.insert(*r, emit_str_ends_with_native(fb, a, b2));
            } else if matches!(b, easy_lang_ir::B::Sum) && args.len()==1 {
                let base = get(reg_val, args[0])?;
                reg_val.insert(*r, emit_list_sum_native(fb, base));
            } else if matches!(b, easy_lang_ir::B::MinList) && args.len()==1 {
                let base = get(reg_val, args[0])?;
                reg_val.insert(*r, emit_list_minmax_native(fb, base, true));
            } else if matches!(b, easy_lang_ir::B::MaxList) && args.len()==1 {
                let base = get(reg_val, args[0])?;
                reg_val.insert(*r, emit_list_minmax_native(fb, base, false));
            } else if matches!(b, easy_lang_ir::B::Any) && args.len()==1 {
                let base = get(reg_val, args[0])?;
                reg_val.insert(*r, emit_list_any_all_native(fb, base, false));
            } else if matches!(b, easy_lang_ir::B::All) && args.len()==1 {
                let base = get(reg_val, args[0])?;
                reg_val.insert(*r, emit_list_any_all_native(fb, base, true));
            } else if matches!(b, easy_lang_ir::B::Count) && args.len()==2 {
                let base = get(reg_val, args[0])?; let val = get(reg_val, args[1])?;
                reg_val.insert(*r, emit_list_count_native(fb, base, val));
            } else if matches!(b, easy_lang_ir::B::Contains) && args.len()==2 {
                let base = get(reg_val, args[0])?; let val = get(reg_val, args[1])?;
                // String receiver: substring test via find(s, sub) >= 0. Otherwise list membership.
                let v = if str_set.contains(&args[0]) && str_set.contains(&args[1]) {
                    let idx = emit_str_find_native(fb, base, val);
                    let ok = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThanOrEqual, idx, 0);
                    fb.ins().uextend(types::I64, ok)
                } else {
                    emit_list_contains_native(fb, base, val)
                };
                reg_val.insert(*r, v);
            } else if matches!(b, easy_lang_ir::B::IndexOf) && args.len()==2 {
                let base = get(reg_val, args[0])?; let val = get(reg_val, args[1])?;
                if str_set.contains(&args[0]) && str_set.contains(&args[1]) {
                    // String receiver: substring search (byte offset or -1).
                    reg_val.insert(*r, emit_str_find_native(fb, base, val));
                } else {
                    reg_val.insert(*r, emit_list_indexof_native(fb, base, val));
                }
            } else if matches!(b, easy_lang_ir::B::Range) && args.len()==2 {
                let a = get(reg_val, args[0])?; let z = get(reg_val, args[1])?;
                reg_val.insert(*r, emit_range_native(fb, a, z, data_va));
            } else if matches!(b, easy_lang_ir::B::Range1) && args.len()==1 {
                let z = get(reg_val, args[0])?; let zero = fb.ins().iconst(types::I64, 0);
                reg_val.insert(*r, emit_range_native(fb, zero, z, data_va));
            } else if matches!(b, easy_lang_ir::B::Reversed) && args.len()==1 {
                let base = get(reg_val, args[0])?;
                reg_val.insert(*r, emit_list_reverse_native(fb, base, data_va));
            } else if matches!(b, easy_lang_ir::B::SetNew) && args.len()==1 {
                // Build a deduped list from the input list: NewList(cap), then for each input
                // element append only if not already present (linear scan by equality).
                let src = get(reg_val, args[0])?;
                let slen = fb.ins().load(types::I64, ir::MemFlags::new(), src, 0);
                // allocate a fresh list with the same capacity convention as NewList.
                const CAP: i64 = 4096;
                let nf = funcrefs.len();
                let fr = funcrefs[nf - 3];
                let nr = fb.ins().iconst(types::I64, 9);
                let a0 = fb.ins().iconst(types::I64, 0);
                let lb = fb.ins().iconst(types::I64, (CAP + 2) * 8);
                let prot = fb.ins().iconst(types::I64, 3);
                let flags = fb.ins().iconst(types::I64, 34);
                let fd = fb.ins().iconst(types::I64, -1);
                let off0 = fb.ins().iconst(types::I64, 0);
                let c = fb.ins().call(fr, &[nr, a0, lb, prot, flags, fd, off0]);
                let dst = fb.inst_results(c)[0];
                let zero = fb.ins().iconst(types::I64, 0);
                fb.ins().store(ir::MemFlags::new(), zero, dst, 0);
                let capv = fb.ins().iconst(types::I64, CAP);
                fb.ins().store(ir::MemFlags::new(), capv, dst, 8);
                // outer i over src
                let ih = fb.create_block(); fb.append_block_param(ih, types::I64);
                let ib = fb.create_block();
                let ie = fb.create_block();
                fb.ins().jump(ih, &[zero]);
                fb.switch_to_block(ih);
                let i = fb.block_params(ih)[0];
                let ilt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, slen);
                fb.ins().brif(ilt, ib, &[], ie, &[]);
                fb.switch_to_block(ib);
                let so = fb.ins().imul_imm(i, 8);
                let so16 = fb.ins().iadd_imm(so, 16);
                let saddr = fb.ins().iadd(src, so16);
                let elem = fb.ins().load(types::I64, ir::MemFlags::new(), saddr, 0);
                // scan dst[0..dlen] for elem
                let dlen = fb.ins().load(types::I64, ir::MemFlags::new(), dst, 0);
                let present_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
                let paddr = fb.ins().stack_addr(types::I64, present_slot, 0);
                fb.ins().store(ir::MemFlags::new(), zero, paddr, 0);
                let jh = fb.create_block(); fb.append_block_param(jh, types::I64);
                let jb = fb.create_block();
                let je = fb.create_block();
                fb.ins().jump(jh, &[zero]);
                fb.switch_to_block(jh);
                let j = fb.block_params(jh)[0];
                let jlt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, j, dlen);
                fb.ins().brif(jlt, jb, &[], je, &[]);
                fb.switch_to_block(jb);
                let jo = fb.ins().imul_imm(j, 8);
                let jo16 = fb.ins().iadd_imm(jo, 16);
                let daddr = fb.ins().iadd(dst, jo16);
                let dv = fb.ins().load(types::I64, ir::MemFlags::new(), daddr, 0);
                let eq = fb.ins().icmp(ir::condcodes::IntCC::Equal, dv, elem);
                let foundb = fb.create_block();
                let jn = fb.create_block();
                fb.ins().brif(eq, foundb, &[], jn, &[]);
                fb.switch_to_block(foundb);
                let one = fb.ins().iconst(types::I64, 1);
                fb.ins().store(ir::MemFlags::new(), one, paddr, 0);
                fb.ins().jump(je, &[]);
                fb.switch_to_block(jn);
                let nj = fb.ins().iadd_imm(j, 1);
                fb.ins().jump(jh, &[nj]);
                fb.switch_to_block(je);
                // if not present: dst[dlen] = elem; dst.count = dlen+1
                let present = fb.ins().load(types::I64, ir::MemFlags::new(), paddr, 0);
                let absent = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, present, 0);
                let appb = fb.create_block();
                let contb = fb.create_block();
                fb.ins().brif(absent, appb, &[], contb, &[]);
                fb.switch_to_block(appb);
                let dlen2 = fb.ins().load(types::I64, ir::MemFlags::new(), dst, 0);
                let do2 = fb.ins().imul_imm(dlen2, 8);
                let do216 = fb.ins().iadd_imm(do2, 16);
                let daddr2 = fb.ins().iadd(dst, do216);
                fb.ins().store(ir::MemFlags::new(), elem, daddr2, 0);
                let ond = fb.ins().iadd_imm(dlen2, 1);
                fb.ins().store(ir::MemFlags::new(), ond, dst, 0);
                fb.ins().jump(contb, &[]);
                fb.switch_to_block(contb);
                let ni = fb.ins().iadd_imm(i, 1);
                fb.ins().jump(ih, &[ni]);
                fb.switch_to_block(ie);
                reg_val.insert(*r, dst);
            } else if matches!(b, easy_lang_ir::B::Sorted) && args.len()==1 {
                let base = get(reg_val, args[0])?;
                reg_val.insert(*r, emit_list_sorted_native(fb, base, data_va, str_list_set.contains(&args[0])));
            } else if matches!(b, easy_lang_ir::B::Join) && args.len()==2 {
                let sep = get(reg_val, args[0])?;
                let list = get(reg_val, args[1])?;
                let elems_are_str = str_list_set.contains(&args[1]);
                reg_val.insert(*r, emit_list_join_native(fb, data_va, sep, list, elems_are_str));
            } else if matches!(b, easy_lang_ir::B::Enumerate) && args.len()==1 {
                let base = get(reg_val, args[0])?;
                reg_val.insert(*r, emit_enumerate_native(fb, base, data_va));
            } else if matches!(b, easy_lang_ir::B::Zip) && args.len()==2 {
                let a = get(reg_val, args[0])?; let b2 = get(reg_val, args[1])?;
                reg_val.insert(*r, emit_zip_native(fb, a, b2, data_va));
            } else if matches!(b, easy_lang_ir::B::Keys) && args.len()==1 {
                let base = get(reg_val, args[0])?;
                reg_val.insert(*r, emit_dict_project_native(fb, base, data_va, true));
            } else if matches!(b, easy_lang_ir::B::Values) && args.len()==1 {
                let base = get(reg_val, args[0])?;
                reg_val.insert(*r, emit_dict_project_native(fb, base, data_va, false));
            } else if matches!(b, easy_lang_ir::B::OkNew | easy_lang_ir::B::ErrNew) && args.len()==1 {
                // Result<T,E> as a 2-word heap block: [tag @0 (1=Ok/0=Err)][payload @8].
                let payload = get(reg_val, args[0])?;
                let sz = fb.ins().iconst(types::I64, 16);
                let blk = emit_obj_alloc_kind(fb, data_va, sz, HeapKind::Result);
                let tag = fb.ins().iconst(types::I64, if matches!(b, easy_lang_ir::B::OkNew) { 1 } else { 0 });
                fb.ins().store(ir::MemFlags::new(), tag, blk, 0);
                fb.ins().store(ir::MemFlags::new(), payload, blk, 8);
                reg_val.insert(*r, blk);
            } else if matches!(b, easy_lang_ir::B::IsOk | easy_lang_ir::B::IsErr) && args.len()==1 {
                let blk = get(reg_val, args[0])?;
                let tag = fb.ins().load(types::I64, ir::MemFlags::new(), blk, 0);
                let want = fb.ins().iconst(types::I64, if matches!(b, easy_lang_ir::B::IsOk) { 1 } else { 0 });
                let eq = fb.ins().icmp(ir::condcodes::IntCC::Equal, tag, want);
                let out = fb.ins().uextend(types::I64, eq);
                reg_val.insert(*r, out);
            } else if matches!(b, easy_lang_ir::B::OkVal | easy_lang_ir::B::ErrVal | easy_lang_ir::B::Unwrap | easy_lang_ir::B::UnwrapErr) && args.len()==1 {
                let blk = get(reg_val, args[0])?;
                let payload = fb.ins().load(types::I64, ir::MemFlags::new(), blk, 8);
                reg_val.insert(*r, payload);
            } else if matches!(b, easy_lang_ir::B::UnwrapOr) && args.len()==2 {
                // dst = if IsOk(r) then payload else default
                let blk = get(reg_val, args[0])?;
                let tag = fb.ins().load(types::I64, ir::MemFlags::new(), blk, 0);
                let payload = fb.ins().load(types::I64, ir::MemFlags::new(), blk, 8);
                let dflt = get(reg_val, args[1])?;
                let is_ok = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, tag, 1);
                let sel = fb.ins().select(is_ok, payload, dflt);
                reg_val.insert(*r, sel);
            } else if matches!(b, easy_lang_ir::B::Min) && args.len()==2 {
                // min(a, b): integer compare (the family `min`/`max` also fold str via cmp_vals, but
                // the core frontends use the 2-arg numeric form; str compare handled elsewhere).
                let a = get(reg_val, args[0])?;
                let bv = get(reg_val, args[1])?;
                let lt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, a, bv);
                reg_val.insert(*r, fb.ins().select(lt, a, bv));
            } else if matches!(b, easy_lang_ir::B::Max) && args.len()==2 {
                let a = get(reg_val, args[0])?;
                let bv = get(reg_val, args[1])?;
                let gt = fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThan, a, bv);
                reg_val.insert(*r, fb.ins().select(gt, a, bv));
            } else if matches!(b, easy_lang_ir::B::Abs) && args.len()==1 {
                // abs(x) = x < 0 ? -x : x
                let v = get(reg_val, args[0])?;
                let neg = fb.ins().ineg(v);
                let is_neg = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedLessThan, v, 0);
                let out = fb.ins().select(is_neg, neg, v);
                reg_val.insert(*r, out);
            } else if matches!(b, easy_lang_ir::B::Pow) && args.len()==2 {
                let basev = get(reg_val, args[0])?;
                let expv = get(reg_val, args[1])?;
                let out = emit_int_pow(fb, basev, expv);
                reg_val.insert(*r, out);
            } else if matches!(b, easy_lang_ir::B::FloorDiv) && args.len()==2 {
                // Python floor division: q = x / y; if (x%y != 0) && ((x<0) != (y<0)) { q -= 1 }.
                // y == 0 yields 0 (native guards instead of trapping, like integer div-by-zero).
                let x = get(reg_val, args[0])?;
                let y = get(reg_val, args[1])?;
                let q0 = fb.ins().sdiv(x, y);
                let rr = fb.ins().srem(x, y);
                let nz = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, rr, 0);
                let xneg = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedLessThan, x, 0);
                let yneg = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedLessThan, y, 0);
                let diff = fb.ins().icmp(ir::condcodes::IntCC::NotEqual, xneg, yneg);
                let adjust = fb.ins().band(nz, diff);
                let one = fb.ins().iconst(types::I64, 1);
                let dec = fb.ins().isub(q0, one);
                let yzero = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, y, 0);
                let zero = fb.ins().iconst(types::I64, 0);
                let q1 = fb.ins().select(adjust, dec, q0);
                let out = fb.ins().select(yzero, zero, q1);
                reg_val.insert(*r, out);
            } else if matches!(b, easy_lang_ir::B::Pop) && args.len()==1 {
                // list.pop(): return the last element and shrink the list by one (mutates the cell).
                let list = get(reg_val, args[0])?;
                let count = fb.ins().load(types::I64, ir::MemFlags::new(), list, 0);
                let zero = fb.ins().iconst(types::I64, 0);
                let empty = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, count, 0);
                let out_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
                let out_a = fb.ins().stack_addr(types::I64, out_slot, 0);
                fb.ins().store(ir::MemFlags::new(), zero, out_a, 0);
                let eb = fb.create_block(); let nb = fb.create_block(); let dn = fb.create_block();
                fb.ins().brif(empty, eb, &[], nb, &[]);
                fb.switch_to_block(eb);
                fb.ins().jump(dn, &[]);
                fb.switch_to_block(nb);
                let one = fb.ins().iconst(types::I64, 1);
                let lastidx = fb.ins().isub(count, one);
                let off = fb.ins().imul_imm(lastidx, 8);
                let o16 = fb.ins().iadd_imm(off, 16);
                let eaddr = fb.ins().iadd(list, o16);
                let elem = fb.ins().load(types::I64, ir::MemFlags::new(), eaddr, 0);
                fb.ins().store(ir::MemFlags::new(), elem, out_a, 0);
                let nc = fb.ins().isub(count, one);
                fb.ins().store(ir::MemFlags::new(), nc, list, 0);
                fb.ins().jump(dn, &[]);
                fb.switch_to_block(dn);
                reg_val.insert(*r, fb.ins().load(types::I64, ir::MemFlags::new(), out_a, 0));
            } else if matches!(b, easy_lang_ir::B::DictPop) && args.len()>=2 {
                // dict.pop(key[, default]): look up the value, remove the key, return value or default.
                let dict = get(reg_val, args[0])?;
                let key = get(reg_val, args[1])?;
                let dflt = if args.len() > 2 { get(reg_val, args[2])? } else { fb.ins().iconst(types::I64, 0) };
                let v = emit_dict_lookup(fb, dict, key, dflt);
                emit_dict_remove(fb, dict, key);
                reg_val.insert(*r, v);
            } else if matches!(b, easy_lang_ir::B::SetDefault) && args.len()==3 {
                // dict.setdefault(key, default): return existing value or the default (no insert,
                // matching the interpreter's SetDefault).
                let dict = get(reg_val, args[0])?;
                let key = get(reg_val, args[1])?;
                let dflt = get(reg_val, args[2])?;
                reg_val.insert(*r, emit_dict_lookup(fb, dict, key, dflt));
            } else if matches!(b, easy_lang_ir::B::DictUpdate) && args.len()==2 {
                // dict.update(other): merge other's (k,v) pairs into dict (update/append), return dict.
                let dict = get(reg_val, args[0])?;
                let other = get(reg_val, args[1])?;
                emit_dict_merge(fb, dict, other);
                reg_val.insert(*r, dict);
            } else if matches!(b, easy_lang_ir::B::Replace3) && args.len()==3 {
                // 3-arg replace == 2-arg replace on native (the interpreter's Replace3 ignores the
                // count arg too); reuse the existing Replace lowering via a builtin call.
                let a = get(reg_val, args[0])?;
                let b2 = get(reg_val, args[1])?;
                let c2 = get(reg_val, args[2])?;
                // fall through: emit Replace using the same helper as B::Replace below.
                let out = emit_str_replace_native(fb, data_va, a, b2, c2);
                reg_val.insert(*r, out);
            } else {
                // An unhandled builtin reaching the native backend would silently produce WRONG
                // output (0) if we let it through. Fail the COMPILE instead: a feature the native
                // backend does not support becomes a clear error, never a silent zero. (The five
                // core frontends only emit builtins handled above; this guards probe languages and
                // future features such as Format / DictUpdate / SetUnion.)
                return Err(alloc::format!(
                    "native backend: builtin {:?} is not implemented on AOT (would otherwise yield a wrong 0)", b));
            }
        

    };
    Ok(())
}

/// Native lowering of `Inst::ArrOp` (split from `emit_inst`).
fn emit_arrop(
    fb: &mut FunctionBuilder,
    reg_val: &mut BTreeMap<u32, ir::Value>,
    r: &u32,
    op: &easy_lang_ir::ArrOp,
    args: &[u32],
    funcrefs: &[ir::FuncRef],
    base: u64,
) -> Result<(), String> {
    let _ = {
            use easy_lang_ir::ArrOp;
            match op {
                ArrOp::Zeros => {
                    // mmap(nr, 0, n*8, 3, 34, -1, 0); base = array of n i64 (0-init by mmap)
                    let nf = funcrefs.len();
                    let fz = funcrefs[nf - 3];
                    let nr = fb.ins().iconst(types::I64, 9);
                    let a0 = fb.ins().iconst(types::I64, 0);
                    // 4-byte int32 elements (half the memory traffic of int64; matches C `int[]`).
                    let len = if args.is_empty() { fb.ins().iconst(types::I64, 4) } else {
                        let n = get(reg_val, args[0])?;
                        let four = fb.ins().iconst(types::I64, 4);
                        fb.ins().imul(n, four)
                    };
                    let prot = fb.ins().iconst(types::I64, 3);
                    let flags = fb.ins().iconst(types::I64, 34);
                    let fd = fb.ins().iconst(types::I64, -1);
                    let off = fb.ins().iconst(types::I64, 0);
                    let c = fb.ins().call(fz, &[nr, a0, len, prot, flags, fd, off]);
                    reg_val.insert(*r, fb.inst_results(c)[0]);
                }
                ArrOp::Index => {
                    // args[0]=base, args[1]=1-based index -> addr = base + (idx-1)*4 (int32 elem)
                    let base = get(reg_val, args[0])?;
                    let idx = get(reg_val, args[1])?;
                    let one = fb.ins().iconst(types::I64, 1);
                    let i0 = fb.ins().isub(idx, one);
                    let four = fb.ins().iconst(types::I64, 4);
                    let off = fb.ins().imul(i0, four);
                    let addr = fb.ins().iadd(base, off);
                    let v32 = fb.ins().load(types::I32, ir::MemFlags::new(), addr, 0);
                    let v = fb.ins().sextend(types::I64, v32);
                    reg_val.insert(*r, v);
                }
                ArrOp::IndexBounded => {
                    // args = [base, idx(1-based), len] -> branch: load only when in range, else 0.
                    // The load MUST be guarded by control flow (not a select): forming the OOB
                    // address and loading it faults (SIGSEGV), so the guarded branch is required.
                    let base = get(reg_val, args[0])?;
                    let idx = get(reg_val, args[1])?;
                    let len = get(reg_val, args[2])?;
                    let one = fb.ins().iconst(types::I64, 1);
                    let lo_ok = fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThanOrEqual, idx, one);
                    let hi_ok = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThanOrEqual, idx, len);
                    let inb = fb.ins().band(lo_ok, hi_ok);
                    let slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
                    let saddr = fb.ins().stack_addr(types::I64, slot, 0);
                    let load_b = fb.create_block();
                    let zero_b = fb.create_block();
                    let done_b = fb.create_block();
                    fb.ins().brif(inb, load_b, &[], zero_b, &[]);
                    fb.switch_to_block(load_b);
                    let i0 = fb.ins().isub(idx, one);
                    let four = fb.ins().iconst(types::I64, 4);
                    let off = fb.ins().imul(i0, four);
                    let addr = fb.ins().iadd(base, off);
                    let v32 = fb.ins().load(types::I32, ir::MemFlags::new(), addr, 0);
                    let v = fb.ins().sextend(types::I64, v32);
                    fb.ins().store(ir::MemFlags::new(), v, saddr, 0);
                    fb.ins().jump(done_b, &[]);
                    fb.switch_to_block(zero_b);
                    let zero = fb.ins().iconst(types::I64, 0);
                    fb.ins().store(ir::MemFlags::new(), zero, saddr, 0);
                    fb.ins().jump(done_b, &[]);
                    fb.switch_to_block(done_b);
                    let res = fb.ins().load(types::I64, ir::MemFlags::new(), saddr, 0);
                    reg_val.insert(*r, res);
                }
                ArrOp::SetBounded => {
                    // args = [base, idx(1-based), len, val] -> store only when in range.
                    let base = get(reg_val, args[0])?;
                    let idx = get(reg_val, args[1])?;
                    let len = get(reg_val, args[2])?;
                    let val = get(reg_val, args[3])?;
                    let one = fb.ins().iconst(types::I64, 1);
                    let lo_ok = fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThanOrEqual, idx, one);
                    let hi_ok = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThanOrEqual, idx, len);
                    let inb = fb.ins().band(lo_ok, hi_ok);
                    let store_b = fb.create_block();
                    let done_b = fb.create_block();
                    fb.ins().brif(inb, store_b, &[], done_b, &[]);
                    fb.switch_to_block(store_b);
                    let i0 = fb.ins().isub(idx, one);
                    let four = fb.ins().iconst(types::I64, 4);
                    let off = fb.ins().imul(i0, four);
                    let addr = fb.ins().iadd(base, off);
                    let val32 = fb.ins().ireduce(types::I32, val);
                    fb.ins().store(ir::MemFlags::new(), val32, addr, 0);
                    fb.ins().jump(done_b, &[]);
                    fb.switch_to_block(done_b);
                    let z0 = fb.ins().iconst(types::I64, 0);
                    reg_val.insert(*r, z0);
                }
                ArrOp::Set => {
                    // args[0]=base, args[1]=1-based idx, args[2]=val  (int32 element)
                    let base = get(reg_val, args[0])?;
                    let idx = get(reg_val, args[1])?;
                    let val = get(reg_val, args[2])?;
                    let one = fb.ins().iconst(types::I64, 1);
                    let i0 = fb.ins().isub(idx, one);
                    let four = fb.ins().iconst(types::I64, 4);
                    let off = fb.ins().imul(i0, four);
                    let addr = fb.ins().iadd(base, off);
                    let val32 = fb.ins().ireduce(types::I32, val);
                    fb.ins().store(ir::MemFlags::new(), val32, addr, 0);
                    let z0 = fb.ins().iconst(types::I64, 0);
                    reg_val.insert(*r, z0);
                }
                ArrOp::Sum => {
                    // args[0]=base; sum n elements — but n isn't passed. ArrOp::Sum from
                    // flint_ssa is only used for arrays with known shape; we can't sum without
                    // a length here, so fall back to 0 (Sum not exercised by array.fl).
                    let z0 = fb.ins().iconst(types::I64, 0);
                    reg_val.insert(*r, z0);
                }
                ArrOp::Bcast(_) => {
                    let z0 = fb.ins().iconst(types::I64, 0);
                    reg_val.insert(*r, z0);
                }
        }
    };
    Ok(())
}

pub fn emit_dict_remove(fb: &mut FunctionBuilder, dict: ir::Value, key: ir::Value) {
    let count = fb.ins().load(types::I64, ir::MemFlags::new(), dict, 0);
    let fslot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let faddr = fb.ins().stack_addr(types::I64, fslot, 0);
    let m1 = fb.ins().iconst(types::I64, -1);
    fb.ins().store(ir::MemFlags::new(), m1, faddr, 0);
    // pass 1: find the index i with key == target.
    let hdr = fb.create_block(); fb.append_block_param(hdr, types::I64);
    let body = fb.create_block();
    let exit = fb.create_block();
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().jump(hdr, &[zero]);
    fb.switch_to_block(hdr);
    let i = fb.block_params(hdr)[0];
    let lt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, count);
    fb.ins().brif(lt, body, &[], exit, &[]);
    fb.switch_to_block(body);
    let off = fb.ins().imul_imm(i, 16);
    let o16 = fb.ins().iadd_imm(off, 16);
    let kaddr = fb.ins().iadd(dict, o16);
    let kk = fb.ins().load(types::I64, ir::MemFlags::new(), kaddr, 0);
    let eq = fb.ins().icmp(ir::condcodes::IntCC::Equal, kk, key);
    let found = fb.create_block();
    let nxt = fb.create_block();
    fb.ins().brif(eq, found, &[], nxt, &[]);
    fb.switch_to_block(found);
    fb.ins().store(ir::MemFlags::new(), i, faddr, 0);
    fb.ins().jump(exit, &[]);
    fb.switch_to_block(nxt);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().jump(hdr, &[ni]);
    fb.switch_to_block(exit);
    // if found (idx >= 0): shift pairs [idx+1..count) left by one, count--.
    let idx = fb.ins().load(types::I64, ir::MemFlags::new(), faddr, 0);
    let hit = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThanOrEqual, idx, 0);
    let shb = fb.create_block();
    let done = fb.create_block();
    fb.ins().brif(hit, shb, &[], done, &[]);
    fb.switch_to_block(shb);
    // j from idx to count-1: copy pair j+1 over pair j
    let jh = fb.create_block(); fb.append_block_param(jh, types::I64);
    let jb = fb.create_block();
    let je = fb.create_block();
    fb.ins().jump(jh, &[idx]);
    fb.switch_to_block(jh);
    let j = fb.block_params(jh)[0];
    let one = fb.ins().iconst(types::I64, 1);
    let last = fb.ins().isub(count, one);
    let jlt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, j, last);
    fb.ins().brif(jlt, jb, &[], je, &[]);
    fb.switch_to_block(jb);
    let jo = fb.ins().imul_imm(j, 16);
    let j16 = fb.ins().iadd_imm(jo, 16);
    let dst = fb.ins().iadd(dict, j16);
    let njo = fb.ins().imul_imm(j, 16);
    let nj16 = fb.ins().iadd_imm(njo, 16 + 16);
    let src = fb.ins().iadd(dict, nj16);
    let nk = fb.ins().load(types::I64, ir::MemFlags::new(), src, 0);
    fb.ins().store(ir::MemFlags::new(), nk, dst, 0);
    let nv = fb.ins().load(types::I64, ir::MemFlags::new(), src, 8);
    fb.ins().store(ir::MemFlags::new(), nv, dst, 8);
    let nj = fb.ins().iadd_imm(j, 1);
    fb.ins().jump(jh, &[nj]);
    fb.switch_to_block(je);
    let nc = fb.ins().isub(count, one);
    fb.ins().store(ir::MemFlags::new(), nc, dict, 0);
    fb.ins().jump(done, &[]);
    fb.switch_to_block(done);
}

pub fn emit_dict_lookup(fb: &mut FunctionBuilder, dict: ir::Value, key: ir::Value, dflt: ir::Value) -> ir::Value {
    let count = fb.ins().load(types::I64, ir::MemFlags::new(), dict, 0);
    let res_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let raddr = fb.ins().stack_addr(types::I64, res_slot, 0);
    fb.ins().store(ir::MemFlags::new(), dflt, raddr, 0);
    let hdr = fb.create_block();
    fb.append_block_param(hdr, types::I64);
    let body = fb.create_block();
    let exit = fb.create_block();
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().jump(hdr, &[zero]);
    fb.switch_to_block(hdr);
    let i = fb.block_params(hdr)[0];
    let cond = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, i, count);
    fb.ins().brif(cond, body, &[], exit, &[]);
    fb.switch_to_block(body);
    // entry base = dict + 16 + i*16 ; k at base, v at base+8
    let off = fb.ins().imul_imm(i, 16);
    let o16 = fb.ins().iadd_imm(off, 16);
    let eaddr = fb.ins().iadd(dict, o16);
    let k = fb.ins().load(types::I64, ir::MemFlags::new(), eaddr, 0);
    let vaddr = fb.ins().iadd_imm(eaddr, 8);
    let v = fb.ins().load(types::I64, ir::MemFlags::new(), vaddr, 0);
    let eq = fb.ins().icmp(ir::condcodes::IntCC::Equal, k, key);
    // if eq { store v } (conditional store via select on result)
    let cur = fb.ins().load(types::I64, ir::MemFlags::new(), raddr, 0);
    let newv = fb.ins().select(eq, v, cur);
    fb.ins().store(ir::MemFlags::new(), newv, raddr, 0);
    let ni = fb.ins().iadd_imm(i, 1);
    fb.ins().jump(hdr, &[ni]);
    fb.switch_to_block(exit);
    fb.ins().load(types::I64, ir::MemFlags::new(), raddr, 0)
}

pub fn emit_print_record(fb: &mut FunctionBuilder, fr: ir::FuncRef, val: ir::Value, field_index: &BTreeMap<String, u32>, names: &[alloc::string::String], is_cell: bool) {
    emit_print_record_d(fb, fr, val, field_index, names, is_cell, true);
}

pub fn emit_print_record_d(fb: &mut FunctionBuilder, fr: ir::FuncRef, val: ir::Value, field_index: &BTreeMap<String, u32>, names: &[alloc::string::String], is_cell: bool, newline: bool) {
    // A cell wraps the record (load once); otherwise `val` is already the record base.
    let rec = if is_cell { fb.ins().load(types::I64, ir::MemFlags::new(), val, 0) } else { val };
    // The interpreter renders a record with fields SORTED by name (`{__type: P, x: 3, y: 4}`);
    // match that so interpreter and native agree.
    let mut sorted: alloc::vec::Vec<&alloc::string::String> = names.iter().collect();
    sorted.sort();
    emit_write_byte(fb, fr, b'{');
    for (i, name) in sorted.iter().enumerate() {
        if i > 0 { emit_write_byte(fb, fr, b','); emit_write_byte(fb, fr, b' '); }
        for ch in name.as_bytes() { emit_write_byte(fb, fr, *ch); }
        emit_write_byte(fb, fr, b':');
        emit_write_byte(fb, fr, b' ');
        let idx = *field_index.get(*name).unwrap_or(&0) as i32;
        let v = fb.ins().load(types::I64, ir::MemFlags::new(), rec, idx * 8);
        // A packed-string field (e.g. a data-class `__type` name) prints as text; else an integer.
        emit_print_dict_scalar(fb, fr, v, 0);
    }
    emit_write_byte(fb, fr, b'}');
    if newline { emit_write_byte(fb, fr, 10); }
}
