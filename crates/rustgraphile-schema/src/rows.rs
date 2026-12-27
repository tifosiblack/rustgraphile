//! Rows of generated types for the fields of plugins. A resolver names a row by its primary key, and
//! the row is read here with the fields that the request selects.

use async_graphql::dynamic::{FieldValue, ResolverContext};
use async_graphql::{Error, Value};
use rustgraphile_model::{Model, ModelResource};
use rustgraphile_sql::{Param, Query, plan_rows};
use serde_json::Value as Json;

use crate::Database;
use crate::decode::Decoded;
use crate::resolve::{gql, model_of, value_field};
use crate::root::primary_key_columns;
use crate::selection::{Shape, selection_of};

const SAVEPOINT: &str = "rustgraphile_rows";

/// The table whose rows have the generated type `type_name`, if [`GeneratedRows`] can read them: it
/// has a primary key, and is not polymorphic.
pub fn row_resource<'m>(model: &'m Model, type_name: &str) -> Option<&'m ModelResource> {
    model.resources.iter().find(|r| {
        r.behavior.select
            && r.polymorphic.is_none()
            && r.type_name == type_name
            && r.unique_keys.iter().any(|key| key.is_primary)
    })
}

/// Reads the rows that a field of a generated type returns, with what the request selects under it.
#[derive(Debug, Clone)]
pub struct GeneratedRows {
    type_name: String,
    key: Vec<String>,
    /// Its first parameter holds the keys.
    query: Query,
}

impl GeneratedRows {
    /// Plans the read for the field that `ctx` resolves, whose type is `type_name` or a list of it.
    pub fn of(ctx: &ResolverContext<'_>, type_name: &str) -> Result<Self, Error> {
        let model = model_of(ctx)?;
        let resource = row_resource(model, type_name).ok_or_else(|| {
            gql(format!(
                "`{type_name}` is not the type of a table with a primary key"
            ))
        })?;
        let selection = selection_of(ctx, model, Shape::Object(resource))?;
        Ok(Self {
            type_name: type_name.to_owned(),
            key: primary_key_columns(resource),
            query: plan_rows(
                model,
                &resource.schema,
                &resource.table,
                String::new(),
                &selection,
            )
            .map_err(gql)?,
        })
    }

    /// Replaces each object in `value`, which is one object or a list, with the row whose primary key
    /// it holds under the SQL column names. The object's other properties are ignored. A row that does
    /// not exist, or that the request's role cannot see, is null, and is left out of a list.
    pub async fn load(
        &self,
        db: &dyn Database,
        value: Json,
    ) -> Result<Option<FieldValue<'static>>, Error> {
        let mut keys = Vec::new();
        self.collect_keys(&value, &mut keys)?;
        let mut rows = Vec::new().into_iter();
        if !keys.is_empty() {
            let mut query = self.query.clone();
            query.params[0] = Param::Text(Json::Array(keys).to_string());
            if let Some(Value::List(found)) = read(db, &query).await? {
                rows = found.into_iter();
            }
        }
        Ok(value_field(Some(place_rows(&value, &mut rows))))
    }

    fn collect_keys(&self, value: &Json, keys: &mut Vec<Json>) -> Result<(), Error> {
        match value {
            Json::Null => Ok(()),
            Json::Array(items) => items
                .iter()
                .try_for_each(|item| self.collect_keys(item, keys)),
            _ => {
                let key = self.key.iter().map(|column| match value.get(column) {
                    Some(part @ (Json::String(_) | Json::Number(_) | Json::Bool(_))) => {
                        Some(part.clone())
                    }
                    _ => None,
                });
                let key = key.collect::<Option<Vec<_>>>().ok_or_else(|| {
                    gql(format!(
                        "a `{}` must be returned as an object with its primary key: `{}`",
                        self.type_name,
                        self.key.join("`, `")
                    ))
                })?;
                keys.push(Json::Array(key));
                Ok(())
            }
        }
    }
}

/// `value` with the next of `rows` in place of each object. Lists drop what is null, because
/// async-graphql cannot complete a null object in a list.
fn place_rows(value: &Json, rows: &mut impl Iterator<Item = Value>) -> Value {
    match value {
        Json::Null => Value::Null,
        Json::Array(items) => {
            let items = items.iter().map(|item| place_rows(item, rows));
            Value::List(items.filter(|item| *item != Value::Null).collect())
        }
        _ => rows.next().unwrap_or(Value::Null),
    }
}

/// Runs `query` in a savepoint of its own, so that a failure leaves the request's transaction usable.
/// The statements are sent together, so reads of several fields can overlap on the connection.
async fn read(db: &dyn Database, query: &Query) -> Result<Option<Value>, Error> {
    let statement = db
        .prepare(&query.sql)
        .await
        .map_err(|err| gql(rustgraphile_sql::describe(&err)))?;
    let client = db.client();
    let run = rustgraphile_sql::run_prepared::<Decoded>(client, &statement, query);
    let row = if db.in_transaction() {
        let open = format!("SAVEPOINT {SAVEPOINT}");
        let close = format!("ROLLBACK TO SAVEPOINT {SAVEPOINT}; RELEASE SAVEPOINT {SAVEPOINT}");
        let (opened, row, closed) = tokio::join!(
            biased;
            client.batch_execute(&open),
            run,
            client.batch_execute(&close),
        );
        let failed = |err: tokio_postgres::Error| gql(rustgraphile_sql::describe(&err));
        opened.map_err(failed)?;
        let row = row.map_err(gql)?;
        closed.map_err(failed)?;
        row
    } else {
        run.await.map_err(gql)?
    };
    Ok(row.map(|decoded| decoded.0))
}
