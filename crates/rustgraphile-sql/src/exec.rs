//! Executes planned queries against PostgreSQL.

use serde::de::DeserializeOwned;
use tokio_postgres::types::{Json, ToSql};

use crate::plan::Query;

/// A database error with the parts a client may need. `code` is the SQLSTATE.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbError {
    pub message: String,
    pub code: Option<String>,
    pub hint: Option<String>,
    pub constraint: Option<String>,
}

impl std::fmt::Display for DbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ExecError {
    #[error("{0}")]
    Db(DbError),
}

fn params(query: &Query) -> Vec<&(dyn ToSql + Sync)> {
    query
        .params
        .iter()
        .map(|p| p as &(dyn ToSql + Sync))
        .collect()
}

/// The JSON in column `idx` of `row`, decoded straight into `T`.
fn json_column<T, I>(row: &tokio_postgres::Row, idx: I) -> Option<T>
where
    T: DeserializeOwned,
    I: tokio_postgres::row::RowIndex + std::fmt::Display,
{
    row.get::<_, Option<Json<T>>>(idx).map(|json| json.0)
}

/// Runs `query` and returns the JSON in its `result` column (`None` when the
/// lookup found no row).
pub async fn execute(
    client: &tokio_postgres::Client,
    query: &Query,
) -> Result<Option<serde_json::Value>, ExecError> {
    trace(query);
    let row = client
        .query_one(&query.sql, &params(query))
        .await
        .map_err(|err| ExecError::Db(describe(&err)))?;
    Ok(json_column(&row, "result"))
}

/// Runs `query` through `statement`, which must be prepared on `client` for `query.sql`, and
/// decodes the JSON in its `result` column into `T`. Servers prepare through the pooled connection
/// so that later requests reuse the statement.
pub async fn run_prepared<T: DeserializeOwned>(
    client: &tokio_postgres::Client,
    statement: &tokio_postgres::Statement,
    query: &Query,
) -> Result<Option<T>, ExecError> {
    trace(query);
    let row = client
        .query_one(statement, &params(query))
        .await
        .map_err(|err| ExecError::Db(describe(&err)))?;
    Ok(json_column(&row, "result"))
}

/// Runs a statement built by [`combine_reads`] and returns the JSON of each of its `columns`
/// columns, decoded into `T`.
pub async fn execute_columns<T: DeserializeOwned>(
    client: &tokio_postgres::Client,
    statement: &tokio_postgres::Statement,
    query: &Query,
    columns: usize,
) -> Result<Vec<Option<T>>, ExecError> {
    trace(query);
    let row = client
        .query_one(statement, &params(query))
        .await
        .map_err(|err| ExecError::Db(describe(&err)))?;
    Ok((0..columns).map(|i| json_column(&row, i)).collect())
}

/// One statement that returns the result of each of `queries` as its own column, `c0`, `c1`, and
/// so on. Each query must be a read that yields one `result` row. Their placeholders are renumbered
/// into one parameter list.
pub fn combine_reads(queries: &[Query]) -> Query {
    let mut params = Vec::new();
    let mut columns = Vec::with_capacity(queries.len());
    for (i, query) in queries.iter().enumerate() {
        let offset = params.len();
        columns.push(format!("({}) AS \"c{i}\"", renumber(&query.sql, offset)));
        params.extend(query.params.iter().cloned());
    }
    Query {
        sql: format!("SELECT {}", columns.join(", ")),
        params,
    }
}

/// Adds `offset` to every `$n` placeholder. Planned SQL only puts placeholders outside quoted
/// identifiers and literals, so a `$` followed by digits is always one.
fn renumber(sql: &str, offset: usize) -> String {
    let mut out = String::with_capacity(sql.len());
    let mut chars = sql.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '$' {
            out.push(c);
            continue;
        }
        let mut digits = String::new();
        while let Some(d) = chars.peek().filter(|d| d.is_ascii_digit()) {
            digits.push(*d);
            chars.next();
        }
        match digits.parse::<usize>() {
            Ok(n) => out.push_str(&format!("${}", n + offset)),
            Err(_) => out.push('$'),
        }
    }
    out
}

/// Turns a PostgreSQL error into the parts a client may need.
pub fn describe(err: &tokio_postgres::Error) -> DbError {
    match err.as_db_error() {
        Some(db) => DbError {
            message: db.message().to_owned(),
            code: Some(db.code().code().to_owned()),
            hint: db.hint().map(str::to_owned),
            constraint: db.constraint().map(str::to_owned),
        },
        None => DbError {
            message: err.to_string(),
            code: None,
            hint: None,
            constraint: None,
        },
    }
}

/// Logs a statement before it runs: its SQL at `debug`, and its parameters, which can hold user
/// data, only at `trace`.
fn trace(query: &Query) {
    tracing::debug!(sql = %query.sql, params = query.params.len(), "statement");
    tracing::trace!(params = ?query.params, "statement parameters");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Param;

    #[test]
    fn combined_reads_renumber_placeholders_into_one_list() {
        let a = Query {
            sql: "SELECT json_build_object('x', $1::text) AS \"result\"".to_owned(),
            params: vec![Param::Text("a".to_owned())],
        };
        let b = Query {
            sql: "SELECT json_build_object('y', $1::text, 'z', $2::text) AS \"result\"".to_owned(),
            params: vec![Param::Text("b".to_owned()), Param::Text("c".to_owned())],
        };
        let combined = combine_reads(&[a, b]);
        assert_eq!(
            combined.sql,
            "SELECT (SELECT json_build_object('x', $1::text) AS \"result\") AS \"c0\", \
             (SELECT json_build_object('y', $2::text, 'z', $3::text) AS \"result\") AS \"c1\""
        );
        assert_eq!(combined.params.len(), 3);
    }
}
