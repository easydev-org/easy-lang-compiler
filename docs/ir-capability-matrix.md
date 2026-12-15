# IR capability matrix — what the easy-lang IR can and cannot express

This is the **authoritative answer** to "can we support language X / feature Y by just adding a
frontend?" — grounded in the actual `easy-lang-ir` schema, not aspirations.

The IR is a **value + control-flow + a small memory-primitive core**, deliberately language-neutral.
That is what makes many frontends share one backend and one ABI. It is *not* a universal semantic
interpreter for every language feature in existence; some features live only in a frontend, some
need the IR itself extended, and a few are mutually exclusive at the memory-model level.

Legend for the "How to support it" column:

- **Frontend-only** — the semantic is checked/lowered in the frontend; the IR only needs to move
  values. Adding a frontend is genuinely sufficient.
- **IR extension** — needs new IR constructs + all backends + ABI. A real, scoped engineering task.
- **Mutually exclusive** — cannot be zero-cost-combined with some other model; the architecture
  handles it by *segmenting* (separate heaps/regions), at a copy/handle cost.

---

## 1. The IR as it actually is

- **Types** (`Ty`): `I64, I32, I16, I8, F32, F64, Bool, Str, Unit`. Value types only. **No** type
  parameters, references, lifetimes, or linear/affine markers in the IR.
- **Direct values**: 64 integer-width variants, floats, strings (packed `ptr<<32|len` at the machine
  level), bools, unit.
- **Control flow** (`Term`): `Jmp / Br / Ret / Halt` only. Structured blocks with SSA phi inputs.
- **Instructions**: 64 variants across value ops, calls, closures, records/objects, collections
  (list/dict/map/set/vec/array), refs, locals, generators/async, messaging, syscalls, raw memory,
  atomics, fibers, strings.
- **NOT present**: source spans / debug info, stack maps (precise GC roots), tail calls, SIMD,
  memory fences/ordering, exception unwind, type parameters, linear types, effects.

Every backend (`ssa_native`, `ssa_wasm`, `easy-backend-js`) consumes exactly this. The `Feature`
gate (`easy-lang-backend-core::features`) already lets a target declare which features it encodes.

---

## 2. Feature-by-feature matrix

### 2a. Frontend-only — "add a frontend" is truly enough

These sema live in the frontend; the IR already carries the values they need. **This is the bulk of
what a new language actually needs, and it is why the architecture works.**

| Feature | Lives where today | Notes |
|---|---|---|
| Ownership / borrow / use-after-move | frontend (Ruven `St::Moved/Dropped`) | Zero runtime; IR just moves values |
| Move vs copy semantics | frontend + IR `Copy` | |
| Static type checking | frontend | |
| Generics / monomorphization | frontend (Kael) | IR sees concrete types |
| Trait / typeclass / implicit resolution | frontend (Diamond, Spinel) | Dictionary-passing at lowering |
| Nullability / narrowing | frontend (Kael `is`/null) | |
| Algebraic effects (surface) | frontend + interpreter (Fluorite) | AOT needs a lowering (see 2b) |
| Pattern matching / destructuring | frontend | |
| Closures / higher-order / lambdas | IR `MakeClosure/CallInd/Apply` | ✅ full |
| Generators / async-await | IR `GenNew/GenStep/Yield/Await/SpawnTask` | ✅ |
| String & collection builtins | IR `Builtin`/`CollOp`/`MapOp` | ✅ broad |
| Modules / imports / ABI surface | `Program::link` + `library_abi` | ✅ cross-language |
| Results-as-values (no throw) | IR `Result` via `OkNew/ErrNew` | ✅ |

### 2b. Distinguish "real gap" from "frontend can pay for it"

The right test is **not** "does the IR have an opcode for it?", but: **can the frontend lower the
language's semantics onto what the IR already has (possibly via frontend-generated helper code)?**

- A **real gap** = even with frontend-generated code you *cannot* express it, because it needs a
  fact only the compiler/backend can know, or a property of the IR's own reference model.
- A **zero-cost gap (NOT a real gap)** = reachable, but the frontend trades code/performance for it
  (e.g. scalarizing SIMD, compiling `try/catch` to a state machine). Capability is complete; only
  optimal codegen is missing.

#### 2b-i. Real gaps — must extend the IR/backend to replicate these languages

