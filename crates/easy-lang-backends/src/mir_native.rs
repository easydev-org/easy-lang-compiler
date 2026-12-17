//! **MIR -> native (cranelift, x86-64, Linux)** backend.
//!
//! This is the proof that the new MIR layer can drive a real target end-to-end. It is a thin
//! instruction selector: MIR is already width-explicit and address-explicit, so each `MInst`
//! maps onto one or two cranelift ops (no semantic branches, no width patches, no bounds checks).
//! Runtime ABI calls ([`easy_lang_mir::Rt`]) are lowered to raw syscalls here (a minimal native
//! runtime: mmap for `Alloc`, write for `PrintI64`).

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use cranelift_codegen::ir::{self, AbiParam, InstBuilder, MemFlags, Signature, UserFuncName, types};
use cranelift_codegen::isa::CallConv;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};

use easy_lang_mir::ir::*;

/// Syscall trampoline: SysV (rdi=nr, rsi=a, rdx=b, rcx=c, r8=d, r9=e, stack=f) ->
/// x86-64 syscall ABI. Same bytes as the SSA-native backend.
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

/// Goroutine trampoline: `clone_task(flags, child_stack_top, fn_ptr, argptr, cell_ptr) -> tid`.
/// Child: calls `fn_ptr(argptr)`, stores result at `cell_ptr[0]`, sets `cell_ptr[1] = 1` (int),
/// futex-wakes it, then exits. Parent returns the child's tid.
const GOROUTINE_STUB: &[u8] = &[
    0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x49, 0x89, 0xd4, 0x49, 0x89, 0xcd, 0x4d, 0x89, 0xc6,
    0x31, 0xd2, 0x45, 0x31, 0xd2, 0xb8, 0x38, 0x00, 0x00, 0x00, 0x0f, 0x05, 0x48, 0x85, 0xc0,
    0x75, 0x2f, 0x4c, 0x89, 0xef, 0x41, 0xff, 0xd4, 0x49, 0x89, 0x06, 0x41, 0xc7, 0x46, 0x08,
    0x01, 0x00, 0x00, 0x00, 0x49, 0x8d, 0x7e, 0x08, 0xbe, 0x01, 0x00, 0x00, 0x00, 0xba, 0x01,
    0x00, 0x00, 0x00, 0xb8, 0xca, 0x00, 0x00, 0x00, 0x0f, 0x05, 0x31, 0xff, 0xb8, 0x3c, 0x00,
    0x00, 0x00, 0x0f, 0x05, 0x41, 0x5e, 0x41, 0x5d, 0x41, 0x5c, 0xc3,
];

/// Data-segment offset of the single-slot mailbox [found][val][tag] (words at 0/8/16).
const MAILBOX_BASE: u64 = 2 * 1024 * 1024;
/// Data-segment offset of the string-heap bump cursor and the first heap byte.
const STR_CURSOR: u64 = 3 * 1024 * 1024;
const STR_HEAP: u64 = 3 * 1024 * 1024 + 16;

/// Fiber context switch: `ctx_switch(&save, next_sp)`. Same bytes as the SSA-native stub.
const CTX_SWITCH_STUB: &[u8] = &[
    0x55, 0x53, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x41, 0x57, // push rbp,rbx,r12..r15
    0x48, 0x89, 0x27,             // mov [rdi], rsp
    0x48, 0x89, 0xf4,             // mov rsp, rsi
    0x41, 0x5f, 0x41, 0x5e, 0x41, 0x5d, 0x41, 0x5c, 0x5b, 0x5d, // pop r15..rbp
    0xc3,                         // ret
];

const STUB: usize = 15;
const HDR_PLAIN: u64 = 64 + 56; // 120 (one PT_LOAD)
const HDR_WITH_DATA: u64 = 64 + 2 * 56; // 176

fn make_isa() -> Result<alloc::sync::Arc<dyn cranelift_codegen::isa::TargetIsa>, String> {
    use cranelift_codegen::settings::{self, Configurable};
    let mut b = settings::builder();
    b.set("is_pic", "false").map_err(|e| format!("{}", e))?;
    b.set("opt_level", "speed").map_err(|e| format!("{}", e))?;
    let flags = settings::Flags::new(b);
    use core::str::FromStr;
    let triple = target_lexicon::Triple::from_str("x86_64-unknown-none").map_err(|e| format!("{}", e))?;
    cranelift_codegen::isa::lookup(triple).map_err(|e| format!("{}", e))?.finish(flags).map_err(|e| format!("{}", e))
}

fn cty(t: MTy) -> ir::Type {
    match t {
        MTy::I8 => types::I8,
        MTy::I16 => types::I16,
        MTy::I32 => types::I32,
        MTy::I64 | MTy::Ptr => types::I64,
        MTy::F32 => types::F32,
        MTy::F64 => types::F64,
        MTy::Unit => types::I64,
    }
}

/// Compile a MIR program to a Linux x86-64 ELF executable.
pub fn compile_program_elf(p: &MProgram) -> Result<Vec<u8>, String> {
    compile_program_elf_for(p, easy_elf::Target::Linux)
}

/// Compile a MIR program to a native ELF for `target` (Linux or Easyos).
///
/// The code layout differs only in the ELF header size (one PT_LOAD vs. a second writable data
/// segment) and the entry convention: Linux prepends a 15-byte `_start` stub (`call main; exit`),
/// while Easyos enters at the first byte of the image.
pub fn compile_program_elf_for(p: &MProgram, target: easy_elf::Target) -> Result<Vec<u8>, String> {
    let has_data = !p.globals.is_empty() || p.funcs.iter().any(|f| uses_alloc(f));
    let hdr = if has_data { HDR_WITH_DATA } else { HDR_PLAIN };
    let prefix = if target == easy_elf::Target::Linux { STUB as u64 } else { 0 };
    let base = target.base() + hdr + prefix;
    let data_va = target.base() + easy_elf::DATA_OFFSET;
    let (body, blob, entry_off) = compile_program_at(p, base, data_va)?;
    if target == easy_elf::Target::Linux {
        let mut code = Vec::with_capacity(STUB + body.len());
        // _start: call <entry>; mov rdi, rax; mov rax, 60; syscall   (regardless of which function
        // is the entry). The call is at offsets 0..5; target VA = STUB + entry_off.
        let rel = (STUB as i64 + entry_off as i64) - 5;
        code.push(0xe8);
        code.extend_from_slice(&(rel as i32).to_le_bytes());
        code.extend_from_slice(&[0x48, 0x89, 0xc7]);
        code.extend_from_slice(&[0xb8, 0x3c, 0x00, 0x00, 0x00]);
        code.extend_from_slice(&[0x0f, 0x05]);
        debug_assert_eq!(code.len(), STUB);
        code.extend_from_slice(&body);
        if has_data {
            let data_len = (blob.len() as u64 + 32 * 1024 * 1024).max(1024);
            Ok(easy_elf::build_for_data_bytes_at(target, &code, 0, &blob, data_len, data_va))
        } else {
            Ok(easy_elf::build_for(target, &code, 0))
        }
    } else {
        // Easyos: entry_off within the flat image (body at offset 0 of the code blob).
        if has_data {
            let data_len = (blob.len() as u64 + 32 * 1024 * 1024).max(1024);
            Ok(easy_elf::build_for_data_bytes_at(target, &body, entry_off as u64, &blob, data_len, data_va))
        } else {
            Ok(easy_elf::build_for(target, &body, entry_off as u64))
        }
    }
}

fn uses_alloc(f: &MFunc) -> bool {
    f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i,
        MInst::Call { callee: Callee::Runtime(Rt::Alloc | Rt::ListNew | Rt::DictNew | Rt::ListPush | Rt::StrConcat | Rt::IntToStr), .. }
    )))
}

struct CompiledFn {
    bytes: Vec<u8>,
    call_fixups: Vec<(usize, u16)>,
    abs_fixups: Vec<(usize, u16)>,
}

