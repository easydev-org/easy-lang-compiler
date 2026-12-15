//! Basalt — the Go-like language of the easy family (runtime compiled into the
//! binary). Basalt is a distinct **frontend** that lowers to Flint (the family's
//! system core) plus a runtime prelude, then compiles with the SAME cranelift
//! backend + ELF writer. So "the runtime is compiled into the binary" literally
//! holds: the prelude and the program become one static image — no interpreter, no
//! dynamic runtime library to load.
//!
//! v0 surface (Go-flavored):
//! ```text
//! func add(a: i64, b: i64) -> i64 { return a + b }
//! func main() -> i64 {
//!   var sum = 0
//!   for i := 0; i < 5; i = i + 1 { sum = sum + add(i, i) }
//!   return sum
//! }
//! ```
//! Lowering (token-level, deterministic):
//!   func -> fn ; var x = -> let x = ; x := E -> let x = E
//!   C-style `for init; cond; post { body }` -> { init; while cond { body post } }
//! Everything else (`if/else`, `return`, arithmetic, calls, structs) is already
//! Flint-compatible.

use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// Basalt runtime, written in Flint, prepended to every program so the produced
/// binary contains the runtime (arena over mmap, atomic task helpers).
pub const RUNTIME_PRELUDE: &str = r#"
struct RtArena { base: i64, len: i64, used: i64 }
fn rt_page() -> i64 { return 4096; }
fn rt_arena_new(a: ref RtArena, pages: i64) {
  let len = pages * rt_page();
  a.base = syscall(9, 0, len, 3, 34, -1, 0);
  a.len = len; a.used = 0;
}
fn rt_alloc(a: ref RtArena) -> i64 {
  if a.used >= a.len { return -1; }
  let p = a.base + a.used; a.used = a.used + 8; return p;
}
fn rt_arena_free(a: ref RtArena) -> i64 {
  if a.base < 0 { return 0; }
  return syscall(11, a.base, a.len, 0, 0, 0, 0);
}

// --- fiber runtime (cooperative goroutines) ---
fn rt_bit(i: i64) -> i64 { if i == 0 { return 1; } if i == 1 { return 2; } if i == 2 { return 4; } if i == 3 { return 8; } return 16; }
fn rt_init() -> i64 {
  syscall(9, 268435456, 4096, 3, 50, -1, 0);
  syscall(9, 536870912, 1048576, 3, 50, -1, 0);
  let c: ref [i64; 64] = 268435456;
  let i = 0; while i < 64 { c[i] = 0; i = i + 1; }
  c[4] = 536870912;
  return 0;
}
fn rt_go(entry: i64) -> i64 {
  let c: ref [i64; 64] = 268435456;
  let idx = c[0]; c[0] = idx + 1;
  let top = c[4] + (idx + 1) * 65536;
  let fr = (top - 128) / 16 * 16;
  let pr: ref [i64; 1] = fr + 48; pr[0] = entry;
  c[8 + idx] = fr;
  return idx;
}
fn rt_yield() -> i64 {
  let c: ref [i64; 64] = 268435456;
  let cur = c[1];
  ctx_switch(&c[8 + cur], c[2]);
  return 0;
}
fn rt_finish() -> i64 {
  let c: ref [i64; 64] = 268435456;
  let cur = c[1];
  c[3] = c[3] + rt_bit(cur);
  ctx_switch(&c[8 + cur], c[2]);
  return 0;
}

fn rt_run() -> i64 {
  let c: ref [i64; 64] = 268435456;
  let n = c[0];
  let all = 0; let j = 0; while j < n { all = all + rt_bit(j); j = j + 1; }
  while c[3] != all {
    let i = 0;
    while i < n {
      let b = rt_bit(i);
      if (c[3] / b) % 2 == 0 { c[1] = i; ctx_switch(&c[2], c[8 + i]); }
      i = i + 1;
    }
  }
  return 0;
}
"#;

/// Basalt managed runtime (heap + mark-sweep GC + Vec<String>), written in Flint
/// and linked into the binary — Basalt is embedded-managed (NOT no-GC like Flint).
/// Basalt managed runtime (heap + mark-sweep GC + Vec<String>), written in Flint
/// and linked into the binary — Basalt is embedded-managed (NOT no-GC like Flint).
/// Auto-GC: bs_alloc triggers bs_collect_stack() when the budget is exhausted;
/// the program registers live handles with bs_root_push/bs_root_pop.
pub const MANAGED_RT: &str = r#"
// Basalt managed runtime — the Nodule model compiled INTO the binary.
//
// Basalt is embedded-managed (not no-GC like Flint): every object is a node on a
// managed heap with a header (mark bit + type tag + next pointer). The heap and the
// mark-sweep collector below are written in Flint and linked into the SAME static
// image as the program — "the runtime is compiled into the binary".
//
// Fixed control block (page at BCTL):
//   c[0]=head  c[1]=since  c[2]=threshold(obj)  c[3]=live  c[4]=total
//   c[5]=bump base  c[6]=bump cursor  c[7]=bump end  c[8]=root count
//   c[16..]=root stack (explicit roots the program registers)
// Objects: word[0]=next, word[1]=header(mark|tag<<4), word[2]=size(words), word[3..]=payload

fn BCTL() -> i64 { return 805306368; }
fn OBJ_LO() -> i64 { return 1073741824; }
fn OBJ_HI() -> i64 { return 1090519040; }

fn bs_heap_init() -> i64 {
  syscall(9, 805306368, 4096, 3, 50, -1, 0);
  let base = syscall(9, OBJ_LO(), 16777216, 3, 50, -1, 0);
  let c: ref [i64; 512] = BCTL();
  c[0] = 0; c[1] = 0; c[2] = 4096; c[3] = 0; c[4] = 0;
  c[5] = base; c[6] = base; c[7] = OBJ_HI(); c[8] = 0; c[9] = 0; c[10] = 0;
  let f = 64; while f < 98 { c[f] = 0; f = f + 1; }
  return 0;
}
fn bs_set_threshold(n: i64) { let c: ref [i64; 512] = BCTL(); c[2] = n; }

// ---- explicit root stack (program registers live handles here) ----
fn bs_root_push(v: i64) { let c: ref [i64; 512] = BCTL(); let n = c[8]; c[16 + n] = v; c[8] = n + 1; }
fn bs_root_pop() { let c: ref [i64; 512] = BCTL(); if c[8] > 0 { c[8] = c[8] - 1; } }

// Segregated free list by size class (words 3..36). Heads live at c[64..98];
// a freed object's word[0] chains the free list for its class. This lets sweeps
// actually REUSE reclaimed space instead of only bumping forward.
fn bs_free_slot(words: i64) -> i64 { let idx = words - 3; if idx < 0 { return -1; } if idx >= 34 { return -1; } return 64 + idx; }
fn bs_free_push(addr: i64, words: i64) {
  let slot = bs_free_slot(words); if slot < 0 { return; }
  let c: ref [i64; 512] = BCTL();
  let h: ref [i64; 4] = addr; h[0] = c[slot]; c[slot] = addr;
}
fn bs_free_pop(words: i64) -> i64 {
  let slot = bs_free_slot(words); if slot < 0 { return 0; }
  let c: ref [i64; 512] = BCTL();
  let a = c[slot]; if a == 0 { return 0; }
  let h: ref [i64; 4] = a; c[slot] = h[0];
  return a;
}

