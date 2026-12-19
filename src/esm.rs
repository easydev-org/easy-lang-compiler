//! Host-independent ES-module linker for the `jsomo` demo frontend.
//!
//! Resolves `import`/`export` between source files (path resolution is supplied by the caller's
//! loader callback, so this works in `no_std`), then flattens the module graph into one program
//! for the frontend:
//!
//!   * every top-level declaration in a module is renamed to `__m<id>_<name>` so modules cannot
//!     collide with each other or with the entry module (which keeps its own names),
//!   * `import { a as b } from './x.js'` / `import d from './x.js'` / `import * as ns from './x.js'`
//!     bind the importer's local names to the dependency's mangled identifiers,
//!   * `export function f`, `export const c = ...`, `export class C`, `export default ...`,
//!     `export { a, b as c }` and re-exports `export { a } from './y.js'` populate the export table,
//!   * circular imports work: a module's export table is registered before its dependencies load,
//!   * a missing module or an unknown exported name is an error.

use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Result of linking: a single JavaScript source ready for the frontend, plus the resolved module
/// graph (`module path` list) for diagnostics.
pub struct Linked {
    pub source: String,
    /// Resolved module paths in load order (dependencies first, entry last).
    pub modules: Vec<String>,
}

/// Recursively load `entry_path`/`entry_src` with its imports. `loader(importer_path, specifier)`
/// returns `Some((resolved_path, source))` or `None` when the module cannot be found.
pub fn link_esm(
    entry_path: &str,
    entry_src: &str,
    loader: &mut dyn FnMut(&str, &str) -> Option<(String, String)>,
) -> Result<Linked, String> {
    let mut st = State { loader, modules: Vec::new(), tables: BTreeMap::new(), loading: Vec::new() };
    st.load(entry_path, entry_src)?;
    let mut out = String::new();
    for (path, src, is_entry) in &st.modules {
        out.push_str(&format!("// module: {}\n", path));
        out.push_str(src);
        out.push('\n');
        let _ = is_entry;
    }
    Ok(Linked { source: out, modules: st.modules.iter().map(|(p, _, _)| p.clone()).collect() })
}

struct State<'a> {
    loader: &'a mut dyn FnMut(&str, &str) -> Option<(String, String)>,
    /// (path, flattened source, is_entry) in dependency order (deps first, entry last).
    modules: Vec<(String, String, bool)>,
    /// path -> export table (exported name -> mangled identifier in the flattened program).
    tables: BTreeMap<String, BTreeMap<String, String>>,
    /// paths currently being visited (cycle detection / stack)
    loading: Vec<String>,
}

