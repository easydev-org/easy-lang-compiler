//! MIR data model: types, instructions, blocks, functions, programs.
//!
//! The MIR is the **low-level, target-independent** representation between the language-level
//! SSA IR (HIR) and the per-target emitters. Its contract:
//!
//!   * **Widths are explicit.** Every value has an [`MTy`]; a 32-bit `int` is `MTy::I32` all the
//!     way through (no `i64 + TruncI32` patch instructions).
//!   * **Address arithmetic and memory are explicit.** Arrays/fields are `Gep` + `Load`/`Store`
//!     with no implicit bounds checks; a bounds check, if needed, is an ordinary `Cmp` + `Br`.
//!   * **No language-level sugar.** Collections, strings, exceptions, closures, etc. are lowered
//!     to `Call(Callee::Runtime(Rt::…))` calls; memory models (manual/ARC/tracing) are expressed
//!     through runtime ops plus explicit `Safepoint`s, never as bespoke instructions.
//!   * **SSA with block parameters.** A block's parameters are its phi; edges carry the values.

use alloc::string::String;
use alloc::vec::Vec;
use serde::{Deserialize, Serialize};

/// A virtual register (value) within one function.
pub type VReg = u32;
/// A basic block index within one function.
pub type BlockId = u32;
/// A function index within one program.
pub type FuncId = u32;
/// A global constant index within one program.
pub type GlobalId = u32;

/// Machine-level type of a MIR value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum MTy {
    I8,
    I16,
    I32,
    I64,
    F32,
    F64,
    /// An address (width is target-dependent; `Ptr` is always 8 bytes in the canonical model).
    Ptr,
    /// No value (the result type of a `void` call / `Ret`).
    Unit,
}

impl MTy {
    pub fn is_int(self) -> bool {
        matches!(self, MTy::I8 | MTy::I16 | MTy::I32 | MTy::I64)
    }
    pub fn is_float(self) -> bool {
        matches!(self, MTy::F32 | MTy::F64)
    }
    pub fn is_ptr(self) -> bool {
        self == MTy::Ptr
    }
    pub fn is_scalar(self) -> bool {
        self.is_int() || self.is_float() || self.is_ptr() || self == MTy::Unit
    }
    /// Bit width for integers/floats; `None` for pointers and unit.
    pub fn bits(self) -> Option<u16> {
        match self {
            MTy::I8 => Some(8),
            MTy::I16 => Some(16),
            MTy::I32 => Some(32),
            MTy::I64 => Some(64),
            MTy::F32 => Some(32),
            MTy::F64 => Some(64),
            MTy::Ptr | MTy::Unit => None,
        }
    }
    /// Storage size in bytes for integers/floats; `None` for pointers/unit.
    pub fn size_bytes(self) -> Option<u32> {
        self.bits().map(|b| u32::from(b) / 8)
    }
    pub fn name(self) -> &'static str {
        match self {
            MTy::I8 => "i8",
            MTy::I16 => "i16",
            MTy::I32 => "i32",
            MTy::I64 => "i64",
            MTy::F32 => "f32",
            MTy::F64 => "f64",
            MTy::Ptr => "ptr",
            MTy::Unit => "unit",
        }
    }
}

/// Integer arithmetic. Signed vs unsigned is explicit where it differs (`Div/Rem/Shr`); `Add/Sub/
/// Mul/And/Or/Xor/Shl` produce the same bits either way.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MBin {
    Add,
    Sub,
    Mul,
    DivS,
    DivU,
    RemS,
    RemU,
    And,
    Or,
    Xor,
    Shl,
    ShrS,
    ShrU,
}

/// Integer comparison predicate (result is 0/1 in an `I8`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MCmp {
    Eq,
    Ne,
    LtS,
    LeS,
    GtS,
    GeS,
    LtU,
    LeU,
    GtU,
    GeU,
}

/// Unary scalar operations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MUn {
    /// Two's-complement negation (`-a`).
    Neg,
    /// Logical not: 0 -> 1, any non-zero -> 0.
    Not,
}

/// What a `Call` calls.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Callee {
    /// A function in the same program (direct call).
    Direct(FuncId),
    /// A runtime primitive (see [`Rt`] for the ABI).
    Runtime(Rt),
    /// A function pointer held in a register.
    Indirect(VReg),
    /// An open **foreign symbol** call (name-resolved, target/runtime-defined). This is the
    /// extension point for runtime/library semantics outside the closed `Rt` ABI: `std/…` is a
    /// portable symbol that the runtime library provides by default; `opt/<target>/…` is an
    /// optional target-specific implementation hint; `ext/<target>/…` is a target-specific
    /// capability only that target can implement. The IR itself never enumerates these names.
    Foreign(String),
}

