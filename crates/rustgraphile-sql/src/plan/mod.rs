//! Plans one SQL statement per root field. The statement returns the whole
//! requested tree as JSON; nested relations are correlated subqueries.

use rustgraphile_model::{
    ArchiveKind, Codec, Model, ModelField, ModelFunction, ModelResource, PluginField, Polymorphic,
    PolymorphicMode, Relation, RelationKind, Scalar, Spatial, SpatialKind, Through, UnionRef,
    parse_spatial_type,
};

use crate::param::Param;

mod connection;
mod filter;
mod select;
mod sql;
mod types;
mod write;

use sql::*;
pub use types::*;
pub use write::*;

/// Plans a root connection such as `allUsers`.
pub fn plan_connection(
    model: &Model,
    schema: &str,
    table: &str,
    page: Page,
    selection: &[Selection],
) -> Result<Query, PlanError> {
    plan_connection_with(
        model,
        schema,
        table,
        &ConnectionArgs {
            page,
            ..ConnectionArgs::default()
        },
        selection,
    )
}

/// Plans a root connection with a filter and an order.
pub fn plan_connection_with(
    model: &Model,
    schema: &str,
    table: &str,
    args: &ConnectionArgs,
    selection: &[Selection],
) -> Result<Query, PlanError> {
    let resource = find(model, schema, table)?;
    let mut planner = Planner::new(model);
    planner.include_archived = args.include_archived;
    let mut expr = String::new();
    let scope = Scope {
        resource,
        correlation: None,
        page: args.page,
        filter: args.filter.clone(),
        order: args.order.clone(),
        through: None,
        also: None,
        source: None,
        keeps_order: false,
    };
    planner.connection(&scope, selection, &mut expr)?;
    let sql = format!("SELECT ({expr}) AS \"result\"");
    Ok(planner.finish(sql))
}

/// One call to a SQL function, as the schema exposes it.
#[derive(Debug, Clone)]
pub struct FunctionCall<'a> {
    pub schema: &'a str,
    pub name: &'a str,
    /// Argument values with their quoted SQL types, in declaration order.
    pub args: Vec<CallArg>,
    pub returns_set: bool,
    pub returns_void: bool,
    /// The `(schema, table)` the result rows belong to, when the function returns a table row.
    pub table: Option<(&'a str, &'a str)>,
    /// True when scalar results are sent as text, as columns of the type are (`bigint` and
    /// `numeric` exceed JSON numbers). See [`text_output`].
    pub text_result: bool,
}

/// Whether values of `codec` are sent as text: `bigint` and `numeric` would lose precision as JSON
/// numbers, and `inet`, `hstore` and types without a mapping are read as their text form.
pub fn text_output(codec: &Codec) -> bool {
    matches!(
        codec.base(),
        Codec::Scalar(Scalar::BigInt | Scalar::BigFloat | Scalar::Inet | Scalar::Hstore)
            | Codec::Unsupported(_)
    )
}

/// One argument of a function call. `value: None` leaves the argument out, so the SQL default
/// applies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallArg {
    /// The SQL parameter name, when the function declares one.
    pub name: Option<String>,
    /// The quoted SQL type, used to cast the bound text.
    pub sql_type: String,
    pub value: Option<Param>,
}

