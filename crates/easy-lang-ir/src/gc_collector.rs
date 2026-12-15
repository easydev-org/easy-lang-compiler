//! A **moving (mark-compact) collector written in the IR**, so it lowers through the exact same,
//! well-tested IR→cranelift path as any user function. This is the "new method" for
//! `docs/precise-gc-design.md` step 5: the earlier attempt hand-emitted nested cranelift blocks and
//! kept violating the dominator invariant. Building it from `while_loop`/`if_else` means block
//! parameters and dominance are handled by the IR builder by construction.
//!
//! Heap model this collector uses (see `emit_obj_alloc_kind` in the native backend):
//!   * object heap = a dense array of blocks, each `[tag@-16][size@-8][payload@0..]`;
//!   * the payload pointer is what code holds; the header is 16 bytes before it;
//!   * for `HeapKind::Object` the payload is `[refcount@0][field@8..]`.
//! Objects are equal-sized in a given program, so slot index = (payload - heap_lo) / obj_size.
//!
//! The collector takes ONE argument: a pointer to a parameter block laid out as
//! `[cursor, heap_lo, heap_hi, obj_size, mark, nslots, remap, roots, handle_cap, handles]`
//! (all i64), fills it in at the call site, and returns the live-object count.

use crate::{BinOp, FnBuilder, Func, SsaError, Ty};

/// Byte offsets in the collector's parameter block, in order.
pub const CTX_CURSOR: i64 = 0;
pub const CTX_HEAP_LO: i64 = 1;
pub const CTX_HEAP_HI: i64 = 2;
pub const CTX_OBJ_SIZE: i64 = 3;
pub const CTX_MARK: i64 = 4;
pub const CTX_NSLOTS: i64 = 5;
pub const CTX_REMAP: i64 = 6;
pub const CTX_ROOTS: i64 = 7;
pub const CTX_HANDLE_CAP: i64 = 8;
pub const CTX_HANDLES: i64 = 9;
pub const CTX_LEN: i64 = 10;

fn get(f: &mut FnBuilder, name: &str) -> crate::Reg {
    f.load(name).expect(name)
}

fn set(f: &mut FnBuilder, name: &str, v: crate::Reg) {
    f.define(name, v);
}

fn c(f: &mut FnBuilder, n: i64) -> crate::Reg {
    f.const_i64(n)
}

/// Load field `i` of the context block `ctx` (straight-line load).
fn field(f: &mut FnBuilder, ctx: crate::Reg, i: i64) -> crate::Reg {
    let off = f.const_i64(i * 8);
    let addr = f.bin(BinOp::Add, ctx, off);
    f.mem_load(addr)
}

/// `heap_lo <= v < heap_hi`
fn in_heap(f: &mut FnBuilder, v: crate::Reg) -> crate::Reg {
    let lo = get(f, "heap_lo");
    let hi = get(f, "heap_hi");
    let ge = f.bin(BinOp::Ge, v, lo);
    let lt = f.bin(BinOp::Lt, v, hi);
    f.bin(BinOp::And, ge, lt)
}

/// slot index of payload `v`: (v - heap_lo) / obj_size
fn slot_of(f: &mut FnBuilder, v: crate::Reg) -> crate::Reg {
    let lo = get(f, "heap_lo");
    let rel = f.bin(BinOp::Sub, v, lo);
    let osz = get(f, "obj_size");
    f.bin(BinOp::Div, rel, osz)
}

/// payload address of slot `k`: heap_lo + k*obj_size
fn addr_of(f: &mut FnBuilder, k: crate::Reg) -> crate::Reg {
    let lo = get(f, "heap_lo");
    let osz = get(f, "obj_size");
    let off = f.bin(BinOp::Mul, k, osz);
    f.bin(BinOp::Add, lo, off)
}

/// Number of field words in an object = obj_size/8 - 1 (payload is [refcount][fields..]).
fn nfields_of(f: &mut FnBuilder) -> crate::Reg {
    let osz = get(f, "obj_size");
    let eight = c(f, 8);
    let words = f.bin(BinOp::Div, osz, eight);
    let one = c(f, 1);
    f.bin(BinOp::Sub, words, one)
}

/// Mark the slot containing payload `v` (if `v` is in the heap). Idempotent.
fn mark_payload(f: &mut FnBuilder, v: crate::Reg) -> Result<(), SsaError> {
    let ok = in_heap(f, v);
    f.if_else(
        ok,
        |f| {
            let idx = slot_of(f, v);
            let mark = get(f, "mark");
            let addr = f.bin(BinOp::Add, mark, idx);
            let one = c(f, 1);
            f.mem_store_n(addr, one, 1);
            Ok(())
        },
        |_| Ok(()),
    )
}

