//! Plans for writes: create, update, delete and their bulk forms.

use super::*;

/// A column value for a write. `pg_type` is the column type as PostgreSQL renders it.
/// The value binds as text and is cast, so every column type accepts it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assignment {
    pub column: String,
    pub pg_type: String,
    pub value: Param,
}

/// Plans an insert. The payload is `{ <row_field>: <row> }`.
pub fn plan_create(
    model: &Model,
    schema: &str,
    table: &str,
    row_field: &str,
    assignments: &[Assignment],
    selection: &[Selection],
) -> Result<Query, PlanError> {
    let resource = find(model, schema, table)?;
    let mut planner = Planner::new(model);
    let write = if assignments.is_empty() {
        format!(
            "INSERT INTO {} DEFAULT VALUES RETURNING *",
            table_ref(resource)
        )
    } else {
        let columns: Vec<String> = assignments.iter().map(|a| quote(&a.column)).collect();
        let values: Vec<String> = assignments
            .iter()
            .map(|a| value_sql(&mut planner, a))
            .collect();
        format!(
            "INSERT INTO {} ({}) VALUES ({}) RETURNING *",
            table_ref(resource),
            columns.join(", "),
            values.join(", ")
        )
    };
    let row = planner.alias();
    let payload = payload(&mut planner, resource, &row, row_field, None, selection)?;
    let sql = format!(
        "WITH m AS ({write}) SELECT (SELECT {payload} FROM m AS {row} LIMIT 1) AS \"result\""
    );
    Ok(planner.finish(sql))
}

/// Plans an update of the row matching `keys`. Without assignments it returns the row unchanged.
/// The result is `NULL` when no row matches.
pub fn plan_update(
    model: &Model,
    schema: &str,
    table: &str,
    row_field: &str,
    keys: &[Assignment],
    assignments: &[Assignment],
    selection: &[Selection],
) -> Result<Query, PlanError> {
    let resource = find(model, schema, table)?;
    let mut planner = Planner::new(model);
    if assignments.is_empty() {
        let row = planner.alias();
        let condition = key_conditions(&mut planner, keys, Some(&row));
        let payload = payload(&mut planner, resource, &row, row_field, None, selection)?;
        let sql = format!(
            "SELECT (SELECT {payload} FROM {} AS {row} WHERE {condition} LIMIT 1) AS \"result\"",
            table_ref(resource)
        );
        return Ok(planner.finish(sql));
    }
    let sets: Vec<String> = assignments
        .iter()
        .map(|a| format!("{} = {}", quote(&a.column), value_sql(&mut planner, a)))
        .collect();
    let condition = key_conditions(&mut planner, keys, None);
    let write = format!(
        "UPDATE {} SET {} WHERE {condition} RETURNING *",
        table_ref(resource),
        sets.join(", ")
    );
    let row = planner.alias();
    let payload = payload(&mut planner, resource, &row, row_field, None, selection)?;
    let sql = format!(
        "WITH m AS ({write}) SELECT (SELECT {payload} FROM m AS {row} LIMIT 1) AS \"result\""
    );
    Ok(planner.finish(sql))
}

/// Plans a delete of the row matching `keys`. The payload is
/// `{ <row_field>: <deleted row>, <deleted_field>: <its node ID> }`, or `NULL` when nothing matched.
pub fn plan_delete(
    model: &Model,
    schema: &str,
    table: &str,
    row_field: &str,
    deleted_field: &str,
    keys: &[Assignment],
    selection: &[Selection],
) -> Result<Query, PlanError> {
    let resource = find(model, schema, table)?;
    let mut planner = Planner::new(model);
    let condition = key_conditions(&mut planner, keys, None);
    let write = format!(
        "DELETE FROM {} WHERE {condition} RETURNING *",
        table_ref(resource)
    );
    let row = planner.alias();
    let payload = payload(
        &mut planner,
        resource,
        &row,
        row_field,
        Some(deleted_field),
        selection,
    )?;
    let sql = format!(
        "WITH m AS ({write}) SELECT (SELECT {payload} FROM m AS {row} LIMIT 1) AS \"result\""
    );
    Ok(planner.finish(sql))
}

