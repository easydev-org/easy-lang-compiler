//! Canonical SSA **IR data model** (target-agnostic) — the hub every frontend lowers to and every
//! backend consumes. Extracted from `ssa.rs` so it can become a standalone `easy-lang-ir` crate;
//! The root crate re-exports it as `crate::ssa::*`. Contains ONLY pure data + builders + SsaError;
//! the interpreter/runtime (`SVal`/`Interp`/EarthVM) stays in `ssa`.
#![no_std]
#![allow(dead_code)]
extern crate alloc;
use alloc::string::String;
use alloc::vec::Vec;
use alloc::string::ToString;
use alloc::format;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;

pub mod optimize;
pub mod liveness;
pub mod provenance;
pub mod gc_collector;

#[derive(Debug, PartialEq, Eq)]
pub enum SsaError {
    BadReg(Reg),
    BadBlock(BlockId),
    Type(String),
    DivZero,
    Arity(String),
    Msg(String),
    /// A domain blocked on an empty mailbox; the scheduler must resume it later.
    Yield,
}

impl core::fmt::Display for SsaError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            SsaError::BadReg(r) => write!(f, "bad reg {}", r),
            SsaError::BadBlock(b) => write!(f, "bad block {}", b),
            SsaError::Type(m) => write!(f, "type: {}", m),
            SsaError::DivZero => write!(f, "division by zero"),
            SsaError::Arity(m) => write!(f, "arity: {}", m),
            SsaError::Msg(m) => write!(f, "{}", m),
            SsaError::Yield => write!(f, "yield (blocked on recv)"),
        }
    }
}

impl From<String> for SsaError {
    fn from(m: String) -> Self {
        SsaError::Msg(m)
    }
}

pub type Reg = u32;
/// A basic-block id (index into `Func::blocks`).
pub type BlockId = u32;

/// Static type a register carries (drives the verifier and typed codegen).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Ty {
    I64,
    /// A 32-bit integer value (arithmetic on it stays 32-bit; a value stored/loaded compactly).
    I32,
    /// A 16-bit integer value.
    I16,
    /// An 8-bit integer value (byte/bool-sized).
    I8,
    /// A 32-bit IEEE-754 float.
    F32,
    /// A 64-bit IEEE-754 float.
    F64,
    Bool,
    Str,
    Unit,
}

impl Ty {
    /// Integer byte width of a scalar register type (1/2/4/8), or 8 for non-int.
    pub fn int_width(&self) -> u8 {
        match self { Ty::I8 => 1, Ty::I16 => 2, Ty::I32 => 4, _ => 8 }
    }
    pub fn is_float(&self) -> bool { matches!(self, Ty::F32 | Ty::F64) }
}

/// Binary operators (pure, register→register).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
    And,
    Or,
    // unsigned integer ops (for u8/u16/u32/u64 locals)
    DivU,
    ModU,
    LtU,
    GtU,
    LeU,
    GeU,
    // bitwise integer ops
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

impl BinOp {
    pub fn is_compare(self) -> bool {
        matches!(self, BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Gt | BinOp::Le | BinOp::Ge | BinOp::LtU | BinOp::GtU | BinOp::LeU | BinOp::GeU)
    }
}

/// A single SSA instruction: it produces `dst` (except the terminators live in `Term`).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Inst {
    /// `dst = const i64`
    I64(Reg, i64),
    /// `dst = const bool`
    Bool(Reg, bool),
    /// `dst = const str`
    Str(Reg, String),
    /// `dst = a <op> b`
    Bin(Reg, BinOp, Reg, Reg),
    /// `dst = -a`
    Neg(Reg, Reg),
    /// `dst = !a`
    Not(Reg, Reg),
    /// `dst = copy a`
    Copy(Reg, Reg),
    /// `dst = builtin b(args)`
    Builtin(Reg, B, Vec<Reg>),
    /// `dst = call func(args)`
    Call(Reg, u16, Vec<Reg>),
    /// `dst = extern fn(args…)` — call a function by NAME that is resolved by the linker
    /// (e.g. a Flint-written stdlib module imported into any family language). After linking
    /// these become ordinary `Call`s; an unresolved name is a link error.
    CallExtern(Reg, String, Vec<Reg>),
    /// `send(to_domain, value)` — deliver `value` to another domain's Nodule mailbox.
    SendMsgTo(Reg, Reg),
    /// `dst = recv()` — take a message from this domain's Nodule mailbox (blocks if empty).
    RecvMsg(Reg),
    /// `dst = new aggregate [vals…]` (struct: by field index; array: by element)
    NewAgg(Reg, Vec<Reg>),
    /// `dst = agg[idx]`  (struct field / array element; out-of-range yields unit)
    AggGet(Reg, Reg, Reg),
    /// `agg[idx] = val` (functional update; produces a NEW aggregate in `dst`)
    AggSet(Reg, Reg, Reg, Reg),
    /// `dst = new record {name: val, …}` (named fields; object/struct)
    NewRec(Reg, Vec<(String, Reg)>),
    /// `dst = rec.name`  (field read; missing → unit)
    FieldGet(Reg, Reg, String),
    /// `dst = rec with .name = val` (functional update; new record)
    FieldSet(Reg, Reg, String, Reg),
    /// `dst = closure` — a first-class function value: a lifted top-level function `func`
    /// plus its captured environment (reg values). Enables first-class functions (lambdas).
    MakeClosure(Reg, u16, Vec<Reg>),
    /// `dst = f(arg)` — call a closure value.
    CallInd(Reg, Reg, Reg),
    /// `dst = f(a, b)` — call a 2-argument closure (fold/zip-style); caps first.
    CallInd2(Reg, Reg, Reg, Reg),
    /// `dst = f(args...)` — call a closure with any number of arguments (caps first).
    /// The general first-class-function apply used by language-level function values.
    Apply(Reg, Reg, Vec<Reg>),
    /// `dst = thunk` — a lazy, memoized suspended computation: function `func` applied to
    /// captured env values (evaluated on `Force`, at most once). Call-by-need.
    MakeThunk(Reg, u16, Vec<Reg>),
    /// `dst = force(thunk)` — evaluate a thunk (memoized); identity on non-thunks.
    Force(Reg, Reg),
    /// `dst = new ref cell holding val` (mutable reference; identity semantics).
    RefNew(Reg, Reg),
    /// `dst = *cell` (read the referenced value).
    RefGet(Reg, Reg),
    /// `*cell = val` (mutate the cell in place; no result register).
    RefSet(Reg, Reg),
    /// Numeric-array operation producing `dst`: see [`ArrOp`].
    ArrOp(Reg, ArrOp, Vec<Reg>),
    /// `dst = new object` with named fields initialised to `0` (identity; mutable fields).
    /// `id` is the object's stable display number.
    NewObj(Reg, Vec<String>),
    /// `dst = obj.name` (identity object field read; missing → 0).
    ObjGet(Reg, Reg, String),
    /// `obj.name = val` (in-place mutable field write; no result register).
    ObjSet(Reg, String, Reg),
    /// Release one strong reference to an identity object (ARC decrement). At zero the object
    /// becomes non-live. Used to model scope-exit deinit / `live=` observability.
    ObjRelease(Reg),
    /// Retain one strong reference to an identity object (ARC increment). Balances an alias
    /// binding (`var b = a`) or a callee owning its class-typed parameter.
    ObjRetain(Reg),
    /// Mark an object as a GC root (kept live across a minor collection).
    ObjRoot(Reg),
    /// Enqueue a closure value as a microtask (event-loop scheduling).
    Schedule(Reg),
    /// Enqueue a tagged message `(tag, val)` into the actor mailbox (tag is a str reg).
    SendMsg(Reg, Reg),
    /// `dst = recv {tag}` — pop the first message whose tag == `tag` (selective); if none,
    /// push the sentinel int 0 and a bool 0 (found). We instead return the value and a found
    /// flag via two regs? Keep simple: dst = tagged-int value, tag-match first; miss => 0.
    RecvTag(Reg, Reg),
    /// `dst = recv` (any) — pop the most recent message value (or 0 if empty).
    RecvAny(Reg),
    /// Persistent-collection operation producing `dst`: see [`MapKind`].
    MapOp(Reg, MapKind, Vec<Reg>),
    /// Dynamic list/dict op (Opal containers): see [`CollOp`].
    CollOp(Reg, CollOp, Vec<Reg>),
    /// `dst = host.syscall(nr, a, b, c, d, e, f)` — a real OS syscall on native, or a host
    /// stub in the interpreter. Powers Flint's `syscall(...)`/mmap-based runtime.
    Syscall(Reg, Vec<Reg>),
    /// `dst = load_i64(addr)` — read 8 bytes of host memory at `addr`.
    MemLoad(Reg, Reg),
    /// `store_i64(addr, val)` — write 8 bytes of host memory at `addr`.
    MemStore(Reg, Reg),
    /// `dst = load_<width>(addr)` — read `width` bytes (1/2/4/8) from host memory, zero-extended
    /// to i64. Width-aware so a compact struct field (bool/i8/u16/i32) reads only its own bytes.
    /// Additive to the word-granular MemLoad (which is load-of-8).
    MemLoadN(Reg, Reg, u8),
    /// `store_<width>(addr, val)` — write the low `width` bytes (1/2/4/8) of `val` to host memory.
    MemStoreN(Reg, Reg, u8),
    /// `dst = alloc(nfields)` — allocate a memory-backed object: `nfields` zeroed i64 slots
    /// in host memory; `dst = base address`. Enables addressable struct fields (`&s.f`).
    MemAlloc(Reg, u32),
    /// `dst = atomic op(args…)` — see [`AtomicOp`]. Interpreter performs a plain
    /// read-modify-write (single-threaded); native does a real locked atomic.
    AtomicOp(Reg, AtomicOp, Vec<Reg>),
    /// `dst = &func` — the absolute code address of function `idx` (for fibers / `faddr_of`).
    FnAddr(Reg, u16),
    /// `ctx_switch(&save_slot, next_sp)` — save callee-saved regs + rsp into `save_slot`,
    /// switch to `next_sp`, restore (fiber context switch). No result.
    CtxSwitch(Reg, Reg),
    /// Growable i64 vector ops (stack-IR Vec*): see [`VecOp`].
    VecOp(Reg, VecOp, Vec<Reg>),
    /// `dst = byte_len(s)` (stack-ir StrLen).
    StrLenBytes(Reg, Reg),
    /// `dst = char_count(s)` (stack-ir StrCharCount).
    StrCharCount(Reg, Reg),
    /// `dst = ty_tag(v)` — a runtime type tag for multiple dispatch: 0=Int, 1=Bool,
    /// 2=Array/other. Enables the Julia-style method selection Tourmaline needs.
    TyOf(Reg, Reg),
    /// Allocate a locals array of `n` value cells; `dst = base index` (into the cell arena).
    LocalAlloc(Reg, u16),
    /// `dst = locals[base + idx]` (any SVal; idx is a register).
    LocalGet(Reg, Reg, Reg),
    /// `locals[base + idx] = val` (any SVal; no result).
    LocalSet(Reg, Reg, Reg),
    /// `dst = null` — the null/absent value (distinct from Int(0)).
    Null(Reg),
    /// `print a` (no result)
    Print(Reg),
    /// `dst = gen_new(func, args…)` — create a suspended generator (coroutine) over `func`.
    GenNew(Reg, u16, Vec<Reg>),
    /// `gen_step(gen)` — resume the generator to its next `Yield`. Sets `value` to the
    /// yielded value (or 0) and `found` to 1 if a value was yielded, 0 when exhausted.
    GenStep(Reg, Reg, Reg),
    /// Suspend the current generator, yielding `val` (only valid inside a generator).
    Yield(Reg),
    /// `dst = spawn(func, args…)` — schedule a task; pushes its handle.
    SpawnTask(Reg, u16, Vec<Reg>),
    /// `dst = await(handle)` — run the task to completion, pushing its result.
    Await(Reg, Reg),
    /// `dst = spawn_dyn(fidx_reg, args…)` — schedule the function whose index is the runtime
    /// value in `fidx_reg` (Opal pushes the target index as a value before `Spawn(argc)`).
    SpawnDyn(Reg, Reg, Vec<Reg>),
    /// `dst = const f64`. Appended at the END so existing variant indices (postcard tags) stay
    /// stable — adding a variant mid-enum would renumber every later one and break old encodings.
    /// Holds the IEEE-754 bit pattern as u64 (keeps the enum Eq/hashable); a `Ty::F64` register
    /// marks it as a float at the machine level.
    F64(Reg, u64),
    /// **Cooperative preemption point.** `hook` is a scheduler function pointer (e.g.
    /// `faddr_of(sched)`); at a tick the backend calls `hook()` if non-zero, letting a green-thread
    /// scheduler switch coroutines. Zero cost when the program emits no Tick, or the hook is 0.
    Tick(Reg),
    /// **Handle materialisation** (relocatable references, `docs/precise-gc-design.md` step 4).
    /// `dst = handle_for(ptr, slot)` stores `ptr` into handle slot `slot` of the program's handle
    /// table and yields the *handle* (a stable index). A moving collector rewrites the table, so
    /// the handle never goes stale while `ptr` may. Interpreters/backends without a handle table
    /// make this the identity on `ptr`. Appended at the END (tag stability).
    HandleNew(Reg, Reg, u32),
    /// `dst = deref(handle)` — resolve a handle to its current address through the handle table
    /// (identity when no table is in use).
    HandleGet(Reg, Reg),
    /// **Compact the object heap** (`docs/precise-gc-design.md` step 5). `roots` is a register
    /// holding the base of `[count][root0..]` (the precise-root array); every root is treated as a
    /// reference if it points into the object heap, and objects reachable from those roots are
    /// MOVED toward the heap base, with the roots and every object's fields rewritten to the new
    /// addresses. Unreachable objects are reclaimed. Yields the number of live objects.
    ///
    /// The handle table, if used, is rewritten too, so handles stay valid across compaction. This
    /// is a real moving collector, not a simulation. Appended at the END (tag stability).
    GcCompact(Reg, Reg),
    /// `dst = cond ? a : b` — a branchless value select. `cond` is 0/1 (a bool). Both `a` and `b`
    /// are already-evaluated register values; this picks between them with no control flow, so it
    /// is safe to emit inside any block (Appended at the END for tag stability).
    Select(Reg, Reg, Reg, Reg),
    /// `raise(value, tag)` — set the interpreter's pending-exception state to `(value, tag)`.
    /// Unlike `Term::Throw` (a jump to a same-function catch), this is a *runtime* raise that can
    /// propagate across call boundaries: the raising function returns normally, and each caller
    /// that has an active handler checks the flag right after a call and unwinds. Appended at the
    /// END for tag stability.
    Raise(Reg, Reg),
    /// `dst = pending_exception() ? 1 : 0` — is an exception currently pending?
    ExcPending(Reg),
    /// `dst = take_exception_value()` — read the pending exception's value and CLEAR the flag
    /// (the handler consumes it). If nothing is pending this yields unit.
    ExcTakeValue(Reg),
    /// `dst = take_exception_tag()` — read the pending exception's tag (does not clear; pair it
    /// with `ExcTakeValue`). Yields the empty string if nothing is pending.
    ExcTakeTag(Reg),
    /// `dst = sign_extend_i32(src)` — truncate a value to 32 bits and sign-extend back to i64.
    /// Used to model a true 32-bit `int` (Java/C# `int` wraps on overflow). Appended at the END
    /// for tag stability.
    TruncI32(Reg, Reg),
    /// `dst = spawn(closure)` — start a new lightweight process running `closure` with its
    /// captured environment as arguments and an empty private mailbox; returns the new process
    /// id (a small positive integer). The caller continues immediately (asynchronous spawn).
    /// Appended at the END for tag stability.
    ProcSpawn(Reg, Reg),
    /// `dst = self()` — the current process id (1-based). Appended at the END for tag stability.
    ProcSelf(Reg),
    /// `send(pid, value)` — enqueue an arbitrary value into process `pid`'s private mailbox
    /// (FIFO delivery; wakes a process blocked in `ProcRecvIf`). Appended at the END.
    ProcSend(Reg, Reg),
    /// `dst = recv_if(pred)` — blocking selective receive: scan this process's mailbox in FIFO
    /// order for the first message `m` where `pred(m)` returns a non-zero clause index; remove
    /// it and return `[index, m]`. If no message matches, the process suspends (resumable) until
    /// another process sends. Appended at the END for tag stability.
    ProcRecvIf(Reg, Reg),
}

/// Growable-vector operations (the stack IR's Vec*), stored in the cell arena as `SVal::Vec`.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum VecOp {
    /// vec_new(cap) -> handle (cap ignored; grows dynamically)
    New,
    /// vec_push(handle, val) -> handle
    Push,
    /// vec_len(handle) -> int
    Len,
    /// vec_get(handle, idx) -> int
    Get,
    /// vec_set(handle, idx, val) -> unit
    Set,
}

/// Atomic read-modify-write operations (`&addr` based).
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum AtomicOp {
    /// store `val` at addr; returns `val`.
    Store,
    /// load from addr; ignores `val`.
    Load,
    /// old = *addr; *addr = old + val; returns old.
    Add,
    /// old = *addr; *addr = old - val; returns old.
    Sub,
    /// old = *addr; *addr = val; returns old.
    Xchg,
    /// if *addr == val then *addr = cmp; returns old.  (cmp passed in `val`, arg2)
    Cas,
    /// A full memory barrier (sequentially consistent). No address/args; affects ordering only,
    /// returns 0. Appended at the END so existing AtomicOp tag numbers are stable. On x86 lowered
    /// to a `lock`-prefixed RMW on a private scratch word (a real seq_cst fence).
    Fence,
}

