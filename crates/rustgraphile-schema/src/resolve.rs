//! Helpers shared by resolvers: request data, arguments, query execution and results.

use crate::*;

/// Runs a planned query on `db`, preparing its SQL through the connection.
pub(crate) async fn run_query(
    db: &dyn Database,
    query: &rustgraphile_sql::Query,
) -> Result<Option<serde_json::Value>, rustgraphile_sql::ExecError> {
    run_query_as(db, query).await
}

/// Like [`run_query`], but decodes the result straight into a GraphQL value, so a read's rows are
/// parsed once.
pub(crate) async fn run_read(
    db: &dyn Database,
    query: &rustgraphile_sql::Query,
) -> Result<Option<Value>, rustgraphile_sql::ExecError> {
    let decoded: Option<decode::Decoded> = run_query_as(db, query).await?;
    Ok(decoded.map(|decoded| decoded.0))
}

async fn run_query_as<T: serde::de::DeserializeOwned>(
    db: &dyn Database,
    query: &rustgraphile_sql::Query,
) -> Result<Option<T>, rustgraphile_sql::ExecError> {
    let statement = db
        .prepare(&query.sql)
        .await
        .map_err(|err| rustgraphile_sql::ExecError::Db(rustgraphile_sql::describe(&err)))?;
    rustgraphile_sql::run_prepared(db.client(), &statement, query).await
}

pub(crate) fn database_of<'a>(ctx: &ResolverContext<'a>) -> Result<&'a Arc<dyn Database>, Error> {
    ctx.data::<Arc<dyn Database>>()
}

/// The model is shared through request data so resolvers can plan SQL.
pub(crate) fn model_of<'a>(ctx: &ResolverContext<'a>) -> Result<&'a Arc<Model>, Error> {
    ctx.data::<Arc<Model>>()
}

/// A read's result as a field result.
pub(crate) fn value_field(value: Option<Value>) -> Option<FieldValue<'static>> {
    match value {
        None | Some(Value::Null) => None,
        Some(value) => Some(types::wrap_abstract(value)),
    }
}

pub(crate) fn json_field(json: Option<serde_json::Value>) -> Option<FieldValue<'static>> {
    match json {
        None | Some(serde_json::Value::Null) => None,
        Some(value) => Some(types::wrap_abstract(
            Value::from_json(value).unwrap_or(Value::Null),
        )),
    }
}

pub(crate) fn optional_arg<T: serde::de::DeserializeOwned>(
    ctx: &ResolverContext<'_>,
    name: &str,
) -> Result<Option<T>, Error> {
    match ctx.args.get(name) {
        Some(accessor) => Ok(Some(accessor.deserialize::<T>()?)),
        None => Ok(None),
    }
}

/// A list argument of enum values. A single value is a list of one, as GraphQL input coercion has it.
pub(crate) fn list_arg(
    ctx: &ResolverContext<'_>,
    name: &str,
) -> Result<Option<Vec<String>>, Error> {
    match optional_arg::<serde_json::Value>(ctx, name)? {
        Some(value) => Ok(selection::one_or_many(value)?),
        None => Ok(None),
    }
}

pub(crate) fn param_arg(ctx: &ResolverContext<'_>, name: &str) -> Result<Param, Error> {
    let value: serde_json::Value = ctx.args.try_get(name)?.deserialize()?;
    match value {
        serde_json::Value::Number(n) => n
            .as_i64()
            .map(Param::Int)
            .ok_or_else(|| Error::new(format!("`{name}` must be an integer"))),
        serde_json::Value::String(s) => Ok(Param::Text(s)),
        _ => Err(Error::new(format!("`{name}` has an unsupported value"))),
    }
}

/// Cursors are `offset:N`, where N is the 0-based row position, or `offset:-K` for the row K rows
/// before the end, as `last` gives them without counting the rows.
pub(crate) fn parse_cursor(cursor: &str) -> Result<rustgraphile_sql::Position, Error> {
    cursor
        .strip_prefix("offset:")
        .and_then(|n| n.parse::<i64>().ok())
        .map(rustgraphile_sql::Position::of_cursor)
        .ok_or_else(|| Error::new("invalid cursor"))
}

pub(crate) fn gql(err: impl Display) -> Error {
    Error::new(err.to_string())
}
