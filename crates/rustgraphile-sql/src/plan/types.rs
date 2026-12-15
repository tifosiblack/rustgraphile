//! The planner's inputs and outputs: selections, filters, ordering, paging and errors.

use super::*;

/// A requested field, mirroring the GraphQL selection set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    pub response_key: String,
    pub field: String,
    pub children: Vec<Selection>,
    /// Arguments of a relation connection (`first`, `after`, `filter`, `orderBy`). `None` for
    /// every other field.
    pub args: Option<ConnectionArgs>,
    /// The arguments a computed column is called with after the row, in declaration order.
    /// Empty for every other field.
    pub call: Vec<CallArg>,
}

/// Page window for a connection. `limit: None` returns every row.
///
/// The page starts at `offset`. `before` is the position the page ends before, and `last` keeps
/// the final rows of the window. The window is computed in SQL, which counts the rows when a bound
/// depends on the count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Page {
    pub limit: Option<i64>,
    pub offset: Position,
    pub last: Option<i64>,
    pub before: Option<Position>,
}

/// A row position, counted from the start or back from the end, as cursors give it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Position {
    /// The 0-based position from the first row.
    Start(i64),
    /// `End(k)` is `k` rows before the end: `End(1)` is the last row.
    End(i64),
}

impl Default for Position {
    fn default() -> Self {
        Position::Start(0)
    }
}

impl Position {
    /// The position of a cursor's row: `offset:N` counts from the start and `offset:-K` from the end.
    pub fn of_cursor(n: i64) -> Self {
        if n < 0 {
            Position::End(n.saturating_neg())
        } else {
            Position::Start(n)
        }
    }

