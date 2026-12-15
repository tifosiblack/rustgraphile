//! `filter:` arguments for connections, built from pluggable operators, as
//! `postgraphile-plugin-connection-filter` does.
//!
//! Each scalar a resource filter compares gets a `<Scalar>Filter` input whose fields
//! are the operators the configured plugins contribute, filtered by
//! `allowed_operators` and renamed by `operator_names`. A resource gets a
//! `<Type>Filter` input with one field per filterable column and computed column,
//! relation fields when `relations` is on, and `and`/`or`/`not` when
//! `logical_operators` is on. A resource with nothing to filter on has no input.

pub mod kinds;
pub mod operators;
pub mod plugins;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use async_graphql::dynamic::{InputObject, InputValue, TypeRef};
use rustgraphile_model::{
    Codec, Model, ModelField, ModelFunction, ModelResource, Relation, RelationKind, Scalar,
    SpatialKind,
};
use rustgraphile_sql::{
    AggregateCondition, AggregateFunction, COLUMN_AGGREGATES, Filter, Op, Param, Quantifier,
};

use crate::types;
use serde_json::{Map, Value};

pub use operators::{Lowering, Operator, ValueType};
pub use plugins::{
    CompareFilterPlugin, ComparisonPlugin, FilterPlugin, NullPlugin, PatternPlugin,
    SqlFilterPlugin, builtin_plugins,
};

/// Scalars that can get a `<Scalar>Filter` input. JSON and bytes have no useful
/// comparison semantics.
const FILTER_SCALARS: &[Scalar] = &[
    Scalar::Int,
    Scalar::BigInt,
    Scalar::BigFloat,
    Scalar::Float,
    Scalar::Boolean,
    Scalar::String,
    Scalar::Uuid,
    Scalar::Datetime,
    Scalar::Date,
    Scalar::Time,
    Scalar::Interval,
];

/// Scalars with a range type that can be filtered (`int4range`, `tsrange`, ...).
const RANGE_SCALARS: &[Scalar] = &[
    Scalar::Int,
    Scalar::BigInt,
    Scalar::BigFloat,
    Scalar::Datetime,
    Scalar::Date,
];

/// The shape of a filterable column. Each kind has its own `<…>Filter` input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterKind {
    /// A scalar column, e.g. `int4` or `text`.
    Scalar(Scalar),
    /// An array of a filterable scalar, e.g. `int4[]`.
    Array(Scalar),
    /// A range over a scalar, e.g. `int4range`.
    Range(Scalar),
    /// `inet` or `cidr`.
    Inet,
    /// `jsonb`.
    Jsonb,
    /// `hstore`.
    KeyValueHash,
    /// `tsvector`, for full-text search.
    TsVector,
    /// A PostGIS `geometry` or `geography` column. Its operators take GeoJSON values.
    Spatial(SpatialKind),
}

impl FilterKind {
    /// The scalar whose type the kind's values use. `None` for kinds without one.
    fn element_scalar(self) -> Option<Scalar> {
        match self {
            FilterKind::Scalar(s) | FilterKind::Array(s) | FilterKind::Range(s) => Some(s),
            FilterKind::Inet
            | FilterKind::Jsonb
            | FilterKind::KeyValueHash
            | FilterKind::TsVector
            | FilterKind::Spatial(_) => None,
        }
    }

    /// The scalar that ordinary values of this kind are read as. Inet, jsonb and hstore keys are
    /// sent as strings.
    fn value_scalar(self) -> Scalar {
        self.element_scalar().unwrap_or(Scalar::String)
    }

    /// The GraphQL type of this kind's values, e.g. `InternetAddress` for inet.
    fn value_type_name(self) -> &'static str {
        match self {
            FilterKind::Inet => Scalar::Inet.graphql_name(),
            FilterKind::TsVector => "TSVector",
            FilterKind::Spatial(_) => crate::spatial::GEOJSON,
            other => other.value_scalar().graphql_name(),
        }
    }

    /// Whether columns of this kind are filterable without `@behavior +filterBy`. As in
    /// PostGraphile, `jsonb` and `hstore` have no natural equality, so they are not.
    fn filterable_by_default(self) -> bool {
        !matches!(self, FilterKind::Jsonb | FilterKind::KeyValueHash)
    }
}

/// Configuration for filters. The defaults expose every built-in operator with
/// `and`/`or`/`not`, and reject `null` and `{}` inputs as ambiguous.
#[derive(Debug, Clone)]
pub struct FilterConfig {
    /// Whether filter inputs are generated at all. The `filter` plugin turns this on.
    pub enabled: bool,
    /// Plugins contributing operators, in order. Duplicate operators are merged.
    pub plugins: Vec<Arc<dyn FilterPlugin>>,
    /// Restricts filtering to these scalars. `None` means all filterable scalars.
    pub allowed_scalars: Option<Vec<Scalar>>,
    /// Restricts filtering to these canonical operator names. `None` means all.
    pub allowed_operators: Option<Vec<String>>,
    /// Exposed names by canonical name, e.g. `equalTo` → `eq`.
    pub operator_names: BTreeMap<String, String>,
    /// Whether `and`, `or` and `not` are available.
    pub logical_operators: bool,
    /// Whether to filter through relations: `some`/`every`/`none` for lists, a nested
    /// filter for single rows, and `<relation>Exists`. On by default, as in the plugin
    /// for PostGraphile v5.
    pub relations: bool,
    /// Whether `null` is accepted and ignored in filter inputs. It never means SQL `NULL`.
    pub allow_null_input: bool,
    /// Whether `{}` is accepted and treated as "no condition".
    pub allow_empty_object_input: bool,
}

impl Default for FilterConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            plugins: builtin_plugins(),
            allowed_scalars: None,
            allowed_operators: None,
            operator_names: BTreeMap::new(),
            logical_operators: true,
            relations: true,
            allow_null_input: false,
            allow_empty_object_input: false,
        }
    }
}

/// The filter inputs and parser for one schema, computed from a [`FilterConfig`].
#[derive(Debug)]
pub struct FilterSchema {
    config: FilterConfig,
    /// Each filterable kind with the operators it supports, in plugin order.
    kinds: Vec<(FilterKind, Vec<Operator>)>,
    /// Set by `order-by-related`; `None` leaves related sort values out of `orderBy`.
    related_order: Option<crate::order::RelatedOrderOptions>,
    /// Set by `aggregates`: `orderBy` gains the aggregates of to-many relations, and to-many
    /// relation filters gain `aggregates`.
    aggregates: bool,
    /// Extra `orderBy` values, from `SchemaOptions::order_by`.
    order_plugins: Vec<Arc<dyn crate::order::OrderByPlugin>>,
    /// The tables with a filter input, by schema, computed once from the model on first use.
    /// Schema building and every filter argument ask, often for the same tables.
    with_input: OnceLock<HashMap<String, HashSet<String>>>,
}

/// The name of a resource's filter input type, e.g. `UserFilter`.
pub fn resource_type_name(resource: &ModelResource) -> String {
    format!("{}Filter", resource.type_name)
}

