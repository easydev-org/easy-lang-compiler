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
        waiters: usize,  // threads currently blocked in Object.wait
        notified: usize, // pending wakeups delivered by notify/notifyAll
    }
    struct Mon {
        state: Mutex<MonState>,
        cv: Condvar,
        wcv: Condvar, // wait-set condvar for Object.wait / notify / notifyAll
    }
    static TABLE: Mutex<BTreeMap<i64, Arc<Mon>>> = Mutex::new(BTreeMap::new());

    fn tid() -> usize {
        // A unique per-thread identifier (a per-thread sequence number, not a const address).
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
        std::thread_local! { static ID: usize = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed); }
        ID.with(|x| *x)
    }

    pub fn enter(key: i64) {
        let m = TABLE.lock().unwrap().entry(key).or_insert_with(|| Arc::new(Mon {
            state: Mutex::new(MonState { owner: 0, depth: 0, waiters: 0, notified: 0 }),
            cv: Condvar::new(), wcv: Condvar::new(),
        })).clone();
        let me = tid();
        let mut st = m.state.lock().unwrap();
        while st.owner != 0 && st.owner != me {
            st = m.cv.wait(st).unwrap();
        }
        st.owner = me;
        st.depth += 1;
    }

    pub fn exit(key: i64) {
        let m = TABLE.lock().unwrap().get(&key).cloned();
        if let Some(m) = m {
            let mut st = m.state.lock().unwrap();
            if st.depth > 0 { st.depth -= 1; }
            if st.depth == 0 {
                st.owner = 0;
                m.cv.notify_all();
            }
        }
    }

    fn mon_of(key: i64) -> Option<Arc<Mon>> {
        TABLE.lock().unwrap().get(&key).cloned()
    }

    /// `Object.wait()`: release the monitor completely, block in the wait set until notified,
    /// then re-acquire the monitor with the original recursion depth.
    pub fn wait(key: i64) {
        let Some(m) = mon_of(key) else { return };
        let me = tid();
        let mut st = m.state.lock().unwrap();
        if st.owner != me { return; }
        let saved_depth = st.depth;
        st.depth = 0;
        st.owner = 0;
        st.waiters += 1;
        m.cv.notify_all(); // let another thread enter the monitor
        while st.notified == 0 {
            st = m.wcv.wait(st).unwrap();
        }
        st.notified -= 1;
        st.waiters -= 1;
        while st.owner != 0 && st.owner != me {
            st = m.cv.wait(st).unwrap();
        }
        st.owner = me;
        st.depth = saved_depth;
    }

    /// `Object.wait(timeout_ms)`: like `wait` but returns after the timeout.
    pub fn wait_timeout(key: i64, ms: u64) {
        let Some(m) = mon_of(key) else { return };
        let me = tid();
        let mut st = m.state.lock().unwrap();
        if st.owner != me { return; }
        let saved_depth = st.depth;
        st.depth = 0;
        st.owner = 0;
        st.waiters += 1;
        m.cv.notify_all();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms);
        while st.notified == 0 {
            let now = std::time::Instant::now();
            if now >= deadline { break; }
            let (g, _) = m.wcv.wait_timeout(st, deadline - now).unwrap();
            st = g;
        }
        if st.notified > 0 { st.notified -= 1; }
        st.waiters -= 1;
        while st.owner != 0 && st.owner != me {
            st = m.cv.wait(st).unwrap();
        }
        st.owner = me;
        st.depth = saved_depth;
    }

    /// `Object.notify()`: wake one waiter (if any).
    pub fn notify(key: i64) {
        if let Some(m) = mon_of(key) {
            let mut st = m.state.lock().unwrap();
            if st.waiters > st.notified {
                st.notified += 1;
                m.wcv.notify_one();
            }
        }
    }

    /// `Object.notifyAll()`: wake every waiter.
    pub fn notify_all(key: i64) {
        if let Some(m) = mon_of(key) {
            let mut st = m.state.lock().unwrap();
            if st.waiters > st.notified {
                st.notified = st.waiters;
                m.wcv.notify_all();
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
    pub fn wait(_key: i64) {}
    pub fn wait_timeout(_key: i64, _ms: u64) {}
    pub fn notify(_key: i64) {}
    pub fn notify_all(_key: i64) {}
    pub fn wait_until(cond: impl Fn() -> bool) { let _ = cond; }
    pub fn wait_until_timeout(cond: impl Fn() -> bool, _ms: u64) -> bool { let _ = cond; true }
    pub fn thread_name_default(id: usize) -> alloc::string::String { alloc::format!("Thread-{}", id) }
}

pub use mon_imp::{enter as monitor_enter, exit as monitor_exit, sleep_ms, thread_name_default, wait_until, wait_until_timeout, wait as monitor_wait, wait_timeout as monitor_wait_timeout, notify as monitor_notify, notify_all as monitor_notify_all};
