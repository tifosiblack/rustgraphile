//! `orderBy:` enum and sort-key parsing for root connections.

use std::fmt::Debug;

use async_graphql::dynamic::{Enum, EnumItem, InputValue, TypeRef};
use async_graphql::{Name, Value};
use rustgraphile_model::introspect::ResourceKind;
use rustgraphile_model::{
    Codec, Model, ModelResource, Relation, RelationKind, Scalar, constant_case,
};
use rustgraphile_sql::{AggregateFunction, COLUMN_AGGREGATES, OrderKey, RelatedOrder, RelatedSort};

use crate::filter::FilterSchema;

/// Options for `order-by-related`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelatedOrderOptions {
    /// Also offer `MIN`/`MAX` of each column over a to-many relation.
    pub column_aggregates: bool,
    /// How many relations to follow from the sorted table. 1 sorts by direct relations only.
    pub depth: usize,
}

/// One `orderBy` value a plugin adds: the enum value, such as `NEWEST_FIRST`, and the keys it
/// sorts by, in order. A key's `column` is a SQL column name of the sorted table. The primary key is
/// appended as a tie-breaker, as for the generated values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderValue {
    pub name: String,
    pub keys: Vec<OrderKey>,
}

impl OrderValue {
    pub fn new(name: impl Into<String>, keys: impl IntoIterator<Item = OrderKey>) -> Self {
        Self {
            name: name.into(),
            keys: keys.into_iter().collect(),
        }
    }
}

/// A source of extra `orderBy` values. Push one onto `SchemaOptions::order_by`; plugins run in
/// order, after the generated values.
pub trait OrderByPlugin: Send + Sync + Debug {
    /// Identifies the plugin in debug output and in build errors.
    fn name(&self) -> &'static str;

    /// The values this plugin adds to `resource`'s `<Type>OrderBy` enum. A name the enum already
    /// has, or a key naming a column the table does not have, fails the schema build.
    fn order_values(&self, model: &Model, resource: &ModelResource) -> Vec<OrderValue>;
}

/// An [`OrderByPlugin`] declared value by value, without implementing the trait by hand. Tables
/// are named `table` or `schema.table`, and columns by their SQL names:
///
/// ```ignore
/// options.order_by.push(Arc::new(
///     CustomOrderBy::new("custom-sorts")
///         // `NEWEST_FIRST`: one value with its own keys and directions.
///         .value("users", "NEWEST_FIRST", [OrderKey::desc("created_at")])
///         // `STATUS_THEN_TITLE_ASC` and `STATUS_THEN_TITLE_DESC`.
///         .columns("posts", "STATUS_THEN_TITLE", &["status", "title"]),
/// ));
/// ```
///
/// The values bypass the index check of the generated ones, so they can sort by any column.
#[derive(Debug, Clone)]
pub struct CustomOrderBy {
    name: &'static str,
    values: Vec<(String, OrderValue)>,
}

impl CustomOrderBy {
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            values: Vec::new(),
        }
    }

    /// Adds `value` to `table`'s `orderBy`, sorting by `keys` in order.
    pub fn value(
        mut self,
        table: &str,
        value: &str,
        keys: impl IntoIterator<Item = OrderKey>,
    ) -> Self {
        self.values
            .push((table.to_owned(), OrderValue::new(value, keys)));
        self
    }

    /// Adds `<value>_ASC` and `<value>_DESC` to `table`'s `orderBy`, sorting by `columns` in order,
    /// all ascending or all descending.
    pub fn columns(self, table: &str, value: &str, columns: &[&str]) -> Self {
        let asc = columns
            .iter()
            .map(|c| OrderKey::asc(*c))
            .collect::<Vec<_>>();
        let desc = columns
            .iter()
            .map(|c| OrderKey::desc(*c))
            .collect::<Vec<_>>();
        self.value(table, &format!("{value}_ASC"), asc)
            .value(table, &format!("{value}_DESC"), desc)
    }
}