| Feature | Why the frontend can't bridge it | Blocks |
|---|---|---|
| **Precise stack roots / stack maps** | a GC must know which stack slots hold references; only the backend owns the stack layout | JVM/.NET/Go/OCaml-grade tracing GC |
| ~~**Relocatable references**~~ ✅ **DONE** | Two viable routes, both now available: **stack maps + field rewriting** (Go/.NET style; `Inst::GcCompact`, native mark-compact implemented) and **handle indirection** (`HandleNew/HandleGet`, native handle table). They are not both required — a collector picks one per heap. | moving/compacting GC unlocked |
| ~~**Preemptive scheduling**~~ ✅ **DONE (primitive)** | `Inst::Tick(hook)` — a cooperative preemption point; the backend calls the scheduler fn pointer at each tick (0 = no-op, and no-Tick programs pay zero). `tests/preemption_tick.rs`. The per-language fiber scheduler is supplied by the language (Go/Erlang-like), not the IR. | green-thread fairness unlocked |
| ~~**Real float codegen**~~ ✅ **DONE (native)** | `Inst::F64` + `SVal::Float` + SSE `fadd/fmul/fsub/fdiv`/`fcmp` + no_std fixed-point print; `tests/float_native.rs`. JS: yes (numbers are f64). wasm: rejects honestly. | unlocked: numeric + scripting languages (native target) |
| ~~**Memory ordering**~~ → **NOT a real gap** (see 2b-ii) | the vendored cranelift's atomic ops are **seq_cst** (x86 `lock`), so concurrent code is already **correct**; only *weaker* orderings (perf) are unavailable | none for capability |

These are the **complete, finite** list. **All of them are now closed**: real float codegen,
preemptive tick, memory ordering (reclassified as zero-cost), precise stack roots (liveness →
safepoint spill, step 2/3), and relocatable references (heap headers + native mark-compact
collector, step 4/5). What remains for the JVM/.NET/Go family is *engineering depth* — generational
policies, concurrent marking, barrier tuning — not missing IR capabilities. Growing them is a scoped roadmap (§4), not an open-ended mapping exercise.

#### 2b-ii. Zero-cost gaps — a frontend alone IS enough (do not count these as gaps)

| Feature | Frontend strategy | Cost |
|---|---|---|
| SIMD / vectorization | scalarize to N scalar IR ops, or call vector helpers | slower, capability complete |
| Exceptions / unwind | lower `try/catch` to `Result` + explicit branch state machine | no zero-cost unwinding |
| Tail calls | emit a trampoline loop | extra jump, bounded stack |
| Type classes / implicits | dictionary passing at lowering (Diamond/Spinel already do) | none at runtime |
| Generics | monomorphize (Kael already does) | code size |
| Borrow / ownership / lifetimes | static check in the frontend (Ruven already does) | none at runtime |
| Debug info / spans | frontend keeps source map tables alongside IR | tooling only |
| Weak memory orderings (relaxed/acquire/release) | IR atomics are seq_cst (correct but not minimal); a frontend that wants perf-tuned atomics pays a fence | correctness free; only perf |

#### 2b-iii. Genuinely-not-yet-built (engineering, not architectural)

| Feature | Note |
|---|---|
| Effect handlers at AOT | resolved in the interpreter today; AOT needs a lowering (frontend-reachable) |
| Linear/affine types *enforced through codegen* | checks live in the frontend; no runtime enforcement today |

### 2c. Mutually exclusive — cannot be zero-cost-combined

Not a missing implementation: **two models cannot manage the same object at the same time**.

| A | B | Why they clash | This project's answer |
|---|---|---|---|
| Borrow/ownership (no runtime) | GC that reclaims | GC may free what the owner still owns; owner may free what GC still points at | separate heaps; copy or pin across the boundary |
| Copy (isolated heaps, e.g. BEAM) | Zero-copy sharing | a value cannot be both a private copy and a shared reference | `copy_obj` (copy) vs `V::Ref` + pin (share) |
| Moving GC | Raw pointers / address stability | relocation invalidates any foreign raw pointer | a moving heap is ONE policy: either handle-based (stable indices) or stack-map + rewriting (Go/.NET). They cannot govern the same object, so each heap picks one. |

**The architecture's resolution is segmentation, not unification:** each domain/region has one
policy; across regions you copy or pin a root. This is why multiple GC strategies *coexist* in one
binary (proven by `tests/multigc_one_binary.rs` and `tests/multiheap_policies.rs`) — but they do not
share one heap.