/// Persistent collection ops (immutable; produce a NEW value).
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum MapKind {
    /// assoc(map, k, v) -> a new map with k→v (original unchanged)
    Assoc,
    /// get(map, k) -> value or 0
    Get,
    /// count(map) -> number of entries
    Count,
    /// hash-map(k0, v0, k1, v1, …) -> a map
    New,
}

/// Dynamic list/dict operations (the family's Python-like containers).
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum CollOp {
    /// list(v0, v1, …) -> a new list (args are the N elements)
    NewList,
    /// concat(a, b) -> a new list cell (a ++ b). Produces a mutable cell like NewList.
    Concat,
    /// dict(k0, v0, k1, v1, …) -> a new dict
    NewDict,
    /// list_get(list, idx) -> element (or unit out of range)
    ListGet,
    /// dict_get(dict, key) -> value (or unit if absent)
    DictGet,
    /// dict_set(dict, key, val) -> the dict with key=val (mutates in place, returns it)
    DictSet,
    /// dict_remove(dict, key) -> removes the key in place (no-op if absent), returns the dict
    DictRemove,
    /// len(coll) -> element/entry count
    Len,
    /// slice(coll, start, end) -> a sub-list/sub-string (negative indices from the end)
    Slice,
    /// dict_get_or(dict, key, default) -> value or default
    DictGetOr,
    /// list_set(list, idx, val) -> list with list[idx]=val (0-based, in place, always a list —
    /// never a dict key-set). This is the array-element store: constant time, and it does NOT
    /// classify the target as a dict (appended at the END for tag stability).
    ListSet,
}
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum ArrOp {
    /// zeros(d0, d1, …) — a fresh array of the given shape.
    Zeros,
    /// a[i, j, …] — element read (1-based).
    Index,
    /// a[i, len] — 1-based single-index read with an explicit flattened length, so the native
    /// backend bounds-checks against `len` (returns 0 when out of range). Interpreter uses shape.
    IndexBounded,
    /// a[i, j, …] = v — in-place element write (cell-free: mutates the array value).
    Set,
    /// a[i, len] = v — 1-based single-index write with an explicit length guard (native skips the
    /// store when out of range). Interpreter uses shape.
    SetBounded,
    /// sum(a) — sum of the flat data.
    Sum,
    /// a .op b — element-wise broadcast (scalar or same-shape array); `op` selects the binop.
    Bcast(BinOp),
}

impl Inst {
    /// The register this instruction defines, if any.
    pub fn dst(&self) -> Option<Reg> {
        match self {
            Inst::Print(_) => None,
            Inst::NewAgg(r, _) | Inst::AggGet(r, _, _) | Inst::AggSet(r, _, _, _) => Some(*r),
            Inst::NewRec(r, _) | Inst::FieldGet(r, _, _) | Inst::FieldSet(r, _, _, _) => Some(*r),
            Inst::MakeClosure(r, _, _) | Inst::CallInd(r, _, _) | Inst::CallInd2(r, _, _, _) | Inst::Apply(r, _, _) => Some(*r),
            Inst::MakeThunk(r, _, _) | Inst::Force(r, _) => Some(*r),
            Inst::RefNew(r, _) | Inst::RefGet(r, _) => Some(*r),
            Inst::RefSet(_, _) => None,
            // ArrOp writes (Set/SetBounded) do not produce a usable register (dst is a sentinel).
            Inst::ArrOp(_, ArrOp::Set | ArrOp::SetBounded, _) => None,
            Inst::ArrOp(r, _, _) => Some(*r),
            Inst::NewObj(r, _) | Inst::ObjGet(r, _, _) => Some(*r),
            Inst::ObjSet(_, _, _) => None,
            Inst::ObjRelease(_) => None,
            Inst::ObjRetain(_) => None,
            Inst::ObjRoot(_) => None,
            Inst::Schedule(_) => None,
            Inst::SendMsg(_, _) => None,
            Inst::RecvTag(r, _) => Some(*r),
            Inst::RecvAny(r) => Some(*r),
            Inst::MapOp(r, _, _) | Inst::CollOp(r, _, _) => Some(*r),
            Inst::Syscall(r, _) | Inst::MemLoad(r, _) | Inst::MemLoadN(r, _, _) | Inst::MemAlloc(r, _) | Inst::AtomicOp(r, _, _) | Inst::FnAddr(r, _) | Inst::VecOp(r, _, _) | Inst::StrLenBytes(r, _) | Inst::StrCharCount(r, _) | Inst::TyOf(r, _) | Inst::LocalAlloc(r, _) | Inst::LocalGet(r, _, _) => Some(*r),
            Inst::LocalSet(_, _, _) => None,
            Inst::MemStore(_, _) | Inst::MemStoreN(_, _, _) | Inst::CtxSwitch(_, _) | Inst::Tick(_) => None,
            Inst::I64(r, _) | Inst::F64(r, _) | Inst::Bool(r, _) | Inst::Str(r, _) | Inst::Null(r)
            | Inst::Bin(r, _, _, _) | Inst::Neg(r, _) | Inst::Not(r, _)
            | Inst::Copy(r, _) | Inst::Builtin(r, _, _) | Inst::Call(r, _, _) | Inst::CallExtern(r, _, _) | Inst::RecvMsg(r) => Some(*r),
            Inst::SendMsgTo(_, _) => None,
            Inst::Yield(_) => None,
            Inst::GenNew(r, _, _) | Inst::SpawnTask(r, _, _) | Inst::Await(r, _) => Some(*r),
            Inst::GenStep(v, _, _) => Some(*v),
            Inst::SpawnDyn(r, _, _) => Some(*r),
            Inst::HandleNew(r, _, _) | Inst::HandleGet(r, _) | Inst::GcCompact(r, _) | Inst::Select(r, _, _, _) => Some(*r),
            Inst::Raise(_, _) => None,
            Inst::ExcPending(r) | Inst::ExcTakeValue(r) | Inst::ExcTakeTag(r) => Some(*r),
            Inst::TruncI32(r, _) => Some(*r),
            Inst::ProcSpawn(r, _) | Inst::ProcSelf(r) | Inst::ProcRecvIf(r, _) => Some(*r),
            Inst::ProcSend(_, _) => None,
        }
    }
}

impl Inst {
    /// The registers this instruction READS (its operands). Together with [`Inst::dst`] this is the
    /// complete def/use summary a liveness or allocation analysis needs. `dst` is never also in
    /// `uses` for an instruction that overwrites (SSA), so the two are disjoint.
    pub fn uses(&self) -> Vec<Reg> {
        match self {
            Inst::Print(a) => alloc::vec![*a],
            Inst::NewAgg(_, vs) => vs.clone(),
            Inst::AggGet(_, a, b) => alloc::vec![*a, *b],
            Inst::AggSet(_, a, b, c) => alloc::vec![*a, *b, *c],
            Inst::NewRec(_, fields) => fields.iter().map(|(_, r)| *r).collect(),
            Inst::FieldGet(_, r, _) => alloc::vec![*r],
            Inst::FieldSet(_, r, _, v) => alloc::vec![*r, *v],
            Inst::MakeClosure(_, _, caps) => caps.clone(),
            Inst::CallInd(_, f, a) => alloc::vec![*f, *a],
            Inst::CallInd2(_, f, a, b) => alloc::vec![*f, *a, *b],
            Inst::Apply(_, f, args) => {
                let mut v = alloc::vec![*f];
                v.extend_from_slice(args);
                v
            }
            Inst::MakeThunk(_, _, caps) => caps.clone(),
            Inst::Force(_, t) => alloc::vec![*t],
            Inst::RefNew(_, v) => alloc::vec![*v],
            Inst::RefGet(_, c) => alloc::vec![*c],
            Inst::RefSet(c, v) => alloc::vec![*c, *v],
            Inst::ArrOp(_, _, args) => args.clone(),
            Inst::NewObj(_, _) => alloc::vec![],
            Inst::ObjGet(_, o, _) => alloc::vec![*o],
            Inst::ObjSet(o, _, v) => alloc::vec![*o, *v],
            Inst::ObjRelease(o) | Inst::ObjRetain(o) | Inst::ObjRoot(o) => alloc::vec![*o],
            Inst::Schedule(r) => alloc::vec![*r],
            Inst::SendMsg(t, v) => alloc::vec![*t, *v],
            Inst::RecvTag(_, t) => alloc::vec![*t],
            Inst::RecvAny(_) | Inst::Null(_) | Inst::RecvMsg(_) => alloc::vec![],
            Inst::MapOp(_, _, args) | Inst::CollOp(_, _, args) | Inst::Syscall(_, args) => args.clone(),
            Inst::MemLoad(_, a) | Inst::MemLoadN(_, a, _) | Inst::MemAlloc(_, a) => alloc::vec![*a],
            Inst::MemStore(a, v) => alloc::vec![*a, *v],
            Inst::MemStoreN(a, v, _) => alloc::vec![*a, *v],
            Inst::AtomicOp(_, _, args) => args.clone(),
            Inst::FnAddr(_, _) | Inst::Tick(_) => alloc::vec![],
            Inst::VecOp(_, _, args) => args.clone(),
            Inst::StrLenBytes(_, a) | Inst::StrCharCount(_, a) | Inst::TyOf(_, a) => alloc::vec![*a],
            Inst::LocalAlloc(_, _) => alloc::vec![],
            Inst::LocalGet(_, b, i) => alloc::vec![*b, *i],
            Inst::LocalSet(b, i, v) => alloc::vec![*b, *i, *v],
            Inst::CtxSwitch(a, b) => alloc::vec![*a, *b],
            Inst::I64(_, _) | Inst::F64(_, _) | Inst::Bool(_, _) | Inst::Str(_, _) => alloc::vec![],
            Inst::Bin(_, _, a, b) => alloc::vec![*a, *b],
            Inst::Neg(_, a) | Inst::Not(_, a) | Inst::Copy(_, a) => alloc::vec![*a],
            Inst::Builtin(_, _, args) => args.clone(),
            Inst::Call(_, _, args) => args.clone(),
            Inst::CallExtern(_, _, args) => args.clone(),
            Inst::SendMsgTo(t, v) => alloc::vec![*t, *v],
            Inst::Yield(v) => alloc::vec![*v],
            Inst::GenNew(_, _, args) => args.clone(),
            Inst::GenStep(v, g, _) => alloc::vec![*v, *g],
            Inst::SpawnTask(_, _, args) => args.clone(),
            Inst::Await(h, _) => alloc::vec![*h],
            Inst::SpawnDyn(_, _, args) => args.clone(),
            Inst::HandleNew(_, p, _) => alloc::vec![*p],
            Inst::HandleGet(_, h) => alloc::vec![*h],
            Inst::GcCompact(_, roots) => alloc::vec![*roots],
            Inst::Select(_, c, a, b) => alloc::vec![*c, *a, *b],
            Inst::Raise(v, t) => alloc::vec![*v, *t],
            Inst::ExcPending(_) | Inst::ExcTakeValue(_) | Inst::ExcTakeTag(_) => alloc::vec![],
            Inst::TruncI32(_, a) => alloc::vec![*a],
            Inst::ProcSpawn(_, c) => alloc::vec![*c],
            Inst::ProcSelf(_) => alloc::vec![],
            Inst::ProcSend(p, v) => alloc::vec![*p, *v],
            Inst::ProcRecvIf(_, p) => alloc::vec![*p],
        }
    }

    /// True when the instruction can have an observable effect beyond producing its destination —
    /// printing, stores, calls, control/messaging, allocation-with-identity, exceptions. Dead-code
    /// elimination keeps any instruction for which this is true regardless of whether its result is
    /// used.
    pub fn has_side_effect(&self) -> bool {
        match self {
            // Pure value producers (safe to drop when their destination is unused).
            Inst::I64(..) | Inst::F64(..) | Inst::Bool(..) | Inst::Str(..) | Inst::Null(..)
            | Inst::Copy(..) | Inst::Neg(..) | Inst::Not(..) | Inst::Bin(..) | Inst::Select(..)
            | Inst::TruncI32(..) | Inst::TyOf(..) | Inst::StrLenBytes(..) | Inst::StrCharCount(..)
            | Inst::ObjGet(..) | Inst::FieldGet(..) | Inst::AggGet(..)
            | Inst::VecOp(..) | Inst::MapOp(..) | Inst::MemLoad(..)
            | Inst::MemLoadN(..) | Inst::LocalGet(..) | Inst::HandleGet(..) | Inst::RefGet(..)
            | Inst::GenStep(..) | Inst::Await(..) => false,
            // Array element WRITES mutate in place (dst is a sentinel, never used) — keep them.
            Inst::ArrOp(_, ArrOp::Set | ArrOp::SetBounded, _) => true,
            Inst::ArrOp(..) => false,
            // Collection element/key mutations happen in place even when the returned handle is
            // unused (e.g. `CollOp(ListSet, [iter, 1, next])` advancing an iterator index, or
            // `DictSet`/`DictRemove`): they must survive DCE.
            Inst::CollOp(_, crate::CollOp::ListSet | crate::CollOp::DictSet | crate::CollOp::DictRemove, _) => true,
            Inst::CollOp(..) => false,
            // Everything else may observe or mutate state.
            _ => true,
        }
    }
}

/// Block terminator (control flow).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Term {
    /// Unconditional jump; `args` bind the destination block's parameters.
    Jmp(BlockId, Vec<Reg>),
    /// If `cond` then jump `t` (with args) else jump `f` (with args).
    Br(Reg, BlockId, Vec<Reg>, BlockId, Vec<Reg>),
    /// Return `reg`.
    Ret(Reg),
    /// End of the entry function (program halt); value is ignored.
    Halt,
}

/// A basic block: parameters (phi inputs), straight-line instructions, a terminator.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Block {
    /// Block parameters — the SSA phi. A jump into this block supplies their values.
    pub params: Vec<Reg>,
    pub insts: Vec<Inst>,
    pub term: Term,
}

/// A function in SSA form. `blocks[0]` is the entry (its `params` are the function params).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Func {
    pub name: String,
    pub blocks: Vec<Block>,
    /// Static type of every register (indexed by `Reg`); length == number of registers.
    pub types: Vec<Ty>,
    /// True when the source declared this function as an exported entry of the native module
    /// (`export fn` / `export` modifier). Backends expose exported functions under their source
    /// name using the target's foreign ABI; the language-level `main` entry is unaffected.
    #[serde(default)]
    pub is_export: bool,
    /// Literal trailing default argument values (indexed by parameter position; `None` for a
    /// parameter without a default). Frontends fill this from source defaults (`int b = 5`);
    /// MIR lowering propagates it into `MProgram::default_args` so backends can expand omitted
    /// call-site arguments.
    #[serde(default)]
    pub defaults: Vec<Option<i64>>,
    /// Semantic type names of the function's parameters (`""` = unknown/scalar): a frontend
    /// fills this from declared parameter types (e.g. `struct P p` -> `"P"`) so backends can
    /// lower by-value aggregate parameters even when the callee never accesses a field.
    /// MIR lowering propagates it into `MProgram::reg_notes` (`agg:<Type>` notes).
    #[serde(default)]
    pub param_types: Vec<String>,
}

impl Func {
    pub fn nregs(&self) -> usize {
        self.types.len()
    }
}

/// A whole program: functions (index 0 = entry/main).
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Program {
    pub funcs: Vec<Func>,
    /// Optional **precise-GC safepoints**, keyed by function index. A `SafePoint` records a
    /// program point where a collection may run and the exact set of live reference registers
    /// there, so a tracing collector can scan an exact root set. Empty for languages that do not
    /// need precise roots. `serde(default)` keeps older encodings (field absent) decodable.
    #[serde(default)]
    pub safe_points: alloc::collections::BTreeMap<u16, Vec<SafePoint>>,
    /// Names of functions explicitly exported to foreign callers (`export fn f` => `"f"`). The
    /// function index is resolved by name at the point a backend emits its export table. Empty
    /// means only the default `main` entry is exposed.
    #[serde(default)]
    pub exports: Vec<String>,
    /// Type definitions preserved from the frontend (user classes/structs/interfaces/records and
    /// **external hosted types** such as `java.util.HashMap`). Descriptive metadata for backends
    /// and optimizers: the instructions still carry opaque handles, but this table lets a backend
    /// recover which object shape / field types a handle has (alias analysis, SROA, host ABI).
    #[serde(default)]
    pub types: Vec<TypeDef>,
    /// Signatures of external/foreign symbols referenced by `CallExtern` (e.g. an `ext/jvm/...`
    /// symbol and its real parameter/return types + machine descriptor). Backends can use this to
    /// lower calls with precise host signatures instead of guessing from the symbol string alone.
    #[serde(default)]
    pub extern_sigs: alloc::collections::BTreeMap<String, FnSig>,
    /// The memory/allocation model the frontend targets (`gc`, `arc`, `manual`, ...). Descriptive:
    /// the instructions themselves express it (`ObjRetain`/`ObjRelease`, `MemAlloc`, ...), and this
    /// field lets a backend that offers choices (e.g. a precise GC or an RC runtime) select the
    /// matching strategy.
    #[serde(default)]
    pub memory: MemoryKind,
}

/// The memory/reclamation strategy a frontend targets (descriptive metadata, not an instruction).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum MemoryKind {
    #[default]
    Unknown,
    /// Tracing garbage collector (Java/C#/Go/...).
    Gc,
    /// Reference counting (Swift/C++/...).
    Arc,
    /// Manual memory management (C/Zig/...).
    Manual,
    /// Ownership / linear types (Rust-like; no runtime reclamation).
    Ownership,
    /// Dynamic reference-counted / cycle-tolerant runtime (Python/JS/...).
    Dynamic,
}

/// What kind of named type a [`TypeDef`] describes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub enum TypeKind {
    #[default]
    Class,
    Struct,
    Interface,
    Record,
    Enum,
    /// A hosted/platform type outside the program (e.g. `java.util.HashMap`, `System.Text.StringBuilder`).
    External,
}