impl OrderByPlugin for CustomOrderBy {
    fn name(&self) -> &'static str {
        self.name
    }

    fn order_values(&self, _model: &Model, resource: &ModelResource) -> Vec<OrderValue> {
        self.values
            .iter()
            .filter(|(table, _)| {
                *table == resource.table
                    || *table == format!("{}.{}", resource.schema, resource.table)
            })
            .map(|(_, value)| value.clone())
            .collect()
    }
}

/// Checks the values that [`OrderByPlugin`]s add to `resource`: each is a valid enum value that is
/// not taken, with at least one key, and its column keys name columns of the table.
pub(crate) fn check_plugin_values(
    model: &Model,
    resource: &ModelResource,
    filters: &FilterSchema,
) -> Result<(), String> {
    let mut taken: Vec<String> = builtin_order_values(model, resource, filters)
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    let enum_name = order_type_name(resource);
    for plugin in filters.order_plugins() {
        for value in plugin.order_values(model, resource) {
            let plugin = plugin.name();
            let name = &value.name;
            let valid = name
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !matches!(name.as_str(), "true" | "false" | "null");
            if !valid {
                return Err(format!(
                    "order-by plugin `{plugin}` adds `{name}` to `{enum_name}`, which is not a valid enum value"
                ));
            }
            if taken.contains(name) {
                return Err(format!(
                    "order-by plugin `{plugin}` adds `{name}` to `{enum_name}`, which already has it"
                ));
            }
            if value.keys.is_empty() {
                return Err(format!(
                    "order-by plugin `{plugin}` adds `{name}` to `{enum_name}` without sort keys"
                ));
            }
            if let Some(key) = value.keys.iter().find(|key| {
                key.related.is_none() && !resource.fields.iter().any(|f| f.column == key.column)
            }) {
                return Err(format!(
                    "order-by plugin `{plugin}` sorts `{enum_name}.{name}` by `{}`, which `{}.{}` does not have",
                    key.column, resource.schema, resource.table
                ));
            }
            taken.push(value.name);
        }
    }
    Ok(())
}

pub(crate) fn order_type_name(resource: &ModelResource) -> String {
    format!("{}OrderBy", resource.type_name)
}

/// `[PRIMARY_KEY_ASC]`, the default `orderBy` of a table with a primary key.
pub(crate) fn primary_key_default() -> Value {
    Value::List(vec![Value::Enum(Name::new("PRIMARY_KEY_ASC"))])
}

/// The default `orderBy` of a connection, as PostGraphile sets it: `[PRIMARY_KEY_ASC]` with a
/// primary key, `[NATURAL]` for other tables and views, and none for composite types.
fn order_default(resource: &ModelResource) -> Option<Value> {
    if resource.unique_keys.iter().any(|k| k.is_primary) {
        Some(primary_key_default())
    } else if resource.kind == ResourceKind::CompositeType {
        None
    } else {
        Some(Value::List(vec![Value::Enum(Name::new("NATURAL"))]))
    }
}

/// Columns with a natural order, as PostGraphile sorts by. Enums, JSON, key/value hashes, bytes,
/// arrays, ranges and composites have none.
fn orderable(codec: &Codec) -> bool {
    matches!(codec.base(), Codec::Scalar(scalar) if !matches!(scalar, Scalar::Json | Scalar::Hstore | Scalar::Bytes))
}

/// `(enum value, sort keys)` pairs: the generated ones, then those of the [`OrderByPlugin`]s. A
/// plugin value whose name is taken is left out; [`check_plugin_values`] rejects it at build time.
fn order_values(
    model: &Model,
    resource: &ModelResource,
    filters: &FilterSchema,
) -> Vec<(String, Vec<OrderKey>)> {
    let mut values = builtin_order_values(model, resource, filters);
    for plugin in filters.order_plugins() {
        for value in plugin.order_values(model, resource) {
            if !values.iter().any(|(name, _)| *name == value.name) {
                values.push((value.name, value.keys));
            }
        }
    }
    values
}

