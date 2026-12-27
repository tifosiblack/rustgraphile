//! What plugin fields need at build time and in their resolvers: the columns of the row they extend,
//! the caller's identity, and reads through the request's connection.

use std::collections::HashMap;
use std::sync::Arc;

use async_graphql::dynamic::{Field, FieldValue, ResolverContext};
use async_graphql::{Name, Value};
use bytes::BytesMut;
use rustgraphile_model::{Model, PluginField};
use rustgraphile_sql::{DbError, describe};
use tokio_postgres::types::{Format, IsNull, ToSql, Type};

use crate::{Database, SchemaError, SchemaOptions, type_field_names, types};

/// Who a request runs as. Request data, set by the server, for resolvers that decide by role or claim.
#[derive(Debug, Clone, Default)]
pub struct RequestAuth {
    /// The PostgreSQL role the request runs as. `None` is the database user of the connection.
    pub role: Option<String>,
    /// The verified claims of the bearer token. Empty for an anonymous request.
    pub claims: serde_json::Map<String, serde_json::Value>,
}

/// The fields plugins add, by object type.
type ObjectFields = HashMap<String, Vec<Field>>;

/// Collects the plugins' object fields by type, and records them in the model with the columns
/// they read, so that the planner fetches those columns.
pub(crate) fn with_object_fields(
    model: Arc<Model>,
    options: &SchemaOptions,
) -> Result<(Arc<Model>, ObjectFields), SchemaError> {
    let mut fields = ObjectFields::new();
    let mut recorded: Vec<(usize, PluginField)> = Vec::new();
    for (index, resource) in model.resources.iter().enumerate() {
        if !resource.behavior.select || resource.polymorphic.is_some() {
            continue;
        }
        let mut taken = type_field_names(resource);
        for plugin in &options.plugins {
            for (name, field) in plugin.object_fields(&model, resource) {
                if !taken.insert(name.clone()) {
                    return Err(SchemaError(format!(
                        "plugin `{}` adds field `{name}` to `{}`, which already has it",
                        plugin.name(),
                        resource.type_name
                    )));
                }
                let columns = plugin.required_columns(&model, resource, &name);
                if let Some(missing) = columns
                    .iter()
                    .find(|column| !resource.fields.iter().any(|f| &f.column == *column))
                {
                    return Err(SchemaError(format!(
                        "field `{name}` of plugin `{}` reads column `{missing}`, which `{}.{}` does not have",
                        plugin.name(),
                        resource.schema,
                        resource.table
                    )));
                }
                recorded.push((index, PluginField { name, columns }));
                fields
                    .entry(resource.type_name.clone())
                    .or_default()
                    .push(field);
            }
        }
    }
    if recorded.is_empty() {
        return Ok((model, fields));
    }
    let mut model = Arc::unwrap_or_clone(model);
    for (index, field) in recorded {
        model.resources[index].plugin_fields.push(field);
    }
    Ok((Arc::new(model), fields))
}

/// The columns that [`Plugin::required_columns`](crate::Plugin::required_columns) names for the
/// field being resolved, as an object keyed by SQL name. Values have the form they have in
/// responses, so a `bigint` is a string.
pub fn required_row<'a>(ctx: &ResolverContext<'a>) -> Option<&'a Value> {
    let field = ctx.field();
    let key = field.alias().unwrap_or(field.name());
    match types::parent_json(ctx.parent_value)? {
        Value::Object(row) => row.get(&Name::new(key)),
        _ => None,
    }
}

/// A JSON value as the result of a field. An object with a `__typename` resolves to that type, as
/// interface and union fields need.
pub fn json_result(value: serde_json::Value) -> Option<FieldValue<'static>> {
    if value.is_array() && !has_typed_items(&value) {
        // One value rather than a list of results, so that it suits a JSON scalar too.
        return Value::from_json(value).ok().map(FieldValue::value);
    }
    crate::resolve::json_field(Some(value))
}

