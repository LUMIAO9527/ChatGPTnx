//! Read-only SQLite access for the desktop service.
//!
//! The Windows build loads the operating-system `winsqlite3.dll` dynamically
//! with `LoadLibraryW`/`GetProcAddress`; there is no crates.io dependency and
//! no writable fallback. Every connection is opened with
//! `SQLITE_OPEN_READONLY | SQLITE_OPEN_URI`, a 250 ms busy timeout, and
//! `PRAGMA query_only = ON`, verified through `sqlite3_db_readonly("main")`.
//! Live WAL reads use an existing read-only shared memory file. A database without sidecars
//! can be read with `immutable` while a Windows file handle excludes writers.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};

pub const BUSY_TIMEOUT_MS: u32 = 250;

/// Errors returned by the read-only SQLite boundary.
///
/// `Busy`, `Locked`, and `WalUnavailable` are deliberately distinct so an
/// ownership check can fail closed as `Unknown` without falling back to a
/// read-write connection. `Unavailable` means the system SQLite library or the
/// platform integration itself is unavailable and must be reported explicitly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SqliteError {
    Unavailable(String),
    InvalidPath(String),
    NotFound(String),
    Busy(String),
    Locked(String),
    WalUnavailable(String),
    Schema(String),
    Sqlite(String),
    Io(String),
}

impl SqliteError {
    pub fn is_unavailable(&self) -> bool {
        matches!(self, Self::Unavailable(_))
    }

    /// True when the caller must fail closed rather than treat a database as
    /// empty/inactive (WAL sidecar unavailable or a lock/busy timeout).
    pub fn is_unknown(&self) -> bool {
        matches!(
            self,
            Self::Busy(_) | Self::Locked(_) | Self::WalUnavailable(_)
        )
    }

    pub fn is_schema(&self) -> bool {
        matches!(self, Self::Schema(_))
    }
}

impl fmt::Display for SqliteError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unavailable(message)
            | Self::InvalidPath(message)
            | Self::NotFound(message)
            | Self::Busy(message)
            | Self::Locked(message)
            | Self::WalUnavailable(message)
            | Self::Schema(message)
            | Self::Sqlite(message)
            | Self::Io(message) => formatter.write_str(message),
        }
    }
}

impl std::error::Error for SqliteError {}

/// One bound SQLite value.
#[derive(Debug, Clone, PartialEq)]
pub enum SqlValue {
    Null,
    Integer(i64),
    Real(f64),
    Text(String),
    Blob(Vec<u8>),
}

impl SqlValue {
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Integer(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Integer(value) => Some(*value as f64),
            Self::Real(value) if value.is_finite() => Some(*value),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Text(value) => Some(value.as_str()),
            _ => None,
        }
    }

    pub fn as_blob(&self) -> Option<&[u8]> {
        match self {
            Self::Blob(value) => Some(value.as_slice()),
            _ => None,
        }
    }
}

/// One result row with its column names.
#[derive(Debug, Clone, PartialEq)]
pub struct SqlRow {
    pub columns: Vec<String>,
    pub values: Vec<SqlValue>,
}

impl SqlRow {
    pub fn get(&self, name: &str) -> Option<&SqlValue> {
        self.columns
            .iter()
            .position(|column| column == name)
            .and_then(|index| self.values.get(index))
    }

    pub fn str(&self, name: &str) -> Option<&str> {
        self.get(name).and_then(SqlValue::as_str)
    }

    pub fn string_or(&self, name: &str, default: &str) -> String {
        self.str(name).unwrap_or(default).to_owned()
    }

    pub fn int(&self, name: &str) -> Option<i64> {
        self.get(name).and_then(SqlValue::as_i64)
    }

    pub fn number(&self, name: &str) -> Option<f64> {
        self.get(name).and_then(SqlValue::as_f64)
    }

    pub fn is_null(&self, name: &str) -> bool {
        self.get(name).is_none_or(SqlValue::is_null)
    }
}

/// Result of probing one database without assuming any application schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseProbe {
    pub sqlite_master: bool,
    pub pragma_table_info: bool,
    pub json_extract: bool,
    pub json_valid: bool,
    pub query_only: bool,
    pub readonly: bool,
    pub sqlite_version: String,
}

/// One read-only connection and one explicit read transaction. Every query in
/// a single Orca decision uses this snapshot.
pub trait SqliteReadSession {
    fn query(&self, sql: &str, params: &[SqlValue]) -> Result<Vec<SqlRow>, SqliteError>;
    fn probe(&self) -> Result<DatabaseProbe, SqliteError>;
    fn commit(&self) -> Result<(), SqliteError>;
    fn rollback(&self) -> Result<(), SqliteError>;

    fn table_exists(&self, table: &str) -> Result<bool, SqliteError> {
        let rows = self.query(
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1 LIMIT 1",
            &[SqlValue::Text(table.to_owned())],
        )?;
        Ok(!rows.is_empty())
    }

    fn table_columns(&self, table: &str) -> Result<BTreeSet<String>, SqliteError> {
        // `pragma_table_info` is SQLite's table-valued form of
        // `PRAGMA table_info` and accepts the table name as a bound value.
        let rows = self.query(
            "SELECT name FROM pragma_table_info(?1)",
            &[SqlValue::Text(table.to_owned())],
        )?;
        let mut columns = BTreeSet::new();
        for row in rows {
            if let Some(name) = row.str("name") {
                columns.insert(name.to_owned());
            }
        }
        Ok(columns)
    }

    fn has_json_extract(&self) -> Result<bool, SqliteError> {
        self.probe().map(|probe| probe.json_extract)
    }
}

/// Narrow, injectable read-only database boundary.
///
/// Production uses [`Winsqlite3`]. Tests may implement this trait directly or
/// use synthetic databases through the real Windows library.
pub trait SqliteRead {
    fn query(
        &self,
        db_path: &Path,
        sql: &str,
        params: &[SqlValue],
    ) -> Result<Vec<SqlRow>, SqliteError>;

    fn probe(&self, db_path: &Path) -> Result<DatabaseProbe, SqliteError>;

    fn table_exists(&self, db_path: &Path, table: &str) -> Result<bool, SqliteError> {
        let rows = self.query(
            db_path,
            "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1 LIMIT 1",
            &[SqlValue::Text(table.to_owned())],
        )?;
        Ok(!rows.is_empty())
    }