/// `(enum value, sort keys)` pairs such as `CREATED_AT_DESC`. `NATURAL` has no keys: rows come in
/// no particular order. `PRIMARY_KEY_ASC` sorts by every primary key column.
fn builtin_order_values(
    model: &Model,
    resource: &ModelResource,
    filters: &FilterSchema,
) -> Vec<(String, Vec<OrderKey>)> {
    let mut values: Vec<(String, Vec<OrderKey>)> = vec![("NATURAL".to_owned(), Vec::new())];
    let primary = resource
        .unique_keys
        .iter()
        .find(|k| k.is_primary)
        .map(|k| k.columns.clone())
        .unwrap_or_default();
    if !primary.is_empty() {
        for (dir, descending) in [("ASC", false), ("DESC", true)] {
            let keys = primary
                .iter()
                .map(|column| OrderKey {
                    column: column.clone(),
                    descending,
                    related: None,
                })
                .collect();
            values.push((format!("PRIMARY_KEY_{dir}"), keys));
        }
    }
    values.extend(sortable_fields(resource).flat_map(|field| {
        let base = constant_case(&field.name);
        [("ASC", false), ("DESC", true)].map(|(dir, descending)| {
            (
                format!("{base}_{dir}"),
                vec![OrderKey {
                    column: field.column.clone(),
                    descending,
                    related: None,
                }],
            )
        })
    }));
    if let Some(options) = filters.related_order() {
        values.extend(
            related_values(model, resource, options)
                .into_iter()
                .map(|(n, k)| (n, vec![k])),
        );
    }
    if filters.aggregates() {
        values.extend(
            aggregate_values(model, resource)
                .into_iter()
                .map(|(n, k)| (n, vec![k])),
        );
    }
    values
}

/// The columns a table's own `orderBy` sorts by, and so the columns other tables sort by through a
/// relation to it: indexed ones by default, unless `@behavior` says otherwise.
fn sortable_fields(
    resource: &ModelResource,
) -> impl Iterator<Item = &rustgraphile_model::ModelField> {
    resource.fields.iter().filter(|f| {
        f.behavior.select
            && f.behavior.matches("attribute:orderBy").unwrap_or(f.indexed)
            && orderable(&f.codec)
    })
}

/// `aggregates` ordering over to-many relations: `<RELATION>_COUNT`, and
/// `<RELATION>_<FUNCTION>_<COLUMN>` for each function over a column of the related table that it
/// applies to and that the table can be ordered by, such as `POSTS_BY_AUTHOR_ID_SUM_ROW_ID`. The
/// relation is named after its connection field, as in `@graphile/pg-aggregates`. `@behavior`
/// switches these off by table (`-relatedAggregates:orderBy`), by foreign key
/// (`-manyRelation:aggregates:orderBy`, or `-sum:manyRelation:aggregates:orderBy` for one function)
/// and by column (`-sum:attribute:aggregate:orderBy`; by default, unindexed columns are left out).
fn aggregate_values(model: &Model, resource: &ModelResource) -> Vec<(String, OrderKey)> {
    let mut values: Vec<(String, OrderKey)> = Vec::new();
    if !resource
        .behavior
        .allows("resource:relatedAggregates:orderBy")
    {
        return values;
    }
    for relation in resource.relations.iter().filter(|r| {
        r.through.is_none()
            && r.kind == RelationKind::BackwardMany
            && r.behavior.select
            && r.behavior.allows("manyRelation:aggregates:orderBy")
    }) {
        let Some(target) = model.resource(&relation.target_schema, &relation.target_table) else {
            continue;
        };
        let prefix = constant_case(&relation.field_name);
        let mut sorts: Vec<(String, AggregateFunction, Option<String>)> =
            vec![(format!("{prefix}_COUNT"), AggregateFunction::Count, None)];
        for function in COLUMN_AGGREGATES {
            let id = function.graphql_name();
            if !relation
                .behavior
                .allows(&format!("{id}:manyRelation:aggregates:orderBy"))
            {
                continue;
            }
            let column_behavior = format!("{id}:attribute:aggregate:orderBy");
            for field in target.fields.iter().filter(|f| {
                crate::aggregates::aggregatable(f)
                    && f.behavior.matches(&column_behavior).unwrap_or(f.indexed)
                    && function.result_codec(&f.codec).is_some()
            }) {
                sorts.push((
                    format!(
                        "{prefix}_{}_{}",
                        constant_case(function.graphql_name()),
                        constant_case(&field.name)
                    ),
                    function,
                    Some(field.column.clone()),
                ));
            }
        }
        for (base, function, column) in sorts {
            for (dir, descending) in [("ASC", false), ("DESC", true)] {
                values.push((
                    format!("{base}_{dir}"),
                    OrderKey {
                        column: String::new(),
                        descending,
                        related: Some(RelatedOrder {
                            path: vec![relation.field_name.clone()],
                            sort: RelatedSort::Aggregate {
                                function,
                                column: column.clone(),
                            },
                        }),
                    },
                ));
            }
        }
    }
    values
}

