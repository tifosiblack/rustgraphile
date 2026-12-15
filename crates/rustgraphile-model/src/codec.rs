//! Maps PostgreSQL types to GraphQL codecs.

use std::collections::BTreeMap;

use rustgraphile_introspect::{Oid, PgType, TypeKind};

/// Built-in GraphQL scalars produced from PostgreSQL base types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scalar {
    Int,
    BigInt,
    BigFloat,
    Float,
    Boolean,
    String,
    Uuid,
    Datetime,
    Date,
    Time,
    Json,
    Interval,
    Bytes,
    /// `inet`: an IP address, as PostGraphile names it.
    Inet,
    /// `hstore`: key/value pairs. Values are sent as text, not as a JSON object.
    Hstore,
}

impl Scalar {
    pub fn graphql_name(self) -> &'static str {
        match self {
            Scalar::Int => "Int",
            Scalar::BigInt => "BigInt",
            Scalar::BigFloat => "BigFloat",
            Scalar::Float => "Float",
            Scalar::Boolean => "Boolean",
            Scalar::String => "String",
            Scalar::Uuid => "UUID",
            Scalar::Datetime => "Datetime",
            Scalar::Date => "Date",
            Scalar::Time => "Time",
            Scalar::Json => "JSON",
            Scalar::Interval => "Interval",
            Scalar::Bytes => "Base64EncodedBinary",
            Scalar::Inet => "InternetAddress",
            Scalar::Hstore => "KeyValueHash",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Codec {
    Scalar(Scalar),
    Enum {
        oid: Oid,
        name: String,
    },
    List(Box<Codec>),
    Composite(String),
    /// A range over a scalar element, e.g. `int4range`. Read as `{ start, end }` bounds.
    Range {
        name: String,
        element: Box<Codec>,
        /// The element type's name, usable as a cast target, e.g. `int4`.
        element_type: String,
    },
    /// A type with no mapping yet. Exposed as `String` by the schema layer.
    Unsupported(String),
    /// A domain over a scalar, e.g. `email_address`. It is its own GraphQL scalar and otherwise
    /// behaves as its base type.
    Domain {
        name: String,
        base: Box<Codec>,
    },
}

impl Codec {
    /// The codec with domains resolved to their base type. Behaviour (filtering, ordering, output
    /// casts) follows the base type; only the GraphQL type name comes from the domain.
    pub fn base(&self) -> &Codec {
        match self {
            Codec::Domain { base, .. } => base.base(),
            other => other,
        }
    }
}

/// Resolves the codec for a type OID. Domains over scalars keep their name, other domains resolve
/// to their base type, and arrays map to lists.
pub fn codec_for(types: &BTreeMap<Oid, PgType>, oid: Oid) -> Codec {
    let Some(ty) = types.get(&oid) else {
        return Codec::Unsupported(format!("oid {oid}"));
    };
    match &ty.kind {
        TypeKind::Enum { .. } => Codec::Enum {
            oid,
            name: ty.name.clone(),
        },
        TypeKind::Domain { base } => match codec_for(types, *base) {
            base @ Codec::Scalar(_) | base @ Codec::Domain { .. } => Codec::Domain {
                name: ty.name.clone(),
                base: Box::new(base),
            },
            other => other,
        },
        TypeKind::Array { element } => Codec::List(Box::new(codec_for(types, *element))),
        TypeKind::Composite { .. } => Codec::Composite(ty.name.clone()),
        TypeKind::Base => match scalar_for(&ty.name) {
            Some(scalar) => Codec::Scalar(scalar),
            None => Codec::Unsupported(ty.name.clone()),
        },
        TypeKind::Range { subtype } => match codec_for(types, *subtype).base() {
            element @ Codec::Scalar(_) => Codec::Range {
                name: ty.name.clone(),
                element: Box::new(element.clone()),
                element_type: types
                    .get(subtype)
                    .map(|t| t.name.clone())
                    .unwrap_or_default(),
            },
            _ => Codec::Unsupported(ty.name.clone()),
        },
        TypeKind::Other => Codec::Unsupported(ty.name.clone()),
    }
}

fn scalar_for(pg_name: &str) -> Option<Scalar> {
    Some(match pg_name {
        "int2" | "int4" => Scalar::Int,
        "int8" => Scalar::BigInt,
        "numeric" => Scalar::BigFloat,
        "float4" | "float8" => Scalar::Float,
        "bool" => Scalar::Boolean,
        "text" | "varchar" | "bpchar" | "name" | "citext" => Scalar::String,
        "uuid" => Scalar::Uuid,
        "timestamptz" | "timestamp" => Scalar::Datetime,
        "date" => Scalar::Date,
        "time" | "timetz" => Scalar::Time,
        "json" | "jsonb" => Scalar::Json,
        "interval" => Scalar::Interval,
        "bytea" => Scalar::Bytes,
        "inet" => Scalar::Inet,
        "hstore" => Scalar::Hstore,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base(oid: Oid, name: &str) -> (Oid, PgType) {
        (
            oid,
            PgType {
                oid,
                schema: "pg_catalog".into(),
                name: name.into(),
                kind: TypeKind::Base,
            },
        )
    }

    #[test]
    fn maps_base_types_to_scalars() {
        let types: BTreeMap<_, _> = [base(23, "int4"), base(20, "int8"), base(1043, "varchar")]
            .into_iter()
            .collect();
        assert_eq!(codec_for(&types, 23), Codec::Scalar(Scalar::Int));
        assert_eq!(codec_for(&types, 20), Codec::Scalar(Scalar::BigInt));
        assert_eq!(codec_for(&types, 1043), Codec::Scalar(Scalar::String));
    }

    #[test]
    fn domains_keep_their_name_and_arrays_map_to_lists() {
        let mut types: BTreeMap<_, _> = [base(25, "text")].into_iter().collect();
        types.insert(
            900,
            PgType {
                oid: 900,
                schema: "public".into(),
                name: "email".into(),
                kind: TypeKind::Domain { base: 25 },
            },
        );
        types.insert(
            901,
            PgType {
                oid: 901,
                schema: "pg_catalog".into(),
                name: "_text".into(),
                kind: TypeKind::Array { element: 25 },
            },
        );
        let domain = codec_for(&types, 900);
        assert_eq!(
            domain,
            Codec::Domain {
                name: "email".into(),
                base: Box::new(Codec::Scalar(Scalar::String)),
            }
        );
        assert_eq!(domain.base(), &Codec::Scalar(Scalar::String));
        assert_eq!(
            codec_for(&types, 901),
            Codec::List(Box::new(Codec::Scalar(Scalar::String)))
        );
    }

    #[test]
    fn ranges_and_unknown_oids_are_unsupported() {
        let mut types = BTreeMap::new();
        types.insert(
            3904,
            PgType {
                oid: 3904,
                schema: "pg_catalog".into(),
                name: "int4range".into(),
                kind: TypeKind::Range { subtype: 23 },
            },
        );
        assert_eq!(
            codec_for(&types, 3904),
            Codec::Unsupported("int4range".into())
        );
        assert_eq!(codec_for(&types, 1), Codec::Unsupported("oid 1".into()));
    }
}
