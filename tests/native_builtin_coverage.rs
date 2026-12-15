// Guard: every `ir::B` builtin the five frontends EMIT must have a native AOT implementation.
//
// This is a static source-level cross-check (no engine needed): it scans the frontend source
// files for `B::Name` occurrences (what they emit) and ssa_native.rs for `crate::ir::B::Name`
// occurrences (what native implements), then asserts emitted ⊆ implemented, modulo a small
// documented allowlist of builtins that are intentionally interpreter-only. If someone adds a new
// builtin to a frontend but forgets the native arm, this test fails and names the missing one —
// catching the "silently returns 0 on native" class of bug at review time.
//
// Note: it's a grep-level approximation (a `B::Name` mention in a comment counts as "mentioned"),
// which is deliberately conservative in the *safe* direction: false positives in the native set
// only make the guard laxer, never wrong. The value is catching a *missing* native arm.

fn read(path: &str) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {path}: {e}"))
}

/// Collect the set of `Name` from all `PREFIXName` occurrences in `text`.
fn names_after(text: &str, prefix: &str) -> std::collections::BTreeSet<String> {
    let mut out = std::collections::BTreeSet::new();
    let bytes = text.as_bytes();
    let p = prefix.as_bytes();
    let mut i = 0;
    while i + p.len() <= bytes.len() {
        if &bytes[i..i + p.len()] == p {
            let mut j = i + p.len();
            let start = j;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') { j += 1; }
            if j > start { out.insert(text[start..j].to_string()); }
            i = j;
        } else {
            i += 1;
        }
    }
    out
}

/// Builtins a frontend may emit that are intentionally NOT implemented on native (interpreter-only
/// or lowered inline before reaching codegen). Keep this SHORT and justified — each entry is a
/// conscious "native returns the fallback" decision, not an oversight.
const INTERP_ONLY_ALLOWLIST: &[&str] = &[
    // Format/Pow/DictPop etc. are Opal-tier facilities not used by the five core languages'
    // portable programs; if a core frontend starts emitting one, remove it from here and add a
    // native arm instead.
    "Format", "Pow",
];

#[test]
fn every_frontend_emitted_builtin_has_a_native_arm() {
    // Frontends that emit `B::` for the five core languages (plus the shared string expander).
    let frontend_files = [
        "src/lang0000_ssa.rs",
        "src/lang0000_str.rs",
        "src/lang0001.rs",
        "src/lang0002.rs",
        "src/lang0003.rs",
        "src/lang0005.rs",
    ];
    let mut emitted: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for f in frontend_files {
        emitted.extend(names_after(&read(f), "B::"));
    }
    let native = names_after(&read("crates/easy-lang-backends/src/ssa_native.rs"), "crate::ir::B::");
    // Also accept the short `ir::B::` spelling if native uses it.
    let native2 = names_after(&read("crates/easy-lang-backends/src/ssa_native.rs"), "ir::B::");

    let mut missing: Vec<String> = Vec::new();
    for name in &emitted {
        // Filter obvious non-builtin tokens (enum variant names only; B::X where X is a real builtin).
        if name.is_empty() || !name.chars().next().map(|c| c.is_ascii_uppercase()).unwrap_or(false) { continue; }
        if INTERP_ONLY_ALLOWLIST.contains(&name.as_str()) { continue; }
        if !native.contains(name) && !native2.contains(name) {
            missing.push(name.clone());
        }
    }
    assert!(
        missing.is_empty(),
        "frontends emit builtins with NO native AOT implementation (would silently return 0 on native):\n  {}\n\
         Add a native arm in ssa_native.rs's emit_builtin, or add to INTERP_ONLY_ALLOWLIST with a reason.",
        missing.join(", ")
    );
}

#[test]
fn guard_self_check_detects_a_known_gap() {
    // Sanity: the scan machinery correctly finds a name from a synthetic string, so a real
    // missing builtin would be reported (not silently dropped by the parser).
    let s = names_after("call B::SomeBuiltin here and crate::ir::B::Other x", "B::");
    assert!(s.contains("SomeBuiltin"));
    let n = names_after("matches!(b, crate::ir::B::SomeBuiltin)", "crate::ir::B::");
    assert!(n.contains("SomeBuiltin"));
}