/// The runtime ABI: every language-level operation (allocation, collections, strings, printing,
/// exceptions, concurrency) is one of these calls. A target implements each as native code or
/// maps it onto its VM's owned primitives; the MIR never grows per-model instructions.
///
/// Dynamically-typed payloads (anything stored in a list/dict, a closure capture, etc.) travel as
/// `I64` words; `Ptr` values convert to/from `I64` with an explicit [`MInst::Cast`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Rt {
    // ---- memory ----
    /// `(size: I64) -> Ptr` — allocate `size` zeroed bytes on the language heap.
    Alloc,
    /// `(ptr: Ptr) -> ()` — release a block allocated by `Alloc` (manual/ARC).
    Free,
    /// `(ptr: Ptr) -> ()` — increment a reference count (ARC).
    Retain,
    /// `(ptr: Ptr) -> ()` — decrement a reference count, freeing at zero (ARC).
    Release,
    /// `(dst: Ptr, src: Ptr, n: I64) -> ()` — copy `n` bytes.
    Memcpy,
    /// `(dst: Ptr, byte: I64, n: I64) -> ()` — fill `n` bytes.
    Memset,

    // ---- I/O ----
    /// `(v: I64) -> ()` — print an integer followed by a newline.
    PrintI64,
    /// `(v: F64) -> ()` — print a float followed by a newline.
    PrintF64,
    /// `(s: Ptr) -> ()` — print a string followed by a newline.
    PrintStr,
    /// `(v: I64) -> ()` — print a dynamically typed value (list/dict/object/record via the
    /// runtime's structural printer; strings are handles to C strings; ints print in decimal).
    PrintVal,
    /// `(v: I64, names: Ptr, cell: I64) -> ()` — print a record/struct value: `{name: value, ...}`
    /// using the NUL-separated field names at `names` (empty string terminates). When `cell` is
    /// non-zero, `v` is a reference cell holding the record pointer.
    PrintRec,

    // ---- strings (a string value is a `Ptr` to a length-prefixed byte sequence) ----
    /// `(s: Ptr) -> I64` — byte length.
    StrLenBytes,
    /// `(s: Ptr) -> I64` — number of Unicode scalar values.
    StrCharCount,
    /// `(a: Ptr, b: Ptr) -> Ptr` — concatenation.
    StrConcat,
    /// `(s: Ptr, start: I64, end: I64) -> Ptr` — substring.
    StrSlice,
    /// `(a: Ptr, b: Ptr) -> I64` — 1 if equal, else 0.
    StrEq,
    /// `(s: Ptr) -> I64` — parse a decimal integer (0 on failure).
    StrToInt,
    /// `(v: I64) -> Ptr` — decimal rendering of an integer.
    IntToStr,

    // ---- lists (a list is a mutable, dynamically-sized `Ptr` of `I64` words) ----
    /// `() -> Ptr` — a new empty list.
    ListNew,
    /// `(list: Ptr) -> Ptr` — a fresh list with room for at least `cap` elements.
    ListCap,
    /// `(list: Ptr, v: I64) -> Ptr` — append; returns the (possibly grown) list.
    ListPush,
    /// `(list: Ptr, idx: I64) -> I64` — element read (0 if out of range).
    ListGet,
    /// `(list: Ptr, idx: I64, v: I64) -> Ptr` — element write (grows if needed); returns the list.
    ListSet,
    /// `(list: Ptr) -> I64` — element count.
    ListLen,
    /// `(list: Ptr) -> I64` — total count (alias of `ListLen`).
    ListConcat,

    // ---- dictionaries (a dict is a `Ptr` mapping `I64` keys to `I64` values) ----
    /// `() -> Ptr` — a new empty dict.
    DictNew,
    /// `(d: Ptr, k: I64, v: I64) -> Ptr` — insert/update; returns the dict.
    DictSet,
    /// `(d: Ptr, k: I64) -> I64` — lookup (0 if absent).
    DictGet,
    /// `(d: Ptr, k: I64, dflt: I64) -> I64` — lookup with default.
    DictGetOr,
    /// `(d: Ptr, k: I64) -> Ptr` — remove; returns the dict.
    DictRemove,
    /// `(d: Ptr) -> I64` — number of entries.
    DictLen,
    /// `(d: Ptr) -> Ptr` — the keys as a list.
    DictKeys,
    /// `(d: Ptr) -> Ptr` — the values as a list.
    DictValues,

    // ---- precise-GC write barrier / root registration (tracing GC targets) ----
    /// `(ptr: Ptr) -> ()` — register a root with the collector.
    GcRoot,
    /// `(ptr: Ptr) -> ()` — unregister a root.
    GcUnroot,
    /// `(from: Ptr, to: Ptr) -> ()` — relocation write barrier.
    GcWriteBarrier,

    // ---- exceptions ----
    /// `(val: I64, tag: Ptr) -> ()` — raise; marks a pending exception.
    Raise,
    /// `() -> I64` — 1 if an exception is pending, else 0.
    ExcPending,
    /// `() -> I64` — pop the pending exception value.
    ExcTakeValue,
    /// `() -> Ptr` — pop the pending exception tag.
    ExcTakeTag,

    // ---- concurrency (structured, stackless: coroutines) ----
    /// `(fn: I64, arg: I64) -> I64` — start a task; returns a task handle.
    Spawn,
    /// `(handle: I64) -> I64` — join a task and return its result.
    Await,
    /// `(fidx: I64, argc: I64, a0..a5: I64) -> I64` — spawn task running function index `fidx`
    /// with up to 6 integer arguments. Targets that can dispatch on a runtime function index
    /// (JVM/CLR/BEAM/JS) map this onto their own thread/process/promise primitives; native maps
    /// it onto a clone() goroutine. Returns a task handle for `Await`.
    SpawnArgs,

    // ---- misc language helpers ----
    /// `(v: I64) -> I64` — runtime type tag of a value (multiple dispatch / `TyOf`).
    TypeOf,
    /// `(v: I64) -> I64` — absolute value.
    Abs,
    /// `() -> I64` — a fresh unique positive integer (object identities etc.).
    UniqueInt,
    /// `(roots: I64) -> I64` — compact the object heap: `roots` addresses a `[count][root0..]`
    /// word block; returns the number of live objects. Targets with their own moving collector
    /// implement this natively; others treat it as a no-op returning 0.
    GcCompact,

    // ---- actor / Nodule mailboxes ----
    /// `(tag: I64, val: I64) -> ()` — enqueue a tagged message in this domain's mailbox.
    MsgSend,
    /// `() -> I64` — pop the newest message value (0 if empty).
    MsgRecv,
    /// `(tag: I64) -> I64` — pop the first message with this tag (0 if none).
    MsgRecvTag,
    /// `(to: I64, val: I64) -> ()` — deliver a message to domain `to` (base model: local mailbox).
    MsgSendTo,

    // ---- OS / host interop ----
    /// `(nr, a0..a5: I64) -> I64` — host syscall (native: raw syscall; managed: no-op 0).
    Syscall,
    /// `(op: I64, addr: I64, val: I64) -> I64` — atomic op: op 0=load, 1=store, 2=add, 3=sub,
    /// 4=xchg, 5=cas(addr, expect=val, new=arg3), 6=fence. Returns the old value (0 for fence).
    Atomic,
    /// `(save: I64, next_sp: I64) -> ()` — raw stack-pointer context switch (stackful fibers;
    /// bare-metal only). Other targets declare `Feature::Fibers` unsupported.
    CtxSwitch,
    /// `(agg: I64, idx: I64, val: I64) -> I64` — functional aggregate update: allocate a copy of
    /// the aggregate block (layout `[len][e0..en]`), store `val` at `idx`, return the new handle.
    /// Linked as the MIR-written helper `__rt_agg_set` (rtlib).
    AggSet,
    // ---- generators (eager collection model: the generator body runs once, appending each
    // `Yield` value to a list; `GenStep` walks that list) ----
    /// `(fidx: I64, argc: I64, a0..a5: I64) -> I64` — run generator function `fidx`, collecting
    /// each yielded value; returns the list handle of yielded values.
    GenNew,
    /// `(list: I64, cursor: I64) -> (value: I64, found: I64)` — read the cursor-th yielded value;
    /// `found` is 0 when the cursor is past the end. Returns a 2-word tuple packed as `[found][val]`
    /// in a heap block (`I64` handle). Targets: implement with ListGet/ListLen.
    GenStep,
    // ---- builtins expressed as MIR-written runtime helpers (rtlib) ----
    /// `(list) -> I64` — sum of elements.
    ListSum,
    /// `(list) -> I64` — reversed copy.
    ListReversed,
    /// `(list) -> I64` — sorted copy (ascending, signed).
    ListSorted,
    /// `(list, v) -> I64` — 1 if present else 0.
    ListContains,
    /// `(list, v) -> I64` — first index or -1.
    ListIndexOf,
    /// `(start, end, step) -> I64` — list of integers from start while < end (step 1 or -1).
    ListRange,
    /// `(list) -> I64` — list of [i, v] pairs (i from 0).
    ListEnumerate,
    /// `(base, exp) -> I64` — integer power.
    Pow,
    /// `(a, b) -> I64` — list of [ai, bi] pairs (min length).
    ListZip,
    /// `(hook: I64) -> ()` — cooperative preemption point: if `hook` is a non-zero function
    /// address, call it as `hook() -> I64` (ignored). No-op when hook == 0.
    Tick,
    /// `(d: I64) -> I64` — a fresh copy of the collection (list/dict) with the same contents.
    /// Used by persistent map `assoc` so the original is left unchanged.
    CollCopy,
    /// `(d: I64, k: I64, dflt: I64) -> I64` — if absent insert `k: dflt`, then return the value;
    /// returns the value if present (dict `setdefault`).
    DictSetDefault,
    /// `(d: I64, k: I64) -> I64` — remove the key and return its value (0 if absent).
    DictPop,
    /// `(d: I64, other: I64) -> I64` — merge `other` into `d` (in place, returns `d`).
    DictMerge,
    /// `(list: I64) -> I64` — remove the last element and return it (0 if empty).
    ListPop,
    /// `(list: I64) -> I64` — a deduplicated copy preserving first-seen order.
    ListDistinct,
    /// `(list: I64, v: I64) -> I64` — append `v` if not already present (returns list).
    ListSetAdd,
    /// `(a: I64, b: I64) -> I64` — union of two lists without duplicates.
    ListSetUnion,
    /// `(a: I64, b: I64) -> I64` — elements of `a` also in `b`, distinct.
    ListSetInter,
    /// `(a: I64, b: I64) -> I64` — elements of `a` not in `b`, distinct.
    ListSetDiff,
    /// `(list: I64, v: I64) -> I64` — number of elements equal to `v`.
    ListCount,
    /// `(list: I64) -> I64` — 1 if any element is truthy, else 0.
    ListAny,
    /// `(list: I64) -> I64` — 1 if all elements are truthy, else 0.
    ListAll,
    /// `(list: I64) -> I64` — minimum element (signed compare; 0 if empty).
    ListMin,
    /// `(list: I64) -> I64` — maximum element (signed compare; 0 if empty).
    ListMax,
    /// `(r: I64, tag: I64, payload: I64) -> I64` — build a Result block `[tag][payload]`
    /// (tag 1 = Ok, 0 = Err). `r` is unused (kept for arity uniformity).
    ResNew,
    // ---- string helpers (receiver word in the target's string representation) ----
    /// `(s) -> s` — uppercase (ASCII).
    StrUpper,
    /// `(s) -> s` — lowercase (ASCII).
    StrLower,
    /// `(s) -> s` — trim leading/trailing whitespace.
    StrTrim,
    /// `(s, needle) -> i64` — first index or -1.
    StrFind,
    /// `(s, needle) -> i64` — last index or -1.
    StrLastIndex,
    /// `(s, prefix) -> i64` — 1/0.
    StrStartsWith,
    /// `(s, suffix) -> i64` — 1/0.
    StrEndsWith,
    /// `(s, from, to) -> s` — replace all occurrences.
    StrReplace,
    /// `(s, sep) -> list` — split into substrings.
    StrSplit,
    /// `(sep, list) -> s` — join elements' string forms with `sep`.
    StrJoin,
    /// `(s, i) -> i64` — byte/char at index (0 if out of range).
    StrCharAt,
    /// `(s, n) -> s` — repeat n times.
    StrRepeat,
    /// `(list, v) -> i64` — last index of an equal element, or -1.
    ListLastIndex,
    /// `(base, exp) -> i64` — floor division (Python semantics).
    FloorDiv,
    /// `(s) -> i64` — parse integer (0 on failure) — alias used by some frontends.
    StringLen,
    /// `(s, needle) -> i64` — 1 if `needle` is a substring of `s`.
    StrContains,
    /// `(a, b) -> i64` — key equality: string content equality for string handles, integer
    /// equality for integers. Used by the rtlib dict helpers so two equal string literals (or
    /// runtime-built strings) at different addresses match as the same key.
    KeyEq,
    /// `(a, b) -> i64` — three-way key comparison: lexicographic when both are string handles,
    /// otherwise signed integer comparison.
    KeyCmp,
    /// `(a, b) -> i64` — three-way string comparison (-1/0/1, lexicographic by bytes).
    StrCmp,
    /// `(s, i) -> s` — one-character string at index i (empty if out of range).
    StrIndex,
    /// `(v) -> s` — coerce a dynamic word to a string handle: string handles pass through,
    /// integers are formatted in decimal.
    ValToStr,
    /// `(v) -> i64` — length of a dynamic value: string handles (data-segment pointers) yield
    /// their byte length, collection/dict handles their element count, integers 0.
    LenDyn,
    /// `(v: I64) -> ()` — print a boolean as `true` / `false`.
    PrintBool,
    /// `(closure: I64) -> I64` — spawn a lightweight process running `closure` (async); returns
    /// the new process id. Appended at the END for tag stability.
    ProcSpawn,
    /// `() -> I64` — current process id (0 outside a process). Appended at the END.
    ProcSelf,
    /// `(pid: I64, val: I64) -> ()` — enqueue `val` into process `pid`'s private mailbox.
    ProcSend,
    /// `(pred: I64) -> I64` — blocking selective receive: returns `[clause_index, message]` for
    /// the first mailbox message accepted by the predicate closure. Appended at the END.
    ProcRecvIf,
    /// `(pid: I64) -> I64` — 1 if the lightweight process is alive, else 0. Appended at the END.
    ProcAlive,
    /// `(pid: I64, reason: I64) -> ()` — terminate a lightweight process. Appended at the END.
    ProcExit,
    /// `(pid: I64) -> I64` — exit classification (0 alive, 1 normal, 2 abnormal). Appended at END.
    ProcExitKind,
    /// `() -> I64` — cooperative yield from the current process. Appended at END.
    ProcYield,
    /// `(f64) -> f64` — square root. Appended at the END for tag stability.
    FloatSqrt,
    /// `(f64) -> f64` — e**x. Appended at the END.
    FloatExp,
    /// `(f64) -> f64` — natural log. Appended at the END.
    FloatLog,
    /// `(f64) -> f64` — sine. Appended at the END.
    FloatSin,
    /// `(f64) -> f64` — cosine. Appended at the END.
    FloatCos,
    /// `(num) -> f64` — numeric value as a float. Appended at the END.
    ToDouble,
    /// `(a, b) -> num` — Dart `pow` (int result for non-negative integer exponent). Appended.
    DartPow,
    /// `(num) -> i64` — floor/ceil/round. Appended at the END.
    NumFloor,
    NumCeil,
    NumRound,
    /// `(mode: I64, value: I64) -> I64` — query/set Erlang `schedulers_online`. Appended at END.
    ProcSchedulers,
    /// `(pid: I64) -> I64` — link with a lightweight process. Appended at the END.
    ProcLink,
    /// `(pid: I64) -> I64` — monitor a lightweight process (returns a ref). Appended at END.
    ProcMonitor,
    /// `(flag: I64) -> I64` — set `trap_exit`. Appended at the END.
    ProcTrapExit,
    /// `(pattern, text) -> bool` — raw regex match. Appended at the END.
    RegexHasMatchRaw,
    /// `(algo, bytes-list) -> bytes-list` — crypto hash. Appended at the END.
    CryptoHash,
    /// `(str) -> i64` — JS `parseInt` numeric prefix parse. Appended at the END.
    StrParsePrefixNum,
    /// `(str) -> f64` — JS `parseFloat` numeric prefix parse. Appended at the END.
    StrParsePrefixDouble,
    /// `(str, index) -> i64` — character code at index. Appended at the END.
    StrCharCodeAt,
    /// `(code) -> str` — one-character string for a code point. Appended at the END.
    StrFromCharCode,
    /// `(value: f64, digits: i64) -> str` — fixed-point formatting with `digits` fraction digits
    /// (`Number.prototype.toFixed` / Dart `toStringAsFixed`). Appended at the END.
    NumToStringAsFixed,
    /// `(list: Ptr, start: I64, end: I64) -> Ptr` — a new list with elements in `[start, end)`
    /// (clamped to the list bounds). Appended at the END.
    ListSlice,
    /// `(value: f64, digits: i64) -> str` — Dart `toStringAsPrecision`. Appended at the END.
    NumToStringAsPrecision,
    /// `(value: f64, digits: i64) -> str` — Dart `toStringAsExponential`. Appended at the END.
    NumToStringAsExponential,
    /// `(x: f64) -> i64` — truncation toward zero (Dart `toInt` / C cast). Appended at the END.
    NumTrunc,
}

