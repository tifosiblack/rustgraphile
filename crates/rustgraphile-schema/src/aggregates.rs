//! `aggregates`: which columns each aggregate applies to, the `groupedAggregates` types
//! (`groupBy` and `having`), and how their arguments become a planner [`Grouping`]. Names, types
//! and rules follow `@graphile/pg-aggregates` v5.

use std::collections::BTreeSet;

use async_graphql::dynamic::{Enum, EnumItem, InputObject, InputValue, Object, TypeRef};
use rustgraphile_model::{
    Codec, Model, ModelField, ModelFunction, ModelResource, PolymorphicMode, Scalar, constant_case,
    pascal_case,
};
use rustgraphile_sql::{AggregateFunction, COLUMN_AGGREGATES, GroupKey, Grouping, Having, Op};
use serde_json::{Map, Value};

use crate::types::codec_type;

/// Whether `@graphile/pg-aggregates` can aggregate a resource's rows at all. A union interface has
/// no columns of its own, so it gets no aggregates.
pub(crate) fn aggregatable_resource(resource: &ModelResource) -> bool {
    resource.behavior.select
        && resource
            .polymorphic
            .as_ref()
            .is_none_or(|p| p.mode != PolymorphicMode::Union)
}

/// Whether a resource's connections have `aggregates` (`-aggregates` turns them off).
pub fn has_aggregates(resource: &ModelResource) -> bool {
    aggregatable_resource(resource) && resource.behavior.allows("resource:aggregates")
}

/// Whether `function` gets a field in a resource's `aggregates` (`-sum:aggregates` turns `sum`
/// off).
fn has_function(resource: &ModelResource, function: AggregateFunction) -> bool {
    resource
        .behavior
        .allows(&format!("{}:resource:aggregates", function.graphql_name()))
}

/// Whether `groupBy` offers a column: one the table can be ordered by (by default, an indexed one)
/// and that `-groupBy` leaves in.
fn groupable(field: &ModelField) -> bool {
    aggregatable(field)
        && field.behavior.matches("orderBy").unwrap_or(field.indexed)
        && field.behavior.allows("attribute:groupBy")
}

/// Whether `groupedAggregates` takes `having` (`-having` turns it off).
pub fn has_having(resource: &ModelResource) -> bool {
    resource.behavior.allows("order")
        && resource
            .behavior
            .allows("resource:groupedAggregates:having")
}

/// How `@graphile/pg-aggregates` describes a function, e.g. `Mean average`.
pub(crate) fn human_label(function: AggregateFunction) -> &'static str {
    match function {
        AggregateFunction::Count => "Count",
        AggregateFunction::Sum => "Sum",
        AggregateFunction::DistinctCount => "Distinct count",
        AggregateFunction::Min => "Minimum",
        AggregateFunction::Max => "Maximum",
        AggregateFunction::Average => "Mean average",
        AggregateFunction::StddevSample => "Sample standard deviation",
        AggregateFunction::StddevPopulation => "Population standard deviation",
        AggregateFunction::VarianceSample => "Sample variance",
        AggregateFunction::VariancePopulation => "Population variance",
    }
}

/// Whether aggregates read a column: a selectable one, or a search vector or query, which are only
/// hidden from the row type by default (as in PostGraphile, they remain aggregatable).
pub(crate) fn aggregatable(field: &ModelField) -> bool {
    field.behavior.select
        || matches!(&field.codec, Codec::Unsupported(name) if name == "tsvector" || name == "tsquery")
}

/// The fields of `<Type><Function>Aggregates`, with their GraphQL types and arguments: each column
/// the function applies to, then each computed column (a function of the row that returns a
/// scalar), which takes the function's arguments after the row. Sums of columns are never null, as
/// they are `0` over no rows.
pub fn function_columns(
    model: &Model,
    function: AggregateFunction,
    resource: &ModelResource,
) -> Vec<(String, TypeRef, Vec<InputValue>)> {
    let id = function.graphql_name();
    let column_behavior = format!("{id}:attribute:aggregate");
    let computed_behavior = format!("{id}:resource:aggregate");
    let columns = resource
        .fields
        .iter()
        .filter(|f| aggregatable(f) && f.behavior.allows(&column_behavior))
        .filter_map(|f| {
            let codec = function.result_codec(&f.codec)?;
            let ty = codec_type(model, &codec);
            let ty = if function == AggregateFunction::Sum {
                TypeRef::NonNull(Box::new(ty))
            } else {
                ty
            };
            Some((f.name.clone(), ty, Vec::new()))
        });
    let computed = resource
        .computed
        .iter()
        .filter(|f| f.behavior.select && !f.returns_set)
        .filter(|f| f.behavior.allows(&computed_behavior))
        .filter(|f| !matches!(f.return_codec.base(), Codec::List(_) | Codec::Composite(_)))
        .filter_map(|f| {
            let codec = function.result_codec(&f.return_codec)?;
            Some((
                f.field_name.clone(),
                codec_type(model, &codec),
                crate::types::computed_arguments(model, f),
            ))
        });
    columns.chain(computed).collect()
}

