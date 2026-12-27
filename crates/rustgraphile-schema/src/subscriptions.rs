//! Row-change events. The database reports one per insert, update or delete on a table with a
//! primary key. The schema does not expose them: a plugin reads them from the channel in
//! `SchemaOptions::subscriptions`, checks each with [`change_is_visible`], and adds its own
//! `Subscription` fields (see `examples/custom-plugin`).

use async_graphql::Error;
use rustgraphile_model::Model;
use serde_json::Value;

use crate::Database;
use crate::resolve::run_query;

/// One row change as the database reports it. `table` is `schema.table`, and `primary_key` holds
/// the key columns only, never row data.
#[derive(Debug, Clone, PartialEq)]
pub struct RowChange {
    pub table: String,
    pub operation: String,
    pub primary_key: serde_json::Value,
}

/// Whether the row that `change` names is visible to the session behind `db`. The session's role and
/// claims apply, so row-level security applies too. A deleted row is never visible, since it is gone
/// (see [`deletion_is_visible`]), and neither is a row that the change does not name. A subscriber should deliver a change only when
/// this returns `Ok(true)`.
pub async fn change_is_visible(
    db: &dyn Database,
    model: &Model,
    change: &RowChange,
) -> Result<bool, Error> {
    if change.operation == "DELETE" {
        return Ok(false);
    }
    let Some((schema, table)) = change.table.split_once('.') else {
        return Ok(false);
    };
    let Some(resource) = model.resource(schema, table) else {
        return Ok(false);
    };
    let Some(key) = resource.unique_keys.iter().find(|k| k.is_primary) else {
        return Ok(false);
    };
    let Some(values) = change.primary_key.as_object() else {
        return Ok(false);
    };
    let mut keys = Vec::with_capacity(key.columns.len());
    for column in &key.columns {
        let text = match values.get(column) {
            Some(Value::String(text)) => text.clone(),
            Some(value @ (Value::Number(_) | Value::Bool(_))) => value.to_string(),
            _ => return Ok(false),
        };
        keys.push((column.clone(), text));
    }
    let query = rustgraphile_sql::plan_row_visible(model, schema, table, &keys)
        .map_err(|err| Error::new(err.to_string()))?;
    let visible = run_query(db, &query)
        .await
        .map_err(|err| Error::new(err.to_string()))?;
    Ok(visible == Some(Value::Bool(true)))
}

/// Whether the session behind `db` may learn that the row which `change` names was deleted. The row is
/// gone, so row-level security can no longer be checked against it. The answer is therefore yes only
/// when the session's role may read the key and no row-level security applies to it on this table.
pub async fn deletion_is_visible(
    db: &dyn Database,
    model: &Model,
    change: &RowChange,
) -> Result<bool, Error> {
    let Some((schema, table)) = change.table.split_once('.') else {
        return Ok(false);
    };
    let query = rustgraphile_sql::plan_deletion_visible(model, schema, table)
        .map_err(|err| Error::new(err.to_string()))?;
    let visible = run_query(db, &query)
        .await
        .map_err(|err| Error::new(err.to_string()))?;
    Ok(visible == Some(Value::Bool(true)))
}