impl FilterSchema {
    pub fn new(config: &FilterConfig) -> Self {
        let candidates = FILTER_SCALARS
            .iter()
            .flat_map(|s| [FilterKind::Scalar(*s), FilterKind::Array(*s)])
            .chain(RANGE_SCALARS.iter().map(|s| FilterKind::Range(*s)))
            .chain([
                FilterKind::Inet,
                FilterKind::Jsonb,
                FilterKind::KeyValueHash,
                FilterKind::TsVector,
                FilterKind::Spatial(SpatialKind::Geometry),
                FilterKind::Spatial(SpatialKind::Geography),
            ]);
        let kinds = candidates
            .filter(|kind| {
                kind.element_scalar().is_none_or(|scalar| {
                    config
                        .allowed_scalars
                        .as_ref()
                        .is_none_or(|allowed| allowed.contains(&scalar))
                })
            })
            .filter_map(|kind| {
                let mut ops: Vec<Operator> = Vec::new();
                for plugin in &config.plugins {
                    let offered = match kind {
                        FilterKind::Scalar(scalar) => plugin.operators(scalar),
                        other => plugin.kind_operators(other),
                    };
                    for op in offered {
                        let allowed = config
                            .allowed_operators
                            .as_ref()
                            .is_none_or(|names| names.iter().any(|n| n == op.name));
                        if allowed && !ops.iter().any(|o| o.name == op.name) {
                            ops.push(op);
                        }
                    }
                }
                (!ops.is_empty()).then_some((kind, ops))
            })
            .collect();
        Self {
            config: config.clone(),
            kinds,
            related_order: None,
            aggregates: false,
            order_plugins: Vec::new(),
            with_input: OnceLock::new(),
        }
    }

    /// Enables related sort values in `orderBy` (`order-by-related`).
    pub fn with_related_order(
        mut self,
        options: Option<crate::order::RelatedOrderOptions>,
    ) -> Self {
        self.related_order = options;
        self
    }

    /// Enables aggregate sort values in `orderBy` and aggregate filters on to-many relations
    /// (`aggregates`).
    pub fn with_aggregates(mut self, enabled: bool) -> Self {
        self.aggregates = enabled;
        self
    }

    /// Adds the `orderBy` values of `plugins`, after the generated ones.
    pub fn with_order_plugins(
        mut self,
        plugins: Vec<Arc<dyn crate::order::OrderByPlugin>>,
    ) -> Self {
        self.order_plugins = plugins;
        self
    }

    pub(crate) fn order_plugins(&self) -> &[Arc<dyn crate::order::OrderByPlugin>] {
        &self.order_plugins
    }

    pub fn aggregates(&self) -> bool {
        self.aggregates
    }

    pub fn related_order(&self) -> Option<crate::order::RelatedOrderOptions> {
        self.related_order
    }

    /// The kinds some resource filter compares, in the order the schema knows them. As in
    /// PostGraphile, only these get a `<…>Filter` input.
    fn used_kinds(&self, model: &Model) -> Vec<FilterKind> {
        if !self.config.enabled {
            return Vec::new();
        }
        let mut used: Vec<FilterKind> = Vec::new();
        for resource in model.resources.iter().filter(|r| self.has_input(model, r)) {
            for (_, kind) in self.subjects(resource) {
                if !used.contains(&kind) {
                    used.push(kind);
                }
            }
            if self.is_aggregate_target(model, resource) {
                for function in COLUMN_AGGREGATES {
                    for subject in self.aggregate_subjects(resource, function) {
                        if !used.contains(&subject.kind) {
                            used.push(subject.kind);
                        }
                    }
                }
            }
        }
        self.kinds
            .iter()
            .map(|(kind, _)| *kind)
            .filter(|kind| used.contains(kind))
            .collect()
    }

    /// The range scalars the filters compare, whose range inputs the schema must have.
    pub fn range_scalars(&self, model: &Model) -> Vec<Scalar> {
        self.used_kinds(model)
            .into_iter()
            .filter_map(|kind| match kind {
                FilterKind::Range(scalar) => Some(scalar),
                _ => None,
            })
            .collect()
    }

