# Code-generation backends

The compiler is **multi-backend by design**. Every language lowers to the shared,
stack-based IR ([`ir::Instr`](../src/ir.rs) — 49 ops, dynamic `V` values, `Obj` heap
handles, domains, generators). That IR is **ours**, not cranelift's: cranelift is only one
backend's internal representation, never the surface.

```
source ──front-end──▶ ir::Program (our stack IR)
                          │
              ┌───────────┴────────────┐
              ▼                         ▼
   CraneliftBackend              WasmBackend
   (IR → cranelift SSA →         (IR → .wasm stack machine)
    x86-64 machine code)         portable: browser / edge / WASI
              │                         │
              ▼                         ▼
        native bytes               .wasm module
```

The seam is the [`target::Backend`](../src/target.rs) trait and the
[`target::Backends`](../src/target.rs) registry:

```rust
pub trait Backend {
    fn id(&self) -> &'static str;
    fn output(&self) -> Output;             // Native | Wasm
    fn tier(&self) -> Tier;                  // Jit | Aot
    fn supports(&self, instr: &Instr) -> bool;
    fn supports_program(&self, p: &Program) -> bool;   // default: all instrs
    fn compile(&self, program: &Program) -> Result<Vec<u8>, String>;
}
```

Adding a target = implement `Backend` (codegen) for a new `Output`. Runtime services
(GC, strings, vectors, domains, builtins) live in `Nodule`/`Services`, so a backend only
emits code that *calls* them — it never re-implements language semantics.

## Backends

| id | output | tier | wraps |
|---|---|---|---|
| `cranelift-x86_64` | `Native` | AOT | `jit::compile_program` (IR → cranelift → x86-64) |
| `wasm32` | `Wasm` | AOT | hand-emitted `.wasm` (no new crates) |

`target::compile_to(&program, Output::Wasm)` picks the first backend that
`supports_program` and compiles it; if none supports the program it returns an error
(and the caller falls back to the interpreter).

## WASM backend

The wasm backend (`src/backend_wasm.rs`) proves the IR is portable — the *same* IR that
becomes x86-64 also becomes a runnable `.wasm` module. Our IR and wasm are both stack
machines, so arithmetic/compare/logic/locals map 1:1. Arbitrary `Jmp`/`Jz`/`Jnz` targets
(flat program counters) are bridged with a **dispatch loop** (`br_table` over a `pc`
local), the IR operand stack lives in linear memory (`sp` global, 8-byte `i64` slots),
and `Print` becomes a host import `env.print(i64)`.

Supported subset: integers/bools, arithmetic/logic/compare, locals (`Stash`/`Load`),
`Dup`/`Pop`, `Jmp`/`Jz`/`Jnz`, `Call`/`Return`, `Print`, `Halt`. Objects, strings,
vectors, domains, generators and actors stay on the native/interpreter path for now.

Try it:

```
easyc --wasm lang0000 examples/answer.fl -o answer.wasm   # CLI
# or in a real engine (Node):
node -e "WebAssembly.instantiate(require('fs').readFileSync('answer.wasm'),
  {env:{print:console.log}}).then(({instance})=>console.log(instance.exports.main()))"
```

## Backend capability matrix (measured, pinned by `tests/backend_matrix.rs`)

Frontends emit ~68 distinct `ir::B` builtins. Coverage differs per backend:

| backend | role | coverage |
|---|---|---|
| `ssa::Interp` (interpreter) | reference semantics | **full** (all emitted builtins) |
| `ssa_native` (cranelift → ELF) | primary AOT | **full for the core surface**; an unimplemented builtin is a compile-time error, never a silent 0 (`Pow`/`FloorDiv`/`Abs`/`Min`/`Max` now implemented; `Format`/`TypeOf`/`DictUpdate`/`SetUnion`/`Replace3`/`Pop` reject) |

> **Fixed (native i64 printer / `B::Str`):** two real native-AOT defects were found and fixed, each
> pinned by a regression test:
> - **`i64::MIN` printed as garbage.** The integer printer took `ineg(v)` to get |v|; for `i64::MIN`
>   that negation overflows and wraps to itself, so signed digit extraction produced control bytes.
>   Fixed by extracting digits with **unsigned** div/rem (|MIN| is `2^63` as an unsigned bit pattern).
>   Test: `tests/native_i64_min_print.rs`.
> - **`B::Str` (value → string) was unimplemented on native.** `.toString()` / `str(x)` fell through
>   to the catch-all and produced an empty string (interpreter was correct). Added the native arm
>   (string passthrough, else `emit_int_to_str`). Test: `tests/native_builtin_str.rs`.
> - **Missing data segment for `B::Str`-only programs.** A program whose only string operation is a
>   runtime int→string conversion (e.g. `42.to_string()`) has no `Inst::Str` literal, so the ELF
>   `need_data` check omitted the data segment — but `emit_int_to_str` writes to the string heap at
>   RUNTIME, so the binary **segfaulted**. Fixed by counting `B::Str` as needing the data segment.
>   Same test file. (Also: Ruven gained a `to_string`/`to_str`/`toString` method mapping to `B::Str`.)
> - **Missing data segment for `Result`-only programs.** `Ok`/`Err` build 2-word OBJECT-HEAP values
>   (`emit_obj_alloc`), so a program that only builds a `Result` (no string/list/closure) also needed
>   the data segment — same class of bug as the `B::Str` one above. Fixed by counting `OkNew`/`ErrNew`
>   in `need_data`. Test: `tests/native_result_data_segment.rs`.
| `ssa_wasm` (portable) | secondary, portability proof | **narrow** (see below) |

