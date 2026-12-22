//! eramo real OS-thread parallelism.
//!
//! When an Erlang program enables multiple schedulers (`erlang:system_flag(schedulers_online, N)`),
//! the interpreter runs each lightweight process on its own host OS thread. Every process owns a
//! private `Interp` (register file, call frames, heap) while mailboxes / liveness / exit status
//! live in a shared, mutex-protected table. Messages use Erlang's copy semantics: values are
//! deep-resolved to plain structural values on send and arrive as fresh values in the receiver.
//! Programs that do not touch `schedulers_online` keep the deterministic single-threaded
//! cooperative scheduler.
//!
//! wasm builds have no host threads and keep only the cooperative scheduler.
use alloc::sync::Arc;
use crate::{Program, SVal};

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    extern crate std;
    use super::{Arc, Program, SVal};
    use alloc::collections::VecDeque;
    use alloc::string::String;
    use alloc::vec::Vec;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
    use std::sync::{Condvar, Mutex};
    use std::thread::JoinHandle;

    pub struct ProcState {
        pub mailbox: VecDeque<SVal>,
        pub alive: bool,
        pub exit_kind: i64,
        pub killed: bool,
    }

    pub struct ParShared {
        procs: Mutex<HashMap<i64, ProcState>>,
        cv: Condvar,
        handles: Mutex<Vec<JoinHandle<()>>>,
        next_pid: AtomicI64,
        schedulers: AtomicU32,
        halt: AtomicBool,
        output: Mutex<Vec<String>>,
    }

    impl ParShared {
        pub fn new() -> Arc<ParShared> {
            let n = std::thread::available_parallelism().map(|x| x.get() as u32).unwrap_or(1).max(1);
            Arc::new(ParShared {
                procs: Mutex::new(HashMap::new()),
                cv: Condvar::new(),
                handles: Mutex::new(Vec::new()),
                next_pid: AtomicI64::new(2), // pid 1 is main
                schedulers: AtomicU32::new(n),
                halt: AtomicBool::new(false),
                output: Mutex::new(Vec::new()),
            })
        }
        pub fn register(&self, pid: i64) {
            let mut g = self.procs.lock().unwrap();
            g.insert(pid, ProcState { mailbox: VecDeque::new(), alive: true, exit_kind: 0, killed: false });
        }
        pub fn alloc_pid(&self) -> i64 {
            self.next_pid.fetch_add(1, Ordering::SeqCst)
        }
        pub fn send(&self, pid: i64, v: SVal) {
            {
                let mut g = self.procs.lock().unwrap();
                if let Some(p) = g.get_mut(&pid) {
                    p.mailbox.push_back(v);
                }
            }
            self.cv.notify_all();
        }
        pub fn snapshot(&self, pid: i64) -> (Vec<SVal>, bool, bool) {
            let g = self.procs.lock().unwrap();
            match g.get(&pid) {
                Some(p) => (p.mailbox.iter().cloned().collect(), p.alive, p.killed),
                None => (Vec::new(), false, true),
            }
        }
        pub fn take_at(&self, pid: i64, idx: usize) -> Option<SVal> {
            let mut g = self.procs.lock().unwrap();
            g.get_mut(&pid).and_then(|p| p.mailbox.remove(idx))
        }
        pub fn wait_for_change(&self) {
            let g = self.procs.lock().unwrap();
            let _ = self.cv.wait_timeout(g, std::time::Duration::from_millis(2));
        }
        pub fn finish(&self, pid: i64, kind: i64) {
            {
                let mut g = self.procs.lock().unwrap();
                if let Some(p) = g.get_mut(&pid) {
                    if p.alive {
                        p.alive = false;
                        p.exit_kind = kind;
                    }
                }
            }
            self.cv.notify_all();
        }
        pub fn kill(&self, pid: i64, kind: i64) {
            {
                let mut g = self.procs.lock().unwrap();
                if let Some(p) = g.get_mut(&pid) {
                    if p.alive {
                        p.alive = false;
                        p.killed = true;
                        p.exit_kind = kind;
                    }
                }
            }
            self.cv.notify_all();
        }
        pub fn is_alive(&self, pid: i64) -> bool {
            self.procs.lock().unwrap().get(&pid).map(|p| p.alive).unwrap_or(false)
        }
        pub fn is_killed(&self, pid: i64) -> bool {
            self.procs.lock().unwrap().get(&pid).map(|p| p.killed).unwrap_or(false)
        }
        pub fn exit_kind(&self, pid: i64) -> i64 {
            self.procs.lock().unwrap().get(&pid).map(|p| if p.alive { 0 } else { p.exit_kind }).unwrap_or(0)
        }
        pub fn halted(&self) -> bool { self.halt.load(Ordering::SeqCst) }
        pub fn set_halt(&self) { self.halt.store(true, Ordering::SeqCst); self.cv.notify_all(); }
        pub fn schedulers(&self) -> u32 { self.schedulers.load(Ordering::SeqCst) }
        pub fn set_schedulers(&self, n: u32) { self.schedulers.store(n.max(1), Ordering::SeqCst); }
        pub fn push_handle(&self, h: JoinHandle<()>) { self.handles.lock().unwrap().push(h); }
        pub fn take_handles(&self) -> Vec<JoinHandle<()>> { core::mem::take(&mut *self.handles.lock().unwrap()) }
        pub fn push_output(&self, lines: Vec<String>) { self.output.lock().unwrap().extend(lines); }
        pub fn take_output(&self) -> Vec<String> { core::mem::take(&mut *self.output.lock().unwrap()) }
    }

    pub fn new_shared() -> Arc<ParShared> { ParShared::new() }
    pub fn default_schedulers() -> u32 {
        std::thread::available_parallelism().map(|x| x.get() as u32).unwrap_or(1).max(1)
    }

    /// Body of a process running on its own host OS thread. Runs the stackless process stepper
    /// (preserving call frames across blocking receives) until the process returns, is killed,
    /// or the program halts.
    pub fn worker_main(shared: Arc<ParShared>, prog: Arc<Program>, pid: i64, fi: u16, caps: Vec<SVal>) {
        let mut it = crate::Interp::new(500_000_000);
        it.par = Some(shared.clone());
        it.par_pid = Some(pid);
        it.par_prog = Some(prog.clone());
        let tid = match it.start_proc(&prog, fi, &caps) {
            Ok(t) => t,
            Err(_) => { shared.finish(pid, 2); return; }
        };
        loop {
            if shared.is_killed(pid) || shared.halted() { break; }
            match it.run_proc_task(&prog, tid) {
                Ok(crate::Step::Done) => break,
                Ok(crate::Step::Yielded) => { it.tasks[tid].reductions = 2000; }
                Ok(crate::Step::Blocked) => { shared.wait_for_change(); }
                Err(_) => { shared.finish(pid, 2); break; }
            }
        }
        if shared.exit_kind(pid) == 0 { shared.finish(pid, 1); }
        if !it.output.is_empty() { shared.push_output(core::mem::take(&mut it.output)); }
        shared.cv.notify_all();
    }

    pub fn spawn_worker(shared: &Arc<ParShared>, prog: &Arc<Program>, pid: i64, fi: u16, caps: Vec<SVal>) {
        let sh = shared.clone();
        let pr = prog.clone();
        let h = std::thread::spawn(move || worker_main(sh, pr, pid, fi, caps));
        shared.push_handle(h);
    }
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use super::{Arc, Program, SVal};
    use alloc::vec::Vec;

    pub struct ParShared;
    pub fn new_shared() -> Arc<ParShared> { Arc::new(ParShared) }
    pub fn default_schedulers() -> u32 { 1 }
    pub fn spawn_worker(_shared: &Arc<ParShared>, _prog: &Arc<Program>, _pid: i64, _fi: u16, _caps: Vec<SVal>) {}
}

pub use imp::*;
