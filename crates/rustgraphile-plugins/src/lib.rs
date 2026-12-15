//! The built-in plugins, packaged apart from the core crates. They use only the public API that
//! external plugin crates use.
//!
//! [`ManyToMany`] stays in `rustgraphile-model`, because the model builds join-table relations
//! itself. The filter operators also stay in `rustgraphile-schema`, since the default filter
//! configuration needs them.

mod fulltext;
mod model;
mod schema;
mod uploads;

pub use fulltext::{FullTextFilter, FullTextOperators};
pub use model::{PgOmitArchived, PostGis, SimplifyInflection};
pub use schema::{
    ConnectionFilter, FancyMutations, PgAggregates, PgOrderByRelated, RateLimits, ReasonableLimits,
};
pub use uploads::{ObjectStoreUploads, UploadStorage, Uploads};

use std::sync::Arc;

use rustgraphile_model::{ManyToMany, ModelPlugin};

/// The built-in model plugin with the given name, if there is one.
pub fn builtin_model_plugin(name: &str) -> Option<Arc<dyn ModelPlugin>> {
    match name {
        "simplify-inflection" => Some(Arc::new(SimplifyInflection)),
        "omit-archived" => Some(Arc::new(PgOmitArchived)),
        "postgis" => Some(Arc::new(PostGis)),
        "many-to-many" => Some(Arc::new(ManyToMany)),
        _ => None,
    }
}
