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

    pub struct SqliteDb {
        handle: *mut c_void,
        api: Api,
    }
    // The connection handle is only used from the single-threaded interpreter.
    unsafe impl Send for SqliteDb {}

    // ---- PostgreSQL (libpq) backend: `jdbc:postgresql://host:port/db?user=..&password=..` ----
    type PgConnectFn = unsafe extern "C" fn(*const u8) -> *mut c_void;
    type PgExecParamsFn = unsafe extern "C" fn(*mut c_void, *const u8, i32, *const *const u8, *const *const u8, *const i32, *const i32, i32) -> *mut c_void;
    type PgResultStatusFn = unsafe extern "C" fn(*mut c_void) -> i32;
    type PgNtuplesFn = unsafe extern "C" fn(*mut c_void) -> i32;
    type PgNfieldsFn = unsafe extern "C" fn(*mut c_void) -> i32;
    type PgFnameFn = unsafe extern "C" fn(*mut c_void, i32) -> *const u8;
    type PgGetValueFn = unsafe extern "C" fn(*mut c_void, i32, i32) -> *const u8;
    type PgGetIsNullFn = unsafe extern "C" fn(*mut c_void, i32, i32) -> i32;
    type PgCmdTuplesFn = unsafe extern "C" fn(*mut c_void) -> *const u8;
    type PgClearFn = unsafe extern "C" fn(*mut c_void);
    type PgFinishFn = unsafe extern "C" fn(*mut c_void);
    type PgErrorFn = unsafe extern "C" fn(*mut c_void) -> *const u8;
    type PgStatusFn = unsafe extern "C" fn(*mut c_void) -> i32;
    struct PgApi {
        connect: PgConnectFn, exec_params: PgExecParamsFn, result_status: PgResultStatusFn,
        ntuples: PgNtuplesFn, nfields: PgNfieldsFn, fname: PgFnameFn, get_value: PgGetValueFn,
        get_is_null: PgGetIsNullFn, cmd_tuples: PgCmdTuplesFn, clear: PgClearFn, finish: PgFinishFn,
        error: PgErrorFn, status: PgStatusFn,
    }
    fn load_pg() -> Option<PgApi> {
        let libname = b"libpq.so.5\0";
        let h = unsafe { dlopen(libname.as_ptr(), RTLD_NOW) };
        if h.is_null() { return None; }
        unsafe fn sym(h: *mut c_void, name: &[u8]) -> Option<*mut c_void> {
            let p = unsafe { dlsym(h, name.as_ptr()) };
            if p.is_null() { None } else { Some(p) }
        }
        macro_rules! g { ($n:literal) => { unsafe { core::mem::transmute(sym(h, concat!($n, "\0").as_bytes())?) } }; }
        Some(unsafe { PgApi {
            connect: g!("PQconnectdb"), exec_params: g!("PQexecParams"), result_status: g!("PQresultStatus"),
            ntuples: g!("PQntuples"), nfields: g!("PQnfields"), fname: g!("PQfname"), get_value: g!("PQgetvalue"),
            get_is_null: g!("PQgetisnull"), cmd_tuples: g!("PQcmdTuples"), clear: g!("PQclear"),
            finish: g!("PQfinish"), error: g!("PQerrorMessage"), status: g!("PQstatus"),
        } })
    }
    pub struct PgDb { conn: *mut c_void, api: PgApi, pub kind: &'static str }
    unsafe impl Send for PgDb {}
    impl PgDb {
        pub fn open(conninfo: &str) -> Result<PgDb, String> {
            let api = load_pg().ok_or_else(|| String::from("libpq not available"))?;
            let mut c = conninfo.as_bytes().to_vec(); c.push(0);
            let conn = unsafe { (api.connect)(c.as_ptr()) };
            if conn.is_null() { return Err(String::from("PQconnectdb failed")); }
            // CONNECTION_OK == 0
            if unsafe { (api.status)(conn) } != 0 {
                let msg = cstr(unsafe { (api.error)(conn) });
                unsafe { (api.finish)(conn); }
                return Err(msg.trim().to_string());
            }
            let mut db = PgDb { conn, api, kind: "PostgreSQL" };
            // Detect the H2 PostgreSQL-wire-protocol server (`select version()` mentions "H2").
            if let Ok(r) = db.exec("select version()", &[]) {
                let txt = r.rows.first().and_then(|row| row.first()).map(|v| match v { SqlVal::Text(s) => s.clone(), _ => String::new() }).unwrap_or_default();
                if txt.contains("H2 ") || txt.contains("using H2") { db.kind = "H2"; }
            }
            Ok(db)
        }
        pub fn close(&mut self) {
            if !self.conn.is_null() { unsafe { (self.api.finish)(self.conn); } self.conn = core::ptr::null_mut(); }
        }
        pub fn exec(&self, sql: &str, params: &[SqlVal]) -> Result<SqlResult, String> {
            if self.conn.is_null() { return Err(String::from("connection closed")); }
            // Convert `?` placeholders to `$1, $2, ...` (JDBC style -> PostgreSQL native).
            let mut q = String::new();
            let mut idx = 0usize;
            for ch in sql.chars() {
                if ch == '?' { idx += 1; q.push('$'); q.push_str(&alloc::format!("{}", idx)); } else { q.push(ch); }
            }
            let mut qc = q.as_bytes().to_vec(); qc.push(0);
            // Text-format parameter values (NULL = null pointer).
            let mut pbytes: Vec<Vec<u8>> = Vec::new();
            let mut nulls: Vec<u8> = Vec::new();
            for p in params {
                match p {
                    SqlVal::Null => { pbytes.push(Vec::new()); nulls.push(1); }
                    SqlVal::Int(v) => { pbytes.push(alloc::format!("{}", v).into_bytes()); nulls.push(0); }
                    SqlVal::Float(v) => { pbytes.push(alloc::format!("{}", v).into_bytes()); nulls.push(0); }
                    SqlVal::Text(s) => { pbytes.push(s.as_bytes().to_vec()); nulls.push(0); }
                }
            }
            let mut ptrs: Vec<*const u8> = Vec::new();
            // libpq text parameters must be NUL-terminated C strings (lengths passed as null).
            for b in pbytes.iter_mut() { b.push(0); }
            for (i, b) in pbytes.iter().enumerate() { ptrs.push(if nulls[i] != 0 { core::ptr::null() } else { b.as_ptr() }); }
            let n = params.len() as i32;
            let res = unsafe { (self.api.exec_params)(self.conn, qc.as_ptr(), n, core::ptr::null(), ptrs.as_ptr(), core::ptr::null(), core::ptr::null(), 0) };
            if res.is_null() {
                let msg = cstr(unsafe { (self.api.error)(self.conn) });
                return Err(if msg.is_empty() { String::from("PQexecParams failed") } else { msg.trim().to_string() });
            }
            // PGRES_TUPLES_OK == 2, PGRES_COMMAND_OK == 1
            let st = unsafe { (self.api.result_status)(res) };
            if st != 1 && st != 2 {
                let msg = cstr(unsafe { (self.api.error)(self.conn) });
                unsafe { (self.api.clear)(res); }
                return Err(if msg.is_empty() { alloc::format!("query failed (status {})", st) } else { msg.trim().to_string() });
            }
            let mut out = SqlResult::default();
            if st == 2 {
                let nf = unsafe { (self.api.nfields)(res) };
                for i in 0..nf { out.cols.push(cstr(unsafe { (self.api.fname)(res, i) })); }
                let nr = unsafe { (self.api.ntuples)(res) };
                for r in 0..nr {
                    let mut row: Vec<SqlVal> = Vec::with_capacity(nf as usize);
                    for c in 0..nf {
                        let isnull = unsafe { (self.api.get_is_null)(res, r, c) } != 0;
                        if isnull { row.push(SqlVal::Null); continue; }
                        let p = unsafe { (self.api.get_value)(res, r, c) };
                        let txt = cstr(p);
                        // Numeric-looking columns are exposed as Int/Float (JDBC getInt/getDouble work
                        // on any text/numeric value; the interpreter converts too).
                        let v = if let Ok(iv) = txt.parse::<i64>() { SqlVal::Int(iv) }
                                else if let Ok(fv) = txt.parse::<f64>() { SqlVal::Float(fv) }
                                else { SqlVal::Text(txt) };
                        row.push(v);
                    }
                    out.rows.push(row);
                }
            } else {
                let t = cstr(unsafe { (self.api.cmd_tuples)(res) });
                out.changes = t.parse::<i64>().unwrap_or(0);
            }
            unsafe { (self.api.clear)(res); }
            Ok(out)
        }
    }

    fn cstr(ptr: *const u8) -> String {
        if ptr.is_null() { return String::new(); }
        let mut n = 0usize;
        unsafe { while *ptr.add(n) != 0 { n += 1; } }
        let bytes = unsafe { core::slice::from_raw_parts(ptr, n) };
        String::from_utf8_lossy(bytes).into_owned()
    }

    impl SqliteDb {
        pub fn open(path: &str) -> Result<SqliteDb, String> {
            let api = load().ok_or_else(|| String::from("sqlite3 library not available"))?;
            let mut c = path.as_bytes().to_vec();
            c.push(0);
            let mut handle: *mut c_void = core::ptr::null_mut();
            let rc = unsafe { (api.open)(c.as_ptr(), &mut handle, 6 /* READWRITE|CREATE */, core::ptr::null()) };
            if rc != 0 || handle.is_null() {
                return Err(alloc::format!("sqlite open failed ({})", rc));
            }
            Ok(SqliteDb { handle, api })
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

    // ---- MariaDB / MySQL (libmariadb) backend: `jdbc:mariadb://host:port/db?user=..&password=..` ----
    type MyInitFn = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
    type MyConnectFn = unsafe extern "C" fn(*mut c_void, *const u8, *const u8, *const u8, *const u8, u32, *const u8, usize) -> *mut c_void;
    type MyRealQueryFn = unsafe extern "C" fn(*mut c_void, *const u8, usize) -> i32;
    type MyStoreResultFn = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
    type MyNumFieldsFn = unsafe extern "C" fn(*mut c_void) -> u32;
    type MyFetchFieldDirectFn = unsafe extern "C" fn(*mut c_void, u32) -> *const c_void;
    type MyNumRowsFn = unsafe extern "C" fn(*mut c_void) -> u64;
    type MyFetchRowFn = unsafe extern "C" fn(*mut c_void) -> *mut *mut u8;
    type MyFetchLengthsFn = unsafe extern "C" fn(*mut c_void) -> *mut u64;
    type MyFreeResultFn = unsafe extern "C" fn(*mut c_void);
    type MyAffectedRowsFn = unsafe extern "C" fn(*mut c_void) -> u64;
    type MyErrorFn = unsafe extern "C" fn(*mut c_void) -> *const u8;
    type MyCloseFn = unsafe extern "C" fn(*mut c_void);
    struct MyApi {
        init: MyInitFn, real_connect: MyConnectFn, real_query: MyRealQueryFn, store_result: MyStoreResultFn,
        num_fields: MyNumFieldsFn, fetch_field_direct: MyFetchFieldDirectFn, num_rows: MyNumRowsFn,
        fetch_row: MyFetchRowFn, fetch_lengths: MyFetchLengthsFn, free_result: MyFreeResultFn,
        affected_rows: MyAffectedRowsFn, error: MyErrorFn, close: MyCloseFn,
    }
    fn load_my() -> Option<MyApi> {
        let libname = b"libmariadb.so.3\0";
        let h = unsafe { dlopen(libname.as_ptr(), RTLD_NOW) };
        if h.is_null() { return None; }
        unsafe fn sym(h: *mut c_void, name: &[u8]) -> Option<*mut c_void> {
            let p = unsafe { dlsym(h, name.as_ptr()) };
            if p.is_null() { None } else { Some(p) }
        }
        macro_rules! g { ($n:literal) => { unsafe { core::mem::transmute(sym(h, concat!($n, "\0").as_bytes())?) } }; }
        Some(unsafe { MyApi {
            init: g!("mysql_init"), real_connect: g!("mysql_real_connect"), real_query: g!("mysql_real_query"),
            store_result: g!("mysql_store_result"), num_fields: g!("mysql_num_fields"),
            fetch_field_direct: g!("mysql_fetch_field_direct"), num_rows: g!("mysql_num_rows"),
            fetch_row: g!("mysql_fetch_row"), fetch_lengths: g!("mysql_fetch_lengths"),
            free_result: g!("mysql_free_result"), affected_rows: g!("mysql_affected_rows"),
            error: g!("mysql_error"), close: g!("mysql_close"),
        } })
    }
    pub struct MysqlDb { conn: *mut c_void, api: MyApi }
    unsafe impl Send for MysqlDb {}
    impl MysqlDb {
        pub fn open(host: &str, port: u32, db: &str, user: &str, pass: &str) -> Result<MysqlDb, String> {
            let api = load_my().ok_or_else(|| String::from("libmariadb not available"))?;
            let conn = unsafe { (api.init)(core::ptr::null_mut()) };
            if conn.is_null() { return Err(String::from("mysql_init failed")); }
            let mut h = host.as_bytes().to_vec(); h.push(0);
            let mut u = user.as_bytes().to_vec(); u.push(0);
            let mut p = pass.as_bytes().to_vec(); p.push(0);
            let mut d = db.as_bytes().to_vec(); d.push(0);
            let r = unsafe { (api.real_connect)(conn, h.as_ptr(), u.as_ptr(), p.as_ptr(), d.as_ptr(), port, core::ptr::null(), 0) };
            if r.is_null() {
                let msg = cstr(unsafe { (api.error)(conn) });
                unsafe { (api.close)(conn); }
                return Err(msg.trim().to_string());
            }
            Ok(MysqlDb { conn, api })
        }
        pub fn close(&mut self) {
            if !self.conn.is_null() { unsafe { (self.api.close)(self.conn); } self.conn = core::ptr::null_mut(); }
        }
        pub fn exec(&self, sql: &str, params: &[SqlVal]) -> Result<SqlResult, String> {
            if self.conn.is_null() { return Err(String::from("connection closed")); }
            // Inline `?` parameters as SQL literals (libmariadb has no prepared-statement FFI path
            // here); values are quoted/escaped so string/int/null parameters mirror JDBC binding.
            let mut full = String::new();
            let mut pi = 0usize;
            for ch in sql.chars() {
                if ch == '?' && pi < params.len() {
                    match &params[pi] {
                        SqlVal::Null => full.push_str("NULL"),
                        SqlVal::Int(v) => full.push_str(&alloc::format!("{}", v)),
                        SqlVal::Float(v) => full.push_str(&alloc::format!("{}", v)),
                        SqlVal::Text(t) => { full.push('\''); for c in t.chars() { if c == '\'' { full.push_str("\\'"); } else { full.push(c); } } full.push('\''); }
                    }
                    pi += 1;
                } else { full.push(ch); }
            }
            let r = unsafe { (self.api.real_query)(self.conn, full.as_ptr(), full.len()) };
            if r != 0 {
                let msg = cstr(unsafe { (self.api.error)(self.conn) });
                return Err(if msg.is_empty() { String::from("query failed") } else { msg.trim().to_string() });
            }
            let res = unsafe { (self.api.store_result)(self.conn) };
            if res.is_null() {
                return Ok(SqlResult { cols: Vec::new(), rows: Vec::new(), changes: unsafe { (self.api.affected_rows)(self.conn) } as i64 });
            }
            let nf = unsafe { (self.api.num_fields)(res) } as usize;
            let mut out = SqlResult::default();
            for i in 0..nf {
                let f = unsafe { (self.api.fetch_field_direct)(res, i as u32) };
                // MYSQL_FIELD: char* name is the first member.
                let namep = if f.is_null() { core::ptr::null() } else { unsafe { *(f as *const *const u8) } };
                out.cols.push(if namep.is_null() { alloc::format!("col{}", i + 1) } else { cstr(namep) });
            }
            loop {
                let row = unsafe { (self.api.fetch_row)(res) };
                if row.is_null() { break; }
                let lens = unsafe { (self.api.fetch_lengths)(res) };
                let mut vals: Vec<SqlVal> = Vec::with_capacity(nf);
                for i in 0..nf {
                    let p = unsafe { *row.add(i) };
                    if p.is_null() { vals.push(SqlVal::Null); continue; }
                    let len = if lens.is_null() { 0 } else { (unsafe { *lens.add(i) }) as usize };
                    let bytes = unsafe { core::slice::from_raw_parts(p, len) };
                    let txt = String::from_utf8_lossy(bytes).into_owned();
                    let v = if let Ok(iv) = txt.parse::<i64>() { SqlVal::Int(iv) }
                            else if let Ok(fv) = txt.parse::<f64>() { SqlVal::Float(fv) }
                            else { SqlVal::Text(txt) };
                    vals.push(v);
                }
                out.rows.push(vals);
            }
            unsafe { (self.api.free_result)(res); }
            Ok(out)
        }
    }

    pub enum Db { Sqlite(SqliteDb), Pg(PgDb), Mysql(MysqlDb) }
    unsafe impl Send for Db {}
    impl Db {
        pub fn open(path: &str) -> Result<Db, String> { Ok(Db::Sqlite(SqliteDb::open(path)?)) }
        pub fn close(&mut self) { match self { Db::Sqlite(d) => d.close(), Db::Pg(d) => d.close(), Db::Mysql(d) => d.close() } }
        pub fn exec(&self, sql: &str, params: &[SqlVal]) -> Result<SqlResult, String> { match self { Db::Sqlite(d) => d.exec(sql, params), Db::Pg(d) => d.exec(sql, params), Db::Mysql(d) => d.exec(sql, params) } }
        pub fn product_name(&self) -> &'static str { match self { Db::Sqlite(_) => "SQLite", Db::Pg(d) => d.kind, Db::Mysql(_) => "MariaDB" } }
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
        pub fn product_name(&self) -> &'static str { "SQLite" }
    }
}

pub use imp::Db;

/// Open a `jdbc:sqlite:` URL (`:memory:`, a filesystem path, or `file:...`).
pub fn open_url(url: &str) -> Result<Db, String> {
    if let Some(rest) = url.strip_prefix("jdbc:mariadb:").or_else(|| url.strip_prefix("jdbc:mysql:")) {
        // `jdbc:mariadb://host:port/db?user=U&password=P`
        let (hostpath, query) = rest.split_once('?').unwrap_or((rest, ""));
        let hp = hostpath.strip_prefix("//").unwrap_or(hostpath);
        let (hostport, db) = hp.split_once('/').unwrap_or((hp, ""));
        let (host, port) = hostport.split_once(':').unwrap_or((hostport, "3306"));
        let port: u32 = port.parse().unwrap_or(3306);
        let mut user = String::from("root");
        let mut pass = String::new();
        for kv in query.split('&') {
            if let Some((k, v)) = kv.split_once('=') {
                if k.eq_ignore_ascii_case("user") { user = String::from(v); }
                if k.eq_ignore_ascii_case("password") { pass = String::from(v); }
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        { return Ok(Db::Mysql(imp::MysqlDb::open(if host.is_empty() { "127.0.0.1" } else { host }, port, db, &user, &pass)?)); }
        #[cfg(target_arch = "wasm32")]
        { let _ = (host, port, db, user, pass); return Err(String::from("mariadb unavailable on wasm")); }
    }
    if let Some(rest) = url.strip_prefix("jdbc:postgresql:") {
        // `jdbc:postgresql://host:port/db?user=U&password=P` -> libpq conninfo string.
        let (hostpath, query) = rest.split_once('?').unwrap_or((rest, ""));
        let hp = hostpath.strip_prefix("//").unwrap_or(hostpath);
        let (hostport, db) = hp.split_once('/').unwrap_or((hp, ""));
        let (host, port) = hostport.split_once(':').unwrap_or((hostport, "5432"));
        let mut info = alloc::format!("host={} port={} dbname={}", if host.is_empty() { "127.0.0.1" } else { host }, if port.is_empty() { "5432" } else { port }, db);
        for kv in query.split('&') {
            if let Some((k, v)) = kv.split_once('=') {
                if !k.is_empty() { info.push_str(&alloc::format!(" {}={}", k, v)); }
            }
        }
        #[cfg(not(target_arch = "wasm32"))]
        { return Ok(Db::Pg(imp::PgDb::open(&info)?)); }
        #[cfg(target_arch = "wasm32")]
        { let _ = info; return Err(String::from("postgresql unavailable on wasm")); }
    }
    let rest = url.strip_prefix("jdbc:sqlite:").unwrap_or(url);
    let path = if rest.is_empty() { ":memory:" } else { rest };
    Db::open(path)
}
