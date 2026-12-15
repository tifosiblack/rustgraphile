//! `WHERE` conditions from filters.

use super::*;

impl Planner<'_> {
    pub(super) fn filter_sql(
        &mut self,
        resource: &ModelResource,
        filter: &Filter,
        alias: &str,
    ) -> Result<String, PlanError> {
        Ok(match filter {
            Filter::And(parts) if parts.is_empty() => "TRUE".to_owned(),
            Filter::Or(parts) if parts.is_empty() => "FALSE".to_owned(),
            Filter::And(parts) | Filter::Or(parts) => {
                let glue = if matches!(filter, Filter::And(_)) {
                    " AND "
                } else {
                    " OR "
                };
                let mut sqls = Vec::with_capacity(parts.len());
                for part in parts {
                    sqls.push(self.filter_sql(resource, part, alias)?);
                }
                format!("({})", sqls.join(glue))
            }
            Filter::Not(inner) => format!("NOT ({})", self.filter_sql(resource, inner, alias)?),
            Filter::Related {
                schema,
                table,
                pairs,
                quantifier,
                inner,
            } => {
                let related = find(self.model, schema, table)?;
                let child = self.alias();
                let condition = self.filter_sql(related, inner, &child)?;
                let from = format!("{} AS {child}", read_ref(related));
                let correlation = correlate_sql(&child, alias, pairs);
                match quantifier {
                    Quantifier::Any => {
                        format!(
                            "EXISTS (SELECT 1 FROM {from} WHERE {correlation} AND ({condition}))"
                        )
                    }
                    Quantifier::NoneOf => {
                        format!(
                            "NOT EXISTS (SELECT 1 FROM {from} WHERE {correlation} AND ({condition}))"
                        )
                    }
                    Quantifier::Every => format!(
                        "NOT EXISTS (SELECT 1 FROM {from} WHERE {correlation} AND NOT COALESCE(({condition}), FALSE))"
                    ),
                }
            }
            Filter::Aggregates {
                schema,
                table,
                pairs,
                inner,
                conditions,
            } => {
                let related = find(self.model, schema, table)?;
                let child = self.alias();
                let condition = self.filter_sql(related, inner, &child)?;
                let mut checks = Vec::with_capacity(conditions.len());
                for c in conditions {
                    let operand = self.filter_aggregate_operand(related, &c.field, &child)?;
                    let aggregate = c.function.sql(Some(&operand));
                    checks.push(format!(
                        "({})",
                        self.compare_sql(&aggregate, &c.field, &c.pg_type, c.op, &c.values)?
                    ));
                }
                let checks = if checks.is_empty() {
                    "TRUE".to_owned()
                } else {
                    checks.join(" AND ")
                };
                // `GROUP BY ()` yields one row even with no related rows, as in pg-aggregates.
                format!(
                    "(SELECT {checks} FROM {} AS {child} WHERE {} AND ({condition}) GROUP BY ())",
                    read_ref(related),
                    correlate_sql(&child, alias, pairs)
                )
            }
            Filter::Compare {
                column,
                pg_type,
                op,
                values,
            } => {
                let union_type = resource
                    .polymorphic
                    .as_ref()
                    .is_some_and(|p| p.mode == PolymorphicMode::Union && p.type_column == *column);
                if !union_type && !resource.fields.iter().any(|f| f.column == *column) {
                    return Err(PlanError::UnknownColumn {
                        table: resource.table.clone(),
                        column: column.clone(),
                    });
                }
                let column_sql = format!("{alias}.{}", quote(column));
                self.compare_sql(&column_sql, column, pg_type, *op, values)?
            }
            Filter::Computed {
                schema,
                function,
                pg_type,
                op,
                values,
            } => {
                let computed = resource
                    .computed
                    .iter()
                    .any(|f| &f.schema == schema && &f.name == function);
                if !computed {
                    return Err(PlanError::InvalidFilter(format!(
                        "`{function}` is not a computed column of `{}`",
                        resource.table
                    )));
                }
                let row = self.computed_row(resource, alias);
                let call = format!("{}.{}({row})", quote(schema), quote(function));
                self.compare_sql(&call, function, pg_type, *op, values)?
            }
        })
    }

    /// The value an aggregate filter reads for `field` on the row at `alias`: a column, or a
    /// computed column's call on the row. `json` columns are read as `jsonb`, which has equality.
    fn filter_aggregate_operand(
        &mut self,
        resource: &ModelResource,
        field: &str,
        alias: &str,
    ) -> Result<String, PlanError> {
        if let Some(f) = resource.fields.iter().find(|f| f.name == field) {
            let column = format!("{alias}.{}", quote(&f.column));
            return Ok(if f.pg_type == "json" {
                format!("{column}::jsonb")
            } else {
                column
            });
        }
        let function = resource
            .computed
            .iter()
            .find(|f| f.field_name == field)
            .ok_or_else(|| PlanError::UnknownField {
                table: resource.type_name.clone(),
                field: field.to_owned(),
            })?;
        let row = self.computed_row(resource, alias);
        Ok(format!(
            "{}.{}({row})",
            quote(&function.schema),
            quote(&function.name)
        ))
    }

    /// `column_sql op values`, where `column_sql` is a column or another expression and `column`
    /// names it in errors.
    pub(super) fn compare_sql(
        &mut self,
        column_sql: &str,
        column: &str,
        pg_type: &str,
        op: Op,
        values: &[Param],
    ) -> Result<String, PlanError> {
        let (op, fold) = match op.case_folded_base() {
            Some(base) => (base, pg_type != "citext"),
            None => (op, false),
        };
        let column_sql = column_sql.to_owned();
        let col = if fold {
            format!("lower({column_sql})")
        } else {
            column_sql
        };
        // Case-insensitive comparisons fold both sides. A `citext` column is already
        // case-insensitive, so it compares directly.
        let typed = |planner: &mut Self, value: &Param| {
            let value_sql = format!("{}::text::{pg_type}", planner.param(value.clone()));
            if fold {
                format!("lower({value_sql})")
            } else {
                value_sql
            }
        };
        let textual =
            |planner: &mut Self, value: &Param| format!("{}::text", planner.param(value.clone()));
        let single = |values: &[Param]| -> Result<Param, PlanError> {
            match values {
                [value] => Ok(value.clone()),
                _ => Err(PlanError::InvalidFilter(format!(
                    "`{column}` expects exactly one value"
                ))),
            }
        };

        Ok(match op {
            Op::IsNull => format!("{col} IS NULL"),
            Op::IsNotNull => format!("{col} IS NOT NULL"),
            Op::In | Op::NotIn if values.is_empty() => {
                if op == Op::In { "FALSE" } else { "TRUE" }.to_owned()
            }
            Op::In | Op::NotIn => {
                let list: Vec<String> = values.iter().map(|v| typed(self, v)).collect();
                let keyword = if op == Op::In { "IN" } else { "NOT IN" };
                format!("{col} {keyword} ({})", list.join(", "))
            }
            Op::Like | Op::NotLike | Op::ILike | Op::NotILike => {
                let pattern = textual(self, &single(values)?);
                let keyword = match op {
                    Op::Like => "LIKE",
                    Op::NotLike => "NOT LIKE",
                    Op::ILike => "ILIKE",
                    _ => "NOT ILIKE",
                };
                format!("{col}::text {keyword} {pattern}")
            }
            Op::TextSearch => {
                let query = textual(self, &single(values)?);
                format!("{col} @@ websearch_to_tsquery({query})")
            }
            Op::Spatial { name, operator } => {
                let spatial = parse_spatial_type(pg_type).ok_or_else(|| {
                    PlanError::InvalidFilter(format!("`{column}` is not a spatial column"))
                })?;
                let value = geojson_value(&spatial, &self.param(single(values)?));
                let prefix = schema_prefix(&spatial);
                if operator {
                    // Operators are qualified inside `OPERATOR(...)`, which needs a schema, so an
                    // unqualified type keeps the bare operator.
                    if prefix.is_empty() {
                        format!("{col} {name} {value}")
                    } else {
                        format!("{col} OPERATOR({prefix}{name}) {value}")
                    }
                } else {
                    format!("{prefix}{name}({col}, {value})")
                }
            }
            Op::Template(template) => {
                let value = if template.contains("{value}") {
                    typed(self, &single(values)?)
                } else {
                    String::new()
                };
                format!("({})", fill_template(template, &col, &value))
            }
            Op::HasAllKeys | Op::HasAnyKeys => {
                let keys = format!("{}::text::text[]", self.param(single(values)?));
                format!("{col} {} {keys}", op.infix_symbol().unwrap_or_default())
            }
            _ if op.infix_symbol().is_some() => {
                let value = typed(self, &single(values)?);
                format!("{col} {} {value}", op.infix_symbol().unwrap_or_default())
            }
            _ if op.any_symbol().is_some() => {
                let value = typed(self, &single(values)?);
                format!("{value} {} ANY({col})", op.any_symbol().unwrap_or_default())
            }
            _ => {
                let symbol = match op {
                    Op::Equal => "=",
                    Op::NotEqual => "<>",
                    Op::LessThan => "<",
                    Op::LessThanOrEqual => "<=",
                    Op::GreaterThan => ">",
                    Op::IsDistinctFrom => "IS DISTINCT FROM",
                    Op::IsNotDistinctFrom => "IS NOT DISTINCT FROM",
                    _ => ">=",
                };
                let value = typed(self, &single(values)?);
                format!("{col} {symbol} {value}")
            }
        })
    }
}

/// `template` with `{column}` and `{value}` replaced in one pass, so text that a replacement
/// brings in is never read as a placeholder.
fn fill_template(template: &str, column: &str, value: &str) -> String {
    let mut out = String::with_capacity(template.len() + column.len() + value.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        if let Some(after) = tail.strip_prefix("{column}") {
            out.push_str(column);
            rest = after;
        } else if let Some(after) = tail.strip_prefix("{value}") {
            out.push_str(value);
            rest = after;
        } else {
            out.push('{');
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::fill_template;

    #[test]
    fn templates_fill_every_placeholder_once() {
        assert_eq!(
            fill_template(
                "{column} % {value} = 0 OR {column} = {value}",
                "t.\"id\"",
                "$1"
            ),
            "t.\"id\" % $1 = 0 OR t.\"id\" = $1"
        );
        assert_eq!(
            fill_template("{column} ~ '{x}'", "t.\"{value}\"", "$1"),
            "t.\"{value}\" ~ '{x}'"
        );
    }
}