impl<'a> State<'a> {
    fn load(&mut self, path: &str, src: &str) -> Result<BTreeMap<String, String>, String> {
        if let Some(t) = self.tables.get(path) { return Ok(t.clone()); }
        if self.loading.iter().any(|p| p == path) {
            return Err(format!("esm: circular import through `{}` is not resolvable at this point", path));
        }
        let is_entry = self.modules.is_empty() && self.loading.is_empty();
        self.loading.push(path.to_string());
        let mut scan = scan_module(src)?;
        let mod_id = self.tables.len();
        // Anonymous `export default <expr>` gets a unique local name (`__default_local_N`) before
        // mangling so two modules cannot collide on `__default_0`.
        if let Some(dl) = scan.default_local.clone() {
            if dl.starts_with("__default_") {
                let uniq = format!("__default_{}", mod_id);
                // rewrite the synthetic name in exports and in the source itself
                for e in scan.exports.iter_mut() { if e.1 == dl { e.1 = uniq.clone(); } }
                scan.top_level.push(uniq.clone());
                scan.default_local = Some(uniq);
            }
        }
        // Every exported local and top-level declaration gets mangled in non-entry modules (the
        // entry module keeps its own names so `main` stays the entry).
        let mut top_names: Vec<String> = scan.top_level.clone();
        for (_, local) in &scan.exports { if !top_names.contains(local) { top_names.push(local.clone()); } }
        if let Some(dl) = &scan.default_local { if !top_names.contains(dl) { top_names.push(dl.clone()); } }
        let mut local_rename: BTreeMap<String, String> = BTreeMap::new();
        if !is_entry {
            for name in &top_names {
                local_rename.insert(name.clone(), format!("__m{}_{}", mod_id, name));
            }
        }
        let mangle = |name: &str, map: &BTreeMap<String, String>| -> String {
            map.get(name).cloned().unwrap_or_else(|| name.to_string())
        };
        // Register the export table early (before dependencies) so circular re-exports of names
        // already declared in this module resolve.
        let mut export_table: BTreeMap<String, String> = BTreeMap::new();
        for (exported, local) in &scan.exports {
            export_table.insert(exported.clone(), mangle(local, &local_rename));
        }
        self.tables.insert(path.to_string(), export_table.clone());

        // Resolve imports (depth-first; dependency modules are emitted before the importer).
        let mut bindings: Vec<(String, String)> = local_rename.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        let mut namespaces: Vec<(String, BTreeMap<String, String>)> = Vec::new();
        for imp in &scan.imports {
            let Some((dep_path, dep_src)) = (self.loader)(path, &imp.module) else {
                return Err(format!("esm: cannot resolve module `{}` imported from `{}`", imp.module, path));
            };
            let dep_exports = self.load(&dep_path, &dep_src)
                .or_else(|e| {
                    // A circular import may reference a module currently being loaded; its table may
                    // already be registered (partially) — try that before failing.
                    self.tables.get(&dep_path).cloned().ok_or(e)
                })?;
            if imp.namespace {
                namespaces.push((imp.local.clone(), dep_exports));
                continue;
            }
            match dep_exports.get(&imp.exported) {
                Some(mangled) => bindings.push((imp.local.clone(), mangled.clone())),
                None => return Err(format!(
                    "esm: module `{}` does not provide export `{}` (imported by `{}`)",
                    dep_path, imp.exported, path
                )),
            }
        }
        // Re-exports: expose the dependency's mangled binding under the re-exported name.
        for (exported, module, imported) in &scan.reexports {
            let Some((dep_path, dep_src)) = (self.loader)(path, module) else {
                return Err(format!("esm: cannot resolve re-export module `{}` from `{}`", module, path));
            };
            let dep_exports = self.load(&dep_path, &dep_src)?;
            match dep_exports.get(imported) {
                Some(mangled) => { export_table.insert(exported.clone(), mangled.clone()); }
                None => return Err(format!(
                    "esm: module `{}` does not provide export `{}` (re-exported by `{}`)",
                    dep_path, imported, path
                )),
            }
        }
        for (exported, local) in &scan.exports {
            if !export_table.contains_key(exported) {
                export_table.insert(exported.clone(), mangle(local, &local_rename));
            }
        }
        self.tables.insert(path.to_string(), export_table.clone());

        // Flatten: strip module syntax, then rename identifiers and expand namespace accesses.
        let stripped = strip_module_syntax(src, &scan)?;
        let text = rewrite_identifiers(&stripped, &bindings, &namespaces);
        self.loading.pop();
        self.modules.push((path.to_string(), text, is_entry));
        Ok(export_table)
    }
}

#[derive(Clone, Debug, Default)]
struct ImportSpec {
    module: String,
    local: String,
    exported: String,
    namespace: bool,
}

#[derive(Clone, Debug, Default)]
struct Scan {
    imports: Vec<ImportSpec>,
    /// (exported name, local declaration name)
    exports: Vec<(String, String)>,
    /// (exported, module, imported) for `export { imported as exported } from './m.js'`
    reexports: Vec<(String, String, String)>,
    /// top-level declaration names (function/class/const/let/var) in this module
    top_level: Vec<String>,
    /// top-level class declarations (needed to alias `export default ClassName`)
    classes: Vec<String>,
    /// spans to delete (import / export-list statements)
    strippable: Vec<(usize, usize)>,
    /// spans of `export` / `export default` keywords to delete or replace
    export_markers: Vec<(usize, usize, bool)>, // (start, end, is_default)
    /// synthetic default binding name for `export default <expr>`
    default_local: Option<String>,
}

