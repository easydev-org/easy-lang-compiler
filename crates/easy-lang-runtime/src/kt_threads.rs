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

/// A queued dispatch job (owned by the bounded worker pool): the job captures a prepared worker
/// interpreter plus its entry closure, so pool threads need no references back to the parent.
pub type PoolJob = alloc::boxed::Box<dyn FnOnce() + Send>;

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

/// Bounded worker-pool dispatch for Kotlin `Dispatchers.Default`/`IO` coroutines
/// (`B::KtDispatch`): instead of a fresh blocking OS thread per coroutine, the job joins a
/// shared pool of reusable host threads (work-stealing from per-worker deques; the pool grows
/// lazily under load and overflows to a temporary thread only when every worker is busy, so
/// nested `withContext(Dispatchers.Default)` can never deadlock).
#[cfg(not(target_arch = "wasm32"))]
pub fn spawn_dispatch(
    parent: &crate::Interp,
    prog: Arc<crate::Program>,
    fi: u16,
    caps: alloc::vec::Vec<SVal>,
) -> usize {
    let alive = Arc::new(AtomicBool::new(true));
    let slot = KtThreadSlot { handle: None, alive: alive.clone(), started: true, name: String::new(), is_virtual: false };
    let idx = parent.kt_threads.push(Some(slot));
    parent.worker_results.push(None);
    let mut it = crate::Interp::new_worker(parent, prog.clone(), String::from("DefaultDispatcher-worker-1"), 200_000_000);
    it.cur_prog = Some(&*prog as *const crate::Program);
    let results = parent.worker_results.clone();
    let alive2 = alive.clone();
    let job: PoolJob = alloc::boxed::Box::new(move || {
        let res = it.call_entry(&prog, fi, &caps).unwrap_or(SVal::Unit);
        results.set(idx, Some(res));
        if !it.output.is_empty() {
            if let Some(q) = &it.shared_out {
                for l in core::mem::take(&mut it.output) { q.push(l); }
            }
        }
        alive2.store(false, Ordering::SeqCst);
    });
    pool::submit(job);
    idx
}

/// Spawn a plain host OS thread running `job` (used for genuinely asynchronous I/O
/// completion such as `AsynchronousFileChannel` callbacks / future completion). Returns a slot
/// index in `kt_threads` whose liveness flag turns false when the job finishes.
#[cfg(not(target_arch = "wasm32"))]
pub fn spawn_async_job(parent: &crate::Interp, job: alloc::boxed::Box<dyn FnOnce() + Send>) -> usize {
    let alive = Arc::new(AtomicBool::new(true));
    let slot = KtThreadSlot { handle: None, alive: alive.clone(), started: true, name: String::new(), is_virtual: false };
    let idx = parent.kt_threads.push(Some(slot));
    parent.worker_results.push(None);
    let alive2 = alive.clone();
    let _ = std::thread::Builder::new().name(String::from("easy-async-io")).spawn(move || {
        job();
        alive2.store(false, Ordering::SeqCst);
    });
    idx
}

#[cfg(target_arch = "wasm32")]
pub fn spawn_async_job(parent: &crate::Interp, job: alloc::boxed::Box<dyn FnOnce() + Send>) -> usize {
    job();
    let slot = KtThreadSlot { alive: Arc::new(AtomicBool::new(false)), started: true, name: String::new(), is_virtual: false };
    parent.kt_threads.push(Some(slot))
}

/// Run a closure on a fresh host OS thread with its own worker interpreter (sharing the parent's
/// heaps and output queue). Used for asynchronous callback dispatch (`AsynchronousFileChannel`
/// `CompletionHandler.completed(result, attachment)`), so the callback genuinely executes on a
/// separate OS thread rather than the calling thread. Returns the thread slot index.
#[cfg(not(target_arch = "wasm32"))]
pub fn spawn_closure_job(
    parent: &crate::Interp,
    prog: Arc<crate::Program>,
    fi: u16,
    caps: alloc::vec::Vec<SVal>,
    args: alloc::vec::Vec<SVal>,
    name: String,
) -> usize {
    let alive = Arc::new(AtomicBool::new(true));
    let slot = KtThreadSlot { handle: None, alive: alive.clone(), started: true, name: name.clone(), is_virtual: false };
    let idx = parent.kt_threads.push(Some(slot));
    parent.worker_results.push(None);
    let mut it = crate::Interp::new_worker(parent, prog.clone(), name, 200_000_000);
    it.cur_prog = Some(&*prog as *const crate::Program);
    let alive2 = alive.clone();
    let _ = std::thread::Builder::new().name(String::from("easy-async-cb")).spawn(move || {
        let mut full = caps;
        full.extend(args);
        let _ = it.call_entry(&prog, fi, &full);
        if !it.output.is_empty() {
            if let Some(q) = &it.shared_out {
                for l in core::mem::take(&mut it.output) { q.push(l); }
            }
        }
        alive2.store(false, Ordering::SeqCst);
    });
    idx
}