impl Rt {
    /// The ABI signature: argument types and optional result type.
    pub fn sig(self) -> (&'static [MTy], Option<MTy>) {
        use MTy::*;
        match self {
            // runtime ABI: every handle/string/pointer-like value travels as an I64 word.
            Rt::Alloc => (&[I64], Some(I64)),
            Rt::Free | Rt::Retain | Rt::Release => (&[I64], None),
            Rt::Memcpy | Rt::Memset => (&[I64, I64, I64], None),
            Rt::PrintI64 => (&[I64], None),
            Rt::PrintF64 => (&[F64], None),
            Rt::PrintStr => (&[I64], None),
            Rt::PrintVal => (&[I64], None),
            Rt::PrintBool => (&[I64], None),
            Rt::PrintRec => (&[I64, I64, I64], None),
            Rt::StrLenBytes | Rt::StrCharCount => (&[I64], Some(I64)),
            Rt::StrConcat => (&[I64, I64], Some(I64)),
            Rt::StrSlice => (&[I64, I64, I64], Some(I64)),
            Rt::StrEq => (&[I64, I64], Some(I64)),
            Rt::StrToInt => (&[I64], Some(I64)),
            Rt::IntToStr => (&[I64], Some(I64)),
            Rt::ListNew => (&[], Some(I64)),
            Rt::ListCap => (&[I64, I64], Some(I64)),
            Rt::ListPush => (&[I64, I64], Some(I64)),
            Rt::ListGet => (&[I64, I64], Some(I64)),
            Rt::ListSet => (&[I64, I64, I64], Some(I64)),
            Rt::ListLen => (&[I64], Some(I64)),
            Rt::ListConcat => (&[I64, I64], Some(I64)),
            Rt::DictNew => (&[], Some(I64)),
            Rt::DictSet | Rt::DictGetOr => (&[I64, I64, I64], Some(I64)),
            Rt::DictGet => (&[I64, I64], Some(I64)),
            Rt::DictRemove => (&[I64, I64], Some(I64)),
            Rt::DictLen => (&[I64], Some(I64)),
            Rt::DictKeys | Rt::DictValues => (&[I64], Some(I64)),
            Rt::GcRoot | Rt::GcUnroot => (&[I64], None),
            Rt::GcWriteBarrier => (&[I64, I64], None),
            Rt::Raise => (&[I64, I64], None),
            Rt::ExcPending | Rt::ExcTakeValue => (&[], Some(I64)),
            Rt::ExcTakeTag => (&[], Some(I64)),
            Rt::Spawn => (&[I64, I64], Some(I64)),
            Rt::Await => (&[I64], Some(I64)),
            Rt::SpawnArgs => (&[I64, I64, I64, I64, I64, I64, I64, I64], Some(I64)),
            Rt::TypeOf | Rt::Abs => (&[I64], Some(I64)),
            Rt::UniqueInt => (&[], Some(I64)),
            Rt::GcCompact => (&[I64], Some(I64)),
            Rt::MsgSend => (&[I64, I64], None),
            Rt::MsgRecv => (&[], Some(I64)),
            Rt::MsgRecvTag => (&[I64], Some(I64)),
            Rt::MsgSendTo => (&[I64, I64], None),
            Rt::Syscall => (&[I64, I64, I64, I64, I64, I64, I64], Some(I64)),
            Rt::Atomic => (&[I64, I64, I64, I64], Some(I64)),
            Rt::CtxSwitch => (&[I64, I64], None),
            Rt::AggSet => (&[I64, I64, I64], Some(I64)),
            Rt::GenNew => (&[I64, I64, I64, I64, I64, I64, I64, I64], Some(I64)),
            Rt::GenStep => (&[I64, I64], Some(I64)),
            Rt::ListSum | Rt::ListReversed | Rt::ListSorted | Rt::ListEnumerate => (&[I64], Some(I64)),
            Rt::ListContains | Rt::ListIndexOf | Rt::ListLastIndex => (&[I64, I64], Some(I64)),
            Rt::ListRange => (&[I64, I64, I64], Some(I64)),
            Rt::Pow => (&[I64, I64], Some(I64)),
            Rt::ListZip => (&[I64, I64], Some(I64)),
            Rt::Tick => (&[I64], None),
            Rt::CollCopy => (&[I64], Some(I64)),
            Rt::DictKeys | Rt::DictValues | Rt::ListPop | Rt::ListDistinct | Rt::ListAny | Rt::ListAll | Rt::ListMin | Rt::ListMax => (&[I64], Some(I64)),
            Rt::DictSetDefault => (&[I64, I64, I64], Some(I64)),
            Rt::DictPop | Rt::DictMerge | Rt::ListSetAdd | Rt::ListSetUnion | Rt::ListSetInter | Rt::ListSetDiff | Rt::ListCount => (&[I64, I64], Some(I64)),
            Rt::ResNew => (&[I64, I64, I64], Some(I64)),
            Rt::StrUpper | Rt::StrLower | Rt::StrTrim | Rt::StringLen => (&[I64], Some(I64)),
            Rt::StrRepeat => (&[I64, I64], Some(I64)),
            Rt::StrFind | Rt::StrLastIndex | Rt::StrStartsWith | Rt::StrEndsWith | Rt::StrCharAt | Rt::StrContains => (&[I64, I64], Some(I64)),
            Rt::StrReplace => (&[I64, I64, I64], Some(I64)),
            Rt::StrIndex => (&[I64, I64], Some(I64)),
            Rt::ValToStr | Rt::LenDyn => (&[I64], Some(I64)),
            Rt::StrSplit | Rt::StrJoin => (&[I64, I64], Some(I64)),
            Rt::FloorDiv => (&[I64, I64], Some(I64)),
            Rt::KeyEq | Rt::KeyCmp | Rt::StrCmp => (&[I64, I64], Some(I64)),
            Rt::ProcSpawn => (&[I64], Some(I64)),
            Rt::ProcSelf => (&[], Some(I64)),
            Rt::ProcSend => (&[I64, I64], None),
            Rt::ProcRecvIf => (&[I64], Some(I64)),
            Rt::ProcAlive => (&[I64], Some(I64)),
            Rt::ProcExit => (&[I64, I64], None),
            Rt::ProcExitKind => (&[I64], Some(I64)),
            Rt::ProcYield => (&[], Some(I64)),
            Rt::FloatSqrt | Rt::FloatExp | Rt::FloatLog | Rt::FloatSin | Rt::FloatCos => (&[F64], Some(F64)),
            Rt::ToDouble => (&[I64], Some(F64)),
            Rt::DartPow => (&[I64, I64], Some(F64)),
            Rt::NumFloor | Rt::NumCeil | Rt::NumRound => (&[F64], Some(I64)),
            Rt::ProcSchedulers => (&[I64, I64], Some(I64)),
            Rt::ProcLink | Rt::ProcMonitor | Rt::ProcTrapExit => (&[I64], Some(I64)),
            Rt::RegexHasMatchRaw => (&[I64, I64], Some(I64)),
            Rt::CryptoHash => (&[I64, I64], Some(I64)),
            Rt::StrParsePrefixNum => (&[I64], Some(I64)),
            Rt::StrParsePrefixDouble => (&[I64], Some(F64)),
            Rt::StrCharCodeAt => (&[I64, I64], Some(I64)),
            Rt::StrFromCharCode => (&[I64], Some(I64)),
            Rt::NumToStringAsFixed => (&[F64, I64], Some(I64)),
            Rt::ListSlice => (&[I64, I64, I64], Some(I64)),
            Rt::NumToStringAsPrecision | Rt::NumToStringAsExponential => (&[F64, I64], Some(I64)),
            Rt::NumTrunc => (&[F64], Some(I64)),
        }
    }
}