/// The `<Type><Function>Aggregates` object of one function, with one field per column it applies
/// to.
pub fn aggregate_object(
    model: &Model,
    resource: &ModelResource,
    function: AggregateFunction,
) -> Option<Object> {
    if !has_function(resource, function) {
        return None;
    }
    let columns = function_columns(model, function, resource);
    if columns.is_empty() {
        return None;
    }
    let name = aggregate_type_name(resource, function);
    Some(
        columns
            .into_iter()
            .fold(Object::new(&name), |object, (field, ty, arguments)| {
                let field =
                    crate::types::projected(&name, &field, ty, crate::types::EnumShape::None);
                object.field(arguments.into_iter().fold(field, |f, a| f.argument(a)))
            }),
    )
}

/// The name of a function's `<Type>…Aggregates` object, e.g. `UserDistinctCountAggregates`.
pub fn aggregate_type_name(resource: &ModelResource, function: AggregateFunction) -> String {
    format!(
        "{}{}Aggregates",
        resource.type_name,
        pascal_case(function.graphql_name())
    )
}

/// The `<Type>GroupBy` values: each column the table can be ordered by (an indexed one, unless
/// indexes are ignored or `@behavior` says otherwise) except those unique on their own, plus
/// `…_TRUNCATED_TO_HOUR` and `…_TRUNCATED_TO_DAY` for timestamps. None when the table can't be
/// ordered or `-groupedAggregates` turns grouping off.
pub fn group_values(resource: &ModelResource) -> Vec<(String, GroupKey)> {
    if !has_aggregates(resource)
        || !resource.behavior.allows("order")
        || !resource.behavior.allows("resource:groupedAggregates")
    {
        return Vec::new();
    }
    let mut values = Vec::new();
    for field in resource.fields.iter().filter(|f| groupable(f)) {
        let unique = resource
            .unique_keys
            .iter()
            .any(|k| k.columns.len() == 1 && k.columns[0] == field.column);
        if unique {
            continue;
        }
        let base = constant_case(&field.name);
        values.push((
            base.clone(),
            GroupKey {
                column: field.column.clone(),
                truncate: None,
            },
        ));
        if field.codec == Codec::Scalar(Scalar::Datetime) {
            for unit in ["hour", "day"] {
                values.push((
                    format!("{base}_TRUNCATED_TO_{}", unit.to_uppercase()),
                    GroupKey {
                        column: field.column.clone(),
                        truncate: Some(unit.to_owned()),
                    },
                ));
            }
        }
    }
    values
}

/// The `<Type>GroupBy` enum, or `None` when no column can be grouped by.
pub fn group_enum(resource: &ModelResource) -> Option<Enum> {
    let values = group_values(resource);
    if values.is_empty() {
        return None;
    }
    Some(values.into_iter().fold(
        Enum::new(format!("{}GroupBy", resource.type_name)),
        |e, (value, _)| e.item(EnumItem::new(value)),
    ))
}

/// The `having` comparison for values of `codec`: its input type, the GraphQL type of its operands
/// and the SQL type they are cast to. Other types have no comparison, so `having` leaves them out.
fn having_filter(codec: &Codec) -> Option<(&'static str, &'static str, &'static str)> {
    let Codec::Scalar(scalar) = codec else {
        return None;
    };
    Some(match scalar {
        Scalar::Int => ("HavingIntFilter", "Int", "int"),
        Scalar::BigInt => ("HavingBigintFilter", "BigInt", "bigint"),
        Scalar::Float => ("HavingFloatFilter", "Float", "float8"),
        Scalar::BigFloat => ("HavingBigfloatFilter", "BigFloat", "numeric"),
        Scalar::Datetime | Scalar::Date => ("HavingDatetimeFilter", "Datetime", "timestamptz"),
        _ => return None,
    })
}

const HAVING_OPERATORS: [(&str, Op); 6] = [
    ("equalTo", Op::Equal),
    ("notEqualTo", Op::NotEqual),
    ("greaterThan", Op::GreaterThan),
    ("greaterThanOrEqualTo", Op::GreaterThanOrEqual),
    ("lessThan", Op::LessThan),
    ("lessThanOrEqualTo", Op::LessThanOrEqual),
];