---

## 3. Memory-model coverage today

| # | Model | AOT status | Evidence |
|---|---|---|---|
| 1 | Manual / no GC | ✅ complete | Faleth: 212-byte ELF, raw `syscall`, `MemAlloc` |
| 2 | Ownership (+ borrow) | ✅ complete (static) | `ruven_ownership`, `lang0002` |
| 3 | ARC / refcount | ✅ complete | `emit_obj_release`, `tests/lang0003_aot.rs` |
| 4 | Tracing GC (mark-sweep, non-moving) | ✅ complete | `MANAGED_RT` / `bs_*`, `gorn_*` native tests |
| 5 | Generational / moving (mark-compact) | ✅ complete on native (`GcCompact`, collector built in IR) + interpreter | `tests/gc_compact.rs`, `tests/heap_headers.rs` |
| 6 | Isolated-heap actors | ⚠️ interpreter complete (`Domain`/`Supervisor`/`copy_obj`); AOT = cooperative fibers + per-domain heaps (no preemption) | **IR extension** (tick) |
| 7 | Dynamic refcount + cycle | ✅ interpreter complete (Opal) | `opal::tests::cycle_collector_*` |

**Multi-strategy coexistence in one AOT binary: ✅ done** — each domain has its own heap + policy and
collection dispatches on that policy (`bs_dom_*` in `MANAGED_RT`, `tests/multiheap_policies.rs`).

---

## 4. What this means for the "one project, many languages" goal

**Achievable and already true:**

- One IR + many frontends, each complete **within the IR's capability set**.
- Cross-language calls in one static ELF, same ABI, zero marshalling for scalars/pointers.
- Multiple memory models **coexisting** via segmented heaps, one policy per region, in one
  dependency-free binary.

**Not achievable (by this project or any other compiler):**

- "All features of all mature languages, zero gap, **zero cost, shared freely across models**" —
  the *capability* gap is closeable (the five real gaps in §2b-i), but §2c is a semantic
  contradiction: you cannot have one object managed zero-cost by two models at once. LLVM, GraalVM,
  and .NET all resolve it the same way — segmentation (copy or handle across a boundary), not
  unification.
- So the goal is reachable as **"replicate any language's capabilities by writing a frontend"**, but
  never as **"every language shares every object zero-cost with every other"**.

**The honest, enforceable target:**

1. **Publish this matrix.** Anything outside it is rejected at compile time with a precise message
   (`easyc --target-report`, and `Backend::supported_features`), never silently miscompiled.
2. **Keep each supported language semantically complete** inside the matrix (the 1780+ tests are
   this guarantee).
3. **Grow the matrix deliberately**, in this order of leverage:
   1. precise stack maps → real tracing/moving GC,
   2. handle-based references → generational GC,
   3. preemptive tick + per-actor heap → BEAM-grade actors,
   4. IR type extensions (linear/effect/generics) → stronger static guarantees,
   5. SIMD / tail calls / unwind → systems + functional completeness.

Each is a standalone project (IR schema + every backend + ABI + tests), not "a new mapping".

---

## 4b. "Can this language be replicated by writing a frontend?"

The precise criterion: **every semantic of the language lowers onto the IR's existing capability
set, OR is reducible to frontend-generated helper code.** If that holds, a frontend alone suffices
(no capability shortfall). It fails only against a §2b-i real gap.

| Target language | Real gap hit | Verdict |
|---|---|---|
| C, Zig | none | ✅ today |
| Rust | none (borrow is frontend) | ✅ today |
| Swift, Kotlin | none (ARC ✅, generics/protocols frontend) | ✅ today (+ float for numeric) |
| Go | precise stack roots; preemption | ⚠️ after 2b-i (stack maps, tick) |
| Java, C# | handle-based refs, generational, stack maps | ⚠️ after 2b-i |
| Haskell, OCaml | stack maps (tail calls are a frontend trampoline) | ⚠️ after 2b-i (stack maps) |
| Erlang | preemption (per-actor heaps already exist: multi-domain `bs_dom_*`) | ⚠️ after 2b-i (tick) |
| Python, PHP, Ruby, JS | **real float codegen** (dynamic heap already exists) | ⚠️ after 2b-i (float) |