/// One MIR instruction. Everything is explicit: result type, operand types, address arithmetic.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum MInst {
    /// `dst = <const>`; for integer/pointer types `val` is the numeric value; for `F32`/`F64` it is
    /// the IEEE-754 bit pattern in the low 32/64 bits.
    Const { dst: VReg, ty: MTy, val: i64 },
    /// `dst = src` (same type).
    Copy { dst: VReg, src: VReg },
    /// `dst = a <op> b`, both operands and the result have type `ty` (an integer type).
    Bin { dst: VReg, op: MBin, ty: MTy, a: VReg, b: VReg },
    /// `dst = (a <pred> b)`, operands have type `ty` (integer), `dst` is `I8` (0/1).
    Cmp { dst: VReg, pred: MCmp, ty: MTy, a: VReg, b: VReg },
    /// `dst = <op> a` (same type as operand).
    UnOp { dst: VReg, op: MUn, ty: MTy, a: VReg },
    /// `dst = cast(src)` — the explicit narrow/widen/bitcast; the only place types change.
    Cast { dst: VReg, from: MTy, to: MTy, src: VReg },
    /// `dst = cond ? a : b` (all scalars of type `ty`; `cond` is `I8`).
    Select { dst: VReg, ty: MTy, cond: VReg, a: VReg, b: VReg },
    /// `dst = base + idx * scale` — explicit address arithmetic (`dst` is `Ptr`). No bounds check.
    Gep { dst: VReg, base: VReg, idx: VReg, scale: u8 },
    /// `dst = *(addr as ty)`.
    Load { dst: VReg, ty: MTy, addr: VReg },
    /// `*(addr as ty) = val`.
    Store { ty: MTy, addr: VReg, val: VReg },
    /// `dst = address of global` (`dst` is `Ptr`).
    AddrOf { dst: VReg, global: GlobalId },
    /// `dst = address of function` (`dst` is `Ptr`; a callable function pointer).
    FuncAddr { dst: VReg, func: FuncId },
    /// A call. `dst` is `Some` exactly when the callee returns a value.
    Call { dst: Option<VReg>, callee: Callee, args: Vec<VReg> },
    /// A GC safepoint: the listed pointer registers are the exact live roots here.
    Safepoint { roots: Vec<VReg> },
    /// `dst = clo(args...)` — call a closure value: `clo` is a handle to a block
    /// `[code @0][ncaps @8][cap0 @16]...` (`code` is a target-defined callable reference, e.g. the
    /// native code address or a VM function index). The trailing `ncaps` captured words are
    /// prepended to `args` when invoking `code`. Result (when `dst` is `Some`) is an I64 word.
    CallClosure { dst: Option<VReg>, clo: VReg, args: Vec<VReg> },
}

