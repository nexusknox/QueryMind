//! Checking proposed SQL with a real SQL parser before it can run.
//!
//! The SQL is parsed into a syntax tree with `sqlparser` (SQLite dialect)
//! and walked node by node. Only a single read-only `SELECT` (optionally
//! with `WITH` and set operations such as `UNION`) over tables and views
//! that exist in the connected database is accepted.
//!
//! This is the first of several layers. Even if a query slipped past it,
//! the execution layer still runs it under a SQLite authorizer that only
//! permits reading, on a connection opened read-only with `query_only`.

use std::collections::HashSet;
use std::ops::ControlFlow;

use sqlparser::ast::{Expr, ObjectName, Query, SetExpr, Statement, TableFactor, Visit, Visitor};
use sqlparser::dialect::SQLiteDialect;
use sqlparser::parser::Parser;

use crate::schema::DatabaseSchema;

/// Longest SQL text accepted. Generated queries are far shorter; this
/// stops pathological input before parsing.
pub const MAX_SQL_CHARS: usize = 20_000;

/// Deepest nesting the parser will follow (subqueries, parentheses).
const MAX_NESTING: usize = 50;

/// SQL functions that are never allowed, even inside a `SELECT`: they can
/// load native code or touch files in some SQLite builds. The authorizer
/// in the execution layer blocks them as well.
pub(crate) const FORBIDDEN_FUNCTIONS: [&str; 5] = [
    "load_extension",
    "fts3_tokenizer",
    "readfile",
    "writefile",
    "edit",
];

/// SQL that passed validation.
///
/// The field is private and the only constructor is [`validate`], so the
/// type system guarantees the execution layer can never be handed SQL that
/// skipped validation: "never run an unvalidated model response" is
/// enforced by the compiler rather than by convention.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedQuery {
    sql: String,
}

impl ValidatedQuery {
    pub fn sql(&self) -> &str {
        &self.sql
    }

    /// Skips validation. Only for tests of the execution layer's own
    /// safeguards; not compiled into the application.
    #[cfg(test)]
    pub(crate) fn for_tests(sql: &str) -> Self {
        Self {
            sql: sql.to_owned(),
        }
    }
}

/// Why a query was rejected. Every message is safe to show to the user.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ValidationError {
    #[error("The query is empty.")]
    Empty,
    #[error("The query is too long (over {MAX_SQL_CHARS} characters).")]
    TooLong,
    #[error("The query could not be parsed as SQL: {0}")]
    Syntax(String),
    #[error("Only one SQL statement can be run at a time.")]
    MultipleStatements,
    #[error(
        "Only SELECT queries are allowed. This query is {0}, which could change the database or its settings."
    )]
    NotSelect(String),
    #[error("Only SELECT queries are allowed. This query contains {0}.")]
    ForbiddenClause(&'static str),
    #[error("The query refers to a table or view that does not exist: {0}.")]
    UnknownTable(String),
    #[error(
        "The query refers to another database ({0}). Only the connected database can be queried."
    )]
    OtherDatabase(String),
    #[error("Table-valued functions such as {0}(…) are not allowed.")]
    TableFunction(String),
    #[error("The function {0}() is not allowed.")]
    ForbiddenFunction(String),
}

/// Parses `sql` and checks it is a single read-only query over tables and
/// views in `schema`.
pub fn validate(sql: &str, schema: &DatabaseSchema) -> Result<ValidatedQuery, ValidationError> {
    let trimmed = sql.trim();
    if trimmed.is_empty() {
        return Err(ValidationError::Empty);
    }
    if trimmed.chars().count() > MAX_SQL_CHARS {
        return Err(ValidationError::TooLong);
    }

    let dialect = SQLiteDialect {};
    let statements = Parser::new(&dialect)
        .with_recursion_limit(MAX_NESTING)
        .try_with_sql(trimmed)
        .and_then(|mut parser| parser.parse_statements())
        .map_err(|err| ValidationError::Syntax(parse_error_text(&err.to_string())))?;

    let statement = match statements.as_slice() {
        [] => return Err(ValidationError::Empty),
        [one] => one,
        _ => return Err(ValidationError::MultipleStatements),
    };
    if !matches!(statement, Statement::Query(_)) {
        return Err(ValidationError::NotSelect(statement_kind(statement)));
    }

    let mut checker = Checker {
        known: schema
            .tables
            .iter()
            .map(|table| table.name.to_lowercase())
            .collect(),
        ctes: HashSet::new(),
    };
    if let ControlFlow::Break(err) = statement.visit(&mut checker) {
        return Err(err);
    }

    Ok(ValidatedQuery {
        sql: trimmed.to_owned(),
    })
}