/// Related sort values, named `<TABLE>_BY_<KEY>__…` after the foreign keys that link the tables. A
/// path of more than one relation joins the names with `_THEN_`. `__COUNT` and `__MIN_<COLUMN>` /
/// `__MAX_<COLUMN>` sort by the rows a path reaches through a to-many relation (`__MIN`/`__MAX` only
/// with `column_aggregates`), and `__<COLUMN>` sorts by a column of a row reached through to-one
/// relations only.
fn related_values(
    model: &Model,
    resource: &ModelResource,
    options: RelatedOrderOptions,
) -> Vec<(String, OrderKey)> {
    let mut visited = vec![(resource.schema.clone(), resource.table.clone())];
    let mut paths: Vec<Vec<&Relation>> = Vec::new();
    collect_paths(
        model,
        resource,
        &mut Vec::new(),
        &mut visited,
        options.depth.max(1),
        &mut paths,
    );

    let mut values: Vec<(String, OrderKey)> = Vec::new();
    for path in &paths {
        let last = path[path.len() - 1];
        let Some(target) = model.resource(&last.target_schema, &last.target_table) else {
            continue;
        };
        // `@graphile-contrib/pg-order-by-related` names the prefix after the relation's default
        // inflection, which plugins such as `simplify-inflection` do not change: `USER_BY_AUTHOR_ID`
        // to one row, `POSTS_BY_AUTHOR_ID` to many.
        let prefix = path
            .iter()
            .map(|relation| constant_case(&relation.inflected_name))
            .collect::<Vec<_>>()
            .join("_THEN_");
        let to_many = path.iter().any(|r| r.kind == RelationKind::BackwardMany);
        let all_to_one = path
            .iter()
            .all(|r| matches!(r.kind, RelationKind::Forward | RelationKind::BackwardOne));
        let orderable = sortable_fields(target);

        let mut sorts: Vec<(String, RelatedSort)> = Vec::new();
        if to_many {
            sorts.push((
                format!("{prefix}__COUNT"),
                RelatedSort::Aggregate {
                    function: AggregateFunction::Count,
                    column: None,
                },
            ));
            if options.column_aggregates {
                for field in orderable {
                    let base = constant_case(&field.name);
                    for (func, max) in [("MIN", false), ("MAX", true)] {
                        sorts.push((
                            format!("{prefix}__{func}_{base}"),
                            RelatedSort::Aggregate {
                                function: if max {
                                    AggregateFunction::Max
                                } else {
                                    AggregateFunction::Min
                                },
                                column: Some(field.column.clone()),
                            },
                        ));
                    }
                }
            }
        } else if all_to_one {
            for field in orderable {
                sorts.push((
                    format!("{prefix}__{}", constant_case(&field.name)),
                    RelatedSort::Column(field.column.clone()),
                ));
            }
        }

        let path_names: Vec<String> = path.iter().map(|r| r.field_name.clone()).collect();
        for (base, sort) in sorts {
            for (dir, descending) in [("ASC", false), ("DESC", true)] {
                let name = format!("{base}_{dir}");
                if values.iter().any(|(existing, _)| *existing == name) {
                    continue;
                }
                values.push((
                    name,
                    OrderKey {
                        column: String::new(),
                        descending,
                        related: Some(RelatedOrder {
                            path: path_names.clone(),
                            sort: sort.clone(),
                        }),
                    },
                ));
            }
        }
    }
    values
}