/// A named type definition preserved from the frontend (or registered for an external type).
#[derive(Clone, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct TypeDef {
    pub id: u32,
    pub name: String,
    pub kind: TypeKind,
    /// Base class id (`None` for root classes / interfaces).
    #[serde(default)]
    pub base: Option<u32>,
    /// Implemented interface ids.
    #[serde(default)]
    pub ifaces: Vec<u32>,
    /// Declared fields in layout order: `(name, semantic type)`.
    #[serde(default)]
    pub fields: Vec<(String, TyRef)>,
    /// Declared methods: `(name, signature)`.
    #[serde(default)]
    pub methods: Vec<(String, FnSig)>,
    /// True when a value of this type is a reference (hosted object / class instance) rather than
    /// a flat value.
    #[serde(default)]
    pub is_ref: bool,
}

/// A semantic (type-level) reference: the shape of a value as the frontend knew it. Unlike `Ty`
/// this can name user/external types and mention container element types.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TyRef {
    /// A scalar with an HIR [`Ty`] (ints/floats/bool/str/unit).
    Scalar(Ty),
    /// A named type: index into `Program::types`.
    Named(u32),
    /// A type name not yet resolved to a `TypeDef` (e.g. an external class name).
    Name(String),
    /// A list/array with element type.
    List(Box<TyRef>),
    /// A map/dict with key and value types.
    Map(Box<TyRef>, Box<TyRef>),
    /// A function/closure value.
    Fn(Box<FnSig>),
    /// Unknown / erased.
    Any,
}

impl Default for TyRef {
    fn default() -> Self { TyRef::Any }
}

/// A function signature in semantic (type-level) form.
#[derive(Clone, Debug, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
pub struct FnSig {
    #[serde(default)]
    pub params: Vec<TyRef>,
    #[serde(default)]
    pub ret: TyRef,
    /// Optional machine-level descriptor (e.g. a JVM method descriptor `(J)Ljava/lang/String;`,
    /// or a C ABI symbol name) when the type comes from a hosted platform. Empty for plain
    /// language functions.
    #[serde(default)]
    pub abi: String,
    /// Optional opaque attributes as `(name, value)` pairs (e.g. `noalias`, `nounwind`,
    /// `pure`, `align=8`); backends may translate them to their own annotation format.
    #[serde(default)]
    pub attrs: Vec<(String, String)>,
}

/// A precise-GC safepoint: `(block, inst)` where a collection may start, plus the live reference
/// registers at that point (the exact root set a collector scans).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SafePoint {
    pub block: u32,
    /// Instruction index within the block at which the collection may run.
    pub inst: u32,
    /// Registers holding a live GC reference at this point.
    pub roots: Vec<Reg>,
}

impl Program {
    /// Serialize to a compact byte form (postcard) for crossing the wasm plugin ABI.
    pub fn encode(&self) -> Result<Vec<u8>, String> {
        postcard::to_allocvec(self).map_err(|e| alloc::format!("encode program: {}", e))
    }
    /// Decode a program produced by [`Program::encode`].
    pub fn decode(bytes: &[u8]) -> Result<Program, String> {
        postcard::from_bytes(bytes).map_err(|e| alloc::format!("decode program: {}", e))
    }
}

impl Program {
    pub fn find(&self, name: &str) -> Option<u16> {
        self.funcs.iter().position(|f| f.name == name).map(|i| i as u16)
    }

