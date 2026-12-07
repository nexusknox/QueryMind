//! Connections to external (user-provided) SQLite databases.
//!
//! These databases are what users ask questions about. They are kept
//! strictly apart from QueryMind's own application database:
//!
//! * only files inside the configured databases directory may be opened
//!   ([`allowed_dir`]);
//! * they are opened read-only, with `query_only` enabled, and nothing
//!   QueryMind does should change a single byte of them.

pub mod allowed_dir;
pub mod manager;
pub mod sqlite_file;

use std::io;

/// Reasons a database could not be connected.
///
/// The `Display` text of each variant is safe to show to users: it only
/// ever mentions paths relative to the databases directory. Underlying
/// I/O or SQLite errors are kept as `source` so they can be logged.
#[derive(Debug, thiserror::Error)]
pub enum ConnectionError {
    #[error("Enter the name of a database file.")]
    EmptyPath,
    #[error("Only databases inside the databases folder can be connected.")]
    OutsideAllowedDir,
    #[error("No database named \"{0}\" was found in the databases folder.")]
    NotFound(String),
    #[error("\"{0}\" is a folder, not a database file.")]
    NotAFile(String),
    #[error("QueryMind does not have permission to read \"{0}\".")]
    PermissionDenied(String),
    #[error("\"{0}\" is not a SQLite database.")]
    NotSqlite(String),
    #[error("\"{name}\" could not be opened as a SQLite database. It may be corrupt.")]
    Unreadable {
        name: String,
        #[source]
        source: sqlx::Error,
    },
    #[error("The structure of \"{name}\" could not be read.")]
    SchemaUnreadable {
        name: String,
        #[source]
        source: sqlx::Error,
    },
    #[error(
        "\"{name}\" is too large for QueryMind: it supports up to {} tables and views and {} columns in total.",
        crate::schema::MAX_SCHEMA_OBJECTS,
        crate::schema::MAX_SCHEMA_COLUMNS
    )]
    SchemaTooLarge { name: String },
    #[error("Could not read \"{name}\".")]
    Io {
        name: String,
        #[source]
        source: io::Error,
    },
}

/// Reasons the schema of the connected database could not be refreshed.
/// As with [`ConnectionError`], the `Display` text is safe to show.
#[derive(Debug, thiserror::Error)]
pub enum RefreshError {
    #[error("No database is connected.")]
    NotConnected,
    #[error(
        "The structure of \"{name}\" could not be read. The file may have been moved or damaged."
    )]
    Inspect {
        name: String,
        #[source]
        source: sqlx::Error,
    },
    #[error("The database was switched while its schema was being refreshed. Please try again.")]
    ConnectionChanged,
    #[error(
        "\"{name}\" has grown too large for QueryMind: it supports up to {} tables and views and {} columns in total. The previous schema is still shown.",
        crate::schema::MAX_SCHEMA_OBJECTS,
        crate::schema::MAX_SCHEMA_COLUMNS
    )]
    TooLarge { name: String },
}

impl ConnectionError {
    /// Builds the right variant for an I/O error on the file `name`.
    fn from_io(name: &str, err: io::Error) -> Self {
        match err.kind() {
            io::ErrorKind::NotFound => Self::NotFound(name.to_owned()),
            io::ErrorKind::PermissionDenied => Self::PermissionDenied(name.to_owned()),
            _ => Self::Io {
                name: name.to_owned(),
                source: err,
            },
        }
    }
}