    /// The custom scalars the filter inputs take, e.g. `TSVector` for `TSVectorFilter`.
    pub fn value_scalars(&self, model: &Model) -> Vec<&'static str> {
        let mut names = Vec::new();
        for kind in self.used_kinds(model) {
            for op in self.ops(kind) {
                let name = match op.value {
                    ValueType::Scalar | ValueType::ScalarList => kind.value_type_name(),
                    ValueType::Json => "JSON",
                    _ => continue,
                };
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        names
    }

    /// The filter inputs for the kinds some resource filter compares.
    pub fn scalar_inputs(&self, model: &Model) -> Vec<InputObject> {
        self.used_kinds(model)
            .into_iter()
            .map(|kind| {
                let type_name = filter_type_name(kind);
                let described = match kind {
                    FilterKind::Array(_) => format!("{} List", kind.value_type_name()),
                    _ => type_name.trim_end_matches("Filter").to_owned(),
                };
                let input = InputObject::new(&type_name).description(format!(
                    "A filter to be used against {described} fields. All fields are combined with a logical ‘and.’"
                ));
                self.ops(kind).iter().fold(input, |input, op| {
                    let field = InputValue::new(self.exposed_name(op), value_type(op.value, kind));
                    input.field(match operator_description(kind, op.name) {
                        Some(description) => field.description(description),
                        None => field,
                    })
                })
            })
            .collect()
    }

    /// The `<Type>Filter` input for `resource`, or `None` when it has nothing to filter on.
    pub fn resource_input(&self, model: &Model, resource: &ModelResource) -> Option<InputObject> {
        if !self.has_input(model, resource) {
            return None;
        }
        let mut fields: Vec<InputValue> = self
            .subjects(resource)
            .into_iter()
            .map(|(subject, kind)| {
                InputValue::new(subject.name(), TypeRef::named(filter_type_name(kind))).description(
                    format!("Filter by the object’s `{}` field.", subject.name()),
                )
            })
            .collect();
        for (relation, target) in self.included_relations(model, resource) {
            let field = &relation.field_name;
            let by_relation = format!("Filter by the object’s `{field}` relation.");
            match relation.kind {
                RelationKind::BackwardMany => {
                    fields.push(
                        InputValue::new(field, TypeRef::named(to_many_type_name(resource, target)))
                            .description(by_relation),
                    );
                    fields.push(
                        InputValue::new(format!("{field}Exist"), TypeRef::named(TypeRef::BOOLEAN))
                            .description(format!("Some related `{field}` exist.")),
                    );
                }
                _ => {
                    fields.push(
                        InputValue::new(field, TypeRef::named(resource_type_name(target)))
                            .description(by_relation),
                    );
                    if self.has_exists_field(resource, relation) {
                        fields.push(
                            InputValue::new(
                                format!("{field}Exists"),
                                TypeRef::named(TypeRef::BOOLEAN),
                            )
                            .description(format!("A related `{field}` exists.")),
                        );
                    }
                }
            }
        }
        let name = resource_type_name(resource);
        let mut input = fields.into_iter().fold(
            InputObject::new(&name).description(format!(
                "A filter to be used against `{}` object types. All fields are combined with a logical ‘and.’",
                resource.type_name
            )),
            InputObject::field,
        );
        if self.config.logical_operators {
            let list = TypeRef::List(Box::new(TypeRef::named_nn(&name)));
            input = input
                .field(
                    InputValue::new("and", list.clone())
                        .description("Checks for all expressions in this list."),
                )
                .field(
                    InputValue::new("or", list)
                        .description("Checks for any expressions in this list."),
                )
                .field(
                    InputValue::new("not", TypeRef::named(&name))
                        .description("Negates the expression."),
                );
        }
        Some(input)
    }

    /// The `<Type>ToMany<Target>Filter` inputs for `resource`'s list relations.
    pub fn relation_inputs(&self, model: &Model, resource: &ModelResource) -> Vec<InputObject> {
        if !self.has_input(model, resource) {
            return Vec::new();
        }
        let mut names = Vec::new();
        let mut inputs = Vec::new();
        for (relation, target) in self.included_relations(model, resource) {
            let name = to_many_type_name(resource, target);
            if relation.kind != RelationKind::BackwardMany || names.contains(&name) {
                continue;
            }
            let target_filter = resource_type_name(target);
            let described = |key: &str, quantifier: &str| {
                InputValue::new(key, TypeRef::named(&target_filter)).description(format!(
                    "{quantifier} related `{}` matches the filter criteria. All fields are combined with a logical ‘and.’",
                    target.type_name
                ))
            };
            let mut input = InputObject::new(&name)
                .description(format!(
                    "A filter to be used against many `{}` object types. All fields are combined with a logical ‘and.’",
                    target.type_name
                ))
                .field(described("every", "Every"))
                .field(described("some", "Some"))
                .field(described("none", "No"));
            if self.has_aggregate_filter(target) {
                input = input.field(
                    InputValue::new(
                        "aggregates",
                        TypeRef::named(aggregates_filter_type_name(target)),
                    )
                    .description(format!(
                        "Aggregates across related `{}` match the filter criteria.",
                        target.type_name
                    )),
                );
            }
            inputs.push(input);
            names.push(name);
        }
        inputs
    }

    /// `<Type>AggregatesFilter` and its `<Type><Function>AggregateFilter` inputs, when a to-many
    /// relation filter reaches `resource` (`aggregates` with `filter`), as
    /// `@graphile/pg-aggregates` names them. Functions with no column to compare have no input.
    pub fn aggregate_inputs(&self, model: &Model, resource: &ModelResource) -> Vec<InputObject> {
        if !self.is_aggregate_target(model, resource) {
            return Vec::new();
        }
        let type_name = &resource.type_name;
        let mut container = InputObject::new(aggregates_filter_type_name(resource))
            .description(format!(
                "A filter to be used against aggregates of `{type_name}` object types."
            ))
            .field(
                InputValue::new("filter", TypeRef::named(resource_type_name(resource))).description(
                    format!(
                        "A filter that must pass for the relevant `{type_name}` object to be included within the aggregate."
                    ),
                ),
            );
        let mut inputs = Vec::new();
        for function in COLUMN_AGGREGATES {
            if !resource.behavior.allows(&format!(
                "{}:resource:aggregates:filterBy",
                function.graphql_name()
            )) {
                continue;
            }
            let subjects = self.aggregate_subjects(resource, function);
            if subjects.is_empty() {
                continue;
            }
            let name = format!(
                "{type_name}{}AggregateFilter",
                rustgraphile_model::pascal_case(function.graphql_name())
            );
            inputs.push(subjects.iter().fold(InputObject::new(&name), |input, s| {
                input.field(InputValue::new(
                    s.subject.name(),
                    TypeRef::named(filter_type_name(s.kind)),
                ))
            }));
            container = container.field(
                InputValue::new(function.graphql_name(), TypeRef::named(&name)).description(
                    format!(
                        "{} aggregate over matching `{type_name}` objects.",
                        crate::aggregates::human_label(function)
                    ),
                ),
            );
        }
        inputs.insert(0, container);
        inputs
    }

    /// Whether to-many relation filters reaching `resource` can filter on its aggregates. As in
    /// `@graphile/pg-aggregates`, `-aggregates:filterBy` turns this off, but `-aggregates` doesn't.
    fn has_aggregate_filter(&self, resource: &ModelResource) -> bool {
        self.aggregates
            && crate::aggregates::aggregatable_resource(resource)
            && resource.behavior.allows("resource:aggregates:filterBy")
    }

    /// Whether `resource` gets aggregate filter inputs: a to-many relation filter reaches it.
    fn is_aggregate_target(&self, model: &Model, resource: &ModelResource) -> bool {
        self.has_aggregate_filter(resource)
            && self.has_input(model, resource)
            && model
                .resources
                .iter()
                .filter(|r| r.behavior.select && self.has_input(model, r))
                .any(|r| {
                    self.included_relations(model, r)
                        .into_iter()
                        .any(|(relation, target)| {
                            relation.kind == RelationKind::BackwardMany
                                && std::ptr::eq(target, resource)
                        })
                })
    }

    /// The columns and computed columns an aggregate filter compares for `function`, with the
    /// kind, codec and SQL type of the aggregate's result. As in `@graphile/pg-aggregates`,
    /// columns need `<function>:attribute:aggregate:filterBy` (by default, an index), and computed
    /// columns need only a scalar result the function applies to.
    fn aggregate_subjects<'a>(
        &self,
        resource: &'a ModelResource,
        function: AggregateFunction,
    ) -> Vec<AggregateSubject<'a>> {
        let inherited = resource
            .relational_base
            .as_ref()
            .map(|base| base.inherited.as_slice())
            .unwrap_or_default();
        let column_behavior = format!("{}:attribute:aggregate:filterBy", function.graphql_name());
        let columns = resource
            .fields
            .iter()
            .filter(|f| !inherited.contains(&f.column))
            .filter(|f| f.behavior.matches(&column_behavior).unwrap_or(f.indexed))
            .map(Subject::Column);
        let computed = resource
            .computed
            .iter()
            .filter(|f| !f.returns_set && !f.returns_void && callable_with_row(f))
            .filter(|f| !matches!(f.return_codec, Codec::Composite(_)))
            .map(Subject::Computed);
        columns
            .chain(computed)
            .filter_map(|subject| {
                let codec = function.result_codec(subject.codec())?;
                let pg_type = result_pg_type(subject.codec(), &codec, subject.pg_type());
                let kind = kind_of(&codec, &pg_type)?;
                (!self.ops(kind).is_empty()).then_some(AggregateSubject {
                    subject,
                    kind,
                    codec,
                    pg_type,
                })
            })
            .collect()
    }

    /// Turns a `filter` argument into a planner filter. `null` means no filter.
    pub fn parse(
        &self,
        model: &Model,
        resource: &ModelResource,
        value: &Value,
    ) -> Result<Option<Filter>, String> {
        if value.is_null() {
            return Ok(None);
        }
        self.parse_object(model, resource, value, "filter")
            .map(Some)
    }

    fn exposed_name<'a>(&'a self, op: &'a Operator) -> &'a str {
        self.config
            .operator_names
            .get(op.name)
            .map_or(op.name, String::as_str)
    }

    fn ops(&self, kind: FilterKind) -> &[Operator] {
        self.kinds
            .iter()
            .find(|(k, _)| *k == kind)
            .map_or(&[], |(_, ops)| ops.as_slice())
    }

    /// The kind of a column or computed column, when it can be filtered on. A `@behavior` with
    /// `filterBy` decides; otherwise the column needs an index under the index policy, and
    /// `jsonb` and `hstore` are left out because they have no natural equality, as in PostGraphile.
    fn subject_kind(&self, subject: Subject<'_>) -> Option<FilterKind> {
        let kind = kind_of(subject.codec(), subject.pg_type())?;
        let allowed = match subject.behavior().filter_by {
            Some(allowed) => allowed,
            None => subject.indexed() && kind.filterable_by_default(),
        };
        (allowed && !self.ops(kind).is_empty()).then_some(kind)
    }

    /// The columns and computed columns a resource's filter has a field for, with their kinds.
    /// Computed columns qualify when they return a filterable scalar, as in PostGraphile.
    fn subjects<'a>(&self, resource: &'a ModelResource) -> Vec<(Subject<'a>, FilterKind)> {
        self.subject_iter(resource).collect()
    }

    /// Whether `resource` has a column or computed column to filter on.
    fn has_subject(&self, resource: &ModelResource) -> bool {
        self.subject_iter(resource).next().is_some()
    }

    fn subject_iter<'s, 'a>(
        &'s self,
        resource: &'a ModelResource,
    ) -> impl Iterator<Item = (Subject<'a>, FilterKind)> + use<'s, 'a> {
        let inherited = resource
            .relational_base
            .as_ref()
            .map(|base| base.inherited.as_slice())
            .unwrap_or_default();
        let columns = resource
            .fields
            .iter()
            .filter(|field| !inherited.contains(&field.column))
            .map(Subject::Column);
        let computed = resource
            .computed
            .iter()
            .filter(|f| f.behavior.select && !f.returns_set && !f.returns_void)
            .filter(|f| callable_with_row(f))
            .filter(|f| !matches!(f.return_codec, Codec::Composite(_)))
            .map(Subject::Computed);
        columns
            .chain(computed)
            .filter_map(|subject| self.subject_kind(subject).map(|kind| (subject, kind)))
    }

    /// Whether `resource` has a filter input: it can filter on a column, or through relations
    /// on a related table that can. `and`, `or` and `not` alone do not make an input.
    fn has_input(&self, model: &Model, resource: &ModelResource) -> bool {
        let with_input = self.with_input.get_or_init(|| {
            let mut with_input: HashMap<String, HashSet<String>> = HashMap::new();
            for r in model.resources.iter().filter(|r| self.find_input(model, r)) {
                with_input
                    .entry(r.schema.clone())
                    .or_default()
                    .insert(r.table.clone());
            }
            with_input
        });
        with_input
            .get(&resource.schema)
            .is_some_and(|tables| tables.contains(&resource.table))
    }

    fn find_input(&self, model: &Model, resource: &ModelResource) -> bool {
        if !self.config.enabled || !self.filterable_resource(resource) {
            return false;
        }
        let mut seen: Vec<&ModelResource> = vec![resource];
        let mut next = 0;
        while let Some(current) = seen.get(next).copied() {
            next += 1;
            if self.has_subject(current) {
                return true;
            }
            if !self.config.relations {
                continue;
            }
            for relation in filter_relations(current) {
                let Some(target) = model.resource(&relation.target_schema, &relation.target_table)
                else {
                    continue;
                };
                if self.filterable_resource(target)
                    && !seen.iter().any(|r| std::ptr::eq(*r, target))
                {
                    seen.push(target);
                }
            }
        }
        false
    }

    fn filterable_resource(&self, resource: &ModelResource) -> bool {
        resource.behavior.select && resource.behavior.filter_by != Some(false)
    }

    /// Relations that can be filtered on. Both ends need a filter input.
    fn included_relations<'a>(
        &self,
        model: &'a Model,
        resource: &'a ModelResource,
    ) -> Vec<(&'a Relation, &'a ModelResource)> {
        if !self.config.relations {
            return Vec::new();
        }
        filter_relations(resource)
            .filter_map(|relation| {
                let target = model.resource(&relation.target_schema, &relation.target_table)?;
                self.has_input(model, target).then_some((relation, target))
            })
            .collect()
    }

    /// A single-row relation gets `<field>Exists` when it can be missing: always for a backward
    /// relation, and for a forward one when a key column is nullable.
    fn has_exists_field(&self, resource: &ModelResource, relation: &Relation) -> bool {
        match relation.kind {
            RelationKind::BackwardOne => true,
            RelationKind::Forward => relation.local_columns.iter().any(|column| {
                resource
                    .fields
                    .iter()
                    .find(|f| &f.column == column)
                    .is_none_or(|f| f.nullable)
            }),
            RelationKind::BackwardMany | RelationKind::ManyToMany => false,
        }
    }

    fn operator(&self, kind: FilterKind, exposed: &str) -> Result<Operator, String> {
        self.ops(kind)
            .iter()
            .find(|op| self.exposed_name(op) == exposed)
            .copied()
            .ok_or_else(|| format!("unknown filter operator `{exposed}`"))
    }

    /// An object-valued input. `None` means the object carries no condition.
    fn object<'a>(
        &self,
        value: &'a Value,
        context: &str,
    ) -> Result<Option<&'a Map<String, Value>>, String> {
        match value {
            Value::Null if self.config.allow_null_input => Ok(None),
            Value::Null => Err(format!("`{context}` may not be null")),
            Value::Object(map) if map.is_empty() && self.config.allow_empty_object_input => {
                Ok(None)
            }
            Value::Object(map) if map.is_empty() => {
                Err(format!("`{context}` may not be an empty object"))
            }
            Value::Object(map) => Ok(Some(map)),
            other => Err(format!("`{context}` expects an object, got {other}")),
        }
    }

    fn list<'a>(&self, value: &'a Value, context: &str) -> Result<Option<&'a [Value]>, String> {
        match value {
            Value::Null if self.config.allow_null_input => Ok(None),
            Value::Null => Err(format!("`{context}` may not be null")),
            Value::Array(items) => Ok(Some(items)),
            // GraphQL input coercion: a single value stands for a list of one item.
            item => Ok(Some(std::slice::from_ref(item))),
        }
    }

    fn parse_object(
        &self,
        model: &Model,
        resource: &ModelResource,
        value: &Value,
        context: &str,
    ) -> Result<Filter, String> {
        match self.object(value, context)? {
            Some(map) => self.parse_map(model, resource, map),
            None => Ok(Filter::And(Vec::new())),
        }
    }

    fn parse_map(
        &self,
        model: &Model,
        resource: &ModelResource,
        map: &Map<String, Value>,
    ) -> Result<Filter, String> {
        let mut parts = Vec::new();
        for (key, value) in map {
            match key.as_str() {
                "and" | "or" if self.config.logical_operators => {
                    let Some(items) = self.list(value, key)? else {
                        continue;
                    };
                    let subs = items
                        .iter()
                        .map(|item| self.parse_object(model, resource, item, key))
                        .collect::<Result<Vec<_>, _>>()?;
                    parts.push(if key == "and" {
                        Filter::And(subs)
                    } else {
                        Filter::Or(subs)
                    });
                }
                "not" if self.config.logical_operators => {
                    if let Some(map) = self.object(value, key)? {
                        parts.push(Filter::Not(Box::new(self.parse_map(model, resource, map)?)));
                    }
                }
                name => parts.extend(self.parse_field(model, resource, name, value)?),
            }
        }
        Ok(Filter::And(parts))
    }

    /// A column, computed column or relation field. Columns take precedence over relations of
    /// the same name.
    fn parse_field(
        &self,
        model: &Model,
        resource: &ModelResource,
        name: &str,
        value: &Value,
    ) -> Result<Vec<Filter>, String> {
        if let Some((subject, kind)) = self
            .subjects(resource)
            .into_iter()
            .find(|(subject, _)| subject.name() == name)
        {
            let Some(operators) = self.object(value, name)? else {
                return Ok(Vec::new());
            };
            let mut parts = Vec::new();
            for (exposed, operand) in operators {
                let op = self.operator(kind, exposed)?;
                if operand.is_null() {
                    if self.config.allow_null_input {
                        continue;
                    }
                    return Err(format!("`{exposed}` may not be null"));
                }
                parts.push(lower(op, operand, subject)?);
            }
            return Ok(parts);
        }
        if resource.fields.iter().any(|f| f.name == name) {
            return Err(format!("`{name}` cannot be filtered"));
        }
        for (relation, target) in self.included_relations(model, resource) {
            if relation.field_name == name {
                return self.parse_relation(model, relation, target, value, name);
            }
            let exists = match relation.kind {
                RelationKind::BackwardMany => format!("{}Exist", relation.field_name) == name,
                _ => {
                    self.has_exists_field(resource, relation)
                        && format!("{}Exists", relation.field_name) == name
                }
            };
            if exists {
                return self.parse_exists(relation, target, value, name);
            }
        }
        Err(format!("unknown filter field `{name}`"))
    }

    /// An `aggregates` relation filter: `filter` selects the related rows to aggregate, and each
    /// function's fields compare that function's result over them. As in
    /// `@graphile/pg-aggregates`, `null` and `{}` mean no condition down to the operators.
    fn parse_aggregates(
        &self,
        model: &Model,
        target: &ModelResource,
        map: &Map<String, Value>,
    ) -> Result<(Filter, Vec<AggregateCondition>), String> {
        let mut inner = Filter::And(Vec::new());
        let mut conditions = Vec::new();
        for (key, value) in map {
            if key == "filter" {
                if let Some(map) = aggregate_object(value, key)? {
                    inner = self.parse_map(model, target, map)?;
                }
                continue;
            }
            let function = COLUMN_AGGREGATES
                .into_iter()
                .find(|f| f.graphql_name() == key)
                .ok_or_else(|| format!("unknown aggregate filter `{key}`"))?;
            let Some(fields) = aggregate_object(value, key)? else {
                continue;
            };
            let subjects = self.aggregate_subjects(target, function);
            for (name, operators) in fields {
                let subject = subjects
                    .iter()
                    .find(|s| s.subject.name() == name)
                    .ok_or_else(|| format!("unknown `{key}` aggregate filter field `{name}`"))?;
                let Some(operators) = aggregate_object(operators, name)? else {
                    continue;
                };
                for (exposed, operand) in operators {
                    let op = self.operator(subject.kind, exposed)?;
                    if operand.is_null() {
                        if self.config.allow_null_input {
                            continue;
                        }
                        return Err(format!("`{exposed}` may not be null"));
                    }
                    let (pg_type, op, values) =
                        comparison(op, operand, &subject.codec, &subject.pg_type)?;
                    conditions.push(AggregateCondition {
                        function,
                        field: name.clone(),
                        pg_type,
                        op,
                        values,
                    });
                }
            }
        }
        Ok((inner, conditions))
    }

    /// `<relation>Exists: true` keeps rows with a related row, `false` rows without one.
    fn parse_exists(
        &self,
        relation: &Relation,
        target: &ModelResource,
        value: &Value,
        context: &str,
    ) -> Result<Vec<Filter>, String> {
        let exists = match value {
            Value::Null if self.config.allow_null_input => return Ok(Vec::new()),
            Value::Bool(exists) => *exists,
            other => return Err(format!("`{context}` expects a boolean, got {other}")),
        };
        Ok(vec![Filter::Related {
            schema: target.schema.clone(),
            table: target.table.clone(),
            pairs: relation_pairs(relation),
            quantifier: if exists {
                Quantifier::Any
            } else {
                Quantifier::NoneOf
            },
            inner: Box::new(Filter::And(Vec::new())),
        }])
    }

    fn parse_relation(
        &self,
        model: &Model,
        relation: &Relation,
        target: &ModelResource,
        value: &Value,
        context: &str,
    ) -> Result<Vec<Filter>, String> {
        let pairs = relation_pairs(relation);
        let related = |quantifier: Quantifier, inner: Filter| Filter::Related {
            schema: target.schema.clone(),
            table: target.table.clone(),
            pairs: pairs.clone(),
            quantifier,
            inner: Box::new(inner),
        };

        let Some(map) = self.object(value, context)? else {
            return Ok(Vec::new());
        };
        if relation.kind != RelationKind::BackwardMany {
            return Ok(vec![related(
                Quantifier::Any,
                self.parse_map(model, target, map)?,
            )]);
        }
        let mut parts = Vec::new();
        for (key, operand) in map {
            let quantifier = match key.as_str() {
                "some" => Some(Quantifier::Any),
                "every" => Some(Quantifier::Every),
                "none" => Some(Quantifier::NoneOf),
                "aggregates" if self.has_aggregate_filter(target) => None,
                other => return Err(format!("unknown relation filter `{other}`")),
            };
            if operand.is_null() && quantifier.is_some() {
                if self.config.allow_null_input {
                    continue;
                }
                return Err(format!("`{key}` may not be null"));
            }
            parts.push(match quantifier {
                Some(quantifier) => {
                    related(quantifier, self.parse_object(model, target, operand, key)?)
                }
                None => {
                    let Some(map) = aggregate_object(operand, key)? else {
                        continue;
                    };
                    let (inner, conditions) = self.parse_aggregates(model, target, map)?;
                    Filter::Aggregates {
                        schema: target.schema.clone(),
                        table: target.table.clone(),
                        pairs: pairs.clone(),
                        inner: Box::new(inner),
                        conditions,
                    }
                }
            });
        }
        Ok(parts)
    }
}