    /// **Link** another SSA program (typically a Flint-written stdlib module) into this one.
    /// Every function of `module` is added under `format!("{prefix}{}", f.name)` (so its
    /// internal calls stay consistent), then all `CallExtern(name, …)` in BOTH this program
    /// and the module are rewritten to plain `Call` (by name) or, for qualified names, to the
    /// mangled local index. This is the SSA-level equivalent of `--import` and makes any
    /// family language able to reuse a Flint module regardless of its own calling convention.
    pub fn link(&mut self, prefix: &str, module: Program) -> Result<(), String> {
        // Append the module's functions (names mangled by the prefix). Their INTERNAL
        // Call/MakeClosure/FnAddr targets are program-relative, so shift them by `base`.
        let base = self.funcs.len() as u16;
        for mut f in module.funcs {
            f.name = alloc::format!("{}{}", prefix, f.name);
            for b in &mut f.blocks {
                for ins in &mut b.insts {
                    match ins {
                        Inst::Call(_, t, _) | Inst::MakeClosure(_, t, _) | Inst::FnAddr(_, t) => *t += base,
                        _ => {}
                    }
                }
            }
            self.funcs.push(f);
        }
        // Build a fresh name->index map and rewrite every Call/CallExtern to an index.
        let name_to_idx: alloc::collections::BTreeMap<String, u16> =
            self.funcs.iter().enumerate().map(|(i, f)| (f.name.clone(), i as u16)).collect();
        for f in &mut self.funcs {
            for b in &mut f.blocks {
                for ins in &mut b.insts {
                    if let Inst::CallExtern(dst, name, args) = ins.clone() {
                        // Try the exact name (host already-qualified), else the mangled module one.
                        let target = name_to_idx.get(&name)
                            .or_else(|| name_to_idx.get(&alloc::format!("{}{}", prefix, name)))
                            .copied();
                        match target {
                            Some(t) => { *ins = Inst::Call(dst, t, args); }
                            None => return Err(alloc::format!("unresolved extern fn `{}`", name)),
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Convenience: link and return a new program (host + one module).
    pub fn linked_with(mut self, prefix: &str, module: Program) -> Result<Program, String> {
        self.link(prefix, module)?;
        Ok(self)
    }
}

pub struct FnBuilder {
    name: String,
    is_export: bool,
    types: Vec<Ty>,
    blocks: Vec<Block>,
    /// Current block being filled.
    cur: BlockId,
    /// Current variable environment: name -> Reg.
    env: BTreeMap<String, Reg>,
    /// Whether the current block already has a terminator.
    terminated: bool,
    /// Loop context stack for break/continue: (loop head id, exit id, param names).
    loops: Vec<(BlockId, BlockId, Vec<(String, Ty)>)>,
    /// Try/catch stack: (catch block id, catch block param names). `throw` jumps to the innermost.
    tries: Vec<(BlockId, Vec<(String, Ty)>)>,
    /// Active `try_pending` catch blocks: after each call instruction the builder branches here
    /// if the runtime pending-exception flag is set (cross-function exception propagation).
    pending_checks: Vec<(BlockId, Vec<(String, Ty)>)>,
    /// Indices of generator functions (callers collect yields into a list).
    pub gens: alloc::collections::BTreeSet<u16>,
    /// Type-name -> the set of concrete type names that satisfy `is <type>` (the type itself
    /// plus all of its transitive subtypes). Populated by frontends that have inheritance (Kael);
    /// empty elsewhere. Used to lower a runtime type test into membership over the descendant set.
    pub subtypes: BTreeMap<String, Vec<String>>,
}

impl FnBuilder {
    /// Start a function. `params` are the entry block's parameters (the function args).
    /// Mark this function as exported to foreign callers.
    pub fn set_export(&mut self, yes: bool) -> &mut Self { self.is_export = yes; self }
    pub fn new(name: &str, params: &[(&str, Ty)]) -> Self {
        let mut types = Vec::new();
        let mut pregs = Vec::new();
        let mut env = BTreeMap::new();
        for (pname, ty) in params {
            let r = types.len() as Reg;
            types.push(*ty);
            pregs.push(r);
            env.insert(String::from(*pname), r);
        }
        let blocks = alloc::vec![Block { params: pregs, insts: Vec::new(), term: Term::Halt }];
        FnBuilder { name: String::from(name), is_export: false, types, blocks, cur: 0, env, terminated: false, loops: Vec::new(), tries: Vec::new(), gens: alloc::collections::BTreeSet::new(), subtypes: BTreeMap::new(), pending_checks: Vec::new() }
    }

    fn fresh(&mut self, ty: Ty) -> Reg {
        let r = self.types.len() as Reg;
        self.types.push(ty);
        r
    }

    fn new_block(&mut self, params: &[(String, Ty)]) -> (BlockId, Vec<Reg>) {
        // allocate param registers first (types), then the block.
        let mut pregs = Vec::with_capacity(params.len());
        for (_, ty) in params {
            pregs.push(self.fresh(*ty));
        }
        let id = self.blocks.len() as BlockId;
        self.blocks.push(Block { params: pregs.clone(), insts: Vec::new(), term: Term::Halt });
        (id, pregs)
    }

    fn snapshot_env(&self) -> Vec<(String, Ty, Reg)> {
        self.env.iter().map(|(k, r)| (k.clone(), self.types[*r as usize], *r)).collect()
    }

    fn set_env_regs(&mut self, names: &[(String, Ty)], regs: &[Reg]) {
        // Each block's environment is EXACTLY its parameters — clear first so variables
        // introduced inside another block (loop body / branch) never leak across the edge.
        self.env.clear();
        for ((n, _), r) in names.iter().zip(regs) {
            self.env.insert(n.clone(), *r);
        }
    }

    // ---- values ----

    pub fn const_i64(&mut self, v: i64) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::I64(r, v));
        r
    }
    /// A constant whose *register type is I32*, so arithmetic on it stays 32-bit at the backend
    /// (no separate `TruncI32` needed — the type carries the width).
    pub fn const_i32(&mut self, v: i32) -> Reg {
        let r = self.fresh(Ty::I32);
        self.push(Inst::I64(r, v as i64));
        r
    }
    /// Re-tag an existing value as a string-typed register *by type*: emits `dst = Copy src`
    /// with `dst: Str`. No runtime conversion — the producer guarantees the word is a string
    /// handle (e.g. a dynamically dispatched interface method whose declared return is String).
    pub fn as_str(&mut self, src: Reg) -> Reg {
        if matches!(self.types.get(src as usize), Some(Ty::Str)) {
            return src;
        }
        let r = self.fresh(Ty::Str);
        self.push(Inst::Copy(r, src));
        r
    }
    /// Coerce an existing value to a 32-bit int *by type*: emit `dst = Copy src` with `dst: I32`.
    /// Backends that honor register width (native narrow path, interpreter) then wrap to 32 bits at
    /// every use; backends that only track 64-bit words still get correct results because the
    /// producer is responsible for keeping the value in range. This replaces a `TruncI32` at
    /// assignment boundaries with zero extra instructions when the source is already I32.
    pub fn as_i32(&mut self, src: Reg) -> Reg {
        if matches!(self.types.get(src as usize), Some(Ty::I32)) {
            return src;
        }
        let r = self.fresh(Ty::I32);
        self.push(Inst::Copy(r, src));
        r
    }
    /// A float64 constant, stored as its IEEE-754 bit pattern (register typed `F64`).
    pub fn const_f64(&mut self, v: f64) -> Reg {
        let r = self.fresh(Ty::F64);
        self.push(Inst::F64(r, v.to_bits()));
        r
    }
    pub fn const_bool(&mut self, v: bool) -> Reg {
        let r = self.fresh(Ty::Bool);
        self.push(Inst::Bool(r, v));
        r
    }
    /// `dst = null` (the absent value, distinct from 0).
    pub fn const_null(&mut self) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::Null(r));
        r
    }
    pub fn const_str(&mut self, s: &str) -> Reg {
        let r = self.fresh(Ty::Str);
        self.push(Inst::Str(r, String::from(s)));
        r
    }
    pub fn bin(&mut self, op: BinOp, a: Reg, b: Reg) -> Reg {
        let ty = if op.is_compare() || matches!(op, BinOp::And | BinOp::Or) { Ty::Bool } else { self.types[a as usize] };
        let r = self.fresh(ty);
        self.push(Inst::Bin(r, op, a, b));
        // Division/modulo by zero raises a runtime exception (Kotlin ArithmeticException):
        // inside a pending-exception try, branch to its catch block.
        if matches!(op, BinOp::Div | BinOp::Mod | BinOp::DivU | BinOp::ModU) {
            self.emit_pending_check();
        }
        r
    }
    pub fn neg(&mut self, a: Reg) -> Reg {
        // Preserve the operand's float width so float negation stays F64/F32 at lowering.
        let ty = self.types.get(a as usize).copied().unwrap_or(Ty::I64);
        let ty = if ty.is_float() { ty } else { Ty::I64 };
        let r = self.fresh(ty);
        self.push(Inst::Neg(r, a));
        r
    }
    pub fn not(&mut self, a: Reg) -> Reg {
        let r = self.fresh(Ty::Bool);
        self.push(Inst::Not(r, a));
        r
    }
    pub fn builtin(&mut self, b: B, args: &[Reg], ty: Ty) -> Reg {
        let r = self.fresh(ty);
        self.push(Inst::Builtin(r, b, args.to_vec()));
        r
    }
    /// Call a function by name (resolved at link time against imported modules).
    pub fn call_extern(&mut self, name: &str, args: &[Reg], ty: Ty) -> Reg {
        let r = self.fresh(ty);
        self.push(Inst::CallExtern(r, String::from(name), args.to_vec()));
        self.emit_pending_check();
        r
    }
    pub fn call(&mut self, fidx: u16, args: &[Reg], ty: Ty) -> Reg {
        let r = self.fresh(ty);
        self.push(Inst::Call(r, fidx, args.to_vec()));
        self.emit_pending_check();
        r
    }

    /// After a call, if we are inside a `try_pending`, branch to its catch block when the runtime
    /// pending-exception flag is set. The catch block expects `(pre…, exc, etag)`; we snapshot the
    /// current env for the `pre` prefix and append the value (consumed) and tag.
    fn emit_pending_check(&mut self) {
        let Some((catch_id, catch_names)) = self.pending_checks.last().cloned() else { return; };
        if self.terminated { return; }
        let pre = self.snapshot_env();
        let pend = self.exc_pending();
        // Read the tag (non-consuming) BEFORE the value (consuming) so both survive.
        let tag = self.exc_take_tag();
        let val = self.exc_take_value();
        // The catch block was created with the env snapshot at `try` entry; variables defined
        // inside the try body are not part of it. Feed only the catch block's prefix params.
        let pre_len = catch_names.len().saturating_sub(2);
        let mut cargs: Vec<Reg> = Vec::with_capacity(catch_names.len());
        for (n, _) in catch_names.iter().take(pre_len) {
            cargs.push(*self.env.get(n).unwrap_or(&0));
        }
        cargs.push(val);
        cargs.push(tag);
        let names: Vec<(String, Ty)> = pre.iter().map(|(n, t, _)| (n.clone(), *t)).collect();
        let (cont_id, cont_regs) = self.new_block(&names);
        let jmp_args: Vec<Reg> = pre.iter().map(|(_, _, r)| *r).collect();
        self.set_term(Term::Br(pend, catch_id, cargs, cont_id, jmp_args));
        self.enter_block(cont_id, &names, &cont_regs);
    }

    pub fn print(&mut self, a: Reg) {
        self.push(Inst::Print(a));
    }
    /// `dst = new aggregate [vals…]`.
    pub fn new_agg(&mut self, vals: &[Reg]) -> Reg {
        let r = self.fresh(Ty::Unit); // aggregates are dynamically-typed; type tracked loosely
        self.push(Inst::NewAgg(r, vals.to_vec()));
        r
    }
    /// `dst = agg[idx]`.
    pub fn agg_get(&mut self, agg: Reg, idx: Reg) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::AggGet(r, agg, idx));
        r
    }
    /// `dst = rec with .name = val` (functional update).
    pub fn agg_set(&mut self, agg: Reg, idx: Reg, val: Reg) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::AggSet(r, agg, idx, val));
        r
    }
    /// `dst = new record {name: val, …}`.
    pub fn new_rec(&mut self, fields: &[(&str, Reg)]) -> Reg {
        let r = self.fresh(Ty::Unit);
        let v: Vec<(String, Reg)> = fields.iter().map(|(k, r)| (String::from(*k), *r)).collect();
        self.push(Inst::NewRec(r, v));
        r
    }
    /// `dst = rec.name`.
    pub fn field_get(&mut self, rec: Reg, name: &str) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::FieldGet(r, rec, String::from(name)));
        r
    }
    /// `dst = rec with .name = val` (functional update).
    pub fn field_set(&mut self, rec: Reg, name: &str, val: Reg) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::FieldSet(r, rec, String::from(name), val));
        r
    }
    /// `dst = closure(func, captured…)`.
    pub fn make_closure(&mut self, fidx: u16, caps: &[Reg]) -> Reg {
        // A NON-capturing closure is just its function index (an i64 scalar). A CAPTURING closure
        // carries an environment, so it is a reference value (Unit) — a {fidx, caps…} aggregate on
        // every backend.
        let ty = if caps.is_empty() { Ty::I64 } else { Ty::Unit };
        let r = self.fresh(ty);
        self.push(Inst::MakeClosure(r, fidx, caps.to_vec()));
        r
    }
    /// `dst = f(arg)` for a closure value.
    pub fn call_ind(&mut self, f: Reg, arg: Reg) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::CallInd(r, f, arg));
        self.emit_pending_check();
        r
    }
    pub fn call_ind2(&mut self, f: Reg, a: Reg, b: Reg) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::CallInd2(r, f, a, b));
        self.emit_pending_check();
        r
    }
    /// Call a first-class closure value with an arbitrary argument list (caps first).
    pub fn apply(&mut self, f: Reg, args: &[Reg]) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::Apply(r, f, args.to_vec()));
        self.emit_pending_check();
        r
    }
    /// `dst = thunk(func, captured…)`.
    pub fn make_thunk(&mut self, fidx: u16, caps: &[Reg]) -> Reg {
        // A non-capturing thunk is its function index (i64); a capturing one is a reference.
        let r = self.fresh(if caps.is_empty() { Ty::I64 } else { Ty::Unit });
        self.push(Inst::MakeThunk(r, fidx, caps.to_vec()));
        r
    }
    /// `dst = force(thunk)`.
    pub fn force(&mut self, t: Reg) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::Force(r, t));
        r
    }
    /// `dst = new ref cell holding val`.
    pub fn ref_new(&mut self, val: Reg) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::RefNew(r, val));
        r
    }
    /// `dst = *cell`.
    pub fn ref_get(&mut self, cell: Reg) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::RefGet(r, cell));
        r
    }
    /// `*cell = val`.
    pub fn ref_set(&mut self, cell: Reg, val: Reg) {
        self.push(Inst::RefSet(cell, val));
    }
    /// Set a cell's value and return the cell handle (convenience for chained writes).
    pub fn ref_set_ret(&mut self, cell: Reg, val: Reg) -> Reg {
        self.push(Inst::RefSet(cell, val));
        cell
    }
    /// `dst = zeros(d0, …)`.
    pub fn zeros(&mut self, dims: &[Reg]) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::ArrOp(r, ArrOp::Zeros, dims.to_vec()));
        r
    }
    /// `dst = a[i, j, …]` (args = array then indices). The interpreter bounds-checks via the array's
    /// shape; native has no shape metadata, so callers that know the length should use /// `arr_index_bounded` to also pass it for a native-side guard.
    pub fn arr_index(&mut self, args: &[Reg]) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::ArrOp(r, ArrOp::Index, args.to_vec()));
        r
    }
    /// `dst = a[i]` with an explicit flattened length `len` as the LAST operand, so the native
    /// backend can bounds-check 1-based index `i` against `len` (return 0 when out of range instead
    /// of reading arbitrary memory). The interpreter ignores the trailing len (it uses the shape).
    pub fn arr_index_bounded(&mut self, arr: Reg, idx: Reg, len: Reg) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::ArrOp(r, ArrOp::IndexBounded, alloc::vec![arr, idx, len]));
        r
    }
    /// `a[i, j, …] = v` (args = array, indices…, value).
    pub fn arr_set(&mut self, args: &[Reg]) {
        self.push(Inst::ArrOp(u32::MAX, ArrOp::Set, args.to_vec()));
    }
    /// `a[i] = v` with an explicit length guard (see `arr_index_bounded`). Operands: arr, idx, len, value.
    pub fn arr_set_bounded(&mut self, arr: Reg, idx: Reg, len: Reg, val: Reg) {
        self.push(Inst::ArrOp(u32::MAX, ArrOp::SetBounded, alloc::vec![arr, idx, len, val]));
    }
    /// `dst = sum(a)`.
    pub fn arr_sum(&mut self, a: Reg) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::ArrOp(r, ArrOp::Sum, alloc::vec![a]));
        r
    }
    /// `dst = a .op b`.
    pub fn arr_bcast(&mut self, op: BinOp, a: Reg, b: Reg) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::ArrOp(r, ArrOp::Bcast(op), alloc::vec![a, b]));
        r
    }
    /// `dst = new object {fields}`.
    pub fn new_obj(&mut self, fields: &[&str]) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::NewObj(r, fields.iter().map(|s| String::from(*s)).collect()));
        r
    }
    /// `dst = obj.name` (a field value; numeric fields are i64).
    pub fn obj_get(&mut self, obj: Reg, name: &str) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::ObjGet(r, obj, String::from(name)));
        r
    }
    /// `dst = obj.name` typed as `ty` (e.g. a string-valued hidden field such as a Dart reified
    /// type-argument slot). No new instruction: only the destination register's static type
    /// differs, so all backends word-copy the slot and string operations see `Ty::Str`.
    pub fn obj_get_typed(&mut self, obj: Reg, name: &str, ty: Ty) -> Reg {
        let r = self.fresh(ty);
        self.push(Inst::ObjGet(r, obj, String::from(name)));
        r
    }
    /// `obj.name = val`.
    pub fn obj_set(&mut self, obj: Reg, name: &str, val: Reg) {
        self.push(Inst::ObjSet(obj, String::from(name), val));
    }
    /// Release one strong ref to an identity object.
    pub fn obj_release(&mut self, obj: Reg) {
        self.push(Inst::ObjRelease(obj));
    }
    /// Retain one strong ref to an identity object (balances an alias / param ownership).
    pub fn obj_retain(&mut self, obj: Reg) {
        self.push(Inst::ObjRetain(obj));
    }
    /// Mark an object as a GC root.
    pub fn obj_root(&mut self, obj: Reg) {
        self.push(Inst::ObjRoot(obj));
    }
    /// Enqueue a closure as a microtask.
    pub fn schedule(&mut self, clo: Reg) {
        self.push(Inst::Schedule(clo));
    }
    /// Enqueue a tagged message (tag is a str reg, val an int reg).
    /// `send(to_domain, value)` — deliver to another domain's mailbox.
    pub fn send_msg_to(&mut self, to: Reg, val: Reg) {
        self.push(Inst::SendMsgTo(to, val));
    }
    /// `dst = recv()` — take a message from this domain's mailbox (yields if empty).
    pub fn recv_msg(&mut self) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::RecvMsg(r));
        r
    }
    /// `dst = gen_new(func, args…)` — a suspended generator over `func`.
    pub fn gen_new(&mut self, fidx: u16, args: &[Reg]) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::GenNew(r, fidx, args.to_vec()));
        r
    }
    /// `(dst, found) = gen_step(gen)` — resume a generator: `dst` is the yielded value,
    /// `found` is 1 if it yielded or 0 when exhausted.
    pub fn gen_step(&mut self, gen: Reg) -> (Reg, Reg) {
        let v = self.fresh(Ty::I64);
        let f = self.fresh(Ty::I64);
        self.push(Inst::GenStep(v, f, gen));
        (v, f)
    }
    /// Suspend the current generator, yielding `val`.
    pub fn yield_val(&mut self, val: Reg) {
        self.push(Inst::Yield(val));
    }
    /// `dst = spawn(func, args…)` — schedule a task; yields its handle.
    pub fn spawn_task(&mut self, fidx: u16, args: &[Reg]) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::SpawnTask(r, fidx, args.to_vec()));
        r
    }
    /// `dst = await(handle)` — run a task to completion, producing its result.
    pub fn await_task(&mut self, handle: Reg) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::Await(r, handle));
        r
    }
    pub fn send_msg(&mut self, tag: Reg, val: Reg) {
        self.push(Inst::SendMsg(tag, val));
    }
    /// `dst = recv {tag}`.
    pub fn recv_tag(&mut self, tag: Reg) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::RecvTag(r, tag));
        r
    }
    /// `dst = recv` (any).
    pub fn recv_any(&mut self) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::RecvAny(r));
        r
    }
    /// `dst = spawn(closure)` — start a new process running the closure (async); yields its pid.
    pub fn proc_spawn(&mut self, clo: Reg) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::ProcSpawn(r, clo));
        r
    }
    /// `dst = self()` — current process id.
    pub fn proc_self(&mut self) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::ProcSelf(r));
        r
    }
    /// `send(pid, value)` — enqueue a value into process `pid`'s private mailbox.
    pub fn proc_send(&mut self, pid: Reg, val: Reg) {
        self.push(Inst::ProcSend(pid, val));
    }
    /// `dst = recv_if(pred)` — blocking selective receive; yields `[index, message]`.
    pub fn proc_recv_if(&mut self, pred: Reg) -> Reg {
        let r = self.fresh(Ty::Unit);
        self.push(Inst::ProcRecvIf(r, pred));
        r
    }
    /// dynamic list/dict op (Opal containers).
    pub fn coll_op(&mut self, op: CollOp, args: &[Reg]) -> Reg {
        let ty = match op {
            // These produce/replace a collection (a reference value).
            CollOp::NewList | CollOp::NewDict | CollOp::Concat | CollOp::Slice
            | CollOp::DictSet | CollOp::DictRemove | CollOp::ListSet => Ty::Unit,
            // Scalar reads.
            _ => Ty::I64,
        };
        self.coll_op_ty(op, args, ty)
    }

    /// Like [`Self::coll_op`] but with an explicit result type. Used when the element type must be
    /// reflected in the destination register — e.g. `String[] arr; arr[0]` yields a `Str`, not an
    /// i64, so typed backends load the right (reference) slot and skip numeric unboxing.
    pub fn coll_op_ty(&mut self, op: CollOp, args: &[Reg], ty: Ty) -> Reg {
        let r = self.fresh(ty);
        self.push(Inst::CollOp(r, op, args.to_vec()));
        r
    }
    /// persistent map/collection op.
    pub fn map_op(&mut self, op: MapKind, args: &[Reg]) -> Reg {
        // New/Assoc produce a map (reference); Get/Count are scalars.
        let ty = match op { MapKind::New | MapKind::Assoc => Ty::Unit, _ => Ty::I64 };
        let r = self.fresh(ty);
        self.push(Inst::MapOp(r, op, args.to_vec()));
        r
    }
    /// `dst = syscall(nr, a…)`.
    pub fn syscall(&mut self, args: &[Reg]) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::Syscall(r, args.to_vec()));
        r
    }
    /// `dst = load_i64(addr)`.
    pub fn mem_load(&mut self, addr: Reg) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::MemLoad(r, addr));
        r
    }
    /// `store_i64(addr, val)`.
    pub fn mem_store(&mut self, addr: Reg, val: Reg) {
        self.push(Inst::MemStore(addr, val));
    }
    /// `dst = load_<width>(addr)` — width ∈ {1,2,4,8}, zero-extended to i64.
    pub fn mem_load_n(&mut self, addr: Reg, width: u8) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::MemLoadN(r, addr, width));
        r
    }
    /// `store_<width>(addr, val)` — write the low `width` bytes of `val`.
    pub fn mem_store_n(&mut self, addr: Reg, val: Reg, width: u8) {
        self.push(Inst::MemStoreN(addr, val, width));
    }
    /// `dst = alloc(nfields)` — memory-backed object base address.
    /// An atomic op; returns its result register ( returns 0).
    pub fn atomic_op(&mut self, op: AtomicOp, args: &[Reg]) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::AtomicOp(r, op, args.to_vec()));
        r
    }
    pub fn mem_alloc(&mut self, nfields: u32) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::MemAlloc(r, nfields));
        r
    }
    /// `dst = atomic op(args…)`.
    pub fn atomic(&mut self, op: AtomicOp, args: &[Reg]) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::AtomicOp(r, op, args.to_vec()));
        r
    }
    /// `dst = &func`.
    pub fn fn_addr(&mut self, fidx: u16) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::FnAddr(r, fidx));
        r
    }
    /// `ctx_switch(save_slot, next_sp)`.
    pub fn ctx_switch(&mut self, save: Reg, sp: Reg) {
        self.push(Inst::CtxSwitch(save, sp));
    }
    /// `tick(hook)` — a cooperative preemption point; calls `hook()` (a scheduler fn pointer)
    /// if non-zero. Build the pointer with `fn_addr`/`faddr_of`.
    pub fn tick(&mut self, hook: Reg) {
        self.push(Inst::Tick(hook));
    }
    /// growable-vector op.
    pub fn vec_op(&mut self, op: VecOp, args: &[Reg]) -> Reg {
        // New/Push produce a vector handle (reference); Len/Get/Set are scalars.
        let ty = match op { VecOp::New | VecOp::Push => Ty::Unit, _ => Ty::I64 };
        let r = self.fresh(ty);
        self.push(Inst::VecOp(r, op, args.to_vec()));
        r
    }
    /// `dst = byte_len(s)`.
    pub fn str_len_bytes(&mut self, a: Reg) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::StrLenBytes(r, a));
        r
    }
    /// `dst = char_count(s)`.
    /// `dst = ty_tag(v)` — runtime type tag (0 Int, 1 Bool, 2 Array) for multiple dispatch.
    pub fn ty_tag(&mut self, a: Reg) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::TyOf(r, a));
        r
    }
    /// Multiple-dispatch call. `tags[i]` is the runtime type tag of `args[i]` (0 Int, 1 Bool,
    /// 2 Array). `cands` is `(param-tag-vec, ssafn)` for the method name, tried in order; the
    /// first whose param tags all match the runtime tags is called. If none match, a runtime
    /// error is raised. Returns the call's result register.
    pub fn dispatch_chain(
        &mut self,
        tags: &[Reg],
        cands: &[(alloc::vec::Vec<u8>, u16)],
        args: &[Reg],
    ) -> Result<Reg, SsaError> {
        let z = self.const_i64(0);
        let out_cell = self.ref_new(z);
        self.dispatch_from(tags, cands, args, out_cell)?;
        Ok(self.ref_get(out_cell))
    }

    fn dispatch_from(
        &mut self,
        tags: &[Reg],
        cands: &[(alloc::vec::Vec<u8>, u16)],
        args: &[Reg],
        out_cell: Reg,
    ) -> Result<(), SsaError> {
        if cands.is_empty() {
            // No method matches: raise a RUNTIME error (division by zero) so the program
            // traps at execution, matching the private interpreter's dispatch error.
            let one = self.const_i64(1);
            let zero = self.const_i64(0);
            let _ = self.bin(BinOp::Div, one, zero);
            return Ok(());
        }
        let (param_tags, fidx) = &cands[0];
        let mut cond = self.const_bool(true);
        for (t, want) in tags.iter().zip(param_tags.iter()) {
            let wantr = self.const_i64(*want as i64);
            let eq = self.bin(BinOp::Eq, *t, wantr);
            cond = self.bin(BinOp::And, cond, eq);
        }
        let rest = cands[1..].to_vec();
        let args2: alloc::vec::Vec<Reg> = args.to_vec();
        let tags2: alloc::vec::Vec<Reg> = tags.to_vec();
        let f = *fidx;
        self.if_else(
            cond,
            |b| { let a: alloc::vec::Vec<Reg> = args2.clone(); let r = b.call(f, &a, Ty::I64); b.ref_set(out_cell, r); Ok(()) },
            |b| b.dispatch_from(&tags2, &rest, &args2, out_cell),
        )
    }

    pub fn str_char_count(&mut self, a: Reg) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::StrCharCount(r, a));
        r
    }
    /// `dst = handle_for(ptr, slot)` — materialise a relocatable handle (step 4). The pointer is
    /// stored in handle slot `slot`; the returned handle stays valid if a moving collector rewrites
    /// the slot.
    pub fn handle_new(&mut self, ptr: Reg, slot: u32) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::HandleNew(r, ptr, slot));
        r
    }
    /// `dst = cond ? a : b` — branchless select (cond must be 0/1).
    pub fn select(&mut self, cond: Reg, a: Reg, b: Reg) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::Select(r, cond, a, b));
        r
    }
    /// `dst = gc_compact(roots)` — compact the object heap from the precise-root array at
    /// `roots` (=`[count][root..]`). Survivors are moved toward the heap base and all references
    /// (roots, handles, object fields) rewritten. Returns the live-object count.
    pub fn gc_compact(&mut self, roots: Reg) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::GcCompact(r, roots));
        r
    }
    /// `dst = deref(handle)` — resolve a handle to its current address.
    pub fn handle_get(&mut self, h: Reg) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::HandleGet(r, h));
        r
    }
    /// allocate a locals array of `n` cells; returns base index reg.
    pub fn local_alloc(&mut self, n: u16) -> Reg {
        // On typed backends a locals frame is a fresh array reference (Unit); the interpreter keeps
        // its own cell-arena index, which is opaque here.
        let r = self.fresh(Ty::Unit);
        self.push(Inst::LocalAlloc(r, n));
        r
    }
    /// `dst = locals[base+idx]` (a cell value; numeric locals are i64).
    pub fn local_get(&mut self, base: Reg, idx: Reg) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::LocalGet(r, base, idx));
        r
    }
    /// `locals[base+idx] = val`.
    pub fn local_set(&mut self, base: Reg, idx: Reg, val: Reg) {
        self.push(Inst::LocalSet(base, idx, val));
    }

    /// Define a named variable as `reg` (straight-line SSA rename).
    pub fn define(&mut self, name: &str, reg: Reg) {
        self.env.insert(String::from(name), reg);
    }
    /// Read a named variable.
    pub fn load(&self, name: &str) -> Result<Reg, SsaError> {
        self.env.get(name).copied().ok_or_else(|| SsaError::Msg(alloc::format!("undefined var `{}`", name)))
    }
    /// Names currently bound in the environment (for closure free-variable capture).
    pub fn env_names(&self) -> alloc::vec::Vec<String> {
        self.env.keys().cloned().collect()
    }
    /// Current block being filled (for capturing joins in lifted closures).
    pub fn cur_block(&self) -> BlockId {
        self.cur
    }
    pub fn block_count(&self) -> usize {
        self.blocks.len()
    }
    pub fn ty_of(&self, r: Reg) -> Ty {
        self.types[r as usize]
    }

    fn push(&mut self, i: Inst) {
        self.blocks[self.cur as usize].insts.push(i);
    }

    // ---- control flow ----

    /// `if cond { then } else { else }`. Variables live before the branch are threaded
    /// through block parameters so definitions inside either arm merge at the join.
    pub fn if_else<FT, FE>(&mut self, cond: Reg, then_f: FT, else_f: FE) -> Result<(), SsaError>
    where
        FT: FnOnce(&mut FnBuilder) -> Result<(), SsaError>,
        FE: FnOnce(&mut FnBuilder) -> Result<(), SsaError>,
    {
        let pre = self.snapshot_env();
        let pre_regs: Vec<Reg> = pre.iter().map(|(_, _, r)| *r).collect();
        let pre_names: Vec<(String, Ty)> = pre.iter().map(|(n, t, _)| (n.clone(), *t)).collect();

        let (then_id, then_params) = self.new_block(&pre_names);
        let (else_id, else_params) = self.new_block(&pre_names);
        let (join_id, join_params) = self.new_block(&pre_names);

        // terminate the current block with a branch
        self.set_term(Term::Br(cond, then_id, pre_regs.clone(), else_id, pre_regs));

        // then arm — jump to join with ONLY the pre-branch variables (the join block's
        // params), so any branch-introduced variables don't corrupt the arity/dominance.
        self.enter_block(then_id, &pre_names, &then_params);
        then_f(self)?;
        if !self.terminated {
            let then_regs: Vec<Reg> = pre_names.iter().map(|(n, _)| *self.env.get(n).unwrap_or(&0)).collect();
            self.set_term(Term::Jmp(join_id, then_regs));
        }

        // else arm (reset env to pre-branch state)
        self.enter_block(else_id, &pre_names, &else_params);
        else_f(self)?;
        if !self.terminated {
            let else_regs: Vec<Reg> = pre_names.iter().map(|(n, _)| *self.env.get(n).unwrap_or(&0)).collect();
            self.set_term(Term::Jmp(join_id, else_regs));
        }

        // join
        self.enter_block(join_id, &pre_names, &join_params);
        Ok(())
    }

    /// `if cond then a else b` as a **value**: both arms compute a value, which is joined through a
    /// block parameter and returned. The value is only produced by the taken branch at run time, so
    /// the language's own control flow (e.g. recursion inside an arm) is respected. Variables live
    /// before the branch are threaded through unchanged.
    pub fn if_else_value<FT, FE>(&mut self, cond: Reg, then_f: FT, else_f: FE) -> Result<Reg, SsaError>
    where
        FT: FnOnce(&mut FnBuilder) -> Result<Reg, SsaError>,
        FE: FnOnce(&mut FnBuilder) -> Result<Reg, SsaError>,
    {
        let pre = self.snapshot_env();
        let pre_regs: Vec<Reg> = pre.iter().map(|(_, _, r)| *r).collect();
        let mut then_names: Vec<(String, Ty)> = pre.iter().map(|(n, t, _)| (n.clone(), *t)).collect();
        let mut else_names = then_names.clone();
        then_names.push((String::from("__ifv"), Ty::I64));
        else_names.push((String::from("__ifv"), Ty::I64));

        let (then_id, then_params) = self.new_block(&then_names);
        let (else_id, else_params) = self.new_block(&else_names);
        let mut join_names = pre.iter().map(|(n, t, _)| (n.clone(), *t)).collect::<Vec<_>>();
        join_names.push((String::from("__ifv"), Ty::I64));
        let (join_id, join_params) = self.new_block(&join_names);

        // arm blocks carry one extra param (__ifv); supply a placeholder on entry.
        let zero = self.const_i64(0);
        let mut br_args = pre_regs.clone();
        br_args.push(zero);
        self.set_term(Term::Br(cond, then_id, br_args.clone(), else_id, br_args));

        // then arm -> value
        self.enter_block(then_id, &then_names, &then_params);
        let tv = then_f(self)?;
        if !self.terminated {
            let mut regs: Vec<Reg> = then_names.iter().take(pre.len()).map(|(n,_)| *self.env.get(n).unwrap_or(&0)).collect();
            regs.push(tv);
            self.set_term(Term::Jmp(join_id, regs));
        }
        // else arm -> value
        self.enter_block(else_id, &else_names, &else_params);
        let ev = else_f(self)?;
        if !self.terminated {
            let mut regs: Vec<Reg> = else_names.iter().take(pre.len()).map(|(n,_)| *self.env.get(n).unwrap_or(&0)).collect();
            regs.push(ev);
            self.set_term(Term::Jmp(join_id, regs));
        }

        // join: all pre vars restored; the value is the last parameter.
        self.enter_block(join_id, &join_names, &join_params);
        Ok(*join_params.last().unwrap())
    }

    /// `try { body } catch (e) { handler }` — exception handling with NO new IR instruction.
    /// The catch block is a normal block; `throw` (see [`FnBuilder::throw`]) jumps to the innermost
    /// catch. Variables live before the try are threaded through both the try and catch edges.
    pub fn try_catch<FT, FC>(&mut self, try_f: FT, mut catch_f: FC) -> Result<(), SsaError>
    where
        FT: FnOnce(&mut FnBuilder) -> Result<(), SsaError>,
        FC: FnMut(&mut FnBuilder, Reg) -> Result<(), SsaError>,
    {
        // Allocate register blocks up front so ids are stable.
        let pre = self.snapshot_env();
        let pre_regs: Vec<Reg> = pre.iter().map(|(_, _, r)| *r).collect();
        let mut catch_names: Vec<(String, Ty)> = pre.iter().map(|(n, t, _)| (n.clone(), *t)).collect();
        catch_names.push((String::from("__exc"), Ty::I64));
        let mut join_names: Vec<(String, Ty)> = catch_names.clone();
        join_names.push((String::from("__tryv"), Ty::I64));

        let (catch_id, catch_params) = self.new_block(&catch_names);
        let (join_id, join_params) = self.new_block(&join_names);

        // try body runs inline in the current block; a `throw` targets `catch_id`.
        self.tries.push((catch_id, catch_names.clone()));
        let r = try_f(self);
        self.tries.pop();
        r?;
        if !self.terminated {
            let mut regs = pre_regs.clone();
            let u = self.const_i64(0);
            regs.push(u); // __exc placeholder
            regs.push(u); // __tryv placeholder
            self.set_term(Term::Jmp(join_id, regs));
        }

        // catch block: env = pre vars + the exception value.
        self.enter_block(catch_id, &catch_names, &catch_params);
        let exc = *catch_params.last().unwrap();
        catch_f(self, exc)?;
        if !self.terminated {
            let mut regs: Vec<Reg> = pre.iter().map(|(n, _, _)| *self.env.get(n).unwrap_or(&0)).collect();
            regs.push(exc);
            regs.push(exc); // value = exception (unused by statement-form try)
            self.set_term(Term::Jmp(join_id, regs));
        }

        // join: restore pre vars.
        let mut join_env: Vec<(String, Ty)> = pre.iter().map(|(n, t, _)| (n.clone(), *t)).collect();
        join_env.push((String::from("__exc"), Ty::I64));
        join_env.push((String::from("__tryv"), Ty::I64));
        self.enter_block(join_id, &join_env, &join_params);
        Ok(())
    }

    /// `throw` — jump to the innermost enclosing catch with `value` as the exception. If there is no
    /// enclosing try, terminate the block (propagate as a hard stop).
    pub fn throw(&mut self, value: Reg) -> Result<(), SsaError> {
        if let Some((catch_id, names)) = self.tries.last().cloned() {
            // thread pre vars (all catch params except the exception) then the value.
            let mut regs: Vec<Reg> = names.iter().take(names.len() - 1)
                .map(|(n, _)| *self.env.get(n).unwrap_or(&0)).collect();
            regs.push(value);
            self.set_term(Term::Jmp(catch_id, regs));
        } else {
            // No handler: return the value (best-effort propagation).
            self.ret(value);
        }
        Ok(())
    }

    /// `try { body } catch (e) { handler } finally { fin }` with exception TYPE matching and a
    /// finally that runs on BOTH the normal and the throwing path. No new IR instruction:
    /// - a `throw(value, tag)` jumps to this try's catch block carrying (value, tag);
    /// - the catch block checks `tag == catch_tag` (when a tag is given); on a match it runs the
    ///   handler, otherwise the exception is carried forward;
    /// - the finally block then runs on every path; if the exception is still pending it is
    ///   re-thrown to the enclosing try (or returned), otherwise control joins after the try.
    pub fn try_catch_finally<T, F, C>(
        &mut self,
        try_f: T,
        catch_tags: &[Reg],
        has_catch: bool,
        mut catch_f: F,
        mut finally_f: C,
    ) -> Result<(), SsaError>
    where
        T: FnOnce(&mut FnBuilder) -> Result<(), SsaError>,
        F: FnMut(&mut FnBuilder, Reg) -> Result<(), SsaError>,
        C: FnMut(&mut FnBuilder) -> Result<(), SsaError>,
    {
        let pre = self.snapshot_env();
        let pre_regs: Vec<Reg> = pre.iter().map(|(_, _, r)| *r).collect();
        let pre_names: Vec<(String, Ty)> = pre.iter().map(|(n, t, _)| (n.clone(), *t)).collect();

        // catch: pre + (__exc, __etag)
        let mut catch_names = pre_names.clone();
        catch_names.push((String::from("__exc"), Ty::I64));
        catch_names.push((String::from("__etag"), Ty::Str));
        // finally: pre + (__exc, __etag, __pending)
        let mut fin_names = catch_names.clone();
        fin_names.push((String::from("__pending"), Ty::I64));
        let join_names = pre_names.clone();

        let (catch_id, catch_params) = self.new_block(&catch_names);
        let (fin_id, fin_params) = self.new_block(&fin_names);
        let (join_id, join_params) = self.new_block(&join_names);

        // try body
        self.tries.push((catch_id, catch_names.clone()));
        // Also treat this catch as a pending-exception target, so a raise that crosses a CALL
        // boundary inside the body (a callee throwing) branches here too — same-function `throw`
        // still uses the direct `tries` jump, but callee raises need the pending check.
        self.pending_checks.push((catch_id, catch_names.clone()));
        let r = try_f(self);
        self.pending_checks.pop();
        self.tries.pop();
        r?;
        if !self.terminated {
            let z = self.const_i64(0);
            // The normal-completion edge must carry the *current* values of the pre-existing
            // variables (the try body may have reassigned them into fresh registers), not the
            // snapshot taken on entry to the try.
            let mut regs: Vec<Reg> = pre_names
                .iter()
                .map(|(n, _)| *self.env.get(n).unwrap_or(&0))
                .collect();
            regs.push(z); // exc (i64 0)
            regs.push(self.const_str("")); // etag (Str, empty on the normal path)
            regs.push(z); // pending=0
            self.set_term(Term::Jmp(fin_id, regs));
        }

        // catch block
        self.enter_block(catch_id, &catch_names, &catch_params);
        let exc = catch_params[pre.len()];
        let etag = catch_params[pre.len() + 1];
        if !catch_tags.is_empty() {
            // matched = (etag == tag0) || (etag == tag1) || ... — a tag set lets a base exception
            // type match any of its (user-defined) subtypes.
            let mut matched: Option<Reg> = None;
            for want in catch_tags {
                let eqf = self.fresh(Ty::I64);
                self.push(Inst::Bin(eqf, BinOp::Eq, etag, *want));
                matched = Some(match matched {
                    None => eqf,
                    Some(prev) => { let o = self.fresh(Ty::I64); self.push(Inst::Bin(o, BinOp::Or, prev, eqf)); o }
                });
            }
            let matched = matched.unwrap();
            // matched -> handler block, else -> finally with pending=1
            let (h_id, h_params) = self.new_block(&catch_names);
            let (nomatch_id, nomatch_params) = self.new_block(&fin_names);
            let mut hregs: Vec<Reg> = pre_names.iter().map(|(n, _)| *self.env.get(n).unwrap_or(&0)).collect();
            hregs.push(exc); hregs.push(etag);
            let one = self.const_i64(1);
            let mut nomatch_regs = hregs.clone();
            nomatch_regs.push(one);
            self.set_term(Term::Br(matched, h_id, hregs.clone(), nomatch_id, nomatch_regs));
            // nomatch: carry the exception to finally with pending=1
            self.enter_block(nomatch_id, &fin_names, &nomatch_params);
            if !self.terminated {
                self.set_term(Term::Jmp(fin_id, nomatch_params.clone()));
            }
            // handler
            self.enter_block(h_id, &catch_names, &h_params);
            catch_f(self, exc)?;
            if !self.terminated {
                let mut regs: Vec<Reg> = pre_names.iter().map(|(n, _)| *self.env.get(n).unwrap_or(&0)).collect();
                regs.push(exc); regs.push(etag); regs.push(self.const_i64(0));
                self.set_term(Term::Jmp(fin_id, regs));
            }
        } else {
            // No typed catch: run the (possibly empty) handler, but if the handler body did not
            // itself handle anything (empty), keep the exception PENDING so finally still propagates
            // it. A non-empty bare `catch {}` is treated as a catch-all that handles the exception.
            let handled = has_catch;
            catch_f(self, exc)?;
            if !self.terminated {
                let pend = if handled { self.const_i64(0) } else { self.const_i64(1) };
                let mut regs: Vec<Reg> = pre_names.iter().map(|(n, _)| *self.env.get(n).unwrap_or(&0)).collect();
                regs.push(exc); regs.push(etag); regs.push(pend);
                self.set_term(Term::Jmp(fin_id, regs));
            }
        }

        // finally block: runs on every path.
        self.enter_block(fin_id, &fin_names, &fin_params);
        let f_exc = fin_params[pre.len()];
        let f_pending = fin_params[pre.len() + 2];
        // The current try is no longer active inside finally (a throw here goes outward).
        finally_f(self)?;
        if !self.terminated {
            // pending -> rethrow block (pre + __exc + __etag); else join.
            let mut re_names = pre_names.clone();
            re_names.push((String::from("__exc"), Ty::I64));
            re_names.push((String::from("__etag"), Ty::Str));
            let (re_id, re_params) = self.new_block(&re_names);
            let pre_regs2: Vec<Reg> = pre_names.iter().map(|(n, _)| *self.env.get(n).unwrap_or(&0)).collect();
            let mut re_entry = pre_regs2.clone();
            re_entry.push(f_exc);
            let f_etag = fin_params[pre.len() + 1];
            re_entry.push(f_etag);
            self.set_term(Term::Br(f_pending, re_id, re_entry, join_id, pre_regs2));
            self.enter_block(re_id, &re_names, &re_params);
            // Rethrow: jump to the enclosing try (excluding this one), else return the exception.
            // `self.tries` no longer contains this try (popped before finally), so `last()` is outer.
            if let Some((outer_id, outer_names)) = self.tries.last().cloned() {
                let mut regs: Vec<Reg> = outer_names.iter().take(outer_names.len() - 2)
                    .map(|(n, _)| *self.env.get(n).unwrap_or(&0)).collect();
                let etag2 = self.load("__etag").unwrap_or(f_etag);
                regs.push(self.load("__exc").unwrap_or(f_exc)); regs.push(etag2);
                self.set_term(Term::Jmp(outer_id, regs));
            } else {
                // Return the exception carried by THIS block's parameter (not the finally block's).
                self.ret(re_params[pre.len()]);
            }
        }

        self.enter_block(join_id, &join_names, &join_params);
        Ok(())
    }

    /// `throw value` with a type tag.
    ///
    /// With an enclosing `try` in the SAME function this is a direct jump to that catch (fast,
    /// structured). Without one, the exception must cross call boundaries, so we raise it through
    /// the runtime's pending-exception state (`Inst::Raise`) and then return: each caller checks
    /// the flag after a call and unwinds. This is genuine non-local exception propagation.
    pub fn throw_tagged(&mut self, value: Reg, tag: Reg) -> Result<(), SsaError> {
        if let Some((catch_id, names)) = self.tries.last().cloned() {
            let mut regs: Vec<Reg> = names.iter().take(names.len() - 2)
                .map(|(n, _)| *self.env.get(n).unwrap_or(&0)).collect();
            regs.push(value); regs.push(tag);
            self.set_term(Term::Jmp(catch_id, regs));
            return Ok(());
        }
        // Cross-function raise: set the pending exception, then return a placeholder.
        self.push(Inst::Raise(value, tag));
        let zero = self.const_i64(0);
        self.ret(zero);
        Ok(())
    }

    /// Raise an exception that must propagate to the caller (expression-position `raise`).
    /// Always uses the runtime pending-exception channel (`Inst::Raise`) — even inside a `try`,
    /// since an expression-level raise is not necessarily a jump to a same-function catch.
    pub fn raise_runtime(&mut self, value: Reg, tag: Reg) {
        self.push(Inst::Raise(value, tag));
    }

    /// `dst = 1 if a pending exception exists, else 0`.
    pub fn exc_pending(&mut self) -> Reg {
        let r = self.fresh(Ty::Bool);
        self.push(Inst::ExcPending(r));
        r
    }
    /// `dst = pending exception value (consumes it)`, or unit if none.
    pub fn exc_take_value(&mut self) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::ExcTakeValue(r));
        r
    }
    /// `dst = sign_extend_i32(src)` — model 32-bit `int` overflow (wrap to i32 then extend).
    pub fn trunc_i32(&mut self, src: Reg) -> Reg {
        let r = self.fresh(Ty::I64);
        self.push(Inst::TruncI32(r, src));
        r
    }
    /// `dst = pending exception tag` (empty string if none; does not consume).
    pub fn exc_take_tag(&mut self) -> Reg {
        let r = self.fresh(Ty::Str);
        self.push(Inst::ExcTakeTag(r));
        r
    }

    /// Lower `try { body } catch(tags) { handler } { finally }` with **cross-function** exception
    /// propagation. Unlike [`Self::try_catch_finally`] (a jump-only structured catch), this catches
    /// exceptions raised anywhere *inside* `body`, including in callees: after every `Call` /
    /// `CallExtern` / `CallInd` / `Apply` instruction, `body` checks the runtime pending-exception
    /// flag and, when it is set, takes (value, tag) and branches to a tag-dispatch that runs the
    /// handler if the tag is in `catch_tags`, else re-raises and unwinds to the caller.
    ///
    /// This is the path OCaml/Python-style `try … with` needs: `let () = try f 5 with Not_found -> 0`
    /// where `f` is the function that raises.
    pub fn try_pending<T, F, C>(
        &mut self,
        try_f: T,
        catch_tags: &[Reg],
        mut catch_f: F,
        mut finally_f: C,
    ) -> Result<(), SsaError>
    where
        T: FnOnce(&mut FnBuilder) -> Result<(), SsaError>,
        F: FnMut(&mut FnBuilder, Reg) -> Result<(), SsaError>,
        C: FnMut(&mut FnBuilder) -> Result<(), SsaError>,
    {
        let pre = self.snapshot_env();
        let pre_names: Vec<(String, Ty)> = pre.iter().map(|(n, t, _)| (n.clone(), *t)).collect();

        // catch: pre + (__exc, __etag)
        let mut catch_names = pre_names.clone();
        catch_names.push((String::from("__exc"), Ty::I64));
        catch_names.push((String::from("__etag"), Ty::Str));
        // finally: pre + (__exc, __etag, __pending)
        let mut fin_names = catch_names.clone();
        fin_names.push((String::from("__pending"), Ty::I64));
        let (catch_id, catch_params) = self.new_block(&catch_names);
        let (fin_id, fin_params) = self.new_block(&fin_names);
        let (join_id, join_params) = self.new_block(&pre_names);

        // Attempt the body with pending-exception checks after every call.
        self.tries.push((catch_id, catch_names.clone()));
        self.pending_checks.push((catch_id, catch_names.clone()));
        let r = try_f(self);
        self.pending_checks.pop();
        self.tries.pop();
        r?;

        if !self.terminated {
            // Normal completion: pending must be clear.
            let mut regs: Vec<Reg> = pre_names.iter().map(|(n, _)| *self.env.get(n).unwrap_or(&0)).collect();
            let z = self.const_i64(0);
            let es = self.const_str("");
            regs.push(z); regs.push(es); regs.push(z);
            self.set_term(Term::Jmp(fin_id, regs));
        }

        // catch entry: (pre…, exc, etag). Dispatch by tag.
        self.enter_block(catch_id, &catch_names, &catch_params);
        let exc = catch_params[pre.len()];
        let etag = catch_params[pre.len() + 1];
        if catch_tags.is_empty() {
            // catch-all: run handler directly.
            catch_f(self, exc)?;
            if !self.terminated {
                let mut regs: Vec<Reg> = pre_names.iter().map(|(n, _)| *self.env.get(n).unwrap_or(&0)).collect();
                let z = self.const_i64(0);
                regs.push(exc); regs.push(etag); regs.push(z);
                self.set_term(Term::Jmp(fin_id, regs));
            }
        } else {
            let mut matched: Option<Reg> = None;
            for want in catch_tags {
                let eqf = self.fresh(Ty::I64);
                self.push(Inst::Bin(eqf, BinOp::Eq, etag, *want));
                matched = Some(match matched {
                    None => eqf,
                    Some(prev) => { let o = self.fresh(Ty::I64); self.push(Inst::Bin(o, BinOp::Or, prev, eqf)); o }
                });
            }
            let matched = matched.unwrap();
            let (h_id, h_params) = self.new_block(&catch_names);
            let (nomatch_id, nomatch_params) = self.new_block(&fin_names);
            let mut hregs: Vec<Reg> = pre_names.iter().map(|(n, _)| *self.env.get(n).unwrap_or(&0)).collect();
            hregs.push(exc); hregs.push(etag);
            let one = self.const_i64(1);
            let mut nm = hregs.clone();
            nm.push(one);
            self.set_term(Term::Br(matched, h_id, hregs, nomatch_id, nm));
            // nomatch: pending=1, propagate to finally.
            self.enter_block(nomatch_id, &fin_names, &nomatch_params);
            if !self.terminated {
                self.clear_pending_on_path(&fin_names, &nomatch_params, nomatch_id)?;
            }
            // handler
            self.enter_block(h_id, &catch_names, &h_params);
            catch_f(self, exc)?;
            if !self.terminated {
                let mut regs: Vec<Reg> = pre_names.iter().map(|(n, _)| *self.env.get(n).unwrap_or(&0)).collect();
                let z = self.const_i64(0);
                regs.push(exc); regs.push(etag); regs.push(z);
                self.set_term(Term::Jmp(fin_id, regs));
            }
        }

        // finally runs on every path.
        self.enter_block(fin_id, &fin_names, &fin_params);
        let f_pending = fin_params[pre.len() + 2];
        finally_f(self)?;
        if !self.terminated {
            // If still pending, re-raise at the runtime level and return (unwind to caller);
            // else fall through to join.
            let mut re_names = pre_names.clone();
            re_names.push((String::from("__exc"), Ty::I64));
            re_names.push((String::from("__etag"), Ty::Str));
            let (re_id, re_params) = self.new_block(&re_names);
            let pre_regs2: Vec<Reg> = pre_names.iter().map(|(n, _)| *self.env.get(n).unwrap_or(&0)).collect();
            self.set_term(Term::Br(f_pending, re_id, {
                let mut v = pre_regs2.clone();
                v.push(fin_params[pre.len()]); v.push(fin_params[pre.len() + 1]);
                v
            }, join_id, pre_regs2));
            self.enter_block(re_id, &re_names, &re_params);
            if !self.terminated {
                // Re-raise at runtime (so an outer handler / caller can catch it) and return.
                let re_exc = re_params[pre.len()];
                let re_tag = re_params[pre.len() + 1];
                self.push(Inst::Raise(re_exc, re_tag));
                let zero = self.const_i64(0);
                self.ret(zero);
            }
        }
        self.enter_block(join_id, &pre_names, &join_params);
        Ok(())
    }

    /// Called at the head of the `nomatch` block (a finish path reached because the raise did not
    /// match this try's tags). The exception value/tag were already *taken* out of the runtime
    /// flag by the call-site check, so re-raise them to keep the flag live, then fall through: the
    /// caller installs a `Jmp(fin_id, nm_params)` after this returns.
    fn clear_pending_on_path(&mut self, fin_names: &[(String, Ty)], nm_params: &[Reg], _from: BlockId) -> Result<(), SsaError> {
        // nm_params = (pre…, exc, etag, pending=1): indices of exc/etag are the two before `pending`.
        let n = nm_params.len();
        let exc = nm_params[n - 3];
        let etag = nm_params[n - 2];
        if let Some(fin_id) = self.pending_target() {
            self.push(Inst::Raise(exc, etag));
            let _ = fin_names;
            self.set_term(Term::Jmp(fin_id, nm_params.to_vec()));
        }
        Ok(())
    }

    /// The catch block id of the innermost active `try_pending`, if any.
    fn pending_target(&self) -> Option<BlockId> { self.pending_checks.last().map(|(id, _)| *id) }

    /// `while cond { body }`.
    pub fn while_loop<FC, FB>(&mut self, mut cond_f: FC, mut body_f: FB) -> Result<(), SsaError>
    where
        FC: FnMut(&mut FnBuilder) -> Result<Reg, SsaError>,
        FB: FnMut(&mut FnBuilder) -> Result<(), SsaError>,
    {
        let pre = self.snapshot_env();
        let pre_regs: Vec<Reg> = pre.iter().map(|(_, _, r)| *r).collect();
        let pre_names: Vec<(String, Ty)> = pre.iter().map(|(n, t, _)| (n.clone(), *t)).collect();

        let (head_id, head_params) = self.new_block(&pre_names);
        let (body_id, body_params) = self.new_block(&pre_names);
        let (exit_id, exit_params) = self.new_block(&pre_names);

        // jump into head with current env
        self.set_term(Term::Jmp(head_id, pre_regs));

        // head: evaluate condition, branch to body or exit
        self.enter_block(head_id, &pre_names, &head_params);
        let cond = cond_f(self)?;
        let head_env = self.snapshot_env();
        let head_regs: Vec<Reg> = head_env.iter().map(|(_, _, r)| *r).collect();
        self.set_term(Term::Br(cond, body_id, head_regs.clone(), exit_id, head_regs));

        // body: run, then jump back to head. break/continue target head/exit.
        self.enter_block(body_id, &pre_names, &body_params);
        self.loops.push((head_id, exit_id, pre_names.clone()));
        let r = body_f(self);
        self.loops.pop();
        r?;
        if !self.terminated {
            // Only the pre-loop variables are block params; drop any vars introduced inside
            // the body so the back-edge arity matches the head block.
            let body_regs: Vec<Reg> = pre_names.iter().map(|(n, _)| *self.env.get(n).unwrap_or(&0)).collect();
            self.set_term(Term::Jmp(head_id, body_regs));
        }
        // exit: enter_block resets env to exactly the pre-loop variables.
        self.enter_block(exit_id, &pre_names, &exit_params);
        Ok(())
    }

    /// SHARED functional-collection engine (used by EVERY frontend: Kael/Ruven/Sylth/...).
    /// These build functional operators from the EXISTING low-level IR primitives
    /// (NewList/Len/ListGet/Append/CallInd/while_loop) — they add NO new IR instruction, so every
    /// backend (interpreter/native/wasm) supports them for free. This mirrors LINQ: the operators
    /// are written once in a shared layer, not baked into the instruction set or duplicated per
    /// language. `list` may be a list or a cell holding one; `clo` is a function value `Reg`.
    /// SHARED functional-collection engine (used by EVERY frontend: Kael/Ruven/Sylth/...).
    /// Built ONLY from existing low-level IR primitives so every backend supports it for free —
    /// no new IR instruction (LINQ-style: the operator is written once in a shared layer).
    ///
    /// `emit_map_with` takes a BODY BUILDER (element -> result) so a frontend can supply either a
    /// closure value (`|b,x| b.call_ind(clo, x)`) or an inlined lambda body (Ruven binds the
    /// lambda param to `x` and evaluates its AST). The loop SCAFFOLD is identical either way.
    pub fn emit_map_with<FB>(&mut self, list: Reg, mut body: FB) -> Result<Reg, SsaError>
    where FB: FnMut(&mut FnBuilder, Reg) -> Result<Reg, SsaError> {
        let len = self.coll_op(CollOp::Len, &[list]);
        let zero = self.const_i64(0);
        let icell = self.ref_new(zero);
        let acc = self.coll_op(CollOp::NewList, &[]);
        self.while_loop(
            |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
            |bb| {
                let i = bb.ref_get(icell);
                let elem = bb.coll_op(CollOp::ListGet, &[list, i]);
                let res = body(bb, elem)?;
                bb.builtin(B::Append, &[acc, res], Ty::Unit);
                let one = bb.const_i64(1);
                let ni = bb.bin(BinOp::Add, i, one);
                bb.ref_set(icell, ni);
                Ok(())
            },
        )?;
        Ok(acc)
    }

    /// `filter`: keep elements whose predicate (body builder) is truthy. `negate` = filterNot.
    pub fn emit_filter_with<FB>(&mut self, list: Reg, mut body: FB, negate: bool) -> Result<Reg, SsaError>
    where FB: FnMut(&mut FnBuilder, Reg) -> Result<Reg, SsaError> {
        let len = self.coll_op(CollOp::Len, &[list]);
        let zero = self.const_i64(0);
        let icell = self.ref_new(zero);
        let acc = self.coll_op(CollOp::NewList, &[]);
        self.while_loop(
            |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
            |bb| {
                let i = bb.ref_get(icell);
                let elem = bb.coll_op(CollOp::ListGet, &[list, i]);
                let res = body(bb, elem)?;
                let keep = if negate { let z = bb.const_i64(0); bb.bin(BinOp::Eq, res, z) } else { res };
                bb.if_else(keep,
                    |c| { c.builtin(B::Append, &[acc, elem], Ty::Unit); Ok(()) },
                    |_| Ok(()))?;
                let one = bb.const_i64(1);
                let ni = bb.bin(BinOp::Add, i, one);
                bb.ref_set(icell, ni);
                Ok(())
            },
        )?;
        Ok(acc)
    }

    /// `fold(init, (acc,x) -> acc)` (also the basis for reduce/sumOf/any/all/countIf).
    pub fn emit_fold_with<FB>(&mut self, list: Reg, init: Reg, mut body: FB) -> Result<Reg, SsaError>
    where FB: FnMut(&mut FnBuilder, Reg, Reg) -> Result<Reg, SsaError> {
        let len = self.coll_op(CollOp::Len, &[list]);
        let zero = self.const_i64(0);
        let icell = self.ref_new(zero);
        let acc = self.ref_new(init);
        self.while_loop(
            |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
            |bb| {
                let i = bb.ref_get(icell);
                let elem = bb.coll_op(CollOp::ListGet, &[list, i]);
                let cur = bb.ref_get(acc);
                let nv = body(bb, cur, elem)?;
                bb.ref_set(acc, nv);
                let one = bb.const_i64(1);
                let ni = bb.bin(BinOp::Add, i, one);
                bb.ref_set(icell, ni);
                Ok(())
            },
        )?;
        Ok(self.ref_get(acc))
    }

    /// `distinct()`: keep the first occurrence of each element (shared across frontends).
    pub fn emit_distinct(&mut self, list: Reg) -> Result<Reg, SsaError> {
        let len = self.coll_op(CollOp::Len, &[list]);
        let zero = self.const_i64(0);
        let icell = self.ref_new(zero);
        let acc = self.coll_op(CollOp::NewList, &[]);
        self.while_loop(
            |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
            |bb| {
                let i = bb.ref_get(icell);
                let elem = bb.coll_op(CollOp::ListGet, &[list, i]);
                let idx = bb.builtin(B::IndexOf, &[acc, elem], Ty::I64);
                let z = bb.const_i64(0);
                let present = bb.bin(BinOp::Ge, idx, z);
                bb.if_else(present, |_| Ok(()), |c| { c.builtin(B::Append, &[acc, elem], Ty::Unit); Ok(()) })?;
                let one = bb.const_i64(1);
                let ni = bb.bin(BinOp::Add, i, one);
                bb.ref_set(icell, ni);
                Ok(())
            },
        )?;
        Ok(acc)
    }

    /// `distinctBy(f)`: keep the first element for each distinct key `f(x)` (shared). The key of
    /// each kept element is stored (as a parallel list) and compared with `==`.
    pub fn emit_distinct_by_with<FB>(&mut self, list: Reg, mut key: FB) -> Result<Reg, SsaError>
    where FB: FnMut(&mut FnBuilder, Reg) -> Result<Reg, SsaError> {
        let len = self.coll_op(CollOp::Len, &[list]);
        let zero = self.const_i64(0);
        let icell = self.ref_new(zero);
        let acc = self.coll_op(CollOp::NewList, &[]);
        let keys = self.coll_op(CollOp::NewList, &[]);
        self.while_loop(
            |bb| { let i = bb.ref_get(icell); Ok(bb.bin(BinOp::Lt, i, len)) },
            |bb| {
                let i = bb.ref_get(icell);
                let elem = bb.coll_op(CollOp::ListGet, &[list, i]);
                let k = key(bb, elem)?;
                let idx = bb.builtin(B::IndexOf, &[keys, k], Ty::I64);
                let z = bb.const_i64(0);
                let present = bb.bin(BinOp::Ge, idx, z);
                bb.if_else(present, |_| Ok(()), |c| {
                    c.builtin(B::Append, &[acc, elem], Ty::Unit);
                    c.builtin(B::Append, &[keys, k], Ty::Unit);
                    Ok(())
                })?;
                let one = bb.const_i64(1);
                let ni = bb.bin(BinOp::Add, i, one);
                bb.ref_set(icell, ni);
                Ok(())
            },
        )?;
        Ok(acc)
    }

    /// Convenience wrappers for a closure VALUE (`clo`): adapt to the body-builder form.
    pub fn emit_map(&mut self, list: Reg, clo: Reg) -> Result<Reg, SsaError> {
        self.emit_map_with(list, |b, x| Ok(b.call_ind(clo, x)))
    }
    pub fn emit_filter(&mut self, list: Reg, clo: Reg, negate: bool) -> Result<Reg, SsaError> {
        self.emit_filter_with(list, |b, x| Ok(b.call_ind(clo, x)), negate)
    }
    pub fn emit_fold(&mut self, list: Reg, init: Reg, clo: Reg) -> Result<Reg, SsaError> {
        self.emit_fold_with(list, init, |b, acc, x| Ok(b.call_ind2(clo, acc, x)))
    }

    /// `for var in start..end { body }` with correct `continue` semantics: a `continue` jumps
    /// to a *latch* block that performs `var = var + 1`, then re-tests at the head. `break`
    /// jumps to the exit. Threads the whole env through head/latch/exit block params.
    pub fn for_range<FC, FB>(&mut self, var: &str, start: Reg, mut cond_f: FC, mut body_f: FB) -> Result<(), SsaError>
    where
        FC: FnMut(&mut FnBuilder) -> Result<Reg, SsaError>,
        FB: FnMut(&mut FnBuilder) -> Result<(), SsaError>,
    {
        self.env.insert(String::from(var), start);
        let pre = self.snapshot_env();
        let pre_regs: Vec<Reg> = pre.iter().map(|(_, _, r)| *r).collect();
        let pre_names: Vec<(String, Ty)> = pre.iter().map(|(n, t, _)| (n.clone(), *t)).collect();

        let (head_id, head_params) = self.new_block(&pre_names);
        let (body_id, body_params) = self.new_block(&pre_names);
        let (latch_id, latch_params) = self.new_block(&pre_names);
        let (exit_id, exit_params) = self.new_block(&pre_names);

        self.set_term(Term::Jmp(head_id, pre_regs));

        self.enter_block(head_id, &pre_names, &head_params);
        let cond = cond_f(self)?;
        let head_env = self.snapshot_env();
        let head_regs: Vec<Reg> = head_env.iter().map(|(_, _, r)| *r).collect();
        self.set_term(Term::Br(cond, body_id, head_regs.clone(), exit_id, head_regs));

        // body: run; at end (and on `continue`) fall into latch.
        self.enter_block(body_id, &pre_names, &body_params);
        self.loops.push((latch_id, exit_id, pre_names.clone()));
        let r = body_f(self);
        self.loops.pop();
        r?;
        if !self.terminated {
            let body_env = self.snapshot_env();
            let body_regs: Vec<Reg> = body_env.iter().map(|(_, _, r)| *r).collect();
            self.set_term(Term::Jmp(latch_id, body_regs));
        }

        // latch: var = var + 1; jump head
        self.enter_block(latch_id, &pre_names, &latch_params);
        let cur = *self.env.get(var).ok_or_else(|| SsaError::Msg(alloc::format!("for: missing `{}`", var)))?;
        let one = self.fresh(Ty::I64);
        self.push(Inst::I64(one, 1));
        let ni = self.fresh(Ty::I64);
        self.push(Inst::Bin(ni, BinOp::Add, cur, one));
        self.env.insert(String::from(var), ni);
        let latch_env = self.snapshot_env();
        let latch_regs: Vec<Reg> = latch_env.iter().map(|(_, _, r)| *r).collect();
        self.set_term(Term::Jmp(head_id, latch_regs));

        self.enter_block(exit_id, &pre_names, &exit_params);
        Ok(())
    }

    /// C-style `for init; cond; post { body }` with correct `continue` semantics: a
    /// `continue` jumps to a *latch* block that runs `post`, then re-tests at the head.
    /// `break` jumps to the exit. Threads the whole env through head/latch/exit params.
    pub fn for_loop<FC, FP, FB>(
        &mut self,
        mut cond_f: FC,
        mut post_f: FP,
        mut body_f: FB,
    ) -> Result<(), SsaError>
    where
        FC: FnMut(&mut FnBuilder) -> Result<Reg, SsaError>,
        FP: FnMut(&mut FnBuilder) -> Result<(), SsaError>,
        FB: FnMut(&mut FnBuilder) -> Result<(), SsaError>,
    {
        let pre = self.snapshot_env();
        let pre_regs: Vec<Reg> = pre.iter().map(|(_, _, r)| *r).collect();
        let pre_names: Vec<(String, Ty)> = pre.iter().map(|(n, t, _)| (n.clone(), *t)).collect();

        let (head_id, head_params) = self.new_block(&pre_names);
        let (body_id, body_params) = self.new_block(&pre_names);
        let (latch_id, latch_params) = self.new_block(&pre_names);
        let (exit_id, exit_params) = self.new_block(&pre_names);

        self.set_term(Term::Jmp(head_id, pre_regs));

        self.enter_block(head_id, &pre_names, &head_params);
        let cond = cond_f(self)?;
        let head_env = self.snapshot_env();
        let head_regs: Vec<Reg> = head_env.iter().map(|(_, _, r)| *r).collect();
        self.set_term(Term::Br(cond, body_id, head_regs.clone(), exit_id, head_regs));

        self.enter_block(body_id, &pre_names, &body_params);
        self.loops.push((latch_id, exit_id, pre_names.clone()));
        let r = body_f(self);
        self.loops.pop();
        r?;
        if !self.terminated {
            let body_env = self.snapshot_env();
            let body_regs: Vec<Reg> = body_env.iter().map(|(_, _, r)| *r).collect();
            self.set_term(Term::Jmp(latch_id, body_regs));
        }

        self.enter_block(latch_id, &pre_names, &latch_params);
        post_f(self)?;
        if !self.terminated {
            let latch_env = self.snapshot_env();
            let latch_regs: Vec<Reg> = latch_env.iter().map(|(_, _, r)| *r).collect();
            self.set_term(Term::Jmp(head_id, latch_regs));
        }

        self.enter_block(exit_id, &pre_names, &exit_params);
        Ok(())
    }

    /// Emit a `return` of `reg`, finishing `cur` and marking it terminated.
    pub fn ret(&mut self, reg: Reg) {
        self.set_term(Term::Ret(reg));
    }

    /// Whether the current block already has a terminator.
    pub fn is_terminated(&self) -> bool {
        self.terminated
    }

    /// Emit `break`: jump to the innermost loop's exit block (threading current env).
    pub fn break_loop(&mut self) -> Result<(), SsaError> {
        let (_, exit, names) = self.loops.last().cloned().ok_or_else(|| SsaError::Msg("break outside loop".into()))?;
        let mut regs = Vec::with_capacity(names.len());
        for (n, _) in &names { regs.push(*self.env.get(n).ok_or_else(|| SsaError::Msg(alloc::format!("break: missing `{}`", n)))?); }
        self.set_term(Term::Jmp(exit, regs));
        Ok(())
    }

    /// `break` out of the `n`-th innermost loop (1 = innermost); used for labeled break.
    pub fn break_n(&mut self, n: usize) -> Result<(), SsaError> {
        let idx = self.loops.len().checked_sub(n).ok_or_else(|| SsaError::Msg("break: loop depth".into()))?;
        let (_, exit, names) = self.loops[idx].clone();
        let mut regs = Vec::with_capacity(names.len());
        for (nm, _) in &names { regs.push(*self.env.get(nm).ok_or_else(|| SsaError::Msg(alloc::format!("break: missing `{}`", nm)))?); }
        self.set_term(Term::Jmp(exit, regs));
        Ok(())
    }
    /// `continue` the `n`-th innermost loop (1 = innermost); used for labeled continue.
    pub fn continue_n(&mut self, n: usize) -> Result<(), SsaError> {
        let idx = self.loops.len().checked_sub(n).ok_or_else(|| SsaError::Msg("continue: loop depth".into()))?;
        let (head, _, names) = self.loops[idx].clone();
        let mut regs = Vec::with_capacity(names.len());
        for (nm, _) in &names { regs.push(*self.env.get(nm).ok_or_else(|| SsaError::Msg(alloc::format!("continue: missing `{}`", nm)))?); }
        self.set_term(Term::Jmp(head, regs));
        Ok(())
    }

    /// Emit `continue`: jump back to the innermost loop's head (threading current env).
    pub fn continue_loop(&mut self) -> Result<(), SsaError> {
        let (head, _, names) = self.loops.last().cloned().ok_or_else(|| SsaError::Msg("continue outside loop".into()))?;
        let mut regs = Vec::with_capacity(names.len());
        for (n, _) in &names { regs.push(*self.env.get(n).ok_or_else(|| SsaError::Msg(alloc::format!("continue: missing `{}`", n)))?); }
        self.set_term(Term::Jmp(head, regs));
        Ok(())
    }

    fn enter_block(&mut self, id: BlockId, names: &[(String, Ty)], params: &[Reg]) {
        self.cur = id;
        self.terminated = false;
        self.set_env_regs(names, params);
    }

    /// Set the terminator of `cur` (replacing the placeholder `Halt`). Panics in debug if
    /// already terminated (a frontend bug).
    fn set_term(&mut self, t: Term) {
        debug_assert!(!self.terminated, "block already terminated");
        self.blocks[self.cur as usize].term = t;
        self.terminated = true;
    }

    /// Finish: ensure the last block ends in `Halt` if it fell through, and return the Func.
    pub fn finish(mut self) -> Func {
        if !self.terminated {
            // fell through: return unit (`Halt`)
            self.blocks[self.cur as usize].term = Term::Halt;
        }
        Func { name: self.name, blocks: self.blocks, types: self.types, is_export: self.is_export, defaults: Vec::new(), param_types: Vec::new() }
    }
}

