//! Plugins written in TypeScript, as the Rust plugins that the model and schema builds take.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use rustgraphile::{CustomPlugins, ServeArgs, is_builtin_plugin};
use rustgraphile_introspect::{Attribute, Introspection, Resource, ResourceKind};
use rustgraphile_model::{
    Behavior, Model, ModelPlugin, ModelResource, RelationKind, RelationNaming, Scalar,
};
use rustgraphile_schema::async_graphql::dynamic::{
    Field, FieldFuture, FieldValue, SubscriptionField, SubscriptionFieldFuture, Type,
};
use rustgraphile_schema::async_graphql::parser::parse_schema;
use rustgraphile_schema::async_graphql::parser::types::{
    BaseType, Type as SdlType, TypeKind, TypeSystemDefinition,
};
use rustgraphile_schema::filter::{SqlFilterPlugin, builtin_plugins};
use rustgraphile_schema::sql::OrderKey;
use rustgraphile_schema::{
    CustomOrderBy, Plugin, SchemaOptions, field_from_sdl, row_resource,
    subscription_field_from_sdl, types_from_sdl, types_from_sdl_with_rows,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::hooks::{HookFunction, Hooks};
use crate::resolve::{Access, ResolveFunction, resolve};
use crate::subscribe::subscribe;

/// A TypeScript plugin, without its functions.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Description {
    name: String,
    /// The model hooks the plugin implements. Only those are called.
    hooks: HashSet<String>,
    type_defs: Option<String>,
    query_fields: Vec<FieldDescription>,
    mutation_fields: Vec<FieldDescription>,
    subscription_fields: Vec<FieldDescription>,
    /// By table, named `table` or `schema.table`.
    object_fields: BTreeMap<String, Vec<FieldDescription>>,
    filter_operators: Vec<OperatorDescription>,
    order_by: Vec<OrderDescription>,
}

/// A filter operator, as [`SqlFilterPlugin`] takes it.
#[derive(Debug, Deserialize)]
struct OperatorDescription {
    name: String,
    /// The GraphQL names of the scalars it applies to.
    types: Vec<String>,
    sql: String,
    /// The value is a `String` whatever the column's type.
    text: bool,
}

/// An `orderBy` value of a table, named as in `object_fields`.
#[derive(Debug, Deserialize)]
struct OrderDescription {
    table: String,
    name: String,
    keys: Vec<OrderKeyDescription>,
}

#[derive(Debug, Deserialize)]
struct OrderKeyDescription {
    column: String,
    descending: bool,
}

impl Description {
    /// The fields with a resolver, on any type.
    fn fields(&self) -> impl Iterator<Item = &FieldDescription> {
        self.query_fields
            .iter()
            .chain(&self.mutation_fields)
            .chain(&self.subscription_fields)
            .chain(self.object_fields.values().flatten())
    }
}

#[derive(Debug, Deserialize)]
struct FieldDescription {
    name: String,
    /// The definition in SDL, such as `greeting(name: String = "you"): String!`.
    sdl: String,
    description: Option<String>,
    #[serde(default)]
    requires: Vec<String>,
}

impl FieldDescription {
    /// The field's type, without its list and non-null wrappers. `load` has checked the definition.
    fn named_type(&self) -> Option<String> {
        let types = sdl_types(&format!("type Query {{ {} }}", self.sdl)).ok()?;
        types.fields.into_iter().next()
    }
}

struct TsPlugin {
    name: &'static str,
    description: Description,
    filters: Vec<SqlFilterPlugin>,
    hooks: Arc<Hooks>,
    resolve: Arc<ResolveFunction>,
}

impl std::fmt::Debug for TsPlugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("TsPlugin").field(&self.name).finish()
    }
}

