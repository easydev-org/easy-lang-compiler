// Multi-domain heaps with per-domain GC policy, in ONE static AOT binary (no external runtime).
//
// This is the AOT mirror of the hosted `nodule::Domain { heap, policy }` model: each domain gets
// its OWN disjoint object region and its own policy, and collection dispatches on that policy.
// Because domains never share a region, one domain's collector can never scan (and mis-reclaim)
// another domain's objects — the cross-heap hazard can't arise; sharing is copy or pin-a-root only.
//
// The runtime (`MANAGED_RT`) is Flint source prepended to the program and compiled into the SAME
// ELF, so this proves "multiple GC strategies, different heaps, one binary, no external runtime".
use easy_lang_frontends::{lang0000_ssa, lang0004};

fn run_native(src: &str) -> i32 {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static N: AtomicUsize = AtomicUsize::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    // Gorn (`to_flint`) prepends RUNTIME_PRELUDE + MANAGED_RT (which now carries bs_dom_*).
    let flint = lang0004::to_flint(src).expect("gorn to_flint");
    let p = lang0000_ssa::lower_ssa(&flint).expect("lower to ssa");
    let elf = easy_lang_frontends::ssa_native::compile_program_elf_for(&p, easy_elf::Target::Linux).expect("elf");
    let path = format!("/tmp/multiheap_{}_{}.elf_", n, uniq());
    std::fs::write(&path, &elf).unwrap();
    std::process::Command::new("chmod").arg("+x").arg(&path).status().unwrap();
    let st = std::process::Command::new("timeout").arg("5").arg(&path).status().unwrap();
    let _ = std::fs::remove_file(&path);
    st.code().unwrap_or(-1)
}

fn uniq() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    ((std::process::id() as u64) << 24) ^ N.fetch_add(1, Ordering::Relaxed)
}

/// Two domains with different policies in ONE binary: domain 0 = mark-sweep, domain 1 = refcount.
/// The return value is a bitmask of checks; 127 == all seven passed.
#[test]
fn two_domains_two_policies_one_static_elf() {
    let src = r#"func main() -> i64 {
  bs_dom_spawn(0, 0)          // domain 0: mark-sweep
  bs_dom_spawn(1, 1)          // domain 1: refcount
  let ok = 0
  // (1,2) each domain reports its own policy
  if bs_dom_policy(0) == 0 { ok = ok + 1 }
  if bs_dom_policy(1) == 1 { ok = ok + 2 }
  // Build a rooted chain + garbage in domain 0.
  let b = bs_dom_alloc(0, 1, 1)
  let a = bs_dom_alloc(0, 1, 1)
  bs_dom_set(0, a, 0, b)
  let root = bs_dom_alloc(0, 1, 1)
  bs_dom_set(0, root, 0, a)
  let g = bs_dom_alloc(0, 1, 1)
  // (4) four objects allocated in domain 0
  if bs_dom_total(0) == 4 { ok = ok + 4 }
  // mark-sweep rooted only at `root`: a, b stay alive, garbage freed.
  bs_dom_root_push(0, root)
  let freed = bs_dom_collect(0)
  // (8) live == 3 (root,a,b traced)
  if bs_dom_live(0) == 3 { ok = ok + 8 }
  // (16) exactly one object freed
  if freed == 1 { ok = ok + 16 }
  // Domain 1 (refcount) reclaims eagerly; its heap is entirely separate.
  let x = bs_dom_alloc(1, 1, 1)
  bs_dom_retain(1, x)         // rc 1->2
  bs_dom_release(1, x)        // rc 2->1
  bs_dom_release(1, x)        // rc 1->0 => freed
  // (32) refcount freed the object at rc==0
  if bs_dom_freed(1) == 1 { ok = ok + 32 }
  // (64) domain 0's heap was never touched by domain 1's operations
  if bs_dom_live(0) == 3 { ok = ok + 64 }
  return ok
}"#;
    assert_eq!(run_native(src), 127,
        "two domains, two policies, one ELF: all 7 checks must pass");
}

#[test]
fn domains_are_isolated_regions() {
    // Allocating only in domain 1 must leave domain 0's counters at zero: the heaps are disjoint.
    let src = r#"func main() -> i64 {
  bs_dom_spawn(0, 0)
  bs_dom_spawn(1, 1)
  let ok = 0
  let p = bs_dom_alloc(1, 1, 1)
  bs_dom_alloc(1, 1, 1)
  if bs_dom_total(0) == 0 { ok = ok + 1 }   // domain 0 untouched
  if bs_dom_total(1) == 2 { ok = ok + 2 }   // domain 1 has two
  if bs_dom_live(0) == 0 { ok = ok + 4 }
  return ok
}"#;
    assert_eq!(run_native(src), 7, "domain heaps must be disjoint (0 untouched, 1 has its objects)");
}

#[test]
fn mark_sweep_and_refcount_are_both_real_in_one_image() {
    // A single binary where a mark-sweep domain reclaims an unreachable cycle-free chain and a
    // refcount domain reclaims on rc==0 — proving BOTH collectors actually run, not just coexist.
    let src = r#"func main() -> i64 {
  bs_dom_spawn(0, 0)
  bs_dom_spawn(1, 1)
  let ok = 0
  // domain 0: no roots -> everything unreachable -> all freed
  let a = bs_dom_alloc(0, 1, 1)
  let b = bs_dom_alloc(0, 1, 1)
  let f0 = bs_dom_collect(0)          // nothing rooted => frees both
  if f0 == 2 { ok = ok + 1 }
  if bs_dom_live(0) == 0 { ok = ok + 2 }
  // domain 1: refcount frees eagerly
  let c = bs_dom_alloc(1, 1, 1)
  bs_dom_release(1, c)                // rc 1->0
  if bs_dom_freed(1) == 1 { ok = ok + 4 }
  return ok
}"#;
    assert_eq!(run_native(src), 7, "mark-sweep frees unreachable, refcount frees at rc==0, same ELF");
}
