//! Operators for array, range, inet, tsvector, jsonb and hstore columns. Each plugin answers
//! [`FilterPlugin::kind_operators`] for the kinds it owns.

use rustgraphile_model::{Scalar, SpatialKind};
use rustgraphile_sql::Op;

use super::FilterKind;
use super::operators::{
    DISTINCT_FROM, EQUAL_TO, IN, IS_NULL, Lowering, NOT_DISTINCT_FROM, NOT_EQUAL_TO, NOT_IN,
    Operator, ValueType,
};
use super::plugins::FilterPlugin;

fn op(name: &'static str, value: ValueType, lowering: Lowering) -> Operator {
    Operator {
        name,
        value,
        lowering,
    }
}

/// Array columns: whole-array comparisons, containment, and `any*` against one element.
#[derive(Debug)]
pub struct ArrayPlugin;

impl FilterPlugin for ArrayPlugin {
    fn name(&self) -> &'static str {
        "array"
    }

    fn operators(&self, _scalar: Scalar) -> Vec<Operator> {
        Vec::new()
    }

    fn kind_operators(&self, kind: FilterKind) -> Vec<Operator> {
        match kind {
            FilterKind::Array(_) => {
                let list = ValueType::ScalarList;
                let mut ops = vec![
                    IS_NULL,
                    op("equalTo", list, Lowering::Array(Op::Equal)),
                    op("notEqualTo", list, Lowering::Array(Op::NotEqual)),
                    op("distinctFrom", list, Lowering::Array(Op::IsDistinctFrom)),
                    op(
                        "notDistinctFrom",
                        list,
                        Lowering::Array(Op::IsNotDistinctFrom),
                    ),
                    op("lessThan", list, Lowering::Array(Op::LessThan)),
                    op(
                        "lessThanOrEqualTo",
                        list,
                        Lowering::Array(Op::LessThanOrEqual),
                    ),
                    op("greaterThan", list, Lowering::Array(Op::GreaterThan)),
                    op(
                        "greaterThanOrEqualTo",
                        list,
                        Lowering::Array(Op::GreaterThanOrEqual),
                    ),
                    op("contains", list, Lowering::Array(Op::Contains)),
                    op("containedBy", list, Lowering::Array(Op::ContainedBy)),
                    op("overlaps", list, Lowering::Array(Op::Overlaps)),
                ];
                let element = ValueType::Scalar;
                ops.extend([
                    op("anyEqualTo", element, Lowering::Element(Op::AnyEqual)),
                    op("anyNotEqualTo", element, Lowering::Element(Op::AnyNotEqual)),
                    op("anyLessThan", element, Lowering::Element(Op::AnyLessThan)),
                    op(
                        "anyLessThanOrEqualTo",
                        element,
                        Lowering::Element(Op::AnyLessThanOrEqual),
                    ),
                    op(
                        "anyGreaterThan",
                        element,
                        Lowering::Element(Op::AnyGreaterThan),
                    ),
                    op(
                        "anyGreaterThanOrEqualTo",
                        element,
                        Lowering::Element(Op::AnyGreaterThanOrEqual),
                    ),
                ]);
                ops
            }
            _ => Vec::new(),
        }
    }
}

/// Range columns: the range's own comparisons, containment, and `containsElement`.
#[derive(Debug)]
pub struct RangePlugin;

impl FilterPlugin for RangePlugin {
    fn name(&self) -> &'static str {
        "range"
    }

    fn operators(&self, _scalar: Scalar) -> Vec<Operator> {
        Vec::new()
    }

    fn kind_operators(&self, kind: FilterKind) -> Vec<Operator> {
        match kind {
            FilterKind::Range(_) => {
                let range = ValueType::Range;
                vec![
                    IS_NULL,
                    op("equalTo", range, Lowering::Range(Op::Equal)),
                    op("notEqualTo", range, Lowering::Range(Op::NotEqual)),
                    op("distinctFrom", range, Lowering::Range(Op::IsDistinctFrom)),
                    op(
                        "notDistinctFrom",
                        range,
                        Lowering::Range(Op::IsNotDistinctFrom),
                    ),
                    op("in", ValueType::RangeList, Lowering::RangeList(Op::In)),
                    op(
                        "notIn",
                        ValueType::RangeList,
                        Lowering::RangeList(Op::NotIn),
                    ),
                    op("lessThan", range, Lowering::Range(Op::LessThan)),
                    op(
                        "lessThanOrEqualTo",
                        range,
                        Lowering::Range(Op::LessThanOrEqual),
                    ),
                    op("greaterThan", range, Lowering::Range(Op::GreaterThan)),
                    op(
                        "greaterThanOrEqualTo",
                        range,
                        Lowering::Range(Op::GreaterThanOrEqual),
                    ),
                    op("contains", range, Lowering::Range(Op::Contains)),
                    op(
                        "containsElement",
                        ValueType::Scalar,
                        Lowering::Element(Op::Contains),
                    ),
                    op("containedBy", range, Lowering::Range(Op::ContainedBy)),
                    op("overlaps", range, Lowering::Range(Op::Overlaps)),
                    op("strictlyLeftOf", range, Lowering::Range(Op::StrictlyLeftOf)),
                    op(
                        "strictlyRightOf",
                        range,
                        Lowering::Range(Op::StrictlyRightOf),
                    ),
                    op(
                        "notExtendsRightOf",
                        range,
                        Lowering::Range(Op::NotExtendsRightOf),
                    ),
                    op(
                        "notExtendsLeftOf",
                        range,
                        Lowering::Range(Op::NotExtendsLeftOf),
                    ),
                    op("adjacentTo", range, Lowering::Range(Op::AdjacentTo)),
                ]
            }
            _ => Vec::new(),
        }
    }
}