fn bs_alloc(tag: i64, payload_words: i64) -> i64 {
  // automatic collection when the allocation budget is exhausted (safe: the new
  // object does not exist yet). Then try to reuse a swept block of this size class.
  if bs_should_collect() == 1 { bs_collect_stack(); }
  let c: ref [i64; 512] = BCTL();
  let words = payload_words + 3;
  let bytes = words * 8;
  let addr = bs_alloc_place(words, bytes);
  if addr == 0 { return 0; }
  let h: ref [i64; 4] = addr;
  h[0] = c[0]; h[1] = tag * 16; h[2] = words;
  c[0] = addr; c[3] = c[3] + 1; c[4] = c[4] + 1; c[1] = c[1] + 1;
  return addr;
}
// Pick an address: reuse a freed block of `words` if available, else bump-allocate.
fn bs_alloc_place(words: i64, bytes: i64) -> i64 {
  let reused = bs_free_pop(words);
  if reused != 0 { return reused; }
  let c: ref [i64; 512] = BCTL();
  let addr = c[6];
  if addr + bytes > c[7] { return 0; }
  c[6] = addr + bytes;
  return addr;
}

fn bs_get(obj: i64, i: i64) -> i64 { let h: ref [i64; 4] = obj + 24; return h[i]; }
fn bs_set(obj: i64, i: i64, v: i64) { let h: ref [i64; 4] = obj + 24; h[i] = v; }
fn bs_tag(obj: i64) -> i64 { let h: ref [i64; 4] = obj + 8; return h[0] / 16; }

fn bs_mark(obj: i64) { let h: ref [i64; 4] = obj + 8; h[0] = h[0] + 1; }
fn bs_is_marked(obj: i64) -> i64 { let h: ref [i64; 4] = obj + 8; if h[0] % 2 == 1 { return 1; } return 0; }
fn bs_clear_mark(obj: i64) { let h: ref [i64; 4] = obj + 8; if h[0] % 2 == 1 { h[0] = h[0] - 1; } }

fn bs_trace(obj: i64) {
  if obj == 0 { return; }
  if bs_is_marked(obj) == 1 { return; }
  bs_mark(obj);
  let size: ref [i64; 4] = obj + 16;
  let words = size[0];
  let i = 3;
  while i < words {
    let p = bs_get(obj, i - 3);
    if p >= OBJ_LO() { if p < OBJ_HI() { if p % 8 == 0 { bs_trace(p); } } }
    i = i + 1;
  }
}

fn bs_collect_roots(roots: i64, n: i64) {
  let r: ref [i64; 4] = roots;
  let i = 0;
  while i < n { bs_trace(r[i]); i = i + 1; }
  let c: ref [i64; 512] = BCTL();
  let prev = 0; let cur = c[0]; let live = 0; let newhead = -1; let freed = 0;
  while cur != 0 {
    let nx: ref [i64; 4] = cur;
    let next = nx[0];
    if bs_is_marked(cur) == 1 {
      bs_clear_mark(cur); live = live + 1;
      if newhead == -1 { newhead = cur; }
      if prev != 0 { let pw: ref [i64; 4] = prev; pw[0] = cur; }
      prev = cur;
    } else {
      // reclaim: push the block onto its size-class free list for reuse
      let sz: ref [i64; 4] = cur + 16;
      bs_free_push(cur, sz[0]);
      freed = freed + 1;
    }
    cur = next;
  }
  if prev != 0 { let pw: ref [i64; 4] = prev; pw[0] = 0; }
  if newhead == -1 { c[0] = 0; } else { c[0] = newhead; }
  c[3] = live; c[1] = 0; c[9] = c[9] + freed; c[10] = c[10] + 1;
  // NOTE: do NOT reset the bump cursor here — live (marked) objects still occupy
  // that space; resetting would overwrite them. Reclamation of bump space needs a
  // real free-list/compaction (future); unlinking keeps the heap consistent.
}
fn bs_collect_stack() { let c: ref [i64; 512] = BCTL(); bs_collect_roots(BCTL() + 128, c[8]); }
fn bs_gc() { bs_collect_stack(); }

fn bs_should_collect() -> i64 { let c: ref [i64; 512] = BCTL(); if c[1] >= c[2] { return 1; } return 0; }
fn bs_live() -> i64 { let c: ref [i64; 512] = BCTL(); return c[3]; }
fn bs_total() -> i64 { let c: ref [i64; 512] = BCTL(); return c[4]; }
fn bs_freed() -> i64 { let c: ref [i64; 512] = BCTL(); return c[9]; }
fn bs_gc_runs() -> i64 { let c: ref [i64; 512] = BCTL(); return c[10]; }


// ---------- managed Vec<i64> : payload [len][cap][data_ptr] ----------
// Object tags mirror `managed::tags` (the family's ONE tag table): VEC=0x56, STR=0x53.
// The freestanding header packs `tag*16` (+ mark bit), so bs_tag() recovers the same
// tag value the hosted Nodule heap uses — two GC instances, one object contract.
fn BS_VEC() -> i64 { return 86; }   // 0x56
fn BS_STR() -> i64 { return 83; }   // 0x53

fn bs_vec_new(cap: i64) -> i64 {
  let obj = bs_alloc(BS_VEC(), 3);
  if obj == 0 { return 0; }
  let pages = ((cap * 8 + 4095) / 4096) * 4096;
  let data = syscall(9, 0, pages, 3, 34, -1, 0);
  bs_set(obj, 0, 0); bs_set(obj, 1, cap); bs_set(obj, 2, data);
  return obj;
}
fn bs_vec_len(v: i64) -> i64 { return bs_get(v, 0); }
fn bs_vec_get(v: i64, i: i64) -> i64 { let d: ref [i64; 4] = bs_get(v, 2); return d[i]; }
fn bs_vec_set(v: i64, i: i64, x: i64) { let d: ref [i64; 4] = bs_get(v, 2); d[i] = x; }
fn bs_vec_push(v: i64, x: i64) {
  let len = bs_get(v, 0); let cap = bs_get(v, 1);
  if len >= cap {
    let ncap = cap * 2;
    let pages = ((ncap * 8 + 4095) / 4096) * 4096;
    let nd = syscall(9, 0, pages, 3, 34, -1, 0);
    let src: ref [i64; 4] = bs_get(v, 2);
    let dst: ref [i64; 4] = nd;
    let i = 0; while i < len { dst[i] = src[i]; i = i + 1; }
    let oldpages = ((cap * 8 + 4095) / 4096) * 4096;
    syscall(11, bs_get(v, 2), oldpages, 0, 0, 0, 0);
    bs_set(v, 1, ncap); bs_set(v, 2, nd);
  }
  bs_set(v, 0, len + 1);
  bs_vec_set(v, len, x);
}
fn bs_vec_sum(v: i64) -> i64 {
  let i = 0; let s = 0; let n = bs_vec_len(v);
  while i < n { s = s + bs_vec_get(v, i); i = i + 1; }
  return s;
}

