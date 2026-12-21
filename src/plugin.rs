//! Language plugin contract — the seam that turns every family language into a
//! **self-contained, separately-maintainable unit** that the core (easyc / EarthVm) drives.
//!
//! Design: the *core* keeps only the foundation that other languages lower/compile onto:
//! the canonical SSA IR, the backend/ELF writer, the `Nodule` runtime (per-domain
//! heap + GC policy + `caps` interop) and the type ABI (`types`/`marshal`/`boundary`).
//! Everything else — each language's parser, checker, lowering strategy, and runtime
//! profile — is a [`Language`]. This module defines that trait and the value types a
//! language declares, so a language can be registered (and, later, dynamically loaded)
//! without touching the core.
//!
//! The trait is deliberately object-safe (`Box<dyn Language>`) so it can be backed by an
//! in-tree Rust module today and by a `cdylib`/WASM plugin behind a C-ABI vtable later.

use crate::ssa::Program;
use crate::managed::GcPolicy;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

/// A structured language error (no panics across the plugin boundary).
#[derive(Clone, Debug, PartialEq)]
pub struct LangError { pub phase: Phase, pub message: String }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase { Parse, TypeCheck, Ownership, Lower, Runtime }

impl fmt::Display for LangError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let p = match self.phase { Phase::Parse => "parse", Phase::TypeCheck => "type", Phase::Ownership => "ownership", Phase::Lower => "lower", Phase::Runtime => "runtime" };
        write!(f, "{} error: {}", p, self.message)
    }
}
impl LangError {
    pub fn new(phase: Phase, msg: impl Into<String>) -> Self { LangError { phase, message: msg.into() } }
}

/// An output target a language can compile to. Mirrors `easy_lang_backend_core::Output` and the
/// SDK `TARGET_*` bitmask so a language/plugin can declare which targets it supports (e.g. jamo
/// -> JVM only, chamo -> CLR only). The host rejects compilation to an unsupported target.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Target { Native, Wasm, Js, Jvm, Clr, Beam }

impl Target {
    pub fn all() -> Vec<Target> { alloc::vec![Target::Native, Target::Wasm, Target::Js, Target::Jvm, Target::Clr, Target::Beam] }
    pub fn bit(self) -> u32 { 1 << (self as u32) }
    pub fn from_bits(bits: u32) -> Vec<Target> {
        Target::all().into_iter().filter(|t| bits & t.bit() != 0).collect()
    }
    pub fn name(self) -> &'static str {
        match self { Target::Native => "native", Target::Wasm => "wasm", Target::Js => "js", Target::Jvm => "jvm", Target::Clr => "clr", Target::Beam => "beam" }
    }
}

/// How a language maps its execution onto the shared runtime.
#[derive(Clone, Debug, PartialEq)]
pub struct RuntimeSpec {
    /// default per-domain GC policy for this language
    pub gc: GcPolicy,
    /// how the language is compiled/executed
    pub kind: ExecKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecKind {
    /// lowers to the shared IR and runs on the IR interpreter / JIT
    SharedIr,
    /// compiles to a native ELF via the shared backend (systems languages)
    NativeAot,
    /// has a bespoke typed evaluator with semantics the IR can't express yet
    /// (effects, HM, STM, actors …); still returns IR-compatible results for interop
    TypedEvaluator,
}

/// A language plugin: the five pieces (front-end, checker, lowering, runtime, caps)
/// behind one object. `check` + `lower` are the essential pair; `run_typed` is for
/// languages that (for now) execute on a bespoke evaluator rather than the shared IR.
pub trait Language {
    /// Internal four-digit id (`"lang0002"`). All display/ident/extension metadata for this
    /// language is looked up from `crate::langspec` by this id, so renaming a language is a
    /// one-row edit in the spec table — no other code changes.
    fn id(&self) -> &str;
    /// Registry key — the language's four-digit id (`"lang0002"`). The canonical handle; there is
    /// no separate name string anywhere (display/ident live in `langspec`).
    fn name(&self) -> &str { self.id() }
    /// Human-facing display name (e.g. `"Ruven"`), from the spec table by `id()` (else `name()`).
    fn display(&self) -> &str { crate::langspec::spec(self.id()).map(|s| s.display).unwrap_or(self.name()) }
    /// Identifier used by CLI flags/config, from the spec table by `id()` (else `name()`).
    fn ident(&self) -> &str { crate::langspec::spec(self.id()).map(|s| s.ident).unwrap_or(self.name()) }
    /// file extension without the dot. Defaults to the spec table by `id()`; legacy plugins that
    /// do not set an id fall back to a per-language default (overridden in their impls).
    fn ext(&self) -> &str { crate::langspec::spec(self.id()).map(|s| s.ext).unwrap_or("") }
    /// the runtime profile (GC policy + execution kind).
    fn runtime(&self) -> RuntimeSpec;

