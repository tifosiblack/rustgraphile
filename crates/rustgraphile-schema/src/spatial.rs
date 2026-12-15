//! PostGIS spatial types, as `@graphile/postgis` exposes them: a `geojson` field on every type, one
//! object type per kind, subtype and dimensions, and an interface per kind that they all implement.
//! A column whose type takes any subtype is typed by the interface, and its value resolves to the
//! object type named by its GeoJSON type.
//!
//! A spatial column's value is `{srid, zmflag, geojson}`, as `spatial_expr` in `rustgraphile-sql`
//! selects it. Each nested geometry is an object of the same shape, with the SRID and dimensions of
//! the value it came from.

use async_graphql::dynamic::{
    Field, FieldFuture, FieldValue, Interface, InterfaceField, Object, TypeRef,
};
use async_graphql::{Name, Value};
use rustgraphile_model::{Codec, Model, Spatial, SpatialKind, SpatialSubtype};

use crate::types::{parent_json, wrap_abstract};

/// The scalar for GeoJSON: the `geojson` field of every spatial type, and the input of a spatial column.
pub const GEOJSON: &str = "GeoJSON";

const DIMENSIONS: [(bool, bool); 4] = [(false, false), (true, false), (false, true), (true, true)];

pub fn interface_name(kind: SpatialKind) -> &'static str {
    match kind {
        SpatialKind::Geometry => "GeometryInterface",
        SpatialKind::Geography => "GeographyInterface",
    }
}

/// The object type of a subtype and its dimensions, such as `GeometryPointZ`.
pub fn type_name(kind: SpatialKind, subtype: SpatialSubtype, has_z: bool, has_m: bool) -> String {
    let prefix = match kind {
        SpatialKind::Geometry => "Geometry",
        SpatialKind::Geography => "Geography",
    };
    let dims = format!(
        "{}{}",
        if has_z { "Z" } else { "" },
        if has_m { "M" } else { "" }
    );
    format!("{prefix}{}{dims}", subtype.name())
}

/// The GraphQL type of a spatial column: its object type when its subtype is known, and otherwise
/// the interface of its kind.
pub fn column_type_name(spatial: &Spatial) -> String {
    match spatial.subtype {
        Some(subtype) => type_name(spatial.kind, subtype, spatial.has_z, spatial.has_m),
        None => interface_name(spatial.kind).to_owned(),
    }
}

/// The kinds of the model's spatial columns, in the order they first appear.
fn kinds(model: &Model) -> Vec<SpatialKind> {
    let mut kinds = Vec::new();
    for field in model.resources.iter().flat_map(|r| &r.fields) {
        if let Codec::Spatial(spatial) = &field.codec
            && !kinds.contains(&spatial.kind)
        {
            kinds.push(spatial.kind);
        }
    }
    kinds
}

pub fn interfaces(model: &Model) -> Vec<Interface> {
    kinds(model)
        .into_iter()
        .map(|kind| {
            Interface::new(interface_name(kind))
                .description(format!(
                    "All {} types implement this interface",
                    interface_name(kind).trim_end_matches("Interface")
                ))
                .field(InterfaceField::new("geojson", TypeRef::named(GEOJSON)))
                .field(InterfaceField::new("srid", TypeRef::named_nn(TypeRef::INT)))
        })
        .collect()
}

/// Every object type of the model's spatial kinds, one per subtype and dimension combination. The
/// interface needs all of them, so they are generated whenever the kind is used.
pub fn objects(model: &Model) -> Vec<Object> {
    kinds(model)
        .into_iter()
        .flat_map(|kind| {
            SpatialSubtype::ALL.into_iter().flat_map(move |subtype| {
                DIMENSIONS
                    .into_iter()
                    .map(move |(has_z, has_m)| object(kind, subtype, has_z, has_m))
            })
        })
        .collect()
}