/// Reads the plugin descriptions, a JSON array of [`Description`], and checks their SDL.
pub fn load(
    descriptions: &str,
    args: &ServeArgs,
    hook: HookFunction,
    resolve: ResolveFunction,
) -> Result<CustomPlugins, String> {
    let descriptions: Vec<Description> =
        serde_json::from_str(descriptions).map_err(|err| err.to_string())?;
    let hooks = Arc::new(Hooks::new(hook));
    let resolve = Arc::new(resolve);
    let mut plugins = Vec::new();
    for description in descriptions {
        let name = &description.name;
        if is_builtin_plugin(name) {
            return Err(format!("plugin `{name}` has the name of a built-in plugin"));
        }
        let in_plugin = |err: String| format!("plugin `{name}`: {err}");
        if let Some(sdl) = &description.type_defs {
            types_from_sdl(sdl).map_err(in_plugin)?;
        }
        for field in description.fields() {
            field_from_sdl(&field.sdl, |_| {
                FieldFuture::new(async { Ok(None::<FieldValue>) })
            })
            .map_err(|err| in_plugin(format!("field `{}`: {err}", field.name)))?;
        }
        if !description.subscription_fields.is_empty() && !args.subscriptions {
            return Err(in_plugin(
                "`subscriptionFields` need the option `subscriptions: true`".to_owned(),
            ));
        }
        if !description.filter_operators.is_empty() && !args.plugins.iter().any(|p| p == "filter") {
            return Err(in_plugin(
                "`filterOperators` need the plugin `filter`".to_owned(),
            ));
        }
        let name = leak(name);
        let filters = description
            .filter_operators
            .iter()
            .map(|operator| filter_operator(name, operator))
            .collect::<Result<_, _>>()
            .map_err(in_plugin)?;
        plugins.push(Arc::new(TsPlugin {
            name,
            filters,
            description,
            hooks: hooks.clone(),
            resolve: resolve.clone(),
        }));
    }
    let mut custom = CustomPlugins::default();
    for plugin in &plugins {
        let name = plugin.description.name.clone();
        custom.model.insert(name.clone(), plugin.clone());
        custom.schema.insert(name, plugin.clone());
    }
    custom.check = Some(Arc::new(move |model| {
        if let Some(error) = hooks.take_error() {
            return Err(error);
        }
        plugins.iter().try_for_each(|plugin| plugin.check(model))
    }));
    Ok(custom)
}

/// Rust plugins and operators take static text. It is leaked once per server start.
fn leak(text: &str) -> &'static str {
    Box::leak(text.to_owned().into_boxed_str())
}

const FILTERABLE: &[Scalar] = &[
    Scalar::Int,
    Scalar::BigInt,
    Scalar::BigFloat,
    Scalar::Float,
    Scalar::Boolean,
    Scalar::String,
    Scalar::Uuid,
    Scalar::Datetime,
    Scalar::Date,
    Scalar::Time,
    Scalar::Interval,
];

fn filter_operator(
    plugin: &'static str,
    operator: &OperatorDescription,
) -> Result<SqlFilterPlugin, String> {
    let name = &operator.name;
    if !operator.sql.contains("{column}") {
        return Err(format!(
            "the SQL of filter operator `{name}` does not use `{{column}}`"
        ));
    }
    let mut scalars = Vec::new();
    for ty in &operator.types {
        let scalar = FILTERABLE.iter().find(|s| s.graphql_name() == ty);
        let scalar = *scalar.ok_or_else(|| {
            format!("filter operator `{name}`: `{ty}` is not a filterable scalar")
        })?;
        // The filter input keeps the first operator of a name, so the plugin's would be ignored.
        let mut existing = builtin_plugins()
            .into_iter()
            .flat_map(|p| p.operators(scalar));
        if existing.any(|o| o.name == name) {
            return Err(format!(
                "filter operator `{name}` already exists for `{ty}`"
            ));
        }
        scalars.push(scalar);
    }
    let filter = SqlFilterPlugin::new(leak(&format!("{plugin}/{name}")), &scalars);
    let (name, sql) = (leak(name), leak(&operator.sql));
    Ok(if operator.text {
        filter.text_operator(name, sql)
    } else {
        filter.operator(name, sql)
    })
}

impl TsPlugin {
    /// Calls `hook` with `args`, when the plugin implements it.
    fn hook(&self, hook: &str, args: impl FnOnce() -> Value) -> Option<Value> {
        if !self.description.hooks.contains(hook) {
            return None;
        }
        self.hooks
            .call(&json!({ "plugin": self.name, "hook": hook, "args": args() }))
    }

    fn rename(&self, hook: &str, default: String, args: impl FnOnce(&str) -> Value) -> String {
        match self.hook(hook, || args(&default)) {
            Some(Value::String(name)) => name,
            _ => default,
        }
    }