/// Whether `value` is a list, at any depth, with an object that names its type.
fn has_typed_items(value: &serde_json::Value) -> bool {
    value.as_array().is_some_and(|items| {
        items
            .iter()
            .any(|item| item.get("__typename").is_some() || has_typed_items(item))
    })
}

const READ_SAVEPOINT: &str = "rustgraphile_plugin";
const WRITE_SAVEPOINT: &str = "rustgraphile_plugin_write";

/// Runs the `SELECT` in `sql` on the request's connection, with its role and claims, and returns the
/// rows as a JSON array of objects.
///
/// `params` bind to `$1`, `$2` and so on, and PostgreSQL infers their types. Objects are sent as JSON,
/// and arrays as PostgreSQL arrays.
///
/// The statement cannot write, and a failure leaves the request's transaction usable. It is sent
/// together with the statements that open and close its own scope, so reads of several fields can
/// overlap on the connection.
pub async fn query_json(
    db: &dyn Database,
    sql: &str,
    params: &[serde_json::Value],
) -> Result<serde_json::Value, DbError> {
    // The line break ends a trailing `--` comment.
    let sql = format!(
        "SELECT coalesce(json_agg(\"__r\"), '[]')::text FROM ({}\n) AS \"__r\"",
        statement(sql)
    );
    let params: Vec<TextParam> = params.iter().map(TextParam::new).collect();
    let typed = typed(&params);
    let (open, close) = if db.in_transaction() {
        (
            format!("SAVEPOINT {READ_SAVEPOINT}; SET LOCAL transaction_read_only = on"),
            format!("ROLLBACK TO SAVEPOINT {READ_SAVEPOINT}; RELEASE SAVEPOINT {READ_SAVEPOINT}"),
        )
    } else {
        ("BEGIN READ ONLY".to_owned(), "ROLLBACK".to_owned())
    };
    let client = db.client();
    // All three are sent before the first reply is awaited, so no other statement gets between them.
    let (opened, rows, closed) = tokio::join!(
        biased;
        client.batch_execute(&open),
        client.query_typed(&sql, &typed),
        client.batch_execute(&close),
    );
    let failed = |err: tokio_postgres::Error| describe(&err);
    opened.map_err(failed)?;
    let rows = rows.map_err(failed)?;
    closed.map_err(failed)?;
    json_rows(&rows)
}

/// Like [`query_json`], for a statement that may write: `INSERT`, `UPDATE`, `DELETE`, `MERGE` or a
/// `SELECT`. Returns the rows of its `RETURNING` clause, or none without one.
///
/// The write belongs to the request's transaction, and a request without one is an error. A failed
/// statement leaves the transaction usable. Only the resolver of a mutation should use it, one
/// statement at a time.
pub async fn execute_json(
    db: &dyn Database,
    sql: &str,
    params: &[serde_json::Value],
) -> Result<serde_json::Value, DbError> {
    if !db.in_transaction() {
        return Err(error(
            "this connection has no transaction to write in; send the mutation over HTTP",
        ));
    }
    let sql = statement(sql);
    let rows = if returns_rows(sql) {
        "coalesce(json_agg(\"__r\"), '[]')::text FROM \"__r\""
    } else {
        "'[]'::text"
    };
    let sql = format!("WITH \"__r\" AS ({sql}\n) SELECT {rows}");
    let params: Vec<TextParam> = params.iter().map(TextParam::new).collect();
    let typed = typed(&params);
    let client = db.client();
    let open = format!("SAVEPOINT {WRITE_SAVEPOINT}");
    let (opened, rows) = tokio::join!(
        biased;
        client.batch_execute(&open),
        client.query_typed(&sql, &typed),
    );
    opened.map_err(|err| describe(&err))?;
    let close = match &rows {
        Ok(_) => format!("RELEASE SAVEPOINT {WRITE_SAVEPOINT}"),
        Err(_) => {
            format!("ROLLBACK TO SAVEPOINT {WRITE_SAVEPOINT}; RELEASE SAVEPOINT {WRITE_SAVEPOINT}")
        }
    };
    let closed = client.batch_execute(&close).await;
    let rows = rows.map_err(|err| describe(&err))?;
    closed.map_err(|err| describe(&err))?;
    json_rows(&rows)
}