fn object(kind: SpatialKind, subtype: SpatialSubtype, has_z: bool, has_m: bool) -> Object {
    let mut object = Object::new(type_name(kind, subtype, has_z, has_m))
        .implement(interface_name(kind))
        .field(computed("geojson", TypeRef::named(GEOJSON), |v| {
            member(v, "geojson").cloned()
        }))
        .field(computed("srid", TypeRef::named_nn(TypeRef::INT), |v| {
            member(v, "srid").cloned()
        }));
    for field in subtype_fields(kind, subtype, has_z, has_m) {
        object = object.field(field);
    }
    object
}

/// The fields a subtype adds to the common `geojson` and `srid`, named as the subtype's shape.
fn subtype_fields(
    kind: SpatialKind,
    subtype: SpatialSubtype,
    has_z: bool,
    has_m: bool,
) -> Vec<Field> {
    let named = |sub: SpatialSubtype| type_name(kind, sub, has_z, has_m);
    let one = |sub: SpatialSubtype| TypeRef::named(named(sub));
    let many = |sub: SpatialSubtype| TypeRef::List(Box::new(TypeRef::named(named(sub))));
    let float = || TypeRef::named(TypeRef::FLOAT);
    match subtype {
        SpatialSubtype::Point => {
            let (x, y, z) = match kind {
                SpatialKind::Geometry => ("x", "y", "z"),
                SpatialKind::Geography => ("longitude", "latitude", "height"),
            };
            let mut fields = vec![
                computed(x, float(), |v| coordinate(v, 0)),
                computed(y, float(), |v| coordinate(v, 1)),
            ];
            if has_z {
                fields.push(computed(z, float(), |v| coordinate(v, 2)));
            }
            fields
        }
        SpatialSubtype::LineString => vec![computed("points", many(SpatialSubtype::Point), |v| {
            nested_list(v, "Point", 0)
        })],
        SpatialSubtype::Polygon => vec![
            computed("exterior", one(SpatialSubtype::LineString), |v| {
                nested_at(v, "LineString", 0)
            }),
            computed("interiors", many(SpatialSubtype::LineString), |v| {
                nested_list(v, "LineString", 1)
            }),
        ],
        SpatialSubtype::MultiPoint => vec![computed("points", many(SpatialSubtype::Point), |v| {
            nested_list(v, "Point", 0)
        })],
        SpatialSubtype::MultiLineString => vec![computed(
            "lineStrings",
            many(SpatialSubtype::LineString),
            |v| nested_list(v, "LineString", 0),
        )],
        SpatialSubtype::MultiPolygon => {
            vec![computed("polygons", many(SpatialSubtype::Polygon), |v| {
                nested_list(v, "Polygon", 0)
            })]
        }
        SpatialSubtype::GeometryCollection => vec![computed(
            "geometries",
            TypeRef::List(Box::new(TypeRef::named(interface_name(kind)))),
            move |v| geometries(kind, v),
        )],
    }
}

/// The field of an object type that a spatial column is. Its value is read under the response key,
/// as the other columns are. A value of an interface type names its object type by its GeoJSON type.
pub fn column_field(name: &str, ty: TypeRef, spatial: &Spatial) -> Field {
    let kind = spatial.kind;
    let interface = spatial.subtype.is_none();
    Field::new(name, ty, move |ctx| {
        let key: &str = ctx.ctx.item.node.response_key().node.as_str();
        let value = parent_json(ctx.parent_value).and_then(|parent| member(parent, key));
        let result = match value {
            None | Some(Value::Null) => None,
            Some(value) if interface => {
                let type_name = typename_of(value, kind);
                type_name.map(|name| FieldValue::value(value.clone()).with_type(name))
            }
            Some(value) => Some(FieldValue::value(value.clone())),
        };
        FieldFuture::Value(result)
    })
}

/// A field computed from the parent's JSON, with `compute`.
fn computed(
    name: &str,
    ty: TypeRef,
    compute: impl Fn(&Value) -> Option<Value> + Send + Sync + 'static,
) -> Field {
    Field::new(name, ty, move |ctx| {
        let value = parent_json(ctx.parent_value).and_then(&compute);
        FieldFuture::Value(value.map(wrap_abstract))
    })
}