/// Plans a call to a SQL function. The result is the function's value as JSON: a scalar, an
/// object shaped by `selection`, or an array of either.
pub fn plan_function(
    model: &Model,
    call: &FunctionCall,
    selection: &[Selection],
) -> Result<Query, PlanError> {
    let mut planner = Planner::new(model);
    let invoke = planner.invocation(call)?;
    let alias = planner.alias();
    let sql = if call.returns_void {
        format!("SELECT to_json(true) AS \"result\" FROM (SELECT {invoke}) AS \"v\"")
    } else if let Some((schema, table)) = call.table {
        let resource = find(model, schema, table)?;
        let mut object = String::new();
        planner.object(resource, &alias, selection, &mut object)?;
        if call.returns_set {
            format!(
                "SELECT coalesce(json_agg({object}), '[]'::json) AS \"result\" FROM {invoke} AS {alias}"
            )
        } else {
            // A null record has a null value in every column, so a `NOT NULL` column tells a row from
            // the null record that a function returns when it finds nothing.
            let present = resource
                .fields
                .iter()
                .find(|f| !f.nullable)
                .map(|f| format!(" WHERE {alias}.{} IS NOT NULL", quote(&f.column)))
                .unwrap_or_default();
            format!(
                "SELECT (SELECT {object} FROM {invoke} AS {alias}{present} LIMIT 1) AS \"result\""
            )
        }
    } else if call.returns_set {
        let item = if call.text_result {
            format!("({alias})::text")
        } else {
            alias.clone()
        };
        format!(
            "SELECT coalesce(json_agg({item}), '[]'::json) AS \"result\" FROM {invoke} AS {alias}"
        )
    } else if call.text_result {
        format!("SELECT to_json(({invoke})::text) AS \"result\"")
    } else {
        format!("SELECT to_json({invoke}) AS \"result\"")
    };
    Ok(planner.finish(sql))
}

/// Plans a connection over a set-returning function, paged like a table: `fn(args)` is the source
/// of the rows and `(schema, table)` names their row type.
pub fn plan_function_connection(
    model: &Model,
    call: &FunctionCall,
    page: Page,
    filter: Option<Filter>,
    selection: &[Selection],
) -> Result<Query, PlanError> {
    let (schema, table) = call.table.ok_or_else(|| PlanError::UnknownResource {
        schema: call.schema.to_owned(),
        table: call.name.to_owned(),
    })?;
    let resource = find(model, schema, table)?;
    let mut planner = Planner::new(model);
    let source = planner.invocation(call)?;
    // `WITH ORDINALITY` keeps the function's own row order, as PostGraphile does.
    let scope = Scope {
        resource,
        correlation: None,
        page,
        filter,
        order: Vec::new(),
        through: None,
        also: None,
        source: Some(format!("{source} WITH ORDINALITY")),
        keeps_order: true,
    };
    let mut expr = String::new();
    planner.connection(&scope, selection, &mut expr)?;
    Ok(planner.finish(format!("SELECT ({expr}) AS \"result\"")))
}

/// Plans a single-row lookup such as `userById(id)`. Returns `NULL` when no row matches.
pub fn plan_by_key(
    model: &Model,
    schema: &str,
    table: &str,
    columns: &[String],
    values: Vec<Param>,
    selection: &[Selection],
) -> Result<Query, PlanError> {
    let resource = find(model, schema, table)?;
    let mut planner = Planner::new(model);
    let alias = planner.alias();
    let mut conditions = Vec::new();
    for (column, value) in columns.iter().zip(values) {
        let placeholder = planner.param(value);
        conditions.push(format!("{alias}.{} = {placeholder}", quote(column)));
    }
    let mut object = String::new();
    planner.object(resource, &alias, selection, &mut object)?;
    let condition = if conditions.is_empty() {
        "TRUE".to_owned()
    } else {
        conditions.join(" AND ")
    };
    let sql = format!(
        "SELECT (SELECT {object} FROM {} AS {alias} WHERE {condition} LIMIT 1) AS \"result\"",
        read_ref(resource)
    );
    Ok(planner.finish(sql))
}

/// Plans a read of the rows that `keys` names, in its order, as a list with null for a row that is not
/// found. `keys` is the text of a JSON array that holds the values of each primary key, in the order of
/// its columns. It is the first parameter of the query, so that one plan can serve other keys.
pub fn plan_rows(
    model: &Model,
    schema: &str,
    table: &str,
    keys: String,
    selection: &[Selection],
) -> Result<Query, PlanError> {
    let resource = find(model, schema, table)?;
    let key = resource
        .unique_keys
        .iter()
        .find(|key| key.is_primary)
        .ok_or_else(|| {
            PlanError::InvalidFilter(format!("`{schema}.{table}` has no primary key"))
        })?;
    let mut planner = Planner::new(model);
    let keys = planner.param(Param::Text(keys));
    let alias = planner.alias();
    let mut conditions = Vec::with_capacity(key.columns.len());
    for (index, column) in key.columns.iter().enumerate() {
        let field = resource
            .fields
            .iter()
            .find(|f| &f.column == column)
            .ok_or_else(|| PlanError::UnknownField {
                table: table.to_owned(),
                field: column.clone(),
            })?;
        conditions.push(format!(
            "{alias}.{} = (__key.value ->> {index})::{}",
            quote(column),
            field.pg_type
        ));
    }
    let mut object = String::new();
    planner.object(resource, &alias, selection, &mut object)?;
    let sql = format!(
        "SELECT json_agg((SELECT {object} FROM {} AS {alias} WHERE {}) ORDER BY __key.position) AS \"result\" \
         FROM json_array_elements({keys}::text::json) WITH ORDINALITY AS __key (value, position)",
        read_ref(resource),
        conditions.join(" AND ")
    );
    Ok(planner.finish(sql))
}

