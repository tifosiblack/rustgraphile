//! Object, connection, enum and scalar types generated from the model, plus the
//! projection resolver shared by every object field.

use std::collections::BTreeSet;
use std::sync::Arc;

use async_graphql::dynamic::{
    Enum, EnumItem, Field, FieldFuture, FieldValue, InputObject, InputValue, Interface,
    InterfaceField, Object, ResolverContext, Scalar, TypeRef, Union,
};
use async_graphql::{Name, Value};
use rustgraphile_model::{
    Codec, Model, ModelArg, ModelEnum, ModelField, ModelFunction, ModelResource, Polymorphic,
    PolymorphicMode, RelationKind, Scalar as PgScalar, Spatial,
};

use crate::filter::FilterSchema;
use crate::order;
use crate::selection;
use crate::spatial;
use rustgraphile_sql::COLUMN_AGGREGATES;

/// Custom scalars used for PostgreSQL types that have no built-in GraphQL equivalent.
pub const CUSTOM_SCALARS: &[&str] = &[
    "Cursor",
    "InternetAddress",
    "KeyValueHash",
    "BigInt",
    "BigFloat",
    "Datetime",
    "Date",
    "Time",
    "JSON",
    "UUID",
    "Interval",
    "Base64EncodedBinary",
    "Upload",
];

/// The input type of a column a mutation writes. A `bytea` column takes an uploaded file, and so does an
/// `@upload` column when the schema has an upload store.
pub fn mutation_input_type(model: &Model, field: &ModelField, uploads: bool) -> TypeRef {
    match field.codec.base() {
        Codec::Scalar(PgScalar::Bytes) if uploads => TypeRef::named("Upload"),
        _ if field.upload && uploads => TypeRef::named("Upload"),
        _ => input_type(model, &field.codec),
    }
}

/// What decides which custom scalars a schema declares.
#[derive(Debug, Clone)]
pub struct ScalarUse {
    /// Declare every scalar, for plugin types that may name any of them.
    pub all: bool,
    /// The scalars the filter inputs take.
    pub filters: Vec<&'static str>,
    /// Aggregates return `BigInt` sums and `BigFloat` averages.
    pub aggregates: bool,
    /// Uploads take the `Upload` scalar.
    pub uploads: bool,
}

/// The custom scalars the schema uses, as PostGraphile declares only the scalars its types refer
/// to, plus a scalar for each domain.
pub fn custom_scalars(model: &Model, using: ScalarUse) -> Vec<Scalar> {
    let mut names: BTreeSet<String> = BTreeSet::from(["Cursor".to_owned()]);
    if using.all {
        names.extend(CUSTOM_SCALARS.iter().map(|n| (*n).to_owned()));
        names.remove("Upload");
    }
    if using.aggregates {
        names.extend(["BigInt".to_owned(), "BigFloat".to_owned()]);
    }
    if using.uploads {
        names.insert("Upload".to_owned());
    }
    let builtin = [
        TypeRef::INT,
        TypeRef::FLOAT,
        TypeRef::STRING,
        TypeRef::BOOLEAN,
    ];
    names.extend(
        using
            .filters
            .iter()
            .filter(|name| !builtin.contains(name))
            .map(|name| (*name).to_owned()),
    );
    let mut visit = |codec: &Codec| collect_scalars(model, codec, &mut names);
    // A function returning a row of an exposed table returns its object type, not `JSON`.
    let returns_row = |function: &ModelFunction| match &function.return_codec {
        Codec::Composite(name) => model
            .resource(&function.schema, name)
            .is_some_and(|r| r.behavior.select),
        _ => false,
    };
    for resource in &model.resources {
        for field in &resource.fields {
            visit(&field.codec);
        }
        for function in resource.computed.iter().filter(|f| !returns_row(f)) {
            visit(&function.return_codec);
        }
    }
    for function in &model.functions {
        if !returns_row(function) {
            visit(&function.return_codec);
        }
        // A computed column's row argument is implied, so its table type is never an input.
        let row = usize::from(function.computed_on.is_some());
        for arg in function.args.iter().skip(row) {
            visit(&arg.codec);
        }
    }
    names
        .into_iter()
        .map(|name| {
            let scalar = Scalar::new(&name);
            match name.as_str() {
                "Cursor" => scalar.description(crate::descriptions::CURSOR_SCALAR),
                "TSVector" => scalar.description(crate::descriptions::TSVECTOR_SCALAR),
                "GeoJSON" => scalar.description(crate::descriptions::GEOJSON_SCALAR),
                _ => scalar,
            }
        })
        .collect()
}

fn collect_scalars(model: &Model, codec: &Codec, out: &mut BTreeSet<String>) {
    let builtin = [
        TypeRef::INT,
        TypeRef::FLOAT,
        TypeRef::STRING,
        TypeRef::BOOLEAN,
    ];
    match codec {
        Codec::Scalar(scalar) if !builtin.contains(&scalar.graphql_name()) => {
            out.insert(scalar.graphql_name().to_owned());
        }
        Codec::Domain { name, base } => {
            out.insert(domain_type_name(name));
            collect_scalars(model, base, out);
        }
        Codec::List(inner) => collect_scalars(model, inner, out),
        Codec::Range { element, .. } => collect_scalars(model, element, out),
        Codec::Composite(name) => match model.composite(name) {
            Some(composite) => {
                for field in &composite.fields {
                    collect_scalars(model, &field.codec, out);
                }
            }
            None => {
                out.insert("JSON".to_owned());
            }
        },
        Codec::Spatial(_) => {
            out.insert(spatial::GEOJSON.to_owned());
        }
        _ => {}
    }
}