impl MInst {
    /// The register this instruction defines, if any.
    pub fn dst(&self) -> Option<VReg> {
        match self {
            MInst::Const { dst, .. }
            | MInst::Copy { dst, .. }
            | MInst::Bin { dst, .. }
            | MInst::Cmp { dst, .. }
            | MInst::Cast { dst, .. }
            | MInst::Select { dst, .. }
            | MInst::Gep { dst, .. }
            | MInst::Load { dst, .. }
            | MInst::AddrOf { dst, .. }
            | MInst::FuncAddr { dst, .. }
            | MInst::UnOp { dst, .. } => Some(*dst),
            MInst::Call { dst, .. } | MInst::CallClosure { dst, .. } => *dst,
            MInst::Store { .. } | MInst::Safepoint { .. } => None,
        }
    }

    /// Registers read by this instruction.
    pub fn uses(&self) -> Vec<VReg> {
        match self {
            MInst::Const { .. } | MInst::AddrOf { .. } | MInst::FuncAddr { .. } | MInst::Safepoint { .. } => Vec::new(),
            MInst::CallClosure { clo, args, .. } => {
                let mut v = args.clone();
                v.push(*clo);
                v
            }
            MInst::Copy { src, .. } => alloc::vec![*src],
            MInst::UnOp { a, .. } => alloc::vec![*a],
            MInst::Bin { a, b, .. } | MInst::Cmp { a, b, .. } => alloc::vec![*a, *b],
            MInst::Cast { src, .. } => alloc::vec![*src],
            MInst::Select { cond, a, b, .. } => alloc::vec![*cond, *a, *b],
            MInst::Gep { base, idx, .. } => alloc::vec![*base, *idx],
            MInst::Load { addr, .. } => alloc::vec![*addr],
            MInst::Store { addr, val, .. } => alloc::vec![*addr, *val],
            MInst::Call { callee, args, .. } => {
                let mut v = args.clone();
                if let Callee::Indirect(r) = callee {
                    v.push(*r);
                }
                v
            }
        }
    }