/// The comparison inputs `having_inputs` reported as used, such as `HavingIntFilter`.
pub fn having_filter_inputs(used: &BTreeSet<&'static str>) -> Vec<InputObject> {
    [
        Scalar::Int,
        Scalar::BigInt,
        Scalar::Float,
        Scalar::BigFloat,
        Scalar::Datetime,
    ]
    .into_iter()
    .filter_map(|scalar| having_filter(&Codec::Scalar(scalar)))
    .filter(|(name, _, _)| used.contains(name))
    .map(|(name, operand, _)| {
        HAVING_OPERATORS
            .into_iter()
            .fold(InputObject::new(name), |input, (op, _)| {
                input.field(InputValue::new(op, TypeRef::named(operand)))
            })
    })
    .collect()
}

/// The computed columns `having` can compare, with their comparison input: those returning a
/// scalar that has one and that `-havingBy` leaves in. As in PostGraphile, only computed columns
/// with arguments after the row are offered, since the input of a column without any would be
/// empty.
fn having_computed(
    resource: &ModelResource,
) -> impl Iterator<Item = (&ModelFunction, &'static str)> {
    resource
        .computed
        .iter()
        .filter(|f| f.args.len() > 1 && !f.returns_set)
        .filter(|f| f.behavior.allows("resource:havingBy"))
        .filter_map(|f| having_filter(&f.return_codec).map(|(filter, _, _)| (f, filter)))
}

/// The name of a `having` input of one computed column for one function, e.g.
/// `ItemHavingSumItemScaledInput`, or its arguments' input when `suffix` is `ArgsInput`.
fn having_computed_name(
    resource: &ModelResource,
    function: AggregateFunction,
    computed: &ModelFunction,
    suffix: &str,
) -> String {
    format!(
        "{}Having{}{}{suffix}",
        resource.type_name,
        pascal_case(function.graphql_name()),
        pascal_case(&computed.name)
    )
}

