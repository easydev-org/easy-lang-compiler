//! Host-independent C++20 multi-file module / header-unit linker for the `cimo` demo frontend.
//!
//! Resolves `import name;` and `import "header.hpp";` between source files (path resolution is
//! supplied by the caller's loader callback, so this works in `no_std`), then flattens the module
//! graph into one translation unit for the frontend:
//!
//!   * `import name;` loads `name.cppm` (the module interface unit) and, when present, `name.cpp`
//!     (the implementation unit declaring `module name;`); dependencies are loaded first,
//!   * module partitions: `module name:part;` / `export module name:part;` live in
//!     `name-part.cppm`, and `import :part;` / `export import :part;` (or `import name:part;`)
//!     loads that partition before the importing unit,
//!   * `import "header.hpp";` inlines the header's declarations (like a compiled header unit),
//!   * `export module name;` / `module name;` / `import ...;` lines are dropped,
//!   * `export ` prefixes and `export { ... }` block wrappers are stripped so the exported
//!     declarations become ordinary declarations in the flattened program,
//!   * the global module fragment (`module;`) and private module fragment (`module :private;`)
//!     are recognized, `export import :part;` re-exports partitions and `import name:part;` loads
//!     `name-part.cppm` / `name-part.cpp`,
//!   * a missing module/partition or header, or a cyclic import, is an error.
//!
//! This implements the C++20 standard's module model; the cached module artifact is our own
//! flattened text, not a compiler-private BMI ABI (`.gcm`/`.pcm`).

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

pub struct Linked {
    pub source: String,
    /// Resolved module/header paths in load order (dependencies first, entry last).
    pub modules: Vec<String>,
    /// Precompiled-BMI cache keys used or produced during this link.
    pub built: Vec<String>,
}

pub fn link_cpp_modules(
    entry_path: &str,
    entry_src: &str,
    loader: &mut dyn FnMut(&str, &str) -> Option<(String, String)>,
) -> Result<Linked, String> {
    let mut st = State { loader, loaded: BTreeMap::new(), loading: Vec::new(), out: Vec::new(), cache: None, built: Vec::new(), mod_names: BTreeMap::new() };
    st.load(entry_path, entry_src, false)?;
    Ok(Linked { source: st.out.join("\n"), modules: st.loaded.keys().cloned().collect(), built: st.built })
}

/// Like [`link_cpp_modules`], but reuses/records **precompiled module BMI artifacts** through
/// `cache`: `cache(Some(key), None)` reads a cached flattened unit (`key` is `module:<name>` or
/// `header:<path>`), and `cache(None, Some((key, text)))` stores one. An import whose BMI is
/// already cached is satisfied without loading its source (like `g++ -fmodules-ts` reusing
/// `gcm.cache/*.gcm`), and every module interface/header unit loaded from source is recorded.
pub fn link_cpp_modules_cached(
    entry_path: &str,
    entry_src: &str,
    loader: &mut dyn FnMut(&str, &str) -> Option<(String, String)>,
    cache: &mut dyn FnMut(Option<&str>, Option<(&str, &str)>) -> Option<String>,
) -> Result<Linked, String> {
    let mut st = State { loader, loaded: BTreeMap::new(), loading: Vec::new(), out: Vec::new(), cache: Some(cache), built: Vec::new(), mod_names: BTreeMap::new() };
    st.load(entry_path, entry_src, false)?;
    Ok(Linked { source: st.out.join("\n"), modules: st.loaded.keys().cloned().collect(), built: st.built })
}