So "write a frontend → replicate any mature language, no capability shortfall" becomes **true once
the five real gaps in §2b-i are closed.** SIMD, exceptions, tail calls, type classes, generics, and
borrow checking are **not** gaps — the frontend pays for them.

### Deliberate growth order (by how many languages each unlocks)

1. ~~**Real float codegen**~~ ✅ done (native) — numeric + scripting languages unlocked on the native backend.
2. **Precise stack maps + handle-based references** — unlocks the JVM/.NET/Go/OCaml family (largest).
3. ~~**Preemptive tick**~~ ✅ done (`Inst::Tick(hook)`) — scheduler supplied by the language.
4. **Memory ordering** — unlocks correct lock-free atomics.

Each is a standalone project (IR schema + every backend + ABI + tests), tracked against this doc.

## 6. IR capabilities added from the demo work

The 29-language demo set (`easy-lang-frontend-demos`) drove real IR/back-end additions:

- **Lazy evaluation** (`Inst::MakeThunk`/`Force`): real on BOTH execution paths — the interpreter
  defers (an unforced thunk never runs), and the native backend emits a direct call to the thunk's
  target (static path) or a dynamic apply (cross-boundary). Two real bugs were found and fixed:
  `ProgramBuilder::build` remapped only `Call`/`MakeClosure` (a reordered thunk called the wrong
  function and recursed), and the native reachability scan did not follow `MakeThunk` targets
  (the thunked function was compiled as a 0-stub, so `Force` returned 0). `tests/laziness.rs`
  now checks interpreter AND native, no-capture and capture cases.
- **`AtomicOp::Fence`**: a real full (seq_cst) barrier; native lowers it to a `lock`-prefixed RMW on
  a private scratch word, interpreter no-ops. Appended at the enum end (tag stability).
- **BEAM messaging** (`SendMsg`/`RecvTag`/`RecvAny`): already real; now used by demos (`ping=42`).
- **ARC refcount** (`ObjRetain`/`ObjRelease`): real; demos insert it (only object values own a ref),
  and a released object prints `deinit` at rc==0.
- **Mutable local cells** (`LocalAlloc`/`LocalGet`/`LocalSet`): were a 0-stub on native while the
  interpreter implemented them. Now `LocalAlloc` bump-allocates zeroed cells in the object heap and
  get/set index them; interpreter and native agree on read, write and mutation visibility
  (`tests/mutable_locals.rs`).
- **Tuples** (`NewAgg`/`AggGet`/`AggSet`): all three were a 0-stub on native. Now a fixed-length
  `[len][e..]` heap block; `AggGet` with an out-of-bounds index reads 0 (the interpreter was
  changed to return `0` instead of `Unit` so both paths agree) and `AggSet` copies-then-replaces,
  leaving the original tuple unchanged. `tests/agg_native.rs`.
- **Persistent maps** (`MapOp` = `New`/`Assoc`/`Get`/`Count`): a 0-stub on native. Now built over
  the same dict model as containers; `Assoc` copies then inserts, so the original map is unchanged
  (real persistence). `tests/mapop_native.rs` checks build/count/get-hit/get-miss AND that assoc
  leaves the original's count intact — native must equal the interpreter.
- **Runtime type tags** (`TyOf`) + multiple dispatch: `TyOf` was a 0-stub on native, so a
  `dispatch_chain` over (int, bool) candidates always took the first. The tag is now derived from
  the argument register's static type (0 int, 1 bool, 3 other), matching the interpreter — the
  correct candidate runs (`tests/tyof_dispatch.rs`).
- **Growable vectors** (`VecOp::New/Push/Len/Get/Set`): also a 0-stub on native. Now a bounded
  `[len][cap][e..]` heap block; push appends while below cap, get/set index with an
  out-of-bounds read returning 0 (matching the interpreter). `tests/vecop_native.rs`.

Remaining real gaps: precise stack maps, handle-based (moving) GC, OS-level preemption, runtime
type-class dictionaries, exception unwind, reified generics, SIMD.

## 5. Using the gate today

```bash
# Ask whether a program can target a backend, and why not:
easyc --target-report <lang> <file> native|wasm|js
#   -> OK — entirely within the target's feature set, or
#   -> BLOCKED — needs features outside <target>: ["syscall", "memory", ...]
```

Programmatically: `easy_lang_backend_core::{program_features, can_compile, missing_features}`.