/// Plans whether the session's role could see any row that was deleted from `schema.table`: it may
/// read the primary key, and row-level security does not apply to it.
pub fn plan_deletion_visible(model: &Model, schema: &str, table: &str) -> Result<Query, PlanError> {
    let resource = find(model, schema, table)?;
    let columns: Vec<String> = resource
        .unique_keys
        .iter()
        .filter(|key| key.is_primary)
        .flat_map(|key| &key.columns)
        .map(|column| format!("has_column_privilege(t, {}, 'SELECT')", lit(column)))
        .collect();
    if columns.is_empty() {
        return Err(PlanError::InvalidFilter(format!(
            "`{schema}.{table}` has no primary key"
        )));
    }
    let sql = format!(
        "SELECT to_json(NOT row_security_active(t) AND {}) AS \"result\" FROM (SELECT {}::regclass::oid AS t) AS s",
        columns.join(" AND "),
        lit(&table_ref(resource))
    );
    Ok(Planner::new(model).finish(sql))
}

/// Plans `SELECT EXISTS` for the row of `schema.table` whose key columns hold `keys`. Each value is given
/// as text and cast to its column's type, so keys of any type work. Row-level security applies, so the
/// result says whether the session's role can see the row.
pub fn plan_row_visible(
    model: &Model,
    schema: &str,
    table: &str,
    keys: &[(String, String)],
) -> Result<Query, PlanError> {
    let resource = find(model, schema, table)?;
    if keys.is_empty() {
        return Err(PlanError::InvalidFilter(
            "a row visibility check needs its key".to_owned(),
        ));
    }
    let mut planner = Planner::new(model);
    let alias = planner.alias();
    let mut conditions = Vec::with_capacity(keys.len());
    for (column, value) in keys {
        let field = resource
            .fields
            .iter()
            .find(|f| &f.column == column)
            .ok_or_else(|| PlanError::UnknownField {
                table: table.to_owned(),
                field: column.clone(),
            })?;
        let placeholder = planner.param(Param::Text(value.clone()));
        conditions.push(format!(
            "{alias}.{} = {placeholder}::text::{}",
            quote(column),
            field.pg_type
        ));
    }
    let sql = format!(
        "SELECT to_json(EXISTS (SELECT 1 FROM {} AS {alias} WHERE {})) AS \"result\"",
        read_ref(resource),
        conditions.join(" AND ")
    );
    Ok(planner.finish(sql))
}

fn find<'m>(model: &'m Model, schema: &str, table: &str) -> Result<&'m ModelResource, PlanError> {
    model
        .resource(schema, table)
        .ok_or_else(|| PlanError::UnknownResource {
            schema: schema.to_owned(),
            table: table.to_owned(),
        })
}

/// The row set a connection reads from.
struct Scope<'m> {
    resource: &'m ModelResource,
    /// For relations: parent alias and `(parent column, child column)` pairs.
    correlation: Option<(String, Vec<(String, String)>)>,
    page: Page,
    /// Root connections only; relations are unfiltered and unsorted.
    filter: Option<Filter>,
    order: Vec<OrderKey>,
    /// For many-to-many relations: the join table the rows are reached through. The correlation
    /// then names the parent alias only.
    through: Option<Junction>,
    /// A second correlation the rows must also meet: alias and `(its column, row column)` pairs.
    /// The join rows of a many-to-many edge match both the parent and the edge's node.
    also: Option<(String, Vec<(String, String)>)>,
    /// Replaces the table as the row source, e.g. a set-returning function call.
    source: Option<String>,
    /// The source yields its rows in an order that is the default order (`WITH ORDINALITY`).
    keeps_order: bool,
}

