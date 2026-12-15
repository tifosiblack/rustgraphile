//! GraphQL-facing model: names, codecs, relations and omissions derived from
//! an introspection snapshot.

mod codec;
mod inflect;
mod model;
mod plugin;

pub use codec::{
    Codec, Scalar, Spatial, SpatialKind, SpatialSubtype, codec_for, parse_spatial_type,
};
pub use inflect::{
    Inflector, V5Inflector, camel_case, constant_case, pascal_case, pluralize, singularize,
};
pub use model::*;
pub use plugin::{
    ArchiveColumn, ArchiveKind, ManyToMany, ModelPlugin, RelationNaming, prepare_introspection,
};
pub use rustgraphile_introspect as introspect;
pub use rustgraphile_introspect::Volatility;
