//! SQL functions as root query and mutation fields.

use crate::*;

/// A SQL function as a root field. Stable and immutable functions are queries; volatile ones are
/// mutations. Arguments are GraphQL arguments in declaration order, and the result is the
/// function's value (see `return_type`).
pub(crate) fn function_field(
    model: &Model,
    function: &ModelFunction,
    limits: Option<selection::PageLimits>,
    filters: &Arc<filter::FilterSchema>,
) -> Field {
    let shared_filters = filters.clone();
    let spec = Arc::new(function.clone());
    let volatility = function.volatility;
    let table = match &function.return_codec {
        Codec::Composite(name) => model
            .resource(&function.schema, name)
            .map(|r| (r.schema.clone(), r.table.clone())),
        _ => None,
    };
    // Set-returning functions over a table row are paged like `allX` fields.
    let connection = function.returns_set && table.is_some();
    let target = table.as_ref().and_then(|(s, t)| model.resource(s, t));
    let filter_argument = target
        .filter(|_| connection)
        .and_then(|target| types::filter_argument(model, target, filters));
    let mut field = Field::new(
        &function.field_name,
        types::return_type(model, function, true),
        move |ctx| {
            let (spec, table, limits) = (spec.clone(), table.clone(), limits);
            let filters = shared_filters.clone();
            let volatility = volatility;
            FieldFuture::new(async move {
                let mut args = Vec::with_capacity(spec.args.len());
                for arg in &spec.args {
                    // An argument the caller left out keeps its SQL default.
                    let value = if arg.has_default && ctx.args.get(&arg.name).is_none() {
                        None
                    } else {
                        let value: Option<serde_json::Value> = optional_arg(&ctx, &arg.name)?;
                        let value = value.unwrap_or(serde_json::Value::Null);
                        let value = types::encode_input(model_of(&ctx)?, &arg.codec, &value);
                        Some(json_param(value).map_err(gql)?)
                    };
                    args.push(CallArg {
                        name: arg.sql_name.clone(),
                        sql_type: arg.pg_type.clone(),
                        value,
                    });
                }
                let call = FunctionCall {
                    schema: &spec.schema,
                    name: &spec.name,
                    args,
                    returns_set: spec.returns_set,
                    returns_void: spec.returns_void,
                    table: table.as_ref().map(|(s, t)| (s.as_str(), t.as_str())),
                    text_result: rustgraphile_sql::text_output(&spec.return_codec),
                };
                let model = model_of(&ctx)?;
                let shape = match table.as_ref().and_then(|(s, t)| model.resource(s, t)) {
                    Some(resource) if connection => Shape::Connection(resource),
                    Some(resource) => Shape::Object(resource),
                    None => Shape::Unknown,
                };
                let selection = selection_of(&ctx, model, shape)?;
                let query = if connection {
                    let last: Option<i64> = optional_arg(&ctx, "last")?;
                    let first: Option<i64> = match &limits {
                        Some(limits) if last.is_none() => selection::limited_first(&ctx, limits)?,
                        _ => optional_arg(&ctx, "first")?,
                    };
                    let after: Option<String> = optional_arg(&ctx, "after")?;
                    let skip: i64 = optional_arg(&ctx, "offset")?.unwrap_or(0);
                    if skip < 0 {
                        return Err(gql("`offset` must not be negative"));
                    }
                    if last.is_some_and(|n| n < 0) {
                        return Err(gql("`last` must not be negative"));
                    }
                    if let Some(limits) = &limits
                        && last.is_some_and(|n| n > limits.max)
                    {
                        return Err(gql(format!(
                            "Maximum of {} last records can be requested per page",
                            limits.max
                        )));
                    }
                    let before = match optional_arg::<String>(&ctx, "before")? {
                        Some(cursor) => Some(parse_cursor(&cursor)?),
                        None => None,
                    };
                    let offset = match after {
                        Some(cursor) => parse_cursor(&cursor)?.plus(1),
                        None => rustgraphile_sql::Position::Start(0),
                    };
                    let page = Page {
                        limit: first,
                        offset: offset.plus(skip),
                        last,
                        before,
                    };
                    let filter = match (
                        optional_arg::<serde_json::Value>(&ctx, "filter")?,
                        table.as_ref().and_then(|(s, t)| model.resource(s, t)),
                    ) {
                        (Some(value), Some(resource)) => {
                            filters.parse(model, resource, &value).map_err(gql)?
                        }
                        _ => None,
                    };
                    plan_function_connection(model, &call, page, filter, &selection).map_err(gql)?
                } else {
                    plan_function(model, &call, &selection).map_err(gql)?
                };
                let db = database_of(&ctx)?;
                // Volatile functions are mutations, which run one at a time and are not batched.
                let batch = match volatility {
                    Volatility::Volatile => None,
                    _ => ctx.data_opt::<batch::QueryBatch>(),
                };
                Ok(value_field(
                    batch::run(batch, db.as_ref(), query).await.map_err(gql)?,
                ))
            })
        },
    );
    for arg in &function.args {
        field = field.argument(InputValue::new(&arg.name, types::arg_type(model, arg)));
    }
    if connection {
        for argument in selection::page_arguments(limits.map(|l| l.max)) {
            field = field.argument(argument);
        }
        for argument in selection::backward_arguments() {
            field = field.argument(argument);
        }
        if let Some(argument) = filter_argument {
            field = field.argument(argument);
        }
    }
    if let Some(description) = &function.description {
        field = field.description(description);
    }
    field
}

