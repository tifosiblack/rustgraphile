//! CRUD mutations generated from the model: create, update and delete, each
//! by node ID or by unique key. Each mutation is one SQL statement.

use async_graphql::dynamic::{
    Field, FieldFuture, FieldValue, InputObject, InputValue, Object, ResolverContext, TypeRef,
};
use async_graphql::{Error, ErrorExtensions, Upload};
use base64::Engine as _;
use rustgraphile_model::{
    Model, ModelField, ModelResource, Relation, RelationKind, camel_case, pascal_case, pluralize,
};
use rustgraphile_sql::{
    Assignment, ConflictBehavior, DbError, ExecError, Filter, Param, PlanError, Selection,
    plan_bulk_create, plan_bulk_delete, plan_bulk_fetch, plan_bulk_update, plan_create,
    plan_delete, plan_delete_children, plan_update,
};
use serde_json::{Map, Value as Json};

use crate::filter::{FilterSchema, resource_type_name};
use crate::selection::{Shape, selection_of};
use crate::types;
use crate::uploads::UploadStoreData;
use crate::{
    Database, UploadCount, UploadLimit, UploadedFile, database_of, decode_node_id, model_of,
    run_query,
};

mod edge;
mod exec;

pub(crate) use edge::*;
pub(crate) use exec::*;

/// Everything a resource contributes to the `Mutation` root.
#[derive(Default)]
pub struct Mutations {
    pub fields: Vec<Field>,
    pub inputs: Vec<InputObject>,
    pub payloads: Vec<Object>,
}

/// A column that can appear in a mutation input.
#[derive(Clone)]
struct Column {
    column: String,
    field: String,
    pg_type: String,
    /// The GraphQL type of the field, non-null: key values are always required.
    ty: TypeRef,
    /// The column takes a file, which goes to the upload store and leaves its key in the row.
    upload: bool,
    codec: rustgraphile_model::Codec,
}

/// What a mutation field does with its input.
#[derive(Clone)]
enum Op {
    Create,
    UpdateNode,
    UpdateKey(Vec<Column>),
    DeleteNode,
    DeleteKey(Vec<Column>),
    BulkCreate,
    BulkUpdate,
    BulkDelete,
}

/// The resource a mutation writes to, as the resolver needs it.
#[derive(Clone)]
struct Target {
    schema: String,
    table: String,
    type_name: String,
    row_field: String,
    patch_field: String,
    deleted_field: Option<String>,
    columns: Vec<Column>,
    pk: Vec<Column>,
}

/// Builds the mutation fields, input types and payload types for `resource`.
/// Which mutation fields a resource gets beyond the single-row ones.
#[derive(Debug, Clone, Copy)]
pub struct MutationOptions {
    /// `@upload` columns take files.
    pub uploads: bool,
    /// Bulk create, update and delete fields (the `fancy-mutations` switch).
    pub bulk: bool,
    /// Whether the resource has a filter input, which bulk update and delete need as `condition`.
    pub conditions: bool,
}

/// The `ConflictBehavior` enum of bulk creates.
pub fn conflict_behavior_enum() -> async_graphql::dynamic::Enum {
    ["Replace", "DoNothing", "Error"].into_iter().fold(
        async_graphql::dynamic::Enum::new("ConflictBehavior"),
        |e, item| e.item(async_graphql::dynamic::EnumItem::new(item)),
    )
}

