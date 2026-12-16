//! Unified read-only SQLite3 wrapper:
//! - Windows: `winsqlite3.dll` via `crate::win32::sqlite`
//! - macOS: `/usr/lib/libsqlite3.dylib` via `dlopen`
//! - Linux: `libsqlite3.so.0` / `libsqlite3.so` via `dlopen`

#[cfg(windows)]
pub use crate::win32::sqlite::{SqlParam, SqlValue, SqliteDb};

#[cfg(not(windows))]
mod unix_sqlite {
    use std::ffi::{c_char, c_int, c_void, CStr, CString};
    use std::path::Path;
    use std::ptr::null_mut;
    use std::sync::OnceLock;

    const SQLITE_OK: c_int = 0;
    const SQLITE_ROW: c_int = 100;
    const SQLITE_DONE: c_int = 101;

    const SQLITE_INTEGER: c_int = 1;
    const SQLITE_FLOAT: c_int = 2;
    const SQLITE_TEXT: c_int = 3;
    const SQLITE_BLOB: c_int = 4;
    const SQLITE_NULL: c_int = 5;

    const SQLITE_OPEN_READONLY: c_int = 1;
    const SQLITE_TRANSIENT: isize = -1;
    const RTLD_NOW: c_int = 2;

    extern "C" {
        fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    type FnOpenV2 =
        unsafe extern "C" fn(*const c_char, *mut *mut c_void, c_int, *const c_char) -> c_int;
    type FnCloseV2 = unsafe extern "C" fn(*mut c_void) -> c_int;
    type FnBusyTimeout = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
    type FnPrepareV2 = unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        c_int,
        *mut *mut c_void,
        *mut *const c_char,
    ) -> c_int;
    type FnStep = unsafe extern "C" fn(*mut c_void) -> c_int;
    type FnFinalize = unsafe extern "C" fn(*mut c_void) -> c_int;
    type FnBindText =
        unsafe extern "C" fn(*mut c_void, c_int, *const c_char, c_int, isize) -> c_int;
    type FnBindInt64 = unsafe extern "C" fn(*mut c_void, c_int, i64) -> c_int;
    type FnColumnCount = unsafe extern "C" fn(*mut c_void) -> c_int;
    type FnColumnName = unsafe extern "C" fn(*mut c_void, c_int) -> *const c_char;
    type FnColumnType = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
    type FnColumnInt64 = unsafe extern "C" fn(*mut c_void, c_int) -> i64;
    type FnColumnDouble = unsafe extern "C" fn(*mut c_void, c_int) -> f64;
    type FnColumnText = unsafe extern "C" fn(*mut c_void, c_int) -> *const u8;
    type FnColumnBlob = unsafe extern "C" fn(*mut c_void, c_int) -> *const u8;
    type FnColumnBytes = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
    type FnErrmsg = unsafe extern "C" fn(*mut c_void) -> *const c_char;

    #[derive(Copy, Clone)]
    struct SqliteApi {
        open_v2: FnOpenV2,
        close_v2: FnCloseV2,
        busy_timeout: FnBusyTimeout,
        prepare_v2: FnPrepareV2,
        step: FnStep,
        finalize: FnFinalize,
        bind_text: FnBindText,
        bind_int64: FnBindInt64,
        column_count: FnColumnCount,
        column_name: FnColumnName,
        column_type: FnColumnType,
        column_int64: FnColumnInt64,
        column_double: FnColumnDouble,
        column_text: FnColumnText,
        column_blob: FnColumnBlob,
        column_bytes: FnColumnBytes,
        errmsg: FnErrmsg,
    }

    static SQLITE_API: OnceLock<Option<SqliteApi>> = OnceLock::new();

    unsafe fn load_sym<T>(handle: *mut c_void, name: &[u8]) -> Option<T> {
        let ptr = dlsym(handle, name.as_ptr() as *const c_char);
        if ptr.is_null() {
            return None;
        }
        Some(std::mem::transmute_copy(&ptr))
    }

