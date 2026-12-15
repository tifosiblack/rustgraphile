//! Filter operators: the canonical name, the GraphQL shape of the value, and how
//! the operator lowers to SQL.

use rustgraphile_sql::Op;

/// The GraphQL input type of an operator's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValueType {
    /// One value of the column's scalar type, e.g. `equalTo: Int`.
    Scalar,
    /// A list of the column's scalar type, e.g. `in: [Int!]`. Array operators take a whole array,
    /// whose items may be null, e.g. `contains: [Int]`.
    ScalarList,
    /// A flag, e.g. `isNull: Boolean`.
    Boolean,
    /// A text pattern, e.g. `like: String`.
    Text,
    /// A range input object, e.g. `contains: IntRangeInput` with `start` and `end`.
    Range,
    /// A list of range input objects, e.g. `in: [IntRangeInput!]`.
    RangeList,
    /// Any JSON value, e.g. `contains: JSON`.
    Json,
}

/// How an operator is lowered to SQL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lowering {
    Compare(Op),
    /// A `LIKE`-family operator whose text value is wrapped in `%` as `affix` says.
    Pattern {
        op: Op,
        affix: Affix,
    },
    /// `isNull: true` lowers to `IS NULL`, `false` to `IS NOT NULL`.
    NullCheck,
    /// Compares with a single element of the column's array or range type, e.g. `anyEqualTo`.
    Element(Op),
    /// Compares with a whole array, written as one array literal, e.g. `contains: [Int]`.
    Array(Op),
    /// Compares with a range, written as one range literal.
    Range(Op),
    /// Compares with a list of ranges, each written as a range literal, e.g. `in`.
    RangeList(Op),
    /// Compares with a JSON value, sent as its JSON text.
    Json(Op),
    /// Compares with an hstore, built from a JSON object of string values.
    Hstore(Op),
    /// Compares with text, e.g. a key for `containsKey`.
    Text(Op),
}

/// Where a pattern's `%` wildcards go around the user's text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Affix {
    /// The text is the whole pattern, so `%` and `_` in it are wildcards (`like`).
    Exact,
    /// `%text%` (`includes`).
    Contains,
    /// `text%` (`startsWith`).
    StartsWith,
    /// `%text` (`endsWith`).
    EndsWith,
}

impl Affix {
    /// The SQL pattern for `text`. For the affixed forms, `%`, `_` and `\` in `text` are escaped
    /// so that they match literally.
    pub fn apply(self, text: &str) -> String {
        if self == Affix::Exact {
            return text.to_owned();
        }
        let escaped: String = text
            .chars()
            .flat_map(|c| match c {
                '\\' | '%' | '_' => vec!['\\', c],
                _ => vec![c],
            })
            .collect();
        match self {
            Affix::Contains => format!("%{escaped}%"),
            Affix::StartsWith => format!("{escaped}%"),
            Affix::EndsWith => format!("%{escaped}"),
            Affix::Exact => unreachable!("handled above"),
        }
    }
}

/// A filter operator. Its `name` is the canonical name; the exposed name can be
/// renamed through `FilterConfig::operator_names`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Operator {
    pub name: &'static str,
    pub value: ValueType,
    pub lowering: Lowering,
}

pub const EQUAL_TO: Operator = Operator {
    name: "equalTo",
    value: ValueType::Scalar,
    lowering: Lowering::Compare(Op::Equal),
};
pub const NOT_EQUAL_TO: Operator = Operator {
    name: "notEqualTo",
    value: ValueType::Scalar,
    lowering: Lowering::Compare(Op::NotEqual),
};
pub const LESS_THAN: Operator = Operator {
    name: "lessThan",
    value: ValueType::Scalar,
    lowering: Lowering::Compare(Op::LessThan),
};
pub const LESS_THAN_OR_EQUAL_TO: Operator = Operator {
    name: "lessThanOrEqualTo",
    value: ValueType::Scalar,
    lowering: Lowering::Compare(Op::LessThanOrEqual),
};
pub const GREATER_THAN: Operator = Operator {
    name: "greaterThan",
    value: ValueType::Scalar,
    lowering: Lowering::Compare(Op::GreaterThan),
};
pub const GREATER_THAN_OR_EQUAL_TO: Operator = Operator {
    name: "greaterThanOrEqualTo",
    value: ValueType::Scalar,
    lowering: Lowering::Compare(Op::GreaterThanOrEqual),
};
pub const IN: Operator = Operator {
    name: "in",
    value: ValueType::ScalarList,
    lowering: Lowering::Compare(Op::In),
};
pub const NOT_IN: Operator = Operator {
    name: "notIn",
    value: ValueType::ScalarList,
    lowering: Lowering::Compare(Op::NotIn),
};
pub const IS_NULL: Operator = Operator {
    name: "isNull",
    value: ValueType::Boolean,
    lowering: Lowering::NullCheck,
};
pub const DISTINCT_FROM: Operator = Operator {
    name: "distinctFrom",
    value: ValueType::Scalar,
    lowering: Lowering::Compare(Op::IsDistinctFrom),
};
pub const NOT_DISTINCT_FROM: Operator = Operator {
    name: "notDistinctFrom",
    value: ValueType::Scalar,
    lowering: Lowering::Compare(Op::IsNotDistinctFrom),
};

