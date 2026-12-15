//! Hooks that change the model before the GraphQL schema is built.

use std::fmt::Debug;
use std::sync::Arc;

use rustgraphile_introspect::{Attribute, Introspection, Resource};

use crate::model::{Behavior, NodeMutations, RelationKind, UniqueKey};

/// Changes to the model, applied in the order the plugins are given.
pub trait ModelPlugin: Send + Sync + Debug {
    /// Identifies the plugin in debug output and in `--plugins`.
    fn name(&self) -> &'static str;

    /// Edits the introspection snapshot before the model is built.
    fn on_introspected(&self, _intro: &mut Introspection) {}

    /// Renames a column's generated field. `default` is the name the inflector chose.
    fn field_name(&self, _resource: &Resource, _attribute: &Attribute, default: String) -> String {
        default
    }

    /// Renames a table's root connection field. `default` is the name the inflector chose,
    /// such as `allUsers` for the `User` type.
    fn all_rows_field_name(
        &self,
        _resource: &Resource,
        _type_name: &str,
        default: String,
    ) -> String {
        default
    }

    /// Renames a relation field. `default` is the name the inflector chose, such as
    /// `postsByAuthorId`. Many-to-many relations are not passed here.
    fn relation_field_name(&self, _relation: &RelationNaming<'_>, default: String) -> String {
        default
    }

    /// Renames a unique key's root lookup field and its update and delete mutations.
    fn unique_key_names(&self, _resource: &Resource, _type_name: &str, _key: &mut UniqueKey) {}

    /// Renames a table's node-ID mutations, its mutation input types and its patch field.
    fn node_mutation_names(
        &self,
        _resource: &Resource,
        _type_name: &str,
        _names: &mut NodeMutations,
    ) {
    }

    /// Renames the root field that fetches a `type_name` row by its node ID. `default` is the name
    /// the inflector chose, such as `user`.
    fn node_lookup_field(&self, _type_name: &str, default: String) -> String {
        default
    }

    /// Adjusts a resource's behavior after its `@behavior` tags are read.
    fn resource_behavior(&self, _resource: &Resource, _behavior: &mut Behavior) {}

    /// Adjusts a column's behavior after its `@behavior` tags are read.
    fn attribute_behavior(
        &self,
        _resource: &Resource,
        _attribute: &Attribute,
        _behavior: &mut Behavior,
    ) {
    }

    /// The column that marks a row as archived (soft-deleted), if the table has one. Root
    /// connections hide archived rows unless the caller asks for them.
    fn archive_column(&self, _resource: &Resource) -> Option<ArchiveColumn> {
        None
    }

    /// Whether `geometry` and `geography` columns are typed by their subtype and SRID, with GeoJSON
    /// input and output (the `postgis` plugin). Without it they are text, as PostgreSQL renders them.
    fn spatial_types(&self) -> bool {
        false
    }
}

/// A foreign-key relation being named. The field goes on `owner` and reaches `remote` rows; each
/// `owner_columns` entry matches the `remote_columns` entry at the same index.
#[derive(Debug, Clone, Copy)]
pub struct RelationNaming<'a> {
    pub kind: RelationKind,
    pub owner: &'a Resource,
    pub owner_type: &'a str,
    pub owner_columns: &'a [String],
    pub remote: &'a Resource,
    pub remote_type: &'a str,
    pub remote_columns: &'a [String],
}

/// How a table marks archived rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveKind {
    /// A boolean that is true for archived rows.
    Flag,
    /// A timestamp that is set for archived rows and null otherwise.
    Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveColumn {
    pub column: String,
    pub kind: ArchiveKind,
}

/// Runs every plugin's `on_introspected` hook, in order.
pub fn prepare_introspection(intro: &mut Introspection, plugins: &[Arc<dyn ModelPlugin>]) {
    for plugin in plugins {
        plugin.on_introspected(intro);
    }
}

/// Relations through join tables, such as `tagsByPostTagPostIdAndTagId`. The model builds them only when this
/// plugin is applied.
#[derive(Debug)]
pub struct ManyToMany;

impl ModelPlugin for ManyToMany {
    fn name(&self) -> &'static str {
        "many-to-many"
    }
}