fn compile_program_at(p: &MProgram, base: u64, data_va: u64) -> Result<(Vec<u8>, Vec<u8>, usize), String> {
    let isa = make_isa()?;
    // globals blob: offsets are absolute addresses `data_va + off`; record each global's address.
    let mut blob: Vec<u8> = Vec::new();
    let mut gaddr: BTreeMap<u32, u64> = BTreeMap::new();
    // First 64 bytes reserved; put globals after.
    blob.extend_from_slice(&[0u8; 64]);
    for (i, g) in p.globals.iter().enumerate() {
        let off = blob.len() as u64;
        blob.extend_from_slice(&g.bytes);
        blob.push(0);
        gaddr.insert(i as u32, data_va + off);
    }

    // Import all functions + syscall stub as external funcs. Index map: 0..nfuncs = functions,
    // nfuncs = syscall stub.
    let n = p.funcs.len();
    let sys_idx = n as u16;
    let mut compiled: Vec<CompiledFn> = Vec::new();
    for (fi, f) in p.funcs.iter().enumerate() {
        compiled.push(compile_one(&isa, f, fi as u16, p, &gaddr, data_va, (n as u16) + 1, (n as u16) + 2)?);
    }
    // Append syscall stub; record start offsets.
    let mut body: Vec<u8> = Vec::new();
    let mut starts: Vec<usize> = Vec::with_capacity(n + 1);
    for cf in &compiled {
        starts.push(body.len());
        body.extend_from_slice(&cf.bytes);
    }
    starts.push(body.len());
    body.extend_from_slice(SYSCALL_STUB);
    let gor_stub_idx = starts.len() as u16;
    starts.push(body.len());
    body.extend_from_slice(GOROUTINE_STUB);
    let ctx_stub_idx = starts.len() as u16;
    starts.push(body.len());
    body.extend_from_slice(CTX_SWITCH_STUB);

    // Patch relative calls and absolute function addresses.
    for (ci, cf) in compiled.iter().enumerate() {
        for &(off, target) in &cf.call_fixups {
            let pos = starts[ci] + off;
            let rel = starts[target as usize] as i64 - (pos as i64 + 4);
            body[pos..pos + 4].copy_from_slice(&(rel as i32).to_le_bytes());
        }
        for &(off, target) in &cf.abs_fixups {
            let pos = starts[ci] + off;
            let va = base + starts[target as usize] as u64;
            body[pos..pos + 8].copy_from_slice(&va.to_le_bytes());
        }
    }
    let _ = sys_idx;
    let entry_off = starts.get(p.entry as usize).copied().unwrap_or(0);
    Ok((body, blob, entry_off))
}

fn compile_one(
    isa: &alloc::sync::Arc<dyn cranelift_codegen::isa::TargetIsa>,
    f: &MFunc,
    fi: u16,
    p: &MProgram,
    gaddr: &BTreeMap<u32, u64>,
    data_va: u64,
    gor_idx: u16,
    ctx_idx: u16,
) -> Result<CompiledFn, String> {
    let mut sig = Signature::new(CallConv::SystemV);
    for t in &f.param_tys {
        sig.params.push(AbiParam::new(cty(*t)));
    }
    if f.ret_ty != MTy::Unit {
        sig.returns.push(AbiParam::new(cty(f.ret_ty)));
    }
    let mut func = ir::Function::with_name_signature(UserFuncName::user(0, fi as u32), sig);
    let mut fbctx = FunctionBuilderContext::new();
    let mut fb = FunctionBuilder::new(&mut func, &mut fbctx);

    // Imports: each MIR function, then the syscall stub (7 i64 args -> i64).
    let mut funcrefs: Vec<ir::FuncRef> = Vec::new();
    for (j, g) in p.funcs.iter().enumerate() {
        let mut csig = Signature::new(CallConv::SystemV);
        for t in &g.param_tys {
            csig.params.push(AbiParam::new(cty(*t)));
        }
        if g.ret_ty != MTy::Unit {
            csig.returns.push(AbiParam::new(cty(g.ret_ty)));
        }
        let sr = fb.import_signature(csig);
        let nref = fb.func.declare_imported_user_function(ir::UserExternalName { namespace: 0, index: j as u32 });
        let fr = fb.import_function(ir::ExtFuncData {
            name: ir::ExternalName::user(nref),
            signature: sr,
            colocated: true,
        });
        funcrefs.push(fr);
    }
    // syscall stub: 7 i64 args -> i64
    let sys;
    {
        let mut csig = Signature::new(CallConv::SystemV);
        for _ in 0..7 {
            csig.params.push(AbiParam::new(types::I64));
        }
        csig.returns.push(AbiParam::new(types::I64));
        let sr = fb.import_signature(csig);
        let nref = fb.func.declare_imported_user_function(ir::UserExternalName { namespace: 0, index: p.funcs.len() as u32 });
        sys = fb.import_function(ir::ExtFuncData {
            name: ir::ExternalName::user(nref),
            signature: sr,
            colocated: true,
        });
    }
    // goroutine stub: 5 i64 args -> i64
    let gor;
    {
        let mut csig = Signature::new(CallConv::SystemV);
        for _ in 0..5 {
            csig.params.push(AbiParam::new(types::I64));
        }
        csig.returns.push(AbiParam::new(types::I64));
        let sr = fb.import_signature(csig);
        let nref = fb.func.declare_imported_user_function(ir::UserExternalName { namespace: 0, index: gor_idx as u32 });
        gor = fb.import_function(ir::ExtFuncData {
            name: ir::ExternalName::user(nref),
            signature: sr,
            colocated: true,
        });
    }
    // ctx_switch stub: 2 i64 args -> ()
    let ctxsw;
    {
        let mut csig = Signature::new(CallConv::SystemV);
        for _ in 0..2 {
            csig.params.push(AbiParam::new(types::I64));
        }
        let sr = fb.import_signature(csig);
        let nref = fb.func.declare_imported_user_function(ir::UserExternalName { namespace: 0, index: ctx_idx as u32 });
        ctxsw = fb.import_function(ir::ExtFuncData {
            name: ir::ExternalName::user(nref),
            signature: sr,
            colocated: true,
        });
    }
    let task_call_idx = p.funcs.iter().position(|g| g.name == "__task_call");

    // One cranelift block per MIR block; params for blocks 1.. (block 0 params come from signature).
    let mut blocks: Vec<ir::Block> = Vec::with_capacity(f.blocks.len());
    for (bi, b) in f.blocks.iter().enumerate() {
        let cb = fb.create_block();
        if bi != 0 {
            for &pr in &b.params {
                let t = cty(f.ty_of(pr).unwrap_or(MTy::I64));
                fb.append_block_param(cb, t);
            }
        }
        blocks.push(cb);
    }
    fb.append_block_params_for_function_params(blocks[0]);

    // Every MIR register is a cranelift `Variable`; cranelift builds SSA (one def per block in
    // MIR, block ordering is arbitrary). `new_var` for each register with its type.
    let vars: Vec<Variable> = (0..f.regs.len())
        .map(|r| {
            let t = cty(f.regs[r]);
            fb.declare_var(make_var(r as u32), t);
            make_var(r as u32)
        })
        .collect();
    let _ = vars;

    // Helper closures: def/unuse are inlined per site.
    for (bi, b) in f.blocks.iter().enumerate() {
        let cb = blocks[bi];
        fb.switch_to_block(cb);
        let cbp = fb.block_params(cb).to_vec();
        for (pr, v) in b.params.iter().zip(cbp.iter()) {
            fb.def_var(make_var(*pr as u32), *v);
        }
        for ins in &b.insts {
            lower_inst(&mut fb, ins, f, p, &funcrefs, sys, gor, ctxsw, task_call_idx, gaddr, data_va)?;
        }
        // terminator
        match &b.term {
            MTerm::Jmp { target, args } => {
                let a = lower_args(&mut fb, args);
                fb.ins().jump(blocks[*target as usize], &a);
            }
            MTerm::Br { cond, t, targs, f: fb_, fargs } => {
                let c = fb.use_var(make_var(*cond as u32));
                let c8 = if fb.func.dfg.value_type(c) == types::I8 { c } else { fb.ins().ireduce(types::I8, c) };
                let ta = lower_args(&mut fb, targs);
                let fa = lower_args(&mut fb, fargs);
                fb.ins().brif(c8, blocks[*t as usize], &ta, blocks[*fb_ as usize], &fa);
            }
            MTerm::Ret { val } => {
                if f.ret_ty == MTy::Unit {
                    fb.ins().return_(&[]);
                } else {
                    let v = fb.use_var(make_var(*val as u32));
                    let v = coerce_cranelift(&mut fb, v, f.ret_ty);
                    fb.ins().return_(&[v]);
                }
            }
            MTerm::Unreachable => {
                fb.ins().trap(ir::TrapCode::user(1).unwrap());
            }
        }
    }
    fb.seal_all_blocks();
    fb.finalize();

    // Build map of user external name -> index BEFORE `func` is moved into the Context.
    let mut user_idx: BTreeMap<u32, u16> = BTreeMap::new();
    {
        let table = func.params.user_named_funcs();
        for (r, un) in table.iter() {
            user_idx.insert(r.as_u32(), un.index as u16);
        }
    }
    let mut ctx = cranelift_codegen::Context::for_function(func);
    let mut cp = cranelift_codegen::control::ControlPlane::default();
    let compiled = ctx.compile(isa.as_ref(), &mut cp).map_err(|e| format!("{:?}", e))?;
    let bytes = compiled.code_buffer().to_vec();
    let mut call_fixups = Vec::new();
    let mut abs_fixups = Vec::new();
    for r in compiled.buffer.relocs() {
        use cranelift_codegen::binemit::Reloc;
        use cranelift_codegen::FinalizedRelocTarget;
        if let FinalizedRelocTarget::ExternalName(ir::ExternalName::User(tref)) = &r.target {
            if let Some(&tgt) = user_idx.get(&tref.as_u32()) {
                if matches!(r.kind, Reloc::X86CallPCRel4) {
                    call_fixups.push((r.offset as usize, tgt));
                } else if matches!(r.kind, Reloc::Abs8) {
                    abs_fixups.push((r.offset as usize, tgt));
                }
            }
        }
    }
    Ok(CompiledFn { bytes, call_fixups, abs_fixups })
}