pub fn enum_types(model: &Model) -> impl Iterator<Item = Enum> + '_ {
    model.enums.iter().map(enum_type)
}

fn enum_type(e: &ModelEnum) -> Enum {
    e.values.iter().fold(Enum::new(&e.type_name), |acc, v| {
        acc.item(EnumItem::new(&v.name))
    })
}

fn scalar_name(scalar: PgScalar) -> &'static str {
    scalar.graphql_name()
}

/// The name of the object type for a range over `element`: `IntRange` for `int4range`.
fn range_type_name(element: &Codec) -> String {
    match element {
        Codec::Scalar(scalar) => format!("{}Range", scalar_name(*scalar)),
        _ => "JSON".to_owned(),
    }
}

/// The GraphQL type of a function argument: non-null when the function is `STRICT` and the
/// argument has no default, as in PostGraphile.
pub(crate) fn arg_type(model: &Model, arg: &ModelArg) -> TypeRef {
    let ty = input_type(model, &arg.codec);
    if arg.not_null {
        TypeRef::NonNull(Box::new(ty))
    } else {
        ty
    }
}

/// The GraphQL type a value of `codec` is written as. Ranges are written as their PostgreSQL text
/// (`[1,5)`), because object types cannot be input types.
pub fn input_type(model: &Model, codec: &Codec) -> TypeRef {
    match codec {
        Codec::Range { element, .. } => match element.as_ref() {
            Codec::Scalar(scalar) => TypeRef::named(range_input_name(*scalar)),
            _ => TypeRef::named(TypeRef::STRING),
        },
        Codec::List(inner) => TypeRef::List(Box::new(input_type(model, inner))),
        Codec::Composite(name) => match model.composite(name) {
            Some(composite) => TypeRef::named(&composite.input_name),
            None => TypeRef::named("JSON"),
        },
        Codec::Spatial(_) => TypeRef::named(spatial::GEOJSON),
        other => codec_type(model, other),
    }
}

/// Objects for every range type the model uses: `start` and `end` bounds, each with a `value` and
/// an `inclusive` flag. Unbounded sides and empty ranges are `null`.
pub fn range_objects(model: &Model) -> Vec<Object> {
    let mut elements: Vec<PgScalar> = Vec::new();
    let mut visit = |codec: &Codec| collect_range_elements(codec, &mut elements);
    for resource in &model.resources {
        for field in &resource.fields {
            visit(&field.codec);
        }
        for function in &resource.computed {
            visit(&function.return_codec);
        }
    }
    for function in &model.functions {
        visit(&function.return_codec);
        for arg in &function.args {
            visit(&arg.codec);
        }
    }
    let mut objects = Vec::new();
    for element in elements {
        let bound = format!("{}RangeBound", scalar_name(element));
        let range_name = format!("{}Range", scalar_name(element));
        let range = Object::new(&range_name)
            .field(projected(
                &range_name,
                "empty",
                TypeRef::named_nn(TypeRef::BOOLEAN),
                EnumShape::None,
            ))
            .field(projected(
                &range_name,
                "start",
                TypeRef::named(&bound),
                EnumShape::None,
            ))
            .field(projected(
                &range_name,
                "end",
                TypeRef::named(&bound),
                EnumShape::None,
            ));
        let bound_object = Object::new(&bound)
            .field(projected(
                &bound,
                "value",
                TypeRef::named_nn(scalar_name(element)),
                EnumShape::None,
            ))
            .field(projected(
                &bound,
                "inclusive",
                TypeRef::named_nn(TypeRef::BOOLEAN),
                EnumShape::None,
            ));
        objects.push(range);
        objects.push(bound_object);
    }
    objects
}

/// The name of the input object for a range over `element`: `IntRangeInput` for `int4range`.
pub(crate) fn range_input_name(element: PgScalar) -> String {
    format!("{}RangeInput", scalar_name(element))
}

/// Input objects for every range type the model uses, for writes and for filters. A range is
/// `{ empty, start, end }`, and each bound is `{ value, inclusive }`, as PostGraphile v5 names them.
/// An unbounded side is omitted.
pub fn range_input_objects(model: &Model, filtered: &[PgScalar]) -> Vec<InputObject> {
    let mut elements: Vec<PgScalar> = filtered.to_vec();
    let mut visit = |codec: &Codec| collect_range_elements(codec, &mut elements);
    for resource in &model.resources {
        for field in &resource.fields {
            visit(&field.codec);
        }
    }
    for function in &model.functions {
        for arg in &function.args {
            visit(&arg.codec);
        }
    }
    let mut objects = Vec::new();
    for element in elements {
        let bound = format!("{}RangeBoundInput", scalar_name(element));
        objects.push(
            InputObject::new(range_input_name(element))
                .field(
                    InputValue::new("empty", TypeRef::named_nn(TypeRef::BOOLEAN))
                        .default_value(false),
                )
                .field(InputValue::new("start", TypeRef::named(&bound)))
                .field(InputValue::new("end", TypeRef::named(&bound))),
        );
        objects.push(
            InputObject::new(&bound)
                .field(InputValue::new(
                    "value",
                    TypeRef::named_nn(scalar_name(element)),
                ))
                .field(InputValue::new(
                    "inclusive",
                    TypeRef::named_nn(TypeRef::BOOLEAN),
                )),
        );
    }
    objects
}

