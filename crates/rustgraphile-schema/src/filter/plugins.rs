//! Built-in filter plugins. Each contributes operators to the `<Scalar>Filter`
//! inputs, and a custom plugin can be added or swapped in through `FilterConfig`.

use std::sync::Arc;

use rustgraphile_model::Scalar;
use rustgraphile_sql::Op;

use super::FilterKind;
use super::kinds::{
    ArrayPlugin, InetPlugin, JsonbPlugin, KeyValueHashPlugin, RangePlugin, TsVectorPlugin,
};
use super::operators::{
    DISTINCT_FROM, DISTINCT_FROM_INSENSITIVE, ENDS_WITH, ENDS_WITH_INSENSITIVE, EQUAL_TO,
    EQUAL_TO_INSENSITIVE, GREATER_THAN, GREATER_THAN_INSENSITIVE, GREATER_THAN_OR_EQUAL_TO,
    GREATER_THAN_OR_EQUAL_TO_INSENSITIVE, IN, IN_INSENSITIVE, INCLUDES, INCLUDES_INSENSITIVE,
    IS_NULL, LESS_THAN, LESS_THAN_INSENSITIVE, LESS_THAN_OR_EQUAL_TO,
    LESS_THAN_OR_EQUAL_TO_INSENSITIVE, LIKE, LIKE_INSENSITIVE, Lowering, NOT_DISTINCT_FROM,
    NOT_DISTINCT_FROM_INSENSITIVE, NOT_ENDS_WITH, NOT_ENDS_WITH_INSENSITIVE, NOT_EQUAL_TO,
    NOT_EQUAL_TO_INSENSITIVE, NOT_IN, NOT_IN_INSENSITIVE, NOT_INCLUDES, NOT_INCLUDES_INSENSITIVE,
    NOT_LIKE, NOT_LIKE_INSENSITIVE, NOT_STARTS_WITH, NOT_STARTS_WITH_INSENSITIVE, Operator,
    STARTS_WITH, STARTS_WITH_INSENSITIVE, ValueType,
};

/// A source of filter operators. Implementations decide which operators apply to
/// each scalar type.
pub trait FilterPlugin: Send + Sync + std::fmt::Debug {
    /// Identifies the plugin in debug output.
    fn name(&self) -> &'static str;

    /// Operators this plugin adds to the `<Scalar>Filter` input for `scalar`.
    fn operators(&self, scalar: Scalar) -> Vec<Operator>;

    /// Operators this plugin adds to the input of a non-scalar kind: arrays, ranges, inet, jsonb
    /// and hstore. Empty by default.
    fn kind_operators(&self, _kind: FilterKind) -> Vec<Operator> {
        Vec::new()
    }
}

/// Equality, ordering and membership. Booleans only support equality.
#[derive(Debug)]
pub struct ComparisonPlugin;

impl FilterPlugin for ComparisonPlugin {
    fn name(&self) -> &'static str {
        "comparison"
    }

    fn operators(&self, scalar: Scalar) -> Vec<Operator> {
        match scalar {
            Scalar::Boolean => vec![EQUAL_TO, NOT_EQUAL_TO, DISTINCT_FROM, NOT_DISTINCT_FROM],
            _ => vec![
                EQUAL_TO,
                NOT_EQUAL_TO,
                DISTINCT_FROM,
                NOT_DISTINCT_FROM,
                LESS_THAN,
                LESS_THAN_OR_EQUAL_TO,
                GREATER_THAN,
                GREATER_THAN_OR_EQUAL_TO,
                IN,
                NOT_IN,
            ],
        }
    }
}

/// `isNull` for every scalar.
#[derive(Debug)]
pub struct NullPlugin;

impl FilterPlugin for NullPlugin {
    fn name(&self) -> &'static str {
        "null"
    }

    fn operators(&self, _scalar: Scalar) -> Vec<Operator> {
        vec![IS_NULL]
    }
}

/// Pattern matching on strings: `like`, `includes`, `startsWith` and `endsWith`, each with
/// case-insensitive and negated forms. Expensive on large tables, so this is the first plugin to
/// drop when limiting filter cost.
#[derive(Debug)]
pub struct PatternPlugin;

