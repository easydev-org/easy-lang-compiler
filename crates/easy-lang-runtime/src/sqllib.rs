//! Minimal real SQLite3 FFI for the hosted `java.sql` (JDBC) reference interpreter.
//!
//! The interpreter loads the host `libsqlite3` shared library with `dlopen`/`dlsym` (the same
//! mechanism `dart:ffi` uses) and runs statements through the real SQLite engine, so jamo JDBC
//! programs behave like the JDBC-driver runs (types, column names, changes counts, rows).
//! wasm builds return inert errors (no host library).
use alloc::string::String;
use alloc::vec::Vec;

#[derive(Clone, Debug, PartialEq)]
pub enum SqlVal {
    Null,
    Int(i64),
    Float(f64),
    Text(String),
}

#[derive(Clone, Debug, Default)]
pub struct SqlResult {
    pub cols: Vec<String>,
    pub rows: Vec<Vec<SqlVal>>,
    /// `sqlite3_changes` after a non-query statement (0 for DDL).
    pub changes: i64,
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    extern crate std;
    use super::{SqlResult, SqlVal};
    use alloc::string::{String, ToString};
    use alloc::vec::Vec;
    use core::ffi::c_void;

    extern "C" {
        fn dlopen(filename: *const u8, flags: i32) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const u8) -> *mut c_void;
    }
    const RTLD_NOW: i32 = 2;

    type OpenFn = unsafe extern "C" fn(*const u8, *mut *mut c_void, i32, *const u8) -> i32;
    type CloseFn = unsafe extern "C" fn(*mut c_void) -> i32;
    type PrepareFn = unsafe extern "C" fn(*mut c_void, *const u8, i32, *mut *mut c_void, *mut *const u8) -> i32;
    type StepFn = unsafe extern "C" fn(*mut c_void) -> i32;
    type FinalizeFn = unsafe extern "C" fn(*mut c_void) -> i32;
    type ColCountFn = unsafe extern "C" fn(*mut c_void) -> i32;
    type ColNameFn = unsafe extern "C" fn(*mut c_void, i32) -> *const u8;
    type ColTypeFn = unsafe extern "C" fn(*mut c_void, i32) -> i32;
    type ColInt64Fn = unsafe extern "C" fn(*mut c_void, i32) -> i64;
    type ColDoubleFn = unsafe extern "C" fn(*mut c_void, i32) -> f64;
    type ColTextFn = unsafe extern "C" fn(*mut c_void, i32) -> *const u8;
    type ColBytesFn = unsafe extern "C" fn(*mut c_void, i32) -> i32;
    type BindNullFn = unsafe extern "C" fn(*mut c_void, i32) -> i32;
    type BindInt64Fn = unsafe extern "C" fn(*mut c_void, i32, i64) -> i32;
    type BindDoubleFn = unsafe extern "C" fn(*mut c_void, i32, f64) -> i32;
    type BindTextFn = unsafe extern "C" fn(*mut c_void, i32, *const u8, i32, isize) -> i32;
    type ChangesFn = unsafe extern "C" fn(*mut c_void) -> i32;
    type ErrMsgFn = unsafe extern "C" fn(*mut c_void) -> *const u8;

    struct Api {
        open: OpenFn, close: CloseFn, prepare: PrepareFn, step: StepFn, finalize: FinalizeFn,
        col_count: ColCountFn, col_name: ColNameFn, col_type: ColTypeFn, col_int64: ColInt64Fn,
        col_double: ColDoubleFn, col_text: ColTextFn, col_bytes: ColBytesFn,
        bind_null: BindNullFn, bind_int64: BindInt64Fn, bind_double: BindDoubleFn, bind_text: BindTextFn,
        changes: ChangesFn, errmsg: ErrMsgFn,
    }

    fn load() -> Option<Api> {
        let libname = b"libsqlite3.so.0\0";
        let h = unsafe { dlopen(libname.as_ptr(), RTLD_NOW) };
        if h.is_null() { return None; }
        unsafe fn sym(h: *mut c_void, name: &[u8]) -> Option<*mut c_void> {
            let p = unsafe { dlsym(h, name.as_ptr()) };
            if p.is_null() { None } else { Some(p) }
        }
        macro_rules! g { ($n:literal) => { unsafe { core::mem::transmute(sym(h, concat!($n, "\0").as_bytes())?) } }; }
        Some(unsafe { Api {
            open: g!("sqlite3_open_v2"), close: g!("sqlite3_close"), prepare: g!("sqlite3_prepare_v2"),
            step: g!("sqlite3_step"), finalize: g!("sqlite3_finalize"),
            col_count: g!("sqlite3_column_count"), col_name: g!("sqlite3_column_name"),
            col_type: g!("sqlite3_column_type"), col_int64: g!("sqlite3_column_int64"),
            col_double: g!("sqlite3_column_double"), col_text: g!("sqlite3_column_text"),
            col_bytes: g!("sqlite3_column_bytes"), bind_null: g!("sqlite3_bind_null"),
            bind_int64: g!("sqlite3_bind_int64"), bind_double: g!("sqlite3_bind_double"),
            bind_text: g!("sqlite3_bind_text"), changes: g!("sqlite3_changes"), errmsg: g!("sqlite3_errmsg"),
        } })
    }

    pub struct Db {
        handle: *mut c_void,
        api: Api,
    }
    // The connection handle is only used from the single-threaded interpreter.
    unsafe impl Send for Db {}

    fn cstr(ptr: *const u8) -> String {
        if ptr.is_null() { return String::new(); }
        let mut n = 0usize;
        unsafe { while *ptr.add(n) != 0 { n += 1; } }
        let bytes = unsafe { core::slice::from_raw_parts(ptr, n) };
        String::from_utf8_lossy(bytes).into_owned()
    }

    impl Db {
        pub fn open(path: &str) -> Result<Db, String> {
            let api = load().ok_or_else(|| String::from("sqlite3 library not available"))?;
            let mut c = path.as_bytes().to_vec();
            c.push(0);
            let mut handle: *mut c_void = core::ptr::null_mut();
            let rc = unsafe { (api.open)(c.as_ptr(), &mut handle, 6 /* READWRITE|CREATE */, core::ptr::null()) };
            if rc != 0 || handle.is_null() {
                return Err(alloc::format!("sqlite open failed ({})", rc));
            }
            Ok(Db { handle, api })
        }
        pub fn close(&mut self) {
            if !self.handle.is_null() {
                unsafe { (self.api.close)(self.handle); }
                self.handle = core::ptr::null_mut();
            }
        }
        pub fn exec(&self, sql: &str, params: &[SqlVal]) -> Result<SqlResult, String> {
            if self.handle.is_null() { return Err(String::from("connection closed")); }
            let mut c = sql.as_bytes().to_vec();
            c.push(0);
            let mut stmt: *mut c_void = core::ptr::null_mut();
            let rc = unsafe { (self.api.prepare)(self.handle, c.as_ptr(), -1, &mut stmt, core::ptr::null_mut()) };
            if rc != 0 || stmt.is_null() {
                let msg = cstr(unsafe { (self.api.errmsg)(self.handle) });
                return Err(if msg.is_empty() { alloc::format!("prepare failed ({})", rc) } else { msg });
            }
            for (i, p) in params.iter().enumerate() {
                let idx = (i + 1) as i32;
                match p {
                    SqlVal::Null => { unsafe { (self.api.bind_null)(stmt, idx); } }
                    SqlVal::Int(v) => { unsafe { (self.api.bind_int64)(stmt, idx, *v); } }
                    SqlVal::Float(v) => { unsafe { (self.api.bind_double)(stmt, idx, *v); } }
                    SqlVal::Text(s) => {
                        // SQLITE_TRANSIENT = -1: SQLite copies the bytes immediately.
                        unsafe { (self.api.bind_text)(stmt, idx, s.as_ptr(), s.len() as i32, -1); }
                    }
                }
            }
            let ncols = unsafe { (self.api.col_count)(stmt) };
            let mut cols: Vec<String> = Vec::new();
            for i in 0..ncols {
                cols.push(cstr(unsafe { (self.api.col_name)(stmt, i) }));
            }
            let mut rows: Vec<Vec<SqlVal>> = Vec::new();
            let mut changes = 0i64;
            loop {
                let rc = unsafe { (self.api.step)(stmt) };
                if rc == 100 {
                    let mut row: Vec<SqlVal> = Vec::with_capacity(ncols as usize);
                    for i in 0..ncols {
                        let ty = unsafe { (self.api.col_type)(stmt, i) };
                        let v = match ty {
                            1 => SqlVal::Int(unsafe { (self.api.col_int64)(stmt, i) }),
                            2 => SqlVal::Float(unsafe { (self.api.col_double)(stmt, i) }),
                            3 => {
                                let n = unsafe { (self.api.col_bytes)(stmt, i) }.max(0) as usize;
                                let p = unsafe { (self.api.col_text)(stmt, i) };
                                if p.is_null() { SqlVal::Text(String::new()) }
                                else {
                                    let bytes = unsafe { core::slice::from_raw_parts(p, n) };
                                    SqlVal::Text(String::from_utf8_lossy(bytes).into_owned())
                                }
                            }
                            4 => {
                                let n = unsafe { (self.api.col_bytes)(stmt, i) }.max(0) as usize;
                                let p = unsafe { (self.api.col_text)(stmt, i) };
                                if p.is_null() { SqlVal::Text(String::new()) }
                                else {
                                    let bytes = unsafe { core::slice::from_raw_parts(p, n) };
                                    SqlVal::Text(String::from_utf8_lossy(bytes).into_owned())
                                }
                            }
                            _ => SqlVal::Null,
                        };
                        row.push(v);
                    }
                    rows.push(row);
                } else if rc == 101 {
                    changes = unsafe { (self.api.changes)(self.handle) } as i64;
                    break;
                } else {
                    let msg = cstr(unsafe { (self.api.errmsg)(self.handle) });
                    unsafe { (self.api.finalize)(stmt); }
                    return Err(if msg.is_empty() { alloc::format!("step failed ({})", rc) } else { msg });
                }
            }
            unsafe { (self.api.finalize)(stmt); }
            Ok(SqlResult { cols, rows, changes })
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use super::SqlResult;
    use super::SqlVal;
    use alloc::string::String;
    pub struct Db;
    impl Db {
        pub fn open(_path: &str) -> Result<Db, String> { Err(String::from("sqlite unavailable on wasm")) }
        pub fn close(&mut self) {}
        pub fn exec(&self, _sql: &str, _params: &[SqlVal]) -> Result<SqlResult, String> { Err(String::from("sqlite unavailable on wasm")) }
    }
}

pub use imp::Db;

/// Open a `jdbc:sqlite:` URL (`:memory:`, a filesystem path, or `file:...`).
pub fn open_url(url: &str) -> Result<Db, String> {
    let rest = url.strip_prefix("jdbc:sqlite:").unwrap_or(url);
    let path = if rest.is_empty() { ":memory:" } else { rest };
    Db::open(path)
}
