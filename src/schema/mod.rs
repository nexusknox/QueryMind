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

/// Most tables and views QueryMind will read from one database. Every
/// object is held in memory, shown on the page and described to the AI
/// model, so a file with an enormous catalog is refused rather than
/// allowed to exhaust memory.
pub const MAX_SCHEMA_OBJECTS: usize = 1_000;
/// Most columns, across all tables and views, QueryMind will read.
pub const MAX_SCHEMA_COLUMNS: usize = 20_000;

/// Why a schema could not be read.
#[derive(Debug, thiserror::Error)]
pub enum InspectError {
    #[error(transparent)]
    Sqlite(#[from] sqlx::Error),
    #[error("the database has more than {MAX_SCHEMA_OBJECTS} tables and views")]
    TooManyObjects,
    #[error("the database has more than {MAX_SCHEMA_COLUMNS} columns in total")]
    TooManyColumns,
}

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
    /// Constraints declared on this table that point at other tables.
    pub foreign_keys: Vec<ForeignKey>,
    /// Sorted by name. Includes the automatic indexes SQLite creates for
    /// `UNIQUE` and non-integer `PRIMARY KEY` constraints.
    pub indexes: Vec<Index>,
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

/// A `FOREIGN KEY` constraint: `from_columns` in the owning table refer to
/// `to_columns` in `to_table`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignKey {
    pub from_columns: Vec<String>,
    pub to_table: String,
    /// When the constraint names no columns (`REFERENCES customers`), it
    /// refers to the parent's primary key; those columns are filled in
    /// here when the parent table exists.
    pub to_columns: Vec<String>,
    /// e.g. `CASCADE`, `SET NULL` or `NO ACTION`.
    pub on_update: String,
    pub on_delete: String,
}

/// An index on a table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Index {
    pub name: String,
    /// Indexed columns in order. Expression parts (`lower(email)`) have no
    /// column name and appear as `None`.
    pub columns: Vec<Option<String>>,
    pub unique: bool,
    pub origin: IndexOrigin,
    /// Has a `WHERE` clause, so only some rows are indexed.
    pub partial: bool,
}

/// Why an index exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IndexOrigin {
    /// `CREATE INDEX`.
    Created,
    /// Created automatically for a `UNIQUE` constraint.
    Unique,
    /// Created automatically for a `PRIMARY KEY` constraint.
    PrimaryKey,
}

impl IndexOrigin {
    pub fn label(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Unique => "unique constraint",
            Self::PrimaryKey => "primary key",
        }
    }
}

/// A link between two tables, derived from a foreign key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Relationship<'a> {
    pub from_table: &'a str,
    pub foreign_key: &'a ForeignKey,
    /// `false` if the referenced table doesn't exist. SQLite allows such
    /// dangling constraints; they are reported rather than hidden.
    pub target_exists: bool,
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

    /// Every foreign-key relationship, in table order.
    pub fn relationships(&self) -> Vec<Relationship<'_>> {
        self.tables
            .iter()
            .flat_map(|table| {
                table.foreign_keys.iter().map(|fk| Relationship {
                    from_table: &table.name,
                    foreign_key: fk,
                    target_exists: self.table(&fk.to_table).is_some(),
                })
            })
            .collect()
    }

    /// Relationships whose foreign key points *at* `table`.
    pub fn referenced_by(&self, table: &str) -> Vec<Relationship<'_>> {
        self.relationships()
            .into_iter()
            .filter(|r| r.foreign_key.to_table.eq_ignore_ascii_case(table))
            .collect()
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