**`ssa_wasm` supported:** integers/bools, arithmetic/logic/compare, strings
(upper/lower/strip/replace/split/find/…), locals, control flow, calls, and the collection
builtins it implements (`Append`/`Contains`/`Find`/`IndexOf`/`Split`/`Lower`/`Upper`/`Strip`/
`Replace`). Element access (`xs[i]`), `.len()`, and scalar reducers (`sum`, `fold`, `zip` size)
work.

**`ssa_wasm` known limits (by design, documented not silent):**
- **`s.split("")`**: the interpreter yields one 1-char string per character; native yields a single
  element holding the whole string (a raw UTF-8 char splitter is not implemented on native). Neither
  crashes; for character iteration prefer `s.chars()`-free forms like indexing `s[i]`.
- **Whole-container printing is NOT supported** — the wasm printer emits only packed strings and
  integers, so printing a whole LIST/DICT value yields its raw address. (Read elements via `xs[i]`
  or `.len()` instead; that data is correct.)
- Builtins it does not implement (`Join`, `Sorted`, `Reversed`, `Sum`, `MinList`, `MaxList`, `Keys`,
  `Values`, `Enumerate`, `Range`, the `Result`/set builtins, …) are a **clear compile error** — the
  backend never silently returns 0 (it used to; fixed). See `tests/wasm_unsupported_builtin_errors.rs`.

The rule enforced by `tests/backend_matrix.rs`: **interpreter == native** for the sampled core
surface, and **wasm is loud about what it cannot do**.

### Error / trap semantics across backends

Runtime-error behaviour is backend-dependent by design (AOT has no exception mechanism):

| condition | interpreter | native (AOT) |
|---|---|---|
| integer `x / 0`, `x % 0` | raises a runtime trap (`SsaError::DivZero`) | returns **0** (guarded, no SIGFPE) |
| out-of-range list/dict index | yields `Unit` (null) | **bounds-clamped to 0** (negative or too-large index never reads out of range) |
| printing a `bool` | `true` / `false` | `1` / `0` (native is an untyped i64 machine; a bool value is 0/1 and is indistinguishable from an int at the print site without static bool tracking) |

The interpreter's **trap** is not incidental — it is the signal the EarthVm supervisor uses to
restart/escalate a failing domain (`tests/earthvm_supervision.rs` deliberately divides by zero to
trigger it). Native can't trap (no unwinding), so it guards instead; a native program that would trap
on the interpreter returns 0. This is a pinned **design boundary**, not a bug: portable code should
avoid relying on traps, and use the `Result` channel for recoverable errors.

### String-list provenance on the native backend

A string is a *packed* value (`ptr<<32 | len`); a list is a bare mmap pointer. The native printer
decides per register whether to render text or a decimal, so it must know when a list's elements are
strings even when the list is built dynamically. The native backend tracks this with a set of
provenance rules (`str_list_regs` / `str_set` in `src/ssa_native.rs`), extended to cover every
construction path:

- a list literal whose elements are all strings, or appended with a string (`add`/`addAll`);
- results of string-preserving builtins (`split`, `sorted`, `reversed`, dict `keys()`);
- `listOf(..).map { it.toString() }` / `map { it + "!" }` — element from an indirect call whose
  lambda returns a string; the lambda **parameter** is typed string via a joint fixpoint
  (`functions_str_ret_and_params`) so string ops on it stay strings;
- a `[str]` **returned** from a user function (`ret_str_list`) or **passed** as a parameter;
- a `[str]` stored in a **struct field** (`str_list_fields`);
- nested `[[str]]`: `chunked`/`windowed`/`flatten` inner chunks, and `joinToString` on an inner list
  whose static element type is unknown (per-element runtime dispatch in both join passes).

All of these are pinned interp==native by `tests/kael_native_str_list.rs` and
`tests/kael_str_list_paths.rs`. The scalar integer printer stays *static* (a huge negative int such
as `i64::MIN` must not be mistaken for a packed string — `tests/native_i64_min_print.rs`).


## Adding a new backend (e.g. aarch64 native, or a second wasm path)

1. Add an `Output` variant if the artifact kind is new.
2. Implement `Backend`: advertise `supports`, encode `ir::Instr` → target bytes.
3. Register it in `Backends::default_set()` (or build a custom set).
4. Nothing else changes — front-ends and IR are untouched.