fn is_ident_start(c: u8) -> bool { c.is_ascii_alphabetic() || c == b'_' || c == b'$' }
fn is_ident_char(c: u8) -> bool { c.is_ascii_alphanumeric() || c == b'_' || c == b'$' }

fn skip_ws(b: &[u8], mut i: usize) -> usize {
    loop {
        let start = i;
        while i < b.len() && (b[i] as char).is_whitespace() { i += 1; }
        if i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'/' {
            while i < b.len() && b[i] != b'\n' { i += 1; }
            continue;
        }
        if i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') { i += 1; }
            i = (i + 2).min(b.len());
            continue;
        }
        if i == start { break; }
    }
    i
}
fn read_ident(b: &[u8], i: usize) -> Option<(String, usize)> {
    if i >= b.len() || !is_ident_start(b[i]) { return None; }
    let mut j = i + 1;
    while j < b.len() && is_ident_char(b[j]) { j += 1; }
    Some((core::str::from_utf8(&b[i..j]).ok()?.to_string(), j))
}
fn read_string(b: &[u8], i: usize) -> Option<(String, usize)> {
    if i >= b.len() || (b[i] != b'\'' && b[i] != b'"') { return None; }
    let q = b[i];
    let mut j = i + 1;
    let mut s = String::new();
    while j < b.len() && b[j] != q {
        if b[j] == b'\\' && j + 1 < b.len() { s.push(b[j + 1] as char); j += 2; continue; }
        s.push(b[j] as char);
        j += 1;
    }
    if j >= b.len() { return None; }
    Some((s, j + 1))
}
fn skip_semi(b: &[u8], i: usize) -> usize {
    let k = skip_ws(b, i);
    if k < b.len() && b[k] == b';' { k + 1 } else { i }
}

fn scan_module(src: &str) -> Result<Scan, String> {
    let b = src.as_bytes();
    let mut scan = Scan::default();
    let mut i = 0usize;
    let mut anon_default = 0usize;
    // depth tracking: only top-level (brace/bracket/paren depth 0) keywords count. But function
    // bodies contain braces; we simply skip strings/comments and track brace depth so we can
    // collect `function NAME` / `class NAME` / `const NAME` at top level too.
    let mut brace_depth = 0i32;
    let mut paren_depth = 0i32;
    while i < b.len() {
        let c = b[i];
        if c == b'/' && i + 1 < b.len() && b[i + 1] == b'/' { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
        if c == b'/' && i + 1 < b.len() && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') { i += 1; }
            i = (i + 2).min(b.len());
            continue;
        }
        if c == b'\'' || c == b'"' || c == b'`' {
            i = skip_string(b, i);
            continue;
        }
        if c == b'{' { brace_depth += 1; i += 1; continue; }
        if c == b'}' { brace_depth -= 1; i += 1; continue; }
        if c == b'(' { paren_depth += 1; i += 1; continue; }
        if c == b')' { paren_depth -= 1; i += 1; continue; }
        if brace_depth != 0 || paren_depth != 0 { i += 1; continue; }
        let Some((w, j)) = read_ident(b, i) else { i += 1; continue; };
        match w.as_str() {
            "import" => {
                let (specs, ns, module, end) = parse_import_clause(b, j, src)?;
                scan.strippable.push((i, end));
                if let Some(ns_name) = ns {
                    scan.imports.push(ImportSpec { module: module.clone(), local: ns_name, exported: String::new(), namespace: true });
                }
                for (imported, local) in specs {
                    scan.imports.push(ImportSpec { module: module.clone(), local, exported: imported, namespace: false });
                }
                i = end;
            }
            "export" => {
                i = parse_export_clause(b, i, j, src, &mut scan, &mut anon_default)?;
            }
            "function" => {
                let k = skip_ws(b, j);
                let k = if k < b.len() && b[k] == b'*' { skip_ws(b, k + 1) } else { k };
                if let Some((name, k2)) = read_ident(b, k) {
                    if !scan.top_level.contains(&name) { scan.top_level.push(name); }
                    i = k2;
                } else { i = j; }
            }
            "class" => {
                let k = skip_ws(b, j);
                if let Some((name, k2)) = read_ident(b, k) {
                    if !scan.top_level.contains(&name) { scan.top_level.push(name.clone()); }
                    if !scan.classes.contains(&name) { scan.classes.push(name); }
                    i = k2;
                } else { i = j; }
            }
            "const" | "let" | "var" => {
                let k = skip_ws(b, j);
                if let Some((name, k2)) = read_ident(b, k) {
                    if !scan.top_level.contains(&name) { scan.top_level.push(name); }
                    i = k2;
                } else { i = j; }
            }
            _ => { i = j; }
        }
    }
    Ok(scan)
}

