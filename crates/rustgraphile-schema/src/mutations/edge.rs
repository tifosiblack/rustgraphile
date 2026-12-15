//! The `<row>Edge` field of mutation payloads: the written row as an edge, with its cursor.

use super::*;

/// What a payload's edges need: the row's node selection, its primary key and, for each
/// selected edge, the order its cursor counts in.
pub(crate) struct EdgeRequest<'a> {
    resource: &'a ModelResource,
    name: String,
    primary_key: Vec<String>,
    /// `(response key, order)` of each selection of the edge.
    edges: Vec<(String, Vec<rustgraphile_sql::OrderKey>)>,
}

impl<'a> EdgeRequest<'a> {
    /// The edges of `resource` the current payload selects, if any.
    pub(crate) fn of(
        ctx: &ResolverContext<'_>,
        model: &Model,
        resource: Option<&'a ModelResource>,
    ) -> Result<Option<Self>, Error> {
        let Some(resource) = resource.filter(|r| payload_edge_field(r).is_some()) else {
            return Ok(None);
        };
        let name = edge_field_name(resource);
        let filters = ctx.data::<std::sync::Arc<FilterSchema>>()?;
        let mut edges = Vec::new();
        for field in ctx.field().selection_set().filter(|f| f.name() == name) {
            let values: Vec<String> = match field
                .arguments()
                .map_err(|e| Error::new(e.message))?
                .into_iter()
                .find(|(arg, _)| arg.as_str() == "orderBy")
            {
                Some((_, value)) => {
                    crate::selection::one_or_many(value.into_json()?)?.unwrap_or_default()
                }
                None => vec!["PRIMARY_KEY_ASC".to_owned()],
            };
            let order =
                crate::order::parse_order(model, resource, filters, &values).map_err(Error::new)?;
            if order.iter().any(|key| key.related.is_some()) {
                return Err(Error::new(
                    "a payload edge cannot be ordered by a related table's values",
                ));
            }
            let key = field.alias().unwrap_or(&name).to_owned();
            if !edges.iter().any(|(k, _)| *k == key) {
                edges.push((key, order));
            }
        }
        if edges.is_empty() {
            return Ok(None);
        }
        Ok(Some(Self {
            resource,
            name,
            primary_key: primary_key_of(resource),
            edges,
        }))
    }

    /// Adds the edge's node selection and the primary key to the row the payload reads at
    /// `row_field`, and drops the edge itself, which the planner does not know.
    pub(crate) fn extend_selection(
        &self,
        ctx: &ResolverContext<'_>,
        model: &Model,
        selection: &mut Vec<Selection>,
        row_field: &str,
    ) -> Result<(), Error> {
        let resource = self.resource;
        let mut children = crate::selection::edge_node_selection(ctx, model, resource, &self.name)?;
        // The planner selects by field name, which is the column's exposed name (`id` is `rowId`).
        children.extend(self.primary_key.iter().map(|column| {
            Selection {
                response_key: pk_key(column),
                field: resource
                    .fields
                    .iter()
                    .find(|f| &f.column == column)
                    .map_or_else(|| column.clone(), |f| f.name.clone()),
                children: Vec::new(),
                args: None,
                call: Vec::new(),
            }
        }));
        selection.retain(|s| s.field != self.name);
        match selection.iter_mut().find(|s| s.field == row_field) {
            Some(row) => {
                for child in children {
                    if !row
                        .children
                        .iter()
                        .any(|c| c.response_key == child.response_key)
                    {
                        row.children.push(child);
                    }
                }
            }
            None => selection.push(Selection {
                response_key: row_field.to_owned(),
                field: row_field.to_owned(),
                children,
                args: None,
                call: Vec::new(),
            }),
        }
        Ok(())
    }

    /// Sets the edges of `payload` from the row read at `row_key`.
    pub(crate) async fn attach(
        &self,
        db: &dyn Database,
        payload: &mut Map<String, Json>,
        row_key: &str,
    ) -> Result<(), Error> {
        let row = payload.get(row_key).cloned().unwrap_or(Json::Null);
        for (key, order) in &self.edges {
            let cursor = edge_cursor(db, self, order, &row).await?;
            payload.insert(
                key.clone(),
                serde_json::json!({ "cursor": cursor, "node": row }),
            );
        }
        Ok(())
    }
}

/// The internal response key that carries a primary-key column, so it never clashes with a field
/// the client selects.
pub(super) fn pk_key(column: &str) -> String {
    format!("__pk_{column}")
}

/// The cursor of the edge of `row`: its position in the edge's order, as the `offset:N` cursors
/// of connections are. `None` when the row has no primary key value, such as a deleted row
/// that is no longer visible.
pub(super) async fn edge_cursor(
    db: &dyn Database,
    edge: &EdgeRequest<'_>,
    order: &[rustgraphile_sql::OrderKey],
    row: &Json,
) -> Result<Option<String>, Error> {
    let resource = edge.resource;
    let quote = |name: &str| format!("\"{}\"", name.replace('"', "\"\""));
    let mut params = Vec::with_capacity(edge.primary_key.len());
    let mut columns = Vec::with_capacity(edge.primary_key.len());
    let mut values = Vec::with_capacity(edge.primary_key.len());
    for column in &edge.primary_key {
        let Some(field) = resource.fields.iter().find(|f| &f.column == column) else {
            return Ok(None);
        };
        let value = match row.get(pk_key(column)) {
            None | Some(Json::Null) => return Ok(None),
            Some(Json::String(text)) => text.clone(),
            Some(other) => other.to_string(),
        };
        params.push(Param::Text(value));
        columns.push(quote(column));
        values.push(format!("${}::text::{}", params.len(), field.pg_type));
    }
    let (left, right) = if columns.len() == 1 {
        (columns[0].clone(), values[0].clone())
    } else {
        (
            format!("({})", columns.join(", ")),
            format!("({})", values.join(", ")),
        )
    };
    let table = format!("{}.{}", quote(&resource.schema), quote(&resource.table));
    let primary_order = order.len() <= edge.primary_key.len()
        && order
            .iter()
            .zip(&edge.primary_key)
            .all(|(key, column)| !key.descending && &key.column == column);
    let position = if primary_order {
        // Rows before this one in primary key order, which the primary key index counts.
        format!("SELECT count(*) FROM {table} WHERE {left} < {right}")
    } else {
        // The planner breaks ties by the primary key, so the position does too.
        let mut keys: Vec<String> = order
            .iter()
            .map(|key| {
                let dir = if key.descending { " DESC" } else { "" };
                format!("{}{dir}", quote(&key.column))
            })
            .collect();
        for column in &edge.primary_key {
            if !order.iter().any(|key| &key.column == column) {
                keys.push(quote(column));
            }
        }
        format!(
            "SELECT \"__n\" FROM (SELECT {}, row_number() OVER (ORDER BY {}) - 1 AS \"__n\" FROM {table}) AS \"__rows\" WHERE {left} = {right}",
            columns.join(", "),
            keys.join(", ")
        )
    };
    let sql = format!("SELECT json_build_object('count', ({position})) AS \"result\"");
    let counted = run_query(db, &rustgraphile_sql::Query { sql, params })
        .await
        .map_err(db_error)?;
    let position = counted
        .as_ref()
        .and_then(|value| value.get("count"))
        .and_then(Json::as_i64);
    Ok(position.map(|n| format!("offset:{n}")))
}