/// Walks every node of the syntax tree. `sqlparser`'s `Visitor` trait calls
/// the `pre_visit_*` methods as it descends; returning
/// `ControlFlow::Break(err)` stops the walk with that error.
struct Checker {
    /// Lowercased names of the tables and views in the schema.
    known: HashSet<String>,
    /// Lowercased names defined by `WITH` clauses seen so far.
    ctes: HashSet<String>,
}

impl Visitor for Checker {
    type Break = ValidationError;

    fn pre_visit_statement(&mut self, statement: &Statement) -> ControlFlow<ValidationError> {
        // The top-level statement is a query (checked before walking).
        // Anything else appearing deeper, e.g. `WITH x AS (…) DELETE …` or
        // an INSERT nested in a set expression, is a write.
        match statement {
            Statement::Query(_) => ControlFlow::Continue(()),
            other => ControlFlow::Break(ValidationError::NotSelect(statement_kind(other))),
        }
    }

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<ValidationError> {
        if let Some(with) = &query.with {
            for cte in &with.cte_tables {
                self.ctes.insert(cte.alias.name.value.to_lowercase());
            }
        }
        if !query.locks.is_empty() {
            return ControlFlow::Break(ValidationError::ForbiddenClause("a locking clause"));
        }
        if query.for_clause.is_some()
            || query.settings.is_some()
            || query.format_clause.is_some()
            || !query.pipe_operators.is_empty()
        {
            return ControlFlow::Break(ValidationError::ForbiddenClause(
                "a clause SQLite does not support",
            ));
        }
        check_set_expr(&query.body)
    }

    fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<ValidationError> {
        match factor {
            TableFactor::Table { name, args, .. } => {
                if args.is_some() {
                    // `pragma_table_info('t')` and other table-valued
                    // functions look like a table with arguments.
                    return ControlFlow::Break(ValidationError::TableFunction(name.to_string()));
                }
                self.check_table(name)
            }
            // Subqueries and parenthesised joins are walked further.
            TableFactor::Derived { .. } | TableFactor::NestedJoin { .. } => {
                ControlFlow::Continue(())
            }
            other => ControlFlow::Break(ValidationError::ForbiddenClause(match other {
                TableFactor::Function { .. } | TableFactor::TableFunction { .. } => {
                    "a table-valued function"
                }
                _ => "an unsupported kind of table reference",
            })),
        }
    }

    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<ValidationError> {
        if let Expr::Function(function) = expr {
            let name = function
                .name
                .0
                .last()
                .map(|part| {
                    part.to_string()
                        .trim_matches(['"', '`', '[', ']'])
                        .to_lowercase()
                })
                .unwrap_or_default();
            if FORBIDDEN_FUNCTIONS.contains(&name.as_str()) {
                return ControlFlow::Break(ValidationError::ForbiddenFunction(name));
            }
        }
        ControlFlow::Continue(())
    }
}

impl Checker {
    /// Accepts `table`, `main.table` (and `"quoted"` forms) when the table
    /// exists in the schema or was defined by a `WITH` clause.
    fn check_table(&self, name: &ObjectName) -> ControlFlow<ValidationError> {
        let parts: Vec<String> = name
            .0
            .iter()
            .map(|part| match part.as_ident() {
                Some(ident) => ident.value.clone(),
                None => part.to_string(),
            })
            .collect();
        let table = match parts.as_slice() {
            [table] => table,
            [schema, table] if schema.eq_ignore_ascii_case("main") => table,
            [schema, _] => {
                return ControlFlow::Break(ValidationError::OtherDatabase(schema.clone()));
            }
            _ => return ControlFlow::Break(ValidationError::UnknownTable(name.to_string())),
        };
        let lower = table.to_lowercase();
        if parts.len() == 1 && self.ctes.contains(&lower) {
            return ControlFlow::Continue(());
        }
        if self.known.contains(&lower) {
            ControlFlow::Continue(())
        } else {
            ControlFlow::Break(ValidationError::UnknownTable(table.clone()))
        }
    }
}