fn skip_string(b: &[u8], i: usize) -> usize {
    let q = b[i];
    let mut k = i + 1;
    while k < b.len() && b[k] != q {
        if b[k] == b'\\' && k + 1 < b.len() { k += 2; continue; }
        if q == b'`' && b[k] == b'$' && k + 1 < b.len() && b[k + 1] == b'{' {
            k += 2;
            let mut d = 1i32;
            while k < b.len() && d > 0 {
                if b[k] == b'{' { d += 1; } else if b[k] == b'}' { d -= 1; }
                k += 1;
            }
            continue;
        }
        k += 1;
    }
    (k + 1).min(b.len())
}

/// Parse everything after the `import` keyword. Returns (named/default specs, optional namespace
/// name, module specifier, end offset of the statement).
fn parse_import_clause(b: &[u8], j: usize, src: &str) -> Result<(Vec<(String, String)>, Option<String>, String, usize), String> {
    let mut k = skip_ws(b, j);
    if let Some((spec, after)) = read_string(b, k) {
        return Ok((Vec::new(), None, spec, skip_semi(b, after)));
    }
    let mut specs: Vec<(String, String)> = Vec::new();
    let mut ns: Option<String> = None;
    // namespace: `* as name`
    if k < b.len() && b[k] == b'*' {
        k = skip_ws(b, k + 1);
        let Some((aw, k2)) = read_ident(b, k) else { return Err(format!("esm: bad namespace import in {:?}", snippet(src))); };
        if aw != "as" { return Err("esm: expected `as` after `*`".into()); }
        let k3 = skip_ws(b, k2);
        let Some((name, k4)) = read_ident(b, k3) else { return Err("esm: missing namespace name".into()); };
        ns = Some(name);
        k = k4;
    } else if k < b.len() && b[k] == b'{' {
        k = parse_named_list(b, k + 1, &mut specs)?;
    } else if let Some((name, k2)) = read_ident(b, k) {
        // default import
        specs.push((String::from("default"), name));
        k = skip_ws(b, k2);
        if k < b.len() && b[k] == b',' {
            k = skip_ws(b, k + 1);
            if k < b.len() && b[k] == b'{' {
                k = parse_named_list(b, k + 1, &mut specs)?;
            } else if k < b.len() && b[k] == b'*' {
                k = skip_ws(b, k + 1);
                let Some((aw, k2)) = read_ident(b, k) else { return Err("esm: bad namespace import".into()); };
                if aw != "as" { return Err("esm: expected `as` after `*`".into()); }
                let k3 = skip_ws(b, k2);
                let Some((name, k4)) = read_ident(b, k3) else { return Err("esm: missing namespace name".into()); };
                ns = Some(name);
                k = k4;
            }
        }
    } else {
        return Err(format!("esm: bad import statement in {:?}", snippet(src)));
    }
    k = skip_ws(b, k);
    let Some((fw, k2)) = read_ident(b, k) else { return Err("esm: expected `from` in import".into()); };
    if fw != "from" { return Err(format!("esm: expected `from` in import (found `{}`)", fw)); }
    let k3 = skip_ws(b, k2);
    let Some((module, k4)) = read_string(b, k3) else { return Err("esm: expected module path after `from`".into()); };
    Ok((specs, ns, module, skip_semi(b, k4)))
}

