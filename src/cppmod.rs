//! Host-independent C++20 multi-file module / header-unit linker for the `cimo` demo frontend.
//!
//! Resolves `import name;` and `import "header.hpp";` between source files (path resolution is
//! supplied by the caller's loader callback, so this works in `no_std`), then flattens the module
//! graph into one translation unit for the frontend:
//!
//!   * `import name;` loads `name.cppm` (the module interface unit) and, when present, `name.cpp`
//!     (the implementation unit declaring `module name;`); dependencies are loaded first,
//!   * `import "header.hpp";` inlines the header's declarations (like a compiled header unit),
//!   * `export module name;` / `module name;` / `import ...;` lines are dropped,
//!   * `export ` prefixes and `export { ... }` block wrappers are stripped so the exported
//!     declarations become ordinary declarations in the flattened program,
//!   * a missing module or header, or a cyclic import, is an error.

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
    let mut st = State { loader, loaded: BTreeMap::new(), loading: Vec::new(), out: Vec::new(), cache: None, built: Vec::new() };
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
    let mut st = State { loader, loaded: BTreeMap::new(), loading: Vec::new(), out: Vec::new(), cache: Some(cache), built: Vec::new() };
    st.load(entry_path, entry_src, false)?;
    Ok(Linked { source: st.out.join("\n"), modules: st.loaded.keys().cloned().collect(), built: st.built })
}

struct State<'a> {
    loader: &'a mut dyn FnMut(&str, &str) -> Option<(String, String)>,
    loaded: BTreeMap<String, bool>,
    loading: Vec<String>,
    out: Vec<String>,
    cache: Option<&'a mut dyn FnMut(Option<&str>, Option<(&str, &str)>) -> Option<String>>,
    /// BMI keys produced/consumed in this link (module:<name> / header:<path>).
    built: Vec<String>,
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
        // Collect import directives (top-level lines starting with `import`).
        let mut imports: Vec<String> = Vec::new();
        for line in src.lines() {
            let t = line.trim();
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
                // Module import `name` (optionally a partition `:part`): load `name.cppm` and the
                // implementation unit `name.cpp` when present.
                let base = spec.split(':').next().unwrap_or(spec).trim();
                let key = alloc::format!("module:{}", base);
                // Precompiled module interface BMI first (no `name.cppm` source needed).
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
                } else {
                    let iface = format!("{}.cppm", base);
                    match (self.loader)(path, &iface) {
                        Some((p, s)) => {
                            let flat = self.load(&p, &s, true)?;
                            if let Some(c) = self.cache.as_mut() { let _ = c(None, Some((&key, &flat))); }
                            self.built.push(key);
                        }
                        None => {
                            // A single implementation-only unit (`name.cpp` declaring `module name;`).
                            let implu = format!("{}.cpp", base);
                            match (self.loader)(path, &implu) {
                                Some((p, s)) => { self.load(&p, &s, true)?; }
                                None => return Err(format!("cppmod: module `{}` not found (imported from {})", base, path)),
                            }
                        }
                    }
                }
                let implu = format!("{}.cpp", base);
                if let Some((p, s)) = (self.loader)(path, &implu) {
                    if s.lines().any(|l| l.trim_start().starts_with("module ")) {
                        self.load(&p, &s, true)?;
                    }
                }
            }
        }
        // Flatten this unit: strip module/import lines, `export ` prefixes and `export { }` wrappers.
        let out = Self::flatten_unit(src);
        self.loading.pop();
        self.loaded.insert(path.to_string(), is_dep);
        self.out.push(out.clone());
        Ok(out)
    }

    /// Strip `export module`/`module`/`import` lines and `export` markers from a unit's source.
    fn flatten_unit(src: &str) -> String {
        let mut out = String::new();
        let mut export_depth = 0i32;
        for line in src.lines() {
            let t = line.trim();
            if t.starts_with("export module ") || t.starts_with("module ") { continue; }
            if t.starts_with("import ") { continue; }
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
