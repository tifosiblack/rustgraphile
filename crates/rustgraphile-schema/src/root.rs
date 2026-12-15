//! Root query fields reading one table: `all<Table>s` and the unique key lookups.

use crate::*;

pub(crate) fn all_rows_field(
    resource: &ModelResource,
    filters: Arc<filter::FilterSchema>,
    model: &Model,
    limits: Option<selection::PageLimits>,
) -> Field {
    let schema = resource.schema.clone();
    let table = resource.table.clone();
    let spec = resource.clone();
    let arguments = order::connection_arguments(model, resource, &filters);
    let field = Field::new(
        &resource.all_field_name,
        TypeRef::named(&resource.connection_name),
        move |ctx| {
            let (schema, table, spec, filters) =
                (schema.clone(), table.clone(), spec.clone(), filters.clone());
            FieldFuture::new(async move {
                let last: Option<i64> = optional_arg(&ctx, "last")?;
                let before: Option<String> = optional_arg(&ctx, "before")?;
                // `last` takes the end of the rows that `first` allows, so `first` gets no default then.
                let first: Option<i64> = match &limits {
                    Some(limits) if last.is_none() => selection::limited_first(&ctx, limits)?,
                    _ => optional_arg(&ctx, "first")?,
                };
                let input = ConnectionInput {
                    first,
                    after: optional_arg(&ctx, "after")?,
                    offset: optional_arg(&ctx, "offset")?,
                    filter: optional_arg(&ctx, "filter")?,
                    condition: optional_arg(&ctx, "condition")?,
                    order_by: list_arg(&ctx, "orderBy")?,
                    include_archived: optional_arg(&ctx, "includeArchived")?,
                    only: list_arg(&ctx, "only")?,
                    last,
                    before,
                };
                let model = model_of(&ctx)?;
                let db = database_of(&ctx)?;
                let args = selection::connection_args(model, &spec, &filters, input)?;
                if let Some(limits) = &limits
                    && last.is_some_and(|n| n > limits.max)
                {
                    return Err(gql(format!(
                        "Maximum of {} last records can be requested per page",
                        limits.max
                    )));
                }
                let selection = selection_of(&ctx, model, Shape::Connection(&spec))?;
                let query =
                    plan_connection_with(model, &schema, &table, &args, &selection).map_err(gql)?;
                let batch = ctx.data_opt::<batch::QueryBatch>();
                Ok(value_field(
                    batch::run(batch, db.as_ref(), query).await.map_err(gql)?,
                ))
            })
        },
    );
    let mut field = selection::page_arguments(limits.map(|l| l.max))
        .into_iter()
        .fold(field, Field::argument);
    field = selection::backward_arguments()
        .into_iter()
        .fold(field, Field::argument);
    if resource.archive.is_some() {
        field = field.argument(
            InputValue::new("includeArchived", TypeRef::named("IncludeArchivedOption"))
                .default_value(Value::Enum(Name::new("NO")))
                .description(
                    "Indicates whether archived items should be included in the results or not.",
                ),
        );
    }
    if let Some(only) = types::only_argument(resource) {
        field = field.argument(only);
    }
    arguments.into_iter().fold(field, Field::argument)
}

pub(crate) fn lookup_fields(model: &Model, resource: &ModelResource) -> Vec<Field> {
    resource
        .unique_keys
        .iter()
        .map(|key| {
            let schema = resource.schema.clone();
            let table = resource.table.clone();
            let columns = key.columns.clone();
            let arg_names = field_arg_names(resource, key);

            let mut field = Field::new(
                &key.lookup_field,
                TypeRef::named(&resource.type_name),
                move |ctx| {
                    let (schema, table) = (schema.clone(), table.clone());
                    let columns = columns.clone();
                    let arg_names = arg_names.clone();
                    FieldFuture::new(async move {
                        let values = arg_names
                            .iter()
                            .map(|name| param_arg(&ctx, name))
                            .collect::<Result<Vec<_>, _>>()?;
                        let model = model_of(&ctx)?;
                        let shape = match model.resource(&schema, &table) {
                            Some(resource) => Shape::Object(resource),
                            None => Shape::Unknown,
                        };
                        let selection = selection_of(&ctx, model, shape)?;
                        let query =
                            plan_by_key(model, &schema, &table, &columns, values, &selection)
                                .map_err(gql)?;
                        let db = database_of(&ctx)?;
                        let batch = ctx.data_opt::<batch::QueryBatch>();
                        Ok(value_field(
                            batch::run(batch, db.as_ref(), query).await.map_err(gql)?,
                        ))
                    })
                },
            );
            let arg_types: Vec<TypeRef> = key
                .columns
                .iter()
                .map(|c| {
                    resource
                        .fields
                        .iter()
                        .find(|f| &f.column == c)
                        .map(|f| types::input_type(model, &f.codec))
                        .unwrap_or_else(|| TypeRef::named(TypeRef::STRING))
                })
                .collect();
            for (name, ty) in field_arg_names(resource, key).into_iter().zip(arg_types) {
                field = field.argument(InputValue::new(name, TypeRef::NonNull(Box::new(ty))));
            }
            field
        })
        .collect()
}

pub(crate) fn primary_key_columns(resource: &ModelResource) -> Vec<String> {
    resource
        .unique_keys
        .iter()
        .find(|k| k.is_primary)
        .map(|k| k.columns.clone())
        .unwrap_or_default()
}

pub(crate) fn field_name_for_column(resource: &ModelResource, column: &str) -> String {
    resource
        .fields
        .iter()
        .find(|f| f.column == column)
        .map(|f| f.name.clone())
        .unwrap_or_else(|| column.to_owned())
}

pub(crate) fn field_arg_names(resource: &ModelResource, key: &UniqueKey) -> Vec<String> {
    key.columns
        .iter()
        .map(|c| field_name_for_column(resource, c))
        .collect()
}