pub fn resource_mutations(
    model: &Model,
    resource: &ModelResource,
    options: MutationOptions,
) -> Mutations {
    let uploads = options.uploads;
    let names = &resource.mutations;
    let row_field = camel_case(&resource.type_name);
    let patch_field = names.patch_field.clone();
    let columns: Vec<Column> = resource
        .fields
        .iter()
        .map(|f| column_of(model, f, uploads))
        .collect();
    let pk: Vec<Column> = resource
        .unique_keys
        .iter()
        .find(|k| k.is_primary)
        .map(|k| {
            k.columns
                .iter()
                .filter_map(|c| columns.iter().find(|col| &col.column == c).cloned())
                .collect()
        })
        .unwrap_or_default();
    let target = Target {
        schema: resource.schema.clone(),
        table: resource.table.clone(),
        type_name: resource.type_name.clone(),
        row_field: row_field.clone(),
        patch_field: patch_field.clone(),
        deleted_field: None,
        columns: columns.clone(),
        pk: pk.clone(),
    };
    let deleting = |t: &Target| Target {
        deleted_field: Some(names.deleted_id_field.clone()),
        ..t.clone()
    };

    let mut out = Mutations::default();
    let row_type = TypeRef::named(&resource.type_name);

    if resource.behavior.insert {
        out.inputs.push(input_object(
            &names.input_type,
            insert_fields(model, resource, uploads),
        ));
        out.inputs.push(mutation_input(
            &names.create_input,
            vec![InputValue::new(
                row_field.clone(),
                TypeRef::NonNull(Box::new(TypeRef::named(&names.input_type))),
            )],
        ));
        out.payloads.push(payload_object(
            &names.create_payload,
            &row_field,
            &row_type,
            None,
            resource,
        ));
        out.fields.push(mutation_field(
            &names.create_field,
            &names.create_payload,
            &names.create_input,
            target.clone(),
            Op::Create,
        ));
    }

    // The patch is only declared when a mutation takes it: keyed updates or the bulk update.
    let bulk_update = options.bulk && options.conditions;
    if resource.behavior.update && (!resource.unique_keys.is_empty() || bulk_update) {
        out.inputs.push(input_object(
            &names.patch_type,
            patch_fields(model, resource, uploads),
        ));
    }
    if resource.behavior.update {
        // Keyed variants share one payload per table, so each payload is pushed once.
        let mut update_payloads = std::collections::HashSet::new();
        if !pk.is_empty() {
            update_payloads.insert(names.update_payload.clone());
            out.inputs.push(mutation_input(
                &names.update_input,
                vec![
                    InputValue::new(
                        "id",
                        TypeRef::NonNull(Box::new(TypeRef::named(TypeRef::ID))),
                    ),
                    patch_arg(&patch_field, &names.patch_type),
                ],
            ));
            out.payloads.push(payload_object(
                &names.update_payload,
                &row_field,
                &row_type,
                None,
                resource,
            ));
            out.fields.push(mutation_field(
                &names.update_field,
                &names.update_payload,
                &names.update_input,
                target.clone(),
                Op::UpdateNode,
            ));
        }
        for key in &resource.unique_keys {
            let key_cols = key_columns(&columns, &key.columns);
            let mut fields = key_input_fields(&key_cols);
            fields.push(patch_arg(&patch_field, &names.patch_type));
            out.inputs.push(mutation_input(&key.update_input, fields));
            if update_payloads.insert(key.update_payload.clone()) {
                out.payloads.push(payload_object(
                    &key.update_payload,
                    &row_field,
                    &row_type,
                    None,
                    resource,
                ));
            }
            out.fields.push(mutation_field(
                &key.update_field,
                &key.update_payload,
                &key.update_input,
                target.clone(),
                Op::UpdateKey(key_cols),
            ));
        }
    }

    if resource.behavior.delete {
        let deleting_target = deleting(&target);
        let mut delete_payloads = std::collections::HashSet::new();
        if !pk.is_empty() {
            delete_payloads.insert(names.delete_payload.clone());
            out.inputs.push(mutation_input(
                &names.delete_input,
                vec![InputValue::new(
                    "id",
                    TypeRef::NonNull(Box::new(TypeRef::named(TypeRef::ID))),
                )],
            ));
            out.payloads.push(payload_object(
                &names.delete_payload,
                &row_field,
                &row_type,
                Some(&names.deleted_id_field),
                resource,
            ));
            out.fields.push(mutation_field(
                &names.delete_field,
                &names.delete_payload,
                &names.delete_input,
                deleting_target.clone(),
                Op::DeleteNode,
            ));
        }
        for key in &resource.unique_keys {
            let key_cols = key_columns(&columns, &key.columns);
            out.inputs.push(mutation_input(
                &key.delete_input,
                key_input_fields(&key_cols),
            ));
            if delete_payloads.insert(key.delete_payload.clone()) {
                out.payloads.push(payload_object(
                    &key.delete_payload,
                    &row_field,
                    &row_type,
                    Some(&names.deleted_id_field),
                    resource,
                ));
            }
            out.fields.push(mutation_field(
                &key.delete_field,
                &key.delete_payload,
                &key.delete_input,
                deleting_target.clone(),
                Op::DeleteKey(key_cols),
            ));
        }
    }
    if options.bulk {
        bulk_mutations(
            model,
            resource,
            &target,
            &names.patch_type,
            options,
            &mut out,
        );
    }
    out
}

