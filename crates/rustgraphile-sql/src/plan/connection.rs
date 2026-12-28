//! Connections: the page window, ordering, page info and aggregates.

use super::*;

impl Planner<'_> {
    /// The condition on the rows a connection, its count and its aggregates read: the rows its parent
    /// or function reaches, without archived rows at the root, that pass its filter.
    fn scope_where(&mut self, scope: &Scope<'_>, alias: &str) -> Result<String, PlanError> {
        let resource = scope.resource;
        // Archived rows are hidden from root connections only. Nested and computed connections
        // show every row their parent reaches.
        let archive = if scope.correlation.is_none() && scope.source.is_none() {
            self.archive_condition(resource, alias)
        } else {
            None
        };
        let filter = match &scope.filter {
            Some(filter) => Some(self.filter_sql(resource, filter, alias)?),
            None => None,
        };
        let base = combine_conditions(scope_condition(scope, alias), archive);
        Ok(combine_conditions(base, filter))
    }

    /// `aggregates` on a connection: `sum`, `distinctCount`, `min`, `max`, `average`, the standard
    /// deviations and the variances per column. It runs as its own subquery over every row the
    /// connection's filter and archive rules keep, so paging does not change it. `keys` is null:
    /// only groups have keys.
    pub(super) fn aggregates(
        &mut self,
        scope: &Scope<'_>,
        resource: &ModelResource,
        sel: &Selection,
    ) -> Result<String, PlanError> {
        let alias = self.alias();
        let conditions = self.scope_where(scope, &alias)?;
        let type_name = format!("{}Aggregates", resource.type_name);
        let mut pairs = Vec::new();
        for child in sel.children.iter().filter(|c| c.field != "__typename") {
            let value = match child.field.as_str() {
                "keys" => "NULL::json".to_owned(),
                name => {
                    let function = AggregateFunction::from_graphql(name)
                        .filter(|f| *f != AggregateFunction::Count)
                        .ok_or_else(|| PlanError::UnknownField {
                            table: type_name.clone(),
                            field: name.to_owned(),
                        })?;
                    self.aggregate_columns(scope, resource, &type_name, function, child, &alias)?
                }
            };
            pairs.push(format!("{}, {value}", lit(&child.response_key)));
        }
        Ok(format!(
            "(SELECT json_build_object({}) FROM {} AS {alias} WHERE {conditions})",
            pairs.join(", "),
            source_of(scope, resource),
        ))
    }

    /// `groupedAggregates` on a connection: one object per group of rows that share the `groupBy`
    /// values, with `keys` and the requested aggregates. `having` keeps only the groups that meet its
    /// conditions. Like `aggregates`, it runs over every row the connection's filter and archive rules
    /// keep, so paging does not change it.
    pub(super) fn grouped_aggregates(
        &mut self,
        scope: &Scope<'_>,
        resource: &ModelResource,
        sel: &Selection,
    ) -> Result<String, PlanError> {
        let grouping = sel
            .args
            .as_ref()
            .and_then(|args| args.grouping.clone())
            .unwrap_or_default();
        let alias = self.alias();
        let conditions = self.scope_where(scope, &alias)?;
        let type_name = format!("{}Aggregates", resource.type_name);

        let mut key_exprs = Vec::new();
        for key in &grouping.keys {
            check_field(resource, &key.column)?;
            let column = format!("{alias}.{}", quote(&key.column));
            key_exprs.push(match &key.truncate {
                Some(unit) => format!("date_trunc({}, {column})", lit(unit)),
                None => column,
            });
        }
        let key_count = key_exprs.len();
        let mut inner = key_exprs
            .iter()
            .enumerate()
            .map(|(i, expr)| format!("{expr} AS k{i}"))
            .collect::<Vec<_>>();
        let mut outer = Vec::new();
        for child in sel.children.iter().filter(|c| c.field != "__typename") {
            let index = inner.len() - key_count;
            match child.field.as_str() {
                "keys" => {
                    let keys: Vec<String> =
                        (0..key_count).map(|i| format!("g.k{i}::text")).collect();
                    outer.push(format!(
                        "{}, json_build_array({})",
                        lit(&child.response_key),
                        keys.join(", ")
                    ));
                }
                name => {
                    let function = AggregateFunction::from_graphql(name)
                        .filter(|f| *f != AggregateFunction::Count)
                        .ok_or_else(|| PlanError::UnknownField {
                            table: type_name.clone(),
                            field: name.to_owned(),
                        })?;
                    let columns = self
                        .aggregate_columns(scope, resource, &type_name, function, child, &alias)?;
                    inner.push(format!("{columns} AS a{index}"));
                    outer.push(format!("{}, g.a{index}", lit(&child.response_key)));
                }
            }
        }
        if inner.is_empty() {
            inner.push("1 AS one".to_owned());
        }

        let mut having = Vec::new();
        for condition in &grouping.having {
            having.push(self.having_sql(scope, resource, condition, &alias)?);
        }

        let (group_by, order_by) = if key_count == 0 {
            (String::new(), String::new())
        } else {
            let positions: Vec<String> = (1..=key_count).map(|i| i.to_string()).collect();
            let keys: Vec<String> = (0..key_count).map(|i| format!("g.k{i}")).collect();
            (
                format!(" GROUP BY {}", positions.join(", ")),
                format!(" ORDER BY {}", keys.join(", ")),
            )
        };
        let having_sql = if having.is_empty() {
            String::new()
        } else {
            format!(" HAVING {}", having.join(" AND "))
        };
        Ok(format!(
            "(SELECT coalesce(json_agg(json_build_object({}){order_by}), '[]'::json) \
             FROM (SELECT {} FROM {} AS {alias} WHERE {conditions}{group_by}{having_sql}) AS g)",
            outer.join(", "),
            inner.join(", "),
            source_of(scope, resource),
        ))
    }

    /// One `having` condition as SQL over the rows at `alias`.
    fn having_sql(
        &mut self,
        scope: &Scope<'_>,
        resource: &ModelResource,
        condition: &Having,
        alias: &str,
    ) -> Result<String, PlanError> {
        let join = |planner: &mut Self, parts: &[Having], glue: &str, empty: &str| {
            let sql = parts
                .iter()
                .map(|part| planner.having_sql(scope, resource, part, alias))
                .collect::<Result<Vec<_>, _>>()?;
            Ok::<_, PlanError>(if sql.is_empty() {
                empty.to_owned()
            } else {
                format!("({})", sql.join(glue))
            })
        };
        match condition {
            Having::All(parts) => join(self, parts, " AND ", "TRUE"),
            Having::Any(parts) => join(self, parts, " OR ", "FALSE"),
            Having::Compare {
                function,
                column,
                args,
                op,
                value,
                value_type,
            } => {
                let operand = self.aggregate_operand(scope, resource, column, args, alias)?;
                let symbol = match op {
                    Op::Equal => "=",
                    Op::NotEqual => "<>",
                    Op::LessThan => "<",
                    Op::LessThanOrEqual => "<=",
                    Op::GreaterThan => ">",
                    Op::GreaterThanOrEqual => ">=",
                    _ => {
                        return Err(PlanError::InvalidFilter(
                            "`having` takes a comparison".to_owned(),
                        ));
                    }
                };
                if !value_type
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
                {
                    return Err(PlanError::InvalidFilter(format!(
                        "invalid `having` value type `{value_type}`"
                    )));
                }
                let value = self.param(Param::Text(value.clone()));
                Ok(format!(
                    "{} {symbol} {value}::text::{value_type}",
                    function.sql(Some(&operand))
                ))
            }
        }
    }

    /// The value an aggregate reads for `name`: a column, or a computed column's call on the row
    /// at `alias` with `args` after it. `distinctCount` cannot compare `json` values, so they are
    /// read as `jsonb`.
    fn aggregate_operand(
        &mut self,
        scope: &Scope<'_>,
        resource: &ModelResource,
        name: &str,
        args: &[CallArg],
        alias: &str,
    ) -> Result<String, PlanError> {
        if let Some(field) = resource.fields.iter().find(|f| f.name == name) {
            let column = format!("{alias}.{}", quote(&field.column));
            return Ok(if field.pg_type == "json" {
                format!("{column}::jsonb")
            } else {
                column
            });
        }
        let function = resource
            .computed
            .iter()
            .find(|f| f.field_name == name)
            .ok_or_else(|| PlanError::UnknownField {
                table: resource.type_name.clone(),
                field: name.to_owned(),
            })?;
        let call = |planner: &mut Self, row: &str| {
            planner.call_sql(&function.schema, &function.name, Some(row), args)
        };
        // Rows read from the table itself are table rows. Other sources (functions, unions, joined
        // interfaces) may carry extra columns, so the row is looked up by its primary key.
        let table = table_ref(resource);
        if source_of(scope, resource) == table {
            return call(self, alias);
        }
        let Some(key) = resource.unique_keys.iter().find(|k| k.is_primary) else {
            return call(self, &format!("({alias})::{table}"));
        };
        let base = self.alias();
        let condition: Vec<String> = key
            .columns
            .iter()
            .map(|c| format!("{base}.{} = {alias}.{}", quote(c), quote(c)))
            .collect();
        Ok(format!(
            "(SELECT {} FROM {table} AS {base} WHERE {})",
            call(self, &base)?,
            condition.join(" AND ")
        ))
    }

    /// One aggregate over the columns `aggregate` selects, as a JSON object keyed by response key,
    /// e.g. `sum { score }`. `bigint` and `numeric` results are sent as text, as columns are.
    fn aggregate_columns(
        &mut self,
        scope: &Scope<'_>,
        resource: &ModelResource,
        type_name: &str,
        function: AggregateFunction,
        aggregate: &Selection,
        alias: &str,
    ) -> Result<String, PlanError> {
        let mut columns = Vec::new();
        for column in aggregate
            .children
            .iter()
            .filter(|c| c.field != "__typename")
        {
            let codec = resource
                .fields
                .iter()
                .find(|f| f.name == column.field)
                .map(|f| &f.codec)
                .or_else(|| {
                    resource
                        .computed
                        .iter()
                        .find(|f| f.field_name == column.field)
                        .map(|f| &f.return_codec)
                })
                .and_then(|codec| function.result_codec(codec))
                .ok_or_else(|| PlanError::UnknownField {
                    table: type_name.to_owned(),
                    field: column.field.clone(),
                })?;
            let operand =
                self.aggregate_operand(scope, resource, &column.field, &column.call, alias)?;
            let value = function.sql(Some(&operand));
            let value = if text_output(&codec) {
                format!("({value})::text")
            } else {
                value
            };
            columns.push(format!("{}, {value}", lit(&column.response_key)));
        }
        Ok(format!("json_build_object({})", columns.join(", ")))
    }

    pub(super) fn connection(
        &mut self,
        scope: &Scope<'_>,
        selection: &[Selection],
        out: &mut String,
    ) -> Result<(), PlanError> {
        let resource = scope.resource;
        let page_alias = self.alias();

        // The count reuses the page alias and placeholders: a count parameter would be
        // unreferenced (and fail to type) when `totalCount` is not selected.
        let where_page = self.scope_where(scope, &page_alias)?;
        let order_keys = self.order_keys(resource, &page_alias, &scope.order)?;
        let order_by = if scope.keeps_order && scope.order.is_empty() {
            // A set returned by a function keeps the function's row order.
            format!("ORDER BY {page_alias}.\"ordinality\"")
        } else if order_keys.is_empty() {
            String::new()
        } else {
            let cols: Vec<String> = order_keys
                .iter()
                .map(|(expr, descending)| {
                    let dir = if *descending { " DESC" } else { "" };
                    format!("{expr}{dir}")
                })
                .collect();
            format!("ORDER BY {}", cols.join(", "))
        };

        let source = source_of(scope, resource);
        let selects = |parent: &str, field: &str| {
            selection
                .iter()
                .any(|s| s.field == parent && s.children.iter().any(|c| c.field == field))
        };
        let wants_next = selects("pageInfo", "hasNextPage");
        let wants_cursor = selects("pageInfo", "startCursor")
            || selects("pageInfo", "endCursor")
            || selects("edges", "cursor");
        let wants_total = selection.iter().any(|s| s.field == "totalCount");
        let ordered = |order_by: &str| {
            if order_by.is_empty() {
                String::new()
            } else {
                format!(" {order_by}")
            }
        };
        let page = scope.page;
        let backward = page.last.is_some() || page.before.is_some();
        // The last rows are the first rows in reverse order, read without counting the rows: their
        // cursors count back from the end unless the count is selected anyway.
        let reverse = page.last.is_some()
            && page.before.is_none()
            && page.limit.is_none()
            && page.offset == Position::Start(0)
            && !order_by.is_empty();
        let from_end = matches!(page.offset, Position::End(_))
            || matches!(page.before, Some(Position::End(_)));
        // A count read more than once is read once, in a subquery the page reads it from.
        let count_alias =
            ((backward && !reverse) || (reverse && wants_cursor && wants_total) || from_end)
                .then(|| self.alias());
        let total = match &count_alias {
            Some(alias) => format!("{alias}.\"__total\""),
            None => format!("(SELECT count(*) FROM {source} AS {page_alias} WHERE {where_page})"),
        };
        // A forward page needs its rows numbered only for cursors, and to leave out the row read past
        // the page. Otherwise it reads the ordered rows as they come.
        let numbered = backward || wants_cursor || (wants_next && page.limit.is_some());
        // A correlated subquery runs once per parent row, so its LIMIT and OFFSET page each parent's
        // rows on their own. Each window numbers only the rows that remain after LIMIT and OFFSET:
        // numbering before OFFSET would number every skipped row, so deep pages would cost more than
        // the page.
        let window = if let (true, Some(last)) = (reverse, page.last) {
            let last = self.page_size(last);
            let reverse = if scope.keeps_order && scope.order.is_empty() {
                format!("ORDER BY {page_alias}.\"ordinality\" DESC")
            } else {
                // Flipping the direction also flips where nulls sort, so the order is exactly
                // reversed.
                let cols: Vec<String> = order_keys
                    .iter()
                    .map(|(expr, descending)| {
                        format!("{expr}{}", if *descending { "" } else { " DESC" })
                    })
                    .collect();
                format!("ORDER BY {}", cols.join(", "))
            };
            // `__ord` counts back from the row past the end: the position after the count, or 1
            // without a count, which makes the cursors `offset:-K`, K rows before the end. One extra
            // row tells whether rows come before them.
            let top = if count_alias.is_some() {
                format!("{total} + 1")
            } else {
                "1".to_owned()
            };
            Window {
                page: format!(
                    "SELECT {page_alias}.*, {top} - row_number() OVER ({reverse}) AS \"__ord\" \
                     FROM (SELECT {page_alias}.* FROM {source} AS {page_alias} WHERE {where_page} {reverse} LIMIT {last} + 1) AS {page_alias}"
                ),
                keep: format!(" FILTER (WHERE {page_alias}.\"__ord\" >= {top} - {last})"),
                has_next: "false".to_owned(),
                has_prev: format!("count(*) > {last}"),
            }
        } else if backward {
            // The window ends at the count, `before` or `first` rows past the start, whichever is
            // first, and `last` moves its start up to that many rows before the end.
            let start = self.position(page.offset, &total);
            let mut bounds = vec![total.clone()];
            if let Some(before) = page.before {
                bounds.push(self.position(before, &total));
            }
            if let Some(first) = page.limit {
                bounds.push(format!(
                    "{start} + {}::bigint",
                    self.param(Param::Int(first))
                ));
            }
            let end = format!("least({})", bounds.join(", "));
            let start = match page.last {
                Some(last) => format!(
                    "greatest({start}, {end} - {}::bigint)",
                    self.param(Param::Int(last))
                ),
                None => start,
            };
            let offset = format!("({start})");
            Window {
                page: format!(
                    "SELECT {page_alias}.*, {offset} + row_number() OVER ({order_by}) AS \"__ord\" \
                     FROM (SELECT {page_alias}.* FROM {source} AS {page_alias} WHERE {where_page}{} LIMIT greatest({end} - {start}, 0) OFFSET {offset}) AS {page_alias}",
                    ordered(&order_by)
                ),
                keep: String::new(),
                has_next: format!("{total} > ({offset} + count(*))"),
                has_prev: format!("{offset} > 0"),
            }
        } else {
            let offset = self.position(page.offset, &total);
            let limit = page.limit.map(|limit| self.page_size(limit));
            // Without a limit the page holds every remaining row. With one, one extra row tells
            // whether rows follow the page.
            let (limit_clause, keep, has_next) = match &limit {
                None => (String::new(), String::new(), "false".to_owned()),
                Some(limit) if wants_next => (
                    format!(" LIMIT {limit} + 1"),
                    format!(" FILTER (WHERE {page_alias}.\"__ord\" <= {offset} + {limit})"),
                    format!("count(*) > {limit}"),
                ),
                Some(limit) => (format!(" LIMIT {limit}"), String::new(), String::new()),
            };
            let offset_clause = match page.offset {
                Position::Start(0) => String::new(),
                _ => format!(" OFFSET {offset}"),
            };
            let rows = format!(
                "SELECT {page_alias}.* FROM {source} AS {page_alias} WHERE {where_page}{}{limit_clause}{offset_clause}",
                ordered(&order_by)
            );
            Window {
                page: if numbered {
                    format!(
                        "SELECT {page_alias}.*, {offset} + row_number() OVER ({order_by}) AS \"__ord\" \
                         FROM ({rows}) AS {page_alias}"
                    )
                } else {
                    rows
                },
                keep,
                has_next,
                has_prev: format!("{offset} > 0"),
            }
        };
        let Window {
            page: page_subquery,
            keep,
            has_next,
            has_prev,
        } = window;

        // `row_number()` is evaluated before OFFSET, so it is already the absolute position.
        let cursor = format!("('offset:' || ({page_alias}.\"__ord\" - 1)::text)");
        let position =
            |end: &str| format!("('offset:' || ({end}({page_alias}.\"__ord\"){keep} - 1)::text)");
        let start_cursor = position("min");
        let end_cursor = position("max");
        // Rows aggregate in page order. Sorting by the page's own columns lets PostgreSQL see that
        // the page already arrives in that order and skip the sort; other keys sort by position.
        let rows_order = if !numbered {
            // An aggregate reads the rows of an ordered subquery in their order.
            String::new()
        } else if !reverse
            && !order_by.is_empty()
            && scope.order.iter().all(|k| k.related.is_none())
        {
            format!(" {order_by}")
        } else {
            format!(" ORDER BY {page_alias}.\"__ord\"")
        };

        let pairs = self.connection_pairs(
            scope,
            selection,
            &page_alias,
            ConnectionValues {
                rows_order: &rows_order,
                keep: &keep,
                cursor: &cursor,
                total: &total,
                has_next: &has_next,
                has_prev: &has_prev,
                start_cursor: &start_cursor,
                end_cursor: &end_cursor,
            },
        )?;

        let body = format!(
            // `GROUP BY ()` makes the statement one aggregate row even when no keys aggregate the page.
            "(SELECT json_build_object({}) FROM ({page_subquery}) AS {page_alias} GROUP BY ())",
            pairs.join(", ")
        );
        match count_alias {
            Some(alias) => out.push_str(&format!(
                "(SELECT {body} FROM (SELECT count(*) AS \"__total\" FROM {source} AS {page_alias} WHERE {where_page}) AS {alias})"
            )),
            None => out.push_str(&body),
        }
        Ok(())
    }

    /// The key/value pairs of a connection's object, read from its page at `page_alias`.
    fn connection_pairs(
        &mut self,
        scope: &Scope<'_>,
        selection: &[Selection],
        page_alias: &str,
        values: ConnectionValues<'_>,
    ) -> Result<Vec<String>, PlanError> {
        let ConnectionValues {
            rows_order,
            keep,
            cursor,
            total,
            has_next,
            has_prev,
            start_cursor,
            end_cursor,
        } = values;
        let resource = scope.resource;
        let mut pairs = Vec::new();
        for sel in selection.iter().filter(|s| s.field != "__typename") {
            let value = match sel.field.as_str() {
                "nodes" => {
                    let mut node = String::new();
                    self.object(resource, page_alias, &sel.children, &mut node)?;
                    format!("coalesce(json_agg({node}{rows_order}){keep}, '[]'::json)")
                }
                "edges" => {
                    let mut edge = Vec::new();
                    for edge_sel in sel.children.iter().filter(|s| s.field != "__typename") {
                        let value = match edge_sel.field.as_str() {
                            "cursor" => cursor.to_owned(),
                            "node" => {
                                let mut node = String::new();
                                self.object(resource, page_alias, &edge_sel.children, &mut node)?;
                                node
                            }
                            other => match &scope.through {
                                Some(junction) => {
                                    self.junction_edge_field(scope, junction, page_alias, edge_sel)?
                                }
                                None => {
                                    return Err(PlanError::UnknownField {
                                        table: format!("{}Edge", resource.type_name),
                                        field: other.to_owned(),
                                    });
                                }
                            },
                        };
                        edge.push(format!("{}, {value}", lit(&edge_sel.response_key)));
                    }
                    format!(
                        "coalesce(json_agg(json_build_object({}){rows_order}){keep}, '[]'::json)",
                        edge.join(", ")
                    )
                }
                "totalCount" => total.to_owned(),
                "aggregates" => self.aggregates(scope, resource, sel)?,
                "groupedAggregates" => self.grouped_aggregates(scope, resource, sel)?,
                "pageInfo" => {
                    let mut info = Vec::new();
                    for info_sel in sel.children.iter().filter(|s| s.field != "__typename") {
                        let value = match info_sel.field.as_str() {
                            "hasNextPage" => has_next,
                            "hasPreviousPage" => has_prev,
                            "startCursor" => start_cursor,
                            "endCursor" => end_cursor,
                            other => {
                                return Err(PlanError::UnknownField {
                                    table: "PageInfo".to_owned(),
                                    field: other.to_owned(),
                                });
                            }
                        };
                        info.push(format!("{}, {value}", lit(&info_sel.response_key)));
                    }
                    format!("json_build_object({})", info.join(", "))
                }
                other => {
                    return Err(PlanError::UnknownField {
                        table: format!("{}Connection", resource.type_name),
                        field: other.to_owned(),
                    });
                }
            };
            pairs.push(format!("{}, {value}", lit(&sel.response_key)));
        }
        Ok(pairs)
    }
}

