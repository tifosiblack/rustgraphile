//! Filter operators written as SQL templates with the [`SqlFilterPlugin`] helper. The value is
//! always a bound parameter, so the templates are safe with any input.

use rustgraphile_model::Scalar;
use rustgraphile_schema::filter::SqlFilterPlugin;

/// `matchesRegex` and `matchesRegexInsensitive` on string columns, with Postgres's `~` and `~*`.
/// A regular expression cannot use a B-tree index, so this scans the rows the other conditions keep.
pub fn regex_filter() -> SqlFilterPlugin {
    SqlFilterPlugin::new("regex", &[Scalar::String])
        .text_operator("matchesRegex", "{column} ~ {value}")
        .text_operator("matchesRegexInsensitive", "{column} ~* {value}")
}

/// `divisibleBy` on integer columns. A divisor of 0 matches no row instead of failing the query.
pub fn divisible_by_filter() -> SqlFilterPlugin {
    SqlFilterPlugin::new("divisible-by", &[Scalar::Int, Scalar::BigInt])
        .operator("divisibleBy", "{column} % NULLIF({value}, 0) = 0")
}
