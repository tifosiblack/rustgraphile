//! Running a mutation: reading its input, writing the rows (with nested writes and uploads) and
//! reading the payload back.

use super::*;

pub(super) async fn run<'a>(
    ctx: &ResolverContext<'a>,
    target: &Target,
    op: &Op,
) -> Result<Option<FieldValue<'static>>, Error> {
    let model = model_of(ctx)?.clone();
    let db = database_of(ctx)?.clone();
    let mut input: Map<String, Json> = match op {
        // Bulk update and delete take `condition` and `patch` as separate arguments.
        Op::BulkUpdate | Op::BulkDelete => {
            let mut arguments = Map::new();
            for name in ["condition", "patch"] {
                if let Some(value) = ctx.args.get(name) {
                    arguments.insert(name.to_owned(), value.deserialize()?);
                }
            }
            arguments
        }
        _ => ctx.args.try_get("input")?.deserialize()?,
    };
    let field_object = match op {
        Op::Create => Some(&target.row_field),
        Op::UpdateNode | Op::UpdateKey(_) => Some(&target.patch_field),
        Op::DeleteNode | Op::DeleteKey(_) => None,
        Op::BulkCreate | Op::BulkUpdate | Op::BulkDelete => None,
    };
    if let Some(name) = field_object
        && let Some(Json::Object(values)) = input.get_mut(name.as_str())
    {
        read_uploads(ctx, target, values).await?;
    }
    // A bulk payload's rows are under `items`; a single-row payload's are under the row field.
    let row_field = match op {
        Op::BulkCreate | Op::BulkUpdate | Op::BulkDelete => "items",
        _ => target.row_field.as_str(),
    };
    let shape = match model.resource(&target.schema, &target.table) {
        Some(resource) => Shape::Payload {
            resource,
            row_field,
        },
        None => Shape::Unknown,
    };
    let mut selection: Vec<Selection> = selection_of(ctx, &model, shape)?;
    // A single-row payload's edge reads the row, so the row carries the node's selection and the
    // primary key, which the cursor is computed from.
    let edge = match op {
        Op::BulkCreate | Op::BulkUpdate | Op::BulkDelete => None,
        _ => EdgeRequest::of(ctx, &model, model.resource(&target.schema, &target.table))?,
    };
    if let Some(edge) = &edge {
        edge.extend_selection(ctx, &model, &mut selection, &target.row_field)?;
    }

    let query = match op {
        Op::Create => {
            let row = object_at(&input, &target.row_field)?;
            let assignments = assignments(&model, target, row)?;
            plan_create(
                &model,
                &target.schema,
                &target.table,
                &target.row_field,
                &assignments,
                &selection,
            )
        }
        Op::UpdateNode => {
            let keys = node_keys(target, &input)?;
            let patch = object_at(&input, &target.patch_field)?;
            let assignments = assignments(&model, target, patch)?;
            plan_update(
                &model,
                &target.schema,
                &target.table,
                &target.row_field,
                &keys,
                &assignments,
                &selection,
            )
        }
        Op::UpdateKey(columns) => {
            let keys = key_assignments(columns, &input)?;
            let patch = object_at(&input, &target.patch_field)?;
            let assignments = assignments(&model, target, patch)?;
            plan_update(
                &model,
                &target.schema,
                &target.table,
                &target.row_field,
                &keys,
                &assignments,
                &selection,
            )
        }
        Op::DeleteNode => {
            let keys = node_keys(target, &input)?;
            plan_delete(
                &model,
                &target.schema,
                &target.table,
                &target.row_field,
                deleted_field(target)?,
                &keys,
                &selection,
            )
        }
        Op::DeleteKey(columns) => {
            let keys = key_assignments(columns, &input)?;
            plan_delete(
                &model,
                &target.schema,
                &target.table,
                &target.row_field,
                deleted_field(target)?,
                &keys,
                &selection,
            )
        }
        Op::BulkCreate => {
            let items = input
                .get("items")
                .and_then(Json::as_array)
                .ok_or_else(|| Error::new("`items` must be a list"))?;
            let conflict = match input.get("onConflict").and_then(Json::as_str) {
                None | Some("Error") => ConflictBehavior::Error,
                Some("DoNothing") => ConflictBehavior::DoNothing,
                Some("Replace") => ConflictBehavior::Replace,
                Some(other) => {
                    return Err(Error::new(format!("unknown onConflict `{other}`")));
                }
            };
            let resource = model
                .resource(&target.schema, &target.table)
                .ok_or_else(|| Error::new(format!("unknown table `{}`", target.table)))?;
            let relations = nested_relations(&model, resource);
            let mut parents = Vec::with_capacity(items.len());
            for item in items {
                let mut values = item
                    .as_object()
                    .ok_or_else(|| Error::new("each item must be an object"))?
                    .clone();
                let mut children = Vec::new();
                for &(relation, child) in &relations {
                    match values.remove(&relation.field_name) {
                        Some(Json::Array(list)) => {
                            let rows = list
                                .iter()
                                .map(|c| {
                                    c.as_object().cloned().ok_or_else(|| {
                                        Error::new("each nested item must be an object")
                                    })
                                })
                                .collect::<Result<Vec<_>, _>>()?;
                            children.push((relation, child, rows));
                        }
                        Some(Json::Null) | None => {}
                        Some(_) => {
                            return Err(Error::new(format!(
                                "`{}` must be a list",
                                relation.field_name
                            )));
                        }
                    }
                }
                parents.push(NestedItem {
                    values: assignments(&model, target, &values)?,
                    children,
                });
            }
            if parents.iter().any(|p| !p.children.is_empty()) {
                let json =
                    write_nested(db.as_ref(), &model, target, &parents, conflict, &selection)
                        .await?;
                return Ok(crate::json_field(json));
            }
            let rows: Vec<Vec<Assignment>> = parents.into_iter().map(|p| p.values).collect();
            plan_bulk_create(
                &model,
                &target.schema,
                &target.table,
                &rows,
                conflict,
                &selection,
            )
        }
        Op::BulkUpdate => {
            let condition = bulk_condition(ctx, &model, target, &input)?;
            let patch = object_at(&input, "patch")?;
            let assignments = assignments(&model, target, patch)?;
            plan_bulk_update(
                &model,
                &target.schema,
                &target.table,
                &assignments,
                &condition,
                &selection,
            )
        }
        Op::BulkDelete => {
            let condition = bulk_condition(ctx, &model, target, &input)?;
            plan_bulk_delete(
                &model,
                &target.schema,
                &target.table,
                &condition,
                &selection,
            )
        }
    }
    .map_err(plan_error)?;

    let mut json = run_query(db.as_ref(), &query).await.map_err(db_error)?;
    if let (Some(edge), Some(Json::Object(payload))) = (&edge, json.as_mut()) {
        let row_key = selection
            .iter()
            .find(|s| s.field == target.row_field)
            .map_or(target.row_field.clone(), |s| s.response_key.clone());
        edge.attach(db.as_ref(), payload, &row_key).await?;
    }
    // A single-row payload echoes the `clientMutationId` of its input, as PostGraphile does.
    if let Some(Json::Object(payload)) = json.as_mut()
        && !matches!(op, Op::BulkCreate | Op::BulkUpdate | Op::BulkDelete)
    {
        payload.insert(
            "clientMutationId".to_owned(),
            input.get("clientMutationId").cloned().unwrap_or(Json::Null),
        );
    }
    Ok(crate::json_field(json))
}

