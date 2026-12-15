//! The `Node` interface, the `node(id:)` field and `<type>(id:)` lookups by node ID.

use crate::*;

/// `node(id: ID!): Node`: fetches any row by its global node ID. The table comes from the ID, and
/// the row carries its type name so the executor can resolve the `Node` interface.
pub(crate) fn node_root_field() -> Field {
    Field::new("node", TypeRef::named("Node"), |ctx| {
        FieldFuture::new(async move {
            let id = ctx.args.try_get("id")?.string()?.to_owned();
            let model = model_of(&ctx)?;
            let Some(type_name) = node_type(&id)? else {
                return Ok(None);
            };
            let Some(resource) = node_resource(model, &type_name) else {
                return Ok(None);
            };
            Ok(value_field(
                fetch_node(&ctx, resource, &type_name, &id).await?,
            ))
        })
    })
    .argument(InputValue::new("id", TypeRef::named_nn(TypeRef::ID)))
}

/// The resource holding the rows whose node IDs name `type_name`: a table with a primary key, or
/// the table of a single-table polymorphic type. Relational and union interfaces have no IDs of
/// their own, as their rows' IDs name the tables of their types.
pub(crate) fn node_resource<'m>(model: &'m Model, type_name: &str) -> Option<&'m ModelResource> {
    model
        .resources
        .iter()
        .filter(|r| r.behavior.select && r.unique_keys.iter().any(|k| k.is_primary))
        .find(|r| match &r.polymorphic {
            None => r.type_name == type_name,
            Some(p) if p.mode == PolymorphicMode::Single => {
                p.types.iter().any(|t| t.name == type_name)
            }
            Some(_) => false,
        })
}

/// `user(id: ID!): User`, one root field per type with node IDs, as PostGraphile v5 names them.
/// The ID must name this type; any other type returns null.
pub(crate) fn node_lookup_fields(model: &Model) -> Vec<Field> {
    model
        .resources
        .iter()
        .filter(|r| r.behavior.select && r.unique_keys.iter().any(|k| k.is_primary))
        .flat_map(|r| match &r.polymorphic {
            None => vec![r.type_name.clone()],
            Some(p) if p.mode == PolymorphicMode::Single => {
                p.types.iter().map(|t| t.name.clone()).collect()
            }
            Some(_) => Vec::new(),
        })
        .map(|type_name| (model.node_lookup_field(&type_name), type_name))
        .filter(|(field_name, _)| !matches!(field_name.as_str(), "id" | "query" | "node"))
        .map(|(field_name, type_name)| {
            Field::new(field_name, TypeRef::named(&type_name), move |ctx| {
                let type_name = type_name.clone();
                FieldFuture::new(async move {
                    let id = ctx.args.try_get("id")?.string()?.to_owned();
                    if node_type(&id)?.as_deref() != Some(type_name.as_str()) {
                        return Ok(None);
                    }
                    let model = model_of(&ctx)?;
                    let Some(resource) = node_resource(model, &type_name) else {
                        return Ok(None);
                    };
                    // A concrete type, not the `Node` interface, so the value is not tagged with its type.
                    let row = fetch_node(&ctx, resource, &type_name, &id).await?;
                    Ok(row.map(FieldValue::value))
                })
            })
            .argument(InputValue::new("id", TypeRef::named_nn(TypeRef::ID)))
        })
        .collect()
}

/// Reads one row of type `type_name` by its node ID, with `__typename` set. Shared by
/// `node(id:)` and the per-type lookups. A polymorphic row of another type is not found.
pub(crate) async fn fetch_node(
    ctx: &ResolverContext<'_>,
    resource: &ModelResource,
    type_name: &str,
    id: &str,
) -> Result<Option<Value>, Error> {
    let pk_columns = primary_key_columns(resource);
    let Some(values) = decode_node_id(id, type_name, pk_columns.len())? else {
        return Ok(None);
    };
    let model = model_of(ctx)?;
    let selection = selection_of(ctx, model, Shape::Object(resource))?;
    let query = plan_by_key(
        model,
        &resource.schema,
        &resource.table,
        &pk_columns,
        values,
        &selection,
    )
    .map_err(gql)?;
    let db = database_of(ctx)?;
    let batch = ctx.data_opt::<batch::QueryBatch>();
    let Some(mut row) = batch::run(batch, db.as_ref(), query).await.map_err(gql)? else {
        return Ok(None);
    };
    if let Value::Object(map) = &mut row {
        // A polymorphic row already carries the type its type column selects.
        if resource.polymorphic.is_some() {
            if !matches!(map.get("__typename"), Some(Value::String(t)) if t == type_name) {
                return Ok(None);
            }
        } else {
            map.insert(Name::new("__typename"), Value::String(type_name.to_owned()));
        }
    }
    Ok(Some(row))
}

/// The type name a node ID names, which is its first element.
pub(crate) fn node_type(id: &str) -> Result<Option<String>, Error> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(id)
        .map_err(|_| Error::new("invalid node ID"))?;
    let parts: Vec<serde_json::Value> =
        serde_json::from_slice(&bytes).map_err(|_| Error::new("invalid node ID"))?;
    Ok(parts.first().and_then(|p| p.as_str()).map(str::to_owned))
}

/// The `Node` interface: anything with a global `id`.
pub(crate) fn node_interface() -> Interface {
    Interface::new("Node").field(
        InterfaceField::new("id", TypeRef::named_nn(TypeRef::ID))
            .description(descriptions::NODE_ID),
    )
}

/// Decodes `base64(["Type", pk...])`. Returns `None` for IDs of other types.
pub(crate) fn decode_node_id(
    id: &str,
    type_name: &str,
    pk_len: usize,
) -> Result<Option<Vec<Param>>, Error> {
    let invalid = || Error::new("invalid node ID");
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(id)
        .map_err(|_| invalid())?;
    let parts: Vec<serde_json::Value> = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    if parts.first().and_then(|p| p.as_str()) != Some(type_name) {
        return Ok(None);
    }
    if parts.len() != pk_len + 1 {
        return Err(invalid());
    }
    parts[1..]
        .iter()
        .map(|part| match part {
            serde_json::Value::Number(n) => n.as_i64().map(Param::Int).ok_or_else(invalid),
            serde_json::Value::String(s) => Ok(Param::Text(s.clone())),
            _ => Err(invalid()),
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}
