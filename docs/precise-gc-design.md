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

### Step 2 — Frontend emits safepoints (one language first)

- In a language that allocates (Gorn/Basalt), compute the live reference registers at each
  allocation site (a small backward liveness pass over the SSA block) and record a `SafePoint`.
- Still no backend use; **verify the safepoint set is correct on small programs** (unit test the
  liveness result, not execution).

### Step 3 — Native backend: spill roots at safepoints (non-moving)

- At each safepoint, before the allocation, the backend stores the listed root registers into a
  contiguous **root array** (a stack slot / data page) whose base + count it passes to the
  collector entry point.
- Collector (mark-sweep) now scans this exact root array **in addition** to the explicit
  `bs_root_*` stack. No moving yet.
- **Test:** a loop that allocates while holding a reference on the "stack" keeps the reference
  alive across a forced collection; garbage is still reclaimed. Differential vs interpreter.

### Step 4 — Handle table (non-moving first, then moving)

- Introduce an indirection for cross-GC references: every heap reference stored in a root/safepoint
  slot is a **handle** (index into a table `slot -> current address`), not a raw pointer.
- Non-moving collector: the table is identity (handle resolves to a fixed address) — proves the
  indirection plumbing without relocation risk.
- **Test:** same programs; behaviour identical, handles resolve correctly.

### Step 5 — Moving collector behind the handle table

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
