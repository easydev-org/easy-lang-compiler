//! Real host OS threads for Kotlin `kotlin.concurrent.thread { ... }` (komo).
//!
//! Each spawned thread runs its own interpreter (`Interp::new_worker`) over the shared identity
//! heaps (`cells`/`objs`), so captured boxes (mutable locals), `AtomicInteger`, `synchronized`
//! monitors and printed output are shared with the parent while registers/frames stay private.
//! `join()` blocks on the OS thread handle; `isAlive` reports the worker's liveness flag.
use alloc::string::String;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, Ordering};
use crate::SVal;

#[cfg(not(target_arch = "wasm32"))]
extern crate std;

#[cfg(not(target_arch = "wasm32"))]
pub struct KtThreadSlot {
    pub handle: Option<std::thread::JoinHandle<()>>,
    pub alive: Arc<AtomicBool>,
    pub started: bool,
    pub name: String,
    pub is_virtual: bool,
}

#[cfg(target_arch = "wasm32")]
pub struct KtThreadSlot {
    pub alive: Arc<AtomicBool>,
    pub started: bool,
    pub name: String,
    pub is_virtual: bool,
}

/// Call the interpreter closure `(fi, caps)` on a fresh host OS thread sharing the parent's heaps.
/// Returns the slot index in `kt_threads`. When `start` is false the thread is created lazily on
/// the first `start`/`join`.
#[cfg(not(target_arch = "wasm32"))]
pub fn spawn(
    parent: &crate::Interp,
    prog: Arc<crate::Program>,
    fi: u16,
    caps: alloc::vec::Vec<SVal>,
    name: String,
    start: bool,
) -> usize {
    spawn_kind(parent, prog, fi, caps, name, start, false)
}

/// Like `spawn`, with an explicit flag marking the thread as a Java virtual thread (jamo
/// `Thread.ofVirtual()` / `Thread.startVirtualThread`). Virtual threads still run on real host
/// OS threads; the flag only affects `Thread.isVirtual()` and the logical thread name (unnamed
/// virtual threads keep the empty-name semantics of JDK 21+).
#[cfg(not(target_arch = "wasm32"))]
pub fn spawn_kind(
    parent: &crate::Interp,
    prog: Arc<crate::Program>,
    fi: u16,
    caps: alloc::vec::Vec<SVal>,
    name: String,
    start: bool,
    is_virtual: bool,
) -> usize {
    let alive = Arc::new(AtomicBool::new(false));
    let logical = name.clone();
    let os_name = if name.is_empty() {
        alloc::format!("{}-{}", if is_virtual { "vthread" } else { "Thread" }, parent.kt_threads.len())
    } else { name };
    let slot = KtThreadSlot { handle: None, alive: alive.clone(), started: false, name: logical, is_virtual };
    let idx = parent.kt_threads.push(Some(slot));
    parent.worker_results.push(None);
    if start {
        start_thread(parent, prog, idx, fi, caps, os_name);
    } else {
        // Register the body; the OS thread is spawned on the first `start()`/`join()`.
        start_gated(parent, prog, idx, fi, caps, os_name, alive);
    }
    idx
}

#[cfg(target_arch = "wasm32")]
pub fn spawn_kind(
    parent: &crate::Interp,
    _prog: Arc<crate::Program>,
    _fi: u16,
    _caps: alloc::vec::Vec<SVal>,
    name: String,
    _start: bool,
    is_virtual: bool,
) -> usize {
    let slot = KtThreadSlot { alive: Arc::new(AtomicBool::new(false)), started: false, name, is_virtual };
    parent.kt_threads.push(Some(slot))
}

#[cfg(target_arch = "wasm32")]
pub fn spawn(
    parent: &crate::Interp,
    _prog: Arc<crate::Program>,
    _fi: u16,
    _caps: alloc::vec::Vec<SVal>,
    name: String,
    _start: bool,
) -> usize {
    let slot = KtThreadSlot { alive: Arc::new(AtomicBool::new(false)), started: false, name, is_virtual: false };
    parent.kt_threads.push(Some(slot))
}

