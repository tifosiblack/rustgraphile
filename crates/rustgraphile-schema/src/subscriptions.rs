//! Row-change events. The database reports one per insert, update or delete on a table with a
//! primary key. The schema does not expose them: a plugin reads them from the channel in
//! `SchemaOptions::subscriptions` and adds its own `Subscription` fields (see `examples/custom-plugin`).

/// One row change as the database reports it. `table` is `schema.table`, and `primary_key` holds
/// the key columns only, never row data.
#[derive(Debug, Clone, PartialEq)]
pub struct RowChange {
    pub table: String,
    pub operation: String,
    pub primary_key: serde_json::Value,
}
