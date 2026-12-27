//! Builds the selection tree the planner walks. A relation connection carries the arguments of its
//! field (`first`, `after`, `filter`, `orderBy`), read here where the field's resource is known.

use std::sync::Arc;

use async_graphql::Error;
use async_graphql::context::SelectionField;
use async_graphql::dynamic::{InputValue, ResolverContext, TypeRef};
use rustgraphile_model::{
    Codec, Model, ModelFunction, ModelResource, PolymorphicMode, RelationKind, Through,
};
use rustgraphile_sql::{CallArg, ConnectionArgs, IncludeArchived, Page, Position, Selection};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::filter::FilterSchema;
use crate::{gql, order, parse_cursor};

/// The arguments of a connection, under their GraphQL names.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ConnectionInput {
    pub first: Option<i64>,
    pub after: Option<String>,
    pub offset: Option<i64>,
    pub last: Option<i64>,
    pub before: Option<String>,
    pub filter: Option<Value>,
    pub condition: Option<Value>,
    #[serde(default, deserialize_with = "one_or_many")]
    pub order_by: Option<Vec<String>>,
    pub include_archived: Option<String>,
    /// The member types a union interface's connection is limited to (`only`).
    #[serde(default, deserialize_with = "one_or_many")]
    pub only: Option<Vec<String>>,
}

/// The items of a list input. GraphQL input coercion lets a single value stand for a list of one.
pub(crate) fn list_items(value: &serde_json::Value) -> &[serde_json::Value] {
    match value {
        serde_json::Value::Array(items) => items,
        item => std::slice::from_ref(item),
    }
}

/// A list argument, which GraphQL also accepts as a single item. Nested fields' arguments are
/// read from the query as written, before that coercion.
pub(crate) fn one_or_many<'de, D>(deserializer: D) -> Result<Option<Vec<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany {
        One(String),
        Many(Vec<String>),
    }
    Ok(match Option::<OneOrMany>::deserialize(deserializer)? {
        None => None,
        Some(OneOrMany::One(item)) => Some(vec![item]),
        Some(OneOrMany::Many(items)) => Some(items),
    })
}

/// The `first` argument of a connection. `max` is shown in its description.
pub(crate) fn first_argument(max: Option<i64>) -> InputValue {
    let text = match max {
        Some(max) => format!(
            "{} Max: {max}.",
            crate::descriptions::ARG_FIRST.trim_end_matches('.')
        ),
        None => crate::descriptions::ARG_FIRST.to_owned(),
    };
    InputValue::new("first", TypeRef::named(TypeRef::INT)).description(text)
}

/// The paging arguments of a connection. `max` is shown in the description of `first`.
pub(crate) fn page_arguments(max: Option<i64>) -> Vec<InputValue> {
    vec![
        first_argument(max),
        InputValue::new("after", TypeRef::named("Cursor"))
            .description(crate::descriptions::ARG_AFTER),
        InputValue::new("offset", TypeRef::named(TypeRef::INT))
            .description(crate::descriptions::ARG_OFFSET),
    ]
}

/// The `last` and `before` arguments of a connection, which page from the end.
pub(crate) fn backward_arguments() -> [InputValue; 2] {
    [
        InputValue::new("last", TypeRef::named(TypeRef::INT))
            .description(crate::descriptions::ARG_LAST),
        InputValue::new("before", TypeRef::named("Cursor"))
            .description(crate::descriptions::ARG_BEFORE),
    ]
}

/// The page size limits of a root connection, from `@maxRecordsPerPage` and
/// `@defaultRecordsPerPage`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PageLimits {
    pub max: i64,
    pub default: i64,
}

impl PageLimits {
    pub(crate) fn of(resource: &ModelResource) -> Result<Self, String> {
        Ok(Self {
            max: tag_int(
                resource.max_records_per_page.as_deref(),
                "maxRecordsPerPage",
                100,
            )?,
            default: tag_int(
                resource.default_records_per_page.as_deref(),
                "defaultRecordsPerPage",
                10,
            )?,
        })
    }
}

fn tag_int(value: Option<&str>, name: &str, fallback: i64) -> Result<i64, String> {
    match value {
        None => Ok(fallback),
        Some(text) => match text.parse::<i64>() {
            Ok(n) if n > 0 => Ok(n),
            _ => Err(format!(
                "`@{name}` must be a positive integer, got \"{text}\""
            )),
        },
    }
}

/// The `first` of a root connection under `limits`. An explicit `first` cannot be null or above the
/// maximum, and an absent one takes the default.
pub(crate) fn limited_first(
    ctx: &ResolverContext<'_>,
    limits: &PageLimits,
) -> Result<Option<i64>, Error> {
    let Some(first) = ctx.args.get("first") else {
        return Ok(Some(limits.default));
    };
    if first.is_null() {
        return Err(gql("\"first\" cannot be null"));
    }
    let n: i64 = first.deserialize()?;
    if n > limits.max {
        return Err(gql(format!(
            "Maximum of {} first records can be requested per page",
            limits.max
        )));
    }
    Ok(Some(n))
}