// ---------- managed String (tag 2) : payload [len_bytes][cap][data_ptr] ----------
// Bytes are packed 8-per-i64-cell. len_bytes is the UTF-8 byte length.
fn bs_str_new(cap: i64) -> i64 {
  let obj = bs_alloc(BS_STR(), 3);
  if obj == 0 { return 0; }
  let c2 = cap; if c2 < 8 { c2 = 8; }
  let pages = ((c2 + 4095) / 4096) * 4096;
  let data = syscall(9, 0, pages, 3, 34, -1, 0);
  bs_set(obj, 0, 0); bs_set(obj, 1, c2); bs_set(obj, 2, data);
  return obj;
}
fn bs_pow256(n: i64) -> i64 { let r = 1; let i = 0; while i < n { r = r * 256; i = i + 1; } return r; }
fn bs_str_byte_len(s: i64) -> i64 { return bs_get(s, 0); }
fn bs_str_get_byte(s: i64, i: i64) -> i64 {
  let cell = i / 8; let off = i - cell * 8;
  let d: ref [i64; 4] = bs_get(s, 2);
  let pow = bs_pow256(off);
  let w = d[cell];
  return (w / pow) % 256;
}
fn bs_str_grow_if_needed(s: i64) {
  let len = bs_get(s, 0); let cap = bs_get(s, 1);
  if len < cap { return; }
  let ncap = cap * 2;
  let pages = ((ncap + 4095) / 4096) * 4096;
  let nd = syscall(9, 0, pages, 3, 34, -1, 0);
  let src: ref [i64; 4] = bs_get(s, 2);
  let dst: ref [i64; 4] = nd;
  let cells = (len + 7) / 8; let i = 0; while i < cells { dst[i] = src[i]; i = i + 1; }
  let oldpages = ((cap + 4095) / 4096) * 4096;
  syscall(11, bs_get(s, 2), oldpages, 0, 0, 0, 0);
  bs_set(s, 1, ncap); bs_set(s, 2, nd);
}
fn bs_str_push_byte(s: i64, b: i64) {
  bs_str_grow_if_needed(s);
  let len = bs_get(s, 0);
  let cell = len / 8; let off = len - cell * 8;
  let d: ref [i64; 4] = bs_get(s, 2);
  let pow = bs_pow256(off);
  let w = d[cell];
  let cur = (w / pow) % 256;
  let nw = w - cur * pow + b * pow;
  d[cell] = nw;
  bs_set(s, 0, len + 1);
}
fn bs_str_char_count(s: i64) -> i64 {
  let n = bs_str_byte_len(s); let i = 0; let cnt = 0;
  while i < n {
    let b = bs_str_get_byte(s, i);
    if b < 128 { cnt = cnt + 1; } else { if b >= 192 { cnt = cnt + 1; } }
    i = i + 1;
  }
  return cnt;
}
fn bs_str_append(a: i64, b: i64) {
  let n = bs_str_byte_len(b); let i = 0;
  while i < n { bs_str_push_byte(a, bs_str_get_byte(b, i)); i = i + 1; }
}
fn bs_str_eq(a: i64, b: i64) -> i64 {
  let na = bs_str_byte_len(a); let nb = bs_str_byte_len(b);
  if na != nb { return 0; }
  let i = 0;
  while i < na { if bs_str_get_byte(a, i) != bs_str_get_byte(b, i) { return 0; } i = i + 1; }
  return 1;
}
// lexicographic byte compare: -1 if a<b, 0 if equal, 1 if a>b
fn bs_str_cmp(a: i64, b: i64) -> i64 {
  let na = bs_str_byte_len(a); let nb = bs_str_byte_len(b);
  let n = na; if nb < n { n = nb; }
  let i = 0;
  while i < n {
    let ca = bs_str_get_byte(a, i); let cb = bs_str_get_byte(b, i);
    if ca < cb { return 0 - 1; }
    if ca > cb { return 1; }
    i = i + 1;
  }
  if na < nb { return 0 - 1; }
  if na > nb { return 1; }
  return 0;
}

// ---------- tag-dispatched surface (works for both Vec and String) ----------
fn bs_len(o: i64) -> i64 {
  if bs_tag(o) == BS_STR() { return bs_str_char_count(o); }
  return bs_vec_len(o);
}
fn bs_append(a: i64, b: i64) { if bs_tag(a) == BS_STR() { bs_str_append(a, b); } }
fn bs_eq(a: i64, b: i64) -> i64 { if bs_tag(a) == BS_STR() { return bs_str_eq(a, b); } return 0; }
fn bs_push(o: i64, x: i64) {
  if bs_tag(o) == BS_STR() { bs_str_push_byte(o, x); return; }
  bs_vec_push(o, x);
}

// =====================================================================================
// Multi-domain heaps — "a different GC strategy per heap", compiled into the binary.
//
// The hosted Nodule (`nodule::Domain { heap, policy }`) gives each domain its OWN heap +
// policy and dispatches collect() on that policy. This is the SAME model, in-language, for the
// AOT image: each domain `id` gets a disjoint mmap region and its own control block, and
// `bs_dom_collect(dom)` dispatches on `dom`'s policy. Because domains never share a region, a
// domain's collector can never scan (and mis-reclaim) another domain's objects — the cross-heap
// "误回收 / 悬垂" hazard simply cannot arise; sharing happens only by copy or by pinning a root.
//
// Policy ids: 0 = mark-sweep (tracing), 1 = refcount (non-tracing: reclaim on rc==0).
//
// Domain control block layout (one 4 KiB page each, at DOM_CTL + id*4096):
//   d[0]=policy  d[1]=bump base  d[2]=bump cursor  d[3]=bump end
//   d[4]=live    d[5]=total     d[6]=root count   d[7]=freed
//   d[16..]=root stack (explicit roots this domain registers)
//   d[512..]=object address range lo/hi (lo at 512, hi at 513)
// Domain object regions: DOM_OBJ + id*DOM_REGION (DOM_REGION = 1 MiB), fixed & disjoint.
// =====================================================================================

fn DOM_CTL() -> i64 { return 704643072; }      // 0x2A000000: control-block page area
fn DOM_OBJ() -> i64 { return 721420288; }      // 0x2B000000: object regions
fn DOM_REGION() -> i64 { return 1048576; }     // 1 MiB per domain
fn DOM_MAX() -> i64 { return 8; }              // up to 8 domains

fn bs_dom_ctl(id: i64) -> i64 { return DOM_CTL() + id * 4096; }
fn bs_dom_lo(id: i64) -> i64 { return DOM_OBJ() + id * DOM_REGION(); }
fn bs_dom_hi(id: i64) -> i64 { return bs_dom_lo(id) + DOM_REGION(); }

/// Spawn domain `id` with `policy` (0=mark-sweep, 1=refcount). Maps fresh pages for its control
/// block and its disjoint object region, then initialises the bump pointer + root count.
fn bs_dom_spawn(id: i64, policy: i64) -> i64 {
  if id < 0 { return -1; }
  if id >= DOM_MAX() { return -1; }
  let ctl = bs_dom_ctl(id);
  syscall(9, ctl, 4096, 3, 50, -1, 0);
  let lo = bs_dom_lo(id);
  syscall(9, lo, DOM_REGION(), 3, 50, -1, 0);
  let d: ref [i64; 520] = ctl;
  d[0] = policy; d[1] = lo; d[2] = lo; d[3] = bs_dom_hi(id);
  d[4] = 0; d[5] = 0; d[6] = 0; d[7] = 0;
  d[8] = lo; d[9] = bs_dom_hi(id);
  return id;
}

fn bs_dom_policy(id: i64) -> i64 { let d: ref [i64; 520] = bs_dom_ctl(id); return d[0]; }
fn bs_dom_live(id: i64) -> i64 { let d: ref [i64; 520] = bs_dom_ctl(id); return d[4]; }
fn bs_dom_total(id: i64) -> i64 { let d: ref [i64; 520] = bs_dom_ctl(id); return d[5]; }
fn bs_dom_freed(id: i64) -> i64 { let d: ref [i64; 520] = bs_dom_ctl(id); return d[7]; }