    /// True when the instruction can observe or mutate state beyond producing its destination.
    pub fn has_side_effect(&self) -> bool {
        match self {
            MInst::Store { .. } | MInst::Safepoint { .. } | MInst::CallClosure { .. } => true,
            MInst::Load { addr, .. } => {
                let _ = addr;
                false // a load can be dropped only if unused; pure for DCE purposes (no visible effect)
            }
            MInst::Call { callee, .. } => match callee {
                // Pure runtime helpers may be dropped when unused; the rest are effectful.
                Callee::Runtime(rt) => !matches!(
                    rt,
                    Rt::StrLenBytes
                        | Rt::StrCharCount
                        | Rt::StrEq
                        | Rt::StrToInt
                        | Rt::IntToStr
                        | Rt::ListGet
                        | Rt::ListLen
                        | Rt::ListConcat
                        | Rt::DictGet
                        | Rt::DictGetOr
                        | Rt::DictLen
                        | Rt::TypeOf
                        | Rt::Abs
                        | Rt::UniqueInt
                ),
                _ => true,
            },
            _ => false,
        }
    }
}

/// A block terminator. Edges carry the values bound to the target block's parameters.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum MTerm {
    Jmp { target: BlockId, args: Vec<VReg> },
    Br { cond: VReg, t: BlockId, targs: Vec<VReg>, f: BlockId, fargs: Vec<VReg> },
    Ret { val: VReg },
    Unreachable,
}

