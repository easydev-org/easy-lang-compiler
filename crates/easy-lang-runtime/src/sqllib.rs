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
    // Prepared statement API (`mysql_stmt_*`).
    type StmtInitFn = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
    type StmtPrepareFn = unsafe extern "C" fn(*mut c_void, *const u8, usize) -> i32;
    type StmtBindParamFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> i8;
    type StmtExecuteFn = unsafe extern "C" fn(*mut c_void) -> i32;
    type StmtBindResultFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> i8;
    type StmtFetchFn = unsafe extern "C" fn(*mut c_void) -> i32;
    type StmtFetchColumnFn = unsafe extern "C" fn(*mut c_void, *mut c_void, u32, u64) -> i32;
    type StmtStoreResultFn = unsafe extern "C" fn(*mut c_void) -> i32;
    type StmtResultMetadataFn = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
    type StmtFieldCountFn = unsafe extern "C" fn(*mut c_void) -> u32;
    type StmtAffectedRowsFn = unsafe extern "C" fn(*mut c_void) -> u64;
    type StmtCloseFn = unsafe extern "C" fn(*mut c_void);
    type StmtErrorFn = unsafe extern "C" fn(*mut c_void) -> *const u8;
    /// `MYSQL_BIND` (mariadb_stmt.h) mirrored with `#[repr(C)]` so the server sees the exact
    /// libmariadb field offsets/padding.
    #[repr(C)]
    struct MyBind {
        length: *mut u64,
        is_null: *mut i8,
        buffer: *mut c_void,
        error: *mut i8,
        row_ptr: *mut u8,
        store_param_func: *mut c_void,
        fetch_result: *mut c_void,
        skip_result: *mut c_void,
        buffer_length: u64,
        offset: u64,
        length_value: u64,
        flags: u32,
        pack_length: u32,
        buffer_type: u32,
        error_value: i8,
        is_unsigned: i8,
        long_data_used: i8,
        is_null_value: i8,
        extension: *mut c_void,
    }
    impl MyBind {
        fn zeroed() -> MyBind {
            MyBind { length: core::ptr::null_mut(), is_null: core::ptr::null_mut(), buffer: core::ptr::null_mut(),
                error: core::ptr::null_mut(), row_ptr: core::ptr::null_mut(), store_param_func: core::ptr::null_mut(),
                fetch_result: core::ptr::null_mut(), skip_result: core::ptr::null_mut(), buffer_length: 0, offset: 0,
                length_value: 0, flags: 0, pack_length: 0, buffer_type: 0, error_value: 0, is_unsigned: 0,
                long_data_used: 0, is_null_value: 0, extension: core::ptr::null_mut() }
        }
    }
    struct MyApi {
        init: MyInitFn, real_connect: MyConnectFn, real_query: MyRealQueryFn, store_result: MyStoreResultFn,
        num_fields: MyNumFieldsFn, fetch_field_direct: MyFetchFieldDirectFn, num_rows: MyNumRowsFn,
        fetch_row: MyFetchRowFn, fetch_lengths: MyFetchLengthsFn, free_result: MyFreeResultFn,
        affected_rows: MyAffectedRowsFn, error: MyErrorFn, close: MyCloseFn,
        stmt_init: StmtInitFn, stmt_prepare: StmtPrepareFn, stmt_bind_param: StmtBindParamFn,
        stmt_execute: StmtExecuteFn, stmt_bind_result: StmtBindResultFn, stmt_fetch: StmtFetchFn,
        stmt_fetch_column: StmtFetchColumnFn,
        stmt_store_result: StmtStoreResultFn, stmt_result_metadata: StmtResultMetadataFn,
        stmt_field_count: StmtFieldCountFn, stmt_affected_rows: StmtAffectedRowsFn,
        stmt_close: StmtCloseFn, stmt_error: StmtErrorFn,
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
            stmt_init: g!("mysql_stmt_init"), stmt_prepare: g!("mysql_stmt_prepare"),
            stmt_bind_param: g!("mysql_stmt_bind_param"), stmt_execute: g!("mysql_stmt_execute"),
            stmt_bind_result: g!("mysql_stmt_bind_result"), stmt_fetch: g!("mysql_stmt_fetch"),
            stmt_fetch_column: g!("mysql_stmt_fetch_column"),
            stmt_store_result: g!("mysql_stmt_store_result"), stmt_result_metadata: g!("mysql_stmt_result_metadata"),
            stmt_field_count: g!("mysql_stmt_field_count"), stmt_affected_rows: g!("mysql_stmt_affected_rows"),
            stmt_close: g!("mysql_stmt_close"), stmt_error: g!("mysql_stmt_error"),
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
        /// Execute with real server-side prepared statements (`mysql_stmt_prepare`/`bind_param`/
        /// `execute`/`bind_result`/`fetch`) so `?` parameters travel as typed binary values rather
        /// than inline SQL text.
        pub fn exec_prepared(&self, sql: &str, params: &[SqlVal]) -> Result<SqlResult, String> {
            if self.conn.is_null() { return Err(String::from("connection closed")); }
            let stmt = unsafe { (self.api.stmt_init)(self.conn) };
            if stmt.is_null() { return Err(String::from("mysql_stmt_init failed")); }
            let full = sql.as_bytes();
            let rc = unsafe { (self.api.stmt_prepare)(stmt, full.as_ptr(), full.len()) };
            if rc != 0 {
                let msg = cstr(unsafe { (self.api.stmt_error)(stmt) });
                unsafe { (self.api.stmt_close)(stmt); }
                return Err(if msg.is_empty() { String::from("prepare failed") } else { msg.trim().to_string() });
            }
            // Typed parameter storage kept alive until after execute.
            let mut int_vals: Vec<i64> = alloc::vec![0; params.len().max(1)];
            let mut dbl_vals: Vec<f64> = alloc::vec![0.0; params.len().max(1)];
            let mut str_vals: Vec<Vec<u8>> = Vec::new();
            let mut nulls: Vec<i8> = alloc::vec![0; params.len().max(1)];
            let mut lens: Vec<u64> = alloc::vec![0; params.len().max(1)];
            let mut binds: Vec<MyBind> = (0..params.len()).map(|_| MyBind::zeroed()).collect();
            for (i, p) in params.iter().enumerate() {
                let b = &mut binds[i];
                b.is_null = unsafe { nulls.as_mut_ptr().add(i) };
                b.length = unsafe { lens.as_mut_ptr().add(i) };
                match p {
                    SqlVal::Null => { unsafe { *b.is_null = 1; } b.buffer_type = 6; }
                    SqlVal::Int(v) => { int_vals[i] = *v; b.buffer_type = 8; b.buffer = unsafe { int_vals.as_mut_ptr().add(i) } as *mut c_void; b.buffer_length = 8; }
                    SqlVal::Float(v) => { dbl_vals[i] = *v; b.buffer_type = 5; b.buffer = unsafe { dbl_vals.as_mut_ptr().add(i) } as *mut c_void; b.buffer_length = 8; }
                    SqlVal::Text(t) => {
                        str_vals.push(t.as_bytes().to_vec());
                        let si = str_vals.len() - 1;
                        let buf = &mut str_vals[si];
                        b.buffer_type = 253; // MYSQL_TYPE_VAR_STRING
                        b.buffer = buf.as_mut_ptr() as *mut c_void;
                        b.buffer_length = buf.len() as u64;
                        unsafe { *lens.as_mut_ptr().add(i) = buf.len() as u64; }
                    }
                }
            }
            if !params.is_empty() {
                let r = unsafe { (self.api.stmt_bind_param)(stmt, binds.as_mut_ptr() as *mut c_void) };
                if r != 0 {
                    let msg = cstr(unsafe { (self.api.stmt_error)(stmt) });
                    unsafe { (self.api.stmt_close)(stmt); }
                    return Err(if msg.is_empty() { String::from("bind_param failed") } else { msg.trim().to_string() });
                }
            }
            let rc = unsafe { (self.api.stmt_execute)(stmt) };
            if rc != 0 {
                let msg = cstr(unsafe { (self.api.stmt_error)(stmt) });
                unsafe { (self.api.stmt_close)(stmt); }
                return Err(if msg.is_empty() { String::from("execute failed") } else { msg.trim().to_string() });
            }
            let nf = unsafe { (self.api.stmt_field_count)(stmt) } as usize;
            let mut out = SqlResult::default();
            if nf == 0 {
                out.changes = unsafe { (self.api.stmt_affected_rows)(stmt) } as i64;
                unsafe { (self.api.stmt_close)(stmt); }
                return Ok(out);
            }
            let meta = unsafe { (self.api.stmt_result_metadata)(stmt) };
            if !meta.is_null() {
                for i in 0..nf {
                    let f = unsafe { (self.api.fetch_field_direct)(meta, i as u32) };
                    let namep = if f.is_null() { core::ptr::null() } else { unsafe { *(f as *const *const u8) } };
                    out.cols.push(if namep.is_null() { alloc::format!("col{}", i + 1) } else { cstr(namep) });
                }
                unsafe { (self.api.free_result)(meta); }
            } else {
                for i in 0..nf { out.cols.push(alloc::format!("col{}", i + 1)); }
            }
            // Result bindings: every column fetched as a string buffer.
            let mut rbuf: Vec<Vec<u8>> = alloc::vec![alloc::vec![0u8; 4096]; nf];
            let mut rlen: Vec<u64> = alloc::vec![0; nf];
            let mut rnull: Vec<i8> = alloc::vec![0; nf];
            let mut rerr: Vec<i8> = alloc::vec![0; nf];
            let mut rbinds: Vec<MyBind> = (0..nf).map(|_| MyBind::zeroed()).collect();
            for i in 0..nf {
                let b = &mut rbinds[i];
                b.length = unsafe { rlen.as_mut_ptr().add(i) };
                b.is_null = unsafe { rnull.as_mut_ptr().add(i) };
                b.error = unsafe { rerr.as_mut_ptr().add(i) };
                b.buffer = rbuf[i].as_mut_ptr() as *mut c_void;
                b.buffer_length = rbuf[i].len() as u64;
                b.buffer_type = 253; // MYSQL_TYPE_VAR_STRING
            }
            let r = unsafe { (self.api.stmt_bind_result)(stmt, rbinds.as_mut_ptr() as *mut c_void) };
            if r != 0 {
                let msg = cstr(unsafe { (self.api.stmt_error)(stmt) });
                unsafe { (self.api.stmt_close)(stmt); }
                return Err(if msg.is_empty() { String::from("bind_result failed") } else { msg.trim().to_string() });
            }
            let _ = unsafe { (self.api.stmt_store_result)(stmt) };
            loop {
                let fr = unsafe { (self.api.stmt_fetch)(stmt) };
                if fr == 0 || fr == 101 { /* OK (row) or MYSQL_DATA_TRUNCATED (long value) */ }
                else if fr == 100 { break; } // MYSQL_NO_DATA
                else {
                    let msg = cstr(unsafe { (self.api.stmt_error)(stmt) });
                    unsafe { (self.api.stmt_close)(stmt); }
                    return Err(if msg.is_empty() { alloc::format!("fetch failed ({})", fr) } else { msg.trim().to_string() });
                }
                let mut row: Vec<SqlVal> = Vec::with_capacity(nf);
                for i in 0..nf {
                    if rnull[i] != 0 { row.push(SqlVal::Null); continue; }
                    if rerr[i] != 0 {
                        // Value longer than the bound buffer: fetch it with mysql_stmt_fetch_column
                        // into a right-sized buffer.
                        let need = (rlen[i] as usize).max(rbuf[i].len() + 1);
                        rbuf[i].resize(need, 0);
                        rbinds[i].buffer = rbuf[i].as_mut_ptr() as *mut c_void;
                        rbinds[i].buffer_length = rbuf[i].len() as u64;
                        let fc = unsafe { (self.api.stmt_fetch_column)(stmt, &mut rbinds[i] as *mut MyBind as *mut c_void, i as u32, 0) };
                        if fc != 0 {
                            let msg = cstr(unsafe { (self.api.stmt_error)(stmt) });
                            unsafe { (self.api.stmt_close)(stmt); }
                            return Err(if msg.is_empty() { String::from("fetch_column failed") } else { msg.trim().to_string() });
                        }
                    }
                    let n = (rlen[i] as usize).min(rbuf[i].len());
                    let txt = String::from_utf8_lossy(&rbuf[i][..n]).into_owned();
                    let v = if let Ok(iv) = txt.parse::<i64>() { SqlVal::Int(iv) }
                            else if let Ok(fv) = txt.parse::<f64>() { SqlVal::Float(fv) }
                            else { SqlVal::Text(txt) };
                    row.push(v);
                }
                out.rows.push(row);
            }
            unsafe { (self.api.stmt_close)(stmt); }
            Ok(out)
        }

        pub fn exec(&self, sql: &str, params: &[SqlVal]) -> Result<SqlResult, String> {
            if self.conn.is_null() { return Err(String::from("connection closed")); }
            // Parameterized statements run as server-side prepared statements (typed binary params).
            if !params.is_empty() { return self.exec_prepared(sql, params); }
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

    // ---- H2 **native JDBC driver** bridge: `jdbc:h2:...` ----
    // A small Java helper (`H2Mini`) is compiled once into `~/.cache/easy-jdbc/h2mini/` and runs
    // each statement through the real H2 JDBC driver (`org.h2.Driver`); rows travel back over
    // stdin/stdout with a plain text protocol, so the execution engine is H2 itself (not a
    // PostgreSQL wire-protocol emulation and not SQLite).
    pub struct H2Db {
        // Interior mutability so `Db::exec(&self, ..)` (used by metadata code and the shared
        // statement path) can write to the helper process while keeping `&Db` callers simple.
        inner: std::cell::RefCell<H2Inner>,
    }
    struct H2Inner {
        child: std::process::Child,
        stdin: std::process::ChildStdin,
        stdout: std::io::BufReader<std::process::ChildStdout>,
    }
    unsafe impl Send for H2Db {}
    fn h2_cache_dir() -> String { String::from("/root/.cache/easy-jdbc/h2mini") }
    fn ensure_h2_mini() -> Result<(String, String), String> {
        let dir = h2_cache_dir();
        let _ = std::fs::create_dir_all(&dir);
        let class = alloc::format!("{}/H2Mini.class", dir);
        let java_bin = std::env::var("EASY_JAVA").unwrap_or_else(|_| String::from("java"));
        if std::path::Path::new(&class).exists() { return Ok((dir, java_bin)); }
        let src = alloc::format!("{}/H2Mini.java", dir);
        const SRC: &str = r#"
import java.sql.*;
import java.util.*;
public class H2Mini {
  public static void main(String[] args) throws Exception {
    String url = args[0], user = args[1], pass = args[2];
    Connection c = DriverManager.getConnection(url, user, pass);
    Scanner in = new Scanner(System.in);
    while (in.hasNextLine()) {
      String line = in.nextLine();
      if (line.equals("QUIT")) break;
      String[] parts = line.split("\u0001", -1);
      String sql = parts[0];
      try {
        PreparedStatement ps = c.prepareStatement(sql);
        for (int i = 1; i < parts.length; i++) {
          if (parts[i].equals("\u0002NULL")) ps.setObject(i, null);
          else if (parts[i].startsWith("\u0002I")) ps.setLong(i, Long.parseLong(parts[i].substring(2)));
          else if (parts[i].startsWith("\u0002D")) ps.setDouble(i, Double.parseDouble(parts[i].substring(2)));
          else ps.setString(i, parts[i].substring(1));
        }
        boolean has = ps.execute();
        if (has) {
          ResultSet rs = ps.getResultSet();
          ResultSetMetaData md = rs.getMetaData();
          int nc = md.getColumnCount();
          StringBuilder cols = new StringBuilder();
          for (int i = 1; i <= nc; i++) { if (i > 1) cols.append("\u0001"); cols.append(md.getColumnLabel(i)); }
          List<String[]> rows = new ArrayList<>();
          while (rs.next()) {
            String[] row = new String[nc];
            for (int i = 1; i <= nc; i++) { Object o = rs.getObject(i); row[i-1] = (o == null) ? "\u0002NULL" : o.toString(); }
            rows.add(row);
          }
          System.out.println("ROWS\u0001" + cols);
          for (String[] r : rows) System.out.println("ROW\u0001" + String.join("\u0001", r));
          System.out.println("END");
        } else {
          System.out.println("UPD\u0001" + ps.getUpdateCount());
        }
      } catch (Exception e) {
        String m = e.getMessage();
        if (m == null) m = e.getClass().getName();
        System.out.println("ERR\u0001" + m.replace("\n", " "));
      }
      System.out.flush();
    }
    c.close();
  }
}
"#;
        std::fs::write(&src, SRC.as_bytes()).map_err(|e| alloc::format!("write H2Mini.java: {}", e))?;
        let h2jar = h2_jar_path().ok_or_else(|| String::from("H2 JDBC driver jar not found"))?;
        let out = std::process::Command::new("javac").args(["-cp", &h2jar, "-d", &dir, &src]).output().map_err(|e| alloc::format!("javac: {}", e))?;
        if !out.status.success() {
            return Err(alloc::format!("H2Mini compile failed: {}", String::from_utf8_lossy(&out.stderr)));
        }
        Ok((dir, java_bin))
    }
    fn h2_jar_path() -> Option<String> {
        if let Ok(p) = std::env::var("EASY_H2_JDBC_JAR") { if std::path::Path::new(&p).exists() { return Some(p); } }
        for d in ["/root/.cache/easy-jdbc", "/tmp"] {
            if let Ok(rd) = std::fs::read_dir(d) {
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().to_string();
                    if name.starts_with("h2-") && name.ends_with(".jar") && !name.contains("sources") {
                        return Some(e.path().to_string_lossy().to_string());
                    }
                }
            }
        }
        None
    }
    impl H2Db {
        pub fn open(url: &str, user: &str, pass: &str) -> Result<H2Db, String> {
            let (dir, java_bin) = ensure_h2_mini()?;
            let h2jar = h2_jar_path().ok_or_else(|| String::from("H2 JDBC driver jar not found"))?;
            let cp = alloc::format!("{}:{}", h2jar, dir);
            let mut child = std::process::Command::new(&java_bin)
                .args(["-cp", &cp, "H2Mini", url, user, pass])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .map_err(|e| alloc::format!("spawn H2Mini: {}", e))?;
            let stdin = child.stdin.take().ok_or_else(|| String::from("H2Mini stdin"))?;
            let stdout = std::io::BufReader::new(child.stdout.take().ok_or_else(|| String::from("H2Mini stdout"))?);
            Ok(H2Db { inner: std::cell::RefCell::new(H2Inner { child, stdin, stdout }) })
        }
        fn send(&self, sql: &str, params: &[SqlVal]) -> Result<SqlResult, String> {
            use std::io::{BufRead, Write};
            let mut h2 = self.inner.borrow_mut();
            let mut line = String::from(sql);
            for p in params {
                line.push('\u{1}');
                match p {
                    SqlVal::Null => line.push_str("\u{2}NULL"),
                    SqlVal::Int(v) => { line.push_str("\u{2}I"); line.push_str(&alloc::format!("{}", v)); }
                    SqlVal::Float(v) => { line.push_str("\u{2}D"); line.push_str(&alloc::format!("{}", v)); }
                    SqlVal::Text(t) => { line.push('s'); line.push_str(t); }
                }
            }
            writeln!(h2.stdin, "{}", line).map_err(|e| alloc::format!("H2 send: {}", e))?;
            h2.stdin.flush().ok();
            let mut resp = String::new();
            h2.stdout.read_line(&mut resp).map_err(|e| alloc::format!("H2 recv: {}", e))?;
            let resp = resp.trim_end_matches(['\r', '\n']);
            if resp.is_empty() { return Err(String::from("H2 connection closed")); }
            let parts: Vec<&str> = resp.split('\u{1}').collect();
            match parts.first().copied().unwrap_or("") {
                "ERR" => Err(parts.get(1).copied().unwrap_or("H2 error").to_string()),
                "UPD" => { let n = parts.get(1).and_then(|x| x.parse::<i64>().ok()).unwrap_or(0); Ok(SqlResult { cols: Vec::new(), rows: Vec::new(), changes: n }) }
                "ROWS" => {
                    let mut out = SqlResult::default();
                    // `ROWS<US>col1<US>col2...`: the column labels are all fields after `ROWS`.
                    for c in parts.iter().skip(1) { if !c.is_empty() { out.cols.push(String::from(*c)); } }
                    loop {
                        let mut rl = String::new();
                        let n = h2.stdout.read_line(&mut rl).map_err(|e| alloc::format!("H2 recv: {}", e))?;
                        if n == 0 { return Err(String::from("H2 connection closed mid-rows")); }
                        let rl = rl.trim_end_matches(['\r', '\n']);
                        if rl == "END" { break; }
                        let p: Vec<&str> = rl.split('\u{1}').collect();
                        if p.first().copied() == Some("ROW") {
                            let mut row: Vec<SqlVal> = Vec::new();
                            for cell in p.iter().skip(1) {
                                if *cell == "\u{2}NULL" { row.push(SqlVal::Null); continue; }
                                let v = if let Ok(iv) = cell.parse::<i64>() { SqlVal::Int(iv) }
                                        else if let Ok(fv) = cell.parse::<f64>() { SqlVal::Float(fv) }
                                        else { SqlVal::Text(cell.to_string()) };
                                row.push(v);
                            }
                            out.rows.push(row);
                        }
                    }
                    Ok(out)
                }
                other => Err(alloc::format!("H2 protocol error: {}", other)),
            }
        }
        pub fn close(&mut self) {
            use std::io::Write;
            let mut h2 = self.inner.borrow_mut();
            let _ = writeln!(h2.stdin, "QUIT");
            let _ = h2.stdin.flush();
            let _ = h2.child.wait();
        }
    }
    pub enum Db { Sqlite(SqliteDb), Pg(PgDb), Mysql(MysqlDb), H2(H2Db) }
    unsafe impl Send for Db {}
    impl Db {
        pub fn open(path: &str) -> Result<Db, String> { Ok(Db::Sqlite(SqliteDb::open(path)?)) }
        pub fn close(&mut self) { match self { Db::Sqlite(d) => d.close(), Db::Pg(d) => d.close(), Db::Mysql(d) => d.close(), Db::H2(d) => d.close() } }
        pub fn exec(&self, sql: &str, params: &[SqlVal]) -> Result<SqlResult, String> { match self { Db::Sqlite(d) => d.exec(sql, params), Db::Pg(d) => d.exec(sql, params), Db::Mysql(d) => d.exec(sql, params), Db::H2(d) => d.send(sql, params) } }
        pub fn exec_mut(&mut self, sql: &str, params: &[SqlVal]) -> Result<SqlResult, String> { self.exec(sql, params) }
        pub fn product_name(&self) -> &'static str { match self { Db::Sqlite(_) => "SQLite", Db::Pg(d) => d.kind, Db::Mysql(_) => "MariaDB", Db::H2(_) => "H2" } }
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
    if url.starts_with("jdbc:h2:") {
        // `jdbc:h2:<target>` with optional `;USER=x;PASSWORD=y` overrides; defaults sa/"".
        let mut u = String::from("sa");
        let mut p = String::new();
        for seg in url.split(';') {
            if let Some(v) = seg.strip_prefix("USER=") { u = String::from(v); }
            if let Some(v) = seg.strip_prefix("PASSWORD=") { p = String::from(v); }
        }
        #[cfg(not(target_arch = "wasm32"))]
        { return Ok(Db::H2(imp::H2Db::open(url, &u, &p)?)); }
        #[cfg(target_arch = "wasm32")]
        { let _ = (url, u, p); return Err(String::from("H2 unavailable on wasm")); }
    }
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