    fn change_behavior(&self, changes: Option<Value>, behavior: &mut Behavior) {
        let Some(Value::Object(changes)) = changes else {
            return;
        };
        let changed = |name: &str| changes.get(name).and_then(Value::as_bool);
        behavior.select = changed("select").unwrap_or(behavior.select);
        behavior.insert = changed("insert").unwrap_or(behavior.insert);
        behavior.update = changed("update").unwrap_or(behavior.update);
        behavior.delete = changed("delete").unwrap_or(behavior.delete);
        behavior.many_to_many = changed("manyToMany").unwrap_or(behavior.many_to_many);
        behavior.filter_by = changed("filterBy").or(behavior.filter_by);
    }

    /// The fields added to `resource`, with the name the plugin gives the table.
    fn fields_of<'a>(
        &'a self,
        resource: &'a ModelResource,
    ) -> impl Iterator<Item = (&'a str, &'a FieldDescription)> {
        self.description
            .object_fields
            .iter()
            .filter(|(table, _)| names_table(table, resource))
            .flat_map(|(table, fields)| fields.iter().map(move |field| (table.as_str(), field)))
    }

    /// What a call of the resolver of `field` starts with. `on` is a root type, or the table as the
    /// plugin names it.
    fn target(&self, on: &str, field: &FieldDescription) -> Arc<Map<String, Value>> {
        let mut target = Map::new();
        target.insert("plugin".to_owned(), json!(self.name));
        target.insert("on".to_owned(), json!(on));
        target.insert("field".to_owned(), json!(field.name));
        Arc::new(target)
    }

    fn field(
        &self,
        model: &Model,
        on: &str,
        access: Access,
        field: &FieldDescription,
    ) -> Option<Field> {
        let target = self.target(on, field);
        let function = self.resolve.clone();
        let row_type = row_type(model, field);
        // `load` has checked the definition.
        let built = field_from_sdl(&field.sdl, move |ctx| {
            let (function, target, row_type) = (function.clone(), target.clone(), row_type.clone());
            FieldFuture::new(async move {
                resolve(ctx, function, target, access, row_type.as_deref()).await
            })
        })
        .ok()?;
        Some(match &field.description {
            Some(text) => built.description(text),
            None => built,
        })
    }

    /// Errors that would otherwise show as missing fields or null values.
    fn check(&self, model: &Model) -> Result<(), String> {
        let name = self.name;
        let sorted = self.description.order_by.iter().map(|order| &order.table);
        for table in self.description.object_fields.keys().chain(sorted) {
            let mut tables = model
                .resources
                .iter()
                .filter(|r| r.behavior.select && r.polymorphic.is_none());
            if !tables.any(|r| names_table(table, r)) {
                return Err(format!(
                    "plugin `{name}` extends `{table}`, which is not a table in the schema"
                ));
            }
        }
        // Generated types read rows that the planner selected, which takes a primary key.
        let generated: HashSet<&str> = model
            .resources
            .iter()
            .flat_map(|r| [&r.type_name, &r.connection_name, &r.edge_name])
            .map(String::as_str)
            .collect();
        let mut types = sdl_types(self.description.type_defs.as_deref().unwrap_or(""))?;
        if let Some(ty) = types
            .declared
            .iter()
            .find(|ty| generated.contains(ty.as_str()))
        {
            return Err(format!(
                "plugin `{name}` declares type `{ty}`, which the schema already has"
            ));
        }
        if let Some(ty) = types
            .members
            .iter()
            .find(|ty| generated.contains(ty.as_str()))
        {
            return Err(format!(
                "plugin `{name}` has the generated type `{ty}` in a union, which is not supported"
            ));
        }
        for field in self.description.fields() {
            types.fields.extend(field.named_type());
        }
        match types
            .fields
            .iter()
            .find(|ty| generated.contains(ty.as_str()) && row_resource(model, ty).is_none())
        {
            Some(ty) => Err(format!(
                "plugin `{name}` returns the generated type `{ty}`, but resolvers can only return the types of tables with a primary key"
            )),
            None => Ok(()),
        }
    }
}

/// The type of `field`, when it is the generated type of a table's rows.
fn row_type(model: &Model, field: &FieldDescription) -> Option<Arc<str>> {
    let resource = row_resource(model, &field.named_type()?)?;
    Some(resource.type_name.as_str().into())
}