    /// The position `rows` rows later.
    pub fn plus(self, rows: i64) -> Self {
        match self {
            Position::Start(n) => Position::Start(n.saturating_add(rows)),
            Position::End(k) => Position::End(k.saturating_sub(rows)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Query {
    pub sql: String,
    pub params: Vec<Param>,
}

/// A comparison operator in a filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Equal,
    NotEqual,
    LessThan,
    LessThanOrEqual,
    GreaterThan,
    GreaterThanOrEqual,
    In,
    NotIn,
    IsNull,
    IsNotNull,
    Like,
    NotLike,
    ILike,
    NotILike,
    IsDistinctFrom,
    IsNotDistinctFrom,
    EqualInsensitive,
    NotEqualInsensitive,
    LessThanInsensitive,
    LessThanOrEqualInsensitive,
    GreaterThanInsensitive,
    GreaterThanOrEqualInsensitive,
    InInsensitive,
    NotInInsensitive,
    IsDistinctFromInsensitive,
    IsNotDistinctFromInsensitive,
    /// `column @@ websearch_to_tsquery(text)`: full-text search on a `tsvector` column.
    TextSearch,
    /// `@>` on arrays, ranges, jsonb and hstore.
    Contains,
    /// `<@` on arrays, ranges, jsonb and hstore.
    ContainedBy,
    /// `&&` on arrays, ranges and inet values.
    Overlaps,
    /// `value = ANY(column)` and the other `ANY` forms. Each compares the value with some array element.
    AnyEqual,
    AnyNotEqual,
    AnyLessThan,
    AnyLessThanOrEqual,
    AnyGreaterThan,
    AnyGreaterThanOrEqual,
    /// Range operators `<<`, `>>`, `&<`, `&>` and `-|-`.
    StrictlyLeftOf,
    StrictlyRightOf,
    NotExtendsRightOf,
    NotExtendsLeftOf,
    AdjacentTo,
    /// Inet operators `>>`, `>>=`, `<<` and `<<=`.
    NetContains,
    NetContainsOrEqual,
    NetContainedBy,
    NetContainedByOrEqual,
    /// jsonb and hstore key operators `?`, `?&` and `?|`.
    HasKey,
    HasAllKeys,
    HasAnyKeys,
    /// A PostGIS relation on a spatial column, compared with a GeoJSON value. `name` is the function
    /// (`ST_Intersects`) or, when `operator` is set, the operator (`&&`). The schema the column's type
    /// is written with qualifies the name, so PostGIS need not be on the search path.
    Spatial {
        name: &'static str,
        operator: bool,
    },
    /// A SQL template written by a plugin, such as `{column} ~ {value}`. `{column}` is replaced by
    /// the compared column and `{value}` by the bound parameter, cast to the compared type; the
    /// value is never spliced into the SQL. Each placeholder may appear any number of times.
    Template(&'static str),
}

impl Op {
    /// The SQL infix operator for the operators written as `column OP value`.
    pub fn infix_symbol(self) -> Option<&'static str> {
        Some(match self {
            Op::Contains => "@>",
            Op::ContainedBy => "<@",
            Op::Overlaps => "&&",
            Op::StrictlyLeftOf => "<<",
            Op::StrictlyRightOf => ">>",
            Op::NotExtendsRightOf => "&<",
            Op::NotExtendsLeftOf => "&>",
            Op::AdjacentTo => "-|-",
            Op::NetContains => ">>",
            Op::NetContainsOrEqual => ">>=",
            Op::NetContainedBy => "<<",
            Op::NetContainedByOrEqual => "<<=",
            Op::HasKey => "?",
            Op::HasAllKeys => "?&",
            Op::HasAnyKeys => "?|",
            _ => return None,
        })
    }

    /// The SQL comparison for `value OP ANY(column)`.
    pub fn any_symbol(self) -> Option<&'static str> {
        Some(match self {
            Op::AnyEqual => "=",
            Op::AnyNotEqual => "<>",
            Op::AnyLessThan => ">",
            Op::AnyLessThanOrEqual => ">=",
            Op::AnyGreaterThan => "<",
            Op::AnyGreaterThanOrEqual => "<=",
            _ => return None,
        })
    }
}

impl Op {
    /// The case-sensitive operator that a case-insensitive one compares with, after folding both
    /// sides with `lower()`.
    pub fn case_folded_base(self) -> Option<Op> {
        Some(match self {
            Op::EqualInsensitive => Op::Equal,
            Op::NotEqualInsensitive => Op::NotEqual,
            Op::LessThanInsensitive => Op::LessThan,
            Op::LessThanOrEqualInsensitive => Op::LessThanOrEqual,
            Op::GreaterThanInsensitive => Op::GreaterThan,
            Op::GreaterThanOrEqualInsensitive => Op::GreaterThanOrEqual,
            Op::InInsensitive => Op::In,
            Op::NotInInsensitive => Op::NotIn,
            Op::IsDistinctFromInsensitive => Op::IsDistinctFrom,
            Op::IsNotDistinctFromInsensitive => Op::IsNotDistinctFrom,
            _ => return None,
        })
    }
}

/// A filter over a connection's rows. `Compare` values are bound as text and cast to `pg_type`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Filter {
    Compare {
        column: String,
        pg_type: String,
        op: Op,
        values: Vec<Param>,
    },
    And(Vec<Filter>),
    Or(Vec<Filter>),
    Not(Box<Filter>),
    /// Rows of a related table matching `inner`. `pairs` are `(parent column, related
    /// column)`, as in the model's relations. Forward and one-row relations use `Any`.
    Related {
        schema: String,
        table: String,
        pairs: Vec<(String, String)>,
        quantifier: Quantifier,
        inner: Box<Filter>,
    },
    /// Compares a computed column: `schema.function(row)`, where the function takes the row as its
    /// only argument. Values are cast to `pg_type`, the function's return type.
    Computed {
        schema: String,
        function: String,
        pg_type: String,
        op: Op,
        values: Vec<Param>,
    },
    /// Conditions on aggregates over a table's related rows (`aggregates` with `filter`): the
    /// related rows matching `inner` are aggregated, and every condition must hold. As in
    /// `@graphile/pg-aggregates`, `sum` is `0` and the other aggregates are null over no rows.
    Aggregates {
        schema: String,
        table: String,
        pairs: Vec<(String, String)>,
        inner: Box<Filter>,
        conditions: Vec<AggregateCondition>,
    },
}

/// `function(field) op values`, a condition of a [`Filter::Aggregates`]. `field` names a column
/// or computed column by its GraphQL field name; values are cast to `pg_type`, the type of the
/// aggregate's result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AggregateCondition {
    pub function: AggregateFunction,
    pub field: String,
    pub pg_type: String,
    pub op: Op,
    pub values: Vec<Param>,
}