/// `inet` and `cidr` columns. Values are `InternetAddress` strings.
#[derive(Debug)]
pub struct InetPlugin;

impl FilterPlugin for InetPlugin {
    fn name(&self) -> &'static str {
        "inet"
    }

    fn operators(&self, _scalar: Scalar) -> Vec<Operator> {
        Vec::new()
    }

    fn kind_operators(&self, kind: FilterKind) -> Vec<Operator> {
        match kind {
            FilterKind::Inet => {
                let text = ValueType::Scalar;
                let list = ValueType::ScalarList;
                vec![
                    IS_NULL,
                    op("equalTo", text, Lowering::Compare(Op::Equal)),
                    op("notEqualTo", text, Lowering::Compare(Op::NotEqual)),
                    op("distinctFrom", text, Lowering::Compare(Op::IsDistinctFrom)),
                    op(
                        "notDistinctFrom",
                        text,
                        Lowering::Compare(Op::IsNotDistinctFrom),
                    ),
                    op("lessThan", text, Lowering::Compare(Op::LessThan)),
                    op(
                        "lessThanOrEqualTo",
                        text,
                        Lowering::Compare(Op::LessThanOrEqual),
                    ),
                    op("greaterThan", text, Lowering::Compare(Op::GreaterThan)),
                    op(
                        "greaterThanOrEqualTo",
                        text,
                        Lowering::Compare(Op::GreaterThanOrEqual),
                    ),
                    op("in", list, Lowering::Compare(Op::In)),
                    op("notIn", list, Lowering::Compare(Op::NotIn)),
                    op("contains", text, Lowering::Compare(Op::NetContains)),
                    op(
                        "containsOrEqualTo",
                        text,
                        Lowering::Compare(Op::NetContainsOrEqual),
                    ),
                    op("containedBy", text, Lowering::Compare(Op::NetContainedBy)),
                    op(
                        "containedByOrEqualTo",
                        text,
                        Lowering::Compare(Op::NetContainedByOrEqual),
                    ),
                    op(
                        "containsOrContainedBy",
                        text,
                        Lowering::Compare(Op::Overlaps),
                    ),
                ]
            }
            _ => Vec::new(),
        }
    }
}

/// `tsvector` columns: equality only, with `TSVector` values. Full-text matching is the
/// `fulltext-filter` plugin's.
#[derive(Debug)]
pub struct TsVectorPlugin;

impl FilterPlugin for TsVectorPlugin {
    fn name(&self) -> &'static str {
        "tsvector"
    }

    fn operators(&self, _scalar: Scalar) -> Vec<Operator> {
        Vec::new()
    }

    fn kind_operators(&self, kind: FilterKind) -> Vec<Operator> {
        match kind {
            FilterKind::TsVector => vec![
                IS_NULL,
                EQUAL_TO,
                NOT_EQUAL_TO,
                DISTINCT_FROM,
                NOT_DISTINCT_FROM,
                IN,
                NOT_IN,
            ],
            _ => Vec::new(),
        }
    }
}

/// The operators shared by jsonb and hstore key lookups. `value` is the JSON-valued operator
/// (`jsonb` for jsonb, hstore for hstore) and `lowering` builds that value.
fn key_operators(value: ValueType, lowering: fn(Op) -> Lowering) -> Vec<Operator> {
    vec![
        IS_NULL,
        op("equalTo", value, lowering(Op::Equal)),
        op("notEqualTo", value, lowering(Op::NotEqual)),
        op("distinctFrom", value, lowering(Op::IsDistinctFrom)),
        op("notDistinctFrom", value, lowering(Op::IsNotDistinctFrom)),
        op("contains", value, lowering(Op::Contains)),
        op("containedBy", value, lowering(Op::ContainedBy)),
        op("containsKey", ValueType::Text, Lowering::Text(Op::HasKey)),
        op(
            "containsAllKeys",
            ValueType::ScalarList,
            Lowering::Array(Op::HasAllKeys),
        ),
        op(
            "containsAnyKeys",
            ValueType::ScalarList,
            Lowering::Array(Op::HasAnyKeys),
        ),
    ]
}

