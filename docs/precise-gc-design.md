# Precise GC design: exact stack roots + handle-based references

Status: **design proposal** (not yet implemented). This is the plan for the last two "real gaps"
in `docs/ir-capability-matrix.md` §2b-i: **precise stack roots/stack maps** and **handle-based
(relocatable) references**. They are the prerequisites for JVM/.NET/Go/OCaml-grade tracing and
moving collectors, and they are the largest remaining work because they change the IR's reference
and function-layout model — not just a new instruction.

This document exists so the work can proceed in **small, reversible, test-guarded steps** instead
of one risky rewrite. Every step below must keep the full suite green before the next begins.

---

## 1. Why these two, together

A tracing collector that runs during execution needs to answer, at every **safepoint** (an
allocation or any point a collection may start):

1. **Which roots are live right now?** — needs *stack maps*: for the current PC, the set of
   registers/stack slots that hold references.
2. **Where does each reference actually point, after compaction?** — if the collector moves
   objects, the reference must be *relocatable*, i.e. indirected through a handle/slot the
   collector can update — needs *handle-based references*.

Today the native backend has *neither*: roots are registered explicitly (`ObjRoot` /
`bs_root_push`), and `Handle` is a non-moving slab index. A single-object-heap mark-sweep works
because the *frontend* does the rooting and nothing moves. That is not enough for a general
precise/moving collector.

---

## 2. Constraint discovered while prototyping

Adding a field to `Func`/`Program` directly breaks ~40 `Func { .. }` and ~7 `Program { .. }`
literal construction sites across crates/tests, and an enum change renumbers postcard tags. So:

- **Do not** change `Func`/`Program` by plain field addition.
- **Do** carry the new information in **side tables with `#[serde(default)]`** (absent = empty =
  old behaviour), constructed through builder methods, not struct literals.
- **Do** append any new `Inst`/`Ty` variant at the **end** of its enum (postcard stability).

---

## 3. Step plan (each step: green suite required)

### Step 1 — Safepoint side table (IR only, no behaviour change)

- Add `Program.safe_points: BTreeMap<u16, Vec<SafePoint>>` with `#[serde(default)]`.
- `SafePoint { block: u32, inst: u32, roots: Vec<Reg> }`.
- Route all `Program { .. }` construction through `ProgramBuilder` (add a `safe_points` builder
  method); fix the ~7 literal sites to `..Program::default()`.
- Old encodings decode (field absent → empty). No backend reads it yet.
- **Test:** encode/decode round-trip with and without safepoints; existing suite unchanged.

### Step 2 — Liveness → safepoints (DONE)

**Status: implemented** in `easy-lang-ir::liveness`.

- `Inst::uses()` — the complete operand list for every instruction (pairs with `Inst::dst()`),
  making `use/def` derivable without a copy in each backend.
- `liveness::analyze(&Func)` — iterative backward data-flow to a fixpoint. `live_out(b)` = union of
  successors' `live_in` plus the phi arguments on each edge; `live_in(b)` = `use(b) ∪ (live_out \
  def(b))`, with block parameters treated as defined at entry and used by predecessor jumps.
  It also records `live_before[b][i]`, the live set immediately before each instruction.
- `liveness::program_safepoints(&Program)` — one `SafePoint` per allocation site, whose `roots`
  are exactly the live registers there.
- **Key decision:** on an unboxed target all values are i64 words, so a heap pointer cannot be
  distinguished from an integer statically. The root set therefore contains *every* live register,
  and the collector does the heap-range test per root at scan time (the standard unboxed-runtime
  approach — the Basalt `bs_trace` already gates on `OBJ_LO <= p < OBJ_HI`). That keeps the root
  set *precise* (no more, no less than live) while remaining safe for scalars.

### Step 2b — Original plan text (kept for reference)

- In a language that allocates (Gorn/Basalt), compute the live reference registers at each
  allocation site (a small backward liveness pass over the SSA block) and record a `SafePoint`.
- Still no backend use; **verify the safepoint set is correct on small programs** (unit test the
  liveness result, not execution).

### Step 3 — Native backend spills roots at safepoints (DONE)

**Status: implemented** in `ssa_native`.

- `compile_one` receives the function's `safe_points`. Before each recorded safepoint it calls
  `emit_precise_roots`, which writes every live root to the root array
  `[count@0][root0@8][root1@16..]` at `data_va + 20 MiB` — **values first, count last**, so a
  collector that reads `count` never sees a half-published set. After the allocation it resets the
  count (`emit_clear_precise_roots`).
- `SafePoint` is the only new input; a program with no safepoints is byte-for-byte unchanged
  (the spill loop is skipped entirely), so every other language/demo is unaffected.
- `tests/precise_roots_native.rs` proves it end-to-end: liveness picks the right roots; native
  output matches the interpreter with safepoints on; and the generated ELF contains the spill
  stores (`mov ecx, <root array>` then `mov [rcx+off], imm` for the values and the count).
- **Honest scope:** this is the *root side*. The native object heap still has no size header, so
  the built-in path is still ARC, and a general sweep needs Step 4 (handles) + a heap with
  per-object size metadata. The language-supplied collectors (e.g. Basalt's `bs_collect_roots`,
  which already takes an arbitrary `(roots, n)`) can consume this exact root array today.