    /// Static checks (types/ownership/effects…). MUST reject invalid programs.
    fn check(&self, src: &str) -> Result<(), LangError>;

    /// Lower to the shared SSA IR (`ssa::Program`). Languages on the typed-evaluator path
    /// may additionally lower a supported subset; return `Err` when they don't.
    fn lower(&self, src: &str) -> Result<Program, LangError>;

    /// Lower to the **canonical SSA IR** ([`crate::ssa::Program`]). This is the unified
    /// pipeline target; languages implement it as they migrate off the legacy stack IR.
    /// Default: not yet on SSA (callers fall back to [`lower`]).
    fn lower_ssa(&self, _src: &str) -> Result<crate::ssa::Program, LangError> {
        Err(LangError::new(Phase::Lower, "this language is not yet on the SSA IR"))
    }

    /// Optional semantic analysis for LSP/IDE integrations: a JSON document with inferred types
    /// of declarations/locals/lambdas. Default: not provided.
    fn analyze(&self, _src: &str) -> Result<Option<alloc::string::String>, LangError> { Ok(None) }

    /// Run on the language's typed evaluator (used by the dedicated CLI/tests). Returns
    /// the program's printed output. Default: not supported on the shared-IR path.
    fn run_typed(&self, _src: &str) -> Result<Vec<String>, LangError> {
        Err(LangError::new(Phase::Runtime, "this language has no typed evaluator; run via shared IR"))
    }

    /// The output targets this language supports. Default: every target. A platform-tied
    /// language (jamo -> JVM, chamo -> CLR) returns the subset; `compile_to`/the CLI reject any
    /// other target with a clear "language does not target ..." error before backend selection.
    fn supported_outputs(&self) -> Vec<Target> { Target::all() }

    /// Compile to a native ELF (only [`ExecKind::NativeAot`] languages). Default: unsupported.
    fn compile_aot(&self, _src: &str, _target: easy_elf::Target) -> Result<Vec<u8>, LangError> {
        Err(LangError::new(Phase::Lower, "this language has no AOT path"))
    }

    /// Can this whole program go native via the shared JIT? (cheap default: no)
    fn is_jittable(&self, _src: &str) -> bool { false }
}

/// The registered language plugins, owned by the host (EarthVm / CLI). Replaces the old
/// `BTreeMap<String, fn>` with a map of boxed trait objects, so a plugin can carry state.
pub struct Registry {
    langs: alloc::collections::BTreeMap<String, alloc::boxed::Box<dyn Language>>,
}

impl Registry {
    pub fn new() -> Self { Registry { langs: alloc::collections::BTreeMap::new() } }
    pub fn add(&mut self, lang: alloc::boxed::Box<dyn Language>) {
        self.langs.insert(String::from(lang.name()), lang);
    }
    pub fn get(&self, name: &str) -> Option<&dyn Language> { self.langs.get(name).map(|b| &**b) }
    pub fn names(&self) -> Vec<String> { self.langs.keys().cloned().collect() }
    pub fn count(&self) -> usize { self.langs.len() }
}
impl Default for Registry { fn default() -> Self { Self::new() } }

#[cfg(test)]
mod tests {
    use alloc::vec;
    use alloc::string::ToString;
    use super::*;

