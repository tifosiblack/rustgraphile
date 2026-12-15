//! Custom `orderBy` values: one declared with the [`CustomOrderBy`] helper, one written by hand.

use rustgraphile_model::{Codec, Model, ModelResource, Scalar, constant_case};
use rustgraphile_schema::sql::OrderKey;
use rustgraphile_schema::{CustomOrderBy, OrderByPlugin, OrderValue};

/// Sorts declared with the helper: `allUsers(orderBy: NEWEST_FIRST)`, which sorts by `created_at`
/// descending then by `username`, and `allPosts(orderBy: STATUS_THEN_TITLE_ASC)` (and `_DESC`).
pub fn custom_sorts() -> CustomOrderBy {
    CustomOrderBy::new("custom-sorts")
        .value(
            "users",
            "NEWEST_FIRST",
            [OrderKey::desc("created_at"), OrderKey::asc("username")],
        )
        .columns("posts", "STATUS_THEN_TITLE", &["status", "title"])
}

/// Adds `<FIELD>_ASC` and `<FIELD>_DESC` for the columns the generated values leave out because they
/// have no index, as PostGraphile's `--no-ignore-indexes` does. Sorting by them scans the table, so
/// use it on small tables only.
#[derive(Debug)]
pub struct UnindexedColumnsOrder;

impl OrderByPlugin for UnindexedColumnsOrder {
    fn name(&self) -> &'static str {
        "unindexed-columns-order"
    }

    fn order_values(&self, _model: &Model, resource: &ModelResource) -> Vec<OrderValue> {
        resource
            .fields
            .iter()
            // Indexed columns and columns with an `orderBy` behavior already have values.
            .filter(|f| {
                f.behavior.select
                    && !f.indexed
                    && f.behavior.matches("attribute:orderBy").is_none()
                    && matches!(
                        f.codec.base(),
                        Codec::Scalar(s) if !matches!(s, Scalar::Json | Scalar::Hstore | Scalar::Bytes)
                    )
            })
            .flat_map(|f| {
                let base = constant_case(&f.name);
                [
                    OrderValue::new(format!("{base}_ASC"), [OrderKey::asc(&f.column)]),
                    OrderValue::new(format!("{base}_DESC"), [OrderKey::desc(&f.column)]),
                ]
            })
            .collect()
    }
}