/// Declare + define functions in order (entry `main` becomes index 0).
pub struct ProgramBuilder {
    funcs: Vec<Func>,
    pending_safe_points: alloc::collections::BTreeMap<u16, Vec<SafePoint>>,
    exports: Vec<String>,
    types: Vec<TypeDef>,
    extern_sigs: alloc::collections::BTreeMap<String, FnSig>,
    memory: MemoryKind,
}

impl ProgramBuilder {
    pub fn new() -> Self {
        ProgramBuilder { funcs: Vec::new(), pending_safe_points: alloc::collections::BTreeMap::new(), exports: Vec::new(), types: Vec::new(), extern_sigs: alloc::collections::BTreeMap::new(), memory: MemoryKind::Unknown }
    }
    /// Attach the frontend's type definition table (includes external/hosted types).
    pub fn set_types(&mut self, types: Vec<TypeDef>) -> &mut Self { self.types = types; self }
    /// Register the semantic signature of an external/foreign symbol.
    pub fn set_extern_sig(&mut self, symbol: &str, sig: FnSig) -> &mut Self {
        self.extern_sigs.insert(String::from(symbol), sig);
        self
    }
    /// Declare the memory/reclamation model the frontend targets.
    pub fn set_memory(&mut self, m: MemoryKind) -> &mut Self { self.memory = m; self }
    pub fn add(&mut self, f: Func) -> u16 {
        let i = self.funcs.len() as u16;
        if f.is_export && !self.exports.contains(&f.name) { self.exports.push(f.name.clone()); }
        self.funcs.push(f);
        i
    }
    /// Explicitly mark a function (by its index in the builder) as exported under `name`.
    pub fn export(&mut self, fi: u16, name: &str) -> &mut Self {
        if !self.exports.iter().any(|e| e == name) { self.exports.push(String::from(name)); }
        if let Some(f) = self.funcs.get_mut(fi as usize) { f.is_export = true; if f.name.is_empty() { f.name = String::from(name); } }
        self
    }
    /// Reorder so `main` (or 0) is func 0 and remap call targets.
    /// Attach precise-GC safepoints for function `fi` (no-op for languages that do not use them).
    pub fn set_safe_points(&mut self, fi: u16, sp: Vec<SafePoint>) -> &mut Self {
        // stored into a pending map merged at build(); keep it simple with a side field.
        self.pending_safe_points.insert(fi, sp);
        self
    }
    pub fn build(mut self) -> Result<Program, String> {
        if self.funcs.is_empty() {
            return Err("no functions".into());
        }
        let main_pos = self.funcs.iter().position(|f| f.name == "main" || f.name == "Main").unwrap_or(0);
        if main_pos != 0 {
            let mut order: Vec<usize> = Vec::with_capacity(self.funcs.len());
            order.push(main_pos);
            for i in 0..self.funcs.len() {
                if i != main_pos {
                    order.push(i);
                }
            }
            let mut remap = alloc::vec![0u16; self.funcs.len()];
            for (new_i, &old_i) in order.iter().enumerate() {
                remap[old_i] = new_i as u16;
            }
            let mut reordered = Vec::with_capacity(self.funcs.len());
            for &old_i in &order {
                let mut f = self.funcs[old_i].clone();
                for b in &mut f.blocks {
                    for ins in &mut b.insts {
                        match ins {
                            Inst::Call(_, t, _) | Inst::MakeClosure(_, t, _) | Inst::MakeThunk(_, t, _)
                            | Inst::SpawnTask(_, t, _) | Inst::GenNew(_, t, _) | Inst::FnAddr(_, t) => *t = remap[*t as usize],
                            _ => {}
                        }
                    }
                }
                reordered.push(f);
            }
            // Reorder the safepoint table the same way, or every safepoint would be attached to
            // the wrong function after the main-first reordering.
            let mut sp = alloc::collections::BTreeMap::new();
            for (old_i, list) in core::mem::take(&mut self.pending_safe_points) {
                let new_i = remap.get(old_i as usize).copied().unwrap_or(old_i);
                sp.insert(new_i, list);
            }
            self.pending_safe_points = sp;
            self.funcs = reordered;
        }
        Ok(Program { funcs: self.funcs, safe_points: self.pending_safe_points, exports: self.exports, types: self.types, extern_sigs: self.extern_sigs, memory: self.memory })
    }
}