    #[test]
    fn registry_drives_language_plugins() {
        // A registry of `Box<dyn Language>` — Jade and Graphite register as self-contained
        // plugins, and the core drives them purely through the trait (no knowledge of their
        // internals): name/ext/runtime profile, check, run.
        let mut reg = Registry::new();
        reg.add(crate::lang0001::plugin());
        reg.add(crate::lang0002::plugin());
        assert!(reg.count() >= 2);

        // Jade: typed checks reject ill-typed; valid program runs through run_typed.
        let kael = reg.get("lang0001").expect("lang0001 registered");
        assert_eq!(kael.ext(), "kael"); // from the langspec table (id lang0001)
        assert!(kael.check("fun main() { val x: i64 = 1 + true\nprint(x) }").is_err(), "kael rejects int+bool");
        assert_eq!(kael.run_typed("fun main() { val x: i64 = 6 * 7\nprint(x) }").unwrap(), vec!["42".to_string()]);

        // Graphite: ownership checks reject use-after-move; AOT path produces a native ELF.
        let g = reg.get("lang0002").expect("lang0002 registered");
        assert_eq!(g.runtime().kind, ExecKind::NativeAot);
        assert!(g.check("fn main() -> i64 { let a: str = \"hi\"; let b: str = a; print(a); return 0; }").is_err(), "ruven rejects use-after-move");
        let elf = g.compile_aot("fn main() -> i64 { let x: i64 = 20; let y: i64 = 22; print(x + y); }", easy_elf::Target::Linux).unwrap();
        assert_eq!(&elf[0..4], b"\x7fELF", "ruven compiles to native ELF via the plugin ABI");
    }
}

/// Generate a `Language` impl for a typed-evaluator language module that exposes
/// `pub fn check(&str) -> Result<(), E>` and `pub fn run(&str) -> Result<Vec<String>, E>`
/// (both `E: Display`). This keeps each language a self-contained plugin with a one-line
/// registration while giving the core only the `Language` surface.
#[macro_export]
macro_rules! plugin_typed_lang {
    ($check:path, $run:path, $struct:ident, $id:literal, $ext:literal, $gc:expr) => {
        pub struct $struct;
        impl $crate::plugin::Language for $struct {
            fn id(&self) -> &'static str { $id }
            fn ext(&self) -> &'static str { $ext }
            fn runtime(&self) -> $crate::plugin::RuntimeSpec {
                $crate::plugin::RuntimeSpec { gc: $gc, kind: $crate::plugin::ExecKind::TypedEvaluator }
            }
            fn check(&self, src: &str) -> Result<(), $crate::plugin::LangError> {
                $check(src).map_err(|e| $crate::plugin::LangError::new($crate::plugin::Phase::TypeCheck, alloc::format!("{}", e)))
            }
            fn lower(&self, _src: &str) -> Result<$crate::ssa::Program, $crate::plugin::LangError> {
                Err($crate::plugin::LangError::new($crate::plugin::Phase::Lower, "typed-evaluator language; use run_typed"))
            }
            fn run_typed(&self, src: &str) -> Result<alloc::vec::Vec<alloc::string::String>, $crate::plugin::LangError> {
                $run(src).map_err(|e| $crate::plugin::LangError::new($crate::plugin::Phase::Runtime, alloc::format!("{}", e)))
            }
        }
        pub fn plugin() -> alloc::boxed::Box<dyn $crate::plugin::Language> { alloc::boxed::Box::new($struct) }
    };
}

/// Like `plugin_typed_lang!`, but the language is on the **canonical SSA IR**: this also
/// implements `lower_ssa` (delegating to `$module::lower_ssa`) and marks the runtime kind
/// `SharedIr`, so `--plugin-run` uses the SSA pipeline.
#[macro_export]
macro_rules! plugin_ssa_lang {
    ($lower_ssa:path, $check:path, $run:path, $struct:ident, $id:literal, $ext:literal, $gc:expr) => {
        pub struct $struct;
        impl $crate::plugin::Language for $struct {
            fn id(&self) -> &'static str { $id }
            fn ext(&self) -> &'static str { $ext }
            fn runtime(&self) -> $crate::plugin::RuntimeSpec {
                $crate::plugin::RuntimeSpec { gc: $gc, kind: $crate::plugin::ExecKind::SharedIr }
            }
            fn check(&self, src: &str) -> Result<(), $crate::plugin::LangError> {
                $check(src).map_err(|e| $crate::plugin::LangError::new($crate::plugin::Phase::TypeCheck, alloc::format!("{}", e)))
            }
            fn lower(&self, _src: &str) -> Result<$crate::ssa::Program, $crate::plugin::LangError> {
                Err($crate::plugin::LangError::new($crate::plugin::Phase::Lower, "SSA language; use lower_ssa"))
            }
            fn lower_ssa(&self, src: &str) -> Result<$crate::ssa::Program, $crate::plugin::LangError> {
                $lower_ssa(src).map_err(|e| $crate::plugin::LangError::new($crate::plugin::Phase::Lower, e))
            }
            fn run_typed(&self, src: &str) -> Result<alloc::vec::Vec<alloc::string::String>, $crate::plugin::LangError> {
                $run(src).map_err(|e| $crate::plugin::LangError::new($crate::plugin::Phase::Runtime, alloc::format!("{}", e)))
            }
        }
        pub fn plugin() -> alloc::boxed::Box<dyn $crate::plugin::Language> { alloc::boxed::Box::new($struct) }
    };
}

// ---------------- On-disk plugin manifest (plugin.toml) ----------------
//
// Each language plugin is described by a small manifest so it can be discovered,
// versioned and installed independently. In-tree plugins are all `builtin`; a future
// `cdylib`/WASM plugin points `entry` at its shared object. The core reads the manifest
// (name/ext/gc/kind/abi) and binds the registry entry — no recompilation of easyc.

#[derive(Clone, Debug, PartialEq)]
pub struct PluginManifest {
    pub name: String,
    pub ext: String,
    pub version: String,
    pub abi: u32,
    pub gc: GcPolicy,
    pub kind: ExecKind,
    /// "builtin" = compiled into easyc; otherwise a path to a .so/.wasm (future).
    pub entry: String,
    /// Optional comma-separated output targets (`native,wasm,js,jvm,clr,beam`). Empty = all.
    pub targets: Vec<Target>,
}

/// The ABI version a plugin must declare to be loadable by this core.
pub const PLUGIN_ABI: u32 = 1;

/// A tiny `key = value` TOML-subset parser (line-oriented; no nesting needed for manifests).
pub fn parse_manifest(text: &str) -> Result<PluginManifest, LangError> {
    let mut name = String::new(); let mut ext = String::new(); let mut version = String::from("0.0.0");
    let mut abi = PLUGIN_ABI; let mut gc = GcPolicy::MarkSweep; let mut kind = ExecKind::TypedEvaluator;
    let mut entry = String::from("builtin");
    let mut targets: Vec<Target> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with('[') { continue; }
        let (k, v) = match line.split_once('=') { Some((k, v)) => (k.trim(), v.trim().trim_matches('"')), None => continue };
        match k {
            "name" => name = String::from(v),
            "ext" => ext = String::from(v),
            "version" => version = String::from(v),
            "abi" => abi = v.parse().unwrap_or(0),
            "gc" => gc = match v { "refcount" | "refcount+cycle" => GcPolicy::RefcountCycle, "generational" => GcPolicy::Generational, _ => GcPolicy::MarkSweep },
            "kind" => kind = match v { "shared-ir" => ExecKind::SharedIr, "native-aot" => ExecKind::NativeAot, _ => ExecKind::TypedEvaluator },
            "entry" => entry = String::from(v),
            "targets" => {
                for t in v.split(',').map(|x| x.trim().to_ascii_lowercase()) {
                    let tg = match t.as_str() {
                        "native" | "elf" => Target::Native, "wasm" => Target::Wasm, "js" => Target::Js,
                        "jvm" | "class" => Target::Jvm, "clr" | "il" => Target::Clr, "beam" | "erl" => Target::Beam,
                        _ => continue,
                    };
                    if !targets.contains(&tg) { targets.push(tg); }
                }
            }
            _ => {}
        }
    }
    if name.is_empty() || ext.is_empty() {
        return Err(LangError::new(Phase::Parse, "plugin manifest needs `name` and `ext`"));
    }
    Ok(PluginManifest { name, ext, version, abi, gc, kind, entry, targets })
}