/// The join table of a many-to-many connection.
struct Junction {
    through: Through,
    /// `(parent column, join table column)` pairs.
    owner: Vec<(String, String)>,
    /// `(join table column, row column)` pairs.
    target: Vec<(String, String)>,
}

/// The row source of a connection: its table, or the function call that produces the rows.
fn source_of(scope: &Scope<'_>, resource: &ModelResource) -> String {
    if let Some(source) = &scope.source {
        return source.clone();
    }
    read_ref(resource)
}

/// The relation a read selects a resource's rows from. That is its table, except for a union
/// interface, whose members are unioned, and a relational interface's type, whose table is joined
/// to the interface table for the columns it inherits.
fn read_ref(resource: &ModelResource) -> String {
    if let Some(polymorphic) = resource
        .polymorphic
        .as_ref()
        .filter(|p| p.mode == PolymorphicMode::Union)
    {
        return union_source(resource, polymorphic);
    }
    let Some(base) = &resource.relational_base else {
        return table_ref(resource);
    };
    let mut columns = vec!["__member.*".to_owned()];
    columns.extend(
        base.inherited
            .iter()
            .map(|column| format!("__base.{}", quote(column))),
    );
    let on: Vec<String> = base
        .key
        .iter()
        .map(|(member, interface)| {
            format!("__base.{} = __member.{}", quote(interface), quote(member))
        })
        .collect();
    format!(
        "(SELECT {} FROM {} AS __member JOIN {}.{} AS __base ON {})",
        columns.join(", "),
        table_ref(resource),
        quote(&resource.schema),
        quote(&base.table),
        on.join(" AND ")
    )
}

/// The members of a union interface as one relation. Each member selects every interface column
/// (NULL where it has none) and its type name in `__typename`.
fn union_source(resource: &ModelResource, polymorphic: &Polymorphic) -> String {
    let branches: Vec<String> = polymorphic
        .types
        .iter()
        .map(|ty| {
            let columns: Vec<String> = resource
                .fields
                .iter()
                .map(|field| {
                    if ty.columns.contains(&field.column) {
                        quote(&field.column)
                    } else {
                        format!(
                            "CAST(NULL AS {}) AS {}",
                            field.pg_type,
                            quote(&field.column)
                        )
                    }
                })
                .collect();
            format!(
                "SELECT {} AS \"__typename\", {} FROM {}.{}",
                lit(&ty.name),
                columns.join(", "),
                quote(&resource.schema),
                quote(ty.references.as_deref().unwrap_or_default())
            )
        })
        .collect();
    format!("({})", branches.join(" UNION ALL "))
}

struct Planner<'m> {
    model: &'m Model,
    params: Vec<Param>,
    next_alias: usize,
    include_archived: IncludeArchived,
}

impl<'m> Planner<'m> {
    fn new(model: &'m Model) -> Self {
        Planner {
            model,
            params: Vec::new(),
            next_alias: 0,
            include_archived: IncludeArchived::No,
        }
    }

    /// `WHERE` text that hides archived rows, or `None` when they are included or the table has
    /// no archive column.
    fn archive_condition(&self, resource: &ModelResource, alias: &str) -> Option<String> {
        let archive = resource.archive.as_ref()?;
        let column = format!("{alias}.{}", quote(&archive.column));
        let archived = match archive.kind {
            ArchiveKind::Flag => format!("{column} IS TRUE"),
            ArchiveKind::Timestamp => format!("{column} IS NOT NULL"),
        };
        match self.include_archived {
            IncludeArchived::No => Some(format!("NOT ({archived})")),
            IncludeArchived::Yes => None,
            IncludeArchived::Exclusively => Some(archived),
        }
    }

    fn finish(self, sql: String) -> Query {
        Query {
            sql,
            params: self.params,
        }
    }

    fn alias(&mut self) -> String {
        self.next_alias += 1;
        format!("t{}", self.next_alias)
    }
}