/// What a bulk create does with a row whose primary key already exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConflictBehavior {
    /// A plain insert: a conflict is an error.
    #[default]
    Error,
    /// The conflicting row is left unchanged.
    DoNothing,
    /// The conflicting row is updated with the values given for it.
    Replace,
}

/// The primary key columns of `resource`, if it has one.
pub(super) fn primary_key(resource: &ModelResource) -> Option<Vec<String>> {
    resource
        .unique_keys
        .iter()
        .find(|k| k.is_primary)
        .map(|k| k.columns.clone())
}

/// Plans a bulk insert of `items`, each a list of assignments. A column that an item leaves out takes
/// its default, except under `Replace`, where the row keeps its existing value. The result is
/// `{ affected, items }`, read through the `affected` and `items` fields of `selection`.
pub fn plan_bulk_create(
    model: &Model,
    schema: &str,
    table: &str,
    items: &[Vec<Assignment>],
    conflict: ConflictBehavior,
    selection: &[Selection],
) -> Result<Query, PlanError> {
    let resource = find(model, schema, table)?;
    let mut planner = Planner::new(model);
    let mut columns: Vec<String> = Vec::new();
    for item in items {
        for assignment in item {
            if !columns.contains(&assignment.column) {
                columns.push(assignment.column.clone());
            }
        }
    }
    let write = if items.is_empty() {
        None
    } else {
        if columns.is_empty() {
            return Err(PlanError::InvalidFilter(
                "each item of a bulk create needs at least one field".to_owned(),
            ));
        }
        Some(bulk_insert_ctes(
            &mut planner,
            resource,
            table,
            items,
            &columns,
            conflict,
        )?)
    };
    bulk_result_ctes(planner, resource, write, selection)
}

/// The CTEs of a bulk insert, ending with `m` as the rows written. Under `Replace` an item that leaves a
/// column out must keep the row's value, but `DEFAULT` would overwrite it, so such items are split into
/// one INSERT per set of provided columns.
fn bulk_insert_ctes(
    planner: &mut Planner<'_>,
    resource: &ModelResource,
    table: &str,
    items: &[Vec<Assignment>],
    columns: &[String],
    conflict: ConflictBehavior,
) -> Result<String, PlanError> {
    if conflict == ConflictBehavior::Replace
        && let Some(key) = primary_key(resource)
    {
        let keys: Vec<Vec<&Assignment>> = items
            .iter()
            .filter_map(|item| {
                key.iter()
                    .map(|c| item.iter().find(|a| &a.column == c))
                    .collect()
            })
            .collect();
        for (index, item_key) in keys.iter().enumerate() {
            if keys[..index].contains(item_key) {
                return Err(PlanError::InvalidFilter(format!(
                    "`{table}` has two items with the same primary key"
                )));
            }
        }
    }
    let mut inserts = Vec::new();
    for (group_columns, rows) in insert_groups(items, columns, conflict) {
        inserts.push(insert_sql(
            planner,
            resource,
            table,
            &group_columns,
            &rows,
            conflict,
        )?);
    }
    if let [insert] = inserts.as_slice() {
        return Ok(format!("m AS ({insert})"));
    }
    let names: Vec<String> = (0..inserts.len()).map(|i| format!("g{i}")).collect();
    let mut ctes: Vec<String> = names
        .iter()
        .zip(&inserts)
        .map(|(name, insert)| format!("{name} AS ({insert})"))
        .collect();
    let union: Vec<String> = names
        .iter()
        .map(|name| format!("SELECT * FROM {name}"))
        .collect();
    ctes.push(format!("m AS ({})", union.join(" UNION ALL ")));
    Ok(ctes.join(", "))
}