fn collect_range_elements(codec: &Codec, out: &mut Vec<PgScalar>) {
    match codec {
        Codec::Range { element, .. } => {
            if let Codec::Scalar(scalar) = **element
                && !out.contains(&scalar)
            {
                out.push(scalar);
            }
        }
        Codec::List(inner) => collect_range_elements(inner, out),
        _ => {}
    }
}

/// The GraphQL type for a codec, without non-null wrapping.
pub fn codec_type(model: &Model, codec: &Codec) -> TypeRef {
    match codec {
        Codec::Scalar(scalar) => TypeRef::named(scalar_name(*scalar)),
        Codec::Enum { oid, .. } => {
            let name = model
                .enums
                .iter()
                .find(|e| e.oid == *oid)
                .map(|e| e.type_name.clone())
                .unwrap_or_default();
            TypeRef::named(name)
        }
        Codec::List(inner) => TypeRef::List(Box::new(codec_type(model, inner))),
        Codec::Composite(name) => match model.composite(name) {
            Some(composite) => TypeRef::named(&composite.type_name),
            None => TypeRef::named("JSON"),
        },
        Codec::Unsupported(_) => TypeRef::named("String"),
        Codec::Range { element, .. } => TypeRef::named(range_type_name(element)),
        Codec::Domain { name, .. } => TypeRef::named(domain_type_name(name)),
        Codec::Spatial(spatial) => TypeRef::named(spatial::column_type_name(spatial)),
    }
}

/// The GraphQL scalar for a domain, as PostGraphile names it: `email_address` → `EmailAddress`.
pub fn domain_type_name(pg_name: &str) -> String {
    rustgraphile_model::pascal_case(pg_name)
}

pub fn non_null(ty: TypeRef, nullable: bool) -> TypeRef {
    if nullable {
        ty
    } else {
        TypeRef::NonNull(Box::new(ty))
    }
}

fn with_description(field: Field, description: Option<&str>) -> Field {
    match description {
        Some(text) => field.description(text),
        None => field,
    }
}

/// Whether a JSON string at this position must become a GraphQL enum value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EnumShape {
    None,
    Enum,
    EnumList,
}

fn enum_shape(codec: &Codec) -> EnumShape {
    match codec {
        Codec::Enum { .. } => EnumShape::Enum,
        Codec::List(inner) if matches!(**inner, Codec::Enum { .. }) => EnumShape::EnumList,
        _ => EnumShape::None,
    }
}

/// One field of an object or interface type. Specs keep the fields of an interface and of the
/// objects implementing it identical.
pub(crate) struct FieldSpec {
    name: String,
    ty: TypeRef,
    description: Option<String>,
    shape: EnumShape,
    arguments: Vec<InputValue>,
    /// The type of a spatial column, which reads its GeoJSON value rather than projecting it.
    spatial: Option<Spatial>,
}

impl FieldSpec {
    fn object_field(self, object: &str) -> Field {
        let field = match &self.spatial {
            Some(spatial) => spatial::column_field(&self.name, self.ty.clone(), spatial),
            None => projected(object, &self.name, self.ty.clone(), self.shape),
        };
        let field = self.arguments.into_iter().fold(field, Field::argument);
        with_description(field, self.description.as_deref())
    }

    fn interface_field(self) -> InterfaceField {
        let field = InterfaceField::new(&self.name, self.ty.clone());
        let field = self
            .arguments
            .into_iter()
            .fold(field, InterfaceField::argument);
        match &self.description {
            Some(text) => field.description(text),
            None => field,
        }
    }
}

/// Builds the object type for a resource with its scalar and relation fields.
pub fn object_type(model: &Arc<Model>, resource: &ModelResource, filters: &FilterSchema) -> Object {
    let mut object = Object::new(&resource.type_name);
    if let Some(description) = &resource.description {
        object = object.description(description);
    }
    if let Some(interface) = &resource.implements {
        object = object.implement(interface);
    }
    if resource.unique_keys.iter().any(|k| k.is_primary) {
        object = object.implement("Node");
    }
    if let Some(base) = &resource.relational_base
        && model
            .resource(&resource.schema, &base.table)
            .is_some_and(|r| r.behavior.select)
    {
        object = object.implement(&base.interface);
    }
    for spec in object_specs(model, resource, &[], filters) {
        object = object.field(spec.object_field(&resource.type_name));
    }
    object
}