impl Default for ProgramBuilder {
    fn default() -> Self {
        Self::new()
    }
}

// ---- shared builtin vocabulary (`ir::B`) + in-language CORE_STDLIB (moved here so the IR
// model is self-contained; `ir` re-exports these).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum B {
    // strings (argc: the receiver is the first popped arg)
    Upper, Lower, Strip,         // 1
    Split, Join, Find, StartsWith, EndsWith, Replace, // 2-3
    LastIndex, // 2: (hay, needle) -> last byte offset or -1
    Format, // [fmt, args-list] -> formatted string
    // collections
    Keys, Values, Items, Sum, Sorted, Enumerate, Reversed, SetNew, Copy, TypeOf, Abs, Pop, // 1
    Min, Max, MinList, MaxList, Zip, SetAdd, SetUnion, SetIntersection, SetDifference, Count, Any, All, // 2
    Append, // 2: (list, value) -> in-place push, returns list
    IndexOf, // 2: (list, value) -> index or -1
    Replace3, // 3
    Range, // 2: (start, end) -> list
    Contains, // 2: (list, value) -> bool
    DictPop, // 2: (dict, key) -> value (removes), or 3: (dict,key,default)
    DictUpdate, // 2: (dict, other) -> dict
    SetDefault, // 3: (dict, key, default) -> value
    // Result<T,E> — the family error channel (no exceptions)
    OkNew, ErrNew, // 1
    Unwrap, UnwrapErr, IsOk, IsErr, OkVal, ErrVal, UnwrapOr, // 1-2
    Expect, // 2: (result, msg)
    MapOk, MapErr, AndThen, // 2
    Str, // 1: stringify a value (Opal `str(x)`)
    StrToInt, // 1: parse a str as i64 (0 on failure) — `"123".to_int()`
    ToTuple, // 1: retag a list as a tuple (distinct kind)
    Pow, FloorDiv, // 2: integer ** and // (Python semantics)
    ListIndexStrict, // 2: list.index(x) -> index or Err
    Range1, // 1: range(n) -> [0..n)
    // network host builtins (via Interp.host; None => Err/-1)
    NetConnect, NetClose, NetRecvLine, NetTryRecv, // 1
    NetSend, // 2
    /// Drain the runtime microtask queue (event-loop pump) until empty. Used by blocking
    /// waiters (`Task.Wait` / `.Result`) so queued continuations run before the caller resumes.
    MicrotaskDrain,
    /// `(pid) -> i64` — 1 if lightweight process `pid` is alive (spawned and not yet finished or
    /// exited), else 0. Appended at the END for tag stability.
    ProcAlive,
    /// `(pid, reason) -> i64` — terminate lightweight process `pid` (like Erlang `exit(Pid, R)`);
    /// its mailbox stays but it is marked finished so the scheduler never resumes it. Appended at
    /// the END for tag stability.
    ProcExit,
    /// `(pid) -> i64` — exit classification of a finished process: 0 = alive, 1 = exited normally
    /// (returned normally, or terminated with reason `normal`/`shutdown`), 2 = abnormal exit.
    /// Used by Erlang `transient` supervisor children to decide whether to restart. Appended at
    /// the END for tag stability.
    ProcExitKind,
    /// `() -> i64` — cooperative yield from the current lightweight process: pause and let the
    /// scheduler run other runnable processes before resuming here (Erlang `timer:sleep` / `yield`).
    /// Appended at the END for tag stability.
    ProcYield,
    /// `(f64) -> f64` — square root (Dart `dart:math` `sqrt`). Appended at the END.
    FloatSqrt,
    /// `(f64) -> f64` — e**x. Appended at the END.
    FloatExp,
    /// `(f64) -> f64` — natural logarithm. Appended at the END.
    FloatLog,
    /// `(f64) -> f64` — sine. Appended at the END.
    FloatSin,
    /// `(f64) -> f64` — cosine. Appended at the END.
    FloatCos,
    /// `(a, b) -> num` — Dart `pow`: integer result for integer base/exponent >= 0, else double.
    /// Appended at the END.
    DartPow,
    /// `(num) -> i64` — floor/ceil/round toward integer (Dart double.floor/ceil/round). Appended.
    NumFloor, NumCeil, NumRound,
    /// `(num) -> i64` — truncation toward zero (JS `Math.trunc`). Appended at the END.
    NumTrunc,
    /// `(num) -> f64` — square root of a numeric value (JS `Math.sqrt`). Appended at the END.
    NumSqrt,
    /// `(num, digits) -> str` — number.toStringAsFixed(digits). Appended at the END.
    NumToStringAsFixed,
    /// `(value) -> str` — JSON encoding of a value (Dart `jsonEncode`). Appended at the END.
    JsonEncode,
    /// `(str) -> value` — JSON decoding into ints/floats/strings/bools/lists/maps/null.
    /// Appended at the END.
    JsonDecode,
    /// `(str) -> list<int>` / `(list<int>) -> str` — UTF-8 encode/decode (Dart `utf8`).
    /// Appended at the END.
    Utf8Encode, Utf8Decode,
    /// `(list<int>) -> str` / `(str) -> list<int>` — Base64 encode/decode (Dart `base64`).
    /// Appended at the END.
    Base64Encode, Base64Decode,
    /// `(str, pattern) -> bool` — regular-expression `hasMatch` (Dart `RegExp`). Appended.
    RegexHasMatch,
    /// `(str, pattern) -> str|null` — first match group 0 (0 when no match). Appended.
    RegexFirstMatch,
    /// `(str, pattern) -> list<str>` — all non-overlapping matches (group 0). Appended.
    RegexAllMatches,
    /// `(year, month, day, hour, minute, second) -> str` — Dart DateTime ISO-8601 UTC string.
    /// Appended at the END.
    DateIso8601,
    /// `(str) -> list` — parse a URI into `[scheme, host, port, path, queryParameters]`
    /// (Dart `Uri.parse`). Appended at the END.
    UriParse,
    /// `(any) -> f64` — numeric value as a float (Dart `toDouble`). Appended at the END.
    ToDouble,
    /// dart:io filesystem / platform intrinsics (interpreter-hosted, real OS file I/O on the
    /// host). All appended at the END for tag stability.
    /// `(path) -> bool` — does regular file exist?
    IoFileExists,
    /// `(path) -> str` — read whole file as UTF-8 string (empty on error).
    IoFileRead,
    /// `(path, data, append) -> bool` — write/append string to file.
    IoFileWrite,
    /// `(path) -> bool` — delete file.
    IoFileDelete,
    /// `(src, dst) -> bool` — copy file.
    IoFileCopy,
    /// `(path) -> i64` — file length in bytes (-1 if missing).
    IoFileLength,
    /// `(path) -> list<str>` — read file lines (trailing newline does not produce an empty line).
    IoFileLines,
    /// `(path) -> bool` — does directory exist?
    IoDirExists,
    /// `(path, recursive) -> bool` — create directory.
    IoDirCreate,
    /// `(path, recursive) -> bool` — delete directory.
    IoDirDelete,
    /// `(prefix) -> str` — create a unique temporary directory and return its path.
    IoDirTemp,
    /// `(path, recursive) -> list<str>` — list directory entry paths.
    IoDirList,
    /// `() -> str` — Platform.operatingSystem.
    IoPlatformOs,
    /// `(name) -> str` — environment variable value (empty when unset).
    IoPlatformEnv,
    /// `() -> str` — Platform.pathSeparator.
    IoPlatformSep,
    /// `() -> str` — Directory.systemTemp path.
    IoSystemTemp,
    /// dart:convert additional codecs / encoders. Appended at the END.
    /// `(str) -> str` — URL-safe base64 encode of a byte list.
    Base64UrlEncode,
    /// `(str) -> list<int>` — URL-safe base64 decode.
    Base64UrlDecode,
    /// `(str) -> list<int>` — ASCII encode.
    AsciiEncode,
    /// `(list<int>) -> str` — ASCII decode.
    AsciiDecode,
    /// `(str) -> list<str>` — LineSplitter.convert.
    LineSplit,
    /// `(any, str) -> str` — JSON encode with an indent string.
    JsonEncodeIndent,
    /// `(any) -> str` — Dart `print` of a null-able value (null -> "null", otherwise the value).
    DartNullStr,
    /// `(re, text, code) -> any` — regex match field: 0 start, 1 end, 2 groupCount, 3 groupCount.
    RegexMatchField,
    /// `(re, text) -> str` — Dart `RegExp.stringMatch`.
    RegexStringMatch,
    /// `(re, text, start) -> match?` — Dart `RegExp.matchAsPrefix`.
    RegexMatchPrefix,
    /// `(re, text, repl, all) -> str` — Dart `replaceAll`/`replaceFirst` with a RegExp.
    RegexReplace,
    /// `(re, text) -> list<str>` — Dart `String.split(RegExp)`.
    RegexSplit,
    /// `(match, name) -> any` — Dart `Match.namedGroup(name)`.
    RegexNamedGroup,
    /// `(match, index) -> any` — Dart `Match.group(index)`.
    RegexMatchGroup,
    /// `(exe, list<str>) -> [exitCode, stdout, stderr, pid]` — Dart `Process.runSync`.
    IoProcessRunSync,
    /// `() -> map<str,str>` — Dart `Platform.environment` snapshot.
    IoEnvMap,
    /// `(port) -> [server_obj, actual_port]` — Dart `HttpServer.bind` on loopback.
    IoHttpBind,
    /// `(server_obj) -> [method, path, query, headers_list, body]` — accept one request.
    IoHttpAccept,
    /// `(client_obj, method, url) -> [status, headers_list, body]` — real loopback HTTP request.
    IoHttpRequest,
    /// `(server_obj) -> 0` — close the listening socket.
    IoHttpClose,
    /// `(client_obj) -> 0` — close the client.
    IoHttpClientClose,
    /// `(conn_obj, data) -> 0` — write bytes/string to an accepted connection's response.
    IoHttpConnWrite,
    /// `(conn_obj, status) -> 0` — set the response status code.
    IoHttpConnStatus,
    /// `(conn_obj) -> 0` — flush the response to the client socket.
    IoHttpConnClose,
    /// `(listener_obj, ...) -> conn_obj` — stub (unused; server listen is host-driven).
    IoHttpNoop,
    /// `(server_obj, handler_closure) -> 0` — register the request handler on a bound server.
    IoHttpListen,
    /// `(port) -> [sid, port]` — Dart `ServerSocket.bind` on loopback (real TCP listener).
    IoServerSocketBind,
    /// `(server_obj, handler) -> 0` — `ServerSocket.listen` (accept handler).
    IoServerSocketListen,
    /// `(server_obj) -> 0` — `ServerSocket.close`.
    IoServerSocketClose,
    /// `(host, port) -> sock_obj` — Dart `Socket.connect` (real TCP connection).
    IoSocketConnect,
    /// `(sock_obj, cb) -> 0` — `Socket.listen` (data callback).
    IoSocketListen,
    /// `(sock_obj, data) -> 0` — `Socket.write` (write bytes/string, pump peer callback).
    IoSocketWrite,
    /// `(sock_obj) -> 0` — `Socket.close`.
    IoSocketClose,
    /// `(lib_name) -> lib_handle` — `DynamicLibrary.open` (real `dlopen`).
    IoDlOpen,
    /// `(lib_handle, symbol) -> addr` — `DynamicLibrary.lookup` (real `dlsym`).
    IoDlLookup,
    /// `(addr, arg) -> result` — call a native function `Int32 fn(Int32)`.
    IoFfiCallI32,
    /// `(addr, a, b) -> result` — call a native function `Int32 fn(Int32, Int32)`.
    IoFfiCallI32x2,
    /// `(addr, arg) -> result` — call a native function `Int64 fn(Int64)`.
    IoFfiCallI64,
    /// `(addr, a, b) -> result` — call a native function `Int64 fn(Int64, Int64)`.
    IoFfiCallI64x2,
    /// `(addr, arg) -> result` — call a native function `Double fn(Double)`.
    IoFfiCallF64,
    /// `(addr, a, b) -> result` — call a native function `Double fn(Double, Double)`.
    IoFfiCallF64x2,
    /// `(n) -> ptr` — allocate `n` zeroed native bytes (FFI buffer).
    IoMemAlloc,
    /// `(ptr, off) -> byte` — read one byte from a native address.
    IoMemRead,
    /// `(ptr, off, byte) -> 0` — write one byte to a native address.
    IoMemWrite,
    /// `(addr, arg) -> result` — call a native `Pointer fn(Int64)` (e.g. `malloc`).
    IoFfiCallPtr1,
    /// `(addr, arg) -> 0` — call a native `Void fn(Int64)` (e.g. `free`).
    IoFfiCallVoid1,
    /// `(str, radix) -> BigInt handle` — Dart `BigInt.parse(s, radix: r)` / `BigInt.from(n)`.
    IoBigIntFrom,
    /// `(bigint, radix) -> str` — `toString()` / `toRadixString(radix)`.
    IoBigIntToStr,
    /// `(a, op, b) -> bigint` — arithmetic: 0 add, 1 sub, 2 mul, 3 trunc-div, 4 rem, 5 pow.
    IoBigIntOp,
    /// `(a, b) -> int` — compare (also equals / less / greater / max / min via op?).
    IoBigIntCmp,
    /// `(a) -> int` — unary: 0 neg, 1 abs, 2 toInt, 3 sign, 4 isEven, 5 bitLength, 6 hashCode.
    IoBigIntUnary,
    /// `(ptr, off, width) -> int` — little-endian signed/unsigned integer read (width 1/2/4/8).
    IoMemReadN,
    /// `(ptr, off, val, width) -> 0` — little-endian integer write (width 1/2/4/8).
    IoMemWriteN,
    /// `(ptr, off, width) -> float` — IEEE-754 float read (width 4/8).
    IoMemReadF,
    /// `(ptr, off, val, width) -> 0` — IEEE-754 float write (width 4/8).
    IoMemWriteF,
    /// `(exe, args) -> [exitCode, stdout, stderr, pid]` — start a child process and capture its
    /// output (Dart `Process.start`; the demo model runs it to completion synchronously).
    IoProcessStart,
    /// `(exe, args) -> [handle, pid]` — spawn a live child process with piped stdin/stdout/stderr.
    IoProcSpawn,
    /// `(handle, text) -> 0` — write bytes to the child's stdin pipe.
    IoProcStdin,
    /// `(handle) -> 0` — close the child's stdin (send EOF).
    IoProcCloseStdin,
    /// `(handle) -> [exitCode, stdout, stderr, pid]` — wait for the child to exit and collect output.
    IoProcWait,
    /// `(handle) -> 1|0` — send SIGKILL to the child (true when the process was killed).
    IoProcKill,
    /// `(addr, sig, args-list) -> int|float` — call a native function through libffi with an
    /// arbitrary typed signature (`sig` like `i32(i32,ptr)`).
    IoFfiCallGeneric,
    /// `(sig, closure) -> code-pointer` — create a real native function pointer (libffi closure)
    /// that calls back into the interpreter closure.
    IoFfiClosure,
    /// `(code-pointer) -> 0` — release a native closure created by `IoFfiClosure`.
    IoFfiClosureClose,
    /// `(mode, value) -> old` — Erlang scheduler configuration: mode 0 sets
    /// `schedulers_online` to `value` and returns the previous value; mode 1 queries it
    /// (`value` ignored). Enabling >1 schedulers switches the interpreter to real OS-thread
    /// parallel execution of lightweight processes.
    ProcSchedulers,
    /// Dart `dart:ffi`/`dart:core` finalizer operations (reference interpreter model):
    /// `(op, finalizer_obj, a, b, c, d)` where op 0 registers a finalizer (a=kind 0 core /
    /// 1 native, b=callback closure or native code pointer), op 1 attaches (a=value, b=token,
    /// c=has_detach, d=detach key), op 2 detaches attachments matching key `a`.
    DartFinalizer,
    /// Kotlin `kotlin.concurrent.thread { }` real host OS threads (reference interpreter):
    /// `(closure, start_flag, name) -> handle` spawns a worker OS thread running `closure`
    /// over the shared identity heaps; `start_flag == 0` defers until `KtThreadStart`/join.
    KtThreadSpawn,
    /// `(handle) -> 0` — block until the OS thread finishes (also starts a lazy thread).
    KtThreadJoin,
    /// `(handle) -> bool` — whether the thread is still running.
    KtThreadIsAlive,
    /// `(handle) -> 0` — start a thread created with `start = false`.
    KtThreadStart,
    /// `(lock) -> 0` / `(lock) -> 0` — reentrant monitor enter/exit for `synchronized`.
    KtMonitorEnter,
    KtMonitorExit,
    /// `() -> string` — name of the host OS thread executing this interpreter.
    KtThreadName,
    /// `(cell, op, a, b) -> value` — atomic read-modify-write on a cell-backed value (Kotlin
    /// `AtomicInteger`/`AtomicLong`/`AtomicBoolean`/`AtomicReference`): op 0 get, 1 set(a)->old,
    /// 2 add(a)->new, 3 getAndAdd(a)->old, 4 cas(a,b)->bool, 5 getAndSet(a)->old.
    KtAtomicOp,
    /// `(lock, timeout_ms) -> 0` — `Object.wait()` / `wait(ms)` on a reentrant monitor.
    /// `timeout_ms < 0` waits indefinitely (until `notify`/`notifyAll`).
    KtMonitorWait,
    /// `(lock, notify_all) -> 0` — `Object.notify()` (all == 0) / `notifyAll()` (all != 0).
    KtMonitorNotify,
    /// `(closure) -> handle` — run `closure` on a fresh host OS-thread worker (pool-style
    /// dispatch for Kotlin `Dispatchers.Default`/`IO` coroutines), sharing the identity heaps
    /// and output queue. The returned handle is joined with `KtThreadJoin` / queried with
    /// `KtThreadIsAlive` (same slot table).
    KtDispatch,
    /// `(ms) -> 0` — sleep the current host OS thread for `ms` milliseconds (real-time delay for
    /// coroutines running on a worker-thread dispatcher).
    KtSleep,
    /// `() -> i64` — number of live worker OS threads (coroutine dispatcher workers).
    KtActiveWorkers,
    /// `(ms: I64, closure) -> 0` — schedule `closure` to run on the shared worker pool after
    /// `ms` milliseconds (Kotlin `delay` on a worker dispatcher releases the worker thread and
    /// resumes the continuation from the pool timer). Appended at the END for tag stability.
    KtScheduleDelayed,
    /// `(pid) -> i64` — Erlang `link(Pid)`: link the current process with `pid`, so a non-normal
    /// exit of either sends `{'EXIT', Pid, Reason}` to the other (or exits it if it does not trap
    /// exits). Appended at the END for tag stability.
    ProcLink,
    /// `(pid) -> i64` — Erlang `monitor(process, Pid)`: monitor `pid`; returns a reference and
    /// delivers `{'DOWN', Ref, process, Pid, Reason}` to the caller when `pid` exits.
    /// Appended at the END for tag stability.
    ProcMonitor,
    /// `(flag) -> i64` — Erlang `process_flag(trap_exit, Bool)`: when true, linked exits arrive
    /// as `{'EXIT', Pid, Reason}` messages instead of terminating the process. Appended at the END.
    ProcTrapExit,
    /// `(pattern, text) -> bool` — raw regex has-match where the first arg is a plain pattern
    /// and the second the subject (Erlang `re:run` predication). Appended at the END.
    RegexHasMatchRaw,
    /// `(algo: i64, bytes-list) -> bytes-list` — Erlang `crypto:hash`: algo 0 = md5,
    /// 1 = sha256, 2 = sha1. Appended at the END.
    CryptoHash,
    /// `(str) -> i64` — JavaScript `parseInt`/`parseFloat` prefix numeric parse: leading
    /// whitespace is skipped and the longest numeric prefix (optional sign, digits, decimal
    /// point) is parsed; 0 when there is no numeric prefix. Appended at the END.
    StrParsePrefixNum,
    /// `(str) -> f64` — JavaScript `parseFloat`: the numeric prefix converted to double.
    /// Appended at the END.
    StrParsePrefixDouble,
    /// `(str, index) -> i64` — code point of the character at `index` (0 when out of range).
    /// Appended at the END.
    StrCharCodeAt,
    /// `(code: i64) -> str` — one-character string for a code point. Appended at the END.
    StrFromCharCode,
    /// `(value, digits) -> str` — Dart `num.toStringAsPrecision(digits)` (similar-number digits,
    /// scientific notation when the exponent is < -4 or >= digits). Appended at the END.
    NumToStringAsPrecision,
    /// `(value, digits) -> str` — Dart `num.toStringAsExponential(digits)` (`d.ddde±e`).
    /// Appended at the END.
    NumToStringAsExponential,
    /// `(pattern, text) -> bool` — Kotlin `Regex.matches(text)`: the WHOLE text must match the
    /// pattern (anchored both ends). Appended at the END.
    RegexMatches,
    /// `(value: i64, radix: i64) -> str` — Kotlin `Int.toString(radix)` (radix 2..36).
    /// Appended at the END.
    NumToStringRadix,
    /// `(str, radix: i64) -> i64` — Kotlin `String.toInt(radix)`: parse digits in the given base
    /// (0 on failure, like `toIntOrNull() ?: 0`). Appended at the END.
    StrParseRadix,
    /// `(fmt, args-list) -> str` — Java-style `String.format` (`%s/%d/%x/%f/%b/%c`, width,
    /// zero-pad, `-` left-justify, `,` grouping). Appended at the END.
    StrFormatJava,
}