/// The plugin host: discovers manifests and registers the matching builtin plugins.
/// (Dynamic loading of `entry != "builtin"` is a later step; here we validate ABI and bind
/// builtins by name so "install = drop a manifest in the dir" already works for in-tree langs.)
pub struct PluginHost { pub manifests: Vec<PluginManifest> }

impl PluginHost {
    /// Parse all manifests in a directory given as `(path, contents)` pairs (so this works in
    /// `no_std` — the caller supplies file contents). Rejects ABI mismatches.
    pub fn from_manifests(files: &[(String, String)]) -> Result<PluginHost, LangError> {
        let mut manifests = Vec::new();
        for (_path, text) in files {
            let m = parse_manifest(text)?;
            if m.abi != PLUGIN_ABI { return Err(LangError::new(Phase::Parse, alloc::format!("plugin `{}` abi {} != core {}", m.name, m.abi, PLUGIN_ABI))); }
            manifests.push(m);
        }
        Ok(PluginHost { manifests })
    }

    /// The manifest for a language name.
    pub fn find(&self, name: &str) -> Option<&PluginManifest> { self.manifests.iter().find(|m| m.name == name) }

    /// Register every manifest into the registry. Builtin entries bind the in-tree plugin;
    /// `entry` ending in `.wasm` binds a WASM plugin loaded from the supplied byte map
    /// (name -> wasm bytes). ABI is already validated for all manifests at `from_manifests`.
    pub fn register_all(&self, reg: &mut Registry, wasm: &[(String, alloc::vec::Vec<u8>)]) {
        for m in &self.manifests {
            if m.entry == "builtin" {
                if let Some(lang) = builtin_by_name(&m.name) { reg.add(lang); }
            } else if m.entry.ends_with(".wasm") {
                if let Some((_, bytes)) = wasm.iter().find(|(n, _)| n == &m.name) {
                    if let Ok(p) = crate::wasm::WasmLangPlugin::load(bytes, &m.name, &m.ext, m.gc) {
                        reg.add(alloc::boxed::Box::new(p));
                    }
                }
            }
        }
    }