fn make_var(r: u32) -> Variable {
    Variable::from_u32(r)
}

fn get(fb: &mut FunctionBuilder, r: VReg) -> Result<ir::Value, String> {
    Ok(fb.use_var(make_var(r as u32)))
}

fn lower_args(fb: &mut FunctionBuilder, args: &[VReg]) -> Vec<ir::Value> {
    args.iter().map(|&a| fb.use_var(make_var(a as u32))).collect()
}

fn coerce_cranelift(fb: &mut FunctionBuilder, v: ir::Value, t: MTy) -> ir::Value {
    let want = cty(t);
    let have = fb.func.dfg.value_type(v);
    if have == want {
        return v;
    }
    if have.bits() > want.bits() {
        fb.ins().ireduce(want, v)
    } else {
        fb.ins().sextend(want, v)
    }
}

fn def(fb: &mut FunctionBuilder, r: VReg, v: ir::Value) {
    fb.def_var(make_var(r as u32), v);
}

fn lower_inst(
    fb: &mut FunctionBuilder,
    ins: &MInst,
    f: &MFunc,
    p: &MProgram,
    funcrefs: &[ir::FuncRef],
    sys: ir::FuncRef,
    gor: ir::FuncRef,
    ctxsw: ir::FuncRef,
    task_call_idx: Option<usize>,
    gaddr: &BTreeMap<u32, u64>,
    data_va: u64,
) -> Result<(), String> {
    match ins {
        MInst::Const { dst, ty, val } => {
            let v = match ty {
                MTy::F64 => fb.ins().f64const(f64::from_bits(*val as u64)),
                MTy::F32 => fb.ins().f32const(f32::from_bits(*val as u32)),
                _ => {
                    let w = cty(*ty);
                    let x = fb.ins().iconst(types::I64, *val);
                    if w == types::I64 { x } else { fb.ins().ireduce(w, x) }
                }
            };
            def(fb, *dst, v);
        }
        MInst::Copy { dst, src } => {
            let v = get(fb, *src)?;
            def(fb, *dst, v);
        }
        MInst::UnOp { dst, op, ty, a } => {
            let av = get(fb, *a)?;
            let v = match op {
                MUn::Neg => if ty.is_float() { fb.ins().fneg(av) } else { fb.ins().ineg(av) },
                MUn::Not => {
                    let z = fb.ins().iconst(cty(*ty), 0);
                    let eq = fb.ins().icmp(ir::condcodes::IntCC::Equal, av, z);
                    fb.ins().uextend(cty(*ty), eq)
                }
            };
            def(fb, *dst, v);
        }
        MInst::Bin { dst, op, ty, a, b } => {
            let av = get(fb, *a)?;
            let bv = get(fb, *b)?;
            let v = if ty.is_float() {
                match op {
                    MBin::Add => fb.ins().fadd(av, bv),
                    MBin::Sub => fb.ins().fsub(av, bv),
                    MBin::Mul => fb.ins().fmul(av, bv),
                    MBin::DivS | MBin::DivU => fb.ins().fdiv(av, bv),
                    _ => return Err("float binop".into()),
                }
            } else {
                match op {
                    MBin::Add => fb.ins().iadd(av, bv),
                    MBin::Sub => fb.ins().isub(av, bv),
                    MBin::Mul => fb.ins().imul(av, bv),
                    MBin::DivS | MBin::RemS | MBin::DivU | MBin::RemU => {
                        // div/mod by zero yields 0 (never SIGFPE), matching the interpreter and
                        // the legacy native lowering.
                        let zero = fb.ins().iconst(cty(*ty), 0);
                        let is_z = fb.ins().icmp(ir::condcodes::IntCC::Equal, bv, zero);
                        let one = fb.ins().iconst(cty(*ty), 1);
                        let safe_b = fb.ins().select(is_z, one, bv);
                        let r = match op {
                            MBin::DivS => fb.ins().sdiv(av, safe_b),
                            MBin::RemS => fb.ins().srem(av, safe_b),
                            MBin::DivU => fb.ins().udiv(av, safe_b),
                            _ => fb.ins().urem(av, safe_b),
                        };
                        fb.ins().select(is_z, zero, r)
                    }
                    MBin::And => fb.ins().band(av, bv),
                    MBin::Or => fb.ins().bor(av, bv),
                    MBin::Xor => fb.ins().bxor(av, bv),
                    MBin::Shl => fb.ins().ishl(av, bv),
                    MBin::ShrS => fb.ins().sshr(av, bv),
                    MBin::ShrU => fb.ins().ushr(av, bv),
                }
            };
            def(fb, *dst, v);
        }
        MInst::Cmp { dst, pred, ty, a, b } => {
            let av = get(fb, *a)?;
            let bv = get(fb, *b)?;
            let cc = match pred {
                MCmp::Eq => ir::condcodes::IntCC::Equal,
                MCmp::Ne => ir::condcodes::IntCC::NotEqual,
                MCmp::LtS => ir::condcodes::IntCC::SignedLessThan,
                MCmp::LeS => ir::condcodes::IntCC::SignedLessThanOrEqual,
                MCmp::GtS => ir::condcodes::IntCC::SignedGreaterThan,
                MCmp::GeS => ir::condcodes::IntCC::SignedGreaterThanOrEqual,
                MCmp::LtU => ir::condcodes::IntCC::UnsignedLessThan,
                MCmp::LeU => ir::condcodes::IntCC::UnsignedLessThanOrEqual,
                MCmp::GtU => ir::condcodes::IntCC::UnsignedGreaterThan,
                MCmp::GeU => ir::condcodes::IntCC::UnsignedGreaterThanOrEqual,
            };
            let c = if ty.is_float() {
                let fc = match pred {
                    MCmp::Eq => ir::condcodes::FloatCC::Equal,
                    MCmp::Ne => ir::condcodes::FloatCC::NotEqual,
                    MCmp::LtS | MCmp::LtU => ir::condcodes::FloatCC::LessThan,
                    MCmp::LeS | MCmp::LeU => ir::condcodes::FloatCC::LessThanOrEqual,
                    MCmp::GtS | MCmp::GtU => ir::condcodes::FloatCC::GreaterThan,
                    MCmp::GeS | MCmp::GeU => ir::condcodes::FloatCC::GreaterThanOrEqual,
                };
                fb.ins().fcmp(fc, av, bv)
            } else {
                fb.ins().icmp(cc, av, bv)
            };
            def(fb, *dst, c);
        }
        MInst::Cast { dst, from, to, src } => {
            let sv = get(fb, *src)?;
            let w = cty(*to);
            let v = if from.is_float() && to.is_int() {
                fb.ins().fcvt_to_sint_sat(w, sv)
            } else if from.is_int() && to.is_float() {
                fb.ins().fcvt_from_sint(w, sv)
            } else if from.is_float() && to.is_float() {
                if cty(*from) == w { sv } else { fb.ins().fdemote(w, sv) }
            } else {
                let have = fb.func.dfg.value_type(sv);
                if have == w {
                    sv
                } else if have.bits() > w.bits() {
                    fb.ins().ireduce(w, sv)
                } else {
                    fb.ins().sextend(w, sv)
                }
            };
            def(fb, *dst, v);
        }
        MInst::Select { dst, ty, cond, a, b } => {
            let cv = get(fb, *cond)?;
            let c = if fb.func.dfg.value_type(cv) == types::I8 { cv } else { fb.ins().ireduce(types::I8, cv) };
            let av = get(fb, *a)?;
            let bv = get(fb, *b)?;
            let _ = ty;
            let v = fb.ins().select(c, av, bv);
            def(fb, *dst, v);
        }
        MInst::Gep { dst, base, idx, scale } => {
            let b = get(fb, *base)?;
            let i = get(fb, *idx)?;
            let off = if *scale == 1 { i } else { fb.ins().imul_imm(i, *scale as i64) };
            let v = fb.ins().iadd(b, off);
            def(fb, *dst, v);
        }
        MInst::Load { dst, ty, addr } => {
            let a = get(fb, *addr)?;
            let v = fb.ins().load(cty(*ty), MemFlags::new(), a, 0);
            def(fb, *dst, v);
        }
        MInst::Store { ty, addr, val } => {
            let a = get(fb, *addr)?;
            let v = get(fb, *val)?;
            fb.ins().store(MemFlags::new(), v, a, 0);
            let _ = ty;
        }
        MInst::AddrOf { dst, global } => {
            let va = *gaddr.get(global).ok_or_else(|| format!("addr_of global {} missing", global))?;
            let v = fb.ins().iconst(types::I64, va as i64);
            def(fb, *dst, v);
        }
        MInst::FuncAddr { dst, func } => {
            // sentinel patched later: 0xAA00_0000_0000_0000 | index -> replaced by abs_fixup is more
            // work; use a cranelift `func_addr` via symbolic import instead.
            let fr = funcrefs[*func as usize];
            let v = fb.ins().func_addr(types::I64, fr);
            def(fb, *dst, v);
        }
        MInst::Call { dst, callee, args } => {
            let av: Vec<ir::Value> = args.iter().map(|&a| get(fb, a)).collect::<Result<_, _>>()?;
            match callee {
                Callee::Direct(fi) => {
                    let fr = funcrefs[*fi as usize];
                    let c = fb.ins().call(fr, &av);
                    if let Some(d) = dst {
                        def(fb, *d, fb.inst_results(c)[0]);
                    }
                }
                Callee::Runtime(rt) => {
                    let rv = lower_rt_call(fb, *rt, &av, sys, gor, ctxsw, task_call_idx, funcrefs, data_va)?;
                    if let Some(d) = dst {
                        let v = match rv {
                            Some(v) => v,
                            None => {
                                let r = f.ty_of(*d).unwrap_or(MTy::I64);
                                fb.ins().iconst(cty(r), 0)
                            }
                        };
                        def(fb, *d, v);
                    }
                }
                Callee::Indirect(fp) => {
                    let fptr = get(fb, *fp)?;
                    let gsig = {
                        let mut s = Signature::new(CallConv::SystemV);
                        for a in &av {
                            s.params.push(AbiParam::new(fb.func.dfg.value_type(*a)));
                        }
                        if let Some(d) = dst {
                            s.returns.push(AbiParam::new(cty(f.ty_of(*d).unwrap_or(MTy::I64))));
                        }
                        iga(&mut fb.func, s)
                    };
                    let c = fb.ins().call_indirect(gsig, fptr, &av);
                    if let Some(d) = dst {
                        def(fb, *d, fb.inst_results(c)[0]);
                    }
                }
            }
            let _ = p;
        }
        MInst::CallClosure { dst, clo, args } => {
            // Closure block layout: [code @0][ncaps @8][cap0 @16]...
            // Dispatch on ncaps (0..=16) because the indirect-call signature is fixed per arity.
            let ch = get(fb, *clo)?;
            let code = fb.ins().load(types::I64, MemFlags::new(), ch, 0);
            let ncaps = fb.ins().load(types::I64, MemFlags::new(), ch, 8);
            let av: Vec<ir::Value> = args.iter().map(|&a| get(fb, a)).collect::<Result<_, _>>()?;
            let merge = fb.create_block();
            let res_ty = dst.map(|d| cty(f.ty_of(d).unwrap_or(MTy::I64))).unwrap_or(types::I64);
            let res_slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
            let res_a = fb.ins().stack_addr(types::I64, res_slot, 0);
            for k in 0..=16usize {
                let is_k = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, ncaps, k as i64);
                let kblk = fb.create_block();
                let nxt = fb.create_block();
                fb.ins().brif(is_k, kblk, &[], nxt, &[]);
                fb.switch_to_block(kblk);
                let mut csig = Signature::new(CallConv::SystemV);
                for _ in 0..(k + av.len()) { csig.params.push(AbiParam::new(types::I64)); }
                csig.returns.push(AbiParam::new(types::I64));
                let sr = fb.import_signature(csig);
                let mut cargs: Vec<ir::Value> = Vec::with_capacity(k + av.len());
                for i in 0..k {
                    let v = fb.ins().load(types::I64, MemFlags::new(), ch, 16 + 8 * i as i32);
                    cargs.push(v);
                }
                cargs.extend_from_slice(&av);
                let c = fb.ins().call_indirect(sr, code, &cargs);
                let v = fb.inst_results(c)[0];
                fb.ins().store(MemFlags::new(), v, res_a, 0);
                fb.ins().jump(merge, &[]);
                fb.switch_to_block(nxt);
            }
            // >16 captures: clamp to the 16-capture signature (not reachable for compiled programs).
            {
                let mut csig = Signature::new(CallConv::SystemV);
                for _ in 0..(16 + av.len()) { csig.params.push(AbiParam::new(types::I64)); }
                csig.returns.push(AbiParam::new(types::I64));
                let sr = fb.import_signature(csig);
                let mut cargs: Vec<ir::Value> = Vec::with_capacity(16 + av.len());
                for i in 0..16 {
                    let v = fb.ins().load(types::I64, MemFlags::new(), ch, 16 + 8 * i as i32);
                    cargs.push(v);
                }
                cargs.extend_from_slice(&av);
                let c = fb.ins().call_indirect(sr, code, &cargs);
                let v = fb.inst_results(c)[0];
                fb.ins().store(MemFlags::new(), v, res_a, 0);
                fb.ins().jump(merge, &[]);
            }
            fb.switch_to_block(merge);
            if let Some(d) = dst {
                let v = fb.ins().load(types::I64, MemFlags::new(), res_a, 0);
                let v = if res_ty == types::I64 { v } else { fb.ins().ireduce(res_ty, v) };
                def(fb, *d, v);
            }
        }
        MInst::Safepoint { .. } => {}
    }
    Ok(())
}