/// A column or computed column an aggregate filter compares, with the aggregate's result.
struct AggregateSubject<'a> {
    subject: Subject<'a>,
    kind: FilterKind,
    codec: Codec,
    pg_type: String,
}

/// An object in an `aggregates` filter, where `null` and `{}` mean no condition.
fn aggregate_object<'a>(
    value: &'a Value,
    context: &str,
) -> Result<Option<&'a Map<String, Value>>, String> {
    match value {
        Value::Null => Ok(None),
        Value::Object(map) if map.is_empty() => Ok(None),
        Value::Object(map) => Ok(Some(map)),
        other => Err(format!("`{context}` expects an object, got {other}")),
    }
}

/// The SQL type of an aggregate's result over a column of `pg_type`, to cast compared values to.
fn result_pg_type(codec: &Codec, result: &Codec, pg_type: &str) -> String {
    if result == codec {
        return pg_type.to_owned();
    }
    match result.base() {
        Codec::Scalar(Scalar::Int) => "int4",
        Codec::Scalar(Scalar::BigInt) => "int8",
        Codec::Scalar(Scalar::BigFloat) => "numeric",
        Codec::Scalar(Scalar::Float) => "float8",
        Codec::Scalar(Scalar::Interval) => "interval",
        _ => pg_type,
    }
    .to_owned()
}