### Step 3b — Original plan text (kept for reference)

- At each safepoint, before the allocation, the backend stores the listed root registers into a
  contiguous **root array** (a stack slot / data page) whose base + count it passes to the
  collector entry point.
- Collector (mark-sweep) now scans this exact root array **in addition** to the explicit
  `bs_root_*` stack. No moving yet.
- **Test:** a loop that allocates while holding a reference on the "stack" keeps the reference
  alive across a forced collection; garbage is still reclaimed. Differential vs interpreter.

### Step 4 — Handle table, identity collector (DONE)

**Status: implemented** (the plumbing; moving collection is step 5).

- Two IR instructions, appended at the END of `Inst` (postcard tag stability):
  `HandleNew(ptr, slot)` stores `ptr` into handle slot `slot` and yields the slot index as the
  handle; `HandleGet(h)` resolves the handle to the current address.
- Feature `Feature::Handles` (append-only). Native implements a real table at `data_va + 21 MiB`
  (`slot -> address`), so the indirection is genuine — a collector that rewrites a slot makes the
  handle follow. The interpreter uses cell-arena slots. **wasm rejects** them honestly (no table in
  its subset); JS is not in the subset either.
- `tests/handles_native.rs`: an object is read back *through a handle* (sum 42), two handles on one
  object both resolve to it (14), and native agrees with the interpreter. The handle VALUE is
  backend-specific, so the tests compare the dereferenced result.
- `tests/backend_gate_consistency.rs` now covers `Handles` too.

### Step 4b — Original plan text (kept for reference)

- Introduce an indirection for cross-GC references: every heap reference stored in a root/safepoint
  slot is a **handle** (index into a table `slot -> current address`), not a raw pointer.
- Non-moving collector: the table is identity (handle resolves to a fixed address) — proves the
  indirection plumbing without relocation risk.
- **Test:** same programs; behaviour identical, handles resolve correctly.


### Step 5 — Native moving collector, built as IR (DONE)

**Status: implemented and tested on real machine code.**

The earlier attempt hand-emitted nested cranelift blocks and repeatedly violated the dominator
invariant. The fix was structural: **write the collector in the IR itself**
(`easy_lang_ir::gc_collector::build_collector`) using the structured `while_loop`/`if_else`
builders, then let the existing backend compile it like any user function. `GcCompact` lowers to
"fill a small context block + `Call __gc_compact`", so the collector reuses the exact, well-tested
IR→cranelift path.

Prerequisite that shipped alongside: **heap-block headers**. Every object-heap block is now
`[tag@0][size@8][payload@16..]` (`HeapKind::{Object,Agg,Vector,Locals,Closure,Result,Raw}`). The
payload pointer is `header+16`, so no payload-relative offset changed — verified by the 27 demo
languages still matching byte-for-byte. The header is what makes a traversal-based collector
possible at all.

The collector: marks from the precise-root array (step 3), follows object fields to a fixpoint,
compacts survivors toward the heap base, records a `slot → new address` remap, then rewrites object
fields, the precise-root array, and the handle table (step 4). Key correctness detail found while
debugging: the first object's payload is at `heap_base + 32` (16 bytes reserved + a 16-byte block
header), and the rewrite pass must read objects at their **new** address (`remap[k]`), not the old
slot address.

`tests/gc_compact.rs` executes real ELF and requires native output to equal the interpreter for:
garbage reclamation, reachability through object fields (`a.x = b` keeps `b`), field survival
across relocation, handle rewriting, a three-object chain, and the all-collected (no roots) case.
```

### Step 5b — Original plan text

- Implement a compacting/generational collector that moves objects and repoints the handle table.
- Because every safepoint root and every cross-object reference is a handle, relocation is safe.
- **Test:** a program that allocates a graph, forces compaction, and still reads correct values
  through handles; the explicit-root mark-sweep path remains for languages that opt out.

### Step 6 — Other backends

- wasm: handles are already i64 indices — map to a wasm-side table; JS: objects are references,
  so handles are unnecessary (JS GC is the host's) — document the divergence.
- Only after native is solid.

---

## 4. What each language opts into

- **Not every language needs this.** Faleth (no GC), Ruven (ownership), Sylth (ARC) keep their
  current paths. Gorn/Opal-like and any future JVM/Go/OCaml-like frontends opt into safepoints +
  handles.
- The IR features are **additive and opt-in**: `Feature::PreciseRoots` / `Feature::RelocatableRefs`
  extended onto the existing `Feature` gate, so `easyc --target-report` can say exactly whether a
  program needs them.

---

## 5. Risk notes

- Steps 1–2 are **pure IR + one frontend**, low risk, fully reversible.
- Step 3 changes native codegen for the opt-in language only; other languages' output must be
  byte-identical (guard with the differential/native tests).
- Steps 4–5 are the real risk: relocation correctness. Keep the explicit-root mark-sweep path as
  the default and the moving path opt-in until it is proven by the graph/compaction test.
- Never change `Func`/`Program` by plain field addition; never insert enum variants mid-enum.
