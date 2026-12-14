# Language plugins

Each subdirectory is a **language plugin**: a self-contained unit the core (`easyc`/EarthVm)
loads without recompiling. A language plugin provides the five pieces behind the
`Language` trait (`src/plugin.rs`): front-end, checker, lowering, runtime profile, caps.

The core keeps only the foundation — the shared IR (`ir::Instr`), the backend/ELF writer,
the `Nodule` runtime (per-domain heap + GC dispatch + `caps` interop) and the type ABI.
Everything else is a plugin here.

## `plugin.toml`

```toml
name    = lang0001      # registry key / CLI: easyc --kael
ext     = jad           # file extension
version = "0.1.0"
abi     = 1             # must equal PLUGIN_ABI (src/plugin.rs); mismatch is rejected
gc      = mark-sweep    # mark-sweep | refcount | generational
kind    = typed-eval    # shared-ir | native-aot | typed-eval
entry   = builtin       # "builtin" = compiled into easyc; otherwise a .so/.wasm (future)
```

## Which languages are plugins vs core

* **Core (not plugins, they are the foundation):** Flint (native ABI baseline), the shared
  IR, the backend/ELF writer, `Nodule`/GC/`caps`, and the *type ABI* part of the schema
  system (`types` / `marshal` / `boundary`).
* **Plugins (independently installed/maintained):** all higher languages here — lang0001,
  lang0002, lang0003, lang0010, lang0011, lang0012, lang0008, lang0009, lang0007, lang0013, lang0014,
  lang0015 — and, going forward, *schema front-ends* (the DDL/proto parser that produces
  the core `TypeEnv`) and *database/query languages* (read the `TypeEnv`, lower queries to
  the IR / a storage service). Those are pure consumers of the core ABI, so they can ship
  as plugins too.

## Loading

`PluginHost::from_manifests` validates `abi`, and `register_builtins` binds the in-tree
plugin by name. Dynamic loading (`entry != "builtin"`, a `cdylib`/WASM exporting a C-ABI
vtable) is the next step; the manifest format already carries what it needs.
