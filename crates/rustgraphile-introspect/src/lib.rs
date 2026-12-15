//! PostgreSQL catalog introspection.
//!
//! [`introspect`] reads tables, views, columns, constraints, policies, enums,
//! domains, arrays and plain SQL functions for a set of schemas. Comments are
//! parsed into descriptions and smart tags (`@omit`, `@name`, ...).

mod model;
mod query;
pub mod tags;
mod tls;

pub use model::*;
pub use query::{connect, introspect};
pub use tls::{Tls, tls_connector};
pub use tokio_postgres::Client;

#[derive(Debug, thiserror::Error)]
pub enum IntrospectError {
    #[error("database error: {0}")]
    Db(#[from] tokio_postgres::Error),
}