/// Parses the arguments of a connection over `resource`. `offset` skips rows after `after`.
pub(crate) fn connection_args(
    model: &Model,
    resource: &ModelResource,
    filters: &FilterSchema,
    input: ConnectionInput,
) -> Result<ConnectionArgs, Error> {
    let skip = input.offset.unwrap_or(0);
    if skip < 0 {
        return Err(gql("`offset` must not be negative"));
    }
    let offset = match input.after {
        Some(cursor) => parse_cursor(&cursor)?.plus(1),
        None => Position::Start(0),
    };
    if input.last.is_some_and(|n| n < 0) {
        return Err(gql("`last` must not be negative"));
    }
    let before = match input.before {
        Some(cursor) => Some(parse_cursor(&cursor)?),
        None => None,
    };
    Ok(ConnectionArgs {
        grouping: None,
        page: Page {
            limit: input.first,
            offset: offset.plus(skip),
            last: input.last,
            before,
        },
        filter: {
            let filter = match input.filter {
                Some(json) => filters.parse(model, resource, &json).map_err(gql)?,
                None => None,
            };
            let condition = match input.condition {
                Some(Value::Object(map)) => {
                    crate::filter::condition_filter(resource, &map).map_err(gql)?
                }
                None | Some(Value::Null) => None,
                Some(other) => {
                    return Err(gql(format!("`condition` expects an object, got {other}")));
                }
            };
            let only = input.only.and_then(|types| {
                let polymorphic = resource
                    .polymorphic
                    .as_ref()
                    .filter(|p| p.mode == PolymorphicMode::Union)?;
                Some(rustgraphile_sql::Filter::Compare {
                    column: polymorphic.type_column.clone(),
                    pg_type: "text".to_owned(),
                    op: rustgraphile_sql::Op::In,
                    values: types
                        .into_iter()
                        .map(rustgraphile_sql::Param::Text)
                        .collect(),
                })
            });
            let parts: Vec<_> = [filter, condition, only].into_iter().flatten().collect();
            match parts.len() {
                0 => None,
                1 => parts.into_iter().next(),
                _ => Some(rustgraphile_sql::Filter::And(parts)),
            }
        },
        order: order::parse_order(
            model,
            resource,
            filters,
            &input.order_by.unwrap_or_default(),
        )
        .map_err(gql)?,
        include_archived: match input.include_archived.as_deref() {
            Some("YES") => IncludeArchived::Yes,
            Some("EXCLUSIVELY") => IncludeArchived::Exclusively,
            _ => IncludeArchived::No,
        },
    })
}