/// A bulk item with nested children: its own column values, and the child rows under each relation.
pub(super) struct NestedItem<'a> {
    values: Vec<Assignment>,
    children: NestedChildren<'a>,
}

/// The child rows of one bulk item, grouped by the relation they belong to.
pub(super) type NestedChildren<'a> = Vec<(&'a Relation, &'a ModelResource, Vec<Map<String, Json>>)>;

/// Writes bulk items with nested children. Each parent is written on its own so its key is known,
/// its child rows follow with that key, and the written parents are read back in one statement.
pub(super) async fn write_nested(
    db: &dyn Database,
    model: &Model,
    target: &Target,
    items: &[NestedItem<'_>],
    conflict: ConflictBehavior,
    selection: &[Selection],
) -> Result<Option<Json>, Error> {
    let parent = model
        .resource(&target.schema, &target.table)
        .ok_or_else(|| Error::new(format!("unknown table `{}`", target.table)))?;
    if target.pk.is_empty() {
        return Err(Error::new(format!(
            "`{}` needs a primary key for nested inserts",
            target.table
        )));
    }
    let pk_columns: Vec<String> = target.pk.iter().map(|c| c.column.clone()).collect();
    let local_columns: Vec<String> = items
        .iter()
        .flat_map(|item| item.children.iter())
        .flat_map(|(relation, _, _)| relation.local_columns.iter().cloned())
        .collect();
    let key_fields: Vec<&ModelField> = parent
        .fields
        .iter()
        .filter(|f| pk_columns.contains(&f.column) || local_columns.contains(&f.column))
        .collect();
    let key_selection = items_selection(&key_fields);

    let mut written: Vec<Vec<Assignment>> = Vec::new();
    for item in items {
        let query = plan_bulk_create(
            model,
            &target.schema,
            &target.table,
            std::slice::from_ref(&item.values),
            conflict,
            &key_selection,
        )
        .map_err(plan_error)?;
        let json = run_query(db, &query)
            .await
            .map_err(db_error)?
            .unwrap_or(Json::Null);
        if json["affected"].as_i64().unwrap_or(0) == 0 {
            continue;
        }
        let row = json["items"]
            .get(0)
            .and_then(Json::as_object)
            .ok_or_else(|| Error::new("the written row was not returned"))?;
        let keys = key_from_row(row, &key_fields);

        for (relation, child, rows) in &item.children {
            let mut foreign = Vec::with_capacity(relation.local_columns.len());
            for (local, target_column) in
                relation.local_columns.iter().zip(&relation.target_columns)
            {
                let key = keys.iter().find(|k| &k.column == local).ok_or_else(|| {
                    Error::new(format!("`{local}` is not a key of `{}`", parent.table))
                })?;
                let pg_type = child
                    .fields
                    .iter()
                    .find(|f| &f.column == target_column)
                    .map(|f| f.pg_type.clone())
                    .ok_or_else(|| Error::new(format!("unknown column `{target_column}`")))?;
                foreign.push(Assignment {
                    column: target_column.clone(),
                    pg_type,
                    value: key.value.clone(),
                });
            }
            let mut child_rows = Vec::with_capacity(rows.len());
            for values in rows {
                let mut row = resource_assignments(model, child, values)?;
                row.retain(|a| !foreign.iter().any(|f| f.column == a.column));
                row.extend(foreign.iter().cloned());
                child_rows.push(row);
            }
            let child_key_fields = primary_key_fields(child);
            let query = plan_bulk_create(
                model,
                &child.schema,
                &child.table,
                &child_rows,
                conflict,
                &items_selection(&child_key_fields),
            )
            .map_err(plan_error)?;
            let json = run_query(db, &query)
                .await
                .map_err(db_error)?
                .unwrap_or(Json::Null);
            // Under Replace the children not in the payload are removed, so the list is the whole
            // set of children the parent keeps.
            if conflict == ConflictBehavior::Replace {
                let mut kept = Vec::new();
                for row in json["items"].as_array().into_iter().flatten() {
                    if let Some(row) = row.as_object() {
                        kept.push(key_from_row(row, &child_key_fields));
                    }
                }
                let query =
                    plan_delete_children(model, &child.schema, &child.table, &foreign, &kept)
                        .map_err(plan_error)?;
                run_query(db, &query).await.map_err(db_error)?;
            }
        }
        written.push(
            keys.into_iter()
                .filter(|k| pk_columns.contains(&k.column))
                .collect(),
        );
    }

    let query = plan_bulk_fetch(model, &target.schema, &target.table, &written, selection)
        .map_err(plan_error)?;
    run_query(db, &query).await.map_err(db_error)
}

/// A selection of `affected` and of `items` with the given scalar fields.
pub(super) fn items_selection(fields: &[&ModelField]) -> Vec<Selection> {
    vec![
        leaf("affected"),
        Selection {
            response_key: "items".to_owned(),
            field: "items".to_owned(),
            children: fields.iter().map(|f| leaf(&f.name)).collect(),
            args: None,
            call: Vec::new(),
        },
    ]
}

/// The primary key fields of a resource.
pub(super) fn primary_key_fields(resource: &ModelResource) -> Vec<&ModelField> {
    let columns = resource
        .unique_keys
        .iter()
        .find(|k| k.is_primary)
        .map(|k| k.columns.clone())
        .unwrap_or_default();
    resource
        .fields
        .iter()
        .filter(|f| columns.contains(&f.column))
        .collect()
}

/// The values of `fields` in a written row, as key assignments.
pub(super) fn key_from_row(row: &Map<String, Json>, fields: &[&ModelField]) -> Vec<Assignment> {
    fields
        .iter()
        .map(|field| Assignment {
            column: field.column.clone(),
            pg_type: field.pg_type.clone(),
            value: json_param(row.get(&field.name).unwrap_or(&Json::Null), &field.pg_type),
        })
        .collect()
}

/// A selection of one scalar field, with no arguments or children.
pub(super) fn leaf(name: &str) -> Selection {
    Selection {
        response_key: name.to_owned(),
        field: name.to_owned(),
        children: Vec::new(),
        args: None,
        call: Vec::new(),
    }
}

/// Column assignments for the values of a nested child row. Only fields that accept inserts are
/// allowed.
pub(super) fn resource_assignments(
    model: &Model,
    resource: &ModelResource,
    values: &Map<String, Json>,
) -> Result<Vec<Assignment>, Error> {
    values
        .iter()
        .map(|(name, value)| {
            let field = resource
                .fields
                .iter()
                .find(|f| &f.name == name && f.behavior.insert && !f.is_generated)
                .ok_or_else(|| Error::new(format!("unknown field `{name}`")))?;
            Ok(Assignment {
                column: field.column.clone(),
                pg_type: field.pg_type.clone(),
                value: json_param(
                    &types::encode_input(model, &field.codec, value),
                    &field.pg_type,
                ),
            })
        })
        .collect()
}

/// The `condition` of a bulk update or delete, parsed with the resource's filter input.
pub(super) fn bulk_condition(
    ctx: &ResolverContext<'_>,
    model: &Model,
    target: &Target,
    input: &Map<String, Json>,
) -> Result<Filter, Error> {
    let resource = model
        .resource(&target.schema, &target.table)
        .ok_or_else(|| Error::new("unknown table"))?;
    let filters = ctx.data::<std::sync::Arc<FilterSchema>>()?;
    let condition = input
        .get("condition")
        .ok_or_else(|| Error::new("`condition` is required"))?;
    let parsed = filters
        .parse(model, resource, condition)
        .map_err(Error::new)?;
    Ok(parsed.unwrap_or(Filter::And(Vec::new())))
}

pub(super) fn deleted_field(target: &Target) -> Result<&str, Error> {
    target
        .deleted_field
        .as_deref()
        .ok_or_else(|| Error::new("delete payload has no node ID field"))
}

/// The placeholder a multipart upload leaves in its variable.
pub(super) const UPLOAD_PREFIX: &str = "#__graphql_file__:";

/// Replaces each `bytea` field of `values` that holds an upload with the file's bytes, as the hex
/// text form PostgreSQL reads for `bytea`. A placeholder must name a file of this request. Without
/// the `uploads` plugin, values are left as they are.
pub(super) async fn read_uploads(
    ctx: &ResolverContext<'_>,
    target: &Target,
    values: &mut Map<String, Json>,
) -> Result<(), Error> {
    use std::io::Read;

    let Some(&UploadLimit(limit)) = ctx.data_opt::<UploadLimit>() else {
        return Ok(());
    };
    let files = ctx.data::<UploadCount>().map_or(0, |count| count.0);
    for column in target
        .columns
        .iter()
        .filter(|c| c.pg_type == "bytea" || c.upload)
    {
        let Some(Json::String(placeholder)) = values.get(&column.field) else {
            continue;
        };
        let Some(index) = placeholder.strip_prefix(UPLOAD_PREFIX) else {
            continue;
        };
        // `Upload` panics on an index that is not a file of the request, so the index is checked
        // here first. A client can send any string, including a forged placeholder.
        let index: usize = index
            .parse()
            .map_err(|_| Error::new("invalid file upload"))?;
        if index >= files {
            return Err(Error::new("unknown file upload"));
        }
        let upload = Upload(index)
            .value(ctx.ctx)
            .map_err(|err| Error::new(format!("cannot read upload: {err}")))?;
        let filename = upload.filename;
        let content_type = upload.content_type;
        let content = upload.content;
        let bytes = tokio::task::spawn_blocking(move || {
            let mut bytes = Vec::new();
            content
                .take(limit as u64 + 1)
                .read_to_end(&mut bytes)
                .map(|_| bytes)
        })
        .await
        .map_err(|err| Error::new(err.to_string()))?
        .map_err(|err| Error::new(format!("cannot read upload: {err}")))?;
        if bytes.len() > limit {
            return Err(Error::new(format!(
                "file is larger than the upload limit of {limit} bytes"
            )));
        }
        let value = if column.upload {
            let store = ctx
                .data::<UploadStoreData>()
                .map_err(|_| Error::new("no upload store is configured"))?;
            let key = store
                .0
                .store(UploadedFile {
                    filename,
                    content_type,
                    bytes,
                })
                .await
                .map_err(Error::new)?;
            Json::String(key)
        } else {
            Json::String(base64::engine::general_purpose::STANDARD.encode(&bytes))
        };
        values.insert(column.field.clone(), value);
    }
    Ok(())
}

pub(super) fn object_at<'a>(
    input: &'a Map<String, Json>,
    name: &str,
) -> Result<&'a Map<String, Json>, Error> {
    input
        .get(name)
        .and_then(Json::as_object)
        .ok_or_else(|| Error::new(format!("`{name}` must be an object")))
}