    /// Register every builtin manifest's plugin into a registry (dynamic `entry` skipped/future).
    pub fn register_builtins(&self, reg: &mut Registry) {
        for m in &self.manifests {
            if m.entry != "builtin" { continue; }
            if let Some(lang) = builtin_by_name(&m.name) { reg.add(lang); }
        }
    }
}

/// Map a manifest name to the in-tree plugin factory (the builtin plugin catalogue).
/// A minimal `Language` backed by one `lower_ssa` closure — used to bring the few
/// languages that predate the plugin trait (lang0000 / lang0004 / lang0006)
/// script dialects) into the SAME registry, so there is exactly one language table.
pub struct FnLang {
    pub name: &'static str,
    pub ext: &'static str,
    pub gc: GcPolicy,
    pub lower: fn(&str) -> Result<Program, String>,
}

impl Language for FnLang {
    fn id(&self) -> &str { self.name }
    fn ext(&self) -> &str { self.ext }
    fn runtime(&self) -> RuntimeSpec { RuntimeSpec { gc: self.gc, kind: ExecKind::SharedIr } }
    fn check(&self, _src: &str) -> Result<(), LangError> { Ok(()) }
    fn lower(&self, _src: &str) -> Result<Program, LangError> {
        Err(LangError::new(Phase::Lower, "use lower_ssa"))
    }
    fn lower_ssa(&self, src: &str) -> Result<Program, LangError> {
        (self.lower)(src).map_err(|e| LangError::new(Phase::Lower, e))
    }
}

/// The single source of truth: every builtin language, by name, as a `Language`.
/// Adding a language = adding one line here (no other table to update).
/// The **core languages** the family actively implements and maintains (the first-priority five).
/// Everything else is a paradigm probe: kept in docs only, frozen (no new features), and registered
/// ONLY when legacy is enabled (`plugin::set_legacy_langs(true)` / the `legacy-langs` feature).
///
///   * Flint    (.fl)  — systems tier, no GC; the only language that emits real static ELF / links
///                       as a library; the ABI's systems endpoint.
///   * Jade     (.jad) — Kotlin/Swift lineage: null-safety (`T?`) + `Result` + `?` propagation.
///   * Graphite (.gra) — Rust/Nim lineage: compile-time ownership/borrow checking.
///   * Quartz   (.qtz) — Swift lineage: value semantics + ARC (refcount, `deinit`, `weak`).
///   * Basalt   (.bas) — Go lineage: goroutine-style concurrency + runtime compiled into the binary;
///                       its standard-library facades (string/number maps, Result).
/// **Display names** — the family is themed as magic ores; every language gets a two-word fantasy
/// name (a "magic ore"). These names are for humans/docs/CLI; the internal stable identifier
/// (lowercase, e.g. `faleth`) and the file extension / ABI / module name are unchanged, so the ABI
/// and existing tooling keep working. The entries under `CORE_LANGUAGES` are the core set.
/// The prototype language a family language draws from (from the spec table by id).
pub fn prototype(id: &str) -> &'static str {
    crate::langspec::spec(id).map(|s| s.prototype).unwrap_or("")
}