    fn table_columns(&self, db_path: &Path, table: &str) -> Result<BTreeSet<String>, SqliteError> {
        // `pragma_table_info` is SQLite's table-valued form of
        // `PRAGMA table_info` and accepts the table name as a bound value.
        let rows = self.query(
            db_path,
            "SELECT name FROM pragma_table_info(?1)",
            &[SqlValue::Text(table.to_owned())],
        )?;
        let mut columns = BTreeSet::new();
        for row in rows {
            if let Some(name) = row.str("name") {
                columns.insert(name.to_owned());
            }
        }
        Ok(columns)
    }

    fn has_json_extract(&self, db_path: &Path) -> Result<bool, SqliteError> {
        self.probe(db_path).map(|probe| probe.json_extract)
    }

    fn open_session<'a>(
        &'a self,
        db_path: &'a Path,
    ) -> Result<Box<dyn SqliteReadSession + 'a>, SqliteError> {
        let _ = db_path;
        Err(SqliteError::Unavailable(
            "this SqliteRead implementation does not provide read transactions".to_owned(),
        ))
    }
}

/// Production reader backed by the system `winsqlite3.dll`.
#[derive(Debug, Clone, Default)]
pub struct Winsqlite3 {
    dll_path: Option<PathBuf>,
}

impl Winsqlite3 {
    pub fn system() -> Self {
        Self::default()
    }

    pub fn with_dll_path(path: impl Into<PathBuf>) -> Self {
        Self {
            dll_path: Some(path.into()),
        }
    }

    pub fn dll_path(&self) -> Option<&Path> {
        self.dll_path.as_deref()
    }

    fn open(&self, db_path: &Path) -> Result<ReadOnlyConnection, SqliteError> {
        ReadOnlyConnection::open_with_dll(self.dll_path.as_deref(), db_path)
    }
}

impl SqliteRead for Winsqlite3 {
    fn query(
        &self,
        db_path: &Path,
        sql: &str,
        params: &[SqlValue],
    ) -> Result<Vec<SqlRow>, SqliteError> {
        let connection = self.open(db_path)?;
        connection.query(sql, params)
    }

    fn probe(&self, db_path: &Path) -> Result<DatabaseProbe, SqliteError> {
        let connection = self.open(db_path)?;
        connection.probe()
    }

    fn open_session<'a>(
        &'a self,
        db_path: &'a Path,
    ) -> Result<Box<dyn SqliteReadSession + 'a>, SqliteError> {
        let connection = self.open(db_path)?;
        let session = ReadOnlySession::new(connection)?;
        Ok(Box::new(session))
    }
}

/// Convert an absolute path to a SQLite read-only URI.
///
/// The path uses forward slashes and percent-escapes every byte except ASCII
/// unreserved characters plus `/` and `:`. The resulting URI always carries
/// `?mode=ro`. The connection selects the remaining VFS options at open time.
pub fn sqlite_file_uri(path: &Path) -> Result<String, SqliteError> {
    if path.as_os_str().is_empty() || !path.is_absolute() {
        return Err(SqliteError::InvalidPath(format!(
            "SQLite path must be absolute: {}",
            path.display()
        )));
    }
    let raw = path.to_string_lossy();
    let raw = raw.strip_prefix(r"\\?\UNC\").map_or_else(
        || raw.strip_prefix(r"\\?\").unwrap_or(raw.as_ref()).to_owned(),
        |rest| format!(r"\\{rest}"),
    );
    let slashes = raw.replace('\\', "/");
    let encoded = percent_encode_uri_path(&slashes);
    if slashes.starts_with("//") {
        // UNC: file://server/share/...
        let without_leading = encoded.trim_start_matches('/');
        if without_leading.is_empty() {
            return Err(SqliteError::InvalidPath(format!(
                "invalid UNC SQLite path: {}",
                path.display()
            )));
        }
        return Ok(format!("file://{without_leading}?mode=ro"));
    }
    let body = encoded.trim_start_matches('/');
    if body.is_empty() {
        return Err(SqliteError::InvalidPath(format!(
            "invalid SQLite path: {}",
            path.display()
        )));
    }
    Ok(format!("file:///{body}?mode=ro"))
}

fn percent_encode_uri_path(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    for byte in text.as_bytes() {
        let keep = byte.is_ascii_alphanumeric()
            || matches!(*byte, b'-' | b'.' | b'_' | b'~' | b'/' | b':');
        if keep {
            output.push(char::from(*byte));
        } else {
            use std::fmt::Write;
            let _ = write!(output, "%{byte:02X}");
        }
    }
    output
}

/// RAII handle to a dynamically loaded SQLite library.
///
/// This is primarily useful for explicit availability checks and tests that
/// prove a missing DLL produces a typed unavailable error.
pub struct SqliteLibrary {
    #[cfg(windows)]
    _platform: platform::Library,
    #[cfg(not(windows))]
    _private: (),
}

impl fmt::Debug for SqliteLibrary {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SqliteLibrary")
    }
}

impl SqliteLibrary {
    pub fn load_system() -> Result<Self, SqliteError> {
        Self::load(None)
    }

    pub fn load_from(path: &Path) -> Result<Self, SqliteError> {
        Self::load(Some(path))
    }

    pub fn load(path: Option<&Path>) -> Result<Self, SqliteError> {
        #[cfg(windows)]
        {
            Ok(Self {
                _platform: platform::Library::load(path)?,
            })
        }
        #[cfg(not(windows))]
        {
            let _ = path;
            Err(SqliteError::Unavailable(
                "winsqlite3.dll is only available on Windows".to_owned(),
            ))
        }
    }
}

/// Opened read-only connection; closing happens on drop.
pub struct ReadOnlyConnection {
    uri: String,
    #[cfg(windows)]
    inner: platform::Connection,
    #[cfg(not(windows))]
    _private: (),
}

impl fmt::Debug for ReadOnlyConnection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ReadOnlyConnection")
    }
}

impl ReadOnlyConnection {
    pub fn open(path: &Path) -> Result<Self, SqliteError> {
        Self::open_with_dll(None, path)
    }

