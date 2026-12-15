use std::collections::BTreeMap;

use crate::tags::SmartTags;

pub type Oid = u32;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Introspection {
    pub resources: Vec<Resource>,
    pub functions: Vec<Function>,
    pub types: BTreeMap<Oid, PgType>,
    /// What the connecting role may do with each table, by table OID.
    pub grants: BTreeMap<Oid, TableGrants>,
}

/// What the connecting role may do with a table: the union over every role it can become, as
/// PostgreSQL's own `has_table_privilege` and `has_column_privilege` report it. A table is
/// selectable when its table or one of its columns is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TableGrants {
    pub select: bool,
    pub insert: bool,
    pub update: bool,
    pub delete: bool,
    pub columns: BTreeMap<String, ColumnGrants>,
}

/// What the connecting role may do with one column.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ColumnGrants {
    pub select: bool,
    pub insert: bool,
    pub update: bool,
}

impl Introspection {
    pub fn resource(&self, schema: &str, name: &str) -> Option<&Resource> {
        self.resources
            .iter()
            .find(|r| r.schema == schema && r.name == name)
    }

    pub fn function(&self, schema: &str, name: &str) -> Option<&Function> {
        self.functions
            .iter()
            .find(|f| f.schema == schema && f.name == name)
    }

    pub fn pg_type(&self, oid: Oid) -> Option<&PgType> {
        self.types.get(&oid)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResourceKind {
    Table,
    View,
    MaterializedView,
    ForeignTable,
    PartitionedTable,
    /// A composite type marked `@interface mode:union`; exposed as an interface, not a table.
    CompositeType,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resource {
    pub oid: Oid,
    pub schema: String,
    pub name: String,
    pub kind: ResourceKind,
    pub description: Option<String>,
    pub tags: SmartTags,
    pub attributes: Vec<Attribute>,
    pub constraints: Vec<Constraint>,
    pub indexes: Vec<Index>,
    pub policies: Vec<Policy>,
    /// What `pg_relation_is_updatable` allows: a view that is not simple, a materialized view or
    /// a read-only foreign table takes no writes.
    pub writable: Writable,
}

/// The writes PostgreSQL accepts on a relation, triggers and rules included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Writable {
    pub insert: bool,
    pub update: bool,
    pub delete: bool,
}

impl Default for Writable {
    fn default() -> Self {
        Self {
            insert: true,
            update: true,
            delete: true,
        }
    }
}

/// A btree-style index on plain columns. Expression indexes are skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Index {
    pub name: String,
    /// Key columns in index order.
    pub columns: Vec<String>,
    pub unique: bool,
    /// Partial indexes only cover some rows, so they cannot serve every lookup.
    pub partial: bool,
}

impl Resource {
    pub fn attribute(&self, name: &str) -> Option<&Attribute> {
        self.attributes.iter().find(|a| a.name == name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attribute {
    pub name: String,
    pub type_oid: Oid,
    /// Type as rendered by `format_type`, e.g. `text[]` or `email_address`.
    pub type_name: String,
    pub not_null: bool,
    pub has_default: bool,
    /// An identity column that is `GENERATED ALWAYS`, which mutations cannot write.
    pub is_generated: bool,
    pub is_identity: bool,
    pub description: Option<String>,
    pub tags: SmartTags,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Constraint {
    PrimaryKey {
        name: String,
        columns: Vec<String>,
    },
    Unique {
        name: String,
        columns: Vec<String>,
    },
    ForeignKey {
        name: String,
        columns: Vec<String>,
        ref_schema: String,
        ref_table: String,
        ref_columns: Vec<String>,
        /// Smart tags from the constraint's comment, such as `@behavior`.
        tags: SmartTags,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyCommand {
    All,
    Select,
    Insert,
    Update,
    Delete,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    pub name: String,
    pub command: PolicyCommand,
    pub permissive: bool,
    /// Role OIDs the policy applies to. An empty list or OID 0 means `PUBLIC`.
    pub roles: Vec<Oid>,
    pub using: Option<String>,
    pub with_check: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Volatility {
    Immutable,
    Stable,
    Volatile,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Function {
    pub oid: Oid,
    pub schema: String,
    pub name: String,
    pub volatility: Volatility,
    pub returns_set: bool,
    pub return_type: Oid,
    /// `STRICT`: the function returns null when any argument is null.
    pub strict: bool,
    pub args: Vec<FunctionArg>,
    pub description: Option<String>,
    pub tags: SmartTags,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionArg {
    pub name: Option<String>,
    pub type_oid: Oid,
    /// The argument has a default, so a call may leave it out.
    pub has_default: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgType {
    pub oid: Oid,
    pub schema: String,
    pub name: String,
    pub kind: TypeKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeKind {
    Base,
    Enum {
        labels: Vec<String>,
    },
    Domain {
        base: Oid,
    },
    Array {
        element: Oid,
    },
    /// A composite type. `attributes` lists the `(name, type)` of each attribute of a standalone
    /// type (`CREATE TYPE ... AS (...)`); it is empty for the row type of a table or view.
    Composite {
        attributes: Vec<(String, Oid)>,
    },
    Range {
        subtype: Oid,
    },
    Other,
}