/// The interface of a polymorphic resource. A single-table interface has every column that no
/// type claims. A relational interface has the fields that every type's table has too, as each
/// type is that table's own object type. An interface with a primary key implements `Node`.
pub fn interface_type(
    model: &Arc<Model>,
    resource: &ModelResource,
    polymorphic: &Polymorphic,
    filters: &FilterSchema,
) -> Interface {
    let mut interface = Interface::new(&resource.type_name);
    if let Some(description) = &resource.description {
        interface = interface.description(description);
    }
    if polymorphic.mode != PolymorphicMode::Union
        && resource.unique_keys.iter().any(|k| k.is_primary)
    {
        interface = interface.implement("Node");
    }
    let members: Vec<Vec<String>> = match polymorphic.mode {
        PolymorphicMode::Relational => polymorphic
            .types
            .iter()
            .filter_map(|ty| model.resource(&resource.schema, ty.references.as_deref()?))
            .map(|member| {
                object_specs(model, member, &[], filters)
                    .into_iter()
                    .map(|spec| spec.name)
                    .collect()
            })
            .collect(),
        _ => Vec::new(),
    };
    for spec in object_specs(model, resource, &polymorphic.all_attributes(), filters) {
        if members.iter().all(|names| names.contains(&spec.name)) {
            interface = interface.field(spec.interface_field());
        }
    }
    interface
}

/// `<Interface>Type`: the member types of a union interface, for its connections' `only` argument.
pub fn union_type_enum(resource: &ModelResource, polymorphic: &Polymorphic) -> Enum {
    polymorphic.types.iter().fold(
        Enum::new(format!("{}Type", resource.type_name)),
        |en, ty| en.item(EnumItem::new(&ty.name)),
    )
}

/// The `only` argument of a union interface's connection, limiting it to some member types.
pub fn only_argument(resource: &ModelResource) -> Option<InputValue> {
    resource
        .polymorphic
        .as_ref()
        .filter(|p| p.mode == PolymorphicMode::Union)?;
    Some(
        InputValue::new(
            "only",
            TypeRef::List(Box::new(TypeRef::named_nn(format!(
                "{}Type",
                resource.type_name
            )))),
        )
        .description("Filter results to only those of the given types")
        .deprecation(Some("EXPERIMENTAL")),
    )
}

/// One object type per `@type` value of a single-table interface. Each implements the interface
/// and adds the attributes it claims.
pub fn polymorphic_objects(
    model: &Arc<Model>,
    resource: &ModelResource,
    polymorphic: &Polymorphic,
    filters: &FilterSchema,
) -> Vec<Object> {
    polymorphic
        .types
        .iter()
        .map(|ty| {
            let exclude: Vec<String> = polymorphic
                .all_attributes()
                .into_iter()
                .filter(|column| !ty.attributes.contains(column))
                .collect();
            let specs = object_specs(model, resource, &exclude, filters);
            let mut object = Object::new(&ty.name).implement(&resource.type_name);
            if resource.unique_keys.iter().any(|k| k.is_primary) {
                object = object.implement("Node");
            }
            for spec in specs {
                object = object.field(spec.object_field(&ty.name));
            }
            object
        })
        .collect()
}

/// The fields every object type of `resource` shares, leaving out the `exclude`d columns.
fn object_specs(
    model: &Arc<Model>,
    resource: &ModelResource,
    exclude: &[String],
    filters: &FilterSchema,
) -> Vec<FieldSpec> {
    let mut specs = Vec::new();
    // Node IDs come from a primary key. Union interfaces have none.
    let union_interface = resource
        .polymorphic
        .as_ref()
        .is_some_and(|p| p.mode == PolymorphicMode::Union);
    let has_primary_key = resource.unique_keys.iter().any(|k| k.is_primary);
    if !union_interface && has_primary_key {
        specs.push(FieldSpec {
            name: "id".to_owned(),
            ty: TypeRef::named_nn(TypeRef::ID),
            description: Some(crate::descriptions::NODE_ID.to_owned()),
            shape: EnumShape::None,
            arguments: Vec::new(),
            spatial: None,
        });
    }
    for field in resource
        .fields
        .iter()
        .filter(|f| f.behavior.select && !exclude.contains(&f.column))
    {
        specs.push(FieldSpec {
            name: field.name.clone(),
            ty: non_null(codec_type(model, &field.codec), field.nullable),
            description: field.description.clone(),
            shape: enum_shape(&field.codec),
            arguments: Vec::new(),
            spatial: match &field.codec {
                Codec::Spatial(spatial) => Some(spatial.clone()),
                _ => None,
            },
        });
    }
    for relation in &resource.relations {
        let Some(target) = model.resource(&relation.target_schema, &relation.target_table) else {
            continue;
        };
        if !target.behavior.select {
            continue;
        }
        let (ty, arguments) = match relation.kind {
            RelationKind::BackwardMany | RelationKind::ManyToMany => (
                TypeRef::named_nn(
                    relation
                        .through
                        .as_ref()
                        .map_or(&target.connection_name, |through| &through.connection_name),
                ),
                relation_arguments(model, target, filters),
            ),
            RelationKind::Forward | RelationKind::BackwardOne => {
                (TypeRef::named(&target.type_name), Vec::new())
            }
        };
        specs.push(FieldSpec {
            name: relation.field_name.clone(),
            ty,
            description: None,
            shape: EnumShape::None,
            arguments,
            spatial: None,
        });
    }
    for union_ref in &resource.union_refs {
        specs.push(FieldSpec {
            name: union_ref.field_name.clone(),
            ty: TypeRef::named(&union_ref.union),
            description: None,
            shape: EnumShape::None,
            arguments: Vec::new(),
            spatial: None,
        });
    }
    for function in &resource.computed {
        let returns_table = match &function.return_codec {
            Codec::Composite(name) => model
                .resource(&function.schema, name)
                .is_some_and(|target| target.behavior.select),
            _ => true,
        };
        if !returns_table {
            continue;
        }
        let mut arguments = computed_arguments(model, function);
        if let (Codec::Composite(table), true) = (&function.return_codec, function.returns_set)
            && let Some(target) = model.resource(&function.schema, table)
        {
            arguments.extend(selection::page_arguments(None));
            arguments.extend(selection::backward_arguments());
            arguments.extend(filter_argument(model, target, filters));
        }
        specs.push(FieldSpec {
            name: function.field_name.clone(),
            ty: computed_type(model, function),
            description: function.description.clone(),
            shape: EnumShape::None,
            arguments,
            spatial: None,
        });
    }
    specs
}