/// Turns the object of field values in an input into column assignments.
pub(super) fn assignments(
    model: &Model,
    target: &Target,
    values: &Map<String, Json>,
) -> Result<Vec<Assignment>, Error> {
    values
        .iter()
        .map(|(name, value)| {
            let column = target
                .columns
                .iter()
                .find(|c| &c.field == name)
                .ok_or_else(|| Error::new(format!("unknown field `{name}`")))?;
            Ok(Assignment {
                column: column.column.clone(),
                pg_type: column.pg_type.clone(),
                value: json_param(
                    &types::encode_input(model, &column.codec, value),
                    &column.pg_type,
                ),
            })
        })
        .collect()
}

/// The primary key values from a node ID.
pub(super) fn node_keys(
    target: &Target,
    input: &Map<String, Json>,
) -> Result<Vec<Assignment>, Error> {
    let id = input
        .get("id")
        .and_then(Json::as_str)
        .ok_or_else(|| Error::new("`id` must be a node ID"))?;
    let key_names: Vec<String> = target.pk.iter().map(|c| c.column.clone()).collect();
    let values = decode_node_id(id, &target.type_name, key_names.len())?
        .ok_or_else(|| Error::new("node ID belongs to another type"))?;
    Ok(target
        .pk
        .iter()
        .zip(values)
        .map(|(column, value)| Assignment {
            column: column.column.clone(),
            pg_type: column.pg_type.clone(),
            value: as_text(value),
        })
        .collect())
}