/// Flatten a single module interface/header unit without following imports (used when a
/// standalone BMI build cannot resolve a dependency yet).
pub struct LinkUnitFlat;
impl LinkUnitFlat {
    pub fn flatten(src: &str) -> String {
        let mut out = String::new();
        let mut export_depth = 0i32;
        for line in src.lines() {
            let t = line.trim();
            // Standard C++20 module declarations: `export module name;` / `module name;`
            // (partitions `name:part`), the global module fragment `module;`, the private
            // module fragment `module :private;`, and import directives.
            if t == "module;" || t.starts_with("module :") || t.starts_with("export module ") || t.starts_with("module ") { continue; }
            if t.starts_with("import ") || t.starts_with("export import ") { continue; }
            if t.starts_with("#pragma once") || t.starts_with("#include ") { continue; }
            if t == "export {" { export_depth += 1; continue; }
            if export_depth > 0 && t == "}" { export_depth -= 1; continue; }
            let t = if let Some(rest) = t.strip_prefix("export ") { rest } else { t };
            if export_depth > 0 { out.push_str("    "); }
            out.push_str(t);
            out.push('\n');
        }
        out
    }
}

/// The module name declared by a unit (`module name[ :part];` / `export module ...`), if any.
pub fn module_name_of(src: &str) -> Option<String> {
    for line in src.lines() {
        let t = line.trim();
        let t = t.strip_prefix("export ").unwrap_or(t);
        if let Some(r) = t.strip_prefix("module ") {
            let m = r.trim_end().trim_end_matches(';').trim();
            if !m.is_empty() && !m.starts_with(':') {
                return Some(m.split(':').next().unwrap_or(m).trim().to_string());
            }
        }
    }
    None
}

/// Names of top-level, non-exported function declarations/definitions in a unit. In C++20 these
/// have module linkage (not external linkage), so two modules may define the same internal
/// helper without conflicting; the flattener gives each module's internal functions a
/// module-qualified internal name so that flattening preserves that isolation.
fn internal_fn_names(src: &str) -> alloc::vec::Vec<String> {
    let mut names = alloc::vec::Vec::new();
    let mut in_export_block = false;
    let mut ns_depth: i32 = 0;
    for line in src.lines() {
        let mut t = line.trim();
        if t == "export {" { in_export_block = true; continue; }
        if in_export_block && t == "}" { in_export_block = false; continue; }
        if in_export_block { continue; }
        if t.is_empty() || t.starts_with("//") || t.starts_with("/*") || t.starts_with('*') { continue; }
        if t.starts_with("export") { continue; }
        if t.starts_with("module") || t.starts_with("import") || t.starts_with('#') { continue; }
        // Track namespace blocks (a declaration block may open and close on the same line).
        let mut opens = 0i32;
        let mut closes = 0i32;
        for ch in t.chars() { if ch == '{' { opens += 1; } else if ch == '}' { closes += 1; } }
        while let Some(rest) = t.strip_prefix("namespace ") {
            let body = rest.trim_start();
            // `namespace name { ...` / `namespace { anonymous`.
            if let Some(brace) = body.find('{') {
                let inside = body[brace + 1..].trim_start();
                let rest_close = body[brace + 1..].trim_end();
                if let Some(end) = rest_close.rfind('}') {
                    // `namespace x { ... }` complete on this line: inspect the inside.
                    t = &rest_close[..end].trim_start();
                    // account: opening brace + inner braces consumed by the scan below
                    opens -= 1;
                    if rest_close[end + 1..].trim().is_empty() { closes -= 1; }
                    break;
                } else {
                    t = inside;
                    opens -= 1;
                    // it's a multi-line namespace: count the opener in ns_depth
                    ns_depth += 1 - (closes);
                    closes = 0;
                    break;
                }
            } else { t = ""; break; }
        }
        if ns_depth > 0 && !t.is_empty() && opens == 0 && closes > 0 {
            // line just closes a namespace block
            ns_depth -= closes;
            continue;
        }
        if ns_depth < 0 { ns_depth = 0; }
        if t.starts_with("namespace") || t.starts_with("struct") || t.starts_with("class") || t.starts_with("enum") || t.starts_with("using") || t.starts_with("typedef") || t.starts_with("template") { continue; }
        let Some(lp) = t.find('(') else { continue };
        // Nested namespace declarations on one line (`namespace o { namespace i { int f(...)`) were
        // handled above; strip a leading `namespace ... {` inline here too.
        let head = t[..lp].trim_end();
        let name_start = head.rfind(|c: char| !(c.is_alphanumeric() || c == '_')).map(|i| i + 1).unwrap_or(0);
        let name = &head[name_start..];
        if name.is_empty() || matches!(name, "if" | "for" | "while" | "switch" | "return" | "sizeof") { continue; }
        let prefix = head[..name_start].trim();
        if prefix.is_empty() || prefix.contains('.') || prefix.contains('=') || prefix.contains('(') || prefix.contains(')') || prefix.contains('[') || prefix.contains(']') || prefix.contains('{') || prefix.contains('}') { continue; }
        if name_start >= 2 && &head[name_start - 2..name_start] == "::" { continue; }
        names.push(name.to_string());
    }
    names.sort();
    names.dedup();
    names
}