/// The GraphQL arguments of a computed column: the function's arguments after the row.
pub(crate) fn computed_arguments(model: &Model, function: &ModelFunction) -> Vec<InputValue> {
    function
        .args
        .iter()
        .skip(1)
        .map(|arg| InputValue::new(&arg.name, arg_type(model, arg)))
        .collect()
}

/// The `filter` argument of a connection over `target`'s rows from a function, when the target
/// has a filter input.
pub(crate) fn filter_argument(
    model: &Model,
    target: &ModelResource,
    filters: &FilterSchema,
) -> Option<InputValue> {
    filters.resource_input(model, target).map(|_| {
        InputValue::new(
            "filter",
            TypeRef::named(crate::filter::resource_type_name(target)),
        )
        .description(crate::descriptions::FILTER_ARG)
    })
}

/// The arguments of a relation connection: paging, then the target's filter and `orderBy`.
fn relation_arguments(
    model: &Arc<Model>,
    target: &ModelResource,
    filters: &FilterSchema,
) -> Vec<InputValue> {
    let mut arguments = selection::page_arguments(None);
    arguments.extend(selection::backward_arguments());
    arguments.extend(order::connection_arguments(model, target, filters));
    arguments
}

/// A `@unionMember` union over the members that are exposed. `None` when none are.
pub fn union_type(model: &Model, union: &rustgraphile_model::ModelUnion) -> Option<Union> {
    let members: Vec<&str> = union
        .members
        .iter()
        .filter_map(|(schema, table)| model.resource(schema, table))
        .filter(|member| member.behavior.select)
        .map(|member| member.type_name.as_str())
        .collect();
    if members.is_empty() {
        return None;
    }
    Some(
        members
            .into_iter()
            .fold(Union::new(&union.name), |u, member| u.possible_type(member)),
    )
}

/// The GraphQL type a function returns: `Boolean` for void, the object type for table rows, and
/// the scalar otherwise. Set-returning table functions are connections when `as_connection` is set
/// (root fields) and lists otherwise (computed fields).
pub(crate) fn return_type(model: &Model, function: &ModelFunction, as_connection: bool) -> TypeRef {
    if function.returns_set
        && as_connection
        && let Codec::Composite(name) = &function.return_codec
        && let Some(target) = model
            .resource(&function.schema, name)
            .filter(|t| t.behavior.select)
    {
        return TypeRef::named(&target.connection_name);
    }
    let inner = if function.returns_void {
        TypeRef::named(TypeRef::BOOLEAN)
    } else {
        match &function.return_codec {
            Codec::Composite(name) => match model.resource(&function.schema, name) {
                Some(target) if target.behavior.select => TypeRef::named(&target.type_name),
                _ => codec_type(model, &function.return_codec),
            },
            codec => codec_type(model, codec),
        }
    };
    if function.returns_set {
        TypeRef::List(Box::new(inner))
    } else {
        inner
    }
}

pub fn connection_type(resource: &ModelResource, aggregates: bool) -> Object {
    use crate::descriptions as d;
    let name = resource.type_name.as_str();
    let mut connection = Object::new(&resource.connection_name)
        .description(d::connection_type(name))
        .field(
            projected(
                &resource.connection_name,
                "nodes",
                TypeRef::NonNull(Box::new(TypeRef::List(Box::new(TypeRef::named(name))))),
                EnumShape::None,
            )
            .description(d::connection_nodes(name)),
        )
        .field(
            projected(
                &resource.connection_name,
                "edges",
                TypeRef::NonNull(Box::new(TypeRef::List(Box::new(TypeRef::named(
                    &resource.edge_name,
                ))))),
                EnumShape::None,
            )
            .description(d::connection_edges(name)),
        )
        .field(
            projected(
                &resource.connection_name,
                "totalCount",
                TypeRef::named_nn(TypeRef::INT),
                EnumShape::None,
            )
            .description(d::connection_total_count(name)),
        )
        .field(
            projected(
                &resource.connection_name,
                "pageInfo",
                TypeRef::named_nn("PageInfo"),
                EnumShape::None,
            )
            .description(d::CONNECTION_PAGE_INFO),
        );
    if aggregates {
        connection = aggregate_connection_fields(connection, &resource.connection_name, resource);
    }
    connection
}