fn iga(func: &mut ir::Function, sig: Signature) -> ir::SigRef {
    func.import_signature(sig)
}

/// Lower a runtime ABI call to raw syscalls (minimal native runtime).
/// Returns the call result if any.
fn lower_rt_call(
    fb: &mut FunctionBuilder,
    rt: Rt,
    args: &[ir::Value],
    sys: ir::FuncRef,
    gor: ir::FuncRef,
    ctxsw: ir::FuncRef,
    task_call_idx: Option<usize>,
    funcrefs: &[ir::FuncRef],
    data_va: u64,
) -> Result<Option<ir::Value>, String> {
    match rt {
        Rt::SpawnArgs => {
            // args: [fidx, argc, a0..a5]. ctrl block (128 bytes): [0]=result, [8]=done, [16]=fidx,
            // [24..72]=a0..a5. argbuf = ctrl + 16. Spawn a clone goroutine running __task_call.
            let zero = fb.ins().iconst(types::I64, 0);
            let neg1 = fb.ins().iconst(types::I64, -1);
            let prot = fb.ins().iconst(types::I64, 3);
            let mflags = fb.ins().iconst(types::I64, 34);
            let nr = fb.ins().iconst(types::I64, 9);
            let ctrl_len = fb.ins().iconst(types::I64, 128);
            let c = fb.ins().call(sys, &[nr, zero, ctrl_len, prot, mflags, neg1, zero]);
            let ctrl = fb.inst_results(c)[0];
            // store fidx at ctrl+16
            let fidx = args.get(0).copied().unwrap_or(zero);
            let ctrl16 = fb.ins().iadd_imm(ctrl, 16);
            fb.ins().store(MemFlags::new(), fidx, ctrl16, 0);
            for k in 0..6usize {
                let a = args.get(2 + k).copied().unwrap_or(zero);
                fb.ins().store(MemFlags::new(), a, ctrl16, 8 + 8 * k as i32);
            }
            // stack = mmap(262144); top = (stack+size) & ~15
            let stk_len = fb.ins().iconst(types::I64, 262144);
            let cs = fb.ins().call(sys, &[nr, zero, stk_len, prot, mflags, neg1, zero]);
            let stack = fb.inst_results(cs)[0];
            let top_raw = fb.ins().iadd(stack, stk_len);
            let align = fb.ins().iconst(types::I64, -16);
            let stack_top = fb.ins().band(top_raw, align);
            // fnaddr = __task_call
            let tci = task_call_idx.ok_or_else(|| String::from("mir-native: __task_call missing"))?;
            let fr = funcrefs[tci];
            let fnaddr = fb.ins().func_addr(types::I64, fr);
            // flags = CLONE_VM|CLONE_FS|CLONE_FILES|CLONE_SIGHAND|CLONE_THREAD|CLONE_SYSVSEM|SIGCHLD
            let flags = fb.ins().iconst(types::I64, 0x100 | 0x200 | 0x400 | 0x800 | 0x10000 | 0x40000);
            let cg = fb.ins().call(gor, &[flags, stack_top, fnaddr, ctrl16, ctrl]);
            let _tid = fb.inst_results(cg)[0];
            Ok(Some(ctrl))
        }
        Rt::Await => {
            let ctrl = args.get(0).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            let done_addr = fb.ins().iadd_imm(ctrl, 8);
            let hdr = fb.create_block();
            let wait_b = fb.create_block();
            let done_b = fb.create_block();
            fb.ins().jump(hdr, &[]);
            fb.switch_to_block(hdr);
            let d = fb.ins().load(types::I32, MemFlags::new(), ctrl, 8);
            let is_done = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, d, 0);
            fb.ins().brif(is_done, done_b, &[], wait_b, &[]);
            fb.switch_to_block(wait_b);
            let zero = fb.ins().iconst(types::I64, 0);
            let s = fb.ins().iconst(types::I64, 202);
            let cc = fb.ins().call(sys, &[s, done_addr, zero, zero, zero, zero, zero]);
            let _ = fb.inst_results(cc)[0];
            fb.ins().jump(hdr, &[]);
            fb.switch_to_block(done_b);
            let v = fb.ins().load(types::I64, MemFlags::new(), ctrl, 0);
            Ok(Some(v))
        }
        Rt::Alloc => {
            // mmap(NULL, size, RW, PRIVATE|ANON, -1, 0)
            let nr = fb.ins().iconst(types::I64, 9);
            let zero = fb.ins().iconst(types::I64, 0);
            let size = args.get(0).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            let prot = fb.ins().iconst(types::I64, 3);
            let flags = fb.ins().iconst(types::I64, 34);
            let mfd = fb.ins().iconst(types::I64, -1);
            let c = fb.ins().call(sys, &[nr, zero, size, prot, flags, mfd, zero]);
            Ok(Some(fb.inst_results(c)[0]))
        }
        Rt::PrintI64 => {
            let v = args.get(0).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            emit_print_i64(fb, v, sys, data_va);
            Ok(None)
        }
        Rt::PrintF64 => {
            let v = args.get(0).copied().unwrap_or_else(|| fb.ins().f64const(0.0));
            emit_print_f64(fb, v, sys);
            Ok(None)
        }
        Rt::StrConcat => {
            let a = args.get(0).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            let b = args.get(1).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            let la = emit_cstrlen(fb, a);
            let lb = emit_cstrlen(fb, b);
            let cur = fb.ins().iconst(types::I64, (data_va + STR_CURSOR) as i64);
            let base = fb.ins().load(types::I64, MemFlags::new(), cur, 0);
            let zero = fb.ins().iconst(types::I64, 0);
            let fresh = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, base, 0);
            let heap = fb.ins().iconst(types::I64, (data_va + STR_HEAP) as i64);
            let out = fb.ins().select(fresh, heap, base);
            // copy a and b byte-by-byte, then NUL
            emit_memcpy(fb, out, a, la);
            let outb = fb.ins().iadd(out, la);
            emit_memcpy(fb, outb, b, lb);
            let nul_at = fb.ins().iadd(outb, lb);
            let z8 = fb.ins().iconst(types::I8, 0);
            fb.ins().store(MemFlags::new(), z8, nul_at, 0);
            let end = fb.ins().iadd_imm(nul_at, 1);
            fb.ins().store(MemFlags::new(), end, cur, 0);
            Ok(Some(out))
        }
        Rt::StrEq => {
            let a = args.get(0).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            let b = args.get(1).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            Ok(Some(emit_str_eq(fb, a, b)))
        }
        Rt::StrSlice => {
            let s = args.get(0).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            let st = args.get(1).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            let en = args.get(2).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            let cur = fb.ins().iconst(types::I64, (data_va + STR_CURSOR) as i64);
            let base = fb.ins().load(types::I64, MemFlags::new(), cur, 0);
            let zero = fb.ins().iconst(types::I64, 0);
            let fresh = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, base, 0);
            let heap = fb.ins().iconst(types::I64, (data_va + STR_HEAP) as i64);
            let out = fb.ins().select(fresh, heap, base);
            let n = emit_cstrlen(fb, s);
            let st_c = emit_clamp(fb, st, zero, n);
            let en_c = emit_clamp(fb, en, st_c, n);
            let len = fb.ins().isub(en_c, st_c);
            let src = fb.ins().iadd(s, st_c);
            emit_memcpy(fb, out, src, len);
            let nul_at = fb.ins().iadd(out, len);
            let z8 = fb.ins().iconst(types::I8, 0);
            fb.ins().store(MemFlags::new(), z8, nul_at, 0);
            let end = fb.ins().iadd_imm(nul_at, 1);
            fb.ins().store(MemFlags::new(), end, cur, 0);
            Ok(Some(out))
        }
        Rt::IntToStr => {
            let v = args.get(0).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            let cur = fb.ins().iconst(types::I64, (data_va + STR_CURSOR) as i64);
            let base = fb.ins().load(types::I64, MemFlags::new(), cur, 0);
            let zero = fb.ins().iconst(types::I64, 0);
            let fresh = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, base, 0);
            let heap = fb.ins().iconst(types::I64, (data_va + STR_HEAP) as i64);
            let out = fb.ins().select(fresh, heap, base);
            let len = emit_format_i64(fb, v, out);
            let end = fb.ins().iadd(out, len);
            let end1 = fb.ins().iadd_imm(end, 1);
            fb.ins().store(MemFlags::new(), end1, cur, 0);
            Ok(Some(out))
        }
        Rt::StrToInt => {
            let s = args.get(0).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            Ok(Some(emit_parse_i64(fb, s)))
        }
        Rt::PrintStr => {
            let ptr = args.get(0).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            let len = emit_cstrlen(fb, ptr);
            let nr = fb.ins().iconst(types::I64, 1);
            let one = fb.ins().iconst(types::I64, 1);
            let z = fb.ins().iconst(types::I64, 0);
            let c = fb.ins().call(sys, &[nr, one, ptr, len, z, z, z]);
            let _ = fb.inst_results(c);
            // trailing newline
            emit_putc(fb, sys, 10);
            Ok(None)
        }
        Rt::MsgSend | Rt::MsgSendTo => {
            // single-slot mailbox in the data segment: [found][tag][val] at MAILBOX_BASE
            let base = fb.ins().iconst(types::I64, (data_va + MAILBOX_BASE) as i64);
            let one = fb.ins().iconst(types::I64, 1);
            fb.ins().store(MemFlags::new(), one, base, 0);
            let tag = args.get(0).copied().unwrap_or(one);
            let val = args.get(1).copied().unwrap_or(one);
            fb.ins().store(MemFlags::new(), val, base, 8);
            fb.ins().store(MemFlags::new(), tag, base, 16);
            Ok(None)
        }
        Rt::MsgRecv => {
            let base = fb.ins().iconst(types::I64, (data_va + MAILBOX_BASE) as i64);
            let found = fb.ins().load(types::I64, MemFlags::new(), base, 0);
            let val = fb.ins().load(types::I64, MemFlags::new(), base, 8);
            let zero = fb.ins().iconst(types::I64, 0);
            let none = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, found, 0);
            let v = fb.ins().select(none, zero, val);
            fb.ins().store(MemFlags::new(), zero, base, 0);
            Ok(Some(v))
        }
        Rt::MsgRecvTag => {
            let base = fb.ins().iconst(types::I64, (data_va + MAILBOX_BASE) as i64);
            let found = fb.ins().load(types::I64, MemFlags::new(), base, 0);
            let val = fb.ins().load(types::I64, MemFlags::new(), base, 8);
            let tag = fb.ins().load(types::I64, MemFlags::new(), base, 16);
            let want = args.get(0).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            let eq = fb.ins().icmp(ir::condcodes::IntCC::Equal, tag, want);
            let zero = fb.ins().iconst(types::I64, 0);
            let hit_nz = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, found, 0);
            let hit = fb.ins().band(eq, hit_nz);
            let v = fb.ins().select(hit, val, zero);
            fb.ins().store(MemFlags::new(), zero, base, 0);
            Ok(Some(v))
        }
        Rt::Syscall => {
            // args: nr, a0..a5 (lowering passes 7 total: nr + 6 args)
            let mut cargs: Vec<ir::Value> = Vec::new();
            for k in 0..7 {
                cargs.push(args.get(k).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0)));
            }
            let c = fb.ins().call(sys, &cargs);
            Ok(Some(fb.inst_results(c)[0]))
        }
        Rt::Atomic => {
            let op = args.get(0).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            let addr = args.get(1).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            let val = args.get(2).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            let arg2 = args.get(3).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            let zero = fb.ins().iconst(types::I64, 0);
            // op 0=load, 1=store, 2=add, 3=sub, 4=xchg, 5=cas, 6=fence
            let is0 = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, op, 0);
            let is1 = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, op, 1);
            let is2 = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, op, 2);
            let is3 = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, op, 3);
            let is4 = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, op, 4);
            let is5 = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, op, 5);
            // default: load
            let old = fb.ins().atomic_load(types::I64, MemFlags::new(), addr);
            // store / add / sub / xchg: return old, write new
            let addv = fb.ins().iadd(old, val);
            let subv = fb.ins().isub(old, val);
            let s23 = fb.ins().select(is3, subv, val);
            let s22 = fb.ins().select(is2, addv, s23);
            let newv = fb.ins().select(is1, val, s22);
            let b12 = fb.ins().bor(is1, is2);
            let b34 = fb.ins().bor(is3, is4);
            let do_write = fb.ins().bor(b12, b34);
            // CAS: compare old == val (expect), write arg2
            let cas_ok = fb.ins().icmp(ir::condcodes::IntCC::Equal, old, val);
            let cas_write = fb.ins().band(is5, cas_ok);
            let write = fb.ins().bor(do_write, cas_write);
            let final_new = fb.ins().select(is5, arg2, newv);
            // conditional store via a small brif
            let wb = fb.create_block();
            let ab = fb.create_block();
            fb.ins().brif(write, wb, &[], ab, &[]);
            fb.switch_to_block(wb);
            let _ = fb.ins().atomic_rmw(types::I64, MemFlags::new(), ir::AtomicRmwOp::Xchg, addr, final_new);
            fb.ins().jump(ab, &[]);
            fb.switch_to_block(ab);
            let result = fb.ins().select(is0, old, old);
            let res2 = fb.ins().select(is1, old, result);
            let res3 = fb.ins().select(is2, old, res2);
            let res4 = fb.ins().select(is3, old, res3);
            let res5 = fb.ins().select(is4, old, res4);
            let _ = (is5, zero);
            Ok(Some(res5))
        }
        Rt::Tick => {
            // call hook() when the pointer is non-zero
            let h = args.get(0).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            let z = fb.ins().iconst(types::I64, 0);
            let nz = fb.ins().icmp(ir::condcodes::IntCC::NotEqual, h, z);
            let (do_call, after) = (fb.create_block(), fb.create_block());
            fb.ins().brif(nz, do_call, &[], after, &[]);
            fb.switch_to_block(do_call);
            let mut sig = Signature::new(CallConv::SystemV);
            sig.returns.push(AbiParam::new(types::I64));
            let sigref = fb.import_signature(sig);
            let c = fb.ins().call_indirect(sigref, h, &[]);
            let _ = fb.inst_results(c);
            fb.ins().jump(after, &[]);
            fb.switch_to_block(after);
            Ok(None)
        }
        Rt::CtxSwitch => {
            // raw stack-pointer switch: call the ctx_switch stub (save, next_sp).
            let a = args.get(0).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            let b = args.get(1).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            let c = fb.ins().call(ctxsw, &[a, b]);
            let _ = fb.inst_results(c);
            Ok(None)
        }
        Rt::GcCompact => {
            // The MIR memory model allocates explicit blocks (Rt::Alloc = mmap); there is no
            // moving object heap in this minimal native runtime, so compaction is a no-op.
            Ok(Some(fb.ins().iconst(types::I64, 0)))
        }
        Rt::StrLenBytes => {
            let ptr = args.get(0).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            Ok(Some(emit_cstrlen(fb, ptr)))
        }
        Rt::StrCharCount => {
            // ASCII: count bytes until NUL (non-ASCII scalars count as bytes here; the minimal
            // runtime is a byte string).
            let ptr = args.get(0).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            Ok(Some(emit_cstrlen(fb, ptr)))
        }
        Rt::Retain | Rt::Release | Rt::GcRoot | Rt::GcUnroot | Rt::GcWriteBarrier | Rt::Free => {
            // The MIR native arena has no reference counting / moving collector; these are no-ops.
            Ok(None)
        }
        Rt::Abs => {
            let v = args.get(0).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            let zero = fb.ins().iconst(types::I64, 0);
            let neg = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, v, zero);
            let nv = fb.ins().ineg(v);
            Ok(Some(fb.ins().select(neg, nv, v)))
        }
        Rt::Memset => {
            // (dst, byte, n)
            let d = args.first().copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            let b8 = args.get(1).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            let b = fb.ins().ireduce(types::I8, b8);
            let n = args.get(2).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            // byte loop
            let hdr = fb.create_block();
            let body_b = fb.create_block();
            let done = fb.create_block();
            fb.declare_var(Variable::from_u32(900_001), types::I64);
            let idx = Variable::from_u32(900_001);
            let curv = fb.ins().iconst(types::I64, 0);
            fb.def_var(idx, curv);
            fb.ins().jump(hdr, &[]);
            fb.switch_to_block(hdr);
            let iv = fb.use_var(idx);
            let c = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, iv, n);
            fb.ins().brif(c, body_b, &[], done, &[]);
            fb.switch_to_block(body_b);
            let addr = fb.ins().iadd(d, iv);
            fb.ins().store(MemFlags::new(), b, addr, 0);
            let iv1 = fb.ins().iadd_imm(iv, 1);
            fb.def_var(idx, iv1);
            fb.ins().jump(hdr, &[]);
            fb.switch_to_block(done);
            Ok(None)
        }
        Rt::Memcpy => {
            let d = args.first().copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            let s = args.get(1).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            let n = args.get(2).copied().unwrap_or_else(|| fb.ins().iconst(types::I64, 0));
            emit_memcpy(fb, d, s, n);
            Ok(None)
        }
        other => Err(format!(
            "mir-native: runtime {:?} not implemented in the minimal native runtime (fall back)",
            other
        )),
    }
}