/// The bulk create, update and delete fields of `resource`: `createUsers`, `updateUsers` and
/// `deleteUsers`. Each returns `{ affected, items }`.
fn bulk_mutations(
    model: &Model,
    resource: &ModelResource,
    target: &Target,
    patch_type: &str,
    options: MutationOptions,
    out: &mut Mutations,
) {
    let plural = pascal_case(&pluralize(&resource.type_name));
    let row_type = TypeRef::named(&resource.type_name);
    let item_list = |name: &str| {
        TypeRef::NonNull(Box::new(TypeRef::List(Box::new(TypeRef::NonNull(
            Box::new(TypeRef::named(name)),
        )))))
    };
    if resource.behavior.insert {
        let input_name = format!("Create{plural}Input");
        let payload = format!("Create{plural}Payload");
        let item_name = format!("{}BulkInput", resource.type_name);
        let nested = nested_relations(model, resource);
        let mut item_fields = insert_fields(model, resource, options.uploads);
        for &(relation, child) in &nested {
            let name = nested_input_name(resource, relation);
            out.inputs.push(input_object(
                &name,
                insert_fields_except(model, child, false, &relation.target_columns),
            ));
            item_fields.push(InputValue::new(
                &relation.field_name,
                TypeRef::List(Box::new(TypeRef::NonNull(Box::new(TypeRef::named(name))))),
            ));
        }
        out.inputs.push(input_object(&item_name, item_fields));
        out.inputs.push(input_object(
            &input_name,
            vec![
                InputValue::new("onConflict", TypeRef::named("ConflictBehavior")),
                InputValue::new("items", item_list(&item_name)),
            ],
        ));
        out.payloads.push(bulk_payload_object(&payload, &row_type));
        out.fields.push(bulk_field(
            &format!("create{plural}"),
            &payload,
            vec![InputValue::new(
                "input",
                TypeRef::NonNull(Box::new(TypeRef::named(&input_name))),
            )],
            target.clone(),
            Op::BulkCreate,
        ));
    }
    if resource.behavior.update && options.conditions {
        let payload = format!("Update{plural}Payload");
        out.payloads.push(bulk_payload_object(&payload, &row_type));
        out.fields.push(bulk_field(
            &format!("update{plural}"),
            &payload,
            vec![
                InputValue::new(
                    "condition",
                    TypeRef::NonNull(Box::new(TypeRef::named(resource_type_name(resource)))),
                ),
                InputValue::new(
                    "patch",
                    TypeRef::NonNull(Box::new(TypeRef::named(patch_type))),
                ),
            ],
            target.clone(),
            Op::BulkUpdate,
        ));
    }
    if resource.behavior.delete && options.conditions {
        let payload = format!("Delete{plural}Payload");
        out.payloads.push(bulk_payload_object(&payload, &row_type));
        out.fields.push(bulk_field(
            &format!("delete{plural}"),
            &payload,
            vec![InputValue::new(
                "condition",
                TypeRef::NonNull(Box::new(TypeRef::named(resource_type_name(resource)))),
            )],
            target.clone(),
            Op::BulkDelete,
        ));
    }
}