/// Whether `name`, written `table` or `schema.table`, is `resource`.
pub fn names_table(name: &str, resource: &ModelResource) -> bool {
    match name.split_once('.') {
        Some((schema, table)) => resource.schema == schema && resource.table == table,
        None => resource.table == name,
    }
}

/// The types that some SDL names.
#[derive(Default)]
struct SdlTypes {
    declared: Vec<String>,
    /// The members of its unions.
    members: Vec<String>,
    /// The types of its output fields, without their list and non-null wrappers.
    fields: Vec<String>,
}

fn sdl_types(sdl: &str) -> Result<SdlTypes, String> {
    let mut types = SdlTypes::default();
    if sdl.trim().is_empty() {
        return Ok(types);
    }
    let document = parse_schema(sdl).map_err(|err| err.to_string())?;
    for definition in &document.definitions {
        let TypeSystemDefinition::Type(ty) = definition else {
            continue;
        };
        types.declared.push(ty.node.name.node.to_string());
        let fields = match &ty.node.kind {
            TypeKind::Object(object) => &object.fields,
            TypeKind::Interface(interface) => &interface.fields,
            TypeKind::Union(union) => {
                let members = union.members.iter().map(|member| member.node.to_string());
                types.members.extend(members);
                continue;
            }
            _ => continue,
        };
        let named = fields.iter().map(|field| named_type(&field.node.ty.node));
        types.fields.extend(named);
    }
    Ok(types)
}

fn named_type(ty: &SdlType) -> String {
    match &ty.base {
        BaseType::Named(name) => name.to_string(),
        BaseType::List(inner) => named_type(inner),
    }
}

fn table_key(resource: &Resource) -> String {
    format!("{}.{}", resource.schema, resource.name)
}

fn tags(tags: &rustgraphile_introspect::tags::SmartTags) -> Value {
    tags.iter()
        .map(|(name, values)| (name.to_owned(), json!(values)))
        .collect::<Map<_, _>>()
        .into()
}

fn table(resource: &Resource) -> Value {
    let columns: Vec<Value> = resource
        .attributes
        .iter()
        .map(|column| {
            json!({
                "name": column.name,
                "type": column.type_name,
                "notNull": column.not_null,
                "hasDefault": column.has_default,
                "description": column.description,
                "tags": tags(&column.tags),
            })
        })
        .collect();
    json!({
        "schema": resource.schema,
        "name": resource.name,
        "kind": match resource.kind {
            ResourceKind::Table => "table",
            ResourceKind::View => "view",
            ResourceKind::MaterializedView => "materializedView",
            ResourceKind::ForeignTable => "foreignTable",
            ResourceKind::PartitionedTable => "partitionedTable",
            ResourceKind::CompositeType => "compositeType",
        },
        "description": resource.description,
        "tags": tags(&resource.tags),
        "columns": columns,
    })
}

fn behavior_json(behavior: &Behavior) -> Value {
    json!({
        "select": behavior.select,
        "insert": behavior.insert,
        "update": behavior.update,
        "delete": behavior.delete,
        "filterBy": behavior.filter_by,
        "manyToMany": behavior.many_to_many,
    })
}