fn bs_dom_root_push(id: i64, v: i64) {
  let d: ref [i64; 520] = bs_dom_ctl(id);
  let n = d[6]; d[16 + n] = v; d[6] = n + 1;
}
fn bs_dom_root_pop(id: i64) {
  let d: ref [i64; 520] = bs_dom_ctl(id);
  if d[6] > 0 { d[6] = d[6] - 1; }
}

/// Allocate `tag`/`payload_words` in domain `id`. Objects use the SAME header the single-domain
/// heap uses: word[0]=next, word[1]=header(mark|tag<<4), word[2]=size(words), word[3..]=payload.
/// (Next/mark are used only by the mark-sweep policy; refcount domains reuse word[0] as the rc.)
fn bs_dom_alloc(id: i64, tag: i64, payload_words: i64) -> i64 {
  let d: ref [i64; 520] = bs_dom_ctl(id);
  let words = payload_words + 3;
  let bytes = words * 8;
  let addr = d[2];
  if addr + bytes > d[3] { return 0; }
  d[2] = addr + bytes;
  let h: ref [i64; 4] = addr;
  // word0 is the rc for refcount domains (start at 1) and the next-pointer for mark-sweep (0).
  if d[0] == 1 { h[0] = 1; } else { h[0] = 0; }
  h[1] = tag * 16; h[2] = words;
  d[4] = d[4] + 1; d[5] = d[5] + 1;
  return addr;
}

fn bs_dom_get(id: i64, obj: i64, i: i64) -> i64 { let h: ref [i64; 4] = obj + 24; return h[i]; }
fn bs_dom_set(id: i64, obj: i64, i: i64, v: i64) { let h: ref [i64; 4] = obj + 24; h[i] = v; }

// ---- mark-sweep collection for ONE domain (its own region only) ----
fn bs_dom_mark(dlo: i64, dhi: i64, obj: i64) {
  if obj <= 0 { return; }
  if obj < dlo { return; }
  if obj >= dhi { return; }
  let h: ref [i64; 4] = obj + 8;
  if h[0] % 2 == 1 { return; }          // already marked
  h[0] = h[0] + 1;                       // set mark bit
  let sz: ref [i64; 4] = obj + 16;
  let words = sz[0];
  let i = 3;
  while i < words { bs_dom_mark(dlo, dhi, bs_dom_get(0, obj, i - 3)); i = i + 1; }
}

fn bs_dom_collect_ms(id: i64) -> i64 {
  let d: ref [i64; 520] = bs_dom_ctl(id);
  let dlo = d[8]; let dhi = d[9];
  // mark from roots
  let i = 0;
  while i < d[6] { bs_dom_mark(dlo, dhi, d[16 + i]); i = i + 1; }
  // sweep: linear scan of the bump region; unmarked live objects are reclaimed.
  // (Bump-only domain: we walk the allocated span and rebuild the live set by clearing marks.
  //  True space reclamation needs a free-list/compaction; unlinking keeps counts consistent,
  //  exactly like the single-domain bs_collect_roots.)
  let live = 0; let freed = 0;
  let p = d[1];
  while p < d[2] {
    let h: ref [i64; 4] = p + 8;   // header word: mark|tag<<4
    let sz: ref [i64; 4] = p + 16;
    let words = sz[0];
    if words <= 0 { p = d[2]; } else {
      if h[0] % 2 == 1 { h[0] = h[0] - 1; live = live + 1; }
      else { freed = freed + 1; }
      p = p + words * 8;
    }
  }
  d[4] = live; d[7] = d[7] + freed;
  return freed;
}

// ---- refcount collection for ONE domain (non-tracing) ----
// In a refcount domain word[0] holds the live-reference count. `bs_dom_retain/release` adjust it;
// release to 0 frees immediately — NO scan of any heap, so it can never touch another domain.
fn bs_dom_retain(id: i64, obj: i64) {
  if obj <= 0 { return; }
  let h: ref [i64; 4] = obj;
  h[0] = h[0] + 1;
}
fn bs_dom_release(id: i64, obj: i64) {
  if obj <= 0 { return; }
  let h: ref [i64; 4] = obj;
  if h[0] == 0 { return; }          // already freed: a second release is a no-op
  h[0] = h[0] - 1;
  if h[0] == 0 {
    let d: ref [i64; 520] = bs_dom_ctl(id);
    d[4] = d[4] - 1; d[7] = d[7] + 1;
  }
}

/// Dispatch collection on the domain's policy — the in-language mirror of `Domain::collect`.
/// Returns the number of objects reclaimed (mark-sweep) or 0 (refcount, which reclaims eagerly).
fn bs_dom_collect(id: i64) -> i64 {
  let p = bs_dom_policy(id);
  if p == 1 { return 0; }            // refcount: nothing to sweep
  return bs_dom_collect_ms(id);      // 0 (default) / any tracing policy: mark-sweep
}
"#;

#[derive(Clone, Debug, PartialEq)]
enum Tk {
    Word(String), // identifier or keyword
    Int(i64),
    Op(String),  // multi/single-char operator or punctuation
    Str(String), // string literal (kept verbatim; boundary-only in Flint today)
}

fn tokenize(src: &str) -> Result<Vec<Tk>, String> {
    let b = src.as_bytes();
    let mut i = 0;
    let mut out = Vec::new();
    const OPS: &[&str] = &["==", "!=", "<=", ">=", ":=", "->", "<<", ">>", "+", "-", "*", "/", "%",
                           "<", ">", "=", "(", ")", "{", "}", "[", "]", ";", ",", ":", "&", "^", ".", "|"];
    while i < b.len() {
        let c = b[i];
        if c == b'\n' { out.push(Tk::Op(";".into())); i += 1; continue; }
        if c.is_ascii_whitespace() { i += 1; continue; }
        if c == b'/' && i + 1 < b.len() && b[i + 1] == b'/' { while i < b.len() && b[i] != b'\n' { i += 1; } continue; }
        if c.is_ascii_digit() {
            let s = i; while i < b.len() && b[i].is_ascii_digit() { i += 1; }
            out.push(Tk::Int(core::str::from_utf8(&b[s..i]).unwrap().parse().map_err(|_| "lang0004: bad int".to_string())?));
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let s = i; while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') { i += 1; }
            out.push(Tk::Word(core::str::from_utf8(&b[s..i]).unwrap().to_string()));
            continue;
        }
        if c == b'"' {
            let s = i; i += 1;
            while i < b.len() && b[i] != b'"' { if b[i] == b'\\' { i += 1; } i += 1; }
            i += 1;
            out.push(Tk::Str(core::str::from_utf8(&b[s..i]).unwrap().to_string()));
            continue;
        }
        let mut matched = None;
        for op in OPS { if b[i..].starts_with(op.as_bytes()) { matched = Some(*op); break; } }
        if let Some(op) = matched { out.push(Tk::Op(op.to_string())); i += op.len(); continue; }
        return Err(alloc::format!("lang0004: unexpected byte 0x{:02x}", c));
    }
    Ok(out)
}

fn is_word(t: &Tk, w: &str) -> bool { matches!(t, Tk::Word(s) if s == w) }