/// Print an i64 in decimal followed by a newline via syscall write(1, buf, len).
fn emit_print_i64(fb: &mut FunctionBuilder, v: ir::Value, sys: ir::FuncRef, _data_va: u64) {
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
        let d = fb.ins().urem(rem, ten);
        let q = fb.ins().udiv(rem, ten);
        let remnz = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, rem, 0);
        let cur1 = fb.ins().iadd_imm(cur, -1);
        let ch64 = fb.ins().iadd_imm(d, 48);
        let ch = fb.ins().ireduce(types::I8, ch64);
        fb.ins().store(MemFlags::new(), ch, cur1, 0);
        cur = fb.ins().select(remnz, cur1, cur);
        rem = q;
    }
    let was_zero = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, absv, 0);
    let cur0 = fb.ins().iadd_imm(cur, -1);
    let zc = fb.ins().iconst(types::I8, 48);
    fb.ins().store(MemFlags::new(), zc, cur0, 0);
    cur = fb.ins().select(was_zero, cur0, cur);
    let cm = fb.ins().iadd_imm(cur, -1);
    let minus = fb.ins().iconst(types::I8, 45);
    fb.ins().store(MemFlags::new(), minus, cm, 0);
    let start = fb.ins().select(neg, cm, cur);
    let len = fb.ins().isub(end, start);
    let nr = fb.ins().iconst(types::I64, 1);
    let one = fb.ins().iconst(types::I64, 1);
    let z = fb.ins().iconst(types::I64, 0);
    let c = fb.ins().call(sys, &[nr, one, start, len, z, z, z]);
    let _ = fb.inst_results(c);
    // newline
    let nl = fb.ins().iconst(types::I8, 10);
    let slot2 = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let p2 = fb.ins().stack_addr(types::I64, slot2, 0);
    fb.ins().store(MemFlags::new(), nl, p2, 0);
    let c2 = fb.ins().call(sys, &[nr, one, p2, one, z, z, z]);
    let _ = fb.inst_results(c2);
}

