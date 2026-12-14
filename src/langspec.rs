//! The SINGLE source of truth for language metadata: every language is identified internally by a
//! four-digit **id** (`langNNNN`). The human-facing **display name**, the **ident** (used by CLI
//! flags / config / new-file defaults) and the **file extension** live ONLY here, in the table
//! below — so a language can be renamed (or given a new extension) by editing one row, and every
//! consumer (trait `name()`/`ident()`/`ext()`, `display_name`, `prototype`, extension→language
//! dispatch, CLI help) follows automatically.
//!
//! Nothing else in the source tree should contain a language's display/ident string: code refers
//! to a language by its `id` (e.g. `lang0002`) and queries this table for the rest.

/// Metadata for one language. Keep the table ordered by id.
pub struct LangSpec {
    /// Internal id — the ONLY name that appears in code (`"lang0002"`).
    pub id: &'static str,
    /// Human-facing display name (e.g. `"Ruven"`). Change freely; nothing else hard-codes it.
    pub display: &'static str,
    /// Identifier used by CLI flags / config / default new-file language (e.g. `"ruven"`).
    pub ident: &'static str,
    /// File extension, WITHOUT the dot (e.g. `"rvn"`).
    pub ext: &'static str,
    /// The prototype language this family language draws from (documentation / display rule).
    pub prototype: &'static str,
}

/// The language table. The 5 core languages are `lang0000..lang0004`; additional in-tree languages
/// (and the Go frontend aliased by `lang0004`) continue from `lang0005`.
///
/// To rename a language or change its extension, edit ONLY its row here.
pub const SPECS: &[LangSpec] = &[
    LangSpec { id: "lang0000", display: "Faleth", ident: "faleth", ext: "fl",     prototype: "Flint" },
    LangSpec { id: "lang0001", display: "Kael",   ident: "kael",   ext: "kael",   prototype: "Kotlin" },
    LangSpec { id: "lang0002", display: "Ruven",  ident: "ruven",  ext: "rvn",    prototype: "Rust" },
    LangSpec { id: "lang0003", display: "Sylth",  ident: "sylth",  ext: "sylth",  prototype: "Swift" },
    LangSpec { id: "lang0004", display: "Gorn",   ident: "gorn",   ext: "gorn",   prototype: "Go" },
    // Go frontend used by lang0004 (the former `lang0005` module): same family, its own slot.
    LangSpec { id: "lang0005", display: "Gorn5",  ident: "gorn5", ext: "gorn5", prototype: "Go" },
    // Other in-tree languages (legacy/paradigm probes). Same id-driven scheme.
    LangSpec { id: "lang0006", display: "Pelor",  ident: "pelor",  ext: "pelor",  prototype: "Python" },
    LangSpec { id: "lang0007", display: "Tir",    ident: "tir",    ext: "tir",    prototype: "TypeScript" },
    LangSpec { id: "lang0008", display: "Elvar",  ident: "elvar",  ext: "elvar",  prototype: "Erlang" },
    LangSpec { id: "lang0009", display: "Corin",  ident: "corin",  ext: "corin",  prototype: "Clojure" },
    LangSpec { id: "lang0010", display: "Halen",  ident: "halen",  ext: "halen",  prototype: "Haskell" },
    LangSpec { id: "lang0011", display: "Dorn",   ident: "dorn",   ext: "dorn",   prototype: "Dart" },
    LangSpec { id: "lang0012", display: "Kelth",  ident: "kelth",  ext: "kelth",  prototype: "Koka" },
    LangSpec { id: "lang0013", display: "Saren",  ident: "saren",  ext: "saren",  prototype: "Scala" },
    LangSpec { id: "lang0014", display: "Orin",   ident: "orin",   ext: "orin",   prototype: "OCaml" },
    LangSpec { id: "lang0015", display: "Jorath", ident: "jorath", ext: "jorath", prototype: "Julia" },
];

/// Look up a spec by internal id.
pub fn spec(id: &str) -> Option<&'static LangSpec> { SPECS.iter().find(|s| s.id == id) }

/// Look up a spec by ident (case-insensitive), for CLI flags / config.
pub fn by_ident(ident: &str) -> Option<&'static LangSpec> {
    SPECS.iter().find(|s| s.ident.eq_ignore_ascii_case(ident))
}

/// Look up a spec by file extension (case-insensitive), for extension→language dispatch.
pub fn by_ext(ext: &str) -> Option<&'static LangSpec> {
    SPECS.iter().find(|s| s.ext.eq_ignore_ascii_case(ext))
}

/// Look up by display name (case-insensitive) — convenience for help/config that accepts it.
pub fn by_display(name: &str) -> Option<&'static LangSpec> {
    SPECS.iter().find(|s| s.display.eq_ignore_ascii_case(name))
}

/// Resolve a user-supplied token (a `langNNNN` id, an ident like `ruven`, or a display name like
/// `Ruven`) to its spec. The single entry point for token→spec resolution. There is no legacy alias.
pub fn resolve(token: &str) -> Option<&'static LangSpec> {
    if let Some(s) = spec(token) { return Some(s); }
    if let Some(s) = by_ident(token) { return Some(s); }
    by_display(token)
}