fn member<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    match value {
        Value::Object(map) => map.get(key),
        _ => None,
    }
}

fn coordinates(value: &Value) -> Option<&Vec<Value>> {
    match member(member(value, "geojson")?, "coordinates")? {
        Value::List(items) => Some(items),
        _ => None,
    }
}

/// The coordinate at `index` as a `Float`, which GraphQL serializes with a decimal point.
fn coordinate(value: &Value, index: usize) -> Option<Value> {
    match coordinates(value)?.get(index)? {
        Value::Number(number) => Some(Value::Number(serde_json::Number::from_f64(
            number.as_f64()?,
        )?)),
        _ => None,
    }
}

/// The SRID and dimension flags of a value, as the object types of its subtype need them.
fn dimensions(value: &Value) -> (bool, bool) {
    let flag = match member(value, "zmflag") {
        Some(Value::Number(number)) => number.as_i64().unwrap_or(0),
        _ => 0,
    };
    (flag & 2 != 0, flag & 1 != 0)
}

/// The object type a value of an interface resolves to: its GeoJSON type with its dimensions.
fn typename_of(value: &Value, kind: SpatialKind) -> Option<String> {
    let Value::String(geojson_type) = member(member(value, "geojson")?, "type")? else {
        return None;
    };
    let subtype = SpatialSubtype::from_name(geojson_type)?;
    let (has_z, has_m) = dimensions(value);
    Some(type_name(kind, subtype, has_z, has_m))
}

/// A nested geometry of `parent`'s SRID and dimensions, with the GeoJSON `geojson_type` and `coordinates`.
fn nested(parent: &Value, geojson: Value) -> Value {
    object_of([
        (
            "srid",
            member(parent, "srid").cloned().unwrap_or(Value::Null),
        ),
        (
            "zmflag",
            member(parent, "zmflag").cloned().unwrap_or(Value::Null),
        ),
        ("geojson", geojson),
    ])
}

fn geojson(geojson_type: &str, coordinates: Value) -> Value {
    object_of([
        ("type", Value::String(geojson_type.to_owned())),
        ("coordinates", coordinates),
    ])
}

fn object_of<const N: usize>(entries: [(&str, Value); N]) -> Value {
    Value::Object(
        entries
            .into_iter()
            .map(|(key, value)| (Name::new(key), value))
            .collect(),
    )
}

/// The `geojson_type` geometry at each element of `value`'s coordinates, skipping the first `skip`.
fn nested_list(value: &Value, geojson_type: &str, skip: usize) -> Option<Value> {
    let items = coordinates(value)?
        .iter()
        .skip(skip)
        .map(|c| nested(value, geojson(geojson_type, c.clone())))
        .collect();
    Some(Value::List(items))
}

/// The `geojson_type` geometry at element `index` of `value`'s coordinates.
fn nested_at(value: &Value, geojson_type: &str, index: usize) -> Option<Value> {
    let c = coordinates(value)?.get(index)?;
    Some(nested(value, geojson(geojson_type, c.clone())))
}

/// The members of a geometry collection. Each names its object type, which depends on its own GeoJSON
/// type and on the dimensions the collection shares with them.
fn geometries(kind: SpatialKind, value: &Value) -> Option<Value> {
    let Value::List(members) = member(member(value, "geojson")?, "geometries")? else {
        return None;
    };
    let (has_z, has_m) = dimensions(value);
    let items = members
        .iter()
        .filter_map(|member_geojson| {
            let Value::String(geojson_type) = member(member_geojson, "type")? else {
                return None;
            };
            let subtype = SpatialSubtype::from_name(geojson_type)?;
            let name = type_name(kind, subtype, has_z, has_m);
            let mut item = nested(value, member_geojson.clone());
            if let Value::Object(map) = &mut item {
                map.insert(Name::new("__typename"), Value::String(name));
            }
            Some(item)
        })
        .collect();
    Some(Value::List(items))
}
