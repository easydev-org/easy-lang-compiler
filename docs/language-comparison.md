# The five core languages — what we transplant, drop, and add

This document is the design charter for the **five first-priority languages**:

| language | extension | lineage | role |
|---|---|---|---|
| **Faleth**   | `.faleth` | systems / C·Zig (no GC) | the systems tier + ABI endpoint; emits static ELF |
| **Kael**     | `.kael`   | Kotlin / Swift | null-safety `T?` + `Result`; the "no null/error bombs" application language |
| **Ruven**    | `.ruven`  | Rust / Nim | compile-time ownership / borrow checking |
| **Sylth**    | `.sylth`  | Swift | value semantics + ARC (refcount, `deinit`, `weak`) |
| **Gorn**     | `.gorn`   | Go | goroutine-style concurrency; runtime compiled into the binary |

Guiding principles (restated from `family-charter.md`):

1. **One paradigm per language.** Each language makes exactly one answer to memory, errors,
   concurrency and abstraction. We do **not** bolt a second paradigm onto a language "for convenience".
2. **Transplant the good idea, drop the historical baggage.** For every feature we ask: *does it
   carry its weight, or is it legacy debt we only keep because the original language couldn't break
   compatibility?* If it is debt, **we do not transplant it**.
3. **One backend, one ABI, one stdlib core.** All five lower to the canonical SSA IR, share the
   canonical ABI v1 (`abi-v1.md`) and the same linker/runtime; cross-language calls go through the
   typed boundary (`library-abi.md`, `stub.rs`), and multi-language programs run on **EarthVM**.
4. **No wheel reinvention.** Iteration, sorting, string algorithms, collections, Result helpers, GC,
   fibers, and the marshalling layer are written **once** and reused by all five.

Legend for every table below: **✔ transplant** (keep the good idea), **✘ drop** (historical baggage
we deliberately refuse), **➕ add/ours** (something the family invents or unifies beyond the original).

---

## 1. Faleth — systems tier (C / Zig lineage)