/// The name of a resource's aggregate filter input, e.g. `PostAggregatesFilter`.
fn aggregates_filter_type_name(resource: &ModelResource) -> String {
    format!("{}AggregatesFilter", resource.type_name)
}

/// A filterable field of a resource: a column or a computed column.
#[derive(Debug, Clone, Copy)]
enum Subject<'a> {
    Column(&'a ModelField),
    Computed(&'a ModelFunction),
}

impl Subject<'_> {
    fn name(&self) -> &str {
        match self {
            Subject::Column(field) => &field.name,
            Subject::Computed(function) => &function.field_name,
        }
    }

    fn codec(&self) -> &Codec {
        match self {
            Subject::Column(field) => &field.codec,
            Subject::Computed(function) => &function.return_codec,
        }
    }

    fn pg_type(&self) -> &str {
        match self {
            Subject::Column(field) => &field.pg_type,
            Subject::Computed(function) => &function.return_pg_type,
        }
    }

    fn behavior(&self) -> &rustgraphile_model::Behavior {
        match self {
            Subject::Column(field) => &field.behavior,
            Subject::Computed(function) => &function.behavior,
        }
    }

    /// Computed columns are not subject to the index policy, as in PostGraphile.
    fn indexed(&self) -> bool {
        match self {
            Subject::Column(field) => field.indexed,
            Subject::Computed(_) => true,
        }
    }
}