/// Names of top-level exported function declarations/definitions in an interface unit.
fn exported_fn_names(src: &str) -> alloc::vec::Vec<String> {
    let mut names = alloc::vec::Vec::new();
    let mut in_export_block = false;
    let mut export_ns_depth: i32 = 0;
    let mut collect_from = |text: &str, names: &mut alloc::vec::Vec<String>| {
        let rest = text.trim_start();
        if rest.starts_with("module") || rest.starts_with("import") || rest.starts_with("namespace") || rest.starts_with("template") || rest.starts_with("struct") || rest.starts_with("class") || rest.starts_with("enum") || rest.starts_with("using") || rest.starts_with("typedef") || rest.starts_with('{') { return; }
        let Some(lp) = rest.find('(') else { return };
        let head = rest[..lp].trim_end();
        let name_start = head.rfind(|c: char| !(c.is_alphanumeric() || c == '_')).map(|i| i + 1).unwrap_or(0);
        let name = &head[name_start..];
        if name.is_empty() { return; }
        if name_start >= 2 && &head[name_start - 2..name_start] == "::" { return; }
        names.push(name.to_string());
    };
    for line in src.lines() {
        let t = line.trim();
        if t == "export {" { in_export_block = true; continue; }
        if in_export_block && t == "}" { in_export_block = false; continue; }
        if export_ns_depth > 0 {
            // Inside an `export namespace N { ... }` block: every function declared there is
            // exported (unless a nested non-exported namespace opens inside it).
            let opens = t.matches('{').count() as i32;
            let closes = t.matches('}').count() as i32;
            if !t.starts_with('}') {
                let body = t.trim_start_matches(|c| c == '}').trim_start();
                let body = body.trim_start_matches('{').trim_start();
                if !body.is_empty() { collect_from(body, &mut names); }
            }
            export_ns_depth += opens - closes;
            if export_ns_depth < 0 { export_ns_depth = 0; }
            continue;
        }
        if let Some(rest) = t.strip_prefix("export namespace ") {
            if let Some(brace) = rest.find('{') {
                let opens = rest[brace..].matches('{').count() as i32;
                let closes = rest[brace..].matches('}').count() as i32;
                let inside = rest[brace + 1..].trim_start();
                if !inside.is_empty() && !inside.starts_with('}') {
                    collect_from(inside, &mut names);
                }
                export_ns_depth = opens - closes;
                if export_ns_depth < 0 { export_ns_depth = 0; }
            }
            continue;
        }
        let rest = if in_export_block {
            t
        } else {
            match t.strip_prefix("export ") { Some(r) => r, None => continue }
        };
        collect_from(rest, &mut names);
    }
    names.sort();
    names.dedup();
    names
}