/// The `<Type>HavingInput` input, with `AND` and `OR`, and one `<Type>Having<Function>Input` per
/// function, e.g. `average: { points: { greaterThan: 2 } }`. Every comparable column is offered for
/// every function, and compared with values of its own type. A computed column with arguments is
/// offered for the functions that apply to it, as `{ args: {…}, filter: {…} }`. The comparison
/// inputs used are added to `used`. None when [`has_having`] is false.
pub fn having_inputs(
    model: &Model,
    resource: &ModelResource,
    used: &mut BTreeSet<&'static str>,
) -> Vec<InputObject> {
    if !has_having(resource) {
        return Vec::new();
    }
    let root_name = format!("{}HavingInput", resource.type_name);
    let list = TypeRef::List(Box::new(TypeRef::named_nn(&root_name)));
    let mut root = InputObject::new(&root_name)
        .field(InputValue::new("AND", list.clone()))
        .field(InputValue::new("OR", list));
    let columns: Vec<(&str, &'static str)> = resource
        .fields
        .iter()
        .filter(|f| aggregatable(f) && f.behavior.allows("attribute:havingBy"))
        .filter_map(|f| having_filter(&f.codec).map(|(filter, _, _)| (f.name.as_str(), filter)))
        .collect();
    let computed: Vec<(&ModelFunction, &'static str)> = having_computed(resource).collect();
    let mut nested = Vec::new();
    for function in COLUMN_AGGREGATES.into_iter().filter(|function| {
        resource.behavior.allows(&format!(
            "{}:resource:groupedAggregates:having",
            function.graphql_name()
        ))
    }) {
        let suitable: Vec<_> = computed
            .iter()
            .filter(|(f, _)| function.result_codec(&f.return_codec).is_some())
            .collect();
        if columns.is_empty() && suitable.is_empty() {
            continue;
        }
        let name = format!(
            "{}Having{}Input",
            resource.type_name,
            pascal_case(function.graphql_name())
        );
        let mut input = InputObject::new(&name);
        for (field, filter) in &columns {
            used.insert(filter);
            input = input.field(InputValue::new(*field, TypeRef::named(*filter)));
        }
        for (computed, filter) in suitable {
            used.insert(filter);
            let input_name = having_computed_name(resource, function, computed, "Input");
            let args_name = having_computed_name(resource, function, computed, "ArgsInput");
            let args = crate::types::computed_arguments(model, computed)
                .into_iter()
                .fold(InputObject::new(&args_name), InputObject::field);
            let args_type = if computed.args.iter().skip(1).any(|a| !a.has_default) {
                TypeRef::named_nn(&args_name)
            } else {
                TypeRef::named(&args_name)
            };
            nested.push(args);
            nested.push(
                InputObject::new(&input_name)
                    .field(InputValue::new("args", args_type))
                    .field(InputValue::new("filter", TypeRef::named_nn(*filter))),
            );
            input = input.field(InputValue::new(
                &computed.field_name,
                TypeRef::named(input_name),
            ));
        }
        root = root.field(InputValue::new(
            function.graphql_name(),
            TypeRef::named(name),
        ));
        nested.push(input);
    }
    nested.insert(0, root);
    nested
}

/// Turns the arguments of a `groupedAggregates` field into a planner [`Grouping`].
pub fn grouping_arguments(
    model: &Model,
    resource: &ModelResource,
    raw: &Map<String, Value>,
) -> Result<Grouping, String> {
    let values = group_values(resource);
    let keys = match raw.get("groupBy") {
        None | Some(Value::Null) => Vec::new(),
        Some(value) => crate::selection::list_items(value)
            .iter()
            .map(|item| {
                let name = item
                    .as_str()
                    .ok_or_else(|| "`groupBy` expects enum values".to_owned())?;
                values
                    .iter()
                    .find(|(value, _)| value == name)
                    .map(|(_, key)| key.clone())
                    .ok_or_else(|| format!("unknown groupBy value `{name}`"))
            })
            .collect::<Result<Vec<_>, String>>()?,
    };
    let having = match raw.get("having") {
        Some(Value::Object(map)) => parse_having(model, resource, map)?,
        _ => Vec::new(),
    };
    Ok(Grouping { keys, having })
}

/// The conditions of a `<Type>HavingInput` object, which all hold. `AND` adds conditions that
/// all hold and `OR` conditions of which one holds.
fn parse_having(
    model: &Model,
    resource: &ModelResource,
    map: &Map<String, Value>,
) -> Result<Vec<Having>, String> {
    let mut conditions = Vec::new();
    for (key, value) in map {
        if value.is_null() {
            continue;
        }
        if key == "AND" || key == "OR" {
            let parts = crate::selection::list_items(value)
                .iter()
                .map(|item| match item {
                    Value::Object(map) => parse_having(model, resource, map).map(Having::All),
                    _ => Err(format!("`{key}` in `having` expects objects")),
                })
                .collect::<Result<Vec<_>, String>>()?;
            conditions.push(if key == "AND" {
                Having::All(parts)
            } else {
                Having::Any(parts)
            });
            continue;
        }
        let function = COLUMN_AGGREGATES
            .into_iter()
            .find(|function| function.graphql_name() == key)
            .ok_or_else(|| format!("unknown having `{key}`"))?;
        let Value::Object(columns) = value else {
            return Err(format!("`{key}` in `having` expects an object"));
        };
        for (name, operand) in columns {
            let (args, operand, codec) = match resource.fields.iter().find(|f| f.name == *name) {
                Some(field) => (Vec::new(), operand, &field.codec),
                None => {
                    let computed = having_computed(resource)
                        .map(|(f, _)| f)
                        .find(|f| f.field_name == *name)
                        .ok_or_else(|| format!("unknown having field `{name}`"))?;
                    let Value::Object(input) = operand else {
                        return Err(format!("`{name}` in `having` expects an object"));
                    };
                    let args = match input.get("args") {
                        Some(Value::Object(args)) => {
                            crate::selection::call_args(model, computed, args)
                                .map_err(|e| e.message)?
                        }
                        // Without `args`, the function is called with the row alone.
                        _ => Vec::new(),
                    };
                    let filter = input.get("filter").unwrap_or(&Value::Null);
                    (args, filter, &computed.return_codec)
                }
            };
            let (_, _, value_type) =
                having_filter(codec).ok_or_else(|| format!("unknown having field `{name}`"))?;
            for (op, value) in comparisons(operand)? {
                conditions.push(Having::Compare {
                    function,
                    column: name.clone(),
                    args: args.clone(),
                    op,
                    value,
                    value_type: value_type.to_owned(),
                });
            }
        }
    }
    Ok(conditions)
}

/// The `(operator, value)` pairs of one comparison input. Null operands are ignored.
fn comparisons(value: &Value) -> Result<Vec<(Op, String)>, String> {
    let Value::Object(map) = value else {
        return if value.is_null() {
            Ok(Vec::new())
        } else {
            Err("a `having` comparison expects an object".to_owned())
        };
    };
    let mut pairs = Vec::new();
    for (name, operand) in map {
        let op = HAVING_OPERATORS
            .into_iter()
            .find(|(op, _)| op == name)
            .map(|(_, op)| op)
            .ok_or_else(|| format!("unknown having operator `{name}`"))?;
        let text = match operand {
            Value::Null => continue,
            Value::Number(n) => n.to_string(),
            Value::String(s) => s.clone(),
            other => return Err(format!("expected a number in `having`, got {other}")),
        };
        pairs.push((op, text));
    }
    Ok(pairs)
}