const fn insensitive(name: &'static str, op: Op, value: ValueType) -> Operator {
    Operator {
        name,
        value,
        lowering: Lowering::Compare(op),
    }
}

pub const EQUAL_TO_INSENSITIVE: Operator = insensitive(
    "equalToInsensitive",
    Op::EqualInsensitive,
    ValueType::Scalar,
);
pub const NOT_EQUAL_TO_INSENSITIVE: Operator = insensitive(
    "notEqualToInsensitive",
    Op::NotEqualInsensitive,
    ValueType::Scalar,
);
pub const LESS_THAN_INSENSITIVE: Operator = insensitive(
    "lessThanInsensitive",
    Op::LessThanInsensitive,
    ValueType::Scalar,
);
pub const LESS_THAN_OR_EQUAL_TO_INSENSITIVE: Operator = insensitive(
    "lessThanOrEqualToInsensitive",
    Op::LessThanOrEqualInsensitive,
    ValueType::Scalar,
);
pub const GREATER_THAN_INSENSITIVE: Operator = insensitive(
    "greaterThanInsensitive",
    Op::GreaterThanInsensitive,
    ValueType::Scalar,
);
pub const GREATER_THAN_OR_EQUAL_TO_INSENSITIVE: Operator = insensitive(
    "greaterThanOrEqualToInsensitive",
    Op::GreaterThanOrEqualInsensitive,
    ValueType::Scalar,
);
pub const IN_INSENSITIVE: Operator =
    insensitive("inInsensitive", Op::InInsensitive, ValueType::ScalarList);
pub const NOT_IN_INSENSITIVE: Operator = insensitive(
    "notInInsensitive",
    Op::NotInInsensitive,
    ValueType::ScalarList,
);
pub const DISTINCT_FROM_INSENSITIVE: Operator = insensitive(
    "distinctFromInsensitive",
    Op::IsDistinctFromInsensitive,
    ValueType::Scalar,
);
pub const NOT_DISTINCT_FROM_INSENSITIVE: Operator = insensitive(
    "notDistinctFromInsensitive",
    Op::IsNotDistinctFromInsensitive,
    ValueType::Scalar,
);

const fn pattern(name: &'static str, op: Op, affix: Affix) -> Operator {
    Operator {
        name,
        value: ValueType::Text,
        lowering: Lowering::Pattern { op, affix },
    }
}

pub const LIKE: Operator = pattern("like", Op::Like, Affix::Exact);
pub const NOT_LIKE: Operator = pattern("notLike", Op::NotLike, Affix::Exact);
pub const LIKE_INSENSITIVE: Operator = pattern("likeInsensitive", Op::ILike, Affix::Exact);
pub const NOT_LIKE_INSENSITIVE: Operator =
    pattern("notLikeInsensitive", Op::NotILike, Affix::Exact);

pub const INCLUDES: Operator = pattern("includes", Op::Like, Affix::Contains);
pub const NOT_INCLUDES: Operator = pattern("notIncludes", Op::NotLike, Affix::Contains);
pub const INCLUDES_INSENSITIVE: Operator =
    pattern("includesInsensitive", Op::ILike, Affix::Contains);
pub const NOT_INCLUDES_INSENSITIVE: Operator =
    pattern("notIncludesInsensitive", Op::NotILike, Affix::Contains);

pub const STARTS_WITH: Operator = pattern("startsWith", Op::Like, Affix::StartsWith);
pub const NOT_STARTS_WITH: Operator = pattern("notStartsWith", Op::NotLike, Affix::StartsWith);
pub const STARTS_WITH_INSENSITIVE: Operator =
    pattern("startsWithInsensitive", Op::ILike, Affix::StartsWith);
pub const NOT_STARTS_WITH_INSENSITIVE: Operator =
    pattern("notStartsWithInsensitive", Op::NotILike, Affix::StartsWith);

pub const ENDS_WITH: Operator = pattern("endsWith", Op::Like, Affix::EndsWith);
pub const NOT_ENDS_WITH: Operator = pattern("notEndsWith", Op::NotLike, Affix::EndsWith);
pub const ENDS_WITH_INSENSITIVE: Operator =
    pattern("endsWithInsensitive", Op::ILike, Affix::EndsWith);
pub const NOT_ENDS_WITH_INSENSITIVE: Operator =
    pattern("notEndsWithInsensitive", Op::NotILike, Affix::EndsWith);