/// Rename internal helper identifiers in a flattened unit to `__mod_<module>_<name>`, leaving
/// member accesses (`.name`, `->name`), qualified names (`A::name`), string/char literals and
/// comments untouched.
fn rename_internal(flat: &str, module: &str, names: &[String]) -> String {
    let sanitize = |s: &str| -> String { s.chars().map(|c| if c.is_alphanumeric() || c == '_' { c } else { '_' }).collect() };
    let modtag = sanitize(module);
    let b = flat.as_bytes();
    let mut out = String::new();
    let mut i = 0usize;
    let is_id = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    while i < b.len() {
        let c = b[i];
        // line comment
        if c == b'/' && i + 1 < b.len() && b[i + 1] == b'/' {
            while i < b.len() && b[i] != b'\n' { out.push(b[i] as char); i += 1; }
            continue;
        }
        // string / char literal (with escapes)
        if c == b'"' || c == b'\'' {
            let q = c;
            out.push(c as char);
            i += 1;
            while i < b.len() {
                let d = b[i];
                out.push(d as char);
                i += 1;
                if d == b'\\' && i < b.len() { out.push(b[i] as char); i += 1; continue; }
                if d == q { break; }
            }
            continue;
        }
        if is_id(c) && !(c.is_ascii_digit()) {
            let start = i;
            while i < b.len() && is_id(b[i]) { i += 1; }
            let word = &flat[start..i];
            // Previous significant characters determine whether this is a member/qualified name.
            let mut k = start;
            while k > 0 && (b[k - 1] == b' ' || b[k - 1] == b'\t') { k -= 1; }
            let prev_dot = k > 0 && b[k - 1] == b'.';
            let prev_arrow = k >= 2 && b[k - 2] == b'-' && b[k - 1] == b'>';
            let prev_scope = k >= 2 && b[k - 2] == b':' && b[k - 1] == b':';
            // Only rename call/definition positions (identifier followed by `(`), so struct
            // fields, variables and other unrelated identifiers keep their spelling.
            let mut nx = i;
            while nx < b.len() && (b[nx] == b' ' || b[nx] == b'\t') { nx += 1; }
            let next_call = nx < b.len() && b[nx] == b'(';
            if next_call && !prev_dot && !prev_arrow && names.iter().any(|n| n == word) {
                out.push_str(&alloc::format!("__mod_{}_{}", modtag, word));
            } else {
                out.push_str(word);
            }
            continue;
        }
        out.push(c as char);
        i += 1;
    }
    out
}

struct State<'a> {
    loader: &'a mut dyn FnMut(&str, &str) -> Option<(String, String)>,
    loaded: BTreeMap<String, bool>,
    loading: Vec<String>,
    out: Vec<String>,
    cache: Option<&'a mut dyn FnMut(Option<&str>, Option<(&str, &str)>) -> Option<String>>,
    /// BMI keys produced/consumed in this link (module:<name> / header:<path>).
    built: Vec<String>,
    /// Per module: exported function names and internal helper names from the interface unit.
    mod_names: BTreeMap<String, (alloc::vec::Vec<String>, alloc::vec::Vec<String>)>,
}