/// Only `SELECT`, `VALUES`, nested queries and set operations are allowed
/// as a query body.
fn check_set_expr(body: &SetExpr) -> ControlFlow<ValidationError> {
    match body {
        SetExpr::Select(_) | SetExpr::Query(_) | SetExpr::Values(_) => ControlFlow::Continue(()),
        SetExpr::SetOperation { left, right, .. } => {
            check_set_expr(left)?;
            check_set_expr(right)
        }
        SetExpr::Insert(statement)
        | SetExpr::Update(statement)
        | SetExpr::Delete(statement)
        | SetExpr::Merge(statement) => {
            ControlFlow::Break(ValidationError::NotSelect(statement_kind(statement)))
        }
        SetExpr::Table(_) => {
            ControlFlow::Break(ValidationError::ForbiddenClause("a TABLE statement"))
        }
    }
}

/// A short, human-readable name for a rejected statement, e.g.
/// "a DELETE statement", taken from its first keyword.
fn statement_kind(statement: &Statement) -> String {
    let text = statement.to_string();
    let words: Vec<String> = text
        .split_whitespace()
        .take(2)
        .map(str::to_uppercase)
        .collect();
    let keyword = match words.as_slice() {
        [first, second]
            if matches!(first.as_str(), "CREATE" | "ALTER" | "DROP")
                && second.chars().all(|c| c.is_ascii_alphabetic()) =>
        {
            format!("{first} {second}")
        }
        [first, ..] => first.clone(),
        [] => return "not a SELECT".to_owned(),
    };
    let article = if keyword.starts_with(['A', 'E', 'I', 'O', 'U']) {
        "an"
    } else {
        "a"
    };
    format!("{article} {keyword} statement")
}