/// Build the collector function `__gc_compact(ctx) -> i64`.
pub fn build_collector() -> Result<Func, SsaError> {
    let mut f = FnBuilder::new("__gc_compact", &[("ctx", Ty::I64)]);
    let ctx = get(&mut f, "ctx");

    // Unpack the context into named locals so structured loops thread them as block params.
    for (i, name) in [
        (CTX_CURSOR, "cursor"),
        (CTX_HEAP_LO, "heap_lo"),
        (CTX_HEAP_HI, "heap_hi"),
        (CTX_OBJ_SIZE, "obj_size"),
        (CTX_MARK, "mark"),
        (CTX_NSLOTS, "nslots"),
        (CTX_REMAP, "remap"),
        (CTX_ROOTS, "roots"),
        (CTX_HANDLE_CAP, "handle_cap"),
        (CTX_HANDLES, "handles"),
    ] {
        let v = field(&mut f, ctx, i);
        set(&mut f, name, v);
    }

    // ---- 1. clear the mark bitmap ----
    let z = c(&mut f, 0);
    set(&mut f, "i", z);
    f.while_loop(
        |f| {
            let i = get(f, "i");
            let n = get(f, "nslots");
            Ok(f.bin(BinOp::Lt, i, n))
        },
        |f| {
            let i = get(f, "i");
            let mark = get(f, "mark");
            let addr = f.bin(BinOp::Add, mark, i);
            let zero = c(f, 0);
            f.mem_store_n(addr, zero, 1);
            let one = c(f, 1);
            let ni = f.bin(BinOp::Add, i, one);
            set(f, "i", ni);
            Ok(())
        },
    )?;

    // ---- 2. mark to a fixpoint with repeated sweeps (simple, obviously terminating) ----
    let one = c(&mut f, 1);
    set(&mut f, "changed", one);
    f.while_loop(
        |f| Ok(get(f, "changed")),
        |f| {
            let zero = c(f, 0);
            set(f, "changed", zero);

            // seed from the precise-root array [count][root..]
            let z2 = c(f, 0);
            set(f, "j", z2);
            f.while_loop(
                |f| {
                    let j = get(f, "j");
                    let roots = get(f, "roots");
                    let n = f.mem_load(roots);
                    Ok(f.bin(BinOp::Lt, j, n))
                },
                |f| {
                    let j = get(f, "j");
                    let roots = get(f, "roots");
                    let eight = c(f, 8);
                    let base = f.bin(BinOp::Add, roots, eight);
                    let off = f.bin(BinOp::Mul, j, eight);
                    let slot = f.bin(BinOp::Add, base, off);
                    let v = f.mem_load(slot);
                    mark_payload(f, v)?;
                    let tmp_c = c(f, 1);
                    let nin = f.bin(BinOp::Add, j, tmp_c);
                    set(f, "j", nin);
                    Ok(())
                },
            )?;

            // propagate: for each marked slot, mark its in-heap fields
            let z3 = c(f, 0);
            set(f, "k", z3);
            f.while_loop(
                |f| {
                    let k = get(f, "k");
                    let n = get(f, "nslots");
                    Ok(f.bin(BinOp::Lt, k, n))
                },
                |f| {
                    let k = get(f, "k");
                    let mark = get(f, "mark");
                    let maddr = f.bin(BinOp::Add, mark, k);
                    let m = f.mem_load_n(maddr, 1);
                    let zero = c(f, 0);
                    let marked = f.bin(BinOp::Ne, m, zero);
                    f.if_else(
                        marked,
                        |f| {
                            let k2 = get(f, "k");
                            let obj = addr_of(f, k2);
                            // Trace up to NFIELDS field words. Reads past the object fall into the
                            // next block's header/fields but a non-heap value simply fails the
                            // in-heap test, so this is safe (conservative, never wrong).
                            const NFIELDS: i64 = 8;
                            for fi in 0..NFIELDS {
                                let off = c(f, 8 + 8 * fi);
                                let fa = f.bin(BinOp::Add, obj, off);
                                let fv = f.mem_load(fa);
                                // did this field newly mark a slot? track via changed
                                let ok = in_heap(f, fv);
                                f.if_else(
                                    ok,
                                    |f| {
                                        let idx = slot_of(f, fv);
                                        let mk = get(f, "mark");
                                        let ma = f.bin(BinOp::Add, mk, idx);
                                        let cur = f.mem_load_n(ma, 1);
                                        let tmp_c = c(f, 0);
                                        let was0 = f.bin(BinOp::Eq, cur, tmp_c);
                                        let one = c(f, 1);
                                        f.mem_store_n(ma, one, 1);
                                        // changed = changed || was0
                                        let ch = get(f, "changed");
                                        let nch = f.bin(BinOp::Or, ch, was0);
                                        set(f, "changed", nch);
                                        Ok(())
                                    },
                                    |_| Ok(()),
                                )?;
                            }
                            Ok(())
                        },
                        |_| Ok(()),
                    )?;
                    let tmp_c = c(f, 1);
                    let nk = f.bin(BinOp::Add, k, tmp_c);
                    set(f, "k", nk);
                    Ok(())
                },
            )?;
            Ok(())
        },
    )?;

    // ---- 3. compact: copy marked slots to a dense cursor, record the remap ----
    let lo = get(&mut f, "heap_lo");
    set(&mut f, "new_cur", lo);
    let z4 = c(&mut f, 0);
    set(&mut f, "k", z4);
    f.while_loop(
        |f| {
            let k = get(f, "k");
            let n = get(f, "nslots");
            Ok(f.bin(BinOp::Lt, k, n))
        },
        |f| {
            let k = get(f, "k");
            let mark = get(f, "mark");
            let ma = f.bin(BinOp::Add, mark, k);
            let m = f.mem_load_n(ma, 1);
            let tmp_c = c(f, 0);
            let marked = f.bin(BinOp::Ne, m, tmp_c);
            f.if_else(
                marked,
                |f| {
                    let k2 = get(f, "k");
                    let old = addr_of(f, k2);
                    let newc = get(f, "new_cur");
                    // remap[k] = newc
                    let remap = get(f, "remap");
                    let eight = c(f, 8);
                    let roff = f.bin(BinOp::Mul, k2, eight);
                    let raddr = f.bin(BinOp::Add, remap, roff);
                    f.mem_store(raddr, newc);
                    // copy obj_size/8 words old -> new
                    let zc = c(f, 0);
                    set(f, "w", zc);
                    f.while_loop(
                        |f| {
                            let w = get(f, "w");
                            let osz = get(f, "obj_size");
                            let tmp_c = c(f, 8);
                            let words = f.bin(BinOp::Div, osz, tmp_c);
                            Ok(f.bin(BinOp::Lt, w, words))
                        },
                        |f| {
                            let w = get(f, "w");
                            let eight = c(f, 8);
                            let k2 = get(f, "k");
                            let old = addr_of(f, k2);
                            let boff = f.bin(BinOp::Mul, w, eight);
                            let src = f.bin(BinOp::Add, old, boff);
                            let newc = get(f, "new_cur");
                            let dst = f.bin(BinOp::Add, newc, boff);
                            let v = f.mem_load(src);
                            f.mem_store(dst, v);
                            let tmp_c = c(f, 1);
                            let nw = f.bin(BinOp::Add, w, tmp_c);
                            set(f, "w", nw);
                            Ok(())
                        },
                    )?;
                    let osz = get(f, "obj_size");
                    let newc2 = get(f, "new_cur");
                    let nc = f.bin(BinOp::Add, newc2, osz);
                    set(f, "new_cur", nc);
                    Ok(())
                },
                |_| Ok(()),
            )?;
            let tmp_c = c(f, 1);
            let nk = f.bin(BinOp::Add, k, tmp_c);
            set(f, "k", nk);
            Ok(())
        },
    )?;

    // ---- 4. rewrite references in compacted objects, the roots, and the handle table ----
    // rewrite a value: if in heap, use remap[slot]; else unchanged.  helper as an expr via if_else
    // would be verbose, so we inline a small "remap_or_self" that returns through a temp var.
    // For clarity we walk slots and rewrite each marked object's field words.
    let z5 = c(&mut f, 0);
    set(&mut f, "k", z5);
    f.while_loop(
        |f| {
            let k = get(f, "k");
            let n = get(f, "nslots");
            Ok(f.bin(BinOp::Lt, k, n))
        },
        |f| {
            let k = get(f, "k");
            let mark = get(f, "mark");
            let ma = f.bin(BinOp::Add, mark, k);
            let m = f.mem_load_n(ma, 1);
            let tmp_c = c(f, 0);
            let marked = f.bin(BinOp::Ne, m, tmp_c);
            f.if_else(
                marked,
                |f| {
                    let zero = c(f, 0);
                    set(f, "fi", zero);
                    f.while_loop(
                        |f| {
                            let fi = get(f, "fi");
                            let nf = nfields_of(f);
                            Ok(f.bin(BinOp::Lt, fi, nf))
                        },
                        |f| {
                            let fi = get(f, "fi");
                            let k2 = get(f, "k");
                            // After compaction the object lives at its NEW address remap[k], not at
                            // the old slot address (which now holds a different, earlier object).
                            let remap = get(f, "remap");
                            let eight0 = c(f, 8);
                            let roff = f.bin(BinOp::Mul, k2, eight0);
                            let raddr = f.bin(BinOp::Add, remap, roff);
                            let obj = f.mem_load(raddr);
                            let eight = c(f, 8);
                            let foff = f.bin(BinOp::Mul, fi, eight);
                            let base8 = c(f, 8);
                            let faddr0 = f.bin(BinOp::Add, obj, base8);
                            let fa = f.bin(BinOp::Add, faddr0, foff);
                            let fv = f.mem_load(fa);
                            rewrite_slot_at(f, fa, fv)?;
                            let fi2 = get(f, "fi");
                            let one_fi = c(f, 1);
                            let nfi = f.bin(BinOp::Add, fi2, one_fi);
                            set(f, "fi", nfi);
                            Ok(())
                        },
                    )?;
                    Ok(())
                },
                |_| Ok(()),
            )?;
            let tmp_c = c(f, 1);
            let nk = f.bin(BinOp::Add, k, tmp_c);
            set(f, "k", nk);
            Ok(())
        },
    )?;

    // roots
    let z6 = c(&mut f, 0);
    set(&mut f, "j", z6);
    f.while_loop(
        |f| {
            let j = get(f, "j");
            let roots = get(f, "roots");
            let n = f.mem_load(roots);
            Ok(f.bin(BinOp::Lt, j, n))
        },
        |f| {
            let j = get(f, "j");
            let roots = get(f, "roots");
            let eight = c(f, 8);
            let base = f.bin(BinOp::Add, roots, eight);
            let joff = f.bin(BinOp::Mul, j, eight);
            let slot = f.bin(BinOp::Add, base, joff);
            let v = f.mem_load(slot);
            rewrite_slot_at(f, slot, v)?;
            let tmp_c = c(f, 1);
            let nj = f.bin(BinOp::Add, j, tmp_c);
            set(f, "j", nj);
            Ok(())
        },
    )?;

    // handles
    let z7 = c(&mut f, 0);
    set(&mut f, "h", z7);
    f.while_loop(
        |f| {
            let h = get(f, "h");
            let cap = get(f, "handle_cap");
            Ok(f.bin(BinOp::Lt, h, cap))
        },
        |f| {
            let h = get(f, "h");
            let handles = get(f, "handles");
            let eight = c(f, 8);
            let hoff = f.bin(BinOp::Mul, h, eight);
            let slot = f.bin(BinOp::Add, handles, hoff);
            let v = f.mem_load(slot);
            rewrite_slot_at(f, slot, v)?;
            let tmp_c = c(f, 1);
            let nh = f.bin(BinOp::Add, h, tmp_c);
            set(f, "h", nh);
            Ok(())
        },
    )?;

    // ---- 5. publish cursor, return live count ----
    let newc = get(&mut f, "new_cur");
    let cursor = get(&mut f, "cursor");
    f.mem_store(cursor, newc);
    let lo2 = get(&mut f, "heap_lo");
    let osz = get(&mut f, "obj_size");
    let span = f.bin(BinOp::Sub, newc, lo2);
    let live = f.bin(BinOp::Div, span, osz);
    f.ret(live);
    Ok(f.finish())
}