/// How many related rows must match a [`Filter::Related`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quantifier {
    /// At least one related row matches.
    Any,
    /// Every related row matches; vacuously true with no related rows.
    Every,
    /// No related row matches.
    NoneOf,
}

/// One sort key. The primary key is appended as a tie-breaker, so pages are stable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderKey {
    /// The column to sort by. Ignored when `related` is set.
    pub column: String,
    pub descending: bool,
    /// Sort by a value on the rows a relation reaches (`order-by-related`).
    pub related: Option<RelatedOrder>,
}

impl OrderKey {
    /// Sorts by `column` in ascending order.
    pub fn asc(column: impl Into<String>) -> Self {
        Self {
            column: column.into(),
            descending: false,
            related: None,
        }
    }

    /// Sorts by `column` in descending order.
    pub fn desc(column: impl Into<String>) -> Self {
        Self {
            descending: true,
            ..Self::asc(column)
        }
    }
}

/// A sort through a relation: the relation's field name and what to read from the related rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelatedOrder {
    /// The relations to follow from the sorted table, by field name. One name is a direct relation.
    pub path: Vec<String>,
    pub sort: RelatedSort,
}

/// What a related sort reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelatedSort {
    /// A column of the row a to-one relation reaches.
    Column(String),
    /// An aggregate over the rows a to-many relation reaches. `column` is `None` for `count`.
    Aggregate {
        function: AggregateFunction,
        column: Option<String>,
    },
}

/// The aggregate functions of `aggregates`, by the names the schema exposes them under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggregateFunction {
    Count,
    Sum,
    Average,
    Min,
    Max,
    DistinctCount,
    StddevSample,
    StddevPopulation,
    VarianceSample,
    VariancePopulation,
}

/// Every aggregate function except `count`, which has no column, in the order
/// `@graphile/pg-aggregates` lists them.
pub const COLUMN_AGGREGATES: [AggregateFunction; 9] = [
    AggregateFunction::Sum,
    AggregateFunction::DistinctCount,
    AggregateFunction::Min,
    AggregateFunction::Max,
    AggregateFunction::Average,
    AggregateFunction::StddevSample,
    AggregateFunction::StddevPopulation,
    AggregateFunction::VarianceSample,
    AggregateFunction::VariancePopulation,
];