/// Adds `aggregates`, and `groupedAggregates` when `resource` can be grouped, to a connection
/// over `resource`'s rows named `connection_name` (`aggregates`).
fn aggregate_connection_fields(
    connection: Object,
    connection_name: &str,
    resource: &ModelResource,
) -> Object {
    if !crate::aggregates::has_aggregates(resource) {
        return connection;
    }
    let base = resource.type_name.as_str();
    let connection = connection.field(
        projected(
            connection_name,
            "aggregates",
            TypeRef::named(format!("{base}Aggregates")),
            EnumShape::None,
        )
        .description(
            "Aggregates across the matching connection (ignoring before/after/first/last/offset)",
        ),
    );
    if crate::aggregates::group_values(resource).is_empty() {
        return connection;
    }
    let grouped = projected(
        connection_name,
        "groupedAggregates",
        TypeRef::List(Box::new(TypeRef::named_nn(format!("{base}Aggregates")))),
        EnumShape::None,
    )
    .description(
        "Grouped aggregates across the matching connection (ignoring before/after/first/last/offset)",
    )
    .argument(
        InputValue::new("groupBy", TypeRef::named_nn_list_nn(format!("{base}GroupBy"))).description(
            format!("The method to use when grouping `{base}` for these aggregates."),
        ),
    );
    if !crate::aggregates::has_having(resource) {
        return connection.field(grouped);
    }
    connection.field(
        grouped.argument(
            InputValue::new("having", TypeRef::named(format!("{base}HavingInput")))
                .description("Conditions on the grouped aggregates."),
        ),
    )
}

/// The `<Type>Aggregates` object of a connection, which `groupedAggregates` lists too: the group's
/// `keys`, and one object per function that applies to some column.
pub fn aggregate_objects(model: &Model, resource: &ModelResource) -> Vec<Object> {
    if !crate::aggregates::has_aggregates(resource) {
        return Vec::new();
    }
    let aggregates_name = format!("{}Aggregates", resource.type_name);
    let mut aggregates = Object::new(&aggregates_name).field(projected(
        &aggregates_name,
        "keys",
        TypeRef::List(Box::new(TypeRef::named(TypeRef::STRING))),
        EnumShape::None,
    ));
    let mut objects = Vec::new();
    for function in COLUMN_AGGREGATES {
        if let Some(object) = crate::aggregates::aggregate_object(model, resource, function) {
            aggregates = aggregates.field(projected(
                &aggregates_name,
                function.graphql_name(),
                TypeRef::named(crate::aggregates::aggregate_type_name(resource, function)),
                EnumShape::None,
            ));
            objects.push(object);
        }
    }
    objects.insert(0, aggregates);
    objects
}

pub fn edge_type(resource: &ModelResource) -> Object {
    use crate::descriptions as d;
    Object::new(&resource.edge_name)
        .description(d::edge_type(&resource.type_name))
        .field(
            projected(
                &resource.edge_name,
                "cursor",
                TypeRef::named("Cursor"),
                EnumShape::None,
            )
            .description(d::EDGE_CURSOR),
        )
        .field(
            projected(
                &resource.edge_name,
                "node",
                TypeRef::named(&resource.type_name),
                EnumShape::None,
            )
            .description(d::edge_node(&resource.type_name)),
        )
}

/// The connection and edge types of `resource`'s many-to-many fields, as
/// `@graphile-contrib/pg-many-to-many` names them. An edge carries the join row's other columns when
/// one join row links its two ends, and a connection over the join rows when several can.
pub fn many_to_many_types(
    model: &Arc<Model>,
    resource: &ModelResource,
    filters: &FilterSchema,
) -> Vec<Object> {
    use crate::descriptions as d;
    let mut objects = Vec::new();
    for relation in &resource.relations {
        let Some(through) = &relation.through else {
            continue;
        };
        let (Some(target), Some(junction)) = (
            model.resource(&relation.target_schema, &relation.target_table),
            model.resource(&through.schema, &through.table),
        ) else {
            continue;
        };
        if !target.behavior.select {
            continue;
        }
        let (name, junction_name) = (target.type_name.as_str(), junction.type_name.as_str());
        let connection = Object::new(&through.connection_name)
                .description(format!(
                    "A connection to a list of `{name}` values, with data from `{junction_name}`."
                ))
                .field(
                    projected(
                        &through.connection_name,
                        "nodes",
                        TypeRef::NonNull(Box::new(TypeRef::List(Box::new(TypeRef::named(name))))),
                        EnumShape::None,
                    )
                    .description(d::connection_nodes(name)),
                )
                .field(
                    projected(
                        &through.connection_name,
                        "edges",
                        TypeRef::named_nn_list_nn(&through.edge_name),
                        EnumShape::None,
                    )
                    .description(format!(
                        "A list of edges which contains the `{name}`, info from the `{junction_name}`, and the cursor to aid in pagination."
                    )),
                )
                .field(
                    projected(&through.connection_name, "pageInfo", TypeRef::named_nn("PageInfo"), EnumShape::None)
                        .description(d::CONNECTION_PAGE_INFO),
                )
                .field(
                    projected(&through.connection_name, "totalCount", TypeRef::named_nn(TypeRef::INT), EnumShape::None)
                        .description(d::connection_total_count(name)),
                );
        objects.push(if filters.aggregates() {
            aggregate_connection_fields(connection, &through.connection_name, target)
        } else {
            connection
        });
        let mut edge = Object::new(&through.edge_name)
            .description(format!(
                "A `{name}` edge in the connection, with data from `{junction_name}`."
            ))
            .field(
                projected(
                    &through.edge_name,
                    "cursor",
                    TypeRef::named("Cursor"),
                    EnumShape::None,
                )
                .description(d::EDGE_CURSOR),
            )
            .field(
                projected(
                    &through.edge_name,
                    "node",
                    TypeRef::named(name),
                    EnumShape::None,
                )
                .description(d::edge_node(name)),
            );
        if through.allows_multiple_edges {
            if junction.behavior.select {
                let mut field = projected(
                    &through.edge_name,
                    &through.edge_rows_field,
                    TypeRef::named_nn(&junction.connection_name),
                    EnumShape::None,
                )
                .description(format!(
                    "Reads and enables pagination through a set of `{junction_name}`."
                ));
                for argument in relation_arguments(model, junction, filters) {
                    field = field.argument(argument);
                }
                edge = edge.field(field);
            }
        } else {
            for field in edge_columns(junction, through) {
                let mut object_field = projected(
                    &through.edge_name,
                    &field.name,
                    non_null(codec_type(model, &field.codec), field.nullable),
                    enum_shape(&field.codec),
                );
                if let Some(description) = &field.description {
                    object_field = object_field.description(description);
                }
                edge = edge.field(object_field);
            }
        }
        objects.push(edge);
    }
    objects
}