/// A volatile function as a mutation, as PostGraphile v5 exposes it: `input` holds the arguments and
/// `clientMutationId`, and the payload holds `result` (omitted for void functions), `clientMutationId`
/// and `query`. The `result` selection is read from the payload's own selection.
pub(crate) fn function_mutation(
    model: &Model,
    function: &ModelFunction,
) -> (Field, InputObject, Object) {
    let base = rustgraphile_model::pascal_case(&function.field_name);
    let input_name = format!("{base}Input");
    let payload_name = format!("{base}Payload");
    let spec = Arc::new(function.clone());
    let table = match &function.return_codec {
        Codec::Composite(name) => model
            .resource(&function.schema, name)
            .map(|r| (r.schema.clone(), r.table.clone())),
        _ => None,
    };

    let mut input = InputObject::new(&input_name);
    for arg in &function.args {
        input = input.field(InputValue::new(&arg.name, types::arg_type(model, arg)));
    }
    input = input.field(InputValue::new(
        "clientMutationId",
        TypeRef::named(TypeRef::STRING),
    ));

    let mut payload = Object::new(&payload_name).field(
        types::plain_field("clientMutationId", TypeRef::named(TypeRef::STRING))
            .description(descriptions::CLIENT_MUTATION_ID_PAYLOAD),
    );
    if !function.returns_void {
        payload = payload.field(types::plain_field(
            "result",
            types::return_type(model, function, false),
        ));
    }
    payload = payload.field(mutations::query_field());
    let edge_resource = table
        .as_ref()
        .and_then(|(s, t)| model.resource(s, t))
        .filter(|_| !function.returns_set);
    if let Some(edge) = edge_resource.and_then(mutations::payload_edge_field) {
        payload = payload.field(edge);
    }

    let mut field = Field::new(
        &function.field_name,
        TypeRef::named(&payload_name),
        move |ctx| {
            let (spec, table) = (spec.clone(), table.clone());
            FieldFuture::new(async move {
                let input = match optional_arg::<serde_json::Value>(&ctx, "input")? {
                    Some(serde_json::Value::Object(map)) => map,
                    _ => serde_json::Map::new(),
                };
                let mut args = Vec::with_capacity(spec.args.len());
                for arg in &spec.args {
                    let raw = input.get(&arg.name).cloned();
                    let value = if arg.has_default && raw.is_none() {
                        None
                    } else {
                        let value = raw.unwrap_or(serde_json::Value::Null);
                        let value = types::encode_input(model_of(&ctx)?, &arg.codec, &value);
                        Some(json_param(value).map_err(gql)?)
                    };
                    args.push(CallArg {
                        name: arg.sql_name.clone(),
                        sql_type: arg.pg_type.clone(),
                        value,
                    });
                }
                let model = model_of(&ctx)?;
                let shape = match table.as_ref().and_then(|(s, t)| model.resource(s, t)) {
                    Some(resource) => Shape::Object(resource),
                    None => Shape::Unknown,
                };
                let mut selection = selection::result_selection(&ctx, model, shape, "result")?;
                // A payload's edge reads the returned row, as a table mutation's does.
                let edge = match &table {
                    Some((s, t)) if !spec.returns_set => {
                        mutations::EdgeRequest::of(&ctx, model, model.resource(s, t))?
                    }
                    _ => None,
                };
                if let Some(edge) = &edge {
                    let mut wrapper = vec![rustgraphile_sql::Selection {
                        response_key: "result".to_owned(),
                        field: "result".to_owned(),
                        children: std::mem::take(&mut selection),
                        args: None,
                        call: Vec::new(),
                    }];
                    edge.extend_selection(&ctx, model, &mut wrapper, "result")?;
                    selection = wrapper.pop().map(|s| s.children).unwrap_or_default();
                }
                let call = FunctionCall {
                    schema: &spec.schema,
                    name: &spec.name,
                    args,
                    returns_set: spec.returns_set,
                    returns_void: spec.returns_void,
                    table: table.as_ref().map(|(s, t)| (s.as_str(), t.as_str())),
                    text_result: rustgraphile_sql::text_output(&spec.return_codec),
                };
                let query = plan_function(model, &call, &selection).map_err(gql)?;
                let db = database_of(&ctx)?;
                // Volatile functions are mutations, which run one at a time and are not batched.
                let row = run_query(db.as_ref(), &query).await.map_err(gql)?;
                let mut out = serde_json::Map::new();
                out.insert(
                    "clientMutationId".to_owned(),
                    input
                        .get("clientMutationId")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null),
                );
                if !spec.returns_void {
                    out.insert("result".to_owned(), row.unwrap_or(serde_json::Value::Null));
                }
                if let Some(edge) = &edge {
                    edge.attach(db.as_ref(), &mut out, "result").await?;
                }
                let value = Value::from_json(serde_json::Value::Object(out)).unwrap_or(Value::Null);
                Ok(Some(FieldValue::value(value)))
            })
        },
    )
    .argument(InputValue::new(
        "input",
        TypeRef::NonNull(Box::new(TypeRef::named(&input_name))),
    ));
    if let Some(description) = &function.description {
        field = field.description(description);
    }
    (field, input, payload)
}

/// A function argument as a parameter. Null stays SQL NULL; scalars bind as text and are cast to
/// the argument's type in the planner.
pub(crate) fn json_param(value: serde_json::Value) -> Result<Param, String> {
    match value {
        serde_json::Value::Null => Ok(Param::Null),
        serde_json::Value::String(s) => Ok(Param::Text(s)),
        serde_json::Value::Number(n) => Ok(Param::Text(n.to_string())),
        serde_json::Value::Bool(b) => Ok(Param::Text(b.to_string())),
        other => Err(format!("function arguments must be scalars, got {other}")),
    }
}