fn parse_named_list(b: &[u8], mut k: usize, specs: &mut Vec<(String, String)>) -> Result<usize, String> {
    loop {
        k = skip_ws(b, k);
        if k >= b.len() { return Err("esm: unterminated `{ ... }` list".into()); }
        if b[k] == b'}' { return Ok(k + 1); }
        if b[k] == b',' { k += 1; continue; }
        let Some((imported, k2)) = read_ident(b, k) else { return Err("esm: bad specifier in list".into()); };
        k = skip_ws(b, k2);
        let mut local = imported.clone();
        if let Some((aw, k3)) = read_ident(b, k) {
            if aw == "as" {
                let k4 = skip_ws(b, k3);
                let Some((l2, k5)) = read_ident(b, k4) else { return Err("esm: missing alias".into()); };
                local = l2;
                k = k5;
            }
        }
        specs.push((imported, local));
        k = skip_ws(b, k);
        if k < b.len() && b[k] == b',' { k += 1; }
    }
}

fn snippet(src: &str) -> String {
    src.chars().take(40).collect()
}

fn parse_export_clause(
    b: &[u8], stmt_start: usize, j: usize, src: &str, scan: &mut Scan, anon_default: &mut usize,
) -> Result<usize, String> {
    let k = skip_ws(b, j);
    // `export { ... }` / `export { ... } from '...'` has no keyword after `export`.
    if k < b.len() && b[k] == b'{' {
        let mut specs: Vec<(String, String)> = Vec::new();
        let k3 = parse_named_list(b, k + 1, &mut specs)?;
        let k4 = skip_ws(b, k3);
        if let Some((fw, k5)) = read_ident(b, k4) {
            if fw == "from" {
                let k6 = skip_ws(b, k5);
                let Some((module, k7)) = read_string(b, k6) else { return Err("esm: expected module after `export ... from`".into()); };
                for (local, exported) in specs {
                    scan.reexports.push((exported, module.clone(), local));
                }
                let end = skip_semi(b, k7);
                scan.strippable.push((stmt_start, end));
                return Ok(end);
            }
        }
        for (local, exported) in specs {
            scan.exports.push((exported, local));
        }
        let end = skip_semi(b, k4);
        scan.strippable.push((stmt_start, end));
        return Ok(end);
    }
    let Some((w, k2)) = read_ident(b, k) else {
        scan.export_markers.push((stmt_start, stmt_start + 6, false));
        return Ok(j);
    };
    match w.as_str() {
        "default" => {
            let k3 = skip_ws(b, k2);
            if let Some((kw, k4)) = read_ident(b, k3) {
                if kw == "function" || kw == "class" {
                    let k5 = skip_ws(b, k4);
                    let k5 = if kw == "function" && k5 < b.len() && b[k5] == b'*' { skip_ws(b, k5 + 1) } else { k5 };
                    if let Some((name, k6)) = read_ident(b, k5) {
                        if !scan.top_level.contains(&name) { scan.top_level.push(name.clone()); }
                        scan.default_local = Some(name.clone());
                        scan.exports.push((String::from("default"), name));
                        scan.export_markers.push((stmt_start, k3, false));
                        return Ok(k6);
                    }
                }
            }
            // `export default Name;` where Name is a top-level class/function: alias the default
            // export directly to that declaration's mangled name and drop the statement.
            if let Some((name, k4)) = read_ident(b, k3) {
                let after = skip_ws(b, k4);
                if after < b.len() && b[after] == b';' && (scan.classes.contains(&name) || scan.top_level.contains(&name)) {
                    scan.default_local = Some(name.clone());
                    scan.exports.push((String::from("default"), name));
                    scan.strippable.push((stmt_start, skip_semi(b, after)));
                    return Ok(skip_semi(b, after));
                }
            }
            let synthetic = format!("__default_{}", *anon_default);
            *anon_default += 1;
            scan.default_local = Some(synthetic.clone());
            scan.exports.push((String::from("default"), synthetic));
            scan.export_markers.push((stmt_start, k3, true));
            return Ok(k3);
        }
        "function" | "class" => {
            let k3 = skip_ws(b, k2);
            let k3 = if w == "function" && k3 < b.len() && b[k3] == b'*' { skip_ws(b, k3 + 1) } else { k3 };
            if let Some((name, k4)) = read_ident(b, k3) {
                if !scan.top_level.contains(&name) { scan.top_level.push(name.clone()); }
                scan.exports.push((name.clone(), name));
                scan.export_markers.push((stmt_start, stmt_start + 6, false));
                return Ok(k4);
            }
            scan.export_markers.push((stmt_start, stmt_start + 6, false));
            return Ok(j);
        }
        "const" | "let" | "var" => {
            let k3 = skip_ws(b, k2);
            if let Some((name, k4)) = read_ident(b, k3) {
                if !scan.top_level.contains(&name) { scan.top_level.push(name.clone()); }
                scan.exports.push((name.clone(), name));
                scan.export_markers.push((stmt_start, stmt_start + 6, false));
                return Ok(k4);
            }
            scan.export_markers.push((stmt_start, stmt_start + 6, false));
            return Ok(j);
        }
        "{" => {
            let mut specs: Vec<(String, String)> = Vec::new();
            let k3 = parse_named_list(b, k2, &mut specs)?;
            let k4 = skip_ws(b, k3);
            if let Some((fw, k5)) = read_ident(b, k4) {
                if fw == "from" {
                    let k6 = skip_ws(b, k5);
                    let Some((module, k7)) = read_string(b, k6) else { return Err("esm: expected module after `export ... from`".into()); };
                    for (local, exported) in specs {
                        scan.reexports.push((exported, module.clone(), local));
                    }
                    let end = skip_semi(b, k7);
                    scan.strippable.push((stmt_start, end));
                    return Ok(end);
                }
            }
            for (local, exported) in specs {
                scan.exports.push((exported, local));
            }
            let end = skip_semi(b, k4);
            scan.strippable.push((stmt_start, end));
            Ok(end)
        }
        "async" => {
            // `export async function f` — strip `export` and continue scanning at `async`
            scan.export_markers.push((stmt_start, stmt_start + 6, false));
            Ok(j)
        }
        _ => {
            scan.export_markers.push((stmt_start, stmt_start + 6, false));
            let _ = src;
            Ok(j)
        }
    }
}