pub const CORE_STDLIB: &str = r#"
func abs(x) { if x < 0 { return 0 - x }
  return x }
func min(a, b) { if a < b { return a }
  return b }
func max(a, b) { if a > b { return a }
  return b }
func gcd(a, b) { while b != 0 { let t = b
    b = a % b
    a = t }
  return a }
func pow(base, exp) { let r = 1
  let i = 0
  while i < exp { r = r * base
    i = i + 1 }
  return r }
func fib(n) { if n < 2 { return n }
  return fib(n - 1) + fib(n - 2) }
func clamp(x, lo, hi) { if x < lo { return lo }
  if x > hi { return hi }
  return x }
func sum_squares(n) { let a: [i64; 64]
  let i = 0
  while i < n { a[i] = i * i
    i = i + 1 }
  let s = 0
  i = 0
  while i < n { s = s + a[i]
    i = i + 1 }
  return s }
func sort_demo() { let a: [i64; 8]
  a[0] = 5
  a[1] = 3
  a[2] = 8
  a[3] = 1
  a[4] = 9
  a[5] = 2
  a[6] = 7
  a[7] = 4
  let i = 0
  while i < 7 { let m = i
    let j = i + 1
    while j < 8 { if a[j] < a[m] { m = j }
      j = j + 1 }
    let t = a[i]
    a[i] = a[m]
    a[m] = t
    i = i + 1 }
  // sorted ascending 1..9(minus 6): first=1, last=9 -> 109
  return a[0] * 100 + a[7] }
func vec_sum(n) { let v = vec_new(0)
  let i = 0
  while i < n { v.push(i)
    i = i + 1 }
  let s = 0
  i = 0
  while i < v.len() { s = s + v.get(i)
    i = i + 1 }
  return s }
func vec_sort_check() { let v = vec_new(0)
  v.push(5)
  v.push(3)
  v.push(8)
  v.push(1)
  v.push(9)
  let i = 0
  while i < v.len() { let j = i + 1
    while j < v.len() { if v.get(j) < v.get(i) { let t = v.get(i)
        v.set(i, v.get(j))
        v.set(j, t) }
      j = j + 1 }
    i = i + 1 }
  // sorted 1,3,5,8,9 -> first*100+last = 109
  return v.get(0) * 100 + v.get(v.len() - 1) }
func greet(name) { return "Hello, " + name + "!" }
func str_len_of(s) { return s.len() }
func repeat_str(s, n) { let acc = ""
  let i = 0
  while i < n { acc = acc + s
    i = i + 1 }
  return acc }
"#;