/// The join table's columns a many-to-many edge carries: the selectable ones that are not part of
/// either side's key.
pub(crate) fn edge_columns<'a>(
    junction: &'a ModelResource,
    through: &'a rustgraphile_model::Through,
) -> impl Iterator<Item = &'a rustgraphile_model::ModelField> {
    junction.fields.iter().filter(|f| {
        f.behavior.select
            && !through.owner_columns.contains(&f.column)
            && !through.target_columns.contains(&f.column)
    })
}

pub fn page_info_type() -> Object {
    use crate::descriptions as d;
    Object::new("PageInfo")
        .description(d::PAGE_INFO_TYPE)
        .field(
            projected(
                "PageInfo",
                "hasNextPage",
                TypeRef::named_nn(TypeRef::BOOLEAN),
                EnumShape::None,
            )
            .description(d::PAGE_INFO_HAS_NEXT),
        )
        .field(
            projected(
                "PageInfo",
                "hasPreviousPage",
                TypeRef::named_nn(TypeRef::BOOLEAN),
                EnumShape::None,
            )
            .description(d::PAGE_INFO_HAS_PREVIOUS),
        )
        .field(
            projected(
                "PageInfo",
                "startCursor",
                TypeRef::named("Cursor"),
                EnumShape::None,
            )
            .description(d::PAGE_INFO_START_CURSOR),
        )
        .field(
            projected(
                "PageInfo",
                "endCursor",
                TypeRef::named("Cursor"),
                EnumShape::None,
            )
            .description(d::PAGE_INFO_END_CURSOR),
        )
}

/// Resolves a field by reading its response key from the parent JSON value.
/// Every row was already fetched by the root field's SQL statement.
pub(crate) fn project(
    shape: EnumShape,
) -> impl Fn(ResolverContext<'_>) -> FieldFuture<'_> + Send + Sync + 'static {
    // The value is already in the parent, so it is returned as it is rather than as a future.
    move |ctx| {
        // The key a field was selected under: its alias if present, otherwise its name.
        let key: &str = ctx.ctx.item.node.response_key().node.as_str();
        FieldFuture::Value(read_parent(&ctx, key, shape))
    }
}

/// Field `name` of `object`, resolved by [`project`]. The fast path completes lists of such fields.
pub(crate) fn projected(object: &str, name: &str, ty: TypeRef, shape: EnumShape) -> Field {
    crate::fast::record(object, name, &ty);
    Field::new(name, ty, project(shape))
}

/// The JSON value a resolver's parent object was read from.
pub(crate) fn parent_json<'a>(parent: &'a FieldValue<'a>) -> Option<&'a Value> {
    parent.as_value().or_else(|| parent.downcast_ref::<Value>())
}

/// The field result for `key` of the parent JSON object. Objects and lists of objects are borrowed
/// from the parent, so each row is copied only into the response. Leaves (scalars, enums and JSON
/// values, which select no fields) are copied, as GraphQL serializes them as they are.
pub(crate) fn read_parent<'a>(
    ctx: &ResolverContext<'a>,
    key: &str,
    shape: EnumShape,
) -> Option<FieldValue<'a>> {
    let parent: &'a FieldValue<'a> = ctx.parent_value;
    let value = match parent_json(parent)? {
        Value::Object(map) => map.get(key)?,
        _ => return None,
    };
    if matches!(value, Value::Null) {
        return None;
    }
    if shape == EnumShape::None && !ctx.ctx.item.node.selection_set.node.items.is_empty() {
        return crate::fast::complete_list(ctx, value).or_else(|| Some(borrow_abstract(value)));
    }
    Some(wrap_abstract(coerce_enum(value.clone(), shape)))
}

/// Like [`wrap_abstract`], but borrowing objects rather than copying them.
fn borrow_abstract(value: &Value) -> FieldValue<'_> {
    match value {
        Value::Object(map) => {
            let field = FieldValue::borrowed_any(value);
            match map.get("__typename") {
                Some(Value::String(type_name)) => field.with_type(type_name.clone()),
                _ => field,
            }
        }
        Value::List(items) => FieldValue::list(items.iter().map(borrow_abstract)),
        other => FieldValue::value(other.clone()),
    }
}