/// Delete import/export-list statements and `export` keywords; turn `export default <expr>` into
/// `const __default_N = <expr>`.
fn strip_module_syntax(src: &str, scan: &Scan) -> Result<String, String> {
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    for (s, e) in &scan.strippable { edits.push((*s, *e, String::new())); }
    for (s, e, is_default) in &scan.export_markers {
        if *is_default {
            let name = scan.default_local.clone().unwrap_or_else(|| String::from("__default_0"));
            edits.push((*s, *e, format!("const {} = ", name)));
        } else {
            edits.push((*s, *e, String::new()));
        }
    }
    edits.sort_by_key(|(s, _, _)| *s);
    let mut out = String::new();
    let mut pos = 0usize;
    for (s, e, rep) in edits {
        if s < pos { continue; }
        out.push_str(&src[pos..s]);
        out.push_str(&rep);
        pos = e;
    }
    out.push_str(&src[pos..]);
    Ok(out)
}

/// Rename identifiers outside strings/comments and after `.`; expand `ns.prop` namespace accesses.
fn rewrite_identifiers(
    src: &str,
    bindings: &[(String, String)],
    namespaces: &[(String, BTreeMap<String, String>)],
) -> String {
    let b = src.as_bytes();
    let mut out = String::new();
    let mut i = 0usize;
    let mut prev: u8 = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'/' && i + 1 < b.len() && b[i + 1] == b'/' { let s = i; while i < b.len() && b[i] != b'\n' { i += 1; } out.push_str(&src[s..i]); continue; }
        if c == b'/' && i + 1 < b.len() && b[i + 1] == b'*' {
            let s = i; i += 2;
            while i + 1 < b.len() && !(b[i] == b'*' && b[i + 1] == b'/') { i += 1; }
            i = (i + 2).min(b.len());
            out.push_str(&src[s..i]); continue;
        }
        if c == b'\'' || c == b'"' || c == b'`' {
            let q = c;
            let s = i; i += 1;
            while i < b.len() && b[i] != q {
                if b[i] == b'\\' && i + 1 < b.len() { i += 2; continue; }
                if q == b'`' && b[i] == b'$' && i + 1 < b.len() && b[i + 1] == b'{' {
                    let start = i + 2;
                    let mut k = start;
                    let mut d = 1i32;
                    while k < b.len() && d > 0 {
                        if b[k] == b'{' { d += 1; } else if b[k] == b'}' { d -= 1; if d == 0 { break; } }
                        k += 1;
                    }
                    out.push_str(&src[s..start]);
                    out.push_str(&rewrite_identifiers(&src[start..k], bindings, namespaces));
                    if k < b.len() { out.push('}'); i = k + 1; } else { i = k; }
                    // copy the remainder of the template from i.. until closing quote
                    let cont = i;
                    let mut k2 = cont;
                    while k2 < b.len() && b[k2] != q { if b[k2] == b'\\' && k2 + 1 < b.len() { k2 += 2; } else { k2 += 1; } }
                    out.push_str(&src[cont..(k2 + 1).min(b.len())]);
                    i = (k2 + 1).min(b.len());
                    if i > 0 && i <= b.len() && i - 1 < b.len() && b[i - 1] == q { i = i; }
                    prev = b'"';
                    // continue outer loop at the character after the closing quote
                    if i == s { i += 1; }
                    continue;
                }
                i += 1;
            }
            if i < b.len() { i += 1; }
            out.push_str(&src[s..i]);
            prev = b'"';
            continue;
        }
        if is_ident_start(c) {
            let start = i;
            while i < b.len() && is_ident_char(b[i]) { i += 1; }
            let id = &src[start..i];
            if prev != b'.' {
                // namespace access `ns.prop`
                if let Some((_, table)) = namespaces.iter().find(|(n, _)| n == id) {
                    let mut k = i;
                    while k < b.len() && (b[k] == b' ' || b[k] == b'\t') { k += 1; }
                    if k < b.len() && b[k] == b'.' {
                        let mut m = k + 1;
                        while m < b.len() && (b[m] == b' ' || b[m] == b'\t') { m += 1; }
                        if let Some((prop, m2)) = read_ident(b, m) {
                            if let Some(mangled) = table.get(&prop) {
                                out.push_str(mangled);
                                i = m2;
                                prev = b'x';
                                continue;
                            }
                        }
                    }
                }
                if let Some((_, target)) = bindings.iter().find(|(l, _)| l == id) {
                    out.push_str(target);
                    prev = b'x';
                    continue;
                }
            }
            out.push_str(id);
            prev = b'x';
            continue;
        }
        out.push(c as char);
        if !(c as char).is_whitespace() { prev = c; }
        i += 1;
    }
    out
}

