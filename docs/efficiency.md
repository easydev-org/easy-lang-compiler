# Faleth efficiency — algorithmically optimal; the rest is the backend's job

Scope note: the goal is that **our language/compiler emits algorithmically optimal
code**. The strength of the *code generator's optimization passes* (cranelift vs
LLVM) is explicitly **out of scope** — it is the backend's responsibility, not the
language implementation's.

## What "algorithmically optimal" means here (and we meet it)
Checked by disassembly of real programs (see `bench/`, `examples/hashmap_real.fl`):

- **No redundant recomputation** in loops: each arithmetic op appears once.
- **Array indexing `a[i]`** compiles to x86 scaled addressing `(base, index, 8)` —
  a single instruction, the optimal form. Not "recompute base each step".
- **Struct-field + array `m.vals[i]`** folds to one `disp(base, index, scale)`
  instruction with the field offset constant-folded:
  `0x80(%rcx,%rax,8)` (vals), `0x100(%rcx,%rax,8)` (used). Offsets verified exact
  (keys@0, vals@0x80, used@0x100 for 16×i64 arrays).
- Comparisons widen i8→i64 explicitly (uextend), no hidden cost.

So address computation, index folding, and constant field offsets — the parts the
*frontend/IR* controls — are optimal.

## What is NOT our concern (backend optimization passes)
Residual `mov`/`jmp` in some loops come from **register allocation and copy
propagation** inside cranelift (its `opt_level`). Enabling `opt_level=speed` is
set, but cranelift's optimizer is weaker than LLVM's (no inlining, weaker LICM /
copy-prop). That accounts for the measured gap to gcc -O2 — and is the backend's
domain, by decision not in our scope.

## Measured (same host, work-loop sum i*i, 200M iters; `bench/run.sh`)
| impl | ms |
|---|---|
| Faleth (cranelift, opt=speed) | ~138 |
| gcc -O0 | ~548 |
| gcc -O2 | ~122 |

Faleth ~4x faster than unoptimized C (cranelift does SSA+regalloc even at opt=none)
and ~13-15% slower than gcc -O2 — the gap is cranelift-vs-LLVM pass strength.

## Bottom line
Faleth's compiler produces **algorithmically optimal** code (optimal addressing,
no redundant work). Efficiency differences vs a mature `-O2` toolchain are due to
the backend optimizer, which is out of scope by design.

## Function collection engine — benchmark (TODO, not yet measured)

The shared functional-collection engine (`ssa::FnBuilder::emit_map_with` /
`emit_filter_with` / `emit_fold_with`, used by Kael / Ruven / Sylth) is built from
the same low-level IR primitives, so it is *algorithmically* a straight loop with a
single indirect call per element. What is **not** measured yet:

- **No functional-workload benchmark exists.** `bench/` only has a scalar `while`
  loop (`perf.fl` vs `perf.c`), timed once with `date` (no warmup, no statistics).
- **No cross-language comparison** for `map/filter/fold` chains (Rust / C# / Go).
- **No data on the known cost**: each element crosses an indirect call (`CallInd`,
  a closure value), which the cranelift backend does **not** inline or devirtualize.
  A `xs.map { it*2 }.filter { .. }.fold(0,+)` chain therefore pays closure-allocation
  + call overhead per element; mature `-O2` toolchains inline it away. The size of
  this gap is currently **unknown** — it must be measured, not assumed.

Planned benchmark (when picked up):
- Workloads: `(0..N).map(f).filter(p).fold(0,+)` at several N; `sort`; a string pass.
- Reference: the same algorithms in Rust and C# (.NET) (and Go), release/`-O2`, same host.
- Method: warmup + multiple runs, report median + spread (not a single `date`).
- Report both **wall time** and the **per-element overhead** attributable to the
  closure/`CallInd` (to show where inlining/devirtualization would close the gap).

Until this exists, **no claim of parity with mature languages** is made for the
functional operators — the scalar-loop numbers above cover only straight-line code.
