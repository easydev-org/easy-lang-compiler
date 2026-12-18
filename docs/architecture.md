# Architecture & repo-split plan (dependency map before surgery)

This document is the **pre-split dependency map** of the single `easy-lang-frontends` crate.
It exists so we split along *real* boundaries, not guessed ones. Every arrow below was measured
from the actual `crate::` references in the source, not from intent.

## 1. Measured module dependency graph

`A -> {B,C}` means module A references `crate::B` / `crate::C`.

```
ir        -> {}                  (B builtin enum only; just a doc-mention of ssa)
ssa       -> {ir, managed, nodule, opal}     <-- two roles mixed, see §3
types     -> {}
langspec  -> {}
frontend  -> {}

abi       -> {schema, types}
schema    -> {lang0000_ty, types}
marshal   -> {schema, types}
library   -> {abi, frontend, lang0000_ty, types}
stub      -> {json, marshal, schema, types}
interop   -> {schema, types}

target    -> {ssa, ssa_native, ssa_wasm}
ssa_native-> {ir, ssa}                        <-- backend: NO frontend / NO abi deps
ssa_wasm  -> {ir, ssa, ssa_native}            <-- only shares a helper with native

wasm_engine-> {wasm}
wasm      -> {lang0002, lang0005, managed, plugin, ssa, wasm_engine}
plugin    -> {lang0000_ssa, lang0001..0005, langspec, managed, ssa, wasm, <probe langs>}

managed   -> {caps, lang0004, nodule}
nodule    -> {managed}
earthvm   -> {compile_source_for, lang0004, lang0005, managed, nodule, opal, plugin, ssa}

frontend  -> {}
mono      -> {frontend}
lang0000_ssa -> {frontend, ir, lang0000_str, mono, ssa}
lang0001  -> {ir, library, managed, plugin, ssa, types}
lang0002  -> {compile_source_for, ir, library, managed, plugin, ssa, types}
lang0003  -> {ir, library, managed, plugin_ssa_lang, ssa, types}
lang0004  -> {frontend, lang0005, library, ssa, types}
lang0005  -> {ir, ssa}
opal_ssa  -> {ir, opal, ssa}
```

### Key facts this graph proves
- **Backends are cleanly isolated**: `ssa_native` and `ssa_wasm` depend only on `ir` + `ssa`
  (the IR), plus their own toolchain (cranelift / wasmi). **Zero** frontend deps, **zero** abi deps.
  → backends can be their own crate/repo today.
- **Frontends depend only on `ir` + `ssa` (+ abi/types/library for the ABI-surface helpers, + managed
  for GC policy)**. **Zero** backend deps. → frontends can be their own crate/repo today.
- **`toolchain-agnostic IR hub = { ir, ssa-IR-portion }`** is what everything routes through.
- **The only thing blocking a clean IR crate is that `ssa.rs` mixes two roles** (see §3).

## 2. What is genuinely coupled (must move together)

