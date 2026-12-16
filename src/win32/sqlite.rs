use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::Path;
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

const DLL_WINSQLITE3: &[u16] = &[
    b'w' as u16, b'i' as u16, b'n' as u16, b's' as u16, b'q' as u16, b'l' as u16, b'i' as u16,
    b't' as u16, b'e' as u16, b'3' as u16, b'.' as u16, b'd' as u16, b'l' as u16, b'l' as u16, 0,
];

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryW(lp_lib_file_name: *const u16) -> isize;
    fn GetProcAddress(h_module: isize, lp_proc_name: *const u8) -> *const c_void;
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
type FnBindText = unsafe extern "C" fn(*mut c_void, c_int, *const c_char, c_int, isize) -> c_int;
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

unsafe fn load_sym<T>(h_mod: isize, name: &[u8]) -> Option<T> {
    let ptr = GetProcAddress(h_mod, name.as_ptr());
    if ptr.is_null() {
        return None;
    }
    Some(std::mem::transmute_copy(&ptr))
}

fn sqlite_api() -> Option<&'static SqliteApi> {
    SQLITE_API
        .get_or_init(|| unsafe {
            let h_mod = LoadLibraryW(DLL_WINSQLITE3.as_ptr());
            if h_mod == 0 {
                return None;
            }
            Some(SqliteApi {
                open_v2: load_sym(h_mod, b"sqlite3_open_v2\0")?,
                close_v2: load_sym(h_mod, b"sqlite3_close_v2\0")?,
                busy_timeout: load_sym(h_mod, b"sqlite3_busy_timeout\0")?,
                prepare_v2: load_sym(h_mod, b"sqlite3_prepare_v2\0")?,
                step: load_sym(h_mod, b"sqlite3_step\0")?,
                finalize: load_sym(h_mod, b"sqlite3_finalize\0")?,
                bind_text: load_sym(h_mod, b"sqlite3_bind_text\0")?,
                bind_int64: load_sym(h_mod, b"sqlite3_bind_int64\0")?,
                column_count: load_sym(h_mod, b"sqlite3_column_count\0")?,
                column_name: load_sym(h_mod, b"sqlite3_column_name\0")?,
                column_type: load_sym(h_mod, b"sqlite3_column_type\0")?,
                column_int64: load_sym(h_mod, b"sqlite3_column_int64\0")?,
                column_double: load_sym(h_mod, b"sqlite3_column_double\0")?,
                column_text: load_sym(h_mod, b"sqlite3_column_text\0")?,
                column_blob: load_sym(h_mod, b"sqlite3_column_blob\0")?,
                column_bytes: load_sym(h_mod, b"sqlite3_column_bytes\0")?,
                errmsg: load_sym(h_mod, b"sqlite3_errmsg\0")?,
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
            unsafe {
                (self.finalize)(self.stmt);
            }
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
            unsafe {
                (self.api.close_v2)(self.db);
            }
            self.db = std::ptr::null_mut();
        }
    }
}

impl SqliteDb {
    pub fn open_readonly(path: &Path) -> Option<SqliteDb> {
        let api = sqlite_api()?;
        let raw_path = path.to_string_lossy();
        let clean_path = crate::utils::strip_win_extended_prefix(&raw_path);
        let c_path = CString::new(clean_path.as_bytes()).ok()?;

        let mut db: *mut c_void = std::ptr::null_mut();
        let rc = unsafe {
            (api.open_v2)(
                c_path.as_ptr(),
                &mut db,
                SQLITE_OPEN_READONLY,
                std::ptr::null(),
            )
        };
        if rc != SQLITE_OK || db.is_null() {
            if !db.is_null() {
                unsafe {
                    (api.close_v2)(db);
                }
            }
            return None;
        }
        unsafe {
            (api.busy_timeout)(db, 150);
        }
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
        let mut stmt: *mut c_void = std::ptr::null_mut();
        let rc = unsafe {
            (self.api.prepare_v2)(
                self.db,
                c_sql.as_ptr(),
                sql.len() as c_int,
                &mut stmt,
                std::ptr::null_mut(),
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
            let bind_rc = unsafe {
                match param {
                    SqlParam::Text(s) => (self.api.bind_text)(
                        stmt,
                        idx,
                        s.as_ptr() as *const c_char,
                        s.len() as c_int,
                        SQLITE_TRANSIENT,
                    ),
                    SqlParam::Int(n) => (self.api.bind_int64)(stmt, idx, *n),
                }
            };
            if bind_rc != SQLITE_OK {
                return Err(self.last_error());
            }
        }

        let col_count = unsafe { (self.api.column_count)(stmt) };
        let mut col_names = Vec::with_capacity(col_count.max(0) as usize);
        for c in 0..col_count {
            let name = unsafe {
                let ptr = (self.api.column_name)(stmt, c);
                if ptr.is_null() {
                    format!("col{}", c)
                } else {
                    CStr::from_ptr(ptr).to_string_lossy().into_owned()
                }
            };
            col_names.push(name);
        }

        let mut rows = Vec::new();
        loop {
            let step_rc = unsafe { (self.api.step)(stmt) };
            match step_rc {
                SQLITE_ROW => {
                    let mut row = Vec::with_capacity(col_names.len());
                    for (idx, col_name) in col_names.iter().enumerate() {
                        let c = idx as c_int;
                        let col_type = unsafe { (self.api.column_type)(stmt, c) };
                        let val = unsafe {
                            match col_type {
                                SQLITE_INTEGER => SqlValue::Int((self.api.column_int64)(stmt, c)),
                                SQLITE_FLOAT => SqlValue::Float((self.api.column_double)(stmt, c)),
                                SQLITE_TEXT => {
                                    let ptr = (self.api.column_text)(stmt, c);
                                    let len = (self.api.column_bytes)(stmt, c);
                                    if ptr.is_null() || len <= 0 {
                                        SqlValue::Text(String::new())
                                    } else {
                                        let bytes = std::slice::from_raw_parts(ptr, len as usize);
                                        SqlValue::Text(
                                            String::from_utf8_lossy(bytes).into_owned(),
                                        )
                                    }
                                }
                                SQLITE_BLOB => {
                                    let ptr = (self.api.column_blob)(stmt, c);
                                    let len = (self.api.column_bytes)(stmt, c);
                                    if ptr.is_null() || len <= 0 {
                                        SqlValue::Blob(Vec::new())
                                    } else {
                                        let bytes = std::slice::from_raw_parts(ptr, len as usize);
                                        SqlValue::Blob(bytes.to_vec())
                                    }
                                }
                                SQLITE_NULL | _ => SqlValue::Null,
                            }
                        };
                        row.push((col_name.clone(), val));
                    }
                    rows.push(row);
                }
                SQLITE_DONE => break,
                _ => return Err(self.last_error()),
            }
        }
        Ok(rows)
    }

    #[cfg(test)]
    pub fn exec_test_sql(path: &Path, stmts: &[&str]) {
        let api = sqlite_api().expect("winsqlite3.dll available");
        let c_path = CString::new(path.to_string_lossy().as_bytes()).unwrap();
        unsafe {
            let mut db: *mut c_void = std::ptr::null_mut();
            let rc = (api.open_v2)(c_path.as_ptr(), &mut db, 6, std::ptr::null());
            assert_eq!(rc, SQLITE_OK);
            for sql in stmts {
                let cs = CString::new(*sql).unwrap();
                let mut stmt: *mut c_void = std::ptr::null_mut();
                assert_eq!(
                    (api.prepare_v2)(db, cs.as_ptr(), -1, &mut stmt, std::ptr::null_mut()),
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
        row.iter().find(|(k, _)| k == col).map(|(_, v)| v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_and_query_readonly_db() {
        let api = sqlite_api().expect("winsqlite3.dll should load");
        let tmp = std::env::temp_dir().join(format!(
            "uw_sqlite_test_{}.db",
            crate::win32::crypto::random_uuid_v4()
        ));
        let c_path = CString::new(tmp.to_string_lossy().as_bytes()).unwrap();

        // Create and populate test DB using winsqlite3 directly (SQLITE_OPEN_READWRITE | CREATE = 6)
        unsafe {
            let mut db: *mut c_void = std::ptr::null_mut();
            let rc = (api.open_v2)(c_path.as_ptr(), &mut db, 6, std::ptr::null());
            assert_eq!(rc, SQLITE_OK);
            let exec_one = |sql: &str| {
                let cs = CString::new(sql).unwrap();
                let mut stmt: *mut c_void = std::ptr::null_mut();
                assert_eq!(
                    (api.prepare_v2)(db, cs.as_ptr(), -1, &mut stmt, std::ptr::null_mut()),
                    SQLITE_OK
                );
                assert_eq!((api.step)(stmt), SQLITE_DONE);
                (api.finalize)(stmt);
            };
            exec_one("CREATE TABLE items (id INTEGER, name TEXT, score REAL, raw BLOB, empty TEXT);");
            exec_one("INSERT INTO items VALUES (1, 'alpha', 3.5, X'CAFE', NULL);");
            exec_one("INSERT INTO items VALUES (2, 'beta', 7.25, X'BEEF', 'ok');");
            (api.close_v2)(db);
        }

        let ro = SqliteDb::open_readonly(&tmp).expect("open_readonly");
        let rows = ro
            .query_rows(
                "SELECT id, name, score, raw, empty FROM items WHERE name = ? AND id >= ?",
                &[SqlParam::Text("alpha"), SqlParam::Int(1)],
            )
            .expect("query_rows");
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(SqliteDb::row_get(row, "id").and_then(|v| v.as_i64()), Some(1));
        assert_eq!(
            SqliteDb::row_get(row, "name").and_then(|v| v.as_str()),
            Some("alpha")
        );
        assert_eq!(
            SqliteDb::row_get(row, "score").and_then(|v| v.as_f64()),
            Some(3.5)
        );
        assert_eq!(
            SqliteDb::row_get(row, "raw"),
            Some(&SqlValue::Blob(vec![0xCA, 0xFE]))
        );
        assert_eq!(SqliteDb::row_get(row, "empty"), Some(&SqlValue::Null));

        drop(ro);
        let _ = std::fs::remove_file(&tmp);
    }
}