impl MTerm {
    pub fn successors(&self) -> Vec<BlockId> {
        match self {
            MTerm::Jmp { target, .. } => alloc::vec![*target],
            MTerm::Br { t, f, .. } => alloc::vec![*t, *f],
            MTerm::Ret { .. } | MTerm::Unreachable => Vec::new(),
        }
    }
    pub fn uses(&self) -> Vec<VReg> {
        match self {
            MTerm::Jmp { args, .. } => args.clone(),
            MTerm::Br { cond, targs, fargs, .. } => {
                let mut v = alloc::vec![*cond];
                v.extend_from_slice(targs);
                v.extend_from_slice(fargs);
                v
            }
            MTerm::Ret { val } => alloc::vec![*val],
            MTerm::Unreachable => Vec::new(),
        }
    }
    /// Replace operands through `f`.
    pub fn map_uses(&mut self, mut f: impl FnMut(VReg) -> VReg) {
        match self {
            MTerm::Jmp { args, .. } => args.iter_mut().for_each(|r| *r = f(*r)),
            MTerm::Br { cond, targs, fargs, .. } => {
                *cond = f(*cond);
                targs.iter_mut().for_each(|r| *r = f(*r));
                fargs.iter_mut().for_each(|r| *r = f(*r));
            }
            MTerm::Ret { val } => { *val = f(*val); }
            MTerm::Unreachable => {}
        }
    }
}