/// strlen of a NUL-terminated byte string: returns i64 length.
fn emit_cstrlen(fb: &mut FunctionBuilder, ptr: ir::Value) -> ir::Value {
    let head = fb.create_block();
    let done = fb.create_block();
    fb.append_block_param(done, types::I64);
    let zero = fb.ins().iconst(types::I64, 0);
    fb.ins().jump(head, &[zero]);
    fb.switch_to_block(head);
    fb.append_block_param(head, types::I64);
    let i = fb.block_params(head)[0];
    let addr = fb.ins().iadd(ptr, i);
    let ch = fb.ins().load(types::I8, MemFlags::new(), addr, 0);
    let is_nul = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, ch, 0);
    let i1 = fb.ins().iadd_imm(i, 1);
    fb.ins().brif(is_nul, done, &[i], head, &[i1]);
    fb.switch_to_block(done);
    fb.block_params(done)[0]
}

/// write one byte (e.g. newline) to stdout via syscall write(1, &slot, 1).
fn emit_putc(fb: &mut FunctionBuilder, sys: ir::FuncRef, ch: i64) {
    let slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let p = fb.ins().stack_addr(types::I64, slot, 0);
    let c = fb.ins().iconst(types::I8, ch);
    fb.ins().store(MemFlags::new(), c, p, 0);
    let nr = fb.ins().iconst(types::I64, 1);
    let one = fb.ins().iconst(types::I64, 1);
    let z = fb.ins().iconst(types::I64, 0);
    let call = fb.ins().call(sys, &[nr, one, p, one, z, z, z]);
    let _ = fb.inst_results(call);
}