    fn sqlite_api() -> Option<&'static SqliteApi> {
        SQLITE_API
            .get_or_init(|| unsafe {
                let libs: &[&[u8]] = if cfg!(target_os = "macos") {
                    &[b"/usr/lib/libsqlite3.dylib\0", b"libsqlite3.dylib\0"]
                } else {
                    &[b"libsqlite3.so.0\0", b"libsqlite3.so\0"]
                };
                let mut h = null_mut();
                for lib in libs {
                    h = dlopen(lib.as_ptr() as *const c_char, RTLD_NOW);
                    if !h.is_null() {
                        break;
                    }
                }
                if h.is_null() {
                    return None;
                }
                Some(SqliteApi {
                    open_v2: load_sym(h, b"sqlite3_open_v2\0")?,
                    close_v2: load_sym(h, b"sqlite3_close_v2\0")?,
                    busy_timeout: load_sym(h, b"sqlite3_busy_timeout\0")?,
                    prepare_v2: load_sym(h, b"sqlite3_prepare_v2\0")?,
                    step: load_sym(h, b"sqlite3_step\0")?,
                    finalize: load_sym(h, b"sqlite3_finalize\0")?,
                    bind_text: load_sym(h, b"sqlite3_bind_text\0")?,
                    bind_int64: load_sym(h, b"sqlite3_bind_int64\0")?,
                    column_count: load_sym(h, b"sqlite3_column_count\0")?,
                    column_name: load_sym(h, b"sqlite3_column_name\0")?,
                    column_type: load_sym(h, b"sqlite3_column_type\0")?,
                    column_int64: load_sym(h, b"sqlite3_column_int64\0")?,
                    column_double: load_sym(h, b"sqlite3_column_double\0")?,
                    column_text: load_sym(h, b"sqlite3_column_text\0")?,
                    column_blob: load_sym(h, b"sqlite3_column_blob\0")?,
                    column_bytes: load_sym(h, b"sqlite3_column_bytes\0")?,
                    errmsg: load_sym(h, b"sqlite3_errmsg\0")?,
                })
            })
            .as_ref()
    }

    pub enum SqlParam<'a> {
        Text(&'a str),
        Int(i64),
    }

    #[derive(Clone, Debug, PartialEq)]
    pub enum SqlValue {
        Null,
        Int(i64),
        Float(f64),
        Text(String),
        Blob(Vec<u8>),
    }

    impl SqlValue {
        pub fn as_str(&self) -> Option<&str> {
            match self {
                SqlValue::Text(s) => Some(s.as_str()),
                _ => None,
            }
        }

        pub fn as_i64(&self) -> Option<i64> {
            match self {
                SqlValue::Int(n) => Some(*n),
                SqlValue::Float(f) if f.is_finite() => Some(*f as i64),
                _ => None,
            }
        }

        pub fn as_f64(&self) -> Option<f64> {
            match self {
                SqlValue::Float(f) if f.is_finite() => Some(*f),
                SqlValue::Int(n) => Some(*n as f64),
                _ => None,
            }
        }
    }

    struct StmtGuard {
        stmt: *mut c_void,
        finalize: FnFinalize,
    }

    impl Drop for StmtGuard {
        fn drop(&mut self) {
            if !self.stmt.is_null() {
                unsafe { (self.finalize)(self.stmt) };
            }
        }
    }

    pub struct SqliteDb {
        db: *mut c_void,
        api: &'static SqliteApi,
    }

    unsafe impl Send for SqliteDb {}

    impl Drop for SqliteDb {
        fn drop(&mut self) {
            if !self.db.is_null() {
                unsafe { (self.api.close_v2)(self.db) };
                self.db = null_mut();
            }
        }
    }

    impl SqliteDb {
        pub fn open_readonly(path: &Path) -> Option<SqliteDb> {
            let api = sqlite_api()?;
            let c_path = CString::new(path.to_string_lossy().as_bytes()).ok()?;
            let mut db: *mut c_void = null_mut();
            let rc = unsafe {
                (api.open_v2)(c_path.as_ptr(), &mut db, SQLITE_OPEN_READONLY, std::ptr::null())
            };
            if rc != SQLITE_OK || db.is_null() {
                if !db.is_null() {
                    unsafe { (api.close_v2)(db) };
                }
                return None;
            }
            unsafe { (api.busy_timeout)(db, 150) };
            Some(SqliteDb { db, api })
        }

        fn last_error(&self) -> String {
            unsafe {
                let p = (self.api.errmsg)(self.db);
                if p.is_null() {
                    "sqlite error".to_string()
                } else {
                    CStr::from_ptr(p).to_string_lossy().into_owned()
                }
            }
        }

        pub fn query_rows(
            &self,
            sql: &str,
            params: &[SqlParam<'_>],
        ) -> Result<Vec<Vec<(String, SqlValue)>>, String> {
            let c_sql = CString::new(sql).map_err(|_| "SQL contains NUL byte".to_string())?;
            let mut stmt: *mut c_void = null_mut();
            let rc = unsafe {
                (self.api.prepare_v2)(
                    self.db,
                    c_sql.as_ptr(),
                    sql.len() as c_int,
                    &mut stmt,
                    null_mut(),
                )
            };
            if rc != SQLITE_OK {
                return Err(self.last_error());
            }
            if stmt.is_null() {
                return Ok(Vec::new());
            }
            let _guard = StmtGuard {
                stmt,
                finalize: self.api.finalize,
            };

            for (i, param) in params.iter().enumerate() {
                let idx = (i + 1) as c_int;
                let bind_rc = match param {
                    SqlParam::Text(s) => unsafe {
                        (self.api.bind_text)(
                            stmt,
                            idx,
                            s.as_ptr() as *const c_char,
                            s.len() as c_int,
                            SQLITE_TRANSIENT,
                        )
                    },
                    SqlParam::Int(v) => unsafe { (self.api.bind_int64)(stmt, idx, *v) },
                };
                if bind_rc != SQLITE_OK {
                    return Err(self.last_error());
                }
            }

            let col_count = unsafe { (self.api.column_count)(stmt) }.max(0) as usize;
            let mut col_names = Vec::with_capacity(col_count);
            for c in 0..col_count {
                let name_ptr = unsafe { (self.api.column_name)(stmt, c as c_int) };
                let name = if name_ptr.is_null() {
                    format!("col_{}", c)
                } else {
                    unsafe { CStr::from_ptr(name_ptr).to_string_lossy().into_owned() }
                };
                col_names.push(name);
            }

            let mut rows = Vec::new();
            loop {
                let step_rc = unsafe { (self.api.step)(stmt) };
                if step_rc == SQLITE_DONE {
                    break;
                }
                if step_rc != SQLITE_ROW {
                    return Err(self.last_error());
                }
                let mut row = Vec::with_capacity(col_count);
                for (c, name) in col_names.iter().enumerate() {
                    let ci = c as c_int;
                    let typ = unsafe { (self.api.column_type)(stmt, ci) };
                    let val = match typ {
                        SQLITE_INTEGER => SqlValue::Int(unsafe { (self.api.column_int64)(stmt, ci) }),
                        SQLITE_FLOAT => SqlValue::Float(unsafe { (self.api.column_double)(stmt, ci) }),
                        SQLITE_TEXT => {
                            let ptr = unsafe { (self.api.column_text)(stmt, ci) };
                            let len = unsafe { (self.api.column_bytes)(stmt, ci) }.max(0) as usize;
                            if ptr.is_null() || len == 0 {
                                SqlValue::Text(String::new())
                            } else {
                                let bytes = unsafe { std::slice::from_raw_parts(ptr, len) };
                                SqlValue::Text(String::from_utf8_lossy(bytes).into_owned())
                            }
                        }
                        SQLITE_BLOB => {
                            let ptr = unsafe { (self.api.column_blob)(stmt, ci) };
                            let len = unsafe { (self.api.column_bytes)(stmt, ci) }.max(0) as usize;
                            if ptr.is_null() || len == 0 {
                                SqlValue::Blob(Vec::new())
                            } else {
                                SqlValue::Blob(unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec())
                            }
                        }
                        SQLITE_NULL | _ => SqlValue::Null,
                    };
                    row.push((name.clone(), val));
                }
                rows.push(row);
            }
            Ok(rows)
        }

        #[cfg(test)]
        pub fn exec_test_sql(path: &Path, stmts: &[&str]) {
            let api = sqlite_api().expect("libsqlite3 available");
            let c_path = CString::new(path.to_string_lossy().as_bytes()).unwrap();
            unsafe {
                let mut db: *mut c_void = null_mut();
                let rc = (api.open_v2)(c_path.as_ptr(), &mut db, 6, null_mut());
                assert_eq!(rc, SQLITE_OK);
                for sql in stmts {
                    let cs = CString::new(*sql).unwrap();
                    let mut stmt: *mut c_void = null_mut();
                    assert_eq!(
                        (api.prepare_v2)(db, cs.as_ptr(), -1, &mut stmt, null_mut()),
                        SQLITE_OK
                    );
                    let step_rc = (api.step)(stmt);
                    assert!(step_rc == SQLITE_DONE || step_rc == SQLITE_ROW);
                    (api.finalize)(stmt);
                }
                (api.close_v2)(db);
            }
        }

        pub fn row_get<'a>(row: &'a [(String, SqlValue)], col: &str) -> Option<&'a SqlValue> {
            row.iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(col))
                .map(|(_, v)| v)
        }
    }
}

#[cfg(not(windows))]
pub use unix_sqlite::{SqlParam, SqlValue, SqliteDb};