/// The human-facing display name for a language id (from the spec table). Nothing else hard-codes it.
pub fn display_name(id: &str) -> &'static str {
    crate::langspec::spec(id).map(|s| s.display).unwrap_or("")
}

/// The identifier (CLI flag / config / default new-file language) for a language id, from the table.
pub fn ident_of(id: &str) -> &'static str {
    crate::langspec::spec(id).map(|s| s.ident).unwrap_or("")
}

/// Resolve a user-supplied token (a `langNNNN` id, an ident like `"ruven"`, or a display name) to
/// the canonical `langNNNN` id. The one entry point for CLI/config name resolution.
pub fn resolve_lang(token: &str) -> Option<&'static str> {
    crate::langspec::resolve(token).map(|s| s.id)
}

/// Map a file extension (without the dot) to a language id, from the spec table.
pub fn lang_from_ext(ext: &str) -> Option<&'static str> {
    crate::langspec::by_ext(ext).map(|s| s.id)
}

/// The display name for an id (thin alias kept for existing error/help call sites).
pub fn lang_label(id: &str) -> &'static str { display_name(id) }

/// The five core language ids (the family the project actively implements). By id — no name strings.
pub const CORE_LANGUAGES: &[&str] = &["lang0000", "lang0001", "lang0002", "lang0003", "lang0004"];

/// True if `id` is one of the five core language ids.
pub fn is_core_language(id: &str) -> bool { CORE_LANGUAGES.iter().any(|n| *n == id) }

/// The single source of truth: every builtin language, by **id**, as a `Language`.
/// Adding a language = one line here + one row in `langspec::SPECS`.
pub fn builtin_by_name(id: &str) -> Option<alloc::boxed::Box<dyn Language>> {
    Some(match id {
        // Function-pointer languages wrapped into the same trait (id from the table).
        "lang0000" => alloc::boxed::Box::new(FnLang { name: "lang0000", ext: "fl", gc: GcPolicy::MarkSweep, lower: crate::lang0000_ssa::lower_ssa }),
        "lang0004" => alloc::boxed::Box::new(FnLang { name: "lang0004", ext: "gorn", gc: GcPolicy::MarkSweep, lower: crate::lang0004::to_ssa }),
        "lang0005" => alloc::boxed::Box::new(FnLang { name: "lang0005", ext: "gorn5", gc: GcPolicy::MarkSweep, lower: crate::lang0005::compile_gorn }),
        "lang0006" => alloc::boxed::Box::new(FnLang { name: "lang0006", ext: "pelor", gc: GcPolicy::RefcountCycle, lower: crate::opal::to_ssa }),
        // Trait-object languages.
        "lang0001" => crate::lang0001::plugin(),
        "lang0002" => crate::lang0002::plugin(),
        "lang0003" => crate::lang0003::plugin(),
        "lang0007" => crate::mica::plugin(),
        "lang0008" => crate::onyx::plugin(),
        "lang0009" => crate::slate::plugin(),
        "lang0010" => crate::diamond::plugin(),
        "lang0011" => crate::amber::plugin(),
        "lang0012" => crate::fluorite::plugin(),
        "lang0013" => crate::spinel::plugin(),
        "lang0014" => crate::obsidian::plugin(),
        "lang0015" => crate::tourmaline::plugin(),
        _ => return None,
    })
}

#[cfg(test)]
mod manifest_tests {
    use super::*;
    use alloc::vec;
    use alloc::string::ToString;

    #[test]
    fn parses_and_loads_plugin_manifests() {
        let files = vec![
            ("plugins/lang0001/plugin.toml".to_string(), "name = lang0001\next = kael\nabi = 1\ngc = mark-sweep\nkind = typed-eval\nentry = builtin".to_string()),
            ("plugins/lang0002/plugin.toml".to_string(), "name = lang0002\next = rvn\nabi = 1\ngc = mark-sweep\nkind = native-aot\nentry = builtin".to_string()),
        ];
        let host = PluginHost::from_manifests(&files).unwrap();
        assert_eq!(host.manifests.len(), 2);
        assert_eq!(host.find("lang0002").unwrap().kind, ExecKind::NativeAot);
        let mut reg = Registry::new();
        host.register_builtins(&mut reg);
        assert!(reg.get("lang0001").is_some() && reg.get("lang0002").is_some());
    }

