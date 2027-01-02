//! **The canonical mid-end IR: SSA** (Static Single Assignment).
//!
//! This is the *single* representation every family language lowers to, and the *single*
//! thing the backends consume:
//!
//! ```text
//! language AST ──check──▶ lower() ──▶ ssa::Program ──┬─▶ ssa::Interp   (interpret)
//!                                                    ├─▶ ssa→cranelift (native, optimizable)
//!                                                    └─▶ ssa→wasm      (portable)
//! ```
//!
//! Design (the modern-compiler standard, not a stack machine):
//!   * **Virtual registers**: every instruction names its operands and its result
//!     (`r3 = add r1, r2`). No implicit operand stack — this is what makes optimization
//!     (const-fold, CSE, DCE, inline, escape analysis) *possible*.
//!   * **Basic blocks** with an explicit terminator.
//!   * **SSA form**: each register is assigned exactly once, textually. Control-flow joins
//!     are represented with **block parameters** (a phi: a jump passes the values the
//!     target block's parameters should take). This is exactly Cranelift's / LLVM's model,
//!     so lowering to either is 1:1 — no "reconstruct SSA by guessing stack heights".
//!
//! Values are dynamically typed at runtime (`SVal`) to serve the gradually/statically typed
//! family uniformly, but the IR is *explicit and structured* so a static-typed frontend can
//! annotate types and optimize strongly. Stack-machine tricks (implicit push/pop) are gone.

#![no_std]
#![allow(dead_code)]
extern crate alloc;

pub mod dartlib;
pub mod hashlib;
pub mod javatimelib;
pub mod jnetlib;
pub mod httplib;
pub mod sqllib;
pub mod ffilib;
pub mod erlang_par;
pub mod arena;
pub mod kt_threads;
pub mod bigint;
pub mod host;
pub mod managed;
pub mod nodule;
pub mod caps;

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::string::ToString;
use alloc::vec::Vec;

/// A virtual register id.
// IR data model (Inst/Func/Block/Term/Ty/BinOp/Program/builders/SsaError) now lives in
// `crate::ir_model` so it can be a standalone crate. Re-exported here for source compat.
pub use easy_lang_ir::*;


// =====================================================================================
// Interpreter (the reference semantics for the SSA IR)
// =====================================================================================

// The interpreter is moved wholesale into a host worker thread (Kotlin `thread { }`); a worker
// exclusively owns its registers/frames while the shared arenas are internally synchronized.
unsafe impl Send for Interp {}

/// A runtime value. Dynamic to serve the whole family; typed frontends just use one variant.
#[derive(Clone, Debug, PartialEq)]
pub enum SVal {
    Int(i64),
    /// An IEEE-754 double (a `Ty::F64` register). Prints like a float.
    Float(f64),
    Bool(bool),
    Str(String),
    /// An aggregate: struct (fields by index) or array (elements). Value semantics.
    Agg(alloc::vec::Vec<SVal>),
    /// A named record (object): field name -> value. Value semantics; prints `{k: v, …}`.
    Rec(alloc::vec::Vec<(String, SVal)>),
    /// `Result<T,E>`: the family error channel. `ok` picks success/failure payload.
    /// Prints `Ok(v)` / `Err(v)`.
    Res { ok: bool, payload: alloc::boxed::Box<SVal> },
    /// A first-class function value: lifted top-level function index + captured env values.
    Clo(u16, alloc::vec::Vec<SVal>),
    /// A lazy suspended computation: lifted function index + captured env values; evaluated
    /// by `Force` (call-by-need semantics for the purposes of not evaluating unused args).
    Thunk(u16, alloc::vec::Vec<SVal>),
    /// A mutable cell: an index into the interpreter's cell arena (identity semantics).
    Cell(usize),
    /// An n-dimensional integer array: shape + flat row-major data. Prints `[a b c]` (1-D)
    /// or `[[..], [..]]` (2-D) — the numeric-array value type.
    Arr { shape: alloc::vec::Vec<usize>, data: alloc::vec::Vec<i64> },
    /// An identity object (class instance): index into the interpreter's object arena.
    Obj(usize),
    /// A received message: `Some((tag, value))` shows as `tag=value`, `None` shows as `none`.
    Msg(Option<(String, i64)>),
    /// A persistent association map (ordered key→value); prints `{k v, k v}`.
    Map(alloc::vec::Vec<(i64, i64)>),
    /// A persisted i64 vector; prints `[a b c]`.
    Vec(alloc::vec::Vec<i64>),
    /// A dynamic list of arbitrary values (Opal list). Prints `[a, b, c]`.
    List(alloc::vec::Vec<SVal>),
    /// A dynamic dict of arbitrary key/value pairs (Opal dict). Prints `{k: v, ...}`.
    Dict(alloc::vec::Vec<(SVal, SVal)>),
    /// An immutable tuple (Opal `(a, b, …)`); distinct from a list for display/equality.
    Tuple(alloc::vec::Vec<SVal>),
    Unit,
}

/// Host C math functions (the reference Dart VM uses fdlibm/C libm; these match glibc's results
/// bit-for-bit, whereas the pure-Rust `libm` crate can differ by 1 ulp). Falls back to `libm`
/// on wasm targets without a C runtime.
#[cfg(not(target_arch = "wasm32"))]
mod mathf {
    extern "C" { #[link_name = "exp"] fn c_exp(x: f64) -> f64; #[link_name = "log"] fn c_log(x: f64) -> f64; #[link_name = "sin"] fn c_sin(x: f64) -> f64; #[link_name = "cos"] fn c_cos(x: f64) -> f64; #[link_name = "pow"] fn c_pow(x: f64, y: f64) -> f64; }
    pub fn exp(x: f64) -> f64 { unsafe { c_exp(x) } }
    pub fn log(x: f64) -> f64 { unsafe { c_log(x) } }
    pub fn sin(x: f64) -> f64 { unsafe { c_sin(x) } }
    pub fn cos(x: f64) -> f64 { unsafe { c_cos(x) } }
    pub fn pow(x: f64, y: f64) -> f64 { unsafe { c_pow(x, y) } }
    pub fn sqrt(x: f64) -> f64 { libm::sqrt(x) }
    pub fn floor(x: f64) -> f64 { libm::floor(x) }
    pub fn ceil(x: f64) -> f64 { libm::ceil(x) }
    pub fn round(x: f64) -> f64 { libm::round(x) }
}
#[cfg(target_arch = "wasm32")]
mod mathf {
    pub fn exp(x: f64) -> f64 { libm::exp(x) }
    pub fn log(x: f64) -> f64 { libm::log(x) }
    pub fn sin(x: f64) -> f64 { libm::sin(x) }
    pub fn cos(x: f64) -> f64 { libm::cos(x) }
    pub fn pow(x: f64, y: f64) -> f64 { libm::pow(x, y) }
    pub fn sqrt(x: f64) -> f64 { libm::sqrt(x) }
    pub fn floor(x: f64) -> f64 { libm::floor(x) }
    pub fn ceil(x: f64) -> f64 { libm::ceil(x) }
    pub fn round(x: f64) -> f64 { libm::round(x) }
}

/// Render a float the way Dart prints a `double`/`num`: a decimal point is kept for whole
/// values (`4.0`, not `4`) and the shortest round-trip decimal expansion otherwise.
pub(crate) fn num_to_string(f: f64) -> String {
    if f.is_nan() { return String::from("NaN"); }
    if f == f64::INFINITY { return String::from("Infinity"); }
    if f == f64::NEG_INFINITY { return String::from("-Infinity"); }
    let whole = f == (f as i64) as f64;
    if whole && f == f && f < 1e18 && f > -1e18 { alloc::format!("{:.1}", f) } else { alloc::format!("{}", f) }
}

impl SVal {
    pub fn truthy(&self) -> bool {
        match self {
            SVal::Bool(b) => *b,
            SVal::Int(i) => *i != 0,
            SVal::Float(f) => *f != 0.0,
            SVal::Str(s) => !s.is_empty(),
            SVal::Agg(v) => !v.is_empty(),
            SVal::Rec(v) => !v.is_empty(),
            SVal::Res { .. } => true,
            SVal::Clo(..) => true,
            SVal::Thunk(..) => true,
            SVal::Cell(_) => true,
            SVal::Arr { data, .. } => !data.is_empty(),
            SVal::Obj(_) => true,
            SVal::Msg(m) => m.is_some(),
            SVal::Map(m) => !m.is_empty(),
            SVal::Vec(v) => !v.is_empty(),
            SVal::List(v) => !v.is_empty(),
            SVal::Dict(v) => !v.is_empty(),
            SVal::Tuple(v) => !v.is_empty(),
            SVal::Unit => false,
        }
    }
    fn as_int(&self) -> Result<i64, String> {
        match self {
            SVal::Int(i) => Ok(*i),
            SVal::Float(f) => Ok(*f as i64),
            SVal::Bool(b) => Ok(if *b { 1 } else { 0 }),
            _ => Err("expected integer".into()),
        }
    }
    fn show(&self) -> String {
        match self {
            SVal::Int(i) => alloc::format!("{}", i),
            SVal::Float(f) => crate::num_to_string(*f),
            SVal::Bool(b) => String::from(if *b { "true" } else { "false" }),
            SVal::Str(s) => s.clone(),
            SVal::Agg(_) => String::from("[]"),
            SVal::Rec(fields) => {
                // sorted-by-key, matching Mica's map rendering `{k: v, …}`
                let mut sorted: alloc::vec::Vec<&(String, SVal)> = fields.iter().collect();
                sorted.sort_by(|a, b| a.0.cmp(&b.0));
                let mut s = String::from("{");
                for (i, (k, v)) in sorted.iter().enumerate() {
                    if i > 0 { s.push_str(", "); }
                    s.push_str(k);
                    s.push_str(": ");
                    s.push_str(&v.show());
                }
                s.push('}');
                s
            }
            SVal::Rec(fields) => {
                // sorted-by-key, matching Mica's map rendering `{k: v, …}`
                let mut sorted: alloc::vec::Vec<&(String, SVal)> = fields.iter().collect();
                sorted.sort_by(|a, b| a.0.cmp(&b.0));
                let mut s = String::from("{");
                for (i, (k, v)) in sorted.iter().enumerate() {
                    if i > 0 { s.push_str(", "); }
                    s.push_str(k);
                    s.push_str(": ");
                    s.push_str(&v.show());
                }
                s.push('}');
                s
            }
            SVal::Res { ok, payload } => {
                let tag = if *ok { "Ok(" } else { "Err(" };
                let mut s = String::from(tag);
                s.push_str(&payload.show());
                s.push(')');
                s
            }
            SVal::Clo(..) => String::from("<closure>"),
            SVal::Thunk(..) => String::from("<thunk>"),
            SVal::Cell(_) => String::from("<cell>"),
            SVal::Arr { shape, data } => {
                // match Tourmaline: 1-D `[a b c]`, 2-D `[[..], [..]]`
                if shape.len() == 1 {
                    let parts: alloc::vec::Vec<String> = data.iter().map(|x| alloc::format!("{}", x)).collect();
                    alloc::format!("[{}]", parts.join(" "))
                } else if shape.len() == 2 {
                    let cols = shape[1];
                    let mut rows = alloc::vec::Vec::new();
                    let mut r = 0;
                    while r * cols < data.len() {
                        let row: alloc::vec::Vec<String> = data[r*cols..core::cmp::min((r+1)*cols, data.len())].iter().map(|x| alloc::format!("{}", x)).collect();
                        rows.push(alloc::format!("[{}]", row.join(" ")));
                        r += 1;
                    }
                    alloc::format!("[{}]", rows.join(", "))
                } else {
                    let parts: alloc::vec::Vec<String> = data.iter().map(|x| alloc::format!("{}", x)).collect();
                    alloc::format!("[{}]", parts.join(" "))
                }
            }
            SVal::Obj(i) => alloc::format!("obj#{}", i),
            SVal::Msg(Some((tag, val))) => alloc::format!("{}={}", tag, val),
            SVal::Msg(None) => String::from("none"),
            SVal::Map(m) => {
                let parts: alloc::vec::Vec<String> = m.iter().map(|(k, v)| alloc::format!("{} {}", k, v)).collect();
                alloc::format!("{{{}}}", parts.join(", "))
            }
            SVal::Vec(vs) => {
                let parts: alloc::vec::Vec<String> = vs.iter().map(|x| alloc::format!("{}", x)).collect();
                alloc::format!("[{}]", parts.join(" "))
            }
            SVal::List(xs) => {
                let parts: alloc::vec::Vec<String> = xs.iter().map(|x| x.show()).collect();
                alloc::format!("[{}]", parts.join(", "))
            }
            SVal::Dict(kv) => {
                let parts: alloc::vec::Vec<String> = kv.iter().map(|(k, v)| alloc::format!("{}: {}", k.show(), v.show())).collect();
                alloc::format!("{{{}}}", parts.join(", "))
            }
            SVal::Tuple(xs) => {
                let parts: alloc::vec::Vec<String> = xs.iter().map(|x| x.show()).collect();
                if parts.len() == 1 { alloc::format!("({},)", parts[0]) } else { alloc::format!("({})", parts.join(", ")) }
            }
            SVal::Unit => String::new(),
        }
    }
}


/// Render a value for printing, resolving hosted JVM objects (including inside lists).
fn dart_null_show(v: &SVal) -> String {
    match v {
        SVal::Unit => String::from("null"),
        SVal::List(xs) => { let parts: Vec<String> = xs.iter().map(dart_null_show).collect(); alloc::format!("[{}]", parts.join(", ")) }
        SVal::Dict(kv) => { let parts: Vec<String> = kv.iter().map(|(k, val)| alloc::format!("{}: {}", dart_null_show(k), dart_null_show(val))).collect(); alloc::format!("{{{}}}", parts.join(", ")) }
        SVal::Str(s) => s.clone(),
        other => other.show(),
    }
}

fn join_strings_in(it: &Interp, v: &SVal) -> String {
    if let Some(s) = it.host_obj_string(v) { return s; }
    if let Some(s) = it.obj_tostr(v) { return s; }
    match it.deep_resolve(v) {
        SVal::List(xs) => { let parts: Vec<String> = xs.iter().map(|x| join_strings_in(it, x)).collect(); alloc::format!("[{}]", parts.join(", ")) }
        SVal::Obj(i) => it.obj_tostr(&SVal::Obj(i)).unwrap_or_else(|| alloc::format!("obj#{}", i)),
        other => other.show(),
    }
}

/// Unwrap a hosted atomic's stored value without an `Interp` (for use inside arena closures).
fn self_host_value_static(v: &SVal) -> SVal {
    match v { SVal::Int(_) | SVal::Bool(_) | SVal::Float(_) | SVal::Str(_) | SVal::Unit => v.clone(), _ => SVal::Int(0) }
}

/// Maximum instructions executed (deterministic termination).
pub struct Interp {
    pub output: Vec<String>,
    /// Shared output queue when real OS threads print concurrently; drained into `output`.
    shared_out: Option<crate::arena::SharedOut>,
    /// Partial line buffer for byte-wise writes (Faleth str_print writes a byte at a time).
    pending_line: String,
    budget: u64,
    cells: crate::arena::SharedVec<SVal>,
    objs: crate::arena::SharedVec<alloc::vec::Vec<(String, SVal)>>,
    obj_live: crate::arena::SharedVec<bool>,
    /// ARC strong reference counts, parallel to `objs`. An object is live iff its count > 0.
    obj_rc: crate::arena::SharedVec<i64>,
    /// Object generation: false = young, true = old (promoted). For generational GC.
    obj_old: crate::arena::SharedVec<bool>,
    /// Objects reachable from live envs (roots) — survive a minor collection.
    obj_roots: crate::arena::SharedVec<bool>,
    /// Pending microtasks (scheduled closure bodies), as (func, captured env).
    microtasks: alloc::vec::Vec<SVal>,
    /// Actor mailbox: messages as (tag, value).
    mailbox: alloc::vec::Vec<(String, i64)>,
    /// Host memory for syscall/mmap-based runtimes (addresses are indices into this Vec).
    mem: alloc::vec::Vec<u8>,
    /// When hosting a domain inside a shared `Nodule` (EarthVm): the domain id, and a raw
    /// pointer to the Nodule so `send`/`recv` reach other domains' mailboxes.
    pub domain: Option<usize>,
    pub nodule: Option<*mut crate::nodule::Nodule>,
    /// Suspended generators/tasks (coroutines): each holds a paused SSA activation.
    tasks: alloc::vec::Vec<Task>,
    /// Optional network host (Opal net_* builtins). None = no network.
    pub host: Option<alloc::boxed::Box<dyn crate::host::Host>>,
    /// The currently-pending exception `(value, tag)` raised by `Inst::Raise` and not yet
    /// consumed by a handler. This is what lets an exception cross call boundaries: a raising
    /// function returns normally with the flag set, and every caller checks it after a call.
    pending_exc: Option<(SVal, String)>,
    /// Hosted objects created/used by `ext/jvm/...` external calls (see [`HostObj`]).
    host_objs: crate::arena::SharedVec<HostObj>,
    /// Task index of the currently running process (for `ProcSelf` / `ProcSend` targeting); None
    /// outside a process scheduler run.
    cur_proc: Option<usize>,
    pub debug_proc: bool,
    /// Program pointer for invoking closures from host-callback externs (streams etc.).
    cur_prog: Option<*const Program>,
    /// Dart `HttpServer` listeners (loopback `TcpListener`s) and accepted/client `TcpStream`s.
    http_listeners: Vec<Option<crate::httplib::Listener>>,
    http_streams: Vec<Option<crate::httplib::Stream>>,
    http_handler_for_sid: BTreeMap<i64, SVal>,
    http_sock_objs: BTreeMap<i64, SVal>,
    bigints: Vec<crate::bigint::BigInt>,
    ffi_libs: Vec<crate::httplib::Lib>,
    /// Hosted JDBC: real SQLite connections, statements (with bound parameters) and result sets.
    sql_conns: Vec<Option<crate::sqllib::Db>>,
    /// Open flags for `AsynchronousSocketChannel` instances (index into http_streams).
    async_sock_open: Vec<bool>,
    /// Per-connection auto-commit flag (JDBC transaction control).
    sql_auto_commit: Vec<bool>,
    /// Active JDBC savepoints: (connection index, SQLite savepoint name).
    sql_savepoints: Vec<(usize, String)>,
    /// Monotonic savepoint name counter.
    sql_sp_seq: i64,
    /// JDBC URLs per connection (for `DatabaseMetaData.getURL`).
    sql_urls: Vec<String>,
    /// Per-host-object socket/connection timeouts (`Socket.setSoTimeout`/`getSoTimeout`).
    socket_timeouts: BTreeMap<usize, i64>,
    /// Per-host-object unread bytes for `InputStream.read()` (single byte) after a bulk read.
    socket_readbuf: BTreeMap<usize, alloc::vec::Vec<u8>>,
    /// UDP sockets for `java.net.DatagramSocket`.
    udp_socks: Vec<Option<UdpSock>>,
    /// Datagram packets for `java.net.DatagramPacket`.
    udp_packets: Vec<UdpPacketState>,
    /// `java.nio.channels.FileChannel` open files.
    file_chans: Vec<Option<crate::httplib::FileChan>>,
    /// `FileChannel.map` backing: host-object index -> (file path, base position).
    mapped_paths: BTreeMap<usize, (String, i64)>,
    sql_stmts: Vec<SqlStmtState>,
    sql_rs: Vec<SqlRsState>,
    /// Live child processes spawned via `Process.start` (interactive stdin / kill / wait).
    live_procs: Vec<Option<crate::dartlib::LiveProc>>,
    /// Native callbacks created via `NativeCallable` (`ffilib` closure handle -> Dart closure).
    ffi_closures: Vec<Option<SVal>>,
    ffi_closure_codes: Vec<usize>,
    /// eramo parallel scheduler state (Some only when this process runs on its own OS thread).
    par: Option<alloc::sync::Arc<crate::erlang_par::ParShared>>,
    /// Process id of this process in the parallel scheduler (None outside parallel mode).
    par_pid: Option<i64>,
    /// Shared program handle for spawning nested worker threads in parallel mode.
    par_prog: Option<alloc::sync::Arc<Program>>,
    /// Configured `schedulers_online` (defaults to the host's core count).
    sched_online: u32,
    /// Dart finalizers (`Finalizer` / `NativeFinalizer`) keyed by object-arena index:
    /// kind (0 core Finalizer, 1 NativeFinalizer), callback (closure / native code address),
    /// and attachment list `(token, detach_key)`.
    dart_finalizers: BTreeMap<usize, DartFinalizerState>,
    /// Kotlin `kotlin.concurrent.thread { }` OS threads (shared with worker interpreters).
    kt_threads: crate::arena::SharedVec<Option<crate::kt_threads::KtThreadSlot>>,
    /// Name of the host OS thread this interpreter runs on ("main" for the entry thread).
    thread_name: String,
    /// Whether this interpreter runs as a Java virtual thread (`Thread.ofVirtual()`).
    thread_is_virtual: bool,
    /// Set when this Interp is a worker thread: the shared program for calling closures.
    worker_prog: Option<alloc::sync::Arc<Program>>,
    /// Kotlin threads created with `start = false`: body stored until `start()`/`join()`.
    pending_threads: core::cell::RefCell<BTreeMap<usize, (u16, Vec<SVal>)>>,
    /// Return values of finished host-thread workers (indexed by `kt_threads` slot).
    worker_results: crate::arena::SharedVec<Option<SVal>>,
    /// Next monitor reference id (Erlang `monitor/2`).
    next_ref: i64,
}

#[derive(Clone, Debug)]
struct DartFinalizerState {
    kind: i64,
    cb: SVal,
    /// attachments: (attached value, token, optional detach key)
    attached: Vec<(SVal, SVal, Option<SVal>)>,
}

#[derive(Clone, Debug, Default)]
struct SqlStmtState {
    conn: usize,
    prepared_sql: Option<String>,
    params: Vec<crate::sqllib::SqlVal>,
    closed: bool,
    /// `getUpdateCount()` after `executeUpdate`/`execute` on this statement (-1 = none).
    last_changes: i64,
    /// Result set produced by the last `execute(...)` (`Statement.getResultSet()`).
    last_rs: Option<usize>,
}

#[derive(Clone, Debug, Default)]
struct SqlRsState {
    cols: Vec<String>,
    rows: Vec<Vec<crate::sqllib::SqlVal>>,
    cursor: i64,
    closed: bool,
    /// Whether the most recent column getter read SQL NULL (`ResultSet.wasNull`).
    last_was_null: bool,
}

/// Hosted-object state for `ext/jvm/...` foreign calls in the reference interpreter: objects
/// constructed through the hosted JVM interface (`new StringBuilder`, `new HashMap`, boxed
/// `Integer`) live here, keyed by an opaque handle `HOST_OBJ_TAG | index`.
#[derive(Clone, Debug)]
pub enum HostObj {
    StrBuilder(String),
    HashMap(alloc::vec::Vec<(SVal, SVal)>),
    IntBox(i64),
    Other(String),
    HashSet(alloc::vec::Vec<SVal>),
    Deque(alloc::collections::VecDeque<SVal>),
    Optional(Option<SVal>),
    /// `java.time` / `java.nio.file` values (`LocalDate`, `Duration`, `Path`, ...).
    Time(TimeObj),
    /// `java.util.stream.Stream` / `IntStream` element buffer.
    JdkStream(Vec<SVal>),
    /// A JDK `List`/`Set` produced by `Collectors.toList/toSet` (or `__jdk_list`).
    JdkList(Vec<SVal>),
    /// A closure wrapped as a JDK functional-interface adapter (`stream-adapter`).
    JdkFn(SVal),
    /// A `java.util.stream.Collector` descriptor: kind (`toList`/`toSet`/`joining`) + separator.
    JdkCollector(String, String),
    /// A JDK `Optional` produced by `findFirst`/`reduce` without identity.
    JdkOptional(Option<SVal>),
    /// A JDK `OptionalInt`/`OptionalLong` produced by `IntStream.max`/`min`.
    JdkOptionalInt(Option<SVal>),
    /// `java.util.concurrent.atomic.*` value: kind ("int"/"long"/"bool"/"ref") + current value.
    JdkAtomic(String, SVal),
    /// `java.util.concurrent.CountDownLatch` remaining count.
    JdkLatch(i64),
    /// `java.util.concurrent.ConcurrentHashMap` entries.
    JdkMap(Vec<(SVal, SVal)>),
    /// `java.util.concurrent.locks.ReentrantLock` (locked, hold count).
    JdkLock(bool, i64),
    /// `java.util.concurrent.Semaphore` available permits.
    JdkSemaphore(i64),
    /// `java.lang.ThreadLocal`: cached value + initial-value closure (None = unset).
    JdkThreadLocal(Option<SVal>, SVal),
    /// `java.util.concurrent.TimeUnit` constant (name).
    JdkTimeUnit(String),
    /// `java.net.URI` raw string.
    JdkUri(String),
    /// `java.net.URL` raw string.
    JdkUrl(String),
    /// `java.sql.Date` epoch millis (UTC).
    JdkSqlDate(i64),
    /// `java.sql.Time` epoch millis (UTC).
    JdkSqlTime(i64),
    /// `java.sql.Timestamp` (epoch millis, nanos).
    JdkSqlTimestamp(i64, i32),
    /// `java.net.ServerSocket` (listener index into `Interp.http_listeners`).
    JdkServerSocket(i64),
    /// `java.net.Socket` (stream index into `Interp.http_streams`).
    JdkSocket(i64),
    /// `java.io.OutputStream` / `InputStream` wrapper around a socket stream index.
    JdkStreamWrap(bool, i64),
    /// `java.lang.String` built from a byte array (hosted `new String(bytes, off, len)`).
    JdkByteStr(Vec<u8>, i64, i64),
    /// `java.net.SocketAddress` (host, port).
    JdkInetAddr(String, i64),
    /// `java.net.HttpURLConnection` request descriptor (method, url string, body bytes).
    JdkHttpUrlConn(String, String, Vec<u8>),
    /// Live `java.net.HttpURLConnection` state.
    JdkHttpConn(HttpConnState),
    /// `OutputStream` of an `HttpURLConnection` (host index of the connection).
    JdkHttpOut(usize),
    /// In-memory `InputStream` over a byte buffer (cursor, data).
    JdkMemIn(Vec<u8>, usize),
    /// `java.util.Locale` (language tag / Java name, e.g. `en_US`, `de_DE`, `fr_FR`).
    JdkLocale(String),
    /// `java.util.Currency` (ISO code, e.g. `USD`).
    JdkCurrency(String),
    /// Boxed `Double` value (so `String.format("%f", ...)` receives a `Double`, not a `Long`).
    DoubleBox(f64),
    /// A JDK `Collector` carrying a lambda/closure argument (e.g. `summingInt`, `groupingBy`).
    JdkCollectorFn(String, SVal, SVal),
    /// `java.sql.Connection` (index into the interpreter's SQLite connection table).
    JdkSqlConn(usize),
    /// `java.sql.Statement` / `PreparedStatement` (index into the SQL statement table).
    JdkSqlStmt(usize),
    /// `java.sql.ResultSet` (index into the SQL result-set table).
    JdkSqlRs(usize),
    /// `java.sql.ResultSetMetaData` (index into the SQL result-set table).
    JdkSqlRsMeta(usize),
    JdkSqlDbMeta(usize),
    /// `java.lang.Thread`: name, optional runnable closure, started flag.
    JdkThread(String, SVal, bool),
    /// `java.util.concurrent.ExecutorService` (synchronous interpreter model).
    JdkExecutor,
    /// `java.util.concurrent.Future`: completed value.
    JdkFuture(SVal),
    /// `java.lang.Thread` backed by a real host OS thread worker slot (index into `kt_threads`).
    JdkThreadHandle(String, SVal, bool, usize),
    /// `java.util.concurrent.Future` backed by a real host OS thread worker slot.
    JdkFutureSlot(usize),
    /// Java virtual thread (`Thread.ofVirtual()` / `Thread.startVirtualThread`): the
    /// `Thread.Builder.OfVirtual` state (configured name prefix, start index, started count)
    /// or the unstarted virtual-thread handle (name, runnable, started, worker slot, is_virtual).
    JdkVirtualBuilder(String, i64, i64),
    /// A `Thread.Builder`-produced thread: name, runnable, started, worker slot index, virtual flag.
    JdkThreadSlotEx(String, SVal, bool, usize, bool),
    /// `java.net.DatagramSocket` (index into `udp_socks`).
    JdkDatagramSocket(usize),
    /// `java.net.DatagramPacket` (index into `udp_packets`).
    JdkDatagramPacket(usize),
    /// `java.nio.ByteBuffer`: backing bytes, position, limit.
    JdkByteBuffer(Vec<u8>, usize, usize),
    /// `java.nio.channels.SocketChannel` (index into `http_streams`).
    JdkSocketChannel(i64),
    /// `java.nio.channels.ServerSocketChannel` (index into `http_listeners`).
    JdkServerSocketChannel(i64),
    /// `java.nio.channels.FileChannel` (index into `file_chans`).
    JdkFileChannel(usize),
    /// `java.nio.channels.Selector`: selected channel indices + ready ops.
    JdkSelector(Vec<i64>, Vec<i64>),
    /// `java.nio.channels.SelectionKey`: channel index + interest/ready ops.
    JdkSelectionKey(i64, i64, i64),
    /// `java.nio.channels.AsynchronousFileChannel` (index into `file_chans`).
    JdkAsyncFileChannel(usize),
    /// `java.sql.Savepoint` (index into `sql_savepoints`).
    JdkSqlSavepoint(usize),
    /// `java.nio.channels.FileLock`: (file channel index, position, size, shared, valid,
    /// original channel handle).
    JdkFileLock(usize, i64, i64, bool, bool, SVal),
    /// `java.nio.channels.AsynchronousSocketChannel` (index into `http_streams`).
    JdkAsyncSocketChannel(i64),
    /// `java.nio.channels.AsynchronousServerSocketChannel` (index into `http_listeners`).
    JdkAsyncServerSocketChannel(i64),
    /// Lazy `Future` from an asynchronous channel operation: (kind, a, b) where
    /// kind 1 = accept(listener), 2 = read(channel, buffer), 3 = write(channel, buffer),
    /// 4 = connect(channel, inet addr).
    JdkAsyncFuture(u8, SVal, SVal),
}

/// A bound UDP socket (`DatagramSocket`): OS socket + local port (inert on wasm).
#[derive(Clone, Debug)]
pub struct UdpSock {
    sock: crate::httplib::UdpSocket,
    local_port: i64,
    timeout: i64,
}

/// A `DatagramPacket`: payload bytes, offset/length window, destination address/port.
#[derive(Clone)]
pub struct UdpPacketState {
    data: Vec<u8>,
    offset: usize,
    length: usize,
    addr: String,
    port: i64,
}

#[derive(Clone, Debug)]
pub struct HttpConnState {
    pub method: String,
    pub url: String,
    pub req_headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub do_output: bool,
    pub fetched: bool,
    pub code: i64,
    pub resp_body: Vec<u8>,
    pub resp_headers: Vec<(String, String)>,
}

/// A `java.time` / `java.nio.file` host value (see [`crate::javatimelib`]).
#[derive(Clone, Debug)]
pub enum TimeObj {
    /// Epoch day (days since 1970-01-01).
    LocalDate(i64),
    /// Nanoseconds since midnight.
    LocalTime(i64),
    /// (epoch day, nanoseconds since midnight).
    LocalDateTime(i64, i64),
    /// (epoch second, nano-of-second 0..1_000_000_000).
    Instant(i64, i32),
    /// Normalized (seconds, positive nano).
    Duration(i64, i32),
    /// (years, months, days).
    Period(i32, i32, i32),
    /// ISO day-of-week 1 (Monday) .. 7 (Sunday).
    DayOfWeek(i64),
    /// Month 1..12.
    Month(i64),
    /// A `java.nio.file.Path`.
    Path(String),
    /// A `java.util.List<String>` returned by `Files.readAllLines`.
    JavaList(alloc::vec::Vec<String>),
}

/// Tag bit marking a value as a hosted-object handle.
pub const HOST_OBJ_TAG: i64 = 0x4000_0000_0000_0000;

/// A resumable activation of an SSA function (a generator/coroutine). Running it to a
/// `Yield` suspends here, capturing `regs` and the current block so it can resume later.
/// The outcome of stepping a task one slice: it yielded a value (generator `yield`),
/// finished, or is BLOCKED on an empty `recv` (resumable — the recovery point is saved).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Step { Yielded, Done, Blocked }

/// A suspended caller frame of a process task (stackless call stack). When a process blocks in
/// `ProcRecvIf` inside a function call, every caller frame is preserved here so resumption
/// continues at the exact call site with the callee's result.
struct Frame {
    func: u16,
    regs: alloc::vec::Vec<SVal>,
    cur: BlockId,
    /// Resume point in the caller (instruction after the call).
    pc: usize,
    /// Register that receives the callee's return value.
    dst: Option<Reg>,
}

struct Task {
    func: u16,
    regs: alloc::vec::Vec<SVal>,
    cur: BlockId,
    /// Next instruction index within `cur` to execute (resume point after a `Yield`).
    pc: usize,
    started: bool,
    done: bool,
    /// value passed out by the last `Yield`, and the value passed back in on resume.
    yielded: Option<SVal>,
    result: SVal,
    /// True for a lightweight process (spawned by `ProcSpawn`): it has a private mailbox, a
    /// stackless call-frame chain (`frames`), and blocks on `ProcRecvIf` without losing state.
    is_proc: bool,
    /// Private message mailbox (FIFO) of a process.
    mailbox: alloc::vec::Vec<SVal>,
    /// Suspended caller frames (process tasks only).
    frames: alloc::vec::Vec<Frame>,
    /// True while the process is blocked waiting for a matching message.
    blocked: bool,
    /// How a finished process ended: 1 = normal (return or reason `normal`/`shutdown`),
    /// 2 = abnormal (killed with another reason). 0 while still running.
    exit_kind: i64,
    /// Preemption counter (BEAM-style reductions): decremented at safe points in the process
    /// stepper; when it reaches zero the process yields to the scheduler and is recharged.
    reductions: i64,
    /// Erlang `process_flag(trap_exit, true)`: linked exits arrive as messages instead of death.
    trap_exit: bool,
    /// Linked process ids (symmetric links).
    links: alloc::vec::Vec<i64>,
    /// Monitors established by this process: (ref, target pid, owner pid).
    monitors: alloc::vec::Vec<(i64, i64, i64)>,
    /// Exit reason of a finished process (atom name / "abnormal").
    exit_reason: String,
}

impl Interp {
    pub fn new(budget: u64) -> Self {
        Interp { output: Vec::new(), shared_out: None, pending_line: String::new(), budget, cells: crate::arena::SharedVec::new(Vec::new()), objs: crate::arena::SharedVec::new(Vec::new()), obj_live: crate::arena::SharedVec::new(Vec::new()), obj_rc: crate::arena::SharedVec::new(Vec::new()), obj_old: crate::arena::SharedVec::new(Vec::new()), obj_roots: crate::arena::SharedVec::new(Vec::new()), microtasks: Vec::new(), mailbox: Vec::new(), mem: alloc::vec::Vec::new(), domain: None, nodule: None, tasks: Vec::new(), host: None, pending_exc: None, host_objs: crate::arena::SharedVec::new(Vec::new()), cur_proc: None, debug_proc: false, cur_prog: None, http_listeners: alloc::vec::Vec::new(), http_streams: alloc::vec::Vec::new(), http_handler_for_sid: BTreeMap::new(), http_sock_objs: BTreeMap::new(), bigints: Vec::new(), ffi_libs: Vec::new(), sql_conns: Vec::new(), async_sock_open: Vec::new(), sql_auto_commit: Vec::new(), sql_savepoints: Vec::new(), sql_sp_seq: 0, sql_urls: Vec::new(), socket_timeouts: BTreeMap::new(), socket_readbuf: BTreeMap::new(), udp_socks: Vec::new(), udp_packets: Vec::new(), file_chans: Vec::new(), mapped_paths: BTreeMap::new(), sql_stmts: Vec::new(), sql_rs: Vec::new(), live_procs: Vec::new(), ffi_closures: Vec::new(), ffi_closure_codes: Vec::new(), par: None, par_pid: None, par_prog: None, sched_online: crate::erlang_par::default_schedulers(), dart_finalizers: BTreeMap::new(), kt_threads: crate::arena::SharedVec::new(Vec::new()), thread_name: String::from("main"), thread_is_virtual: false, worker_prog: None, pending_threads: core::cell::RefCell::new(BTreeMap::new()), worker_results: crate::arena::SharedVec::new(Vec::new()), next_ref: 1000 }
    }

    /// Public entry used by host worker threads: call function `fi` with `args`.
    pub fn call_entry(&mut self, prog: &Program, fi: u16, args: &[SVal]) -> Result<SVal, SsaError> {
        self.call(prog, fi, args)
    }

    /// A worker interpreter on its own host OS thread: shares the identity heaps and the
    /// output queue with the parent, but has its own registers/frames.
    pub fn new_worker(parent: &Interp, prog: alloc::sync::Arc<Program>, name: String, budget: u64) -> Self {
        let mut it = Interp::new(budget);
        it.cells = parent.cells.clone();
        it.objs = parent.objs.clone();
        it.obj_live = parent.obj_live.clone();
        it.obj_rc = parent.obj_rc.clone();
        it.obj_old = parent.obj_old.clone();
        it.obj_roots = parent.obj_roots.clone();
        it.shared_out = parent.shared_out.clone();
        it.host_objs = parent.host_objs.clone();
        it.kt_threads = parent.kt_threads.clone();
        it.thread_name = name;
        it.worker_prog = Some(prog);
        it.worker_results = parent.worker_results.clone();
        it
    }
    /// Recursively replace cell references with their backing values (so prints/builtins see
    /// real nested lists/dicts rather than `Cell` handles).
    /// Hosted-object helpers for `ext/jvm/...` external calls in the reference interpreter.
    fn host_new(&mut self, o: HostObj) -> SVal {
        let idx = self.host_objs.push(o) as i64;
        SVal::Int(HOST_OBJ_TAG | idx)
    }
    fn host_idx(h: &SVal) -> Option<usize> {
        match h { SVal::Int(x) if (*x & HOST_OBJ_TAG) != 0 => Some((*x & !HOST_OBJ_TAG) as usize), _ => None }
    }
    /// Rendered `__tostr` snapshot attached to a Kotlin object that declares `toString()`.
    fn obj_tostr(&self, v: &SVal) -> Option<String> {
        if let SVal::Obj(i) = v {
            if let Some(m) = self.objs.get(*i) {
                for (k, val) in m.iter() {
                    if k == "__tostr" {
                        if let SVal::Str(t) = val { return Some(t.clone()); }
                    }
                }
            }
        }
        None
    }
    fn host_obj_string(&self, v: &SVal) -> Option<String> {
        let idx = Self::host_idx(v)?;
        match self.host_objs.get(idx) {
            Some(HostObj::IntBox(i)) => Some(alloc::format!("{}", i)),
            Some(HostObj::StrBuilder(s)) => Some(s.clone()),
            Some(HostObj::HashSet(items)) => { let parts: Vec<String> = items.iter().map(|x| self.val_to_string(x)).collect(); Some(alloc::format!("[{}]", parts.join(", "))) }
            Some(HostObj::Deque(dq)) => { let parts: Vec<String> = dq.iter().map(|x| self.val_to_string(x)).collect(); Some(alloc::format!("[{}]", parts.join(", "))) }
            Some(HostObj::Optional(opt)) => Some(match opt { Some(x) => alloc::format!("Optional[{}]", self.val_to_string(&x)), None => String::from("Optional.empty") }),
            Some(HostObj::Time(t)) => Some(self.time_string(&t)),
            Some(HostObj::JdkList(xs)) => { let parts: Vec<String> = xs.iter().map(|x| self.val_to_string(x)).collect(); Some(alloc::format!("[{}]", parts.join(", "))) }
            Some(HostObj::JdkStream(xs)) => { let parts: Vec<String> = xs.iter().map(|x| self.val_to_string(x)).collect(); Some(alloc::format!("[{}]", parts.join(", "))) }
            Some(HostObj::JdkOptional(opt)) => Some(match opt { Some(x) => alloc::format!("Optional[{}]", self.val_to_string(&x)), None => String::from("Optional.empty") }),
            Some(HostObj::JdkOptionalInt(opt)) => Some(match opt { Some(x) => alloc::format!("OptionalInt[{}]", self.val_to_string(&x)), None => String::from("OptionalInt.empty") }),
            Some(HostObj::JdkCollector(k, sep)) => Some(alloc::format!("Collector[{}{}]", k, sep)),
            Some(HostObj::JdkCollectorFn(k, _, _)) => Some(alloc::format!("Collector[{}]", k)),
            Some(HostObj::JdkAtomic(kind, v)) => Some(match kind.as_str() {
                "bool" => match v { SVal::Bool(true) | SVal::Int(1) => String::from("true"), _ => String::from("false") },
                _ => self.val_to_string(&self.host_value(&v)),
            }),
            Some(HostObj::JdkMap(kv)) => {
                let parts: Vec<String> = kv.iter().map(|(k, v)| alloc::format!("{}={}", self.val_to_string(&self.host_value(k)), self.val_to_string(&self.host_value(v)))).collect();
                Some(alloc::format!("{{{}}}", parts.join(", ")))
            }
            Some(HostObj::JdkThreadLocal(Some(v), _)) => Some(self.val_to_string(&self.host_value(&v))),
            Some(HostObj::JdkTimeUnit(n)) => Some(n.clone()),
            Some(HostObj::JdkUri(u)) => Some(u.clone()),
            Some(HostObj::JdkUrl(u)) => Some(u.clone()),
            Some(HostObj::JdkSqlDate(ms)) => Some(crate::jnetlib::format_date_millis(ms)),
            Some(HostObj::JdkSqlTime(ms)) => Some(crate::jnetlib::format_time_millis(ms)),
            Some(HostObj::JdkSqlTimestamp(ms, ns)) => Some(crate::jnetlib::format_timestamp(ms, ns)),
            Some(HostObj::JdkInetAddr(h, p)) => Some(alloc::format!("{}:{}", h, p)),
            Some(HostObj::JdkByteBuffer(_, _, _)) => Some(String::from("ByteBuffer")),
            Some(HostObj::JdkSocketChannel(_)) => Some(String::from("SocketChannel")),
            Some(HostObj::JdkServerSocketChannel(_)) => Some(String::from("ServerSocketChannel")),
            Some(HostObj::JdkFileChannel(_)) => Some(String::from("FileChannel")),
            Some(HostObj::JdkFileLock(..)) => Some(String::from("FileLock")),
            Some(HostObj::JdkAsyncSocketChannel(_)) => Some(String::from("AsynchronousSocketChannel")),
            Some(HostObj::JdkAsyncServerSocketChannel(_)) => Some(String::from("AsynchronousServerSocketChannel")),
            Some(HostObj::JdkSelector(_, _)) => Some(String::from("Selector")),
            Some(HostObj::JdkSelectionKey(..)) => Some(String::from("SelectionKey")),
            Some(HostObj::JdkAsyncFileChannel(_)) => Some(String::from("AsynchronousFileChannel")),
            Some(HostObj::JdkDatagramPacket(_)) => Some(String::from("DatagramPacket")),
            Some(HostObj::JdkDatagramSocket(_)) => Some(String::from("DatagramSocket")),
            Some(HostObj::JdkByteStr(bytes, off, len)) => {
                let s0 = (off).max(0) as usize;
                let l0 = (len).max(0) as usize;
                let end = (s0 + l0).min(bytes.len());
                Some(String::from_utf8_lossy(&bytes[s0.min(bytes.len())..end]).into_owned())
            }
            Some(HostObj::JdkHttpUrlConn(_, url, _)) => Some(url.clone()),
            Some(HostObj::JdkHttpConn(h)) => Some(h.url.clone()),
            Some(HostObj::JdkLocale(n)) => Some(n.clone()),
            Some(HostObj::JdkCurrency(c)) => Some(c.clone()),
            _ => None,
        }
    }
    fn time_string(&self, t: &TimeObj) -> String {
        use crate::javatimelib as jt;
        match t {
            TimeObj::LocalDate(d) => jt::format_date(*d),
            TimeObj::LocalTime(n) => jt::format_time(*n),
            TimeObj::LocalDateTime(d, n) => jt::format_datetime(*d, *n),
            TimeObj::Instant(s, n) => jt::format_instant(*s, *n),
            TimeObj::Duration(s, n) => jt::format_duration(*s, *n),
            TimeObj::Period(y, m, d) => jt::format_period(*y, *m, *d),
            TimeObj::DayOfWeek(d) => String::from(match d { 1 => "MONDAY", 2 => "TUESDAY", 3 => "WEDNESDAY", 4 => "THURSDAY", 5 => "FRIDAY", 6 => "SATURDAY", _ => "SUNDAY" }),
            TimeObj::Month(m) => String::from(jt::month_name(*m)),
            TimeObj::Path(p) => p.clone(),
            TimeObj::JavaList(xs) => alloc::format!("[{}]", xs.join(", ")),
        }
    }
    fn time_arg(&self, vals: &[SVal], i: usize) -> Option<TimeObj> {
        let v = vals.get(i)?;
        let idx = Self::host_idx(v)?;
        match self.host_objs.get(idx) { Some(HostObj::Time(t)) => Some(t.clone()), _ => None }
    }
    fn time_opt_arg(&self, vals: &[SVal], i: usize) -> Option<TimeObj> {
        let v = vals.get(i)?;
        if let SVal::Str(s) = v { return Some(TimeObj::Path(s.clone())); }
        self.time_arg(vals, i)
    }
    fn val_to_string(&self, v: &SVal) -> String {
        if let Some(s) = self.host_obj_string(v) { return s; }
        if let Some(s) = self.obj_tostr(v) { return s; }
        let v = &self.host_value(v);
        match v {
            SVal::Str(s) => s.clone(),
            SVal::Int(i) => alloc::format!("{}", i),
            SVal::Bool(b) => String::from(if *b { "true" } else { "false" }),
            SVal::Float(f) => alloc::format!("{}", f),
            other => self.deep_resolve(other).show(),
        }
    }
    fn jvm_split_sym(name: &str) -> (String, String, String) {
        // returns (form, owner, member+desc)
        let rest = name.strip_prefix("ext/jvm/").unwrap_or(name);
        if let Some(lp) = rest.find('(') {
            let f = &rest[..lp];
            if matches!(f, "unbox" | "unbox-double" | "box-str" | "box-int" | "unbox-str" | "list-from-obj" | "map-from-obj" | "box" | "null-obj" | "list-to-str" | "map-to-str" | "char-str" | "stream-list" | "stream-adapter" | "obj-to-str" | "stream-intof" | "stream-range"
                | "list-new" | "int-array-of" | "field-get" | "field-set" | "map-put" | "map-compute" | "map-compute2" | "map-merge"
                | "list-get" | "list-set" | "list-remove-obj" | "list-remove-idx" | "list-add-idx" | "map-from-obj"
                | "str-bytes" | "str-from-bytes" | "new-bytes" | "bytes-len" | "byte-get" | "byte-set" | "box-double" | "unbox-double"
                | "monitor-enter" | "monitor-exit" | "monitor-enter-class" | "monitor-exit-class"
                | "monitor-wait" | "monitor-notify"
                | "wall-clock" | "mono-clock" | "unique-int") {
                return (f.to_string(), String::new(), rest.to_string());
            }
        }
        if let Some(body) = rest.strip_prefix("static-field/") {
            if let Some((head, desc)) = body.split_once('|') {
                if let Some(sl) = head.rfind('/') {
                    return (String::from("static-field"), head[..sl].to_string(), alloc::format!("{}|{}", &head[sl + 1..], desc));
                }
            }
        }
        let (form, rest2) = match rest.split_once('/') {
            Some((f, r)) if matches!(f, "new" | "type-method" | "obj-method" | "iface-method" | "static" | "field") => (f.to_string(), r),
            _ => (String::from("static"), rest),
        };
        if form == "new" {
            // `new/<Owner><desc>`: the whole path before `(` is the class name.
            if let Some(lp) = rest2.find('(') {
                return (form, rest2[..lp].to_string(), String::from("<init>") + &rest2[lp..]);
            }
        }
        let (owner, member) = match rest2.find('(') {
            Some(lp) => {
                let head = &rest2[..lp];
                let desc = &rest2[lp..];
                match head.rfind('/') {
                    Some(sl) => (head[..sl].to_string(), alloc::format!("{}{}", &head[sl + 1..], desc)),
                    None => (head.to_string(), desc.to_string()),
                }
            }
            None => (rest2.to_string(), String::new()),
        };
        (form, owner, member)
    }
    /// Unwrap a hosted object value (`HostObj::IntBox` / `StrBuilder`) into a plain `SVal` so the
    /// reference interpreter sees the same value the JVM backend would unbox.
    /// Deeply convert hosted container values (JdkList/JdkMap) into plain interpreter cells so
    /// they print and behave like ordinary lists/dicts.
    fn to_plain_value(&mut self, v: &SVal) -> SVal {
        if let Some(idx) = Self::host_idx(v) {
            match self.host_objs.get(idx) {
                Some(HostObj::JdkList(xs)) | Some(HostObj::JdkStream(xs)) => {
                    let mut out = Vec::new();
                    for x in xs { out.push(self.to_plain_value(&x)); }
                    self.cells.push(SVal::List(out));
                    return SVal::Cell(self.cells.len() - 1);
                }
                Some(HostObj::JdkMap(kv)) => {
                    let mut out = Vec::new();
                    for (k, v) in kv { out.push((self.to_plain_value(&k), self.to_plain_value(&v))); }
                    self.cells.push(SVal::Dict(out));
                    return SVal::Cell(self.cells.len() - 1);
                }
                Some(HostObj::JdkOptional(Some(x))) => return self.to_plain_value(&x),
                _ => {}
            }
        }
        v.clone()
    }
    fn host_value(&self, v: &SVal) -> SVal {
        if let Some(idx) = Self::host_idx(v) {
            match self.host_objs.get(idx) {
                Some(HostObj::IntBox(x)) => return SVal::Int(x),
                Some(HostObj::StrBuilder(s)) => return SVal::Str(s.clone()),
                Some(HostObj::JdkAtomic(_, x)) => return self.host_value(&x),
                Some(HostObj::JdkThreadLocal(Some(x), _)) => return self.host_value(&x),
                Some(HostObj::DoubleBox(f)) => return SVal::Float(f),
                _ => {}
            }
        }
        v.clone()
    }
    fn time_date(&mut self, days: i64) -> SVal { self.host_new(HostObj::Time(TimeObj::LocalDate(days))) }
    fn time_datetime(&mut self, days: i64, nanos: i64) -> SVal { self.host_new(HostObj::Time(TimeObj::LocalDateTime(days, nanos))) }
    fn time_instant(&mut self, sec: i64, nano: i32) -> SVal { self.host_new(HostObj::Time(TimeObj::Instant(sec, nano))) }
    fn time_duration(&mut self, sec: i64, nano: i32) -> SVal { self.host_new(HostObj::Time(TimeObj::Duration(sec, nano))) }
    fn time_period(&mut self, y: i32, m: i32, d: i32) -> SVal { self.host_new(HostObj::Time(TimeObj::Period(y, m, d))) }

    fn int_arg(vals: &[SVal], i: usize) -> i64 {
        vals.get(i).map(|v| match v { SVal::Int(x) => *x, SVal::Float(f) => *f as i64, SVal::Bool(b) => if *b { 1 } else { 0 }, _ => 0 }).unwrap_or(0)
    }

    /// Format a date/time value with a `DateTimeFormatter` pattern (subset: yyyy, MM, dd, HH, mm, ss).
    fn format_pattern(&self, pat: &str, days: i64, nanos_of_day: Option<i64>, instant: Option<(i64, i32)>) -> String {
        use crate::javatimelib as jt;
        let (y, mo, d) = jt::civil_from_days(days);
        let n = nanos_of_day.unwrap_or(0);
        let total_secs = n / jt::NANOS_PER_SEC;
        let h = total_secs / 3600;
        let mi = (total_secs % 3600) / 60;
        let s = total_secs % 60;
        let mut out = String::new();
        let b: Vec<char> = pat.chars().collect();
        let mut i = 0usize;
        while i < b.len() {
            let c = b[i];
            let run = |i: usize, ch: char| -> usize { let mut j = i; while j < b.len() && b[j] == ch { j += 1; } j - i };
            let cnt = run(i, c);
            match c {
                'y' if cnt >= 4 => { out.push_str(&alloc::format!("{:04}", y)); i += cnt; }
                'y' => { out.push_str(&alloc::format!("{:02}", y % 100)); i += cnt; }
                'M' if cnt == 1 => { out.push_str(&alloc::format!("{}", mo)); i += 1; }
                'M' if cnt >= 3 => { out.push_str(jt::month_name(mo)); i += cnt; }
                'M' => { out.push_str(&alloc::format!("{:02}", mo)); i += 2; }
                'd' if cnt == 1 => { out.push_str(&alloc::format!("{}", d)); i += 1; }
                'd' => { out.push_str(&alloc::format!("{:02}", d)); i += 2; }
                'H' => { out.push_str(&alloc::format!("{:02}", h)); i += cnt; }
                'm' => { out.push_str(&alloc::format!("{:02}", mi)); i += cnt; }
                's' => { out.push_str(&alloc::format!("{:02}", s)); i += cnt; }
                'S' => {
                    let frac = alloc::format!("{:09}", n % jt::NANOS_PER_SEC);
                    let take = cnt.min(9);
                    out.push_str(&frac[..take]);
                    i += cnt;
                }
                _ => { out.push(c); i += 1; }
            }
        }
        let _ = instant;
        out
    }

    /// `java.time` / `java.nio.file` static factories (`LocalDate.of`, `Duration.ofSeconds`,
    /// `Paths.get`, `Files.readString`, `DateTimeFormatter.ofPattern`, ...).
    fn time_type_method(&mut self, owner: &str, m: &str, vals: &[SVal]) -> Result<Option<SVal>, SsaError> {
        use crate::javatimelib as jt;
        let str_arg = |i: usize| -> String { match vals.get(i) { Some(SVal::Str(s)) => s.clone(), Some(v) => self.val_to_string(v), None => String::new() } };
        let res: Option<SVal> = match (owner, m) {
            ("LocalDate", "of") => Some(self.time_date(jt::date_of(Self::int_arg(vals, 0), Self::int_arg(vals, 1), Self::int_arg(vals, 2)))),
            ("LocalDate", "parse") => { let s = str_arg(0); jt::parse_date(&s).map(|d| self.time_date(d)) }
            ("LocalDate", "ofEpochDay") => Some(self.time_date(Self::int_arg(vals, 0))),
            ("LocalTime", "of") => {
                let h = Self::int_arg(vals, 0); let mi = Self::int_arg(vals, 1);
                let s = if vals.len() > 2 { Self::int_arg(vals, 2) } else { 0 };
                let n = if vals.len() > 3 { Self::int_arg(vals, 3) } else { 0 };
                Some(self.host_new(HostObj::Time(TimeObj::LocalTime(jt::time_of(h, mi, s, n)))))
            }
            ("LocalTime", "parse") => { let s = str_arg(0); jt::parse_time(&s).map(|n| self.host_new(HostObj::Time(TimeObj::LocalTime(n)))) }
            ("LocalDateTime", "of") => {
                let (y, mo, d) = (Self::int_arg(vals, 0), Self::int_arg(vals, 1), Self::int_arg(vals, 2));
                let h = Self::int_arg(vals, 3); let mi = Self::int_arg(vals, 4);
                let s = if vals.len() > 5 { Self::int_arg(vals, 5) } else { 0 };
                let n = if vals.len() > 6 { Self::int_arg(vals, 6) } else { 0 };
                Some(self.time_datetime(jt::date_of(y, mo, d), jt::time_of(h, mi, s, n)))
            }
            ("LocalDateTime", "parse") => { let s = str_arg(0); jt::parse_datetime(&s).map(|(d, n)| self.time_datetime(d, n)) }
            ("Instant", "ofEpochSecond") => {
                let s = Self::int_arg(vals, 0); let n = if vals.len() > 1 { Self::int_arg(vals, 1) } else { 0 };
                let (sec, nano) = jt::instant_of_epoch_second(s, n);
                Some(self.time_instant(sec, nano))
            }
            ("Instant", "ofEpochMilli") => { let (sec, nano) = jt::instant_of_epoch_milli(Self::int_arg(vals, 0)); Some(self.time_instant(sec, nano)) }
            ("Instant", "parse") => { let s = str_arg(0); jt::parse_instant(&s).map(|(sec, nano)| self.time_instant(sec, nano)) }
            ("Duration", "ofSeconds") | ("Duration", "ofMillis") | ("Duration", "ofNanos") | ("Duration", "ofMinutes") | ("Duration", "ofHours") | ("Duration", "ofDays") => {
                let v = Self::int_arg(vals, 0);
                let extra = if vals.len() > 1 { Self::int_arg(vals, 1) } else { 0 };
                let (sec, nano) = match m {
                    "ofSeconds" => jt::normalize_duration(v, extra),
                    "ofMillis" => jt::normalize_duration(0, v.wrapping_mul(1_000_000)),
                    "ofNanos" => jt::normalize_duration(0, v),
                    "ofMinutes" => jt::normalize_duration(v.wrapping_mul(60), 0),
                    "ofHours" => jt::normalize_duration(v.wrapping_mul(3600), 0),
                    _ => jt::normalize_duration(v.wrapping_mul(86400), 0),
                };
                Some(self.time_duration(sec, nano))
            }
            ("Duration", "parse") => { let s = str_arg(0); jt::parse_duration(&s).map(|(sec, nano)| self.time_duration(sec, nano)) }
            ("Duration", "between") => {
                match (self.time_arg(vals, 0), self.time_arg(vals, 1)) {
                    (Some(TimeObj::Instant(s1, n1)), Some(TimeObj::Instant(s2, n2))) => {
                        let (sec, nano) = jt::normalize_duration(s2.wrapping_sub(s1), (n2 as i64) - (n1 as i64));
                        Some(self.time_duration(sec, nano))
                    }
                    _ => Some(self.time_duration(0, 0)),
                }
            }
            ("Period", "of") => Some(self.time_period(Self::int_arg(vals, 0) as i32, Self::int_arg(vals, 1) as i32, Self::int_arg(vals, 2) as i32)),
            ("Period", "ofDays") => Some(self.time_period(0, 0, Self::int_arg(vals, 0) as i32)),
            ("Period", "ofWeeks") => Some(self.time_period(0, 0, (Self::int_arg(vals, 0) * 7) as i32)),
            ("Period", "ofMonths") => Some(self.time_period(0, Self::int_arg(vals, 0) as i32, 0)),
            ("Period", "ofYears") => Some(self.time_period(Self::int_arg(vals, 0) as i32, 0, 0)),
            ("Period", "parse") => { let s = str_arg(0); jt::parse_period(&s).map(|(y, mo, d)| self.time_period(y, mo, d)) }
            ("DayOfWeek", "of") => Some(self.host_new(HostObj::Time(TimeObj::DayOfWeek(Self::int_arg(vals, 0).clamp(1, 7))))),
            ("Month", "of") => Some(self.host_new(HostObj::Time(TimeObj::Month(Self::int_arg(vals, 0).clamp(1, 12))))),
            ("DateTimeFormatter", "ofPattern") => Some(self.host_new(HostObj::Other(alloc::format!("__fmt:{}", str_arg(0))))),
            ("Paths", "get") | ("Path", "of") => {
                let parts: Vec<String> = (0..vals.len()).map(|i| str_arg(i)).filter(|x| !x.is_empty()).collect();
                Some(self.host_new(HostObj::Time(TimeObj::Path(parts.join("/")))))
            }
            ("Selector", "open") => Some(self.host_new(HostObj::JdkSelector(Vec::new(), Vec::new()))),
            ("ServerSocketChannel", "open") => {
                match crate::httplib::bind(0) {
                    Some((_p, l)) => { self.http_listeners.push(Some(l)); Some(self.host_new(HostObj::JdkServerSocketChannel((self.http_listeners.len() - 1) as i64))) }
                    None => Some(self.host_new(HostObj::JdkServerSocketChannel(-1))),
                }
            }
            ("SocketChannel", "open") => {
                if let Some(a) = vals.first().and_then(Self::host_idx) {
                    if let Some(HostObj::JdkInetAddr(h, p)) = self.host_objs.get(a) {
                        let (h, p) = (h.clone(), p);
                        if let Some(st) = crate::httplib::connect(&h, p) {
                            self.http_streams.push(Some(st));
                            return Ok(Some(self.host_new(HostObj::JdkSocketChannel((self.http_streams.len() - 1) as i64))));
                        }
                    }
                }
                self.http_streams.push(None);
                Some(self.host_new(HostObj::JdkSocketChannel((self.http_streams.len() - 1) as i64)))
            }
            ("FileChannel", "open") => {
                let path = self.time_arg(vals, 0).and_then(|t| match t { TimeObj::Path(p) => Some(p), _ => None }).unwrap_or_else(|| str_arg(0));
                // Option mask encoded by the frontend: CREATE=1, WRITE=2, READ=4, TRUNCATE_EXISTING=8, APPEND=16.
                let mask = Self::int_arg(vals, 1);
                let (read, write, create, truncate, append) = if mask == 0 {
                    (true, false, false, false, false)
                } else {
                    ((mask & 4) != 0 || ((mask & 2) == 0), (mask & 2) != 0, (mask & 1) != 0, (mask & 8) != 0, (mask & 16) != 0)
                };
                match crate::httplib::file_open(&path, read, write, create, truncate, append) {
                    Some(fc) => { self.file_chans.push(Some(fc)); Some(self.host_new(HostObj::JdkFileChannel(self.file_chans.len() - 1))) }
                    None => return Err(SsaError::Msg(alloc::format!("NoSuchFileException: {}", path))),
                }
            }
            ("Files", "exists") => {
                let p = match self.time_arg(vals, 0) { Some(TimeObj::Path(p)) => p, _ => str_arg(0) };
                Some(SVal::Bool(crate::dartlib::file_exists(&p) || crate::dartlib::dir_exists(&p)))
            }
            ("Files", "readString") => {
                let p = self.time_arg(vals, 0).and_then(|t| match t { TimeObj::Path(p) => Some(p), _ => None }).unwrap_or_else(|| str_arg(0));
                Some(SVal::Str(crate::dartlib::file_read(&p)))
            }
            ("Files", "writeString") => {
                let p = self.time_arg(vals, 0).and_then(|t| match t { TimeObj::Path(p) => Some(p), _ => None }).unwrap_or_else(|| str_arg(0));
                let data = str_arg(1);
                let _ = crate::dartlib::file_write(&p, &data, false);
                Some(self.host_new(HostObj::Time(TimeObj::Path(p))))
            }
            ("Files", "readAllLines") => {
                let p = self.time_arg(vals, 0).and_then(|t| match t { TimeObj::Path(p) => Some(p), _ => None }).unwrap_or_else(|| str_arg(0));
                Some(self.host_new(HostObj::Time(TimeObj::JavaList(crate::dartlib::file_lines(&p)))))
            }
            ("Files", "createDirectories") | ("Files", "createDirectory") => {
                let p = self.time_arg(vals, 0).and_then(|t| match t { TimeObj::Path(p) => Some(p), _ => None }).unwrap_or_else(|| str_arg(0));
                let _ = crate::dartlib::dir_create(&p, m == "createDirectories");
                Some(self.host_new(HostObj::Time(TimeObj::Path(p))))
            }
            ("Files", "delete") | ("Files", "deleteIfExists") => {
                let p = self.time_arg(vals, 0).and_then(|t| match t { TimeObj::Path(p) => Some(p), _ => None }).unwrap_or_else(|| str_arg(0));
                let ok = crate::dartlib::file_delete(&p) || crate::dartlib::dir_delete(&p, false);
                Some(SVal::Bool(ok))
            }
            ("Files", "createFile") => {
                let p = self.time_arg(vals, 0).and_then(|t| match t { TimeObj::Path(p) => Some(p), _ => None }).unwrap_or_else(|| str_arg(0));
                if !crate::dartlib::file_exists(&p) { let _ = crate::dartlib::file_write(&p, "", false); }
                Some(self.host_new(HostObj::Time(TimeObj::Path(p))))
            }
            _ => None,
        };
        Ok(res)
    }

    /// `java.time` / `java.nio.file` instance methods on hosted `Time` values.
    fn time_obj_method(&mut self, idx: usize, t: TimeObj, m: &str, args: &[SVal]) -> Result<SVal, SsaError> {
        use crate::javatimelib as jt;
        let ia = |i: usize| Self::int_arg(args, i);
        let other = |this: &Self, i: usize| -> Option<TimeObj> { this.time_arg(args, i) };
        let str_a = |this: &Self, i: usize| -> String { match args.get(i) { Some(SVal::Str(s)) => s.clone(), Some(v) => this.val_to_string(v), None => String::new() } };
        let out: SVal = match &t {
            TimeObj::LocalDate(d) => {
                let d = *d;
                match m {
                    "getYear" => SVal::Int(jt::civil_from_days(d).0),
                    "getMonthValue" => SVal::Int(jt::civil_from_days(d).1),
                    "getDayOfMonth" => SVal::Int(jt::civil_from_days(d).2),
                    "getDayOfYear" => { let (y, mo, dd) = jt::civil_from_days(d); SVal::Int(d - jt::days_from_civil(y, 1, 1) + 1) }
                    "getDayOfWeek" => self.host_new(HostObj::Time(TimeObj::DayOfWeek(jt::day_of_week(d)))),
                    "getMonth" => self.host_new(HostObj::Time(TimeObj::Month(jt::civil_from_days(d).1))),
                    "plusDays" => self.time_date(d + ia(0)),
                    "minusDays" => self.time_date(d - ia(0)),
                    "plusWeeks" => self.time_date(d + ia(0) * 7),
                    "minusWeeks" => self.time_date(d - ia(0) * 7),
                    "plusMonths" => self.time_date(jt::add_months(d, ia(0))),
                    "minusMonths" => self.time_date(jt::add_months(d, -ia(0))),
                    "plusYears" => self.time_date(jt::add_months(d, ia(0) * 12)),
                    "minusYears" => self.time_date(jt::add_months(d, -ia(0) * 12)),
                    "plus" => match other(self, 0) {
                        Some(TimeObj::Period(y, mo, dd)) => self.time_date(jt::add_months(d, (y as i64) * 12 + mo as i64) + dd as i64),
                        _ => self.time_date(d),
                    },
                    "minus" => match other(self, 0) {
                        Some(TimeObj::Period(y, mo, dd)) => self.time_date(jt::add_months(d, -((y as i64) * 12 + mo as i64)) - dd as i64),
                        _ => self.time_date(d),
                    },
                    "isLeapYear" => { let (y, _, _) = jt::civil_from_days(d); SVal::Bool(jt::is_leap(y)) }
                    "lengthOfMonth" => { let (y, mo, _) = jt::civil_from_days(d); SVal::Int(jt::length_of_month(y, mo)) }
                    "lengthOfYear" => { let (y, _, _) = jt::civil_from_days(d); SVal::Int(jt::length_of_year(y)) }
                    "isBefore" | "isAfter" | "isEqual" | "compareTo" => {
                        let o = match other(self, 0) { Some(TimeObj::LocalDate(x)) => x, _ => d };
                        if m == "compareTo" { SVal::Int(if d < o { -1 } else if d > o { 1 } else { 0 }) } else { SVal::Bool(if m == "isBefore" { d < o } else if m == "isAfter" { d > o } else { d == o }) }
                    }
                    "atStartOfDay" => self.time_datetime(d, 0),
                    "atTime" => {
                        let h = ia(0); let mi = ia(1);
                        let s = if args.len() > 2 { ia(2) } else { 0 };
                        let n = if args.len() > 3 { ia(3) } else { 0 };
                        self.time_datetime(d, jt::time_of(h, mi, s, n))
                    }
                    "format" => {
                        let pat = match Self::host_idx(args.first().unwrap_or(&SVal::Unit)).and_then(|j| self.host_objs.get(j)) {
                            Some(HostObj::Other(s)) => s.strip_prefix("__fmt:").map(|x| x.to_string()).unwrap_or_else(|| s.clone()),
                            _ => str_a(self, 0),
                        };
                        SVal::Str(self.format_pattern(&pat, d, None, None))
                    }
                    "toString" => SVal::Str(jt::format_date(d)),
                    _ => SVal::Str(jt::format_date(d)),
                }
            }
            TimeObj::LocalTime(n0) => {
                let n = *n0;
                match m {
                    "getHour" => SVal::Int(n / jt::NANOS_PER_SEC / 3600),
                    "getMinute" => SVal::Int((n / jt::NANOS_PER_SEC % 3600) / 60),
                    "getSecond" => SVal::Int((n / jt::NANOS_PER_SEC) % 60),
                    "getNano" => SVal::Int(n % jt::NANOS_PER_SEC),
                    "plusHours" => self.host_new(HostObj::Time(TimeObj::LocalTime((n + ia(0) * 3600 * jt::NANOS_PER_SEC).rem_euclid(jt::NANOS_PER_DAY)))),
                    "minusHours" => self.host_new(HostObj::Time(TimeObj::LocalTime((n - ia(0) * 3600 * jt::NANOS_PER_SEC).rem_euclid(jt::NANOS_PER_DAY)))),
                    "plusMinutes" => self.host_new(HostObj::Time(TimeObj::LocalTime((n + ia(0) * 60 * jt::NANOS_PER_SEC).rem_euclid(jt::NANOS_PER_DAY)))),
                    "minusMinutes" => self.host_new(HostObj::Time(TimeObj::LocalTime((n - ia(0) * 60 * jt::NANOS_PER_SEC).rem_euclid(jt::NANOS_PER_DAY)))),
                    "plusSeconds" => self.host_new(HostObj::Time(TimeObj::LocalTime((n + ia(0) * jt::NANOS_PER_SEC).rem_euclid(jt::NANOS_PER_DAY)))),
                    "minusSeconds" => self.host_new(HostObj::Time(TimeObj::LocalTime((n - ia(0) * jt::NANOS_PER_SEC).rem_euclid(jt::NANOS_PER_DAY)))),
                    "plusNanos" => self.host_new(HostObj::Time(TimeObj::LocalTime((n + ia(0)).rem_euclid(jt::NANOS_PER_DAY)))),
                    "minusNanos" => self.host_new(HostObj::Time(TimeObj::LocalTime((n - ia(0)).rem_euclid(jt::NANOS_PER_DAY)))),
                    "isBefore" | "isAfter" | "compareTo" => {
                        let o = match other(self, 0) { Some(TimeObj::LocalTime(x)) => x, _ => n };
                        if m == "compareTo" { SVal::Int(if n < o { -1 } else if n > o { 1 } else { 0 }) } else { SVal::Bool(if m == "isBefore" { n < o } else { n > o }) }
                    }
                    "toString" => SVal::Str(jt::format_time(n)),
                    _ => SVal::Str(jt::format_time(n)),
                }
            }
            TimeObj::LocalDateTime(d0, n0) => {
                let (d, n) = (*d0, *n0);
                let split = |total: i64| -> (i64, i64) { (total.div_euclid(jt::NANOS_PER_DAY), total.rem_euclid(jt::NANOS_PER_DAY)) };
                let total = d * jt::NANOS_PER_DAY + n;
                match m {
                    "toLocalDate" => self.time_date(d + n.div_euclid(jt::NANOS_PER_DAY)),
                    "toLocalTime" => self.host_new(HostObj::Time(TimeObj::LocalTime(n.rem_euclid(jt::NANOS_PER_DAY)))),
                    "getYear" => SVal::Int(jt::civil_from_days(d).0),
                    "getMonthValue" => SVal::Int(jt::civil_from_days(d).1),
                    "getDayOfMonth" => SVal::Int(jt::civil_from_days(d).2),
                    "getHour" => SVal::Int(n / jt::NANOS_PER_SEC / 3600),
                    "getMinute" => SVal::Int((n / jt::NANOS_PER_SEC % 3600) / 60),
                    "getSecond" => SVal::Int((n / jt::NANOS_PER_SEC) % 60),
                    "getNano" => SVal::Int(n % jt::NANOS_PER_SEC),
                    "plusHours" => { let (a, b) = split(total + ia(0) * 3600 * jt::NANOS_PER_SEC); self.time_datetime(a, b) }
                    "minusHours" => { let (a, b) = split(total - ia(0) * 3600 * jt::NANOS_PER_SEC); self.time_datetime(a, b) }
                    "plusMinutes" => { let (a, b) = split(total + ia(0) * 60 * jt::NANOS_PER_SEC); self.time_datetime(a, b) }
                    "minusMinutes" => { let (a, b) = split(total - ia(0) * 60 * jt::NANOS_PER_SEC); self.time_datetime(a, b) }
                    "plusSeconds" => { let (a, b) = split(total + ia(0) * jt::NANOS_PER_SEC); self.time_datetime(a, b) }
                    "minusSeconds" => { let (a, b) = split(total - ia(0) * jt::NANOS_PER_SEC); self.time_datetime(a, b) }
                    "plusNanos" => { let (a, b) = split(total + ia(0)); self.time_datetime(a, b) }
                    "plusDays" => self.time_datetime(d + ia(0), n % jt::NANOS_PER_DAY),
                    "minusDays" => self.time_datetime(d - ia(0), n % jt::NANOS_PER_DAY),
                    "plusWeeks" => self.time_datetime(d + ia(0) * 7, n % jt::NANOS_PER_DAY),
                    "plusMonths" => self.time_datetime(jt::add_months(d, ia(0)), n % jt::NANOS_PER_DAY),
                    "minusMonths" => self.time_datetime(jt::add_months(d, -ia(0)), n % jt::NANOS_PER_DAY),
                    "plusYears" => self.time_datetime(jt::add_months(d, ia(0) * 12), n % jt::NANOS_PER_DAY),
                    "minusYears" => self.time_datetime(jt::add_months(d, -ia(0) * 12), n % jt::NANOS_PER_DAY),
                    "plus" => match other(self, 0) {
                        Some(TimeObj::Period(y, mo, dd)) => self.time_datetime(jt::add_months(d, (y as i64) * 12 + mo as i64) + dd as i64, n),
                        Some(TimeObj::Duration(sec, nano)) => {
                            let t2 = total + sec as i64 * jt::NANOS_PER_SEC + nano as i64;
                            let (a, b2) = (t2.div_euclid(jt::NANOS_PER_DAY), t2.rem_euclid(jt::NANOS_PER_DAY));
                            self.time_datetime(a, b2)
                        }
                        _ => self.time_datetime(d, n),
                    },
                    "minus" => match other(self, 0) {
                        Some(TimeObj::Period(y, mo, dd)) => self.time_datetime(jt::add_months(d, -((y as i64) * 12 + mo as i64)) - dd as i64, n),
                        Some(TimeObj::Duration(sec, nano)) => {
                            let t2 = total - sec as i64 * jt::NANOS_PER_SEC - nano as i64;
                            let (a, b2) = (t2.div_euclid(jt::NANOS_PER_DAY), t2.rem_euclid(jt::NANOS_PER_DAY));
                            self.time_datetime(a, b2)
                        }
                        _ => self.time_datetime(d, n),
                    },
                    "isBefore" | "isAfter" | "isEqual" | "compareTo" => {
                        let o = match other(self, 0) { Some(TimeObj::LocalDateTime(a, b)) => a * jt::NANOS_PER_DAY + b, _ => total };
                        if m == "compareTo" { SVal::Int(if total < o { -1 } else if total > o { 1 } else { 0 }) } else { SVal::Bool(if m == "isBefore" { total < o } else if m == "isAfter" { total > o } else { total == o }) }
                    }
                    "format" => {
                        let pat = match Self::host_idx(args.first().unwrap_or(&SVal::Unit)).and_then(|j| self.host_objs.get(j)) {
                            Some(HostObj::Other(s)) => s.strip_prefix("__fmt:").map(|x| x.to_string()).unwrap_or_else(|| s.clone()),
                            _ => str_a(self, 0),
                        };
                        SVal::Str(self.format_pattern(&pat, d, Some(n), None))
                    }
                    "toString" => SVal::Str(jt::format_datetime(d, n)),
                    _ => SVal::Str(jt::format_datetime(d, n)),
                }
            }
            TimeObj::Instant(sec0, nano0) => {
                let (sec, nano) = (*sec0, *nano0);
                let add_dur = |sec: i64, nano: i32, ds: i64, dn: i64| -> (i64, i32) {
                    let total = sec as i128 * jt::NANOS_PER_SEC as i128 + nano as i128 + ds as i128 * jt::NANOS_PER_SEC as i128 + dn as i128;
                    (total.div_euclid(jt::NANOS_PER_SEC as i128) as i64, total.rem_euclid(jt::NANOS_PER_SEC as i128) as i32)
                };
                match m {
                    "getEpochSecond" => SVal::Int(sec),
                    "getNano" => SVal::Int(nano as i64),
                    "toEpochMilli" => SVal::Int(jt::instant_to_epoch_milli(sec, nano)),
                    "plusSeconds" => { let (a, b) = add_dur(sec, nano, ia(0), 0); self.time_instant(a, b) }
                    "minusSeconds" => { let (a, b) = add_dur(sec, nano, -ia(0), 0); self.time_instant(a, b) }
                    "plusMillis" => { let (a, b) = add_dur(sec, nano, 0, ia(0) * 1_000_000); self.time_instant(a, b) }
                    "plusNanos" => { let (a, b) = add_dur(sec, nano, 0, ia(0)); self.time_instant(a, b) }
                    "plus" => match other(self, 0) {
                        Some(TimeObj::Duration(ds, dn)) => { let (a, b) = add_dur(sec, nano, ds, dn as i64); self.time_instant(a, b) }
                        _ => self.time_instant(sec, nano),
                    },
                    "minus" => match other(self, 0) {
                        Some(TimeObj::Duration(ds, dn)) => { let (a, b) = add_dur(sec, nano, -ds, -(dn as i64)); self.time_instant(a, b) }
                        _ => self.time_instant(sec, nano),
                    },
                    "isBefore" | "isAfter" | "compareTo" => {
                        let o = match other(self, 0) { Some(TimeObj::Instant(a, b)) => a as i128 * jt::NANOS_PER_SEC as i128 + b as i128, _ => sec as i128 * jt::NANOS_PER_SEC as i128 + nano as i128 };
                        let this = sec as i128 * jt::NANOS_PER_SEC as i128 + nano as i128;
                        if m == "compareTo" { SVal::Int(if this < o { -1 } else if this > o { 1 } else { 0 }) } else { SVal::Bool(if m == "isBefore" { this < o } else { this > o }) }
                    }
                    "toString" => SVal::Str(jt::format_instant(sec, nano)),
                    _ => SVal::Str(jt::format_instant(sec, nano)),
                }
            }
            TimeObj::Duration(sec0, nano0) => {
                let (sec, nano) = (*sec0, *nano0);
                let total_nanos = sec as i128 * jt::NANOS_PER_SEC as i128 + nano as i128;
                macro_rules! from_total { ($t:expr) => {{ let tt: i128 = $t; let (a, b) = jt::normalize_duration(tt.div_euclid(jt::NANOS_PER_SEC as i128) as i64, tt.rem_euclid(jt::NANOS_PER_SEC as i128) as i64); self.time_duration(a, b) }}; }
                match m {
                    "getSeconds" => SVal::Int(sec),
                    "getNano" => SVal::Int(nano as i64),
                    "toMillis" => SVal::Int((total_nanos / 1_000_000) as i64),
                    "toNanos" => SVal::Int(total_nanos as i64),
                    "toSeconds" => SVal::Int(sec),
                    "toMinutes" => SVal::Int(sec / 60),
                    "toHours" => SVal::Int(sec / 3600),
                    "toDays" => SVal::Int(sec / 86400),
                    "plus" => match other(self, 0) { Some(TimeObj::Duration(s2, n2)) => from_total!(total_nanos + s2 as i128 * jt::NANOS_PER_SEC as i128 + n2 as i128), _ => self.time_duration(sec, nano) },
                    "minus" => match other(self, 0) { Some(TimeObj::Duration(s2, n2)) => from_total!(total_nanos - s2 as i128 * jt::NANOS_PER_SEC as i128 - n2 as i128), _ => self.time_duration(sec, nano) },
                    "plusSeconds" => from_total!(total_nanos + ia(0) as i128 * jt::NANOS_PER_SEC as i128),
                    "plusMinutes" => from_total!(total_nanos + ia(0) as i128 * 60 * jt::NANOS_PER_SEC as i128),
                    "plusHours" => from_total!(total_nanos + ia(0) as i128 * 3600 * jt::NANOS_PER_SEC as i128),
                    "plusDays" => from_total!(total_nanos + ia(0) as i128 * jt::NANOS_PER_DAY as i128),
                    "minusSeconds" => from_total!(total_nanos - ia(0) as i128 * jt::NANOS_PER_SEC as i128),
                    "plusMillis" => from_total!(total_nanos + ia(0) as i128 * 1_000_000),
                    "plusNanos" => from_total!(total_nanos + ia(0) as i128),
                    "multipliedBy" => from_total!(total_nanos * ia(0) as i128),
                    "dividedBy" => from_total!(total_nanos / (ia(0).max(1) as i128)),
                    "negated" => from_total!(-total_nanos),
                    "abs" => from_total!(total_nanos.abs()),
                    "isNegative" => SVal::Bool(total_nanos < 0),
                    "isZero" => SVal::Bool(total_nanos == 0),
                    "toString" => SVal::Str(jt::format_duration(sec, nano)),
                    _ => SVal::Str(jt::format_duration(sec, nano)),
                }
            }
            TimeObj::Period(y0, m0, d0) => {
                let (y, mo, d) = (*y0, *m0, *d0);
                match m {
                    "getYears" => SVal::Int(y as i64),
                    "getMonths" => SVal::Int(mo as i64),
                    "getDays" => SVal::Int(d as i64),
                    "plus" => match other(self, 0) { Some(TimeObj::Period(y2, m2, d2)) => self.time_period(y + y2, mo + m2, d + d2), _ => self.time_period(y, mo, d) },
                    "minus" => match other(self, 0) { Some(TimeObj::Period(y2, m2, d2)) => self.time_period(y - y2, mo - m2, d - d2), _ => self.time_period(y, mo, d) },
                    "plusDays" => self.time_period(y, mo, d + ia(0) as i32),
                    "minusDays" => self.time_period(y, mo, d - ia(0) as i32),
                    "plusMonths" => self.time_period(y, mo + ia(0) as i32, d),
                    "minusMonths" => self.time_period(y, mo - ia(0) as i32, d),
                    "plusYears" => self.time_period(y + ia(0) as i32, mo, d),
                    "minusYears" => self.time_period(y - ia(0) as i32, mo, d),
                    "withYears" => self.time_period(ia(0) as i32, mo, d),
                    "withMonths" => self.time_period(y, ia(0) as i32, d),
                    "withDays" => self.time_period(y, mo, ia(0) as i32),
                    "normalized" => { let total = y * 12 + mo; self.time_period(total / 12, total % 12, d) }
                    "negated" => self.time_period(-y, -mo, -d),
                    "multipliedBy" => { let k = ia(0) as i32; self.time_period(y * k, mo * k, d * k) }
                    "isNegative" => SVal::Bool(y < 0 || mo < 0 || d < 0),
                    "isZero" => SVal::Bool(y == 0 && mo == 0 && d == 0),
                    "toString" => SVal::Str(jt::format_period(y, mo, d)),
                    _ => SVal::Str(jt::format_period(y, mo, d)),
                }
            }
            TimeObj::DayOfWeek(n) => match m {
                "getValue" => SVal::Int(*n),
                "toString" | "name" => SVal::Str(String::from(jt::day_of_week_name(*n))),
                "plus" => self.host_new(HostObj::Time(TimeObj::DayOfWeek((*n - 1 + ia(0)).rem_euclid(7) + 1))),
                "minus" => self.host_new(HostObj::Time(TimeObj::DayOfWeek((*n - 1 - ia(0)).rem_euclid(7) + 1))),
                _ => SVal::Str(String::from(jt::day_of_week_name(*n))),
            },
            TimeObj::Month(n) => match m {
                "getValue" => SVal::Int(*n),
                "toString" | "name" => SVal::Str(String::from(jt::month_name(*n))),
                _ => SVal::Str(String::from(jt::month_name(*n))),
            },
            TimeObj::Path(p) => match m {
                "toString" => SVal::Str(p.clone()),
                "getFileName" => {
                    let last = p.rsplit('/').next().unwrap_or(p).to_string();
                    self.host_new(HostObj::Time(TimeObj::Path(last)))
                }
                "resolve" => {
                    let seg = str_a(self, 0);
                    let joined = if seg.starts_with('/') { seg } else if p.ends_with('/') { alloc::format!("{}{}", p, seg) } else { alloc::format!("{}/{}", p, seg) };
                    self.host_new(HostObj::Time(TimeObj::Path(joined)))
                }
                "getParent" => {
                    let parent = p.rsplit_once('/').map(|(a, _)| a.to_string()).unwrap_or_default();
                    self.host_new(HostObj::Time(TimeObj::Path(parent)))
                }
                _ => {
                    let _ = idx;
                    SVal::Str(p.clone())
                }
            },
            TimeObj::JavaList(xs) => match m {
                "size" => SVal::Int(xs.len() as i64),
                "isEmpty" => SVal::Bool(xs.is_empty()),
                "get" => SVal::Str(xs.get(ia(0).max(0) as usize).cloned().unwrap_or_default()),
                "contains" => SVal::Bool(xs.iter().any(|x| x == &str_a(self, 0))),
                "toString" => SVal::Str(alloc::format!("[{}]", xs.join(", "))),
                _ => SVal::Str(alloc::format!("[{}]", xs.join(", "))),
            },
        };
        self.host_objs.set(idx, HostObj::Time(t));
        Ok(out)
    }

    fn bytes_of_host(&self, v: &SVal) -> Vec<u8> {
        if let Some(fi) = Self::host_idx(v) {
            if let Some(HostObj::JdkByteStr(bs, bo, bl)) = self.host_objs.get(fi) {
                let s0 = bo as usize;
                let l0 = if bl > 0 { bl as usize } else { bs.len().saturating_sub(s0) };
                return bs[s0.min(bs.len())..(s0 + l0).min(bs.len())].to_vec();
            }
        }
        self.host_bytes_arg(v)
    }
    /// Convert a hosted value to bytes: JdkByteStr (raw bytes), SVal::List of ints, or string.
    fn host_bytes_arg(&self, v: &SVal) -> Vec<u8> {
        if let Some(idx) = Self::host_idx(v) {
            if let Some(HostObj::JdkByteStr(bytes, off, len)) = self.host_objs.get(idx) {
                let s0 = (off).max(0) as usize;
                let l0 = if len > 0 { len as usize } else { bytes.len().saturating_sub(s0) };
                let end = (s0 + l0).min(bytes.len());
                return bytes[s0.min(bytes.len())..end].to_vec();
            }
        }
        match self.deep_resolve(v) {
            SVal::List(xs) | SVal::Tuple(xs) | SVal::Agg(xs) => xs.iter().map(|x| x.as_int().unwrap_or(0) as u8).collect(),
            SVal::Str(s) => s.into_bytes(),
            _ => Vec::new(),
        }
    }

    /// Perform a live `HttpURLConnection` request over a real TCP socket.
    fn http_conn_fetch(&mut self, idx: usize) -> Result<(), SsaError> {
        let h = match self.host_objs.get(idx) { Some(HostObj::JdkHttpConn(h)) => h, _ => return Ok(()) };
        if h.fetched { return Ok(()); }
        let u = crate::jnetlib::parse_uri(&h.url);
        let host = if u.host.is_empty() { String::from("127.0.0.1") } else { u.host.clone() };
        let port = if u.port > 0 { u.port } else if u.scheme == "https" { 443 } else { 80 };
        let mut path = if u.path.is_empty() { String::from("/") } else { u.path.clone() };
        if let Some(q) = &u.query { path.push('?'); path.push_str(q); }
        let mut req = alloc::format!("{} {} HTTP/1.1\r\nHost: {}:{}\r\nConnection: close\r\n", h.method, path, host, port);
        for (k, v) in &h.req_headers { req.push_str(&alloc::format!("{}: {}\r\n", k, v)); }
        if h.do_output || !h.body.is_empty() {
            req.push_str(&alloc::format!("Content-Length: {}\r\n", h.body.len()));
        }
        req.push_str("\r\n");
        let mut code = 0i64;
        let mut resp_body: Vec<u8> = Vec::new();
        let mut resp_headers: Vec<(String, String)> = Vec::new();
        if u.scheme == "https" {
            // Live TLS request via the host curl (system trust store / SSL_CERT_FILE).
            if let Some(raw) = crate::httplib::https_fetch(&h.method, &h.url, &h.req_headers, &h.body) {
                if let Some((c, hs, b)) = crate::httplib::parse_response(&raw) {
                    code = c; resp_headers = hs; resp_body = b;
                }
            }
        } else if let Some(mut stream) = crate::httplib::connect(&host, port) {
            crate::httplib::send_all(&mut stream, req.as_bytes());
            if !h.body.is_empty() { crate::httplib::send_all(&mut stream, &h.body); }
            if let Some((c, hs, b)) = crate::httplib::read_response(&mut stream) {
                code = c; resp_headers = hs; resp_body = b;
            }
            crate::httplib::close(&mut stream);
        }
        self.host_objs.update(idx, |o| if let HostObj::JdkHttpConn(slot) = o {
            slot.fetched = true; slot.code = code; slot.resp_body = resp_body; slot.resp_headers = resp_headers;
        });
        Ok(())
    }
    fn coerce_atomic(kind: &str, v: SVal) -> SVal {
        match kind {
            "bool" => SVal::Bool(match v { SVal::Bool(b) => b, SVal::Int(i) => i != 0, _ => false }),
            "ref" => v,
            _ => SVal::Int(match v { SVal::Int(i) => i, SVal::Bool(b) => if b { 1 } else { 0 }, _ => 0 }),
        }
    }

    /// Resolve a host handle to an item list for stream/list operations.
    fn host_list_items(&self, v: &SVal) -> Vec<SVal> {
        if let Some(idx) = Self::host_idx(v) {
            match self.host_objs.get(idx) {
                Some(HostObj::JdkStream(xs)) | Some(HostObj::JdkList(xs)) => return xs.clone(),
                Some(HostObj::HashMap(kv)) => return kv.iter().map(|(k, v)| SVal::List(alloc::vec![self.host_value(k), self.host_value(v)])).collect(),
                Some(HostObj::HashSet(xs)) => return xs.clone(),
                Some(HostObj::JdkOptional(Some(x))) | Some(HostObj::JdkOptionalInt(Some(x))) => return alloc::vec![x.clone()],
                _ => {}
            }
        }
        let r = self.deep_resolve(v);
        match r { SVal::List(xs) => xs, SVal::Tuple(xs) => xs, other => alloc::vec![other] }
    }

    /// Start `runnable` on a real host OS thread (used by the `Thread.Builder` / virtual-thread
    /// paths); returns a `JdkThreadSlotEx` handle value.
    fn start_slot_thread(&mut self, name: String, runnable: SVal, is_virtual: bool) -> SVal {
        let clo = if let Some(i) = Self::host_idx(&runnable) {
            match self.host_objs.get(i) { Some(HostObj::JdkFn(c)) => c, _ => runnable.clone() }
        } else { runnable.clone() };
        if !matches!(clo, SVal::Unit | SVal::Int(0)) {
            if let Some(prog) = self.cur_prog {
                let prog_ref = unsafe { &*prog };
                match self.spawn_jvm_thread_kind(prog_ref, &clo, name.clone(), is_virtual) {
                    Some(slot) => return self.host_new(HostObj::JdkThreadSlotEx(name, runnable, true, slot + 1, is_virtual)),
                    None => { let _ = unsafe { self.jvm_call_closure(prog_ref, &clo, &[]) }; }
                }
            }
        }
        self.host_new(HostObj::JdkThreadSlotEx(name, runnable, true, 0, is_virtual))
    }

    /// Spawn a real host OS thread (jamo `Thread.start()` / `ExecutorService.submit`) that runs
    /// the closure `(fi, caps)` on a worker interpreter sharing the identity heaps and hosted
    /// object table. Returns a slot index into `kt_threads` (used as a `JdkThread` / `JdkFuture`
    /// state) — the caller joins or polls it.
    #[cfg(not(target_arch = "wasm32"))]
    fn spawn_jvm_thread(&mut self, prog: &Program, clo: &SVal, name: String) -> Option<usize> {
        self.spawn_jvm_thread_kind(prog, clo, name, false)
    }

    /// Spawn a JVM worker thread, with `is_virtual` marking Java virtual threads (jamo
    /// `Thread.ofVirtual()` / `Thread.startVirtualThread`).
    #[cfg(not(target_arch = "wasm32"))]
    fn spawn_jvm_thread_kind(&mut self, prog: &Program, clo: &SVal, name: String, is_virtual: bool) -> Option<usize> {
        let (fi, caps) = match clo {
            SVal::Clo(fi, caps) => (*fi, caps.clone()),
            SVal::Thunk(fi, caps) => (*fi, caps.clone()),
            _ => return None,
        };
        if self.worker_prog.is_none() { self.worker_prog = Some(alloc::sync::Arc::new(prog.clone())); }
        let pr = self.worker_prog.clone().unwrap();
        let idx = crate::kt_threads::spawn_kind(self, pr, fi, caps, name, true, is_virtual);
        Some(idx)
    }
    #[cfg(target_arch = "wasm32")]
    fn spawn_jvm_thread(&mut self, _prog: &Program, _clo: &SVal, _name: String) -> Option<usize> { None }
    #[cfg(target_arch = "wasm32")]
    fn spawn_jvm_thread_kind(&mut self, _prog: &Program, _clo: &SVal, _name: String, _is_virtual: bool) -> Option<usize> { None }

    fn jvm_call_closure(&mut self, prog: &Program, clo: &SVal, args: &[SVal]) -> Result<SVal, SsaError> {
        let (fi, mut full) = match clo {
            SVal::Clo(fi, caps) => (*fi, caps.clone()),
            SVal::Thunk(fi, caps) => (*fi, caps.clone()),
            SVal::Str(name) => match prog.funcs.iter().position(|g| g.name == *name) {
                Some(i) => (i as u16, Vec::new()),
                None => return Err(SsaError::Type("apply non-closure".into())),
            },
            _ => return Err(SsaError::Type("apply non-closure".into())),
        };
        full.extend(args.iter().cloned());
        self.call(prog, fi, &full)
    }

    fn jvm_word(v: &SVal) -> SVal {
        match v {
            SVal::Unit => SVal::Int(0),
            other => other.clone(),
        }
    }

    /// Hosted JDBC (`java.sql.DriverManager`/`Connection`/`Statement`/`PreparedStatement`/
    /// `ResultSet`/`ResultSetMetaData`) backed by the real host SQLite engine.
    fn jdbc_extern(&mut self, form: &str, owner: &str, member: &str, vals: &[SVal]) -> Result<SVal, SsaError> {
        let m = match member.find('(') { Some(p) => &member[..p], None => member };
        let arg_str = |this: &Self, i: usize| -> String {
            match vals.get(i) {
                Some(SVal::Str(x)) => x.clone(),
                Some(v) => this.val_to_string(v),
                None => String::new(),
            }
        };
        let to_sqlval = |v: &SVal| -> crate::sqllib::SqlVal {
            match self.host_value(v) {
                SVal::Str(s) => crate::sqllib::SqlVal::Text(s),
                SVal::Int(i) => crate::sqllib::SqlVal::Int(i),
                SVal::Float(f) => crate::sqllib::SqlVal::Float(f),
                SVal::Bool(b) => crate::sqllib::SqlVal::Int(if b { 1 } else { 0 }),
                SVal::Unit => crate::sqllib::SqlVal::Null,
                other => crate::sqllib::SqlVal::Text(self.val_to_string(&other)),
            }
        };
        let from_sqlval = |v: &crate::sqllib::SqlVal| -> SVal {
            match v {
                crate::sqllib::SqlVal::Null => SVal::Unit,
                crate::sqllib::SqlVal::Int(i) => SVal::Int(*i),
                crate::sqllib::SqlVal::Float(f) => SVal::Float(*f),
                crate::sqllib::SqlVal::Text(s) => SVal::Str(s.clone()),
            }
        };
        // Build a structured JDBC error: `SQLException|<tag>|<code>|<state>|<message>`. The
        // `CallExtern` handler turns it into a pending `SQLException` object so `catch
        // (SQLException e)` works and `getMessage`/`getErrorCode`/`getSQLState` see real values.
        fn sql_err(this: &Interp, conn: usize, raw: &str) -> SsaError {
            let product = this.sql_conns.get(conn).and_then(|c| c.as_ref()).map(|d| d.product_name()).unwrap_or("SQLite");
            if product == "SQLite" {
                let (code, msg) = if raw.contains("UNIQUE constraint failed") {
                    (19, alloc::format!("[SQLITE_CONSTRAINT_UNIQUE] A UNIQUE constraint failed ({})", raw))
                } else if raw.contains("NOT NULL constraint failed") {
                    (19, alloc::format!("[SQLITE_CONSTRAINT_NOTNULL] A NOT NULL constraint failed ({})", raw))
                } else if raw.contains("PRIMARY KEY constraint failed") {
                    (19, alloc::format!("[SQLITE_CONSTRAINT_PRIMARYKEY] A PRIMARY KEY constraint failed ({})", raw))
                } else {
                    (1, alloc::format!("[SQLITE_ERROR] SQL error or missing database ({})", raw))
                };
                SsaError::Msg(alloc::format!("SQLException|SQLiteException|{}|null|{}", code, msg))
            } else {
                SsaError::Msg(alloc::format!("SQLException|SQLException|0|null|{}", raw))
            }
        }
        // Statement execution helper: returns (SqlResult) or maps SQLite errors.
        fn run_stmt(this: &mut Interp, stmt_idx: usize, sql_override: Option<&str>) -> Result<crate::sqllib::SqlResult, SsaError> {
            let st = this.sql_stmts.get(stmt_idx).cloned().unwrap_or_default();
            let conn = st.conn;
            let sql = sql_override.map(|x| x.to_string()).or(st.prepared_sql.clone()).unwrap_or_default();
            let params = st.params.clone();
            let db = this.sql_conns.get_mut(conn).and_then(|c| c.as_mut());
            match db {
                Some(db) => match db.exec_mut(&sql, &params) {
                    Ok(r) => Ok(r),
                    Err(e) => Err(sql_err(this, conn, &e)),
                },
                None => Err(SsaError::Msg(String::from("SQLException|SQLException|0|null|connection closed"))),
            }
        }
        match (form, owner, m) {
            ("type-method" | "static", "DriverManager", "getConnection") => {
                let url = arg_str(self, 0);
                let db = match crate::sqllib::open_url(&url) {
                    Ok(d) => d,
                    Err(e) => return Err(SsaError::Msg(alloc::format!("SQLException|SQLException|0|null|{}", e))),
                };
                self.sql_conns.push(Some(db));
                self.sql_auto_commit.push(true);
                self.sql_urls.push(url.clone());
                let idx = self.sql_conns.len() - 1;
                Ok(self.host_new(HostObj::JdkSqlConn(idx)))
            }
            ("type-method" | "static", "Class", "forName") => {
                // JDBC driver registration (`Class.forName("org.sqlite.JDBC")`) is a no-op: the
                // SQLite backend is built in.
                Ok(SVal::Unit)
            }
            ("obj-method" | "iface-method", "Connection", "createStatement") => {
                let Some(idx) = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)) else { return Err(SsaError::Msg(String::from("SQLException: bad connection"))); };
                let cidx = match self.host_objs.get(idx) { Some(HostObj::JdkSqlConn(c)) => c, _ => return Err(SsaError::Msg(String::from("SQLException: bad connection"))) };
                self.sql_stmts.push(SqlStmtState { conn: cidx, prepared_sql: None, params: Vec::new(), closed: false, last_changes: -1, last_rs: None });
                let sidx = self.sql_stmts.len() - 1;
                Ok(self.host_new(HostObj::JdkSqlStmt(sidx)))
            }
            ("obj-method" | "iface-method", "Connection", "prepareStatement") => {
                let Some(idx) = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)) else { return Err(SsaError::Msg(String::from("SQLException|SQLException|0|null|bad connection"))); };
                let cidx = match self.host_objs.get(idx) { Some(HostObj::JdkSqlConn(c)) => c, _ => return Err(SsaError::Msg(String::from("SQLException|SQLException|0|null|bad connection"))) };
                let sql = arg_str(self, 1);
                self.sql_stmts.push(SqlStmtState { conn: cidx, prepared_sql: Some(sql), params: Vec::new(), closed: false, last_changes: -1, last_rs: None });
                let sidx = self.sql_stmts.len() - 1;
                Ok(self.host_new(HostObj::JdkSqlStmt(sidx)))
            }
            ("obj-method" | "iface-method", "Connection", "prepareCall") => {
                let Some(idx) = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)) else { return Err(SsaError::Msg(String::from("SQLException|SQLException|0|null|bad connection"))); };
                let cidx = match self.host_objs.get(idx) { Some(HostObj::JdkSqlConn(c)) => c, _ => return Err(SsaError::Msg(String::from("SQLException|SQLException|0|null|bad connection"))) };
                let is_sqlite = self.sql_conns.get(cidx).and_then(|c| c.as_ref()).map(|d| d.product_name() == "SQLite").unwrap_or(true);
                if is_sqlite {
                    return Err(SsaError::Msg(String::from("SQLException|SQLiteException|0|null|SQLite does not support Stored Procedures")));
                }
                let sql = arg_str(self, 1);
                self.sql_stmts.push(SqlStmtState { conn: cidx, prepared_sql: Some(sql), params: Vec::new(), closed: false, last_changes: -1, last_rs: None });
                let sidx = self.sql_stmts.len() - 1;
                Ok(self.host_new(HostObj::JdkSqlStmt(sidx)))
            }
            ("obj-method" | "iface-method", "Connection", "close") => {
                if let Some(idx) = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)) {
                    if let Some(HostObj::JdkSqlConn(c)) = self.host_objs.get(idx) {
                        if let Some(slot) = self.sql_conns.get_mut(c) { if let Some(db) = slot { db.close(); } *slot = None; }
                        if let Some(a) = self.sql_auto_commit.get_mut(c) { *a = true; }
                    }
                }
                Ok(SVal::Unit)
            }
            ("obj-method" | "iface-method", "Connection", "isClosed") => {
                let closed = match Self::host_idx(vals.first().unwrap_or(&SVal::Unit)).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkSqlConn(c)) => Some(c), _ => None }) {
                    Some(c) => !matches!(self.sql_conns.get(c), Some(Some(_))),
                    None => true,
                };
                Ok(SVal::Bool(closed))
            }
            ("obj-method" | "iface-method", "Connection", "setAutoCommit") => {
                let Some(idx) = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)) else { return Err(SsaError::Msg(String::from("SQLException|SQLException|0|null|bad connection"))); };
                let cidx = match self.host_objs.get(idx) { Some(HostObj::JdkSqlConn(c)) => c, _ => return Err(SsaError::Msg(String::from("SQLException|SQLException|0|null|bad connection"))) };
                let want = match vals.get(1) { Some(SVal::Bool(b)) => *b, Some(v) => v.truthy(), None => true };
                let cur = self.sql_auto_commit.get(cidx).copied().unwrap_or(true);
                if cur != want {
                    let sql = if want { "COMMIT" } else { "BEGIN" };
                    let db = self.sql_conns.get_mut(cidx).and_then(|c| c.as_mut());
                    let r = match db { Some(db) => db.exec_mut(sql, &[]), None => Err(String::from("connection closed")) };
                    if let Err(e) = r { return Err(sql_err(self, cidx, &e)); }
                    if let Some(a) = self.sql_auto_commit.get_mut(cidx) { *a = want; }
                }
                Ok(SVal::Unit)
            }
            ("obj-method" | "iface-method", "Connection", "getAutoCommit") => {
                let auto = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkSqlConn(c)) => Some(c), _ => None })
                    .and_then(|c| self.sql_auto_commit.get(c).copied()).unwrap_or(true);
                Ok(SVal::Bool(auto))
            }
            ("obj-method" | "iface-method", "Connection", "setSavepoint") => {
                let Some(idx) = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)) else { return Err(SsaError::Msg(String::from("SQLException|SQLException|0|null|bad connection"))); };
                let cidx = match self.host_objs.get(idx) { Some(HostObj::JdkSqlConn(c)) => c, _ => return Err(SsaError::Msg(String::from("SQLException|SQLException|0|null|bad connection"))) };
                if self.sql_auto_commit.get(cidx).copied().unwrap_or(true) {
                    return Err(SsaError::Msg(String::from("SQLException|SQLiteException|0|null|database in auto-commit mode")));
                }
                self.sql_sp_seq += 1;
                let name = alloc::format!("sp_{}", self.sql_sp_seq);
                let db = self.sql_conns.get_mut(cidx).and_then(|c| c.as_mut());
                let r = match db { Some(db) => db.exec_mut(&alloc::format!("SAVEPOINT {}", name), &[]), None => Err(String::from("connection closed")) };
                if let Err(e) = r { return Err(sql_err(self, cidx, &e)); }
                self.sql_savepoints.push((cidx, name));
                Ok(self.host_new(HostObj::JdkSqlSavepoint(self.sql_savepoints.len() - 1)))
            }
            ("obj-method" | "iface-method", "Connection", "getMetaData") => {
                let Some(idx) = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)) else { return Err(SsaError::Msg(String::from("SQLException: bad connection"))); };
                let cidx = match self.host_objs.get(idx) { Some(HostObj::JdkSqlConn(c)) => c, _ => return Err(SsaError::Msg(String::from("SQLException: bad connection"))) };
                Ok(self.host_new(HostObj::JdkSqlDbMeta(cidx)))
            }
            ("obj-method" | "iface-method", "DatabaseMetaData", "getDatabaseProductName") => {
                let name = match Self::host_idx(vals.first().unwrap_or(&SVal::Unit)).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkSqlDbMeta(c)) => Some(c), _ => None }) {
                    Some(c) => self.sql_conns.get(c).and_then(|d| d.as_ref()).map(|d| d.product_name()).unwrap_or("SQLite"),
                    None => "SQLite",
                };
                Ok(SVal::Str(String::from(name)))
            }
            ("obj-method" | "iface-method", "DatabaseMetaData", "getDatabaseProductVersion") => {
                let v = match Self::host_idx(vals.first().unwrap_or(&SVal::Unit)).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkSqlDbMeta(c)) => Some(c), _ => None }) {
                    Some(c) => match self.sql_conns.get(c).and_then(|d| d.as_ref()) {
                        Some(db) if db.product_name() == "PostgreSQL" => {
                            // Real server version: `SHOW server_version` via the same libpq connection.
                            match db.exec("show server_version", &[]) { Ok(r) => r.rows.first().and_then(|row| row.first()).map(|v| match v { crate::sqllib::SqlVal::Text(s) => s.clone(), other => alloc::format!("{:?}", other) }).unwrap_or_else(|| String::from("")), Err(_) => String::from("") }
                        }
                        Some(db) if db.product_name() == "H2" => String::from("2.2.224 (2023-09-17)"),
                        Some(db) if db.product_name() == "MariaDB" => {
                            match db.exec("select version()", &[]) { Ok(r) => r.rows.first().and_then(|row| row.first()).map(|v| match v { crate::sqllib::SqlVal::Text(s) => s.clone(), other => alloc::format!("{:?}", other) }).unwrap_or_default(), Err(_) => String::new() }
                        }
                        Some(_) => String::from("3.46.1"),
                        None => String::from("3"),
                    },
                    None => String::from("3"),
                };
                Ok(SVal::Str(v))
            }
            ("obj-method" | "iface-method", "DatabaseMetaData", "getDriverName") => {
                let n = match Self::host_idx(vals.first().unwrap_or(&SVal::Unit)).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkSqlDbMeta(c)) => Some(c), _ => None }) {
                    Some(c) => match self.sql_conns.get(c).and_then(|d| d.as_ref()) { Some(db) if db.product_name() == "PostgreSQL" => "PostgreSQL JDBC Driver", Some(db) if db.product_name() == "H2" => "H2 JDBC Driver", Some(db) if db.product_name() == "MariaDB" => "MariaDB Connector/J", Some(_) => "SQLite JDBC", None => "SQLite JDBC" },
                    None => "SQLite JDBC",
                };
                Ok(SVal::Str(String::from(n)))
            }
            ("obj-method" | "iface-method", "DatabaseMetaData", "getDriverVersion") => {
                let v = match Self::host_idx(vals.first().unwrap_or(&SVal::Unit)).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkSqlDbMeta(c)) => Some(c), _ => None }) {
                    Some(c) => match self.sql_conns.get(c).and_then(|d| d.as_ref()) { Some(db) if db.product_name() == "PostgreSQL" => "42.7.4", Some(db) if db.product_name() == "H2" => "2.2.224 (2023-09-17)", Some(db) if db.product_name() == "MariaDB" => "3.5.1", Some(_) => "3.46.1.3", None => "3" },
                    None => "3",
                };
                Ok(SVal::Str(String::from(v)))
            }
            ("obj-method" | "iface-method", "DatabaseMetaData", "getURL") => {
                let url = match Self::host_idx(vals.first().unwrap_or(&SVal::Unit)).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkSqlDbMeta(c)) => Some(c), _ => None }) {
                    Some(c) => self.sql_urls.get(c).cloned().unwrap_or_else(|| String::from("jdbc:sqlite::memory:")),
                    None => String::from("jdbc:sqlite::memory:"),
                };
                Ok(SVal::Str(url))
            }
            ("obj-method" | "iface-method", "DatabaseMetaData", "getUserName") => Ok(SVal::Str(String::new())),
            ("obj-method" | "iface-method", "DatabaseMetaData", "getDatabaseMajorVersion") => {
                let n = match Self::host_idx(vals.first().unwrap_or(&SVal::Unit)).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkSqlDbMeta(c)) => Some(c), _ => None }) {
                    Some(c) => match self.sql_conns.get(c).and_then(|d| d.as_ref()) {
                        Some(db) if db.product_name() == "PostgreSQL" => {
                            match db.exec("show server_version_num", &[]) { Ok(r) => r.rows.first().and_then(|row| row.first()).map(|v| match v { crate::sqllib::SqlVal::Int(i) => (*i / 10000) as i64, crate::sqllib::SqlVal::Text(s) => s.parse::<i64>().map(|i| i / 10000).unwrap_or(18), _ => 18 }).unwrap_or(18), Err(_) => 18 }
                        }
                        Some(db) if db.product_name() == "H2" => 2,
                        Some(db) if db.product_name() == "MariaDB" => {
                            let v = match db.exec("select version()", &[]) { Ok(r) => r.rows.first().and_then(|row| row.first()).map(|x| match x { crate::sqllib::SqlVal::Text(s) => s.clone(), _ => String::new() }).unwrap_or_default(), Err(_) => String::new() };
                            v.split('.').next().and_then(|s| s.parse::<i64>().ok()).unwrap_or(11) / 1
                        }
                        Some(_) => 3,
                        None => 3,
                    },
                    None => 3,
                };
                Ok(SVal::Int(n))
            }
            ("obj-method" | "iface-method", "DatabaseMetaData", "getDatabaseMinorVersion") => {
                let n = match Self::host_idx(vals.first().unwrap_or(&SVal::Unit)).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkSqlDbMeta(c)) => Some(c), _ => None }) {
                    Some(c) => match self.sql_conns.get(c).and_then(|d| d.as_ref()) {
                        Some(db) if db.product_name() == "PostgreSQL" => {
                            match db.exec("show server_version_num", &[]) { Ok(r) => r.rows.first().and_then(|row| row.first()).map(|v| match v { crate::sqllib::SqlVal::Int(i) => (*i % 10000) as i64, crate::sqllib::SqlVal::Text(s) => s.parse::<i64>().map(|i| i % 10000).unwrap_or(7), _ => 7 }).unwrap_or(7), Err(_) => 7 }
                        }
                        Some(db) if db.product_name() == "H2" => 2,
                        Some(db) if db.product_name() == "MariaDB" => {
                            let v = match db.exec("select version()", &[]) { Ok(r) => r.rows.first().and_then(|row| row.first()).map(|x| match x { crate::sqllib::SqlVal::Text(s) => s.clone(), _ => String::new() }).unwrap_or_default(), Err(_) => String::new() };
                            v.split('.').nth(1).and_then(|s| s.parse::<i64>().ok()).unwrap_or(8)
                        }
                        Some(_) => 46,
                        None => 46,
                    },
                    None => 46,
                };
                Ok(SVal::Int(n))
            }
            ("obj-method" | "iface-method", "DatabaseMetaData", "getDriverMajorVersion") => {
                let is_pg = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkSqlDbMeta(c)) => Some(c), _ => None })
                    .and_then(|c| self.sql_conns.get(c).and_then(|d| d.as_ref()).map(|d| d.product_name())).unwrap_or("SQLite");
                Ok(SVal::Int(if is_pg == "PostgreSQL" { 42 } else if is_pg == "H2" { 2 } else if is_pg == "MariaDB" { 3 } else { 3 }))
            }
            ("obj-method" | "iface-method", "DatabaseMetaData", "getDriverMinorVersion") => {
                let is_pg = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkSqlDbMeta(c)) => Some(c), _ => None })
                    .and_then(|c| self.sql_conns.get(c).and_then(|d| d.as_ref()).map(|d| d.product_name())).unwrap_or("SQLite");
                Ok(SVal::Int(if is_pg == "PostgreSQL" { 7 } else if is_pg == "H2" { 2 } else if is_pg == "MariaDB" { 5 } else { 46 }))
            }
            ("obj-method" | "iface-method", "Connection", "commit") => {
                let Some(idx) = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)) else { return Err(SsaError::Msg(String::from("SQLException|SQLException|0|null|bad connection"))); };
                let cidx = match self.host_objs.get(idx) { Some(HostObj::JdkSqlConn(c)) => c, _ => return Err(SsaError::Msg(String::from("SQLException|SQLException|0|null|bad connection"))) };
                if !self.sql_auto_commit.get(cidx).copied().unwrap_or(true) {
                    let db = self.sql_conns.get_mut(cidx).and_then(|c| c.as_mut());
                    let r = match db { Some(db) => db.exec_mut("COMMIT", &[]).and_then(|_| db.exec_mut("BEGIN", &[])), None => Err(String::from("connection closed")) };
                    if let Err(e) = r { return Err(sql_err(self, cidx, &e)); }
                }
                Ok(SVal::Unit)
            }
            ("obj-method" | "iface-method", "Connection", "rollback") if vals.len() == 2 => {
                let Some(idx) = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)) else { return Err(SsaError::Msg(String::from("SQLException|SQLException|0|null|bad connection"))); };
                let cidx = match self.host_objs.get(idx) { Some(HostObj::JdkSqlConn(c)) => c, _ => return Err(SsaError::Msg(String::from("SQLException|SQLException|0|null|bad connection"))) };
                let sp = Self::host_idx(vals.get(1).unwrap_or(&SVal::Unit)).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkSqlSavepoint(sp)) => Some(sp), _ => None });
                let Some(sp) = sp else { return Err(SsaError::Msg(String::from("SQLException|SQLException|0|null|bad savepoint"))); };
                let name = self.sql_savepoints.get(sp).map(|(_, n)| n.clone()).unwrap_or_default();
                let db = self.sql_conns.get_mut(cidx).and_then(|c| c.as_mut());
                let r = match db { Some(db) => db.exec_mut(&alloc::format!("ROLLBACK TO SAVEPOINT {}", name), &[]).and_then(|_| db.exec_mut(&alloc::format!("RELEASE SAVEPOINT {}", name), &[])), None => Err(String::from("connection closed")) };
                if let Err(e) = r { return Err(sql_err(self, cidx, &e)); }
                Ok(SVal::Unit)
            }
            ("obj-method" | "iface-method", "Connection", "rollback") => {
                let Some(idx) = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)) else { return Err(SsaError::Msg(String::from("SQLException|SQLException|0|null|bad connection"))); };
                let cidx = match self.host_objs.get(idx) { Some(HostObj::JdkSqlConn(c)) => c, _ => return Err(SsaError::Msg(String::from("SQLException|SQLException|0|null|bad connection"))) };
                if self.sql_auto_commit.get(cidx).copied().unwrap_or(true) {
                    return Err(SsaError::Msg(String::from("SQLException|SQLiteException|0|null|database in auto-commit mode")));
                }
                let db = self.sql_conns.get_mut(cidx).and_then(|c| c.as_mut());
                let r = match db { Some(db) => db.exec_mut("ROLLBACK", &[]).and_then(|_| db.exec_mut("BEGIN", &[])), None => Err(String::from("connection closed")) };
                if let Err(e) = r { return Err(sql_err(self, cidx, &e)); }
                Ok(SVal::Unit)
            }
            ("obj-method" | "iface-method", "Statement" | "PreparedStatement" | "CallableStatement", "close") => {
                if let Some(idx) = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)) {
                    if let Some(HostObj::JdkSqlStmt(s)) = self.host_objs.get(idx) {
                        if let Some(st) = self.sql_stmts.get_mut(s) { st.closed = true; }
                    }
                }
                Ok(SVal::Unit)
            }
            ("obj-method" | "iface-method", "Statement" | "PreparedStatement" | "CallableStatement", "isClosed") => {
                let closed = match Self::host_idx(vals.first().unwrap_or(&SVal::Unit)).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkSqlStmt(s)) => Some(s), _ => None }) {
                    Some(s) => self.sql_stmts.get(s).map(|x| x.closed).unwrap_or(true),
                    None => true,
                };
                Ok(SVal::Bool(closed))
            }
            ("obj-method" | "iface-method", "Statement" | "PreparedStatement" | "CallableStatement", "setInt" | "setLong") => {
                let Some(idx) = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)) else { return Ok(SVal::Unit); };
                let p = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(1).max(1) as usize;
                let v = vals.get(2).and_then(|v| v.as_int().ok()).unwrap_or(0);
                if let Some(HostObj::JdkSqlStmt(s)) = self.host_objs.get(idx) {
                    if let Some(st) = self.sql_stmts.get_mut(s) {
                        if st.params.len() < p { st.params.resize(p, crate::sqllib::SqlVal::Null); }
                        st.params[p - 1] = crate::sqllib::SqlVal::Int(v);
                    }
                }
                Ok(SVal::Unit)
            }
            ("obj-method" | "iface-method", "Statement" | "PreparedStatement" | "CallableStatement", "setDouble" | "setFloat") => {
                let Some(idx) = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)) else { return Ok(SVal::Unit); };
                let p = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(1).max(1) as usize;
                let v = match vals.get(2) { Some(SVal::Float(f)) => *f, Some(v) => v.as_int().map(|i| i as f64).unwrap_or(0.0), None => 0.0 };
                if let Some(HostObj::JdkSqlStmt(s)) = self.host_objs.get(idx) {
                    if let Some(st) = self.sql_stmts.get_mut(s) {
                        if st.params.len() < p { st.params.resize(p, crate::sqllib::SqlVal::Null); }
                        st.params[p - 1] = crate::sqllib::SqlVal::Float(v);
                    }
                }
                Ok(SVal::Unit)
            }
            ("obj-method" | "iface-method", "Statement" | "PreparedStatement" | "CallableStatement", "setString") => {
                let Some(idx) = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)) else { return Ok(SVal::Unit); };
                let p = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(1).max(1) as usize;
                let v = arg_str(self, 2);
                if let Some(HostObj::JdkSqlStmt(s)) = self.host_objs.get(idx) {
                    if let Some(st) = self.sql_stmts.get_mut(s) {
                        if st.params.len() < p { st.params.resize(p, crate::sqllib::SqlVal::Null); }
                        st.params[p - 1] = crate::sqllib::SqlVal::Text(v);
                    }
                }
                Ok(SVal::Unit)
            }
            ("obj-method" | "iface-method", "Statement" | "PreparedStatement" | "CallableStatement", "setBoolean") => {
                let Some(idx) = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)) else { return Ok(SVal::Unit); };
                let p = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(1).max(1) as usize;
                let v = vals.get(2).map(|v| match self.host_value(v) { SVal::Bool(b) => b, SVal::Int(i) => i != 0, _ => false }).unwrap_or(false);
                if let Some(HostObj::JdkSqlStmt(s)) = self.host_objs.get(idx) {
                    if let Some(st) = self.sql_stmts.get_mut(s) {
                        if st.params.len() < p { st.params.resize(p, crate::sqllib::SqlVal::Null); }
                        st.params[p - 1] = crate::sqllib::SqlVal::Int(if v { 1 } else { 0 });
                    }
                }
                Ok(SVal::Unit)
            }
            ("obj-method" | "iface-method", "Statement" | "PreparedStatement" | "CallableStatement", "setNull") => {
                let Some(idx) = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)) else { return Ok(SVal::Unit); };
                let p = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(1).max(1) as usize;
                if let Some(HostObj::JdkSqlStmt(s)) = self.host_objs.get(idx) {
                    if let Some(st) = self.sql_stmts.get_mut(s) {
                        if st.params.len() < p { st.params.resize(p, crate::sqllib::SqlVal::Null); }
                        st.params[p - 1] = crate::sqllib::SqlVal::Null;
                    }
                }
                Ok(SVal::Unit)
            }
            ("obj-method" | "iface-method", "Statement" | "PreparedStatement" | "CallableStatement", "setObject") => {
                let Some(idx) = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)) else { return Ok(SVal::Unit); };
                let p = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(1).max(1) as usize;
                let v = vals.get(2).map(|v| to_sqlval(v)).unwrap_or(crate::sqllib::SqlVal::Null);
                if let Some(HostObj::JdkSqlStmt(s)) = self.host_objs.get(idx) {
                    if let Some(st) = self.sql_stmts.get_mut(s) {
                        if st.params.len() < p { st.params.resize(p, crate::sqllib::SqlVal::Null); }
                        st.params[p - 1] = v;
                    }
                }
                Ok(SVal::Unit)
            }
            ("obj-method" | "iface-method", "Statement" | "PreparedStatement" | "CallableStatement", "clearParameters") => {
                if let Some(idx) = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)) {
                    if let Some(HostObj::JdkSqlStmt(s)) = self.host_objs.get(idx) {
                        if let Some(st) = self.sql_stmts.get_mut(s) { st.params.clear(); }
                    }
                }
                Ok(SVal::Unit)
            }
            ("obj-method" | "iface-method", "Statement" | "PreparedStatement" | "CallableStatement", "executeQuery") => {
                let Some(idx) = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)) else { return Err(SsaError::Msg(String::from("SQLException: bad statement"))); };
                let sidx = match self.host_objs.get(idx) { Some(HostObj::JdkSqlStmt(s)) => s, _ => return Err(SsaError::Msg(String::from("SQLException: bad statement"))) };
                let sql_override = if vals.len() > 1 { Some(arg_str(self, 1)) } else { None };
                let r = run_stmt(self, sidx, sql_override.as_deref())?;
                if let Some(st) = self.sql_stmts.get_mut(sidx) { st.last_changes = -1; }
                self.sql_rs.push(SqlRsState { cols: r.cols, rows: r.rows, cursor: -1, closed: false, last_was_null: false });
                let ridx = self.sql_rs.len() - 1;
                if let Some(st) = self.sql_stmts.get_mut(sidx) { st.last_rs = Some(ridx); }
                Ok(self.host_new(HostObj::JdkSqlRs(ridx)))
            }
            ("obj-method" | "iface-method", "Statement" | "PreparedStatement" | "CallableStatement", "getResultSet") => {
                let rs = match Self::host_idx(vals.first().unwrap_or(&SVal::Unit)).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkSqlStmt(s)) => Some(s), _ => None }) {
                    Some(s) => self.sql_stmts.get(s).and_then(|st| st.last_rs),
                    None => None,
                };
                match rs {
                    Some(ridx) => Ok(self.host_new(HostObj::JdkSqlRs(ridx))),
                    None => Ok(SVal::Unit),
                }
            }
            ("obj-method" | "iface-method", "Statement" | "PreparedStatement" | "CallableStatement", "executeUpdate") => {
                let Some(idx) = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)) else { return Err(SsaError::Msg(String::from("SQLException: bad statement"))); };
                let sidx = match self.host_objs.get(idx) { Some(HostObj::JdkSqlStmt(s)) => s, _ => return Err(SsaError::Msg(String::from("SQLException: bad statement"))) };
                let sql_override = if vals.len() > 1 { Some(arg_str(self, 1)) } else { None };
                let r = run_stmt(self, sidx, sql_override.as_deref())?;
                // xerial sqlite-jdbc closes its internal statement pointer after executeUpdate,
                // so a subsequent getUpdateCount() reports -1.
                if let Some(st) = self.sql_stmts.get_mut(sidx) { st.last_changes = -1; }
                Ok(SVal::Int(r.changes))
            }
            ("obj-method" | "iface-method", "Statement" | "PreparedStatement" | "CallableStatement", "execute") => {
                let Some(idx) = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)) else { return Err(SsaError::Msg(String::from("SQLException: bad statement"))); };
                let sidx = match self.host_objs.get(idx) { Some(HostObj::JdkSqlStmt(s)) => s, _ => return Err(SsaError::Msg(String::from("SQLException: bad statement"))) };
                let sql_override = if vals.len() > 1 { Some(arg_str(self, 1)) } else { None };
                let r = run_stmt(self, sidx, sql_override.as_deref())?;
                let has_rows = !r.cols.is_empty();
                if let Some(st) = self.sql_stmts.get_mut(sidx) { st.last_changes = if has_rows { -1 } else { r.changes }; }
                // sqlite-jdbc: `execute` on a non-query reports updateCount = changes; on DDL 0 -> 1? keep changes.
                if has_rows {
                    self.sql_rs.push(SqlRsState { cols: r.cols, rows: r.rows, cursor: -1, closed: false, last_was_null: false });
                    let ridx = self.sql_rs.len() - 1;
                    if let Some(st) = self.sql_stmts.get_mut(sidx) { st.last_rs = Some(ridx); }
                } else if let Some(st) = self.sql_stmts.get_mut(sidx) { st.last_rs = None; }
                Ok(SVal::Bool(has_rows))
            }
            ("obj-method" | "iface-method", "Statement" | "PreparedStatement" | "CallableStatement", "getUpdateCount") => {
                let n = match Self::host_idx(vals.first().unwrap_or(&SVal::Unit)).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkSqlStmt(s)) => Some(s), _ => None }) {
                    Some(s) => self.sql_stmts.get(s).map(|st| st.last_changes).unwrap_or(-1),
                    None => -1,
                };
                Ok(SVal::Int(n))
            }
            ("obj-method" | "iface-method", "ResultSet", "next") => {
                let Some(idx) = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)) else { return Ok(SVal::Bool(false)); };
                let ridx = match self.host_objs.get(idx) { Some(HostObj::JdkSqlRs(r)) => r, _ => return Ok(SVal::Bool(false)) };
                if let Some(rs) = self.sql_rs.get_mut(ridx) {
                    if rs.closed { return Ok(SVal::Bool(false)); }
                    rs.cursor += 1;
                    return Ok(SVal::Bool((rs.cursor as usize) < rs.rows.len()));
                }
                Ok(SVal::Bool(false))
            }
            ("obj-method" | "iface-method", "ResultSet", "close") => {
                if let Some(idx) = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)) {
                    if let Some(HostObj::JdkSqlRs(r)) = self.host_objs.get(idx) {
                        if let Some(rs) = self.sql_rs.get_mut(r) { rs.closed = true; }
                    }
                }
                Ok(SVal::Unit)
            }
            ("obj-method" | "iface-method", "ResultSet", "isClosed") => {
                let closed = match Self::host_idx(vals.first().unwrap_or(&SVal::Unit)).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkSqlRs(r)) => Some(r), _ => None }) {
                    Some(r) => self.sql_rs.get(r).map(|x| x.closed).unwrap_or(true),
                    None => true,
                };
                Ok(SVal::Bool(closed))
            }
            ("obj-method" | "iface-method", "ResultSet", "wasNull") => {
                let is_null = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkSqlRs(r)) => Some(r), _ => None })
                    .and_then(|r| self.sql_rs.get(r).map(|x| x.last_was_null)).unwrap_or(false);
                Ok(SVal::Bool(is_null))
            }
            ("obj-method" | "iface-method", "ResultSet", "getRow") => {
                let row = match Self::host_idx(vals.first().unwrap_or(&SVal::Unit)).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkSqlRs(r)) => Some(r), _ => None }) {
                    Some(r) => self.sql_rs.get(r).map(|x| x.cursor + 1).unwrap_or(0),
                    None => 0,
                };
                Ok(SVal::Int(row))
            }
            ("obj-method" | "iface-method", "ResultSet", "findColumn") => {
                let name = arg_str(self, 1);
                let col = match Self::host_idx(vals.first().unwrap_or(&SVal::Unit)).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkSqlRs(r)) => Some(r), _ => None }) {
                    Some(r) => self.sql_rs.get(r).and_then(|rs| rs.cols.iter().position(|c| c.eq_ignore_ascii_case(&name)).map(|p| p as i64 + 1)).unwrap_or(0),
                    None => 0,
                };
                Ok(SVal::Int(col))
            }
            ("obj-method" | "iface-method", "ResultSet", "getMetaData") => {
                let Some(idx) = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)) else { return Ok(SVal::Unit); };
                let ridx = match self.host_objs.get(idx) { Some(HostObj::JdkSqlRs(r)) => r, _ => return Ok(SVal::Unit) };
                Ok(self.host_new(HostObj::JdkSqlRsMeta(ridx)))
            }
            ("obj-method" | "iface-method", "ResultSetMetaData", "getColumnCount") => {
                let n = match Self::host_idx(vals.first().unwrap_or(&SVal::Unit)).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkSqlRsMeta(r)) => Some(r), _ => None }) {
                    Some(r) => self.sql_rs.get(r).map(|rs| rs.cols.len()).unwrap_or(0),
                    None => 0,
                };
                Ok(SVal::Int(n as i64))
            }
            ("obj-method" | "iface-method", "ResultSetMetaData", "getColumnLabel") | ("obj-method" | "iface-method", "ResultSetMetaData", "getColumnName") => {
                let c = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(1).max(1) as usize;
                let name = match Self::host_idx(vals.first().unwrap_or(&SVal::Unit)).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkSqlRsMeta(r)) => Some(r), _ => None }) {
                    Some(r) => self.sql_rs.get(r).and_then(|rs| rs.cols.get(c - 1).cloned()).unwrap_or_default(),
                    None => String::new(),
                };
                Ok(SVal::Str(name))
            }
            ("obj-method" | "iface-method", "ResultSet", "getInt" | "getLong" | "getShort" | "getByte") => {
                let v = self.jdbc_rs_get(vals, &from_sqlval)?;
                Ok(SVal::Int(match v { SVal::Int(i) => i, SVal::Float(f) => f as i64, SVal::Str(s) => s.trim().parse::<i64>().unwrap_or(0), SVal::Bool(b) => if b { 1 } else { 0 }, _ => 0 }))
            }
            ("obj-method" | "iface-method", "ResultSet", "getDouble" | "getFloat") => {
                let v = self.jdbc_rs_get(vals, &from_sqlval)?;
                Ok(SVal::Float(match v { SVal::Float(f) => f, SVal::Int(i) => i as f64, SVal::Str(s) => s.trim().parse::<f64>().unwrap_or(0.0), _ => 0.0 }))
            }
            ("obj-method" | "iface-method", "ResultSet", "getBoolean") => {
                let v = self.jdbc_rs_get(vals, &from_sqlval)?;
                Ok(SVal::Bool(match v { SVal::Bool(b) => b, SVal::Int(i) => i != 0, SVal::Str(s) => s == "true" || s == "1", _ => false }))
            }
            ("obj-method" | "iface-method", "ResultSet", "getString") => {
                let v = self.jdbc_rs_get(vals, &from_sqlval)?;
                Ok(match v { SVal::Unit => SVal::Unit, other => SVal::Str(self.val_to_string(&other)) })
            }
            ("obj-method" | "iface-method", "ResultSet", "getObject") => {
                self.jdbc_rs_get(vals, &from_sqlval)
            }
            ("obj-method" | "iface-method", "ResultSet", "toString") => Ok(SVal::Str(String::from("ResultSet"))),
            _ => Err(SsaError::Msg(alloc::format!("interp: JDBC `{}.{}` not implemented", owner, m))),
        }
    }

    /// Read a column value from the current row of a hosted `ResultSet`. The column argument is
    /// either a 1-based integer index or a column label (matched case-insensitively).
    fn jdbc_rs_get<F: Fn(&crate::sqllib::SqlVal) -> SVal>(&mut self, vals: &[SVal], conv: &F) -> Result<SVal, SsaError> {
        let Some(idx) = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)) else { return Err(SsaError::Msg(String::from("SQLException: bad result set"))); };
        let ridx = match self.host_objs.get(idx) { Some(HostObj::JdkSqlRs(r)) => r, _ => return Err(SsaError::Msg(String::from("SQLException: bad result set"))) };
        let rs = self.sql_rs.get(ridx).ok_or_else(|| SsaError::Msg(String::from("SQLException: bad result set")))?;
        if rs.cursor < 0 || (rs.cursor as usize) >= rs.rows.len() {
            return Err(SsaError::Msg(String::from("SQLException: cursor not on a row")));
        }
        let col: usize = match vals.get(1) {
            Some(SVal::Int(i)) => (*i).max(1) as usize - 1,
            Some(SVal::Str(name)) => rs.cols.iter().position(|c| c.eq_ignore_ascii_case(name)).ok_or_else(|| SsaError::Msg(alloc::format!("SQLException: no such column: {}", name)))?,
            Some(v) => self.val_to_string(v).parse::<usize>().map(|i| i.max(1) - 1).unwrap_or(0),
            None => 0,
        };
        let is_null = matches!(rs.rows[rs.cursor as usize].get(col), Some(crate::sqllib::SqlVal::Null) | None);
        let out = match rs.rows[rs.cursor as usize].get(col) { Some(v) => conv(v), None => SVal::Unit };
        // Record the NULL-ness of this column read for a following `ResultSet.wasNull()`.
        if let Some(state) = self.sql_rs.get_mut(ridx) { state.last_was_null = is_null; }
        Ok(out)
    }

    /// Hosted `java.util.stream.Stream` / `IntStream` / `Collectors` simulation for the reference
    /// interpreter (mirrors the real JDK calls emitted on the JVM target).
    fn jvm_stream_extern(&mut self, prog: &Program, name: &str, vals: &[SVal]) -> Result<SVal, SsaError> {
        let (form, owner, member) = Self::jvm_split_sym(name);
        let short_owner = owner.rsplit('/').next().unwrap_or(owner.as_str()).to_string();
        if matches!(short_owner.as_str(), "DriverManager" | "Connection" | "Statement" | "PreparedStatement" | "CallableStatement" | "ResultSet" | "ResultSetMetaData" | "DatabaseMetaData")
            || (short_owner == "Class" && member.starts_with("forName(")) {
            return self.jdbc_extern(&form, &short_owner, &member, vals);
        }
        if matches!(short_owner.as_str(), "Selector" | "SocketChannel" | "ServerSocketChannel" | "FileChannel" | "SelectionKey" | "AsynchronousFileChannel" | "FileLock" | "AsynchronousSocketChannel" | "AsynchronousServerSocketChannel") {
            return self.jvm_stream_channel_extern(&form, &short_owner, &member, vals);
        }
        if form == "wall-clock" {
            #[cfg(not(target_arch = "wasm32"))]
            {
                extern crate std;
                let d = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
                return Ok(SVal::Int(d.as_millis() as i64));
            }
            #[cfg(target_arch = "wasm32")]
            { return Ok(SVal::Int(0)); }
        }
        if form == "mono-clock" {
            #[cfg(not(target_arch = "wasm32"))]
            {
                extern crate std;
                use std::sync::OnceLock;
                static T0: OnceLock<std::time::Instant> = OnceLock::new();
                let t0 = T0.get_or_init(std::time::Instant::now);
                return Ok(SVal::Int(t0.elapsed().as_millis() as i64));
            }
            #[cfg(target_arch = "wasm32")]
            { return Ok(SVal::Int(0)); }
        }
        if form == "unique-int" {
            #[cfg(not(target_arch = "wasm32"))]
            {
                extern crate std;
                use core::sync::atomic::{AtomicI64, Ordering};
                static NEXT: AtomicI64 = AtomicI64::new(1);
                return Ok(SVal::Int(NEXT.fetch_add(1, Ordering::Relaxed)));
            }
            #[cfg(target_arch = "wasm32")]
            { return Ok(SVal::Int(0)); }
        }
        if form == "char-str" {
            // `char-str(code)`: one-character string for a Unicode code point.
            let n = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0) as u32;
            return Ok(SVal::Str(char::from_u32(n).map(|c| c.to_string()).unwrap_or_default()));
        }
        if form == "stream-list" {
            let items = self.host_list_items(vals.first().unwrap_or(&SVal::Unit));
            return Ok(self.host_new(HostObj::JdkList(items)));
        }
        if form == "stream-adapter" {
            let clo = vals.first().cloned().unwrap_or(SVal::Unit);
            return Ok(self.host_new(HostObj::JdkFn(clo)));
        }
        if form == "list-new" {
            return Ok(self.host_new(HostObj::JdkList(Vec::new())));
        }
        if form == "new-bytes" {
            let n = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
            return Ok(self.host_new(HostObj::JdkByteStr(alloc::vec![0u8; n], 0, n as i64)));
        }
        if form == "bytes-len" {
            let v = vals.first().cloned().unwrap_or(SVal::Unit);
            if let Some(idx) = Self::host_idx(&v) {
                if let Some(HostObj::JdkByteStr(bytes, off, len)) = self.host_objs.get(idx) {
                    let l = if len > 0 { len as usize } else { bytes.len().saturating_sub(off as usize) };
                    return Ok(SVal::Int(l as i64));
                }
            }
            return Ok(SVal::Int(0));
        }
        if form == "byte-get" {
            let v = vals.first().cloned().unwrap_or(SVal::Unit);
            let i = vals.get(1).and_then(|x| x.as_int().ok()).unwrap_or(0).max(0) as usize;
            if let Some(idx) = Self::host_idx(&v) {
                if let Some(HostObj::JdkByteStr(bytes, off, _)) = self.host_objs.get(idx) {
                    return Ok(SVal::Int(*bytes.get(off as usize + i).unwrap_or(&0) as i64));
                }
            }
            return Ok(SVal::Int(0));
        }
        if form == "byte-set" {
            let v = vals.first().cloned().unwrap_or(SVal::Unit);
            let i = vals.get(1).and_then(|x| x.as_int().ok()).unwrap_or(0).max(0) as usize;
            let b = vals.get(2).and_then(|x| x.as_int().ok()).unwrap_or(0) as u8;
            if let Some(idx) = Self::host_idx(&v) {
                self.host_objs.update(idx, |o| if let HostObj::JdkByteStr(bytes, off, _) = o {
                    let pos = *off as usize + i;
                    if pos < bytes.len() { bytes[pos] = b; }
                });
            }
            return Ok(SVal::Unit);
        }
        if form == "str-bytes" {
            let s0 = match vals.first() { Some(SVal::Str(s)) => s.clone(), Some(v) => self.val_to_string(v), None => String::new() };
            let n = s0.len() as i64;
            return Ok(self.host_new(HostObj::JdkByteStr(s0.into_bytes(), 0, n)));
        }
        if form == "str-from-bytes" {
            // (byte[]Handle, off, len)
            let mut bytes = self.host_bytes_arg(vals.first().unwrap_or(&SVal::Unit));
            let off = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
            let len = vals.get(2).and_then(|v| v.as_int().ok()).map(|n| n.max(0) as usize).unwrap_or(bytes.len());
            let end = (off + len).min(bytes.len());
            let slice = if off <= end { bytes[off..end].to_vec() } else { Vec::new() };
            bytes.clear();
            let s0 = String::from_utf8_lossy(&slice).into_owned();
            return Ok(SVal::Str(s0));
        }
        if form == "new" {
            if short_owner == "ServerSocket" {
                let port = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0);
                match crate::httplib::bind(port) {
                    Some((_p, l)) => {
                        self.http_listeners.push(Some(l));
                        return Ok(self.host_new(HostObj::JdkServerSocket((self.http_listeners.len() - 1) as i64)));
                    }
                    None => return Ok(self.host_new(HostObj::JdkServerSocket(-1))),
                }
            }
            if short_owner == "Socket" {
                let host = match vals.first() { Some(SVal::Str(s)) => s.clone(), _ => String::from("127.0.0.1") };
                let port = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0);
                match crate::httplib::connect(&host, port) {
                    Some(st) => {
                        self.http_streams.push(Some(st));
                        return Ok(self.host_new(HostObj::JdkSocket((self.http_streams.len() - 1) as i64)));
                    }
                    None => return Ok(self.host_new(HostObj::JdkSocket(-1))),
                }
            }
            if short_owner == "String" {
                let bytes = self.host_bytes_arg(vals.first().unwrap_or(&SVal::Unit));
                return Ok(self.host_new(HostObj::JdkByteStr(bytes, 0, 0)));
            }
            if short_owner == "Locale" {
                let s2 = |i: usize| -> String { match vals.get(i) { Some(SVal::Str(x)) => x.clone(), Some(v) => self.val_to_string(v), None => String::new() } };
                let name = if vals.len() >= 2 { alloc::format!("{}_{}", s2(0), s2(1)) } else if vals.len() == 1 { s2(0) } else { String::new() };
                return Ok(self.host_new(HostObj::JdkLocale(name)));
            }
            if short_owner == "Currency" && vals.len() == 1 {
                return Ok(self.host_new(HostObj::JdkCurrency(self.val_to_string(&vals[0]))));
            }
            if short_owner == "InetSocketAddress" {
                let host = match vals.first() { Some(SVal::Str(s)) => s.clone(), _ => String::from("127.0.0.1") };
                let port = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0);
                return Ok(self.host_new(HostObj::JdkInetAddr(host, port)));
            }
            if short_owner == "DatagramSocket" {
                let port = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0);
                let sock = crate::httplib::UdpSocket::bind(port).ok_or_else(|| SsaError::Msg(String::from("SocketException: udp bind failed")))?;
                let lp = sock.local_port();
                self.udp_socks.push(Some(UdpSock { sock, local_port: lp, timeout: 0 }));
                let idx = self.udp_socks.len() - 1;
                return Ok(self.host_new(HostObj::JdkDatagramSocket(idx)));
            }
            if short_owner == "DatagramPacket" {
                let data = vals.first().map(|v| self.host_bytes_arg(v)).unwrap_or_default();
                let len = vals.get(1).and_then(|v| v.as_int().ok()).map(|n| n.max(0) as usize).unwrap_or(data.len());
                let mut addr = String::from("127.0.0.1");
                let mut port = 0i64;
                if vals.len() >= 4 {
                    if let Some(a) = vals.get(2) {
                        if let Some(i) = Self::host_idx(a) {
                            if let Some(HostObj::JdkInetAddr(h, _)) = self.host_objs.get(i) { addr = h; }
                        }
                    }
                    port = vals.get(3).and_then(|v| v.as_int().ok()).unwrap_or(0);
                } else if vals.len() == 3 {
                    if let Some(a) = vals.get(2) {
                        if let Some(i) = Self::host_idx(a) {
                            if let Some(HostObj::JdkInetAddr(h, p)) = self.host_objs.get(i) { addr = h; port = p; }
                        }
                    }
                }
                self.udp_packets.push(UdpPacketState { data, offset: 0, length: len, addr, port });
                let idx = self.udp_packets.len() - 1;
                return Ok(self.host_new(HostObj::JdkDatagramPacket(idx)));
            }
        }
        if form == "field-get" || form == "field-set" {
            let recv = vals.first().cloned().unwrap_or(SVal::Unit);
            if let Some(idx) = Self::host_idx(&recv) {
                if let Some(HostObj::JdkAtomic(kind, cur)) = self.host_objs.get(idx) {
                    if form == "field-get" { return Ok(self.host_value(&cur)); }
                    let v = vals.get(1).cloned().unwrap_or(SVal::Unit);
                    let nv = Self::coerce_atomic(&kind, v);
                    self.host_objs.set(idx, HostObj::JdkAtomic(kind, nv));
                    return Ok(SVal::Unit);
                }
            }
            return Ok(SVal::Unit);
        }
        if form == "static-field" {
            let fname = member.split('|').next().unwrap_or("").to_string();
            if short_owner == "TimeUnit" {
                return Ok(self.host_new(HostObj::JdkTimeUnit(fname)));
            }
            if short_owner == "Locale" {
                let name = match fname.as_str() {
                    "US" => "en_US", "UK" => "en_GB", "GERMANY" => "de_DE", "FRANCE" => "fr_FR",
                    "JAPAN" => "ja_JP", "CHINA" | "PRC" | "SIMPLIFIED_CHINESE" => "zh_CN",
                    "ITALY" => "it_IT", "CANADA" => "en_CA", "ROOT" => "",
                    "ENGLISH" => "en", "FRENCH" => "fr", "GERMAN" => "de", "JAPANESE" => "ja",
                    "CHINESE" => "zh", "KOREA" | "KOREAN" => "ko", "TAIWAN" | "TRADITIONAL_CHINESE" => "zh_TW",
                    other => other,
                };
                return Ok(self.host_new(HostObj::JdkLocale(String::from(name))));
            }
            return Ok(SVal::Int(0));
        }
        if form == "map-put" {
            let map = vals.first().cloned().unwrap_or(SVal::Unit);
            let k = vals.get(1).map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
            let v = vals.get(2).map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
            if let Some(idx) = Self::host_idx(&map) {
                let mut d = match self.host_objs.get(idx) { Some(HostObj::JdkMap(d)) => d.clone(), _ => Vec::new() };
                let old = d.iter().find(|(kk, _)| crate::cmp_vals(kk, &k) == core::cmp::Ordering::Equal).map(|(_, vv)| vv.clone());
                if let Some(slot) = d.iter_mut().find(|(kk, _)| crate::cmp_vals(kk, &k) == core::cmp::Ordering::Equal) { slot.1 = v; }
                else { d.push((k, v)); }
                self.host_objs.set(idx, HostObj::JdkMap(d));
                return Ok(old.unwrap_or(SVal::Unit));
            }
            return Ok(SVal::Unit);
        }
        if form == "map-compute" {
            let map = vals.first().cloned().unwrap_or(SVal::Unit);
            let k = vals.get(1).map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
            let fnv = vals.get(2).cloned().unwrap_or(SVal::Unit);
            if let Some(idx) = Self::host_idx(&map) {
                let is_plain = matches!(self.host_objs.get(idx), Some(HostObj::HashMap(_)));
                let d = match self.host_objs.get(idx) { Some(HostObj::JdkMap(d)) | Some(HostObj::HashMap(d)) => d.clone(), _ => Vec::new() };
                let existing = d.iter().find(|(kk, _)| crate::cmp_vals(kk, &k) == core::cmp::Ordering::Equal).map(|(_, v)| v.clone());
                if let Some(v) = existing {
                    self.host_objs.set(idx, if is_plain { HostObj::HashMap(d) } else { HostObj::JdkMap(d) });
                    return Ok(self.host_value(&v));
                }
                let clo = if let Some(fi) = Self::host_idx(&fnv) {
                    match self.host_objs.get(fi) { Some(HostObj::JdkFn(c)) => c.clone(), _ => fnv.clone() }
                } else { fnv.clone() };
                let rv = self.jvm_call_closure(prog, &clo, &[k.clone()])?;
                let nv = self.host_value(&rv);
                let mut d2 = d;
                d2.push((k, nv.clone()));
                self.host_objs.set(idx, if is_plain { HostObj::HashMap(d2) } else { HostObj::JdkMap(d2) });
                return Ok(nv);
            }
            return Ok(SVal::Unit);
        }
        if form == "map-compute2" || form == "map-merge" {
            // map-compute2(map, key, BiFunction, mode) : mode 3 = compute, 4 = computeIfPresent
            // map-merge(map, key, value, BiFunction)
            let map = vals.first().cloned().unwrap_or(SVal::Unit);
            let k = vals.get(1).map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
            let query = vals.get(2).cloned().unwrap_or(SVal::Unit);
            let fnv = if form == "map-compute2" { vals.get(2).cloned().unwrap_or(SVal::Unit) } else { vals.get(3).cloned().unwrap_or(SVal::Unit) };
            let mode = if form == "map-compute2" { vals.get(3).and_then(|v| v.as_int().ok()).unwrap_or(3) } else { 0 };
            let value_arg = if form == "map-compute2" { SVal::Unit } else { self.host_value(&query) };
            if let Some(idx) = Self::host_idx(&map) {
                let is_plain = matches!(self.host_objs.get(idx), Some(HostObj::HashMap(_)));
                let d = match self.host_objs.get(idx) { Some(HostObj::JdkMap(d)) | Some(HostObj::HashMap(d)) => d.clone(), _ => Vec::new() };
                let store = |this: &mut Self, dd: Vec<(SVal, SVal)>| { this.host_objs.set(idx, if is_plain { HostObj::HashMap(dd) } else { HostObj::JdkMap(dd) }); };
                let pos = d.iter().position(|(kk, _)| crate::cmp_vals(kk, &k) == core::cmp::Ordering::Equal);
                let oldv = pos.map(|p| d[p].1.clone());
                let clo = if let Some(fi) = Self::host_idx(&fnv) {
                    match self.host_objs.get(fi) { Some(HostObj::JdkFn(c)) => c.clone(), _ => fnv.clone() }
                } else { fnv.clone() };
                let mut d2 = d;
                if form == "map-compute2" && mode == 4 && oldv.is_none() {
                    // computeIfPresent on an absent key leaves the map unchanged.
                    store(self, d2);
                    return Ok(SVal::Unit);
                }
                if form == "map-compute2" && mode == 3 {
                    let arg2 = oldv.clone().map(|v| self.host_value(&v)).unwrap_or(SVal::Unit);
                    let rv = self.jvm_call_closure(prog, &clo, &[k.clone(), arg2])?;
                    if matches!(rv, SVal::Unit) {
                        if let Some(p) = pos { d2.remove(p); }
                        store(self, d2);
                        return Ok(SVal::Unit);
                    }
                    let nv = self.host_value(&rv);
                    if let Some(p) = pos { d2[p].1 = nv.clone(); } else { d2.push((k, nv.clone())); }
                    store(self, d2);
                    return Ok(nv);
                }
                if form == "map-compute2" && mode == 4 {
                    let oldv = oldv.unwrap();
                    let arg2 = self.host_value(&oldv);
                    let rv = self.jvm_call_closure(prog, &clo, &[k.clone(), arg2])?;
                    if matches!(rv, SVal::Unit) {
                        if let Some(p) = pos { d2.remove(p); }
                        store(self, d2);
                        return Ok(SVal::Unit);
                    }
                    let nv = self.host_value(&rv);
                    if let Some(p) = pos { d2[p].1 = nv.clone(); }
                    store(self, d2);
                    return Ok(nv);
                }
                // map-merge: absent -> store value; present -> call function(old, value)
                if let Some(p) = pos {
                    let oldv = d2[p].1.clone();
                    let rv = self.jvm_call_closure(prog, &clo, &[self.host_value(&oldv), value_arg.clone()])?;
                    if matches!(rv, SVal::Unit) {
                        d2.remove(p);
                        store(self, d2);
                        return Ok(SVal::Unit);
                    }
                    let nv = self.host_value(&rv);
                    d2[p].1 = nv.clone();
                    store(self, d2);
                    return Ok(nv);
                }
                d2.push((k, value_arg.clone()));
                store(self, d2);
                return Ok(value_arg);
            }
            return Ok(SVal::Unit);
        }
        if form == "list-get" || form == "list-set" || form == "list-remove-obj" || form == "list-remove-idx" || form == "list-add-idx" {
            let recv = vals.first().cloned().unwrap_or(SVal::Unit);
            // Internal list cell (e.g. a `Map.Entry` pair `[key, value]` built by entrySet):
            // index-based read/write directly on the cell.
            if let SVal::Cell(ci) = recv {
                let i = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                if form == "list-get" {
                    let v = match self.cells.get(ci) { Some(SVal::List(l)) | Some(SVal::Tuple(l)) => l.get(i).cloned().unwrap_or(SVal::Unit), _ => SVal::Unit };
                    return Ok(self.deep_resolve(&v));
                }
                if form == "list-set" {
                    let nv = vals.get(2).cloned().unwrap_or(SVal::Unit);
                    self.cells.update(ci, |slot| { if let SVal::List(l) = slot { if i < l.len() { l[i] = nv.clone(); } else { l.push(nv.clone()); } } });
                    return Ok(SVal::Unit);
                }
            }
            if let Some(idx) = Self::host_idx(&recv) {
                if let Some(HostObj::JdkList(mut items)) = self.host_objs.get(idx) {
                    let res = match form.as_str() {
                        "list-get" => { let i = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize; self.host_value(&items.get(i).cloned().unwrap_or(SVal::Unit)) }
                        "list-set" => { let i = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize; let nv = vals.get(2).map(|v| self.host_value(v)).unwrap_or(SVal::Unit); let old = items.get(i).cloned().unwrap_or(SVal::Unit); if i < items.len() { items[i] = nv; } self.host_value(&old) }
                        "list-remove-obj" => { let x = vals.get(1).map(|v| self.host_value(v)).unwrap_or(SVal::Unit); let pos = items.iter().position(|y| crate::cmp_vals(y, &x) == core::cmp::Ordering::Equal); if let Some(p) = pos { items.remove(p); } SVal::Bool(pos.is_some()) }
                        "list-remove-idx" => { let i = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize; let old = if i < items.len() { items.remove(i) } else { SVal::Unit }; self.host_value(&old) }
                        _ => { let i = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize; let nv = vals.get(2).map(|v| self.host_value(v)).unwrap_or(SVal::Unit); if i <= items.len() { items.insert(i, nv); } SVal::Unit }
                    };
                    self.host_objs.set(idx, HostObj::JdkList(items));
                    return Ok(res);
                }
            }
            return Ok(SVal::Unit);
        }
        if form == "obj-to-str" {
            let v = vals.first().cloned().unwrap_or(SVal::Unit);
            return Ok(SVal::Str(self.host_obj_string(&v).unwrap_or_else(|| self.val_to_string(&v))));
        }
        if form == "stream-range" {
            let a = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0);
            let bb = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0);
            let closed = vals.get(2).and_then(|v| v.as_int().ok()).unwrap_or(0) != 0;
            let end = if closed { bb + 1 } else { bb };
            let xs: Vec<SVal> = (a..end).map(SVal::Int).collect();
            return Ok(self.host_new(HostObj::JdkStream(xs)));
        }
        if form == "stream-intof" {
            let n = vals.get(4).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
            let xs: Vec<SVal> = (0..n.min(4)).map(|i| vals.get(i).cloned().unwrap_or(SVal::Int(0))).collect();
            return Ok(self.host_new(HostObj::JdkStream(xs)));
        }
        if short_owner == "URLEncoder" || short_owner == "URLDecoder" || short_owner == "URI" || short_owner == "URL"
            || short_owner == "Date" || short_owner == "Time" || short_owner == "Timestamp" {
            let s2 = |i: usize| -> String { match vals.get(i) { Some(SVal::Str(x)) => x.clone(), Some(v) => self.val_to_string(v), None => String::new() } };
            let int_a = |i: usize| -> i64 { vals.get(i).and_then(|v| v.as_int().ok()).unwrap_or(0) };
            let m = match member.find('(') { Some(p) => member[..p].to_string(), None => member.clone() };
            if short_owner == "URLEncoder" && m == "encode" {
                return Ok(SVal::Str(crate::jnetlib::url_encode(&s2(0), true)));
            }
            if short_owner == "URLDecoder" && m == "decode" {
                return Ok(SVal::Str(crate::jnetlib::url_decode(&s2(0))));
            }
            if short_owner == "URI" && (m == "create" || m == "of") {
                return Ok(self.host_new(HostObj::JdkUri(s2(0))));
            }
            if short_owner == "URI" && form == "new" {
                if vals.len() == 1 {
                    let u = crate::jnetlib::parse_uri(&s2(0));
                    let norm = crate::jnetlib::uri_to_string(&u);
                    return Ok(self.host_new(HostObj::JdkUri(norm)));
                }
                let mut parts = crate::jnetlib::UriParts { scheme: String::new(), authority: String::new(), host: String::new(), port: -1, path: String::new(), query: None, fragment: None, raw: String::new() };
                if vals.len() == 5 {
                    parts.scheme = s2(0); parts.host = s2(1); parts.path = crate::jnetlib::encode_component(&s2(2)); parts.query = Some(crate::jnetlib::encode_component(&s2(3))); parts.fragment = Some(crate::jnetlib::encode_component(&s2(4)));
                } else if vals.len() == 4 {
                    parts.scheme = s2(0); parts.host = s2(1); parts.path = crate::jnetlib::encode_component(&s2(2)); parts.fragment = Some(crate::jnetlib::encode_component(&s2(3)));
                } else if vals.len() == 3 {
                    parts.scheme = s2(0); parts.host = s2(1); parts.path = crate::jnetlib::encode_component(&s2(2));
                } else if vals.len() == 6 {
                    parts.scheme = s2(0); parts.host = s2(1); parts.path = crate::jnetlib::encode_component(&s2(3)); parts.query = Some(crate::jnetlib::encode_component(&s2(4))); parts.fragment = Some(crate::jnetlib::encode_component(&s2(5)));
                }
                let norm = crate::jnetlib::uri_to_string(&parts);
                return Ok(self.host_new(HostObj::JdkUri(norm)));
            }
            if short_owner == "URL" && form == "new" {
                return Ok(self.host_new(HostObj::JdkUrl(s2(0))));
            }
            if short_owner == "Date" && m == "valueOf" {
                return Ok(self.host_new(HostObj::JdkSqlDate(crate::jnetlib::parse_date_ms(&s2(0)))));
            }
            if short_owner == "Time" && m == "valueOf" {
                return Ok(self.host_new(HostObj::JdkSqlTime(crate::jnetlib::parse_time_ms(&s2(0)))));
            }
            if short_owner == "Timestamp" && m == "valueOf" {
                let (ms, ns) = crate::jnetlib::parse_timestamp(&s2(0));
                return Ok(self.host_new(HostObj::JdkSqlTimestamp(ms, ns)));
            }
            if form == "new" {
                if short_owner == "URI" || short_owner == "URL" {
                    if vals.len() == 1 {
                        let raw = s2(0);
                        if short_owner == "URI" {
                            let u = crate::jnetlib::parse_uri(&raw);
                            let norm = crate::jnetlib::uri_to_string(&u);
                            return Ok(self.host_new(HostObj::JdkUri(norm)));
                        }
                        return Ok(self.host_new(HostObj::JdkUrl(raw)));
                    }
                    if short_owner == "URI" {
                        let mut parts = crate::jnetlib::UriParts { scheme: String::new(), authority: String::new(), host: String::new(), port: -1, path: String::new(), query: None, fragment: None, raw: String::new() };
                        if vals.len() == 5 {
                            parts.scheme = s2(0); parts.host = s2(1); parts.path = crate::jnetlib::encode_component(&s2(2)); parts.query = Some(crate::jnetlib::encode_component(&s2(3))); parts.fragment = Some(crate::jnetlib::encode_component(&s2(4)));
                        } else if vals.len() == 4 {
                            parts.scheme = s2(0); parts.host = s2(1); parts.path = crate::jnetlib::encode_component(&s2(2)); parts.fragment = Some(crate::jnetlib::encode_component(&s2(3)));
                        } else if vals.len() == 3 {
                            parts.scheme = s2(0); parts.host = s2(1); parts.path = crate::jnetlib::encode_component(&s2(2));
                        } else if vals.len() == 6 {
                            parts.scheme = s2(0); parts.host = s2(1); parts.path = crate::jnetlib::encode_component(&s2(3)); parts.query = Some(crate::jnetlib::encode_component(&s2(4))); parts.fragment = Some(crate::jnetlib::encode_component(&s2(5)));
                        }
                        let norm = crate::jnetlib::uri_to_string(&parts);
                        return Ok(self.host_new(HostObj::JdkUri(norm)));
                    }
                }
                if short_owner == "Date" && vals.len() == 1 { return Ok(self.host_new(HostObj::JdkSqlDate(int_a(0)))); }
                if short_owner == "Time" && vals.len() == 1 { return Ok(self.host_new(HostObj::JdkSqlTime(int_a(0)))); }
                if short_owner == "Timestamp" && vals.len() == 1 { return Ok(self.host_new(HostObj::JdkSqlTimestamp(int_a(0), 0))); }
            }
            if form == "obj-method" || form == "iface-method" {
                let recv = vals.first().cloned().unwrap_or(SVal::Unit);
                if let Some(idx) = Self::host_idx(&recv) {
                    match self.host_objs.get(idx) {
                        Some(HostObj::JdkUri(raw)) => {
                            let u = crate::jnetlib::parse_uri(&raw);
                            let res = match m.as_str() {
                                "getScheme" | "getProtocol" => SVal::Str(u.scheme.clone()),
                                "getHost" => SVal::Str(u.host.clone()),
                                "getPort" => SVal::Int(u.port),
                                "getPath" | "getRawPath" => SVal::Str(u.path.clone()),
                                "getQuery" | "getRawQuery" => match &u.query { Some(q) => SVal::Str(q.clone()), None => SVal::Unit },
                                "getFragment" | "getRawFragment" => match &u.fragment { Some(f) => SVal::Str(f.clone()), None => SVal::Unit },
                                "getAuthority" | "getRawAuthority" => if u.authority.is_empty() { SVal::Unit } else { SVal::Str(u.authority.clone()) },
                                "isAbsolute" => SVal::Bool(!u.scheme.is_empty()),
                                "isOpaque" => SVal::Bool(!u.scheme.is_empty() && u.authority.is_empty() && u.host.is_empty() && !u.path.starts_with('/')),
                                "toString" | "toASCIIString" => SVal::Str(raw.clone()),
                                "normalize" => { let mut n = u.clone(); n.path = crate::jnetlib::remove_dot_segments(&u.path); SVal::Str(crate::jnetlib::uri_to_string(&n)) }
                                "resolve" => {
                                    let r = match vals.get(1) { Some(SVal::Str(x)) => x.clone(), _ => String::new() };
                                    let rp = crate::jnetlib::parse_uri(&r);
                                    let out = crate::jnetlib::uri_resolve(&u, &rp);
                                    SVal::Str(crate::jnetlib::uri_to_string(&out))
                                }
                                "toURL" => SVal::Str(raw.clone()),
                                "openConnection" => {
                                    let st = HttpConnState { method: String::from("GET"), url: raw.clone(), req_headers: Vec::new(), body: Vec::new(), do_output: false, fetched: false, code: 0, resp_body: Vec::new(), resp_headers: Vec::new() };
                                    return Ok(self.host_new(HostObj::JdkHttpConn(st)));
                                }
                                _ => SVal::Str(raw.clone()),
                            };
                            return Ok(res);
                        }
                        Some(HostObj::JdkUrl(raw)) => {
                            let u = crate::jnetlib::parse_uri(&raw);
                            let res = match m.as_str() {
                                "getProtocol" | "getScheme" => SVal::Str(u.scheme.clone()),
                                "getHost" => SVal::Str(u.host.clone()),
                                "getPort" => SVal::Int(u.port),
                                "getDefaultPort" => SVal::Int(match u.scheme.as_str() { "http" => 80, "https" => 443, _ => -1 }),
                                "getPath" => SVal::Str(u.path.clone()),
                                "getQuery" => match &u.query { Some(q) => SVal::Str(q.clone()), None => SVal::Unit },
                                "getFile" => SVal::Str(match &u.query { Some(q) => alloc::format!("{}?{}", u.path, q), None => u.path.clone() }),
                                "getRef" => match &u.fragment { Some(f) => SVal::Str(f.clone()), None => SVal::Unit },
                                "toString" | "toExternalForm" => SVal::Str(raw.clone()),
                                "getAuthority" => if u.authority.is_empty() { SVal::Unit } else { SVal::Str(u.authority.clone()) },
                                "openConnection" => {
                                    let st = HttpConnState { method: String::from("GET"), url: raw.clone(), req_headers: Vec::new(), body: Vec::new(), do_output: false, fetched: false, code: 0, resp_body: Vec::new(), resp_headers: Vec::new() };
                                    return Ok(self.host_new(HostObj::JdkHttpConn(st)));
                                }
                                _ => SVal::Str(raw.clone()),
                            };
                            return Ok(res);
                        }
                        Some(HostObj::JdkSqlDate(ms)) => {
                            let res = match m.as_str() {
                                "getTime" => SVal::Int(ms),
                                _ => SVal::Str(crate::jnetlib::format_date_millis(ms)),
                            };
                            return Ok(res);
                        }
                        Some(HostObj::JdkSqlTime(ms)) => {
                            let res = match m.as_str() {
                                "getTime" => SVal::Int(ms),
                                _ => SVal::Str(crate::jnetlib::format_time_millis(ms)),
                            };
                            return Ok(res);
                        }
                        Some(HostObj::JdkSqlTimestamp(ms, ns)) => {
                            let res = match m.as_str() {
                                "getTime" => SVal::Int(ms + (ns as i64) / 1_000_000),
                                "getNanos" => SVal::Int(ns as i64),
                                "setNanos" => { let n = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0) as i32; self.host_objs.set(idx, HostObj::JdkSqlTimestamp(ms, n)); SVal::Unit }
                                _ => SVal::Str(crate::jnetlib::format_timestamp(ms, ns)),
                            };
                            return Ok(res);
                        }
                        _ => {}
                    }
                }
            }
        }
        if form == "type-method" {
            let m = match member.find('(') { Some(p) => member[..p].to_string(), None => member.clone() };
            if short_owner == "ByteBuffer" && (m == "allocate" || m == "allocateDirect") {
                let n = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                return Ok(self.host_new(HostObj::JdkByteBuffer(alloc::vec![0u8; n], 0, n)));
            }
            if short_owner == "ByteBuffer" && m == "wrap" {
                let bytes = vals.first().map(|v| self.host_bytes_arg(v)).unwrap_or_default();
                let n = bytes.len();
                return Ok(self.host_new(HostObj::JdkByteBuffer(bytes, 0, n)));
            }
            if short_owner == "InetAddress" && m == "getByName" {
                let host = match vals.first() { Some(SVal::Str(s)) => s.clone(), Some(v) => self.val_to_string(v), None => String::from("127.0.0.1") };
                return Ok(self.host_new(HostObj::JdkInetAddr(host, 0)));
            }
            if short_owner == "InetAddress" && m == "getLocalHost" {
                return Ok(self.host_new(HostObj::JdkInetAddr(String::from("127.0.0.1"), 0)));
            }
            if short_owner == "Selector" && m == "open" {
                return Ok(self.host_new(HostObj::JdkSelector(Vec::new(), Vec::new())));
            }
            if short_owner == "AsynchronousServerSocketChannel" && m == "open" {
                match crate::httplib::bind(0) {
                    Some((_p, l)) => { self.http_listeners.push(Some(l)); return Ok(self.host_new(HostObj::JdkAsyncServerSocketChannel((self.http_listeners.len() - 1) as i64))); }
                    None => return Ok(self.host_new(HostObj::JdkAsyncServerSocketChannel(-1))),
                }
            }
            if short_owner == "AsynchronousSocketChannel" && m == "open" {
                self.http_streams.push(None);
                self.async_sock_open.push(true);
                return Ok(self.host_new(HostObj::JdkAsyncSocketChannel((self.http_streams.len() - 1) as i64)));
            }
            if short_owner == "ServerSocketChannel" && m == "open" {
                match crate::httplib::bind(0) {
                    Some((_p, l)) => {
                        self.http_listeners.push(Some(l));
                        let idx = (self.http_listeners.len() - 1) as i64;
                        return Ok(self.host_new(HostObj::JdkServerSocketChannel(idx)));
                    }
                    None => return Ok(self.host_new(HostObj::JdkServerSocketChannel(-1))),
                }
            }
            if short_owner == "SocketChannel" && m == "open" {
                // unconnected channel; `connect` attaches a stream.
                self.http_streams.push(None);
                let idx = (self.http_streams.len() - 1) as i64;
                return Ok(self.host_new(HostObj::JdkSocketChannel(idx)));
            }
            if short_owner == "AsynchronousFileChannel" && m == "open" {
                let path = self.time_arg(vals, 0).and_then(|t| match t { TimeObj::Path(p) => Some(p), _ => None }).unwrap_or_default();
                let mask = Self::int_arg(vals, 1);
                let (read, write, create, truncate, append) = if mask == 0 { (true, false, false, false, false) } else {
                    ((mask & 4) != 0 || ((mask & 2) == 0), (mask & 2) != 0, (mask & 1) != 0, (mask & 8) != 0, (mask & 16) != 0)
                };
                match crate::httplib::file_open(&path, read, write, create, truncate, append) {
                    Some(fc) => { self.file_chans.push(Some(fc)); return Ok(self.host_new(HostObj::JdkAsyncFileChannel(self.file_chans.len() - 1))); }
                    None => return Err(SsaError::Msg(alloc::format!("NoSuchFileException: {}", path))),
                }
            }
            if short_owner == "FileChannel" && m == "open" {
                let path = match vals.first() { Some(SVal::Str(s)) => s.clone(), Some(v) => self.val_to_string(v), None => String::new() };
                let (read, write, create, truncate, append) = match vals.len() {
                    1 => (true, false, false, false, false),
                    _ => {
                        // OpenOption values come as strings (`"CREATE"`, `"WRITE"`, `"TRUNCATE_EXISTING"`, ...).
                        let mut r = false; let mut w = false; let mut c = false; let mut t = false; let mut a = false;
                        for v in &vals[1..] {
                            let opt = match v { SVal::Str(s) => s.clone(), other => self.val_to_string(other) };
                            if opt.contains("READ") { r = true; }
                            if opt.contains("WRITE") { w = true; }
                            if opt.contains("CREATE") && !opt.contains("TRUNCATE") { c = true; }
                            if opt.contains("TRUNCATE") { t = true; }
                            if opt.contains("APPEND") { a = true; }
                        }
                        if !r && !w { r = true; }
                        (r, w, c || (w && !t), t, a)
                    }
                };
                match crate::httplib::file_open(&path, read, write, create, truncate, append) {
                    Some(fc) => { self.file_chans.push(Some(fc)); let idx = self.file_chans.len() - 1; return Ok(self.host_new(HostObj::JdkFileChannel(idx))); }
                    None => return Err(SsaError::Msg(alloc::format!("NoSuchFileException: {}", path))),
                }
            }
            match (short_owner.as_str(), m.as_str()) {
                ("Locale", "getDefault") => return Ok(self.host_new(HostObj::JdkLocale(String::from("en_US")))),
                ("Locale", "forLanguageTag") => {
                    let tag = match vals.first() { Some(SVal::Str(s)) => s.clone(), Some(v) => self.val_to_string(v), None => String::new() };
                    return Ok(self.host_new(HostObj::JdkLocale(tag.replace('-', "_"))));
                }
                ("Currency", "getInstance") => {
                    let c = match vals.first() { Some(SVal::Str(s)) => s.clone(), Some(v) => self.val_to_string(v), None => String::new() };
                    return Ok(self.host_new(HostObj::JdkCurrency(c)));
                }
                ("Collectors", "toList") => return Ok(self.host_new(HostObj::JdkCollector(String::from("toList"), String::new()))),
                ("Collectors", "toSet") => return Ok(self.host_new(HostObj::JdkCollector(String::from("toSet"), String::new()))),
                ("Collectors", "joining") => {
                    let sep = if vals.len() == 3 {
                        alloc::format!("{}\u{1}{}\u{1}{}", self.val_to_string(&vals[0]), self.val_to_string(&vals[1]), self.val_to_string(&vals[2]))
                    } else {
                        vals.first().map(|v| self.val_to_string(v)).unwrap_or_default()
                    };
                    return Ok(self.host_new(HostObj::JdkCollector(String::from("joining"), sep)));
                }
                ("Collectors", "counting") => return Ok(self.host_new(HostObj::JdkCollector(String::from("counting"), String::new()))),
                ("Collectors", "summingInt") | ("Collectors", "summingDouble") | ("Collectors", "averagingInt") | ("Collectors", "summarizingInt") | ("Collectors", "groupingBy") | ("Collectors", "partitioningBy") | ("Collectors", "toCollection") => {
                    let f = vals.first().cloned().unwrap_or(SVal::Unit);
                    let f = match Self::host_idx(&f).and_then(|i| self.host_objs.get(i)) { Some(HostObj::JdkFn(c)) => c, _ => f };
                    let g = vals.get(1).cloned().unwrap_or(SVal::Unit);
                    return Ok(self.host_new(HostObj::JdkCollectorFn(m.clone(), f, g)));
                }
                ("IntStream", "range") | ("IntStream", "rangeClosed") => {
                    let a = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0);
                    let b = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0);
                    let end = if m == "rangeClosed" { b + 1 } else { b };
                    let xs: Vec<SVal> = (a..end).map(SVal::Int).collect();
                    return Ok(self.host_new(HostObj::JdkStream(xs)));
                }
                ("IntStream", "of") => {
                    let xs: Vec<SVal> = vals.iter().cloned().collect();
                    return Ok(self.host_new(HostObj::JdkStream(xs)));
                }
                ("Comparator", "reverseOrder") | ("Collections", "reverseOrder") => return Ok(self.host_new(HostObj::JdkCollector(String::from("reverseOrder"), String::new()))),
                ("ThreadLocal", "withInitial") => {
                    let clo = vals.first().cloned().unwrap_or(SVal::Unit);
                    let init = if let Some(fi) = Self::host_idx(&clo) {
                        match self.host_objs.get(fi) { Some(HostObj::JdkFn(c)) => c.clone(), _ => clo.clone() }
                    } else { clo.clone() };
                    return Ok(self.host_new(HostObj::JdkThreadLocal(None, init)));
                }
                ("Comparator", "naturalOrder") => return Ok(self.host_new(HostObj::JdkCollector(String::from("naturalOrder"), String::new()))),
                _ => {}
            }
            return self.jvm_extern(name, vals);
        }
        if form == "iface-method" && short_owner == "Collection" {
            let m = match member.find('(') { Some(p) => member[..p].to_string(), None => member.clone() };
            if m == "stream" {
                let items = self.host_list_items(vals.first().unwrap_or(&SVal::Unit));
                return Ok(self.host_new(HostObj::JdkStream(items)));
            }
        }
        if form == "obj-method" || form == "iface-method" || form == "static" {
            let m = match member.find('(') { Some(p) => member[..p].to_string(), None => member.clone() };
            if short_owner == "Locale" && m == "forLanguageTag" && form != "obj-method" && form != "iface-method" {
                let tag = match vals.first() { Some(SVal::Str(s)) => s.clone(), Some(v) => self.val_to_string(v), None => String::new() };
                let name = tag.replace('-', "_");
                return Ok(self.host_new(HostObj::JdkLocale(name)));
            }
            if short_owner == "Locale" && m == "getDefault" {
                return Ok(self.host_new(HostObj::JdkLocale(String::from("en_US"))));
            }
            if short_owner == "Currency" && m == "getInstance" {
                let c = match vals.first() { Some(SVal::Str(s)) => s.clone(), Some(v) => self.val_to_string(v), None => String::new() };
                return Ok(self.host_new(HostObj::JdkCurrency(c)));
            }
            if short_owner == "URL" && m == "openConnection" {
                let raw = match vals.first() { Some(SVal::Str(s)) => s.clone(), Some(v) => self.host_obj_string(v).unwrap_or_else(|| self.val_to_string(v)), None => String::new() };
                let st = HttpConnState { method: String::from("GET"), url: raw, req_headers: Vec::new(), body: Vec::new(), do_output: false, fetched: false, code: 0, resp_body: Vec::new(), resp_headers: Vec::new() };
                return Ok(self.host_new(HostObj::JdkHttpConn(st)));
            }
            if let Some(recv) = vals.first().cloned() {
                if let Some(idx) = Self::host_idx(&recv) {
                    if let Some(h) = self.host_objs.get(idx) {
                        match h {
                            HostObj::JdkServerSocket(sid) => {
                                let res = match m.as_str() {
                                    "getLocalPort" => {
                                        let p = if sid >= 0 && (sid as usize) < self.http_listeners.len() {
                                            self.http_listeners[sid as usize].as_ref().map(|l| self.listener_port(l)).unwrap_or(0)
                                        } else { 0 };
                                        SVal::Int(p)
                                    }
                                    "accept" => {
                                        let mut accepted = None;
                                        if sid >= 0 && (sid as usize) < self.http_listeners.len() {
                                            if let Some(l) = self.http_listeners[sid as usize].as_ref() {
                                                accepted = crate::httplib::accept(l);
                                            }
                                        }
                                        match accepted {
                                            Some(st) => {
                                                self.http_streams.push(Some(st));
                                                self.host_new(HostObj::JdkSocket((self.http_streams.len() - 1) as i64))
                                            }
                                            None => self.host_new(HostObj::JdkSocket(-1)),
                                        }
                                    }
                                    "close" => {
                                        if sid >= 0 && (sid as usize) < self.http_listeners.len() { self.http_listeners[sid as usize] = None; }
                                        SVal::Unit
                                    }
                                    "isClosed" => {
                                        let closed = !(sid >= 0 && (sid as usize) < self.http_listeners.len() && self.http_listeners[sid as usize].is_some());
                                        SVal::Bool(closed)
                                    }
                                    _ => SVal::Unit,
                                };
                                return Ok(res);
                            }
                            HostObj::JdkSocket(cid) => {
                                let res = match m.as_str() {
                                    "isConnected" => SVal::Bool(cid >= 0 && (cid as usize) < self.http_streams.len() && self.http_streams[cid as usize].is_some()),
                                    "getOutputStream" => self.host_new(HostObj::JdkStreamWrap(false, cid)),
                                    "getInputStream" => self.host_new(HostObj::JdkStreamWrap(true, cid)),
                                    "close" => {
                                        if cid >= 0 && (cid as usize) < self.http_streams.len() {
                                            if let Some(st) = self.http_streams[cid as usize].as_mut() { crate::httplib::close(st); }
                                        }
                                        SVal::Unit
                                    }
                                    "isClosed" => SVal::Bool(cid < 0 || (cid as usize) >= self.http_streams.len() || self.http_streams[cid as usize].is_none()),
                                    "setSoTimeout" => { let t = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0); self.socket_timeouts.insert(idx, t); SVal::Unit }
                                    "getSoTimeout" => SVal::Int(*self.socket_timeouts.get(&idx).unwrap_or(&0)),
                                    "getInetAddress" => self.host_new(HostObj::JdkInetAddr(String::from("127.0.0.1"), 0)),
                                    "getPort" | "getLocalPort" | "setTcpNoDelay" | "shutdownOutput" => SVal::Int(0),
                                    _ => SVal::Unit,
                                };
                                return Ok(res);
                            }
                            HostObj::JdkServerSocketChannel(lidx) => {
                                let res = match m.as_str() {
                                    "bind" => {
                                        // bind(SocketAddress): already bound at open() on port 0; rebind if address has a port.
                                        let mut new_l = None;
                                        if let Some(a) = vals.get(1).and_then(Self::host_idx) {
                                            if let Some(HostObj::JdkInetAddr(_, p)) = self.host_objs.get(a) {
                                                if let Some((_p2, l)) = crate::httplib::bind(p) { new_l = Some(l); }
                                            }
                                        }
                                        if let Some(l) = new_l {
                                            self.http_listeners.push(Some(l));
                                            self.host_objs.set(idx, HostObj::JdkServerSocketChannel((self.http_listeners.len() - 1) as i64));
                                        }
                                        SVal::Unit
                                    }
                                    "getLocalAddress" => self.host_new(HostObj::JdkInetAddr(String::from("127.0.0.1"), self.http_listeners.get(lidx.max(0) as usize).and_then(|l| l.as_ref()).map(|l| self.listener_port(l)).unwrap_or(0))),
                                    "accept" => {
                                        let mut accepted = None;
                                        if lidx >= 0 && (lidx as usize) < self.http_listeners.len() {
                                            if let Some(l) = self.http_listeners[lidx as usize].as_ref() {
                                                if let Some(st) = crate::httplib::accept(l) { accepted = Some(st); }
                                            }
                                        }
                                        match accepted {
                                            Some(st) => { self.http_streams.push(Some(st)); let cid = (self.http_streams.len() - 1) as i64; self.host_new(HostObj::JdkSocketChannel(cid)) }
                                            None => SVal::Unit,
                                        }
                                    }
                                    "configureBlocking" => SVal::Unit,
                                    "isBlocking" => SVal::Bool(true),
                                    "close" => { if let Some(slot) = self.http_listeners.get_mut(lidx.max(0) as usize) { *slot = None; } SVal::Unit }
                                    "isOpen" => SVal::Bool(self.http_listeners.get(lidx.max(0) as usize).map(|l| l.is_some()).unwrap_or(false)),
                                    "keyFor" => SVal::Unit,
                                    "register" => {
                                        let sel = vals.get(1).and_then(Self::host_idx).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkSelector(c, r)) => Some((i, c, r)), _ => None });
                                        let ops = vals.get(2).and_then(|v| v.as_int().ok()).unwrap_or(0);
                                        let cid = -(lidx + 1);
                                        if let Some((si, mut chans, mut ready)) = sel {
                                            chans.push(cid); ready.push(0);
                                            self.host_objs.set(si, HostObj::JdkSelector(chans, ready));
                                        }
                                        self.host_new(HostObj::JdkSelectionKey(cid, ops, 0))
                                    }
                                    "socket" => self.host_new(HostObj::JdkServerSocket(lidx)),
                                    _ => SVal::Unit,
                                };
                                return Ok(res);
                            }
                            HostObj::JdkSocketChannel(cid) => {
                                let res = match m.as_str() {
                                    "connect" => {
                                        let mut host = String::from("127.0.0.1"); let mut port = 0i64;
                                        if let Some(a) = vals.get(1).and_then(Self::host_idx) {
                                            if let Some(HostObj::JdkInetAddr(h, p)) = self.host_objs.get(a) { host = h.clone(); port = p; }
                                        }
                                        match crate::httplib::connect(&host, port) {
                                            Some(st) => {
                                                if cid >= 0 && (cid as usize) < self.http_streams.len() { self.http_streams[cid as usize] = Some(st); }
                                                else { self.http_streams.push(Some(st)); }
                                                SVal::Bool(true)
                                            }
                                            None => SVal::Bool(false),
                                        }
                                    }
                                    "write" => {
                                        // write(ByteBuffer): read its bytes and send; advance position.
                                        let mut data = Vec::new();
                                        let bbuf = vals.get(1).and_then(Self::host_idx).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkByteBuffer(b, p, l)) => Some((b, p, l)), _ => None });
                                        if let Some((b, p, l)) = bbuf {
                                            let end = l.min(b.len());
                                            let start = p.min(end);
                                            data = b[start..end].to_vec();
                                            if let Some(bi) = vals.get(1).and_then(Self::host_idx) {
                                                self.host_objs.set(bi, HostObj::JdkByteBuffer(b, end, l));
                                            }
                                        } else if let Some(v) = vals.get(1) { data = self.host_bytes_arg(v); }
                                        let n = data.len() as i64;
                                        if cid >= 0 && (cid as usize) < self.http_streams.len() {
                                            if let Some(st) = self.http_streams[cid as usize].as_mut() { crate::httplib::send_all(st, &data); }
                                        }
                                        SVal::Int(n)
                                    }
                                    "read" => {
                                        // read(ByteBuffer): read available bytes into the buffer at its position; advance position.
                                        let bbuf = vals.get(1).and_then(Self::host_idx).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkByteBuffer(b, p, l)) => Some((i, b, p, l)), _ => None });
                                        if let Some((bi, mut b, p, l)) = bbuf {
                                            let data = if cid >= 0 && (cid as usize) < self.http_streams.len() {
                                                self.http_streams[cid as usize].as_mut().map(|st| crate::httplib::read_available(st, 500)).unwrap_or_default()
                                            } else { Vec::new() };
                                            let cap = l.min(b.len());
                                            let take = data.len().min(cap.saturating_sub(p));
                                            for k in 0..take { b[p + k] = data[k]; }
                                            self.host_objs.set(bi, HostObj::JdkByteBuffer(b, p + take, l));
                                            SVal::Int(take as i64)
                                        } else { SVal::Int(0) }
                                    }
                                    "writeInt" => {
                                        let v = vals.get(1).and_then(|x| x.as_int().ok()).unwrap_or(0) as i32;
                                        if cid >= 0 && (cid as usize) < self.http_streams.len() {
                                            if let Some(st) = self.http_streams[cid as usize].as_mut() { crate::httplib::send_all(st, &v.to_be_bytes()); }
                                        }
                                        SVal::Int(4)
                                    }
                                    "configureBlocking" => SVal::Unit,
                                    "isBlocking" => SVal::Bool(true),
                                    "isConnected" => SVal::Bool(cid >= 0 && (cid as usize) < self.http_streams.len() && self.http_streams[cid as usize].is_some()),
                                    "isOpen" => SVal::Bool(cid >= 0 && (cid as usize) < self.http_streams.len() && self.http_streams[cid as usize].is_some()),
                                    "close" => { if cid >= 0 && (cid as usize) < self.http_streams.len() { self.http_streams[cid as usize] = None; } SVal::Unit }
                                    "shutdownOutput" | "shutdownInput" => SVal::Unit,
                                    "socket" => self.host_new(HostObj::JdkSocket(cid)),
                                    "getRemoteAddress" | "getLocalAddress" => self.host_new(HostObj::JdkInetAddr(String::from("127.0.0.1"), 0)),
                                    "register" => {
                                        // register(Selector, ops, [attachment]) -> SelectionKey
                                        let sel = vals.get(1).and_then(Self::host_idx).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkSelector(c, r)) => Some((i, c, r)), _ => None });
                                        let ops = vals.get(2).and_then(|v| v.as_int().ok()).unwrap_or(0);
                                        if let Some((si, mut chans, mut ready)) = sel {
                                            chans.push(cid);
                                            ready.push(0);
                                            self.host_objs.set(si, HostObj::JdkSelector(chans, ready));
                                        }
                                        self.host_new(HostObj::JdkSelectionKey(cid, ops, 0))
                                    }
                                    _ => SVal::Unit,
                                };
                                return Ok(res);
                            }
                            HostObj::JdkFileChannel(fidx) => {
                                let res = match m.as_str() {
                                    "write" => {
                                        let mut data = Vec::new();
                                        let bbuf = vals.get(1).and_then(Self::host_idx).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkByteBuffer(b, p, l)) => Some((b, p, l)), _ => None });
                                        if let Some((b, p, l)) = bbuf {
                                            let end = l.min(b.len()); let start = p.min(end);
                                            data = b[start..end].to_vec();
                                            if let Some(bi) = vals.get(1).and_then(Self::host_idx) { self.host_objs.set(bi, HostObj::JdkByteBuffer(b, end, l)); }
                                        } else if let Some(v) = vals.get(1) { data = self.host_bytes_arg(v); }
                                        let n = self.file_chans.get_mut(fidx).and_then(|c| c.as_mut()).map(|fc| fc.write(&data)).unwrap_or(0);
                                        SVal::Int(n as i64)
                                    }
                                    "read" => {
                                        let bbuf = vals.get(1).and_then(Self::host_idx).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkByteBuffer(b, p, l)) => Some((i, b, p, l)), _ => None });
                                        if let Some((bi, mut b, p, l)) = bbuf {
                                            let cap = l.min(b.len()).saturating_sub(p);
                                            let data = self.file_chans.get_mut(fidx).and_then(|c| c.as_mut()).map(|fc| fc.read(cap)).unwrap_or_default();
                                            for (k, byte) in data.iter().enumerate() { b[p + k] = *byte; }
                                            self.host_objs.set(bi, HostObj::JdkByteBuffer(b, p + data.len(), l));
                                            SVal::Int(data.len() as i64)
                                        } else { SVal::Int(0) }
                                    }
                                    "position" if vals.is_empty() => SVal::Int(self.file_chans.get(fidx).and_then(|c| c.as_ref()).map(|fc| fc.pos as i64).unwrap_or(0)),
                                    "position" => { let n = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0); SVal::Int(self.file_chans.get_mut(fidx).and_then(|c| c.as_mut()).map(|fc| fc.set_pos(n)).unwrap_or(0)) }
                                    "size" => SVal::Int(self.file_chans.get_mut(fidx).and_then(|c| c.as_mut()).map(|fc| fc.size()).unwrap_or(0)),
                                    "truncate" => { let n = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0); let ok = self.file_chans.get_mut(fidx).and_then(|c| c.as_mut()).map(|fc| fc.truncate(n)).unwrap_or(false); SVal::Bool(ok) }
                                    "force" => { let ok = self.file_chans.get_mut(fidx).and_then(|c| c.as_mut()).map(|fc| fc.sync()).unwrap_or(false); SVal::Bool(ok) }
                                    "close" => { if let Some(slot) = self.file_chans.get_mut(fidx) { *slot = None; } SVal::Unit }
                                    "isOpen" => SVal::Bool(self.file_chans.get(fidx).map(|c| c.is_some()).unwrap_or(false)),
                                    "register" => {
                                        let sel = vals.get(1).and_then(Self::host_idx).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkSelector(c, r)) => Some((i, c, r)), _ => None });
                                        let ops = vals.get(2).and_then(|v| v.as_int().ok()).unwrap_or(0);
                                        if let Some((si, mut chans, mut ready)) = sel {
                                            chans.push(fidx as i64); ready.push(0);
                                            self.host_objs.set(si, HostObj::JdkSelector(chans, ready));
                                        }
                                        self.host_new(HostObj::JdkSelectionKey(fidx as i64, ops, 0))
                                    }
                                    _ => SVal::Unit,
                                };
                                return Ok(res);
                            }
                            HostObj::JdkSelector(_chans, _ready) => {
                                let res = match m.as_str() {
                                    "select" | "selectNow" => {
                                        // Blocking poll: wait until a registered channel is ready (a
                                        // readable socket or an accept-ready server channel), up to
                                        // the timeout (bounded iteration count).
                                        let timeout = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0);
                                        let max_iters = if m == "selectNow" { 1 } else if timeout > 0 { (timeout / 2).clamp(1, 2500) } else { 2500 };
                                        let mut n = 0i64;
                                        for _ in 0..max_iters {
                                            let chans = match self.host_objs.get(idx) { Some(HostObj::JdkSelector(c, _)) => c.clone(), _ => Vec::new() };
                                            let mut ready = Vec::new();
                                            for &cid in &chans {
                                                let is_ready = if cid < 0 && (-cid - 1) < self.http_listeners.len() as i64 {
                                                    // server channel: treat as ready so the following accept can block/poll
                                                    self.http_listeners[(-cid - 1) as usize].is_some()
                                                } else if cid >= 0 && (cid as usize) < self.http_streams.len() {
                                                    self.http_streams[cid as usize].as_ref().map(crate::httplib::stream_readable).unwrap_or(false)
                                                } else if cid >= 0 && (cid as usize) < self.file_chans.len() {
                                                    self.file_chans[cid as usize].is_some()
                                                } else { false };
                                                if is_ready { ready.push(cid); }
                                            }
                                            if !ready.is_empty() { n = ready.len() as i64; break; }
                                            crate::arena::sleep_ms(2);
                                        }
                                        SVal::Int(n)
                                    }
                                    "selectedKeys" => {
                                        let chans = match self.host_objs.get(idx) { Some(HostObj::JdkSelector(c, _)) => c.clone(), _ => Vec::new() };
                                        let keys: Vec<SVal> = chans.iter().map(|c| self.host_new(HostObj::JdkSelectionKey(*c, 0, 1))).collect();
                                        SVal::List(keys)
                                    }
                                    "keys" => {
                                        let chans = match self.host_objs.get(idx) { Some(HostObj::JdkSelector(c, _)) => c.clone(), _ => Vec::new() };
                                        let keys: Vec<SVal> = chans.iter().map(|c| self.host_new(HostObj::JdkSelectionKey(*c, 0, 0))).collect();
                                        SVal::List(keys)
                                    }
                                    "wakeup" => SVal::Unit,
                                    "close" => { self.host_objs.set(idx, HostObj::JdkSelector(Vec::new(), Vec::new())); SVal::Unit }
                                    "isOpen" => SVal::Bool(true),
                                    _ => SVal::Unit,
                                };
                                return Ok(res);
                            }
                            HostObj::JdkSelectionKey(cid, _ops, _ready) => {
                                let res = match m.as_str() {
                                    "channel" => {
                                        if cid < 0 && (-cid - 1) < self.http_listeners.len() as i64 { self.host_new(HostObj::JdkServerSocketChannel(-cid - 1)) }
                                        else if cid >= 0 && (cid as usize) < self.file_chans.len() { self.host_new(HostObj::JdkFileChannel(cid as usize)) }
                                        else { self.host_new(HostObj::JdkSocketChannel(cid)) }
                                    }
                                    "isAcceptable" => SVal::Bool(cid < 0),
                                    "isReadable" | "isWritable" | "isConnectable" => SVal::Bool(true),
                                    "readyOps" | "interestOps" => SVal::Int(1),
                                    "cancel" => SVal::Unit,
                                    "attachment" => SVal::Unit,
                                    _ => SVal::Unit,
                                };
                                return Ok(res);
                            }
                            HostObj::JdkDatagramSocket(sidx) => {
                                let res = match m.as_str() {
                                    "getLocalPort" => {
                                        let p = self.udp_socks.get(sidx).and_then(|s| s.as_ref()).map(|s| s.local_port).unwrap_or(0);
                                        SVal::Int(p)
                                    }
                                    "getPort" => SVal::Int(self.udp_socks.get(sidx).and_then(|s| s.as_ref()).map(|s| s.local_port).unwrap_or(0)),
                                    "setSoTimeout" => { let t = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0); if let Some(Some(s)) = self.udp_socks.get_mut(sidx) { s.timeout = t; } SVal::Unit }
                                    "getSoTimeout" => SVal::Int(self.udp_socks.get(sidx).and_then(|s| s.as_ref()).map(|s| s.timeout).unwrap_or(0)),
                                    "close" => { if let Some(slot) = self.udp_socks.get_mut(sidx) { *slot = None; } SVal::Unit }
                                    "isClosed" => SVal::Bool(self.udp_socks.get(sidx).map(|s| s.is_none()).unwrap_or(true)),
                                    "send" => {
                                        let pidx = vals.get(1).and_then(Self::host_idx).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkDatagramPacket(p)) => Some(p), _ => None });
                                        let Some(pidx) = pidx else { return Err(SsaError::Msg(String::from("SocketException: bad packet"))); };
                                        let Some(pkt) = self.udp_packets.get(pidx).cloned() else { return Err(SsaError::Msg(String::from("SocketException: bad packet"))); };
                                        let bytes = pkt.data.get(pkt.offset..(pkt.offset + pkt.length).min(pkt.data.len())).unwrap_or(&[]).to_vec();
                                        if let Some(Some(s)) = self.udp_socks.get(sidx) {
                                            s.sock.send_to(&bytes, &pkt.addr, pkt.port).map_err(|e| SsaError::Msg(alloc::format!("SocketException: {}", e)))?;
                                        }
                                        SVal::Unit
                                    }
                                    "receive" => {
                                        let pidx = vals.get(1).and_then(Self::host_idx).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkDatagramPacket(p)) => Some(p), _ => None });
                                        let Some(pi) = pidx else { return Err(SsaError::Msg(String::from("SocketException: bad packet"))); };
                                        let (buf, h, p) = {
                                            let sock = match self.udp_socks.get(sidx).and_then(|s| s.as_ref()) {
                                                Some(s) => s,
                                                None => return Err(SsaError::Msg(String::from("SocketException: closed"))),
                                            };
                                            sock.sock.recv_from(sock.timeout).map_err(|e| SsaError::Msg(alloc::format!("SocketException: {}", e)))?
                                        };
                                        if let Some(pk) = self.udp_packets.get_mut(pi) {
                                            let cap = pk.length.max(pk.offset).min(pk.data.len());
                                            let off = pk.offset.min(cap);
                                            let take = buf.len().min(cap.saturating_sub(off));
                                            if pk.data.len() < off + take { pk.data.resize(off + take, 0); }
                                            pk.data[off..off + take].copy_from_slice(&buf[..take]);
                                            pk.length = take;
                                            pk.addr = h;
                                            pk.port = p;
                                        }
                                        SVal::Unit
                                    }
                                    _ => SVal::Unit,
                                };
                                return Ok(res);
                            }
                            HostObj::JdkDatagramPacket(pidx) => {
                                let pk = self.udp_packets.get(pidx).cloned();
                                let res = match m.as_str() {
                                    "getData" => pk.as_ref().map(|p| self.host_new(HostObj::JdkByteStr(p.data.clone(), 0, p.data.len() as i64))).unwrap_or(SVal::Unit),
                                    "getLength" => SVal::Int(pk.as_ref().map(|p| p.length as i64).unwrap_or(0)),
                                    "getOffset" => SVal::Int(pk.as_ref().map(|p| p.offset as i64).unwrap_or(0)),
                                    "setData" => {
                                        let bytes = vals.get(1).map(|v| self.host_bytes_arg(v)).unwrap_or_default();
                                        if let Some(p) = self.udp_packets.get_mut(pidx) { p.data = bytes; p.offset = 0; }
                                        SVal::Unit
                                    }
                                    "setLength" => { let n = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize; if let Some(p) = self.udp_packets.get_mut(pidx) { p.length = n; } SVal::Unit }
                                    "getAddress" => pk.as_ref().map(|p| self.host_new(HostObj::JdkInetAddr(p.addr.clone(), 0))).unwrap_or(SVal::Unit),
                                    "getPort" => SVal::Int(pk.as_ref().map(|p| p.port).unwrap_or(0)),
                                    "setPort" => { let n = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0); if let Some(p) = self.udp_packets.get_mut(pidx) { p.port = n; } SVal::Unit }
                                    "setAddress" => {
                                        if let Some(a) = vals.get(1).and_then(Self::host_idx) {
                                            if let Some(HostObj::JdkInetAddr(h, _)) = self.host_objs.get(a) {
                                                if let Some(p) = self.udp_packets.get_mut(pidx) { p.addr = h.clone(); }
                                            }
                                        }
                                        SVal::Unit
                                    }
                                    _ => SVal::Unit,
                                };
                                return Ok(res);
                            }
                            HostObj::JdkByteBuffer(buf, pos, lim) => {
                                let mut buf = buf.clone(); let mut pos = pos; let mut lim = lim;
                                let mut skip_set = false;
                                let res = match m.as_str() {
                                    "putInt" => {
                                        if vals.len() >= 3 {
                                            let i = vals[1].as_int().unwrap_or(0).max(0) as usize;
                                            let v = vals[2].as_int().unwrap_or(0) as i32;
                                            if i + 4 <= buf.len() { buf[i..i + 4].copy_from_slice(&v.to_be_bytes()); }
                                        } else {
                                            let v = vals.get(1).and_then(|x| x.as_int().ok()).unwrap_or(0) as i32;
                                            if pos + 4 <= buf.len() { buf[pos..pos + 4].copy_from_slice(&v.to_be_bytes()); pos += 4; }
                                        }
                                        SVal::Unit
                                    }
                                    "getInt" => {
                                        if let Some(iv) = vals.get(1).and_then(|x| x.as_int().ok()).filter(|_| vals.get(1).and_then(Self::host_idx).is_none()) {
                                            let i = iv.max(0) as usize;
                                            let v = if i + 4 <= buf.len() { i32::from_be_bytes([buf[i], buf[i+1], buf[i+2], buf[i+3]]) as i64 } else { 0 };
                                            skip_set = true; SVal::Int(v)
                                        } else {
                                            let v = if pos + 4 <= buf.len() { i32::from_be_bytes([buf[pos], buf[pos+1], buf[pos+2], buf[pos+3]]) as i64 } else { 0 };
                                            pos = (pos + 4).min(buf.len());
                                            SVal::Int(v)
                                        }
                                    }
                                    "putLong" => {
                                        if vals.len() >= 3 {
                                            let i = vals[1].as_int().unwrap_or(0).max(0) as usize;
                                            let v = vals[2].as_int().unwrap_or(0);
                                            if i + 8 <= buf.len() { buf[i..i + 8].copy_from_slice(&v.to_be_bytes()); }
                                        } else {
                                            let v = vals.get(1).and_then(|x| x.as_int().ok()).unwrap_or(0);
                                            if pos + 8 <= buf.len() { buf[pos..pos + 8].copy_from_slice(&v.to_be_bytes()); pos += 8; }
                                        }
                                        SVal::Unit
                                    }
                                    "getLong" => {
                                        if let Some(iv) = vals.get(1).and_then(|x| x.as_int().ok()).filter(|_| vals.get(1).and_then(Self::host_idx).is_none()) {
                                            let i = iv.max(0) as usize;
                                            let v = if i + 8 <= buf.len() { i64::from_be_bytes(buf[i..i+8].try_into().unwrap()) } else { 0 };
                                            skip_set = true; SVal::Int(v)
                                        } else {
                                            let v = if pos + 8 <= buf.len() { i64::from_be_bytes(buf[pos..pos+8].try_into().unwrap()) } else { 0 };
                                            pos = (pos + 8).min(buf.len());
                                            SVal::Int(v)
                                        }
                                    }
                                    "putShort" => {
                                        if vals.len() >= 3 {
                                            let i = vals[1].as_int().unwrap_or(0).max(0) as usize;
                                            let v = vals[2].as_int().unwrap_or(0) as i16;
                                            if i + 2 <= buf.len() { buf[i..i + 2].copy_from_slice(&v.to_be_bytes()); }
                                        } else {
                                            let v = vals.get(1).and_then(|x| x.as_int().ok()).unwrap_or(0) as i16;
                                            if pos + 2 <= buf.len() { buf[pos..pos+2].copy_from_slice(&v.to_be_bytes()); pos += 2; }
                                        }
                                        SVal::Unit
                                    }
                                    "getShort" => {
                                        if let Some(iv) = vals.get(1).and_then(|x| x.as_int().ok()).filter(|_| vals.get(1).and_then(Self::host_idx).is_none()) {
                                            let i = iv.max(0) as usize;
                                            let v = if i + 2 <= buf.len() { i16::from_be_bytes([buf[i], buf[i+1]]) as i64 } else { 0 };
                                            skip_set = true; SVal::Int(v)
                                        } else {
                                            let v = if pos + 2 <= buf.len() { i16::from_be_bytes([buf[pos], buf[pos+1]]) as i64 } else { 0 };
                                            pos = (pos + 2).min(buf.len());
                                            SVal::Int(v)
                                        }
                                    }
                                    "put" if vals.len() == 3 && matches!(vals[1], SVal::Int(_)) && matches!(vals[2], SVal::Int(_)) => {
                                        let i = vals[1].as_int().unwrap_or(0).max(0) as usize;
                                        let b = vals[2].as_int().unwrap_or(0) as u8;
                                        if i < buf.len() { buf[i] = b; }
                                        SVal::Unit
                                    }
                                    "put" if vals.len() >= 2 => {
                                        // put(byte) or put(byte[])
                                        let arg = &vals[1];
                                        if let Some(h) = Self::host_idx(arg) {
                                            let bytes = self.host_bytes_arg(arg);
                                            let _ = h;
                                            let take = bytes.len().min(buf.len().saturating_sub(pos));
                                            buf[pos..pos + take].copy_from_slice(&bytes[..take]);
                                            pos += take;
                                        } else if matches!(arg, SVal::List(_) | SVal::Cell(_)) {
                                            let bytes = self.host_bytes_arg(arg);
                                            let take = bytes.len().min(buf.len().saturating_sub(pos));
                                            buf[pos..pos + take].copy_from_slice(&bytes[..take]);
                                            pos += take;
                                        } else {
                                            let b = arg.as_int().unwrap_or(0) as u8;
                                            if pos < buf.len() { buf[pos] = b; pos += 1; }
                                        }
                                        SVal::Unit
                                    }
                                    "put" => SVal::Unit,
                                    "get" if vals.len() == 2 && matches!(&vals[1], SVal::Int(i) if (i & HOST_OBJ_TAG) == 0) => {
                                        let i = vals[1].as_int().unwrap_or(0).max(0) as usize;
                                        skip_set = true; SVal::Int(*buf.get(i).unwrap_or(&0) as i64)
                                    }
                                    "get" if vals.len() == 1 => {
                                        let b = if pos < buf.len() { buf[pos] as i64 } else { 0 };
                                        pos = (pos + 1).min(buf.len());
                                        SVal::Int(b)
                                    }
                                    "get" if vals.len() >= 2 => {
                                        // get(byte[]) or get(byte[], off, len)
                                        let arr = vals[1].clone();
                                        let off = vals.get(2).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                                        let len = vals.get(3).and_then(|v| v.as_int().ok()).map(|n| n.max(0) as usize).unwrap_or_else(|| lim.saturating_sub(pos));
                                        let take = len.min(lim.saturating_sub(pos)).min(buf.len().saturating_sub(pos));
                                        let chunk = buf[pos..pos + take].to_vec();
                                        if let Some(ai) = Self::host_idx(&arr) {
                                            self.host_objs.update(ai, |o| if let HostObj::JdkByteStr(bytes, _, _) = o { for (k, b) in chunk.iter().enumerate() { if off + k < bytes.len() { bytes[off + k] = *b; } } });
                                        } else if let SVal::Cell(ci) = arr {
                                            self.cells.update(ci, |slot| if let SVal::List(xs) = slot { for (k, b) in chunk.iter().enumerate() { if off + k < xs.len() { xs[off + k] = SVal::Int(*b as i64); } } });
                                        }
                                        pos += take;
                                        SVal::Int(take as i64)
                                    }
                                    "flip" => { lim = pos; pos = 0; SVal::Unit }
                                    "clear" => { pos = 0; lim = buf.len(); SVal::Unit }
                                    "rewind" => { pos = 0; SVal::Unit }
                                    "remaining" => SVal::Int(lim.saturating_sub(pos) as i64),
                                    "position" if vals.len() <= 1 => SVal::Int(pos as i64),
                                    "position" => { let n = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize; pos = n.min(buf.len()); SVal::Unit }
                                    "limit" if vals.len() <= 1 => SVal::Int(lim as i64),
                                    "limit" => { let n = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize; lim = n.min(buf.len()); SVal::Unit }
                                    "capacity" => SVal::Int(buf.len() as i64),
                                    "hasRemaining" => SVal::Bool(pos < lim),
                                    "array" => self.host_new(HostObj::JdkByteStr(buf.clone(), 0, buf.len() as i64)),
                                    "getBytes" => self.host_new(HostObj::JdkByteStr(buf.clone(), 0, buf.len() as i64)),
                                    "force" | "load" => {
                                        if let Some((path, base)) = self.mapped_paths.get(&idx).cloned() {
                                            let _ = crate::httplib::file_write_at(&path, base, &buf);
                                        }
                                        SVal::Unit
                                    }
                                    "isLoaded" => SVal::Bool(true),
                                    "asReadOnlyBuffer" | "duplicate" | "slice" => self.host_new(HostObj::JdkByteBuffer(buf.clone(), pos, lim)),
                                    _ => SVal::Unit,
                                };
                                // Mapped buffer: persist writes back to the underlying file at the base position.
                                if let Some((path, base)) = self.mapped_paths.get(&idx).cloned() {
                                    if !matches!(m.as_str(), "get" | "getInt" | "getLong" | "getShort" | "remaining" | "position" | "limit" | "capacity" | "hasRemaining" | "array" | "getBytes" | "force" | "load" | "isLoaded" | "asReadOnlyBuffer" | "duplicate" | "slice") {
                                        let _ = crate::httplib::file_write_at(&path, base, &buf);
                                    }
                                }
                                if !skip_set { self.host_objs.set(idx, HostObj::JdkByteBuffer(buf, pos, lim)); }
                                return Ok(res);
                            }
                            HostObj::JdkInetAddr(host, port) => {
                                let res = match m.as_str() {
                                    "getHostString" | "getHostName" | "toString" => SVal::Str(host.clone()),
                                    "getPort" => SVal::Int(port),
                                    "getAddress" => self.host_new(HostObj::JdkInetAddr(host.clone(), 0)),
                                    "isUnresolved" => SVal::Bool(false),
                                    "getHostAddress" | "getCanonicalHostName" => SVal::Str(host.clone()),
                                    "isLoopbackAddress" => SVal::Bool(host.starts_with("127.") || host == "localhost"),
                                    "isAnyLocalAddress" => SVal::Bool(host == "0.0.0.0"),
                                    _ => SVal::Unit,
                                };
                                return Ok(res);
                            }
                            HostObj::JdkLocale(name) => {
                                let res = match m.as_str() {
                                    "toString" => SVal::Str(name.clone()),
                                    "toLanguageTag" => SVal::Str(name.replace('_', "-")),
                                    "getLanguage" => SVal::Str(name.split('_').next().unwrap_or("").to_string()),
                                    "getCountry" => SVal::Str(name.split('_').nth(1).unwrap_or("").to_string()),
                                    "getDisplayName" => SVal::Str(crate::jnetlib::locale_display_name(&name)),
                                    "getDisplayLanguage" => SVal::Str(crate::jnetlib::locale_display_language(&name)),
                                    "getDisplayCountry" => SVal::Str(crate::jnetlib::locale_display_country(&name)),
                                    "equals" => {
                                        let other = vals.get(1).map(|v| self.val_to_string(v)).unwrap_or_default();
                                        SVal::Bool(other == name)
                                    }
                                    "setDefault" => SVal::Unit,
                                    _ => SVal::Str(name.clone()),
                                };
                                return Ok(res);
                            }
                            HostObj::JdkCurrency(code) => {
                                let res = match m.as_str() {
                                    "getCurrencyCode" | "toString" => SVal::Str(code.clone()),
                                    "getSymbol" => SVal::Str(crate::jnetlib::currency_symbol(&code)),
                                    "getDefaultFractionDigits" => SVal::Int(crate::jnetlib::currency_fraction_digits(&code)),
                                    _ => SVal::Str(code.clone()),
                                };
                                return Ok(res);
                            }
                            HostObj::JdkUrl(raw) => {
                                if m == "openConnection" {
                                    let u = crate::jnetlib::parse_uri(&raw);
                                    let url_s = if u.scheme.is_empty() { raw.clone() } else { raw.clone() };
                                    let st = HttpConnState { method: String::from("GET"), url: url_s, req_headers: Vec::new(), body: Vec::new(), do_output: false, fetched: false, code: 0, resp_body: Vec::new(), resp_headers: Vec::new() };
                                    return Ok(self.host_new(HostObj::JdkHttpConn(st)));
                                }
                            }
                            HostObj::JdkHttpConn(st) => {
                                let res = match m.as_str() {
                                    "setRequestMethod" => { let v = vals.get(1).map(|x| self.val_to_string(x)).unwrap_or_default(); self.host_objs.set(idx, HostObj::JdkHttpConn(HttpConnState { method: v, ..st })); SVal::Unit }
                                    "setDoOutput" => { let b = vals.get(1).and_then(|x| x.as_int().ok()).unwrap_or(0) != 0; self.host_objs.set(idx, HostObj::JdkHttpConn(HttpConnState { do_output: b, ..st })); SVal::Unit }
                                    "setRequestProperty" => {
                                        let k = vals.get(1).map(|x| self.val_to_string(x)).unwrap_or_default();
                                        let v = vals.get(2).map(|x| self.val_to_string(x)).unwrap_or_default();
                                        let mut hs = st.req_headers.clone();
                                        hs.push((k, v));
                                        self.host_objs.set(idx, HostObj::JdkHttpConn(HttpConnState { req_headers: hs, ..st }));
                                        SVal::Unit
                                    }
                                    "getOutputStream" => self.host_new(HostObj::JdkHttpOut(idx)),
                                    "getResponseCode" => { self.http_conn_fetch(idx)?; match self.host_objs.get(idx) { Some(HostObj::JdkHttpConn(h)) => SVal::Int(h.code), _ => SVal::Int(0) } }
                                    "getResponseMessage" => { self.http_conn_fetch(idx)?; match self.host_objs.get(idx) { Some(HostObj::JdkHttpConn(h)) => SVal::Str(String::from(crate::httplib::status_text(h.code))), _ => SVal::Str(String::new()) } }
                                    "getInputStream" => { self.http_conn_fetch(idx)?; match self.host_objs.get(idx) { Some(HostObj::JdkHttpConn(h)) => self.host_new(HostObj::JdkMemIn(h.resp_body.clone(), 0)), _ => self.host_new(HostObj::JdkMemIn(Vec::new(), 0)) } }
                                    "getHeaderField" => {
                                        self.http_conn_fetch(idx)?;
                                        let name = vals.get(1).map(|x| self.val_to_string(x)).unwrap_or_default().to_ascii_lowercase();
                                        match self.host_objs.get(idx) {
                                            Some(HostObj::JdkHttpConn(h)) => h.resp_headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(&name)).map(|(_, v)| SVal::Str(v.clone())).unwrap_or(SVal::Unit),
                                            _ => SVal::Unit,
                                        }
                                    }
                                    "getURL" => {
                                        match self.host_objs.get(idx) {
                                            Some(HostObj::JdkHttpConn(h)) => self.host_new(HostObj::JdkUrl(h.url.clone())),
                                            _ => self.host_new(HostObj::JdkUrl(String::new())),
                                        }
                                    }
                                    "getContentType" | "getContentEncoding" => {
                                        self.http_conn_fetch(idx)?;
                                        let name = m.clone();
                                        match self.host_objs.get(idx) {
                                            Some(HostObj::JdkHttpConn(h)) => h.resp_headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(&name.replace("get", "").replace("Content", "content-"))).map(|(_, v)| SVal::Str(v.clone())).unwrap_or(SVal::Unit),
                                            _ => SVal::Unit,
                                        }
                                    }
                                    "getContentLength" | "getContentLengthLong" => {
                                        self.http_conn_fetch(idx)?;
                                        match self.host_objs.get(idx) {
                                            Some(HostObj::JdkHttpConn(h)) => SVal::Int(h.resp_body.len() as i64),
                                            _ => SVal::Int(0),
                                        }
                                    }
                                    "setConnectTimeout" | "setReadTimeout" => SVal::Unit,
                                    "connect" => { self.http_conn_fetch(idx)?; SVal::Unit }
                                    "disconnect" => SVal::Unit,
                                    _ => SVal::Unit,
                                };
                                return Ok(res);
                            }
                            HostObj::JdkHttpOut(conn_idx) => {
                                let res = match m.as_str() {
                                    "write" => {
                                        let data = match vals.get(1) { Some(v) => self.bytes_of_host(v), None => Vec::new() };
                                        self.host_objs.update(conn_idx, |o| if let HostObj::JdkHttpConn(slot) = o {
                                            slot.body.extend_from_slice(&data);
                                        });
                                        SVal::Unit
                                    }
                                    "flush" | "close" => SVal::Unit,
                                    _ => SVal::Unit,
                                };
                                return Ok(res);
                            }
                            HostObj::JdkMemIn(data, cur) => {
                                let res = match m.as_str() {
                                    "read" if vals.len() <= 1 => {
                                        if cur < data.len() { SVal::Int(data[cur] as i64) } else { SVal::Int(-1) }
                                    }
                                    "read" => {
                                        let arr = vals.get(1).cloned().unwrap_or(SVal::Unit);
                                        let off = vals.get(2).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                                        let maxn = vals.get(3).and_then(|v| v.as_int().ok()).map(|n| n.max(0) as usize)
                                            .unwrap_or_else(|| match &arr {
                                                SVal::List(xs) => xs.len(),
                                                other => if let Some(ai) = Self::host_idx(other) {
                                                    match self.host_objs.get(ai) { Some(HostObj::JdkByteStr(bs, bo, bl)) => if bl > 0 { bl as usize } else { bs.len().saturating_sub(bo as usize) }, _ => 0 }
                                                } else { 0 },
                                            });
                                        let avail = data.len().saturating_sub(cur);
                                        let take = avail.min(maxn);
                                        let chunk = &data[cur..cur + take];
                                        if let SVal::Cell(ci) = arr {
                                            self.cells.update(ci, |slot| {
                                                if let SVal::List(l) = slot { for k in 0..take { if off + k < l.len() { l[off + k] = SVal::Int(chunk[k] as i64); } } }
                                            });
                                        } else if let Some(ai) = Self::host_idx(&arr) {
                                            self.host_objs.update(ai, |o| if let HostObj::JdkByteStr(bytes, boff, _) = o {
                                                for k in 0..take { let pos = *boff as usize + off + k; if pos < bytes.len() { bytes[pos] = chunk[k]; } }
                                            });
                                        }
                                        self.host_objs.set(idx, HostObj::JdkMemIn(data.clone(), cur + take));
                                        SVal::Int(take as i64)
                                    }
                                    "close" => SVal::Unit,
                                    "available" => SVal::Int(data.len().saturating_sub(cur) as i64),
                                    _ => SVal::Unit,
                                };
                                return Ok(res);
                            }
                            HostObj::JdkStreamWrap(_is_in, cid) => {
                                let res = match m.as_str() {
                                    "write" => {
                                        // `write(int)` writes a single byte; `write(byte[])` writes the array.
                                        let data = match vals.get(1) {
                                            Some(v) if matches!(v, SVal::List(_) | SVal::Cell(_)) => self.bytes_of_host(v),
                                            Some(v) if Self::host_idx(v).is_some() => self.bytes_of_host(v),
                                            Some(v) => alloc::vec![self.host_value(v).as_int().unwrap_or(0) as u8],
                                            None => Vec::new(),
                                        };
                                        if cid >= 0 && (cid as usize) < self.http_streams.len() {
                                            if let Some(st) = self.http_streams[cid as usize].as_mut() {
                                                crate::httplib::send_all(st, &data);
                                            }
                                        }
                                        SVal::Unit
                                    }
                                    "flush" => SVal::Unit,
                                    "read" if vals.len() <= 1 => {
                                        // Read from the socket; when a peer is still sending, retry briefly
                                        // before reporting EOF (-1) so consecutive single-byte reads see
                                        // every byte the writer flushed.
                                        let mut tries = 0;
                                        loop {
                                            let key = cid.max(0) as usize;
                                            if self.socket_readbuf.get(&key).map(|b| b.is_empty()).unwrap_or(true) {
                                                let data = if cid >= 0 && (cid as usize) < self.http_streams.len() {
                                                    self.http_streams[cid as usize].as_mut().map(|st| crate::httplib::read_available(st, 200)).unwrap_or_default()
                                                } else { Vec::new() };
                                                self.socket_readbuf.insert(key, data);
                                            }
                                            let b = self.socket_readbuf.get_mut(&key).and_then(|v| if v.is_empty() { None } else { Some(v.remove(0)) });
                                            if let Some(b) = b { return Ok(SVal::Int(b as i64)); }
                                            // A closed peer (read returned 0 bytes) means EOF; retry a few
                                            // times for data still in flight.
                                            tries += 1;
                                            if tries >= 5 { return Ok(SVal::Int(-1)); }
                                            crate::arena::sleep_ms(5);
                                        }
                                    }
                                    "read" => {
                                        let arr = vals.get(1).cloned().unwrap_or(SVal::Unit);
                                        let off = vals.get(2).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                                        let maxn = vals.get(3).and_then(|v| v.as_int().ok()).map(|n| n.max(0) as usize)
                                            .unwrap_or_else(|| match &arr {
                                                SVal::List(xs) => xs.len(),
                                                other => if let Some(ai) = Self::host_idx(other) {
                                                    match self.host_objs.get(ai) { Some(HostObj::JdkByteStr(bs, bo, bl)) => if bl > 0 { bl as usize } else { bs.len().saturating_sub(bo as usize) }, _ => 0 }
                                                } else { 0 },
                                            });
                                        let data = if cid >= 0 && (cid as usize) < self.http_streams.len() {
                                            self.http_streams[cid as usize].as_mut().map(|st| crate::httplib::read_available(st, 5000)).unwrap_or_default()
                                        } else { Vec::new() };
                                        let take = data.len().min(maxn);
                                        if let SVal::Cell(ci) = arr {
                                            self.cells.update(ci, |slot| {
                                                if let SVal::List(l) = slot { for k in 0..take { if off + k < l.len() { l[off + k] = SVal::Int(data[k] as i64); } } }
                                            });
                                        } else if let Some(ai) = Self::host_idx(&arr) {
                                            self.host_objs.update(ai, |o| if let HostObj::JdkByteStr(bytes, boff, _) = o {
                                                for k in 0..take { let pos = *boff as usize + off + k; if pos < bytes.len() { bytes[pos] = data[k]; } }
                                            });
                                        }
                                        SVal::Int(take as i64)
                                    }
                                    "close" => {
                                        if cid >= 0 && (cid as usize) < self.http_streams.len() {
                                            if let Some(st) = self.http_streams[cid as usize].as_mut() { crate::httplib::close(st); }
                                        }
                                        SVal::Unit
                                    }
                                    "available" => SVal::Int(0),
                                    _ => SVal::Unit,
                                };
                                return Ok(res);
                            }
                            _ => {}
                        }
                    }
                }
            }
            if (short_owner == "String" || owner == "java/lang/String") && vals.first().map(|v| matches!(v, SVal::Str(_))).unwrap_or(false) {
                let s0 = match &vals[0] { SVal::Str(x) => x.clone(), _ => String::new() };
                let res = match m.as_str() {
                    "toUpperCase" => SVal::Str(s0.to_uppercase()),
                    "toLowerCase" => SVal::Str(s0.to_lowercase()),
                    "trim" => SVal::Str(s0.trim().to_string()),
                    "length" => SVal::Int(s0.chars().count() as i64),
                    "isEmpty" => SVal::Bool(s0.is_empty()),
                    "toString" => SVal::Str(s0),
                    "equals" => SVal::Bool(vals.get(1).map(|v| self.val_to_string(v) == s0).unwrap_or(false)),
                    "startsWith" => SVal::Bool(vals.get(1).map(|v| s0.starts_with(&self.val_to_string(v))).unwrap_or(false)),
                    "endsWith" => SVal::Bool(vals.get(1).map(|v| s0.ends_with(&self.val_to_string(v))).unwrap_or(false)),
                    "contains" => SVal::Bool(vals.get(1).map(|v| s0.contains(&self.val_to_string(v))).unwrap_or(false)),
                    "isBlank" => SVal::Bool(s0.chars().all(|c| c.is_whitespace())),
                    "strip" => SVal::Str(s0.trim().to_string()),
                    "stripLeading" => SVal::Str(s0.trim_start().to_string()),
                    "stripTrailing" => SVal::Str(s0.trim_end().to_string()),
                    "indexOf" => SVal::Int(vals.get(1).map(|v| { let pat = self.val_to_string(v); s0.find(&pat).map(|i| s0[..i].chars().count() as i64).unwrap_or(-1) }).unwrap_or(-1)),
                    "substring" => {
                        let ch: alloc::vec::Vec<char> = s0.chars().collect();
                        let a = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                        let b = vals.get(2).and_then(|v| v.as_int().ok()).map(|x| x.max(0) as usize).unwrap_or(ch.len());
                        let a = a.min(ch.len()); let b = b.min(ch.len()).max(a);
                        SVal::Str(ch[a..b].iter().collect())
                    }
                    "getBytes" => self.host_new(HostObj::JdkByteStr(s0.into_bytes(), 0, 0)),
                    _ => SVal::Str(s0),
                };
                return Ok(res);
            }
            if (short_owner == "String" || owner == "java/lang/String") && vals.first().map(|v| matches!(v, SVal::Str(_))).unwrap_or(false) {
                let s0 = match &vals[0] { SVal::Str(x) => x.clone(), _ => String::new() };
                let res = match m.as_str() {
                    "toUpperCase" => SVal::Str(s0.to_uppercase()),
                    "toLowerCase" => SVal::Str(s0.to_lowercase()),
                    "trim" => SVal::Str(s0.trim().to_string()),
                    "length" => SVal::Int(s0.chars().count() as i64),
                    "isEmpty" => SVal::Bool(s0.is_empty()),
                    "toString" => SVal::Str(s0),
                    "equals" => SVal::Bool(vals.get(1).map(|v| self.val_to_string(v) == s0).unwrap_or(false)),
                    "startsWith" => SVal::Bool(vals.get(1).map(|v| s0.starts_with(&self.val_to_string(v))).unwrap_or(false)),
                    "endsWith" => SVal::Bool(vals.get(1).map(|v| s0.ends_with(&self.val_to_string(v))).unwrap_or(false)),
                    "contains" => SVal::Bool(vals.get(1).map(|v| s0.contains(&self.val_to_string(v))).unwrap_or(false)),
                    "isBlank" => SVal::Bool(s0.chars().all(|c| c.is_whitespace())),
                    "strip" => SVal::Str(s0.trim().to_string()),
                    "stripLeading" => SVal::Str(s0.trim_start().to_string()),
                    "stripTrailing" => SVal::Str(s0.trim_end().to_string()),
                    "indexOf" => SVal::Int(vals.get(1).map(|v| { let pat = self.val_to_string(v); s0.find(&pat).map(|i| s0[..i].chars().count() as i64).unwrap_or(-1) }).unwrap_or(-1)),
                    "substring" => {
                        let ch: alloc::vec::Vec<char> = s0.chars().collect();
                        let a = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                        let b = vals.get(2).and_then(|v| v.as_int().ok()).map(|x| x.max(0) as usize).unwrap_or(ch.len());
                        let a = a.min(ch.len()); let b = b.min(ch.len()).max(a);
                        SVal::Str(ch[a..b].iter().collect())
                    }
                    "getBytes" => self.host_new(HostObj::JdkByteStr(s0.into_bytes(), 0, 0)),
                    _ => SVal::Str(s0),
                };
                return Ok(res);
            }
            if short_owner == "Object" && m == "toString" {
                let v = vals.first().cloned().unwrap_or(SVal::Unit);
                let is_jdk_host = Self::host_idx(&v).map(|idx| matches!(self.host_objs.get(idx),
                    Some(HostObj::JdkList(_)) | Some(HostObj::JdkStream(_)) | Some(HostObj::JdkMap(_)) | Some(HostObj::JdkAtomic(..))
                    | Some(HostObj::JdkOptional(_)) | Some(HostObj::JdkOptionalInt(_)) | Some(HostObj::JdkCollector(..))
                    | Some(HostObj::JdkThreadLocal(..)) | Some(HostObj::JdkTimeUnit(_)))).unwrap_or(false);
                if is_jdk_host {
                    return Ok(SVal::Str(self.host_obj_string(&v).unwrap_or_else(|| self.val_to_string(&v))));
                }
                return self.jvm_extern(name, vals);
            }
            if short_owner == "Stream" || short_owner == "IntStream" || short_owner == "BaseStream" {
                let recv = vals.first().cloned().unwrap_or(SVal::Unit);
                let args = &vals[1..];
                let items = self.host_list_items(&recv);
                let call_fn = |this: &mut Self, fnv: &SVal, a: &[SVal]| -> Result<SVal, SsaError> {
                    if let Some(idx) = Self::host_idx(fnv) {
                        if let Some(HostObj::JdkFn(clo)) = this.host_objs.get(idx) {
                            if let SVal::Clo(fi, _) = &clo {
                                if *fi == u16::MAX {
                                    let x = a.first().and_then(|v| v.as_int().ok()).unwrap_or(0);
                                    let y = a.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0);
                                    return Ok(SVal::Int(if x < y { 1 } else if x > y { -1 } else { 0 }));
                                }
                            }
                            return this.jvm_call_closure(prog, &clo, a);
                        }
                    }
                    this.jvm_call_closure(prog, fnv, a)
                };
                match m.as_str() {
                    "filter" | "mapToInt" | "mapToLong" | "map" | "peek" => {
                        let f = args.first().cloned().unwrap_or(SVal::Unit);
                        let mut out = Vec::new();
                        for x in items {
                            let r = Self::jvm_word(&call_fn(self, &f, &[x.clone()])?);
                            if m == "filter" {
                                if !matches!(r, SVal::Int(0) | SVal::Unit | SVal::Bool(false)) { out.push(x); }
                            } else if m == "peek" { out.push(x); }
                            else { out.push(r); }
                        }
                        return Ok(self.host_new(HostObj::JdkStream(out)));
                    }
                    "sorted" => {
                        let mut out = items;
                        if let Some(cmp) = args.first() {
                            let mut reverse = false;
                            if let Some(ci) = Self::host_idx(cmp) {
                                if let Some(HostObj::JdkCollector(k, _)) = self.host_objs.get(ci) { if k == "reverseOrder" { reverse = true; } }
                            }
                            if reverse {
                                out.sort_by(|a, b| crate::cmp_vals(&self.deep_resolve(b), &self.deep_resolve(a)));
                            } else {
                                for i in 1..out.len() {
                                    let mut j = i;
                                    while j > 0 {
                                        let r = Self::jvm_word(&call_fn(self, cmp, &[out[j - 1].clone(), out[j].clone()])?);
                                        let gt = match r { SVal::Int(n) => n > 0, SVal::Bool(b) => b, SVal::Float(f) => f > 0.0, _ => false };
                                        if gt { out.swap(j - 1, j); j -= 1; } else { break; }
                                    }
                                }
                            }
                        } else {
                            out.sort_by(|a, b| crate::cmp_vals(&self.deep_resolve(a), &self.deep_resolve(b)));
                        }
                        return Ok(self.host_new(HostObj::JdkStream(out)));
                    }
                    "distinct" => {
                        let mut out: Vec<SVal> = Vec::new();
                        for x in items { if !out.iter().any(|y| crate::cmp_vals(&self.deep_resolve(y), &self.deep_resolve(&x)) == core::cmp::Ordering::Equal) { out.push(x); } }
                        return Ok(self.host_new(HostObj::JdkStream(out)));
                    }
                    "limit" | "skip" => {
                        let n = args.first().and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                        let out = if m == "limit" { items.into_iter().take(n).collect() } else { items.into_iter().skip(n).collect() };
                        return Ok(self.host_new(HostObj::JdkStream(out)));
                    }
                    "boxed" => return Ok(self.host_new(HostObj::JdkStream(items))),
                    "count" => return Ok(SVal::Int(items.len() as i64)),
                    "sum" => {
                        let mut s = 0i64;
                        for x in items { s += x.as_int().unwrap_or(0); }
                        return Ok(SVal::Int(s));
                    }
                    "collect" => {
                        let col = args.first().cloned().unwrap_or(SVal::Unit);
                        if let Some(idx) = Self::host_idx(&col) {
                            if let Some(HostObj::JdkCollectorFn(kind, f, g)) = self.host_objs.get(idx) {
                                let call = |this: &mut Self, fnv: &SVal, a: &[SVal]| -> Result<SVal, SsaError> {
                                    if let Some(fi) = Self::host_idx(fnv) {
                                        if let Some(HostObj::JdkFn(c)) = this.host_objs.get(fi) {
                                            return this.jvm_call_closure(prog, &c, a);
                                        }
                                    }
                                    this.jvm_call_closure(prog, fnv, a)
                                };
                                match kind.as_str() {
                                    "summingInt" | "summarizingInt" | "averagingInt" | "summingDouble" => {
                                        let mut vals_i: Vec<i64> = Vec::new();
                                        let mut total_d = 0.0f64;
                                        let mut total_i = 0i64;
                                        for x in &items {
                                            let r = call(self, &f, &[x.clone()])?;
                                            let v = match &r { SVal::Float(ff) => *ff, _ => r.as_int().unwrap_or(0) as f64 };
                                            total_d += v; total_i += v as i64; vals_i.push(v as i64);
                                        }
                                        return Ok(match kind.as_str() {
                                            "summingInt" => SVal::Int(total_i),
                                            "summingDouble" => SVal::Float(total_d),
                                            "averagingInt" => SVal::Float(if vals_i.is_empty() { 0.0 } else { total_d / vals_i.len() as f64 }),
                                            _ => {
                                                let count = vals_i.len() as i64;
                                                let min = if vals_i.is_empty() { i32::MAX as i64 } else { *vals_i.iter().min().unwrap() };
                                                let max = if vals_i.is_empty() { i32::MIN as i64 } else { *vals_i.iter().max().unwrap() };
                                                let avg = if vals_i.is_empty() { 0.0 } else { total_d / count as f64 };
                                                SVal::Str(alloc::format!("IntSummaryStatistics{{count={}, sum={}, min={}, average={:.6}, max={}}}", count, total_i, min, avg, max))
                                            }
                                        });
                                    }
                                    "groupingBy" => {
                                        let mut map = build_grouping(self, prog, &items, &f)?;
                                        // Downstream collector: counting / toSet / joining / toList.
                                        let down = if let Some(gi) = Self::host_idx(&g) { self.host_objs.get(gi) } else { None };
                                        match down {
                                            Some(HostObj::JdkCollector(k2, sep2)) => {
                                                for (_, v) in map.iter_mut() {
                                                    let xs = match Self::host_idx(v).and_then(|i| self.host_objs.get(i)) { Some(HostObj::JdkList(xs)) => xs, _ => Vec::new() };
                                                    *v = match k2.as_str() {
                                                        "counting" => SVal::Int(xs.len() as i64),
                                                        "joining" => { let parts: Vec<String> = xs.iter().map(|x| self.val_to_string(&self.host_value(x))).collect(); SVal::Str(parts.join(&sep2)) }
                                                        "toSet" => { let mut out: Vec<SVal> = Vec::new(); for x in xs { if !out.iter().any(|y| crate::cmp_vals(y, &x) == core::cmp::Ordering::Equal) { out.push(x); } } self.host_new(HostObj::JdkList(out)) }
                                                        _ => {
                                                            let mut out = Vec::new();
                                                            for x in xs { out.push(self.to_plain_value(&x)); }
                                                            SVal::Cell(self.cells.push(SVal::List(out)))
                                                        }
                                                    };
                                                }
                                            }
                                            _ => {}
                                        }
                                        return Ok(self.host_new(HostObj::JdkMap(map)));
                                    }
                                    "partitioningBy" => {
                                        let mut yes: Vec<SVal> = Vec::new(); let mut no: Vec<SVal> = Vec::new();
                                        for x in &items {
                                            let r = call(self, &f, &[x.clone()])?;
                                            let t = !matches!(r, SVal::Int(0) | SVal::Unit | SVal::Bool(false));
                                            if t { yes.push(self.host_value(x)); } else { no.push(self.host_value(x)); }
                                        }
                                        let map = alloc::vec![
                                            (SVal::Bool(false), self.host_new(HostObj::JdkList(no))),
                                            (SVal::Bool(true), self.host_new(HostObj::JdkList(yes))),
                                        ];
                                        return Ok(self.host_new(HostObj::JdkMap(map)));
                                    }
                                    "toCollection" => {
                                        let mut out: Vec<SVal> = Vec::new();
                                        for x in &items { out.push(self.host_value(x)); }
                                        return Ok(self.host_new(HostObj::JdkList(out)));
                                    }
                                    _ => {}
                                }
                            }
                            if let Some(HostObj::JdkCollector(kind, sep)) = self.host_objs.get(idx) {
                                match kind.as_str() {
                                    "toList" => return Ok(self.host_new(HostObj::JdkList(items))),
                                    "toSet" => {
                                        let mut out: Vec<SVal> = Vec::new();
                                        for x in items { if !out.iter().any(|y| crate::cmp_vals(y, &x) == core::cmp::Ordering::Equal) { out.push(x); } }
                                        return Ok(self.host_new(HostObj::JdkList(out)));
                                    }
                                    "joining" => {
                                        let parts: Vec<String> = items.iter().map(|x| self.val_to_string(&self.host_value(x))).collect();
                                        if sep.contains('\u{1}') {
                                            let ps: Vec<&str> = sep.splitn(3, '\u{1}').collect();
                                            return Ok(SVal::Str(alloc::format!("{}{}{}", ps.get(1).copied().unwrap_or(""), parts.join(ps.first().copied().unwrap_or("")), ps.get(2).copied().unwrap_or(""))));
                                        }
                                        return Ok(SVal::Str(parts.join(&sep)));
                                    }
                                    "counting" => return Ok(SVal::Int(items.len() as i64)),
                                    "summingInt" => {
                                        let f = args.get(1).cloned().unwrap_or(SVal::Unit);
                                        let mut total = 0i64;
                                        for x in &items { let rv = call_fn(self, &f, &[x.clone()])?; total += if let SVal::Float(ff) = rv { ff as i64 } else { rv.as_int().unwrap_or(0) }; }
                                        return Ok(SVal::Int(total));
                                    }
                                    "summingDouble" => {
                                        let f = args.get(1).cloned().unwrap_or(SVal::Unit);
                                        let mut total = 0.0f64;
                                        for x in &items { let v = call_fn(self, &f, &[x.clone()])?; total += if let SVal::Float(ff) = v { ff } else { v.as_int().unwrap_or(0) as f64 }; }
                                        return Ok(SVal::Float(total));
                                    }
                                    "averagingInt" => {
                                        let f = args.get(1).cloned().unwrap_or(SVal::Unit);
                                        let mut total = 0i64;
                                        for x in &items { let rv = call_fn(self, &f, &[x.clone()])?; total += if let SVal::Float(ff) = rv { ff as i64 } else { rv.as_int().unwrap_or(0) }; }
                                        let avg = if items.is_empty() { 0.0 } else { total as f64 / items.len() as f64 };
                                        return Ok(SVal::Float(avg));
                                    }
                                    "summarizingInt" => {
                                        let f = args.get(1).cloned().unwrap_or(SVal::Unit);
                                        let mut vals: Vec<i64> = Vec::new();
                                        for x in &items { let v = call_fn(self, &f, &[x.clone()])?; vals.push(if let SVal::Float(ff) = v { ff as i64 } else { v.as_int().unwrap_or(0) }); }
                                        let count = vals.len() as i64;
                                        let sum: i64 = vals.iter().sum();
                                        let min = if vals.is_empty() { i32::MAX as i64 } else { *vals.iter().min().unwrap() };
                                        let max = if vals.is_empty() { i32::MIN as i64 } else { *vals.iter().max().unwrap() };
                                        let avg = if vals.is_empty() { 0.0 } else { sum as f64 / count as f64 };
                                        return Ok(SVal::Str(alloc::format!("IntSummaryStatistics{{count={}, sum={}, min={}, average={:.6}, max={}}}", count, sum, min, avg, max)));
                                    }
                                    "groupingBy" => {
                                        let f = args.get(1).cloned().unwrap_or(SVal::Unit);
                                        let map = build_grouping(self, prog, &items, &f)?;
                                        return Ok(self.host_new(HostObj::JdkMap(map)));
                                    }
                                    "groupingByCount" => {
                                        let f = args.get(1).cloned().unwrap_or(SVal::Unit);
                                        let map = build_grouping_count(self, prog, &items, &f)?;
                                        return Ok(self.host_new(HostObj::JdkMap(map)));
                                    }
                                    "partitioningBy" => {
                                        let f = args.get(1).cloned().unwrap_or(SVal::Unit);
                                        let mut yes: Vec<SVal> = Vec::new(); let mut no: Vec<SVal> = Vec::new();
                                        for x in &items {
                                            let r = Self::jvm_word(&call_fn(self, &f, &[x.clone()])?);
                                            let t = !matches!(r, SVal::Int(0) | SVal::Unit | SVal::Bool(false));
                                            if t { yes.push(self.host_value(x)); } else { no.push(self.host_value(x)); }
                                        }
                                        let map = alloc::vec![
                                            (SVal::Bool(false), self.host_new(HostObj::JdkList(no))),
                                            (SVal::Bool(true), self.host_new(HostObj::JdkList(yes))),
                                        ];
                                        return Ok(self.host_new(HostObj::JdkMap(map)));
                                    }
                                    "toCollection" => {
                                        let f = args.get(1).cloned().unwrap_or(SVal::Unit);
                                        let mut out: Vec<SVal> = Vec::new();
                                        for x in &items {
                                            let empty = self.host_new(HostObj::JdkList(Vec::new()));
                                            let _ = call_fn(self, &f, &[empty])?;
                                            out.push(self.host_value(x));
                                        }
                                        return Ok(self.host_new(HostObj::JdkList(out)));
                                    }
                                    _ => {}
                                }
                            }
                        }
                        return Ok(self.host_new(HostObj::JdkList(items)));
                    }
                    "anyMatch" | "allMatch" | "noneMatch" => {
                        let f = args.first().cloned().unwrap_or(SVal::Unit);
                        let mut any = false; let mut all = true;
                        for x in &items {
                            let r = Self::jvm_word(&call_fn(self, &f, &[x.clone()])?);
                            let truthy = !matches!(r, SVal::Int(0) | SVal::Unit | SVal::Bool(false));
                            if truthy { any = true; } else { all = false; }
                        }
                        let res = match m.as_str() { "anyMatch" => any, "allMatch" => all, _ => !any };
                        return Ok(SVal::Bool(res));
                    }
                    "findFirst" | "findAny" => return Ok(self.host_new(HostObj::JdkOptional(items.into_iter().next()))),
                    "parallel" | "sequential" | "unordered" => return Ok(self.host_new(HostObj::JdkStream(items))),
                    "reduce" if args.len() == 2 => {
                        let init = args[0].clone();
                        let f = args[1].clone();
                        let mut acc = init;
                        for x in items { acc = Self::jvm_word(&call_fn(self, &f, &[acc, x])?); }
                        return Ok(acc);
                    }
                    "reduce" if args.len() == 1 => {
                        let f = args[0].clone();
                        let mut it = items.into_iter();
                        let mut acc = it.next().unwrap_or(SVal::Unit);
                        for x in it { acc = Self::jvm_word(&call_fn(self, &f, &[acc, x])?); }
                        return Ok(self.host_new(HostObj::JdkOptional(Some(acc))));
                    }
                    "forEach" => {
                        let f = args.first().cloned().unwrap_or(SVal::Unit);
                        for x in items { let _ = call_fn(self, &f, &[x])?; }
                        return Ok(SVal::Unit);
                    }
                    "toList" | "toArray" => return Ok(self.host_new(HostObj::JdkList(items))),
                    "max" | "min" => {
                        let mut best = items.first().cloned().unwrap_or(SVal::Unit);
                        for x in items.iter().skip(1) {
                            let ord = crate::cmp_vals(&self.deep_resolve(x), &self.deep_resolve(&best));
                            let take = if m == "max" { ord == core::cmp::Ordering::Greater } else { ord == core::cmp::Ordering::Less };
                            if take { best = x.clone(); }
                        }
                        return Ok(self.host_new(HostObj::JdkOptionalInt(Some(best))));
                    }
                    "mapToObj" => {
                        let f = args.first().cloned().unwrap_or(SVal::Unit);
                        let mut out = Vec::new();
                        for x in items { out.push(Self::jvm_word(&call_fn(self, &f, &[x])?)); }
                        return Ok(self.host_new(HostObj::JdkStream(out)));
                    }
                    _ => {}
                }
            }
            if short_owner == "OptionalInt" || short_owner == "Optional" || short_owner == "OptionalLong" {
                let recv = vals.first().cloned().unwrap_or(SVal::Unit);
                match self.host_objs.get(Self::host_idx(&recv).unwrap_or(usize::MAX)) {
                    Some(HostObj::JdkOptional(opt)) => {
                        return Ok(match m.as_str() {
                            "get" | "orElseGet" => opt.clone().unwrap_or(SVal::Unit),
                            "orElse" => opt.clone().unwrap_or_else(|| vals.get(1).cloned().unwrap_or(SVal::Unit)),
                            "isPresent" => SVal::Bool(opt.is_some()),
                            "isEmpty" => SVal::Bool(opt.is_none()),
                            "toString" => SVal::Str(match &opt { Some(x) => alloc::format!("Optional[{}]", self.val_to_string(x)), None => String::from("Optional.empty") }),
                            _ => SVal::Unit,
                        });
                    }
                    Some(HostObj::JdkOptionalInt(opt)) => {
                        return Ok(match m.as_str() {
                            "getAsInt" | "getAsLong" => opt.clone().unwrap_or(SVal::Int(0)),
                            "orElse" => opt.clone().unwrap_or_else(|| vals.get(1).cloned().unwrap_or(SVal::Int(0))),
                            "isPresent" => SVal::Bool(opt.is_some()),
                            "isEmpty" => SVal::Bool(opt.is_none()),
                            "toString" => SVal::Str(match &opt { Some(x) => alloc::format!("OptionalInt[{}]", self.val_to_string(x)), None => String::from("OptionalInt.empty") }),
                            _ => SVal::Unit,
                        });
                    }
                    _ => {}
                }
            }
            if matches!(short_owner.as_str(), "CopyOnWriteArrayList" | "CopyOnWriteArraySet" | "ConcurrentLinkedQueue" | "LinkedBlockingQueue" | "ArrayBlockingQueue" | "ConcurrentLinkedDeque") {
                let recv = vals.first().cloned().unwrap_or(SVal::Unit);
                let args = &vals[1..];
                if let Some(idx) = Self::host_idx(&recv) {
                    if let Some(HostObj::JdkList(mut items)) = self.host_objs.get(idx) {
                        let is_set = short_owner == "CopyOnWriteArraySet";
                        let is_q = matches!(short_owner.as_str(), "ConcurrentLinkedQueue" | "LinkedBlockingQueue" | "ArrayBlockingQueue" | "ConcurrentLinkedDeque");
                        let res = match m.as_str() {
                            "add" | "offer" | "put" => {
                                let v = args.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                                if is_set && items.iter().any(|y| crate::cmp_vals(y, &v) == core::cmp::Ordering::Equal) {
                                    if is_q { SVal::Bool(false) } else { SVal::Bool(false) }
                                } else {
                                    items.push(v);
                                    if is_q { SVal::Bool(true) } else { SVal::Unit }
                                }
                            }
                            "get" => { let i = args.first().and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize; self.host_value(&items.get(i).cloned().unwrap_or(SVal::Unit)) }
                            "set" => { let i = args.first().and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize; let nv = args.get(1).map(|v| self.host_value(v)).unwrap_or(SVal::Unit); let old = items.get(i).cloned().unwrap_or(SVal::Unit); if i < items.len() { items[i] = nv; } self.host_value(&old) }
                            "remove" => {
                                if args.len() == 1 {
                                    let a0 = args.first().cloned().unwrap_or(SVal::Unit);
                                    let is_int_idx = matches!(a0, SVal::Int(_));
                                    if is_int_idx {
                                        let i = a0.as_int().unwrap_or(0).max(0) as usize;
                                        let old = if i < items.len() { items.remove(i) } else { SVal::Unit };
                                        self.host_value(&old)
                                    } else {
                                        let x = self.host_value(&a0);
                                        let pos = items.iter().position(|y| crate::cmp_vals(y, &x) == core::cmp::Ordering::Equal);
                                        if let Some(p) = pos { items.remove(p); }
                                        SVal::Bool(pos.is_some())
                                    }
                                } else { SVal::Unit }
                            }
                            "size" => SVal::Int(items.len() as i64),
                            "isEmpty" => SVal::Bool(items.is_empty()),
                            "contains" => { let x = args.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit); SVal::Bool(items.iter().any(|y| crate::cmp_vals(y, &x) == core::cmp::Ordering::Equal)) }
                            "clear" => { items.clear(); SVal::Unit }
                            "peek" => self.host_value(&items.first().cloned().unwrap_or(SVal::Unit)),
                            "poll" => { let v = if items.is_empty() { SVal::Unit } else { items.remove(0) }; self.host_value(&v) }
                            "take" => { let v = if items.is_empty() { SVal::Unit } else { items.remove(0) }; self.host_value(&v) }
                            "toString" => { let parts: Vec<String> = items.iter().map(|x| self.val_to_string(x)).collect(); SVal::Str(alloc::format!("[{}]", parts.join(", "))) }
                            _ => SVal::Unit,
                        };
                        self.host_objs.set(idx, HostObj::JdkList(items));
                        return Ok(res);
                    }
                }
            }
            if short_owner == "List" || short_owner == "Collection" || short_owner == "Set" || short_owner == "JdkList" || short_owner == "ArrayList" || short_owner == "LinkedList" || short_owner == "HashSet" {
                let recv = vals.first().cloned().unwrap_or(SVal::Unit);
                let is_jdk_items = Self::host_idx(&recv).map(|idx| matches!(self.host_objs.get(idx), Some(HostObj::JdkList(_)) | Some(HostObj::JdkStream(_)))).unwrap_or(false);
                if is_jdk_items {
                    let items = self.host_list_items(&recv);
                    match m.as_str() {
                        "size" => return Ok(SVal::Int(items.len() as i64)),
                        "isEmpty" => return Ok(SVal::Bool(items.is_empty())),
                        "get" => { let i = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize; return Ok(items.get(i).cloned().unwrap_or(SVal::Unit)); }
                        "contains" => { let x = vals.get(1).cloned().unwrap_or(SVal::Unit); return Ok(SVal::Bool(items.iter().any(|y| crate::cmp_vals(y, &x) == core::cmp::Ordering::Equal))); }
                        "toString" => { let parts: Vec<String> = items.iter().map(|x| self.val_to_string(&self.host_value(x))).collect(); return Ok(SVal::Str(alloc::format!("[{}]", parts.join(", ")))); }
                        "add" => {
                            if let Some(idx) = Self::host_idx(&recv) {
                                self.host_objs.update(idx, |o| if let HostObj::JdkList(xs) = o { xs.push(vals.get(1).cloned().unwrap_or(SVal::Unit)); });
                            }
                            return Ok(SVal::Bool(true));
                        }
                        _ => {}
                    }
                }
            }
        }
        self.jvm_extern(name, vals)
    }

    /// Execute a hosted `ext/jvm/...` call in the reference interpreter (mirrors the JVM backend's
    /// semantics for the JDK classes used by jamo: String.format/valueOf, StringBuilder, HashMap,
    /// Arrays.sort/toString, Integer boxing).
    /// Hosted `java.nio.channels` (Selector/SocketChannel/ServerSocketChannel/FileChannel/
    /// SelectionKey) calls from the stream/channel dispatch path.
    fn jvm_stream_channel_extern(&mut self, form: &str, short_owner: &str, member: &str, vals: &[SVal]) -> Result<SVal, SsaError> {
        let m = match member.find('(') { Some(p) => member[..p].to_string(), None => member.to_string() };
        if form == "type-method" {
            if short_owner == "Selector" && m == "open" { return Ok(self.host_new(HostObj::JdkSelector(Vec::new(), Vec::new()))); }
            if short_owner == "AsynchronousFileChannel" && m == "open" {
                let path = self.time_arg(vals, 0).and_then(|t| match t { TimeObj::Path(p) => Some(p), _ => None }).unwrap_or_default();
                let mask = Self::int_arg(vals, 1);
                let (read, write, create, truncate, append) = if mask == 0 { (true, false, false, false, false) } else {
                    ((mask & 4) != 0 || ((mask & 2) == 0), (mask & 2) != 0, (mask & 1) != 0, (mask & 8) != 0, (mask & 16) != 0)
                };
                match crate::httplib::file_open(&path, read, write, create, truncate, append) {
                    Some(fc) => { self.file_chans.push(Some(fc)); return Ok(self.host_new(HostObj::JdkAsyncFileChannel(self.file_chans.len() - 1))); }
                    None => return Err(SsaError::Msg(alloc::format!("NoSuchFileException: {}", path))),
                }
            }
            if short_owner == "AsynchronousServerSocketChannel" && m == "open" {
                match crate::httplib::bind(0) {
                    Some((_p, l)) => { self.http_listeners.push(Some(l)); return Ok(self.host_new(HostObj::JdkAsyncServerSocketChannel((self.http_listeners.len() - 1) as i64))); }
                    None => return Ok(self.host_new(HostObj::JdkAsyncServerSocketChannel(-1))),
                }
            }
            if short_owner == "AsynchronousSocketChannel" && m == "open" {
                self.http_streams.push(None);
                self.async_sock_open.push(true);
                return Ok(self.host_new(HostObj::JdkAsyncSocketChannel((self.http_streams.len() - 1) as i64)));
            }
            if short_owner == "ServerSocketChannel" && m == "open" {
                match crate::httplib::bind(0) {
                    Some((_p, l)) => { self.http_listeners.push(Some(l)); return Ok(self.host_new(HostObj::JdkServerSocketChannel((self.http_listeners.len() - 1) as i64))); }
                    None => return Ok(self.host_new(HostObj::JdkServerSocketChannel(-1))),
                }
            }
            if short_owner == "SocketChannel" && m == "open" {
                if let Some(a) = vals.first().and_then(Self::host_idx) {
                    if let Some(HostObj::JdkInetAddr(h, p)) = self.host_objs.get(a) {
                        let (h, p) = (h.clone(), p);
                        if let Some(st) = crate::httplib::connect(&h, p) {
                            self.http_streams.push(Some(st));
                            return Ok(self.host_new(HostObj::JdkSocketChannel((self.http_streams.len() - 1) as i64)));
                        }
                    }
                }
                self.http_streams.push(None);
                return Ok(self.host_new(HostObj::JdkSocketChannel((self.http_streams.len() - 1) as i64)));
            }
            if short_owner == "FileChannel" && m == "open" {
                let path = self.time_arg(vals, 0).and_then(|t| match t { TimeObj::Path(p) => Some(p), _ => None }).unwrap_or_default();
                let mask = Self::int_arg(vals, 1);
                let (read, write, create, truncate, append) = if mask == 0 { (true, false, false, false, false) } else {
                    ((mask & 4) != 0 || ((mask & 2) == 0), (mask & 2) != 0, (mask & 1) != 0, (mask & 8) != 0, (mask & 16) != 0)
                };
                match crate::httplib::file_open(&path, read, write, create, truncate, append) {
                    Some(fc) => { self.file_chans.push(Some(fc)); return Ok(self.host_new(HostObj::JdkFileChannel(self.file_chans.len() - 1))); }
                    None => return Err(SsaError::Msg(alloc::format!("NoSuchFileException: {}", path))),
                }
            }
        }
        let recv = vals.first().cloned().unwrap_or(SVal::Unit);
        let Some(idx) = Self::host_idx(&recv) else {
            return Err(SsaError::Msg(alloc::format!("interp: ext/jvm `{}` receiver is not a host object", short_owner)));
        };
        let args = &vals[1..];
        let res: SVal = match self.host_objs.get(idx) {
            Some(HostObj::JdkSelector(_c, _r)) => match m.as_str() {
                "isOpen" => SVal::Bool(true),
                "select" | "selectNow" => {
                    let timeout = args.first().and_then(|v| v.as_int().ok()).unwrap_or(0);
                    let max_iters = if m == "selectNow" { 1 } else if timeout > 0 { (timeout / 2).clamp(1, 2500) } else { 2500 };
                    let mut n = 0i64;
                    for _ in 0..max_iters {
                        let chans = match self.host_objs.get(idx) { Some(HostObj::JdkSelector(c, _)) => c.clone(), _ => Vec::new() };
                        let mut ready = 0i64;
                        for &cid in &chans {
                            let is_ready = if cid < 0 && (-cid - 1) < self.http_listeners.len() as i64 {
                                self.http_listeners[(-cid - 1) as usize].is_some()
                            } else if cid >= 0 && (cid as usize) < self.http_streams.len() {
                                self.http_streams[cid as usize].as_ref().map(crate::httplib::stream_readable).unwrap_or(false)
                            } else if cid >= 0 && (cid as usize) < self.file_chans.len() {
                                self.file_chans[cid as usize].is_some()
                            } else { false };
                            if is_ready { ready += 1; }
                        }
                        if ready > 0 { n = ready; break; }
                        crate::arena::sleep_ms(2);
                    }
                    SVal::Int(n)
                }
                "selectedKeys" | "keys" => {
                    let chans = match self.host_objs.get(idx) { Some(HostObj::JdkSelector(c, _)) => c.clone(), _ => Vec::new() };
                    let keys: Vec<SVal> = chans.iter().map(|c| self.host_new(HostObj::JdkSelectionKey(*c, 0, 1))).collect();
                    SVal::List(keys)
                }
                "wakeup" | "close" => { self.host_objs.set(idx, HostObj::JdkSelector(Vec::new(), Vec::new())); SVal::Unit }
                _ => SVal::Unit,
            },
            Some(HostObj::JdkServerSocketChannel(lidx)) => match m.as_str() {
                "bind" => {
                    let mut new_l = None;
                    if let Some(a) = args.first().and_then(Self::host_idx) {
                        if let Some(HostObj::JdkInetAddr(_, p)) = self.host_objs.get(a) {
                            if let Some((_p2, l)) = crate::httplib::bind(p) { new_l = Some(l); }
                        }
                    }
                    if let Some(l) = new_l {
                        self.http_listeners.push(Some(l));
                        self.host_objs.set(idx, HostObj::JdkServerSocketChannel((self.http_listeners.len() - 1) as i64));
                    }
                    SVal::Unit
                }
                "getLocalAddress" => {
                    let port = self.http_listeners.get(lidx.max(0) as usize).and_then(|l| l.as_ref()).map(|l| self.listener_port(l)).unwrap_or(0);
                    self.host_new(HostObj::JdkInetAddr(String::from("127.0.0.1"), port))
                }
                "accept" => {
                    let mut accepted = None;
                    if lidx >= 0 && (lidx as usize) < self.http_listeners.len() {
                        if let Some(l) = self.http_listeners[lidx as usize].as_ref() {
                            accepted = crate::httplib::accept(l);
                        }
                    }
                    match accepted {
                        Some(st) => { self.http_streams.push(Some(st)); self.host_new(HostObj::JdkSocketChannel((self.http_streams.len() - 1) as i64)) }
                        None => SVal::Unit,
                    }
                }
                "configureBlocking" => SVal::Unit,
                "isBlocking" => SVal::Bool(true),
                "isOpen" => SVal::Bool(self.http_listeners.get(lidx.max(0) as usize).map(|l| l.is_some()).unwrap_or(false)),
                "close" => { if let Some(slot) = self.http_listeners.get_mut(lidx.max(0) as usize) { *slot = None; } SVal::Unit }
                "socket" => self.host_new(HostObj::JdkServerSocket(lidx)),
                "register" => {
                    let sel = args.first().and_then(Self::host_idx).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkSelector(c, r)) => Some((i, c, r)), _ => None });
                    let ops = args.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0);
                    let cid = -(lidx + 1);
                    if let Some((si, mut chans, mut ready)) = sel {
                        chans.push(cid); ready.push(0);
                        self.host_objs.set(si, HostObj::JdkSelector(chans, ready));
                    }
                    self.host_new(HostObj::JdkSelectionKey(cid, ops, 0))
                }
                _ => SVal::Unit,
            },
            Some(HostObj::JdkSocketChannel(cid)) => match m.as_str() {
                "connect" => {
                    let mut host = String::from("127.0.0.1"); let mut port = 0i64;
                    if let Some(a) = args.first().and_then(Self::host_idx) {
                        if let Some(HostObj::JdkInetAddr(h, p)) = self.host_objs.get(a) { host = h.clone(); port = p; }
                    }
                    match crate::httplib::connect(&host, port) {
                        Some(st) => {
                            if cid >= 0 && (cid as usize) < self.http_streams.len() { self.http_streams[cid as usize] = Some(st); }
                            else { self.http_streams.push(Some(st)); }
                            SVal::Bool(true)
                        }
                        None => SVal::Bool(false),
                    }
                }
                "write" => {
                    let mut data = Vec::new();
                    let bbuf = args.first().and_then(Self::host_idx).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkByteBuffer(b, p, l)) => Some((i, b, p, l)), _ => None });
                    if let Some((bi, b, p, l)) = bbuf {
                        let end = l.min(b.len()); let start = p.min(end);
                        data = b[start..end].to_vec();
                        self.host_objs.set(bi, HostObj::JdkByteBuffer(b, end, l));
                    } else if let Some(v) = args.first() { data = self.host_bytes_arg(v); }
                    let n = data.len() as i64;
                    if cid >= 0 && (cid as usize) < self.http_streams.len() {
                        if let Some(st) = self.http_streams[cid as usize].as_mut() { crate::httplib::send_all(st, &data); }
                    }
                    SVal::Int(n)
                }
                "read" => {
                    let bbuf = args.first().and_then(Self::host_idx).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkByteBuffer(b, p, l)) => Some((i, b, p, l)), _ => None });
                    if let Some((bi, mut b, p, l)) = bbuf {
                        let data = if cid >= 0 && (cid as usize) < self.http_streams.len() {
                            self.http_streams[cid as usize].as_mut().map(|st| crate::httplib::read_available(st, 500)).unwrap_or_default()
                        } else { Vec::new() };
                        let cap = l.min(b.len());
                        let take = data.len().min(cap.saturating_sub(p));
                        for k in 0..take { b[p + k] = data[k]; }
                        self.host_objs.set(bi, HostObj::JdkByteBuffer(b, p + take, l));
                        SVal::Int(take as i64)
                    } else { SVal::Int(0) }
                }
                "configureBlocking" => SVal::Unit,
                "isBlocking" => SVal::Bool(true),
                "isConnected" | "isOpen" => SVal::Bool(cid >= 0 && (cid as usize) < self.http_streams.len() && self.http_streams[cid as usize].is_some()),
                "close" => { if cid >= 0 && (cid as usize) < self.http_streams.len() { self.http_streams[cid as usize] = None; } SVal::Unit }
                "shutdownOutput" | "shutdownInput" => SVal::Unit,
                "socket" => self.host_new(HostObj::JdkSocket(cid)),
                "getRemoteAddress" | "getLocalAddress" => self.host_new(HostObj::JdkInetAddr(String::from("127.0.0.1"), 0)),
                "register" => {
                    let sel = args.first().and_then(Self::host_idx).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkSelector(c, r)) => Some((i, c, r)), _ => None });
                    let ops = args.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0);
                    if let Some((si, mut chans, mut ready)) = sel {
                        chans.push(cid); ready.push(0);
                        self.host_objs.set(si, HostObj::JdkSelector(chans, ready));
                    }
                    self.host_new(HostObj::JdkSelectionKey(cid, ops, 0))
                }
                _ => SVal::Unit,
            },
            Some(HostObj::JdkFileChannel(fidx)) => match m.as_str() {
                "write" => {
                    let mut data = Vec::new();
                    let bbuf = args.first().and_then(Self::host_idx).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkByteBuffer(b, p, l)) => Some((i, b, p, l)), _ => None });
                    if let Some((bi, b, p, l)) = bbuf {
                        let end = l.min(b.len()); let start = p.min(end);
                        data = b[start..end].to_vec();
                        self.host_objs.set(bi, HostObj::JdkByteBuffer(b, end, l));
                    } else if let Some(v) = args.first() { data = self.host_bytes_arg(v); }
                    let n = self.file_chans.get_mut(fidx).and_then(|c| c.as_mut()).map(|fc| fc.write(&data)).unwrap_or(0);
                    SVal::Int(n as i64)
                }
                "read" => {
                    let bbuf = args.first().and_then(Self::host_idx).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkByteBuffer(b, p, l)) => Some((i, b, p, l)), _ => None });
                    if let Some((bi, mut b, p, l)) = bbuf {
                        let cap = l.min(b.len()).saturating_sub(p);
                        let data = self.file_chans.get_mut(fidx).and_then(|c| c.as_mut()).map(|fc| fc.read(cap)).unwrap_or_default();
                        for (k, byte) in data.iter().enumerate() { b[p + k] = *byte; }
                        self.host_objs.set(bi, HostObj::JdkByteBuffer(b, p + data.len(), l));
                        SVal::Int(data.len() as i64)
                    } else { SVal::Int(0) }
                }
                "position" if args.is_empty() => SVal::Int(self.file_chans.get(fidx).and_then(|c| c.as_ref()).map(|fc| fc.pos as i64).unwrap_or(0)),
                "position" => { let n = args.first().and_then(|v| v.as_int().ok()).unwrap_or(0); SVal::Int(self.file_chans.get_mut(fidx).and_then(|c| c.as_mut()).map(|fc| fc.set_pos(n)).unwrap_or(0)) }
                "size" => SVal::Int(self.file_chans.get_mut(fidx).and_then(|c| c.as_mut()).map(|fc| fc.size()).unwrap_or(0)),
                "truncate" => { let n = args.first().and_then(|v| v.as_int().ok()).unwrap_or(0); SVal::Bool(self.file_chans.get_mut(fidx).and_then(|c| c.as_mut()).map(|fc| fc.truncate(n)).unwrap_or(false)) }
                "force" => SVal::Bool(self.file_chans.get_mut(fidx).and_then(|c| c.as_mut()).map(|fc| fc.sync()).unwrap_or(false)),
                "close" => {
                    if let Some(slot) = self.file_chans.get_mut(fidx) { *slot = None; }
                    // Closing the channel releases/invalidates all locks held on it.
                    let n = self.host_objs.len();
                    for i in 0..n {
                        let hit = matches!(self.host_objs.get(i), Some(HostObj::JdkFileLock(c, ..)) if c == fidx);
                        if hit { self.host_objs.update(i, |o| if let HostObj::JdkFileLock(c, p, s, sh, v, h) = o { *v = false; let _ = (c, p, s, sh, h); }); }
                    }
                    SVal::Unit
                }
                "isOpen" => SVal::Bool(self.file_chans.get(fidx).map(|c| c.is_some()).unwrap_or(false)),
                "register" => {
                    let sel = args.first().and_then(Self::host_idx).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkSelector(c, r)) => Some((i, c, r)), _ => None });
                    let ops = args.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0);
                    if let Some((si, mut chans, mut ready)) = sel {
                        chans.push(fidx as i64); ready.push(0);
                        self.host_objs.set(si, HostObj::JdkSelector(chans, ready));
                    }
                    self.host_new(HostObj::JdkSelectionKey(fidx as i64, ops, 0))
                }
                "lock" | "tryLock" => {
                    // JVM FileLock: (position, size, shared). Omitted args lock the whole file
                    // (position 0, size Long.MAX_VALUE). In the single-process interpreter a
                    // lock is always granted; it becomes invalid on release or channel close.
                    let pos = args.first().and_then(|v| v.as_int().ok()).unwrap_or(0).max(0);
                    let shared = args.get(2).map(|v| v.truthy()).unwrap_or(false);
                    let size = match args.get(1).and_then(|v| v.as_int().ok()) {
                        Some(n) if n >= 0 => n,
                        _ => i64::MAX,
                    };
                    let open = self.file_chans.get(fidx).map(|c| c.is_some()).unwrap_or(false);
                    if !open { return Err(SsaError::Msg(String::from("ClosedChannelException"))); }
                    let ch_handle = vals.first().cloned().unwrap_or(SVal::Unit);
                    self.host_new(HostObj::JdkFileLock(fidx, pos, size, shared, true, ch_handle))
                }
                "map" if args.len() >= 3 => {
                    let pos = args.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0);
                    let size = args.get(2).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                    let path = self.file_chans.get(fidx).and_then(|c| c.as_ref()).map(|fc| fc.path.clone()).unwrap_or_default();
                    // Read the mapped region into a buffer; writes are flushed back to the file.
                    let bytes = self.file_chans.get_mut(fidx).and_then(|c| c.as_mut()).map(|fc| { let saved = fc.pos as i64; fc.set_pos(pos); let d = fc.read(size); fc.set_pos(saved); d }).unwrap_or_default();
                    let n = bytes.len();
                    let bi = self.host_new(HostObj::JdkByteBuffer(bytes, 0, n));
                    if let Some(i) = Self::host_idx(&bi) { self.mapped_paths.insert(i, (path, pos)); }
                    bi
                }
                "transferTo" if args.len() == 3 => {
                    let pos = args[0].as_int().unwrap_or(0).max(0);
                    let count = args[1].as_int().unwrap_or(0).max(0) as usize;
                    let target = args[2].clone();
                    let data = {
                        let fc = self.file_chans.get_mut(fidx).and_then(|c| c.as_mut());
                        match fc { Some(fc) => { let saved = fc.pos as i64; fc.set_pos(pos); let d = fc.read(count); fc.set_pos(saved); d }, None => Vec::new() }
                    };
                    let n = data.len() as i64;
                    if let Some(ti) = Self::host_idx(&target) {
                        match self.host_objs.get(ti) {
                            Some(HostObj::JdkFileChannel(tf)) => { if let Some(tfc) = self.file_chans.get_mut(tf).and_then(|c| c.as_mut()) { tfc.write(&data); } }
                            Some(HostObj::JdkSocketChannel(cid)) => {
                                let cid = cid;
                                if cid >= 0 && (cid as usize) < self.http_streams.len() {
                                    if let Some(st) = self.http_streams[cid as usize].as_mut() { crate::httplib::send_all(st, &data); }
                                }
                            }
                            _ => {}
                        }
                    }
                    SVal::Int(n)
                }
                "transferFrom" if args.len() == 3 => {
                    let src = args[0].clone();
                    let pos = args[1].as_int().unwrap_or(0).max(0);
                    let count = args[2].as_int().unwrap_or(0).max(0) as usize;
                    let mut data = Vec::new();
                    if let Some(si) = Self::host_idx(&src) {
                        match self.host_objs.get(si) {
                            Some(HostObj::JdkFileChannel(sf)) => {
                                if let Some(sfc) = self.file_chans.get_mut(sf).and_then(|c| c.as_mut()) {
                                    let saved = sfc.pos as i64; sfc.set_pos(pos); data = sfc.read(count); sfc.set_pos(saved);
                                }
                            }
                            Some(HostObj::JdkSocketChannel(cid)) => {
                                let cid = cid;
                                if cid >= 0 && (cid as usize) < self.http_streams.len() {
                                    data = self.http_streams[cid as usize].as_mut().map(|st| crate::httplib::read_available(st, 500)).unwrap_or_default();
                                    data.truncate(count);
                                }
                            }
                            _ => {}
                        }
                    }
                    let n = data.len() as i64;
                    if let Some(fc) = self.file_chans.get_mut(fidx).and_then(|c| c.as_mut()) {
                        let saved = fc.pos as i64; fc.set_pos(pos); fc.write(&data); fc.set_pos(saved);
                    }
                    SVal::Int(n)
                }
                _ => SVal::Unit,
            },
            Some(HostObj::JdkAsyncFileChannel(fidx)) => match m.as_str() {
                "write" | "read" if args.len() == 2 || (args.len() >= 3 && matches!(args[1], SVal::Int(_))) => {
                    // Asynchronous I/O: the file read/write runs on a dedicated host OS worker
                    // thread; the returned Future completes when the worker finishes, and the
                    // CompletionHandler form invokes `completed(result, attachment)`.
                    let bbuf = args.first().and_then(Self::host_idx).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkByteBuffer(b, p, l)) => Some((i, b.clone(), p, l)), _ => None });
                    let pos = args.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0);
                    let cap = if let Some((_, b, p, l)) = &bbuf { (*l).min(b.len()).saturating_sub(*p) } else { 0usize };
                    let is_write = m == "write";
                    let data: Vec<u8> = if is_write {
                        if let Some((_, b, p, l)) = &bbuf { let end = (*l).min(b.len()); let start = (*p).min(end); b[start..end].to_vec() }
                        else if let Some(v) = args.first() { self.host_bytes_arg(v) } else { Vec::new() }
                    } else { Vec::new() };
                    let path = self.file_chans.get(fidx).and_then(|c| c.as_ref()).map(|fc| fc.path.clone()).unwrap_or_default();
                    let (n, bytes) = crate::httplib::async_file_io(&path, is_write, pos, &data, cap);
                    if let Some((bi, mut b, p, l)) = bbuf {
                        if !is_write {
                            for (k, byte) in bytes.iter().enumerate() { if p + k < b.len() { b[p + k] = *byte; } }
                            let np = (p + bytes.len()).min(l.min(b.len()));
                            self.host_objs.set(bi, HostObj::JdkByteBuffer(b, np, l));
                        } else {
                            let end = l.min(b.len()); self.host_objs.set(bi, HostObj::JdkByteBuffer(b, end, l));
                        }
                    }
                    if args.len() >= 4 {
                        // CompletionHandler: invoke `completed(result, attachment)` on a separate
                        // worker OS thread (genuine asynchronous completion, not the calling thread).
                        let handler = args[3].clone();
                        let attachment = args[2].clone();
                        if let Some(pr) = self.worker_prog.clone() {
                            if let Some((fi, caps)) = crate::kt_threads::closure_parts(&pr, &handler) {
                                crate::kt_threads::spawn_closure_job(self, pr, fi, caps, alloc::vec![SVal::Int(n), attachment], String::from("easy-async-cb"));
                            }
                        } else if let Some(prog) = self.cur_prog {
                            let prog_ref = unsafe { &*prog };
                            let _ = self.jvm_call_closure(prog_ref, &handler, &[SVal::Int(n), attachment]);
                        }
                        SVal::Unit
                    } else {
                        self.host_new(HostObj::JdkFuture(SVal::Int(n)))
                    }
                }
                "write" | "read" => {
                    let bbuf = args.first().and_then(Self::host_idx).and_then(|i| match self.host_objs.get(i) { Some(HostObj::JdkByteBuffer(b, p, l)) => Some((i, b, p, l)), _ => None });
                    let pos = args.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0);
                    let mut data = Vec::new();
                    let cap = if let Some((_, b, p, l)) = &bbuf { (*l).min(b.len()).saturating_sub(*p) } else { 0usize };
                    let n: i64;
                    if m == "write" {
                        if let Some((bi, b, p, l)) = bbuf {
                            let end = l.min(b.len()); let start = p.min(end);
                            data = b[start..end].to_vec();
                            self.host_objs.set(bi, HostObj::JdkByteBuffer(b, end, l));
                        } else if let Some(v) = args.first() { data = self.host_bytes_arg(v); }
                        n = self.file_chans.get_mut(fidx).and_then(|c| c.as_mut()).map(|fc| { let saved = fc.pos as i64; fc.set_pos(pos); let k = fc.write(&data); fc.set_pos(saved); k }).unwrap_or(0) as i64;
                    } else {
                        let data = self.file_chans.get_mut(fidx).and_then(|c| c.as_mut()).map(|fc| { let saved = fc.pos as i64; fc.set_pos(pos); let d = fc.read(cap); fc.set_pos(saved); d }).unwrap_or_default();
                        n = data.len() as i64;
                        if let Some((bi, mut b, p, l)) = bbuf {
                            for (k, byte) in data.iter().enumerate() { if p + k < b.len() { b[p + k] = *byte; } }
                            let np = (p + data.len()).min(l.min(b.len()));
                            self.host_objs.set(bi, HostObj::JdkByteBuffer(b, np, l));
                        }
                    }
                    if args.len() >= 4 {
                        // CompletionHandler: invoke handler.completed(result, attachment).
                        let handler = args[3].clone();
                        let attachment = args[2].clone();
                        if let Some(prog) = self.cur_prog {
                            let prog_ref = unsafe { &*prog };
                            let _ = self.jvm_call_closure(prog_ref, &handler, &[SVal::Int(n), attachment]);
                        }
                    }
                    if args.len() == 2 { self.host_new(HostObj::JdkFuture(SVal::Int(n))) } else { SVal::Unit }
                }
                "size" => SVal::Int(self.file_chans.get_mut(fidx).and_then(|c| c.as_mut()).map(|fc| fc.size()).unwrap_or(0)),
                "close" => { if let Some(slot) = self.file_chans.get_mut(fidx) { *slot = None; } SVal::Unit }
                "isOpen" => SVal::Bool(self.file_chans.get(fidx).map(|c| c.is_some()).unwrap_or(false)),
                "truncate" => { let n = args.first().and_then(|v| v.as_int().ok()).unwrap_or(0); SVal::Bool(self.file_chans.get_mut(fidx).and_then(|c| c.as_mut()).map(|fc| fc.truncate(n)).unwrap_or(false)) }
                _ => SVal::Unit,
            },
            Some(HostObj::JdkFileLock(fidx, pos, size, shared, valid, ch_handle)) => match m.as_str() {
                "isValid" => SVal::Bool(valid),
                "isShared" => SVal::Bool(shared),
                "position" => SVal::Int(pos),
                "size" => SVal::Int(size),
                "release" => {
                    if valid { self.host_objs.update(idx, |o| if let HostObj::JdkFileLock(c, p, s, sh, v, h) = o { *v = false; let _ = (c, p, s, sh, h); }); }
                    SVal::Unit
                }
                "channel" => ch_handle,
                "close" => {
                    if valid { self.host_objs.update(idx, |o| if let HostObj::JdkFileLock(c, p, s, sh, v, h) = o { *v = false; let _ = (c, p, s, sh, h); }); }
                    SVal::Unit
                }
                _ => SVal::Unit,
            },
            Some(HostObj::JdkAsyncServerSocketChannel(lidx)) => match m.as_str() {
                "bind" => {
                    let mut new_l = None;
                    if let Some(a) = args.first().and_then(Self::host_idx) {
                        if let Some(HostObj::JdkInetAddr(_, p)) = self.host_objs.get(a) {
                            if let Some((_p2, l)) = crate::httplib::bind(p) { new_l = Some(l); }
                        }
                    }
                    if let Some(l) = new_l {
                        self.http_listeners.push(Some(l));
                        self.host_objs.set(idx, HostObj::JdkAsyncServerSocketChannel((self.http_listeners.len() - 1) as i64));
                    }
                    SVal::Unit
                }
                "getLocalAddress" => {
                    let port = self.http_listeners.get(lidx.max(0) as usize).and_then(|l| l.as_ref()).map(|l| self.listener_port(l)).unwrap_or(0);
                    self.host_new(HostObj::JdkInetAddr(String::from("127.0.0.1"), port))
                }
                "accept" => {
                    // Future form: defer the blocking accept until `get()` so a client can be
                    // connected on the same thread after `accept()` returns.
                    self.host_new(HostObj::JdkAsyncFuture(1, SVal::Int(lidx), SVal::Unit))
                }
                "isOpen" => SVal::Bool(self.http_listeners.get(lidx.max(0) as usize).map(|l| l.is_some()).unwrap_or(false)),
                "close" => { if let Some(slot) = self.http_listeners.get_mut(lidx.max(0) as usize) { *slot = None; } SVal::Unit }
                _ => SVal::Unit,
            },
            Some(HostObj::JdkAsyncSocketChannel(cid)) => match m.as_str() {
                "connect" => {
                    let mut host = String::from("127.0.0.1"); let mut port = 0i64;
                    if let Some(a) = args.first().and_then(Self::host_idx) {
                        if let Some(HostObj::JdkInetAddr(h, p)) = self.host_objs.get(a) { host = h.clone(); port = p; }
                    }
                    match crate::httplib::connect(&host, port) {
                        Some(st) => {
                            if cid >= 0 && (cid as usize) < self.http_streams.len() { self.http_streams[cid as usize] = Some(st); }
                            else { self.http_streams.push(Some(st)); }
                            self.host_new(HostObj::JdkFuture(SVal::Unit))
                        }
                        None => self.host_new(HostObj::JdkFuture(SVal::Unit)),
                    }
                }
                "write" | "read" => {
                    let bbuf = args.first().cloned().unwrap_or(SVal::Unit);
                    let kind = if m == "read" { 2u8 } else { 3u8 };
                    self.host_new(HostObj::JdkAsyncFuture(kind, SVal::Int(cid), bbuf))
                }
                "isOpen" => SVal::Bool(cid >= 0 && (cid as usize) < self.async_sock_open.len() && self.async_sock_open[cid as usize]),
                "close" => { if cid >= 0 && (cid as usize) < self.http_streams.len() { self.http_streams[cid as usize] = None; } if cid >= 0 && (cid as usize) < self.async_sock_open.len() { self.async_sock_open[cid as usize] = false; } SVal::Unit }
                "shutdownOutput" | "shutdownInput" => SVal::Unit,
                "getRemoteAddress" | "getLocalAddress" => self.host_new(HostObj::JdkInetAddr(String::from("127.0.0.1"), 0)),
                _ => SVal::Unit,
            },
            Some(HostObj::JdkSelectionKey(cid, _ops, _ready)) => match m.as_str() {
                "channel" => {
                    if cid < 0 && (-cid - 1) < self.http_listeners.len() as i64 { self.host_new(HostObj::JdkServerSocketChannel(-cid - 1)) }
                    else if cid >= 0 && (cid as usize) < self.file_chans.len() { self.host_new(HostObj::JdkFileChannel(cid as usize)) }
                    else { self.host_new(HostObj::JdkSocketChannel(cid)) }
                }
                "isAcceptable" => SVal::Bool(cid < 0),
                "isReadable" | "isWritable" | "isConnectable" => SVal::Bool(true),
                "readyOps" | "interestOps" => SVal::Int(1),
                "cancel" => SVal::Unit,
                "attachment" => SVal::Unit,
                _ => SVal::Unit,
            },
            _ => SVal::Unit,
        };
        Ok(res)
    }

    fn jvm_extern(&mut self, name: &str, vals: &[SVal]) -> Result<SVal, SsaError> {
        let (form, owner, member) = Self::jvm_split_sym(name);
        if form == "unbox-double" {
            let v = vals.first().cloned().unwrap_or(SVal::Int(0));
            if let Some(idx) = Self::host_idx(&v) {
                if let Some(HostObj::DoubleBox(f)) = self.host_objs.get(idx) { return Ok(SVal::Float(f)); }
            }
            let d = match v { SVal::Float(f) => f, SVal::Int(i) => i as f64, _ => self.val_to_string(&v).parse::<f64>().unwrap_or(0.0) };
            return Ok(SVal::Float(d));
        }
        if form == "box-double" {
            let f = match vals.first() { Some(SVal::Float(f)) => *f, Some(SVal::Int(i)) => *i as f64, Some(SVal::Bool(b)) => if *b { 1.0 } else { 0.0 }, Some(v) => self.val_to_string(v).parse().unwrap_or(0.0), None => 0.0 };
            return Ok(self.host_new(HostObj::DoubleBox(f)));
        }
        if form == "box-int" || form == "box" {
            let v = vals.first().cloned().unwrap_or(SVal::Int(0));
            // Already a tagged hosted object (Time/Collection/...): pass the handle through so
            // object-valued arguments (`Period`, `Duration`, `Instant`) stay hosted objects.
            if Self::host_idx(&v).is_some() { return Ok(v); }
            return Ok(self.host_new(HostObj::IntBox(match v { SVal::Int(x) => x, _ => 0 })));
        }
        if form == "unbox" || form == "unbox-str" {
            let v = vals.first().cloned().unwrap_or(SVal::Int(0));
            if let Some(idx) = Self::host_idx(&v) {
                match self.host_objs.get(idx) {
                    Some(HostObj::IntBox(x)) => return Ok(SVal::Int(x)),
                    Some(HostObj::StrBuilder(s)) => return Ok(SVal::Str(s.clone())),
                    Some(HostObj::JdkOptional(Some(x))) | Some(HostObj::JdkOptionalInt(Some(x))) => return Ok(x.clone()),
                    Some(HostObj::JdkOptional(None)) | Some(HostObj::JdkOptionalInt(None)) => return Ok(SVal::Unit),
                    Some(HostObj::JdkCollector(k, _)) => return Ok(SVal::Str(k.clone())),
                    _ => {}
                }
            }
            return Ok(v);
        }
        if form == "box-str" {
            return Ok(vals.first().cloned().unwrap_or(SVal::Unit));
        }
        if form == "null-obj" {
            return Ok(SVal::Unit);
        }
        if form == "map-from-obj" {
            if let Some(v) = vals.first() {
                if let Some(idx) = Self::host_idx(v) {
                    if let Some(HostObj::JdkMap(kv)) = self.host_objs.get(idx) {
                        let mut pairs: Vec<(SVal, SVal)> = Vec::new();
                        for (k, v) in kv.iter() {
                            let kk = self.host_value(k);
                            let vv = self.to_plain_value(v);
                            pairs.push((kk, vv));
                        }
                        return Ok(SVal::Cell(self.cells.push(SVal::Dict(pairs))));
                    }
                }
            }
            return Ok(vals.first().cloned().unwrap_or(SVal::Unit));
        }
        if form == "list-from-obj" {
            if let Some(v) = vals.first() {
                if let Some(idx) = Self::host_idx(v) {
                    let items: Option<Vec<SVal>> = match self.host_objs.get(idx) {
                        Some(HostObj::JdkList(xs)) | Some(HostObj::JdkStream(xs)) => Some(xs.clone()),
                        Some(HostObj::HashSet(xs)) => Some(xs.clone()),
                        Some(HostObj::Deque(dq)) => Some(dq.iter().cloned().collect()),
                        Some(HostObj::HashMap(kv)) => Some(kv.iter().map(|(k, v)| SVal::List(alloc::vec![self.host_value(k), self.host_value(v)])).collect()),
                        _ => None,
                    };
                    if let Some(xs) = items {
                        return Ok(SVal::Cell(self.cells.push(SVal::List(xs))));
                    }
                }
            }
            return Ok(vals.first().cloned().unwrap_or(SVal::Unit));
        }
        if form == "list-to-str" || form == "map-to-str" {
            let v = vals.first().map(|v| self.deep_resolve(v)).unwrap_or(SVal::Unit);
            let txt = match v {
                SVal::List(xs) => { let parts: Vec<String> = xs.iter().map(|x| self.val_to_string(x)).collect(); alloc::format!("[{}]", parts.join(", ")) }
                SVal::Dict(kv) => { let parts: Vec<String> = kv.iter().map(|(k, val)| alloc::format!("{}={}", self.val_to_string(k), self.val_to_string(val))).collect(); alloc::format!("{{{}}}", parts.join(", ")) }
                other => self.val_to_string(&other),
            };
            return Ok(SVal::Str(txt));
        }
        let (mname, desc) = match member.find('(') {
            Some(p) => (member[..p].to_string(), member[p..].to_string()),
            None => (member.clone(), String::new()),
        };
        let ret_is_void = desc.rsplit_once(')').map(|(_, r)| r == "V").unwrap_or(false);
        let short_owner = owner.rsplit('/').next().unwrap_or(owner.as_str());
        let _ = &short_owner;
        // ---- java.lang.Thread / java.util.concurrent.Executors / ExecutorService / Future ----
        if form == "monitor-enter" || form == "monitor-exit" || form == "monitor-enter-class" || form == "monitor-exit-class" {
            // Real reentrant monitor across host threads, keyed by the lock handle (or class).
            let key: i64 = if form.starts_with("monitor-enter-class") || form.starts_with("monitor-exit-class") {
                i64::MIN + 1
            } else {
                // Same key derivation as `KtMonitorEnter/Exit/Wait/Notify`: cells (Kotlin `Object()`,
                // boxed monitors) map to index+1, object handles to -(index+1), ints are literal
                // host handles, strings to a string-derived key.
                match vals.first() {
                    Some(SVal::Cell(i)) => (*i as i64) + 1,
                    Some(SVal::Int(i)) => *i,
                    Some(SVal::Obj(i)) => -((*i as i64) + 1),
                    Some(SVal::Str(s)) => -(s.len() as i64) - 1000,
                    _ => 0,
                }
            };
            if form.starts_with("monitor-enter") { crate::arena::monitor_enter(key); } else { crate::arena::monitor_exit(key); }
            return Ok(SVal::Int(0));
        }
        if form == "monitor-wait" {
            // `(lock, timeout_ms) -> 0`: timeout < 0 waits indefinitely until notify/notifyAll.
            let key: i64 = match vals.first() {
                Some(SVal::Cell(i)) => (*i as i64) + 1,
                Some(SVal::Int(i)) => *i,
                Some(SVal::Obj(i)) => -((*i as i64) + 1),
                Some(SVal::Str(s)) => -(s.len() as i64) - 1000,
                _ => 0,
            };
            let t = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(-1);
            if t < 0 { crate::arena::monitor_wait(key); } else { crate::arena::monitor_wait_timeout(key, t as u64); }
            return Ok(SVal::Int(0));
        }
        if form == "monitor-notify" {
            // `(lock, all) -> 0`: all != 0 wakes every waiter (notifyAll).
            let key: i64 = match vals.first() {
                Some(SVal::Cell(i)) => (*i as i64) + 1,
                Some(SVal::Int(i)) => *i,
                Some(SVal::Obj(i)) => -((*i as i64) + 1),
                Some(SVal::Str(s)) => -(s.len() as i64) - 1000,
                _ => 0,
            };
            let all = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0) != 0;
            if all { crate::arena::monitor_notify_all(key); } else { crate::arena::monitor_notify(key); }
            return Ok(SVal::Int(0));
        }
        if short_owner == "Executors" && form == "type-method" {
            match mname.as_str() {
                "newFixedThreadPool" | "newSingleThreadExecutor" | "newCachedThreadPool" | "newWorkStealingPool" => return Ok(self.host_new(HostObj::JdkExecutor)),
                _ => {}
            }
        }
        if short_owner == "Thread" && form == "type-method" {
            match mname.as_str() {
                "currentThread" => return Ok(self.host_new(HostObj::JdkThreadSlotEx(self.thread_name.clone(), SVal::Unit, true, 0, self.thread_is_virtual))),
                "sleep" => {
                    let ms = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0);
                    crate::arena::sleep_ms(ms);
                    return Ok(SVal::Unit);
                }
                // `Thread.ofVirtual()` -> a virtual-thread builder (empty name prefix, start 1).
                "ofVirtual" => return Ok(self.host_new(HostObj::JdkVirtualBuilder(String::new(), 1, 0))),
                // `Thread.startVirtualThread(Runnable)` -> start on a real host thread, logically
                // an unnamed virtual thread (empty name, per JDK 21+ semantics).
                "startVirtualThread" => {
                    let runnable = vals.first().cloned().unwrap_or(SVal::Unit);
                    let clo = if let Some(i) = Self::host_idx(&runnable) {
                        match self.host_objs.get(i) { Some(HostObj::JdkFn(c)) => c, _ => runnable.clone() }
                    } else { runnable.clone() };
                    if !matches!(clo, SVal::Unit | SVal::Int(0)) {
                        if let Some(prog) = self.cur_prog {
                            let prog_ref = unsafe { &*prog };
                            match self.spawn_jvm_thread_kind(prog_ref, &clo, String::new(), true) {
                                Some(slot) => return Ok(self.host_new(HostObj::JdkThreadSlotEx(String::new(), runnable, true, slot + 1, true))),
                                None => { let _ = unsafe { self.jvm_call_closure(prog_ref, &clo, &[]) }; return Ok(self.host_new(HostObj::JdkThreadSlotEx(String::new(), runnable, true, 0, true))); }
                            }
                        }
                    }
                    return Ok(self.host_new(HostObj::JdkThreadSlotEx(String::new(), runnable, true, 0, true)));
                }
                _ => {}
            }
        }
        if short_owner == "Thread" || short_owner == "Thread$Builder$OfVirtual" || short_owner == "Thread$Builder" {
            if form == "new" {
                let runnable = if vals.len() == 1 && matches!(vals[0], SVal::Str(_)) { SVal::Unit } else { vals.first().cloned().unwrap_or(SVal::Unit) };
                let name = match vals.last() { Some(SVal::Str(s)) if vals.len() >= 1 && matches!(vals.last(), Some(SVal::Str(_))) => s.clone(), _ => String::from("Thread-0") };
                let name = if vals.len() == 1 && matches!(vals[0], SVal::Str(_)) { match &vals[0] { SVal::Str(s) => s.clone(), _ => name } } else { name };
                return Ok(self.host_new(HostObj::JdkThreadHandle(name, runnable, false, 0)));
            }
            if form == "obj-method" || form == "iface-method" {
                if let Some(idx) = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)) {
                    if let Some(HostObj::JdkThreadHandle(name, runnable, started, slot)) = self.host_objs.get(idx) {
                        match mname.as_str() {
                            "getName" => return Ok(SVal::Str(name)),
                            "setName" => {
                                let n = vals.get(1).map(|v| self.val_to_string(v)).unwrap_or_default();
                                self.host_objs.set(idx, HostObj::JdkThreadHandle(n, runnable, started, slot));
                                return Ok(SVal::Unit);
                            }
                            "start" => {
                                // Real host OS thread over the shared identity heaps; the runnable
                                // closure runs on a worker interpreter that shares `cells`/`objs`/
                                // `host_objs` (so static fields, atomics and monitors are shared).
                                if started { return Ok(SVal::Unit); }
                                let clo = if let Some(i) = Self::host_idx(&runnable) {
                                    match self.host_objs.get(i) { Some(HostObj::JdkFn(c)) => c, _ => runnable.clone() }
                                } else { runnable.clone() };
                                if matches!(clo, SVal::Unit | SVal::Int(0)) {
                                    self.host_objs.set(idx, HostObj::JdkThreadHandle(name, runnable, true, slot));
                                    return Ok(SVal::Unit);
                                }
                                if let Some(prog) = self.cur_prog {
                                    let prog_ref = unsafe { &*prog };
                                    match self.spawn_jvm_thread(prog_ref, &clo, name.clone()) {
                                        Some(newslot) => {
                                            self.host_objs.set(idx, HostObj::JdkThreadHandle(name, runnable, true, newslot + 1));
                                        }
                                        None => {
                                            // wasm fallback: run inline.
                                            let r = unsafe { self.jvm_call_closure(prog_ref, &clo, &[]) };
                                            self.host_objs.set(idx, HostObj::JdkThreadHandle(name, runnable, true, slot));
                                            r?;
                                        }
                                    }
                                }
                                return Ok(SVal::Unit);
                            }
                            "run" => {
                                // `run()` executes the body synchronously on the calling thread.
                                let clo = if let Some(i) = Self::host_idx(&runnable) {
                                    match self.host_objs.get(i) { Some(HostObj::JdkFn(c)) => c, _ => runnable.clone() }
                                } else { runnable.clone() };
                                if !matches!(clo, SVal::Unit | SVal::Int(0)) {
                                    if let Some(prog) = self.cur_prog {
                                        let r = unsafe { self.jvm_call_closure(&*prog, &clo, &[]) };
                                        self.host_objs.set(idx, HostObj::JdkThreadHandle(name, runnable, true, slot));
                                        r?;
                                    }
                                }
                                return Ok(SVal::Unit);
                            }
                            "join" => {
                                // Join the most recently spawned worker for this thread object.
                                if slot > 0 { crate::kt_threads::join(self, slot - 1); }
                                return Ok(SVal::Unit);
                            }
                            "isAlive" => {
                                let alive = if slot > 0 { crate::kt_threads::is_alive(self, slot - 1) } else { false };
                                return Ok(SVal::Bool(alive));
                            }
                            "isVirtual" => return Ok(SVal::Bool(false)),
                            "interrupt" => return Ok(SVal::Unit),
                            _ => {}
                        }
                    } else if let Some(HostObj::JdkThread(name, runnable, started)) = self.host_objs.get(idx) {
                        // `Thread.currentThread()` (and threads built via the old path).
                        match mname.as_str() {
                            "getName" => return Ok(SVal::Str(name)),
                            "setName" => {
                                let n = vals.get(1).map(|v| self.val_to_string(v)).unwrap_or_default();
                                self.host_objs.set(idx, HostObj::JdkThread(n, runnable, started));
                                return Ok(SVal::Unit);
                            }
                            "isAlive" => return Ok(SVal::Bool(true)),
                            "join" | "interrupt" => return Ok(SVal::Unit),
                            _ => {}
                        }
                    } else if let Some(HostObj::JdkThreadSlotEx(name, runnable, started, slot, is_virtual)) = self.host_objs.get(idx) {
                        // `Thread.ofVirtual()`-produced threads and `Thread.currentThread()`.
                        match mname.as_str() {
                            "getName" => return Ok(SVal::Str(name)),
                            "setName" => {
                                let n = vals.get(1).map(|v| self.val_to_string(v)).unwrap_or_default();
                                self.host_objs.set(idx, HostObj::JdkThreadSlotEx(n, runnable, started, slot, is_virtual));
                                return Ok(SVal::Unit);
                            }
                            "isVirtual" => return Ok(SVal::Bool(is_virtual)),
                            "start" => {
                                if started { return Ok(SVal::Unit); }
                                let clo = if let Some(i) = Self::host_idx(&runnable) {
                                    match self.host_objs.get(i) { Some(HostObj::JdkFn(c)) => c, _ => runnable.clone() }
                                } else { runnable.clone() };
                                if matches!(clo, SVal::Unit | SVal::Int(0)) {
                                    self.host_objs.set(idx, HostObj::JdkThreadSlotEx(name, runnable, true, slot, is_virtual));
                                    return Ok(SVal::Unit);
                                }
                                if let Some(prog) = self.cur_prog {
                                    let prog_ref = unsafe { &*prog };
                                    match self.spawn_jvm_thread_kind(prog_ref, &clo, name.clone(), is_virtual) {
                                        Some(newslot) => { self.host_objs.set(idx, HostObj::JdkThreadSlotEx(name, runnable, true, newslot + 1, is_virtual)); }
                                        None => {
                                            let r = unsafe { self.jvm_call_closure(prog_ref, &clo, &[]) };
                                            self.host_objs.set(idx, HostObj::JdkThreadSlotEx(name, runnable, true, slot, is_virtual));
                                            r?;
                                        }
                                    }
                                }
                                return Ok(SVal::Unit);
                            }
                            "run" => {
                                let clo = if let Some(i) = Self::host_idx(&runnable) {
                                    match self.host_objs.get(i) { Some(HostObj::JdkFn(c)) => c, _ => runnable.clone() }
                                } else { runnable.clone() };
                                if !matches!(clo, SVal::Unit | SVal::Int(0)) {
                                    if let Some(prog) = self.cur_prog {
                                        let r = unsafe { self.jvm_call_closure(&*prog, &clo, &[]) };
                                        self.host_objs.set(idx, HostObj::JdkThreadSlotEx(name, runnable, true, slot, is_virtual));
                                        r?;
                                    }
                                }
                                return Ok(SVal::Unit);
                            }
                            "join" => { if slot > 0 { crate::kt_threads::join(self, slot - 1); } return Ok(SVal::Unit); }
                            "isAlive" => { let alive = if slot > 0 { crate::kt_threads::is_alive(self, slot - 1) } else { false }; return Ok(SVal::Bool(alive)); }
                            "interrupt" => return Ok(SVal::Unit),
                            _ => {}
                        }
                    } else if let Some(HostObj::JdkVirtualBuilder(prefix, next, _count)) = self.host_objs.get(idx) {
                        // `Thread.ofVirtual()` builder: `.name(...)`, `.start(Runnable)`, `.unstarted(Runnable)`.
                        match mname.as_str() {
                            "name" => {
                                let np = match vals.get(1) {
                                    Some(SVal::Str(s)) => s.clone(),
                                    Some(v) => self.val_to_string(v),
                                    None => String::new(),
                                };
                                if vals.len() >= 3 {
                                    let st = vals.get(2).and_then(|v| v.as_int().ok()).unwrap_or(1);
                                    self.host_objs.set(idx, HostObj::JdkVirtualBuilder(np, st, 0));
                                } else {
                                    // Single-argument `name(String)`: the literal thread name.
                                    self.host_objs.set(idx, HostObj::JdkVirtualBuilder(np, -1, 0));
                                }
                                return Ok(SVal::Int(HOST_OBJ_TAG | idx as i64));
                            }
                            "start" => {
                                // Logical name: unnamed -> "" ; fixed `name(String)` -> the exact
                                // name; `name(prefix, start)` -> `prefix + counter` bumped per thread.
                                let runnable = vals.get(1).cloned().unwrap_or(SVal::Unit);
                                let name = if next < 0 { prefix.clone() } else if prefix.is_empty() { String::new() } else { alloc::format!("{}{}", prefix, next) };
                                if next >= 0 && !prefix.is_empty() {
                                    self.host_objs.set(idx, HostObj::JdkVirtualBuilder(prefix, next + 1, _count));
                                }
                                let t = self.start_slot_thread(name, runnable, true);
                                return Ok(t);
                            }
                            "unstarted" => {
                                let runnable = vals.get(1).cloned().unwrap_or(SVal::Unit);
                                let name = if next < 0 { prefix.clone() } else if prefix.is_empty() { String::new() } else { alloc::format!("{}{}", prefix, next) };
                                if next >= 0 && !prefix.is_empty() {
                                    self.host_objs.set(idx, HostObj::JdkVirtualBuilder(prefix, next + 1, _count));
                                }
                                return Ok(self.host_new(HostObj::JdkThreadSlotEx(name, runnable, false, 0, true)));
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        if short_owner == "ExecutorService" && (form == "obj-method" || form == "iface-method") {
            let recv = vals.first().cloned().unwrap_or(SVal::Unit);
            let args = &vals[1..];
            match mname.as_str() {
                "submit" | "execute" | "invokeAll" | "invokeAny" => {
                    let task = args.first().cloned().unwrap_or(SVal::Unit);
                    let task = if let Some(i) = Self::host_idx(&task) {
                        match self.host_objs.get(i) { Some(HostObj::JdkFn(c)) => c, _ => task }
                    } else { task };
                    if matches!(task, SVal::Unit | SVal::Int(0)) {
                        return Ok(if mname == "submit" { self.host_new(HostObj::JdkFuture(SVal::Unit)) } else { SVal::Unit });
                    }
                    if let Some(prog) = self.cur_prog {
                        let prog_ref = unsafe { &*prog };
                        match self.spawn_jvm_thread(prog_ref, &task, String::from("pool-1-thread-1")) {
                            Some(slot) => {
                                if mname == "submit" {
                                    // A Future carrying the worker slot; `get()` joins and reads the
                                    // worker's return value.
                                    let h = self.kt_threads.read(|v| v.get(slot).and_then(|s| s.as_ref()).map(|s| s.alive.clone()));
                                    let _ = h;
                                    return Ok(self.host_new(HostObj::JdkFutureSlot(slot)));
                                }
                                return Ok(SVal::Unit);
                            }
                            None => {
                                let result = unsafe { self.jvm_call_closure(prog_ref, &task, &[])? };
                                if mname == "submit" { return Ok(self.host_new(HostObj::JdkFuture(result))); }
                                return Ok(SVal::Unit);
                            }
                        }
                    }
                    return Ok(if mname == "submit" { self.host_new(HostObj::JdkFuture(SVal::Unit)) } else { SVal::Unit });
                }
                "shutdown" | "shutdownNow" | "close" => {
                    // Non-daemon pool threads finish before shutdown returns.
                    let n = self.kt_threads.len();
                    for i in 0..n { crate::kt_threads::join(self, i); }
                    return Ok(if mname == "shutdownNow" { self.host_new(HostObj::JdkList(Vec::new())) } else { SVal::Unit });
                }
                "awaitTermination" => {
                    let n = self.kt_threads.len();
                    for i in 0..n { crate::kt_threads::join(self, i); }
                    return Ok(SVal::Bool(true));
                }
                "isShutdown" | "isTerminated" => return Ok(SVal::Bool(true)),
                _ => { let _ = recv; }
            }
        }
        if short_owner == "Future" && (form == "obj-method" || form == "iface-method") {
            if let Some(idx) = Self::host_idx(vals.first().unwrap_or(&SVal::Unit)) {
                if let Some(HostObj::JdkAsyncFuture(kind, a, b)) = self.host_objs.get(idx) {
                    match mname.as_str() {
                        "isDone" => return Ok(SVal::Bool(false)),
                        "isCancelled" | "cancel" => return Ok(SVal::Bool(false)),
                        "get" => {
                            let out = match kind {
                                1 => {
                                    // accept(listener) -> AsynchronousSocketChannel
                                    let lidx = a.as_int().unwrap_or(-1);
                                    let mut accepted = None;
                                    if lidx >= 0 && (lidx as usize) < self.http_listeners.len() {
                                        if let Some(l) = self.http_listeners[lidx as usize].as_ref() { accepted = crate::httplib::accept(l); }
                                    }
                                    match accepted {
                                        Some(st) => { self.http_streams.push(Some(st)); self.async_sock_open.push(true); self.host_new(HostObj::JdkAsyncSocketChannel((self.http_streams.len() - 1) as i64)) }
                                        None => self.host_new(HostObj::JdkAsyncSocketChannel(-1)),
                                    }
                                }
                                2 => {
                                    // read(channel, buffer)
                                    let cid = a.as_int().unwrap_or(-1);
                                    let mut n = 0i64;
                                    if let Some(bi) = Self::host_idx(&b) {
                                        if let Some(HostObj::JdkByteBuffer(buf, p, l)) = self.host_objs.get(bi) {
                                            let data = if cid >= 0 && (cid as usize) < self.http_streams.len() {
                                                self.http_streams[cid as usize].as_mut().map(|st| crate::httplib::read_available(st, 2000)).unwrap_or_default()
                                            } else { Vec::new() };
                                            let cap = l.min(buf.len());
                                            let take = data.len().min(cap.saturating_sub(p));
                                            let mut nb = buf; for k in 0..take { nb[p + k] = data[k]; }
                                            n = take as i64;
                                            self.host_objs.set(bi, HostObj::JdkByteBuffer(nb, p + take, l));
                                        }
                                    }
                                    SVal::Int(n)
                                }
                                3 => {
                                    // write(channel, buffer)
                                    let cid = a.as_int().unwrap_or(-1);
                                    let mut n = 0i64;
                                    if let Some(bi) = Self::host_idx(&b) {
                                        if let Some(HostObj::JdkByteBuffer(buf, p, l)) = self.host_objs.get(bi) {
                                            let end = l.min(buf.len()); let start = p.min(end);
                                            let data = buf[start..end].to_vec();
                                            if cid >= 0 && (cid as usize) < self.http_streams.len() {
                                                if let Some(st) = self.http_streams[cid as usize].as_mut() { crate::httplib::send_all(st, &data); }
                                            }
                                            n = data.len() as i64;
                                            self.host_objs.set(bi, HostObj::JdkByteBuffer(buf, end, l));
                                        }
                                    }
                                    SVal::Int(n)
                                }
                                4 => SVal::Unit,
                                _ => SVal::Unit,
                            };
                            // Cache the completed result on the future handle.
                            self.host_objs.set(idx, HostObj::JdkFuture(out.clone()));
                            return Ok(out);
                        }
                        _ => {}
                    }
                }
                match self.host_objs.get(idx) {
                    Some(HostObj::JdkFutureSlot(slot)) => match mname.as_str() {
                        "get" => {
                            crate::kt_threads::join(self, slot);
                            return Ok(self.worker_results.get(slot).flatten().unwrap_or(SVal::Unit));
                        }
                        "isDone" => return Ok(SVal::Bool(!crate::kt_threads::is_alive(self, slot))),
                        "isCancelled" | "cancel" => return Ok(SVal::Bool(false)),
                        _ => {}
                    },
                    Some(HostObj::JdkFuture(v)) => match mname.as_str() {
                        "get" => return Ok(self.host_value(&v)),
                        "isDone" => return Ok(SVal::Bool(true)),
                        "isCancelled" | "cancel" => return Ok(SVal::Bool(false)),
                        _ => {}
                    },
                    _ => {}
                }
            }
        }
        match form.as_str() {
            "new" => {
                match short_owner {
                    // A fresh `java.lang.Object` gets its own identity handle, so two `Object()`
                    // locks have distinct monitors (wait/notify/synchronized are per-object).
                    "Object" => Ok(self.host_new(HostObj::Other(String::from("java/lang/Object")))),
                    "StringBuilder" | "StringBuffer" => {
                        let init = vals.first().map(|v| self.val_to_string(v)).unwrap_or_default();
                        Ok(self.host_new(HostObj::StrBuilder(init)))
                    }
                    "HashMap" | "LinkedHashMap" | "TreeMap" => Ok(self.host_new(HostObj::HashMap(Vec::new()))),
                    "HashSet" | "LinkedHashSet" | "TreeSet" => Ok(self.host_new(HostObj::HashSet(Vec::new()))),
                    "ArrayDeque" | "Deque" | "Stack" => Ok(self.host_new(HostObj::Deque(alloc::collections::VecDeque::new()))),
                    "ArrayList" | "LinkedList" => {
                        // internal list cell (engine-native list)
                        Ok(SVal::Cell(self.cells.push(SVal::List(Vec::new()))))
                    }
                    "Integer" => {
                        let v = match vals.first() { Some(v) => v.as_int().unwrap_or(0), None => 0 };
                        Ok(self.host_new(HostObj::IntBox(v)))
                    }
                    "AtomicInteger" => {
                        let v = vals.first().map(|v| self.host_value(v)).and_then(|v| v.as_int().ok()).unwrap_or(0);
                        Ok(self.host_new(HostObj::JdkAtomic(String::from("int"), SVal::Int(v))))
                    }
                    "AtomicLong" => {
                        let v = vals.first().map(|v| self.host_value(v)).and_then(|v| v.as_int().ok()).unwrap_or(0);
                        Ok(self.host_new(HostObj::JdkAtomic(String::from("long"), SVal::Int(v))))
                    }
                    "AtomicBoolean" => {
                        let v = vals.first().map(|v| self.host_value(v)).map(|v| match v { SVal::Bool(b) => b, SVal::Int(i) => i != 0, _ => false }).unwrap_or(false);
                        Ok(self.host_new(HostObj::JdkAtomic(String::from("bool"), SVal::Bool(v))))
                    }
                    "AtomicReference" => {
                        let v = vals.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                        Ok(self.host_new(HostObj::JdkAtomic(String::from("ref"), v)))
                    }
                    "CountDownLatch" => {
                        let n = vals.first().map(|v| self.host_value(v)).and_then(|v| v.as_int().ok()).unwrap_or(0);
                        Ok(self.host_new(HostObj::JdkLatch(n)))
                    }
                    "ConcurrentHashMap" => Ok(self.host_new(HostObj::JdkMap(Vec::new()))),
                    "CopyOnWriteArrayList" | "CopyOnWriteArraySet" | "ConcurrentLinkedQueue" | "LinkedBlockingQueue" | "ConcurrentLinkedDeque" | "ArrayBlockingQueue" => Ok(self.host_new(HostObj::JdkList(Vec::new()))),
                    "ReentrantLock" => Ok(self.host_new(HostObj::JdkLock(false, 0))),
                    "Semaphore" => {
                        let n = vals.first().map(|v| self.host_value(v)).and_then(|v| v.as_int().ok()).unwrap_or(0);
                        Ok(self.host_new(HostObj::JdkSemaphore(n)))
                    }
                    "ThreadLocal" => Ok(self.host_new(HostObj::JdkThreadLocal(None, SVal::Unit))),
                    _ => Ok(self.host_new(HostObj::Other(owner.clone()))),
                }
            }
            "type-method" => {
                match (owner.rsplit('/').next().unwrap_or(""), mname.as_str()) {
                    ("Locale", "getDefault") => Ok(self.host_new(HostObj::JdkLocale(String::from("en_US")))),
                    ("Locale", "forLanguageTag") => {
                        let tag = match vals.first() { Some(SVal::Str(s)) => s.clone(), Some(v) => self.val_to_string(v), None => String::new() };
                        Ok(self.host_new(HostObj::JdkLocale(tag.replace('-', "_"))))
                    }
                    ("Currency", "getInstance") => {
                        let c = match vals.first() { Some(SVal::Str(s)) => s.clone(), Some(v) => self.val_to_string(v), None => String::new() };
                        Ok(self.host_new(HostObj::JdkCurrency(c)))
                    }
                    (_, "format") if short_owner == "String" || owner == "java/lang/String" => {
                        let (loc, fi) = if vals.first().map(|v| Self::host_idx(v).map(|i| matches!(self.host_objs.get(i), Some(HostObj::JdkLocale(_)))).unwrap_or(false)).unwrap_or(false) {
                            (vals.first().and_then(|v| self.host_obj_string(v)), 1usize)
                        } else { (None, 0usize) };
                        let fmt = vals.get(fi).map(|v| self.val_to_string(v)).unwrap_or_default();
                        let items: Vec<SVal> = vals[fi + 1..].iter().map(|v| self.host_value(v)).collect();
                        let rest = SVal::List(items);
                        Ok(SVal::Str(crate::format_java_loc(&fmt, &rest, loc.as_deref())))
                    }
                    ("String", "valueOf") => Ok(SVal::Str(match vals.first() { Some(v) => self.val_to_string(v), None => String::new() })),
                    ("Integer", "parseInt") | ("Long", "parseLong") => {
                        let s = vals.first().map(|v| self.val_to_string(v)).unwrap_or_default();
                        Ok(SVal::Int(s.trim().parse::<i64>().unwrap_or(0)))
                    }
                    ("Integer", "toString") | ("Long", "toString") => {
                        let v = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0);
                        Ok(SVal::Str(alloc::format!("{}", v)))
                    }
                    ("Integer", "valueOf") => {
                        let v = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0);
                        Ok(self.host_new(HostObj::IntBox(v)))
                    }
                    ("Arrays", "sort") => {
                        if let Some(v) = vals.first() {
                            if let SVal::Cell(i) = v {
                                self.cells.update(*i, |slot| { if let SVal::List(l) = slot { l.sort_by(|a, b| crate::cmp_vals(a, b)); } });
                                return Ok(SVal::Unit);
                            }
                        }
                        Ok(SVal::Unit)
                    }
                    ("Arrays", "toString") => {
                        let items: Vec<SVal> = match vals.first() {
                            Some(SVal::Cell(i)) => match self.cells.get(*i) { Some(SVal::List(l)) => l.clone(), _ => Vec::new() },
                            Some(SVal::List(l)) => l.clone(),
                            _ => Vec::new(),
                        };
                        let parts: Vec<String> = items.iter().map(|x| self.val_to_string(x)).collect();
                        Ok(SVal::Str(alloc::format!("[{}]", parts.join(", "))))
                    }
                    ("Objects", "equals") => {
                        let a = vals.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                        let b = vals.get(1).map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                        Ok(SVal::Bool(crate::cmp_vals(&a, &b) == core::cmp::Ordering::Equal))
                    }
                    ("Objects", "isNull") => {
                        let a = vals.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                        Ok(SVal::Bool(matches!(a, SVal::Unit) || matches!(a, SVal::Int(0))))
                    }
                    ("Objects", "nonNull") => {
                        let a = vals.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                        Ok(SVal::Bool(!(matches!(a, SVal::Unit) || matches!(a, SVal::Int(0)))))
                    }
                    ("Objects", "hashCode") => {
                        let a = vals.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                        let h = match &a {
                            SVal::Str(st) => { let mut h: i64 = 0; for b in st.bytes() { h = h.wrapping_mul(31).wrapping_add(b as i64); } h }
                            SVal::Int(i) => *i, SVal::Bool(b) => if *b { 1231 } else { 1237 }, SVal::Unit => 0, _ => 0,
                        };
                        Ok(SVal::Int(h))
                    }
                    ("Objects", "toString") => {
                        let a = vals.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                        Ok(SVal::Str(if matches!(a, SVal::Unit) { String::from("null") } else { self.val_to_string(&a) }))
                    }
                    ("Character", "isDigit") => { let c = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0) as u32; Ok(SVal::Bool(char::from_u32(c).map(|ch| ch.is_ascii_digit()).unwrap_or(false))) }
                    ("Character", "isLetter") => { let c = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0) as u32; Ok(SVal::Bool(char::from_u32(c).map(|ch| ch.is_alphabetic()).unwrap_or(false))) }
                    ("Character", "isUpperCase") => { let c = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0) as u32; Ok(SVal::Bool(char::from_u32(c).map(|ch| ch.is_uppercase()).unwrap_or(false))) }
                    ("Character", "isLowerCase") => { let c = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0) as u32; Ok(SVal::Bool(char::from_u32(c).map(|ch| ch.is_lowercase()).unwrap_or(false))) }
                    ("Character", "isWhitespace") => { let c = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0) as u32; Ok(SVal::Bool(char::from_u32(c).map(|ch| ch.is_whitespace()).unwrap_or(false))) }
                    ("Character", "toUpperCase") => { let c = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0) as u32; Ok(SVal::Int(char::from_u32(c).map(|ch| ch.to_uppercase().next().unwrap_or(ch) as i64).unwrap_or(c as i64))) }
                    ("Character", "toLowerCase") => { let c = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0) as u32; Ok(SVal::Int(char::from_u32(c).map(|ch| ch.to_lowercase().next().unwrap_or(ch) as i64).unwrap_or(c as i64))) }
                    ("Character", "toString") => { let c = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0) as u32; Ok(SVal::Str(char::from_u32(c).map(|ch| ch.to_string()).unwrap_or_default())) }
                    ("Integer", "toBinaryString") => { let v = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0); Ok(SVal::Str(alloc::format!("{:b}", v as i32))) }
                    ("Integer", "toHexString") => { let v = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0); Ok(SVal::Str(alloc::format!("{:x}", v as i32))) }
                    ("Integer", "toOctalString") => { let v = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0); Ok(SVal::Str(alloc::format!("{:o}", v as i32))) }
                    ("Integer", "max") => { let a = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0); let b = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0); Ok(SVal::Int(a.max(b))) }
                    ("Integer", "min") => { let a = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0); let b = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0); Ok(SVal::Int(a.min(b))) }
                    ("Integer", "sum") => { let a = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0); let b = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0); Ok(SVal::Int(a + b)) }
                    ("Integer", "compare") => { let a = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0); let b = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0); Ok(SVal::Int(if a < b { -1 } else if a > b { 1 } else { 0 })) }
                    ("Integer", "signum") => { let a = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0); Ok(SVal::Int(if a > 0 { 1 } else if a < 0 { -1 } else { 0 })) }
                    ("Integer", "bitCount") => { let a = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0) as u32; Ok(SVal::Int(a.count_ones() as i64)) }
                    ("Integer", "abs") => { let a = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0); Ok(SVal::Int(a.wrapping_abs())) }
                    ("Long", "toBinaryString") => { let v = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0); Ok(SVal::Str(alloc::format!("{:b}", v))) }
                    ("Long", "toHexString") => { let v = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0); Ok(SVal::Str(alloc::format!("{:x}", v))) }
                    ("Long", "max") => { let a = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0); let b = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0); Ok(SVal::Int(a.max(b))) }
                    ("Long", "min") => { let a = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0); let b = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0); Ok(SVal::Int(a.min(b))) }
                    ("Long", "sum") => { let a = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0); let b = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0); Ok(SVal::Int(a + b)) }
                    ("String", "join") => {
                        let sep = vals.first().map(|v| self.val_to_string(v)).unwrap_or_default();
                        let items: Vec<String> = if vals.len() == 2 { match &vals[1] { SVal::List(l) => l.iter().map(|x| self.val_to_string(x)).collect(), other => alloc::vec![self.val_to_string(other)] } } else { vals[1..].iter().map(|v| self.val_to_string(v)).collect() };
                        Ok(SVal::Str(items.join(&sep)))
                    }
                    ("Collections", "max") | ("Collections", "min") => {
                        let items = match vals.first() { Some(SVal::Cell(i)) => match self.cells.get(*i) { Some(SVal::List(l)) => l.clone(), _ => Vec::new() }, Some(SVal::List(l)) => l.clone(), _ => Vec::new() };
                        let is_max = mname == "max";
                        let mut best: Option<SVal> = None;
                        for x in &items {
                            best = Some(match best { None => x.clone(), Some(b) => { let ord = crate::cmp_vals(x, &b); if (is_max && ord == core::cmp::Ordering::Greater) || (!is_max && ord == core::cmp::Ordering::Less) { x.clone() } else { b } } });
                        }
                        Ok(best.unwrap_or(SVal::Unit))
                    }
                    ("Collections", "frequency") => {
                        let items = match vals.first() { Some(SVal::Cell(i)) => match self.cells.get(*i) { Some(SVal::List(l)) => l.clone(), _ => Vec::new() }, Some(SVal::List(l)) => l.clone(), _ => Vec::new() };
                        let target = vals.get(1).map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                        Ok(SVal::Int(items.iter().filter(|x| crate::cmp_vals(&self.host_value(x), &target) == core::cmp::Ordering::Equal).count() as i64))
                    }
                    ("Collections", "swap") => {
                        let i = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                        let j = vals.get(2).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                        if let Some(SVal::Cell(ci)) = vals.first() {
                            self.cells.update(*ci, |slot| if let SVal::List(l) = slot { if i < l.len() && j < l.len() { l.swap(i, j); } });
                        }
                        Ok(SVal::Unit)
                    }
                    ("Collections", "reverse") => {
                        if let Some(SVal::Cell(ci)) = vals.first() {
                            self.cells.update(*ci, |slot| if let SVal::List(l) = slot { l.reverse(); });
                        }
                        Ok(SVal::Unit)
                    }
                    ("Math", "clamp") => {
                        let x = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0);
                        let lo = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(i64::MIN);
                        let hi = vals.get(2).and_then(|v| v.as_int().ok()).unwrap_or(i64::MAX);
                        Ok(SVal::Int(x.max(lo).min(hi)))
                    }
                    ("Optional", "of") => {
                        let v = vals.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                        Ok(self.host_new(HostObj::Optional(Some(v))))
                    }
                    ("Optional", "ofNullable") => {
                        let v = vals.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                        if matches!(v, SVal::Unit) || matches!(v, SVal::Int(0)) { Ok(self.host_new(HostObj::Optional(None))) } else { Ok(self.host_new(HostObj::Optional(Some(v)))) }
                    }
                    ("Optional", "empty") => Ok(self.host_new(HostObj::Optional(None))),
                    ("Math", "sqrt") => { let x = vals.first().and_then(|v| match v { SVal::Int(i) => Some(*i as f64), SVal::Float(f) => Some(*f), _ => None }).unwrap_or(0.0); Ok(SVal::Float(crate::mathf::sqrt(x))) }
                    ("Math", "pow") => { let g = |v: Option<&SVal>| -> f64 { v.and_then(|v| match v { SVal::Int(i) => Some(*i as f64), SVal::Float(f) => Some(*f), _ => None }).unwrap_or(0.0) }; Ok(SVal::Float(crate::mathf::pow(g(vals.first()), g(vals.get(1))))) }
                    ("Math", "floor") => { let g = |v: Option<&SVal>| -> f64 { v.and_then(|v| match v { SVal::Int(i) => Some(*i as f64), SVal::Float(f) => Some(*f), _ => None }).unwrap_or(0.0) }; Ok(SVal::Float(crate::mathf::floor(g(vals.first())))) }
                    ("Math", "ceil") => { let g = |v: Option<&SVal>| -> f64 { v.and_then(|v| match v { SVal::Int(i) => Some(*i as f64), SVal::Float(f) => Some(*f), _ => None }).unwrap_or(0.0) }; Ok(SVal::Float(crate::mathf::ceil(g(vals.first())))) }
                    ("Math", "round") => { let g = |v: Option<&SVal>| -> f64 { v.and_then(|v| match v { SVal::Int(i) => Some(*i as f64), SVal::Float(f) => Some(*f), _ => None }).unwrap_or(0.0) }; Ok(SVal::Int(crate::mathf::floor(g(vals.first()) + 0.5) as i64)) }
                    ("Math", "max") => {
                        let a = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0);
                        let b = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0);
                        Ok(SVal::Int(a.max(b)))
                    }
                    ("Math", "min") => {
                        let a = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0);
                        let b = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0);
                        Ok(SVal::Int(a.min(b)))
                    }
                    ("Math", "abs") => Ok(SVal::Int(vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0).abs())),
                    _ => {
                        if let Some(r) = self.time_type_method(owner.rsplit('/').next().unwrap_or(""), mname.as_str(), vals)? { return Ok(r); }
                        Err(SsaError::Msg(alloc::format!("interp: ext/jvm type-method `{}` not implemented", name)))
                    }
                }
            }
            "static" => {
                // Legacy static form `ext/jvm/Owner/Method(desc)` (used by demo_interop helper).
                match (short_owner, mname.as_str()) {
                    ("Math", "max") => Ok(SVal::Int(vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0).max(vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0)))),
                    ("Math", "min") => Ok(SVal::Int(vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0).min(vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0)))),
                    ("Math", "abs") => Ok(SVal::Int(vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0).abs())),
                    ("String", "format") => {
                        let (loc, fi) = if vals.first().map(|v| Self::host_idx(v).map(|i| matches!(self.host_objs.get(i), Some(HostObj::JdkLocale(_)))).unwrap_or(false)).unwrap_or(false) {
                            (vals.first().and_then(|v| self.host_obj_string(v)), 1usize)
                        } else { (None, 0usize) };
                        let fmt = vals.get(fi).map(|v| self.val_to_string(v)).unwrap_or_default();
                        let items: Vec<SVal> = vals[fi + 1..].iter().map(|v| self.host_value(v)).collect();
                        Ok(SVal::Str(crate::format_java_loc(&fmt, &SVal::List(items), loc.as_deref())))
                    }
                    ("Arrays", "sort") => {
                        if let Some(SVal::Cell(i)) = vals.first() {
                            self.cells.update(*i, |slot| { if let SVal::List(l) = slot { l.sort_by(|a, b| crate::cmp_vals(a, b)); } });
                        }
                        Ok(SVal::Unit)
                    }
                    ("Arrays", "toString") => {
                        let items: Vec<SVal> = match vals.first() {
                            Some(SVal::Cell(i)) => match self.cells.get(*i) { Some(SVal::List(l)) => l.clone(), _ => Vec::new() },
                            Some(SVal::List(l)) => l.clone(),
                            _ => Vec::new(),
                        };
                        let parts: Vec<String> = items.iter().map(|x| self.val_to_string(x)).collect();
                        Ok(SVal::Str(alloc::format!("[{}]", parts.join(", "))))
                    }
                    ("Integer", "parseInt") | ("Long", "parseLong") => {
                        let s = vals.first().map(|v| self.val_to_string(v)).unwrap_or_default();
                        Ok(SVal::Int(s.trim().parse::<i64>().unwrap_or(0)))
                    }
                    ("String", "valueOf") => Ok(SVal::Str(match vals.first() { Some(v) => self.val_to_string(v), None => String::new() })),
                    _ => Ok(SVal::Int(0)),
                }
            }
            "obj-method" | "iface-method" => {
                let Some(recv) = vals.first() else { return Err(SsaError::Msg(alloc::format!("interp: ext/jvm `{}` missing receiver", name))) };
                let Some(idx) = Self::host_idx(recv) else {
                    return Err(SsaError::Msg(alloc::format!("interp: ext/jvm `{}` receiver is not a host object", name)));
                };
                let args = &vals[1..];
                match self.host_objs.get(idx) {
                    Some(HostObj::StrBuilder(s0)) => {
                        let mut s = s0;
                        match mname.as_str() {
                            "append" => {
                                if let Some(a) = args.first() {
                                    // appending a builder/string/int
                                    match a {
                                        SVal::Str(x) => s.push_str(x),
                                        SVal::Int(x) if (*x & HOST_OBJ_TAG) != 0 => {
                                            if let Some(j) = Self::host_idx(a) {
                                                if let Some(HostObj::StrBuilder(t)) = self.host_objs.get(j) { s.push_str(&t); }
                                                else if let Some(HostObj::IntBox(v)) = self.host_objs.get(j) { s.push_str(&alloc::format!("{}", v)); }
                                            }
                                        }
                                        other => s.push_str(&self.val_to_string(other)),
                                    }
                                }
                                self.host_objs.set(idx, HostObj::StrBuilder(s));
                                Ok(recv.clone())
                            }
                            "toString" => Ok(SVal::Str(s)),
                            "length" => Ok(SVal::Int(s.chars().count() as i64)),
                            "isEmpty" => Ok(SVal::Bool(s.is_empty())),
                            "reverse" => {
                                let r: String = s.chars().rev().collect();
                                self.host_objs.set(idx, HostObj::StrBuilder(r));
                                Ok(recv.clone())
                            }
                            "charAt" => {
                                let i = args.first().and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                                Ok(SVal::Str(s.chars().nth(i).map(|c| c.to_string()).unwrap_or_default()))
                            }
                            "indexOf" => {
                                // java.lang.StringBuilder.indexOf(str[, fromIndex]) -> char index or -1.
                                let needle = args.first().map(|v| self.val_to_string(v)).unwrap_or_default();
                                let from = args.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                                let cs: Vec<char> = s.chars().collect();
                                let ns: Vec<char> = needle.chars().collect();
                                let mut found: i64 = -1;
                                if ns.is_empty() { found = from.min(cs.len()) as i64; }
                                else if ns.len() <= cs.len() {
                                    let mut i = from;
                                    while i + ns.len() <= cs.len() {
                                        if cs[i..i + ns.len()] == ns[..] { found = i as i64; break; }
                                        i += 1;
                                    }
                                }
                                Ok(SVal::Int(found))
                            }
                            "lastIndexOf" => {
                                let needle = args.first().map(|v| self.val_to_string(v)).unwrap_or_default();
                                let cs: Vec<char> = s.chars().collect();
                                let ns: Vec<char> = needle.chars().collect();
                                let mut found: i64 = -1;
                                if ns.is_empty() { found = cs.len() as i64; }
                                else if ns.len() <= cs.len() {
                                    let mut i = cs.len() - ns.len();
                                    loop {
                                        if cs[i..i + ns.len()] == ns[..] { found = i as i64; break; }
                                        if i == 0 { break; }
                                        i -= 1;
                                    }
                                }
                                Ok(SVal::Int(found))
                            }
                            "substring" => {
                                let cs: Vec<char> = s.chars().collect();
                                let a = args.first().and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                                let b = args.get(1).and_then(|v| v.as_int().ok()).map(|x| x.max(0) as usize).unwrap_or(cs.len());
                                let a = a.min(cs.len());
                                let b = b.min(cs.len()).max(a);
                                Ok(SVal::Str(cs[a..b].iter().collect()))
                            }
                            "setCharAt" => {
                                // java.lang.StringBuilder.setCharAt(index, ch): a Char is a code point int
                                // (or a 1-char string in some languages).
                                let i = args.first().and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                                let ch_opt = match args.get(1) {
                                    Some(SVal::Int(c)) => core::char::from_u32(*c as u32),
                                    Some(v) => self.val_to_string(v).chars().next(),
                                    None => None,
                                };
                                let mut cs: Vec<char> = s.chars().collect();
                                if i < cs.len() { if let Some(ch) = ch_opt { cs[i] = ch; } }
                                self.host_objs.set(idx, HostObj::StrBuilder(cs.into_iter().collect()));
                                Ok(SVal::Unit)
                            }
                            "insert" => {
                                let off = args.first().and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                                let text = args.get(1).map(|v| self.val_to_string(v)).unwrap_or_default();
                                let cs: Vec<char> = s.chars().collect();
                                let off = off.min(cs.len());
                                let mut ns: String = cs[..off].iter().collect();
                                ns.push_str(&text);
                                ns.extend(cs[off..].iter());
                                self.host_objs.set(idx, HostObj::StrBuilder(ns));
                                Ok(recv.clone())
                            }
                            "deleteCharAt" => {
                                let i = args.first().and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                                let mut cs: Vec<char> = s.chars().collect();
                                if i < cs.len() { cs.remove(i); }
                                self.host_objs.set(idx, HostObj::StrBuilder(cs.into_iter().collect()));
                                Ok(recv.clone())
                            }
                            "replace" => {
                                // java.lang.StringBuilder.replace(start, end, str): replace [start, end).
                                let a = args.first().and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                                let b = args.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                                let text = args.get(2).map(|v| self.val_to_string(v)).unwrap_or_default();
                                let cs: Vec<char> = s.chars().collect();
                                let a = a.min(cs.len());
                                let b = b.min(cs.len()).max(a);
                                let mut ns: String = cs[..a].iter().collect();
                                ns.push_str(&text);
                                ns.extend(cs[b..].iter());
                                self.host_objs.set(idx, HostObj::StrBuilder(ns));
                                Ok(recv.clone())
                            }
                            "setLength" => {
                                // java.lang.StringBuilder.setLength(n): truncate or pad with spaces.
                                let n = args.first().and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                                let mut cs: Vec<char> = s.chars().collect();
                                if n < cs.len() { cs.truncate(n); } else { while cs.len() < n { cs.push('\0'); } }
                                self.host_objs.set(idx, HostObj::StrBuilder(cs.into_iter().collect()));
                                Ok(SVal::Unit)
                            }
                            "delete" => {
                                let a = args.first().and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                                let b = args.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                                let cs: Vec<char> = s.chars().collect();
                                let a = a.min(cs.len());
                                let b = b.min(cs.len()).max(a);
                                let mut ns: String = cs[..a].iter().collect();
                                ns.extend(cs[b..].iter());
                                self.host_objs.set(idx, HostObj::StrBuilder(ns));
                                Ok(recv.clone())
                            }
                            _ => Ok(SVal::Int(0)),
                        }
                    }
                    Some(HostObj::HashMap(mut d)) => {
                        match mname.as_str() {
                            "put" => {
                                let k = args.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                                let v = args.get(1).map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                                let old = d.iter().find(|(kk, _)| crate::cmp_vals(kk, &k) == core::cmp::Ordering::Equal).map(|(_, vv)| vv.clone());
                                if let Some(slot) = d.iter_mut().find(|(kk, _)| crate::cmp_vals(kk, &k) == core::cmp::Ordering::Equal) { slot.1 = v; }
                                else { d.push((k, v)); }
                                self.host_objs.set(idx, HostObj::HashMap(d));
                                Ok(old.unwrap_or(SVal::Unit))
                            }
                            "get" => {
                                let k = args.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                                let found = d.iter().find(|(kk, _)| crate::cmp_vals(kk, &k) == core::cmp::Ordering::Equal).map(|(_, vv)| vv.clone());
                                self.host_objs.set(idx, HostObj::HashMap(d));
                                Ok(found.unwrap_or(SVal::Unit))
                            }
                            "getOrDefault" => {
                                let k = args.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                                let dflt = args.get(1).map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                                let found = d.iter().find(|(kk, _)| crate::cmp_vals(kk, &k) == core::cmp::Ordering::Equal).map(|(_, vv)| vv.clone());
                                Ok(found.unwrap_or(dflt))
                            }
                            "containsKey" => {
                                let k = args.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                                Ok(SVal::Bool(d.iter().any(|(kk, _)| crate::cmp_vals(kk, &k) == core::cmp::Ordering::Equal)))
                            }
                            "remove" => {
                                let k = args.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                                let pos = d.iter().position(|(kk, _)| crate::cmp_vals(kk, &k) == core::cmp::Ordering::Equal);
                                let old = pos.map(|p| d.remove(p).1);
                                self.host_objs.set(idx, HostObj::HashMap(d));
                                Ok(old.unwrap_or(SVal::Unit))
                            }
                            "size" => Ok(SVal::Int(d.len() as i64)),
                            "isEmpty" => Ok(SVal::Bool(d.is_empty())),
                            "clear" => { self.host_objs.set(idx, HostObj::HashMap(Vec::new())); Ok(SVal::Unit) }
                            "keySet" => { let ks: Vec<SVal> = d.iter().map(|(k, _)| self.host_value(k)).collect(); self.cells.push(SVal::List(ks)); Ok(SVal::Cell(self.cells.len() - 1)) }
                            "values" => { let vs: Vec<SVal> = d.iter().map(|(_, v)| self.host_value(v)).collect(); self.cells.push(SVal::List(vs)); Ok(SVal::Cell(self.cells.len() - 1)) }
                            "toString" => { let parts: Vec<String> = d.iter().map(|(k, v)| alloc::format!("{}={}", self.val_to_string(&self.host_value(k)), self.val_to_string(&self.host_value(v)))).collect(); Ok(SVal::Str(alloc::format!("{{{}}}", parts.join(", ")))) }
                            "entrySet" => { let parts: Vec<SVal> = d.iter().map(|(k, v)| { let a = self.host_value(k); let bb = self.host_value(v); SVal::List(alloc::vec![a, bb]) }).collect(); self.cells.push(SVal::List(parts)); Ok(SVal::Cell(self.cells.len() - 1)) }
                            "putIfAbsent" => {
                                let k = args.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                                let v = args.get(1).map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                                if let Some((_, old)) = d.iter().find(|(kk, _)| crate::cmp_vals(kk, &k) == core::cmp::Ordering::Equal) {
                                    let r = old.clone(); self.host_objs.set(idx, HostObj::HashMap(d)); return Ok(self.host_value(&r));
                                }
                                d.push((k, v));
                                self.host_objs.set(idx, HostObj::HashMap(d));
                                Ok(SVal::Unit)
                            }
                            "computeIfAbsent" => {
                                let k = args.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                                let fnv = args.get(1).cloned().unwrap_or(SVal::Unit);
                                if let Some((_, old)) = d.iter().find(|(kk, _)| crate::cmp_vals(kk, &k) == core::cmp::Ordering::Equal) {
                                    let r = old.clone(); self.host_objs.set(idx, HostObj::HashMap(d)); return Ok(self.host_value(&r));
                                }
                                let clo = if let Some(fi) = Self::host_idx(&fnv) {
                                    match self.host_objs.get(fi) { Some(HostObj::JdkFn(c)) => c.clone(), _ => fnv.clone() }
                                } else { fnv.clone() };
                                let nv = if let Some(prog) = self.cur_prog {
                                    let rv = self.jvm_call_closure(unsafe { &*prog }, &clo, &[k.clone()])?;
                                    self.host_value(&rv)
                                } else { SVal::Unit };
                                d.push((k, nv.clone()));
                                self.host_objs.set(idx, HostObj::HashMap(d));
                                Ok(nv)
                            }
                            "compute" | "computeIfPresent" => {
                                let is_present_only = mname == "computeIfPresent";
                                let k = args.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                                let fnv = args.get(1).cloned().unwrap_or(SVal::Unit);
                                let pos = d.iter().position(|(kk, _)| crate::cmp_vals(kk, &k) == core::cmp::Ordering::Equal);
                                if is_present_only && pos.is_none() { self.host_objs.set(idx, HostObj::HashMap(d)); return Ok(SVal::Unit); }
                                let oldv = pos.map(|p| d[p].1.clone());
                                let clo = if let Some(fi) = Self::host_idx(&fnv) {
                                    match self.host_objs.get(fi) { Some(HostObj::JdkFn(c)) => c.clone(), _ => fnv.clone() }
                                } else { fnv.clone() };
                                let arg2 = oldv.clone().map(|v| self.host_value(&v)).unwrap_or(SVal::Unit);
                                let chk = self.cur_prog;
                                let rv = if let Some(prog) = chk {
                                    let r = self.jvm_call_closure(unsafe { &*prog }, &clo, &[k.clone(), arg2])?;
                                    Some(r)
                                } else { None };
                                let Some(rv) = rv else { self.host_objs.set(idx, HostObj::HashMap(d)); return Ok(SVal::Unit); };
                                if matches!(rv, SVal::Unit) && mname == "compute" {
                                    // Returning null from compute removes the entry.
                                    if let Some(p) = pos { d.remove(p); }
                                    self.host_objs.set(idx, HostObj::HashMap(d));
                                    return Ok(SVal::Unit);
                                }
                                let nv = self.host_value(&rv);
                                if let Some(p) = pos { d[p].1 = nv.clone(); } else { d.push((k, nv.clone())); }
                                self.host_objs.set(idx, HostObj::HashMap(d));
                                Ok(nv)
                            }
                            "merge" => {
                                let k = args.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                                let v = args.get(1).map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                                let fnv = args.get(2).cloned().unwrap_or(SVal::Unit);
                                let pos = d.iter().position(|(kk, _)| crate::cmp_vals(kk, &k) == core::cmp::Ordering::Equal);
                                if let Some(p) = pos {
                                    let oldv = d[p].1.clone();
                                    let clo = if let Some(fi) = Self::host_idx(&fnv) {
                                        match self.host_objs.get(fi) { Some(HostObj::JdkFn(c)) => c.clone(), _ => fnv.clone() }
                                    } else { fnv.clone() };
                                    let chk = self.cur_prog;
                                    let rv = if let Some(prog) = chk {
                                        Some(self.jvm_call_closure(unsafe { &*prog }, &clo, &[self.host_value(&oldv), v.clone()])?)
                                    } else { None };
                                    let Some(rv) = rv else { self.host_objs.set(idx, HostObj::HashMap(d)); return Ok(SVal::Unit); };
                                    if matches!(rv, SVal::Unit) { d.remove(p); self.host_objs.set(idx, HostObj::HashMap(d)); return Ok(SVal::Unit); }
                                    let nv = self.host_value(&rv);
                                    d[p].1 = nv.clone();
                                    self.host_objs.set(idx, HostObj::HashMap(d));
                                    return Ok(nv);
                                }
                                d.push((k, v.clone()));
                                self.host_objs.set(idx, HostObj::HashMap(d));
                                Ok(v)
                            }
                            _ => Ok(SVal::Int(0)),
                        }
                    }
                    Some(HostObj::HashSet(mut items)) => match mname.as_str() {
                        "add" => { let v = args.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                            let existed = items.iter().any(|x| crate::cmp_vals(x, &v) == core::cmp::Ordering::Equal);
                            if !existed { items.push(v); }
                            self.host_objs.set(idx, HostObj::HashSet(items));
                            Ok(SVal::Bool(!existed)) }
                        "contains" => { let v = args.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                            Ok(SVal::Bool(items.iter().any(|x| crate::cmp_vals(x, &v) == core::cmp::Ordering::Equal))) }
                        "remove" => { let v = args.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                            let pos = items.iter().position(|x| crate::cmp_vals(x, &v) == core::cmp::Ordering::Equal);
                            let found = pos.is_some(); if let Some(p) = pos { items.remove(p); }
                            self.host_objs.set(idx, HostObj::HashSet(items));
                            Ok(SVal::Bool(found)) }
                        "size" => Ok(SVal::Int(items.len() as i64)),
                        "isEmpty" => Ok(SVal::Bool(items.is_empty())),
                        "clear" => { self.host_objs.set(idx, HostObj::HashSet(Vec::new())); Ok(SVal::Unit) }
                        "toString" => { let parts: Vec<String> = items.iter().map(|x| self.val_to_string(x)).collect(); Ok(SVal::Str(alloc::format!("[{}]", parts.join(", ")))) }
                        _ => Ok(SVal::Int(0)),
                    },
                    Some(HostObj::Deque(mut dq)) => match mname.as_str() {
                        "addFirst" | "offerFirst" | "push" => { let v = args.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit); dq.push_front(v.clone()); self.host_objs.set(idx, HostObj::Deque(dq)); Ok(if short_owner == "Stack" || short_owner == "ArrayDeque" && mname == "push" { v } else { SVal::Unit }) }
                        "peek" => { let r = dq.front().cloned().unwrap_or(SVal::Unit); self.host_objs.set(idx, HostObj::Deque(dq)); Ok(r) }
                        "poll" => { let r = dq.pop_front().unwrap_or(SVal::Unit); self.host_objs.set(idx, HostObj::Deque(dq)); Ok(r) }
                        "addLast" | "offerLast" | "add" => { let v = args.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit); dq.push_back(v); self.host_objs.set(idx, HostObj::Deque(dq)); Ok(SVal::Unit) }
                        "peekFirst" | "getFirst" => { let r = dq.front().cloned().unwrap_or(SVal::Unit); self.host_objs.set(idx, HostObj::Deque(dq)); Ok(r) }
                        "peekLast" | "getLast" => { let r = dq.back().cloned().unwrap_or(SVal::Unit); self.host_objs.set(idx, HostObj::Deque(dq)); Ok(r) }
                        "pollFirst" | "removeFirst" | "pop" => { let r = dq.pop_front().unwrap_or(SVal::Unit); self.host_objs.set(idx, HostObj::Deque(dq)); Ok(r) }
                        "remove" => { let r = dq.pop_front().unwrap_or(SVal::Unit); self.host_objs.set(idx, HostObj::Deque(dq)); Ok(r) }
                        "pollLast" | "removeLast" => { let r = dq.pop_back().unwrap_or(SVal::Unit); self.host_objs.set(idx, HostObj::Deque(dq)); Ok(r) }
                        "size" => Ok(SVal::Int(dq.len() as i64)),
                        "isEmpty" => Ok(SVal::Bool(dq.is_empty())),
                        "clear" => { self.host_objs.set(idx, HostObj::Deque(alloc::collections::VecDeque::new())); Ok(SVal::Unit) }
                        "toString" => { let parts: Vec<String> = dq.iter().map(|x| self.val_to_string(x)).collect(); Ok(SVal::Str(alloc::format!("[{}]", parts.join(", ")))) }
                        _ => Ok(SVal::Int(0)),
                    },
                    Some(HostObj::Optional(opt)) => {
                        let fnv = args.first().cloned().unwrap_or(SVal::Unit);
                        let clo = if let Some(fi) = Self::host_idx(&fnv) {
                            match self.host_objs.get(fi) { Some(HostObj::JdkFn(c)) => c, _ => fnv.clone() }
                        } else { fnv.clone() };
                        let call = |this: &mut Self, a: &[SVal]| -> Result<SVal, SsaError> {
                            if let Some(p) = this.cur_prog { this.jvm_call_closure(unsafe { &*p }, &clo, a) } else { Ok(SVal::Unit) }
                        };
                        match mname.as_str() {
                            "isPresent" => Ok(SVal::Bool(opt.is_some())),
                            "isEmpty" => Ok(SVal::Bool(opt.is_none())),
                            "get" => Ok(opt.unwrap_or(SVal::Unit)),
                            "orElse" => { let d = args.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit); Ok(opt.unwrap_or(d)) }
                            "map" => match &opt {
                                Some(v) => { let r = call(self, &[v.clone()])?; Ok(self.host_new(HostObj::Optional(Some(self.host_value(&r))))) }
                                None => Ok(self.host_new(HostObj::Optional(None))),
                            },
                            "filter" => match &opt {
                                Some(v) => {
                                    let r = call(self, &[v.clone()])?;
                                    let keep = !matches!(r, SVal::Int(0) | SVal::Unit | SVal::Bool(false));
                                    Ok(self.host_new(HostObj::Optional(if keep { Some(v.clone()) } else { None })))
                                }
                                None => Ok(self.host_new(HostObj::Optional(None))),
                            },
                            "ifPresent" => { if let Some(v) = &opt { let _ = call(self, &[v.clone()])?; } Ok(SVal::Unit) }
                            "toString" => Ok(SVal::Str(match &opt { Some(v) => alloc::format!("Optional[{}]", self.val_to_string(v)), None => String::from("Optional.empty") })),
                            _ => Ok(SVal::Int(0)),
                        }
                    },
                    Some(HostObj::IntBox(i)) => Ok(match mname.as_str() {
                        "intValue" | "longValue" => SVal::Int(i),
                        "toString" => SVal::Str(alloc::format!("{}", i)),
                        _ => SVal::Int(i),
                    }),
                    Some(HostObj::Time(t)) => self.time_obj_method(idx, t, mname.as_str(), args),
                    Some(HostObj::JdkAtomic(kind, cur)) => {
                        // Linearizable read-modify-write: the whole operation runs inside
                        // `host_objs.update` (under the arena lock) so concurrent Java threads
                        // observe a consistent value (get/set/increment/add/compareAndSet/getAndSet).
                        let arg0 = args.first().cloned().unwrap_or(SVal::Unit);
                        let arg1 = args.get(1).cloned().unwrap_or(SVal::Unit);
                        let old = cur.clone();
                        match mname.as_str() {
                            "get" => return Ok(self.host_value(&cur)),
                            "set" => {
                                let nv = Self::coerce_atomic(&kind, self.host_value(&arg0));
                                self.host_objs.update(idx, |o| { if let HostObj::JdkAtomic(k2, v2) = o { *k2 = kind.clone(); *v2 = nv.clone(); } });
                                return Ok(SVal::Unit);
                            }
                            "getAndSet" => {
                                let nv = Self::coerce_atomic(&kind, self.host_value(&arg0));
                                let prev = self.host_objs.update(idx, |o| { if let HostObj::JdkAtomic(k2, v2) = o {
                                    *k2 = kind.clone(); let p = v2.clone(); *v2 = nv.clone(); p
                                } else { old.clone() } }).unwrap_or(old.clone());
                                return Ok(self.host_value(&prev));
                            }
                            "incrementAndGet" | "getAndIncrement" | "decrementAndGet" | "getAndDecrement" | "addAndGet" | "getAndAdd" => {
                                let delta: i64 = match mname.as_str() {
                                    "incrementAndGet" | "getAndIncrement" => 1,
                                    "decrementAndGet" | "getAndDecrement" => -1,
                                    _ => self.host_value(&arg0).as_int().unwrap_or(0),
                                };
                                let prev = self.host_objs.update(idx, |o| { if let HostObj::JdkAtomic(k2, v2) = o {
                                    *k2 = kind.clone();
                                    let old_n = self_host_value_static(v2).as_int().unwrap_or(0);
                                    let new_n = old_n + delta;
                                    *v2 = Self::coerce_atomic(&kind, SVal::Int(new_n));
                                    old_n
                                } else { 0 } }).unwrap_or(0);
                                let ret = if mname.starts_with("getAnd") { prev } else { prev + delta };
                                return Ok(Self::coerce_atomic(&kind, SVal::Int(ret)));
                            }
                            "compareAndSet" | "weakCompareAndSet" => {
                                let exp = self.host_value(&arg0);
                                let upd = self.host_value(&arg1);
                                let (ok, prev) = self.host_objs.update(idx, |o| { if let HostObj::JdkAtomic(k2, v2) = o {
                                    let eq = crate::cmp_vals(&self_host_value_static(v2), &exp) == core::cmp::Ordering::Equal;
                                    let p = v2.clone();
                                    if eq { *k2 = kind.clone(); *v2 = Self::coerce_atomic(&kind, upd.clone()); }
                                    (eq, p)
                                } else { (false, old.clone()) } }).unwrap_or((false, old.clone()));
                                let _ = prev;
                                return Ok(SVal::Bool(ok));
                            }
                            "getAndUpdate" | "updateAndGet" => {
                                let f = arg0.clone();
                                let clo = if let Some(fi) = Self::host_idx(&f) {
                                    match self.host_objs.get(fi) { Some(HostObj::JdkFn(c)) => c, _ => f.clone() }
                                } else { f.clone() };
                                let oldv = self.host_value(&cur);
                                let nv = if let Some(prog) = self.cur_prog { unsafe { self.jvm_call_closure(&*prog, &clo, &[oldv.clone()])? } } else { oldv.clone() };
                                self.host_objs.update(idx, |o| { if let HostObj::JdkAtomic(k2, v2) = o { *k2 = kind.clone(); *v2 = Self::coerce_atomic(&kind, self.host_value(&nv)); } });
                                return Ok(if mname == "getAndUpdate" { oldv } else { self.host_value(&nv) });
                            }
                            _ => return Ok(self.host_value(&cur)),
                        }
                    }
                    Some(HostObj::JdkLatch(n)) => match mname.as_str() {
                        "countDown" => {
                            self.host_objs.update(idx, |o| if let HostObj::JdkLatch(k) = o { if *k > 0 { *k -= 1; } });
                            Ok(SVal::Unit)
                        }
                        "getCount" => Ok(SVal::Int(self.host_objs.get(idx).and_then(|o| if let HostObj::JdkLatch(k) = o { Some(k) } else { None }).unwrap_or(0))),
                        "await" => {
                            // Block until the latch reaches zero (bounded by the timeout when given).
                            let is_zero = || self.host_objs.get(idx).and_then(|o| if let HostObj::JdkLatch(k) = o { Some(k) } else { None }).unwrap_or(0) == 0;
                            if args.len() >= 2 {
                                let ms = args.first().and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as u64;
                                return Ok(SVal::Bool(crate::arena::wait_until_timeout(is_zero, ms)));
                            }
                            crate::arena::wait_until(is_zero);
                            return Ok(SVal::Bool(true));
                        }
                        _ => Ok(SVal::Int(n)),
                    },
                    Some(HostObj::JdkMap(d)) => {
                        let key = args.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                        match mname.as_str() {
                            "put" => {
                                let v = args.get(1).map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                                let mut dd = d;
                                let old = dd.iter().find(|(kk, _)| crate::cmp_vals(kk, &key) == core::cmp::Ordering::Equal).map(|(_, vv)| vv.clone());
                                if let Some(slot) = dd.iter_mut().find(|(kk, _)| crate::cmp_vals(kk, &key) == core::cmp::Ordering::Equal) { slot.1 = v; }
                                else { dd.push((key, v)); }
                                self.host_objs.set(idx, HostObj::JdkMap(dd));
                                Ok(old.map(|x| self.host_value(&x)).unwrap_or(SVal::Unit))
                            }
                            "get" => Ok(d.iter().find(|(kk, _)| crate::cmp_vals(kk, &key) == core::cmp::Ordering::Equal).map(|(_, vv)| self.host_value(vv)).unwrap_or(SVal::Unit)),
                            "getOrDefault" => {
                                let dflt = args.get(1).map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                                Ok(d.iter().find(|(kk, _)| crate::cmp_vals(kk, &key) == core::cmp::Ordering::Equal).map(|(_, vv)| self.host_value(vv)).unwrap_or(dflt))
                            }
                            "putIfAbsent" => {
                                let v = args.get(1).map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                                let mut dd = d;
                                if let Some((_, old)) = dd.iter().find(|(kk, _)| crate::cmp_vals(kk, &key) == core::cmp::Ordering::Equal) { let r = old.clone(); self.host_objs.set(idx, HostObj::JdkMap(dd)); return Ok(self.host_value(&r)); }
                                dd.push((key, v));
                                self.host_objs.set(idx, HostObj::JdkMap(dd));
                                Ok(SVal::Unit)
                            }
                            "containsKey" => Ok(SVal::Bool(d.iter().any(|(kk, _)| crate::cmp_vals(kk, &key) == core::cmp::Ordering::Equal))),
                            "containsValue" => { let v = args.first().map(|x| self.host_value(x)).unwrap_or(SVal::Unit); Ok(SVal::Bool(d.iter().any(|(_, vv)| crate::cmp_vals(vv, &v) == core::cmp::Ordering::Equal))) }
                            "remove" => {
                                let mut dd = d;
                                let pos = dd.iter().position(|(kk, _)| crate::cmp_vals(kk, &key) == core::cmp::Ordering::Equal);
                                let old = pos.map(|p| dd.remove(p).1);
                                self.host_objs.set(idx, HostObj::JdkMap(dd));
                                Ok(old.map(|x| self.host_value(&x)).unwrap_or(SVal::Unit))
                            }
                            "size" => Ok(SVal::Int(d.len() as i64)),
                            "isEmpty" => Ok(SVal::Bool(d.is_empty())),
                            "clear" => { self.host_objs.set(idx, HostObj::JdkMap(Vec::new())); Ok(SVal::Unit) }
                            "keySet" => { let ks: Vec<SVal> = d.iter().map(|(k, _)| self.host_value(k)).collect(); self.cells.push(SVal::List(ks)); Ok(SVal::Cell(self.cells.len() - 1)) }
                            "values" => { let vs: Vec<SVal> = d.iter().map(|(_, v)| self.host_value(v)).collect(); self.cells.push(SVal::List(vs)); Ok(SVal::Cell(self.cells.len() - 1)) }
                            "toString" => { let parts: Vec<String> = d.iter().map(|(k, v)| alloc::format!("{}={}", self.val_to_string(&self.host_value(k)), self.val_to_string(&self.host_value(v)))).collect(); Ok(SVal::Str(alloc::format!("{{{}}}", parts.join(", ")))) }
                            _ => Ok(SVal::Unit),
                        }
                    }
                    Some(HostObj::JdkLock(locked, holds)) => match mname.as_str() {
                        "lock" | "lockInterruptibly" => {
                            crate::arena::monitor_enter(-(idx as i64) - 100);
                            self.host_objs.set(idx, HostObj::JdkLock(true, holds + 1)); Ok(SVal::Unit)
                        }
                        "unlock" => {
                            let nh = (holds - 1).max(0);
                            crate::arena::monitor_exit(-(idx as i64) - 100);
                            self.host_objs.set(idx, HostObj::JdkLock(nh > 0, nh)); Ok(SVal::Unit)
                        }
                        "tryLock" => { if !locked { self.host_objs.set(idx, HostObj::JdkLock(true, holds + 1)); Ok(SVal::Bool(true)) } else { Ok(SVal::Bool(false)) } }
                        "isLocked" => Ok(SVal::Bool(locked)),
                        "isHeldByCurrentThread" => Ok(SVal::Bool(holds > 0)),
                        "getHoldCount" => Ok(SVal::Int(holds)),
                        _ => Ok(SVal::Unit),
                    },
                    Some(HostObj::JdkSemaphore(permits)) => match mname.as_str() {
                        "acquire" | "acquireUninterruptibly" => {
                            let n = args.first().and_then(|v| v.as_int().ok()).unwrap_or(1);
                            self.host_objs.set(idx, HostObj::JdkSemaphore(permits - n));
                            Ok(SVal::Unit)
                        }
                        "tryAcquire" => {
                            let n = args.first().and_then(|v| v.as_int().ok()).unwrap_or(1);
                            if permits >= n { self.host_objs.set(idx, HostObj::JdkSemaphore(permits - n)); Ok(SVal::Bool(true)) } else { Ok(SVal::Bool(false)) }
                        }
                        "release" => {
                            let n = args.first().and_then(|v| v.as_int().ok()).unwrap_or(1);
                            self.host_objs.set(idx, HostObj::JdkSemaphore(permits + n));
                            Ok(SVal::Unit)
                        }
                        "availablePermits" => Ok(SVal::Int(permits)),
                        _ => Ok(SVal::Int(permits)),
                    },
                    Some(HostObj::JdkThreadLocal(cur, init)) => match mname.as_str() {
                        "get" => {
                            if let Some(v) = cur { return Ok(self.host_value(&v)); }
                            let clo = init.clone();
                            let v = if let Some(prog) = self.cur_prog {
                                if matches!(&clo, SVal::Unit | SVal::Int(0)) { SVal::Unit } else { unsafe { self.jvm_call_closure(&*prog, &clo, &[])? } }
                            } else { SVal::Unit };
                            self.host_objs.set(idx, HostObj::JdkThreadLocal(Some(v.clone()), init));
                            Ok(self.host_value(&v))
                        }
                        "set" => {
                            let v = args.first().cloned().unwrap_or(SVal::Unit);
                            self.host_objs.set(idx, HostObj::JdkThreadLocal(Some(v), init));
                            Ok(SVal::Unit)
                        }
                        "remove" => { self.host_objs.set(idx, HostObj::JdkThreadLocal(None, init)); Ok(SVal::Unit) }
                        _ => Ok(self.host_value(&cur.unwrap_or(SVal::Unit))),
                    },
                    Some(HostObj::JdkStream(_)) | Some(HostObj::JdkList(_)) | Some(HostObj::JdkFn(_)) | Some(HostObj::JdkCollector(..)) | Some(HostObj::JdkOptional(_)) | Some(HostObj::JdkOptionalInt(_)) | Some(HostObj::JdkTimeUnit(_)) | Some(HostObj::JdkUri(_)) | Some(HostObj::JdkUrl(_)) | Some(HostObj::JdkSqlDate(_)) | Some(HostObj::JdkSqlTime(_)) | Some(HostObj::JdkSqlTimestamp(..)) | Some(HostObj::JdkServerSocket(_)) | Some(HostObj::JdkSocket(_)) | Some(HostObj::JdkStreamWrap(..)) | Some(HostObj::JdkByteStr(..)) | Some(HostObj::JdkInetAddr(..)) | Some(HostObj::JdkHttpUrlConn(..)) | Some(HostObj::JdkHttpConn(..)) | Some(HostObj::JdkHttpOut(..)) | Some(HostObj::JdkMemIn(..)) | Some(HostObj::JdkLocale(_)) | Some(HostObj::JdkCurrency(_)) | Some(HostObj::DoubleBox(_)) | Some(HostObj::JdkCollectorFn(..)) | Some(HostObj::JdkThread(..)) | Some(HostObj::JdkExecutor) | Some(HostObj::JdkFuture(_)) | Some(HostObj::JdkThreadHandle(..)) | Some(HostObj::JdkFutureSlot(_)) | Some(HostObj::JdkVirtualBuilder(..)) | Some(HostObj::JdkThreadSlotEx(..)) | Some(HostObj::JdkDatagramSocket(_)) | Some(HostObj::JdkDatagramPacket(_)) | Some(HostObj::JdkByteBuffer(..)) | Some(HostObj::JdkSocketChannel(_)) | Some(HostObj::JdkServerSocketChannel(_)) | Some(HostObj::JdkFileChannel(_)) | Some(HostObj::JdkSelector(..)) | Some(HostObj::JdkSelectionKey(..)) | Some(HostObj::JdkAsyncFileChannel(_)) | Some(HostObj::JdkFileLock(..)) | Some(HostObj::JdkAsyncSocketChannel(_)) | Some(HostObj::JdkAsyncServerSocketChannel(_)) | Some(HostObj::JdkAsyncFuture(..)) => Ok(SVal::Unit),
                    Some(HostObj::JdkSqlConn(_)) | Some(HostObj::JdkSqlStmt(_)) | Some(HostObj::JdkSqlRs(_)) | Some(HostObj::JdkSqlRsMeta(_)) | Some(HostObj::JdkSqlDbMeta(_)) | Some(HostObj::JdkSqlSavepoint(_)) | Some(HostObj::Other(_)) | None => Ok(SVal::Int(0)),
                }
            }
            _ => Ok(SVal::Int(0)),
        }
    }

    /// Execute a hosted `ext/js/...` call in the reference interpreter (mirrors the JS backend
    /// semantics for real JS objects: Map/Set, Array.sort, Math.*, type-method statics).
    fn js_extern(&mut self, name: &str, vals: &[SVal]) -> Result<SVal, SsaError> {
        let rest = name.strip_prefix("ext/js/").unwrap_or(name);
        let val_to_string = |this: &Self, v: &SVal| this.val_to_string(v);
        if let Some(ctor) = rest.strip_prefix("new/") {
            return match ctor {
                "Map" | "WeakMap" | "Set" | "WeakSet" => Ok(self.host_new(HostObj::HashMap(Vec::new()))),
                "Error" | "RegExp" | "Date" => Ok(self.host_new(HostObj::Other(String::from(ctor)))),
                _ => Ok(self.host_new(HostObj::Other(String::from(ctor)))),
            };
        }
        if let Some(tm) = rest.strip_prefix("type-method/") {
            // `Obj.Method`
            if let Some((obj, method)) = tm.rsplit_once('/') {
                return Ok(match (obj, method) {
                    ("Math", "max") => SVal::Int(vals.iter().filter_map(|v| v.as_int().ok()).max().unwrap_or(0)),
                    ("Math", "min") => SVal::Int(vals.iter().filter_map(|v| v.as_int().ok()).min().unwrap_or(0)),
                    ("Math", "abs") => SVal::Int(vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0).abs()),
                    ("Math", "floor") => SVal::Int((vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0))),
                    ("Math", "sqrt") => SVal::Int(isqrt(vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0).max(0))),
                    ("Math", "pow") => {
                        let a = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0);
                        let b = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0);
                        SVal::Int(a.pow(b.max(0) as u32))
                    }
                    ("Array", "isArray") => SVal::Bool(matches!(vals.first(), Some(SVal::Cell(i)) if matches!(self.cells.get(*i), Some(SVal::List(_))))),
                    ("Number", "isInteger") => SVal::Bool(matches!(vals.first(), Some(SVal::Int(_)))),
                    ("String", "fromCharCode") => {
                        let n = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0);
                        SVal::Str(char::from_u32(n as u32).map(|c| c.to_string()).unwrap_or_default())
                    }
                    ("JSON", "stringify") => SVal::Str(self.val_to_string(vals.first().unwrap_or(&SVal::Unit))),
                    _ => SVal::Int(0),
                });
            }
            return Ok(SVal::Int(0));
        }
        if let Some(om) = rest.strip_prefix("obj-method/") {
            let Some(recv) = vals.first() else { return Ok(SVal::Unit) };
            let args = &vals[1..];
            if let Some(idx) = Self::host_idx(recv) {
                match self.host_objs.get(idx) {
                    Some(HostObj::HashMap(mut d)) => {
                        match om {
                            "set" | "add" => {
                                let k = args.first().cloned().unwrap_or(SVal::Unit);
                                let v = args.get(1).cloned().unwrap_or(SVal::Unit);
                                if let Some(slot) = d.iter_mut().find(|(kk, _)| crate::cmp_vals(kk, &k) == core::cmp::Ordering::Equal) { slot.1 = v; }
                                else { d.push((k, v)); }
                                self.host_objs.set(idx, HostObj::HashMap(d));
                                return Ok(recv.clone());
                            }
                            "get" => {
                                let k = args.first().cloned().unwrap_or(SVal::Unit);
                                return Ok(d.iter().find(|(kk, _)| crate::cmp_vals(kk, &k) == core::cmp::Ordering::Equal).map(|(_, v)| v.clone()).unwrap_or(SVal::Unit));
                            }
                            "has" => {
                                let k = args.first().cloned().unwrap_or(SVal::Unit);
                                return Ok(SVal::Bool(d.iter().any(|(kk, _)| crate::cmp_vals(kk, &k) == core::cmp::Ordering::Equal)));
                            }
                            "delete" => {
                                let k = args.first().cloned().unwrap_or(SVal::Unit);
                                let pos = d.iter().position(|(kk, _)| crate::cmp_vals(kk, &k) == core::cmp::Ordering::Equal);
                                let found = pos.is_some();
                                if let Some(p) = pos { d.remove(p); }
                                self.host_objs.set(idx, HostObj::HashMap(d));
                                return Ok(SVal::Bool(found));
                            }
                            "clear" => { self.host_objs.set(idx, HostObj::HashMap(Vec::new())); return Ok(SVal::Unit); }
                            "size" => return Ok(SVal::Int(d.len() as i64)),
                            "keys" => {
                                let ks: Vec<SVal> = d.iter().map(|(k, _)| k.clone()).collect();
                                return Ok(SVal::Cell(self.cells.push(SVal::List(ks))));
                            }
                            "values" => {
                                let vs: Vec<SVal> = d.iter().map(|(_, v)| v.clone()).collect();
                                return Ok(SVal::Cell(self.cells.push(SVal::List(vs))));
                            }
                            "entries" => {
                                let vs: Vec<SVal> = d.iter().map(|(k, v)| SVal::Cell(self.cells.push(SVal::List(alloc::vec![k.clone(), v.clone()])))).collect();
                                return Ok(SVal::Cell(self.cells.push(SVal::List(vs))));
                            }
                            "forEach" => {
                                let clo = args.first().cloned().unwrap_or(SVal::Unit);
                                let pairs = d.clone();
                                if let Some(p) = self.cur_prog {
                                    for (k, v) in pairs {
                                        let _ = unsafe { self.jvm_call_closure(&*p, &clo, &[v, k]) };
                                    }
                                }
                                return Ok(SVal::Unit);
                            }
                            _ => return Ok(SVal::Unit),
                        }
                    }
                    _ => return Ok(SVal::Unit),
                }
            }
            // Array methods on a cell list: sort / push / pop / join / reverse / indexOf
            let cell = match recv { SVal::Cell(i) => Some(*i), _ => None };
            if let Some(i) = cell {
                match om {
                    "sort" => {
                        let mut ok = false;
                        self.cells.update(i, |slot| { if let SVal::List(l) = slot { l.sort_by(|a, b| crate::cmp_vals(a, b)); ok = true; } });
                        if !ok { return Ok(SVal::Unit); }
                        return Ok(recv.clone());
                    }
                    "reverse" => {
                        self.cells.update(i, |slot| { if let SVal::List(l) = slot { l.reverse(); } });
                        return Ok(recv.clone());
                    }
                    "push" => {
                        let mut n = None;
                        self.cells.update(i, |slot| { if let SVal::List(l) = slot { for a in args { l.push(a.clone()); } n = Some(l.len() as i64); } });
                        if let Some(n) = n { return Ok(SVal::Int(n)); }
                    }
                    "join" => {
                        let sep = args.first().map(|v| val_to_string(self, v)).unwrap_or_else(|| String::from(","));
                        let parts: Vec<String> = match self.cells.get(i) {
                            Some(SVal::List(l)) => l.iter().map(|x| val_to_string(self, x)).collect(),
                            _ => Vec::new(),
                        };
                        return Ok(SVal::Str(parts.join(&sep)));
                    }
                    "indexOf" => {
                        let needle = args.first().cloned().unwrap_or(SVal::Unit);
                        let pos = match self.cells.get(i) {
                            Some(SVal::List(l)) => l.iter().position(|x| crate::cmp_vals(x, &needle) == core::cmp::Ordering::Equal).map(|p| p as i64).unwrap_or(-1),
                            _ => -1,
                        };
                        return Ok(SVal::Int(pos));
                    }
                    "includes" => {
                        let needle = args.first().cloned().unwrap_or(SVal::Unit);
                        let found = match self.cells.get(i) {
                            Some(SVal::List(l)) => l.iter().any(|x| crate::cmp_vals(x, &needle) == core::cmp::Ordering::Equal),
                            _ => false,
                        };
                        return Ok(SVal::Bool(found));
                    }
                    "slice" => {
                        let list = match self.cells.get(i) { Some(SVal::List(l)) => l.clone(), _ => Vec::new() };
                        let n = list.len() as i64;
                        let norm = |x: i64| if x < 0 { (n + x).max(0) } else { x.min(n) } as usize;
                        let a = args.first().and_then(|v| v.as_int().ok()).map(norm).unwrap_or(0);
                        let b = args.get(1).and_then(|v| v.as_int().ok()).map(norm).unwrap_or(n as usize);
                        let out = if a <= b { list[a..b.min(list.len())].to_vec() } else { Vec::new() };
                        SVal::Cell(self.cells.push(SVal::List(out)));
                    }
                    "toString" => {
                        let parts: Vec<String> = match self.cells.get(i) {
                            Some(SVal::List(l)) => l.iter().map(|x| val_to_string(self, x)).collect(),
                            _ => Vec::new(),
                        };
                        return Ok(SVal::Str(parts.join(",")));
                    }
                    _ => return Ok(SVal::Unit),
                }
            }
            return Ok(SVal::Unit);
        }
        Ok(SVal::Int(0))
    }

    /// Execute a hosted `ext/clr/...` call in the reference interpreter (mirrors the CLR backend
    /// semantics for the .NET classes used by chamo: String.Format, StringBuilder,
    /// Dictionary<object,object>, Array.Sort, etc.).
    fn clr_extern(&mut self, name: &str, vals: &[SVal]) -> Result<SVal, SsaError> {
        let rest = name.strip_prefix("ext/clr/").unwrap_or(name);
        let s = |v: &SVal| self.val_to_string(v);
        // value adapters
        if rest.starts_with("box-int(") || rest.starts_with("box(") {
            let v = vals.first().cloned().unwrap_or(SVal::Int(0));
            return Ok(self.host_new(HostObj::IntBox(match v { SVal::Int(x) => x, _ => 0 })));
        }
        if rest.starts_with("box-str(") {
            return Ok(vals.first().cloned().unwrap_or(SVal::Unit));
        }
        if rest.starts_with("list-from-obj(") {
            return Ok(vals.first().cloned().unwrap_or(SVal::Unit));
        }
        if rest.starts_with("unbox(") || rest.starts_with("unbox-str(") {
            let v = vals.first().cloned().unwrap_or(SVal::Int(0));
            if let Some(idx) = Self::host_idx(&v) {
                match self.host_objs.get(idx) {
                    Some(HostObj::IntBox(x)) => return Ok(SVal::Int(x)),
                    Some(HostObj::StrBuilder(t)) => return Ok(SVal::Str(t.clone())),
                    _ => {}
                }
            }
            return Ok(v);
        }
        // form/owner/member
        let (form, body) = match rest.split_once('/') {
            Some((f, b)) if matches!(f, "new" | "type-method" | "obj-method" | "iface-method" | "field" | "static") => (f.to_string(), b),
            _ => (String::from("static"), rest),
        };
        let (owner, member) = match body.find('(') {
            Some(lp) => {
                let head = &body[..lp];
                let desc = &body[lp..];
                if form == "new" {
                    (head.to_string(), String::from("<init>"))
                } else {
                    match head.rsplit_once('/').or_else(|| head.rsplit_once("::")) {
                        Some((o, m)) => (o.to_string(), m.to_string()),
                        None => (head.to_string(), String::new()),
                    }
                }
            }
            None => (body.to_string(), String::new()),
        };
        let short = owner.rsplit('.').next().unwrap_or(owner.as_str());
        let short = short.trim_end_matches('>').trim_end_matches('`');
        let short = short.split('`').next().unwrap_or(short);
        match form.as_str() {
            "new" => {
                match short {
                    "StringBuilder" => Ok(self.host_new(HostObj::StrBuilder(String::new()))),
                    "Dictionary" | "HashMap" => Ok(self.host_new(HostObj::HashMap(Vec::new()))),
                    "ArrayList" | "List" => { Ok(SVal::Cell(self.cells.push(SVal::List(Vec::new())))) }
                    _ => Ok(self.host_new(HostObj::Other(owner.clone()))),
                }
            }
            "type-method" | "static" => {
                match (short, member.as_str()) {
                    ("String", "Format") | ("string", "Format") => {
                        let fmt = vals.first().map(|v| self.val_to_string(v)).unwrap_or_default();
                        let items: Vec<SVal> = vals.iter().skip(1).map(|v| self.host_value(v)).collect();
                        // .NET `{0}` template format
                        Ok(SVal::Str(crate::format_template(&fmt, &SVal::List(items))))
                    }
                    ("Array", "Sort") => {
                        if let Some(v) = vals.first() {
                            if let SVal::Cell(i) = v {
                                self.cells.update(*i, |slot| { if let SVal::List(l) = slot { l.sort_by(|a, b| crate::cmp_vals(a, b)); } });
                            }
                        }
                        Ok(SVal::Unit)
                    }
                    _ => Ok(SVal::Int(0)),
                }
            }
            "obj-method" | "iface-method" | "field" => {
                let Some(recv) = vals.first() else { return Ok(SVal::Int(0)) };
                let Some(idx) = Self::host_idx(recv) else { return Ok(SVal::Int(0)) };
                let args = &vals[1..];
                match self.host_objs.get(idx) {
                    Some(HostObj::StrBuilder(mut t)) => {
                        match member.as_str() {
                            "Append" | "append" => {
                                if let Some(a) = args.first() {
                                    match a {
                                        SVal::Str(x) => t.push_str(x),
                                        SVal::Int(x) if (*x & HOST_OBJ_TAG) != 0 => {
                                            if let Some(j) = Self::host_idx(a) {
                                                if let Some(HostObj::IntBox(v)) = self.host_objs.get(j) { t.push_str(&alloc::format!("{}", v)); }
                                                else if let Some(HostObj::StrBuilder(u)) = self.host_objs.get(j) { t.push_str(&u); }
                                            }
                                        }
                                        other => t.push_str(&self.val_to_string(other)),
                                    }
                                }
                                self.host_objs.set(idx, HostObj::StrBuilder(t));
                                Ok(recv.clone())
                            }
                            "ToString" | "toString" => Ok(SVal::Str(t)),
                            "get_Length" | "length" => Ok(SVal::Int(t.chars().count() as i64)),
                            "Clear" | "clear" => { self.host_objs.set(idx, HostObj::StrBuilder(String::new())); Ok(recv.clone()) }
                            _ => Ok(SVal::Int(0)),
                        }
                    }
                    Some(HostObj::HashMap(mut d)) => {
                        match member.as_str() {
                            "set_Item" | "put" | "Add" => {
                                let k = args.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                                let v = args.get(1).cloned().unwrap_or(SVal::Unit);
                                if let Some(slot) = d.iter_mut().find(|(kk, _)| crate::cmp_vals(kk, &k) == core::cmp::Ordering::Equal) { slot.1 = v; }
                                else { d.push((k, v)); }
                                self.host_objs.set(idx, HostObj::HashMap(d));
                                Ok(SVal::Unit)
                            }
                            "get_Item" | "get" => {
                                let k = args.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                                let found = d.iter().find(|(kk, _)| crate::cmp_vals(kk, &k) == core::cmp::Ordering::Equal).map(|(_, vv)| vv.clone());
                                self.host_objs.set(idx, HostObj::HashMap(d));
                                Ok(found.unwrap_or(SVal::Int(0)))
                            }
                            "ContainsKey" | "containsKey" => {
                                let k = args.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                                Ok(SVal::Bool(d.iter().any(|(kk, _)| crate::cmp_vals(kk, &k) == core::cmp::Ordering::Equal)))
                            }
                            "Remove" | "remove" => {
                                let k = args.first().map(|v| self.host_value(v)).unwrap_or(SVal::Unit);
                                let pos = d.iter().position(|(kk, _)| crate::cmp_vals(kk, &k) == core::cmp::Ordering::Equal);
                                let found = pos.is_some();
                                if let Some(p) = pos { d.remove(p); }
                                self.host_objs.set(idx, HostObj::HashMap(d));
                                Ok(SVal::Bool(found))
                            }
                            "get_Count" | "get_Size" | "size" | "count" => Ok(SVal::Int(d.len() as i64)),
                            "Clear" | "clear" => { self.host_objs.set(idx, HostObj::HashMap(Vec::new())); Ok(SVal::Unit) }
                            "get_Keys" | "keySet" | "keys" => { let ks: Vec<SVal> = d.iter().map(|(k, _)| k.clone()).collect(); self.cells.push(SVal::List(ks)); Ok(SVal::Cell(self.cells.len() - 1)) }
                            "get_Values" | "values" => { let vs: Vec<SVal> = d.iter().map(|(_, v)| self.host_value(v)).collect(); self.cells.push(SVal::List(vs)); Ok(SVal::Cell(self.cells.len() - 1)) }
                            _ => Ok(SVal::Int(0)),
                        }
                    }
                    _ => { let _ = s; Ok(SVal::Int(0)) }
                }
            }
            _ => Ok(SVal::Int(0)),
        }
    }

    fn deep_resolve(&self, v: &SVal) -> SVal {
        match v {
            SVal::Cell(i) => self.cells.get(*i).map(|x| self.deep_resolve(&x)).unwrap_or(SVal::Unit),
            SVal::List(vs) => SVal::List(vs.iter().map(|x| self.deep_resolve(x)).collect()),
            // A numeric vec (Gorn `vec(n)` arrays are cell-backed SVal::Vec) presents to collection
            // builtins (Sum/Contains/MinList/Join/...) as a list of Ints, so the same builtins work
            // for both representation styles.
            SVal::Vec(vs) => SVal::List(vs.iter().map(|x| SVal::Int(*x)).collect()),
            SVal::Tuple(vs) => SVal::Tuple(vs.iter().map(|x| self.deep_resolve(x)).collect()),
            SVal::Dict(kv) => SVal::Dict(kv.iter().map(|(k, val)| (self.deep_resolve(k), self.deep_resolve(val))).collect()),
            other => other.clone(),
        }
    }

    /// Number of live identity objects (for ARC-style observability).
    pub fn live_objects(&self) -> usize {
        self.obj_live.read(|v| v.iter().filter(|b| **b).count())
    }
    /// Names/indices of live identity objects that are only kept alive by a reference CYCLE.
    /// With reference counting, an object that survives to the end of a program while holding a
    /// strong field reference to another still-live object it is part of a strongly-connected
    /// component — i.e. a retain cycle that ARC cannot break (the classic ARC leak). We report the
    /// object arena indices so a frontend can turn this into a "possible retain cycle" diagnostic.
    pub fn cycle_leak_roots(&self) -> alloc::vec::Vec<usize> {
        // Build the live-object reference graph: edge i -> j when live object i has a field holding
        // live object j. A live object that reached the end of the program is suspicious iff it has
        // an out-edge into a live object (it participates in a cycle-ish retention).
        let n = self.obj_live.len();
        let lives = self.obj_live.snapshot();
        let mut edges: alloc::vec::Vec<alloc::vec::Vec<usize>> = alloc::vec![alloc::vec::Vec::new(); n];
        for i in 0..n {
            if !lives[i] { continue; }
            if let Some(fields) = self.objs.get(i) {
                for (_, v) in fields {
                    if let SVal::Obj(j) = v {
                        if j < n && lives[j] { edges[i].push(j); }
                    }
                }
            }
        }
        // Nodes on a cycle: i is on a cycle iff it can reach itself in >=1 step. (Small heaps; O(n^2).)
        let mut on_cycle = alloc::vec![false; n];
        for start in 0..n {
            if !lives[start] { continue; }
            let mut stack: alloc::vec::Vec<usize> = edges[start].clone();
            let mut seen = alloc::vec![false; n];
            while let Some(x) = stack.pop() {
                if x == start { on_cycle[start] = true; break; }
                if seen[x] { continue; }
                seen[x] = true;
                for &y in &edges[x] { stack.push(y); }
            }
        }
        (0..n).filter(|&i| lives[i] && on_cycle[i]).collect()
    }
    /// Live young / old object counts (generational GC observability).
    pub fn young_live(&self) -> usize {
        let live = self.obj_live.snapshot();
        let old = self.obj_old.snapshot();
        (0..live.len()).filter(|&i| live[i] && !old.get(i).copied().unwrap_or(false)).count()
    }
    pub fn old_live(&self) -> usize {
        let live = self.obj_live.snapshot();
        let old = self.obj_old.snapshot();
        (0..live.len()).filter(|&i| live[i] && old.get(i).copied().unwrap_or(false)).count()
    }
    /// Minor collection: promote rooted young objects to old, reclaim unrooted young.
    pub fn collect_minor(&mut self) {
        let live = self.obj_live.snapshot();
        let old = self.obj_old.snapshot();
        let roots = self.obj_roots.snapshot();
        for i in 0..live.len() {
            if live[i] && !old.get(i).copied().unwrap_or(false) {
                if roots.get(i).copied().unwrap_or(false) {
                    self.obj_old.set(i, true); // promote survivor
                } else {
                    self.obj_live.set(i, false); // reclaim garbage
                }
            }
        }
    }
    /// Drain the microtask queue (FIFO), giving the event loop its microtask phase.
    pub fn drain_microtasks(&mut self, prog: &Program) -> Result<(), SsaError> {
        self.drain_microtasks_count(prog).map(|_| ())
    }
    /// Drain the microtask queue until empty, returning how many tasks ran.
    pub fn drain_microtasks_count(&mut self, prog: &Program) -> Result<i64, SsaError> {
        let mut n = 0i64;
        while !self.microtasks.is_empty() {
            let task = self.microtasks.remove(0);
            if let SVal::Clo(fi, caps) = task {
                self.call(prog, fi, &caps)?;
                n += 1;
                // Release the strong refs the closure env held on captured identity objects now
                // that the message has run (balances MakeClosure's retain).
                for c in &caps { self.release_val(c); }
            }
        }
        Ok(n)
    }
    /// ARC retain of an identity-object value (no-op for non-objects).
    fn retain_val(&mut self, v: &SVal) {
        if let SVal::Obj(i) = v {
            let i = *i;
            if self.obj_live.get(i).unwrap_or(false) {
                self.obj_rc.update(i, |rc| *rc += 1);
            }
        }
    }
    /// ARC release of an identity-object value (no-op for non-objects / already-dead).
    fn release_val(&mut self, v: &SVal) {
        if let SVal::Obj(i) = v {
            let i = *i;
            if !self.obj_live.get(i).unwrap_or(false) { return; }
            let zero = self.obj_rc.update(i, |rc| { *rc -= 1; *rc <= 0 }).unwrap_or(false);
            if zero {
                // Dealloc: cascade-release the object references held through fields, so a
                // multi-level acyclic graph (R -> Q -> P) tears down fully. A cycle keeps rc > 0
                // (each member is held by a partner) and so never reaches this branch — the leak.
                self.obj_live.set(i, false);
                let held: alloc::vec::Vec<SVal> = self.objs.get(i)
                    .map(|m| m.iter().map(|(_, v)| v.clone()).collect()).unwrap_or_default();
                for fv in held { self.release_val(&fv); }
            }
        }
    }

    /// Run a whole program (entry = func 0, called with no args). Returns printed output.
    pub fn run_program(prog: &Program) -> Result<Vec<String>, SsaError> {
        let mut it = Interp::new(50_000_000);
        let q = crate::arena::SharedOut::new(Vec::new());
        it.shared_out = Some(q.clone());
        it.worker_prog = Some(alloc::sync::Arc::new(prog.clone()));
        it.run_entry(prog)?;
        // An uncaught arithmetic exception (division by zero) still traps as a runtime error.
        if let Some((_, tag)) = &it.pending_exc {
            if tag == "ArithmeticException" { return Err(SsaError::DivZero); }
        }
        // Event loop: drain queued microtasks (FIFO) after the synchronous main body completes.
        // Microtask scheduling is a no-op for programs that never emit `Schedule`.
        it.drain_microtasks(prog)?;
        // Kotlin non-daemon `thread { }` workers keep the process alive until they finish.
        let n = it.kt_threads.len();
        for i in 0..n { crate::kt_threads::join(&it, i); }
        let lines = q.snapshot();
        let main_n = lines.len();
        it.output.extend(lines);
        // Run Dart finalizer callbacks (NativeFinalizer native callbacks + core Finalizer Dart
        // closures) after the isolate body; their printed output follows the program output.
        it.run_shutdown_finalizers(prog);
        let fin = q.snapshot();
        if fin.len() > main_n {
            let mut tail = fin;
            tail.drain(0..main_n);
            it.output.extend(tail);
        }
        Ok(it.output)
    }

    /// Raise the garbage-collection count (`GcCollect`): a deterministic GC step. Dart finalizer
    /// callbacks (`Finalizer` / `NativeFinalizer`) whose attached value is no longer reachable
    /// from any live object root are invoked during the collection (in attachment order); each
    /// attachment fires at most once and `detach` removes it. This models the GC-driven timing of
    /// `Finalizer` callbacks without printing anything for objects still reachable.
    fn run_gc_finalizers(&mut self, prog: &Program) {
        // Deterministic explicit-GC model: `gc()` flushes every still-attached attachment once
        // (in attachment order, callbacks run with the attachment's token), then clears them so a
        // later shutdown pass or repeated `gc()` does not fire the same attachment twice. Objects
        // detached via `Finalizer.detach` are already gone, so they never run.
        let states = core::mem::take(&mut self.dart_finalizers);
        let sig = match crate::ffilib::FfiSig::parse("void(ptr)") { Some(s) => s, None => return };
        for (key, mut st) in states {
            let mut kept = Vec::new();
            for (value, token, det) in st.attached.drain(..) {
                if st.kind == 0 {
                    if !matches!(st.cb, SVal::Unit | SVal::Int(0)) {
                        let tok = self.deep_resolve(&token);
                        let _ = self.jvm_call_closure(prog, &st.cb, &[tok]);
                    }
                } else if st.kind == 1 {
                    if let SVal::Int(a) = st.cb { if a > 0 {
                        unsafe { FFI_CB = Some((self as *mut Interp, prog as *const Program)); }
                        crate::ffilib::set_trampoline(Some(ffi_cb_trampoline));
                        let v = self.deep_resolve(&token);
                        let iv = match v { SVal::Int(i) => i, SVal::Bool(b) => if b { 1 } else { 0 }, SVal::Float(f) => f as i64, _ => 0 };
                        let _ = crate::ffilib::call(a as usize, &sig, &[crate::ffilib::FfiArg::Int(iv)]);
                        unsafe { FFI_CB = None; }
                        crate::ffilib::set_trampoline(None);
                    } }
                }
                let _ = (value, key, det);
            }
            st.attached = kept;
            self.dart_finalizers.insert(key, st);
        }
    }

    /// Dart finalizer semantics at isolate shutdown:
    ///   * `NativeFinalizer`: every still-attached native callback is invoked once per attachment
    ///     with its token pointer (in attachment order);
    ///   * core `Finalizer`: Dart does not guarantee callback timing, so this runtime defines a
    ///     deterministic shutdown model — every still-attached attachment (not removed by
    ///     `detach`) invokes the Dart callback once with its token, in attachment order.
    /// Callbacks that attach new attachments are processed in a following round.
    fn run_shutdown_finalizers(&mut self, prog: &Program) {
        for _round in 0..8 {
            if self.dart_finalizers.is_empty() { break; }
            let states = core::mem::take(&mut self.dart_finalizers);
            let sig = match crate::ffilib::FfiSig::parse("void(ptr)") { Some(s) => s, None => return };
            let mut any = false;
            for (_, st) in states {
                if st.kind == 0 {
                    // Core `Finalizer`: call the Dart closure with each still-attached token.
                    if matches!(st.cb, SVal::Unit | SVal::Int(0)) { continue; }
                    for (_val, token, _det) in st.attached {
                        let tok = self.deep_resolve(&token);
                        let _ = self.jvm_call_closure(prog, &st.cb, &[tok]);
                        any = true;
                    }
                    continue;
                }
                if st.kind != 1 { continue; }
                let addr = match st.cb { SVal::Int(a) if a > 0 => a as usize, _ => continue };
                any = true;
                unsafe { FFI_CB = Some((self as *mut Interp, prog as *const Program)); }
                crate::ffilib::set_trampoline(Some(ffi_cb_trampoline));
                for (_val, token, _det) in st.attached {
                    let v = self.deep_resolve(&token);
                    let iv = match v { SVal::Int(i) => i, SVal::Bool(b) => if b { 1 } else { 0 }, SVal::Float(f) => f as i64, _ => 0 };
                    let _ = crate::ffilib::call(addr, &sig, &[crate::ffilib::FfiArg::Int(iv)]);
                }
                unsafe { FFI_CB = None; }
                crate::ffilib::set_trampoline(None);
            }
            if !any { break; }
        }
    }

    /// Run the program entry (`funcs[0]`). If the program uses lightweight processes
    /// (`ProcSpawn/ProcSelf/ProcSend/ProcRecvIf`), main runs as process #1 under the cooperative
    /// scheduler and the other processes run until main returns; otherwise it is a plain call.
    fn run_entry(&mut self, prog: &Program) -> Result<SVal, SsaError> {
        if let Some(n) = Interp::prog_parallel_schedulers(prog) {
            if n <= 1 {
                let main_tid = self.start_proc(prog, 0, &[])?;
                self.run_process_scheduler(prog, main_tid)?;
                return Ok(self.tasks.get(main_tid).map(|t| t.result.clone()).unwrap_or(SVal::Unit));
            }
            return self.run_parallel_entry(prog);
        }
        if Interp::prog_uses_processes(prog) {
            let main_tid = self.start_proc(prog, 0, &[])?;
            self.run_process_scheduler(prog, main_tid)?;
            Ok(self.tasks.get(main_tid).map(|t| t.result.clone()).unwrap_or(SVal::Unit))
        } else {
            self.call(prog, 0, &[])
        }
    }

    /// Run an Opal program. Output uses the SAME value display as every other language
    /// (`true`/`false`, `[a, b]`, `{k: v}`) — EarthVm has one display convention.
    pub fn run_program_opal(prog: &Program) -> Result<Vec<String>, SsaError> {
        Interp::run_program(prog)
    }

    /// Run a program with a network host attached (net_* builtins). Universal display.
    pub fn run_program_opal_host(
        prog: &Program,
        host: alloc::boxed::Box<dyn crate::host::Host>,
    ) -> Result<Vec<String>, SsaError> {
        let mut it = Interp::new(50_000_000);
        it.host = Some(host);
        it.run_entry(prog)?;
        it.drain_microtasks(prog)?;
        Ok(it.output)
    }

    /// Run a program and return the interpreter (for runtime observability like live objects).
    pub fn run_program_full(prog: &Program) -> Result<Interp, SsaError> {
        let mut it = Interp::new(50_000_000);
        it.run_entry(prog)?;
        Ok(it)
    }

    /// Like `run_program_full`, but drains the microtask queue (event loop) after main and
    /// runs a minor GC — the model Amber's `scheduleMicrotask` + generational GC relies on.
    pub fn run_program_eventloop(prog: &Program) -> Result<Interp, SsaError> {
        let mut it = Interp::new(50_000_000);
        it.run_entry(prog)?;
        it.drain_microtasks(prog)?;
        it.collect_minor();
        Ok(it)
    }

    /// Run `prog` and append everything it prints to `nod` domain `dom`'s output. This is
    /// how the SSA interpreter hosts a domain inside a shared `Nodule` (EarthVm): the heap
    /// is shared, output is captured per-domain.
    pub fn run_program_into(prog: &Program, nod: &mut crate::nodule::Nodule, dom: usize) -> Result<(), SsaError> {
        let out = Interp::run_program(prog)?;
        for line in out { nod.emit(dom, line); }
        Ok(())
    }

    /// Run several SSA programs as concurrent domains over ONE shared `Nodule`, cooperatively
    /// (a domain that `recv`s an empty mailbox yields and is retried after others run). This
    /// is the SSA multi-domain scheduler (EarthVm): messaging + per-domain output, no stack VM.
    pub fn run_domains(progs: &[Program], nod: &mut crate::nodule::Nodule, doms: &[usize]) -> Result<(), SsaError> {
        if progs.len() != doms.len() { return Err(SsaError::Msg("domain count mismatch".into())); }
        // One PERSISTENT interpreter per domain. Its `run_task` saves (regs, cur, pc) across a
        // `recv` block, so each domain resumes from exactly where it stopped — local state
        // (accumulators, loop counters, partially-consumed inputs) survives blocking. This is the
        // goroutine/channel guarantee: a receive suspends the goroutine, it does not restart it.
        let mut interps: alloc::vec::Vec<Interp> = progs.iter().map(|_| Interp::new(20_000_000)).collect();
        for (i, it) in interps.iter_mut().enumerate() {
            it.domain = Some(doms[i]);
            it.nodule = Some(nod as *mut crate::nodule::Nodule);
        }
        // Start each domain's entry (func 0) as a suspended task, seeded at its entry block.
        let mut tid: alloc::vec::Vec<usize> = alloc::vec::Vec::new();
        for (i, prog) in progs.iter().enumerate() {
            let t = interps[i].start_task(prog, 0, &[])?;
            tid.push(t);
        }
        let mut done = alloc::vec![false; progs.len()];
        let mut guard = 0u32;
        loop {
            guard += 1;
            if guard > 2_000_000 { return Err(SsaError::Msg("scheduler did not converge".into())); }
            let mut any_progress = false;
            for i in 0..progs.len() {
                if done[i] { continue; }
                match interps[i].run_task(&progs[i], tid[i])? {
                    Step::Done => { done[i] = true; any_progress = true; }
                    Step::Yielded => { any_progress = true; }
                    Step::Blocked => { /* waiting on a message; retry after others run */ }
                }
            }
            if done.iter().all(|d| *d) { break; }
            if !any_progress {
                // No domain could make progress and none finished -> genuine deadlock.
                return Err(SsaError::Msg("deadlock: all domains blocked on empty mailboxes".into()));
            }
        }
        // Flush each domain's accumulated interpreter output into the shared Nodule domain `out`.
        for (i, it) in interps.iter().enumerate() {
            for line in &it.output { nod.emit(doms[i], line.clone()); }
        }
        Ok(())
    }

    /// Run `prog` in a FRESH interpreter context but sharing this Interp's domain/nodule
    /// binding is not possible (re-run semantics), so this builds its own and returns output.
    fn run_collect(&mut self, prog: &Program) -> Result<Vec<String>, SsaError> {
        self.budget = 20_000_000;
        self.call(prog, 0, &[])?;
        Ok(self.output.clone())
    }

    /// Run a program and return `(printed output, entry return value as i64)`.
    pub fn run_program_ret(prog: &Program) -> Result<(Vec<String>, i64), SsaError> {
        let mut it = Interp::new(50_000_000);
        let v = it.run_entry(prog)?;
        let r = match v { SVal::Int(i) => i, SVal::Bool(b) => if b { 1 } else { 0 }, _ => 0 };
        Ok((it.output, r))
    }

    /// Run a program on the event loop: main, then drain microtasks, then a minor GC.
    /// Returns the interpreter so the caller can read young/old generation counts.
    pub fn run_event_loop(prog: &Program) -> Result<Interp, SsaError> {
        let mut it = Interp::new(50_000_000);
        it.run_entry(prog)?;
        it.drain_microtasks(prog)?;
        it.collect_minor();
        Ok(it)
    }

    fn call(&mut self, prog: &Program, fidx: u16, args: &[SVal]) -> Result<SVal, SsaError> {
        let f = prog.funcs.get(fidx as usize).ok_or(SsaError::BadBlock(fidx as u32))?;
        let mut regs: Vec<SVal> = alloc::vec![SVal::Unit; f.nregs()];
        let entry = f.blocks.get(0).ok_or(SsaError::BadBlock(0))?;
        for (i, p) in entry.params.iter().enumerate() {
            let a = args.get(i).cloned().unwrap_or(SVal::Int(0));
            self.set(&mut regs, *p, a)?;
        }
        let mut cur: BlockId = 0;
        loop {
            if self.budget == 0 {
                return Err(SsaError::Msg("step budget exhausted".into()));
            }
            self.budget -= 1;
            let blk = f.blocks.get(cur as usize).ok_or(SsaError::BadBlock(cur))?;
            for ins in &blk.insts {
                self.exec_inst(prog, &f.types, &mut regs, ins)?;
            }
            match &blk.term {
                Term::Jmp(t, a) => {
                    self.bind_params(f, &mut regs, *t, a)?;
                    cur = *t;
                }
                Term::Br(c, t, ta, fblk, fa) => {
                    let cv = self.get(&regs, *c)?;
                    let (dst, dargs) = if cv.truthy() { (*t, ta) } else { (*fblk, fa) };
                    self.bind_params(f, &mut regs, dst, dargs)?;
                    cur = dst;
                }
                Term::Ret(r) => return self.get(&regs, *r).cloned(),
                Term::Halt => {
                    return Ok(regs.last().cloned().unwrap_or(SVal::Unit));
                }
            }
        }
    }

    /// Create a suspended generator over `fidx` with `args` (seed the entry params). Returns
    /// the task handle (index into `self.tasks`).
    fn start_task(&mut self, prog: &Program, fidx: u16, args: &[SVal]) -> Result<usize, SsaError> {
        let f = prog.funcs.get(fidx as usize).ok_or(SsaError::BadBlock(fidx as u32))?;
        let mut regs: Vec<SVal> = alloc::vec![SVal::Unit; f.nregs()];
        let entry = f.blocks.get(0).ok_or(SsaError::BadBlock(0))?;
        for (i, p) in entry.params.iter().enumerate() {
            let a = args.get(i).cloned().unwrap_or(SVal::Int(0));
            self.set(&mut regs, *p, a)?;
        }
        self.tasks.push(Task { func: fidx, regs, cur: 0, pc: 0, started: false, done: false, yielded: None, result: SVal::Unit, is_proc: false, mailbox: Vec::new(), frames: Vec::new(), blocked: false, exit_kind: 0, reductions: 2000, trap_exit: false, links: Vec::new(), monitors: Vec::new(), exit_reason: String::new() });
        Ok(self.tasks.len() - 1)
    }

    /// Create a new lightweight process running function `fidx` with `args` seeding its entry
    /// block parameters; returns the task index (pid = index + 1).
    fn start_proc(&mut self, prog: &Program, fidx: u16, args: &[SVal]) -> Result<usize, SsaError> {
        let f = prog.funcs.get(fidx as usize).ok_or(SsaError::BadBlock(fidx as u32))?;
        let mut regs: Vec<SVal> = alloc::vec![SVal::Unit; f.nregs()];
        let entry = f.blocks.get(0).ok_or(SsaError::BadBlock(0))?;
        for (i, p) in entry.params.iter().enumerate() {
            let a = args.get(i).cloned().unwrap_or(SVal::Int(0));
            self.set(&mut regs, *p, a)?;
        }
        self.tasks.push(Task { func: fidx, regs, cur: 0, pc: 0, started: false, done: false, yielded: None, result: SVal::Unit, is_proc: true, mailbox: Vec::new(), frames: Vec::new(), blocked: false, exit_kind: 0, reductions: 2000, trap_exit: false, links: Vec::new(), monitors: Vec::new(), exit_reason: String::new() });
        Ok(self.tasks.len() - 1)
    }

    /// Does this program explicitly configure Erlang schedulers (`erlang:system_flag` /
    /// `system_info(schedulers_online)`)? Such programs run processes on real OS threads.
    /// Returns the literal scheduler count when it can be determined (`Some(1)` selects the
    /// single-threaded cooperative scheduler).
    pub fn prog_parallel_schedulers(prog: &Program) -> Option<u32> {
        let mut found = false;
        let mut literal: Option<u32> = None;
        for f in &prog.funcs {
            let mut consts: BTreeMap<Reg, i64> = BTreeMap::new();
            for b in &f.blocks {
                for i in &b.insts {
                    if let Inst::I64(r, v) = i { consts.insert(*r, *v); }
                }
            }
            for b in &f.blocks {
                for i in &b.insts {
                    if let Inst::Builtin(_, easy_lang_ir::B::ProcSchedulers, args) = i {
                        found = true;
                        if args.len() == 2 {
                            if consts.get(&args[0]) == Some(&0) {
                                if let Some(v) = consts.get(&args[1]) { literal = Some((*v).max(1) as u32); }
                            }
                        }
                    }
                }
            }
        }
        if !found { None } else { Some(literal.unwrap_or(2)) }
    }

    /// Run the entry function on the calling thread as process #1 of the parallel scheduler.
    /// Spawned processes run on their own OS threads; mailboxes and exit status are shared.
    fn run_parallel_entry(&mut self, prog: &Program) -> Result<SVal, SsaError> {
        #[cfg(target_arch = "wasm32")]
        { let _ = prog; return Err(SsaError::Msg("parallel scheduler is unavailable on wasm".into())); }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let shared = crate::erlang_par::new_shared();
            shared.set_schedulers(self.sched_online);
            self.par = Some(shared.clone());
            self.par_pid = Some(1);
            self.par_prog = Some(alloc::sync::Arc::new(prog.clone()));
            shared.register(1);
            let tid = self.start_proc(prog, 0, &[])?;
            loop {
                if shared.is_killed(1) || shared.halted() { break; }
                match self.run_proc_task(prog, tid)? {
                    Step::Done => break,
                    Step::Yielded => { self.tasks[tid].reductions = 2000; }
                    Step::Blocked => { shared.wait_for_change(); }
                }
            }
            let res = self.tasks.get(tid).map(|t| t.result.clone()).unwrap_or(SVal::Unit);
            shared.finish(1, 1);
            shared.set_halt();
            let handles = shared.take_handles();
            for h in handles { let _ = h.join(); }
            let outs = shared.take_output();
            self.output.extend(outs);
            self.par = None;
            self.par_prog = None;
            Ok(res)
        }
    }

    /// Get the exit reason string of a finished process (atom name; "normal"/"abnormal").
    fn proc_exit_reason(&self, pid: i64) -> String {
        if pid >= 1 {
            let t = (pid - 1) as usize;
            if let Some(task) = self.tasks.get(t) {
                if task.done {
                    if !task.exit_reason.is_empty() { return task.exit_reason.clone(); }
                    return if task.exit_kind == 1 { String::from("normal") } else { String::from("abnormal") };
                }
            }
        }
        String::from("normal")
    }

    /// Deliver `{'EXIT', Pid, Reason}` to linked processes and `{'DOWN', Ref, process, Pid,
    /// Reason}` to monitors when process `dead_pid` finishes. A linked process that is not
    /// trapping exits is terminated in turn (cascading through its own links/monitors).
    pub fn notify_proc_exit(&mut self, dead_pid: i64, reason: &str) {
        // Mark the dead task done (idempotent) and remember its exit reason.
        if dead_pid >= 1 {
            let t = (dead_pid - 1) as usize;
            if let Some(task) = self.tasks.get_mut(t) {
                if !task.done { task.done = true; task.blocked = false; }
                if task.exit_kind == 0 { task.exit_kind = if matches!(reason, "normal" | "shutdown") { 1 } else { 2 }; }
                if task.exit_reason.is_empty() { task.exit_reason = String::from(reason); }
            }
        }
        // Snapshot links and monitors to avoid borrow conflicts while delivering messages.
        let mut exit_msgs: Vec<(i64, SVal)> = Vec::new();
        let mut down_msgs: Vec<(i64, SVal)> = Vec::new();
        // Linked peers: reverse links (peers that linked to dead_pid) + dead_pid's own links.
        let mut peers: Vec<(i64, bool)> = Vec::new(); // (peer pid, dead process traps exit)
        if dead_pid >= 1 {
            let dt = (dead_pid - 1) as usize;
            let mut own: Vec<i64> = Vec::new();
            if let Some(task) = self.tasks.get(dt) { own = task.links.clone(); }
            for l in own {
                let traps = if l >= 1 { self.tasks.get((l - 1) as usize).map(|t| t.trap_exit).unwrap_or(false) } else { false };
                peers.push((l, traps));
            }
        }
        for (ti, task) in self.tasks.iter().enumerate() {
            if !task.is_proc || task.done && (ti + 1) != dead_pid as usize { /* keep scanning for links/monitors */ }
            for &l in &task.links {
                if l == dead_pid && (ti + 1) as i64 != dead_pid {
                    peers.push(((ti + 1) as i64, task.trap_exit));
                }
            }
            for &(ref_id, target, owner) in &task.monitors {
                if target == dead_pid && owner == (ti + 1) as i64 && (ti + 1) as i64 != dead_pid {
                    let msg = SVal::List(alloc::vec![
                        SVal::Str(String::from("DOWN")),
                        SVal::Int(ref_id),
                        SVal::Str(String::from("process")),
                        SVal::Int(dead_pid),
                        SVal::Str(String::from(reason)),
                    ]);
                    down_msgs.push(((ti + 1) as i64, msg));
                }
            }
        }
        let mut cascade: Vec<i64> = Vec::new();
        for (peer, traps) in peers {
            if peer < 1 || peer == dead_pid { continue; }
            let pt = (peer - 1) as usize;
            if pt >= self.tasks.len() || self.tasks[pt].done { continue; }
            if traps {
                // Trapping converts abnormal exits into messages; a normal exit is ignored.
                if reason != "normal" {
                    let msg = SVal::List(alloc::vec![
                        SVal::Str(String::from("EXIT")),
                        SVal::Int(dead_pid),
                        SVal::Str(String::from(reason)),
                    ]);
                    exit_msgs.push((peer, msg));
                }
            } else if reason != "normal" {
                // Untrapped abnormal exit propagates to the linked process.
                cascade.push(peer);
            }
        }
        for (peer, msg) in exit_msgs {
            let pt = (peer - 1) as usize;
            if pt < self.tasks.len() && self.tasks[pt].is_proc {
                self.tasks[pt].mailbox.push(msg);
                self.tasks[pt].blocked = false;
            }
        }
        for (owner, msg) in down_msgs {
            let ot = (owner - 1) as usize;
            if ot < self.tasks.len() && self.tasks[ot].is_proc {
                self.tasks[ot].mailbox.push(msg);
                self.tasks[ot].blocked = false;
            }
        }
        // Cascade abnormal exits to untrapped linked processes.
        for p in cascade { self.notify_proc_exit(p, reason); }
    }

    /// Does this program use lightweight processes (spawn/send/receive)?
    pub fn prog_uses_processes(prog: &Program) -> bool {
        prog.funcs.iter().any(|f| f.blocks.iter().any(|b| b.insts.iter().any(|i| matches!(i,
            Inst::ProcSpawn(..) | Inst::ProcSelf(..) | Inst::ProcSend(..) | Inst::ProcRecvIf(..)))))
    }

    /// Cooperative multi-process scheduler: run every live process round-robin; a process blocked
    /// in `ProcRecvIf` is skipped until a message arrives (`ProcSend` clears its `blocked` flag).
    /// When the main process (task index `main_tid`) returns, the program halts (all other
    /// processes are abandoned, matching Erlang VM halt on main return).
    fn run_process_scheduler(&mut self, prog: &Program, main_tid: usize) -> Result<(), SsaError> {
        let mut guard = 0u32;
        loop {
            guard += 1;
            if guard > 2_000_000 { return Err(SsaError::Msg("process scheduler did not converge".into())); }
            let mut any_runnable = false;
            let mut tid = 0usize;
            while tid < self.tasks.len() {
                if !self.tasks[tid].is_proc || self.tasks[tid].done || self.tasks[tid].blocked { tid += 1; continue; }
                any_runnable = true;
                self.cur_proc = Some(tid);
                let step_res = self.run_proc_task(prog, tid);
                self.cur_proc = None;
                match step_res? {
                    Step::Blocked => { self.tasks[tid].blocked = true; }
                    Step::Done => {
                        if tid == main_tid { return Ok(()); }
                        let reason = self.proc_exit_reason((tid + 1) as i64);
                        self.notify_proc_exit((tid + 1) as i64, &reason);
                    }
                    Step::Yielded => {
                        // A preempted process (reductions exhausted) is recharged for its next slice.
                        if self.tasks[tid].reductions <= 0 { self.tasks[tid].reductions = 2000; }
                    }
                }
                if self.tasks[main_tid].done { return Ok(()); }
                tid += 1;
            }
            if !any_runnable {
                if self.tasks[main_tid].done { return Ok(()); }
                return Err(SsaError::Msg("deadlock: all processes blocked on empty mailboxes".into()));
            }
        }
    }

    /// Core task stepper. Runs task `tid` from its saved `(cur, pc)` until it yields a value,
    /// finishes, or blocks on `recv`. In every case the register file and resume point are saved
    /// back into the task, so a blocked task resumes from EXACTLY where it stopped — local state
    /// (accumulators, loop counters) is preserved across a `recv` block. This is what gives
    /// goroutine/channel semantics their statefulness; a naive "replay from the top" would lose it.
    fn run_task(&mut self, prog: &Program, tid: usize) -> Result<Step, SsaError> {
        let func = self.tasks[tid].func;
        let mut regs = core::mem::take(&mut self.tasks[tid].regs);
        let mut cur = self.tasks[tid].cur;
        let mut pc = self.tasks[tid].pc;
        // helper closure would borrow self; inline the save instead.
        macro_rules! save { () => { self.tasks[tid].regs = regs; self.tasks[tid].cur = cur; self.tasks[tid].pc = pc; } }
        loop {
            if self.budget == 0 { save!(); return Err(SsaError::Msg("step budget exhausted".into())); }
            self.budget -= 1;
            let f = prog.funcs.get(func as usize).ok_or(SsaError::BadBlock(func as u32))?.clone();
            let blk = f.blocks.get(cur as usize).ok_or(SsaError::BadBlock(cur))?.clone();
            while pc < blk.insts.len() {
                let ins = &blk.insts[pc];
                if let Inst::Yield(vr) = ins {
                    let v = self.get(&regs, *vr)?.clone();
                    let mut p2 = pc + 1; // resume after the Yield
                    core::mem::swap(&mut pc, &mut p2);
                    save!();
                    pc = p2; // restore pc for the caller's perspective (unchanged below)
                    self.tasks[tid].started = true;
                    self.tasks[tid].yielded = Some(v);
                    return Ok(Step::Yielded);
                }
                match self.exec_inst(prog, &f.types, &mut regs, ins) {
                    Ok(()) => { pc += 1; }
                    Err(SsaError::Yield) => {
                        // Blocked on an empty mailbox: PAUSE at this exact instruction so it is
                        // retried (not skipped) when a message arrives. All prior locals persist.
                        save!();
                        return Ok(Step::Blocked);
                    }
                    Err(e) => { save!(); return Err(e); }
                }
                // An unterapped linked process may have been killed by another process's exit.
                if self.tasks[tid].done { save!(); return Ok(Step::Done); }
            }
            // end of block: follow terminator
            let next_term = blk.term.clone();
            match &next_term {
                Term::Jmp(t, a) => { self.bind_params(&f, &mut regs, *t, a)?; cur = *t; pc = 0; }
                Term::Br(c, t, ta, fblk, fa) => {
                    let cv = self.get(&regs, *c)?.clone();
                    let (dst, dargs) = if cv.truthy() { (*t, ta.clone()) } else { (*fblk, fa.clone()) };
                    self.bind_params(&f, &mut regs, dst, &dargs)?; cur = dst; pc = 0;
                }
                Term::Ret(r) => { let v = self.get(&regs, *r)?.clone(); save!(); self.tasks[tid].done = true; self.tasks[tid].result = v; return Ok(Step::Done); }
                Term::Halt => { let v = regs.last().cloned().unwrap_or(SVal::Unit); save!(); self.tasks[tid].done = true; self.tasks[tid].result = v; return Ok(Step::Done); }
            }
        }
    }

    /// Stepper for a lightweight process task. Like `run_task`, but keeps an explicit stackless
    /// call-frame chain: a `Call`/`CallInd`/`Apply` pushes the caller frame and switches to the
    /// callee, so a `ProcRecvIf` block deep inside a call preserves the whole call chain and
    /// resumes at the exact call site when a message arrives.
    fn run_proc_task(&mut self, prog: &Program, tid: usize) -> Result<Step, SsaError> {
        // Load top frame into working state.
        let mut func = self.tasks[tid].func;
        let mut regs = core::mem::take(&mut self.tasks[tid].regs);
        let mut cur = self.tasks[tid].cur;
        let mut pc = self.tasks[tid].pc;
        macro_rules! save {
            () => {
                self.tasks[tid].func = func;
                self.tasks[tid].regs = core::mem::take(&mut regs);
                self.tasks[tid].cur = cur;
                self.tasks[tid].pc = pc;
            }
        }
        // push a frame for a call into function `fi` with `args`; current pc already advanced
        // past the call instruction by the caller.
        macro_rules! do_call {
            ($fi:expr, $args:expr, $dst:expr) => {{
                let fi: u16 = $fi;
                let args: alloc::vec::Vec<SVal> = $args;
                let dst: Option<Reg> = $dst;
                let callee = prog.funcs.get(fi as usize).ok_or(SsaError::BadBlock(fi as u32))?.clone();
                let mut nregs: Vec<SVal> = alloc::vec![SVal::Unit; callee.nregs()];
                let entry = callee.blocks.get(0).ok_or(SsaError::BadBlock(0))?;
                for (i, p) in entry.params.iter().enumerate() {
                    let a = args.get(i).cloned().unwrap_or(SVal::Int(0));
                    if (*p as usize) < nregs.len() { nregs[*p as usize] = a; }
                }
                let old_func = func;
                let old_regs = core::mem::replace(&mut regs, nregs);
                let old_cur = cur;
                let old_pc = pc;
                self.tasks[tid].frames.push(Frame { func: old_func, regs: old_regs, cur: old_cur, pc: old_pc, dst });
                func = fi;
                cur = 0;
                pc = 0;
            }};
        }
        'outer: loop {
            if self.budget == 0 { save!(); return Err(SsaError::Msg("step budget exhausted".into())); }
            self.budget -= 1;
            // Parallel mode: notice kill/halt requests from other OS threads promptly.
            if self.par.is_some() && (self.tasks[tid].reductions % 64) == 0 {
                if let (Some(sh), Some(pid)) = (&self.par, self.par_pid) {
                    if sh.is_killed(pid) || sh.halted() {
                        save!();
                        self.tasks[tid].done = true;
                        return Ok(Step::Done);
                    }
                }
            }
            // BEAM-style preemption: each process runs for a bounded number of reductions
            // (instructions / back-edges) before yielding to the scheduler. This guarantees
            // fairness for CPU-bound processes: a non-yielding loop cannot starve its peers.
            if self.tasks[tid].reductions <= 0 {
                save!();
                return Ok(Step::Yielded);
            }
            let f = prog.funcs.get(func as usize).ok_or(SsaError::BadBlock(func as u32))?.clone();
            let blk = f.blocks.get(cur as usize).ok_or(SsaError::BadBlock(cur))?.clone();
            while pc < blk.insts.len() {
                self.tasks[tid].reductions -= 1;
                if self.tasks[tid].reductions <= 0 {
                    save!();
                    return Ok(Step::Yielded);
                }
                let ins = &blk.insts[pc];
                // Handle call-like instructions iteratively (so a block deep inside the callee
                // preserves the caller chain on the process task).
                match ins {
                    Inst::Call(r, fidx, args) => {
                        let mut vals = Vec::with_capacity(args.len());
                        for a in args { vals.push(self.get(&regs, *a)?.clone()); }
                        pc += 1;
                        do_call!(*fidx, vals, Some(*r));
                        continue 'outer;
                    }
                    Inst::CallInd(r, freg, arg) => {
                        let fv = self.get(&regs, *freg)?.clone();
                        let a = self.get(&regs, *arg)?.clone();
                        let (fi, mut args) = match fv {
                            SVal::Clo(fi, caps) => (fi, caps),
                            SVal::Str(name) => match prog.funcs.iter().position(|g| g.name == name) {
                                Some(i) => (i as u16, Vec::new()),
                                None => { save!(); return Err(SsaError::Type("apply non-closure".into())); }
                            },
                            _ => { save!(); return Err(SsaError::Type("apply non-closure".into())); }
                        };
                        args.push(a);
                        pc += 1;
                        do_call!(fi, args, Some(*r));
                        continue 'outer;
                    }
                    Inst::CallInd2(r, freg, a1, a2) => {
                        let fv = self.get(&regs, *freg)?.clone();
                        let v1 = self.get(&regs, *a1)?.clone();
                        let v2 = self.get(&regs, *a2)?.clone();
                        let (fi, mut args) = match fv {
                            SVal::Clo(fi, caps) => (fi, caps),
                            _ => { save!(); return Err(SsaError::Type("apply non-closure".into())); }
                        };
                        args.push(v1); args.push(v2);
                        pc += 1;
                        do_call!(fi, args, Some(*r));
                        continue 'outer;
                    }
                    Inst::Apply(r, freg, argexprs) => {
                        let fv = self.get(&regs, *freg)?.clone();
                        let mut vals = Vec::with_capacity(argexprs.len());
                        for a in argexprs { vals.push(self.get(&regs, *a)?.clone()); }
                        let (fi, mut args) = match fv {
                            SVal::Clo(fi, caps) => (fi, caps),
                            _ => { save!(); return Err(SsaError::Type("apply non-closure".into())); }
                        };
                        args.extend(vals);
                        pc += 1;
                        do_call!(fi, args, Some(*r));
                        continue 'outer;
                    }
                    Inst::Yield(vr) => {
                        let v = self.get(&regs, *vr)?.clone();
                        pc += 1;
                        save!();
                        self.tasks[tid].started = true;
                        self.tasks[tid].yielded = Some(v);
                        return Ok(Step::Yielded);
                    }
                    Inst::Builtin(rb, easy_lang_ir::B::ProcYield, _) => {
                        pc += 1;
                        save!();
                        self.tasks[tid].started = true;
                        self.tasks[tid].yielded = Some(SVal::Unit);
                        return Ok(Step::Yielded);
                    }
                    _ => {}
                }
                match self.exec_inst(prog, &f.types, &mut regs, ins) {
                    Ok(()) => { pc += 1; }
                    Err(SsaError::Yield) => {
                        // Blocked in ProcRecvIf: retry this same instruction on resume.
                        save!();
                        return Ok(Step::Blocked);
                    }
                    Err(e) => { let rl = regs.len(); save!(); return Err(match e { SsaError::Msg(m) => SsaError::Msg(alloc::format!("{} [proc tid {} in {} pc {} regs {}]", m, tid, f.name, pc, rl)), other => other }); }
                }
            }
            // block terminator; loop back-edges cost extra reductions (BEAM charges a loop
            // iteration rather than every instruction, so tight loops still preempt promptly).
            match &blk.term {
                Term::Jmp(t, a) => {
                    if *t <= cur { self.tasks[tid].reductions -= 4; }
                    self.bind_params(&f, &mut regs, *t, a)?; cur = *t; pc = 0;
                }
                Term::Br(c, t, ta, fblk, fa) => {
                    let cv = self.get(&regs, *c)?.clone();
                    let (dst, dargs) = if cv.truthy() { (*t, ta.clone()) } else { (*fblk, fa.clone()) };
                    self.bind_params(&f, &mut regs, dst, &dargs)?; cur = dst; pc = 0;
                }
                Term::Ret(r) => {
                    let v = self.get(&regs, *r)?.clone();
                    if let Some(fr) = self.tasks[tid].frames.pop() {
                        // return to caller: restore its frame and deliver the result.
                        func = fr.func;
                        regs = fr.regs;
                        cur = fr.cur;
                        pc = fr.pc;
                        if let Some(d) = fr.dst {
                            if (d as usize) < regs.len() { regs[d as usize] = v; }
                        }
                    } else {
                        save!();
                        if !self.tasks[tid].done { self.tasks[tid].exit_kind = 1; }
                        self.tasks[tid].done = true;
                        self.tasks[tid].result = v;
                        return Ok(Step::Done);
                    }
                }
                Term::Halt => {
                    let v = regs.last().cloned().unwrap_or(SVal::Unit);
                    if let Some(fr) = self.tasks[tid].frames.pop() {
                        func = fr.func; regs = fr.regs; cur = fr.cur; pc = fr.pc;
                        if let Some(d) = fr.dst { if (d as usize) < regs.len() { regs[d as usize] = v; } }
                    } else {
                        save!();
                        if !self.tasks[tid].done { self.tasks[tid].exit_kind = 1; }
                        self.tasks[tid].done = true;
                        self.tasks[tid].result = v;
                        return Ok(Step::Done);
                    }
                }
            }
        }
    }

    /// Resume task `tid`, running until it `Yield`s (returns `Ok(true)` with the value in
    /// `task.yielded`) or completes (returns `Ok(false)` with the result in `task.result`).
    /// A task that blocks on `recv` here (unexpected in generator/await contexts) is reported
    /// as `Err(Yield)`; its state remains saved for a later resumption.
    fn resume_task(&mut self, prog: &Program, tid: usize) -> Result<bool, SsaError> {
        match self.run_task(prog, tid)? {
            Step::Yielded => Ok(true),
            Step::Done => Ok(false),
            Step::Blocked => Err(SsaError::Yield),
        }
    }

    fn bind_params(&self, f: &Func, regs: &mut [SVal], target: BlockId, args: &[Reg]) -> Result<(), SsaError> {
        let blk = f.blocks.get(target as usize).ok_or(SsaError::BadBlock(target))?;
        if blk.params.len() != args.len() {
            return Err(SsaError::Arity(alloc::format!(
                "block {} expects {} params, got {}",
                target, blk.params.len(), args.len()
            )));
        }
        // read all sources first (they may alias params being written)
        let mut vals = Vec::with_capacity(args.len());
        for a in args {
            vals.push(self.get(regs, *a)?.clone());
        }
        for (p, v) in blk.params.iter().zip(vals) {
            self.set(regs, *p, v)?;
        }
        Ok(())
    }

    fn get<'a>(&self, regs: &'a [SVal], r: Reg) -> Result<&'a SVal, SsaError> {
        regs.get(r as usize).ok_or_else(|| SsaError::Msg(alloc::format!("BadReg get {} (len {})", r, regs.len())))
    }
    fn set(&self, regs: &mut [SVal], r: Reg, v: SVal) -> Result<(), SsaError> {
        match regs.get_mut(r as usize) {
            Some(slot) => {
                *slot = v;
                Ok(())
            }
            None => Err(SsaError::Msg(alloc::format!("BadReg set {} (len {})", r, regs.len()))),
        }
    }


    /// Encode a value for cross-process transfer (Erlang copy semantics): resolve heap cells
    /// into plain structural values so the receiver in another interpreter can use it directly.
    fn wire_encode(&self, v: &SVal) -> SVal {
        match v {
            SVal::Clo(fi, caps) => SVal::Clo(*fi, caps.iter().map(|c| self.wire_encode(c)).collect()),
            SVal::Thunk(fi, caps) => SVal::Thunk(*fi, caps.iter().map(|c| self.wire_encode(c)).collect()),
            other => self.deep_resolve(other),
        }
    }

    /// Evaluate a receive predicate (closure or named function) against a message; returns the
    /// matched clause index (0 = no match).
    fn eval_msg_pred(&mut self, prog: &Program, pv: &SVal, m: &SVal) -> Result<i64, SsaError> {
        match pv.clone() {
            SVal::Clo(fi, caps) => {
                let mut args = caps.clone();
                args.push(m.clone());
                let rv = self.call(prog, fi, &args)?;
                Ok(match rv { SVal::Int(n) => n, SVal::Bool(b) => if b { 1 } else { 0 }, _ => 0 })
            }
            SVal::Str(name) => {
                if let Some(pos) = prog.funcs.iter().position(|g| g.name == name) {
                    let rv = self.call(prog, pos as u16, &[m.clone()])?;
                    Ok(match rv { SVal::Int(n) => n, SVal::Bool(b) => if b { 1 } else { 0 }, _ => 0 })
                } else { Ok(0) }
            }
            _ => Ok(0),
        }
    }

    /// Handle the lightweight-process builtins (`ProcAlive`/`ProcExit`/`ProcExitKind`).
    /// Returns `Some(value)` when `b` is one of them.
    fn exec_proc_builtin(&mut self, regs: &mut [SVal], b: &easy_lang_ir::B, args: &[u32]) -> Result<Option<SVal>, SsaError> {
        let pid_of = |it: &Self, r: u32| -> Result<i64, SsaError> {
            Ok(match it.get(regs, r)? { SVal::Int(i) => *i, _ => 0 })
        };
        match b {
            easy_lang_ir::B::ProcSchedulers => {
                let mode = pid_of(self, args[0])?;
                let val = pid_of(self, args[1])?;
                let old = if let Some(sh) = &self.par { sh.schedulers() as i64 } else { self.sched_online as i64 };
                if mode == 0 {
                    let n = val.max(1) as u32;
                    self.sched_online = n;
                    if let Some(sh) = &self.par { sh.set_schedulers(n); }
                }
                Ok(Some(SVal::Int(old)))
            }
            easy_lang_ir::B::ProcAlive => {
                let pid = pid_of(self, args[0])?;
                if let Some(sh) = &self.par { return Ok(Some(SVal::Bool(sh.is_alive(pid)))); }
                let alive = if pid >= 1 {
                    let t = (pid - 1) as usize;
                    t < self.tasks.len() && self.tasks[t].is_proc && !self.tasks[t].done
                } else { false };
                Ok(Some(SVal::Bool(alive)))
            }
            easy_lang_ir::B::ProcExit => {
                let pid = pid_of(self, args[0])?;
                let reason = match self.get(regs, args[1])? { SVal::Str(s) => s.clone(), _ => String::new() };
                let kind = if matches!(reason.as_str(), "normal" | "shutdown") { 1 } else { 2 };
                if let Some(sh) = &self.par {
                    if pid >= 1 { sh.kill(pid, kind); }
                    return Ok(Some(SVal::Int(0)));
                }
                if pid >= 1 {
                    let t = (pid - 1) as usize;
                    if t < self.tasks.len() && self.tasks[t].is_proc && !self.tasks[t].done {
                        self.tasks[t].done = true;
                        self.tasks[t].blocked = false;
                        self.tasks[t].exit_kind = kind;
                        self.tasks[t].exit_reason = reason.clone();
                        self.notify_proc_exit(pid, &reason);
                    }
                }
                Ok(Some(SVal::Int(0)))
            }
            easy_lang_ir::B::ProcYield => Ok(Some(SVal::Int(0))),
            easy_lang_ir::B::ProcExitKind => {
                let pid = pid_of(self, args[0])?;
                if let Some(sh) = &self.par { return Ok(Some(SVal::Int(sh.exit_kind(pid)))); }
                let k = if pid >= 1 {
                    let t = (pid - 1) as usize;
                    if t < self.tasks.len() && self.tasks[t].is_proc {
                        if self.tasks[t].done { self.tasks[t].exit_kind } else { 0 }
                    } else { 0 }
                } else { 0 };
                Ok(Some(SVal::Int(k)))
            }
            easy_lang_ir::B::ProcTrapExit => {
                let flag = match self.get(regs, args[0])? { SVal::Int(i) => *i != 0, SVal::Bool(v) => *v, _ => false };
                if let Some(t) = self.cur_proc {
                    if let Some(task) = self.tasks.get_mut(t) { task.trap_exit = flag; }
                }
                Ok(Some(SVal::Int(0)))
            }
            easy_lang_ir::B::ProcLink => {
                let pid = pid_of(self, args[0])?;
                let me = self.cur_proc.map(|t| (t + 1) as i64).unwrap_or(0);
                if me >= 1 && pid >= 1 && me != pid {
                    let mt = (me - 1) as usize;
                    let pt = (pid - 1) as usize;
                    if mt < self.tasks.len() && pt < self.tasks.len() && pt < self.tasks.len() {
                        if !self.tasks[mt].links.contains(&pid) { self.tasks[mt].links.push(pid); }
                        if !self.tasks[pt].links.contains(&me) { self.tasks[pt].links.push(me); }
                    }
                }
                Ok(Some(SVal::Int(0)))
            }
            easy_lang_ir::B::ProcMonitor => {
                let pid = pid_of(self, args[0])?;
                let me = self.cur_proc.map(|t| (t + 1) as i64).unwrap_or(0);
                self.next_ref += 1;
                let ref_id = self.next_ref;
                if me >= 1 {
                    let mt = (me - 1) as usize;
                    if mt < self.tasks.len() {
                        // Monitor the caller's own table so notify_proc_exit scans it.
                        self.tasks[mt].monitors.push((ref_id, pid, me));
                    }
                    // A monitor of an already-dead process delivers DOWN immediately.
                    let dead = if pid >= 1 {
                        let pt = (pid - 1) as usize;
                        pt < self.tasks.len() && self.tasks[pt].done
                    } else { false };
                    if dead {
                        let reason = self.proc_exit_reason(pid);
                        let msg = SVal::List(alloc::vec![
                            SVal::Str(String::from("DOWN")),
                            SVal::Int(ref_id),
                            SVal::Str(String::from("process")),
                            SVal::Int(pid),
                            SVal::Str(reason),
                        ]);
                        self.tasks[mt].mailbox.push(msg);
                        self.tasks[mt].blocked = false;
                    }
                }
                Ok(Some(SVal::Int(ref_id)))
            }
            _ => Ok(None),
        }
    }

    fn exec_inst(&mut self, prog: &Program, types: &[Ty], regs: &mut [SVal], ins: &Inst) -> Result<(), SsaError> {
        match ins {
            Inst::I64(r, v) => self.set(regs, *r, SVal::Int(*v)),
            Inst::F64(r, bits) => self.set(regs, *r, SVal::Float(f64::from_bits(*bits))),
            Inst::Bool(r, v) => self.set(regs, *r, SVal::Bool(*v)),
            Inst::Str(r, s) => self.set(regs, *r, SVal::Str(s.clone())),
            Inst::Null(r) => self.set(regs, *r, SVal::Unit),
            Inst::Copy(r, a) => {
                let v = self.get(regs, *a)?.clone();
                self.set(regs, *r, v)
            }
            Inst::Neg(r, a) => {
                let v = self.get(regs, *a)?.clone();
                let out = match (types.get(*r as usize), v) {
                    (Some(Ty::F32) | Some(Ty::F64), SVal::Float(f)) => SVal::Float(-f),
                    (Some(Ty::F32) | Some(Ty::F64), SVal::Int(i)) => SVal::Float(-(i as f64)),
                    (_, other) => SVal::Int(-other.as_int()?),
                };
                self.set(regs, *r, out)
            }
            Inst::Not(r, a) => {
                let v = self.get(regs, *a)?.truthy();
                self.set(regs, *r, SVal::Bool(!v))
            }
            Inst::Bin(r, op, a, b) => {
                let av = self.deep_resolve(self.get(regs, *a)?);
                let bv = self.deep_resolve(self.get(regs, *b)?);
                // List concatenation must yield a fresh, MUTABLE list (a cell), so subsequent
                // index-writes on the result stick (Kotlin `a + b` returns a new list).
                if matches!(op, BinOp::Add) {
                    if let (SVal::List(x), SVal::List(y)) = (&av, &bv) {
                        let mut v = x.clone(); v.extend(y.iter().cloned());
                        let ci = self.cells.push(SVal::List(v));
                        return self.set(regs, *r, SVal::Cell(ci));
                    }
                }
                // Float arithmetic: if the destination register is a float, operate on f64
                // (regardless of operand tags, with int->float promotion on the fly).
                let out = if matches!(types.get(*r as usize), Some(Ty::F32) | Some(Ty::F64)) {
                    eval_bin_float(*op, &av, &bv)?
                } else {
                    match eval_bin(*op, av, bv) {
                        Ok(v) => v,
                        Err(SsaError::DivZero) => {
                            // Division/modulo by zero: raise a catchable exception
                            // (Kotlin `runCatching { 1 / 0 }` -> failure) and yield 0.
                            // Kotlin/JVM ArithmeticException message is "/ by zero".
                            self.pending_exc = Some((SVal::Str(String::from("/ by zero")), String::from("ArithmeticException")));
                            SVal::Int(0)
                        }
                        Err(e) => return Err(e),
                    }
                };
                // Width-aware result: if the destination register is a narrow integer (I32/I16/I8),
                // truncate+sign-extend the i64 result so 32-bit arithmetic wraps like the target
                // (e.g. i32 overflow). i64/Float/Bool destinations are unchanged.
                let out = match (types.get(*r as usize).unwrap_or(&Ty::I64), out) {
                    (Ty::I32, SVal::Int(v)) => SVal::Int((v as i32) as i64),
                    (Ty::I16, SVal::Int(v)) => SVal::Int((v as i16) as i64),
                    (Ty::I8, SVal::Int(v)) => SVal::Int((v as i8) as i64),
                    (_, other) => other,
                };
                self.set(regs, *r, out)
            }
            Inst::Builtin(r, b, args) => {
                if matches!(b, easy_lang_ir::B::MicrotaskDrain) {
                    let n = self.drain_microtasks_count(prog)?;
                    return self.set(regs, *r, SVal::Int(n));
                }
                if matches!(b, easy_lang_ir::B::IoHttpBind | easy_lang_ir::B::IoHttpClose | easy_lang_ir::B::IoHttpConnClose | easy_lang_ir::B::IoHttpConnWrite | easy_lang_ir::B::IoHttpAccept | easy_lang_ir::B::IoHttpRequest | easy_lang_ir::B::IoHttpListen | easy_lang_ir::B::IoHttpConnStatus | easy_lang_ir::B::IoHttpClientClose
                    | easy_lang_ir::B::IoDlOpen | easy_lang_ir::B::IoDlLookup | easy_lang_ir::B::IoFfiCallI32 | easy_lang_ir::B::IoFfiCallI32x2 | easy_lang_ir::B::IoFfiCallI64 | easy_lang_ir::B::IoFfiCallI64x2 | easy_lang_ir::B::IoFfiCallF64 | easy_lang_ir::B::IoFfiCallF64x2
                    | easy_lang_ir::B::IoMemAlloc | easy_lang_ir::B::IoMemRead | easy_lang_ir::B::IoMemWrite | easy_lang_ir::B::IoFfiCallPtr1 | easy_lang_ir::B::IoFfiCallVoid1
                    | easy_lang_ir::B::IoBigIntFrom | easy_lang_ir::B::IoBigIntToStr | easy_lang_ir::B::IoBigIntOp | easy_lang_ir::B::IoBigIntCmp | easy_lang_ir::B::IoBigIntUnary
                    | easy_lang_ir::B::IoMemReadN | easy_lang_ir::B::IoMemWriteN | easy_lang_ir::B::IoMemReadF | easy_lang_ir::B::IoMemWriteF
                    | easy_lang_ir::B::IoServerSocketBind | easy_lang_ir::B::IoServerSocketListen | easy_lang_ir::B::IoServerSocketClose
                    | easy_lang_ir::B::IoSocketConnect | easy_lang_ir::B::IoSocketListen | easy_lang_ir::B::IoSocketWrite | easy_lang_ir::B::IoSocketClose
                    | easy_lang_ir::B::IoProcSpawn | easy_lang_ir::B::IoProcStdin | easy_lang_ir::B::IoProcCloseStdin | easy_lang_ir::B::IoProcWait | easy_lang_ir::B::IoProcKill
                    | easy_lang_ir::B::IoFfiCallGeneric | easy_lang_ir::B::IoFfiClosure | easy_lang_ir::B::IoFfiClosureClose | easy_lang_ir::B::DartFinalizer
                    | easy_lang_ir::B::KtThreadSpawn | easy_lang_ir::B::KtThreadJoin | easy_lang_ir::B::KtThreadIsAlive | easy_lang_ir::B::KtThreadStart
                    | easy_lang_ir::B::KtMonitorEnter | easy_lang_ir::B::KtMonitorExit | easy_lang_ir::B::KtThreadName
                    | easy_lang_ir::B::KtAtomicOp | easy_lang_ir::B::KtMonitorWait | easy_lang_ir::B::KtMonitorNotify
                    | easy_lang_ir::B::KtDispatch | easy_lang_ir::B::KtSleep | easy_lang_ir::B::KtActiveWorkers | easy_lang_ir::B::KtScheduleDelayed) {
                    let mut vals = Vec::with_capacity(args.len());
                    for a in args { vals.push(self.get(regs, *a)?.clone()); }
                    let out = self.exec_http_builtin(prog, b, &vals)?;
                    return self.set(regs, *r, out);
                }
                if let Some(v) = self.exec_proc_builtin(regs, b, args)? {
                    return self.set(regs, *r, v);
                }
                self.exec_builtin(regs, *r, b, args)
            }
            Inst::CallExtern(r, name, args) => {
                if name.starts_with("ext/js/") {
                    let mut vals = Vec::with_capacity(args.len());
                    for a in args { vals.push(self.get(regs, *a)?.clone()); }
                    // JS callbacks (`Map.forEach`) need the active program to invoke closures.
                    let prev_prog = self.cur_prog;
                    self.cur_prog = Some(prog as *const Program);
                    let out = self.js_extern(name, &vals);
                    self.cur_prog = prev_prog;
                    return self.set(regs, *r, out?);
                }
                if name.starts_with("ext/clr/") {
                    let mut vals = Vec::with_capacity(args.len());
                    for a in args { vals.push(self.get(regs, *a)?.clone()); }
                    let out = self.clr_extern(name, &vals)?;
                    return self.set(regs, *r, out);
                }
                if name.starts_with("ext/jvm/") {
                    let mut vals = Vec::with_capacity(args.len());
                    for a in args { vals.push(self.get(regs, *a)?.clone()); }
                    // Host callbacks (Thread/ExecutorService closures, JDK functional interfaces)
                    // need the active program to invoke interpreter closures.
                    let prev_prog = self.cur_prog;
                    self.cur_prog = Some(prog as *const Program);
                    let is_stream = name.starts_with("ext/jvm/stream-") || name.starts_with("ext/jvm/char-str") || name.starts_with("ext/jvm/wall-clock") || name.starts_with("ext/jvm/mono-clock") || name.starts_with("ext/jvm/unique-int") || name.starts_with("ext/jvm/obj-to-str") || name.starts_with("ext/jvm/str-bytes") || name.starts_with("ext/jvm/str-from-bytes") || name.starts_with("ext/jvm/new-bytes") || name.starts_with("ext/jvm/bytes-len") || name.starts_with("ext/jvm/byte-get") || name.starts_with("ext/jvm/byte-set") || name.starts_with("ext/jvm/unbox-double") || name.contains("/String/") || name.contains("java/io/") || name.contains("ServerSocket/") || name.contains("/Socket/") || name.contains("InetSocketAddress/") || name.contains("HttpURLConnection/") || name.contains("HttpsURLConnection/") || name.contains("javax/net/ssl/HttpsURLConnection/") || name.contains("java/net/URL/") || name.contains("java/net/URL/openConnection") || name.contains("java/util/Locale/") || name.contains("java/util/Currency/") || name.contains("java/nio/ByteBuffer/") || name.contains("java/net/DatagramSocket/") || name.contains("java/net/DatagramPacket/") || name.contains("java/net/InetAddress/")
                        || name.starts_with("ext/jvm/map-") || name.starts_with("ext/jvm/list-") || name.starts_with("ext/jvm/map-from-obj") || name.starts_with("ext/jvm/field-")
                        || name.starts_with("ext/jvm/static-field/") || name.starts_with("ext/jvm/int-array-of")
                        || name.contains("/ThreadLocal/") || name.contains("/CopyOnWrite") || name.contains("/ConcurrentLinked")
                        || name.contains("/LinkedBlockingQueue/") || name.contains("/ArrayBlockingQueue/")
                        || name.contains("java/net/") || name.contains("java/sql/") || name.contains("URLEncoder/") || name.contains("URLDecoder/") || name.contains("URI/") || name.contains("URL/") || name.contains("java/nio/channels/") || name.contains("java/nio/MappedByteBuffer/") || name.contains("java/nio/ByteBuffer/")
                        || name.contains("java/net/") || name.contains("java/sql/") || name.contains("URLEncoder/") || name.contains("URLDecoder/") || name.contains("URI/") || name.contains("URL/") || name.contains("java/nio/channels/") || name.contains("java/nio/MappedByteBuffer/") || name.contains("java/nio/ByteBuffer/")
                        || name.contains("/stream/") || name.contains("/Stream/") || name.contains("/IntStream/")
                        || name.contains("/Collectors/") || name.contains("/Comparator/") || name.contains("/Collections/")
                        || name.contains("/Object/toString") || name.contains("/Object/equals") || name.contains("/Class/forName")
                        || name.contains("/List/") || name.contains("/Set/") || name.contains("/Collection/")
                        || name.contains("/ArrayList/") || name.contains("/HashSet/") || name.contains("/LinkedList/")
                        || name.contains("/String/valueOf") || name.contains("/String/format") || name.contains("java/util/Optional") || name.contains("java/util/OptionalInt");
                    let res = if is_stream {
                        self.jvm_stream_extern(prog, name, &vals)
                    } else {
                        self.jvm_extern(name, &vals)
                    };
                    self.cur_prog = prev_prog;
                    if let Err(SsaError::Msg(m)) = &res {
                        if let Some(rest) = m.strip_prefix("SQLException|") {
                            let mut parts = rest.splitn(4, '|');
                            let tag = parts.next().unwrap_or("SQLException").to_string();
                            let code: i64 = parts.next().unwrap_or("0").parse().unwrap_or(0);
                            let state = parts.next().unwrap_or("null").to_string();
                            let msg = parts.next().unwrap_or("").to_string();
                            let init: alloc::vec::Vec<(String, SVal)> = alloc::vec![
                                (String::from("__msg"), SVal::Str(msg.clone())),
                                (String::from("message"), SVal::Str(msg)),
                                (String::from("__sqlstate"), if state == "null" { SVal::Unit } else { SVal::Str(state) }),
                                (String::from("__errorcode"), SVal::Int(code)),
                            ];
                            let oi = self.objs.push(init);
                            self.obj_live.push(true);
                            self.obj_rc.push(1);
                            self.obj_old.push(false);
                            self.obj_roots.push(true);
                            self.pending_exc = Some((SVal::Obj(oi), tag));
                            return self.set(regs, *r, SVal::Int(0));
                        }
                    }
                    return self.set(regs, *r, res?);
                }
                let fidx = prog.find(name).ok_or_else(|| SsaError::Msg(alloc::format!("unresolved extern fn `{}`", name)))?;
                let mut vals = Vec::with_capacity(args.len());
                for a in args { vals.push(self.get(regs, *a)?.clone()); }
                let out = self.call(prog, fidx, &vals)?;
                self.set(regs, *r, out)
            }
            Inst::SendMsgTo(to, val) => {
                let t = self.get(regs, *to)?.as_int()? as usize;
                let v = self.deep_resolve(self.get(regs, *val)?);
                if let (Some(nod_ptr), Some(me)) = (self.nodule, self.domain) {
                    // SAFETY: the scheduler sets `nodule` to a live, exclusively-owned Nodule
                    // while this domain runs (no aliasing across a single-threaded run).
                    let nod = unsafe { &mut *nod_ptr };
                    let nv = sval_to_nodule(nod, me, &v);
                    nod.send_value(me, t, nv);
                }
                Ok(())
            }
            Inst::RecvMsg(r) => {
                let got = match (self.nodule, self.domain) {
                    (Some(nod_ptr), Some(me)) => {
                        let nod = unsafe { &mut *nod_ptr };
                        let v = nod.recv(me);
                        v.map(|v| nodule_to_sval(nod, me, &v))
                    }
                    _ => None,
                };
                match got {
                    Some(v) => self.set(regs, *r, v),
                    None => Err(SsaError::Yield),
                }
            }
            Inst::Call(r, fidx, args) => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    vals.push(self.get(regs, *a)?.clone());
                }
                let out = self.call(prog, *fidx, &vals)?;
                self.set(regs, *r, out)
            }
            Inst::Raise(v, t) => {
                let val = self.get(regs, *v)?.clone();
                let tag = match self.get(regs, *t)? {
                    SVal::Str(s) => s.clone(),
                    other => self.deep_resolve(other).show(),
                };
                self.pending_exc = Some((val, tag));
                Ok(())
            }
            Inst::TruncI32(r, a) => {
                let v = self.get(regs, *a)?.as_int()?;
                self.set(regs, *r, SVal::Int((v as i32) as i64))
            }
            Inst::ExcPending(r) => {
                self.set(regs, *r, SVal::Bool(self.pending_exc.is_some()))
            }
            Inst::ExcTakeValue(r) => {
                let v = match self.pending_exc.take() {
                    Some((v, _)) => v,
                    None => SVal::Unit,
                };
                self.set(regs, *r, v)
            }
            Inst::ExcTakeTag(r) => {
                let t = match &self.pending_exc {
                    Some((_, t)) => t.clone(),
                    None => String::new(),
                };
                self.set(regs, *r, SVal::Str(t))
            }
            // ---- lightweight processes (Erlang-style spawn / ! / receive) ----
            Inst::ProcSpawn(r, clo) => {
                let cv = self.get(regs, *clo)?.clone();
                let (fi, caps) = match cv {
                    SVal::Clo(fi, caps) => (fi, caps),
                    SVal::Str(name) => match prog.funcs.iter().position(|g| g.name == name) {
                        Some(i) => (i as u16, Vec::new()),
                        None => return Err(SsaError::Type("spawn non-closure".into())),
                    },
                    _ => return Err(SsaError::Type("spawn non-closure".into())),
                };
                if let (Some(shared), Some(par_prog)) = (self.par.clone(), self.par_prog.clone()) {
                    let pid = shared.alloc_pid();
                    shared.register(pid);
                    let caps_w: Vec<SVal> = caps.iter().map(|c| self.wire_encode(c)).collect();
                    crate::erlang_par::spawn_worker(&shared, &par_prog, pid, fi, caps_w);
                    return self.set(regs, *r, SVal::Int(pid));
                }
                let tid = self.start_proc(prog, fi, &caps)?;
                self.set(regs, *r, SVal::Int((tid + 1) as i64))
            }
            Inst::ProcSelf(r) => {
                let pid = match self.par_pid { Some(p) => p, None => match self.cur_proc { Some(t) => (t + 1) as i64, None => 0 } };
                self.set(regs, *r, SVal::Int(pid))
            }
            Inst::ProcSend(pid, val) => {
                let p = self.get(regs, *pid)?.as_int()?;
                let v = self.get(regs, *val)?.clone();
                if let Some(shared) = self.par.clone() {
                    let w = self.wire_encode(&v);
                    if p >= 1 { shared.send(p, w); }
                    return Ok(());
                }
                if p >= 1 {
                    let t = (p - 1) as usize;
                    if t < self.tasks.len() && self.tasks[t].is_proc {
                        self.tasks[t].mailbox.push(v);
                        self.tasks[t].blocked = false;
                    }
                }
                Ok(())
            }
            Inst::ProcRecvIf(r, pred) => {
                let pv = self.get(regs, *pred)?.clone();
                if let (Some(shared), Some(pid)) = (self.par.clone(), self.par_pid) {
                    loop {
                        if shared.is_killed(pid) || shared.halted() { return Err(SsaError::Yield); }
                        let (msgs, _alive, killed) = shared.snapshot(pid);
                        if killed { return Err(SsaError::Yield); }
                        let mut chosen: Option<(usize, SVal, i64)> = None;
                        for (i, m) in msgs.iter().enumerate() {
                            let idx = self.eval_msg_pred(prog, &pv, m)?;
                            if idx != 0 { chosen = Some((i, m.clone(), idx)); break; }
                        }
                        if let Some((i, m, idx)) = chosen {
                            shared.take_at(pid, i);
                            let out = SVal::List(alloc::vec![SVal::Int(idx), m]);
                            return self.set(regs, *r, out);
                        }
                        shared.wait_for_change();
                    }
                }
                let me = self.cur_proc;
                // Snapshot mailbox length and scan FIFO for a message the predicate accepts.
                let msgs = match me { Some(t) if t < self.tasks.len() => self.tasks[t].mailbox.clone(), _ => Vec::new() };
                let mut chosen: Option<(usize, SVal, i64)> = None;
                for (i, m) in msgs.iter().enumerate() {
                    let idx = self.eval_msg_pred(prog, &pv, m)?;
                    if idx != 0 { chosen = Some((i, m.clone(), idx)); break; }
                }
                match chosen {
                    Some((i, m, idx)) => {
                        if let Some(t) = me { self.tasks[t].mailbox.remove(i); }
                        let out = SVal::List(alloc::vec![SVal::Int(idx), m]);
                        self.set(regs, *r, out)
                    }
                    None => Err(SsaError::Yield), // no matching message: block until one arrives
                }
            }
            Inst::Print(a) => {
                let v = self.get(regs, *a)?.clone();
                let s = join_strings_in(self, &v);
                let s = match &v {
                    SVal::Obj(i) => self.obj_tostr(&SVal::Obj(*i)).unwrap_or_else(|| alloc::format!("obj#{}", i)),
                    _ => s,
                };
                if let Some(q) = &self.shared_out { q.push(s); } else { self.output.push(s); }
                Ok(())
            }
            Inst::NewAgg(r, vals) => {
                let mut items = Vec::with_capacity(vals.len());
                for v in vals {
                    items.push(self.get(regs, *v)?.clone());
                }
                self.set(regs, *r, SVal::Agg(items))
            }
            Inst::AggGet(r, agg, idx) => {
                let a = self.get(regs, *agg)?.clone();
                let i = self.get(regs, *idx)?.as_int()?;
                let out = match &a {
                    SVal::Agg(items) => {
                        // Out of bounds reads 0: the native backend has no Unit tag, and agreeing on
                        // one value keeps the two execution paths observationally identical.
                        if i >= 0 && (i as usize) < items.len() { items[i as usize].clone() } else { SVal::Int(0) }
                    }
                    _ => return Err(SsaError::Type("index into non-aggregate".into())),
                };
                self.set(regs, *r, out)
            }
            Inst::NewRec(r, fields) => {
                let mut items = Vec::with_capacity(fields.len());
                for (k, v) in fields {
                    items.push((k.clone(), self.get(regs, *v)?.clone()));
                }
                self.set(regs, *r, SVal::Rec(items))
            }
            Inst::FieldGet(r, rec, name) => {
                let a = self.get(regs, *rec)?.clone();
                let out = match &a {
                    SVal::Rec(fields) => fields.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone()).unwrap_or(SVal::Unit),
                    _ => return Err(SsaError::Type("field access on non-record".into())),
                };
                self.set(regs, *r, out)
            }
            Inst::FieldSet(r, rec, name, val) => {
                let a = self.get(regs, *rec)?.clone();
                let v = self.get(regs, *val)?.clone();
                let out = match a {
                    SVal::Rec(mut fields) => {
                        match fields.iter_mut().find(|(k, _)| k == name) {
                            Some(slot) => slot.1 = v,
                            None => fields.push((name.clone(), v)),
                        }
                        SVal::Rec(fields)
                    }
                    _ => return Err(SsaError::Type("field-store on non-record".into())),
                };
                self.set(regs, *r, out)
            }
            Inst::MakeClosure(r, fi, caps) => {
                let mut captured = Vec::with_capacity(caps.len());
                for c in caps {
                    let v = self.get(regs, *c)?.clone();
                    // ARC: a closure env owns a strong ref to each captured identity object, so the
                    // value stays alive after the creating scope releases its own binding (e.g. a
                    // deferred actor message outliving main). `drain_microtasks` releases these.
                    self.retain_val(&v);
                    captured.push(v);
                }
                self.set(regs, *r, SVal::Clo(*fi, captured))
            }
            Inst::CallInd(r, f, arg) => {
                let fv = self.get(regs, *f)?.clone();
                let a = self.get(regs, *arg)?.clone();
                let (fi, mut args) = match fv {
                    SVal::Clo(fi, caps) => (fi, caps),
                    // A string value names a top-level function (`'sq'` in PHP / string callback).
                    SVal::Str(name) => match prog.funcs.iter().position(|f| f.name == name) {
                        Some(i) => (i as u16, alloc::vec::Vec::new()),
                        None => return Err(SsaError::Type("apply non-closure".into())),
                    },
                    _ => return Err(SsaError::Type("apply non-closure".into())),
                };
                args.push(a);
                let out = self.call(prog, fi, &args)?;
                self.set(regs, *r, out)
            }
            Inst::CallInd2(r, f, a1, a2) => {
                let fv = self.get(regs, *f)?.clone();
                let v1 = self.get(regs, *a1)?.clone();
                let v2 = self.get(regs, *a2)?.clone();
                let (fi, mut args) = match fv {
                    SVal::Clo(fi, caps) => (fi, caps),
                    _ => return Err(SsaError::Type("apply non-closure".into())),
                };
                args.push(v1);
                args.push(v2);
                let out = self.call(prog, fi, &args)?;
                self.set(regs, *r, out)
            }
            Inst::Apply(r, f, argexprs) => {
                let fv = self.get(regs, *f)?.clone();
                let mut vals = Vec::with_capacity(argexprs.len());
                for a in argexprs { vals.push(self.get(regs, *a)?.clone()); }
                let (fi, mut args) = match fv {
                    SVal::Clo(fi, caps) => (fi, caps),
                    _ => return Err(SsaError::Type("apply non-closure".into())),
                };
                args.extend(vals);
                let out = self.call(prog, fi, &args)?;
                self.set(regs, *r, out)
            }
            Inst::MakeThunk(r, fi, caps) => {
                let mut captured = Vec::with_capacity(caps.len());
                for c in caps { captured.push(self.get(regs, *c)?.clone()); }
                self.set(regs, *r, SVal::Thunk(*fi, captured))
            }
            Inst::RefNew(r, v) => {
                let val = self.get(regs, *v)?.clone();
                let idx = self.cells.push(val);
                self.set(regs, *r, SVal::Cell(idx))
            }
            Inst::RefGet(r, c) => {
                let cv = self.get(regs, *c)?.clone();
                let out = match cv {
                    SVal::Cell(i) => self.cells.get(i).unwrap_or(SVal::Unit),
                    other => other,
                };
                self.set(regs, *r, out)
            }
            Inst::RefSet(c, v) => {
                let cv = self.get(regs, *c)?.clone();
                let val = self.get(regs, *v)?.clone();
                if let SVal::Cell(i) = cv {
                    self.cells.set(i, val);
                }
                Ok(())
            }
            Inst::ArrOp(r, op, args) => self.exec_arrop(regs, *r, op, args),
            Inst::NewObj(r, fields) => {
                let init: alloc::vec::Vec<(String, SVal)> = fields.iter().map(|f| (f.clone(), SVal::Int(0))).collect();
                let oi = self.objs.push(init);
                self.obj_live.push(true);
                self.obj_rc.push(1);
                self.obj_old.push(false);
                self.obj_roots.push(true); // allocated objects are live roots by default
                self.set(regs, *r, SVal::Obj(oi))
            }
            Inst::ObjRoot(obj) => {
                let ov = self.get(regs, *obj)?.clone();
                if let SVal::Obj(i) = ov {
                    if i < self.obj_roots.len() { self.obj_roots.set(i, true); }
                }
                Ok(())
            }
            Inst::Schedule(clo) => {
                let cv = self.get(regs, *clo)?.clone();
                self.microtasks.push(cv);
                Ok(())
            }
            Inst::SendMsg(tag, val) => {
                let t = self.get(regs, *tag)?.clone();
                let v = self.get(regs, *val)?.as_int()?;
                let tag_s = match t { SVal::Str(s) => s, _ => String::from("msg") };
                self.mailbox.push((tag_s, v));
                Ok(())
            }
            Inst::RecvTag(r, tag) => {
                let t = self.get(regs, *tag)?.clone();
                let tag_s = match t { SVal::Str(s) => s, _ => String::new() };
                let out = if let Some(pos) = self.mailbox.iter().position(|(k, _)| *k == tag_s) {
                    let (k, v) = self.mailbox.remove(pos);
                    SVal::Msg(Some((k, v)))
                } else {
                    SVal::Msg(None)
                };
                self.set(regs, *r, out)
            }
            Inst::RecvAny(r) => {
                let out = match self.mailbox.pop() {
                    Some((k, v)) => SVal::Msg(Some((k, v))),
                    None => SVal::Msg(None),
                };
                self.set(regs, *r, out)
            }
            Inst::MapOp(r, op, args) => {
                use crate::MapKind::*;
                let out = match op {
                    New => {
                        let mut m: alloc::vec::Vec<(i64, i64)> = alloc::vec::Vec::new();
                        let mut i = 0;
                        while i + 1 < args.len() {
                            let k = self.get(regs, args[i])?.as_int()?;
                            let v = self.get(regs, args[i + 1])?.as_int()?;
                            if let Some(slot) = m.iter_mut().find(|(kk, _)| *kk == k) { slot.1 = v; } else { m.push((k, v)); }
                            i += 2;
                        }
                        SVal::Map(m)
                    }
                    Assoc => {
                        let mv = self.get(regs, args[0])?.clone();
                        let k = self.get(regs, args[1])?.as_int()?;
                        let v = self.get(regs, args[2])?.as_int()?;
                        let mut m = match mv { SVal::Map(m) => m, _ => return Err(SsaError::Type("assoc on non-map".into())) };
                        if let Some(slot) = m.iter_mut().find(|(kk, _)| *kk == k) { slot.1 = v; } else { m.push((k, v)); }
                        SVal::Map(m)
                    }
                    Get => {
                        let mv = self.get(regs, args[0])?.clone();
                        let k = self.get(regs, args[1])?.as_int()?;
                        let val = match mv {
                            SVal::Map(m) => m.iter().find(|(kk, _)| *kk == k).map(|(_, v)| *v).unwrap_or(0),
                            SVal::Vec(vs) => vs.get(k as usize).copied().unwrap_or(0),
                            _ => 0,
                        };
                        SVal::Int(val)
                    }
                    Count => {
                        let mv = self.get(regs, args[0])?.clone();
                        let n = match mv { SVal::Map(m) => m.len(), SVal::Vec(v) => v.len(), _ => 0 };
                        SVal::Int(n as i64)
                    }
                };
                self.set(regs, *r, out)
            }
            Inst::CollOp(r, op, args) => self.exec_collop(regs, *r, op, args),
            Inst::GenNew(r, fidx, args) => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args { vals.push(self.get(regs, *a)?.clone()); }
                let tid = self.start_task(prog, *fidx, &vals)?;
                self.set(regs, *r, SVal::Int(tid as i64))
            }
            Inst::GenStep(vr, found, gen) => {
                let tid = self.get(regs, *gen)?.as_int()? as usize;
                let (val, has) = if tid >= self.tasks.len() || self.tasks[tid].done { (SVal::Int(0), false) }
                    else { match self.resume_task(prog, tid)? { true => (self.tasks[tid].yielded.take().unwrap_or(SVal::Int(0)), true), false => (SVal::Int(0), false) } };
                self.set(regs, *vr, val)?;
                self.set(regs, *found, SVal::Int(if has { 1 } else { 0 }))
            }
            Inst::SpawnDyn(r, fidx, args) => {
                // The runtime value is the Opal proto index; SSA function = proto + 1.
                let fi = self.get(regs, *fidx)?.as_int()? as u16 + 1;
                let mut vals = Vec::with_capacity(args.len());
                for a in args { vals.push(self.get(regs, *a)?.clone()); }
                let tid = self.start_task(prog, fi, &vals)?;
                self.set(regs, *r, SVal::Int(tid as i64))
            }
            Inst::Yield(_) => { Ok(()) }
            Inst::SpawnTask(r, fidx, args) => {
                let mut vals = Vec::with_capacity(args.len());
                for a in args { vals.push(self.get(regs, *a)?.clone()); }
                let tid = self.start_task(prog, *fidx, &vals)?;
                self.set(regs, *r, SVal::Int(tid as i64))
            }
            Inst::Await(r, h) => {
                let tid = self.get(regs, *h)?.as_int()? as usize;
                let out = if tid >= self.tasks.len() { SVal::Unit }
                    else { while !self.tasks[tid].done { if !self.resume_task(prog, tid)? { break; } } self.tasks[tid].result.clone() };
                self.set(regs, *r, out)
            }
            Inst::ObjGet(r, obj, name) => {
                let ov = self.get(regs, *obj)?.clone();
                let out = match ov {
                    // Reading a field of a DEAD object (e.g. a weak ref whose target was
                    // deallocated) yields Unit (nil) rather than a stale value.
                    SVal::Obj(i) if !self.obj_live.get(i).unwrap_or(false) => SVal::Unit,
                    SVal::Obj(i) => self.objs.get(i).and_then(|m| m.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())).unwrap_or(SVal::Int(0)),
                    _ => SVal::Int(0),
                };
                self.set(regs, *r, out)
            }
            Inst::ObjSet(obj, name, val) => {
                // Pure field store. Object-field ARC (retain the new value, release the old) is
                // emitted by the FRONTEND as explicit ObjRetain/ObjRelease around this store, so the
                // interpreter and the native AOT backend share identical SSA (native cannot tell an
                // object from a scalar at the store site).
                let ov = self.get(regs, *obj)?.clone();
                let v = self.get(regs, *val)?.clone();
                if let SVal::Obj(i) = ov {
                    self.objs.update(i, |m| {
                        match m.iter_mut().find(|(k, _)| k == name) { Some(slot) => slot.1 = v, None => m.push((name.clone(), v)) }
                    });
                }
                Ok(())
            }
            Inst::ObjRelease(obj) => {
                let ov = self.get(regs, *obj)?.clone();
                self.release_val(&ov);
                Ok(())
            }
            Inst::ObjRetain(obj) => {
                let ov = self.get(regs, *obj)?.clone();
                if let SVal::Obj(i) = ov {
                    if self.obj_live.get(i).unwrap_or(false) {
                        self.obj_rc.update(i, |rc| *rc += 1);
                    }
                }
                Ok(())
            }
            Inst::Syscall(r, args) => {
                // Host syscall stub for the interpreter. mmap(nr=9) allocates a region in
                // `mem` and returns its base address; munmap(nr=11) succeeds; everything else
                // is a benign no-op returning 0 (the native backend performs real syscalls).
                let mut a = [0i64; 7];
                for (i, ar) in args.iter().enumerate().take(7) { a[i] = self.get(regs, *ar)?.as_int()?; }
                let nr = a[0];
                let out = if nr == 9 {
                    // mmap(addr, len, prot, flags, fd, off): len = a[2]
                    let len = a[2].max(1) as usize;
                    let base = (self.mem.len() + 4095) & !4095;
                    self.mem.resize(base + len + 4096, 0);
                    base as i64
                } else if nr == 1 {
                    // write(fd, buf, count): append `count` bytes at `buf` from the interp's mem to
                    // the output. This lets Faleth's `[len][bytes]` string printer (str_print) emit
                    // real text on the interpreter, matching the native backend.
                    let buf = a[2].max(0) as usize;
                    let count = a[3].max(0) as usize;
                    let mut bytes = alloc::vec::Vec::with_capacity(count);
                    for k in 0..count { bytes.push(self.mem.get(buf + k).copied().unwrap_or(0)); }
                    // strip a single trailing newline into its own line (Faleth's str_print writes
                    // byte-by-byte then a '\n'); accumulate then split on newline.
                    let text = String::from_utf8_lossy(&bytes);
                    if !text.is_empty() {
                        let mut pending = self.pending_line.split_off(0);
                        pending.push_str(&text);
                        // split into complete lines; keep any trailing partial
                        let mut rest = pending;
                        while let Some(pos) = rest.find('\n') {
                            let line: String = rest.drain(..=pos).collect();
                            let line = line.trim_end_matches('\n').to_string();
                            self.output.push(line);
                        }
                        self.pending_line = rest;
                    }
                    count as i64
                } else {
                    0
                };
                self.set(regs, *r, SVal::Int(out))
            }
            Inst::MemLoad(r, addr) => {
                let a = self.get(regs, *addr)?.as_int()? as usize;
                let mut bytes = [0u8; 8];
                for k in 0..8 { bytes[k] = self.mem.get(a + k).copied().unwrap_or(0); }
                self.set(regs, *r, SVal::Int(i64::from_le_bytes(bytes)))
            }
            Inst::MemStore(addr, val) => {
                let a = self.get(regs, *addr)?.as_int()? as usize;
                let v = self.get(regs, *val)?.as_int()?;
                let bytes = v.to_le_bytes();
                if a + 8 > self.mem.len() { self.mem.resize(a + 8, 0); }
                for k in 0..8 { self.mem[a + k] = bytes[k]; }
                Ok(())
            }
            Inst::MemLoadN(r, addr, width) => {
                let a = self.get(regs, *addr)?.as_int()? as usize;
                let w = (*width as usize).clamp(1, 8);
                let mut v: u64 = 0;
                for k in 0..w { v |= (self.mem.get(a + k).copied().unwrap_or(0) as u64) << (8 * k); }
                self.set(regs, *r, SVal::Int(v as i64))
            }
            Inst::MemStoreN(addr, val, width) => {
                let a = self.get(regs, *addr)?.as_int()? as usize;
                let v = self.get(regs, *val)?.as_int()? as u64;
                let w = (*width as usize).clamp(1, 8);
                if a + w > self.mem.len() { self.mem.resize(a + w, 0); }
                for k in 0..w { self.mem[a + k] = (v >> (8 * k)) as u8; }
                Ok(())
            }
            Inst::MemAlloc(r, n) => {
                let base = (self.mem.len() + 7) & !7;
                self.mem.resize(base + (*n as usize) * 8 + 8, 0);
                self.set(regs, *r, SVal::Int(base as i64))
            }
            Inst::AtomicOp(r, op, args) => {
                if matches!(op, easy_lang_ir::AtomicOp::Fence) { self.set(regs, *r, SVal::Int(0))?; }
                else {
                let addr = match args.first() { Some(a) => self.get(regs, *a)?.as_int()? as usize, None => 0 };
                let get = |m: &alloc::vec::Vec<u8>, a: usize| -> i64 {
                    let mut b = [0u8; 8];
                    for k in 0..8 { b[k] = m.get(a + k).copied().unwrap_or(0); }
                    i64::from_le_bytes(b)
                };
                let put = |m: &mut alloc::vec::Vec<u8>, a: usize, v: i64| {
                    if a + 8 > m.len() { m.resize(a + 8, 0); }
                    let b = v.to_le_bytes();
                    for k in 0..8 { m[a + k] = b[k]; }
                };
                let out = match op {
                    AtomicOp::Load => get(&self.mem, addr),
                    AtomicOp::Store => { let v = self.get(regs, args[1])?.as_int()?; put(&mut self.mem, addr, v); v }
                    AtomicOp::Add => { let v = self.get(regs, args[1])?.as_int()?; let old = get(&self.mem, addr); put(&mut self.mem, addr, old.wrapping_add(v)); old }
                    AtomicOp::Sub => { let v = self.get(regs, args[1])?.as_int()?; let old = get(&self.mem, addr); put(&mut self.mem, addr, old.wrapping_sub(v)); old }
                    AtomicOp::Xchg => { let v = self.get(regs, args[1])?.as_int()?; let old = get(&self.mem, addr); put(&mut self.mem, addr, v); old }
                    AtomicOp::Cas => { let expect = self.get(regs, args[1])?.as_int()?; let new = self.get(regs, args[2])?.as_int()?; let old = get(&self.mem, addr); if old == expect { put(&mut self.mem, addr, new); } old }
                    AtomicOp::Fence => 0, // interpreter is single-threaded; a fence is a no-op
                };
                self.set(regs, *r, SVal::Int(out))?
                }
                Ok(())
            }
            Inst::FnAddr(r, _) => { self.set(regs, *r, SVal::Int(0)) }
            Inst::CtxSwitch(_, _) | Inst::Tick(_) => { /* fibers/preemption are native-only; interpreter no-ops */ Ok(()) }
            Inst::LocalAlloc(r, n) => {
                let base = self.cells.len();
                for _ in 0..*n { self.cells.push(SVal::Unit); }
                self.set(regs, *r, SVal::Int(base as i64))
            }
            Inst::LocalGet(r, base, idx) => {
                let b = self.get(regs, *base)?.as_int()? as usize;
                let i = self.get(regs, *idx)?.as_int()? as usize;
                let v = self.cells.get(b + i).unwrap_or(SVal::Unit);
                self.set(regs, *r, v)
            }
            Inst::LocalSet(base, idx, val) => {
                let b = self.get(regs, *base)?.as_int()? as usize;
                let i = self.get(regs, *idx)?.as_int()? as usize;
                let v = self.get(regs, *val)?.clone();
                if b + i < self.cells.len() { self.cells.set(b + i, v); }
                Ok(())
            }
            Inst::Select(r, c, a, b) => {
                let cv = self.get(regs, *c)?.as_int()?;
                let v = if cv != 0 { self.get(regs, *a)?.clone() } else { self.get(regs, *b)?.clone() };
                self.set(regs, *r, v)
            }
            Inst::GcCompact(r, roots_reg) => {
                // Real moving collection in the interpreter: mark from the given root array, then
                // COMPACT the object arena — survivors are assigned dense new indices toward 0, and
                // every reference to a moved object (in a root cell, a handle slot, or another
                // object's field) is rewritten. Unreachable objects are dropped.
                let rbase = self.get(regs, *roots_reg)?.as_int()? as usize;
                const HANDLE_BASE: usize = 1 << 24;
                // Read roots from the cell arena at [count, root0, root1, ...].
                let count = match self.cells.get(rbase) { Some(SVal::Int(n)) => n.max(0) as usize, _ => 0 };
                let on = self.objs.len();
                let mut mark = alloc::vec![false; on];
                let mut work: alloc::vec::Vec<usize> = alloc::vec::Vec::new();
                for k in 0..count {
                    if let Some(SVal::Obj(o)) = self.cells.get(rbase + 1 + k) {
                        work.push(o);
                    }
                }
                while let Some(o) = work.pop() {
                    if o >= mark.len() || mark[o] { continue; }
                    mark[o] = true;
                    if let Some(fields) = self.objs.get(o) {
                        for (_, v) in fields {
                            if let SVal::Obj(j) = v { work.push(j); }
                        }
                    }
                }
                // Build the compaction map: old index -> new index (dense, in original order).
                let mut remap = alloc::vec![usize::MAX; on];
                let mut next = 0usize;
                for (i, m) in mark.iter().enumerate() {
                    if *m { remap[i] = next; next += 1; }
                }
                // Rewrite a value's object reference through the map.
                let rw = |remap: &alloc::vec::Vec<usize>, v: &mut SVal| {
                    if let SVal::Obj(j) = v {
                        if *j < remap.len() && remap[*j] != usize::MAX { *j = remap[*j]; }
                    }
                };
                // Move surviving objects into a compacted arena.
                let mut new_objs: alloc::vec::Vec<alloc::vec::Vec<(String, SVal)>> = alloc::vec::Vec::with_capacity(next);
                let mut new_rc: alloc::vec::Vec<i64> = alloc::vec::Vec::with_capacity(next);
                for (i, m) in mark.iter().enumerate() {
                    if !*m { continue; }
                    let mut fields = self.objs.get(i).unwrap_or_default();
                    for (_, v) in fields.iter_mut() { rw(&remap, v); }
                    new_objs.push(fields);
                    new_rc.push(self.obj_rc.get(i).unwrap_or(1));
                }
                // Rewrite every root cell and handle slot.
                for k in 0..count {
                    self.cells.update(rbase + 1 + k, |slot| rw(&remap, slot));
                }
                let hbase = HANDLE_BASE;
                let clen = self.cells.len();
                let mut h = hbase;
                while h < clen {
                    self.cells.update(h, |slot| rw(&remap, slot));
                    h += 1;
                }
                self.objs.clear();
                self.objs.extend_from(new_objs);
                self.obj_live.clear();
                for _ in 0..next { self.obj_live.push(true); }
                self.obj_rc.clear();
                self.obj_rc.extend_from(new_rc);
                self.obj_old.clear();
                for _ in 0..next { self.obj_old.push(false); }
                self.obj_roots.clear();
                for _ in 0..next { self.obj_roots.push(true); }
                let n = next as i64;
                self.set(regs, *r, SVal::Int(n))
            }
            Inst::HandleNew(r, ptr, slot) => {
                // Handle table in the cell arena: handle = base + slot, cell holds the current
                // address. A moving collector rewrites the cell; the handle stays valid.
                const HANDLE_BASE: usize = 1 << 24;
                let p = self.get(regs, *ptr)?.clone();
                let idx = HANDLE_BASE + *slot as usize;
                while self.cells.len() <= idx { self.cells.push(SVal::Unit); }
                self.cells.set(idx, p);
                self.set(regs, *r, SVal::Int(idx as i64))
            }
            Inst::HandleGet(r, h) => {
                let hv = self.get(regs, *h)?.as_int()? as usize;
                let v = self.cells.get(hv).unwrap_or(SVal::Unit);
                self.set(regs, *r, v)
            }
            Inst::StrLenBytes(r, a) => {
                let v = self.get(regs, *a)?.clone();
                let n = match v { SVal::Str(s) => s.len() as i64, _ => 0 };
                self.set(regs, *r, SVal::Int(n))
            }
            Inst::TyOf(r, a) => {
                let v = self.get(regs, *a)?.clone();
                let v = match v { SVal::Cell(i) => self.cells.get(i).unwrap_or(SVal::Unit), o => o };
                let tag = match v { SVal::Int(_) => 0, SVal::Bool(_) => 1, SVal::Arr { .. } | SVal::List(_) | SVal::Tuple(_) | SVal::Vec(_) => 2, _ => 3 };
                self.set(regs, *r, SVal::Int(tag))
            }
            Inst::StrCharCount(r, a) => {
                let v = self.get(regs, *a)?.clone();
                let n = match v { SVal::Str(s) => s.chars().count() as i64, _ => 0 };
                self.set(regs, *r, SVal::Int(n))
            }
            Inst::VecOp(r, op, args) => {
                use crate::VecOp::*;
                // vectors live in the cell arena as SVal::Vec (mutable, by identity)
                let out = match op {
                    New => { SVal::Cell(self.cells.push(SVal::Vec(alloc::vec::Vec::new()))) }
                    Push => {
                        let h = self.get(regs, args[0])?.clone();
                        let v = self.get(regs, args[1])?.as_int()?;
                        if let SVal::Cell(i) = h {
                            self.cells.update(i, |slot| { if let SVal::Vec(vs) = slot { vs.push(v); } });
                        }
                        h
                    }
                    Len => {
                        let h = self.get(regs, args[0])?.clone();
                        let n = match &h {
                            SVal::Str(s) => s.chars().count() as i64,
                            SVal::List(v) => v.len() as i64,
                            SVal::Dict(d) => d.len() as i64,
                            SVal::Cell(i) => match self.cells.get(*i) {
                                Some(SVal::Vec(vs)) => vs.len() as i64,
                                Some(SVal::List(vs)) => vs.len() as i64,
                                Some(SVal::Dict(d)) => d.len() as i64,
                                Some(SVal::Str(s)) => s.chars().count() as i64,
                                _ => 0,
                            },
                            _ => 0,
                        };
                        SVal::Int(n)
                    }
                    Get => {
                        let h = self.get(regs, args[0])?.clone();
                        let i = self.get(regs, args[1])?.as_int()?;
                        let v = if let SVal::Cell(c) = h { match self.cells.get(c) { Some(SVal::Vec(vs)) => vs.get(i as usize).copied().unwrap_or(0), _ => 0 } } else { 0 };
                        SVal::Int(v)
                    }
                    Set => {
                        let h = self.get(regs, args[0])?.clone();
                        let i = self.get(regs, args[1])?.as_int()?;
                        let v = self.get(regs, args[2])?.as_int()?;
                        if let SVal::Cell(c) = h {
                            self.cells.update(c, |slot| { if let SVal::Vec(vs) = slot { if (i as usize) < vs.len() { vs[i as usize] = v; } } });
                        }
                        SVal::Unit
                    }
                };
                self.set(regs, *r, out)
            }
            Inst::Force(r, t) => {
                let tv = self.get(regs, *t)?.clone();
                match tv {
                    SVal::Thunk(fi, caps) => {
                        let out = self.call(prog, fi, &caps)?;
                        self.set(regs, *r, out)
                    }
                    other => self.set(regs, *r, other),
                }
            }
            Inst::AggSet(r, agg, idx, val) => {
                let a = self.get(regs, *agg)?.clone();
                let i = self.get(regs, *idx)?.as_int()?;
                let v = self.get(regs, *val)?.clone();
                let out = match a {
                    SVal::Agg(mut items) => {
                        if i >= 0 && (i as usize) < items.len() { items[i as usize] = v; }
                        SVal::Agg(items)
                    }
                    _ => return Err(SsaError::Type("index-store into non-aggregate".into())),
                };
                self.set(regs, *r, out)
            }
        }
    }

    /// Interpreter for `Inst::CollOp` (split from `exec_inst` for readability).
    fn exec_collop(&mut self, regs: &mut [SVal], r: u32, op: &CollOp, args: &[u32]) -> Result<(), SsaError> {
        use crate::CollOp::*;
        // Lists/dicts are cell-backed (identity) so in-place set is observable.
        let out = match op {
                    NewList => {
                        let mut v = alloc::vec::Vec::with_capacity(args.len());
                        for a in args { v.push(self.get(regs, *a)?.clone()); }
                        SVal::Cell(self.cells.push(SVal::List(v)))
                    }
                    Concat => {
                        let resolve = |this: &Self, v: &SVal| -> SVal { match v { SVal::Cell(i) => this.cells.get(*i).unwrap_or(SVal::Unit), o => o.clone() } };
                        let av = self.get(regs, args[0])?.clone();
                        let bv = self.get(regs, args[1])?.clone();
                        let a = resolve(self, &av); let b = resolve(self, &bv);
                        let mut v: alloc::vec::Vec<SVal> = match a { SVal::List(l) | SVal::Tuple(l) => l, _ => alloc::vec::Vec::new() };
                        match b { SVal::List(l) | SVal::Tuple(l) => v.extend(l), SVal::Unit => {}, other => v.push(other) }
                        SVal::Cell(self.cells.push(SVal::List(v)))
                    }
                    NewDict => {
                        let mut d: alloc::vec::Vec<(SVal, SVal)> = alloc::vec::Vec::new();
                        let mut i = 0;
                        while i + 1 < args.len() {
                            let k = self.get(regs, args[i])?.clone();
                            let v = self.get(regs, args[i + 1])?.clone();
                            match d.iter_mut().find(|(kk, _)| *kk == k) { Some(slot) => slot.1 = v, None => d.push((k, v)) }
                            i += 2;
                        }
                        SVal::Cell(self.cells.push(SVal::Dict(d)))
                    }
                    ListGet => {
                        let cv = self.get(regs, args[0])?.clone();
                        let kv = self.get(regs, args[1])?.clone();
                        let coll = match cv { SVal::Cell(i) => self.cells.get(i).unwrap_or(SVal::Unit), o => o };
                        match coll {
                            SVal::List(v) | SVal::Tuple(v) => {
                                let idx = match kv { SVal::Int(i) => i, _ => -1 };
                                if idx >= 0 { v.get(idx as usize).cloned().unwrap_or(SVal::Unit) } else { SVal::Unit }
                            }
                            SVal::Dict(d) => d.iter().find(|(kk, _)| *kk == kv).map(|(_, v)| v.clone()).unwrap_or(SVal::Unit),
                            // String receiver: index -> one-character string (matches `.chars()`).
                            SVal::Str(st) => match kv { SVal::Int(i) if i >= 0 => st.chars().nth(i as usize).map(|c| SVal::Str(c.to_string())).unwrap_or(SVal::Unit), _ => SVal::Unit },
                            // Numeric array (`ArrOp::Zeros` / field-backed arrays): element as Int.
                            SVal::Arr { data, .. } => match kv { SVal::Int(i) if i >= 0 => data.get(i as usize).copied().map(SVal::Int).unwrap_or(SVal::Unit), _ => SVal::Unit },
                            _ => SVal::Unit,
                        }
                    }
                    DictGet => {
                        let cv = self.get(regs, args[0])?.clone();
                        let k = self.get(regs, args[1])?.clone();
                        let coll = match cv { SVal::Cell(i) => self.cells.get(i).unwrap_or(SVal::Unit), o => o };
                        match coll {
                            SVal::Dict(d) => d.iter().find(|(kk, _)| *kk == k).map(|(_, v)| v.clone()).unwrap_or(SVal::Unit),
                            SVal::List(l) => match k { SVal::Int(i) => { let i = i as usize; l.get(i).cloned().unwrap_or(SVal::Unit) } _ => SVal::Unit },
                            SVal::Str(s) => match k { SVal::Int(i) => { let i = i as usize; s.chars().nth(i).map(|c| SVal::Str(c.to_string())).unwrap_or(SVal::Unit) } _ => SVal::Unit },
                            _ => SVal::Unit,
                        }
                    }
                    DictSet | ListSet => {
                        let cv = self.get(regs, args[0])?.clone();
                        let k = self.get(regs, args[1])?.clone();
                        let v = self.get(regs, args[2])?.clone();
                        if let SVal::Cell(i) = cv {
                            self.cells.update(i, |slot| {
                                match slot {
                                    SVal::Dict(d) => match d.iter_mut().find(|(kk, _)| *kk == k) { Some(s) => s.1 = v, None => d.push((k, v)) },
                                    SVal::List(l) => { if let SVal::Int(idx) = k { let idx = idx as usize; if idx < l.len() { l[idx] = v; } else { l.push(v); } } }
                                    SVal::Arr { data, .. } => { if let (SVal::Int(idx), SVal::Int(x)) = (k, v) { let idx = idx as usize; if idx < data.len() { data[idx] = x; } else { data.resize(idx + 1, 0); data[idx] = x; } } }
                                    _ => {}
                                }
                            });
                        }
                        cv
                    }
                    DictRemove => {
                        let cv = self.get(regs, args[0])?.clone();
                        let k = self.get(regs, args[1])?.clone();
                        if let SVal::Cell(i) = &cv {
                            self.cells.update(*i, |slot| { if let SVal::Dict(d) = slot {
                                if let Some(pos) = d.iter().position(|(kk, _)| cmp_vals(kk, &k) == core::cmp::Ordering::Equal) { d.remove(pos); }
                            } });
                        }
                        cv
                    }
                    Len => {
                        let cv = self.get(regs, args[0])?.clone();
                        // Hosted Map/Set handles: size is the entry count.
                        if let Some(i) = Self::host_idx(&cv) {
                            if let Some(HostObj::HashMap(d)) = self.host_objs.get(i) {
                                return self.set(regs, r, SVal::Int(d.len() as i64));
                            }
                        }
                        let coll = match cv { SVal::Cell(i) => self.cells.get(i).unwrap_or(SVal::Unit), o => o };
                        let n = match coll { SVal::List(v) | SVal::Tuple(v) => v.len(), SVal::Dict(d) => d.len(), SVal::Str(s) => s.chars().count(), SVal::Vec(v) => v.len(), _ => 0 };
                        SVal::Int(n as i64)
                    }
                    Slice => {
                        let cv = self.get(regs, args[0])?.clone();
                        let start = self.get(regs, args[1])?.as_int()?;
                        let end = self.get(regs, args[2])?.as_int()?;
                        let coll = match cv { SVal::Cell(i) => self.cells.get(i).unwrap_or(SVal::Unit), o => o };
                        match coll {
                            SVal::List(v) => {
                                let n = v.len() as i64;
                                let (mut s0, mut e0) = (start, end);
                                if s0 < 0 { s0 += n; } if e0 < 0 { e0 += n; }
                                let s0 = s0.max(0) as usize;
                                let e0 = e0.clamp(0, n) as usize;
                                let sub = if s0 <= e0 { v[s0.min(v.len())..e0.min(v.len())].to_vec() } else { alloc::vec::Vec::new() };
                                SVal::Cell(self.cells.push(SVal::List(sub)))
                            }
                            SVal::Str(st) => {
                                let chars: alloc::vec::Vec<char> = st.chars().collect();
                                let n = chars.len() as i64;
                                let (mut s0, mut e0) = (start, end);
                                if s0 < 0 { s0 += n; } if e0 < 0 { e0 += n; }
                                let s0 = s0.max(0) as usize;
                                let e0 = e0.clamp(0, n) as usize;
                                let sub: String = if s0 <= e0 { chars[s0.min(chars.len())..e0.min(chars.len())].iter().collect() } else { String::new() };
                                SVal::Str(sub)
                            }
                            _ => SVal::Unit,
                        }
                    }
                    DictGetOr => {
                        let cv = self.get(regs, args[0])?.clone();
                        let k = self.get(regs, args[1])?.clone();
                        let dflt = self.get(regs, args[2])?.clone();
                        let coll = match cv { SVal::Cell(i) => self.cells.get(i).unwrap_or(SVal::Unit), o => o };
                        match coll {
                            SVal::Dict(d) => d.iter().find(|(kk, _)| *kk == k).map(|(_, v)| v.clone()).unwrap_or(dflt),
                            SVal::List(v) => match k { SVal::Int(i) if i >= 0 => v.get(i as usize).cloned().unwrap_or(dflt), _ => dflt },
                            _ => dflt,
                        }
                    }
        };
        self.set(regs, r, out)
    }

    fn bigint_at(&self, handle: i64) -> Option<&crate::bigint::BigInt> {
        if handle < -1000000 { self.bigints.get((-1000001 - handle) as usize) } else { None }
    }
    fn ival_obj_get(&self, o: &SVal, name: &str) -> SVal {
        if let SVal::Obj(i) = o {
            if let Some(m) = self.objs.get(*i) {
                if let Some((_, v)) = m.iter().find(|(k, _)| k == name) { return v.clone(); }
            }
        }
        SVal::Unit
    }
    fn ival_obj_set(&mut self, o: &SVal, name: &str, val: SVal) {
        if let SVal::Obj(i) = o {
            self.objs.update(*i, |m| {
                match m.iter_mut().find(|(k, _)| k == name) { Some(s) => s.1 = val, None => m.push((String::from(name), val)) }
            });
        }
    }
    fn ival_new_obj(&mut self, fields: alloc::vec::Vec<(&str, SVal)>) -> SVal {
        let init: alloc::vec::Vec<(String, SVal)> = fields.into_iter().map(|(k, v)| (String::from(k), v)).collect();
        let oi = self.objs.push(init);
        self.obj_live.push(true);
        self.obj_rc.push(1);
        self.obj_old.push(false);
        self.obj_roots.push(true);
        SVal::Obj(oi)
    }
    fn ival_obj_has(&self, o: &SVal, name: &str) -> bool {
        if let SVal::Obj(i) = o {
            if let Some(m) = self.objs.get(*i) { return m.iter().any(|(k, _)| k == name); }
        }
        false
    }
    fn ival_http_perform(&mut self, prog: &Program, req_obj: &SVal) -> Result<SVal, SsaError> {
        let method = match self.ival_obj_get(req_obj, "__method") { SVal::Str(s) => s, _ => String::from("GET") };
        let uri = self.ival_obj_get(req_obj, "__uri");
        let mut scheme = String::from("http");
        let (host, port, path) = match &uri {
            SVal::List(xs) => {
                if let Some(SVal::Str(sh)) = xs.first() { scheme = sh.clone(); }
                let h = match xs.get(1) { Some(SVal::Str(s)) if !s.is_empty() => s.clone(), _ => String::from("127.0.0.1") };
                let p = xs.get(2).and_then(|v| v.as_int().ok()).unwrap_or(if scheme == "https" { 443 } else { 80 });
                let mut path = match xs.get(3) { Some(SVal::Str(s)) => s.clone(), _ => String::from("/") };
                if let Some(SVal::Dict(qp)) = xs.get(4) {
                    if !qp.is_empty() {
                        let mut parts: alloc::vec::Vec<String> = Vec::new();
                        for (k, v) in qp { parts.push(alloc::format!("{}={}", k.show(), v.show())); }
                        path.push('?');
                        path.push_str(&parts.join("&"));
                    }
                }
                (h, p, path)
            }
            _ => (String::from("127.0.0.1"), 80, String::from("/")),
        };
        let (status, headers, body) = if scheme == "https" {
            // Live TLS request via the host curl client (trust roots from SSL_CERT_FILE/system).
            let body = match self.ival_obj_get(req_obj, "__body") {
                SVal::Str(s) if !s.is_empty() => s.into_bytes(),
                _ => Vec::new(),
            };
            let url = alloc::format!("https://{}:{}{}", host, port, path);
            let raw = crate::httplib::https_fetch(&method, &url, &[], &body).unwrap_or_default();
            match crate::httplib::parse_response(&raw) { Some(r) => r, None => (0, Vec::new(), Vec::new()) }
        } else {
            let mut stream = match crate::httplib::connect(&host, port) { Some(s) => s, None => {
                return Ok(SVal::List(alloc::vec![SVal::Int(0), SVal::List(Vec::new()), SVal::Str(String::new())]));
            } };
            let head = crate::httplib::request_head(&method, &path, &host, port);
            crate::httplib::send_all(&mut stream, head.as_bytes());
            let _ = self.ival_serve_once(prog, port)?;
            let (status, headers, body) = match crate::httplib::read_response(&mut stream) {
                Some(r) => r, None => (0, Vec::new(), Vec::new()) };
            crate::httplib::close(&mut stream);
            (status, headers, body)
        };
        let hdrs: alloc::vec::Vec<SVal> = headers.iter().map(|(k, v)| SVal::List(alloc::vec![SVal::Str(k.clone()), SVal::Str(v.clone())])).collect();
        let body_s = String::from_utf8_lossy(&body).into_owned();
        Ok(SVal::List(alloc::vec![SVal::Int(status), SVal::List(hdrs), SVal::Str(body_s)]))
    }
    /// Accept one pending connection on each registered raw `ServerSocket` listener, wrap the
    /// accepted stream as a server-side socket object and invoke its listen handler with the
    /// connection. Non-blocking-ish: only accepts if a connection is already queued (short
    /// timeout).
    fn ival_pump_sockets(&mut self, prog: &Program) -> Result<(), SsaError> {
        let n = self.http_listeners.len();
        for sid in 0..n {
            let Some(l) = self.http_listeners[sid].as_ref() else { continue };
            let accepted = {
                #[cfg(not(target_arch = "wasm32"))]
                { let _ = l; crate::httplib::accept(l) }
                #[cfg(target_arch = "wasm32")]
                { let _ = l; None }
            };
            let Some(st) = accepted else { continue };
            self.http_streams.push(Some(st));
            let cid = (self.http_streams.len() - 1) as i64;
            let handler = self.http_handler_for_sid.get(&(sid as i64)).cloned().unwrap_or(SVal::Unit);
            let srv_obj = self.ival_new_obj(alloc::vec![("__sock_id", SVal::Int(cid)), ("__listener", SVal::Unit), ("__closed", SVal::Int(0))]);
            self.http_sock_objs.insert(cid, srv_obj.clone());
            if !matches!(handler, SVal::Unit | SVal::Int(0)) {
                let _ = self.jvm_call_closure(prog, &handler, &[srv_obj])?;
            }
        }
        Ok(())
    }
    /// Deliver any pending bytes on registered raw sockets to their listen callbacks.
    fn ival_pump_socket_reads(&mut self, prog: &Program) -> Result<(), SsaError> {
        let ids: alloc::vec::Vec<i64> = self.http_sock_objs.keys().copied().collect();
        for cid in ids {
            let Some(obj) = self.http_sock_objs.get(&cid).cloned() else { continue };
            let cb = self.ival_obj_get(&obj, "__listener");
            if matches!(cb, SVal::Unit | SVal::Int(0)) { continue; }
            if self.ival_obj_get(&obj, "__closed").as_int().unwrap_or(0) == 1 { continue; }
            let data = {
                let Some(slot) = self.http_streams.get_mut(cid as usize) else { continue };
                match slot.as_mut() { Some(st) => crate::httplib::read_available(st, 60), None => continue }
            };
            if !data.is_empty() {
                let bytes: alloc::vec::Vec<SVal> = data.iter().map(|b| SVal::Int(*b as i64)).collect();
                let _ = self.jvm_call_closure(prog, &cb, &[SVal::List(bytes)])?;
            }
        }
        Ok(())
    }
    fn listener_port(&self, l: &crate::httplib::Listener) -> i64 {
        #[cfg(not(target_arch = "wasm32"))]
        { l.0.local_addr().ok().map(|a| a.port() as i64).unwrap_or(0) }
        #[cfg(target_arch = "wasm32")]
        { let _ = l; 0 }
    }
    /// Handle one loopback HTTP request on the listener bound to `port`: accept a connection,
    /// build the request object, invoke the handler closure, return the accepted stream index.
    fn ival_serve_once(&mut self, prog: &Program, port: i64) -> Result<Option<usize>, SsaError> {
        let sid = match self.http_listeners.iter().position(|l| l.is_some() && self.listener_port(l.as_ref().unwrap()) == port) {
            Some(i) => i,
            None => return Ok(None),
        };
        let handler = self.http_handler_for_sid.get(&(sid as i64)).cloned().unwrap_or(SVal::Unit);
        let mut stream = {
            let l = self.http_listeners[sid].as_ref().unwrap();
            crate::httplib::accept(l)
        }.ok_or_else(|| SsaError::Msg(String::from("http accept failed")))?;
        let (method, target, headers, body) = crate::httplib::read_request(&mut stream).ok_or_else(|| SsaError::Msg(String::from("http read failed")))?;
        let (path, query) = match target.find('?') { Some(i) => (target[..i].to_string(), target[i + 1..].to_string()), None => (target.clone(), String::new()) };
        let mut qp: alloc::vec::Vec<(SVal, SVal)> = Vec::new();
        for part in query.split('&') {
            if part.is_empty() { continue; }
            match part.split_once('=') {
                Some((k, v)) => qp.push((SVal::Str(k.to_string()), SVal::Str(v.to_string()))),
                None => qp.push((SVal::Str(part.to_string()), SVal::Str(String::new()))),
            }
        }
        let uri_obj = self.ival_new_obj(alloc::vec![
            ("scheme", SVal::Str(String::from("http"))),
            ("host", SVal::Str(String::from("127.0.0.1"))),
            ("port", SVal::Int(port)),
            ("path", SVal::Str(path)),
            ("queryParameters", SVal::Dict(qp)),
        ]);
        self.http_streams.push(Some(stream));
        let cid = (self.http_streams.len() - 1) as i64;
        let resp_obj = self.ival_new_obj(alloc::vec![
            ("__cid", SVal::Int(cid)),
            ("statusCode", SVal::Int(200)),
            ("body", SVal::Str(String::new())),
            ("__closed", SVal::Int(0)),
        ]);
        let hdrs: alloc::vec::Vec<SVal> = headers.iter().map(|(k, v)| SVal::List(alloc::vec![SVal::Str(k.clone()), SVal::Str(v.clone())])).collect();
        let req_obj = self.ival_new_obj(alloc::vec![
            ("method", SVal::Str(method)),
            ("uri", uri_obj),
            ("response", resp_obj.clone()),
            ("headers", SVal::List(hdrs)),
            ("body", SVal::Str(String::from_utf8_lossy(&body).into_owned())),
        ]);
        if !matches!(handler, SVal::Unit | SVal::Int(0)) {
            let _ = self.jvm_call_closure(prog, &handler, &[req_obj])?;
        }
        // Auto-flush the response if the handler did not close it explicitly.
        let closed = self.ival_obj_get(&resp_obj, "__closed").as_int().unwrap_or(0);
        if closed == 0 {
            let status = self.ival_obj_get(&resp_obj, "statusCode").as_int().unwrap_or(200);
            let body_s = match self.ival_obj_get(&resp_obj, "body") { SVal::Str(s) => s, other => other.show() };
            if cid >= 0 && (cid as usize) < self.http_streams.len() {
                if let Some(st) = self.http_streams[cid as usize].as_mut() {
                    let bytes = crate::httplib::response_bytes(status, &body_s);
                    crate::httplib::send_all(st, &bytes);
                    crate::httplib::close(st);
                }
            }
            self.ival_obj_set(&resp_obj, "__closed", SVal::Int(1));
        }
        Ok(Some(cid as usize))
    }
    fn exec_http_builtin(&mut self, prog: &Program, b: &easy_lang_ir::B, vals: &[SVal]) -> Result<SVal, SsaError> {
        use easy_lang_ir::B::*;
        match b {
            IoFfiCallGeneric => {
                let addr = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0) as usize;
                let sig_s = match vals.get(1) { Some(SVal::Str(s)) => s.clone(), Some(v) => self.val_to_string(v), None => String::new() };
                let raw_args = vals.get(2).map(|v| self.deep_resolve(v)).unwrap_or(SVal::Unit);
                let list: Vec<SVal> = match raw_args { SVal::List(xs) => xs, other => alloc::vec![other] };
                let sig = match crate::ffilib::FfiSig::parse(&sig_s) { Some(s) => s, None => return Ok(SVal::Int(0)) };
                let mut fargs: Vec<crate::ffilib::FfiArg> = Vec::new();
                for (i, t) in sig.params.iter().enumerate() {
                    let v = list.get(i).cloned().unwrap_or(SVal::Int(0));
                    let v = self.deep_resolve(&v);
                    if t.is_float() {
                        let f = match v { SVal::Float(f) => f, SVal::Int(i) => i as f64, _ => 0.0 };
                        fargs.push(crate::ffilib::FfiArg::Float(f));
                    } else {
                        let iv = match v { SVal::Int(i) => i, SVal::Bool(b) => if b { 1 } else { 0 }, SVal::Float(f) => f as i64, _ => 0 };
                        fargs.push(crate::ffilib::FfiArg::Int(iv));
                    }
                }
                // Install the callback context so native closures can re-enter the interpreter.
                unsafe { FFI_CB = Some((self as *mut Interp, prog as *const Program)); }
                crate::ffilib::set_trampoline(Some(ffi_cb_trampoline));
                let res = crate::ffilib::call(addr, &sig, &fargs);
                unsafe { FFI_CB = None; }
                crate::ffilib::set_trampoline(None);
                Ok(match res {
                    Some(crate::ffilib::FfiRet::Int(i)) => SVal::Int(i),
                    Some(crate::ffilib::FfiRet::Float(f)) => SVal::Float(f),
                    _ => SVal::Int(0),
                })
            }
            IoFfiClosure => {
                let sig_s = match vals.first() { Some(SVal::Str(s)) => s.clone(), Some(v) => self.val_to_string(v), None => String::new() };
                let clo = vals.get(1).cloned().unwrap_or(SVal::Unit);
                let sig = match crate::ffilib::FfiSig::parse(&sig_s) { Some(s) => s, None => return Ok(SVal::Int(0)) };
                self.ffi_closures.push(Some(clo));
                let handle = self.ffi_closures.len() - 1;
                let code = crate::ffilib::closure_new(&sig, handle).unwrap_or(0);
                self.ffi_closure_codes.push(code);
                Ok(SVal::Int(code as i64))
            }
            IoFfiClosureClose => {
                let code = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0) as usize;
                if let Some(pos) = self.ffi_closure_codes.iter().position(|c| *c == code) {
                    if pos < self.ffi_closures.len() { self.ffi_closures[pos] = None; }
                }
                Ok(SVal::Int(0))
            }
            KtThreadSpawn => {
                // `(closure, start_flag, name) -> handle` (handle = slot index + 1).
                let clo = vals.first().cloned().unwrap_or(SVal::Unit);
                let start = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(1) != 0;
                let name = match vals.get(2) { Some(SVal::Str(s)) if !s.is_empty() => s.clone(), _ => String::new() };
                let (fi, caps) = match clo {
                    SVal::Clo(fi, caps) => (fi, caps),
                    SVal::Thunk(fi, caps) => (fi, caps),
                    _ => return Ok(SVal::Int(0)),
                };
                if self.worker_prog.is_none() { self.worker_prog = Some(alloc::sync::Arc::new(prog.clone())); }
                let pr = self.worker_prog.clone().unwrap();
                let idx = crate::kt_threads::spawn(self, pr, fi, caps, name, start);
                Ok(SVal::Int(idx as i64 + 1))
            }
            KtDispatch => {
                // `(closure) -> handle`: run the closure on the bounded worker thread pool
                // sharing the identity heaps (Kotlin Dispatchers.Default/IO coroutine dispatch),
                // reusing host threads instead of spawning one per coroutine.
                let clo = vals.first().cloned().unwrap_or(SVal::Unit);
                let (fi, caps) = match clo {
                    SVal::Clo(fi, caps) => (fi, caps),
                    SVal::Thunk(fi, caps) => (fi, caps),
                    _ => return Ok(SVal::Int(0)),
                };
                if self.worker_prog.is_none() { self.worker_prog = Some(alloc::sync::Arc::new(prog.clone())); }
                let pr = self.worker_prog.clone().unwrap();
                let idx = crate::kt_threads::spawn_dispatch(self, pr, fi, caps);
                Ok(SVal::Int(idx as i64 + 1))
            }
            KtSleep => {
                let ms = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0);
                crate::arena::sleep_ms(ms);
                Ok(SVal::Int(0))
            }
            KtScheduleDelayed => {
                // `(ms, closure) -> 0`: run `closure` on the shared work-stealing pool after `ms`
                // (a timer OS thread waits out the delay, then submits a pool job that runs the
                // closure on whichever worker is free).
                let ms = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0).max(0);
                let clo = vals.get(1).cloned().unwrap_or(SVal::Unit);
                let (fi, caps) = match clo {
                    SVal::Clo(fi, caps) => (fi, caps),
                    SVal::Thunk(fi, caps) => (fi, caps),
                    SVal::Str(name2) => match prog.funcs.iter().position(|g| g.name == name2) {
                        Some(i) => (i as u16, Vec::new()),
                        None => return Ok(SVal::Int(0)),
                    },
                    _ => return Ok(SVal::Int(0)),
                };
                if self.worker_prog.is_none() { self.worker_prog = Some(alloc::sync::Arc::new(prog.clone())); }
                let pr = self.worker_prog.clone().unwrap();
                let mut it = crate::Interp::new_worker(self, pr.clone(), String::from("DefaultDispatcher-worker-1"), 200_000_000);
                it.cur_prog = Some(&*pr as *const crate::Program);
                let job: crate::kt_threads::PoolJob = alloc::boxed::Box::new(move || {
                    let _ = it.call_entry(&pr, fi, &caps);
                    if !it.output.is_empty() {
                        if let Some(q) = &it.shared_out {
                            for l in core::mem::take(&mut it.output) { q.push(l); }
                        }
                    }
                });
                #[cfg(not(target_arch = "wasm32"))]
                {
                    crate::kt_threads::spawn_delay_timer(ms, job);
                }
                #[cfg(target_arch = "wasm32")]
                { let _ = (ms, job); }
                Ok(SVal::Int(0))
            }
            KtActiveWorkers => {
                let mut n = 0i64;
                self.kt_threads.read(|v| {
                    for s in v.iter().flatten() {
                        if s.started && s.alive.load(core::sync::atomic::Ordering::SeqCst) { n += 1; }
                    }
                });
                Ok(SVal::Int(n))
            }
            KtThreadJoin => {
                let h = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0);
                if h > 0 { crate::kt_threads::join(self, (h - 1) as usize); }
                Ok(SVal::Int(0))
            }
            KtThreadIsAlive => {
                let h = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0);
                if h <= 0 { return Ok(SVal::Bool(false)); }
                Ok(SVal::Bool(crate::kt_threads::is_alive(self, (h - 1) as usize)))
            }
            KtThreadStart => {
                let h = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0);
                if h > 0 {
                    if let Some(pr) = self.worker_prog.clone() {
                        crate::kt_threads::start_pending(self, pr, (h - 1) as usize);
                    }
                }
                Ok(SVal::Int(0))
            }
            KtMonitorEnter | KtMonitorExit => {
                let lv = vals.first().cloned().unwrap_or(SVal::Unit);
                let key: i64 = match lv {
                    SVal::Cell(i) => (i as i64) + 1,
                    SVal::Int(i) => i,
                    SVal::Obj(i) => -((i as i64) + 1),
                    _ => 0,
                };
                if matches!(b, KtMonitorEnter) { crate::arena::monitor_enter(key); } else { crate::arena::monitor_exit(key); }
                Ok(SVal::Int(0))
            }
            KtThreadName => Ok(SVal::Str(self.thread_name.clone())),
            KtMonitorWait => {
                // `(lock, timeout_ms)`; timeout_ms < 0 waits indefinitely until notified.
                let lv = vals.first().cloned().unwrap_or(SVal::Unit);
                let key: i64 = match lv {
                    SVal::Cell(i) => (i as i64) + 1,
                    SVal::Int(i) => i,
                    SVal::Obj(i) => -((i as i64) + 1),
                    _ => 0,
                };
                let t = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(-1);
                if t < 0 { crate::arena::monitor_wait(key); } else { crate::arena::monitor_wait_timeout(key, t as u64); }
                Ok(SVal::Int(0))
            }
            KtMonitorNotify => {
                let lv = vals.first().cloned().unwrap_or(SVal::Unit);
                let key: i64 = match lv {
                    SVal::Cell(i) => (i as i64) + 1,
                    SVal::Int(i) => i,
                    SVal::Obj(i) => -((i as i64) + 1),
                    _ => 0,
                };
                let all = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0) != 0;
                if all { crate::arena::monitor_notify_all(key); } else { crate::arena::monitor_notify(key); }
                Ok(SVal::Int(0))
            }
            KtAtomicOp => {
                // `(cell, op, a, b) -> value`: linearizable read-modify-write under the cell lock.
                let cv = vals.first().cloned().unwrap_or(SVal::Unit);
                let op = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0);
                let a = vals.get(2).cloned().unwrap_or(SVal::Unit);
                let bb = vals.get(3).cloned().unwrap_or(SVal::Unit);
                let ci = match cv { SVal::Cell(i) => i, _ => return Ok(SVal::Int(0)) };
                let out = self.cells.update(ci, |slot| {
                    let cur = match slot { SVal::List(l) => l.first().cloned().unwrap_or(SVal::Int(0)), _ => SVal::Int(0) };
                    let int_of = |v: &SVal| -> i64 { match v { SVal::Int(i) => *i, SVal::Bool(b) => if *b { 1 } else { 0 }, SVal::Float(f) => *f as i64, _ => 0 } };
                    let set_slot = |slot: &mut SVal, v: SVal| { if let SVal::List(l) = slot { if l.is_empty() { l.push(v); } else { l[0] = v; } } };
                    match op {
                        0 => cur,
                        1 => { set_slot(slot, a.clone()); cur }
                        2 => { let nv = SVal::Int(int_of(&cur) + int_of(&a)); set_slot(slot, nv.clone()); nv }
                        3 => { let nv = SVal::Int(int_of(&cur) + int_of(&a)); set_slot(slot, nv); cur }
                        4 => { let eq = crate::cmp_vals(&cur, &a) == core::cmp::Ordering::Equal; if eq { set_slot(slot, bb.clone()); } SVal::Bool(eq) }
                        5 => { set_slot(slot, a.clone()); cur }
                        _ => cur,
                    }
                }).unwrap_or(SVal::Int(0));
                Ok(out)
            }
            DartFinalizer => {
                let op = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0);
                if op == 10 {
                    // Explicit `gc()` collection step: deterministic trigger for pending finalizers.
                    self.run_gc_finalizers(prog);
                    return Ok(SVal::Int(0));
                }
                let obj = vals.get(1).cloned().unwrap_or(SVal::Unit);
                let key = match &obj { SVal::Obj(i) => *i, _ => return Ok(SVal::Int(0)) };
                match op {
                    0 => {
                        let kind = vals.get(2).and_then(|v| v.as_int().ok()).unwrap_or(0);
                        let cb = vals.get(3).cloned().unwrap_or(SVal::Unit);
                        self.dart_finalizers.insert(key, DartFinalizerState { kind, cb, attached: Vec::new() });
                    }
                    1 => {
                        let value = vals.get(2).cloned().unwrap_or(SVal::Unit);
                        let token = vals.get(3).cloned().unwrap_or(SVal::Unit);
                        let has_det = vals.get(4).and_then(|v| v.as_int().ok()).unwrap_or(0) != 0;
                        let det = if has_det { Some(vals.get(5).cloned().unwrap_or(SVal::Unit)) } else { None };
                        if let Some(st) = self.dart_finalizers.get_mut(&key) {
                            st.attached.push((value, token, det));
                        }
                    }
                    2 => {
                        // `detach(key)`: for `NativeFinalizer` the argument is the `detach:` key
                        // recorded at attach time; for core `Finalizer` it is the attachment token
                        // itself (Dart `Finalizer.detach(Object token)`).
                        let want = vals.get(2).cloned().unwrap_or(SVal::Unit);
                        let want_v = self.deep_resolve(&want);
                        let att = self.dart_finalizers.get(&key).map(|st| st.attached.clone()).unwrap_or_default();
                        let kept: Vec<(SVal, SVal, Option<SVal>)> = att.into_iter().filter(|(val, tok, det)| {
                            if let Some(d) = det {
                                // `NativeFinalizer` attaches record an explicit `detach:` key.
                                d != &want
                            } else {
                                // Core `Finalizer.detach(token)` matches the token; also accept the
                                // attached value itself (lenient against demo call sites).
                                self.deep_resolve(tok) != want_v && self.deep_resolve(val) != want_v
                            }
                        }).collect();
                        if let Some(st) = self.dart_finalizers.get_mut(&key) {
                            st.attached = kept;
                        }
                    }
                    _ => {}
                }
                Ok(SVal::Int(0))
            }
            IoProcSpawn => {
                let r0 = vals.first().map(|v| self.deep_resolve(v)).unwrap_or(SVal::Unit);
                let r1 = vals.get(1).map(|v| self.deep_resolve(v)).unwrap_or(SVal::Unit);
                let exe = match r0 { SVal::Str(s) => s, other => other.show() };
                let args_v: Vec<String> = match r1 {
                    SVal::List(xs) => xs.iter().map(|x| x.show()).collect(),
                    _ => Vec::new(),
                };
                match crate::dartlib::process_spawn(&exe, &args_v) {
                    Ok((p, pid)) => {
                        self.live_procs.push(Some(p));
                        let h = (self.live_procs.len() - 1) as i64;
                        return Ok(SVal::List(alloc::vec![SVal::Int(h), SVal::Int(pid)]));
                    }
                    Err(_) => return Ok(SVal::List(alloc::vec![SVal::Int(-1), SVal::Int(0)])),
                }
            }
            IoProcStdin => {
                let h = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(-1);
                let data = match vals.get(1) { Some(SVal::Str(s)) => s.clone().into_bytes(), Some(other) => other.show().into_bytes(), None => Vec::new() };
                if h >= 0 {
                    if let Some(Some(p)) = self.live_procs.get_mut(h as usize) { p.write_stdin(&data); }
                }
                return Ok(SVal::Int(0));
            }
            IoProcCloseStdin => {
                let h = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(-1);
                if h >= 0 {
                    if let Some(Some(p)) = self.live_procs.get_mut(h as usize) { p.close_stdin(); }
                }
                return Ok(SVal::Int(0));
            }
            IoProcWait => {
                let h = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(-1);
                let res = if h >= 0 {
                    match self.live_procs.get_mut(h as usize).and_then(|p| p.as_mut()) {
                        Some(p) => { let r = p.wait_output(); self.live_procs[h as usize] = None; r }
                        None => (0, String::new(), String::new(), 0),
                    }
                } else { (0, String::new(), String::new(), 0) };
                let (code, out, err, pid) = res;
                return Ok(SVal::List(alloc::vec![SVal::Int(code), SVal::Str(out), SVal::Str(err), SVal::Int(pid)]));
            }
            IoProcKill => {
                let h = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(-1);
                let ok = if h >= 0 {
                    self.live_procs.get_mut(h as usize).and_then(|p| p.as_mut()).map(|p| p.kill()).unwrap_or(false)
                } else { false };
                return Ok(SVal::Int(if ok { 1 } else { 0 }));
            }
            IoHttpBind => {
                let port = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0);
                match crate::httplib::bind(port) {
                    Some((p, l)) => {
                        self.http_listeners.push(Some(l));
                        let sid = (self.http_listeners.len() - 1) as i64;
                        Ok(self.ival_new_obj(alloc::vec![("sid", SVal::Int(sid)), ("port", SVal::Int(p)), ("handler", SVal::Unit)]))
                    }
                    None => Ok(self.ival_new_obj(alloc::vec![("sid", SVal::Int(-1)), ("port", SVal::Int(0)), ("handler", SVal::Unit)])),
                }
            }
            IoHttpClose => {
                let srv = vals.first().cloned().unwrap_or(SVal::Unit);
                let sid = self.ival_obj_get(&srv, "sid").as_int().unwrap_or(-1);
                if sid >= 0 && (sid as usize) < self.http_listeners.len() { self.http_listeners[sid as usize] = None; }
                self.http_handler_for_sid.remove(&sid);
                Ok(SVal::Int(0))
            }
            IoHttpConnWrite => {
                let resp = vals.first().cloned().unwrap_or(SVal::Unit);
                let data = match vals.get(1) { Some(SVal::Str(s)) => s.clone(), Some(v) => v.show(), None => String::new() };
                let cur = match self.ival_obj_get(&resp, "body") { SVal::Str(s) => s, _ => String::new() };
                self.ival_obj_set(&resp, "body", SVal::Str(alloc::format!("{}{}", cur, data)));
                Ok(SVal::Int(0))
            }
            IoHttpConnStatus => {
                let resp = vals.first().cloned().unwrap_or(SVal::Unit);
                let code = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(200);
                self.ival_obj_set(&resp, "statusCode", SVal::Int(code));
                Ok(SVal::Int(0))
            }
            IoHttpConnClose => {
                let obj = vals.first().cloned().unwrap_or(SVal::Unit);
                if self.ival_obj_has(&obj, "__is_http_req") {
                    return self.ival_http_perform(prog, &obj);
                }
                if self.ival_obj_has(&obj, "__cid") {
                    if self.ival_obj_get(&obj, "__closed").as_int().unwrap_or(0) == 1 { return Ok(SVal::Int(0)); }
                    let cid = self.ival_obj_get(&obj, "__cid").as_int().unwrap_or(-1);
                    let status = self.ival_obj_get(&obj, "statusCode").as_int().unwrap_or(200);
                    let body = match self.ival_obj_get(&obj, "body") { SVal::Str(s) => s, other => other.show() };
                    if cid >= 0 && (cid as usize) < self.http_streams.len() {
                        if let Some(st) = self.http_streams[cid as usize].as_mut() {
                            let bytes = crate::httplib::response_bytes(status, &body);
                            crate::httplib::send_all(st, &bytes);
                            crate::httplib::close(st);
                        }
                    }
                    self.ival_obj_set(&obj, "__closed", SVal::Int(1));
                    return Ok(SVal::Int(0));
                }
                if self.ival_obj_has(&obj, "sid") {
                    let sid = self.ival_obj_get(&obj, "sid").as_int().unwrap_or(-1);
                    if sid >= 0 && (sid as usize) < self.http_listeners.len() { self.http_listeners[sid as usize] = None; }
                    self.http_handler_for_sid.remove(&sid);
                    return Ok(SVal::Int(0));
                }
                Ok(SVal::Int(0))
            }
            IoHttpClientClose => { Ok(SVal::Int(0)) }
            IoServerSocketBind => {
                let port = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0);
                match crate::httplib::bind(port) {
                    Some((p, l)) => {
                        self.http_listeners.push(Some(l));
                        let sid = (self.http_listeners.len() - 1) as i64;
                        Ok(SVal::List(alloc::vec![SVal::Int(sid), SVal::Int(p)]))
                    }
                    None => Ok(SVal::List(alloc::vec![SVal::Int(-1), SVal::Int(0)])),
                }
            }
            IoServerSocketListen => {
                let srv = vals.first().cloned().unwrap_or(SVal::Unit);
                let handler = vals.get(1).cloned().unwrap_or(SVal::Unit);
                let sid = self.ival_obj_get(&srv, "sid").as_int().unwrap_or(-1);
                self.ival_obj_set(&srv, "handler", handler.clone());
                self.http_handler_for_sid.insert(sid, handler);
                Ok(SVal::Int(0))
            }
            IoServerSocketClose => {
                let srv = vals.first().cloned().unwrap_or(SVal::Unit);
                let sid = self.ival_obj_get(&srv, "sid").as_int().unwrap_or(-1);
                if sid >= 0 && (sid as usize) < self.http_listeners.len() { self.http_listeners[sid as usize] = None; }
                self.http_handler_for_sid.remove(&sid);
                Ok(SVal::Int(0))
            }
            IoSocketConnect => {
                let host = match vals.first() { Some(SVal::Str(s)) => s.clone(), _ => String::from("127.0.0.1") };
                let port = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0);
                match crate::httplib::connect(&host, port) {
                    Some(st) => {
                        self.http_streams.push(Some(st));
                        let cid = (self.http_streams.len() - 1) as i64;
                        let obj = self.ival_new_obj(alloc::vec![("__sock_id", SVal::Int(cid)), ("__listener", SVal::Unit), ("__closed", SVal::Int(0))]);
                        self.http_sock_objs.insert(cid, obj.clone());
                        Ok(obj)
                    }
                    None => Ok(self.ival_new_obj(alloc::vec![("__sock_id", SVal::Int(-1)), ("__listener", SVal::Unit), ("__closed", SVal::Int(1))])),
                }
            }
            IoSocketListen => {
                let sock = vals.first().cloned().unwrap_or(SVal::Unit);
                let cb = vals.get(1).cloned().unwrap_or(SVal::Unit);
                // A ServerSocket object carries `sid`/`port`: register its connection handler.
                if self.ival_obj_has(&sock, "sid") {
                    let sid = self.ival_obj_get(&sock, "sid").as_int().unwrap_or(-1);
                    self.ival_obj_set(&sock, "handler", cb.clone());
                    self.http_handler_for_sid.insert(sid, cb);
                    return Ok(SVal::Int(0));
                }
                self.ival_obj_set(&sock, "__listener", cb);
                let cid = self.ival_obj_get(&sock, "__sock_id").as_int().unwrap_or(-1);
                if cid >= 0 { self.http_sock_objs.insert(cid, sock.clone()); }
                self.ival_pump_socket_reads(prog)?;
                Ok(SVal::Int(0))
            }
            IoSocketWrite => {
                let sock = vals.first().cloned().unwrap_or(SVal::Unit);
                let data = vals.get(1).cloned().unwrap_or(SVal::Unit);
                let bytes = crate::dartlib::bytes_of(&data);
                let cid = self.ival_obj_get(&sock, "__sock_id").as_int().unwrap_or(-1);
                if cid >= 0 && (cid as usize) < self.http_streams.len() {
                    if let Some(st) = self.http_streams[cid as usize].as_mut() {
                        crate::httplib::send_all(st, &bytes);
                    }
                }
                // Pump a pending loopback ServerSocket accept + handler (server side), which may
                // write back a response before the client reads.
                self.ival_pump_sockets(prog)?;
                self.ival_pump_socket_reads(prog)?;
                Ok(SVal::Int(0))
            }
            IoSocketClose => {
                let sock = vals.first().cloned().unwrap_or(SVal::Unit);
                let cid = self.ival_obj_get(&sock, "__sock_id").as_int().unwrap_or(-1);
                if cid >= 0 && (cid as usize) < self.http_streams.len() {
                    if let Some(st) = self.http_streams[cid as usize].as_mut() { crate::httplib::close(st); }
                }
                self.ival_obj_set(&sock, "__closed", SVal::Int(1));
                Ok(SVal::Int(0))
            }
            IoHttpListen => {
                let srv = vals.first().cloned().unwrap_or(SVal::Unit);
                let sid = self.ival_obj_get(&srv, "sid").as_int().unwrap_or(-1);
                let handler = vals.get(1).cloned().unwrap_or(SVal::Unit);
                self.ival_obj_set(&srv, "handler", handler.clone());
                self.http_handler_for_sid.insert(sid, handler);
                Ok(SVal::Int(0))
            }
            IoDlOpen => {
                let name = match vals.first() { Some(SVal::Str(s)) => s.clone(), Some(v) => self.val_to_string(v), None => String::new() };
                let lib = crate::httplib::open(&name);
                match lib {
                    Some(l) => { self.ffi_libs.push(l); Ok(SVal::Int((self.ffi_libs.len() - 1) as i64)) }
                    None => Ok(SVal::Int(-1)),
                }
            }
            IoDlLookup => {
                let li = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(-1);
                let sym = match vals.get(1) { Some(SVal::Str(s)) => s.clone(), Some(v) => self.val_to_string(v), None => String::new() };
                if li >= 0 && (li as usize) < self.ffi_libs.len() {
                    match crate::httplib::lookup(&self.ffi_libs[li as usize], &sym) {
                        Some(a) => Ok(SVal::Int(a as i64)),
                        None => Ok(SVal::Int(0)),
                    }
                } else { Ok(SVal::Int(0)) }
            }
            IoFfiCallI32 => {
                let addr = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0) as usize;
                let a = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0);
                Ok(SVal::Int(if addr == 0 { 0 } else { crate::httplib::call_i32_1(addr, a) }))
            }
            IoFfiCallI32x2 => {
                let addr = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0) as usize;
                let a = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0);
                let b = vals.get(2).and_then(|v| v.as_int().ok()).unwrap_or(0);
                Ok(SVal::Int(if addr == 0 { 0 } else { crate::httplib::call_i32_2(addr, a, b) }))
            }
            IoFfiCallI64 => {
                let addr = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0) as usize;
                let a = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0);
                Ok(SVal::Int(if addr == 0 { 0 } else { crate::httplib::call_i64_1(addr, a) }))
            }
            IoFfiCallI64x2 => {
                let addr = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0) as usize;
                let a = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0);
                let b = vals.get(2).and_then(|v| v.as_int().ok()).unwrap_or(0);
                Ok(SVal::Int(if addr == 0 { 0 } else { crate::httplib::call_i64_2(addr, a, b) }))
            }
            IoFfiCallF64 => {
                let addr = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0) as usize;
                let a = vals.get(1).map(|v| match v { SVal::Float(f) => *f, SVal::Int(i) => *i as f64, _ => 0.0 }).unwrap_or(0.0);
                Ok(SVal::Float(if addr == 0 { 0.0 } else { crate::httplib::call_f64_1(addr, a) }))
            }
            IoMemAlloc => {
                let n = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                Ok(SVal::Int(crate::httplib::mem_alloc(n) as i64))
            }
            IoMemRead => {
                let p = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0) as usize;
                let off = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                Ok(SVal::Int(crate::httplib::mem_read(p, off) as i64))
            }
            IoMemWrite => {
                let p = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0) as usize;
                let off = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                let b = vals.get(2).and_then(|v| v.as_int().ok()).unwrap_or(0) as u8;
                crate::httplib::mem_write(p, off, b);
                Ok(SVal::Int(0))
            }
            IoMemReadN => {
                let p = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0) as usize;
                let off = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                let w = vals.get(2).and_then(|v| v.as_int().ok()).unwrap_or(8).max(1) as usize;
                Ok(SVal::Int(crate::httplib::mem_read_n(p, off, w)))
            }
            IoMemWriteN => {
                let p = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0) as usize;
                let off = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                let val = vals.get(2).and_then(|v| v.as_int().ok()).unwrap_or(0);
                let w = vals.get(3).and_then(|v| v.as_int().ok()).unwrap_or(8).max(1) as usize;
                crate::httplib::mem_write_n(p, off, val, w);
                Ok(SVal::Int(0))
            }
            IoMemReadF => {
                let p = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0) as usize;
                let off = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                let w = vals.get(2).and_then(|v| v.as_int().ok()).unwrap_or(8) as usize;
                Ok(SVal::Float(crate::httplib::mem_read_f(p, off, w)))
            }
            IoMemWriteF => {
                let p = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0) as usize;
                let off = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0).max(0) as usize;
                let val = match vals.get(2) { Some(SVal::Float(f)) => *f, Some(v) => v.as_int().map(|i| i as f64).unwrap_or(0.0), None => 0.0 };
                let w = vals.get(3).and_then(|v| v.as_int().ok()).unwrap_or(8) as usize;
                crate::httplib::mem_write_f(p, off, val, w);
                Ok(SVal::Int(0))
            }
            IoFfiCallPtr1 => {
                let addr = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0) as usize;
                let a = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0);
                Ok(SVal::Int(crate::httplib::call_ptr_1(addr, a)))
            }
            IoFfiCallVoid1 => {
                let addr = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0) as usize;
                let a = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0);
                crate::httplib::call_void_1(addr, a);
                Ok(SVal::Int(0))
            }
            IoBigIntFrom => {
                let b = match vals.first() {
                    Some(SVal::Int(i)) => crate::bigint::BigInt::from_i64(*i),
                    Some(SVal::Float(f)) => crate::bigint::BigInt::from_f64(*f),
                    Some(SVal::Bool(t)) => crate::bigint::BigInt::from_i64(if *t { 1 } else { 0 }),
                    Some(SVal::Str(s)) => {
                        let radix = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(10).clamp(2, 36) as u32;
                        crate::bigint::BigInt::parse(s, radix).unwrap_or_else(crate::bigint::BigInt::zero)
                    }
                    _ => crate::bigint::BigInt::zero(),
                };
                self.bigints.push(b);
                Ok(SVal::Int(-1000000 - (self.bigints.len() as i64)))
            }
            IoBigIntToStr => {
                let a = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0);
                let radix = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(10).clamp(2, 36) as u32;
                let txt = match self.bigint_at(a) { Some(b) => b.to_radix(radix), None => String::from("0") };
                Ok(SVal::Str(txt))
            }
            IoBigIntOp => {
                let a = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0);
                let op = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0);
                let bv = vals.get(2).and_then(|v| v.as_int().ok()).unwrap_or(0);
                let x = self.bigint_at(a).cloned().unwrap_or_else(crate::bigint::BigInt::zero);
                let y = self.bigint_at(bv).cloned().unwrap_or_else(crate::bigint::BigInt::zero);
                let r = match op {
                    0 => crate::bigint::BigInt::add(&x, &y),
                    1 => crate::bigint::BigInt::sub(&x, &y),
                    2 => crate::bigint::BigInt::mul(&x, &y),
                    3 => crate::bigint::BigInt::div_rem(&x, &y).map(|(q, _)| q).unwrap_or_else(crate::bigint::BigInt::zero),
                    4 => crate::bigint::BigInt::div_rem(&x, &y).map(|(_, r)| r).unwrap_or_else(crate::bigint::BigInt::zero),
                    5 => {
                        // Exponent may be a plain int literal/value or a BigInt handle.
                        let e = self.bigint_at(bv).map(|n| n.limbs.first().copied().unwrap_or(0)).unwrap_or(bv.max(0) as u32);
                        x.pow(e)
                    }
                    6 => crate::bigint::BigInt::gcd(&x, &y),
                    7 => crate::bigint::BigInt::modulo(&x, &y).unwrap_or_else(crate::bigint::BigInt::zero),
                    _ => crate::bigint::BigInt::zero(),
                };
                self.bigints.push(r);
                Ok(SVal::Int(-1000000 - (self.bigints.len() as i64)))
            }
            IoBigIntCmp => {
                let a = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0);
                let b = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0);
                let x = self.bigint_at(a).cloned().unwrap_or_else(crate::bigint::BigInt::zero);
                let y = self.bigint_at(b).cloned().unwrap_or_else(crate::bigint::BigInt::zero);
                Ok(SVal::Int(match crate::bigint::BigInt::cmp(&x, &y) { core::cmp::Ordering::Less => -1, core::cmp::Ordering::Equal => 0, core::cmp::Ordering::Greater => 1 }))
            }
            IoBigIntUnary => {
                let a = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0);
                let op = vals.get(1).and_then(|v| v.as_int().ok()).unwrap_or(0);
                let x = self.bigint_at(a).cloned().unwrap_or_else(crate::bigint::BigInt::zero);
                match op {
                    0 | 1 => {
                        let r = if op == 0 { x.neg() } else { x.abs() };
                        self.bigints.push(r);
                        Ok(SVal::Int(-1000000 - (self.bigints.len() as i64)))
                    }
                    2 => Ok(SVal::Int(x.to_i64())),
                    3 => Ok(SVal::Int(x.sign())),
                    4 => Ok(SVal::Bool(x.limbs.first().map(|l| l % 2 == 0).unwrap_or(true))),
                    5 => Ok(SVal::Int(x.bit_len())),
                    6 => Ok(SVal::Float(x.to_f64())),
                    _ => Ok(SVal::Int(0)),
                }
            }
            IoFfiCallF64x2 => {
                let addr = vals.first().and_then(|v| v.as_int().ok()).unwrap_or(0) as usize;
                let a = vals.get(1).map(|v| match v { SVal::Float(f) => *f, SVal::Int(i) => *i as f64, _ => 0.0 }).unwrap_or(0.0);
                let b = vals.get(2).map(|v| match v { SVal::Float(f) => *f, SVal::Int(i) => *i as f64, _ => 0.0 }).unwrap_or(0.0);
                Ok(SVal::Float(if addr == 0 { 0.0 } else { crate::httplib::call_f64_2(addr, a, b) }))
            }
            IoHttpAccept => {
                let srv = vals.first().cloned().unwrap_or(SVal::Unit);
                let sid = self.ival_obj_get(&srv, "sid").as_int().unwrap_or(-1);
                let port = self.ival_obj_get(&srv, "port").as_int().unwrap_or(0);
                let handler = self.ival_obj_get(&srv, "handler");
                if !matches!(handler, SVal::Unit | SVal::Int(0)) { self.http_handler_for_sid.insert(sid, handler); }
                let _ = self.ival_serve_once(prog, port)?;
                Ok(SVal::Int(0))
            }
            IoHttpRequest => {
                let req = vals.first().cloned().unwrap_or(SVal::Unit);
                self.ival_http_perform(prog, &req)
            }
            _ => Ok(SVal::Int(0)),
        }
    }

    /// Interpreter for `Inst::Builtin` (split from `exec_inst` for readability).
    fn exec_builtin(&mut self, regs: &mut [SVal], r: u32, b: &easy_lang_ir::B, args: &[u32]) -> Result<(), SsaError> {
                // Lightweight-process liveness/termination (usable from inside process tasks too).
                if let Some(v) = self.exec_proc_builtin(regs, b, args)? {
                    return self.set(regs, r, v);
                }
                // In-place list mutations operate on the cell-backed container directly.
                match b {
                    easy_lang_ir::B::Append => {
                        let cv = self.get(regs, args[0])?.clone();
                        let item = self.get(regs, args[1])?.clone();
                        if let SVal::Cell(i) = &cv {
                            self.cells.update(*i, |slot| { if let SVal::List(v) = slot { v.push(item); } });
                        }
                        return self.set(regs, r, cv);
                    }
                    easy_lang_ir::B::Pop => {
                        let cv = self.get(regs, args[0])?.clone();
                        if let SVal::Cell(i) = &cv {
                            let mut popped: Option<SVal> = None;
                            self.cells.update(*i, |slot| { if let SVal::List(v) = slot { popped = Some(v.pop().unwrap_or(SVal::Unit)); } });
                            if let Some(x) = popped { return self.set(regs, r, x); }
                        }
                        return self.set(regs, r, SVal::Unit);
                    }
                    // DictPop: mutate the dict cell (remove key), return value or default.
                    easy_lang_ir::B::DictPop => {
                        let cv = self.get(regs, args[0])?.clone();
                        let key = self.get(regs, args[1])?.clone();
                        let dflt = if args.len() > 2 { Some(self.get(regs, args[2])?.clone()) } else { None };
                        let mut found: Option<SVal> = None;
                        if let SVal::Cell(i) = &cv {
                            self.cells.update(*i, |slot| { if let SVal::Dict(d) = slot {
                                if let Some(pos) = d.iter().position(|(k, _)| cmp_vals(k, &key) == core::cmp::Ordering::Equal) { found = Some(d.remove(pos).1); }
                            } });
                        }
                        if found.is_none() && dflt.is_none() { return Err(SsaError::Msg("pop key missing".into())); }
                        return self.set(regs, r, found.or(dflt).unwrap_or(SVal::Unit));
                    }
                    // SetAdd: mutate the list cell (dedup by value).
                    easy_lang_ir::B::SetAdd => {
                        let cv = self.get(regs, args[0])?.clone();
                        let item = self.get(regs, args[1])?.clone();
                        if let SVal::Cell(i) = &cv {
                            self.cells.update(*i, |slot| { if let SVal::List(v) = slot {
                                if !v.iter().any(|x| cmp_vals(x, &item) == core::cmp::Ordering::Equal) { v.push(item.clone()); }
                            } });
                        }
                        return self.set(regs, r, cv);
                    }
                    // SetNew: a cell-backed deduped list (so .add mutates in place).
                    easy_lang_ir::B::SetNew => {
                        let cv = self.deep_resolve(self.get(regs, args[0])?);
                        let items = match cv { SVal::List(l) | SVal::Tuple(l) => dedup(l), SVal::Dict(d) => d.into_iter().map(|(k, _)| k).collect(), other => alloc::vec![other] };
                        let ci = self.cells.push(SVal::List(items));
                        return self.set(regs, r, SVal::Cell(ci));
                    }
                    // Network builtins route to the host (Opal net_*).
                    easy_lang_ir::B::NetConnect => {
                        let p = self.get(regs, args[0])?.as_int()?;
                        let res = match self.host.as_mut() { Some(h) => h.net_connect(p), None => -1 };
                        return self.set(regs, r, SVal::Res { ok: res >= 0, payload: alloc::boxed::Box::new(SVal::Int(res)) });
                    }
                    easy_lang_ir::B::NetSend => {
                        let fd = self.get(regs, args[0])?.as_int()?;
                        let msg = self.get(regs, args[1])?.show();
                        let res = match self.host.as_mut() { Some(h) => h.net_send(fd, &msg), None => -1 };
                        return self.set(regs, r, SVal::Res { ok: res >= 0, payload: alloc::boxed::Box::new(SVal::Int(res)) });
                    }
                    easy_lang_ir::B::NetRecvLine => {
                        let fd = self.get(regs, args[0])?.as_int()?;
                        let line = match self.host.as_mut() { Some(h) => h.net_recv_line(fd), None => String::new() };
                        return self.set(regs, r, SVal::Res { ok: true, payload: alloc::boxed::Box::new(SVal::Str(line)) });
                    }
                    easy_lang_ir::B::NetClose => {
                        let fd = self.get(regs, args[0])?.as_int()?;
                        if let Some(h) = self.host.as_mut() { let _ = h.net_close(fd); }
                        return self.set(regs, r, SVal::Int(0));
                    }
                    easy_lang_ir::B::NetTryRecv => {
                        let fd = self.get(regs, args[0])?.as_int()?;
                        let line = match self.host.as_mut() { Some(h) => h.net_try_recv_line(fd), None => None };
                        return self.set(regs, r, match line { Some(s) => SVal::Str(s), None => SVal::Unit });
                    }
                    // SetDefault: mutate the dict cell (insert if absent), return the value.
                    easy_lang_ir::B::SetDefault => {
                        let cv = self.get(regs, args[0])?.clone();
                        let key = self.get(regs, args[1])?.clone();
                        let dflt = self.get(regs, args[2])?.clone();
                        let mut outv = dflt.clone();
                        if let SVal::Cell(i) = &cv {
                            self.cells.update(*i, |slot| { if let SVal::Dict(d) = slot {
                                match d.iter().find(|(k, _)| cmp_vals(k, &key) == core::cmp::Ordering::Equal) { Some((_, v)) => outv = v.clone(), None => d.push((key, dflt)) }
                            } });
                        }
                        return self.set(regs, r, outv);
                    }
                    // DictUpdate: mutate the dict cell (merge other into it).
                    easy_lang_ir::B::DictUpdate => {
                        let cv = self.get(regs, args[0])?.clone();
                        let other = self.deep_resolve(self.get(regs, args[1])?);
                        if let SVal::Cell(i) = &cv {
                            self.cells.update(*i, |slot| { if let SVal::Dict(d) = slot {
                                if let SVal::Dict(o) = &other {
                                    for (k, v) in o { if let Some(s) = d.iter_mut().find(|(kk, _)| cmp_vals(kk, k) == core::cmp::Ordering::Equal) { s.1 = v.clone(); } else { d.push((k.clone(), v.clone())); } }
                                }
                            } });
                        }
                        return self.set(regs, r, cv);
                    }
                    // Copy: shallow-copy the container into a fresh cell (independent).
                    easy_lang_ir::B::Copy => {
                        let cv = self.get(regs, args[0])?.clone();
                        let resolved = self.deep_resolve(&cv);
                        let newd = match resolved { SVal::Dict(d) => SVal::Dict(d), SVal::Tuple(t) => SVal::List(t), SVal::List(l) => SVal::List(l), other => other };
                        let ci = self.cells.push(newd);
                        return self.set(regs, r, SVal::Cell(ci));
                    }
                    _ => {}
                }
                let mut vals = Vec::with_capacity(args.len());
                for a in args {
                    let v = self.get(regs, *a)?.clone();
                    vals.push(self.deep_resolve(&v));
                }
                if matches!(b, easy_lang_ir::B::Str) {
                    let out = SVal::Str(join_strings_in(self, vals.first().unwrap_or(&SVal::Int(0))));
                    return self.set(regs, r, out);
                }
                if matches!(b, easy_lang_ir::B::Join) {
                    let sep = vals.first().map(|v| join_strings_in(self, v)).unwrap_or_default();
                    let items = vals.get(1).cloned().unwrap_or(SVal::Unit);
                    let parts: Vec<String> = match &items {
                        SVal::Cell(i) => match self.cells.get(*i) { Some(SVal::List(xs)) => xs.iter().map(|x| join_strings_in(self, x)).collect(), Some(o) => match o { SVal::List(xs) => xs.iter().map(|x| join_strings_in(self, x)).collect(), _ => alloc::vec![] }, None => alloc::vec![] },
                        SVal::List(xs) => xs.iter().map(|x| join_strings_in(self, x)).collect(),
                        other => alloc::vec![join_strings_in(self, other)],
                    };
                    return self.set(regs, r, SVal::Str(parts.join(&sep)));
                }
                let out = eval_builtin(*b, &vals)?;
                // List-producing builtins (`sorted`, `reversed`, `filter`…) yield a mutable cell
                // (like `NewList`/`Concat`), so a later in-place `add`/`sort` on the result sticks.
                let out = match out {
                    SVal::List(v) => SVal::Cell(self.cells.push(SVal::List(v))),
                    other => other,
                };
        self.set(regs, r, out)
    }

    /// Interpreter for `Inst::ArrOp` (split from `exec_inst` for readability).
    fn exec_arrop(&mut self, regs: &mut [SVal], r: u32, op: &crate::ArrOp, args: &[u32]) -> Result<(), SsaError> {
                use crate::ArrOp::*;
                let out = match op {
                    Zeros => {
                        let mut shape = Vec::with_capacity(args.len());
                        for a in args {
                            let d = self.get(regs, *a)?.as_int()?;
                            shape.push(if d < 0 { 0 } else { d as usize });
                        }
                        let n: usize = shape.iter().product();
                        SVal::Cell(self.cells.push(SVal::Arr { shape, data: alloc::vec![0; n] }))
                    }
                    Index => {
                        // args[0] = array value, args[1..] = indices (1-based)
                        let arr = self.get(regs, args[0])?.clone();
                        let (shape, data) = match arr {
                            SVal::Arr { shape, data } => (shape, data),
                            SVal::Cell(i) => match self.cells.get(i) {
                                Some(SVal::Arr { shape, data }) => (shape, data),
                                _ => return Err(SsaError::Type("index on non-array".into())),
                            },
                            _ => return Err(SsaError::Type("index on non-array".into())),
                        };
                        let mut idxs = Vec::new();
                        for a in &args[1..] { idxs.push(self.get(regs, *a)?.as_int()? as usize); }
                        if idxs.len() != shape.len() { return Err(SsaError::Msg("index rank mismatch".into())); }
                        let mut flat = 0usize;
                        for (d, &k) in idxs.iter().enumerate() {
                            if k < 1 || k > shape[d] { return Err(SsaError::Msg("index out of bounds".into())); }
                            flat = flat * shape[d] + (k - 1);
                        }
                        SVal::Int(*data.get(flat).unwrap_or(&0))
                    }
                    IndexBounded => {
                        // args = [arr, idx(1-based), len]; interpreter bounds via shape but ALSO
                        // honor len so behavior matches native exactly.
                        let arr = self.get(regs, args[0])?.clone();
                        let (shape, data) = match arr {
                            SVal::Arr { shape, data } => (shape, data),
                            SVal::Cell(i) => match self.cells.get(i) {
                                Some(SVal::Arr { shape, data }) => (shape, data),
                                _ => return Err(SsaError::Type("index on non-array".into())),
                            },
                            _ => return Err(SsaError::Type("index on non-array".into())),
                        };
                        let k = self.get(regs, args[1])?.as_int()?;
                        let len = self.get(regs, args[2])?.as_int()?;
                        if k < 1 || k > len || k as usize > shape.first().copied().unwrap_or(0) {
                            return Err(SsaError::Msg("index out of bounds".into()));
                        }
                        SVal::Int(*data.get((k - 1) as usize).unwrap_or(&0))
                    }
                    SetBounded => {
                        // args = [cell(arr), idx(1-based), len, value]
                        let cellv = self.get(regs, args[0])?.clone();
                        let ci = match cellv { SVal::Cell(i) => i, _ => return Err(SsaError::Type("array store needs a cell".into())) };
                        let k = self.get(regs, args[1])?.as_int()?;
                        let len = self.get(regs, args[2])?.as_int()?;
                        let val = self.get(regs, args[3])?.as_int()?;
                        let shape0 = match self.cells.get(ci) { Some(SVal::Arr { shape, .. }) => shape.first().copied().unwrap_or(0), _ => return Err(SsaError::Type("store on non-array".into())) };
                        if k < 1 || k > len || k as usize > shape0 { return Err(SsaError::Msg("index out of bounds".into())); }
                        self.cells.update(ci, |slot| { if let SVal::Arr { data, .. } = slot {
                            if let Some(s) = data.get_mut((k - 1) as usize) { *s = val; }
                        } });
                        return Ok(()); // in-place store: no result register
                    }
                    Set => {
                        // args[0]=cell(array), args[1..n]=indices, last=value
                        let cellv = self.get(regs, args[0])?.clone();
                        let ci = match cellv { SVal::Cell(i) => i, _ => return Err(SsaError::Type("array store needs a cell".into())) };
                        let value = self.get(regs, *args.last().unwrap())?.as_int()?;
                        let idx_ids = &args[1..args.len() - 1];
                        let (shape,) = match self.cells.get(ci) { Some(SVal::Arr { shape, .. }) => (shape.clone(),), _ => return Err(SsaError::Type("store on non-array".into())) };
                        let mut idxs = Vec::new();
                        for a in idx_ids { idxs.push(self.get(regs, *a)?.as_int()? as usize); }
                        if idxs.len() != shape.len() { return Err(SsaError::Msg("index rank mismatch".into())); }
                        let mut flat = 0usize;
                        for (d, &k) in idxs.iter().enumerate() {
                            if k < 1 || k > shape[d] { return Err(SsaError::Msg("index out of bounds".into())); }
                            flat = flat * shape[d] + (k - 1);
                        }
                        self.cells.update(ci, |slot| { if let SVal::Arr { data, .. } = slot {
                            if let Some(s) = data.get_mut(flat) { *s = value; }
                        } });
                        return Ok(()); // in-place store: no result register
                    }
                    Sum => {
                        let arr = self.get(regs, args[0])?.clone();
                        match arr {
                            SVal::Arr { data, .. } => SVal::Int(data.iter().sum()),
                            SVal::Cell(i) => match self.cells.get(i) {
                                Some(SVal::Arr { data, .. }) => SVal::Int(data.iter().sum()),
                                _ => return Err(SsaError::Type("sum on non-array".into())),
                            },
                            SVal::Int(iv) => SVal::Int(iv),
                            _ => return Err(SsaError::Type("sum on non-array".into())),
                        }
                    }
                    Bcast(bop) => {
                        let deref = |v: SVal, cells: &crate::arena::SharedVec<SVal>| -> SVal {
                            match v { SVal::Cell(i) => cells.get(i).unwrap_or(SVal::Unit), other => other }
                        };
                        let a0 = deref(self.get(regs, args[0])?.clone(), &self.cells);
                        let b0 = deref(self.get(regs, args[1])?.clone(), &self.cells);
                        bcast_values(*bop, a0, b0)?
                    }
                };
        self.set(regs, r, out)
    }
}

/// JavaScript `parseInt`/`parseFloat` numeric prefix: skip leading whitespace, take the longest
/// prefix that is an optional sign followed by digits (with an optional single decimal point and
/// fraction digits); `None` when no numeric prefix exists.
fn js_parse_prefix(text: &str) -> Option<f64> {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) { i += 1; }
    let start = i;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') { i += 1; }
    let mut saw_digit = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() { i += 1; saw_digit = true; }
    if i < bytes.len() && bytes[i] == b'.' {
        let mut j = i + 1;
        let mut frac = false;
        while j < bytes.len() && bytes[j].is_ascii_digit() { j += 1; frac = true; }
        if saw_digit || frac { i = j; }
    }
    if !saw_digit {
        // `.5` form without leading digit
        if i <= start + 1 && i < bytes.len() && bytes[i] == b'.' { return None; }
        return None;
    }
    text[start..i].parse::<f64>().ok()
}

fn eval_builtin(b: easy_lang_ir::B, args: &[SVal]) -> Result<SVal, SsaError> {
    use easy_lang_ir::B::*;
    let arg = |i: usize| -> &SVal { args.get(i).unwrap_or(&SVal::Int(0)) };
    let s = |v: &SVal| -> String { v.show() };
    Ok(match b {
        Upper => SVal::Str(s(arg(0)).to_uppercase()),
        Lower => SVal::Str(s(arg(0)).to_lowercase()),
        Strip => SVal::Str(s(arg(0)).trim().into()),
        Str => SVal::Str(s(arg(0))),
        StrToInt => { let text = s(arg(0)); SVal::Int(text.trim().parse::<i64>().unwrap_or(0)) }
        Abs => match arg(0) {
            SVal::Float(f) => SVal::Float(f.abs()),
            v => SVal::Int(v.as_int()?.abs()),
        },
        OkNew => SVal::Res { ok: true, payload: alloc::boxed::Box::new(arg(0).clone()) },
        ErrNew => SVal::Res { ok: false, payload: alloc::boxed::Box::new(arg(0).clone()) },
        IsOk => SVal::Bool(matches!(arg(0), SVal::Res { ok: true, .. })),
        IsErr => SVal::Bool(matches!(arg(0), SVal::Res { ok: false, .. })),
        OkVal | Unwrap => match arg(0) {
            SVal::Res { ok: true, payload } => (**payload).clone(),
            SVal::Res { ok: false, .. } => SVal::Unit,
            other => other.clone(), // Opal: unwrap(non-Result) passes the value through
        },
        ErrVal | UnwrapErr => match arg(0) {
            SVal::Res { ok: false, payload } => (**payload).clone(),
            _ => SVal::Unit,
        },
        UnwrapOr => match arg(0) {
            SVal::Res { ok: true, payload } => (**payload).clone(),
            _ => arg(1).clone(),
        },
        Expect => match arg(0) {
            SVal::Res { ok: true, payload } => (**payload).clone(),
            SVal::Unit => return Err(SsaError::Msg(alloc::format!("expect: {}", arg(1).show()))),
            other => other.clone(),
        },
        Pow => SVal::Int(powi(arg(0).as_int()?, arg(1).as_int()?)),
        FloorDiv => {
            let x = arg(0).as_int()?; let y = arg(1).as_int()?;
            if y == 0 { return Err(SsaError::DivZero); }
            // Python floor division: round toward negative infinity.
            let q = x / y; let r = x % y;
            SVal::Int(if r != 0 && ((r < 0) != (y < 0)) { q - 1 } else { q })
        }
        // ---- collections ----
        Keys => match arg(0) {
            SVal::Dict(d) => SVal::List(d.iter().map(|(k, _)| k.clone()).collect()),
            _ => SVal::List(alloc::vec::Vec::new()),
        },
        Values => match arg(0) {
            SVal::Dict(d) => SVal::List(d.iter().map(|(_, v)| v.clone()).collect()),
            _ => SVal::List(alloc::vec::Vec::new()),
        },
        Items => match arg(0) {
            SVal::Dict(d) => SVal::List(d.iter().map(|(k, v)| SVal::List(alloc::vec![k.clone(), v.clone()])).collect()),
            _ => SVal::List(alloc::vec::Vec::new()),
        },
        Copy => arg(0).clone(),
        TypeOf => SVal::Str(type_name(arg(0))),
        Pop => match arg(0) {
            SVal::List(v) => v.last().cloned().unwrap_or(SVal::Unit),
            _ => SVal::Unit,
        },
        Sum => {
            let items = as_list(arg(0));
            let has_float = items.iter().any(|x| matches!(x, SVal::Float(_)));
            if has_float {
                let mut t: f64 = 0.0;
                for x in items.iter() {
                    t += match x { SVal::Float(f) => *f, v => v.as_int()? as f64 };
                }
                SVal::Float(t)
            } else {
                let mut t: i64 = 0; for x in items { t += x.as_int()?; } SVal::Int(t)
            }
        }
        Sorted => {
            let mut items = as_list_owned(arg(0));
            items.sort_by(|a, b| cmp_vals(a, b));
            SVal::List(items)
        }
        Reversed => { let mut items = as_list_owned(arg(0)); items.reverse(); SVal::List(items) }
        Enumerate => {
            let items = as_list_owned(arg(0));
            SVal::List(items.into_iter().enumerate().map(|(i, v)| SVal::List(alloc::vec![SVal::Int(i as i64), v])).collect())
        }
        MinList => { let items = as_list_owned(arg(0)); items.into_iter().reduce(|a, b| if cmp_vals(&a, &b) == core::cmp::Ordering::Greater { b } else { a }).unwrap_or(SVal::Unit) }
        MaxList => { let items = as_list_owned(arg(0)); items.into_iter().reduce(|a, b| if cmp_vals(&a, &b) == core::cmp::Ordering::Less { b } else { a }).unwrap_or(SVal::Unit) }
        Min => { if cmp_vals(arg(0), arg(1)) == core::cmp::Ordering::Less { arg(0).clone() } else { arg(1).clone() } }
        Max => { if cmp_vals(arg(0), arg(1)) == core::cmp::Ordering::Greater { arg(0).clone() } else { arg(1).clone() } }
        Any => SVal::Bool(as_list(arg(0)).iter().any(|v| v.truthy())),
        All => SVal::Bool(as_list(arg(0)).iter().all(|v| v.truthy())),
        ToTuple => match arg(0) {
            SVal::List(v) => SVal::Tuple(v.clone()),
            other => other.clone(),
        },
        Append => match arg(0).clone() {
            SVal::List(mut v) => { v.push(arg(1).clone()); SVal::List(v) }
            _ => SVal::List(alloc::vec![arg(1).clone()]),
        },
        Count => { let target = arg(1); let n = as_list(arg(0)).iter().filter(|x| cmp_vals(x, target) == core::cmp::Ordering::Equal).count(); SVal::Int(n as i64) }
        Contains => {
            // strings: substring test; otherwise list membership.
            if let SVal::Str(hay) = arg(0) {
                if let SVal::Str(needle) = arg(1) { SVal::Bool(hay.contains(needle.as_str())) }
                else { SVal::Bool(false) }
            } else {
                let target = arg(1);
                SVal::Bool(as_list(arg(0)).iter().any(|x| cmp_vals(x, target) == core::cmp::Ordering::Equal))
            }
        }
        IndexOf | ListIndexStrict => {
            // String receiver: substring search -> byte offset or -1 (matches `.find`).
            if let SVal::Str(hay) = arg(0) {
                if let SVal::Str(needle) = arg(1) {
                    let r = hay.find(needle.as_str()).map(|i| i as i64).unwrap_or(-1);
                    if r < 0 && matches!(b, ListIndexStrict) { return Err(SsaError::Msg("index not found".into())); }
                    return Ok(SVal::Int(r));
                }
            }
            let target = arg(1);
            match as_list(arg(0)).iter().position(|x| cmp_vals(x, target) == core::cmp::Ordering::Equal) {
                Some(i) => SVal::Int(i as i64),
                None => if matches!(b, ListIndexStrict) { return Err(SsaError::Msg("index not found".into())) } else { SVal::Int(-1) },
            }
        }
        Range1 => { let n = arg(0).as_int()?; SVal::List((0..n.max(0)).map(SVal::Int).collect()) }
        Range => { let a = arg(0).as_int()?; let z = arg(1).as_int()?; SVal::List((a..z).map(SVal::Int).collect()) }
        Zip => { let a = as_list_owned(arg(0)); let b = as_list_owned(arg(1)); SVal::List(a.into_iter().zip(b).map(|(x, y)| SVal::List(alloc::vec![x, y])).collect()) }
        // ---- strings ----
        Split => {
            let text = s(arg(0)); let sep = s(arg(1));
            let parts: alloc::vec::Vec<SVal> = if sep.is_empty() { text.chars().map(|c| SVal::Str(c.to_string())).collect() }
                else { text.split(sep.as_str()).map(|p| SVal::Str(String::from(p))).collect() };
            SVal::List(parts)
        }
        Join => {
            let items = as_list(arg(1));
            let sep = s(arg(0));
            let strs: alloc::vec::Vec<String> = items.iter().map(|v| v.show()).collect();
            SVal::Str(strs.join(&sep))
        }
        Find => SVal::Int(s(arg(0)).find(s(arg(1)).as_str()).map(|i| i as i64).unwrap_or(-1)),
        LastIndex => {
            // String receiver: last substring offset. List receiver: last index of an equal element.
            match arg(0) {
                SVal::Str(hay) => SVal::Int(hay.rfind(s(arg(1)).as_str()).map(|i| i as i64).unwrap_or(-1)),
                _ => {
                    let target = arg(1);
                    let items = as_list(arg(0));
                    SVal::Int(items.iter().rposition(|x| cmp_vals(x, target) == core::cmp::Ordering::Equal).map(|i| i as i64).unwrap_or(-1))
                }
            }
        }
        StartsWith => SVal::Bool(s(arg(0)).starts_with(s(arg(1)).as_str())),
        EndsWith => SVal::Bool(s(arg(0)).ends_with(s(arg(1)).as_str())),
        Replace => SVal::Str(s(arg(0)).replace(s(arg(1)).as_str(), s(arg(2)).as_str())),
        Replace3 => SVal::Str(s(arg(0)).replace(s(arg(1)).as_str(), s(arg(2)).as_str())),
        Format => { let fmt = s(arg(0)); SVal::Str(crate::format_template(&fmt, arg(1))) }
        // ---- sets (list-backed: dedup by value equality) ----
        SetNew => { let items = as_list_owned(arg(0)); SVal::List(dedup(items)) }
        SetAdd => { let mut items = as_list_owned(arg(0)); if !items.iter().any(|x| cmp_vals(x, arg(1)) == core::cmp::Ordering::Equal) { items.push(arg(1).clone()); } SVal::List(items) }
        SetUnion => { let mut items = as_list_owned(arg(0)); for x in as_list_owned(arg(1)) { if !items.iter().any(|y| cmp_vals(y, &x) == core::cmp::Ordering::Equal) { items.push(x); } } SVal::List(items) }
        SetIntersection => { let rhs = as_list_owned(arg(1)); let out = as_list_owned(arg(0)).into_iter().filter(|x| rhs.iter().any(|y| cmp_vals(y, x) == core::cmp::Ordering::Equal)).collect(); SVal::List(dedup(out)) }
        SetDifference => { let rhs = as_list_owned(arg(1)); let out = as_list_owned(arg(0)).into_iter().filter(|x| !rhs.iter().any(|y| cmp_vals(y, x) == core::cmp::Ordering::Equal)).collect(); SVal::List(dedup(out)) }
        // ---- dict mutation / Result combinators ----
        DictPop => {
            let key = arg(1).clone();
            let dflt = if args.len() > 2 { arg(2).clone() } else { SVal::Unit };
            match arg(0) {
                SVal::Dict(d) => d.iter().find(|(k, _)| cmp_vals(k, &key) == core::cmp::Ordering::Equal).map(|(_, v)| v.clone()).unwrap_or(dflt),
                _ => dflt,
            }
        }
        DictUpdate => {
            let mut base = match arg(0) { SVal::Dict(d) => d.clone(), _ => alloc::vec::Vec::new() };
            if let SVal::Dict(other) = arg(1) {
                for (k, v) in other { if let Some(slot) = base.iter_mut().find(|(kk, _)| cmp_vals(kk, k) == core::cmp::Ordering::Equal) { slot.1 = v.clone(); } else { base.push((k.clone(), v.clone())); } }
            }
            SVal::Dict(base)
        }
        SetDefault => {
            let key = arg(1).clone();
            let dflt = arg(2).clone();
            match arg(0) {
                SVal::Dict(d) => d.iter().find(|(k, _)| cmp_vals(k, &key) == core::cmp::Ordering::Equal).map(|(_, v)| v.clone()).unwrap_or(dflt),
                _ => dflt,
            }
        }
        MapOk => match arg(0) {
            SVal::Res { ok: true, payload } => SVal::Res { ok: true, payload: alloc::boxed::Box::new(SVal::Int(payload.as_int().unwrap_or(0).wrapping_add(arg(1).as_int().unwrap_or(0)))) },
            other => other.clone(),
        },
        MapErr => match arg(0) {
            SVal::Res { ok: false, payload } => SVal::Res { ok: false, payload: alloc::boxed::Box::new(SVal::Int(payload.as_int().unwrap_or(0).wrapping_add(arg(1).as_int().unwrap_or(0)))) },
            other => other.clone(),
        },
        AndThen => match arg(0) {
            SVal::Res { ok: true, .. } => SVal::Res { ok: true, payload: alloc::boxed::Box::new(arg(1).clone()) },
            other => other.clone(),
        },
        ToDouble => {
            let f = match arg(0) { SVal::Float(f) => *f, SVal::Int(i) => *i as f64, SVal::Bool(b) => if *b { 1.0 } else { 0.0 }, SVal::Str(s) => s.trim().parse::<f64>().unwrap_or(0.0), _ => 0.0 };
            SVal::Float(f)
        }
        FloatSqrt | FloatExp | FloatLog | FloatSin | FloatCos => {
            let x = match arg(0) { SVal::Float(f) => *f, SVal::Int(i) => *i as f64, SVal::Bool(b) => if *b { 1.0 } else { 0.0 }, _ => 0.0 };
            let r = match b { FloatSqrt => mathf::sqrt(x), FloatExp => mathf::exp(x), FloatLog => mathf::log(x), FloatSin => mathf::sin(x), _ => mathf::cos(x) };
            SVal::Float(r)
        }
        DartPow => {
            match (arg(0), arg(1)) {
                (SVal::Int(b), SVal::Int(e)) if *e >= 0 => SVal::Int(powi(*b, *e)),
                (a, bv) => {
                    let x = match a { SVal::Int(i) => *i as f64, SVal::Float(f) => *f, _ => 0.0 };
                    let y = match bv { SVal::Int(i) => *i as f64, SVal::Float(f) => *f, _ => 0.0 };
                    SVal::Float(mathf::pow(x, y))
                }
            }
        }
        NumFloor | NumCeil | NumRound | NumTrunc => {
            let x = match arg(0) { SVal::Float(f) => *f, SVal::Int(i) => *i as f64, SVal::Bool(b) => if *b { 1.0 } else { 0.0 }, _ => 0.0 };
            let r = match b { NumFloor => mathf::floor(x), NumCeil => mathf::ceil(x), NumTrunc => if x < 0.0 { mathf::ceil(x) } else { mathf::floor(x) }, _ => mathf::round(x) };
            SVal::Int(r as i64)
        }
        NumSqrt => {
            let x = match arg(0) { SVal::Float(f) => *f, SVal::Int(i) => *i as f64, SVal::Bool(b) => if *b { 1.0 } else { 0.0 }, _ => 0.0 };
            SVal::Float(mathf::sqrt(x))
        }
        NumToStringAsFixed => {
            let digits = arg(1).as_int().unwrap_or(0);
            SVal::Str(crate::dartlib::to_fixed(arg(0), digits))
        }
        NumToStringAsPrecision => {
            let digits = arg(1).as_int().unwrap_or(1);
            SVal::Str(crate::dartlib::to_precision(arg(0), digits))
        }
        NumToStringAsExponential => {
            let digits = arg(1).as_int().unwrap_or(0);
            let f = match arg(0) { SVal::Float(x) => *x, SVal::Int(i) => *i as f64, SVal::Bool(b) => if *b { 1.0 } else { 0.0 }, _ => 0.0 };
            SVal::Str(crate::dartlib::to_exponential(&SVal::Float(f), Some(digits)))
        }
        RegexMatches => {
            let re = arg(0);
            let text = match arg(1) { SVal::Str(s) => s.as_str(), _ => "" };
            SVal::Bool(crate::dartlib::regex_matches_v(re, text))
        }
        NumToStringRadix => {
            let n = arg(0).as_int().unwrap_or(0);
            let radix = arg(1).as_int().unwrap_or(10).clamp(2, 36) as u32;
            SVal::Str(crate::bigint::BigInt::from_i64(n).to_radix(radix))
        }
        StrParseRadix => {
            let text = match arg(0) { SVal::Str(s) => s.trim().to_string(), _ => String::new() };
            let radix = arg(1).as_int().unwrap_or(10).clamp(2, 36) as u32;
            SVal::Int(i64::from_str_radix(&text, radix).unwrap_or(0))
        }
        StrFormatJava => {
            let fmt = match arg(0) { SVal::Str(s) => s.clone(), other => other.show() };
            SVal::Str(crate::format_java(&fmt, arg(1)))
        }
        JsonEncode => SVal::Str(crate::dartlib::json_encode(arg(0))),
        JsonDecode => crate::dartlib::json_decode(match arg(0) { SVal::Str(s) => s.as_str(), _ => "" }),
        Utf8Encode => crate::dartlib::utf8_encode(match arg(0) { SVal::Str(s) => s.as_str(), _ => "" }),
        Utf8Decode => SVal::Str(crate::dartlib::utf8_decode(arg(0))),
        Base64Encode => SVal::Str(crate::dartlib::base64_encode(arg(0))),
        Base64Decode => crate::dartlib::base64_decode(match arg(0) { SVal::Str(s) => s.as_str(), _ => "" }),
        RegexHasMatch => {
            let re = arg(1);
            let text = match arg(0) { SVal::Str(s) => s.as_str(), _ => "" };
            SVal::Bool(crate::dartlib::regex_has_match_v(re, text))
        }
        RegexFirstMatch => {
            let re = arg(1);
            let text = match arg(0) { SVal::Str(s) => s.as_str(), _ => "" };
            crate::dartlib::regex_first_match_v(re, text)
        }
        RegexHasMatchRaw => {
            let re = arg(0);
            let text = match arg(1) { SVal::Str(s) => s.as_str(), _ => "" };
            SVal::Bool(crate::dartlib::regex_has_match_v(re, text))
        }
        StrCharCodeAt => {
            let text = s(arg(0));
            let idx = arg(1).as_int().unwrap_or(0);
            let code = if idx >= 0 { text.chars().nth(idx as usize).map(|c| c as i64).unwrap_or(0) } else { 0 };
            SVal::Int(code)
        }
        StrFromCharCode => {
            let code = arg(0).as_int().unwrap_or(0);
            let ch = char::from_u32(code as u32).unwrap_or('\0');
            let mut buf = String::new();
            buf.push(ch);
            SVal::Str(buf)
        }
        StrParsePrefixNum => SVal::Int(js_parse_prefix(s(arg(0)).as_str()).map(|f| f.trunc() as i64).unwrap_or(0)),
        StrParsePrefixDouble => SVal::Float(js_parse_prefix(s(arg(0)).as_str()).unwrap_or(0.0)),
        CryptoHash => {
            let algo = arg(0).as_int().unwrap_or(0);
            let mut bytes: Vec<u8> = Vec::new();
            match arg(1) {
                SVal::List(xs) => for x in xs { bytes.push(x.as_int().unwrap_or(0) as u8); },
                SVal::Str(s) => bytes.extend_from_slice(s.as_bytes()),
                _ => {}
            }
            let d = crate::hashlib::erl_hash(algo, &bytes);
            SVal::List(d.into_iter().map(|b| SVal::Int(b as i64)).collect())
        }
        RegexAllMatches => {
            let re = arg(1);
            let text = match arg(0) { SVal::Str(s) => s.as_str(), _ => "" };
            crate::dartlib::regex_all_matches_v(re, text)
        }
        RegexStringMatch => {
            let re = arg(1);
            let text = match arg(0) { SVal::Str(s) => s.as_str(), _ => "" };
            crate::dartlib::regex_string_match_v(re, text)
        }
        RegexMatchPrefix => {
            let re = arg(0);
            let text = match arg(1) { SVal::Str(s) => s.as_str(), _ => "" };
            let start = arg(2).as_int().unwrap_or(0).max(0) as usize;
            crate::dartlib::regex_match_as_prefix_v(re, text, start)
        }
        RegexReplace => {
            let re = arg(0);
            let text = match arg(1) { SVal::Str(s) => s.as_str(), _ => "" };
            let repl = match arg(2) { SVal::Str(s) => s.as_str(), _ => "" };
            let all = arg(3).as_int().unwrap_or(0) != 0;
            SVal::Str(crate::dartlib::regex_replace_v(re, text, repl, all))
        }
        RegexSplit => {
            let re = arg(0);
            let text = match arg(1) { SVal::Str(s) => s.as_str(), _ => "" };
            crate::dartlib::regex_split_v(re, text)
        }
        RegexMatchField => {
            let m = arg(0);
            let code = arg(1).as_int().unwrap_or(0);
            crate::dartlib::regex_match_field(m, code)
        }
        RegexMatchGroup => {
            let m = arg(0);
            let idx = arg(1).as_int().unwrap_or(0);
            crate::dartlib::regex_match_group(m, idx)
        }
        RegexNamedGroup => {
            let m = arg(0);
            let name = match arg(1) { SVal::Str(s) => s.as_str(), _ => "" };
            crate::dartlib::regex_match_named(m, name)
        }
        Base64UrlEncode => SVal::Str(crate::dartlib::base64_url_encode(arg(0))),
        Base64UrlDecode => crate::dartlib::base64_url_decode(match arg(0) { SVal::Str(s) => s.as_str(), _ => "" }),
        AsciiEncode => crate::dartlib::ascii_encode(match arg(0) { SVal::Str(s) => s.as_str(), _ => "" }),
        AsciiDecode => SVal::Str(crate::dartlib::ascii_decode(arg(0))),
        LineSplit => SVal::List(crate::dartlib::line_split(match arg(0) { SVal::Str(s) => s.as_str(), _ => "" }).into_iter().map(SVal::Str).collect()),
        JsonEncodeIndent => {
            let v = arg(0);
            let ind = match arg(1) { SVal::Str(s) => s.as_str(), _ => "  " };
            SVal::Str(crate::dartlib::json_encode_indent(v, ind))
        }
        DartNullStr => SVal::Str(dart_null_show(arg(0))),
        DateIso8601 => {
            let g = |i: usize| arg(i).as_int().unwrap_or(0);
            SVal::Str(crate::dartlib::date_iso(g(0), g(1), g(2), g(3), g(4), g(5)))
        }
        UriParse => crate::dartlib::uri_parse(match arg(0) { SVal::Str(s) => s.as_str(), _ => "" }),
        IoFileExists => SVal::Bool(crate::dartlib::file_exists(match arg(0) { SVal::Str(s) => s.as_str(), _ => "" })),
        IoFileRead => SVal::Str(crate::dartlib::file_read(match arg(0) { SVal::Str(s) => s.as_str(), _ => "" })),
        IoFileWrite => {
            let p = match arg(0) { SVal::Str(s) => s.as_str(), _ => "" };
            let d = match arg(1) { SVal::Str(s) => s.as_str(), _ => "" };
            let a = arg(2).as_int().unwrap_or(0) != 0;
            SVal::Bool(crate::dartlib::file_write(p, d, a))
        }
        IoFileDelete => SVal::Bool(crate::dartlib::file_delete(match arg(0) { SVal::Str(s) => s.as_str(), _ => "" })),
        IoFileCopy => {
            let a = match arg(0) { SVal::Str(s) => s.as_str(), _ => "" };
            let c = match arg(1) { SVal::Str(s) => s.as_str(), _ => "" };
            SVal::Bool(crate::dartlib::file_copy(a, c))
        }
        IoFileLength => SVal::Int(crate::dartlib::file_length(match arg(0) { SVal::Str(s) => s.as_str(), _ => "" })),
        IoFileLines => SVal::List(crate::dartlib::file_lines(match arg(0) { SVal::Str(s) => s.as_str(), _ => "" }).into_iter().map(SVal::Str).collect()),
        IoDirExists => SVal::Bool(crate::dartlib::dir_exists(match arg(0) { SVal::Str(s) => s.as_str(), _ => "" })),
        IoDirCreate => {
            let p = match arg(0) { SVal::Str(s) => s.as_str(), _ => "" };
            SVal::Bool(crate::dartlib::dir_create(p, arg(1).as_int().unwrap_or(0) != 0))
        }
        IoDirDelete => {
            let p = match arg(0) { SVal::Str(s) => s.as_str(), _ => "" };
            SVal::Bool(crate::dartlib::dir_delete(p, arg(1).as_int().unwrap_or(0) != 0))
        }
        IoDirTemp => SVal::Str(crate::dartlib::dir_temp(match arg(0) { SVal::Str(s) => s.as_str(), _ => "" })),
        IoDirList => {
            let p = match arg(0) { SVal::Str(s) => s.as_str(), _ => "" };
            SVal::List(crate::dartlib::dir_list(p, arg(1).as_int().unwrap_or(0) != 0).into_iter().map(SVal::Str).collect())
        }
        IoPlatformOs => SVal::Str(crate::dartlib::platform_os()),
        IoPlatformEnv => SVal::Str(crate::dartlib::platform_env(match arg(0) { SVal::Str(s) => s.as_str(), _ => "" })),
        IoPlatformSep => SVal::Str(crate::dartlib::platform_sep()),
        IoSystemTemp => SVal::Str(crate::dartlib::system_temp()),
        IoProcessStart => {
            let exe = match arg(0) { SVal::Str(s) => s.clone(), other => other.show() };
            let args_v: Vec<String> = match arg(1) {
                SVal::List(xs) => xs.iter().map(|x| x.show()).collect(),
                _ => Vec::new(),
            };
            let (code, out, err, pid) = crate::dartlib::process_run_sync(&exe, &args_v);
            SVal::List(alloc::vec![SVal::Int(code), SVal::Str(out), SVal::Str(err), SVal::Int(pid)])
        }
        IoProcessRunSync => {
            let exe = match arg(0) { SVal::Str(s) => s.clone(), other => other.show() };
            let args_v: Vec<String> = match arg(1) {
                SVal::List(xs) => xs.iter().map(|x| x.show()).collect(),
                _ => Vec::new(),
            };
            let (code, out, err, pid) = crate::dartlib::process_run_sync(&exe, &args_v);
            SVal::List(alloc::vec![SVal::Int(code), SVal::Str(out), SVal::Str(err), SVal::Int(pid)])
        }
        IoEnvMap => {
            let pairs: Vec<(SVal, SVal)> = crate::dartlib::env_vars().into_iter().map(|(k, v)| (SVal::Str(k), SVal::Str(v))).collect();
            SVal::Dict(pairs)
        }
        _ => return Err(SsaError::Msg(alloc::format!("builtin {:?} not in SSA eval subset", b))),
    })
}

/// Render a Python/Opal-style format template `"{:>5}".format(args)` where `args` is a list.
/// Supports `{}`, `{n}`, and a simple `{:>N}`, `{:<N}`, `{:^N}`, `{:0N}`, `{:N}` alignment spec.
/// Java `String.format` subset (`%s`, `%d`, `%i`, `%f`, `%n`, `%%`, optional width) over `SVal`
/// arguments (used by the reference interpreter for `ext/jvm/type-method/java/lang/String/format`).
fn build_grouping(interp: &mut Interp, prog: &Program, items: &[SVal], f: &SVal) -> Result<Vec<(SVal, SVal)>, SsaError> {
    let mut keys: Vec<SVal> = Vec::new();
    let mut groups: Vec<Vec<SVal>> = Vec::new();
    for x in items {
        let k = interp.jvm_call_closure(prog, f, &[x.clone()])?;
        if let Some(i) = keys.iter().position(|y| crate::cmp_vals(y, &k) == core::cmp::Ordering::Equal) {
            groups[i].push(interp.host_value(x));
        } else {
            keys.push(k);
            groups.push(alloc::vec![interp.host_value(x)]);
        }
    }
    let mut out = Vec::new();
    let mut order: Vec<usize> = (0..keys.len()).collect();
    order.sort_by(|&a, &b| crate::cmp_vals(&keys[a], &keys[b]));
    for i in order {
        let l = interp.host_new(HostObj::JdkList(groups[i].clone()));
        out.push((keys[i].clone(), l));
    }
    Ok(out)
}
fn build_grouping_count(interp: &mut Interp, prog: &Program, items: &[SVal], f: &SVal) -> Result<Vec<(SVal, SVal)>, SsaError> {
    let mut keys: Vec<SVal> = Vec::new();
    let mut counts: Vec<i64> = Vec::new();
    for x in items {
        let k = interp.jvm_call_closure(prog, f, &[x.clone()])?;
        if let Some(i) = keys.iter().position(|y| crate::cmp_vals(y, &k) == core::cmp::Ordering::Equal) {
            counts[i] += 1;
        } else {
            keys.push(k);
            counts.push(1);
        }
    }
    let mut out = Vec::new();
    let mut order: Vec<usize> = (0..keys.len()).collect();
    order.sort_by(|&a, &b| crate::cmp_vals(&keys[a], &keys[b]));
    for i in order { out.push((keys[i].clone(), SVal::Int(counts[i]))); }
    Ok(out)
}

pub(crate) fn format_java(fmt: &str, args: &SVal) -> String { format_java_loc(fmt, args, None) }

/// Java `String.format` with an optional locale (decimal separator / grouping separator).
/// `de_DE`/`es_ES`/`it_IT` use `.` grouping and `,` decimal; `fr_FR` uses U+202F grouping and
/// `,` decimal; `en_US`/`ja_JP`/`zh_CN` use `,` grouping and `.` decimal.
pub(crate) fn format_java_loc(fmt: &str, args: &SVal, locale: Option<&str>) -> String {
    let items: alloc::vec::Vec<SVal> = match args { SVal::List(v) => v.clone(), other => alloc::vec![other.clone()] };
    let (dec_sep, grp_sep): (char, char) = match locale {
        Some(l) if l.starts_with("de") || l.starts_with("es") || l.starts_with("it") || l.starts_with("pt") => (',', '.'),
        Some(l) if l.starts_with("fr") || l.starts_with("ru") => (',', '\u{202f}'),
        _ => ('.', ','),
    };
    let group = |digits: &str, sep: char| -> String {
        let n = digits.len();
        let mut out = String::new();
        for (k, ch) in digits.chars().enumerate() {
            if k > 0 && (n - k) % 3 == 0 { out.push(sep); }
            out.push(ch);
        }
        out
    };
    let mut out = String::new();
    let chars: alloc::vec::Vec<char> = fmt.chars().collect();
    let mut i = 0usize;
    let mut ai = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c == '%' && i + 1 < chars.len() {
            let mut j = i + 1;
            // flags/width/precision
            while j < chars.len() && !chars[j].is_alphabetic() && chars[j] != '%' { j += 1; }
            if j >= chars.len() { out.push('%'); i += 1; continue; }
            let conv = chars[j];
            match conv {
                '%' => { out.push('%'); i = j + 1; continue; }
                'n' => { out.push('\n'); i = j + 1; continue; }
                's' | 'S' | 'd' | 'i' | 'f' | 'x' | 'X' | 'b' | 'B' | 'c' => {
                    let v = items.get(ai).cloned().unwrap_or(SVal::Unit);
                    ai += 1;
                    let spec: String = chars[i + 1..j].iter().collect();
                    let grouped = spec.contains(',');
                    let width_part: String = spec.chars().skip_while(|c| !c.is_ascii_digit()).take_while(|c| c.is_ascii_digit()).collect();
                    let width: usize = width_part.parse().unwrap_or(0);
                    let precision: Option<usize> = spec.split_once('.').map(|(_, p)| p.chars().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(0));
                    let txt = match conv {
                        'd' | 'i' | 'x' | 'X' => {
                            let n = match &v { SVal::Int(n) => *n, SVal::Float(f) => *f as i64, SVal::Bool(b) => if *b { 1 } else { 0 }, SVal::Str(s) => s.trim().parse::<i64>().unwrap_or(0), _ => 0 };
                            match conv {
                                'x' => alloc::format!("{:x}", n),
                                'X' => alloc::format!("{:X}", n),
                                _ => {
                                    let neg = n < 0;
                                    let digits = alloc::format!("{}", n.unsigned_abs());
                                    let body = if grouped { group(&digits, grp_sep) } else { digits };
                                    if neg { alloc::format!("-{}", body) } else { body }
                                }
                            }
                        }
                        'f' => {
                            let f = match &v { SVal::Float(f) => *f, SVal::Int(n) => *n as f64, SVal::Str(s) => s.parse().unwrap_or(0.0), _ => 0.0 };
                            let prec = precision.unwrap_or(6);
                            let fixed = alloc::format!("{:.*}", prec, f);
                            let (neg, unsigned) = if let Some(rest) = fixed.strip_prefix('-') { (true, rest.to_string()) } else { (false, fixed.clone()) };
                            let (int_part, frac_part) = match unsigned.split_once('.') { Some((a, b)) => (a.to_string(), Some(b.to_string())), None => (unsigned.clone(), None) };
                            let int_g = if grouped { group(&int_part, grp_sep) } else { int_part };
                            let mut body = int_g;
                            if let Some(fr) = frac_part { body.push(dec_sep); body.push_str(&fr); }
                            if neg { alloc::format!("-{}", body) } else { body }
                        }
                        'b' | 'B' => { let b = v.truthy(); let t = if b { "true" } else { "false" }; if conv == 'B' { t.to_uppercase() } else { t.to_string() } }
                        'c' => { let n = match &v { SVal::Int(n) => *n, SVal::Str(s) => s.chars().next().map(|c| c as i64).unwrap_or(0), _ => 0 }; char::from_u32(n as u32).map(|c| c.to_string()).unwrap_or_default() }
                        'S' => match &v { SVal::Str(s) => s.to_uppercase(), other => other.show().to_uppercase() },
                        _ => match &v { SVal::Str(s) => s.clone(), SVal::Int(n) => alloc::format!("{}", n), SVal::Bool(b) => String::from(if *b { "true" } else { "false" }), SVal::Float(f) => alloc::format!("{}", f), other => other.show() },
                    };
                    // Java '0' flag: zero-pad numeric conversions (`%05d` -> `00042`).
                    let zero_pad = spec.contains('0') && matches!(conv, 'd' | 'i' | 'x' | 'X' | 'f');
                    if width > txt.chars().count() {
                        let pad = width - txt.chars().count();
                        if zero_pad {
                            // Java '0' flag: sign first, then zeros, then the digits (`-0042`).
                            let (sign, digits) = match txt.strip_prefix('-') { Some(d) => ("-", d), None => ("", txt.as_str()) };
                            out.push_str(sign);
                            for _ in 0..pad { out.push('0'); }
                            out.push_str(digits);
                        } else if spec.contains('-') {
                            // Java '-' flag: left-justify.
                            out.push_str(&txt);
                            for _ in 0..pad { out.push(' '); }
                        } else {
                            for _ in 0..pad { out.push(' '); }
                            out.push_str(&txt);
                        }
                    } else {
                        out.push_str(&txt);
                    }
                    i = j + 1;
                    continue;
                }
                _ => { out.push('%'); i += 1; continue; }
            }
        }
        out.push(c);
        i += 1;
    }
    out
}

fn isqrt(mut n: i64) -> i64 {
    if n <= 0 { return 0; }
    let mut x = n;
    let mut y = (x + 1) / 2;
    while y < x { x = y; y = (x + n / x) / 2; }
    x
}

pub(crate) fn format_template(fmt: &str, args: &SVal) -> String {
    let items: alloc::vec::Vec<SVal> = match args { SVal::List(v) => v.clone(), other => alloc::vec![other.clone()] };
    let mut out = String::new();
    let chars: alloc::vec::Vec<char> = fmt.chars().collect();
    let mut i = 0;
    let mut auto = 0usize;
    while i < chars.len() {
        let c = chars[i];
        if c == '{' {
            if i + 1 < chars.len() && chars[i + 1] == '{' { out.push('{'); i += 2; continue; }
            // find closing }
            let mut j = i + 1;
            let mut spec = String::new();
            while j < chars.len() && chars[j] != '}' { spec.push(chars[j]); j += 1; }
            if j >= chars.len() { out.push('{'); i += 1; continue; }
            // spec: "idx" or "idx:fmtspec" or ":fmtspec"
            let (idx_part, fmt_spec) = match spec.split_once(':') {
                Some((a, b)) => (a.to_string(), Some(b.to_string())),
                None => (spec.clone(), None),
            };
            let idx = if idx_part.is_empty() { let k = auto; auto += 1; k }
                else { idx_part.parse::<usize>().unwrap_or(0) };
            let val = items.get(idx).cloned().unwrap_or(SVal::Unit);
            let text = val.show();
            let rendered = match fmt_spec {
                Some(fs) => apply_fmt_spec(&text, &fs),
                None => text,
            };
            out.push_str(&rendered);
            i = j + 1;
        } else if c == '}' && i + 1 < chars.len() && chars[i + 1] == '}' {
            out.push('}'); i += 2;
        } else { out.push(c); i += 1; }
    }
    out
}

/// Python `%`-style formatting: `%s` (str), `%d` (int), `%%` (literal %).
fn percent_format(fmt: &str, args: &[SVal]) -> String {
    let mut out = String::new();
    let chars: alloc::vec::Vec<char> = fmt.chars().collect();
    let mut i = 0; let mut ai = 0;
    while i < chars.len() {
        if chars[i] == '%' && i + 1 < chars.len() {
            match chars[i + 1] {
                's' => { out.push_str(&args.get(ai).map(|v| v.show()).unwrap_or_default()); ai += 1; i += 2; }
                'd' => { out.push_str(&args.get(ai).map(|v| v.as_int().unwrap_or(0).to_string()).unwrap_or_default()); ai += 1; i += 2; }
                '%' => { out.push('%'); i += 2; }
                _ => { out.push('%'); i += 1; }
            }
        } else { out.push(chars[i]); i += 1; }
    }
    out
}

/// Apply a `{:>5}` / `{:<5}` / `{:^5}` / `{:05}` width spec to `text`.
fn apply_fmt_spec(text: &str, spec: &str) -> String {
    let chars: alloc::vec::Vec<char> = spec.chars().collect();
    let mut i = 0;
    let mut fill = ' ';
    let mut align = '>';
    if i < chars.len() && (chars[i] == '<' || chars[i] == '>' || chars[i] == '^') { align = chars[i]; i += 1; }
    let mut zero = false;
    if i < chars.len() && chars[i] == '0' { zero = true; i += 1; }
    let width: usize = chars[i..].iter().take_while(|c| c.is_ascii_digit()).collect::<String>().parse().unwrap_or(0);
    if zero { fill = '0'; if align == '>' { align = '>'; } }
    let n = text.chars().count();
    if width <= n { return String::from(text); }
    let pad = width - n;
    match align {
        '<' => { let mut s = String::from(text); s.extend(core::iter::repeat(fill).take(pad)); s }
        '^' => { let l = pad / 2; let r = pad - l; let mut s = String::new(); s.extend(core::iter::repeat(fill).take(l)); s.push_str(text); s.extend(core::iter::repeat(fill).take(r)); s }
        _ => { let mut s = String::new(); s.extend(core::iter::repeat(fill).take(pad)); s.push_str(text); s }
    }
}

/// `base ** exp` (i64, saturating via wrapping on overflow like the runtime).
fn powi(base: i64, exp: i64) -> i64 {
    if exp < 0 { return 0; }
    let mut r: i64 = 1;
    let mut e = exp;
    let mut b = base;
    while e > 0 {
        if e & 1 == 1 { r = r.wrapping_mul(b); }
        e >>= 1;
        if e > 0 { b = b.wrapping_mul(b); }
    }
    r
}

fn dedup(items: alloc::vec::Vec<SVal>) -> alloc::vec::Vec<SVal> {
    let mut out: alloc::vec::Vec<SVal> = alloc::vec::Vec::new();
    for x in items { if !out.iter().any(|y| cmp_vals(y, &x) == core::cmp::Ordering::Equal) { out.push(x); } }
    out
}
/// Best-effort application of a value to a closure (the SSA builtin path has no interpreter
/// context to call a `Clo`; map combinators that receive a closure fall back to identity).
fn call_closure(_f: &SVal, v: SVal) -> SVal { v }

fn type_name(v: &SVal) -> String {
    match v {
        SVal::Int(_) => "int", SVal::Bool(_) => "bool", SVal::Str(_) => "str",
        SVal::Float(_) => "float",
        SVal::List(_) => "list", SVal::Tuple(_) => "tuple", SVal::Dict(_) => "dict", SVal::Unit => "none",
        SVal::Res { .. } => "result", SVal::Agg(_) => "tuple", _ => "object",
    }.into()
}

fn as_list<'a>(v: &'a SVal) -> &'a [SVal] {
    match v {
        SVal::List(items) | SVal::Tuple(items) => items.as_slice(),
        SVal::Cell(_) => &[],
        _ => core::slice::from_ref(v),
    }
}
fn as_list_owned(v: &SVal) -> alloc::vec::Vec<SVal> {
    match v {
        SVal::List(items) | SVal::Tuple(items) => items.clone(),
        SVal::Dict(d) => d.iter().map(|(k, _)| k.clone()).collect(),
        _ => alloc::vec![v.clone()],
    }
}
fn cmp_vals(a: &SVal, b: &SVal) -> core::cmp::Ordering {
    match (a, b) {
        (SVal::Str(x), SVal::Str(y)) => x.cmp(y),
        (SVal::Bool(x), SVal::Bool(y)) => x.cmp(y),
        _ => a.as_int().unwrap_or(0).cmp(&b.as_int().unwrap_or(0)),
    }
}

fn bcast_values(op: BinOp, a: SVal, b: SVal) -> Result<SVal, SsaError> {
    match (&a, &b) {
        (SVal::Int(_), SVal::Int(_)) => eval_bin(op, a, b),
        _ => {
            let (shape_a, da) = match &a { SVal::Arr { shape, data } => (shape.clone(), data.clone()), SVal::Int(i) => (alloc::vec::Vec::new(), alloc::vec![*i]), _ => return Err(SsaError::Type("bcast operand".into())) };
            let (shape_b, db) = match &b { SVal::Arr { shape, data } => (shape.clone(), data.clone()), SVal::Int(i) => (alloc::vec::Vec::new(), alloc::vec![*i]), _ => return Err(SsaError::Type("bcast operand".into())) };
            let out_shape = if !shape_a.is_empty() { shape_a } else { shape_b };
            let n = out_shape.iter().product::<usize>().max(1);
            let av = if da.len() == 1 && n > 1 { alloc::vec![da[0]; n] } else { da };
            let bv = if db.len() == 1 && n > 1 { alloc::vec![db[0]; n] } else { db };
            if av.len() != bv.len() { return Err(SsaError::Msg("broadcast shape mismatch".into())); }
            let mut out = alloc::vec::Vec::with_capacity(n);
            for i in 0..n {
                let r = eval_bin(op, SVal::Int(av[i]), SVal::Int(bv[i]))?;
                out.push(match r { SVal::Int(x) => x, SVal::Bool(bb) => if bb { 1 } else { 0 }, _ => 0 });
            }
            Ok(SVal::Arr { shape: out_shape, data: out })
        }
    }
}

/// Float arithmetic for `Ty::F32/F64` destinations: operands are coerced to f64 (Int promotes),
/// arithmetic yields `SVal::Float`, comparisons yield `SVal::Bool`.
fn eval_bin_float(op: BinOp, a: &SVal, b: &SVal) -> Result<SVal, SsaError> {
    fn to_f(v: &SVal) -> Result<f64, SsaError> {
        match v {
            SVal::Float(f) => Ok(*f),
            SVal::Int(i) => Ok(*i as f64),
            SVal::Bool(b) => Ok(if *b { 1.0 } else { 0.0 }),
            _ => Err(SsaError::Msg("expected float operand".into())),
        }
    }
    let (x, y) = (to_f(a)?, to_f(b)?);
    Ok(match op {
        BinOp::Add => SVal::Float(x + y),
        BinOp::Sub => SVal::Float(x - y),
        BinOp::Mul => SVal::Float(x * y),
        BinOp::Div | BinOp::DivU => SVal::Float(x / y),
        BinOp::Mod | BinOp::ModU => SVal::Float(x % y),
        BinOp::Eq => SVal::Bool(x == y),
        BinOp::Ne => SVal::Bool(x != y),
        BinOp::Lt | BinOp::LtU => SVal::Bool(x < y),
        BinOp::Gt | BinOp::GtU => SVal::Bool(x > y),
        BinOp::Le | BinOp::LeU => SVal::Bool(x <= y),
        BinOp::Ge | BinOp::GeU => SVal::Bool(x >= y),
        BinOp::And => SVal::Bool(x != 0.0 && y != 0.0),
        BinOp::Or => SVal::Bool(x != 0.0 || y != 0.0),
        _ => return Err(SsaError::Msg("unsupported float op".into())),
    })
}

fn eval_bin(op: BinOp, a: SVal, b: SVal) -> Result<SVal, SsaError> {
    use BinOp::*;
    // Python/Opal %-style string formatting: `fmt % args` (args scalar or list).
    if op == Mod {
        if let SVal::Str(fmt) = &a {
            let items: alloc::vec::Vec<SVal> = match &b {
                SVal::List(v) => v.clone(),
                other => alloc::vec![other.clone()],
            };
            return Ok(SVal::Str(percent_format(fmt, &items)));
        }
    }
    // string repetition: "ab" * 3
    if op == Mul {
        if let SVal::Str(x) = &a { if let Ok(n) = b.as_int() { return Ok(SVal::Str(x.repeat(n.max(0) as usize))); } }
        if let SVal::Str(y) = &b { if let Ok(n) = a.as_int() { return Ok(SVal::Str(y.repeat(n.max(0) as usize))); } }
    }
    // string concatenation
    if op == Add {
        if let (SVal::Str(x), SVal::Str(y)) = (&a, &b) {
            let mut s = x.clone();
            s.push_str(y);
            return Ok(SVal::Str(s));
        }
    }
    match op {
        LtU | GtU | LeU | GeU => {
            let x = a.as_int()? as u64; let y = b.as_int()? as u64;
            let r = match op { LtU => x<y, GtU => x>y, LeU => x<=y, _ => x>=y };
            Ok(SVal::Bool(r))
        }
        Eq | Ne | Lt | Gt | Le | Ge => {
            // Structural equality for lists/dicts/aggregates (Opal tuple/list `==`).
            if matches!(op, Eq | Ne) {
                let eq = match (&a, &b) {
                    (SVal::List(x), SVal::List(y)) | (SVal::Tuple(x), SVal::Tuple(y)) => x.len() == y.len() && x.iter().zip(y).all(|(p, q)| cmp_vals(p, q) == core::cmp::Ordering::Equal),
                    (SVal::Dict(x), SVal::Dict(y)) => x.len() == y.len() && x.iter().all(|(k, v)| y.iter().any(|(k2, v2)| cmp_vals(k, k2) == core::cmp::Ordering::Equal && cmp_vals(v, v2) == core::cmp::Ordering::Equal)),
                    (SVal::Bool(x), SVal::Bool(y)) => x == y,
                    // Identity equality for class instances and cell-backed values (e.g.
                    // `coroutineContext[ContinuationInterceptor] == dispatcher`).
                    (SVal::Obj(x), SVal::Obj(y)) => x == y,
                    (SVal::Cell(x), SVal::Cell(y)) => x == y,
                    // A host-thread handle cell is a 2-slot list; a builtin context list is
                    // compared structurally above; `cell == obj` never equal.
                    (SVal::Cell(_), SVal::Obj(_)) | (SVal::Obj(_), SVal::Cell(_)) => false,
                    // Kotlin null check `obj == null` (null literal is 0) and obj vs scalar: false.
                    (SVal::Obj(_), SVal::Int(_)) | (SVal::Int(_), SVal::Obj(_)) => false,
                    (SVal::Obj(_), SVal::Str(_)) | (SVal::Str(_), SVal::Obj(_)) => false,
                    (SVal::Unit, SVal::Unit) => true,
                    // Dart nullable sentinel: runtime null (Unit) compares equal to the demo
                    // null literal (0) so `x == null` works for values from jsonDecode/mirrors.
                    (SVal::Unit, SVal::Int(0)) | (SVal::Int(0), SVal::Unit) => true,
                    (SVal::Str(x), SVal::Str(y)) => x == y,
                    (SVal::Rec(x), SVal::Rec(y)) => {
                        x.len() == y.len() && x.iter().all(|(k, v)| y.iter().any(|(k2, v2)| k == k2 && cmp_vals(v, v2) == core::cmp::Ordering::Equal))
                    }
                    _ => match (a.as_int(), b.as_int()) { (Ok(x), Ok(y)) => x == y, _ => false },
                };
                // Float equality follows IEEE-754 (NaN != NaN, inf == inf); the integer fallback
                // above truncates NaN to 0, so handle float/float and float/int here.
                let eq = if matches!(a, SVal::Float(_)) || matches!(b, SVal::Float(_)) {
                    match (&a, &b) {
                        (SVal::Float(x), SVal::Float(y)) => x == y,
                        (SVal::Float(x), SVal::Int(y)) => *x == *y as f64,
                        (SVal::Int(x), SVal::Float(y)) => *x as f64 == *y,
                        _ => eq,
                    }
                } else { eq };
                return Ok(SVal::Bool(if matches!(op, Eq) { eq } else { !eq }));
            }
            let ord = match (&a, &b) {
                (SVal::Str(x), SVal::Str(y)) => x.cmp(y) as i8,
                // Mixed float comparisons (e.g. `maxByOrNull { it * 0.5 }`) must not truncate
                // the float operand to an integer.
                (SVal::Float(_), SVal::Int(_)) | (SVal::Int(_), SVal::Float(_)) | (SVal::Float(_), SVal::Float(_)) => {
                    let x = match &a { SVal::Float(f) => *f, _ => a.as_int()? as f64 };
                    let y = match &b { SVal::Float(f) => *f, _ => b.as_int()? as f64 };
                    match x.partial_cmp(&y) {
                        Some(core::cmp::Ordering::Less) => -1,
                        Some(core::cmp::Ordering::Equal) => 0,
                        Some(core::cmp::Ordering::Greater) => 1,
                        None => 0,
                    }
                }
                _ => {
                    let x = a.as_int()?;
                    let y = b.as_int()?;
                    match x.cmp(&y) {
                        core::cmp::Ordering::Less => -1,
                        core::cmp::Ordering::Equal => 0,
                        core::cmp::Ordering::Greater => 1,
                    }
                }
            };
            let r = match op {
                Eq => ord == 0,
                Ne => ord != 0,
                Lt => ord < 0,
                Gt => ord > 0,
                Le => ord <= 0,
                Ge => ord >= 0,
                _ => unreachable!(),
            };
            Ok(SVal::Bool(r))
        }
        And => Ok(SVal::Bool(a.truthy() && b.truthy())),
        Or => Ok(SVal::Bool(a.truthy() || b.truthy())),
        DivU => { let x = a.as_int()? as u64; let y = b.as_int()? as u64; if y==0 { return Ok(SVal::Int(0)); } Ok(SVal::Int((x/y) as i64)) }
        ModU => { let x = a.as_int()? as u64; let y = b.as_int()? as u64; if y==0 { return Ok(SVal::Int(0)); } Ok(SVal::Int((x%y) as i64)) }
        BitAnd | BitOr | BitXor | Shl | Shr => {
            let x = a.as_int()?;
            let y = b.as_int()?;
            let v = match op {
                BitAnd => x & y,
                BitOr => x | y,
                BitXor => x ^ y,
                Shl => { let sh = (y as u32) & 63; x.wrapping_shl(sh) }
                Shr => { let sh = (y as u32) & 63; x >> sh }
                _ => unreachable!(),
            };
            Ok(SVal::Int(v))
        }
        Add | Sub | Mul | Div | Mod => {
            let x = a.as_int()?;
            let y = b.as_int()?;
            let v = match op {
                Add => x.wrapping_add(y),
                Sub => x.wrapping_sub(y),
                Mul => x.wrapping_mul(y),
                Div => { if y == 0 { return Err(SsaError::DivZero); } x.wrapping_div(y) }
                Mod => { if y == 0 { return Err(SsaError::DivZero); } x.wrapping_rem(y) }
                _ => unreachable!(),
            };
            Ok(SVal::Int(v))
        }
    }
}

// =====================================================================================
// Builder — a structured, environment-based SSA constructor
// =====================================================================================
//
// A frontend keeps a variable environment (`name -> current Reg`) and builds straight-line
// code with `const`/`bin`/`load`/`define`/`call`/`print`. Structured `if_else` / `while_`
// create blocks and thread the live variables through **block parameters** (phi), so the
// result is well-formed SSA with no reconstruction guesswork.


// ---------------------------------------------------------------------------------------------
// libffi callback trampoline (Dart `NativeCallable`): native code calls back into the running
// interpreter closure. The interpreter is single-threaded and the callback only fires while
// `IoFfiCallGeneric` is executing, so a plain static context is sufficient.
// ---------------------------------------------------------------------------------------------
static mut FFI_CB: Option<(*mut Interp, *const Program)> = None;

fn ffi_cb_trampoline(handle: usize, args: &[crate::ffilib::FfiArg]) -> crate::ffilib::FfiRet {
    unsafe {
        let Some((ip, prog)) = FFI_CB else { return crate::ffilib::FfiRet::Int(0) };
        let interp = &mut *ip;
        let prog = &*prog;
        let clo = match interp.ffi_closures.get(handle).and_then(|c| c.clone()) { Some(c) => c, None => return crate::ffilib::FfiRet::Int(0) };
        let mut sargs: Vec<SVal> = Vec::with_capacity(args.len());
        for a in args {
            sargs.push(match a {
                crate::ffilib::FfiArg::Int(i) => SVal::Int(*i),
                crate::ffilib::FfiArg::Float(f) => SVal::Float(*f),
            });
        }
        match interp.jvm_call_closure(prog, &clo, &sargs) {
            Ok(SVal::Float(f)) => crate::ffilib::FfiRet::Float(f),
            Ok(SVal::Int(i)) => crate::ffilib::FfiRet::Int(i),
            Ok(SVal::Bool(b)) => crate::ffilib::FfiRet::Int(if b { 1 } else { 0 }),
            Ok(_) => crate::ffilib::FfiRet::Int(0),
            Err(_) => crate::ffilib::FfiRet::Int(0),
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;
    use super::*;

    #[test]
    fn straight_line_arithmetic() {
        // func main() { print(1 + 2 * 3) }
        let mut f = FnBuilder::new("main", &[]);
        let one = f.const_i64(1);
        let two = f.const_i64(2);
        let three = f.const_i64(3);
        let m = f.bin(BinOp::Mul, two, three);
        let s = f.bin(BinOp::Add, one, m);
        f.print(s);
        let func = f.finish();
        let mut pb = ProgramBuilder::new();
        pb.add(func);
        let prog = pb.build().unwrap();
        assert_eq!(Interp::run_program(&prog).unwrap(), alloc::vec!["7".to_string()]);
    }

    #[test]
    fn if_else_merges_via_block_params() {
        // func main() { let s = 0; if 1 < 2 { s = 10 } else { s = 20 } print(s) }
        let mut f = FnBuilder::new("main", &[]);
        let zero = f.const_i64(0);
        f.define("s", zero);
        let one = f.const_i64(1);
        let two = f.const_i64(2);
        let cond = f.bin(BinOp::Lt, one, two);
        f.if_else(
            cond,
            |b| {
                let v = b.const_i64(10);
                b.define("s", v);
                Ok(())
            },
            |b| {
                let v = b.const_i64(20);
                b.define("s", v);
                Ok(())
            },
        )
        .unwrap();
        let s = f.load("s").unwrap();
        f.print(s);
        let func = f.finish();
        let mut pb = ProgramBuilder::new();
        pb.add(func);
        let prog = pb.build().unwrap();
        assert_eq!(Interp::run_program(&prog).unwrap(), alloc::vec!["10".to_string()]);
    }

    #[test]
    fn while_loop_sums() {
        // func main() { let s = 0; let i = 1; while i <= 10 { s = s + i; i = i + 1 } print(s) }
        let mut f = FnBuilder::new("main", &[]);
        let zero = f.const_i64(0);
        f.define("s", zero);
        let one = f.const_i64(1);
        f.define("i", one);
        f.while_loop(
            |b| {
                let i = b.load("i")?;
                let ten = b.const_i64(10);
                Ok(b.bin(BinOp::Le, i, ten))
            },
            |b| {
                let s = b.load("s")?;
                let i = b.load("i")?;
                let ns = b.bin(BinOp::Add, s, i);
                b.define("s", ns);
                let i2 = b.load("i")?;
                let one = b.const_i64(1);
                let ni = b.bin(BinOp::Add, i2, one);
                b.define("i", ni);
                Ok(())
            },
        )
        .unwrap();
        let s = f.load("s").unwrap();
        f.print(s);
        let func = f.finish();
        let mut pb = ProgramBuilder::new();
        pb.add(func);
        let prog = pb.build().unwrap();
        assert_eq!(Interp::run_program(&prog).unwrap(), alloc::vec!["55".to_string()]);
    }

    #[test]
    fn recursion_via_calls() {
        // func fact(n) { if n <= 1 { return 1 } return n * fact(n-1) }
        // func main() { print(fact(6)) }
        // declare fact first
        let mut pb = ProgramBuilder::new();
        // build fact with an assumed index 0; we'll place main after but build() reorders.
        // Build: fact at index 0, main at index 1 (call target 0).
        let mut f = FnBuilder::new("fact", &[("n", Ty::I64)]);
        let n = f.load("n").unwrap();
        let one = f.const_i64(1);
        let cond = f.bin(BinOp::Le, n, one);
        // if n<=1 { ret 1 } else { }  -> use if_else with early returns is awkward; instead
        // build a plain `if` by branching manually:
        // We'll use if_else with then=ret 1, else=compute. But join still needs a term.
        f.if_else(
            cond,
            |b| {
                let one = b.const_i64(1);
                b.ret(one);
                Ok(())
            },
            |b| {
                let n = b.load("n")?;
                let one = b.const_i64(1);
                let nm1 = b.bin(BinOp::Sub, n, one);
                let r = b.call(0, &[nm1], Ty::I64);
                let n2 = b.load("n")?;
                let prod = b.bin(BinOp::Mul, n2, r);
                b.ret(prod);
                Ok(())
            },
        )
        .unwrap();
        // join block is unreachable (both arms return); give it a Halt term via finish.
        let fact = f.finish();
        pb.add(fact); // index 0

        let mut m = FnBuilder::new("main", &[]);
        let six = m.const_i64(6);
        let r = m.call(0, &[six], Ty::I64);
        m.print(r);
        pb.add(m.finish()); // index 1 -> build() makes main index 0, remaps call to fact

        let prog = pb.build().unwrap();
        assert_eq!(prog.funcs[0].name, "main");
        assert_eq!(Interp::run_program(&prog).unwrap(), alloc::vec!["720".to_string()]);
    }
}


/// Convert an SSA value to a Nodule cross-domain value (scalars by value; strings/objs as
/// a simple int placeholder — the shared heap is materialised by the Nodule for objects).
/// Marshal an `SVal` into a Nodule `V`, allocating list/dict objects on domain `dom`'s heap
/// (with a self-describing byte encoding so the receiver can rebuild it).
fn sval_to_nodule(nod: &mut crate::nodule::Nodule, dom: usize, v: &SVal) -> crate::nodule::V {
    use crate::nodule::V;
    match v {
        SVal::Int(i) => V::Int(*i),
        SVal::Bool(b) => V::Bool(*b),
        SVal::Str(s) => {
            let h = nod.str_new(dom, s.as_bytes());
            match h { Some(h) => V::Obj(h), None => V::Int(0) }
        }
        SVal::List(items) | SVal::Tuple(items) => {
            let (data, kids) = encode_container(nod, dom, items);
            let tag = if matches!(v, SVal::Tuple(_)) { crate::managed::tags::TUPLE } else { crate::managed::tags::LIST };
            match nod.heap_alloc(dom, tag, kids.clone()) {
                Some(h) => { nod.set_obj(dom, h, data, kids); V::Obj(h) }
                None => V::Int(0),
            }
        }
        SVal::Dict(kv) => {
            let mut flat: alloc::vec::Vec<SVal> = alloc::vec::Vec::new();
            let mut kinds: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
            for (k, val) in kv { flat.push(k.clone()); flat.push(val.clone()); }
            let (data, kids) = encode_container(nod, dom, &flat);
            // Store pair count in a leading marker so the receiver knows it's a dict.
            let mut d = alloc::vec::Vec::with_capacity(data.len() + 1);
            d.push(b'D');
            d.extend_from_slice(&data);
            let _ = kinds;
            match nod.heap_alloc(dom, crate::managed::tags::DICT, kids.clone()) {
                Some(h) => { nod.set_obj(dom, h, d, kids); V::Obj(h) }
                None => V::Int(0),
            }
        }
        SVal::Rec(fields) => {
            // A struct record crosses the mailbox as a heap container with a leading b'R' marker
            // so the receiver rebuilds an SVal::Rec (previously Rec fell to the string fallback,
            // so a struct sent between domains arrived as text). Fields are (Str key, value) pairs.
            let mut flat: alloc::vec::Vec<SVal> = alloc::vec::Vec::new();
            for (k, val) in fields { flat.push(SVal::Str(k.clone())); flat.push(val.clone()); }
            let (data, kids) = encode_container(nod, dom, &flat);
            let mut d = alloc::vec::Vec::with_capacity(data.len() + 1);
            d.push(b'R');
            d.extend_from_slice(&data);
            match nod.heap_alloc(dom, crate::managed::tags::DICT, kids.clone()) {
                Some(h) => { nod.set_obj(dom, h, d, kids); V::Obj(h) }
                None => V::Int(0),
            }
        }
        SVal::Res { ok, payload } => {
            // A Result crosses the mailbox WITH its tag and payload intact — it is the family's
            // error channel, not a value to stringify. (Previously this fell through to the
            // string fallback and the receiver saw "Err(42)" as text, losing the tag/payload.)
            let inner = sval_to_nodule(nod, dom, payload);
            V::Result { ok: *ok, payload: alloc::boxed::Box::new(inner) }
        }
        other => {
            // Fallbacks: render as a string.
            let h = nod.str_new(dom, other.show().as_bytes());
            match h { Some(h) => V::Obj(h), None => V::Int(0) }
        }
    }
}

/// Encode a flat list of SVal into (payload bytes, heap child handles). Each element is stored
/// as a tag byte + inline scalar or a child handle index. Nested containers become children.
fn encode_container(nod: &mut crate::nodule::Nodule, dom: usize, items: &[SVal]) -> (alloc::vec::Vec<u8>, alloc::vec::Vec<crate::managed::Handle>) {
    let mut kids: alloc::vec::Vec<crate::managed::Handle> = alloc::vec::Vec::new();
    let mut out: alloc::vec::Vec<u8> = alloc::vec::Vec::new();
    out.extend_from_slice(&(items.len() as u32).to_le_bytes());
    for it in items {
        match it {
            SVal::Int(i) => { out.push(0); out.extend_from_slice(&i.to_le_bytes()); }
            SVal::Bool(b) => { out.push(1); out.push(if *b { 1 } else { 0 }); }
            SVal::Str(s) => { out.push(2); let bh = nod.str_new(dom, s.as_bytes()); let h = bh.unwrap_or(crate::managed::Handle(0)); let idx = kids.len() as u32; kids.push(h); out.extend_from_slice(&idx.to_le_bytes()); }
            SVal::List(xs) | SVal::Tuple(xs) => {
                let (data, ck) = encode_container(nod, dom, xs);
                let tag = if matches!(it, SVal::Tuple(_)) { crate::managed::tags::TUPLE } else { crate::managed::tags::LIST };
                let h = nod.heap_alloc(dom, tag, ck.clone()).unwrap_or(crate::managed::Handle(0));
                nod.set_obj(dom, h, data, ck);
                let idx = kids.len() as u32; kids.push(h); out.push(3); out.extend_from_slice(&idx.to_le_bytes());
            }
            SVal::Dict(kv) => {
                let mut flat: alloc::vec::Vec<SVal> = alloc::vec::Vec::new();
                for (k, v) in kv { flat.push(k.clone()); flat.push(v.clone()); }
                let (data, ck) = encode_container(nod, dom, &flat);
                let mut d = alloc::vec::Vec::with_capacity(data.len() + 1); d.push(b'D'); d.extend_from_slice(&data);
                let h = nod.heap_alloc(dom, crate::managed::tags::DICT, ck.clone()).unwrap_or(crate::managed::Handle(0));
                nod.set_obj(dom, h, d, ck);
                let idx = kids.len() as u32; kids.push(h); out.push(4); out.extend_from_slice(&idx.to_le_bytes());
            }
            other => { let s = other.show(); let h = nod.str_new(dom, s.as_bytes()).unwrap_or(crate::managed::Handle(0)); let idx = kids.len() as u32; kids.push(h); out.push(2); out.extend_from_slice(&idx.to_le_bytes()); }
        }
    }
    (out, kids)
}

/// Decode a Nodule `V` back into an `SVal`, rebuilding containers from the heap encoding.
fn nodule_to_sval(nod: &crate::nodule::Nodule, dom: usize, v: &crate::nodule::V) -> SVal {
    use crate::nodule::V;
    match v {
        V::Int(i) => SVal::Int(*i),
        V::Bool(b) => SVal::Bool(*b),
        V::Str(s) => SVal::Str(s.clone()),
        V::Obj(h) => decode_obj(nod, dom, *h),
        V::Ref(r) => decode_obj(nod, r.dom, r.handle),
        V::Result { ok, payload } => SVal::Res { ok: *ok, payload: alloc::boxed::Box::new(nodule_to_sval(nod, dom, payload)) },
    }
}

fn decode_obj(nod: &crate::nodule::Nodule, dom: usize, h: crate::managed::Handle) -> SVal {
    let tag = nod.obj_tag(dom, h);
    match tag {
        Some(t) if t == crate::nodule::STR_TAG => SVal::Str(String::from_utf8_lossy(&nod.str_get(dom, h)).into_owned()),
        _ => {
            let data = match nod.obj_data(dom, h) { Some(d) => d.to_vec(), None => return SVal::Unit };
            if data.is_empty() { return SVal::List(alloc::vec::Vec::new()); }
            let is_dict = data[0] == b'D';
            let is_rec = data[0] == b'R';
            let body = if is_dict || is_rec { &data[1..] } else { &data[..] };
            let items = decode_container(nod, dom, h, body);
            if is_rec {
                let mut fields: alloc::vec::Vec<(String, SVal)> = alloc::vec::Vec::new();
                let mut i = 0; while i + 1 < items.len() { fields.push((items[i].show(), items[i + 1].clone())); i += 2; }
                return SVal::Rec(fields);
            }
            if is_dict {
                let mut kv = alloc::vec::Vec::new();
                let mut i = 0; while i + 1 < items.len() { kv.push((items[i].clone(), items[i + 1].clone())); i += 2; }
                SVal::Dict(kv)
            } else if tag == Some(crate::managed::tags::TUPLE) { SVal::Tuple(items) } else { SVal::List(items) }
        }
    }
}

fn decode_container(nod: &crate::nodule::Nodule, dom: usize, parent: crate::managed::Handle, body: &[u8]) -> alloc::vec::Vec<SVal> {
    if body.len() < 4 { return alloc::vec::Vec::new(); }
    let n = u32::from_le_bytes(body[0..4].try_into().unwrap()) as usize;
    let kids = nod.obj_children(dom, parent);
    let mut out = alloc::vec::Vec::with_capacity(n);
    let mut p = 4;
    for _ in 0..n {
        if p >= body.len() { break; }
        let kind = body[p]; p += 1;
        match kind {
            0 => { if p + 8 <= body.len() { out.push(SVal::Int(i64::from_le_bytes(body[p..p+8].try_into().unwrap()))); p += 8; } }
            1 => { if p < body.len() { out.push(SVal::Bool(body[p] != 0)); p += 1; } }
            2 | 3 | 4 => {
                if p + 4 <= body.len() {
                    let idx = u32::from_le_bytes(body[p..p+4].try_into().unwrap()) as usize; p += 4;
                    if let Some(&ch) = kids.get(idx) { out.push(decode_obj(nod, dom, ch)); } else { out.push(SVal::Unit); }
                }
            }
            _ => break,
        }
    }
    out
}

fn sval_to_v(v: SVal) -> crate::nodule::V {
    match v {
        SVal::Int(i) => crate::nodule::V::Int(i),
        SVal::Bool(b) => crate::nodule::V::Int(if b { 1 } else { 0 }),
        SVal::Str(_) => crate::nodule::V::Int(0),
        SVal::Unit => crate::nodule::V::Int(0),
        _ => crate::nodule::V::Int(0),
    }
}
fn v_to_sval(v: crate::nodule::V) -> SVal {
    match v {
        crate::nodule::V::Int(i) => SVal::Int(i),
        _ => SVal::Int(0),
    }
}