/// The relations a resource's filter can follow: its relations, apart from many-to-many ones,
/// and the relations between a relational interface and its types.
fn filter_relations(resource: &ModelResource) -> impl Iterator<Item = &Relation> {
    resource
        .relations
        .iter()
        .chain(&resource.filter_relations)
        .filter(|relation| relation.kind != RelationKind::ManyToMany)
}

fn relation_pairs(relation: &Relation) -> Vec<(String, String)> {
    relation
        .local_columns
        .iter()
        .cloned()
        .zip(relation.target_columns.iter().cloned())
        .collect()
}

/// The input type name for a filter kind, e.g. `IntFilter` or `IntListFilter`.
/// The description the connection-filter plugin gives operator `name` of `kind`. `None` for
/// operators it does not have.
fn operator_description(kind: FilterKind, name: &str) -> Option<String> {
    let specific = match (kind, name) {
        (FilterKind::Range(_), "contains") => "Contains the specified range.",
        (FilterKind::Range(_), "containsElement") => "Contains the specified value.",
        (FilterKind::Range(_), "containedBy") => "Contained by the specified range.",
        (FilterKind::Range(_), "overlaps") => "Overlaps the specified range.",
        (FilterKind::Range(_), "strictlyLeftOf") => "Strictly left of the specified range.",
        (FilterKind::Range(_), "strictlyRightOf") => "Strictly right of the specified range.",
        (FilterKind::Range(_), "notExtendsRightOf") => {
            "Does not extend right of the specified range."
        }
        (FilterKind::Range(_), "notExtendsLeftOf") => {
            "Does not extend left of the specified range."
        }
        (FilterKind::Range(_), "adjacentTo") => "Adjacent to the specified range.",
        (FilterKind::Array(_), "contains") => "Contains the specified list of values.",
        (FilterKind::Array(_), "containedBy") => "Contained by the specified list of values.",
        (FilterKind::Array(_), "overlaps") => "Overlaps the specified list of values.",
        (FilterKind::Array(_), "anyEqualTo") => "Any array item is equal to the specified value.",
        (FilterKind::Array(_), "anyNotEqualTo") => {
            "Any array item is not equal to the specified value."
        }
        (FilterKind::Array(_), "anyLessThan") => "Any array item is less than the specified value.",
        (FilterKind::Array(_), "anyLessThanOrEqualTo") => {
            "Any array item is less than or equal to the specified value."
        }
        (FilterKind::Array(_), "anyGreaterThan") => {
            "Any array item is greater than the specified value."
        }
        (FilterKind::Array(_), "anyGreaterThanOrEqualTo") => {
            "Any array item is greater than or equal to the specified value."
        }
        (FilterKind::Jsonb, "contains") => "Contains the specified JSON.",
        (FilterKind::Jsonb, "containedBy") => "Contained by the specified JSON.",
        (FilterKind::KeyValueHash, "contains") => "Contains the specified KeyValueHash.",
        (FilterKind::KeyValueHash, "containedBy") => "Contained by the specified KeyValueHash.",
        (FilterKind::Jsonb | FilterKind::KeyValueHash, "containsKey") => {
            "Contains the specified key."
        }
        (FilterKind::Jsonb | FilterKind::KeyValueHash, "containsAllKeys") => {
            "Contains all of the specified keys."
        }
        (FilterKind::Jsonb | FilterKind::KeyValueHash, "containsAnyKeys") => {
            "Contains any of the specified keys."
        }
        (FilterKind::Inet, "contains") => "Contains the specified internet address.",
        (FilterKind::Inet, "containsOrEqualTo") => {
            "Contains or equal to the specified internet address."
        }
        (FilterKind::Inet, "containedBy") => "Contained by the specified internet address.",
        (FilterKind::Inet, "containedByOrEqualTo") => {
            "Contained by or equal to the specified internet address."
        }
        (FilterKind::Inet, "containsOrContainedBy") => {
            "Contains or contained by the specified internet address."
        }
        (FilterKind::TsVector, "matches") => "Performs a full text search on the field.",
        _ => "",
    };
    if !specific.is_empty() {
        return Some(specific.to_owned());
    }
    if let Some(description) = general_operator_description(name) {
        return Some(description.to_owned());
    }
    // `equalToInsensitive` and the like, which compare lowercased text.
    let base = name
        .strip_suffix("Insensitive")
        .filter(|base| *base != "isNull")?;
    let description = general_operator_description(base)?;
    Some(format!(
        "{} (case-insensitive).",
        description.trim_end_matches('.')
    ))
}

/// The descriptions of the operators every kind shares, and of the text pattern operators.
fn general_operator_description(name: &str) -> Option<&'static str> {
    Some(match name {
        "isNull" => "Is null (if `true` is specified) or is not null (if `false` is specified).",
        "equalTo" => "Equal to the specified value.",
        "notEqualTo" => "Not equal to the specified value.",
        "distinctFrom" => "Not equal to the specified value, treating null like an ordinary value.",
        "notDistinctFrom" => "Equal to the specified value, treating null like an ordinary value.",
        "in" => "Included in the specified list.",
        "notIn" => "Not included in the specified list.",
        "lessThan" => "Less than the specified value.",
        "lessThanOrEqualTo" => "Less than or equal to the specified value.",
        "greaterThan" => "Greater than the specified value.",
        "greaterThanOrEqualTo" => "Greater than or equal to the specified value.",
        "includes" => "Contains the specified string (case-sensitive).",
        "notIncludes" => "Does not contain the specified string (case-sensitive).",
        "includesInsensitive" => "Contains the specified string (case-insensitive).",
        "notIncludesInsensitive" => "Does not contain the specified string (case-insensitive).",
        "startsWith" => "Starts with the specified string (case-sensitive).",
        "notStartsWith" => "Does not start with the specified string (case-sensitive).",
        "startsWithInsensitive" => "Starts with the specified string (case-insensitive).",
        "notStartsWithInsensitive" => {
            "Does not start with the specified string (case-insensitive)."
        }
        "endsWith" => "Ends with the specified string (case-sensitive).",
        "notEndsWith" => "Does not end with the specified string (case-sensitive).",
        "endsWithInsensitive" => "Ends with the specified string (case-insensitive).",
        "notEndsWithInsensitive" => "Does not end with the specified string (case-insensitive).",
        "like" => {
            "Matches the specified pattern (case-sensitive). An underscore (_) matches any single character; a percent sign (%) matches any sequence of zero or more characters."
        }
        "notLike" => {
            "Does not match the specified pattern (case-sensitive). An underscore (_) matches any single character; a percent sign (%) matches any sequence of zero or more characters."
        }
        "likeInsensitive" => {
            "Matches the specified pattern (case-insensitive). An underscore (_) matches any single character; a percent sign (%) matches any sequence of zero or more characters."
        }
        "notLikeInsensitive" => {
            "Does not match the specified pattern (case-insensitive). An underscore (_) matches any single character; a percent sign (%) matches any sequence of zero or more characters."
        }
        _ => return None,
    })
}