| cluster | modules | why coupled |
|---|---|---|
| **ABI / IDL** | `abi, types, schema, marshal, stub, library, interop, ddl, proto, net_idl, json, http, netserver` | the cross-language contract; `library` also pulls `frontend`/`lang0000_ty` for the ABI surface — that one edge must be inverted (pass a surface in, don't import the frontend) |
| **runtime (EarthVM)** | `managed, nodule, caps, earthvm, ssa::Interp` | GC policy, mailboxes, domains; the interpreter is the reference runtime |
| **backends** | `ssa_native, ssa_wasm, target` | share register-provenance analysis (`str_set`/`list_set`/`rec_slot`) — today duplicated; should share a `backend-common` |

## 3. The one real fault line inside `ssa.rs`

`src/ssa.rs` is two things in one file:

- **lines ~102–493: the IR data model** — `Inst`, `Func`, `Block`, `Term`, `Ty`, `BinOp`, `Program`,
  builders. Pure data. Depends on **nothing** except `ir::B` (which should move here).
- **lines ~494–3458: the reference interpreter** — `SVal`, `Interp`, `eval_bin`, the EarthVM glue
  (`nodule`/`opal`/`managed`). This is *runtime*, not IR.

**This split is the whole reason we can (and must) have a standalone `easy-lang-ir` crate**: extract
`Inst/Func/Block/Term/Ty/BinOp/Program/Builder` (+ `ir::B`) into IR; leave `SVal/Interp` in runtime.

Note `ir.rs :: B` is referenced by `Inst::Builtin(Reg, crate::ir::B, …)`, and `ir::B` itself has no
deps — so `B` belongs **inside** the IR crate (rename `ir` → the builtin module of `easy-lang-ir`).

## 4. Proposed repo split (6 repos + internal crates)

Design rule: **repo boundary = dependency boundary that is already clean.** Where two things must
share logic (backends), keep them **one repo with several crates**, not several repos.

```
easy-lang-ir          [no_std]   IR data model: Inst/Func/Block/Term/Ty/BinOp/Program + B builtins
                                 + serialization (postcard) + the IR schema version constant.
                                 ← the hub; everything depends on it; semver-strict, ABI-tested.

easy-lang-abi              [no_std]   abi/types/schema/marshal/stub/library/ddl/proto/interop
                                 + docs/abi-v1.md + conformance tests. The cross-language contract.
                                 (library takes an ABI *surface* as input → no frontend dep.)

easy-lang-runtime     [no_std]   SVal/Interp + managed/nodule/caps/earthvm + ARC + scheduler
                                 + allocator + easy-elf (ELF writer). The reference runtime.

easy-lang-backends    [mixed]    ONE repo, several crates:
   ├─ backend-common  [no_std]   shared register analysis + builtin lowering (dedup native/wasm)
   ├─ backend-native  [no_std]   cranelift → x86-64 ELF   (uses vendored cranelift-nostd)
   ├─ backend-wasm    [no_std]   → .wasm
   └─ backend-llvm    [std]      → LLVM IR via inkwell   (std only; LLVM needs libstd/C++ runtime)

easy-lang-frontends   [no_std]   ONE repo, crate per language (already modelled this way):
   ├─ lang-sdk                    the wasm-plugin SDK (ABI surface)
   └─ lang0000..lang0005, frontend, mono, + probe langs
   → optionally promoted to 5 repos later (crate boundaries are already clean).

easy-lang-plugins     [wasm]     the built *.wasm artifacts + their build (or 5 tiny repos).
                                 Depends only on lang-sdk's PLUGIN_ABI.

easyc                 [bin]      the driver/CLI: wires frontends → IR → a chosen backend.
```

Why **not** three backend repos: `backend-native` and `backend-wasm` today duplicate the
register-provenance analysis and builtin lowering (measured: native has 46 builtin arms, wasm 13).
Splitting them into separate repos would force that shared code to be **duplicated across repos**
(worse than today). `backend-common` in one repo lets the three backends share it.

## 5. no_std policy

- **cranelift & wasm paths are already no_std** (vendored `cranelift-nostd/`; `alloc::` throughout).
  Keeping them `no_std` costs ~nothing today — it is a lint-level discipline, not a rewrite.
- **LLVM path is the exception**: `inkwell`/`llvm-sys` need libstd + a C++ runtime + shared libs.
  → `backend-llvm` is a **separate crate that is allowed `std`**. The rest stay `no_std`.
- So "暂时不管 no_std" is unnecessary: no_std is free on native/wasm; only the LLVM crate opts out.
  (If we ever hard-fork on easyos/no_std, `backend-llvm` simply isn't built for that target.)

## 6. Migration order (do crate-first, promote to repos second)

1. `easy-lang-ir`: split `ssa.rs` into `ir-model` (data) + keep `SVal/Interp` for runtime; move `ir::B`
   into it. **No behavior change**; all tests must stay green.
2. `easy-lang-abi`: move the ABI/IDL cluster; invert the one `library → frontend` edge (take a surface).
3. `easy-lang-runtime`: move `SVal/Interp/managed/nodule/earthvm` + `easy-elf`.
4. `easy-lang-backends`: extract `backend-common` from the duplicated native/wasm analysis; wire it in.
5. Frontends/plugins are **already crates** (`sdk/*-plugin`); promote per need.
6. Only then, if we want `backend-llvm`, add it as a `std` crate in `easy-lang-backends`.

Each step is a pure **move + re-export**, verified by the existing 1761-test suite — the IR/ABI
semantics never change in these steps, which is what makes the split safe.

### Progress
- ✅ **Step 1 (IR)** — done (commit `3793442`): `src/ir_model.rs` is the self-contained IR model
  (Ty/Inst/Block/Func/Program/builders/SsaError + `B`/`CORE_STDLIB`), zero `crate::` code deps;
  `ssa.rs` keeps only the runtime and re-exports it via `pub use crate::ir_model::*`.
- ✅ **Step 2 (ABI cluster laid out)** — the 13 self-contained ABI/IDL modules now live in
  `src/lang_abi/` (`abi/types/schema/marshal/stub/interop/ddl/proto/net_idl/json/http/netserver/
  lang0000_ty` + `library` seam), wired with `#[path]` in `lib.rs`; the cluster's only external
  `crate::` deps are *within* the cluster (verified) — i.e. it is already `easy-lang-abi`-shaped.
  The `library → frontend` edge is only in `#[cfg(test)]` + the Flint adapters
  (`surface_from_flint`/`library_abi`/`type_text_to_shared`), which will move to a
  `frontend-adapter` seam when the physical crate is cut.
- ✅ **Step 3 (runtime)** — the reference runtime now lives in `src/runtime/`
  (`ssa.rs` = SVal/Interp/eval, `managed`, `nodule`, `caps`), wired via `#[path]`. Its only non-test
  external deps are `ir_model` + `host` (+ `easy_elf`); zero frontend/backend deps. The `Host` trait
  (`net_*` services) was extracted to dependency-free `src/host.rs` so `Interp` no longer pulls
  `opal`. `opal`/`earthvm`/`opal_ssa` stay out (they orchestrate frontends) — they are a layer above
  the pure runtime.
- ✅ **Step 4a (backend-common seed)** — extracted `src/backend_common.rs` (~685 lines): the shared,
  target-agnostic IR **provenance analysis** (`str_regs`/`list_regs`/`dict_regs`/`str_list_regs`/
  `list_of_list_regs`/`list_of_rec_regs`/`functions_returning_*`/`global_*_fields`/`build_rec_slot`).
  Depends only on `crate::ir` + `crate::ssa` — zero cranelift. `ssa_native` now re-exports it
  (`pub use crate::backend_common::*`) so its call sites are unchanged, and both backends will share
  ONE analysis instead of divergent copies. (Next: switch `ssa_wasm`'s own `wasm_*_regs` copies to
  this module — it was missing the `BinOp::Add` list-concat rule, a latent wasm bug the shared
  version fixes.)
- ✅ **Step 4b (wasm uses backend-common)** — done: `ssa_wasm` dropped its private `wasm_*_regs`
  copies and calls `backend_common::{list_regs,dict_regs,str_regs_p,str_list_regs_pp}`. The one
  semantic difference (native treats a str-index byte as a str because its *codegen* distinguishes;
  wasm relies on the set, so the byte must stay int) is handled by a `index_str_yields_str: bool`
  flag (native true, wasm false). Verified on node: `[1,2]+[3,4]` is a list on wasm (was broken),
  and `s[i]` stays a byte. `tests/wasm_backend_common.rs`.

## 6b. Workspace progress (crate-first, git-repo later)

We chose **Cargo workspace now, separate git repos later** (independent compile/test/CI per crate,
but one atomic commit can still cross crate boundaries while edges are being cut). Status:

- ✅ **`easy-lang-ir` is a real crate**: `crates/easy-lang-ir/` (no_std, only `serde`+`postcard`),
  builds standalone (`cargo build -p easy-lang-ir --target x86_64-unknown-none`). The root crate
  depends on it (`easy-lang-ir = { path = "crates/easy-lang-ir" }`) and re-exports it as
  `crate::ir_model`, so every existing `crate::ssa::{Inst,…}` path is unchanged.
- Root `Cargo.toml` is now a `[workspace]` (members: `crates/easy-lang-ir`; `elf` joins as a path
  dep). The wasm plugin crates under `sdk/*` are `exclude`d — they build independently for
  `wasm32-unknown-unknown`.
- ✅ **`easy-lang-abi` is a real crate**: `crates/easy-lang-abi/` (no_std, only `serde`), 13
  ABI/IDL modules; root `pub use easy_lang_abi::{abi,types,schema,…}`. The ABI unit tests (57) moved
  with the code and run under `cargo test -p easy-lang-abi`.
- ✅ **`easy-lang-runtime` is a real crate**: `crates/easy-lang-runtime/` (no_std, dep only
  `easy-lang-ir`). Its `lib.rs` is the former `ssa.rs` (SVal/Interp/eval + `pub use easy_lang_ir::*`),
  plus `host`/`managed`/`nodule`/`caps` modules. Root re-exports them (`crate::ssa` = the runtime
  crate root, `crate::host`/`managed`/`nodule`/`caps` = the sibling modules). The `managed` tag /
  `MANAGED_RT` cross-check moved to `src/lang0004.rs` tests (runtime must not depend on a frontend).
- ✅ **`easy-lang-backends` is a real crate**: `crates/easy-lang-backends/` (no_std; deps
  `easy-lang-ir` + `easy-elf` + cranelift-codegen/frontend + target-lexicon). Holds
  `backend_common` (shared provenance analysis), `ssa_native` (cranelift -> easyos ELF), and
  `ssa_wasm` (wasm codegen). Root re-exports all three by name. `tests/native_builtin_coverage.rs`
  now reads the moved `ssa_native.rs` path.
- ✅ **Root crate renamed to `easy-lang-frontends`** (`crates/` layout unchanged): package
  `easy-lang-frontends`, lib `easy_lang_frontends`; the `easyc` binary stays in the same package
  (`src/main.rs`). All `easy_lang_compiler::*` imports (845 refs across tests/src/sdk) became
  `easy_lang_frontends::*`. The **git repo name stays `easy-lang-compiler`** (only the crate was
  renamed). This completes the crate split: ir / abi / runtime / backends / frontends(+easyc).
  (`src/runtime/` + `host` + `elf`), `easy-lang-backends` (`backend_common` + `ssa_native` +
  `ssa_wasm`), then `easyc` (driver + frontends). Each promotion = real `Cargo.toml` + `pub use`
  shim, verified by the 1762-test suite.

## 6c. Crate independence + publish readiness (verified)

Each crate builds, tests, and packages **on its own**, so the future git-repo split is mechanical:

| crate | depends on | standalone `cargo test -p` |
|---|---|---|
| `easy-lang-ir` | — | ✅ (unit tests live in dependents) |
| `easy-lang-abi` | — | ✅ 57 |
| `easy-lang-runtime` | `easy-lang-ir` | ✅ 29 |
| `easy-lang-backends` | `easy-lang-ir`, `easy-elf` | ✅ 0 (tested via root) |
| `easy-lang-frontends` | ir, abi, runtime, backends, `easy-elf`, `wasmi` | ✅ + integration |

Dependency direction is a strict DAG (`ir`/`abi` leaf → `runtime`/`backends` → `frontends`); no cycles.

**Publish readiness:** every intra-workspace dependency carries `version = "0.1.0"` alongside `path`,
plus `description`/`license`/`repository`, so `cargo package` works (`easy-lang-ir` and
`easy-lang-abi` package clean today; `runtime`/`backends`/`frontends` package once their deps are
published — the resolution order is `ir → abi → runtime → backends → frontends`). That publication
order is the prerequisite for the git-repo split.

**Dependency trimming:** `easy-lang-frontends` no longer depends on cranelift / target-lexicon /
libm / postcard / serde (they were unused there — codegen lives in `easy-lang-backends`). It keeps
only `easy-elf` (its `Target` is in the public compile API) and `wasmi` (wasm plugin execution).

## 6d. Backend layering: core seam vs concrete targets

The `Backend` trait + `Backends` registry now live in their own crate so "add a target" is a
leaf-only change:

```
easy-lang-ir
     ↑
easy-lang-backend-core   Backend/Output/Tier + Backends registry + compile_to_with
     ↑            ↑        (deps: easy-lang-ir only — no cranelift, no wasm)
easy-backend-cranelift   easy-backend-wasm   (future: -js, -jvm/-dex, -llvm)
```

- `easy-lang-backend-core` = the seam (trait + registry). Zero concrete targets, zero codegen.
- `easy-lang-backends` = the concrete generators today (`backend_common` provenance analysis +
  `ssa_native` cranelift/ELF + `ssa_wasm`) plus `default_set()` / `compile_to()`.
- Root `crate::target` is a re-export of `easy-lang-backend-core` (so `target::{Backend, Output,
  Backends}` keep resolving); `crate::compile_to` delegates to `easy-lang-backends`.

**What "add a backend" really means per target:**

| target | kind | effort |
|---|---|---|
| Web / JS | output-format variant | ✅ new leaf crate (`ssa_js`) implementing `Backend`; deps = `easy-lang-ir` + core |
| Android dex / JVM bytecode | output-format variant (stack machine) | ✅ new leaf; needs an internal SSA→stack lowering, invisible to others |
| macOS / iOS native | ⚠️ NOT a new backend — a **platform port inside the cranelift leaf**: AArch64 ISA + Mach-O object writer (today `easy-elf` is ELF-only) + Darwin syscall ABI (today `SYSCALL_STUB` is x86-64 Linux `syscall`, `_start` is `mov rax,60`) | real porting work |

So the trait makes output-format targets cheap; native OS/ABI is target-parameterisation *inside*
the native backend, not a free new impl.

## 6e. Feature-gated targets: "can this program compile to that backend?"

Yes — this is the core design, now made explicit. A target declares the set of IR **features** it
can encode (`Backend::supported_features()`); a program's used-feature set is computed from the
instructions it actually contains (`easy_lang_backend_core::program_features`). Then:

```
can_compile(program, backend)  ==  program_features(program) ⊆ backend.supported_features()
```

`missing_features()` returns the difference, and `easyc --target-report <lang> <file> <out>` prints it:

```
$ easyc --target-report lang0005 prog.gorn js
target: Js (ssa-js)
program uses: ["scalar-arith","control-flow","call","print","strings","lists","dicts","arrays","vectors"]
RESULT: OK — this program is entirely within the Js feature set

$ easyc --target-report lang0005 captured-lambda.gorn js
RESULT: BLOCKED — needs features outside Js: ["extern-link"]
```

Feature vocabulary (`easy-lang-backend-core::Feature`): ScalarArith, ControlFlow, Call, Print,
Strings, Lists, Dicts, Records, Arrays, Vectors, Maps, Closures, Generators, Messaging, Syscall,
Memory, Atomics, Fibers, Locals, Thunks, ExternLink.

- **Full backends** (native cranelift, wasm) support *all* features (default `supported_features()`),
  so they accept any program.
- **JS** declares the subset it implements (no closures/generators/messaging/syscalls/memory/…).
- **A language whose every construct lowers into a target's feature set compiles there directly**;
  otherwise the build fails with the exact missing-feature list — never a wrong value. That is the
  mechanism for "a JS-shaped language targets JS; a syscall/memory-shaped one cannot".

## 7. Immediate hygiene

- Root had **317 `core.*` dumps (62 GB)**; removed and already `gitignore`d (`/core`, `/core.*`).
- IR-schema changes and wasm plugins. **Before first release the ABI is `1` and is edited in place**
  (no bump): to keep old encodings valid, **append new `Inst`/`Ty` variants at the END of the enum** —
  inserting mid-enum renumbers every later postcard tag and breaks decoding ("Hit the end of buffer").
  After publishing, **any** schema change must bump `PLUGIN_ABI` so a stale plugin fails loud
  ("ABI mismatch"). In either case, after changing `Inst`/`Ty` you must **rebuild all five wasm
  plugins** (`sdk/lang000N-plugin`, `--target wasm32-unknown-unknown`) or the plugin tests fail on
  decode.
## 6f. Open foreign symbols: target-specific capabilities without touching HIR/MIR

The closed `Rt` runtime ABI covers portable semantics (allocation, collections, strings, printing,
exceptions, concurrency). New capabilities — including **target-specific** ones such as CLR LINQ —
must not change the IR enums or the global feature list.

- **IR extension point**: `MInst::Call { callee: Callee::Foreign(name), .. }` (and HIR
  `CallExtern(name)`) carries only a symbol **name string**; the IR never enumerates it.
  - `std/…`: portable semantics; the MIR runtime library (`easy-lang-mir/src/rtlib.rs`) provides a
    default implementation and every backend can use it or override it.
  - `opt/<target>/…`: an optional target-specific implementation hint for a `std/…` operation.
  - `ext/<target>/…`: a target-specific capability only that target implements.
- **Resolution is a backend step**, after lowering and before optimization/emission:
  1. `rtlib::resolve_foreign_default(&mut m, &override_list)` maps known `std/…` symbols to their
     runtime op (e.g. `std/list/sum` → `Rt::ListSum`), except symbols the target overrides.
  2. `rtlib::unresolved_foreign(&m)` lists what is left; a target rejects the program naming the
     symbol (`program uses foreign symbols not supported by this target: [...]`).
  3. `rtlib::link_rtlib(&mut m)` links the MIR runtime helper for the resolved runtime ops.
- **Example (CLR LINQ)**: `B::Sum` lowers to the portable symbol `std/list/sum`. Native/JVM/JS/BEAM
  link the rtlib loop; the CLR backend keeps `std/list/sum` unresolved, emits a
  `System.Linq.Enumerable::Sum` call and adds the `System.Core` assembly reference. HIR/MIR, the
  `Feature` enum and `Rt` are unchanged; the frontend only emits the generic `B::Sum`.
- **Language target declaration** is a separate, orthogonal mechanism: `Language::supported_outputs`
  (wasm plugins export `easy_targets()`), checked by `compile_to_for_language` / `easyc --emit` /
  `--target-report` before backend selection. `jamo` declares JVM only and `chamo` declares CLR only.
- **Cost/tradeoff**: open symbols lose enum exhaustiveness; the symbol-resolution gate restores
  fail-loudly behaviour at compile time. A symbol table (`easy-lang-runtime-spec`) can carry names,
  signatures and purity so optimizers know which foreign calls are pure.