/// What a selection's fields apply to, so that each field's arguments are read against the
/// resource that owns it.
#[derive(Clone, Copy)]
pub(crate) enum Shape<'a> {
    /// A connection: `nodes` and `edges` hold its rows.
    Connection(&'a ModelResource),
    /// The `edges` of a connection: `node` holds the row.
    Edges(&'a ModelResource),
    /// A many-to-many connection to `target` through the `junction` rows.
    ManyToMany {
        target: &'a ModelResource,
        junction: &'a ModelResource,
        through: &'a Through,
    },
    /// The `edges` of a many-to-many connection: `node` holds the row, and the other fields read
    /// the join rows.
    ManyToManyEdges {
        target: &'a ModelResource,
        junction: &'a ModelResource,
        through: &'a Through,
    },
    /// A row.
    Object(&'a ModelResource),
    /// `aggregates`, or a group of `groupedAggregates`: each function (`sum`, …) holds the
    /// columns it reads.
    Aggregates(&'a ModelResource),
    /// The columns one aggregate function reads, where a computed column takes its arguments.
    AggregateColumns(&'a ModelResource),
    /// A mutation payload: `row_field` holds the row.
    Payload {
        resource: &'a ModelResource,
        row_field: &'a str,
    },
    /// A value whose resource is not tracked. A field with arguments cannot be planned here.
    Unknown,
}

/// The selection under the current field, with relation connection arguments attached.
pub(crate) fn selection_of<'a>(
    ctx: &ResolverContext<'_>,
    model: &'a Model,
    shape: Shape<'a>,
) -> Result<Vec<Selection>, Error> {
    let filters = ctx.data::<Arc<FilterSchema>>()?;
    merged(
        ctx.field()
            .selection_set()
            .map(|field| to_selection(field, model, filters, shape)),
    )
}

/// The selections in `fields`, with the fields a query repeats under one response key merged into
/// one, as GraphQL's execution merges them.
fn merged(fields: impl Iterator<Item = Result<Selection, Error>>) -> Result<Vec<Selection>, Error> {
    let mut out = Vec::new();
    for selection in fields {
        merge_into(&mut out, selection?);
    }
    Ok(out)
}

fn merge_into(out: &mut Vec<Selection>, selection: Selection) {
    // Validation only lets a repeated key name one field with the same arguments, except across
    // fragments on different types, which stay apart.
    match out
        .iter_mut()
        .find(|s| s.response_key == selection.response_key && s.field == selection.field)
    {
        Some(existing) => {
            for child in selection.children {
                merge_into(&mut existing.children, child);
            }
        }
        None => out.push(selection),
    }
}

/// The selection under `node` of every `edge_name` edge the current field selects, read as a row
/// of `resource`. Empty when no edge or `node` is selected.
pub(crate) fn edge_node_selection<'a>(
    ctx: &ResolverContext<'_>,
    model: &'a Model,
    resource: &'a ModelResource,
    edge_name: &str,
) -> Result<Vec<Selection>, Error> {
    let filters = ctx.data::<Arc<FilterSchema>>()?;
    let mut out: Vec<Selection> = Vec::new();
    for edge in ctx
        .field()
        .selection_set()
        .filter(|f| f.name() == edge_name)
    {
        for node in edge.selection_set().filter(|f| f.name() == "node") {
            for field in node.selection_set() {
                merge_into(
                    &mut out,
                    to_selection(field, model, filters, Shape::Object(resource))?,
                );
            }
        }
    }
    Ok(out)
}

/// The selection under the child field `name` of the current field, such as the `result` of a
/// mutation payload. Empty when the field is not selected.
pub(crate) fn result_selection<'a>(
    ctx: &ResolverContext<'_>,
    model: &'a Model,
    shape: Shape<'a>,
    name: &str,
) -> Result<Vec<Selection>, Error> {
    let filters = ctx.data::<Arc<FilterSchema>>()?;
    let Some(child) = ctx.field().selection_set().find(|f| f.name() == name) else {
        return Ok(Vec::new());
    };
    merged(
        child
            .selection_set()
            .map(|field| to_selection(field, model, filters, shape)),
    )
}

fn to_selection<'a>(
    field: SelectionField<'_>,
    model: &'a Model,
    filters: &FilterSchema,
    shape: Shape<'a>,
) -> Result<Selection, Error> {
    let name = field.name();
    if let Shape::Payload { resource, .. } = shape
        && name == crate::mutations::edge_field_name(resource)
    {
        // The mutation reads the edge itself, from the row and its own `orderBy`.
        return Ok(Selection {
            response_key: field.alias().unwrap_or(name).to_owned(),
            field: name.to_owned(),
            children: Vec::new(),
            args: None,
            call: Vec::new(),
        });
    }
    if let Shape::Object(resource) = shape
        && resource.plugin_fields.iter().any(|f| f.name == name)
    {
        // The plugin's resolver reads the arguments, and what is selected under the field.
        return Ok(Selection {
            response_key: field.alias().unwrap_or(name).to_owned(),
            field: name.to_owned(),
            children: Vec::new(),
            args: None,
            call: Vec::new(),
        });
    }
    let raw = arguments_of(&field)?;
    let grouped = |resource: &ModelResource| -> Result<Option<ConnectionArgs>, Error> {
        if name != "groupedAggregates" {
            return Ok(None);
        }
        let grouping = crate::aggregates::grouping_arguments(model, resource, &raw).map_err(gql)?;
        Ok(Some(ConnectionArgs {
            grouping: Some(grouping),
            ..ConnectionArgs::default()
        }))
    };
    let (args, child) = match shape {
        Shape::Connection(resource) => {
            let args = grouped(resource)?;
            let child = match name {
                "nodes" => Shape::Object(resource),
                "edges" => Shape::Edges(resource),
                "aggregates" | "groupedAggregates" => Shape::Aggregates(resource),
                _ => Shape::Unknown,
            };
            (args, child)
        }
        Shape::Aggregates(resource) => (None, Shape::AggregateColumns(resource)),
        Shape::AggregateColumns(_) => (None, Shape::Unknown),
        Shape::Edges(resource) => (
            None,
            if name == "node" {
                Shape::Object(resource)
            } else {
                Shape::Unknown
            },
        ),
        Shape::ManyToMany {
            target,
            junction,
            through,
        } => (
            grouped(target)?,
            match name {
                "nodes" => Shape::Object(target),
                "aggregates" | "groupedAggregates" => Shape::Aggregates(target),
                "edges" => Shape::ManyToManyEdges {
                    target,
                    junction,
                    through,
                },
                _ => Shape::Unknown,
            },
        ),
        Shape::ManyToManyEdges {
            target,
            junction,
            through,
        } => {
            if name == "node" {
                (None, Shape::Object(target))
            } else if through.allows_multiple_edges && name == through.edge_rows_field {
                let input: ConnectionInput =
                    serde_json::from_value(Value::Object(raw.clone())).map_err(gql)?;
                let args = connection_args(model, junction, filters, input)?;
                (Some(args), Shape::Connection(junction))
            } else {
                (None, Shape::Unknown)
            }
        }
        Shape::Object(resource) => object_field(&raw, name, model, filters, resource)?,
        Shape::Payload {
            resource,
            row_field,
        } => (
            None,
            if name == row_field {
                Shape::Object(resource)
            } else {
                Shape::Unknown
            },
        ),
        Shape::Unknown => (None, Shape::Unknown),
    };
    let call = match shape {
        Shape::Object(resource) | Shape::AggregateColumns(resource) => {
            match resource.computed.iter().find(|f| f.field_name == name) {
                Some(function) if function.args.len() > 1 => {
                    Some(call_args(model, function, &raw)?)
                }
                _ => None,
            }
        }
        _ => None,
    };
    if args.is_none() && call.is_none() && !raw.is_empty() {
        return Err(gql(format!(
            "arguments on `{name}` are not supported in this position"
        )));
    }
    let children = merged(
        field
            .selection_set()
            .map(|child_field| to_selection(child_field, model, filters, child)),
    )?;
    Ok(Selection {
        response_key: field.alias().unwrap_or(name).to_owned(),
        field: name.to_owned(),
        children,
        args,
        call: call.unwrap_or_default(),
    })
}