/// A JSON value as a field result. An object carrying `__typename` (rows of a polymorphic table)
/// becomes that object type, which is what interface fields need to resolve. Lists are wrapped
/// item by item.
pub(crate) fn wrap_abstract(value: Value) -> FieldValue<'static> {
    match value {
        Value::Object(map) => match map.get("__typename") {
            Some(Value::String(type_name)) => {
                let type_name = type_name.clone();
                FieldValue::value(Value::Object(map)).with_type(type_name)
            }
            _ => FieldValue::value(Value::Object(map)),
        },
        Value::List(items) => FieldValue::list(items.into_iter().map(wrap_abstract)),
        other => FieldValue::value(other),
    }
}

/// The object and input types of the standalone composite types. Each object field reads the
/// attribute by its PostgreSQL name from the composite's JSON, so aliases need no planning.
pub fn composite_types(model: &Model) -> (Vec<Object>, Vec<InputObject>) {
    model
        .composites
        .iter()
        .map(|composite| {
            let object =
                composite
                    .fields
                    .iter()
                    .fold(Object::new(&composite.type_name), |object, field| {
                        object.field(Field::new(
                            &field.name,
                            codec_type(model, &field.codec),
                            project_key(field.attribute.clone(), enum_shape(&field.codec)),
                        ))
                    });
            let input = composite.fields.iter().fold(
                InputObject::new(&composite.input_name),
                |input, field| {
                    input.field(InputValue::new(
                        &field.name,
                        input_type(model, &field.codec),
                    ))
                },
            );
            (object, input)
        })
        .unzip()
}

/// An input value as PostgreSQL reads it for a column or argument of `codec`: a composite input
/// object becomes a record literal such as `("1 Main St",12345)`, and a single value given for a
/// list becomes a list of one item, as GraphQL input coercion requires. Other values are
/// unchanged.
pub(crate) fn encode_input(
    model: &Model,
    codec: &Codec,
    value: &serde_json::Value,
) -> serde_json::Value {
    match (codec, value) {
        (Codec::Composite(name), serde_json::Value::Object(map)) => match model.composite(name) {
            Some(composite) => serde_json::Value::String(record_literal(model, composite, map)),
            None => value.clone(),
        },
        (Codec::List(inner), serde_json::Value::Array(items)) => serde_json::Value::Array(
            items
                .iter()
                .map(|item| encode_input(model, inner, item))
                .collect(),
        ),
        (Codec::List(inner), item) if !item.is_null() => {
            serde_json::Value::Array(vec![encode_input(model, inner, item)])
        }
        _ => value.clone(),
    }
}

fn record_literal(
    model: &Model,
    composite: &rustgraphile_model::ModelComposite,
    map: &serde_json::Map<String, serde_json::Value>,
) -> String {
    let quote = |text: &str| format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""));
    let items: Vec<String> = composite
        .fields
        .iter()
        .map(|field| {
            match map
                .get(&field.name)
                .map(|v| encode_input(model, &field.codec, v))
            {
                None | Some(serde_json::Value::Null) => String::new(),
                Some(serde_json::Value::String(text)) => quote(&text),
                Some(array @ serde_json::Value::Array(_)) => {
                    quote(&crate::mutations::array_literal(&array))
                }
                Some(other) => quote(&other.to_string()),
            }
        })
        .collect();
    format!("({})", items.join(","))
}

/// Like [`project`], but reads `key` rather than the field's response key.
fn project_key(
    key: String,
    shape: EnumShape,
) -> impl Fn(ResolverContext<'_>) -> FieldFuture<'_> + Send + Sync + 'static {
    move |ctx| FieldFuture::Value(read_parent(&ctx, &key, shape))
}

pub(crate) fn plain_field(name: &str, ty: TypeRef) -> Field {
    Field::new(name, ty, project(EnumShape::None))
}

fn coerce_enum(value: Value, shape: EnumShape) -> Value {
    match (shape, value) {
        (EnumShape::Enum, Value::String(s)) => Value::Enum(Name::new(s)),
        (EnumShape::EnumList, Value::List(items)) => Value::List(
            items
                .into_iter()
                .map(|item| match item {
                    Value::String(s) => Value::Enum(Name::new(s)),
                    other => other,
                })
                .collect(),
        ),
        (_, other) => other,
    }
}

/// The type of a computed field. A set of table rows is a non-null connection, as in PostGraphile.
fn computed_type(model: &Model, function: &ModelFunction) -> TypeRef {
    match &function.return_codec {
        Codec::Composite(name) if function.returns_set => {
            match model.resource(&function.schema, name) {
                Some(target) if target.behavior.select => {
                    TypeRef::named_nn(&target.connection_name)
                }
                _ => return_type(model, function, false),
            }
        }
        _ => return_type(model, function, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enum_values_are_coerced_only_for_enum_shapes() {
        assert_eq!(
            coerce_enum(Value::String("DRAFT".into()), EnumShape::Enum),
            Value::Enum(Name::new("DRAFT"))
        );
        assert_eq!(
            coerce_enum(Value::String("plain".into()), EnumShape::None),
            Value::String("plain".into())
        );
        assert_eq!(
            coerce_enum(
                Value::List(vec![Value::String("A".into())]),
                EnumShape::EnumList
            ),
            Value::List(vec![Value::Enum(Name::new("A"))])
        );
    }
}
