//! Schema discovery for the connected database.
//!
//! The schema describes *shape*, never contents: it is read from SQLite's
//! catalog (`sqlite_master` and the `pragma_*` table-valued functions),
//! so no rows of user tables are ever fetched to build it.
//!
//! Every name in here (tables, columns, indexes, types, defaults) comes
//! from the user's database file and must be treated as untrusted text:
//! it is HTML-escaped when rendered, and later phases must not treat it as
//! instructions when it is shown to the AI model.

mod inspect;

pub use inspect::inspect;

/// Everything discovered about one database.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DatabaseSchema {
    /// Tables and views, sorted by name (case-insensitively).
    pub tables: Vec<TableSchema>,
}

/// Whether an entry is an ordinary table, a view or a virtual table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TableKind {
    Table,
    View,
    /// A table backed by a module such as FTS5 (`CREATE VIRTUAL TABLE`).
    Virtual,
}

impl TableKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Table => "table",
            Self::View => "view",
            Self::Virtual => "virtual table",
        }
    }
}

/// One table or view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableSchema {
    pub name: String,
    pub kind: TableKind,
    /// In declaration order.
    pub columns: Vec<Column>,
    /// `true` if SQLite could not describe this table (for example a
    /// virtual table whose module isn't available). Its other fields are
    /// then empty, but the rest of the schema is still usable.
    pub inspect_failed: bool,
}

/// One column of a table or view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    /// The declared type, e.g. `INTEGER` or `VARCHAR(40)`. SQLite allows
    /// columns without a type, so this may be empty.
    pub data_type: String,
    pub not_null: bool,
    /// The default value as written in `CREATE TABLE`, e.g. `'active'`.
    pub default_value: Option<String>,
    /// 1-based position within the primary key, or `None` if the column
    /// isn't part of it.
    pub primary_key: Option<u32>,
}

impl DatabaseSchema {
    /// Looks a table up by name. SQLite compares identifiers without
    /// regard to ASCII case, so this does too.
    pub fn table(&self, name: &str) -> Option<&TableSchema> {
        self.tables
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(name))
    }

    pub fn count(&self, kind: TableKind) -> usize {
        self.tables.iter().filter(|t| t.kind == kind).count()
    }
}

impl TableSchema {
    /// Primary key column names, in key order.
    pub fn primary_key(&self) -> Vec<&str> {
        let mut key: Vec<&Column> = self
            .columns
            .iter()
            .filter(|c| c.primary_key.is_some())
            .collect();
        key.sort_by_key(|c| c.primary_key);
        key.into_iter().map(|c| c.name.as_str()).collect()
    }
}