    pub fn open_with_dll(dll_path: Option<&Path>, path: &Path) -> Result<Self, SqliteError> {
        let uri = sqlite_file_uri(path)?;
        #[cfg(windows)]
        {
            let mut uri = uri;
            let library = platform::Library::load(dll_path)?;
            let inner = platform::Connection::open(library, path, &mut uri)?;
            Ok(Self { uri, inner })
        }
        #[cfg(not(windows))]
        {
            let _ = (dll_path, path, uri);
            Err(SqliteError::Unavailable(
                "winsqlite3.dll is only available on Windows".to_owned(),
            ))
        }
    }

    pub fn uri(&self) -> &str {
        &self.uri
    }

    pub fn query(&self, sql: &str, params: &[SqlValue]) -> Result<Vec<SqlRow>, SqliteError> {
        #[cfg(windows)]
        {
            self.inner.query(sql, params)
        }
        #[cfg(not(windows))]
        {
            let _ = (sql, params);
            Err(SqliteError::Unavailable(
                "winsqlite3.dll is only available on Windows".to_owned(),
            ))
        }
    }

    pub fn probe(&self) -> Result<DatabaseProbe, SqliteError> {
        let sqlite_master = self
            .query("SELECT count(*) AS count FROM sqlite_master", &[])
            .is_ok();
        let pragma_table_info = self
            .query(
                "SELECT name FROM pragma_table_info(?1)",
                &[SqlValue::Text("sqlite_master".to_owned())],
            )
            .map(|rows| !rows.is_empty())
            .unwrap_or(false);
        let sqlite_version = self
            .query("SELECT sqlite_version() AS version", &[])
            .ok()
            .and_then(|rows| {
                rows.first()
                    .and_then(|row| row.str("version"))
                    .map(str::to_owned)
            })
            .unwrap_or_default();
        let query_only = self.query("PRAGMA query_only", &[]).ok().and_then(|rows| {
            rows.first()
                .and_then(|row| row.values.first())
                .and_then(SqlValue::as_i64)
        }) == Some(1);
        let json_extract = match self.query(
            r#"SELECT json_extract('{"probe":1}', '$.probe') AS value"#,
            &[],
        ) {
            Ok(rows) => {
                rows.first()
                    .and_then(|row| row.get("value"))
                    .and_then(SqlValue::as_i64)
                    == Some(1)
            }
            Err(SqliteError::Sqlite(message))
                if message.to_lowercase().contains("no such function") =>
            {
                false
            }
            Err(error) => return Err(error),
        };
        let json_valid = match self.query(r#"SELECT json_valid('{"probe":1}') AS value"#, &[]) {
            Ok(rows) => {
                rows.first()
                    .and_then(|row| row.get("value"))
                    .and_then(SqlValue::as_i64)
                    == Some(1)
            }
            Err(SqliteError::Sqlite(message))
                if message.to_lowercase().contains("no such function") =>
            {
                false
            }
            Err(error) => return Err(error),
        };
        #[cfg(windows)]
        let readonly = self.inner.readonly == 1;
        #[cfg(not(windows))]
        let readonly = false;
        Ok(DatabaseProbe {
            sqlite_master,
            pragma_table_info,
            json_extract,
            json_valid,
            query_only,
            readonly,
            sqlite_version,
        })
    }

    pub fn table_exists(&self, table: &str) -> Result<bool, SqliteError> {
        Ok(!self
            .query(
                "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1 LIMIT 1",
                &[SqlValue::Text(table.to_owned())],
            )?
            .is_empty())
    }

    pub fn table_columns(&self, table: &str) -> Result<BTreeSet<String>, SqliteError> {
        // Bound parameter form of `PRAGMA table_info`, never interpolated.
        let rows = self.query(
            "SELECT name FROM pragma_table_info(?1)",
            &[SqlValue::Text(table.to_owned())],
        )?;
        let mut columns = BTreeSet::new();
        for row in rows {
            if let Some(name) = row.str("name") {
                columns.insert(name.to_owned());
            }
        }
        Ok(columns)
    }

    pub fn has_json_extract(&self) -> Result<bool, SqliteError> {
        self.probe().map(|probe| probe.json_extract)
    }
}

/// One read-only connection executing one explicit read transaction.
///
/// The session starts `BEGIN DEFERRED` after the connection has verified
/// `query_only` and `sqlite3_db_readonly`. Every query in a decision uses the
/// same snapshot, `commit` closes the transaction on success, and `rollback`
/// (or drop on any early return) closes it otherwise.
struct ReadOnlySession {
    connection: ReadOnlyConnection,
    active: Cell<bool>,
}

impl ReadOnlySession {
    fn new(connection: ReadOnlyConnection) -> Result<Self, SqliteError> {
        connection.query("BEGIN DEFERRED", &[])?;
        Ok(Self {
            connection,
            active: Cell::new(true),
        })
    }
}

impl SqliteReadSession for ReadOnlySession {
    fn query(&self, sql: &str, params: &[SqlValue]) -> Result<Vec<SqlRow>, SqliteError> {
        self.connection.query(sql, params)
    }

    fn probe(&self) -> Result<DatabaseProbe, SqliteError> {
        self.connection.probe()
    }

    fn commit(&self) -> Result<(), SqliteError> {
        if self.active.get() {
            self.connection.query("COMMIT", &[])?;
            self.active.set(false);
        }
        Ok(())
    }

    fn rollback(&self) -> Result<(), SqliteError> {
        if self.active.get() {
            let result = self.connection.query("ROLLBACK", &[]);
            self.active.set(false);
            result?;
        }
        Ok(())
    }
}