/// Render tokens back to Flint source with minimal, correct spacing.
fn render(toks: &[Tk]) -> String {
    let mut out = String::new();
    let mut prev: Option<&Tk> = None;
    for t in toks {
        let s = match t {
            Tk::Word(s) => s.clone(),
            Tk::Int(v) => alloc::format!("{}", v),
            Tk::Str(s) => s.clone(),
            Tk::Op(s) => s.clone(),
        };
        if let Some(p) = prev {
            let pword = matches!(p, Tk::Word(_) | Tk::Int(_) | Tk::Str(_));
            let tword = matches!(t, Tk::Word(_) | Tk::Int(_) | Tk::Str(_));
            // space between two word-ish tokens; also after `,` and around binary ops
            let pop_after_comma = matches!(p, Tk::Op(o) if o == ",");
            if (pword && tword) || pop_after_comma { out.push(' '); }
        }
        out.push_str(&s);
        prev = Some(t);
    }
    out
}

/// Lower Basalt tokens to Flint tokens.
fn lower(toks: &[Tk]) -> Result<Vec<Tk>, String> { lower_mode(toks, false) }
/// `ssa_mode`: keep `recv.method(args)` intact so the shared SSA frontend (lang0005) can lower
/// method calls itself (it knows string/list methods). Otherwise rewrite to tag-dispatched runtime
/// helpers (bs_len/bs_vec_get/...) for the Flint backend.
fn lower_mode(toks: &[Tk], ssa_mode: bool) -> Result<Vec<Tk>, String> {
    let mut out: Vec<Tk> = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        // func -> fn
        if is_word(&toks[i], "func") { out.push(Tk::Word("fn".into())); i += 1; continue; }
        // var x = ...  -> let x = ...
        if is_word(&toks[i], "var") {
            out.push(Tk::Word("let".into())); i += 1; continue;
        }
        // x := E  -> let x = E  (only when the token before 'x' starts a statement:
        // we conservatively require the following shape Ident ':=' )
        if let (Tk::Word(name), Tk::Op(op)) = (&toks[i], toks.get(i + 1).unwrap_or(&Tk::Op(String::new()))) {
            if op == ":=" {
                out.push(Tk::Word("let".into()));
                out.push(Tk::Word(name.clone()));
                out.push(Tk::Op("=".into()));
                i += 2;
                continue;
            }
        }
        // `go f()` -> `rt_go(faddr_of(f));`  (spawn a fiber; no args in v0)
        if is_word(&toks[i], "go") {
            // go Ident ( ) -> rt_go(faddr_of(Ident))
            if let (Tk::Word(fname), Some(Tk::Op(p))) = (toks.get(i + 1).unwrap_or(&Tk::Op(String::new())).clone(), toks.get(i + 2)) {
                if p == "(" {
                    out.push(Tk::Word("rt_go".into()));
                    out.push(Tk::Op("(".into()));
                    out.push(Tk::Word("faddr_of".into()));
                    out.push(Tk::Op("(".into()));
                    out.push(Tk::Word(fname));
                    out.push(Tk::Op(")".into()));
                    out.push(Tk::Op(")".into()));
                    out.push(Tk::Op(";".into()));
                    // skip: go Ident ( )  => i+4
                    let mut j = i + 3;
                    if matches!(toks.get(j), Some(Tk::Op(o)) if o == ")") { j += 1; }
                    i = j;
                    continue;
                }
            }
            // fall through if not the expected shape
        }
        // `vec(cap)` -> `bs_vec_new(cap)` ; `str(cap)` -> `bs_str_new(cap)`
        if is_word(&toks[i], "vec") {
            if matches!(toks.get(i + 1), Some(Tk::Op(o)) if o == "(") {
                out.push(Tk::Word("bs_vec_new".into()));
                i += 1;
                continue;
            }
        }
        if is_word(&toks[i], "str") {
            if matches!(toks.get(i + 1), Some(Tk::Op(o)) if o == "(") {
                out.push(Tk::Word("bs_str_new".into()));
                i += 1;
                continue;
            }
        }
        // method-call lowering: `recv . name ( args )` -> `name(recv, args)` (Flint backend only;
        // in SSA mode lang0005 lowers methods directly so lists/strings keep their element type).
        if !ssa_mode {
        // handles Vec/String methods on the managed heap: push/len/get/set/sum.
        if let Tk::Word(m) = &toks[i] {
            if matches!(toks.get(i + 1), Some(Tk::Op(o)) if o == ".") {
                let method = match toks.get(i + 2) { Some(Tk::Word(w)) => w.clone(), _ => String::new() };
                if matches!(toks.get(i + 3), Some(Tk::Op(o)) if o == "(") {
                    let recv = m.clone();                    // receiver variable
                    // Methods dispatch on the receiver's tag where names overlap
                    // (Vec and String both have len/push/eq), else direct.
                    let (rt_name, has_recv_arg) = match method.as_str() {
                        "push" => ("bs_push", true),      // tag-dispatched (vec|str)
                        "len"  => ("bs_len", true),        // tag-dispatched
                        "eq"   => ("bs_eq", true),         // tag-dispatched
                        "cmp"  => ("bs_str_cmp", true),    // string lexicographic compare
                        "append" => ("bs_append", true),   // string append
                        "get"  => ("bs_vec_get", true),
                        "set"  => ("bs_vec_set", true),
                        "sum"  => ("bs_vec_sum", true),
                        "bytes" => ("bs_str_byte_len", true),
                        _ => ("", false),
                    };
                    if has_recv_arg {
                        out.push(Tk::Word(rt_name.into()));
                        out.push(Tk::Op("(".into()));
                        out.push(Tk::Word(recv));
                        // copy args up to the matching ')'
                        let mut j = i + 4;
                        if !matches!(toks.get(j), Some(Tk::Op(o)) if o == ")") {
                            out.push(Tk::Op(",".into()));
                        }
                        while j < toks.len() {
                            if matches!(toks.get(j), Some(Tk::Op(o)) if o == ")") { break; }
                            out.push(toks[j].clone()); j += 1;
                        }
                        out.push(Tk::Op(")".into()));
                        i = if matches!(toks.get(j), Some(Tk::Op(o)) if o == ")") { j + 1 } else { j };
                        continue;
                    }
                }
            }
        }
        } // end if !ssa_mode
        // for init; cond; post { body }  ->  { init ; while cond { body; post } }
        if is_word(&toks[i], "for") {
            i = lower_for(toks, i, &mut out, ssa_mode)?;
            continue;
        }
        out.push(toks[i].clone());
        i += 1;
    }
    Ok(out)
}

