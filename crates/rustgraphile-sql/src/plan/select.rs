//! The JSON value of each selected field: columns, computed columns, relations and unions.

use super::*;

/// The longest identifier PostgreSQL keeps whole (`NAMEDATALEN - 1`).
const MAX_IDENTIFIER_BYTES: usize = 63;

impl Planner<'_> {
    /// `schema.function(args)` with each argument bound as a parameter and cast to its type.
    pub(super) fn invocation(&mut self, call: &FunctionCall) -> Result<String, PlanError> {
        self.call_sql(call.schema, call.name, None, &call.args)
    }

    /// `schema.function(row, args)`: `row`, when given, is passed first as an SQL expression (a
    /// computed column's row), then each argument is bound as a parameter and cast to its type.
    pub(super) fn call_sql(
        &mut self,
        schema: &str,
        name: &str,
        row: Option<&str>,
        args: &[CallArg],
    ) -> Result<String, PlanError> {
        let omitted = args.iter().any(|arg| arg.value.is_none());
        let named = args.iter().all(|arg| arg.name.is_some());
        let mut arguments: Vec<String> = row.map(str::to_owned).into_iter().collect();
        for (position, arg) in args.iter().enumerate() {
            let Some(value) = &arg.value else {
                // Leaving out an argument is only expressible with named notation, or when
                // every argument after it is left out too (positional calls take a prefix).
                if !named && args[position..].iter().any(|later| later.value.is_some()) {
                    return Err(PlanError::Unsupported(format!(
                        "`{name}` cannot leave out an unnamed argument before a supplied one"
                    )));
                }
                continue;
            };
            let bound = format!("{}::text::{}", self.param(value.clone()), arg.sql_type);
            arguments.push(match (&arg.name, omitted && named) {
                (Some(name), true) => format!("{} => {bound}", quote(name)),
                _ => bound,
            });
        }
        Ok(format!(
            "{}.{}({})",
            quote(schema),
            quote(name),
            arguments.join(", ")
        ))
    }

    pub(super) fn param(&mut self, value: Param) -> String {
        self.params.push(value);
        format!("${}", self.params.len())
    }

    /// Writes the JSON object of one row of `resource`.
    pub(super) fn object(
        &mut self,
        resource: &ModelResource,
        alias: &str,
        selection: &[Selection],
        out: &mut String,
    ) -> Result<(), PlanError> {
        let typename = resource.polymorphic.as_ref().map(|polymorphic| {
            if polymorphic.mode == PolymorphicMode::Union {
                return format!("{alias}.{}", quote("__typename"));
            }
            let mut case = format!("CASE {alias}.{}", quote(&polymorphic.type_column));
            for ty in &polymorphic.types {
                case.push_str(&format!(" WHEN {} THEN {}", lit(&ty.value), lit(&ty.name)));
            }
            case.push_str(" END");
            case
        });
        self.json_object(resource, alias, selection, typename, out)
    }

    /// A JSON object of the selected fields, preceded by a `__typename` value when given.
    ///
    /// The object is a row of columns named by the keys: PostgreSQL turns a row into JSON faster
    /// than it builds an object from key/value arguments, whose types it looks up on every call.
    /// An object with a key longer than an identifier, which PostgreSQL would truncate, is built
    /// with `json_build_object`.
    pub(super) fn json_object(
        &mut self,
        resource: &ModelResource,
        alias: &str,
        selection: &[Selection],
        typename: Option<String>,
        out: &mut String,
    ) -> Result<(), PlanError> {
        let fields = selection.iter().filter(|sel| sel.field != "__typename");
        let as_row = fields
            .clone()
            .all(|sel| sel.response_key.len() <= MAX_IDENTIFIER_BYTES);
        let mut first = true;
        if as_row {
            out.push_str("row_to_json((SELECT \"__o\" FROM (SELECT ");
            if let Some(typename) = typename {
                out.push_str(&typename);
                out.push_str(" AS \"__typename\"");
                first = false;
            }
            for sel in fields {
                if !first {
                    out.push_str(", ");
                }
                first = false;
                self.field_value(resource, alias, sel, out)?;
                out.push_str(" AS ");
                out.push_str(&quote(&sel.response_key));
            }
            out.push_str(") AS \"__o\"))");
        } else {
            out.push_str("json_build_object(");
            if let Some(typename) = typename {
                out.push_str(&lit("__typename"));
                out.push_str(", ");
                out.push_str(&typename);
                first = false;
            }
            for sel in fields {
                if !first {
                    out.push_str(", ");
                }
                first = false;
                out.push_str(&lit(&sel.response_key));
                out.push_str(", ");
                self.field_value(resource, alias, sel, out)?;
            }
            out.push(')');
        }
        Ok(())
    }

    /// The row a computed function receives: the base row looked up by primary key, or the row at
    /// `alias` cast to the table type. Rows from paginated subqueries carry extra columns and do
    /// not cast to the table type, which is why the primary-key lookup exists.
    pub(super) fn computed_row(&mut self, resource: &ModelResource, alias: &str) -> String {
        let primary_key = resource
            .unique_keys
            .iter()
            .find(|k| k.is_primary)
            .map(|k| k.columns.clone());
        match primary_key {
            Some(columns) => {
                let base = self.alias();
                let condition: Vec<String> = columns
                    .iter()
                    .map(|c| format!("{base}.{} = {alias}.{}", quote(c), quote(c)))
                    .collect();
                format!(
                    "(SELECT {base} FROM {} AS {base} WHERE {})",
                    table_ref(resource),
                    condition.join(" AND ")
                )
            }
            None => format!("({alias})::{}", table_ref(resource)),
        }
    }

    /// A union reference. Each `@refVia` path becomes a correlated subquery that builds the member
    /// object with its type name, and `COALESCE` keeps the first path that matches.
    pub(super) fn union_value(
        &mut self,
        union_ref: &UnionRef,
        alias: &str,
        sel: &Selection,
    ) -> Result<String, PlanError> {
        let mut paths = Vec::new();
        for via in &union_ref.via {
            let target = find(self.model, &via.target_schema, &via.target_table)?;
            self.next_alias += 1;
            let row = format!("un{}", self.next_alias);
            let selection: Vec<Selection> = sel
                .children
                .iter()
                .filter(|child| has_field(target, &child.field))
                .cloned()
                .collect();
            let typename = lit(&target.type_name);
            let mut object = String::new();
            self.json_object(target, &row, &selection, Some(typename), &mut object)?;
            let matches: Vec<String> = via
                .target_columns
                .iter()
                .zip(&via.local_columns)
                .map(|(target_column, local)| {
                    format!("{row}.{} = {alias}.{}", quote(target_column), quote(local))
                })
                .collect();
            paths.push(format!(
                "(SELECT {object} FROM {} AS {row} WHERE {})",
                read_ref(target),
                matches.join(" AND ")
            ));
        }
        Ok(match paths.len() {
            0 => "NULL".to_owned(),
            1 => paths.remove(0),
            _ => format!("COALESCE({})", paths.join(", ")),
        })
    }

    /// A field from a relational type's table: a `CASE` over the discriminator that reads the
    /// referenced row, matched on the interface's primary key, for each type that has the field.
    pub(super) fn relational_value(
        &mut self,
        resource: &ModelResource,
        alias: &str,
        field: &str,
    ) -> Result<Option<String>, PlanError> {
        let Some(polymorphic) = resource
            .polymorphic
            .as_ref()
            .filter(|p| p.mode == PolymorphicMode::Relational)
        else {
            return Ok(None);
        };
        let Some(key) = resource
            .unique_keys
            .iter()
            .find(|k| k.is_primary)
            .map(|k| k.columns.clone())
        else {
            return Ok(None);
        };
        let mut arms = String::new();
        for ty in &polymorphic.types {
            let Some(table) = &ty.references else {
                continue;
            };
            let target = find(self.model, &resource.schema, table)?;
            let Some(column) = target.fields.iter().find(|f| f.name == field) else {
                continue;
            };
            self.next_alias += 1;
            let row = format!("rel{}", self.next_alias);
            let matches: Vec<String> = key
                .iter()
                .map(|c| format!("{row}.{} = {alias}.{}", quote(c), quote(c)))
                .collect();
            arms.push_str(&format!(
                " WHEN {} THEN (SELECT {} FROM {} AS {row} WHERE {})",
                lit(&ty.value),
                column_expr(&row, column),
                table_ref(target),
                matches.join(" AND ")
            ));
        }
        if arms.is_empty() {
            return Ok(None);
        }
        Ok(Some(format!(
            "CASE {alias}.{}{arms} END",
            quote(&polymorphic.type_column)
        )))
    }

    /// A computed column: the function receives the row at `alias`, cast to the table's row type
    /// (rows from paginated subqueries are anonymous records). A row result becomes an object
    /// selected like any other, and a set becomes a JSON array.
    pub(super) fn computed_value(
        &mut self,
        resource: &ModelResource,
        function: &ModelFunction,
        alias: &str,
        sel: &Selection,
        out: &mut String,
    ) -> Result<(), PlanError> {
        // A set of table rows is a connection over the function's result, so it pages and counts
        // like a root connection. The function reads the row from the outer query.
        let target = match &function.return_codec {
            Codec::Composite(name) if function.returns_set => {
                self.model.resource(&function.schema, name)
            }
            _ => None,
        };
        if let Some(target) = target {
            let row = self.computed_row(resource, alias);
            let source = self.call_sql(&function.schema, &function.name, Some(&row), &sel.call)?;
            let args = sel.args.clone().unwrap_or_default();
            // `WITH ORDINALITY` keeps the function's own row order, which is the default order.
            let scope = Scope {
                resource: target,
                correlation: None,
                page: args.page,
                filter: args.filter,
                order: Vec::new(),
                through: None,
                also: None,
                source: Some(format!("{source} WITH ORDINALITY")),
                keeps_order: true,
            };
            return self.connection(&scope, &sel.children, out);
        }
        // The row the function receives. With a primary key, it is looked up from the base table,
        // because rows from paginated subqueries carry extra columns and do not cast to the table
        // type. Without one, the row at `alias` is cast.
        let primary_key = resource
            .unique_keys
            .iter()
            .find(|k| k.is_primary)
            .map(|k| k.columns.clone());
        let base = self.alias();
        let (row, scope) = match primary_key {
            Some(columns) => {
                let condition: Vec<String> = columns
                    .iter()
                    .map(|c| format!("{base}.{} = {alias}.{}", quote(c), quote(c)))
                    .collect();
                (
                    base.clone(),
                    Some(format!(
                        "FROM {} AS {base} WHERE {}",
                        table_ref(resource),
                        condition.join(" AND ")
                    )),
                )
            }
            None => (format!("({alias})::{}", table_ref(resource)), None),
        };
        let call = self.call_sql(&function.schema, &function.name, Some(&row), &sel.call)?;
        let target = match &function.return_codec {
            Codec::Composite(name) => self.model.resource(&function.schema, name),
            _ => None,
        };
        let child = self.alias();
        let value = match target {
            Some(target) => {
                let mut object = String::new();
                self.object(target, &child, &sel.children, &mut object)?;
                if function.returns_set {
                    format!(
                        "coalesce((SELECT json_agg({object} ORDER BY {child}.\"ordinality\") FROM {call} WITH ORDINALITY AS {child}), '[]'::json)"
                    )
                } else {
                    format!("(SELECT {object} FROM {call} AS {child} LIMIT 1)")
                }
            }
            None if function.returns_set => {
                let item = if text_output(&function.return_codec) {
                    format!("({child})::text")
                } else {
                    child.clone()
                };
                format!("coalesce((SELECT json_agg({item}) FROM {call} AS {child}), '[]'::json)")
            }
            None if text_output(&function.return_codec) => format!("({call})::text"),
            None => call,
        };
        match scope {
            Some(scope) => out.push_str(&format!("(SELECT {value} {scope})")),
            None => out.push_str(&value),
        }
        Ok(())
    }

    /// The object a plugin field's resolver reads: its columns, keyed by their SQL names.
    fn plugin_row(
        &mut self,
        resource: &ModelResource,
        field: &PluginField,
        alias: &str,
        out: &mut String,
    ) -> Result<(), PlanError> {
        if field.columns.is_empty() {
            out.push_str("'{}'::json");
            return Ok(());
        }
        let columns = field
            .columns
            .iter()
            .map(|column| {
                let source = resource
                    .fields
                    .iter()
                    .find(|f| &f.column == column)
                    .ok_or_else(|| PlanError::UnknownField {
                        table: resource.table.clone(),
                        field: column.clone(),
                    })?;
                Ok(Selection {
                    response_key: column.clone(),
                    field: source.name.clone(),
                    children: Vec::new(),
                    args: None,
                    call: Vec::new(),
                })
            })
            .collect::<Result<Vec<_>, PlanError>>()?;
        self.json_object(resource, alias, &columns, None, out)
    }

    pub(super) fn field_value(
        &mut self,
        resource: &ModelResource,
        alias: &str,
        sel: &Selection,
        out: &mut String,
    ) -> Result<(), PlanError> {
        if sel.field == "id" {
            out.push_str(&row_node_id(self.model, resource, alias));
            return Ok(());
        }
        if let Some(field) = resource.fields.iter().find(|f| f.name == sel.field) {
            out.push_str(&column_expr(alias, field));
            return Ok(());
        }
        if let Some(field) = resource.plugin_fields.iter().find(|f| f.name == sel.field) {
            return self.plugin_row(resource, field, alias, out);
        }
        if let Some(function) = resource.computed.iter().find(|f| f.field_name == sel.field) {
            return self.computed_value(resource, function, alias, sel, out);
        }
        if let Some(expr) = self.relational_value(resource, alias, &sel.field)? {
            out.push_str(&expr);
            return Ok(());
        }
        if let Some(union_ref) = resource
            .union_refs
            .iter()
            .find(|u| u.field_name == sel.field)
        {
            let expr = self.union_value(union_ref, alias, sel)?;
            out.push_str(&expr);
            return Ok(());
        }
        let Some(relation) = resource
            .relations
            .iter()
            .find(|r| r.field_name == sel.field)
        else {
            return Err(PlanError::UnknownField {
                table: resource.table.clone(),
                field: sel.field.clone(),
            });
        };
        let target = find(self.model, &relation.target_schema, &relation.target_table)?;
        let pairs: Vec<(String, String)> = relation
            .local_columns
            .iter()
            .cloned()
            .zip(relation.target_columns.iter().cloned())
            .collect();

        match relation.kind {
            RelationKind::BackwardMany | RelationKind::ManyToMany => {
                let args = sel.args.clone().unwrap_or_default();
                let (correlation, through) = match &relation.through {
                    Some(through) => (
                        Vec::new(),
                        Some(Junction {
                            through: through.clone(),
                            owner: relation
                                .local_columns
                                .iter()
                                .cloned()
                                .zip(through.owner_columns.iter().cloned())
                                .collect(),
                            target: through
                                .target_columns
                                .iter()
                                .cloned()
                                .zip(relation.target_columns.iter().cloned())
                                .collect(),
                        }),
                    ),
                    None => (pairs, None),
                };
                let scope = Scope {
                    resource: target,
                    correlation: Some((alias.to_owned(), correlation)),
                    page: args.page,
                    filter: args.filter,
                    order: args.order,
                    through,
                    also: None,
                    source: None,
                    keeps_order: false,
                };
                self.connection(&scope, &sel.children, out)
            }
            RelationKind::Forward | RelationKind::BackwardOne => {
                let row_alias = self.alias();
                let mut object = String::new();
                self.object(target, &row_alias, &sel.children, &mut object)?;
                let join = correlate_sql(&row_alias, alias, &pairs);
                out.push_str(&format!(
                    "(SELECT {object} FROM {} AS {row_alias} WHERE {join} LIMIT 1)",
                    read_ref(target)
                ));
                Ok(())
            }
        }
    }

    /// A field of a many-to-many edge besides `cursor` and `node`, read from the join rows that link
    /// the parent to the edge's node (`node_alias`): the join rows' own connection when several can
    /// link them, and otherwise a column of the one join row.
    pub(super) fn junction_edge_field(
        &mut self,
        scope: &Scope<'_>,
        junction: &Junction,
        node_alias: &str,
        sel: &Selection,
    ) -> Result<String, PlanError> {
        let through = &junction.through;
        let resource = find(self.model, &through.schema, &through.table)?;
        let parent = scope
            .correlation
            .as_ref()
            .map(|(parent, _)| parent.clone())
            .unwrap_or_default();
        if through.allows_multiple_edges && sel.field == through.edge_rows_field {
            let args = sel.args.clone().unwrap_or_default();
            let rows = Scope {
                resource,
                correlation: Some((parent, junction.owner.clone())),
                page: args.page,
                filter: args.filter,
                order: args.order,
                through: None,
                also: Some((
                    node_alias.to_owned(),
                    junction
                        .target
                        .iter()
                        .map(|(column, node_column)| (node_column.clone(), column.clone()))
                        .collect(),
                )),
                source: None,
                keeps_order: false,
            };
            let mut out = String::new();
            self.connection(&rows, &sel.children, &mut out)?;
            return Ok(out);
        }
        let is_column = resource.fields.iter().any(|f| {
            f.name == sel.field
                && f.behavior.select
                && !through.owner_columns.contains(&f.column)
                && !through.target_columns.contains(&f.column)
        });
        if through.allows_multiple_edges || !is_column {
            return Err(PlanError::UnknownField {
                table: through.edge_name.clone(),
                field: sel.field.clone(),
            });
        }
        let join = self.alias();
        let column = Selection {
            response_key: sel.response_key.clone(),
            field: sel.field.clone(),
            children: Vec::new(),
            args: None,
            call: Vec::new(),
        };
        let mut object = String::new();
        self.object(resource, &join, std::slice::from_ref(&column), &mut object)?;
        Ok(format!(
            "(SELECT ({object}) -> {} FROM {} AS {join} WHERE {} LIMIT 1)",
            lit(&sel.response_key),
            read_ref(resource),
            junction_conditions(&join, &parent, node_alias, junction)
        ))
    }
}