/// The `{ affected, items }` payload of a bulk mutation.
fn bulk_payload_object(name: &str, row_type: &TypeRef) -> Object {
    Object::new(name)
        .field(query_field())
        .field(types::plain_field(
            "affected",
            TypeRef::NonNull(Box::new(TypeRef::named(TypeRef::INT))),
        ))
        .field(types::plain_field(
            "items",
            TypeRef::NonNull(Box::new(TypeRef::List(Box::new(TypeRef::NonNull(
                Box::new(row_type.clone()),
            ))))),
        ))
}

/// A bulk mutation field. Its arguments are the `args` given, and the resolver reads them by name.
fn bulk_field(name: &str, payload: &str, args: Vec<InputValue>, target: Target, op: Op) -> Field {
    args.into_iter().fold(
        Field::new(name, TypeRef::named(payload), move |ctx| {
            let (target, op) = (target.clone(), op.clone());
            FieldFuture::new(async move { run(&ctx, &target, &op).await })
        }),
        |field, arg| field.argument(arg),
    )
}

fn column_of(model: &Model, field: &ModelField, uploads: bool) -> Column {
    Column {
        column: field.column.clone(),
        field: field.name.clone(),
        pg_type: field.pg_type.clone(),
        ty: TypeRef::NonNull(Box::new(types::input_type(model, &field.codec))),
        upload: field.upload && uploads,
        codec: field.codec.clone(),
    }
}

/// Fields of an insert input. Generated columns are never accepted; columns with defaults and
/// identity columns are optional.
fn insert_fields(model: &Model, resource: &ModelResource, uploads: bool) -> Vec<InputValue> {
    insert_fields_except(model, resource, uploads, &[])
}

/// [`insert_fields`] without the columns in `skip`.
fn insert_fields_except(
    model: &Model,
    resource: &ModelResource,
    uploads: bool,
    skip: &[String],
) -> Vec<InputValue> {
    resource
        .fields
        .iter()
        .filter(|f| f.behavior.insert && !f.is_generated && !skip.contains(&f.column))
        .map(|f| {
            let required = !f.nullable && !f.has_default && !f.is_identity;
            let ty = types::non_null(types::mutation_input_type(model, f, uploads), !required);
            InputValue::new(&f.name, ty)
        })
        .collect()
}

/// Has-many relations to a table that accepts inserts. A bulk create can write their rows with
/// their parent.
fn nested_relations<'a>(
    model: &'a Model,
    resource: &'a ModelResource,
) -> Vec<(&'a Relation, &'a ModelResource)> {
    resource
        .relations
        .iter()
        .filter(|r| matches!(r.kind, RelationKind::BackwardMany))
        .filter_map(|r| {
            model
                .resource(&r.target_schema, &r.target_table)
                .filter(|child| child.behavior.insert)
                .map(|child| (r, child))
        })
        .collect()
}

fn nested_input_name(resource: &ModelResource, relation: &Relation) -> String {
    format!(
        "{}{}Input",
        resource.type_name,
        pascal_case(&relation.field_name)
    )
}

/// Fields of a patch input. Every field is optional.
fn patch_fields(model: &Model, resource: &ModelResource, uploads: bool) -> Vec<InputValue> {
    resource
        .fields
        .iter()
        .filter(|f| f.behavior.update && !f.is_generated)
        .map(|f| InputValue::new(&f.name, types::mutation_input_type(model, f, uploads)))
        .collect()
}

fn key_columns(columns: &[Column], names: &[String]) -> Vec<Column> {
    names
        .iter()
        .filter_map(|n| columns.iter().find(|c| &c.column == n).cloned())
        .collect()
}

fn key_input_fields(columns: &[Column]) -> Vec<InputValue> {
    columns
        .iter()
        .map(|c| InputValue::new(&c.field, c.ty.clone()))
        .collect()
}