/// Consume a C-style for at `toks[for_idx]` and emit the equivalent while form.
/// Returns the index just past the for body's closing brace.
fn lower_for(toks: &[Tk], for_idx: usize, out: &mut Vec<Tk>, ssa_mode: bool) -> Result<usize, String> {
    let mut i = for_idx + 1;
    // collect header segments split on top-level ';' until '{'
    let mut segs: Vec<Vec<Tk>> = alloc::vec![Vec::new()];
    let mut depth = 0i32;
    while i < toks.len() {
        match &toks[i] {
            Tk::Op(o) if o == "{" && depth == 0 => { i += 1; break; }
            Tk::Op(o) if o == ";" && depth == 0 => { segs.push(Vec::new()); }
            t => { segs.last_mut().unwrap().push(t.clone()); }
        }
        if let Tk::Op(o) = &toks[i] { if o == "(" || o == "[" { depth += 1; } if o == ")" || o == "]" { depth -= 1; } }
        i += 1;
    }
    // `for x in list { .. }` (for-each): pass the whole construct through for lang0005 to lower.
    if segs.len() == 1 {
        let is_foreach = matches!(segs[0].get(0), Some(Tk::Word(_))) && matches!(segs[0].get(1), Some(Tk::Word(w)) if w == "in");
        if is_foreach {
            // copy `for` .. closing `}` verbatim
            let mut j = for_idx;
            // find the '{' then its matching '}'
            while j < toks.len() && !matches!(toks.get(j), Some(Tk::Op(o)) if o == "{") { out.push(toks[j].clone()); j += 1; }
            if j < toks.len() { out.push(toks[j].clone()); j += 1; } // '{'
            let mut d = 1i32;
            while j < toks.len() {
                match &toks[j] { Tk::Op(o) if o == "{" => d += 1, Tk::Op(o) if o == "}" => { d -= 1; if d == 0 { out.push(toks[j].clone()); j += 1; break; } }, _ => {} }
                if d > 0 { out.push(toks[j].clone()); }
                j += 1;
            }
            return Ok(j);
        }
    }
    if segs.len() != 3 { return Err("lang0004: for-header must be `init; cond; post`".into()); }
    // body tokens: from i (after '{') to matching '}'
    let body_start = i;
    let mut d = 1i32;
    while i < toks.len() {
        if let Tk::Op(o) = &toks[i] {
            if o == "{" { d += 1; }
            if o == "}" { d -= 1; if d == 0 { break; } }
        }
        i += 1;
    }
    let body_end = i; // at matching '}'
    let after = i + 1;

    // emit: <init> ; while cond { <body with continue -> post;continue> post }
    // (Flint has no bare block statement, so we inline the init before the loop;
    //  the loop variable stays in function scope, which is fine for v0.)
    out.extend(lower_mode(&segs[0], ssa_mode)?);
    out.push(Tk::Op(";".into()));
    out.push(Tk::Word("while".into()));
    out.extend(segs[1].clone());
    out.push(Tk::Op("{".into()));
    // Rewrite `continue` that belongs to THIS loop into `post ; continue`, so the
    // increment (post) still runs (otherwise the while-loop spins forever). Continues
    // inside a NESTED for/while are left alone (they target the inner loop).
    let body = lower_mode(&toks[body_start..body_end], ssa_mode)?;   // recursively lower nested for/:= etc.
    let body: &[Tk] = &body;
    let post = lower_mode(&segs[2], ssa_mode)?;
    let mut loop_depth = 0i32;      // nested for/while count
    let mut brace = 0i32;
    let mut k = 0usize;
    while k < body.len() {
        match &body[k] {
            Tk::Word(w) if w == "for" || w == "while" => { loop_depth += 1; }
            Tk::Op(o) if o == "{" => { brace += 1; }
            Tk::Op(o) if o == "}" => { brace -= 1; if brace == 0 && loop_depth > 0 { /* exiting nested loop's body? approximate */ } }
            Tk::Word(w) if w == "continue" && loop_depth == 0 => {
                out.extend(post.iter().cloned());
                out.push(Tk::Op(";".into()));
                out.push(Tk::Word("continue".into()));
                k += 1;
                continue;
            }
            _ => {}
        }
        out.push(body[k].clone());
        k += 1;
    }
    out.push(Tk::Op(";".into()));                 // separate body from post
    out.extend(post.iter().cloned());
    out.push(Tk::Op("}".into()));
    Ok(after)
}

/// Collapse redundant `;` introduced by newline handling: remove `;` right after
/// `{`, before `}`, `;` before `else`/`while`(loop header), collapse `;;`, and
/// drop `;` after a `)` that opens a block-less construct is left alone.
fn clean_semis(toks: Vec<Tk>) -> Vec<Tk> {
    let mut out: Vec<Tk> = Vec::new();
    for t in toks {
        if let Tk::Op(o) = &t {
            if o == ";" {
                // skip if previous is '{', ';', ';' or an operator needing continuation
                if let Some(prev) = out.last() {
                    match prev {
                        Tk::Op(p) if p == "{" || p == ";" => continue,
                        Tk::Word(w) if w == "else" || w == "while" || w == "for" || w == "if" => continue,
                        _ => {}
                    }
                } else { continue; }
            }
            if o == "}" {
                // drop a trailing ';' before '}'
                if let Some(Tk::Op(p)) = out.last() { if p == ";" { out.pop(); } }
            }
        }
        out.push(t);
    }
    out
}

/// Insert `;` statement separators where Flint requires them, since Basalt's
/// brace-and-newline rules are looser. Heuristic: before `}` if the prior token
/// ends a statement; and before a statement keyword/`let` when the prior token
/// also ends a statement (prevents `let a=0 let b=0`).
fn normalize_semis(toks: Vec<Tk>) -> Vec<Tk> {
    let ends_stmt = |t: &Tk| match t {
        Tk::Word(_) | Tk::Int(_) | Tk::Str(_) => true,
        Tk::Op(o) => o == ")" || o == "]" || o == "}",
    };
    let starts_stmt = |t: &Tk| matches!(t, Tk::Word(w) if w != "else" && w != "while");
    let mut out: Vec<Tk> = Vec::new();
    // Track struct field-list braces: inside a `struct {...}` body, statements are
    // `field: type,` — no `;` before the closing `}`.
    let mut struct_pending = false;   // saw `struct`, awaiting its '{'
    let mut struct_depth = 0i32;      // >0 while inside a struct's field braces
    for (idx, t) in toks.iter().cloned().enumerate() {
        if matches!(&t, Tk::Word(w) if w == "struct") { struct_pending = true; }
        if let Tk::Op(o) = &t {
            if o == "{" {
                if struct_pending { struct_depth += 1; struct_pending = false; }
            } else if o == "}" {
                let in_struct = struct_depth > 0;
                if in_struct { struct_depth -= 1; }
                // Terminate the statement right before '}' — EXCEPT in a struct field list.
                if !in_struct {
                    if let Some(prev) = out.last() { if ends_stmt(prev) { out.push(Tk::Op(";".into())); } }
                } else {
                    // drop a stray trailing ',' before the struct's closing '}'
                    if let Some(Tk::Op(p)) = out.last() { if p == "," { out.pop(); } }
                }
            }
        }
        if starts_stmt(&t) {
            if let Some(prev) = out.last() {
                // only add ';' if previous ends a statement AND is not an operator/block
                if ends_stmt(prev) && !matches!(prev, Tk::Word(w) if w == "let" || w == "return" || w == "else") {
                    let need = match (&t, prev) {
                        (Tk::Word(w2), _) if ["while","return","if","let","for","break","continue","defer"].contains(&w2.as_str()) => true,
                        _ => false,
                    };
                    if need { out.push(Tk::Op(";".into())); }
                }
            }
        }
        out.push(t);
        let _ = idx;
    }
    // drop ';' that directly follows a '}' (Flint: no trailing ';' after a block)
    let mut cleaned: Vec<Tk> = Vec::new();
    for t in out {
        if let Tk::Op(o) = &t {
            if o == ";" {
                if let Some(Tk::Op(p)) = cleaned.last() { if p == "}" { continue; } }
            }
        }
        cleaned.push(t);
    }
    cleaned
}