/// `sql` without the semicolon that ends it, so that it fits in a larger statement.
fn statement(sql: &str) -> &str {
    sql.trim().trim_end_matches(';')
}

/// Whether PostgreSQL lets a query read from `sql`: it does not when a write has no `RETURNING`.
fn returns_rows(sql: &str) -> bool {
    let mut words = sql
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|word| !word.is_empty());
    let writes = words.next().is_some_and(|first| {
        ["insert", "update", "delete", "merge"]
            .iter()
            .any(|verb| first.eq_ignore_ascii_case(verb))
    });
    !writes || words.any(|word| word.eq_ignore_ascii_case("returning"))
}

fn typed(params: &[TextParam]) -> Vec<(&(dyn ToSql + Sync), Type)> {
    params
        .iter()
        .map(|p| (p as &(dyn ToSql + Sync), Type::UNKNOWN))
        .collect()
}

fn json_rows(rows: &[tokio_postgres::Row]) -> Result<serde_json::Value, DbError> {
    let text: &str = rows.first().map_or("[]", |row| row.get(0));
    serde_json::from_str(text).map_err(|err| error(&err.to_string()))
}

fn error(message: &str) -> DbError {
    DbError {
        message: message.to_owned(),
        code: None,
        hint: None,
        constraint: None,
    }
}

/// A parameter sent as text, for PostgreSQL to read as the type it infers.
#[derive(Debug)]
struct TextParam(Option<String>);

impl TextParam {
    fn new(value: &serde_json::Value) -> Self {
        Self(match value {
            serde_json::Value::Null => None,
            serde_json::Value::String(text) => Some(text.clone()),
            serde_json::Value::Array(items) => Some(array_literal(items)),
            other => Some(other.to_string()),
        })
    }
}

/// `items` as a PostgreSQL array literal, such as `{"a","b",NULL}`.
fn array_literal(items: &[serde_json::Value]) -> String {
    let items: Vec<String> = items
        .iter()
        .map(|item| match item {
            serde_json::Value::Null => "NULL".to_owned(),
            serde_json::Value::Array(nested) => array_literal(nested),
            serde_json::Value::String(text) => array_item(text),
            other => array_item(&other.to_string()),
        })
        .collect();
    format!("{{{}}}", items.join(","))
}

fn array_item(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

impl ToSql for TextParam {
    fn to_sql(
        &self,
        _: &Type,
        out: &mut BytesMut,
    ) -> Result<IsNull, Box<dyn std::error::Error + Sync + Send>> {
        Ok(match &self.0 {
            Some(text) => {
                out.extend_from_slice(text.as_bytes());
                IsNull::No
            }
            None => IsNull::Yes,
        })
    }

    fn accepts(_: &Type) -> bool {
        true
    }

    fn encode_format(&self, _: &Type) -> Format {
        Format::Text
    }

    tokio_postgres::types::to_sql_checked!();
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn arrays_are_sent_as_postgres_literals() {
        assert_eq!(
            TextParam::new(&json!(["a\"b", "c\\d", null, 1, [true]]))
                .0
                .as_deref(),
            Some(r#"{"a\"b","c\\d",NULL,"1",{"true"}}"#)
        );
    }

    #[test]
    fn writes_return_rows_only_with_a_returning_clause() {
        assert!(returns_rows("select 1"));
        assert!(returns_rows("insert into t values (1) RETURNING id"));
        assert!(!returns_rows("\n Insert into t values (1)"));
        assert!(returns_rows("with a as (select 1) select * from a"));
    }
}