impl FilterPlugin for PatternPlugin {
    fn name(&self) -> &'static str {
        "pattern"
    }

    fn operators(&self, scalar: Scalar) -> Vec<Operator> {
        match scalar {
            Scalar::String => vec![
                LIKE,
                NOT_LIKE,
                LIKE_INSENSITIVE,
                NOT_LIKE_INSENSITIVE,
                INCLUDES,
                NOT_INCLUDES,
                INCLUDES_INSENSITIVE,
                NOT_INCLUDES_INSENSITIVE,
                STARTS_WITH,
                NOT_STARTS_WITH,
                STARTS_WITH_INSENSITIVE,
                NOT_STARTS_WITH_INSENSITIVE,
                ENDS_WITH,
                NOT_ENDS_WITH,
                ENDS_WITH_INSENSITIVE,
                NOT_ENDS_WITH_INSENSITIVE,
            ],
            _ => vec![],
        }
    }
}

/// Case-insensitive comparisons for strings. The planner folds both sides with `lower()`, except on
/// `citext` columns, which already compare case-insensitively.
#[derive(Debug)]
pub struct CaseInsensitivePlugin;

impl FilterPlugin for CaseInsensitivePlugin {
    fn name(&self) -> &'static str {
        "case-insensitive"
    }

    fn operators(&self, scalar: Scalar) -> Vec<Operator> {
        match scalar {
            Scalar::String => vec![
                EQUAL_TO_INSENSITIVE,
                NOT_EQUAL_TO_INSENSITIVE,
                DISTINCT_FROM_INSENSITIVE,
                NOT_DISTINCT_FROM_INSENSITIVE,
                LESS_THAN_INSENSITIVE,
                LESS_THAN_OR_EQUAL_TO_INSENSITIVE,
                GREATER_THAN_INSENSITIVE,
                GREATER_THAN_OR_EQUAL_TO_INSENSITIVE,
                IN_INSENSITIVE,
                NOT_IN_INSENSITIVE,
            ],
            _ => vec![],
        }
    }
}

/// A filter plugin for comparison operators, without writing a [`FilterPlugin`] by hand. Each
/// `(exposed name, op)` pair adds an operator that compares the column with its value for `scalars`.
///
/// ```ignore
/// config.plugins.push(Arc::new(CompareFilterPlugin::new(
///     "different-from",
///     &[Scalar::String, Scalar::Int],
///     &[("differentFrom", Op::NotEqual)],
/// )));
/// ```
#[derive(Debug, Clone)]
pub struct CompareFilterPlugin {
    name: &'static str,
    scalars: Vec<Scalar>,
    operators: Vec<(&'static str, Op)>,
}

impl CompareFilterPlugin {
    pub fn new(name: &'static str, scalars: &[Scalar], operators: &[(&'static str, Op)]) -> Self {
        Self {
            name,
            scalars: scalars.to_vec(),
            operators: operators.to_vec(),
        }
    }
}

impl FilterPlugin for CompareFilterPlugin {
    fn name(&self) -> &'static str {
        self.name
    }

    fn operators(&self, scalar: Scalar) -> Vec<Operator> {
        if !self.scalars.contains(&scalar) {
            return Vec::new();
        }
        self.operators
            .iter()
            .map(|(exposed, op)| Operator {
                name: exposed,
                value: ValueType::Scalar,
                lowering: Lowering::Compare(*op),
            })
            .collect()
    }
}

/// The plugins every schema starts with.
pub fn builtin_plugins() -> Vec<Arc<dyn FilterPlugin>> {
    vec![
        Arc::new(ComparisonPlugin),
        Arc::new(NullPlugin),
        Arc::new(PatternPlugin),
        Arc::new(CaseInsensitivePlugin),
        Arc::new(ArrayPlugin),
        Arc::new(RangePlugin),
        Arc::new(InetPlugin),
        Arc::new(TsVectorPlugin),
        Arc::new(JsonbPlugin),
        Arc::new(KeyValueHashPlugin),
    ]
}