/// Full Basalt -> Flint lowering including the runtime prelude.
/// Expand Basalt string literals into zero-arg builder functions. Each literal
/// `"abc"` becomes a call to a generated `fn __bslitN() -> i64` that builds a managed
/// string (bs_str_new + one bs_str_push_byte per byte) and returns its handle. This gives
/// real `"literal"` support in Basalt on top of the managed string runtime.
fn expand_string_literals(toks: &[Tk]) -> Result<Vec<Tk>, String> {
    let mut defs: Vec<Tk> = Vec::new();   // prepended fn definitions
    let mut out: Vec<Tk> = Vec::new();
    let mut n = 0usize;
    for t in toks {
        if let Tk::Str(raw) = t {
            // strip surrounding quotes; process simple backslash escapes
            let inner = raw.trim_matches('"');
            let bytes = unescape_bytes(inner);
            let fname = alloc::format!("__bslit{}", n); n += 1;
            // fn __bslitN() -> i64 { let s = bs_str_new(cap); bs_str_push_byte(s,b); ...; return s; }
            let mut f: Vec<Tk> = Vec::new();
            fn w(f: &mut Vec<Tk>, x: &str) { f.push(Tk::Word(x.into())); }
            fn o(f: &mut Vec<Tk>, x: &str) { f.push(Tk::Op(x.into())); }
            w(&mut f, "fn"); w(&mut f, &fname); o(&mut f, "("); o(&mut f, ")"); o(&mut f, "->"); w(&mut f, "i64"); o(&mut f, "{");
            w(&mut f, "let"); w(&mut f, "__s"); o(&mut f, "="); w(&mut f, "bs_str_new"); o(&mut f, "("); f.push(Tk::Int((bytes.len() as i64) + 1)); o(&mut f, ")"); o(&mut f, ";");
            for b in &bytes { w(&mut f, "bs_str_push_byte"); o(&mut f, "("); w(&mut f, "__s"); o(&mut f, ","); f.push(Tk::Int(*b as i64)); o(&mut f, ")"); o(&mut f, ";"); }
            w(&mut f, "return"); w(&mut f, "__s"); o(&mut f, ";"); o(&mut f, "}");
            defs.extend(f);
            // replace the literal token with a call __bslitN()
            out.push(Tk::Word(fname));
            out.push(Tk::Op("(".into()));
            out.push(Tk::Op(")".into()));
            continue;
        }
        out.push(t.clone());
    }
    if defs.is_empty() { return Ok(out); }
    let mut result = defs;
    result.extend(out);
    Ok(result)
}

fn unescape_bytes(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            let c = b[i + 1];
            out.push(match c { b'n' => b'\n', b't' => b'\t', b'r' => b'\r', b'0' => 0, other => other });
            i += 2;
        } else { out.push(b[i]); i += 1; }
    }
    out
}

/// Expand Basalt `const NAME = EXPR` and `enum Name { A, B, C }` into Flint constant
/// functions `fn NAME() -> i64 { return EXPR; }` (and, for enums, `fn A() -> i64 { return k; }`
/// plus a `Name.CASE` -> `CASE()` rewrite). References to a constant/enum name in
/// expressions are rewritten to a zero-arg call.
///
/// Enum case values: a 0-based auto-increment, or `A = 5` explicit (continues from there).
/// `Name.CASE` and bare `CASE` both resolve to the constant fn.
fn expand_const_enum(toks: &[Tk]) -> Result<Vec<Tk>, String> {
    use alloc::collections::BTreeMap;
    use alloc::vec::Vec;
    // name -> the value-expression tokens (rendered later as a `fn name() -> i64 { return .. }`)
    let mut consts: BTreeMap<String, Vec<Tk>> = BTreeMap::new();
    // enum type name -> list of (case, value)
    let mut out_defs: Vec<(String, Vec<Tk>)> = Vec::new(); // (fn name, body tokens)
    let mut i = 0usize;
    // First pass: collect `const` and `enum`, produce their fn defs, skip their tokens.
    let mut body: Vec<Tk> = Vec::new();
    while i < toks.len() {
        // const NAME = EXPR   (EXPR ends at ';' or before a top-level 'func'/newline-as-';')
        if is_word(&toks[i], "const") {
            let name = match toks.get(i + 1) { Some(Tk::Word(n)) => n.clone(), _ => return Err("const: expected name".into()) };
            // skip optional type: `const N int = ...` not supported; expect '='
            let mut j = i + 2;
            if matches!(toks.get(j), Some(Tk::Op(o)) if o == "=") { j += 1; } else { return Err("const: expected '='".into()); }
            let mut expr: Vec<Tk> = Vec::new();
            while j < toks.len() && !matches!(toks.get(j), Some(Tk::Op(o)) if o == ";") { expr.push(toks[j].clone()); j += 1; }
            if matches!(toks.get(j), Some(Tk::Op(o)) if o == ";") { j += 1; }
            consts.insert(name.clone(), expr.clone());
            out_defs.push((name, expr));
            i = j;
            continue;
        }
        // enum Name { A, B = 3, C }
        if is_word(&toks[i], "enum") {
            let _type = match toks.get(i + 1) { Some(Tk::Word(n)) => n.clone(), _ => return Err("enum: expected name".into()) };
            let mut j = i + 2;
            if !matches!(toks.get(j), Some(Tk::Op(o)) if o == "{") { return Err("enum: expected '{'".into()); }
            j += 1;
            let mut next_val: i64 = 0;
            while j < toks.len() && !matches!(toks.get(j), Some(Tk::Op(o)) if o == "}") {
                let case = match toks.get(j) { Some(Tk::Word(c)) => c.clone(), _ => return Err("enum: expected case name".into()) };
                j += 1;
                let val = if matches!(toks.get(j), Some(Tk::Op(o)) if o == "=") {
                    j += 1;
                    let v = match toks.get(j) { Some(Tk::Int(n)) => *n, _ => return Err("enum: case value must be an integer".into()) };
                    j += 1; v
                } else { next_val };
                next_val = val + 1;
                consts.insert(case.clone(), alloc::vec![Tk::Int(val)]);
                out_defs.push((case, alloc::vec![Tk::Int(val)]));
                if matches!(toks.get(j), Some(Tk::Op(o)) if o == ",") { j += 1; }
            }
            j += 1; // '}'
            if matches!(toks.get(j), Some(Tk::Op(o)) if o == ";") { j += 1; }
            i = j;
            continue;
        }
        body.push(toks[i].clone());
        i += 1;
    }
    // Second pass: rewrite references. `Type.CASE` -> `CASE()` ; bare `NAME` (a known const)
    // -> `NAME()` (unless already followed by '(' or preceded by 'fn'/'let'/'func').
    let mut rewritten: Vec<Tk> = Vec::new();
    let mut k = 0usize;
    while k < body.len() {
        // Type.CASE pattern
        if let (Tk::Word(a), Some(Tk::Op(dot)), Some(Tk::Word(c))) = (&body[k], body.get(k + 1), body.get(k + 2)) {
            if dot == "." && consts.contains_key(c) {
                rewritten.push(Tk::Word(c.clone()));
                rewritten.push(Tk::Op("(".into()));
                rewritten.push(Tk::Op(")".into()));
                k += 3;
                continue;
            }
            let _ = a;
        }
        if let Tk::Word(w) = &body[k] {
            // Rewrite known constant names to calls, unless it's a declaration target
            // (preceded by fn/func/let/var) or already a call NAME(.
            let prev_decl = matches!(rewritten.last(), Some(Tk::Word(p)) if p == "fn" || p == "func" || p == "let" || p == "var");
            let already_call = matches!(body.get(k + 1), Some(Tk::Op(o)) if o == "(");
            if consts.contains_key(w) && !prev_decl && !already_call {
                // don't rewrite when defining: `fn NAME(` handled by prev_decl? 'fn' then NAME.
                rewritten.push(Tk::Word(w.clone()));
                rewritten.push(Tk::Op("(".into()));
                rewritten.push(Tk::Op(")".into()));
                k += 1;
                continue;
            }
        }
        rewritten.push(body[k].clone());
        k += 1;
    }
    // Prepend the constant fn definitions: `fn NAME() -> i64 { return EXPR ; }`
    let mut result: Vec<Tk> = Vec::new();
    for (name, expr) in out_defs {
        result.push(Tk::Word("fn".into()));
        result.push(Tk::Word(name));
        result.push(Tk::Op("(".into())); result.push(Tk::Op(")".into()));
        result.push(Tk::Op("->".into()));
        result.push(Tk::Word("i64".into()));
        result.push(Tk::Op("{".into()));
        result.push(Tk::Word("return".into()));
        result.extend(expr);
        result.push(Tk::Op(";".into()));
        result.push(Tk::Op("}".into()));
    }
    result.extend(rewritten);
    Ok(result)
}

