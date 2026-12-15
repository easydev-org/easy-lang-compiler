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

### 2b. Needs IR extension — a scoped but real task

Adding facts to the frontend is not enough; the IR must grow a construct and every backend must
honor it.

| Feature | Missing IR piece | Impact |
|---|---|---|
| **Precise stack maps / GC roots** | no `stackmap`/liveness; roots are manual `ObjRoot` | true tracing GC over the native stack; safepoints |
| **Moving / generational GC** | `Handle` is a non-moving slab index; no forwarding/indirection | requires handle-based refs into the heap |
| **Preemptive scheduling** | only cooperative `CtxSwitch` | BEAM-grade actor: needs tick/timer + per-actor heap |
| **Tail calls** | no tail-call term | deep recursion / CPS / functional languages |
| **Exceptions / unwind** | only `Result` values | native `try/finally`, stack unwinding |
| **SIMD / vectorization** | no vector types/ops | numeric/SIMD-native languages (Tourmaline is scalar today) |
| **Memory ordering / fences** | `AtomicOp` is bare RMW, no acquire/release model | correct lock-free concurrency |
| **Linear / affine types in IR** | types are plain values | guarantees that must survive to codegen |
| **Effect handlers at AOT** | effects resolved in interpreter | AOT effect language |
| **Debug info / source spans** | absent | debuggers, source-mapped diagnostics |

### 2c. Mutually exclusive — cannot be zero-cost-combined

Not a missing implementation: **two models cannot manage the same object at the same time**.

| A | B | Why they clash | This project's answer |
|---|---|---|---|
| Borrow/ownership (no runtime) | GC that reclaims | GC may free what the owner still owns; owner may free what GC still points at | separate heaps; copy or pin across the boundary |
| Copy (isolated heaps, e.g. BEAM) | Zero-copy sharing | a value cannot be both a private copy and a shared reference | `copy_obj` (copy) vs `V::Ref` + pin (share) |
| Moving GC | Raw pointers / address stability | relocation invalidates any foreign raw pointer | moving GC requires handle-based refs (`can_native_interop`) |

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
| 5 | Generational / moving | ⚠️ interpreter only (`MovingGc`); AOT degenerates to mark-sweep | **IR extension needed** (handle refs) |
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

- "All features of all mature languages, zero gap, zero cost, shared freely" — because §2c is a
  semantic contradiction, not an implementation gap. LLVM, GraalVM, and .NET all make the same
  segmentation trades.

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

## 5. Using the gate today

```bash
# Ask whether a program can target a backend, and why not:
easyc --target-report <lang> <file> native|wasm|js
#   -> OK — entirely within the target's feature set, or
#   -> BLOCKED — needs features outside <target>: ["syscall", "memory", ...]
```

Programmatically: `easy_lang_backend_core::{program_features, can_compile, missing_features}`.