impl AggregateFunction {
    /// The GraphQL field name, e.g. `distinctCount`.
    pub fn graphql_name(self) -> &'static str {
        match self {
            AggregateFunction::Count => "count",
            AggregateFunction::Sum => "sum",
            AggregateFunction::Average => "average",
            AggregateFunction::Min => "min",
            AggregateFunction::Max => "max",
            AggregateFunction::DistinctCount => "distinctCount",
            AggregateFunction::StddevSample => "stddevSample",
            AggregateFunction::StddevPopulation => "stddevPopulation",
            AggregateFunction::VarianceSample => "varianceSample",
            AggregateFunction::VariancePopulation => "variancePopulation",
        }
    }

    /// The function for a GraphQL field name such as `average`.
    pub fn from_graphql(name: &str) -> Option<Self> {
        std::iter::once(AggregateFunction::Count)
            .chain(COLUMN_AGGREGATES)
            .find(|function| function.graphql_name() == name)
    }

    /// The SQL aggregate over `operand`. `count` with no operand is `count(*)`. `sum` is `0`, not
    /// null, over no rows, as in `@graphile/pg-aggregates`.
    pub fn sql(self, operand: Option<&str>) -> String {
        let x = operand.unwrap_or("*");
        match self {
            AggregateFunction::Count => format!("count({x})"),
            AggregateFunction::Sum => format!("coalesce(sum({x}), '0')"),
            AggregateFunction::Average => format!("avg({x})"),
            AggregateFunction::Min => format!("min({x})"),
            AggregateFunction::Max => format!("max({x})"),
            AggregateFunction::DistinctCount => format!("count(DISTINCT {x})"),
            AggregateFunction::StddevSample => format!("stddev_samp({x})"),
            AggregateFunction::StddevPopulation => format!("stddev_pop({x})"),
            AggregateFunction::VarianceSample => format!("var_samp({x})"),
            AggregateFunction::VariancePopulation => format!("var_pop({x})"),
        }
    }

    /// The codec of the function's result over values of `codec`, or `None` when the function does
    /// not apply to them. As in `@graphile/pg-aggregates`: counts are `bigint`; `sum`, `min`,
    /// `max` and `average` apply to numbers and intervals; deviations and variances to numbers.
    /// Sums and averages widen integers as PostgreSQL does (`sum(int4)` is `bigint`, `sum(int8)`
    /// and `avg` of integers are `numeric`).
    pub fn result_codec(self, codec: &Codec) -> Option<Codec> {
        let scalar = match codec.base() {
            Codec::Scalar(scalar) => Some(*scalar),
            _ => None,
        };
        let number = matches!(
            scalar,
            Some(Scalar::Int | Scalar::BigInt | Scalar::BigFloat | Scalar::Float)
        );
        let interval = scalar == Some(Scalar::Interval);
        let widened = |int: Scalar, big: Scalar| {
            Some(Codec::Scalar(match scalar? {
                Scalar::Int => int,
                Scalar::BigInt => big,
                Scalar::Float => Scalar::Float,
                Scalar::Interval => Scalar::Interval,
                _ => Scalar::BigFloat,
            }))
        };
        match self {
            AggregateFunction::Count | AggregateFunction::DistinctCount => {
                Some(Codec::Scalar(Scalar::BigInt))
            }
            AggregateFunction::Sum if number || interval => {
                widened(Scalar::BigInt, Scalar::BigFloat)
            }
            AggregateFunction::Average if number || interval => {
                widened(Scalar::BigFloat, Scalar::BigFloat)
            }
            AggregateFunction::Min | AggregateFunction::Max if number || interval => {
                Some(codec.clone())
            }
            AggregateFunction::StddevSample
            | AggregateFunction::StddevPopulation
            | AggregateFunction::VarianceSample
            | AggregateFunction::VariancePopulation
                if number =>
            {
                widened(Scalar::BigFloat, Scalar::BigFloat)
            }
            _ => None,
        }
    }
}

/// `groupedAggregates` arguments: the keys to group by and the conditions a group must meet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Grouping {
    pub keys: Vec<GroupKey>,
    /// Conditions that all hold for every group kept.
    pub having: Vec<Having>,
}

/// A grouping key: a column, or a timestamp column truncated to `truncate` (`day` or `hour`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupKey {
    pub column: String,
    pub truncate: Option<String>,
}

/// A condition on a group, as `having` describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Having {
    /// `function(column) op value`, with the value cast to `value_type`, e.g. `int` or
    /// `timestamptz`. `column` names a column, or a computed column's GraphQL field, called with
    /// `args` after the row.
    Compare {
        function: AggregateFunction,
        column: String,
        args: Vec<CallArg>,
        op: Op,
        value: String,
        value_type: String,
    },
    /// Every condition holds (`AND`).
    All(Vec<Having>),
    /// At least one condition holds (`OR`).
    Any(Vec<Having>),
}

/// Everything a root connection can be asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConnectionArgs {
    pub page: Page,
    pub filter: Option<Filter>,
    pub order: Vec<OrderKey>,
    pub include_archived: IncludeArchived,
    /// Arguments of a `groupedAggregates` field.
    pub grouping: Option<Grouping>,
}

/// Whether a root connection includes archived rows (`includeArchived` on tables with an
/// archive column).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum IncludeArchived {
    /// Archived rows are hidden.
    #[default]
    No,
    /// Archived and live rows.
    Yes,
    /// Archived rows only.
    Exclusively,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PlanError {
    #[error("unknown resource `{schema}.{table}`")]
    UnknownResource { schema: String, table: String },
    #[error("unknown field `{field}` on `{table}`")]
    UnknownField { table: String, field: String },
    #[error("unknown column `{table}.{column}`")]
    UnknownColumn { table: String, column: String },
    #[error("invalid filter: {0}")]
    InvalidFilter(String),
    #[error("{0}")]
    Unsupported(String),
}