pub fn to_flint(src: &str) -> Result<String, String> {
    let toks = tokenize(src)?;
    let toks = expand_const_enum(&toks)?;
    let toks = expand_string_literals(&toks)?;
    let lowered = normalize_semis(clean_semis(lower(&toks)?));
    let mut out = String::new();
    out.push_str(RUNTIME_PRELUDE);
    out.push_str(MANAGED_RT);
    out.push('\n');
    out.push_str(&render(&lowered));
    if !out.ends_with('\n') { out.push('\n'); }
    Ok(out)
}

/// The **go-like language is Basalt**: this is its IR-tier frontend. It lowers Basalt
/// source into the shared mini-IR (dropping `-> T` return annotations, which the untyped
/// IR has no notion of) and compiles it straight to the canonical SSA `ssa::Program` — so a Basalt program
/// runs on the SAME EarthVm JIT/interpreter as every other family language. Constructs the
/// IR can't yet express (structs/refs/arrays/vec/str) are routed to the Flint backend
/// (`--gorn`) by the caller when this returns `Err`.
/// Build the language-independent ABI surface for **Gorn** (the Go-like core language). Gorn lowers
/// to Flint source, so we parse that and reuse the shared surface builder — giving Gorn the same ABI
/// descriptor (version / @size / by-value / ownership) as the other core languages. A function named
/// `export_*` is exported (the prefix is stripped in the ABI name, e.g. `export_add` -> `add`).
pub fn abi_surface(src: &str) -> Result<crate::library::AbiSurface, String> {
    let faleth = to_flint(src)?;
    let prog = crate::frontend::parse(&faleth)?;
    // Start from any `export fn`s that survived lowering, then add the `export_*` convention.
    let mut surface = crate::library::surface_from_flint(&prog);
    for f in &prog.funcs {
        let Some(name) = f.name.strip_prefix("export_") else { continue };
        if surface.exports.iter().any(|e| e.name == name) { continue; }
        let mut params = alloc::vec::Vec::new();
        let mut refs = alloc::vec::Vec::new();
        for (pn, pt) in &f.params {
            let is_ref = pt.trim().starts_with("ref ");
            params.push((pn.clone(), crate::library::type_text_to_shared(pt, &surface.types).unwrap_or(crate::types::Type::I64)));
            refs.push(is_ref);
        }
        let ret = crate::library::type_text_to_shared(&f.ret_ty, &surface.types).unwrap_or(crate::types::Type::I64);
        let ret_ref = f.ret_ty.trim().starts_with("ref ");
        surface.exports.push(crate::library::AbiExport { name: name.to_string(), params, ret, param_refs: refs, ret_ref });
    }
    Ok(surface)
}

/// Gorn's canonical SSA entry point. There is ONE frontend (the full `lang0005::compile_gorn`,
/// which prepends the shared `CORE_STDLIB`), not a lossy "translate to the IR mini-language and
/// re-parse" path. The old two-path design dropped constructs the IR subset could not express
/// (e.g. `for k, v in`, multi-value returns) and rejected `vec`/`str` before reaching this point;
/// routing everything through `compile_gorn` removes that whole class of "works on --run but not
/// --gorn" inconsistency.
pub fn to_ssa(src: &str) -> Result<crate::ssa::Program, String> {
    crate::lang0005::compile_gorn(src)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn freestanding_rt_tags_match_family_table() {
        // The freestanding Basalt runtime (MANAGED_RT) must use the SAME object-tag numeric
        // values as the family's one tag table (`managed::tags`). This cross-check lives here
        // (not in the runtime crate) because MANAGED_RT is a Basalt frontend artifact.
        assert_eq!(crate::managed::tags::VEC, 0x56);
        assert_eq!(crate::managed::tags::STR, 0x53);
        assert!(MANAGED_RT.contains("return 86;"), "freestanding VEC tag matches tags::VEC (0x56)");
        assert!(MANAGED_RT.contains("return 83;"), "freestanding STR tag matches tags::STR (0x53)");
    }

    #[test]
    fn ir_subset_runs_on_shared_jit() {
        // A Basalt program in the IR subset lowers to the mini IR language and runs on
        // the shared int63 JIT/interpreter (not the Flint AOT path).
        // lang0004 lowers straight to SSA (go-like text -> lang0005); no stack IR.
        let ssa = to_ssa("func main() -> i64 { var s = 0 for i := 0; i < 5; i = i + 1 { s = s + i } print(s) return s }").unwrap();
        assert_eq!(crate::ssa::Interp::run_program(&ssa).unwrap(), alloc::vec!["10".to_string()]);
    }

    #[test]
    fn lowers_func_var_calls() {
        let f = to_flint("func add(a: i64, b: i64) -> i64 { return a + b }").unwrap();
        let compact: String = f.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(compact.contains("fnadd(a:i64,b:i64)->i64"), "got: {}", f);
        assert!(f.contains("return") && f.contains("a+b") || f.contains("a + b"));
        assert!(f.contains("rt_arena_new"));
        let v = to_flint("func main() -> i64 { var x = 3 return x }").unwrap();
        let cv: String = v.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(cv.contains("letx=3"), "got: {}", v);
    }

    #[test]
    fn lowers_short_decl() {
        let f = to_flint("func main() -> i64 { x := 5 return x }").unwrap();
        let cf: String = f.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(cf.contains("letx=5"), "got: {}", f);
    }

    #[test]
    fn lowers_c_style_for() {
        let f = to_flint("func main() -> i64 { var s = 0 for i := 0; i < 5; i = i + 1 { s = s + i } return s }").unwrap();
        let cf: String = f.chars().filter(|c| !c.is_whitespace()).collect();
        assert!(cf.contains("leti=0"), "got: {}", f);
        assert!(cf.contains("whilei<5"), "got: {}", f);
    }

    #[test]
    fn lowered_output_parses_as_flint() {
        let f = to_flint("func main() -> i64 { var s = 0 for i := 0; i < 5; i = i + 1 { s = s + i } return s }").unwrap();
        crate::frontend::parse(&f).expect("lowered Basalt must parse as Flint");
    }
}