Declared profile: manual memory + `defer`, no GC, `ref T`, width-exact integers, `export fn` library
surface (the ABI's systems endpoint). This is the language *every other* language links against.

| feature | decision | notes |
|---|---|---|
| zero-cost native codegen, direct `call` | ✔ | one static ELF; shared cranelift backend |
| manual allocators / arena (`std/arena.fl`) | ✔ | explicit, no hidden allocation |
| `defer` (LIFO, runs on early return) | ✔ | replaces C's `goto cleanup`; deterministic |
| width-exact integers `i8..u64`, `usize` | ✔ | no integer-promotion footguns |
| bitwise integer ops | ✔ | `& | ^ << >>` (Int operands) at standard precedence; type-checked Int->Int; interpreter + AOT — `tests/faleth_bitwise.rs` |
| string literals + `str` type | ✔ | `[len][bytes]` heap strings; `print("hi")` / a `str` local / a `str`-returning call print on interpreter AND native (`str_print` writes the bytes; the SSA interpreter honours `write` syscalls) — `tests/faleth_strings.rs` |
| `ref T` with **escape checking** | ✔ | refs to locals cannot escape (caught at compile time) |
| struct **return by value** | ✔ | `fn mk() -> P { .. return p }` then `q = mk(); q.x` works (assigning a call result to a struct var keeps the field layout) — `tests/faleth_struct_return.rs` |
| `export fn` typed library ABI | ✔ | the family's systems endpoint (`library-abi.md`) |
| **C preprocessor / macros** | ✘ | unsound, textual; not transplanted |
| **implicit integer promotions & UB** | ✘ | width-exact + defined behavior instead |
| fixed-array `[i64; N]` **bounds safety** | ✔ | in-bounds reads/writes exact; an out-of-range index is a no-op/0 on the native backend (no arbitrary-memory read, no corruption, no crash) and an explicit error on the interpreter (`tests/faleth_array_bounds.rs`) |
| fixed-array **parameters** indexable | ✔ | a `ref [i64; N]` parameter can be indexed (`xs[i]`) in the callee, including across an `export fn` module boundary — `tests/faleth_array_param.rs` |
| cross-language collection payload | ✔ (fixed arrays) / — (dynamic lists) | the `export fn` boundary carries scalars and fixed arrays `[T; N]` by pointer (`tests/faleth_array_param.rs`, `tests/xlang_bitwise.rs`); managed DYNAMIC lists (`[T]` in Gorn/Sylth/Kael) are runtime-owned and do not cross the C-ABI `export fn` edge — that is the documented systems-boundary scope, not a defect. Faleth's `[T]` (no length) is a declared-but-unusable type (only `[T; N]` is real). |
| **manual `malloc/free` pointer soup** | ✘ | `ref T` + allocators + escape checks, not raw pointers |
| **header/source split, ODR, link-order fragility** | ✘ | real modules (`--import`), one namespace |
| `syscall` returns `i64` errno (error-as-value) | ✔ | no exceptions in the systems tier |
| fibers + context switch (shared runtime) | ✔ | `Contexts`/`ctx_switch` shared with all |
| ➕ **emit real static ELF + `--emit-abi-version`** | ➕ | binary self-describes its ABI; no other systems lang does this by default |

Deliberately **not** here: classes, GC, ownership checking, exceptions — those are other languages.

---

## 2. Kael — null-safety + Result (Kotlin / Swift lineage)

Single focus: turn `null` and errors into values the **type checker forces you to handle**.

| feature | decision | notes |
|---|---|---|
| `T?` nullable + flow-narrowing (`if x != null`) | ✔ | Kotlin's best idea |
| `Result<T,E>` + `?` propagation | ✔ | the family's ONE error channel (no exceptions); `?` propagates the original payload and short-circuits; combinators (`map`/`andThen`/`getOrElse`) run only on Ok and pass Err through untouched; `?` inside a lambda body is **rejected** (it could not propagate out of the lifted lambda — use `try`/`catch`) |
| **non-local `return`/`break` from lambdas = error** | ✘ | Kotlin footgun; we require local control flow |
| **`!!` (assert-not-null) operator** | ✘ | the exact bomb we remove — no escape hatch |
| scope functions `let/also/takeIf/takeUnless` | ✔ | but with clear semantics, not 6 overlapping ones |
| data classes, sealed + exhaustive `when` | ✔ | checked exhaustiveness, no `else` fall-through |
| extension functions (type-directed dispatch) | ✔ | one canonical mangle (`__ext_<ty>_<name>`) |
| **implicit `it` in single-arg lambdas** | ✘ | ambiguous; require an explicit parameter name |
| **operator overloading via fixed names (`plus`, `invoke`…)** | ✘ | surprising; not transplanted |
| checked checked exceptions | ✘ | n/a — errors are `Result`, never thrown |
| **`companion object` as a second namespace** | ✘ | replaced by plain top-level `const`/`fun` (one place) |
| generics with multiple bounds | ✔ | `where T : A, B` |
| coroutines `async/await`, `yield` generators | ✔ | lowered to the SSA fiber/task model |
| collections: `map/filter/fold/groupBy/associateBy/chunked/windowed/…` | ✔ | eager, complete; `sortedBy` etc. are **builtins** (run on AOT/wasm) |
| ➕ prelude is **plain Kael source** (`import std/math/collections/strings`) | ➕ | users can read/extend the stdlib, not opaque builtins |
| ➕ `?` is the ONLY error propagation (no `throw`, no `try/catch` as the recommended path) | ➕ | one recommended form; `try{}/catch` exists only for `Result` unwrapping |

Drop rationale: Kotlin's `!!`, `it`, `companion object`, operator-overload names, and non-local
returns all exist for historical/ergonomic reasons and each has a safer or clearer replacement. We
keep the *ideas* (null safety, Result, data/sealed, extensions, coroutines) and drop the *escape
hatches*.

---

## 3. Ruven — ownership / borrow (Rust / Nim lineage)

Defining mechanism: a real **ownership checker** rejects the classic memory errors *before* codegen.

| feature | decision | notes |
|---|---|---|
| move semantics + `Copy` for scalars | ✔ | `str` owns; `i64/bool/&T` copy |
| borrow checking (`&T`, `&mut T`) | ✔ | conflicting mutable/shared borrows rejected |
| **field-level borrow splitting** (`&s.a`, `&mut s.b`) | ✔ | different fields of a struct can be borrowed simultaneously (two shared, or shared+mut, or even two mut); a whole-struct borrow overlaps every field; nested paths (`&s.inner.x`) supported |
| use-after-move / double-move / use-after-drop | ✔ (rejected) | compile-time, zero runtime cost |
| move-while-borrowed | ✔ (rejected) | soundness |
| lifetimes / borrow regions | ✔ (lexical to block end) | simple & sound; no annotation burden yet |
| loop `break` / `continue` | ✔ | in `while` and `for .. in lo..hi`; `break` exits the innermost loop, `continue` skips to the next iteration — `tests/ruven_break_continue.rs` |
| free `len(x)` / `str_len(x)` | ✔ | length of a string or a list, usable in expressions — `tests/ruven_len.rs` |
| string **`starts_with`/`ends_with`/`contains`** (and camelCase aliases) | ✔ | substring predicates on native + interpreter via the shared builtins — `tests/ruven_string_predicates.rs` |
| struct **field assignment** `p.x = v` | ✔ | `base.field = value;` on a `mut` struct binding (value semantics; reads and updates, incl. `p.x = p.x + k`); mutating through an immutable binding is rejected — `tests/ruven_field_assign.rs` |
| **`match` expression** `match x { 1 => .., _ => .. }` | ✔ | literal / `_` wildcard arms, arm bodies are expressions (or `{ blocks }` / `print(..)` statements), FIRST matching arm wins; `match` also works as a statement; lowers to a nested if/else through a result cell on interpreter + native — `tests/ruven_match.rs`, `tests/ruven_control_flow.rs` |
| **`Result<T,E>` + `Option<T>`** | ✔ | `Ok(x)` / `Err(x)` / `Some(x)` / `None`; `.isOk`/`.isErr`/`.isSome`/`.isNone`/`.unwrap`/`.expect`/`.unwrapOr`; types parse as `Result<A,B>` / `Option<A>` — `tests/ruven_result_option.rs` |
| **`?` error propagation** `let y = f(x)?;` | ✔ | if the operand is `Err`/`None`, RETURN it from the enclosing fn; else yield the payload. Requires the fn to return a Result/Option. (Bare `?`, no `From` conversion — see below.) — `tests/ruven_question_op.rs` |
| **`match` Result/Option deconstruction** `Ok(v) => ..` / `Some(x) => ..` | ✔ | payload patterns bind the payload (Ok/Some via `Unwrap`, Err via `UnwrapErr`) into the arm body — `tests/ruven_control_flow.rs` |
| `loop { .. }` | ✔ | unconditional loop; exit via `break` (lowered to `while true`) — `tests/ruven_control_flow.rs` |
| **`if let PAT = EXPR { } else { }`** | ✔ | desugared to a one-arm `match` — `tests/ruven_control_flow.rs` |
| **enums with payloads** `enum E { A, B(i64) }` | ✔ | `E::Variant(args)` builds a tagged value; `match v { E::Variant(x) => .. }` matches on the tag and binds payload — `tests/ruven_enums.rs` |
| **tuples** `-> (i64, i64)`, `(a, b)`, `t.0`/`t.1`, `let (a, b) = ..` | ✔ | canonical multiple-value form; lowered to a list value — `tests/ruven_tuples.rs` |
| **`unsafe` blocks** | ✘ | we do **not** transplant `unsafe` (interop goes through the typed ABI + a systems tier, not C-ABI UB) |
| **trait/impl coherence, blanket impls, specialization** | ✘ | Rust's trait system tax; not transplanted into a core language |
| **macro_rules! / procedural macros** | ✘ | compile-time build complexity; dropped |
| **`?` `From`-conversion plumbing** | ✘ | bare `?` propagation IS supported (see above); the `From`-based auto-conversion of error types is not — one family `Result` error model, no conversion maze |
| **async runtimes (tokio-style) / executors** | ✘ | concurrency is per-language (Gorn goroutines / Sylth tasks), not a trait ecosystem |
| lifetimes-prone reference-returning APIs | ✘ | discouraged; values + `ref` params only |
| ➕ ownership checks are **observable on AOT** | ➕ | accepted programs run as real ELF; violations fail *before* codegen (the Ruven AOT test suite) |
| ➕ one error model shared with Kael (`Result`) | ➕ | no `From`/`?`-conversion maze |

Rationale: Rust's *safety* is the transplant; Rust's *trait/macro ecosystem machinery* is the debt we
decline. Interop with the raw system layer is Faleth's job (typed ABI), so `unsafe` isn't needed.

---

## 4. Sylth — value semantics + ARC (Swift lineage)

Defining mechanism: reference types with a real refcount + value types with copy semantics.

| feature | decision | notes |
|---|---|---|
| `class` = refcounted reference, `deinit` on zero | ✔ | ARC, observable deinit |
| return a class from a function | ✔ | a returned object's ownership transfers to the caller (its scope-exit release is skipped, a class-returning call result is owned) — the caller reads its fields and the live count returns to 0 — `tests/sylth_class_return.rs` |
| `struct` = value type, copied on assignment | ✔ | mutations don't alias; a struct-typed FIELD (nested struct, `o.i.v`, even 3 levels deep) reads/writes correctly — `tests/sylth_nested_struct.rs` |
| collection ergonomics | ✔ | trailing closures (`xs.fold(0) { a, x in a + x }`, `xs.map() { x in .. }`), `.count`/`.length` (list/str/map), `.first`/`.last` element properties, in-place `xs.sort()` / `xs.reverse()`, and `xs.sorted(by:)` with a custom comparator closure (Swift `areInIncreasingOrder` semantics) — `tests/sylth_collection_ergonomics.rs` | `reduce(init)` (fold alias), `min()`/`max()`, and `joined(separator:)`/`join(..)`, and `any`/`all`/`allSatisfy` accumulate over ALL elements (previously only the last) — `tests/sylth_reduce_min_joined.rs`, `tests/sylth_any_all_accumulate.rs`; `prefix(n)` (Swift alias of `take(n)`) — `tests/gorn_sortdesc_sylth_prefix.rs`; `firstIndex(of:)`/`index(of:)` (aliases of `indexOf`, -1 miss) — `tests/gorn_while_sylth_firstindex.rs`; `dropFirst()`/`dropLast()` — `tests/sylth_drop_first_last.rs`; **Swift string methods** `uppercased`/`lowercased`/`hasPrefix`/`hasSuffix`/`replacing(_:with:)`/`trimmed` — `tests/sylth_swift_strings.rs`; **map properties** `m.keys`/`m.values` (Swift-style, in addition to the methods) — `tests/sylth_map_properties.rs` |
| list **element type** tracked | ✔ | `Kind::List(tag)`/`Kind::Map(ktag)` carry the element/key kind, so `xs[0].v` on a `[Class]`/`[Struct]` list resolves fields, and `m.keys()` types as `[Str]`/`[Int]` per the map key — `tests/sylth_list_elem_type.rs` |
| map element type tracked | ✔ | `Kind::Map(ktag, vtag)` also carries the VALUE kind, so `m[k]` on a `{K:[T]}` map yields a list (indexable), not Int; `m.containsKey(k)`/`hasKey(k)` — `tests/sylth_dict_contains.rs`; whole-map printing of list values renders each list (`{k: [e0, e1]}`) — `tests/map_list_value_print.rs` |
| list literal with a fresh call element | ✔ | `[mk()]` hoists the element's owned +1 into a hidden local released at exit, so the element neither leaks (`live=0`) nor dies before its field is read — `tests/sylth_list_elem_type.rs` |
| `weak` references (non-retaining, nil-able) | ✔ | a weak ref to a deallocated object reads nil, never stale; dangling raw use rejected |
| loop `break` / `continue` | ✔ | in `while` / `for .. in lo..hi` / `for .. in list`; `break` exits the innermost loop, `continue` skips to the next iteration — `tests/sylth_break_continue.rs` |
| statically-typed, no implicit numeric conversion | ✔ | predictable; `Str`/`Bool` return types are carried into the SSA type table so the AOT backend prints a function-returned string correctly (not its packed bits) |
| bitwise integer ops | ✔ | `& | ^ << >>` (Int operands) at standard precedence, on interpreter and AOT — `tests/sylth_bitwise.rs` |
| **retain cycles solved by `unowned`/manual `weak` discipline only** | △ | we keep `weak`; a cycle collector is *not* promised for Sylth (Sylth is ARC, not GC). Fields participate in ARC (store retains, overwrite/dealloc releases); a genuine cycle leaks and is **reported** (`retain-cycle: … leaked … break the cycle with weak`) rather than silently miscounted (`tests/sylth_retain_cycles.rs`) |
| **implicit `self` capture rules that surprise** | ✘ | explicit capture; no hidden `[weak self]` dance required |
| **protocol witness-table complexity / existentials** | ✘ | not transplanted (interfaces stay simple) |
| **`@objc`/runtime reflection** | ✘ | no Obj-C runtime baggage |
| optionals + `guard`-style early exit | ✔ | via the shared `T?` (same as Kael's null safety) |
| generics (monomorphized, erased) | ✔ | `<T>` on funcs/methods/structs/classes; type parameters are ERASED (the runtime is dynamically typed), so `T` is a checker wildcard — syntax, arity and bodies are fully checked, programs run identically on interpreter + AOT (`tests/sylth_generics.rs`) |
| **enums with associated values** `enum E { case A, case B(Int) }` | ✔ | `E.Variant(args)` builds a tagged value; `switch v { case .Variant(let x): .. }` matches on the tag and binds the payload (registered as a struct with `__tag`/`__variant`/`p0..` so field reads and printing reuse existing machinery) — `tests/sylth_enums.rs` |
| **`String(x)` / `Int(s)` conversions** | ✔ | int→string and string→int, on interp + native — `tests/sylth_conversions.rs` |
| **`switch`** (value + enum cases) | ✔ | literal cases match by `==`; `.Variant(let x)` cases match by tag and bind payload; `default` is the final arm |
| ➕ deinit/ARC **observable on the AOT backend** | ➕ | struct copy independent, class `deinit` printed (the Sylth AOT test suite) |
| ➕ one `T?` semantics shared with Kael | ➕ | the family has a *single* optional model |

Rationale: Swift's value/ARC model is the transplant; its Objective-C-era runtime and protocol
machinery are debt. Cycles are the user's `weak` discipline (honest: ARC ≠ GC).

---

## 5. Gorn — concurrency + compiled-in runtime (Go lineage)

Defining mechanism: goroutine-style concurrency, and the runtime is **compiled into the binary**.

| feature | decision | notes |
|---|---|---|
| `go`-style lightweight concurrency (SpawnTask/Await, fibers) | ✔ | lowered to the shared task/fiber model |
| runtime compiled into the binary (one static image) | ✔ | literally holds: prelude + program = one ELF |
| simple `for`/`if`, no parentheses, fast compile | ✔ | ergonomic, low ceremony |
| multiple return values | ✔ | pairs / `Result` |
| **`panic`/`recover`** | ✘ | errors are `Result` (family rule); no panic/recover |
| **implicit `init()`, package-level global init order** | ✘ | not transplanted (init-order bugs) |
| **`interface{}`/`any` (untyped)** | ✘ | gradual typing stays *inside* a language; the boundary is statically typed |
| **`nil` on typed pointers everywhere** | ✘ | optionality is explicit (`T?`), not ambient `nil` |
| **GOPATH / lack of real modules** | ✘ | real modules (`--import`) |
| stdlib facades: string/number maps, Result | ✔ | written once over the shared `std/` |
| ➕ concurrency shares the **same fibers/runtime as all languages** | ➕ | not a per-language scheduler |
| ➕ **channel serialization semantics** — a `recv` *suspends* the goroutine and it resumes from exactly where it stopped (locals/accumulators survive the block); mailboxes are **FIFO** (sent order = received order); all-blocked-on-empty is a reported deadlock, not a hang | ➕ | `tests/gorn_channels.rs` pins FIFO order, state-survives-block, loop-receive counters, and deadlock detection |
| ➕ same `Result`/`T?` as Kael & Sylth | ➕ | one optional/error model across the family |

Rationale: Go's *simplicity + goroutines + compiled-in runtime* are the transplant; `panic/recover`,
`interface{}`, implicit init, `nil`, and GOPATH are debt. Gorn reuses the family runtime instead of a
private one.

---

## 6. Cross-language interop & the EarthVM advantage

The five languages are **not five islands**. The family is built so they compose:

### 6.1 What is shared (avoid wheels)
| concern | one implementation | used by |
|---|---|---|
| **canonical data layout / ABI** | `src/abi.rs` (ABI v1, frozen; `abi-v1.md`) | all five |
| **IPC byte codec** | `src/marshal.rs` | all five (cross-process) |
| **typed boundary stubs** | `src/stub.rs` (schema interface → client/server) | all five |
| **shared Type IR (IDL)** | `src/types.rs`, `src/schema.rs` | all five (boundary types defined once) |
| **SSA IR + cranelift → ELF** (no optimisation passes yet) | `src/ssa.rs`, `src/ssa_native.rs` | Faleth, Ruven, Gorn (+ AOT for Sylth/Kael) |
| **SSA interpreter + GC policies + fibers** | `src/ssa.rs::Interp`, `src/nodule.rs` | all five (EarthVM domains) |
| **collections / string algorithms** | Kael prelude (`import collections/strings`) | all five (surface wrappers only) |
| **GC (mark-sweep / refcount+cycle / generational)** | `src/managed.rs`, `src/nodule.rs` | managed languages on one VM |
| **ELF writer / syscalls / fibers** | `elf/`, `std/syscall` path, `ctx_switch` | all five |
| **multi-language host** | `src/earthvm.rs` | a program may be built from several languages |

### 6.2 How they call each other
- **In-process, static link (zero marshalling):** a Faleth `export fn` is called by another language
  compiled into the same ELF via a direct `call`; complex objects cross as opaque **handles** (u64),
  errors as `Result`, strings as `(ptr,len)`. (`library-abi.md`, `abi-check*` guard drift.)
- **Cross-process / isolated domains:** a schema `interface` is turned into `stub.rs` client/server
  marshalling over a `Transport` (IPC). `easyc --gen-stubs` / `--gen-handlers` emit both sides.
- **EarthVM:** many language *domains* share one `Nodule` (one heap per policy, one scheduler),
  message-passing between domains (`SendMsgTo` / `RecvMsg`), supervision, and per-domain GC policy.
  This is the family's "operating system" advantage: the runtimes are *already* co-resident.

### 6.3 Why EarthVM makes us better than "just C ABI"
- **Shared GC + shared scheduler** across managed languages: a Kael value handed to a Sylth domain is
  moved/owned per the boundary, not copied through a `void*`.
- **Per-domain GC policy** (mark-sweep / refcount+cycle / generational) on one runtime — pick the
  right memory model per language without separate VMs.
- **Typed boundary with version + size handshakes** — no silent struct-drift across languages.
- **One standard library core** — collections/strings/Result written once, wrapped thinly per surface.

---

## 7. What the family adds beyond the originals (➕ summary)

| addition | why it matters |
|---|---|
| **A single frozen canonical ABI v1** across five languages + systems tier | no two languages disagree on a byte |
| **Typed library descriptor with `abi_version` + per-value `size_of` + drift check + runtime `abi_version()`** | safe evolution across versions/hosts |
| **Ownership pairing machine-checked** (`free_bytes` for buffers, `release_*` for handles) | no leaks by construction at the boundary |
| **Small-aggregate by-value + one SysV calling convention** | C-ABI-parity performance |
| **Result-only error channel + one optional model `T?`** family-wide | errors/absence never silently escape |
| **Shared fibers + EarthVM multi-domain scheduler** | real concurrency without per-language runtimes |
| **One stdlib core in plain source** (Kael prelude) | every language reuses; users can read it |
| **AOT observability of the "signature mechanisms"** (ownership rejects, struct value semantics, ARC deinit, actor/buffer) | the language's promise is proven on real ELF, not only in an interpreter |

---

## 8. What we deliberately do NOT do (anti-goals)

- **No second paradigm per language** (e.g. no GC in Faleth, no `unsafe` in Ruven, no traits/macros
  in a core language, no `panic`/`recover` in Gorn).
- **No deprecated/legacy spellings kept "for compatibility"** — one recommended form only; migration
  is bounded (`family-charter.md` §4).
- **No C-ABI `void*` boundaries** — the typed ABI is the contract; the systems tier (Faleth) is where
  raw system access lives.
- **No per-language re-implementation of stdlib/GC/scheduler** — those are shared.
- **No frozen probes as product surface** — the ten frozen languages are docs-only.

---

## 9. Status snapshot (honest)

- **ABI:** data layout frozen at v1.1 (iN/bool/f32/f64/str/[T]/?/Result/struct/enum/handle); version
  handshake (text + runtime), per-value `size_of`, drift check, ownership pairing, small-aggregate by
  value, real calling-convention test — all CI-green. **`Result<T,E>` and `T?` cross the wire (binary
  `marshal` and JSON) with tag AND payload intact** (an `Err("boom")` stays `Err("boom")`, `Ok(42)`
  stays `Ok(42)`) — previously the binary codec dropped the Result payload and JSON turned Err into
  `{"Err":null}` (`tests/abi_result_payload.rs`). A string RETURNED from a function prints correctly
  on the AOT backend for Kael, Gorn and Sylth (params are typed by their declared kind and the
  backend marks a call result string when its callee returns one) — `tests/xlang_string_return.rs`,
  `tests/sylth_string_return.rs`; **a list prints as `[e0, e1, ...]` on the AOT backend, including a
  list RETURNED from a function** (interprocedural; `tests/list_return_print.rs`); a **map prints as
  `{k: v, ...}`** with string keys rendered as text, including a returned map, and Gorn parses
  `{k: v, ...}` dict literals (previously the parser hung on them) — `tests/map_print.rs`; a **struct
  prints as `{f: v, ...}`** including a returned struct (interprocedural); a cell-wrapped record
  (Sylth value structs) and a direct record base (Kael data classes) both render, with fields sorted
  by name and a packed-string `__type` printed as text, matching the interpreter — `tests/struct_print.rs`;
  a **nested list (`[[1,2],[3]]`)** recurses into each inner list (one newline on the outermost only),
  matching the interpreter, for Sylth/Kael/Gorn — `tests/nested_list_print.rs`; a **struct's list
  field prints as `[...]`** (direct and when the struct is returned from another function, via a
  program-wide field-name analysis) — `tests/struct_list_field.rs`; `xs.sorted()` returns a real
  ascending list on native (`tests/sorted_native.rs`); `map.keys()`/`values()` type-check as
  list-producing (`tests/map_keys_values.rs`); a **list-of-strings prints as text** `[ab, cd]` on
  native and Gorn has `sorted()` (`tests/strlist_and_gorn_sorted.rs`); **`"a,b".split(",")`
  type-checks as `[Str]`** and runs/prints on native (`tests/sylth_split.rs`); **string methods that
  return a string (`trim`/`replace`/`upper`/`lower`) type-check as `Str`** and chain
  (`trim().upper()`), running on both backends; **`xs.join(sep)`** joins a `[Str]` list into a string
  on native too (two-pass length-then-copy) — `tests/sylth_string_methods.rs`; **whole-print of a
  builtin list result** (`m.keys()`/`values()`/`xs.sorted()`/`reversed()`) renders `[...]` on native
  via a print-only list set (element access unaffected) — `tests/builtin_list_print.rs`; **string-keyed
  `m.keys()` elements/whole-print render as text** `[a, b]` on native (a str-keyed dict is detected
  from its `NewDict` keys, with a str_set/str_list_set fixpoint) — `tests/string_key_map_print.rs`; **nested
  map/struct**: a struct's map field (`p.m["a"]` / `print(p.m)`) and a list stored as a map value
  (`print(m[1])` -> `[10, 20]`) work on native — `tests/nested_map_struct.rs`.
- **Five languages ABI-parity:** the same `add(i64,i64)->i64` is byte-identical across Faleth, Kael,
  Ruven, Sylth and Gorn (`tests/abi_cross_language.rs`).
- **Cross-language in one ELF:** a Ruven/Gorn/Sylth/Kael program calls a Faleth `export fn` by its
  plain (unprefixed) name and the single linked ELF runs it (`tests/interop_*`, `tests/cli_ext_dispatch.rs`).
- **EarthVM:** cross-domain `send`/`recv` works for all five; multi-domain concurrency with per-domain
  GC policy/stats and OTP-style supervision are tested (`tests/earthvm_core_*.rs`). **A struct
  (`SVal::Rec`) crosses a mailbox intact** (encoded as a heap container with a `b'R'` marker; the
  receiver rebuilds a real record, so its fields are readable and it prints correctly), as do lists
  and dicts — `tests/cross_domain_payloads.rs`.
- **Typed list literals** `let xs: [i64] = [a, b, c]` retain their elements (the lang0005 lowering
  zero-allocated BOTH `[T]` and `[T; N]`, dropping the `[a,b,c]` initializer; only `[T; N]` is
  zero-allocated now, `[T]` parses its literal) — `tests/gorn_typed_lists.rs`.
- **Strings + collections** are present in all five (see the matrix below), with `map/filter/fold` in
  all five and maps in four, and first-class functions/closures are in all five. The remaining gap is
  advanced-feature surface (closures, generators, async/await) is now aligned across the five;
  remaining variance is in stdlib breadth and per-language idiom polish, not capability gaps.

---

## 10. Current core-language capability matrix (maturity snapshot)

This table records what is **implemented and tested** (interpreter + native AOT where applicable)
across the five first-class languages. It exists so "maturity" is measured, not asserted. Every row
is backed by a `tests/*` regression.

| capability | Faleth | Kael | Ruven | Sylth | Gorn |
|---|---|---|---|---|---|
| string literals + `len/upper/lower/trim/find/replace/split` | ✔ | ✔ | ✔ | ✔ | ✔ |
| list literal `[a,b,c]` + index + `len` | ✔ | ✔ | ✔ | ✔ | ✔ |
| `sum/min/max/contains/indexOf/count/first/last` | ✔ | ✔ | ✔ | ✔ | ✔ |
| `reversed/sorted/isEmpty` | ✔ | ✔ | ✔ | ✔ | ✔ |
| `distinct/take/drop/zip/enumerate` | ✔ | ✔ | ✔ (`skip` aliases `drop`) | ✔ | ✔ |
| structural combinators `flatten/chunked/flatMap` | ✔ | ✔ | ✔ | ✔ | ✔ |
| `windowed/zipWith/partition` | ✔ | ✔ | ✔ | ✔ | ✔ |
| `associateBy/associateWith/groupBy` | ✔ | ✔ | ✔ | ✔ | ✔ |
| `associate { k to v }` (ordered Pair form) | — | ✔ | — | — | — |
| nested indexing `c[0][0]` | ✔ | ✔ | ✔ | ✔ | ✔ |
| higher-order `map/filter/fold` (inline lambda) | ✔ | ✔ | ✔ | ✔ | ✔ |
| maps `{k:v}` + `get/insert/keys/values` | ✔ | ✔ | ✔ | ✔ | (dict via vec/dict builtins) |
| fixed arrays `[T; N]` | ✔ | — | — | — | — |
| closures (first-class fn values) | ✔ | ✔ | ✔ | ✔ | ✔ |
| generators (`yield`) / `async`-`await` | ✔ | ✔ | ✔ | ✔ | ✔ |
| `Result<T,E>` / `Option<T>` + accessors | — | ✔ | ✔ | — | ✔ |
| error propagation `?` | — | ✔ | ✔ | — | — |
| enums with payloads | — | ✔ (sealed + data) | ✔ | ✔ | — |
| tuples / multiple return values | — (return by value) | ✔ (`Pair`) | ✔ | — | ✔ |
| `String(x)` / `Int(s)` conversions | — | ✔ (`toString`/`toInt`) | ✔ (`to_string`) | ✔ | — |

Known IR-level limitations (documented, not hidden):
- **Gorn** now tracks *list-of-list* element types (zip/enumerate), so `z[0][1]` reads the inner
  element and list-producing methods support direct chaining; both are covered by
  `tests/gorn_nested_lists.rs`.
- **First-class functions/closures** (assign a lambda/function to a value, call it indirectly) exist
  in all five languages (`tests/{ruven,sylth,gorn,faleth}_closures.rs`), with `map/filter/fold` also
  inline. Capture status differs by lineage: **Kael and Gorn capture locals** (closed-over env is heap
  materialised), while **Ruven and Sylth are capture-free** for a bound lambda value — pass the value
  as an argument instead (a documented per-language limit, not a uniform one; see §15 rows).
- **Generators (`yield`)** and **async/await** are in all five languages (a generator call collects
  its yields into a list; `await f(..)` spawns a task and waits; tests `{ruven,sylth,gorn,faleth}_
  {generators,async}.rs`). The advanced-feature surface (closures, generators, async) is now aligned.

The **EarthVM** layer (shared `Nodule`, per-domain GC policy, cross-domain `send`/`recv` for all five,
multi-domain concurrency, and OTP-style supervision) is covered by
`tests/earthvm_core_matrix.rs`, `earthvm_core_concurrency.rs`, and `earthvm_supervision.rs`.

---

## 11. Known immaturities (honest, not hidden)

- **List operations are eager, not fused.** `xs.map(f).filter(g)` allocates a fresh list per step; the
  SSA has no optimisation passes, so there is no loop/map-filter fusion or intermediate-list elision.
  The merged `CollOp`/`B` IR makes a shared fusion pass feasible, but it is not written yet.
- **Combinator coverage differs by lineage (intentional, not a gap).** All five share the core
  combinators (map/filter/fold, flatten/chunked/flatMap, distinct/take/drop/zip/enumerate,
  windowed/zipWith/partition, associateBy/associateWith/groupBy). Two Kael-idiomatic forms stay
  Kael-only **by design**, because they depend on Kotlin's data model that the other lineages do not
  share: `associate { x -> k to v }` (needs a first-class ordered `Pair`, which Faleth/Ruven/Sylth/Gorn
  do not have — they map with `associateBy`/`associateWith` instead) and `sortedBy { it.k }` (a lazy
  keyed sort over a Kotlin collection); the other four offer the value sort `sorted()`/`sort()`.
  This is the same "one paradigm, one answer" rule as the per-language error models — a Kael
  collection method is not forced onto a language whose data model lacks its prerequisite.
  `Pow`/`FloorDiv`/`Abs`/`Min`/`Max`/`Pop`/`DictPop`/`SetDefault`/`DictUpdate`/`Replace3` are now
  implemented on native; set builtins, `Sorted`, `any`/`all` (no-lambda form),
  `Sum`/`Min`/`Max`/`Contains`/`IndexOf` are all implemented on native. A builtin with **no** native
  lowering (`Format`, `TypeOf`, `SetUnion`/`SetIntersection`/`SetDifference`, `SetAdd`, `Expect`,
  `Copy`-value, …) is **rejected at compile time** with a clear "not implemented on AOT" error —
  never silently returning a wrong 0 (the five core frontends only emit builtins the native backend
  handles, so this guard never affects them). The Opal probe language (`lang0006`) is an
  *interpreter-only* frontend — its own native path is independently incomplete and untested, so the
  mutating builtins above are validated by building IR directly (`tests/native_mutating_builtins.rs`),
  which is exactly how the backend consumes them.
- **Per-language idiom polish** (naming, error messages) is uneven.
- **Error-model parity is by-language, not universal.** `Result<T,E>`/`Option<T>` + `?` live in
  Kael, Ruven and Gorn; Sylth carries `T?` optionals but not `Result`/`?`; Faleth (systems tier) uses
  error-as-value (`syscall` errno) rather than the family `Result`. This is the intended per-language
  answer to errors, not a gap to close uniformly.
- **Enums**: C-style `enum E { A, B }` is in Faleth (ordinal tags, `tests/faleth_enum.rs`) and Gorn
  (`iota`/const blocks); **enums with payloads** are first-class in Kael (sealed/data), Ruven
  (`enum E { A(i64) }` + `match`) and Sylth (`enum E { case A(Int) }` + `switch`). Faleth expresses a
  payload enum as a tagged struct (the ABI shape); `union` is rejected everywhere (unsafe punning).
- **Tuples / multiple values**: Ruven and Gorn return multiple values; Kael has 2-tuples (`Pair`);
  Sylth and Faleth return a single value.
- **`String(x)`/`Int(s)`-style conversions** exist where idiomatic (Kael `toString`/`toInt`, Ruven
  `to_string`, Sylth `String()`/`Int()`); Faleth/Gorn coerce via `str()`/parse helpers instead.

### Maturity work landed recently (evidence, not assertion)

These were real interp/native divergences (wrong native OUTPUT, not documented normalizations) and are
now closed, each pinned by a discriminating interp==native regression:

- **Gorn frontend** — `true`/`false` literals, `!`, `&&`/`||` short-circuit, Go-style typed params
  (`func f(n int)`), `x := E`, `let x: i64 = E` all previously mis-compiled/failed on native.
  `tests/gorn_boolean_logic.rs`, `tests/gorn_short_decl.rs`.
- **Kael MutatingList** — `add`/`append`/`addAll` (Kotlin `MutableList`) did not exist; typed-empty
  `listOf<T>()`/`mapOf<K,V>()` `.size` mis-typed. `tests/kael_mutable_list.rs`.
- **Kael list-returning `.size`** — `xs.intersect(y).size`, `xs.distinct().size`, `xs.filter{}.size`,
  etc. failed on the interpreter (worked on native). `tests/kael_list_result_size.rs`.
- **Kael reified generics** — `x is T` on a type parameter (Kotlin/Native `reified`), inheritance-aware
  `is`, primitive `is`. `tests/kael_reified_generics.rs`, `tests/kael_is_inheritance.rs`.
- **Kael string-list provenance on native** — dynamically built string lists (add/addAll,
  `map { it.toString() }`, function return/param, struct field, `chunked`/`flatten`/nested) now print
  and join as text, not raw pointers; also fixed a real SEGFAULT on `str-list.filter { it.length }`.
  `tests/kael_native_str_list.rs`, `tests/kael_str_list_paths.rs`.

Kael reification limits are **Kotlin-faithful, not gaps**: nested type-argument tests
(`x is List<Int>`) and `T::class` are intentionally absent because Kotlin erases nested type args
(`x is List<*>` is the Kotlin spelling). See `docs/generics.md`.

---

## 12. Each language's DISTINCTIVE feature (and how it is guarded)

The five core languages are not five spellings of one language; each has one defining idea, and each
now has a dedicated adversarial regression suite that pins the guarantee (bug-hunting, not just
happy-path).

| language | distinctive feature | guarantee pinned by | suite |
|---|---|---|---|
| **Ruven** (Rust) | compile-time **ownership / borrow checker** | use-after-move, double-move, use-after-drop, move-while-borrowed, two `&mut`, `&mut`-then-`&`, read-while-`&mut`, and **returning a reference to a local** (dangling) all REJECTED; Copy use, shared borrows, read-through-`&mut`, returning a reference to a parameter ACCEPTED; borrows end at block exit so a later move is legal; **field- AND index-level borrow splitting including **nested field×index combinations** (`&s.a.x` + `&mut s.a.y` coexist; `&mut s.a[0]` + read `s.a[1]` coexist; `&mut s.a[0]` + read `s.a[0]` rejected; whole-struct borrow overlaps every field/index path; `&s.inner.x`, `&a[0]`, `&s.a[0]`) | `tests/ruven_ownership.rs` |
| **Sylth** (Swift) | **value semantics + ARC + `weak`** | struct copy independence, pass-by-value, struct return value, class alias sharing, two structs don't share; **ARC**: alias retains, reassignment releases the old value, a callee owning a class param retains/releases so the caller survives; **weak**: a weak ref to a deallocated object reads **nil, never a stale value** (interpreter AND native AOT), weak-to-temporary drops immediately (no leak); **ARC through fields**: storing an object in a field retains, overwrite/dealloc releases, acyclic graphs free fully (live=0), a genuine cycle leaks and is **reported** with a `weak` hint; nested object-field read/write targets the held object (not the parent) and multi-level acyclic graphs tear down fully (live=0) | `tests/sylth_value_semantics.rs`, `tests/sylth_weak.rs`, `tests/sylth_retain_cycles.rs` |
| **Sylth** (Swift) | **`actor` isolation (async-by-default)** | method-mutations persist, distinct actors independent, external field read AND write rejected (isolation), plain class keeps public fields; **dispatch**: a bare `obj.m();` statement on an actor is a *message* — deferred to the mailbox phase, run serialized in FIFO order after the sender continues (async is the default); a message closure retains its actor so it survives `main`'s exit; `sync obj.m();` opts into an inline call; value-position calls stay synchronous; a non-actor class with a same-named method is never deferred | `tests/sylth_actors.rs` |
| **Faleth** (C/Zig) | **`defer`** deterministic cleanup | LIFO order, runs on `return`, captures args at defer time (Go semantics), nested-block scope order, and runs on `break`/`continue`/`for`-break (any loop-body exit runs the defers it registered), runs after the return expression's side effects, nested functions' defers interleave correctly; **fixed-array bounds safety** (OOB read->0 / OOB write->no-op / negative index->0 on native, explicit error on interp; no crash or corruption) | `tests/faleth_defer.rs`, `tests/faleth_array_bounds.rs` |
| **Kael** (Kotlin) | **null safety via flow narrowing + `Result`/`?`** | nullable-as-nonnull rejected, then/else narrowing sound, early-return narrowing complete, narrowed program runs; **Result**: `?` propagates the original error payload and short-circuits, `map`/`andThen` run only on Ok and pass Err through, `getOrElse`/`okOr` distinguish the arms, `?` in a lambda body is rejected (cannot propagate out of the lifted lambda); **native AOT parity**: `Ok`/`Err`/`?`/`map`/`andThen`/`okOr`/`isOk`/`isErr` produce the same results on the ELF backend (Result encoded as a `[tag][payload]` block); `Result` is covariant in both arms (`Result<i64,str>` widens to `Result<i64?,str>`); **`when`**: value/`is`/guarded (`when { c -> }`, including OR `when { a, b -> }`)/nested + **range arms** (`in 0..3`, `in 0 until 3`) work on both backends, sealed/enum exhaustiveness enforced; an `is Sub -> body` arm **narrows the subject to `Sub`** inside the body (`x.r` accessible); **parenthesized loops** `for (x in xs) { .. }` (and typed `for (x: T in xs)`, over lists and ranges) beyond the bare `for x in xs`; **bitwise word-form ops** `and`/`or`/`xor`/`shl`/`shr` (Int->Int) with standard precedence; **string ops on native**: `substring` (native slice), `startsWith`/`endsWith`, `to_int`/`toLong` (strict parse); **list constructors** `listOf`/`mutableListOf`/`arrayListOf`, **set constructors** `setOf`/`mutableSetOf`/`hashSetOf` (deduped) and `mutableMapOf`/`hashMapOf`, collection properties `.size`/`.length` — `tests/kael_list_constructors.rs`, `tests/kael_set_constructors.rs`; `firstOrNull`/`lastOrNull` and map properties `.keys`/`.values` (+`.size`) — `tests/kael_or_null_map_props.rs`; `joinToString`/`onEach`/`sumOf`/`distinctBy` — `tests/kael_collection_tail.rs`; `reduce`/`partition`, and native list-of-list printing for `chunked`/`windowed` — `tests/kael_reduce_partition.rs`; indexed variants `mapIndexed`/`forEachIndexed`/`reduceIndexed`/`foldIndexed`/`flatMapIndexed` — `tests/kael_indexed_ops.rs`; `takeLast`/`dropLast` (bounds-clamped) and `windowed(n, step)` (step defaults to 1) — `tests/kael_takelast_windowed.rs`; `minOrNull`/`maxOrNull` (also `min`/`max`) — `tests/kael_minmax.rs`; `minByOrNull`/`maxByOrNull`/`minBy`/`maxBy` and `takeWhile`/`dropWhile` — `tests/kael_by_while.rs`; set ops **`intersect`/`union`/`subtract`** and `list + list` printing on native — `tests/kael_set_ops.rs`; `filterNot` and **`partition(..).first`/`.second`** (list element accessors) — `tests/kael_filter_partition.rs`; list **`getOrNull(i)`** — `tests/kael_get_or_null.rs`; `lastIndexOf(x)` — `tests/gorn_kael_last_index_of.rs`; **`runningFold(init, f)`/`scan(init, f)`** (running accumulator prefix, len+1 elements) — `tests/kael_running_fold.rs`; `indexOfFirst { pred }`/`indexOfLast { pred }` (first/last matching index or -1) — `tests/kael_index_of_first_last.rs`; `maxOf { sel }`/`minOf { sel }` (max/min of a selector across a list) — `tests/kael_max_of.rs`; `single()`/`singleOrNull()` (lone element or null), `elementAt(i)` (null/0 out of range), and `sortedDescending()` — `tests/kael_single_elementat.rs`; **string-list `sorted()`/`sortedDescending()`/`reversed()`** sort LEXICOGRAPHICALLY on native (`[b,a,c]` -> `[a, b, c]`; multi-char `[apple, fig, pear]`) — `tests/kael_string_list_sort.rs`; `sortedWith { a, b -> cmp }` (stable insertion sort by a 2-arg comparator) — `tests/kael_sorted_with.rs`; list-of-records printing on native (`zip` results, `listOf(a to b, ..)` render as `[{first: .., second: ..}, ..]`) — `tests/kael_record_list_print.rs`; a loop-built list of records is deep-copied per element — `tests/kael_record_list_print.rs`; **`chunked(n) { transform }`** (chunk then map each chunk; lambda bound to the chunk list, so `it.size`/`it[i]` resolve inside the body on BOTH backends) and the lambda-body parser now tells `it[i] + ..` (expression) from `a[i] = ..` (statement) — `tests/kael_chunked_transform.rs`; `zipWithNext { lambda }` (transform form) and `unzip()` — `tests/kael_zip_next_unzip.rs`; a loop-built **list of records** (pairs/structs) is deep-copied per element on native (each element is independent, not aliasing the last) — `tests/kael_zip_next_unzip.rs`; a string-list through `sorted()`/`reversed()` keeps its string element type on native (printing is text, not packed ints) — `tests/kael_mapof_pair_gorn_strsort.rs`; infix **`a to b`** Pair construction and **`groupingBy { }.eachCount()`** — `tests/kael_to_groupingby.rs`; **`mapOf(a to b, ...)`** Pair overload — `tests/kael_mapof_pair_gorn_strsort.rs`; **higher-order functions on native**: trailing lambdas with an implicit `it` parameter (`xs.map { it * 2 }`) and user-defined HOFs (a function-typed parameter called through an indirect call, incl. the `collections` module's `minBy`/`maxBy`/`sumOf`/`countIf`/`takeWhile`/`dropWhile`/`scan`/`sortedDescending`); **capturing closures cross a function boundary** (the closure value is a heap block `[code_ptr][ncaps][caps...]` so a dynamic call site prepends the captured env; the dispatch is unrolled up to 16 captures, and >16 is rejected at compile time) — `tests/kael_higher_order.rs`, `tests/kael_collections_hof.rs`; **generics with `where` multi-bounds** and **explicit type arguments** at call sites (`id<i64>(9)`, `pair<i64,str>(..)`, types erased; a generic passthrough `id<str>("hi")` prints as a string on native too); **Kotlin/Native-style reified generics** (`x is T` on a type parameter, inferred or explicit `f<T>(..)`, cloned per concrete binding at the call site; `is` respects the inheritance chain; primitive `is` `i64`/`str`/`bool` decided statically); **MutatingList** `add`/`append`/`push`/`addAll`; **dynamically-built string lists** print/join as text on native across every construction path (literal, `add`/`addAll`, `map { it.toString() }`/`map { it + "!" }`, function return, function parameter, struct field, `chunked`/`flatten`/`map { listOf(..) }` nesting) | `tests/kael_null_narrowing.rs`, `tests/kael_result_combinators.rs`, `tests/kael_when_ranges.rs`, `tests/kael_explicit_type_args.rs`, `tests/kael_bitwise.rs`, `tests/kael_string_methods.rs`, `tests/kael_is_inheritance.rs`, `tests/kael_reified_generics.rs`, `tests/kael_mutable_list.rs`, `tests/kael_list_result_size.rs`, `tests/kael_native_str_list.rs`, `tests/kael_str_list_paths.rs` |
| **Gorn** (Go) | **goroutine-style send/recv + EarthVM domains** | FIFO ordered delivery (not stack), resumable goroutines (local state survives a `recv` block), per-domain isolation, deadlock detection, cross-language messaging; **`Result` crosses a mailbox with its tag AND payload intact** (an `Err` arrives as a tagged Err, a string payload crosses by reference to the right heap) | `tests/earthvm_core_*.rs`, `tests/gorn_foreach.rs`, `tests/gorn_structs.rs`, `tests/gorn_channels.rs`, `tests/gorn_cross_domain_result.rs`; **dict with list values** (`{1:[10,20]}`: `m[1][0]` and `print(m[1])` -> `[10, 20]`) — `tests/gorn_dict_list.rs`; **`dict.keys()`/`dict.values()`** return lists (element access, `.len()`, `.sum()`) — `tests/gorn_map_keys_values.rs`; **`defer stmt`** runs LIFO at every `return` and at function end (Go semantics) — `tests/gorn_defer.rs`; **numeric range loops** `for i in lo..hi` (bounds may be expressions; `break`/`continue` work) alongside for-each and C-style — `tests/gorn_for_range.rs`; **`switch`** runs exactly one matching `case` (no fallthrough; `default` = final else) — `tests/gorn_switch.rs`; **`Result`** `Ok(x)`/`Err(x)` constructors and `isOk`/`isErr`/`unwrap`/`unwrapOr` methods on both backends — `tests/gorn_result.rs`; **list `join(sep)`** (int and str elements) and **`contains(x)`** — `tests/gorn_join_contains.rs`; **`s.contains(sub)`** on native (substring test) and **`m.containsKey(k)`/`hasKey(k)`** — `tests/gorn_string_map.rs`; **`s.indexOf(sub)`** on a string is a substring search (byte offset or -1) on both backends — `tests/gorn_string_indexof.rs`; list **`lastIndexOf(x)`** (last equal element index or -1) — `tests/gorn_kael_last_index_of.rs`; **`s.hasPrefix`/`hasSuffix`** (also `startsWith`/`endsWith`) and list **`avg()`** (integer mean) — `tests/gorn_str_prefix_avg.rs`; **`s.repeat(n)`** (frontend SSA concat loop), `trimSpace` (alias of `trim`), and **`chars().len()`** on native — `tests/gorn_str_repeat_chars.rs`; **`s.substring(a, b)`** (native string slice, bounds-clamped) — `tests/gorn_substring.rs`; **`s.padStart`/`padEnd`/`capitalize`/`lastIndexOf`** (StrLenBytes + LastIndex now real on native) — `tests/gorn_str_pad_cap_lastindex.rs`; **deeply nested list indexing** `xs[i][j][k]` (arbitrary depth) — `tests/gorn_nested_list_index.rs`; **mixed dict/list chained indexing** `m[k][i][k][j]` on native via runtime dispatch (a dict carries a -2 tag in its cap slot; ListGet/DictGet pick dict-lookup vs list-index at runtime) — `tests/gorn_deep_nested_index.rs`; **`m.containsValue(v)`** — `tests/gorn_map_contains_value.rs`; **`delete(m, k)`** removes a key in place (interp + native) — `tests/gorn_dict_delete.rs`; **`sorted()`/`sort()` sorts string lists LEXICOGRAPHICALLY on native** (frontend lowers to an in-place SSA insertion sort; `Bin::Gt` dispatches to string compare) — `tests/gorn_string_sort_lex.rs`; **nested dict indexing** `m[k1][k2]` on native (dict-valued DictGet propagates + ListGet-on-dict falls back to dict lookup) — `tests/gorn_nested_dict.rs`; **nested-container printing** on native (list-of-string-lists `[[a], [b]]`, dict-of-list-of-dict `{1: [{2: 3}]}` — the list printer dispatches each element at runtime) — `tests/gorn_nested_container_print.rs`; **whole-container printing at ANY nesting depth** on native via a single RUNTIME recursive printer (explicit per-frame stack; no compile-time expansion, so 5/8/12-level mixed dict/list print exactly like the interpreter and codegen stays one fixed-size function) — `tests/native_runtime_print_depth.rs`; **whole-map printing of nested dicts** (`{1: {2: 3}}` renders `{k: {..}}`) — `tests/gorn_nested_dict_print.rs`; **two-variable range** `for k, v in coll` (map: key/value; list: index/element) and `m.entries()` — `tests/gorn_for_range_map.rs`; method-form **`m.remove(k)`** (removes in place, returns the old value) — `tests/gorn_map_remove.rs`; a string-keyed dict's **`keys()` is a string-list on native** (element access + printing; also str-VALUED dict gets) — `tests/gorn_string_keys_native.rs`; **bitwise `& | ^ << >>`** on integers (standard precedence, `&&`/`||` still logical) — `tests/gorn_bitwise.rs`; **higher-order**, lambda-`|x| body` form `map`/`filter`/`flatMap`/`fold(init, |a,b| ..)`/`any`/`all`/`countIf` — `tests/gorn_higher_order_hofs.rs`; **postfix methods on a string literal** (`"hi".upper()`, `"a,b".split(",").len()`, chaining after `split`) — `tests/gorn_string_literal_methods.rs`; cross-language bitwise values (Gorn caller ↔ Faleth `export fn`) — `tests/xlang_bitwise.rs`; **`firstOrNull`/`lastOrNull`/`isEmpty`** — `tests/misc_method_tails.rs`; **`sortedDescending()`** sorts then reverses (ints and strings) — `tests/gorn_sortdesc_sylth_prefix.rs`; **`takeWhile`/`dropWhile`/`firstWhere`** (frontend SSA scans) — `tests/gorn_while_sylth_firstindex.rs`; **index assignment** `xs[i]=v` / `m[k]=v` (lists and dicts; fixed arrays unchanged) — `tests/gorn_index_assign.rs`; **type-annotated map** `var m: {K: V} = {..}` classified as a dict (prints/index-assigns correctly) — `tests/gorn_typed_map.rs`; **string index** `s[i]` (one-char string, empty out of range) — `tests/gorn_string_index.rs` |

Fixes landed while doing this (real bugs, not new features): Sylth struct pass was by-reference
(violated value semantics), struct return lost its value, borrow-checker allowed reading a mutably
borrowed value, `defer` read args at run time (not defer time) and couldn't appear in nested blocks
or call internal functions, Kael narrowing was both unsound (else of `!=`) and incomplete
(early-return / else of `==`).

---

## 13. Syntax-level comparison vs the benchmark languages

The tables above are about *semantics/capability*. This section is about **surface syntax** — what a
programmer types — compared construct-by-construct against each language's benchmark. Marks: **✔**
we have it (in our spelling), **✘** we deliberately do not (with why), **➕** we add beyond the
benchmark. Every "✔/✘" below was checked by lowering the construct through the real frontend (not
from memory); the probe forms live in the frontend test suites.

Reading note: our spellings diverge on purpose where the benchmark's spelling is tied to a feature
we dropped (e.g. Rust's `::<>` turbofish assumes a trait-driven generic system we do not transplant).

### 13.1 Faleth (`.faleth`) vs C / Zig

| construct | C / Zig | Faleth | why |
|---|---|---|---|
| function decl | `int f(int x)` | `fn f(x: i64) -> i64` | Zig-style `fn`; typed return after `->` reads left-to-right |
| statement terminator | `;` (C) | `;` **required** | one rule, no ASI/newline sensitivity (a C footgun) |
| variable | `int x = 1;` | `let x = 1;` / `let mut x = 1;` | `let`-by-default + explicit `mut`; a single mutability rule |
| struct init | `P p = {.x=1};` | `let p: P; p.x = 1;` (field assign) | escapes `ref`/aggregate init complexity; the bare positional aggregate literal is **✘** |
| C-style `for(;;)` | ✔ | **✘** (`while` only) | the three-clause loop is the buggiest statement in C; `while` + explicit update is one form. Range `for i in 0..n` **✔** |
| `switch` | ✔ | ✔ (`switch x { case 1 { } default { } }`) | Zig-style; no fallthrough (C fallthrough is a footgun) |
| `defer` | ✘ | ➕ ✔ (LIFO, runs on return/break) | Zig's best cleanup idea; replaces `goto cleanup` |
| `goto` / labels | ✔ | **✘** | goto is unstructured control flow; `defer`/`break`/`return` cover its real uses |
| width-exact ints | partial (C) / ✔ (Zig) | ✔ `i8..u64`,`usize` | no implicit promotions (C's #1 silent-bug source is **✘**) |
| generics | via macros/preprocessor | ✔ `struct Box<T>` / `fn id<T>` (monomorphized) | Zig does it via `comptime`; we take Rust-style `<T>` — see §"Kael generics" |
| preprocessing | `#define`/`#include` | **✘** (`--import` modules) | textual macros are unsound; real modules instead |
| pointer arithmetic | ✔ | **✘** (`ref T` + bounds-checked arrays) | raw pointer soup is the memory-safety debt we decline |

### 13.2 Kael (`.kael`) vs Kotlin

| construct | Kotlin | Kael | why |
|---|---|---|---|
| function | `fun f(x: Int): Int` | `fun f(x: i64): i64` | same `fun`/`:`/`->`; type names unified to the family (`i64`) |
| nullable | `T?` + `?.` + `?:` | ✔ `T?`, `s?.trim()`, `x ?: 0` | Kotlin's null-safety is the transplant |
| `when` | ✔ (value/`is`/range/guarded) | ✔ (value/`is`/range `in 0..3`/guarded) | kept; exhaustiveness on sealed is enforced |
| string template | `"v=$n"` | ✔ `"v=$n"` | kept as-is |
| named / default args | ✔ | ✔ `f(b = 2)`, `fun f(a: i64 = 5)` | kept |
| `object` singleton | ✔ | ✔ | kept (members inline) |
| `companion object` | ✔ | **✘** (plain top-level `const`/`fun`) | a second namespace for no benefit; one place |
| `!!` (assert-not-null) | ✔ | **✘** | the exact "null bomb" we set out to remove — no escape hatch |
| implicit `it` lambda param | ✔ | **✘** (name the parameter) | ambiguous with nesting; explicit is clearer |
| operator overloading (`plus`,`invoke`) | ✔ | **✘** | surprising, name-based dispatch; not transplanted |
| `run{}`/`let{}`/`also{}` scope fns | ✔ (5 overlapping) | partial: `let`/`also`/`takeIf`/`takeUnless` | we keep the useful four, not all six |
| `do { } while` | ✔ | **✘** | rare + easy to mistranslate; `while` suffices |
| data class `copy()` | ✔ | ✔ `p.copy(y = 5)` | kept |
| generics + `where` bounds | ✔ | ✔; **➕** Kotlin/Native-style `x is T` reification | we adopt Kotlin/Native's reified test, not JVM erasure-only |
| `for (x in xs)` | ✔ | ✔ (bare + parenthesized + typed) | kept |
| exceptions `throw`/`try` | ✔ | **✘** as the error path (errors are `Result`; `try{}` only unwraps a `Result`) | one error channel; no thrown-control-flow |

### 13.3 Ruven (`.ruven`) vs Rust

| construct | Rust | Ruven | why |
|---|---|---|---|
| function | `fn f(x: i64) -> i64` | ✔ identical | kept |
| ownership / borrow | ✔ | ✔ (`&T`, `&mut T`, move, field-level splitting) | the transplant |
| struct literal | `P { x: 1 }` | ✔ `P { x: 1 }` | kept |
| `impl` methods (`self`) | ✔ | ✔ `impl P { fn get(self) -> i64 }` | kept (no trait objects) |
| `match` (expr + stmt) | ✔ | ✔ (literal/`_` arms, `Result`/`Option`/enum deconstruction) | kept; no `match` guards yet (arms are literal/`_`/pattern only) |
| `if let` | ✔ | ✔ (desugars to one-arm `match`) | kept |
| `loop { }` | ✔ | ✔ | kept |
| labeled `'a: loop` | ✔ | **✘** | labeled break is a niche escape; plain `break`/`continue` cover loops |
| generic syntax / turbofish `::<>` | ✔ `Vec::<i64>` | **✘** (no turbofish; no trait-parameterized generics) | turbofish exists to disambiguate trait impls — a subsystem we do not transplant |
| traits / `impl Trait` / coherence | ✔ | **✘** | the trait-system tax; the family expresses abstraction via each language's own answer |
| `unsafe { }` | ✔ | **✘** | interop is Faleth's typed ABI, not C-ABI UB |
| macros (`macro_rules!`) | ✔ | **✘** | compile-time build complexity |
| `?` with `From` conversion | ✔ | ✔ bare `?`; **✘** `From`-based auto-conversion | one `Result` model, no conversion maze |
| async runtimes (`tokio`) | ✔ (ecosystem) | **✘** | concurrency is Gorn/Sylth's job, not a per-language executor |
| `Option`/`Result` + accessors | ✔ | ✔ | kept |

### 13.4 Sylth (`.sylth`) vs Swift

| construct | Swift | Sylth | why |
|---|---|---|---|
| function | `func f(x: Int) -> Int` | ✔ same | kept |
| `class` / `struct` | ✔ (ref vs value) | ✔ (ARC vs copy) | the transplant |
| `init(...)` designated initializer | ✔ | **✘** (construct `P()` then set fields / a plain method) | an initializer-declaration is a second construction path; the family constructs with zero-value then assigns — one rule |
| `deinit` | ✔ | ✔ (runs at refcount 0) | kept |
| `weak` refs | ✔ | ✔ | kept |
| `guard let … else { }` | ✔ | ✔ | kept |
| string interpolation `"\(x)"` | ✔ | ✔ | kept |
| `switch` + `case .Variant(let x)` | ✔ | ✔ | kept |
| `let x = …` type inference | ✔ | **✘** (a `let` needs an explicit type: `let x: Int = …`) | we choose explicit types at binding for readability; no inference surprises |
| protocol / existential / `@objc` | ✔ | **✘** | Obj-C-era runtime baggage + witness-table complexity |
| property observers `willSet`/`didSet` | ✔ | **✘** | hidden side effects; not transplanted |
| `actor` isolation | ✔ (Swift concurrency) | ➕ ✔ (async-by-default mailbox per actor) | we make actor isolation the default, pinned FIFO |
| implicit `[weak self]` capture dance | ✔ | **✘** (explicit capture) | no hidden capture magic |

### 13.5 Gorn (`.gorn`) vs Go

| construct | Go | Gorn | why |
|---|---|---|---|
| function | `func f(x int) int` | ✔ `func f(x int) -> int` (Go `name Type` **and** `name: Type`) | kept; accepts both param spellings |
| short decl `:=` | ✔ | ✔ | kept |
| `if`/`for` without parens | ✔ | ✔ (`if x > 3 {}`, `for i in 0..n`, C-style `for`) | kept — low ceremony |
| multiple return | ✔ | ✔ `func f() -> (int, int)` + `let a, b = f()` | kept |
| `switch` (no fallthrough) | ✔ | ✔ | kept (Go already removed fallthrough by default) |
| `defer` | ✔ | ✔ (LIFO on return) | kept |
| `go` goroutine | ✔ | ✔ `go work()` | lowered to the shared fiber/task model |
| channels `chan`/`<-` | ✔ | ➕ ✔ `send`/`recv` (FIFO, resumable, deadlock-detected) | we use explicit `send`/`recv` over a typed mailbox instead of `<-` operator plumbing |
| `panic`/`recover` | ✔ | **✘** (errors are `Result`) | panic-as-control-flow is the Go footgun we remove |
| `interface{}` / `any` | ✔ | **✘** | untyped values violate the statically-typed boundary |
| ambient `nil` on typed pointers | ✔ | **✘** (optionality is explicit `T?`) | no ambient nil |
| implicit `init()` / init-order | ✔ | **✘** | init-order bugs |
| GOPATH / `go mod` oddities | ✔ (history) | ✔ real modules (`--import`) | dropped the history, kept modules |
| struct literal | `P{X: 1}` | ✔ `P{x: 1}` | kept |

### 13.6 Family-level additions across all five (➕)

| addition | what | why we add it beyond every benchmark |
|---|---|---|
| **one `T?` / one `Result`** shared by Kael+Ruven+Sylth+Gorn | identical optionality + error channel | the benchmarks each reinvent this (Swift `Optional`/`throws`, Rust `Option`/`Result`, Go `error`) — one model, no per-language error maze |
| **one ABI + SSA backend + linker** | all five lower to the same IR/ELF | no benchmark lets five syntaxes share one binary and call each other |
| **EarthVM domains + supervision** | cross-language `send`/`recv` + restart-on-trap | OTP/MicroVM ideas unified on top of the shared runtime |
| **compile-time `const` in the systems tier (Faleth)** | `const N = <int-expr>;` folded at compile time | C `#define` is textual; Zig `comptime` is heavier — we take the useful 5% |
| **`is T` on a type parameter (Kael)** | Kotlin/Native `reified` semantics | JVM Kotlin cannot; we adopt the Native model |
| **the family prelude is plain source** (`import std/…`) | stdlib is readable/extensible source, not opaque intrinsics | the benchmarks ship opaque stdlibs |

### 13.7 The recurring rationale in one line

For every ✘ above, the rule is the same: **the construct either (a) exists only to serve a
subsystem we deliberately do not transplant (traits, Obj-C runtime, macros, panic, C
preprocessing), or (b) is an escape hatch that re-introduces exactly the class of bug the language
exists to remove (`!!`, ambient `nil`, `unsafe`, C `goto`/fallthrough, implicit promotions).** For
every ➕, we are either unifying something the benchmarks each re-solve separately (one `Result`,
one ABI) or adopting a newer, safer form the benchmark's own newer target already moved toward
(Kotlin/Native `reified`, actor-default isolation, Zig `defer`).

---

## 14. Positioning: "refined languages" — and how source-syntax-compatible we actually are

We position the family as **refined languages** refining five benchmarks: **C/Zig, Rust, Go,
Kotlin, Swift**. This section answers the two hard questions that positioning implies:

1. **How far can a benchmark programmer write their familiar syntax unchanged?**
2. **For what we do NOT accept, do we have a defensible reason?**

The next subsection is measured, not asserted: each row is a **benchmark-idiomatic snippet** fed to
the real frontend (`lower_ssa`/`to_ssa`); PASS = it parses+type-checks unchanged, fail = it does not.

### 14.1 The one decision that dominates everything: a shared surface syntax

Every one of the five languages uses the **same Rust-flavored surface** — `fn`/`fun`/`func` +
`-> T` return + `let` bindings + `;` statement terminators + `{ }` blocks — **not** each benchmark's
native spelling. This is a deliberate, family-wide choice, and it is why measured compatibility is
*partial by design*: a Kotlin programmer's `: Int`, a Swift programmer's semicolon-free `let x = 1`,
a Zig programmer's `var`, and a Go programmer's `range` are all things we **do not** copy verbatim.

**Measured syntactic compatibility** (benchmark-idiomatic snippets accepted unchanged):

| language | benchmark | accepted unchanged | the pattern |
|---|---|---|---|
| **Faleth** | C / Zig | **~50%** (5/10) | keeps `fn`, `-> T`, `let`, `defer`, `while`; drops Zig `var`/`i64`-return/`@import`, C `int main`/`for(;;)`, C `struct` |
| **Ruven** | Rust | **~44%** (4/9) | keeps `fn`, `let mut`, `impl &self`, trailing-expr body; drops `println!`/`vec!` macros, turbofish, `if`-as-expression |
| **Gorn** | Go | **~78%** (7/9) | keeps `func`, `:=`, paren-free `if`, multi-return, `defer`, C-style `for`, `type P struct`; drops `for range`, receiver-method `(p P)` |
| **Kael** | Kotlin | **~50%** (5/10) | keeps `fun`, `val`/`var`, string templates, elvis `?:`, `when`; drops `: Int` return, `= expr` body, `data class P(val …)`, `List<Int>`, `!!` |
| **Sylth** | Swift | **~56%** (5/9) | keeps `func`, `let x: T`, `if let`, `guard let`, string interp; drops semicolon-free statements, `let x = 1` inference, `init(…)`, `class P { var x: Int }` |

### 14.2 Why not full source compatibility? (the honest answer)

**Because "refined" and "drop-in" are different products, and full drop-in is neither achievable nor
desirable.** Three concrete reasons, each grounded in the measured table:

1. **Full drop-in would require transplanting the subsystems we deliberately dropped.** Rust's
   `println!`/`vec!` are *macros*, turbofish disambiguates *trait impls*, Kotlin's `: Int` is tied to
   its type system, Swift's `init`/semicolon-freedom is grammar-deep. Accepting all of them means
   accepting macros, traits, and each benchmark's full grammar — i.e. **not** refining, just
   re-hosting. Our whole thesis (§1–§5, §8) is that those subsystems are the *debt* we remove.

2. **One shared syntax is the family's core value.** All five lower to one SSA IR / ABI; a
   *shared* surface is what makes the "five refined dialects of one toolchain" story real. Five
   incompatible grammars would fragment exactly the interop and single-runtime advantage (§6).

3. **Drop-in syntax preserves the very footguns we exist to remove.** Kotlin's `!!`, C's `for(;;)`
   fallthrough, ambient `nil`, `unsafe`, macros — copying the *spelling* re-imports the *bug class*.
   A refined language that accepted `!!` verbatim would have failed its own purpose.

So the honest positioning is: **semantic drop-in (the benchmark's *ideas*), not syntactic drop-in
(its *spelling*).** A programmer moves to a refined language by *learning a small, regular surface*,
not by copy-pasting.

### 14.3 Where the measured gaps are *cheap* to close (and whether we should)

Some fails are **surface-only** and could be aliased with near-zero risk — these are the candidates
if we ever want to raise the compatibility number without importing debt:

| gap | benchmark form | cost | recommend? |
|---|---|---|---|
| ~~Kael return `: T` vs `-> T`~~ ✅ done | `fun f(): Int` | `:` accepted as `->` at the return position (`at_ret_arrow`) | **done** — `tests/kael_colon_return.rs` |
| Sylth semicolon-free statements | `print("hi")` | **low** — ASI on newline | **no** — newline-sensitivity is exactly a class of parser bug we avoid; `;` is one rule |
| Kael `data class P(val x: Int)` | `val` in ctor params | **low** — accept `val`/`var` before ctor field | **maybe** — matches Kotlin idiom, no semantics added |
| ~~Gorn `for i := range xs`~~ ✅ done | Go range | rewrites `:= range` to the for-each form; single name binds the INDEX (Go semantics), two names bind index+element | **done** — `tests/gorn_range_alias.rs` |
| Gorn receiver method `(p P)` | `func (p P) m()` | **low** — parse-and-attach receiver | **maybe** — currently methods are free `func m(p P)` |
| ~~Faleth Zig `var`~~ ✅ done | `var x: i64` | `var` tokenizes as `let` (mutable binding) | **done** — `tests/faleth_var_alias.rs` |

The gaps we should **keep closed** (rationale, not laziness):
- **Kotlin `List<Int>`** — we use `[i64]`; accepting `List<Int>` implies a generic-type spelling we do
  not have (nested type args are erased; see §13.2). Admitting the *name* without the *model* would lie.
- **Kotlin `!!`** — the single escape hatch the language exists to delete (§13.2). **Never.**
- **Rust macros `println!`/`vec!`** — accepting macro *syntax* implies a macro *system* (§13.3). `print(…)` + `[a,b,c]` instead.
- **Rust turbofish `::<>`** — exists only to feed trait-parameterized generics we do not transplant (§13.3).
- **C `int main` / `for(;;)` / Zig `@import`/`i64`-return** — C grammar + Zig's comptime-import are the
  historical baggage §1 drops. `fn main() -> i64`, `while`, `--import` are the refined forms.
- **Swift `init(…)` / semicolon-freedom** — `init` is a second construction path (§13.4); ASI is a bug class.

### 14.4 Conclusion on the positioning

"Refined languages" is **honest and actually checked**: the measured 44–78% is *accepted unchanged
benchmark syntax*, and every gap falls into one of the two defensible buckets — **(A) it needs a
subsystem we deliberately dropped** (macros, traits, `!!`, `unsafe`, comptime-import, ambient nil),
or **(B) it is surface sugar we could add cheaply but chose not to for a stated reason** (semicolon
ASI, `range` spelling, `: T` return). We are **not** a syntactic drop-in and should not market
ourselves as one; we are **semantically faithful refinements** with one shared, regular surface, and
a short list of *optional* aliases (§14.3) that could raise compatibility without debt if we ever
prioritise migration ergonomics over surface uniformity.

---

## 15. Per-feature map: every source construct → our substitute (or why we reject it)

Positioning clarification (supersedes "refined = compatible"): **we do NOT aim for source-syntax
compatibility.** For *every* syntax feature of the benchmark, this section states either **(S)** our
substitute — the form you write instead, verified to lower — or **(R)** why we reject it and what you
use instead. Column key: **feat** = the benchmark construct; **ours** = what we do; **how / why** =
the substitute form (for S) or the drop rationale (for R). Every "ours = ✔" was checked against the
real frontend.

### 15.1 Faleth (`.faleth`) — refines C / Zig

| feat (C/Zig) | ours | how / why |
|---|---|---|
| `fn f() i64` (Zig ret suffix) | **S** | `fn f() -> i64` — one return syntax across the family (after `->`) |
| `fn`/`void`/`int main` (C) | **S** | `fn name(params) -> Ret { }`, entry is `fn main() -> i64` |
| `var x = …` | **S** | `let x = …` (immutable) / `let mut x = …`; one mutability spelling |
| `const x = …` (Zig local/global) | **S** | `const N = <int-expr>;` folded at compile time; `let` for locals |
| `defer stmt` | ✔ | same `defer`, LIFO on return/break — Zig's idea kept |
| `while (c) {}` | **S** | `while c { }` (no parens) |
| `for (init; c; step)` (C) | **S** | `for i in a..b { }` (range) + `while c { … i = i+1 }`; the 3-clause form is **(R)** — the buggiest C statement, two clearer forms cover it |
| `switch` with fallthrough | **S** | `switch x { case 1 { } default { } }`; no fallthrough (fallthrough is **(R)** — a top C footgun) |
| `enum` (C-style, no payload) | ✔ | **implemented**: `enum Color { RED, GREEN, BLUE }` + `Color.RED`; variants are ordinals 0,1,2,… rewritten at compile time to `i64` tags (exactly the ABI's `enum E : { tag: u32 }`, abi-v1 §2; zero runtime cost) — `tests/faleth_enum.rs` |
| `enum` **with payload** (tagged sum type) | **S** | a **tagged struct**: `struct Option { tag: i64, val: i64 }` + `switch o.tag { case 1 { … } default { … } }`. Verified interp==native. This IS the ABI model — abi-v1 §2: "Payload enums are modeled as a struct { tag, ... }; the ABI only sees the struct." Faleth loses the *syntax sugar*, not the *capability* (Kael/Ruven's `enum` lowers to this same struct) |
| `union` (unsafe type punning) | **R** | deliberately NOT implemented: `union` is exactly the "reinterpret the same storage as different types" unsafety this language exists to remove (it is undefined behaviour in C, and the ABI has no union type — sum types are tagged structs). Use a tagged struct (tag + the one active field) |
| `x as u8` cast | **R** | width is fixed per variable (`let y: u8 = …`); no implicit/dynamic cast — type confusion is a C bug class |
| `sizeof`, `typedef`, varargs | **R** | not in the systems core; explicit widths + struct fields + `[T]`/fixed arrays instead |
| `goto` / labels | **R** | unstructured; `defer` + `break` + `return` cover every real use |
| C preprocessor / `#define` / `@import` | **R** | `--import` real modules; textual macros and comptime-import are depended-on *debt* |
| raw pointers / pointer arithmetic | **R** | `ref T` with escape checking + bounds-checked `[T; N]`; memory-unsafe arithmetic is the class we remove |
| `if` as an expression | **S** | `if c { a } else { b }` is a statement; use a local + branches (one value-flow rule) |

### 15.2 Ruven (`.ruven`) — refines Rust

| feat (Rust) | ours | how / why |
|---|---|---|
| `fn` + `-> T` + trailing expr body | ✔ | identical (`fn f() -> i64 { a + b }` works) |
| `let mut`, move/`Copy`, `&T`/`&mut T` | ✔ | the ownership transplant |
| `impl` methods, `&self`/`self` | ✔ | same |
| `match` (expr + stmt), `if let`, `loop`, `for i in a..b`, `while` | ✔ | same |
| `enum` with payloads, `Option`/`Result`, `?` | ✔ | same; bare `?` (no `From` auto-conversion — **(R)** below) |
| struct literal `P { x: 1 }`, update `P { x, ..a }`, shadowing | ✔ | same |
| closure `|x| x+1` (as a typed value) | **S** | `let f: i64 = |x: i64| x*2;` — **capture-free** func values (a documented limit: capturing a local across a function boundary is not yet on native). Capture by passing the value as an argument instead |
| `println!` / `vec!` macros | **S** | `print(x)` and `[a, b, c]` literals; **macros are (R)** — compile-time macro systems are the build-complexity debt we drop |
| `if cond { a } else { b }` as an expression | **R** | `if` is a statement; assign via a local. Implicit-value `if` couples control flow and value flow |
| turbofish `Vec::<T>` | **R** | needs trait-parameterized generics we do not transplant |
| `while let` | **S** | `loop { match … { Some(v) => …, None => break } }` (or `if let`) |
| match guards `n if n > 3 =>` | **R** | guards piggyback on the trait/pattern engine; use an `if` inside the arm body |
| `trait` / `impl Trait` / coherence | **R** | Rust's trait-system tax; abstraction is each language's own answer |
| `mod`, `#[attr]`, `const` item, tuple-struct, `unsafe` | **R** | module system is `--import`; attributes/macros/tuple-structs/`unsafe` are all dropped-debt. (Family `const` lives in Faleth/the systems tier) |
| labeled loops `'a: loop` | **R** | niche escape; `break`/`continue` + helper fns suffice |
| `?` with `From` auto-conversion | **R** | one family `Result`, no conversion maze |

### 15.3 Gorn (`.gorn`) — refines Go (highest compatibility of the five)

| feat (Go) | ours | how / why |
|---|---|---|
| `func`, `:=`, paren-free `if`, `defer`, C-style `for`, multi-return | ✔ | same |
| `type P struct`, `interface`, `chan`/`make`, `select`, type assertion, varargs `...int`, embedded & anonymous structs, `const ( … )`, `iota` | ✔ | same (verified) |
| `send`/`recv` channels | ✔ | FIFO, resumable, deadlock-detected — the concurrency model kept, spelled `send`/`recv` (not `<-` operator plumbing) |
| `for i := range xs` | **S** | `for i in 0..n` (index) / `for k, v in coll` (map/list pair); `range` is **(R)** — one iteration spelling across the family |
| receiver method `func (p P) m()` | **S** | free function `func m(p P)` (or a struct field); no receiver-syntax duality |
| `panic` / `recover` | **R** | errors are `Result`; panic-as-control-flow and implicit stack unwinding are the footguns we remove |
| `interface{}` / `any` | **R** | untyped values violate the statically-typed boundary; use the typed `interface` |
| ambient `nil` on typed pointers | **R** | optionality is explicit `T?` (family model) |
| implicit `init()` / package init order | **R** | init-order bugs; construct explicitly |
| Go func literal `f := func(){}` | **S** | `let f = |x| x+1` (lambda value, family spelling) |

### 15.4 Kael (`.kael`) — refines Kotlin

| feat (Kotlin) | ours | how / why |
|---|---|---|
| `fun`, `val`/`var`, `when` (value + `{}`-guard + `is` + range), sealed class, data class, `object`/`companion`, string template, elvis `?:`, safe call `?.`, `until`/`step`, lambda `{ it … }`, generics `where` | ✔ | all kept |
| `fun f(): Int` (colon return) | **S** | `fun f() -> i64` — one return syntax family-wide |
| `fun f() = expr` (expression body) | **R** | single rule: a function body is a block. No second declaration form |
| `List<Int>` / `Map<K,V>` type spelling | **S** | `[i64]` / `Map<K,V>` via `mapOf`; nested generic *types* are erased (use `[T]`) |
| `!!` (assert-not-null) | **R** | the exact null-bomb the language exists to remove — no escape hatch |
| `inline fun <reified T>` | **S** | `x is T` works directly (Kotlin/Native-style reified test) — verification-instead-of-inline |
| non-local `return` from lambda | **R** | Kotlin footgun; local control flow only |
| object expression `object { }` | **R** | singleton behaviour is `object` declarations; anonymous objects aren't needed for the model |
| `infix fun`, `by` delegation | **R** | DSL sugar tied to Kotlin's extension/delegation machinery; not transplanted |
| `typealias` | **R** | one canonical name; no aliasing layer |
| destructuring `val (a,b) = p` | **S** | access `.first`/`.second` (Pair) or struct fields directly |
| operator overloading (`plus`,`invoke`) | **R** | surprising name-based dispatch |
| `do { } while` | **R** | rare + easy to mistranslate; `while` suffices |
| checked exceptions / `throw` | **R** | errors are `Result`; no thrown control flow |

### 15.5 Sylth (`.sylth`) — refines Swift

| feat (Swift) | ours | how / why |
|---|---|---|
| `func`, `let x: T`, `if let`, `guard let`, string interpolation `\(x)`, `class`/`struct`, `enum`+`case .V(let x)` `switch`, `map()`/`filter(){}`, `weak`, `deinit`, `actor` | ✔ | all kept (mind: `deinit` body handling is ARC-driven; totality/cycles via the ARC model) |
| `let x = 1` type inference | **S** | `let x: T = …` — explicit binding types (no inference surprises) |
| semicolon-free statements | **R** | `;` terminators are one rule; newline-ASI is a parser-bug class we avoid |
| `init(...)` designated initializer | **S** | construct `T()` then assign fields (or a factory `func`); **one** construction path |
| optional chaining `p?.v`, `??` | **S** | `if let`/`guard let` unwrap; `?? ` default is a branch. One optional-unwrap form |
| tuples `(1, 2)` / `t.0` | **R** | return a struct or a list; no positional-tuple type |
| `protocol` / `extension` / `typealias` | **R** | protocol-witness machinery and retroactive extensions are Obj-C-era complexity we drop; a struct/class method or a free function instead |
| computed property `var x: Int { … }` | **R** | hidden evaluation on field read; use a method |
| `inout` parameters | **R** | mutate via a returned value or an owned class field; no aliasing-in parameter |
| `@objc` / runtime reflection | **R** | no Obj-C runtime baggage |

### 15.6 What every substitute has in common

Across all five, an **S** substitute always obeys the same four family invariants, which is *why* we
can swap spellings freely without losing the idea:

1. **One return syntax** — `-> T` everywhere (kills Zig `i64`-suffix, Kotlin `: T`, Go/Both `T`).
2. **One binding rule** — `let` / `let mut` (+ Go's `:=`); no `var`/`val`/inference split to memorize.
3. **One statement terminator** — `;`; no newline-ASI.
4. **One loop family** — `while` + `for x in a..b` + `for x in coll`; no `for(;;)`, `range`, or `repeat`.

And an **R** rejects exactly one of two things (§13.7 restated): *(A)* a construct that only exists
to feed a subsystem we deliberately did not transplant (**macros, traits, protocols, `unsafe`,
comptime-import, operator overloads, Obj-C runtime**), or *(B)* a construct that re-imports the bug
class the language exists to remove (**`!!`, ambient `nil`, `panic/recover`, `goto`, C fallthrough,
implicit promotions, raw pointers, `inout` aliasing, computed-property side effects**).

**Consequence for "refined languages":** a benchmark programmer reads a refined language as *the same
ideas, a smaller regular surface* — they re-learn spelling (S), not semantics; and the only features
they lose outright (R) are ones their benchmark itself considers legacy or dangerous, each with a
named substitute. Note that "lose a *syntax*" is not "lose a *capability*": Faleth has no `enum`
keyword, yet it still expresses sum types as a tagged struct (the very shape the ABI mandates, abi-v1
§2), verified interp==native — so `enum` is an **S** substitute, not an R. The only true R-everywhere
is `union` (unsafe type punning, memory-unsafety class) and raw-memory concerns, which belong to
Faleth only as the *typed* ABI endpoint (`ref T` + bounds-checked arrays), never as unsafe overlays.

### 15.7 Can Faleth use a library exported by Kael/Ruven (and vice-versa)? — the real linking rules

There are **two different cross-language mechanisms**, and they do **not** have the same answer. Both
were verified end-to-end (interp + native) while writing this section.

**(A) The `export fn` ABI link — works in ANY caller direction, including Faleth-caller.**
Every language can mark functions as ABI exports (Faleth `export fn f(..)`, and Kael/Ruven/Sylth/Gorn
via the `export_<name>` convention). Each is lowered to SSA and **`Program::link("", lib)`** binds the
caller's unresolved `CallExtern` to the callee's function **by bare name**. Verified working:
`Kael -> Ruven` (print 42), `Gorn -> Ruven` (42), `Kael -> Kael` module (42), and the documented
`Kael/Ruven/Sylth/Gorn -> Faleth` + `Faleth -> Faleth` suites (`tests/interop_static_link.rs`,
`interop_kael_faleth.rs`, `interop_cross_language.rs`, `tests/xlang_*`). So **yes** — a caller in any
of the five can call an `export fn` from any other of the five, in **one static ELF, direct call**.

**(B) Source `--import module` — the caller must be able to PARSE the module's source.**
When you `--import foo.<ext>`, the host lowers the module **by the file's extension** using that
language's own frontend, *except* that the **Faleth host parses imported modules with the Faleth
grammar only** (`lang0000_ssa::lower_ssa_with_modules` → `frontend::parse`). Measured consequences:

| host \ module source | Faleth `.faleth` | Kael `.kael` | Ruven `.ruven` |
|---|---|---|---|
| **Kael / Ruven / Sylth / Gorn host** | ✔ (lowers as Faleth) | ✔ | ✔ |
| **Faleth host** | ✔ | ✘ (`expected Fn, got fun`) | ✘ |

So the asymmetry is precise: **the managed-language hosts (Kael/Ruven/Sylth/Gorn) can `--import` any
language's *source* file**, but **a Faleth host can only `--import` Faleth source.** A Faleth program
that wants to call a Kael/Ruven library must do it through the **`export fn` ABI link (path A)**, not
source import — which is fine, because that is exactly the typed-boundary model: Faleth is the ABI
endpoint, and Kael/Ruven publish `export fn` surfaces, not source.

**Why this asymmetry is intentional (and not a bug):** Faleth is the *systems tier / ABI endpoint*.
Its job is to be the stable, statically-linkable target every other language calls **into**, via the
frozen ABI — not a consumer of every other language's grammar. Making the Faleth frontend parse Kael
or Ruven source would couple the systems tier to the managed frontends (the exact wheel-reinvention
the charter forbids). If a systems program needs Kael-authored logic, it either (i) calls the Kael
module's `export fn` through the ABI, or (ii) that logic belongs in the managed tier that owns it.

**Summary for the "refined languages" question:** cross-language reuse is real and one-directional-
uniform for the *ABI* (any→any), and full for *source import* in the managed tiers (managed→any
source); only the **Faleth-host + managed-source-file** combination is deliberately excluded, and it
has a first-class substitute (the `export fn` link).