impl<'a> State<'a> {
    /// Load `path`/`src`. `is_dep` marks a non-entry unit (its `export` declarations are kept,
    /// module/import lines dropped). Returns the flattened text for this unit.
    fn load(&mut self, path: &str, src: &str, is_dep: bool) -> Result<String, String> {
        if self.loaded.contains_key(path) { return Ok(String::new()); }
        if self.loading.iter().any(|p| p == path) {
            return Err(format!("cppmod: circular import through `{}`", path));
        }
        self.loading.push(path.to_string());
        // This unit's own module declaration (`module name[ :part];` / `export module ...`),
        // needed to resolve partition imports (`import :part;`).
        let mut own_module = String::new();
        for line in src.lines() {
            let t = line.trim();
            let rest = t.strip_prefix("export ").unwrap_or(t);
            if let Some(r) = rest.strip_prefix("module ") {
                let name = r.trim_end().trim_end_matches(';').trim();
                if !name.is_empty() { own_module = name.split(':').next().unwrap_or(name).trim().to_string(); break; }
            }
        }
        // Collect import directives (top-level lines starting with `import`, including
        // `export import` re-exports).
        let mut imports: Vec<String> = Vec::new();
        for line in src.lines() {
            let t = line.trim();
            let t = t.strip_prefix("export ").unwrap_or(t);
            if let Some(rest) = t.strip_prefix("import ") {
                let spec = rest.trim_end().trim_end_matches(';').trim();
                if !spec.is_empty() { imports.push(spec.to_string()); }
            }
        }
        // Load dependencies first (dependencies appear before the importer in the output).
        for spec in &imports {
            if spec.starts_with('"') && spec.ends_with('"') && spec.len() >= 2 {
                let hdr = &spec[1..spec.len() - 1];
                let key = alloc::format!("header:{}", hdr);
                // Precompiled header-unit BMI first.
                let cached = self.cache.as_mut().and_then(|c| c(Some(&key), None));
                if let Some(text) = cached {
                    if !self.loaded.contains_key(&key) {
                        self.loading.push(key.clone());
                        let flat = Self::flatten_unit(&text);
                        self.loading.pop();
                        self.loaded.insert(key.clone(), true);
                        self.out.push(flat);
                        self.built.push(key);
                    }
                    continue;
                }
                match (self.loader)(path, hdr) {
                    Some((p, s)) => {
                        let flat = self.load(&p, &s, true)?;
                        if let Some(c) = self.cache.as_mut() { let _ = c(None, Some((&key, &flat))); }
                        self.built.push(key);
                    }
                    None => return Err(format!("cppmod: header unit `{}` not found (imported from {})", hdr, path)),
                }
            } else if spec.starts_with('<') {
                // Standard library header (`import <vector>;`) — no source to inline.
            } else {
                // Module import `name` or partition import `:part` / `name:part`: partitions live
                // in `name-part.cppm` (+ `name-part.cpp` implementation unit) with BMI key
                // `module:name:part`; plain modules live in `name.cppm` / `name.cpp`.
                let (base, part): (String, Option<String>) = if let Some(part) = spec.strip_prefix(':') {
                    (own_module.clone(), Some(part.trim().to_string()))
                } else if let Some((m, part)) = spec.split_once(':') {
                    (m.trim().to_string(), Some(part.trim().to_string()))
                } else {
                    (spec.trim().to_string(), None)
                };
                if base.is_empty() {
                    return Err(format!("cppmod: partition import `{}` outside a named module (in {})", spec, path));
                }
                let key = match &part {
                    Some(pt) => alloc::format!("module:{}:{}", base, pt),
                    None => alloc::format!("module:{}", base),
                };
                let stem = match &part {
                    Some(pt) => alloc::format!("{}-{}", base, pt),
                    None => base.clone(),
                };
                // Precompiled module artifact first (no `.cppm` source needed).
                let start = self.out.len();
                let cached = self.cache.as_mut().and_then(|c| c(Some(&key), None));
                let mut from_cache = false;
                if let Some(text) = cached {
                    if !self.loaded.contains_key(&key) {
                        self.loading.push(key.clone());
                        let flat = Self::flatten_unit(&text);
                        self.loading.pop();
                        self.loaded.insert(key.clone(), true);
                        self.out.push(flat);
                        from_cache = true;
                    }
                } else {
                    // Standard C++ does not require a particular filename for a partition
                    // interface; try `name-part.cppm` (conventional) then `part.cppm`.
                    let candidates: Vec<String> = match &part {
                        Some(pt) => alloc::vec![format!("{}.cppm", stem), format!("{}.cppm", pt)],
                        None => alloc::vec![format!("{}.cppm", stem)],
                    };
                    let mut found: Option<(String, String)> = None;
                    for cand in &candidates {
                        if let Some(x) = (self.loader)(path, cand) { found = Some(x); break; }
                    }
                    match found {
                        Some((p, s)) => { self.load(&p, &s, true)?; }
                        None => {
                            if part.is_some() {
                                return Err(format!("cppmod: module partition `{}` not found (imported from {})", spec, path));
                            }
                            // A single implementation-only unit (`name.cpp` declaring `module name;`).
                            let implu = format!("{}.cpp", stem);
                            match (self.loader)(path, &implu) {
                                Some((p, s)) => { self.load(&p, &s, true)?; }
                                None => return Err(format!("cppmod: module `{}` not found (imported from {})", base, path)),
                            }
                        }
                    }
                }
                // The implementation unit `name.cpp` (`module name;`, or `module name:part;`
                // for a partition) holds the definitions of the interface's exported
                // declarations. Like the separate implementation TU of the C++20 standard it is
                // part of the module compilation, so it is included in the cached artifact; a
                // `.cpp` that does not declare this module is ignored. A cached artifact already
                // covers it (and is reused even after the source is removed).
                let impl_candidates: Vec<String> = match &part {
                    Some(pt) => alloc::vec![format!("{}.cpp", stem), format!("{}.cpp", pt)],
                    None => alloc::vec![format!("{}.cpp", stem)],
                };
                let mut impl_found: Option<(String, String)> = None;
                for cand in &impl_candidates {
                    if let Some(x) = (self.loader)(path, cand) { impl_found = Some(x); break; }
                }
                if let Some((p, s)) = impl_found {
                    let want_plain = base.clone();
                    let want_part = alloc::format!("{}:{}", base, part.clone().unwrap_or_default());
                    let declares_impl = s.lines().any(|l| {
                        let t = l.trim_start();
                        let t = t.strip_prefix("export ").unwrap_or(t);
                        match t.strip_prefix("module ") {
                            Some(rest) => {
                                let m = rest.trim_end().trim_end_matches(';').trim();
                                if part.is_some() { m == want_part } else { m == want_plain }
                            }
                            None => false,
                        }
                    });
                    if declares_impl && !from_cache {
                        self.load(&p, &s, true)?;
                    }
                }
                if from_cache {
                    self.built.push(key);
                } else if self.cache.is_some() {
                    // Store the interface artifact with its re-exported partitions and
                    // implementation section, keyed by the module, so later invocations can
                    // reuse it after the `.cppm`/`.cpp` sources are removed.
                    let flat = self.out[start..].join("\n");
                    if let Some(c) = self.cache.as_mut() { let _ = c(None, Some((&key, &flat))); }
                    self.built.push(key);
                }
            }
        }
        // Flatten this unit: strip module/import lines, `export ` prefixes and `export { }` wrappers.
        // Non-exported (module-linkage) helper functions get a module-qualified internal name so
        // two modules' internal helpers never collide after flattening.
        let mut out = Self::flatten_unit(src);
        if is_dep {
            if let Some(mn) = module_name_of(src) {
                // Interface unit (exports `module` declarations): record which names are exported
                // (module-external, keep as-is) and which are module-internal helpers (renamed).
                let is_iface = src.lines().any(|l| l.trim_start().starts_with("export module "));
                let mut exported = exported_fn_names(src);
                let mut internal = internal_fn_names(src);
                if is_iface {
                    let mut exp_all = exported.clone();
                    if let Some((e, i)) = self.mod_names.get(&mn) {
                        for n in e { if !exp_all.contains(n) { exp_all.push(n.clone()); } }
                        for n in i { if !internal.contains(n) && !exp_all.contains(n) { internal.push(n.clone()); } }
                    }
                    self.mod_names.insert(mn.clone(), (exp_all.clone(), internal.clone()));
                    exported = exp_all;
                }
                // Exported functions declared by the module interface keep their external names
                // even when defined in the implementation unit; only internal helpers are renamed.
                let iface_exported = self.mod_names.get(&mn).map(|(e, _)| e.clone()).unwrap_or(exported);
                let mut names: alloc::vec::Vec<String> = internal.into_iter()
                    .filter(|n| !iface_exported.contains(n)).collect();
                if !is_iface {
                    if let Some((_, iface_internal)) = self.mod_names.get(&mn) {
                        for n in iface_internal {
                            if !names.contains(n) { names.push(n.clone()); }
                        }
                    }
                }
                if !names.is_empty() { out = rename_internal(&out, &mn, &names); }
            }
        }
        self.loading.pop();
        self.loaded.insert(path.to_string(), is_dep);
        self.out.push(out.clone());
        Ok(out)
    }

    /// Strip `export module`/`module`/`import` lines and `export` markers from a unit's source.
    fn flatten_unit(src: &str) -> String {
        LinkUnitFlat::flatten(src)
    }
}
