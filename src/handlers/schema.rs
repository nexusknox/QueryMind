//! Showing and refreshing the connected database's schema.
//!
//! The schema itself is discovered by `crate::schema`; this module only
//! turns it into display-ready values and handles the refresh button.

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};

use super::home::{self, HomeView};
use crate::AppState;
use crate::connections::RefreshError;
use crate::connections::manager::RefreshOutcome;
use crate::error::AppError;
use crate::schema::{DatabaseSchema, ForeignKey, TableKind};

/// Re-reads the schema of the connected database.
pub async fn refresh(State(state): State<AppState>) -> Result<Response, AppError> {
    match state.connections.refresh_schema().await {
        Ok(RefreshOutcome::Changed) => {
            tracing::info!("schema refreshed: changes detected");
            Ok(Redirect::to("/?msg=schema_changed").into_response())
        }
        Ok(RefreshOutcome::Unchanged) => Ok(Redirect::to("/?msg=schema_unchanged").into_response()),
        Err(RefreshError::NotConnected) => Ok(Redirect::to("/?msg=not_connected").into_response()),
        Err(err) => {
            let detail = std::error::Error::source(&err).map(ToString::to_string);
            tracing::warn!(error = %err, detail = ?detail, "schema refresh failed");
            let status = match err {
                RefreshError::ConnectionChanged => StatusCode::CONFLICT,
                RefreshError::TooLarge { .. } => StatusCode::UNPROCESSABLE_ENTITY,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            };
            home::render(
                &state,
                status,
                HomeView {
                    error: Some(err.to_string()),
                    ..HomeView::default()
                },
            )
            .await
        }
    }
}

/// The schema as the homepage displays it. Every string here comes from
/// the user's database; Askama HTML-escapes them when rendering.
pub(super) struct SchemaView {
    pub tables: Vec<TableView>,
    pub relationships: Vec<RelationshipView>,
    pub table_count: usize,
    pub view_count: usize,
    pub virtual_count: usize,
}

pub(super) struct TableView {
    /// HTML id for in-page links. Built from the table's position, not its
    /// name, because names may contain characters that aren't valid in ids.
    pub anchor: String,
    pub name: String,
    pub kind: &'static str,
    pub columns: Vec<ColumnView>,
    pub indexes: Vec<IndexView>,
    /// e.g. `orders.customer_id`.
    pub referenced_by: Vec<String>,
    pub inspect_failed: bool,
}

pub(super) struct ColumnView {
    pub name: String,
    pub data_type: String,
    /// `PK`, or `PK 2` for the second column of a composite key.
    pub primary_key: Option<String>,
    pub not_null: bool,
    pub default_value: Option<String>,
    /// e.g. `customers.id`.
    pub references: Vec<String>,
}

pub(super) struct IndexView {
    pub name: String,
    pub columns: String,
    pub unique: bool,
    pub partial: bool,
    pub origin: &'static str,
}

pub(super) struct RelationshipView {
    pub from: String,
    pub to: String,
    pub from_anchor: String,
    /// `None` when the referenced table doesn't exist.
    pub to_anchor: Option<String>,
    pub on_delete: String,
}

impl SchemaView {
    pub(super) fn new(schema: &DatabaseSchema) -> Self {
        let anchor_of = |name: &str| {
            schema
                .tables
                .iter()
                .position(|t| t.name.eq_ignore_ascii_case(name))
                .map(anchor)
        };

        let tables = schema
            .tables
            .iter()
            .enumerate()
            .map(|(i, table)| {
                let pk_len = table.primary_key().len();
                TableView {
                    anchor: anchor(i),
                    name: table.name.clone(),
                    kind: table.kind.label(),
                    columns: table
                        .columns
                        .iter()
                        .map(|column| ColumnView {
                            name: column.name.clone(),
                            data_type: column.data_type.clone(),
                            primary_key: column.primary_key.map(|pos| {
                                if pk_len > 1 {
                                    format!("PK {pos}")
                                } else {
                                    "PK".to_owned()
                                }
                            }),
                            not_null: column.not_null,
                            default_value: column.default_value.clone(),
                            references: column_references(&table.foreign_keys, &column.name),
                        })
                        .collect(),
                    indexes: table
                        .indexes
                        .iter()
                        .map(|index| IndexView {
                            name: index.name.clone(),
                            columns: index
                                .columns
                                .iter()
                                .map(|c| c.as_deref().unwrap_or("(expression)"))
                                .collect::<Vec<_>>()
                                .join(", "),
                            unique: index.unique,
                            partial: index.partial,
                            origin: index.origin.label(),
                        })
                        .collect(),
                    referenced_by: schema
                        .referenced_by(&table.name)
                        .iter()
                        .map(|r| endpoint(r.from_table, &r.foreign_key.from_columns))
                        .collect(),
                    inspect_failed: table.inspect_failed,
                }
            })
            .collect();

        let relationships = schema
            .relationships()
            .iter()
            .map(|r| RelationshipView {
                from: endpoint(r.from_table, &r.foreign_key.from_columns),
                to: endpoint(&r.foreign_key.to_table, &r.foreign_key.to_columns),
                from_anchor: anchor_of(r.from_table).unwrap_or_default(),
                to_anchor: anchor_of(&r.foreign_key.to_table),
                on_delete: r.foreign_key.on_delete.clone(),
            })
            .collect();

        Self {
            tables,
            relationships,
            table_count: schema.count(TableKind::Table),
            view_count: schema.count(TableKind::View),
            virtual_count: schema.count(TableKind::Virtual),
        }
    }
}

fn anchor(index: usize) -> String {
    format!("table-{index}")
}

/// `orders.customer_id`, or `products (sku, region)` for composite keys,
/// or just `customers` when the columns are unknown.
fn endpoint(table: &str, columns: &[String]) -> String {
    match columns {
        [] => table.to_owned(),
        [column] => format!("{table}.{column}"),
        _ => format!("{table} ({})", columns.join(", ")),
    }
}

/// What a single column points at through the table's foreign keys.
fn column_references(keys: &[ForeignKey], column: &str) -> Vec<String> {
    keys.iter()
        .filter_map(|key| {
            let pos = key.from_columns.iter().position(|c| c == column)?;
            Some(match key.to_columns.get(pos) {
                Some(target) => format!("{}.{target}", key.to_table),
                None => key.to_table.clone(),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoints_are_readable() {
        assert_eq!(endpoint("customers", &[]), "customers");
        assert_eq!(
            endpoint("orders", &["customer_id".into()]),
            "orders.customer_id"
        );
        assert_eq!(
            endpoint("products", &["sku".into(), "region".into()]),
            "products (sku, region)"
        );
    }

    #[test]
    fn column_references_follow_key_positions() {
        let keys = [ForeignKey {
            from_columns: vec!["sku".into(), "region".into()],
            to_table: "products".into(),
            to_columns: vec!["code".into(), "area".into()],
            on_update: "NO ACTION".into(),
            on_delete: "NO ACTION".into(),
        }];
        assert_eq!(column_references(&keys, "region"), ["products.area"]);
        assert!(column_references(&keys, "id").is_empty());
    }
}
