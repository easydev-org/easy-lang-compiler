//! Thread-safe shared cell / object arenas and OS-thread support for the reference interpreter.
//!
//! The interpreter's identity heaps (`SVal::Cell(i)` cells and `SVal::Obj(i)` objects) can be
//! shared between host OS threads when a language spawns real threads that share captured boxes /
//! atomics / lists (Kotlin `kotlin.concurrent.thread { ... }`). Every individual access takes a
//! short spin lock, so the per-instruction interpreter code is unchanged while operations are
//! linearizable across threads. On wasm there are no threads; the lock is a plain uncontended
//! atomic.
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

#[inline]
fn spin_hint() {
    #[cfg(not(target_arch = "wasm32"))]
    {
        extern crate std;
        std::thread::yield_now();
    }
    #[cfg(target_arch = "wasm32")]
    {
        core::hint::spin_loop();
    }
}

struct Inner<T> {
    lock: AtomicBool,
    data: UnsafeCell<Vec<T>>,
}

unsafe impl<T: Send> Send for Inner<T> {}
unsafe impl<T: Send> Sync for Inner<T> {}

/// A mutex-protected `Vec<T>` with per-operation critical sections. `T` must be `Send`.
pub struct SharedVec<T> {
    inner: Arc<Inner<T>>,
}

impl<T> Clone for SharedVec<T> {
    fn clone(&self) -> Self { SharedVec { inner: self.inner.clone() } }
}

impl<T> SharedVec<T> {
    pub fn new(v: Vec<T>) -> Self {
        SharedVec { inner: Arc::new(Inner { lock: AtomicBool::new(false), data: UnsafeCell::new(v) }) }
    }
    #[inline]
    fn lock(&self) {
        while self.inner.lock.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
            while self.inner.lock.load(Ordering::Relaxed) { spin_hint(); }
        }
    }
    #[inline]
    fn unlock(&self) {
        self.inner.lock.store(false, Ordering::Release);
    }
    /// Run `f` with exclusive access to the backing vector (the whole vector is locked).
    pub fn with<R>(&self, f: impl FnOnce(&mut Vec<T>) -> R) -> R {
        self.lock();
        let r = f(unsafe { &mut *self.inner.data.get() });
        self.unlock();
        r
    }
    /// Run `f` with shared access to the backing vector.
    pub fn read<R>(&self, f: impl FnOnce(&Vec<T>) -> R) -> R {
        self.lock();
        let r = f(unsafe { &*self.inner.data.get() });
        self.unlock();
        r
    }
    pub fn len(&self) -> usize { self.read(|v| v.len()) }
    pub fn is_empty(&self) -> bool { self.len() == 0 }
    /// Push and return the new element's index.
    pub fn push(&self, x: T) -> usize {
        self.with(|v| { v.push(x); v.len() - 1 })
    }
    pub fn pop(&self) -> Option<T> { self.with(|v| v.pop()) }
    pub fn get(&self, i: usize) -> Option<T> where T: Clone { self.read(|v| v.get(i).cloned()) }
    pub fn set(&self, i: usize, x: T) {
        self.with(|v| { if i < v.len() { v[i] = x; } });
    }
    pub fn update<R>(&self, i: usize, f: impl FnOnce(&mut T) -> R) -> Option<R> {
        self.with(|v| v.get_mut(i).map(f))
    }
    pub fn snapshot(&self) -> Vec<T> where T: Clone { self.read(|v| v.clone()) }
    pub fn resize(&self, n: usize, fill: T) where T: Clone { self.with(|v| v.resize(n, fill)); }
    pub fn extend_from(&self, xs: Vec<T>) { self.with(|v| v.extend(xs)); }
    pub fn clear(&self) { self.with(|v| v.clear()); }
    pub fn get_cloned_or(&self, i: usize, d: T) -> T where T: Clone { self.read(|v| v.get(i).cloned().unwrap_or(d)) }
}

/// Output lines shared between the main interpreter and worker threads.
pub type SharedOut = SharedVec<alloc::string::String>;

// ---------------------------------------------------------------------------------------------
// Reentrant monitor table (Kotlin `synchronized(lock) { ... }` across real threads).
// ---------------------------------------------------------------------------------------------
#[cfg(not(target_arch = "wasm32"))]
mod mon_imp {
    extern crate std;
    use alloc::collections::BTreeMap;
    use alloc::sync::Arc;
    use std::sync::{Condvar, Mutex};

    struct MonState {
        owner: usize, // OS thread id of the current owner (0 = free)
        depth: usize,
    }
    struct Mon {
        state: Mutex<MonState>,
        cv: Condvar,
    }
    static TABLE: Mutex<BTreeMap<i64, Arc<Mon>>> = Mutex::new(BTreeMap::new());

    fn tid() -> usize {
        // A unique per-thread identifier (a per-thread sequence number, not a const address).
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
        std::thread_local! { static ID: usize = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed); }
        ID.with(|x| *x)
    }

    pub fn enter(key: i64) {
        let m = {
            let mut t = TABLE.lock().unwrap();
            t.entry(key).or_insert_with(|| Arc::new(Mon { state: Mutex::new(MonState { owner: 0, depth: 0 }), cv: Condvar::new() })).clone()
        };
        let me = tid();
        let mut st = m.state.lock().unwrap();
        while st.owner != 0 && st.owner != me {
            st = m.cv.wait(st).unwrap();
        }
        st.owner = me;
        st.depth += 1;
    }

    pub fn exit(key: i64) {
        let m = {
            let t = TABLE.lock().unwrap();
            t.get(&key).cloned()
        };
        if let Some(m) = m {
            let mut st = m.state.lock().unwrap();
            if st.depth > 0 { st.depth -= 1; }
            if st.depth == 0 {
                st.owner = 0;
                m.cv.notify_all();
            }
        }
    }

    pub fn sleep_ms(ms: i64) {
        if ms > 0 { std::thread::sleep(std::time::Duration::from_millis(ms as u64)); }
    }

    /// Block until `cond` is true (re-checked with a short sleep between polls).
    pub fn wait_until(cond: impl Fn() -> bool) {
        while !cond() { std::thread::sleep(std::time::Duration::from_micros(200)); }
    }
    /// Like `wait_until` but with a millisecond timeout; returns whether the condition held.
    pub fn wait_until_timeout(cond: impl Fn() -> bool, ms: u64) -> bool {
        let t0 = std::time::Instant::now();
        loop {
            if cond() { return true; }
            if t0.elapsed().as_millis() as u64 >= ms { return false; }
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
    }

    pub fn thread_name_default(id: usize) -> alloc::string::String {
        alloc::format!("Thread-{}", id)
    }
}

#[cfg(target_arch = "wasm32")]
mod mon_imp {
    pub fn enter(_key: i64) {}
    pub fn exit(_key: i64) {}
    pub fn sleep_ms(_ms: i64) {}
    pub fn wait_until(cond: impl Fn() -> bool) { let _ = cond; }
    pub fn wait_until_timeout(cond: impl Fn() -> bool, _ms: u64) -> bool { let _ = cond; true }
    pub fn thread_name_default(id: usize) -> alloc::string::String { alloc::format!("Thread-{}", id) }
}

pub use mon_imp::{enter as monitor_enter, exit as monitor_exit, sleep_ms, thread_name_default, wait_until, wait_until_timeout};
