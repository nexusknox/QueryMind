//! Database-level safeguards installed on the connection that runs a query.
//!
//! # The SQLite authorizer
//!
//! SQLite calls an "authorizer" callback while it compiles each statement,
//! once for every action the statement would perform: reading a column,
//! calling a function, writing a table, running a PRAGMA, attaching a file
//! and so on. Returning `SQLITE_DENY` makes compilation fail with "not
//! authorized", so the statement never runs.
//!
//! Our authorizer allows only the actions a plain `SELECT` needs. It is a
//! second, independent check behind the SQL parser: if the parser and
//! SQLite ever disagreed about what a piece of SQL means, SQLite's own view
//! is what gets checked here.
//!
//! # Why `unsafe`
//!
//! SQLx has no wrapper for `sqlite3_set_authorizer`, so it is called
//! directly through `libsqlite3-sys` (the same C bindings SQLx uses). Rust
//! cannot check C code, so such calls are marked `unsafe`: we promise the
//! pointers are valid. That promise holds because the raw handle comes
//! from SQLx's `LockedSqliteHandle`, which guarantees no other thread is
//! using the connection while we hold it, and the callback only reads the
//! C strings SQLite passes for the duration of the call.

use std::ffi::{CStr, c_char, c_int, c_void};

use libsqlite3_sys::{
    SQLITE_DENY, SQLITE_FUNCTION, SQLITE_LIMIT_LENGTH, SQLITE_LIMIT_SQL_LENGTH, SQLITE_OK,
    SQLITE_READ, SQLITE_RECURSIVE, SQLITE_SELECT, sqlite3_limit, sqlite3_set_authorizer,
};
use sqlx::sqlite::LockedSqliteHandle;

use super::validate::{FORBIDDEN_FUNCTIONS, MAX_SQL_CHARS};

/// Installs the read-only authorizer and size limits on a connection.
///
/// The connection must not be returned to the pool afterwards (the caller
/// uses `close_on_drop`), so these settings never affect other work such
/// as schema inspection, which needs PRAGMA functions.
pub(super) fn install(handle: &mut LockedSqliteHandle<'_>, max_value_bytes: usize) {
    let db = handle.as_raw_handle().as_ptr();
    let max_value = c_int::try_from(max_value_bytes).unwrap_or(c_int::MAX);
    let max_sql = c_int::try_from(MAX_SQL_CHARS * 4).unwrap_or(c_int::MAX);
    // SAFETY: `db` is a valid, open connection handle, and holding the
    // `LockedSqliteHandle` guarantees SQLx's worker thread is not using it.
    // The callback is a plain function with no user data (null pointer).
    unsafe {
        sqlite3_set_authorizer(db, Some(authorize), std::ptr::null_mut());
        // Largest string or blob SQLite may build, e.g. stops
        // `randomblob(1000000000)` from allocating a gigabyte.
        sqlite3_limit(db, SQLITE_LIMIT_LENGTH, max_value);
        sqlite3_limit(db, SQLITE_LIMIT_SQL_LENGTH, max_sql);
    }
}

/// The authorizer callback. SQLite passes the action code and up to four
/// strings whose meaning depends on the action; for `SQLITE_FUNCTION` the
/// fourth argument (`arg4`) is the function name.
unsafe extern "C" fn authorize(
    _user_data: *mut c_void,
    action: c_int,
    _arg3: *const c_char,
    arg4: *const c_char,
    _database: *const c_char,
    _trigger_or_view: *const c_char,
) -> c_int {
    match action {
        SQLITE_SELECT | SQLITE_READ | SQLITE_RECURSIVE => SQLITE_OK,
        SQLITE_FUNCTION => {
            if arg4.is_null() {
                return SQLITE_DENY;
            }
            // SAFETY: for SQLITE_FUNCTION SQLite passes the function name
            // as a valid NUL-terminated string that lives for this call.
            let name = unsafe { CStr::from_ptr(arg4) }.to_string_lossy();
            if is_allowed_function(&name) {
                SQLITE_OK
            } else {
                SQLITE_DENY
            }
        }
        // Everything else: INSERT, UPDATE, DELETE, CREATE_*, DROP_*,
        // ALTER_TABLE, PRAGMA, ATTACH, DETACH, TRANSACTION, SAVEPOINT,
        // ANALYZE, REINDEX, virtual table creation, …
        _ => SQLITE_DENY,
    }
}

fn is_allowed_function(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !FORBIDDEN_FUNCTIONS.contains(&lower.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forbidden_functions_are_refused_in_any_case() {
        assert!(is_allowed_function("count"));
        assert!(is_allowed_function("strftime"));
        assert!(!is_allowed_function("load_extension"));
        assert!(!is_allowed_function("LOAD_EXTENSION"));
        assert!(!is_allowed_function("fts3_tokenizer"));
    }
}