/// `jsonb` columns. `json` (not `jsonb`) has no containment or equality operators, so it is not
/// filterable.
#[derive(Debug)]
pub struct JsonbPlugin;

impl FilterPlugin for JsonbPlugin {
    fn name(&self) -> &'static str {
        "jsonb"
    }

    fn operators(&self, _scalar: Scalar) -> Vec<Operator> {
        Vec::new()
    }

    fn kind_operators(&self, kind: FilterKind) -> Vec<Operator> {
        match kind {
            FilterKind::Jsonb => key_operators(ValueType::Json, Lowering::Json),
            _ => Vec::new(),
        }
    }
}

/// `hstore` columns, which need the `hstore` extension. Values are JSON objects of strings.
#[derive(Debug)]
pub struct KeyValueHashPlugin;

impl FilterPlugin for KeyValueHashPlugin {
    fn name(&self) -> &'static str {
        "hstore"
    }

    fn operators(&self, _scalar: Scalar) -> Vec<Operator> {
        Vec::new()
    }

    fn kind_operators(&self, kind: FilterKind) -> Vec<Operator> {
        match kind {
            FilterKind::KeyValueHash => key_operators(ValueType::Json, Lowering::Hstore),
            _ => Vec::new(),
        }
    }
}

/// A PostGIS function or operator on a spatial column, with the name it is exposed under.
struct SpatialFilter {
    exposed: &'static str,
    sql: &'static str,
    operator: bool,
    /// Whether `geography` columns take it too. Other spatial operators are geometry only.
    geography: bool,
}

const fn function(exposed: &'static str, sql: &'static str, geography: bool) -> SpatialFilter {
    SpatialFilter {
        exposed,
        sql,
        operator: false,
        geography,
    }
}

const fn operator(exposed: &'static str, sql: &'static str, geography: bool) -> SpatialFilter {
    SpatialFilter {
        exposed,
        sql,
        operator: true,
        geography,
    }
}

/// The names of `postgraphile-plugin-connection-filter-postgis`.
const SPATIAL_FILTERS: &[SpatialFilter] = &[
    function("intersects3D", "ST_3DIntersects", false),
    function("contains", "ST_Contains", false),
    function("containsProperly", "ST_ContainsProperly", false),
    function("coveredBy", "ST_CoveredBy", true),
    function("covers", "ST_Covers", true),
    function("crosses", "ST_Crosses", false),
    function("disjoint", "ST_Disjoint", false),
    function("equals", "ST_Equals", false),
    function("intersects", "ST_Intersects", true),
    function("orderingEquals", "ST_OrderingEquals", false),
    function("overlaps", "ST_Overlaps", false),
    function("touches", "ST_Touches", false),
    function("within", "ST_Within", false),
    operator("exactlyEquals", "=", true),
    operator("bboxIntersects2D", "&&", true),
    operator("bboxIntersectsND", "&&&", false),
    operator("bboxOverlapsOrLeftOf", "&<", false),
    operator("bboxOverlapsOrBelow", "&<|", false),
    operator("bboxOverlapsOrRightOf", "&>", false),
    operator("bboxOverlapsOrAbove", "|&>", false),
    operator("bboxLeftOf", "<<", false),
    operator("bboxBelow", "<<|", false),
    operator("bboxRightOf", ">>", false),
    operator("bboxAbove", "|>>", false),
    operator("bboxContains", "~", false),
    operator("bboxEquals", "~=", false),
];

/// PostGIS relations on `geometry` and `geography` columns, as
/// `postgraphile-plugin-connection-filter-postgis` adds them: `intersects`, `within` and the other
/// `ST_*` functions, and the bounding-box operators. Each takes a GeoJSON value, which is read in the
/// column's SRID. Only columns typed by the `postgis` model plugin have a spatial kind.
#[derive(Debug)]
pub struct SpatialPlugin;

impl FilterPlugin for SpatialPlugin {
    fn name(&self) -> &'static str {
        "spatial"
    }

    fn operators(&self, _scalar: Scalar) -> Vec<Operator> {
        Vec::new()
    }

    fn kind_operators(&self, kind: FilterKind) -> Vec<Operator> {
        let FilterKind::Spatial(spatial) = kind else {
            return Vec::new();
        };
        let mut ops = vec![IS_NULL];
        ops.extend(
            SPATIAL_FILTERS
                .iter()
                .filter(|filter| filter.geography || spatial == SpatialKind::Geometry)
                .map(|filter| {
                    op(
                        filter.exposed,
                        ValueType::Scalar,
                        Lowering::Json(Op::Spatial {
                            name: filter.sql,
                            operator: filter.operator,
                        }),
                    )
                }),
        );
        ops
    }
}