/// The SQL of a connection's page values, which its fields read.
struct ConnectionValues<'a> {
    rows_order: &'a str,
    keep: &'a str,
    cursor: &'a str,
    total: &'a str,
    has_next: &'a str,
    has_prev: &'a str,
    start_cursor: &'a str,
    end_cursor: &'a str,
}

impl Planner<'_> {
    /// A page size as SQL. The usual sizes are written into the statement: with the size as a
    /// parameter, PostgreSQL cannot tell that the page is small and plans the statement again on every
    /// run. Other sizes stay parameters, so that clients cannot fill the statement cache with one
    /// statement per size.
    fn page_size(&mut self, size: i64) -> String {
        if (0..=100).contains(&size) || (size <= 1000 && size > 0 && size % 50 == 0) {
            format!("{size}::bigint")
        } else {
            format!("{}::bigint", self.param(Param::Int(size)))
        }
    }

    /// `position` as an SQL row offset. A position from the end reads `total`, the row count.
    fn position(&mut self, position: Position, total: &str) -> String {
        match position {
            // The first page is its own statement, which PostgreSQL can plan once and reuse.
            Position::Start(0) => "0::bigint".to_owned(),
            Position::Start(n) => format!("{}::bigint", self.param(Param::Int(n))),
            Position::End(k) => format!(
                "greatest({total} - {}::bigint, 0)",
                self.param(Param::Int(k))
            ),
        }
    }
}