/// The arguments a computed column is called with after the row, read from the field's
/// arguments. An argument left out keeps its SQL default.
pub(crate) fn call_args(
    model: &Model,
    function: &ModelFunction,
    raw: &Map<String, Value>,
) -> Result<Vec<CallArg>, Error> {
    function
        .args
        .iter()
        .skip(1)
        .map(|arg| {
            let value = match raw.get(&arg.name) {
                None if arg.has_default => None,
                given => {
                    let value = given.cloned().unwrap_or(Value::Null);
                    let value = crate::types::encode_input(model, &arg.codec, &value);
                    Some(crate::functions::json_param(value).map_err(gql)?)
                }
            };
            Ok(CallArg {
                name: arg.sql_name.clone(),
                sql_type: arg.pg_type.clone(),
                value,
            })
        })
        .collect()
}

/// The connection arguments and child shape of `name` on a row of `resource`.
fn object_field<'a>(
    raw: &Map<String, Value>,
    name: &str,
    model: &'a Model,
    filters: &FilterSchema,
    resource: &'a ModelResource,
) -> Result<(Option<ConnectionArgs>, Shape<'a>), Error> {
    if let Some(relation) = resource.relations.iter().find(|r| r.field_name == name) {
        let Some(target) = model.resource(&relation.target_schema, &relation.target_table) else {
            return Ok((None, Shape::Unknown));
        };
        return Ok(match relation.kind {
            RelationKind::BackwardMany | RelationKind::ManyToMany => {
                let input: ConnectionInput =
                    serde_json::from_value(Value::Object(raw.clone())).map_err(gql)?;
                let args = connection_args(model, target, filters, input)?;
                let junction = relation.through.as_ref().and_then(|through| {
                    Some((through, model.resource(&through.schema, &through.table)?))
                });
                let shape = match junction {
                    Some((through, junction)) => Shape::ManyToMany {
                        target,
                        junction,
                        through,
                    },
                    None => Shape::Connection(target),
                };
                (Some(args), shape)
            }
            RelationKind::Forward | RelationKind::BackwardOne => (None, Shape::Object(target)),
        });
    }
    if let Some(function) = resource.computed.iter().find(|f| f.field_name == name) {
        let target = match &function.return_codec {
            Codec::Composite(table) => model.resource(&function.schema, table),
            _ => None,
        };
        return Ok(match (target, function.returns_set) {
            (Some(target), true) => {
                let input: ConnectionInput =
                    serde_json::from_value(Value::Object(raw.clone())).map_err(gql)?;
                let args = connection_args(model, target, filters, input)?;
                (Some(args), Shape::Connection(target))
            }
            (Some(target), false) => (None, Shape::Object(target)),
            (None, _) => (None, Shape::Unknown),
        });
    }
    Ok((None, Shape::Unknown))
}

fn arguments_of(field: &SelectionField<'_>) -> Result<Map<String, Value>, Error> {
    let arguments = field.arguments().map_err(|e| gql(e.message))?;
    arguments
        .into_iter()
        .map(|(name, value)| {
            let json = value.into_json().map_err(gql)?;
            Ok((name.as_str().to_owned(), json))
        })
        .collect()
}