/// Pending bodies for threads created with `start = false`.
#[cfg(not(target_arch = "wasm32"))]
pub fn start_pending(parent: &crate::Interp, prog: Arc<crate::Program>, idx: usize) {
    let (fi, caps) = match parent.pending_threads.borrow_mut().remove(&idx) { Some(x) => x, None => return };
    let (name, is_virtual) = parent.kt_threads.read(|v| v.get(idx).and_then(|s| s.as_ref()).map(|s| (s.name.clone(), s.is_virtual))).unwrap_or((String::new(), false));
    let os_name = if name.is_empty() { alloc::format!("{}-{}", if is_virtual { "vthread" } else { "Thread" }, idx) } else { name };
    start_thread(parent, prog, idx, fi, caps, os_name);
}

#[cfg(target_arch = "wasm32")]
pub fn start_pending(_parent: &crate::Interp, _prog: Arc<crate::Program>, _idx: usize) {}

#[cfg(not(target_arch = "wasm32"))]
fn start_gated(
    parent: &crate::Interp,
    prog: Arc<crate::Program>,
    idx: usize,
    fi: u16,
    caps: alloc::vec::Vec<SVal>,
    name: String,
    alive: Arc<AtomicBool>,
) {
    // Register the body; the OS thread is spawned on the first `start()`/`join()`.
    let _ = (prog, name, alive);
    parent.pending_threads.borrow_mut().insert(idx, (fi, caps));
}

#[cfg(not(target_arch = "wasm32"))]
fn start_thread(
    parent: &crate::Interp,
    prog: Arc<crate::Program>,
    idx: usize,
    fi: u16,
    caps: alloc::vec::Vec<SVal>,
    name: String,
) {
    let alive = match parent.kt_threads.read(|v| v.get(idx).and_then(|s| s.as_ref()).map(|s| s.alive.clone())) {
        Some(a) => a,
        None => return,
    };
    let (logical, is_virtual) = parent.kt_threads.read(|v| v.get(idx).and_then(|s| s.as_ref()).map(|s| (s.name.clone(), s.is_virtual))).unwrap_or((name.clone(), false));
    let mut it = crate::Interp::new_worker(parent, prog.clone(), logical, 200_000_000);
    it.thread_is_virtual = is_virtual;
    it.cur_prog = Some(&*prog as *const crate::Program);
    alive.store(true, Ordering::SeqCst);
    let alive2 = alive.clone();
    let results = parent.worker_results.clone();
    let handle = std::thread::Builder::new().name(name.clone()).spawn(move || {
        let res = it.call_entry(&prog, fi, &caps).unwrap_or(SVal::Unit);
        results.set(idx, Some(res));
        // Flush this thread's shared output lines into the shared queue.
        if !it.output.is_empty() {
            if let Some(q) = &it.shared_out {
                for l in core::mem::take(&mut it.output) { q.push(l); }
            }
        }
        alive2.store(false, Ordering::SeqCst);
    }).ok();
    parent.kt_threads.update(idx, |slot| {
        if let Some(s) = slot { s.handle = handle; s.started = true; }
    });
}

/// Block until thread `idx` has finished (joining its OS handle).
#[cfg(not(target_arch = "wasm32"))]
pub fn join(parent: &crate::Interp, idx: usize) {
    // A pending (not-yet-started) thread is started by join, matching Kotlin's `thread(start=false)`.
    if let Some(prog) = parent.worker_prog.clone() { start_pending(parent, prog, idx); }
    let handle = parent.kt_threads.update(idx, |slot| {
        slot.as_mut().and_then(|s| s.handle.take())
    }).flatten();
    if let Some(h) = handle { let _ = h.join(); }
}

#[cfg(target_arch = "wasm32")]
pub fn join(_parent: &crate::Interp, _idx: usize) {}

pub fn is_alive(parent: &crate::Interp, idx: usize) -> bool {
    parent.kt_threads.read(|v| v.get(idx).and_then(|s| s.as_ref()).map(|s| s.alive.load(Ordering::SeqCst)).unwrap_or(false))
}