/// A basic block: block parameters (the phi), straight-line instructions, a terminator.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MBlock {
    /// Registers receiving the values carried on incoming edges. Block 0's params are the function
    /// parameters.
    pub params: Vec<VReg>,
    pub insts: Vec<MInst>,
    pub term: MTerm,
}

/// A function in MIR.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MFunc {
    pub name: String,
    /// Type of the function's parameters (length == block 0's `params.len()`).
    pub param_tys: Vec<MTy>,
    /// Result type (`MTy::Unit` for a void function).
    pub ret_ty: MTy,
    /// Type of every virtual register (indexed by `VReg`).
    pub regs: Vec<MTy>,
    pub blocks: Vec<MBlock>,
}

impl MFunc {
    pub fn new_reg(&mut self, ty: MTy) -> VReg {
        let r = self.regs.len() as VReg;
        self.regs.push(ty);
        r
    }
    pub fn ty_of(&self, r: VReg) -> Option<MTy> {
        self.regs.get(r as usize).copied()
    }
}

/// A global constant (string literal bytes, initialized data).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Global {
    pub name: String,
    pub bytes: Vec<u8>,
    /// True for string literals (a `Ptr` to these bytes is a valid string value).
    pub is_str: bool,
}

/// A whole program in MIR.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MProgram {
    pub globals: Vec<Global>,
    pub funcs: Vec<MFunc>,
    /// Index of the program entry function (usually 0).
    pub entry: FuncId,
    /// Exported entry points `(source_name, function index)` exposed to foreign callers by a
    /// target backend's ABI. Purely descriptive metadata: no instruction references it, so MIR
    /// stays target-agnostic. Empty means only the default entry is exposed.
    #[serde(default)]
    pub exports: Vec<(String, FuncId)>,
    /// Program-wide record/object field-name table (index == field slot / offset `16 + 8*idx`).
    /// Descriptive metadata for host-facing marshalling helpers; no instruction embeds it.
    #[serde(default)]
    pub fields: Vec<String>,
    /// Semantic type definitions carried over from HIR (user classes/structs + hosted external
    /// types). Backends/optimizers can use this for layout, alias analysis, and host ABI.
    #[serde(default)]
    pub types: Vec<easy_lang_ir::TypeDef>,
    /// Semantic signatures of foreign symbols referenced by `Callee::Foreign` calls. Lets a
    /// backend lower a call with its real signature and descriptor instead of inferring from a
    /// name string.
    #[serde(default)]
    pub extern_sigs: alloc::collections::BTreeMap<String, easy_lang_ir::FnSig>,
    /// Memory/reclamation model declared by the frontend (descriptive metadata).
    #[serde(default)]
    pub memory: easy_lang_ir::MemoryKind,
    /// Per-function, per-register semantic type annotations (register index -> semantic type name
    /// or structure descriptor such as `obj:P`, `list:str`, `map:str:str`). Purely descriptive;
    /// instructions remain width-typed `MTy` values.
    #[serde(default)]
    pub reg_notes: alloc::collections::BTreeMap<u16, alloc::collections::BTreeMap<u32, String>>,
    /// Optional memory-operation annotations keyed by `(func index, block index, inst index)`:
    /// alignment / alias / readonly hints for `Load`/`Store` so optimizers can reason about them.
    #[serde(default)]
    pub mem_info: alloc::collections::BTreeMap<(u16, u32, u32), MemInfo>,
    /// Default argument values for functions with trailing defaults: function index -> parameter
    /// index -> literal default value. A backend that expands default arguments at call sites
    /// (the textual LLVM backend) pads missing trailing arguments from this table.
    #[serde(default)]
    pub default_args: alloc::collections::BTreeMap<u16, alloc::collections::BTreeMap<u32, i64>>,
    /// Field-type hints per named record type: `type name -> field name -> LLVM type`
    /// (`i64`/`i32`/`i16`/`i8`/`double`/`ptr`). Descriptive metadata: MIR lowering derives it from
    /// the IR `types` metadata so backends can annotate field accesses (`field:<Type>.<field>`)
    /// without hand-written notes.
    #[serde(default)]
    pub type_fields: alloc::collections::BTreeMap<String, alloc::collections::BTreeMap<String, String>>,
}

/// Memory-operation metadata for one `Load`/`Store` (or `Call` touching memory).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MemInfo {
    /// Known alignment in bytes (0 = unknown).
    pub align: u8,
    /// This access does not alias other heap objects (LLVM `!noalias`-style hint).
    pub noalias: bool,
    /// The loaded memory is not written while live (e.g. read-only field / string bytes).
    pub readonly: bool,
    /// The address is known non-null.
    pub nonnull: bool,
    /// The loaded value is invariant (loop-invariant load).
    pub invariant: bool,
}
