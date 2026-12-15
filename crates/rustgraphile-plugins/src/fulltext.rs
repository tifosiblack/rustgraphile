//! Full-text search on `tsvector` columns, as `postgraphile-plugin-fulltext-filter` does. The
//! `matches` operator searches with `websearch_to_tsquery`, which takes plain text: `foo -bar` finds
//! rows with `foo` and without `bar`, and `"exact phrase"` finds the phrase. It never raises an error
//! on user input.

use std::sync::Arc;

use rustgraphile_model::Scalar;
use rustgraphile_schema::filter::{FilterKind, FilterPlugin, Lowering, Operator, ValueType};
use rustgraphile_schema::sql::Op;
use rustgraphile_schema::{Plugin, SchemaOptions};

/// Adds `matches` to `tsvector` columns. Only columns with an index, such as a GIN index, can be
/// filtered under the default index policy.
#[derive(Debug)]
pub struct FullTextOperators;

impl FilterPlugin for FullTextOperators {
    fn name(&self) -> &'static str {
        "fulltext"
    }

    fn operators(&self, _scalar: Scalar) -> Vec<Operator> {
        Vec::new()
    }

    fn kind_operators(&self, kind: FilterKind) -> Vec<Operator> {
        match kind {
            FilterKind::TsVector => vec![Operator {
                name: "matches",
                value: ValueType::Text,
                lowering: Lowering::Text(Op::TextSearch),
            }],
            _ => Vec::new(),
        }
    }
}

/// The `fulltext-filter` switch: adds [`FullTextOperators`] to the filter inputs.
#[derive(Debug)]
pub struct FullTextFilter;

impl Plugin for FullTextFilter {
    fn name(&self) -> &'static str {
        "fulltext-filter"
    }

    fn configure(&self, options: &mut SchemaOptions) {
        if !options
            .filter
            .plugins
            .iter()
            .any(|p| p.name() == "fulltext")
        {
            options.filter.plugins.push(Arc::new(FullTextOperators));
        }
    }
}