impl Drop for ReadOnlySession {
    fn drop(&mut self) {
        if self.active.get() {
            let _ = self.connection.query("ROLLBACK", &[]);
            self.active.set(false);
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::{SqlRow, SqlValue, SqliteError};
    use std::ffi::{c_char, c_void, CStr, CString};
    use std::fs;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::path::PathBuf;
    use std::ptr::{null, null_mut};

    const SQLITE_OK: i32 = 0;
    const SQLITE_BUSY: i32 = 5;
    const SQLITE_LOCKED: i32 = 6;
    const SQLITE_READONLY: i32 = 8;
    const SQLITE_IOERR: i32 = 10;
    const SQLITE_CANTOPEN: i32 = 14;
    const SQLITE_ROW: i32 = 100;
    const SQLITE_DONE: i32 = 101;
    const SQLITE_OPEN_READONLY: i32 = 0x0000_0001;
    const SQLITE_OPEN_READWRITE: i32 = 0x0000_0002;
    const SQLITE_OPEN_CREATE: i32 = 0x0000_0004;
    const SQLITE_OPEN_DELETEONCLOSE: i32 = 0x0000_0008;
    const SQLITE_OPEN_URI: i32 = 0x0000_0040;
    const SQLITE_OPEN_MAIN_DB: i32 = 0x0000_0100;
    const SQLITE_TRANSIENT: *const c_void = -1isize as *const c_void;
    const SQLITE_INTEGER: i32 = 1;
    const SQLITE_FLOAT: i32 = 2;
    const SQLITE_TEXT: i32 = 3;
    const SQLITE_BLOB: i32 = 4;
    const SQLITE_NULL: i32 = 5;

    type FarProc = Option<unsafe extern "system" fn() -> isize>;

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryW(name: *const u16) -> *mut c_void;
        fn FreeLibrary(module: *mut c_void) -> i32;
        fn GetProcAddress(module: *mut c_void, name: *const c_char) -> FarProc;
    }

    type OpenV2 = unsafe extern "system" fn(
        filename: *const c_char,
        db: *mut *mut c_void,
        flags: i32,
        vfs: *const c_char,
    ) -> i32;
    type CloseV2 = unsafe extern "system" fn(db: *mut c_void) -> i32;
    type BusyTimeout = unsafe extern "system" fn(db: *mut c_void, milliseconds: i32) -> i32;
    type PrepareV2 = unsafe extern "system" fn(
        db: *mut c_void,
        sql: *const c_char,
        bytes: i32,
        statement: *mut *mut c_void,
        tail: *mut *const c_char,
    ) -> i32;
    type Step = unsafe extern "system" fn(statement: *mut c_void) -> i32;
    type Finalize = unsafe extern "system" fn(statement: *mut c_void) -> i32;
    type ErrMsg = unsafe extern "system" fn(db: *mut c_void) -> *const c_char;
    type ErrStr = unsafe extern "system" fn(code: i32) -> *const c_char;
    type DbReadonly = unsafe extern "system" fn(db: *mut c_void, name: *const c_char) -> i32;
    type BindParameterCount = unsafe extern "system" fn(statement: *mut c_void) -> i32;
    type BindNull = unsafe extern "system" fn(statement: *mut c_void, index: i32) -> i32;
    type BindInt64 =
        unsafe extern "system" fn(statement: *mut c_void, index: i32, value: i64) -> i32;
    type BindDouble =
        unsafe extern "system" fn(statement: *mut c_void, index: i32, value: f64) -> i32;
    type BindText = unsafe extern "system" fn(
        statement: *mut c_void,
        index: i32,
        value: *const c_char,
        bytes: i32,
        destructor: *const c_void,
    ) -> i32;
    type BindBlob = unsafe extern "system" fn(
        statement: *mut c_void,
        index: i32,
        value: *const c_void,
        bytes: i32,
        destructor: *const c_void,
    ) -> i32;
    type ColumnCount = unsafe extern "system" fn(statement: *mut c_void) -> i32;
    type ColumnName =
        unsafe extern "system" fn(statement: *mut c_void, index: i32) -> *const c_char;
    type ColumnType = unsafe extern "system" fn(statement: *mut c_void, index: i32) -> i32;
    type ColumnInt64 = unsafe extern "system" fn(statement: *mut c_void, index: i32) -> i64;
    type ColumnDouble = unsafe extern "system" fn(statement: *mut c_void, index: i32) -> f64;
    type ColumnText = unsafe extern "system" fn(statement: *mut c_void, index: i32) -> *const u8;
    type ColumnBlob =
        unsafe extern "system" fn(statement: *mut c_void, index: i32) -> *const c_void;
    type ColumnBytes = unsafe extern "system" fn(statement: *mut c_void, index: i32) -> i32;

    type VfsOpen = unsafe extern "C" fn(*mut Vfs, *const c_char, *mut c_void, i32, *mut i32) -> i32;
    type VfsDelete = unsafe extern "C" fn(*mut Vfs, *const c_char, i32) -> i32;
    type VfsFind = unsafe extern "system" fn(*const c_char) -> *mut Vfs;
    type VfsRegister = unsafe extern "system" fn(*mut Vfs, i32) -> i32;
    type VfsUnregister = unsafe extern "system" fn(*mut Vfs) -> i32;

    // sqlite3_vfs v3 layout. The unchanged callbacks are copied as opaque
    // function pointers and invoked by SQLite with their original signatures.
    #[repr(C)]
    struct Vfs {
        version: i32,
        file_size: i32,
        max_path: i32,
        next: *mut Vfs,
        name: *const c_char,
        app_data: *mut c_void,
        open: Option<VfsOpen>,
        delete: Option<VfsDelete>,
        methods: [Option<unsafe extern "C" fn()>; 10],
        current_time_int64: Option<unsafe extern "C" fn()>,
        system_calls: [Option<unsafe extern "C" fn()>; 3],
    }

    #[repr(C)]
    struct NoWriteVfs {
        vfs: Vfs,
        open_original: VfsOpen,
        allow_shm: bool,
    }

    type IoClose = unsafe extern "C" fn(*mut c_void) -> i32;
    type ShmMap = unsafe extern "C" fn(*mut c_void, i32, i32, i32, *mut *mut c_void) -> i32;
    type ShmUnmap = unsafe extern "C" fn(*mut c_void, i32) -> i32;

    #[repr(C)]
    struct IoMethods {
        version: i32,
        close: IoClose,
        methods: [Option<unsafe extern "C" fn()>; 11],
        shm_map: Option<ShmMap>,
        shm_methods: [Option<unsafe extern "C" fn()>; 2],
        shm_unmap: Option<ShmUnmap>,
        mmap_methods: [Option<unsafe extern "C" fn()>; 2],
    }

    #[repr(C)]
    struct ReadOnlyIo {
        methods: IoMethods,
        original: *const IoMethods,
        shm_map: ShmMap,
        allow_shm: bool,
    }

    unsafe extern "C" fn map_shm_read_only(
        file: *mut c_void,
        page: i32,
        size: i32,
        _: i32,
        mapping: *mut *mut c_void,
    ) -> i32 {
        // SAFETY: the main database file holds our ReadOnlyIo at pMethods.
        let io = unsafe { &**file.cast::<*const ReadOnlyIo>() };
        if !io.allow_shm {
            unsafe { mapping.write(null_mut()) };
            return SQLITE_IOERR;
        }
        let result = unsafe { (io.shm_map)(file, page, size, 0, mapping) };
        // Windows SQLite can reuse a writable SHM mapping already opened in
        // this process. Tell the WAL reader to use existing read marks only.
        if result == SQLITE_OK {
            SQLITE_READONLY
        } else {
            result
        }
    }

    unsafe extern "C" fn unmap_shm_read_only(file: *mut c_void, _: i32) -> i32 {
        // SAFETY: pMethods belongs to ReadOnlyIo until the main database closes.
        let io = unsafe { &**file.cast::<*const ReadOnlyIo>() };
        match unsafe { (*io.original).shm_unmap } {
            Some(unmap) => unsafe { unmap(file, 0) },
            None => SQLITE_OK,
        }
    }

    unsafe extern "C" fn close_read_only(file: *mut c_void) -> i32 {
        let methods = file.cast::<*const IoMethods>();
        // SAFETY: open_existing installed this box and SQLite closes the file once.
        let io = unsafe { Box::from_raw(methods.read().cast_mut().cast::<ReadOnlyIo>()) };
        unsafe {
            methods.write(io.original);
            ((*io.original).close)(file)
        }
    }

    unsafe extern "C" fn open_existing(
        vfs: *mut Vfs,
        name: *const c_char,
        file: *mut c_void,
        flags: i32,
        out: *mut i32,
    ) -> i32 {
        if name.is_null() || flags & SQLITE_OPEN_DELETEONCLOSE != 0 {
            // SAFETY: the first member of the provided sqlite3_file is pMethods.
            unsafe { file.cast::<*const c_void>().write(null()) };
            return SQLITE_CANTOPEN;
        }
        // SQLite requests CREATE and READWRITE for its WAL even when main is read-only.
        let flags = (flags & !(SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE)) | SQLITE_OPEN_READONLY;
        // SAFETY: the callback is registered only on the Vfs at offset zero of NoWriteVfs.
        let readonly_vfs = vfs.cast::<NoWriteVfs>();
        let open_original = unsafe { (*readonly_vfs).open_original };
        let result = unsafe { open_original(vfs, name, file, flags, out) };
        if result == SQLITE_OK && flags & SQLITE_OPEN_MAIN_DB != 0 {
            let methods = file.cast::<*const IoMethods>();
            // SAFETY: a successful xOpen installed the native sqlite3_file methods.
            let original = unsafe { methods.read() };
            let version = unsafe { (*original).version };
            if version >= 2 {
                if let Some(shm_map) = unsafe { (*original).shm_map } {
                    let io = Box::new(ReadOnlyIo {
                        methods: IoMethods {
                            version,
                            close: close_read_only,
                            methods: unsafe { (*original).methods },
                            shm_map: Some(map_shm_read_only),
                            shm_methods: unsafe { (*original).shm_methods },
                            shm_unmap: Some(unmap_shm_read_only),
                            mmap_methods: if version >= 3 {
                                unsafe { (*original).mmap_methods }
                            } else {
                                [None; 2]
                            },
                        },
                        original,
                        shm_map,
                        allow_shm: unsafe { (*readonly_vfs).allow_shm },
                    });
                    unsafe { methods.write(Box::into_raw(io).cast()) };
                }
            }
        }
        result
    }

    unsafe extern "C" fn deny_delete(_: *mut Vfs, _: *const c_char, _: i32) -> i32 {
        SQLITE_READONLY
    }

    struct RegisteredVfs {
        inner: Box<NoWriteVfs>,
        name: CString,
        unregister: VfsUnregister,
    }

    impl RegisteredVfs {
        fn new(api: &Api, allow_shm: bool) -> Result<Self, SqliteError> {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let name = CString::new(format!(
                "nx-readonly-{}",
                NEXT.fetch_add(1, Ordering::Relaxed)
            ))
            .unwrap();
            // SAFETY: find returns SQLite's built-in Windows VFS or null. Raw field
            // reads avoid aliasing the registry's concurrently mutable `next` field.
            let default = unsafe { (api.vfs_find)(c"win32".as_ptr()) };
            if default.is_null() || unsafe { (*default).version } != 3 {
                return Err(SqliteError::Unavailable(
                    "Windows SQLite VFS unavailable".into(),
                ));
            }
            let open_original = unsafe { (*default).open }.ok_or_else(|| {
                SqliteError::Unavailable("Windows SQLite open unavailable".into())
            })?;
            let mut inner = Box::new(NoWriteVfs {
                vfs: unsafe {
                    Vfs {
                        version: (*default).version,
                        file_size: (*default).file_size,
                        max_path: (*default).max_path,
                        next: null_mut(),
                        name: name.as_ptr(),
                        app_data: (*default).app_data,
                        open: Some(open_existing),
                        delete: Some(deny_delete),
                        methods: (*default).methods,
                        current_time_int64: (*default).current_time_int64,
                        system_calls: (*default).system_calls,
                    }
                },
                open_original,
                allow_shm,
            });
            // SAFETY: the boxed VFS and its name remain live until unregistration.
            if unsafe { (api.vfs_register)(&mut inner.vfs, 0) } != SQLITE_OK {
                return Err(SqliteError::Unavailable(
                    "cannot register read-only SQLite VFS".into(),
                ));
            }
            Ok(Self {
                inner,
                name,
                unregister: api.vfs_unregister,
            })
        }
    }

    impl Drop for RegisteredVfs {
        fn drop(&mut self) {
            // SAFETY: the connection has closed and the DLL is still loaded.
            unsafe { (self.unregister)(&mut self.inner.vfs) };
        }
    }

    struct Api {
        open_v2: OpenV2,
        vfs_find: VfsFind,
        vfs_register: VfsRegister,
        vfs_unregister: VfsUnregister,
        close_v2: CloseV2,
        busy_timeout: BusyTimeout,
        prepare_v2: PrepareV2,
        step: Step,
        finalize: Finalize,
        errmsg: ErrMsg,
        errstr: ErrStr,
        db_readonly: DbReadonly,
        bind_parameter_count: BindParameterCount,
        bind_null: BindNull,
        bind_int64: BindInt64,
        bind_double: BindDouble,
        bind_text: BindText,
        bind_blob: BindBlob,
        column_count: ColumnCount,
        column_name: ColumnName,
        column_type: ColumnType,
        column_int64: ColumnInt64,
        column_double: ColumnDouble,
        column_text: ColumnText,
        column_blob: ColumnBlob,
        column_bytes: ColumnBytes,
    }

    /// RAII module handle. `FreeLibrary` runs exactly once when dropped.
    pub struct Library {
        handle: *mut c_void,
        api: Api,
    }

    impl Library {
        pub fn load(path: Option<&Path>) -> Result<Self, SqliteError> {
            let wide = match path {
                Some(path) => wide_path(path),
                None => wide_str("winsqlite3.dll"),
            };
            // SAFETY: `wide` is a NUL-terminated UTF-16 string that lives for
            // the duration of the call. LoadLibraryW returns an owned module
            // handle or null; no other pointer is passed.
            let handle = unsafe { LoadLibraryW(wide.as_ptr()) };
            if handle.is_null() {
                let error = io::Error::last_os_error();
                return Err(SqliteError::Unavailable(format!(
                    "cannot load winsqlite3.dll: {error}"
                )));
            }
            macro_rules! symbol {
                ($name:literal, $ty:ty) => {{
                    // SAFETY: `handle` is a live module loaded above and the
                    // symbol name is a static NUL-terminated byte string.
                    let procedure =
                        unsafe { GetProcAddress(handle, concat!($name, "\0").as_ptr().cast()) };
                    let Some(procedure) = procedure else {
                        // SAFETY: this library owns `handle` and frees it on
                        // the error path exactly once.
                        unsafe {
                            FreeLibrary(handle);
                        }
                        return Err(SqliteError::Unavailable(format!(
                            "winsqlite3.dll is missing symbol {}",
                            $name
                        )));
                    };
                    // SAFETY: every sqlite3 symbol is an `extern "system"`
                    // function pointer; `$ty` matches the documented C ABI.
                    unsafe {
                        std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(procedure)
                    }
                }};
            }
            let api = Api {
                open_v2: symbol!("sqlite3_open_v2", OpenV2),
                vfs_find: symbol!("sqlite3_vfs_find", VfsFind),
                vfs_register: symbol!("sqlite3_vfs_register", VfsRegister),
                vfs_unregister: symbol!("sqlite3_vfs_unregister", VfsUnregister),
                close_v2: symbol!("sqlite3_close_v2", CloseV2),
                busy_timeout: symbol!("sqlite3_busy_timeout", BusyTimeout),
                prepare_v2: symbol!("sqlite3_prepare_v2", PrepareV2),
                step: symbol!("sqlite3_step", Step),
                finalize: symbol!("sqlite3_finalize", Finalize),
                errmsg: symbol!("sqlite3_errmsg", ErrMsg),
                errstr: symbol!("sqlite3_errstr", ErrStr),
                db_readonly: symbol!("sqlite3_db_readonly", DbReadonly),
                bind_parameter_count: symbol!("sqlite3_bind_parameter_count", BindParameterCount),
                bind_null: symbol!("sqlite3_bind_null", BindNull),
                bind_int64: symbol!("sqlite3_bind_int64", BindInt64),
                bind_double: symbol!("sqlite3_bind_double", BindDouble),
                bind_text: symbol!("sqlite3_bind_text", BindText),
                bind_blob: symbol!("sqlite3_bind_blob", BindBlob),
                column_count: symbol!("sqlite3_column_count", ColumnCount),
                column_name: symbol!("sqlite3_column_name", ColumnName),
                column_type: symbol!("sqlite3_column_type", ColumnType),
                column_int64: symbol!("sqlite3_column_int64", ColumnInt64),
                column_double: symbol!("sqlite3_column_double", ColumnDouble),
                column_text: symbol!("sqlite3_column_text", ColumnText),
                column_blob: symbol!("sqlite3_column_blob", ColumnBlob),
                column_bytes: symbol!("sqlite3_column_bytes", ColumnBytes),
            };
            Ok(Self { handle, api })
        }
    }

    impl Drop for Library {
        fn drop(&mut self) {
            // SAFETY: `self.handle` was returned by LoadLibraryW and is freed
            // once here after the connection has closed in Connection::drop.
            unsafe {
                FreeLibrary(self.handle);
            }
        }
    }

    fn wide_str(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn wide_path(path: &Path) -> Vec<u16> {
        path.as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn error_message(api: &Api, db: *mut c_void, code: i32) -> String {
        let pointer = if db.is_null() {
            // SAFETY: errstr accepts any SQLite result code and returns a
            // static NUL-terminated string for the lifetime of the process.
            unsafe { (api.errstr)(code) }
        } else {
            // SAFETY: db is a live SQLite connection and errmsg returns a
            // NUL-terminated string owned by that connection.
            unsafe { (api.errmsg)(db) }
        };
        if pointer.is_null() {
            return format!("SQLite error {code}");
        }
        // SAFETY: both SQLite error accessors return NUL-terminated strings.
        unsafe { CStr::from_ptr(pointer) }
            .to_string_lossy()
            .into_owned()
    }

    fn looks_like_wal(path: &Path) -> bool {
        use std::io::Read;
        let Ok(mut file) = fs::File::open(path) else {
            return false;
        };
        let mut header = [0u8; 20];
        file.read_exact(&mut header).is_ok() && (header[18] == 2 || header[19] == 2)
    }

    fn classify_error(code: i32, message: String, path: &Path) -> SqliteError {
        let primary = code & 0xff;
        match primary {
            SQLITE_BUSY => SqliteError::Busy(message),
            SQLITE_LOCKED => SqliteError::Locked(message),
            SQLITE_READONLY if code != SQLITE_READONLY && looks_like_wal(path) => {
                SqliteError::WalUnavailable(message)
            }
            SQLITE_CANTOPEN | SQLITE_IOERR => {
                if path.exists() {
                    if looks_like_wal(path) || message.to_lowercase().contains("wal") {
                        SqliteError::WalUnavailable(message)
                    } else {
                        SqliteError::Busy(message)
                    }
                } else {
                    SqliteError::NotFound(message)
                }
            }
            _ if message.to_lowercase().contains("no such table")
                || message.to_lowercase().contains("no such column") =>
            {
                SqliteError::Schema(message)
            }
            _ => SqliteError::Sqlite(message),
        }
    }

    pub struct Connection {
        _vfs: RegisteredVfs,
        library: Library,
        db: *mut c_void,
        pub readonly: i32,
        path: PathBuf,
        _immutable_guard: Option<fs::File>,
        _shm_guard: Option<fs::File>,
    }

    impl Connection {
        pub fn open(library: Library, path: &Path, uri: &mut String) -> Result<Self, SqliteError> {
            let metadata = fs::metadata(path).map_err(|error| match error.kind() {
                io::ErrorKind::NotFound => {
                    SqliteError::NotFound(format!("database does not exist: {}", path.display()))
                }
                _ => SqliteError::Io(format!("cannot read database metadata: {error}")),
            })?;
            if !metadata.is_file() {
                return Err(SqliteError::InvalidPath(format!(
                    "SQLite path is not a regular file: {}",
                    path.display()
                )));
            }
            use std::os::windows::fs::OpenOptionsExt;
            let immutable_guard = fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(path)
                .ok();
            let immutable_guard = immutable_guard.filter(|_| {
                ["-wal", "-shm", "-journal"].into_iter().all(|suffix| {
                    let mut sidecar = path.as_os_str().to_os_string();
                    sidecar.push(suffix);
                    matches!(Path::new(&sidecar).try_exists(), Ok(false))
                })
            });
            uri.push_str(if immutable_guard.is_some() {
                "&immutable=1"
            } else {
                "&readonly_shm=1"
            });
            let shm_guard = if immutable_guard.is_none() {
                let mut shm = path.as_os_str().to_os_string();
                shm.push("-shm");
                // Pin an existing SHM file until SQLite closes. Allow the
                // writer's normal reads/writes, but exclude removal/replacement.
                fs::OpenOptions::new()
                    .read(true)
                    .share_mode(3)
                    .open(shm)
                    .ok()
            } else {
                None
            };
            let c_uri = CString::new(uri.as_bytes()).map_err(|_| {
                SqliteError::InvalidPath("SQLite URI contains a NUL byte".to_owned())
            })?;
            let vfs = RegisteredVfs::new(&library.api, shm_guard.is_some())?;
            let mut db = null_mut();
            // SAFETY: c_uri is a live NUL-terminated string and `db` is valid
            // writable storage for the sqlite3* output pointer.
            let code = unsafe {
                (library.api.open_v2)(
                    c_uri.as_ptr(),
                    &mut db,
                    SQLITE_OPEN_READONLY | SQLITE_OPEN_URI,
                    vfs.name.as_ptr(),
                )
            };
            if code != SQLITE_OK || db.is_null() {
                let message = if db.is_null() {
                    error_message(&library.api, null_mut(), code)
                } else {
                    let message = error_message(&library.api, db, code);
                    // SAFETY: `db` was allocated by sqlite3_open_v2 even on
                    // failure and is closed exactly once here.
                    unsafe {
                        (library.api.close_v2)(db);
                    }
                    message
                };
                return Err(classify_error(code, message, path));
            }
            let connection = Self {
                _vfs: vfs,
                library,
                db,
                readonly: -1,
                path: path.to_path_buf(),
                _immutable_guard: immutable_guard,
                _shm_guard: shm_guard,
            };
            // SAFETY: db is a live SQLite connection and 250 is a bounded
            // integer busy timeout.
            let code = unsafe {
                (connection.library.api.busy_timeout)(connection.db, super::BUSY_TIMEOUT_MS as i32)
            };
            if code != SQLITE_OK {
                let message = error_message(&connection.library.api, connection.db, code);
                return Err(classify_error(code, message, path));
            }
            connection.query("PRAGMA query_only = ON", &[])?;
            connection.query("PRAGMA temp_store = MEMORY", &[])?;
            let check = connection.query("PRAGMA query_only", &[])?;
            let query_only = check
                .first()
                .and_then(|row| row.values.first())
                .and_then(SqlValue::as_i64)
                == Some(1);
            if !query_only {
                return Err(SqliteError::Sqlite(
                    "SQLite query_only could not be enabled".to_owned(),
                ));
            }
            // SAFETY: main is a static NUL-terminated string and db is a live
            // SQLite connection.
            let readonly =
                unsafe { (connection.library.api.db_readonly)(connection.db, c"main".as_ptr()) };
            if readonly != 1 {
                return Err(SqliteError::Sqlite(format!(
                    "SQLite connection is not read-only (sqlite3_db_readonly={readonly})"
                )));
            }
            let mut connection = connection;
            connection.readonly = readonly;
            Ok(connection)
        }

        pub fn query(&self, sql: &str, params: &[SqlValue]) -> Result<Vec<SqlRow>, SqliteError> {
            let c_sql = CString::new(sql.as_bytes())
                .map_err(|_| SqliteError::Sqlite("SQL contains a NUL byte".to_owned()))?;
            let mut statement = null_mut();
            // SAFETY: db is live, c_sql is NUL-terminated, statement is valid
            // output storage, and a null tail pointer is allowed.
            let code = unsafe {
                (self.library.api.prepare_v2)(
                    self.db,
                    c_sql.as_ptr(),
                    -1,
                    &mut statement,
                    null_mut(),
                )
            };
            if code != SQLITE_OK || statement.is_null() {
                let message = error_message(&self.library.api, self.db, code);
                if !statement.is_null() {
                    // SAFETY: statement was allocated by prepare_v2 and is
                    // finalized exactly once on this error path.
                    unsafe {
                        (self.library.api.finalize)(statement);
                    }
                }
                return Err(classify_error(code, message, &self.path));
            }
            let guard = Statement {
                api: &self.library.api,
                statement,
            };
            // SAFETY: statement is live and bind_parameter_count only reads
            // its parameter metadata.
            let parameter_count = unsafe { (guard.api.bind_parameter_count)(guard.statement) };
            if params.len() > parameter_count.max(0) as usize {
                return Err(SqliteError::Sqlite(format!(
                    "SQL has {parameter_count} parameters but {} values were supplied",
                    params.len()
                )));
            }
            for (offset, value) in params.iter().enumerate() {
                let index = i32::try_from(offset + 1)
                    .map_err(|_| SqliteError::Sqlite("too many SQL parameters".to_owned()))?;
                // SAFETY: statement is live and each branch passes a matching
                // SQLite binding type; text/blob pointers remain valid for the
                // call and SQLITE_TRANSIENT copies the bytes.
                let code = unsafe {
                    match value {
                        SqlValue::Null => (guard.api.bind_null)(guard.statement, index),
                        SqlValue::Integer(value) => {
                            (guard.api.bind_int64)(guard.statement, index, *value)
                        }
                        SqlValue::Real(value) => {
                            (guard.api.bind_double)(guard.statement, index, *value)
                        }
                        SqlValue::Text(value) => {
                            let length = i32::try_from(value.len()).map_err(|_| {
                                SqliteError::Sqlite("SQL text parameter is too large".to_owned())
                            })?;
                            (guard.api.bind_text)(
                                guard.statement,
                                index,
                                value.as_ptr().cast(),
                                length,
                                SQLITE_TRANSIENT,
                            )
                        }
                        SqlValue::Blob(value) => {
                            let length = i32::try_from(value.len()).map_err(|_| {
                                SqliteError::Sqlite("SQL blob parameter is too large".to_owned())
                            })?;
                            let pointer = if value.is_empty() {
                                null()
                            } else {
                                value.as_ptr().cast()
                            };
                            (guard.api.bind_blob)(
                                guard.statement,
                                index,
                                pointer,
                                length,
                                SQLITE_TRANSIENT,
                            )
                        }
                    }
                };
                if code != SQLITE_OK {
                    let message = error_message(guard.api, self.db, code);
                    return Err(classify_error(code, message, &self.path));
                }
            }
            // SAFETY: statement is live and column_count only reads metadata.
            let column_count = unsafe { (guard.api.column_count)(guard.statement) };
            let mut columns = Vec::with_capacity(column_count.max(0) as usize);
            for index in 0..column_count {
                // SAFETY: index is within [0, column_count) and column_name
                // returns a NUL-terminated string or null.
                let pointer = unsafe { (guard.api.column_name)(guard.statement, index) };
                let name = if pointer.is_null() {
                    format!("column_{index}")
                } else {
                    // SAFETY: SQLite owns the NUL-terminated column name.
                    unsafe { CStr::from_ptr(pointer) }
                        .to_string_lossy()
                        .into_owned()
                };
                columns.push(name);
            }
            let mut rows = Vec::new();
            loop {
                // SAFETY: statement is live; step advances one row or returns
                // a documented result code.
                let code = unsafe { (guard.api.step)(guard.statement) };
                match code {
                    SQLITE_ROW => {
                        let mut values = Vec::with_capacity(columns.len());
                        for index in 0..column_count {
                            // SAFETY: index is within [0, column_count) and the
                            // column accessors are valid for the current row.
                            let kind = unsafe { (guard.api.column_type)(guard.statement, index) };
                            let value = match kind {
                                SQLITE_NULL => SqlValue::Null,
                                SQLITE_INTEGER => SqlValue::Integer(unsafe {
                                    // SAFETY: statement is live, index is in
                                    // range, and this column is INTEGER.
                                    (guard.api.column_int64)(guard.statement, index)
                                }),
                                SQLITE_FLOAT => SqlValue::Real(unsafe {
                                    // SAFETY: statement is live, index is in
                                    // range, and this column is FLOAT.
                                    (guard.api.column_double)(guard.statement, index)
                                }),
                                SQLITE_TEXT => {
                                    // SAFETY: column_text and column_bytes refer
                                    // to the same owned column bytes until the
                                    // next step/finalize; we copy them now.
                                    let bytes = unsafe {
                                        let pointer =
                                            (guard.api.column_text)(guard.statement, index);
                                        let length =
                                            (guard.api.column_bytes)(guard.statement, index);
                                        if pointer.is_null() || length <= 0 {
                                            &[][..]
                                        } else {
                                            std::slice::from_raw_parts(pointer, length as usize)
                                        }
                                    };
                                    SqlValue::Text(String::from_utf8_lossy(bytes).into_owned())
                                }
                                SQLITE_BLOB => {
                                    // SAFETY: column_blob and column_bytes refer
                                    // to the current row's owned blob bytes; we
                                    // copy them before the next step.
                                    let bytes = unsafe {
                                        let pointer =
                                            (guard.api.column_blob)(guard.statement, index);
                                        let length =
                                            (guard.api.column_bytes)(guard.statement, index);
                                        if pointer.is_null() || length <= 0 {
                                            Vec::new()
                                        } else {
                                            std::slice::from_raw_parts(
                                                pointer.cast::<u8>(),
                                                length as usize,
                                            )
                                            .to_vec()
                                        }
                                    };
                                    SqlValue::Blob(bytes)
                                }
                                _ => SqlValue::Null,
                            };
                            values.push(value);
                        }
                        rows.push(SqlRow {
                            columns: columns.clone(),
                            values,
                        });
                    }
                    SQLITE_DONE => break,
                    _ => {
                        let message = error_message(guard.api, self.db, code);
                        return Err(classify_error(code, message, &self.path));
                    }
                }
            }
            Ok(rows)
        }
    }

    impl Drop for Connection {
        fn drop(&mut self) {
            if !self.db.is_null() {
                // SAFETY: db is owned by this connection and is closed exactly
                // once; sqlite3_close_v2 frees it after pending statements end.
                unsafe {
                    (self.library.api.close_v2)(self.db);
                }
                self.db = null_mut();
            }
        }
    }

    struct Statement<'a> {
        api: &'a Api,
        statement: *mut c_void,
    }

    impl Drop for Statement<'_> {
        fn drop(&mut self) {
            // SAFETY: statement was allocated by prepare_v2 and is finalized
            // exactly once here.
            unsafe {
                (self.api.finalize)(self.statement);
            }
        }
    }
}