/// The hooks name a table by [`table_key`], and JavaScript looks it up in the tables of
/// `on_introspected`, so that a table's columns are not sent again with each of them.
impl ModelPlugin for TsPlugin {
    fn name(&self) -> &'static str {
        self.name
    }

    fn on_introspected(&self, intro: &mut Introspection) {
        if self.description.hooks.is_empty() {
            return;
        }
        let tables: Map<String, Value> = intro
            .resources
            .iter()
            .map(|resource| (table_key(resource), table(resource)))
            .collect();
        self.hooks
            .call(&json!({ "plugin": self.name, "tables": tables }));
    }

    fn field_name(&self, resource: &Resource, column: &Attribute, default: String) -> String {
        self.rename("fieldName", default, |default| {
            json!({ "table": table_key(resource), "column": column.name, "default": default })
        })
    }

    fn all_rows_field_name(&self, resource: &Resource, type_name: &str, default: String) -> String {
        self.rename("allRowsFieldName", default, |default| {
            json!({ "table": table_key(resource), "typeName": type_name, "default": default })
        })
    }

    fn relation_field_name(&self, relation: &RelationNaming<'_>, default: String) -> String {
        self.rename("relationFieldName", default, |default| {
            json!({
                "kind": match relation.kind {
                    RelationKind::Forward => "forward",
                    RelationKind::BackwardOne => "backwardOne",
                    RelationKind::BackwardMany => "backwardMany",
                    RelationKind::ManyToMany => "manyToMany",
                },
                "table": table_key(relation.owner),
                "typeName": relation.owner_type,
                "columns": relation.owner_columns,
                "remoteTable": table_key(relation.remote),
                "remoteTypeName": relation.remote_type,
                "remoteColumns": relation.remote_columns,
                "default": default,
            })
        })
    }

    fn node_lookup_field(&self, type_name: &str, default: String) -> String {
        self.rename(
            "nodeLookupFieldName",
            default,
            |default| json!({ "typeName": type_name, "default": default }),
        )
    }

    fn resource_behavior(&self, resource: &Resource, behavior: &mut Behavior) {
        let changes = self.hook(
            "tableBehavior",
            || json!({ "table": table_key(resource), "behavior": behavior_json(behavior) }),
        );
        self.change_behavior(changes, behavior);
    }

    fn attribute_behavior(&self, resource: &Resource, column: &Attribute, behavior: &mut Behavior) {
        let changes = self.hook("columnBehavior", || {
            json!({
                "table": table_key(resource),
                "column": column.name,
                "behavior": behavior_json(behavior),
            })
        });
        self.change_behavior(changes, behavior);
    }
}

impl Plugin for TsPlugin {
    fn name(&self) -> &'static str {
        self.name
    }

    fn configure(&self, options: &mut SchemaOptions) {
        for filter in &self.filters {
            options.filter.plugins.push(Arc::new(filter.clone()));
        }
        if !self.description.order_by.is_empty() {
            let mut order = CustomOrderBy::new(self.name);
            for value in &self.description.order_by {
                let keys = value.keys.iter().map(|key| match key.descending {
                    true => OrderKey::desc(&key.column),
                    false => OrderKey::asc(&key.column),
                });
                order = order.value(&value.table, &value.name, keys);
            }
            options.order_by.push(Arc::new(order));
        }
    }

    fn query_fields(&self, model: &Model) -> Vec<Field> {
        self.description
            .query_fields
            .iter()
            .filter_map(|field| self.field(model, "Query", Access::Read, field))
            .collect()
    }

    fn mutation_fields(&self, model: &Model) -> Vec<Field> {
        self.description
            .mutation_fields
            .iter()
            .filter_map(|field| self.field(model, "Mutation", Access::Write, field))
            .collect()
    }

    fn subscription_fields(&self, model: &Model) -> Vec<SubscriptionField> {
        self.description
            .subscription_fields
            .iter()
            .filter_map(|field| {
                let target = self.target("Subscription", field);
                let function = self.resolve.clone();
                let row_type = row_type(model, field);
                let built = subscription_field_from_sdl(&field.sdl, move |ctx| {
                    SubscriptionFieldFuture::new(subscribe(
                        ctx,
                        function.clone(),
                        target.clone(),
                        row_type.clone(),
                    ))
                })
                .ok()?;
                Some(match &field.description {
                    Some(text) => built.description(text),
                    None => built,
                })
            })
            .collect()
    }

    fn object_fields(&self, model: &Model, resource: &ModelResource) -> Vec<(String, Field)> {
        self.fields_of(resource)
            .filter_map(|(table, field)| {
                Some((
                    field.name.clone(),
                    self.field(model, table, Access::Read, field)?,
                ))
            })
            .collect()
    }

    fn required_columns(&self, _: &Model, resource: &ModelResource, field: &str) -> Vec<String> {
        self.fields_of(resource)
            .find(|(_, f)| f.name == field)
            .map(|(_, f)| f.requires.clone())
            .unwrap_or_default()
    }

    fn types(&self, model: &Model) -> Vec<Type> {
        // `load` has checked the SDL.
        self.description
            .type_defs
            .as_deref()
            .and_then(|sdl| types_from_sdl_with_rows(sdl, model).ok())
            .unwrap_or_default()
    }
}