/// How a connection reads its page: the page subquery numbering its rows as `__ord`, the filter
/// dropping rows read only to look past the page, and the page info read from the page.
struct Window {
    page: String,
    keep: String,
    has_next: String,
    has_prev: String,
}

/// Sort keys for a connection as SQL expressions over `alias`: the requested keys, then the primary
/// key as a tie-breaker.
impl Planner<'_> {
    pub(super) fn order_keys(
        &mut self,
        resource: &ModelResource,
        alias: &str,
        order: &[OrderKey],
    ) -> Result<Vec<(String, bool)>, PlanError> {
        let mut keys: Vec<(String, bool)> = Vec::new();
        for key in order {
            match &key.related {
                Some(related) => {
                    let expr = self.related_sql(resource, alias, related)?;
                    keys.push((expr, key.descending));
                }
                None => {
                    if !resource.fields.iter().any(|f| f.column == key.column) {
                        return Err(PlanError::UnknownColumn {
                            table: resource.table.clone(),
                            column: key.column.clone(),
                        });
                    }
                    keys.push((format!("{alias}.{}", quote(&key.column)), key.descending));
                }
            }
        }
        for column in order_columns(resource) {
            let expr = format!("{alias}.{}", quote(&column));
            if !keys.iter().any(|(e, _)| *e == expr) {
                keys.push((expr, false));
            }
        }
        Ok(keys)
    }

    /// A scalar subquery reading a value from the rows a relation reaches from the row at `alias`.
    pub(super) fn related_sql(
        &mut self,
        resource: &ModelResource,
        alias: &str,
        related: &RelatedOrder,
    ) -> Result<String, PlanError> {
        let mut relations: Vec<&Relation> = Vec::with_capacity(related.path.len());
        let mut current = resource;
        for name in &related.path {
            let relation = current
                .relations
                .iter()
                .find(|r| r.field_name == *name && r.through.is_none())
                .ok_or_else(|| PlanError::UnknownField {
                    table: current.table.clone(),
                    field: name.clone(),
                })?;
            relations.push(relation);
            current = find(self.model, &relation.target_schema, &relation.target_table)?;
        }
        let unknown = || PlanError::UnknownField {
            table: resource.table.clone(),
            field: related.path.join("."),
        };
        // A column is read from one row, so every hop must reach one row. An aggregate needs rows
        // reached through a to-many hop.
        let to_many = relations
            .iter()
            .any(|r| r.kind == RelationKind::BackwardMany);
        let all_to_one = relations
            .iter()
            .all(|r| matches!(r.kind, RelationKind::Forward | RelationKind::BackwardOne));
        let fits = match &related.sort {
            RelatedSort::Aggregate { .. } => to_many,
            RelatedSort::Column(_) => all_to_one,
        };
        if !fits {
            return Err(unknown());
        }

        // The hops join in order: the first is correlated with the sorted row, and each later hop
        // with the one before it.
        let mut parent = alias.to_owned();
        let mut first: Option<(String, String)> = None;
        let mut joins: Vec<String> = Vec::new();
        for relation in &relations {
            let target = find(self.model, &relation.target_schema, &relation.target_table)?;
            let child = self.alias();
            let pairs: Vec<(String, String)> = relation
                .local_columns
                .iter()
                .cloned()
                .zip(relation.target_columns.iter().cloned())
                .collect();
            let condition = correlate_sql(&child, &parent, &pairs);
            match &first {
                None => first = Some((read_ref(target) + " AS " + &child, condition)),
                Some(_) => joins.push(format!(
                    "JOIN {} AS {child} ON {condition}",
                    read_ref(target)
                )),
            }
            parent = child;
        }
        let (first_table, first_condition) = first.ok_or_else(unknown)?;
        let last_alias = parent;
        let target = current;
        let check_column = |column: &str| -> Result<(), PlanError> {
            if target.fields.iter().any(|f| f.column == column) {
                Ok(())
            } else {
                Err(PlanError::UnknownColumn {
                    table: target.table.clone(),
                    column: column.to_owned(),
                })
            }
        };
        let from = format!(
            "FROM {first_table} {} WHERE {first_condition}",
            joins.join(" ")
        );
        match &related.sort {
            RelatedSort::Column(column) => {
                check_column(column)?;
                Ok(format!(
                    "(SELECT {last_alias}.{} {from} LIMIT 1)",
                    quote(column)
                ))
            }
            RelatedSort::Aggregate { function, column } => {
                let operand = match column {
                    Some(column) => {
                        check_column(column)?;
                        Some(format!("{last_alias}.{}", quote(column)))
                    }
                    None if *function == AggregateFunction::Count => None,
                    None => {
                        return Err(PlanError::InvalidFilter(format!(
                            "`{}` needs a column",
                            function.graphql_name()
                        )));
                    }
                };
                Ok(format!(
                    "(SELECT {} {from})",
                    function.sql(operand.as_deref())
                ))
            }
        }
    }
}