#[cfg(target_arch = "wasm32")]
pub fn spawn_closure_job(
    parent: &crate::Interp,
    _prog: Arc<crate::Program>,
    _fi: u16,
    _caps: alloc::vec::Vec<SVal>,
    _args: alloc::vec::Vec<SVal>,
    name: String,
) -> usize {
    let slot = KtThreadSlot { alive: Arc::new(AtomicBool::new(false)), started: true, name, is_virtual: false };
    parent.kt_threads.push(Some(slot))
}

/// The closure index + captured values of a callable `SVal` (closure/thunk value or named
/// function string), as used to dispatch async callbacks.
pub fn closure_parts(prog: &crate::Program, clo: &SVal) -> Option<(u16, alloc::vec::Vec<SVal>)> {
    match clo {
        SVal::Clo(fi, caps) | SVal::Thunk(fi, caps) => Some((*fi, caps.clone())),
        SVal::Str(name) => prog.funcs.iter().position(|g| g.name == *name).map(|i| (i as u16, alloc::vec::Vec::new())),
        _ => None,
    }
}

/// Submit a prepared job to the shared bounded work-stealing pool (used by the delayed
/// continuation timer for `Kotlin delay` on a worker dispatcher).
#[cfg(not(target_arch = "wasm32"))]
pub fn submit_pool_job(job: PoolJob) {
    pool::submit(job);
}

#[cfg(target_arch = "wasm32")]
pub fn submit_pool_job(_job: PoolJob) {}

/// Wait `ms` on a timer OS thread, then submit `job` to the shared worker pool (non-blocking
/// delayed continuation resumption for coroutine `delay` on worker dispatchers).
#[cfg(not(target_arch = "wasm32"))]
pub fn spawn_delay_timer(ms: i64, job: PoolJob) {
    let _ = std::thread::Builder::new().name(String::from("easy-delay-timer")).spawn(move || {
        crate::arena::sleep_ms(ms);
        pool::submit(job);
    });
}

#[cfg(target_arch = "wasm32")]
pub fn spawn_delay_timer(_ms: i64, _job: PoolJob) {}

#[cfg(target_arch = "wasm32")]
pub fn spawn_dispatch(
    parent: &crate::Interp,
    _prog: Arc<crate::Program>,
    _fi: u16,
    _caps: alloc::vec::Vec<SVal>,
) -> usize {
    let slot = KtThreadSlot { alive: Arc::new(AtomicBool::new(false)), started: true, name: String::new(), is_virtual: false };
    parent.kt_threads.push(Some(slot))
}