/// `sqlparser` errors start with "sql parser error: "; drop that prefix and
/// keep the message short.
fn parse_error_text(raw: &str) -> String {
    let text = raw.strip_prefix("sql parser error: ").unwrap_or(raw);
    let mut short: String = text.chars().take(200).collect();
    if text.chars().count() > 200 {
        short.push('…');
    }
    short
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::{TableKind, TableSchema};

    fn schema() -> DatabaseSchema {
        let table = |name: &str, kind| TableSchema {
            name: name.to_owned(),
            kind,
            columns: Vec::new(),
            foreign_keys: Vec::new(),
            indexes: Vec::new(),
            inspect_failed: false,
        };
        DatabaseSchema {
            tables: vec![
                table("customers", TableKind::Table),
                table("orders", TableKind::Table),
                table("Order Items", TableKind::Table),
                table("big_orders", TableKind::View),
            ],
        }
    }

    fn check(sql: &str) -> Result<ValidatedQuery, ValidationError> {
        validate(sql, &schema())
    }

    #[test]
    fn accepts_read_only_queries() {
        for sql in [
            "SELECT * FROM customers",
            "select name from customers where id = 1;",
            "SELECT c.name, COUNT(o.id) FROM customers c LEFT JOIN orders o ON o.customer_id = c.id GROUP BY c.id ORDER BY 2 DESC LIMIT 5",
            "SELECT * FROM main.orders",
            r#"SELECT * FROM "Order Items""#,
            "SELECT * FROM big_orders",
            "SELECT name FROM customers UNION SELECT 'x'",
            "WITH totals AS (SELECT customer_id, SUM(total) AS t FROM orders GROUP BY 1) SELECT * FROM totals",
            "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM n WHERE x < 5) SELECT x FROM n",
            "SELECT (SELECT COUNT(*) FROM orders) AS total",
            "SELECT * FROM customers WHERE id IN (SELECT customer_id FROM orders)",
            "SELECT 1",
            "  -- leading comment\nSELECT 1",
        ] {
            let query = check(sql).unwrap_or_else(|err| panic!("{sql}: {err}"));
            assert_eq!(query.sql(), sql.trim());
        }
    }

    #[test]
    fn rejects_writes_and_admin_statements() {
        for sql in [
            "INSERT INTO customers (name) VALUES ('x')",
            "REPLACE INTO customers (id, name) VALUES (1, 'x')",
            "UPDATE customers SET name = 'x'",
            "DELETE FROM customers",
            "DROP TABLE customers",
            "ALTER TABLE customers ADD COLUMN x TEXT",
            "CREATE TABLE t (x INT)",
            "CREATE INDEX i ON customers(name)",
            "PRAGMA writable_schema = ON",
            "PRAGMA table_info(customers)",
            "ATTACH DATABASE 'other.db' AS other",
            "DETACH DATABASE other",
            "BEGIN",
            "VACUUM",
            "WITH x AS (SELECT 1) DELETE FROM customers",
            "WITH x AS (SELECT 1) INSERT INTO customers SELECT * FROM x",
        ] {
            assert!(
                matches!(
                    check(sql),
                    Err(ValidationError::NotSelect(_) | ValidationError::Syntax(_))
                ),
                "{sql} was not rejected as a non-SELECT: {:?}",
                check(sql)
            );
        }
    }

    #[test]
    fn rejection_names_the_statement() {
        let err = check("DELETE FROM customers").unwrap_err();
        assert_eq!(
            err.to_string(),
            "Only SELECT queries are allowed. This query is a DELETE statement, which could change the database or its settings."
        );
        let err = check("DROP TABLE customers").unwrap_err();
        assert!(err.to_string().contains("a DROP TABLE statement"), "{err}");
    }

    #[test]
    fn rejects_multiple_statements() {
        for sql in [
            "SELECT 1; SELECT 2",
            "SELECT * FROM customers; DELETE FROM customers",
            "SELECT 1;DROP TABLE customers;",
        ] {
            assert_eq!(
                check(sql),
                Err(ValidationError::MultipleStatements),
                "{sql}"
            );
        }
    }

    #[test]
    fn rejects_unknown_tables_and_other_databases() {
        assert_eq!(
            check("SELECT * FROM invoices"),
            Err(ValidationError::UnknownTable("invoices".into()))
        );
        assert_eq!(
            check("SELECT * FROM sqlite_master"),
            Err(ValidationError::UnknownTable("sqlite_master".into()))
        );
        assert!(matches!(
            check("SELECT * FROM other.customers"),
            Err(ValidationError::OtherDatabase(_))
        ));
        assert!(matches!(
            check("SELECT * FROM temp.customers"),
            Err(ValidationError::OtherDatabase(_))
        ));
        // Unknown tables are found inside subqueries too.
        assert!(matches!(
            check("SELECT * FROM customers WHERE id IN (SELECT id FROM secrets)"),
            Err(ValidationError::UnknownTable(_))
        ));
    }

    #[test]
    fn rejects_table_functions_and_dangerous_functions() {
        assert!(matches!(
            check("SELECT * FROM pragma_table_info('customers')"),
            Err(ValidationError::TableFunction(_))
        ));
        for sql in [
            "SELECT load_extension('evil')",
            "SELECT LOAD_EXTENSION('evil', 'init')",
            "SELECT name FROM customers WHERE load_extension('x') IS NULL",
            "SELECT readfile('/etc/passwd')",
            "SELECT fts3_tokenizer('simple')",
        ] {
            assert!(
                matches!(check(sql), Err(ValidationError::ForbiddenFunction(_))),
                "{sql}: {:?}",
                check(sql)
            );
        }
    }

    #[test]
    fn rejects_empty_garbage_and_oversized_input() {
        assert_eq!(check("   "), Err(ValidationError::Empty));
        assert_eq!(check(";"), Err(ValidationError::Empty));
        assert!(matches!(
            check("SELEC * FRM x"),
            Err(ValidationError::Syntax(_))
        ));
        let long = format!("SELECT {}1", "1 + ".repeat(MAX_SQL_CHARS / 4));
        assert_eq!(check(&long), Err(ValidationError::TooLong));
        // Deep nesting hits the parser's recursion limit instead of
        // overflowing the stack.
        let deep = format!("SELECT {}1{}", "(".repeat(500), ")".repeat(500));
        assert!(matches!(check(&deep), Err(ValidationError::Syntax(_))));
    }
}