fn patch_arg(patch_field: &str, patch_type: &str) -> InputValue {
    InputValue::new(
        patch_field,
        TypeRef::NonNull(Box::new(TypeRef::named(patch_type))),
    )
}

/// A mutation's input wrapper, which also takes the optional `clientMutationId` that the payload echoes.
fn mutation_input(name: &str, mut fields: Vec<InputValue>) -> InputObject {
    fields.push(
        InputValue::new("clientMutationId", TypeRef::named(TypeRef::STRING))
            .description(crate::descriptions::CLIENT_MUTATION_ID_INPUT),
    );
    input_object(name, fields)
}

fn input_object(name: &str, fields: Vec<InputValue>) -> InputObject {
    fields
        .into_iter()
        .fold(InputObject::new(name), |object, field| object.field(field))
}

/// The `query` field of a mutation payload. It is the root `Query` again, so clients can select
/// further root fields in the same request, as PostGraphile's payloads allow.
pub(crate) fn query_field() -> Field {
    Field::new("query", TypeRef::named("Query"), |_| {
        FieldFuture::new(async {
            Ok(Some(FieldValue::value(async_graphql::Value::Object(
                Default::default(),
            ))))
        })
    })
    .description(crate::descriptions::PAYLOAD_QUERY)
}

fn payload_object(
    name: &str,
    row_field: &str,
    row_type: &TypeRef,
    deleted: Option<&str>,
    resource: &ModelResource,
) -> Object {
    let mut object = Object::new(name)
        .field(types::plain_field(
            row_field,
            types::non_null(row_type.clone(), true),
        ))
        .field(
            types::plain_field("clientMutationId", TypeRef::named(TypeRef::STRING))
                .description(crate::descriptions::CLIENT_MUTATION_ID_PAYLOAD),
        )
        .field(query_field());
    if let Some(deleted) = deleted {
        object = object.field(types::plain_field(deleted, TypeRef::named(TypeRef::ID)));
    }
    if let Some(edge) = payload_edge_field(resource) {
        object = object.field(edge);
    }
    object
}

/// The payload field holding the row's edge, such as `userEdge`.
pub(crate) fn edge_field_name(resource: &ModelResource) -> String {
    format!("{}Edge", camel_case(&resource.type_name))
}

/// The primary key of a resource, empty when it has none.
fn primary_key_of(resource: &ModelResource) -> Vec<String> {
    resource
        .unique_keys
        .iter()
        .find(|k| k.is_primary)
        .map(|k| k.columns.clone())
        .unwrap_or_default()
}

/// A payload's `<type>Edge(orderBy:)` field, for a readable resource with a primary key, as
/// PostGraphile adds it. The `orderBy` argument sets the order the edge's cursor is a position
/// in.
pub(crate) fn payload_edge_field(resource: &ModelResource) -> Option<Field> {
    if !resource.behavior.select || primary_key_of(resource).is_empty() {
        return None;
    }
    Some(
        types::plain_field(
            &edge_field_name(resource),
            TypeRef::named(&resource.edge_name),
        )
        .description(crate::descriptions::payload_edge(&resource.type_name))
        .argument(
            InputValue::new(
                "orderBy",
                TypeRef::NonNull(Box::new(TypeRef::List(Box::new(TypeRef::named_nn(
                    crate::order::order_type_name(resource),
                ))))),
            )
            .default_value(crate::order::primary_key_default())
            .description(crate::descriptions::order_by_arg(&resource.type_name)),
        ),
    )
}

fn mutation_field(name: &str, payload: &str, input_type: &str, target: Target, op: Op) -> Field {
    Field::new(name, TypeRef::named(payload), move |ctx| {
        let (target, op) = (target.clone(), op.clone());
        FieldFuture::new(async move { run(&ctx, &target, &op).await })
    })
    .argument(
        InputValue::new(
            "input",
            TypeRef::NonNull(Box::new(TypeRef::named(input_type))),
        )
        .description(crate::descriptions::MUTATION_INPUT_ARG),
    )
}