/// Print an f64 followed by a newline. Format: `intpart.frac` (up to 6 fractional digits, trailing
/// zeros trimmed, whole values as `N.0`). no_std helper: integer + fixed-point math only.
fn emit_print_f64(fb: &mut FunctionBuilder, f: ir::Value, sys: ir::FuncRef) {
    let zero_f = fb.ins().f64const(0.0);
    let neg = fb.ins().fcmp(ir::condcodes::FloatCC::LessThan, f, zero_f);
    let negf = fb.ins().fneg(f);
    let absf = fb.ins().select(neg, negf, f);
    let int_i = fb.ins().fcvt_to_sint_sat(types::I64, absf);
    let int_f = fb.ins().fcvt_from_sint(types::F64, int_i);
    let fracf = fb.ins().fsub(absf, int_f);
    // sign
    let neg64 = fb.ins().uextend(types::I64, neg);
    let neg_cond = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, neg64, 0);
    let write_b = fb.create_block();
    let after_b = fb.create_block();
    fb.ins().brif(neg_cond, write_b, &[], after_b, &[]);
    fb.switch_to_block(write_b);
    emit_putc(fb, sys, b'-' as i64);
    fb.ins().jump(after_b, &[]);
    fb.switch_to_block(after_b);
    emit_print_i64_nonl(fb, int_i, sys);
    emit_putc(fb, sys, b'.' as i64);
    let million = fb.ins().f64const(1_000_000.0);
    let scaled = fb.ins().fmul(fracf, million);
    let half = fb.ins().f64const(0.5);
    let scaled = fb.ins().fadd(scaled, half);
    let mut frac6 = fb.ins().fcvt_to_sint_sat(types::I64, scaled);
    let too_big = fb.ins().icmp_imm(ir::condcodes::IntCC::SignedGreaterThanOrEqual, frac6, 1_000_000);
    let maxv = fb.ins().iconst(types::I64, 999_999);
    frac6 = fb.ins().select(too_big, maxv, frac6);
    let slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 8, 3));
    let buf = fb.ins().stack_addr(types::I64, slot, 0);
    let mut rem = frac6;
    for i in 0..6 {
        let div = [100000i64, 10000, 1000, 100, 10, 1][i];
        let dpos = fb.ins().iconst(types::I64, div);
        let d = fb.ins().sdiv(rem, dpos);
        rem = fb.ins().srem(rem, dpos);
        let c64 = fb.ins().iadd_imm(d, 48);
        let ch = fb.ins().ireduce(types::I8, c64);
        fb.ins().store(MemFlags::new(), ch, buf, i as i32);
    }
    // trim trailing zeros but keep at least one digit: compute end = 6; while end > 1 && buf[end-1]==48 end--
    let mut end = fb.ins().iconst(types::I64, 6);
    for i in (1..6).rev() {
        let ch = fb.ins().load(types::I8, MemFlags::new(), buf, i as i32);
        let isz = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, ch, 48);
        // end = (end == i+1 && isz) ? i : end
        let eq = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, end, (i + 1) as i64);
        let both = fb.ins().band(eq, isz);
        let ni = fb.ins().iconst(types::I64, i as i64);
        end = fb.ins().select(both, ni, end);
    }
    let nr = fb.ins().iconst(types::I64, 1);
    let one = fb.ins().iconst(types::I64, 1);
    let z = fb.ins().iconst(types::I64, 0);
    let c = fb.ins().call(sys, &[nr, one, buf, end, z, z, z]);
    let _ = fb.inst_results(c);
    emit_putc(fb, sys, 10);
}

/// Print an i64 in decimal (no trailing newline).
fn emit_print_i64_nonl(fb: &mut FunctionBuilder, v: ir::Value, sys: ir::FuncRef) {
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
        let d = fb.ins().urem(rem, ten);
        let q = fb.ins().udiv(rem, ten);
        let remnz = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, rem, 0);
        let cur1 = fb.ins().iadd_imm(cur, -1);
        let ch64 = fb.ins().iadd_imm(d, 48);
        let ch = fb.ins().ireduce(types::I8, ch64);
        fb.ins().store(MemFlags::new(), ch, cur1, 0);
        cur = fb.ins().select(remnz, cur1, cur);
        rem = q;
    }
    let was_zero = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, absv, 0);
    let cur0 = fb.ins().iadd_imm(cur, -1);
    let zc = fb.ins().iconst(types::I8, 48);
    fb.ins().store(MemFlags::new(), zc, cur0, 0);
    cur = fb.ins().select(was_zero, cur0, cur);
    let cm = fb.ins().iadd_imm(cur, -1);
    let minus = fb.ins().iconst(types::I8, 45);
    fb.ins().store(MemFlags::new(), minus, cm, 0);
    let start = fb.ins().select(neg, cm, cur);
    let len = fb.ins().isub(end, start);
    let nr = fb.ins().iconst(types::I64, 1);
    let one = fb.ins().iconst(types::I64, 1);
    let z = fb.ins().iconst(types::I64, 0);
    let c = fb.ins().call(sys, &[nr, one, start, len, z, z, z]);
    let _ = fb.inst_results(c);
}