fn filter_type_name(kind: FilterKind) -> String {
    match kind {
        FilterKind::Scalar(scalar) => format!("{}Filter", scalar.graphql_name()),
        FilterKind::Array(scalar) => format!("{}ListFilter", scalar.graphql_name()),
        FilterKind::Range(scalar) => format!("{}RangeFilter", scalar.graphql_name()),
        FilterKind::Inet => "InternetAddressFilter".to_owned(),
        FilterKind::Jsonb => "JSONFilter".to_owned(),
        FilterKind::KeyValueHash => "KeyValueHashFilter".to_owned(),
        FilterKind::TsVector => "TSVectorFilter".to_owned(),
        FilterKind::Spatial(SpatialKind::Geometry) => "GeometryFilter".to_owned(),
        FilterKind::Spatial(SpatialKind::Geography) => "GeographyFilter".to_owned(),
    }
}

/// The value type of a range's bounds, e.g. `IntRangeInput`.
fn range_input_name(scalar: Scalar) -> String {
    format!("{}RangeInput", scalar.graphql_name())
}

/// The filter kind of a column or function result of `codec`, or `None` when no filter applies.
fn kind_of(codec: &Codec, pg_type: &str) -> Option<FilterKind> {
    let filterable = |scalar: &Scalar| FILTER_SCALARS.contains(scalar);
    match codec.base() {
        Codec::Scalar(Scalar::Json) => {
            matches!(pg_type, "jsonb" | "\"pg_catalog\".\"jsonb\"").then_some(FilterKind::Jsonb)
        }
        Codec::Scalar(Scalar::Inet) => Some(FilterKind::Inet),
        Codec::Scalar(Scalar::Hstore) => Some(FilterKind::KeyValueHash),
        Codec::Spatial(spatial) => Some(FilterKind::Spatial(spatial.kind)),
        Codec::Scalar(scalar) => filterable(scalar).then_some(FilterKind::Scalar(*scalar)),
        Codec::List(inner) => match inner.base() {
            Codec::Scalar(scalar) if filterable(scalar) => Some(FilterKind::Array(*scalar)),
            _ => None,
        },
        Codec::Range { element, .. } => match element.as_ref() {
            Codec::Scalar(scalar) if RANGE_SCALARS.contains(scalar) => {
                Some(FilterKind::Range(*scalar))
            }
            _ => None,
        },
        Codec::Unsupported(name) => match name.as_str() {
            "inet" | "cidr" => Some(FilterKind::Inet),
            "hstore" => Some(FilterKind::KeyValueHash),
            "tsvector" => Some(FilterKind::TsVector),
            _ => None,
        },
        _ => None,
    }
}

/// The input type of a list relation's filter, e.g. `UserToManyPostFilter`, as
/// `postgraphile-plugin-connection-filter` names it.
fn to_many_type_name(resource: &ModelResource, target: &ModelResource) -> String {
    format!("{}ToMany{}Filter", resource.type_name, target.type_name)
}

fn value_type(value: ValueType, kind: FilterKind) -> TypeRef {
    let name = kind.value_type_name();
    match (value, kind) {
        (ValueType::Scalar, _) => TypeRef::named(name),
        // A whole array may hold nulls; a list of values to match may not.
        (ValueType::ScalarList, FilterKind::Array(_)) => {
            TypeRef::List(Box::new(TypeRef::named(name)))
        }
        (ValueType::ScalarList, _) => TypeRef::List(Box::new(TypeRef::named_nn(name))),
        (ValueType::Boolean, _) => TypeRef::named(TypeRef::BOOLEAN),
        (ValueType::Text, _) => TypeRef::named(TypeRef::STRING),
        (ValueType::Range, _) => TypeRef::named(range_input_name(kind.value_scalar())),
        (ValueType::RangeList, _) => TypeRef::List(Box::new(TypeRef::named_nn(range_input_name(
            kind.value_scalar(),
        )))),
        (ValueType::Json, _) => TypeRef::named("JSON"),
    }
}

/// Lowers one operator applied to a column or computed column.
fn lower(op: Operator, operand: &Value, subject: Subject<'_>) -> Result<Filter, String> {
    let (pg_type, sql, values) = comparison(op, operand, subject.codec(), subject.pg_type())?;
    Ok(match subject {
        Subject::Column(field) => Filter::Compare {
            column: field.column.clone(),
            pg_type,
            op: sql,
            values,
        },
        Subject::Computed(function) => Filter::Computed {
            schema: function.schema.clone(),
            function: function.name.clone(),
            pg_type,
            op: sql,
            values,
        },
    })
}

