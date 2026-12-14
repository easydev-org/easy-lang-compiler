# Compiler architecture: one SSA mid-end IR

The family has **one canonical intermediate representation** — an SSA mid-end IR — and
every language lowers to it. This is the "clean, unified" architecture (chosen as option A).

```
 language source
   │  parse        (per language: its surface syntax)
   │  check        (per language: types / ownership / effects / …)
   ▼
 lower() ─────────▶  ssa::Program     ◀── THE canonical IR (virtual registers + basic
                       │                  blocks + block parameters, i.e. phi)
          ┌────────────┼─────────────────────────┐
          ▼            ▼                          ▼
   ssa::Interp   ssa_native (cranelift)     ssa_wasm
   (interpret)   (x86-64 machine code,      (portable .wasm)
                  optimizable SSA→SSA)
```

## Why SSA (not a stack machine)

The IR is **virtual-register + basic-block + block-parameter SSA** — every instruction names
its operands and its result (`r3 = add r1, r2`), each register is assigned once, and
control-flow joins use block parameters (a phi). This is exactly Cranelift's / LLVM's model,
which is why:

* **optimization is possible** — constant folding, CSE, DCE, inline, escape analysis need
  explicit dataflow, not an implicit operand stack;
* **lowering is 1:1** — SSA→cranelift and SSA→wasm need *no* "reconstruct registers from a
  stack" guesswork (the weakness of the old stack IR's JIT);
* static-typed frontends can carry types on registers and optimize strongly.

The old stack/bytecode IR (`ir::Instr`) is retained only as a legacy interpreter format and
is being retired; new work targets `ssa`.

## The three engines (same program, one semantics)

Given one `ssa::Program`, all three run it and must agree (verified in tests):

| engine | file | what it is |
|---|---|---|
| `ssa::Interp` | `src/ssa.rs` | reference semantics (tree/block interpreter) |
| `ssa_native` | `src/ssa_native.rs` | SSA → cranelift → x86-64 machine code / ELF |
| `ssa_wasm` | `src/ssa_wasm.rs` | SSA → `.wasm` (each SSA block → a wasm block; regs → locals) |

Verified end-to-end: `fib(10)` = **55** on the interpreter, on real native machine code
(`ssa_native`, executed via mmap), and in Node's WebAssembly engine (`ssa_wasm`).

## How a language plugs in

A language keeps only its parser + checker, then implements `lower_ssa(src) -> ssa::Program`
using the shared `ssa::FnBuilder` (straight-line `const`/`bin`/`load`/`define`/`call`, and
structured `if_else` / `while_loop` that thread live variables through block parameters).
That's it — it immediately runs on all three engines and compiles to native and wasm.

Reference implementation: `src/spinel.rs::lower_ssa`.

## What goes in the IR — and what must NOT

The IR is a small, orthogonal, **low-level** instruction set shared by every language and every
backend. Two rules keep it healthy:

- **Syntax stays in the frontends.** Lambda syntax (`{ x -> }`, `|x|`, `{ x in }`), query-looking
  sugar, etc. are parser concerns. The IR only carries the *semantics*: `MakeClosure(func, caps)`
  produces a closure value, and `CallInd` / `CallInd2` / `Apply` call one. No language's surface
  syntax is admitted into the IR.
- **Library operators are not IR primitives.** `map` / `filter` / `fold` / `groupBy` are *composed*
  from existing primitives, never baked in as new `ir::B` variants. They are written **once** in a
  shared layer — `ssa::FnBuilder::emit_map_with` / `emit_filter_with` / `emit_fold_with` — and every
  frontend (Kael / Ruven / Sylth / …) calls that shared helper, supplying only its lambda body. This
  mirrors LINQ: `Enumerable.Where` is library code shared by all .NET languages, not an IL opcode.

Corollary for adding a `B` variant: it is a contract across **all** backends (interpreter, native,
wasm), so it must be implemented in each, or the operation must be rejected. A backend must **fail
loudly** on a builtin it does not implement — never silently return a default (the wasm backend used
to emit `0` for unknown builtins; that is now a compile error). New *library-style* operators should
go through the shared `emit_*` helpers instead of extending `B` at all.

## Migration status

* **Done:** SSA IR + interpreter + cranelift backend + wasm backend (all proven).
* **Done:** Saren lowers to SSA (template for the rest).
* **In progress:** migrating the remaining languages from the legacy stack IR
  (`ir::Instr`) / bespoke evaluators to `lower_ssa`, and retiring the parallel
  Faleth-AST backend (`backend.rs`) and text-transpilation paths so there is exactly ONE
  pipeline.