/// Every path of up to `depth` relations from `current`, without returning to a table already on
/// the path. Only relations that sort rows (to one and to many) take part.
fn collect_paths<'m>(
    model: &'m Model,
    current: &'m ModelResource,
    path: &mut Vec<&'m Relation>,
    visited: &mut Vec<(String, String)>,
    depth: usize,
    out: &mut Vec<Vec<&'m Relation>>,
) {
    for relation in current.relations.iter().filter(|r| {
        r.through.is_none()
            && matches!(
                r.kind,
                RelationKind::Forward | RelationKind::BackwardOne | RelationKind::BackwardMany
            )
    }) {
        let key = (
            relation.target_schema.clone(),
            relation.target_table.clone(),
        );
        if visited.contains(&key) {
            continue;
        }
        let Some(target) = model.resource(&relation.target_schema, &relation.target_table) else {
            continue;
        };
        path.push(relation);
        out.push(path.clone());
        if path.len() < depth {
            visited.push(key);
            collect_paths(model, target, path, visited, depth, out);
            visited.pop();
        }
        path.pop();
    }
}

/// The `<Type>OrderBy` enum, or `None` when the resource has no orderable values.
pub fn order_enum(model: &Model, resource: &ModelResource, filters: &FilterSchema) -> Option<Enum> {
    let values = order_values(model, resource, filters);
    Some(
        values.into_iter().fold(
            Enum::new(order_type_name(resource))
                .description(crate::descriptions::order_enum(&resource.type_name)),
            |e, (value, _)| e.item(EnumItem::new(value)),
        ),
    )
}

/// The `filter` and `orderBy` arguments for a root connection field.
pub fn connection_arguments(
    model: &Model,
    resource: &ModelResource,
    filters: &FilterSchema,
) -> Vec<InputValue> {
    let mut args = Vec::new();
    args.extend(crate::types::filter_argument(model, resource, filters));
    if crate::filter::condition_input(model, resource).is_some() {
        args.push(
            InputValue::new(
                "condition",
                TypeRef::named(crate::filter::condition_type_name(resource)),
            )
            .description(crate::descriptions::CONDITION_ARG),
        );
    }
    if !order_values(model, resource, filters).is_empty() {
        let mut order_by = InputValue::new(
            "orderBy",
            TypeRef::List(Box::new(TypeRef::named_nn(order_type_name(resource)))),
        )
        .description(crate::descriptions::order_by_arg(&resource.type_name));
        if let Some(default) = order_default(resource) {
            order_by = order_by.default_value(default);
        }
        args.push(order_by);
    }
    args
}

/// Maps `orderBy` enum values to sort keys, in the order given.
pub fn parse_order(
    model: &Model,
    resource: &ModelResource,
    filters: &FilterSchema,
    values: &[String],
) -> Result<Vec<OrderKey>, String> {
    let table = order_values(model, resource, filters);
    let mut keys = Vec::new();
    for value in values {
        let (_, sort) = table
            .iter()
            .find(|(name, _)| name == value)
            .ok_or_else(|| format!("unknown orderBy value `{value}`"))?;
        keys.extend(sort.iter().cloned());
    }
    Ok(keys)
}