/// The cast type, SQL operator and values one operator compares with.
fn comparison(
    op: Operator,
    operand: &Value,
    codec: &Codec,
    pg_type: &str,
) -> Result<(String, Op, Vec<Param>), String> {
    let own = pg_type.to_owned();
    match op.lowering {
        Lowering::NullCheck => {
            let is_null = operand
                .as_bool()
                .ok_or_else(|| "`isNull` expects a boolean".to_owned())?;
            Ok((
                own,
                if is_null { Op::IsNull } else { Op::IsNotNull },
                Vec::new(),
            ))
        }
        Lowering::Pattern { op: sql, affix } => {
            let text = operand
                .as_str()
                .ok_or_else(|| format!("`{}` expects a string", op.name))?;
            Ok((own, sql, vec![Param::Text(affix.apply(text))]))
        }
        Lowering::Element(sql) => Ok((
            element_type(codec, pg_type),
            sql,
            vec![scalar_param(operand)?],
        )),
        Lowering::Array(sql) => {
            let items = crate::selection::list_items(operand);
            Ok((own, sql, vec![Param::Text(array_literal(items)?)]))
        }
        Lowering::Range(sql) => {
            let bounds = operand
                .as_object()
                .ok_or_else(|| format!("`{}` expects a range object", op.name))?;
            Ok((own, sql, vec![Param::Text(range_literal(bounds)?)]))
        }
        Lowering::RangeList(sql) => {
            let ranges = crate::selection::list_items(operand)
                .iter()
                .map(|range| {
                    range
                        .as_object()
                        .ok_or_else(|| format!("`{}` expects range objects", op.name))
                        .and_then(range_literal)
                        .map(Param::Text)
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok((own, sql, ranges))
        }
        Lowering::Json(sql) => Ok((own, sql, vec![Param::Text(operand.to_string())])),
        Lowering::Hstore(sql) => {
            let pairs = operand
                .as_object()
                .ok_or_else(|| format!("`{}` expects an object", op.name))?;
            Ok((own, sql, vec![Param::Text(hstore_literal(pairs)?)]))
        }
        Lowering::Text(sql) => Ok(("text".to_owned(), sql, vec![scalar_param(operand)?])),
        Lowering::Compare(sql) => {
            let values = match op.value {
                ValueType::ScalarList => crate::selection::list_items(operand)
                    .iter()
                    .map(scalar_param)
                    .collect::<Result<Vec<_>, _>>()?,
                _ => vec![scalar_param(operand)?],
            };
            Ok((own, sql, values))
        }
    }
}

/// Scalar inputs reach the planner as text and are cast to the column type there.
fn scalar_param(value: &Value) -> Result<Param, String> {
    scalar_text(value).map(Param::Text)
}

fn scalar_text(value: &Value) -> Result<String, String> {
    match value {
        Value::String(s) => Ok(s.clone()),
        Value::Number(n) => Ok(n.to_string()),
        Value::Bool(b) => Ok(b.to_string()),
        other => Err(format!("expected a scalar value, got {other}")),
    }
}

/// The cast target of one element of an array or range column, e.g. `integer` for `integer[]`.
fn element_type(codec: &Codec, pg_type: &str) -> String {
    match codec {
        Codec::Range { element_type, .. } => element_type.clone(),
        _ => pg_type.strip_suffix("[]").unwrap_or(pg_type).to_owned(),
    }
}

/// A double-quoted PostgreSQL literal element, with `\` and `"` escaped.
fn quote_literal(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// `{a,b,NULL}`: an array literal. The values are quoted, so they are read as text.
fn array_literal(items: &[Value]) -> Result<String, String> {
    let parts = items
        .iter()
        .map(|item| match item {
            Value::Null => Ok("NULL".to_owned()),
            other => scalar_text(other).map(|text| quote_literal(&text)),
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(format!("{{{}}}", parts.join(",")))
}

/// A range literal from `{ empty, start, end }`, where each bound is `{ value, inclusive }`. An
/// omitted or null bound is unbounded. `empty: true` is the empty range.
pub(crate) fn range_literal(range: &Map<String, Value>) -> Result<String, String> {
    if range.get("empty").and_then(Value::as_bool).unwrap_or(false) {
        return Ok("empty".to_owned());
    }
    // Returns the bracket and the value of one bound. Unbounded sides have no value.
    let bound = |key: &str, open: (&str, &str)| -> Result<(String, String), String> {
        match range.get(key) {
            None | Some(Value::Null) => Ok((open.1.to_owned(), String::new())),
            Some(Value::Object(bound)) => {
                let inclusive = bound
                    .get("inclusive")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let text = match bound.get("value") {
                    None | Some(Value::Null) => String::new(),
                    Some(value) => quote_literal(&scalar_text(value)?),
                };
                Ok((if inclusive { open.0 } else { open.1 }.to_owned(), text))
            }
            Some(other) => Err(format!("`{key}` expects an object, got {other}")),
        }
    };
    let (lower, lower_value) = bound("start", ("[", "("))?;
    let (upper, upper_value) = bound("end", ("]", ")"))?;
    Ok(format!("{lower}{lower_value},{upper_value}{upper}"))
}

/// `"k"=>"v", "n"=>NULL`: an hstore literal from a JSON object of scalars.
fn hstore_literal(pairs: &Map<String, Value>) -> Result<String, String> {
    let parts = pairs
        .iter()
        .map(|(key, value)| {
            let value = match value {
                Value::Null => "NULL".to_owned(),
                other => quote_literal(&scalar_text(other)?),
            };
            Ok(format!("{}=>{value}", quote_literal(key)))
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(parts.join(", "))
}

/// Whether a computed column can be called with its row alone, as filters call it: every argument
/// after the row has a default.
fn callable_with_row(function: &ModelFunction) -> bool {
    function.args.iter().skip(1).all(|arg| arg.has_default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalar_params_bind_as_text() {
        assert_eq!(
            scalar_param(&serde_json::json!(7)).unwrap(),
            Param::Text("7".into())
        );
        assert!(scalar_param(&serde_json::json!({"a": 1})).is_err());
    }

    #[test]
    fn plugins_compose_and_can_be_restricted() {
        let default = FilterSchema::new(&FilterConfig::default());
        assert!(
            default
                .ops(FilterKind::Scalar(Scalar::String))
                .contains(&operators::LIKE)
        );
        assert!(
            default
                .ops(FilterKind::Scalar(Scalar::Boolean))
                .contains(&operators::IS_NULL)
        );
        assert!(
            !default
                .ops(FilterKind::Scalar(Scalar::Boolean))
                .contains(&operators::LESS_THAN)
        );

        let comparison_only = FilterSchema::new(&FilterConfig {
            plugins: vec![Arc::new(ComparisonPlugin)],
            ..FilterConfig::default()
        });
        assert!(
            !comparison_only
                .ops(FilterKind::Scalar(Scalar::String))
                .contains(&operators::LIKE)
        );
        assert!(
            !comparison_only
                .ops(FilterKind::Scalar(Scalar::Int))
                .contains(&operators::IS_NULL)
        );

        let restricted = FilterSchema::new(&FilterConfig {
            allowed_operators: Some(vec!["equalTo".into()]),
            ..FilterConfig::default()
        });
        assert_eq!(
            restricted.ops(FilterKind::Scalar(Scalar::Int)),
            &[operators::EQUAL_TO]
        );
    }
}

#[cfg(test)]
mod range_tests {
    use super::range_literal;
    use serde_json::json;

    fn literal(value: serde_json::Value) -> String {
        range_literal(value.as_object().expect("object")).expect("valid range")
    }

    #[test]
    fn bounds_pick_their_brackets_and_unbounded_sides_are_open() {
        assert_eq!(
            literal(
                json!({ "start": { "value": 1, "inclusive": true }, "end": { "value": 5, "inclusive": false } })
            ),
            "[\"1\",\"5\")"
        );
        assert_eq!(
            literal(
                json!({ "start": { "value": 1, "inclusive": false }, "end": { "value": 5, "inclusive": true } })
            ),
            "(\"1\",\"5\"]"
        );
        assert_eq!(
            literal(json!({ "end": { "value": 5, "inclusive": false } })),
            "(,\"5\")"
        );
    }

    #[test]
    fn empty_is_the_empty_range() {
        assert_eq!(literal(json!({ "empty": true })), "empty");
    }
}

/// The `<Type>Condition` input: one optional field per scalar column, each tested for equality.
/// `None` when the table has no such column.
pub fn condition_input(model: &Model, resource: &ModelResource) -> Option<InputObject> {
    let fields: Vec<InputValue> = resource
        .fields
        .iter()
        .filter(|f| condition_field(f))
        .map(|f| {
            InputValue::new(&f.name, types::input_type(model, &f.codec)).description(format!(
                "Checks for equality with the object’s `{}` field.",
                f.name
            ))
        })
        .collect();
    if fields.is_empty() {
        return None;
    }
    let mut input = InputObject::new(condition_type_name(resource)).description(format!(
        "A condition to be used against `{}` object types. All fields are tested for equality and combined with a logical ‘and.’",
        resource.type_name
    ));
    for field in fields {
        input = input.field(field);
    }
    Some(input)
}

/// The name of a table's `<Type>Condition` input.
pub fn condition_type_name(resource: &ModelResource) -> String {
    format!("{}Condition", resource.type_name)
}

/// Columns a condition can test: indexed scalars and enums that compare for equality, as
/// PostGraphile's conditions expose them. JSON, key/value hashes and bytes have no useful
/// equality, and are left out.
fn condition_field(field: &ModelField) -> bool {
    field.behavior.select
        && field.indexed
        && match field.codec.base() {
            Codec::Scalar(scalar) => {
                !matches!(scalar, Scalar::Json | Scalar::Hstore | Scalar::Bytes)
            }
            Codec::Enum { .. } => true,
            _ => false,
        }
}

/// A condition as a filter: each field is `= value`, or `IS NULL` for `null`, and the fields are
/// combined with `and`. Returns `None` for an empty condition.
pub(crate) fn condition_filter(
    resource: &ModelResource,
    condition: &Map<String, Value>,
) -> Result<Option<Filter>, String> {
    let mut parts = Vec::new();
    for (name, value) in condition {
        let field = resource
            .fields
            .iter()
            .find(|f| &f.name == name && condition_field(f))
            .ok_or_else(|| format!("unknown condition field `{name}`"))?;
        let column = field.column.clone();
        let pg_type = field.pg_type.clone();
        parts.push(if value.is_null() {
            Filter::Compare {
                column,
                pg_type,
                op: Op::IsNull,
                values: Vec::new(),
            }
        } else {
            Filter::Compare {
                column,
                pg_type,
                op: Op::Equal,
                values: vec![scalar_param(value)?],
            }
        });
    }
    Ok(match parts.len() {
        0 => None,
        1 => parts.pop(),
        _ => Some(Filter::And(parts)),
    })
}