/// Key values given as separate input fields, one per key column.
pub(super) fn key_assignments(
    columns: &[Column],
    input: &Map<String, Json>,
) -> Result<Vec<Assignment>, Error> {
    columns
        .iter()
        .map(|column| {
            let value = input
                .get(&column.field)
                .ok_or_else(|| Error::new(format!("`{}` is required", column.field)))?;
            Ok(Assignment {
                column: column.column.clone(),
                pg_type: column.pg_type.clone(),
                value: json_param(value, &column.pg_type),
            })
        })
        .collect()
}

/// Binds an integer key as text so it is cast to the column type like every other value.
pub(super) fn as_text(value: Param) -> Param {
    match value {
        Param::Int(n) => Param::Text(n.to_string()),
        other => other,
    }
}

/// Converts a JSON input value to a bound parameter for a column of `pg_type`.
/// Arrays of an array column become PostgreSQL array literals; other structured
/// values are passed as JSON text.
pub(super) fn json_param(value: &Json, pg_type: &str) -> Param {
    // `bytea` values arrive as base64, as PostGraphile takes them, and PostgreSQL reads hex.
    if pg_type == "bytea"
        && let Json::String(text) = value
        && let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(text)
    {
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        return Param::Text(format!("\\x{hex}"));
    }
    if pg_type.ends_with("range")
        && let Json::Object(range) = value
        && let Ok(literal) = crate::filter::range_literal(range)
    {
        return Param::Text(literal);
    }
    match value {
        Json::Null => Param::Null,
        Json::String(s) => Param::Text(s.clone()),
        Json::Number(n) => Param::Text(n.to_string()),
        Json::Bool(b) => Param::Text(b.to_string()),
        Json::Array(_) if pg_type.ends_with("[]") => Param::Text(array_literal(value)),
        Json::Array(_) | Json::Object(_) => Param::Text(value.to_string()),
    }
}