/// clamp x into [lo, hi]
fn emit_clamp(fb: &mut FunctionBuilder, x: ir::Value, lo: ir::Value, hi: ir::Value) -> ir::Value {
    let lt = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, x, lo);
    let a = fb.ins().select(lt, lo, x);
    let gt = fb.ins().icmp(ir::condcodes::IntCC::SignedGreaterThan, a, hi);
    fb.ins().select(gt, hi, a)
}

/// copy n bytes from src to dst (byte loop)
fn emit_memcpy(fb: &mut FunctionBuilder, dst: ir::Value, src: ir::Value, n: ir::Value) {
    let zero = fb.ins().iconst(types::I64, 0);
    let head = fb.create_block();
    let done = fb.create_block();
    fb.append_block_param(head, types::I64);
    fb.ins().jump(head, &[zero]);
    fb.switch_to_block(head);
    let i = fb.block_params(head)[0];
    let c = fb.ins().icmp(ir::condcodes::IntCC::UnsignedLessThan, i, n);
    let body = fb.create_block();
    fb.ins().brif(c, body, &[], done, &[]);
    fb.switch_to_block(body);
    let s = fb.ins().iadd(src, i);
    let d = fb.ins().iadd(dst, i);
    let b = fb.ins().load(types::I8, MemFlags::new(), s, 0);
    fb.ins().store(MemFlags::new(), b, d, 0);
    let i1 = fb.ins().iadd_imm(i, 1);
    fb.ins().jump(head, &[i1]);
    fb.switch_to_block(done);
}

/// 1 if the two NUL-terminated strings are equal, else 0.
fn emit_str_eq(fb: &mut FunctionBuilder, a: ir::Value, b: ir::Value) -> ir::Value {
    let la = emit_cstrlen(fb, a);
    let lb = emit_cstrlen(fb, b);
    let eq_len = fb.ins().icmp(ir::condcodes::IntCC::Equal, la, lb);
    let zero = fb.ins().iconst(types::I64, 0);
    let head = fb.create_block();
    let body = fb.create_block();
    let done = fb.create_block();
    fb.append_block_param(head, types::I64);
    fb.append_block_param(done, types::I64);
    // if lengths differ -> 0 immediately
    let len_ok = fb.create_block();
    fb.ins().brif(eq_len, len_ok, &[], done, &[zero]);
    fb.switch_to_block(len_ok);
    fb.ins().jump(head, &[zero]);
    fb.switch_to_block(head);
    let i = fb.block_params(head)[0];
    let in_rng = fb.ins().icmp(ir::condcodes::IntCC::UnsignedLessThan, i, la);
    let cmpblk = fb.create_block();
    let one = fb.ins().iconst(types::I64, 1);
    fb.ins().brif(in_rng, cmpblk, &[], done, &[one]);
    fb.switch_to_block(cmpblk);
    let ca = fb.ins().iadd(a, i);
    let cb = fb.ins().iadd(b, i);
    let xa = fb.ins().load(types::I8, MemFlags::new(), ca, 0);
    let xb = fb.ins().load(types::I8, MemFlags::new(), cb, 0);
    let same = fb.ins().icmp(ir::condcodes::IntCC::Equal, xa, xb);
    let i1 = fb.ins().iadd_imm(i, 1);
    let next = fb.create_block();
    fb.ins().brif(same, next, &[], done, &[zero]);
    fb.switch_to_block(next);
    fb.ins().jump(head, &[i1]);
    fb.switch_to_block(done);
    fb.block_params(done)[0]
}

/// format i64 decimal into `out` (NUL-terminated); returns length.
fn emit_format_i64(fb: &mut FunctionBuilder, v: ir::Value, out: ir::Value) -> ir::Value {
    let zero = fb.ins().iconst(types::I64, 0);
    let neg = fb.ins().icmp(ir::condcodes::IntCC::SignedLessThan, v, zero);
    let negv = fb.ins().ineg(v);
    let absv = fb.ins().select(neg, negv, v);
    let slot = fb.create_sized_stack_slot(ir::StackSlotData::new(ir::StackSlotKind::ExplicitSlot, 32, 3));
    let buf = fb.ins().stack_addr(types::I64, slot, 0);
    let end = fb.ins().iadd_imm(buf, 32);
    let ten = fb.ins().iconst(types::I64, 10);
    let mut cur = end;
    let mut rem = absv;
    for _ in 0..20 {
        let d = fb.ins().urem(rem, ten);
        let q = fb.ins().udiv(rem, ten);
        let remnz = fb.ins().icmp_imm(ir::condcodes::IntCC::NotEqual, rem, 0);
        let cur1 = fb.ins().iadd_imm(cur, -1);
        let ch64 = fb.ins().iadd_imm(d, 48);
        let ch = fb.ins().ireduce(types::I8, ch64);
        fb.ins().store(MemFlags::new(), ch, cur1, 0);
        cur = fb.ins().select(remnz, cur1, cur);
        rem = q;
    }
    let was_zero = fb.ins().icmp_imm(ir::condcodes::IntCC::Equal, absv, 0);
    let cur0 = fb.ins().iadd_imm(cur, -1);
    let zc = fb.ins().iconst(types::I8, 48);
    fb.ins().store(MemFlags::new(), zc, cur0, 0);
    cur = fb.ins().select(was_zero, cur0, cur);
    let cm = fb.ins().iadd_imm(cur, -1);
    let minus = fb.ins().iconst(types::I8, 45);
    fb.ins().store(MemFlags::new(), minus, cm, 0);
    let start = fb.ins().select(neg, cm, cur);
    let len = fb.ins().isub(end, start);
    emit_memcpy(fb, out, start, len);
    let nul_at = fb.ins().iadd(out, len);
    let z8 = fb.ins().iconst(types::I8, 0);
    fb.ins().store(MemFlags::new(), z8, nul_at, 0);
    len
}

/// parse an i64 decimal from a NUL-terminated string (0 on invalid/empty).
fn emit_parse_i64(fb: &mut FunctionBuilder, s: ir::Value) -> ir::Value {
    let zero = fb.ins().iconst(types::I64, 0);
    let ten = fb.ins().iconst(types::I64, 10);
    let head = fb.create_block();
    let done = fb.create_block();
    fb.append_block_param(head, types::I64);
    fb.append_block_param(head, types::I64);
    fb.append_block_param(done, types::I64);
    fb.ins().jump(head, &[s, zero]);
    fb.switch_to_block(head);
    let p = fb.block_params(head)[0];
    let acc = fb.block_params(head)[1];
    let ch = fb.ins().load(types::I8, MemFlags::new(), p, 0);
    let ch64 = fb.ins().uextend(types::I64, ch);
    let is_digit = fb.ins().icmp_imm(ir::condcodes::IntCC::UnsignedGreaterThanOrEqual, ch64, 48);
    let is_digit2 = fb.ins().icmp_imm(ir::condcodes::IntCC::UnsignedLessThanOrEqual, ch64, 57);
    let ok = fb.ins().band(is_digit, is_digit2);
    let body = fb.create_block();
    fb.ins().brif(ok, body, &[], done, &[acc]);
    fb.switch_to_block(body);
    let d = fb.ins().iadd_imm(ch64, -48);
    let nacc = fb.ins().imul(acc, ten);
    let nacc2 = fb.ins().iadd(nacc, d);
    let p1 = fb.ins().iadd_imm(p, 1);
    fb.ins().jump(head, &[p1, nacc2]);
    fb.switch_to_block(done);
    fb.block_params(done)[0]
}