/// The rows of each INSERT in a bulk create, with the columns it names. Every item shares the batch's
/// columns, except under `Replace`, where items are grouped by the columns they provide. An item with no
/// fields is kept on its own.
fn insert_groups<'a>(
    items: &'a [Vec<Assignment>],
    columns: &[String],
    conflict: ConflictBehavior,
) -> Vec<(Vec<String>, Vec<&'a [Assignment]>)> {
    if conflict != ConflictBehavior::Replace {
        return vec![(columns.to_vec(), items.iter().map(Vec::as_slice).collect())];
    }
    let mut groups: Vec<(Vec<String>, Vec<&'a [Assignment]>)> = Vec::new();
    for item in items {
        let item_columns: Vec<String> = columns
            .iter()
            .filter(|c| item.iter().any(|a| &a.column == *c))
            .cloned()
            .collect();
        match groups
            .iter_mut()
            .find(|(names, _)| !names.is_empty() && *names == item_columns)
        {
            Some((_, rows)) => rows.push(item.as_slice()),
            None => groups.push((item_columns, vec![item.as_slice()])),
        }
    }
    groups
}

/// One INSERT of a bulk create over `columns`. A row that leaves a column out gets its default. With no
/// columns the single row is a `DEFAULT VALUES` insert.
fn insert_sql(
    planner: &mut Planner<'_>,
    resource: &ModelResource,
    table: &str,
    columns: &[String],
    rows: &[&[Assignment]],
    conflict: ConflictBehavior,
) -> Result<String, PlanError> {
    let conflict_sql = match conflict {
        ConflictBehavior::Error => String::new(),
        ConflictBehavior::DoNothing | ConflictBehavior::Replace => {
            let key = primary_key(resource).ok_or_else(|| {
                PlanError::InvalidFilter(format!("`{table}` needs a primary key for onConflict"))
            })?;
            let target: Vec<String> = key.iter().map(|c| quote(c)).collect();
            let updates: Vec<String> = columns
                .iter()
                .filter(|c| !key.contains(c))
                .map(|c| format!("{0} = EXCLUDED.{0}", quote(c)))
                .collect();
            if conflict == ConflictBehavior::Replace && !updates.is_empty() {
                format!(
                    " ON CONFLICT ({}) DO UPDATE SET {}",
                    target.join(", "),
                    updates.join(", ")
                )
            } else {
                format!(" ON CONFLICT ({}) DO NOTHING", target.join(", "))
            }
        }
    };
    if columns.is_empty() {
        return Ok(format!(
            "INSERT INTO {} DEFAULT VALUES{conflict_sql} RETURNING *",
            table_ref(resource)
        ));
    }
    let mut value_rows = Vec::with_capacity(rows.len());
    for item in rows {
        let mut values = Vec::with_capacity(columns.len());
        for column in columns {
            match item.iter().find(|a| &a.column == column) {
                Some(assignment) => values.push(value_sql(planner, assignment)),
                None => values.push("DEFAULT".to_owned()),
            }
        }
        value_rows.push(format!("({})", values.join(", ")));
    }
    let column_list: Vec<String> = columns.iter().map(|c| quote(c)).collect();
    Ok(format!(
        "INSERT INTO {} ({}) VALUES {}{conflict_sql} RETURNING *",
        table_ref(resource),
        column_list.join(", "),
        value_rows.join(", ")
    ))
}

/// Plans an update of every row that `filter` matches, setting the `patch` assignments. The result is
/// `{ affected, items }`.
pub fn plan_bulk_update(
    model: &Model,
    schema: &str,
    table: &str,
    patch: &[Assignment],
    filter: &Filter,
    selection: &[Selection],
) -> Result<Query, PlanError> {
    if patch.is_empty() {
        return Err(PlanError::InvalidFilter(
            "a bulk update needs a field to set".to_owned(),
        ));
    }
    let resource = find(model, schema, table)?;
    let mut planner = Planner::new(model);
    let alias = planner.alias();
    let mut sets = Vec::new();
    for assignment in patch {
        sets.push(format!(
            "{} = {}",
            quote(&assignment.column),
            value_sql(&mut planner, assignment)
        ));
    }
    let condition = planner.filter_sql(resource, filter, &alias)?;
    let write = format!(
        "UPDATE {} AS {alias} SET {} WHERE {condition} RETURNING *",
        table_ref(resource),
        sets.join(", ")
    );
    bulk_result(planner, resource, Some(write), selection)
}

/// Plans a delete of every row that `filter` matches. The result is `{ affected, items }`, where
/// `items` are the deleted rows.
pub fn plan_bulk_delete(
    model: &Model,
    schema: &str,
    table: &str,
    filter: &Filter,
    selection: &[Selection],
) -> Result<Query, PlanError> {
    let resource = find(model, schema, table)?;
    let mut planner = Planner::new(model);
    let alias = planner.alias();
    let condition = planner.filter_sql(resource, filter, &alias)?;
    let write = format!(
        "DELETE FROM {} AS {alias} WHERE {condition} RETURNING *",
        table_ref(resource)
    );
    bulk_result(planner, resource, Some(write), selection)
}

/// Reads the rows whose keys match any of `keys` as a bulk result. Each entry of `keys` is one
/// row's key assignments.
pub fn plan_bulk_fetch(
    model: &Model,
    schema: &str,
    table: &str,
    keys: &[Vec<Assignment>],
    selection: &[Selection],
) -> Result<Query, PlanError> {
    let resource = find(model, schema, table)?;
    let mut planner = Planner::new(model);
    let alias = planner.alias();
    let write = if keys.is_empty() {
        None
    } else {
        let mut matches = Vec::with_capacity(keys.len());
        for key in keys {
            matches.push(format!(
                "({})",
                key_conditions(&mut planner, key, Some(&alias))
            ));
        }
        Some(format!(
            "SELECT * FROM {} AS {alias} WHERE {}",
            table_ref(resource),
            matches.join(" OR ")
        ))
    };
    bulk_result(planner, resource, write, selection)
}

/// Deletes the rows of a child table that reference a parent through `foreign` and whose primary key
/// is not one of `keep`. Each entry of `keep` is one row's key assignments.
pub fn plan_delete_children(
    model: &Model,
    schema: &str,
    table: &str,
    foreign: &[Assignment],
    keep: &[Vec<Assignment>],
) -> Result<Query, PlanError> {
    let resource = find(model, schema, table)?;
    let mut planner = Planner::new(model);
    let alias = planner.alias();
    let mut conditions = vec![key_conditions(&mut planner, foreign, Some(&alias))];
    if !keep.is_empty() {
        let mut kept = Vec::with_capacity(keep.len());
        for key in keep {
            kept.push(format!(
                "({})",
                key_conditions(&mut planner, key, Some(&alias))
            ));
        }
        conditions.push(format!("NOT ({})", kept.join(" OR ")));
    }
    let sql = format!(
        "WITH deleted AS (DELETE FROM {} AS {alias} WHERE {} RETURNING 1) \
         SELECT json_build_object('affected', count(*)) AS \"result\" FROM deleted",
        table_ref(resource),
        conditions.join(" AND ")
    );
    Ok(planner.finish(sql))
}

/// The `{ affected, items }` result of a bulk write. `write` is the data-modifying statement, or `None`
/// for an empty list of rows.
pub(super) fn bulk_result(
    planner: Planner<'_>,
    resource: &ModelResource,
    write: Option<String>,
    selection: &[Selection],
) -> Result<Query, PlanError> {
    bulk_result_ctes(
        planner,
        resource,
        write.map(|write| format!("m AS ({write})")),
        selection,
    )
}

/// Like [`bulk_result`], but `ctes` is the list of CTEs that ends with `m`, the rows written.
fn bulk_result_ctes(
    mut planner: Planner<'_>,
    resource: &ModelResource,
    ctes: Option<String>,
    selection: &[Selection],
) -> Result<Query, PlanError> {
    let row = planner.alias();
    let items_children: &[Selection] = selection
        .iter()
        .find(|c| c.field == "items")
        .map_or(&[], |c| c.children.as_slice());
    let mut object = String::new();
    planner.object(resource, &row, items_children, &mut object)?;
    let (affected, items) = match &ctes {
        Some(_) => (
            "(SELECT count(*) FROM m)".to_owned(),
            format!("coalesce((SELECT json_agg({object}) FROM m AS {row}), '[]'::json)"),
        ),
        None => ("0".to_owned(), "'[]'::json".to_owned()),
    };
    let mut pairs = Vec::new();
    for child in selection
        .iter()
        .filter(|c| c.field != "__typename" && c.field != "query")
    {
        let value = match child.field.as_str() {
            "affected" => affected.clone(),
            "items" => items.clone(),
            other => {
                return Err(PlanError::UnknownField {
                    table: resource.table.clone(),
                    field: other.to_owned(),
                });
            }
        };
        pairs.push(format!("{}, {value}", lit(&child.response_key)));
    }
    let select = format!(
        "SELECT json_build_object({}) AS \"result\"",
        pairs.join(", ")
    );
    let sql = match ctes {
        Some(ctes) => format!("WITH {ctes} {select}"),
        None => select,
    };
    Ok(planner.finish(sql))
}

/// `$n::text::<type>` for a bound value, or the GeoJSON conversion for a spatial column.
pub(super) fn value_sql(planner: &mut Planner<'_>, assignment: &Assignment) -> String {
    let placeholder = planner.param(assignment.value.clone());
    match spatial_value_sql(&assignment.pg_type, &placeholder) {
        Some(sql) => sql,
        None => format!("{placeholder}::text::{}", assignment.pg_type),
    }
}

/// A GeoJSON value written to a spatial column, cast to the column's type.
fn spatial_value_sql(pg_type: &str, placeholder: &str) -> Option<String> {
    let spatial = parse_spatial_type(pg_type)?;
    Some(format!(
        "({})::{pg_type}",
        geojson_value(&spatial, placeholder)
    ))
}

/// `col = value AND ...`, qualified by `alias` when given.
pub(super) fn key_conditions(
    planner: &mut Planner<'_>,
    keys: &[Assignment],
    alias: Option<&str>,
) -> String {
    keys.iter()
        .map(|k| {
            let column = match alias {
                Some(alias) => format!("{alias}.{}", quote(&k.column)),
                None => quote(&k.column),
            };
            format!("{column} = {}", value_sql(planner, k))
        })
        .collect::<Vec<_>>()
        .join(" AND ")
}

/// Writes the mutation payload: the row under `row_field`, and optionally its node ID.
pub(super) fn payload(
    planner: &mut Planner<'_>,
    resource: &ModelResource,
    row_alias: &str,
    row_field: &str,
    deleted_field: Option<&str>,
    selection: &[Selection],
) -> Result<String, PlanError> {
    let mut pairs = Vec::new();
    // `query` and `clientMutationId` are not stored: the root query fields resolve `query`, and
    // the schema echoes `clientMutationId` from the input.
    for sel in selection
        .iter()
        .filter(|s| s.field != "__typename" && s.field != "query" && s.field != "clientMutationId")
    {
        let value = if sel.field == row_field {
            let mut object = String::new();
            planner.object(resource, row_alias, &sel.children, &mut object)?;
            object
        } else if deleted_field == Some(sel.field.as_str()) {
            node_id_expr(resource, row_alias)
        } else {
            return Err(PlanError::UnknownField {
                table: format!("{}Payload", resource.type_name),
                field: sel.field.clone(),
            });
        };
        pairs.push(format!("{}, {value}", lit(&sel.response_key)));
    }
    Ok(format!("json_build_object({})", pairs.join(", ")))
}