/// `{a,"b c",NULL}` for a JSON array.
pub(crate) fn array_literal(value: &Json) -> String {
    match value {
        Json::Array(items) => {
            let parts: Vec<String> = items.iter().map(array_element).collect();
            format!("{{{}}}", parts.join(","))
        }
        other => array_element(other),
    }
}

pub(super) fn array_element(value: &Json) -> String {
    match value {
        Json::Null => "NULL".to_owned(),
        Json::Array(_) => array_literal(value),
        Json::String(s) => quote_array_element(s),
        other => quote_array_element(&other.to_string()),
    }
}

pub(super) fn quote_array_element(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Maps a planning error to a GraphQL error.
pub(super) fn plan_error(err: PlanError) -> Error {
    Error::new(err.to_string())
}

/// Maps a database error to a GraphQL error. Constraint, data and syntax errors
/// (SQLSTATE classes 22, 23 and 42) keep their message; other database errors
/// are reported generically so internal detail is not exposed.
pub(super) fn db_error(err: ExecError) -> Error {
    let ExecError::Db(DbError {
        message,
        code,
        hint,
        constraint,
    }) = err;
    let exposed = code
        .as_deref()
        .is_some_and(|c| c.starts_with("22") || c.starts_with("23") || c.starts_with("42"));
    let message = if exposed {
        message
    } else {
        "database error".to_owned()
    };
    Error::new(message).extend_with(|_, ext| {
        if let Some(code) = &code {
            ext.set("code", code.clone());
        }
        if let Some(hint) = &hint {
            ext.set("hint", hint.clone());
        }
        if let Some(constraint) = &constraint {
            ext.set("constraint", constraint.clone());
        }
    })
}

#[cfg(test)]
mod tests {
    use rustgraphile_sql::Param;
    use serde_json::json;

    use super::json_param;

    #[test]
    fn bytea_values_are_base64_and_reach_postgres_as_hex() {
        let param = json_param(&json!("aGk="), "bytea");
        assert!(
            matches!(param, Param::Text(ref text) if text == "\\x6869"),
            "{param:?}"
        );
    }
}