    #[test]
    fn langspec_table_is_well_formed() {
        // The single-source-of-truth table: ids, idents and extensions are unique; every core
        // language resolves by id, legacy id and display name; a rename is a one-row edit.
        use crate::langspec::{SPECS, spec, by_ident, by_ext, resolve};
        let mut ids = alloc::collections::BTreeSet::new();
        let mut idents = alloc::collections::BTreeSet::new();
        let mut exts = alloc::collections::BTreeSet::new();
        for sp in SPECS {
            assert!(sp.id.starts_with("lang"), "id `{}` must be langNNNN", sp.id);
            assert!(ids.insert(sp.id), "duplicate id {}", sp.id);
            assert!(idents.insert(sp.ident), "duplicate ident {}", sp.ident);
            assert!(exts.insert(sp.ext), "duplicate ext {}", sp.ext);
            // id, ident, display all resolve back to this spec.
            assert_eq!(spec(sp.id).unwrap().id, sp.id);
            assert_eq!(by_ident(sp.ident).unwrap().id, sp.id);
            assert_eq!(by_ext(sp.ext).unwrap().id, sp.id);
            assert_eq!(resolve(sp.display).unwrap().id, sp.id);
        }
        // ids continue from lang0000..
        assert!(spec("lang0000").is_some() && spec("lang0002").is_some());
        // resolve also accepts the ident (renameable) form.
        assert_eq!(resolve("ruven").unwrap().id, "lang0002");
        // core set is the first five.
        assert!(is_core_language("lang0000") && is_core_language("lang0001"));
        assert!(!is_core_language("lang0006"));
        assert_eq!(display_name("lang0002"), spec("lang0002").unwrap().display);
    }

    #[test]
    fn rejects_abi_mismatch() {
        let files = vec![("p.toml".to_string(), "name = x\next = y\nabi = 999".to_string())];
        assert!(PluginHost::from_manifests(&files).is_err(), "ABI mismatch must be rejected");
    }
}

#[cfg(test)]
mod wasm_host_tests {
    use super::*;
    use alloc::vec;
    use alloc::string::{String, ToString};

    #[test]
    fn host_registers_wasm_plugin_from_manifest() {
        // A manifest whose entry is a .wasm file registers a structurally-validated wasm
        // plugin in the registry (same Language interface as a builtin). Execution requires
        // the wasmi engine is wired; this stub module is not real code, so lower() errors.
        fn stub() -> alloc::vec::Vec<u8> {
            fn uleb(mut v: u32, out: &mut alloc::vec::Vec<u8>) { loop { let mut b = (v & 0x7f) as u8; v >>= 7; if v != 0 { b |= 0x80; } out.push(b); if v == 0 { break; } } }
            let mut m = alloc::vec::Vec::new(); m.extend_from_slice(b"\0asm"); m.extend_from_slice(&[1,0,0,0]);
            let mut ex = alloc::vec::Vec::new(); uleb(3, &mut ex);
            for (i, name) in ["easy_abi","easy_check","easy_lower"].iter().enumerate() { uleb(name.len() as u32,&mut ex); ex.extend_from_slice(name.as_bytes()); ex.push(0); uleb(i as u32,&mut ex); }
            m.push(7); uleb(ex.len() as u32, &mut m); m.extend_from_slice(&ex); m
        }
        let manifests = vec![("demo.toml".to_string(), "name = demo\next = dm\nabi = 1\ngc = mark-sweep\nkind = shared-ir\nentry = demo.wasm".to_string())];
        let host = PluginHost::from_manifests(&manifests).unwrap();
        let mut reg = Registry::new();
        host.register_all(&mut reg, &[("demo".to_string(), stub())]);
        let p = reg.get("demo").expect("wasm plugin registered via manifest");
        assert_eq!(p.ext(), "dm");
        // structural load works; this stub is not a real module, so lowering yields a wasm error.
        assert!(p.lower("x").is_err(), "stub module is not executable");
    }
}