/// The shared bounded worker pool: per-worker local job deques (submitters pick the shortest,
/// idle workers steal from the back of other queues). Workers are spawned lazily up to the pool
/// limit; a job arriving while every worker is busy spills to a temporary thread. Lock order:
/// the pool growth lock is held only while registering a worker; queues are locked separately
/// and stealing uses a non-blocking `try_lock` on the pool.
#[cfg(not(target_arch = "wasm32"))]
mod pool {
    extern crate std;
    use alloc::collections::VecDeque;
    use alloc::string::String;
    use alloc::sync::Arc;
    use alloc::vec::Vec;
    use core::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Condvar, Mutex, OnceLock};

    use super::PoolJob;

    struct Worker {
        queue: Arc<Mutex<VecDeque<PoolJob>>>,
        cv: Arc<Condvar>,
        busy: Arc<AtomicUsize>,
    }

    impl Clone for Worker {
        fn clone(&self) -> Self {
            Worker { queue: self.queue.clone(), cv: self.cv.clone(), busy: self.busy.clone() }
        }
    }

    struct Pool {
        inner: Mutex<Inner>,
    }

    struct Inner {
        workers: Vec<Worker>,
        next: usize,
        limit: usize,
    }

    static POOL: OnceLock<Arc<Pool>> = OnceLock::new();

    fn max_workers() -> usize {
        match std::thread::available_parallelism() {
            Ok(n) => (n.get() * 2).clamp(4, 16),
            Err(_) => 8,
        }
    }

    fn worker_loop(queue: Arc<Mutex<VecDeque<PoolJob>>>, cv: Arc<Condvar>, busy: Arc<AtomicUsize>, me: usize) {
        loop {
            let own = queue.lock().unwrap().pop_front();
            if let Some(j) = own {
                busy.fetch_add(1, Ordering::SeqCst);
                j();
                busy.fetch_sub(1, Ordering::SeqCst);
                continue;
            }
            // Work stealing: try the back of peers' queues without blocking on the pool lock.
            let stolen = POOL.get().and_then(|pool| {
                let g = pool.inner.try_lock().ok()?;
                let n = g.workers.len();
                let mut got = None;
                for k in 1..n {
                    let idx = (me + k) % n;
                    if let Ok(mut other) = g.workers[idx].queue.try_lock() {
                        if let Some(j) = other.pop_back() { got = Some(j); break; }
                    }
                }
                got
            });
            if let Some(j) = stolen {
                busy.fetch_add(1, Ordering::SeqCst);
                j();
                busy.fetch_sub(1, Ordering::SeqCst);
                continue;
            }
            let q = queue.lock().unwrap();
            let (q, _) = cv.wait_timeout(q, std::time::Duration::from_millis(20)).unwrap();
            drop(q);
        }
    }

    fn make_worker(me: usize) -> Worker {
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let cv = Arc::new(Condvar::new());
        let busy = Arc::new(AtomicUsize::new(0));
        let (q2, cv2, busy2) = (queue.clone(), cv.clone(), busy.clone());
        // Deeply nested coroutine chains (e.g. 64 chained suspensions in a pool job) recurse
        // through the interpreter; give pool workers a generous stack so they cannot overflow.
        let _ = std::thread::Builder::new().name(String::from("easy-dispatch-pool")).stack_size(32 * 1024 * 1024).spawn(move || {
            worker_loop(q2, cv2, busy2, me);
        });
        Worker { queue, cv, busy }
    }

    pub fn submit(job: PoolJob) {
        let pool = POOL.get_or_init(|| Arc::new(Pool {
            inner: Mutex::new(Inner { workers: Vec::new(), next: 0, limit: max_workers() }),
        }));
        // Under the lock: grow lazily if all workers are busy (bounded by `limit`), and snapshot
        // the worker handles. Queues are never locked while holding the inner lock.
        let grow: Option<(usize, Worker)> = {
            let mut g = pool.inner.lock().unwrap();
            let all_busy = g.workers.iter().all(|w| w.busy.load(Ordering::SeqCst) > 0);
            let pending: usize = g.workers.iter().map(|w| w.queue.try_lock().map(|q| q.len()).unwrap_or(1)).sum();
            if g.workers.is_empty() || (all_busy && pending == 0 && g.workers.len() < g.limit) {
                let idx = g.workers.len();
                let w = make_worker(idx);
                g.workers.push(w.clone());
                Some((idx, w))
            } else { None }
        };
        if let Some((idx, w)) = grow {
            w.queue.lock().unwrap().push_back(job);
            w.cv.notify_all();
            let mut g = pool.inner.lock().unwrap();
            g.next = idx + 1;
            return;
        }
        let (workers, start) = {
            let g = pool.inner.lock().unwrap();
            (g.workers.clone(), g.next)
        };
        let n = workers.len();
        let mut best = start % n;
        let mut best_len = usize::MAX;
        for k in 0..n {
            let idx = (start + k) % n;
            let len = workers[idx].queue.lock().unwrap().len();
            if len < best_len { best_len = len; best = idx; }
        }
        let all_busy = workers.iter().all(|w| w.busy.load(Ordering::SeqCst) > 0);
        if all_busy && best_len == 0 {
            // Saturated: spill to a temporary OS thread so nested dispatchers cannot deadlock.
            let _ = std::thread::Builder::new().name(String::from("easy-dispatch-overflow")).stack_size(32 * 1024 * 1024).spawn(move || job());
            return;
        }
        workers[best].queue.lock().unwrap().push_back(job);
        workers[best].cv.notify_all();
        let mut g = pool.inner.lock().unwrap();
        g.next = best + 1;
    }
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