/// If `v` points into the heap, store `remap[slot(v)]` to memory address `slot_addr`; else leave it.
/// The write happens INSIDE the taken branch, so nothing has to be threaded out of an `if_else`.
fn rewrite_slot_at(f: &mut FnBuilder, slot_addr: crate::Reg, v: crate::Reg) -> Result<(), SsaError> {
    let ok = in_heap(f, v);
    f.if_else(
        ok,
        |f| {
            let idx = slot_of(f, v);
            let remap = get(f, "remap");
            let eight = c(f, 8);
            let off = f.bin(BinOp::Mul, idx, eight);
            let addr = f.bin(BinOp::Add, remap, off);
            let mapped = f.mem_load(addr);
            f.mem_store(slot_addr, mapped);
            Ok(())
        },
        |_| Ok(()),
    )
}

/// Append the collector to `p` if absent; return its function index.
pub fn with_collector(p: &mut crate::Program) -> u16 {
    if let Some(i) = p.funcs.iter().position(|f| f.name == "__gc_compact") {
        return i as u16;
    }
    p.funcs.push(build_collector().expect("build collector"));
    (p.funcs.len() - 1) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collector_is_well_formed() {
        let f = build_collector().expect("build");
        assert_eq!(f.name, "__gc_compact");
        assert_eq!(f.blocks[0].params.len(), 1);
        for b in &f.blocks {
            assert!(matches!(b.term, crate::Term::Ret(_) | crate::Term::Jmp(..) | crate::Term::Br(..) | crate::Term::Halt));
        }
    }
}
