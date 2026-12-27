//! Plugins written in TypeScript, as the Rust plugins that the model and schema builds take.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use rustgraphile::{CustomPlugins, is_builtin_plugin};
use rustgraphile_introspect::{Attribute, Introspection, Resource, ResourceKind};
use rustgraphile_model::{
    Behavior, Model, ModelPlugin, ModelResource, RelationKind, RelationNaming,
};
use rustgraphile_schema::async_graphql::dynamic::{Field, FieldFuture, FieldValue, Type};
use rustgraphile_schema::async_graphql::parser::parse_schema;
use rustgraphile_schema::async_graphql::parser::types::{
    BaseType, Type as SdlType, TypeKind, TypeSystemDefinition,
};
use rustgraphile_schema::{Plugin, field_from_sdl, types_from_sdl};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::hooks::{HookFunction, Hooks};
use crate::resolve::{ResolveFunction, resolve};

/// A TypeScript plugin, without its functions.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Description {
    name: String,
    /// The model hooks the plugin implements. Only those are called.
    hooks: HashSet<String>,
    type_defs: Option<String>,
    query_fields: Vec<FieldDescription>,
    /// By table, named `table` or `schema.table`.
    object_fields: BTreeMap<String, Vec<FieldDescription>>,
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

struct TsPlugin {
    /// Rust plugins have static names. Leaked once per plugin and server start.
    name: &'static str,
    description: Description,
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
        let object_fields = description.object_fields.values().flatten();
        for field in description.query_fields.iter().chain(object_fields) {
            field_from_sdl(&field.sdl, |_| {
                FieldFuture::new(async { Ok(None::<FieldValue>) })
            })
            .map_err(|err| in_plugin(format!("field `{}`: {err}", field.name)))?;
        }
        plugins.push(Arc::new(TsPlugin {
            name: Box::leak(name.clone().into_boxed_str()),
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

    fn field(&self, table: Option<&str>, field: &FieldDescription) -> Option<Field> {
        let mut target = Map::new();
        target.insert("plugin".to_owned(), json!(self.name));
        target.insert("table".to_owned(), json!(table));
        target.insert("field".to_owned(), json!(field.name));
        let target = Arc::new(target);
        let function = self.resolve.clone();
        // `load` has checked the definition.
        let built = field_from_sdl(&field.sdl, move |ctx| {
            FieldFuture::new(resolve(ctx, function.clone(), target.clone()))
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
        for table in self.description.object_fields.keys() {
            let mut tables = model
                .resources
                .iter()
                .filter(|r| r.behavior.select && r.polymorphic.is_none());
            if !tables.any(|r| names_table(table, r)) {
                return Err(format!(
                    "plugin `{name}` adds fields to `{table}`, which is not a table in the schema"
                ));
            }
        }
        // Generated types read rows that the planner selected, not what a resolver returns.
        let generated: HashSet<&str> = model
            .resources
            .iter()
            .flat_map(|r| [&r.type_name, &r.connection_name, &r.edge_name])
            .map(String::as_str)
            .collect();
        let (declared, mut used) = sdl_types(self.description.type_defs.as_deref().unwrap_or(""))?;
        if let Some(ty) = declared.iter().find(|ty| generated.contains(ty.as_str())) {
            return Err(format!(
                "plugin `{name}` declares type `{ty}`, which the schema already has"
            ));
        }
        for field in self
            .description
            .query_fields
            .iter()
            .chain(self.description.object_fields.values().flatten())
        {
            used.extend(sdl_types(&format!("type Query {{ {} }}", field.sdl))?.1);
        }
        match used.iter().find(|ty| generated.contains(ty.as_str())) {
            Some(ty) => Err(format!(
                "plugin `{name}` returns the generated type `{ty}`, which resolvers cannot do yet; declare a type in `typeDefs` instead"
            )),
            None => Ok(()),
        }
    }
}

/// Whether `name`, written `table` or `schema.table`, is `resource`.
fn names_table(name: &str, resource: &ModelResource) -> bool {
    match name.split_once('.') {
        Some((schema, table)) => resource.schema == schema && resource.table == table,
        None => resource.table == name,
    }
}

/// The types that `sdl` declares, and those its output types refer to.
fn sdl_types(sdl: &str) -> Result<(Vec<String>, Vec<String>), String> {
    let (mut declared, mut used) = (Vec::new(), Vec::new());
    if sdl.trim().is_empty() {
        return Ok((declared, used));
    }
    let document = parse_schema(sdl).map_err(|err| err.to_string())?;
    for definition in &document.definitions {
        let TypeSystemDefinition::Type(ty) = definition else {
            continue;
        };
        declared.push(ty.node.name.node.to_string());
        let fields = match &ty.node.kind {
            TypeKind::Object(object) => &object.fields,
            TypeKind::Interface(interface) => &interface.fields,
            TypeKind::Union(union) => {
                used.extend(union.members.iter().map(|member| member.node.to_string()));
                continue;
            }
            _ => continue,
        };
        used.extend(fields.iter().map(|field| named_type(&field.node.ty.node)));
    }
    Ok((declared, used))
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

    fn query_fields(&self, _: &Model) -> Vec<Field> {
        self.description
            .query_fields
            .iter()
            .filter_map(|field| self.field(None, field))
            .collect()
    }

    fn object_fields(&self, _: &Model, resource: &ModelResource) -> Vec<(String, Field)> {
        self.fields_of(resource)
            .filter_map(|(table, field)| {
                Some((field.name.clone(), self.field(Some(table), field)?))
            })
            .collect()
    }

    fn required_columns(&self, _: &Model, resource: &ModelResource, field: &str) -> Vec<String> {
        self.fields_of(resource)
            .find(|(_, f)| f.name == field)
            .map(|(_, f)| f.requires.clone())
            .unwrap_or_default()
    }

    fn types(&self, _: &Model) -> Vec<Type> {
        // `load` has checked the SDL.
        self.description
            .type_defs
            .as_deref()
            .and_then(|sdl| types_from_sdl(sdl).ok())
            .unwrap_or_default()
    }
}
