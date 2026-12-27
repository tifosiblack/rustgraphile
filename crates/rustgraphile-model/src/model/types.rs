//! The model types: resources, fields, relations, functions, enums and their behaviors.

use super::*;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ModelError {
    #[error("duplicate {kind} name `{name}`")]
    DuplicateName { kind: &'static str, name: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Model {
    pub resources: Vec<ModelResource>,
    pub enums: Vec<ModelEnum>,
    pub functions: Vec<ModelFunction>,
    /// Unions declared with `@unionMember`.
    pub unions: Vec<ModelUnion>,
    /// Standalone composite types that columns or functions use.
    pub composites: Vec<ModelComposite>,
    /// Non-fatal issues, e.g. columns exposed as `String` because their type is unsupported.
    pub warnings: Vec<String>,
    /// Position of each resource in `resources`, by schema then table.
    pub(super) resource_index: HashMap<String, HashMap<String, usize>>,
    /// Node lookup fields that plugins renamed, by type name. See [`Model::node_lookup_field`].
    pub(super) node_lookups: HashMap<String, String>,
}

/// A standalone composite type (`CREATE TYPE address AS (street text, zip text)`) that a column or
/// function uses. It is an object type for output and an input type for writes, as in PostGraphile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelComposite {
    pub pg_name: String,
    /// The object type, e.g. `Address`.
    pub type_name: String,
    /// The input type, e.g. `AddressInput`.
    pub input_name: String,
    pub fields: Vec<CompositeField>,
}

/// One attribute of a [`ModelComposite`]. Attributes are always nullable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompositeField {
    pub name: String,
    pub attribute: String,
    pub codec: Codec,
}

/// A GraphQL union of object types, one per table tagged `@unionMember <name>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelUnion {
    pub name: String,
    /// The `(schema, table)` of each member.
    pub members: Vec<(String, String)>,
}

/// A singular field whose value is one of several tables, chosen by which foreign key is set
/// (`@ref <field> to:<Union> singular` with `@refVia <field> via:...`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnionRef {
    pub field_name: String,
    pub union: String,
    /// Tried in order; the first foreign key that is set and matches a row supplies the value.
    pub via: Vec<UnionVia>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnionVia {
    pub target_schema: String,
    pub target_table: String,
    /// Columns of the referencing table, paired index for index with `target_columns`.
    pub local_columns: Vec<String>,
    pub target_columns: Vec<String>,
}

impl Model {
    /// The root field that fetches a `type_name` row by its node ID: `user(id:)` by default.
    pub fn node_lookup_field(&self, type_name: &str) -> String {
        self.node_lookups
            .get(type_name)
            .cloned()
            .unwrap_or_else(|| crate::camel_case(type_name))
    }

    pub fn resource(&self, schema: &str, table: &str) -> Option<&ModelResource> {
        let matches = |r: &&ModelResource| r.schema == schema && r.table == table;
        let indexed = self
            .resource_index
            .get(schema)
            .and_then(|tables| tables.get(table))
            .and_then(|&i| self.resources.get(i));
        // `resources` is public, so the index is checked and a stale one falls back to a scan.
        match indexed {
            Some(resource) if matches(&resource) => Some(resource),
            _ => self.resources.iter().find(matches),
        }
    }

    pub fn function(&self, schema: &str, name: &str) -> Option<&ModelFunction> {
        self.functions
            .iter()
            .find(|f| f.schema == schema && f.name == name)
    }

    /// The standalone composite type a [`Codec::Composite`] names, if it is not a table's row type.
    pub fn composite(&self, pg_name: &str) -> Option<&ModelComposite> {
        self.composites.iter().find(|c| c.pg_name == pg_name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelResource {
    pub schema: String,
    pub table: String,
    pub kind: ResourceKind,
    pub type_name: String,
    pub connection_name: String,
    pub edge_name: String,
    pub all_field_name: String,
    pub description: Option<String>,
    pub behavior: Behavior,
    pub fields: Vec<ModelField>,
    pub unique_keys: Vec<UniqueKey>,
    pub mutations: NodeMutations,
    pub relations: Vec<Relation>,
    /// Key columns of each non-partial index on the table, in index order.
    pub index_keys: Vec<Vec<String>>,
    /// Functions taking this table's row as their only argument, exposed as fields on it.
    pub computed: Vec<ModelFunction>,
    /// `@maxRecordsPerPage`: the largest `first` a root connection accepts, as written in the tag.
    pub max_records_per_page: Option<String>,
    /// `@defaultRecordsPerPage`: the `first` a root connection uses when none is given, as written.
    pub default_records_per_page: Option<String>,
    /// The words of `@rateLimits`, e.g. `connection:authenticated:10/60s`.
    pub rate_limits: Vec<String>,
    /// Set for a polymorphic interface (`@interface`).
    pub polymorphic: Option<Polymorphic>,
    /// Singular fields that return a `@unionMember` union (`@ref`).
    pub union_refs: Vec<UnionRef>,
    /// The GraphQL interface this table implements (`@implements`).
    pub implements: Option<String>,
    /// The column that marks archived rows, when a plugin says so.
    pub archive: Option<ArchiveColumn>,
    /// Set for a table that a relational interface's `@type` references.
    pub relational_base: Option<RelationalBase>,
    /// Relations between a relational interface and its types. They are hidden from the
    /// schema's fields, as in PostGraphile, but can still be filtered on.
    pub filter_relations: Vec<Relation>,
    /// Fields that schema plugins add to the row type, with the columns their resolvers read.
    /// `build_schema` fills it.
    pub plugin_fields: Vec<PluginField>,
}

/// A field a schema plugin adds to a row type. Reads fetch `columns` (SQL names) for its resolver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginField {
    pub name: String,
    pub columns: Vec<String>,
}

/// The `@interface mode:relational` table that a table holds one type of. As in PostGraphile, the
/// table's type implements the interface and carries the interface table's columns, which reads
/// join in through the shared primary key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationalBase {
    /// The interface table, in this table's schema.
    pub table: String,
    /// The GraphQL interface the type implements.
    pub interface: String,
    /// `(this table's column, interface table's column)` pairs of the shared primary key.
    pub key: Vec<(String, String)>,
    /// The interface table's columns added to this table's fields.
    pub inherited: Vec<String>,
}

/// A polymorphic table: the interface of `@interface`, and the `@type` tags that define its types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Polymorphic {
    pub mode: PolymorphicMode,
    pub type_column: String,
    pub types: Vec<PolymorphicType>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolymorphicMode {
    /// Every type's columns live in the interface's table.
    Single,
    /// Each type adds the columns of a table that shares the interface's primary key.
    Relational,
    /// A composite type whose members are the tables that `@implements` it. Members are
    /// unioned in SQL, and each carries its own columns.
    Union,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolymorphicType {
    /// The `type_column` value that selects this type.
    pub value: String,
    /// The GraphQL object type name.
    pub name: String,
    /// Single mode: columns only this type exposes. Every other column belongs to the interface.
    pub attributes: Vec<String>,
    /// Relational mode: the table, in the interface's schema, that holds this type's columns.
    pub references: Option<String>,
    /// Union mode: the member's own columns.
    pub columns: Vec<String>,
}

impl Polymorphic {
    /// Columns that some type claims as its own, and so are left off the interface.
    pub fn all_attributes(&self) -> Vec<String> {
        self.types
            .iter()
            .flat_map(|t| t.attributes.iter().cloned())
            .collect()
    }
}

impl ModelResource {
    /// True when some index starts with `columns`, so a lookup on them can use it.
    pub fn has_index_on(&self, columns: &[String]) -> bool {
        self.index_keys.iter().any(|keys| keys.starts_with(columns))
    }

    /// True when some index has every one of `columns` among its keys, in any order and
    /// position, or when the relation cannot have indexes. This is PostGraphile's test for
    /// exposing a relation from the referenced side.
    pub fn has_index_covering(&self, columns: &[String]) -> bool {
        !can_have_indexes(self.kind)
            || self
                .index_keys
                .iter()
                .any(|keys| columns.iter().all(|c| keys.contains(c)))
    }
}

/// Tables, materialized views and foreign tables can have indexes. Other relations (views,
/// partitioned tables, composite types) are not checked, as in PostGraphile.
pub(super) fn can_have_indexes(kind: ResourceKind) -> bool {
    matches!(
        kind,
        ResourceKind::Table | ResourceKind::MaterializedView | ResourceKind::ForeignTable
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelField {
    pub name: String,
    pub column: String,
    pub codec: Codec,
    pub nullable: bool,
    pub has_default: bool,
    /// An identity column that is `GENERATED ALWAYS`, which mutations cannot write.
    pub is_generated: bool,
    pub is_identity: bool,
    pub description: Option<String>,
    pub behavior: Behavior,
    /// The PostgreSQL type as `format_type` renders it, e.g. `text[]` or `email_address`.
    pub pg_type: String,
    /// False when the index policy hides this column from filters and ordering.
    pub indexed: bool,
    /// True when the column is tagged `@upload`: a mutation takes a file for it, and the file goes
    /// to the upload store configured on the schema instead of the row.
    pub upload: bool,
    /// The words of `@rateLimits` on the column, e.g. `field:authenticated:5/60s`.
    pub rate_limits: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UniqueKey {
    pub columns: Vec<String>,
    pub is_primary: bool,
    pub lookup_field: String,
    pub update_field: String,
    pub update_input: String,
    pub update_payload: String,
    pub delete_field: String,
    pub delete_input: String,
    pub delete_payload: String,
}

/// Mutation and input-type names for a resource, derived from its type name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeMutations {
    pub create_field: String,
    pub create_input: String,
    pub create_payload: String,
    pub update_field: String,
    pub update_input: String,
    pub update_payload: String,
    pub delete_field: String,
    pub delete_input: String,
    pub delete_payload: String,
    pub input_type: String,
    pub patch_type: String,
    /// The update inputs' field that holds the patch, e.g. `userPatch`.
    pub patch_field: String,
    pub deleted_id_field: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Relation {
    pub field_name: String,
    /// The name the inflector gave the field before plugins renamed it. `pg-order-by-related` names
    /// its sort values after it.
    pub inflected_name: String,
    pub kind: RelationKind,
    pub local_columns: Vec<String>,
    pub target_schema: String,
    pub target_table: String,
    pub target_columns: Vec<String>,
    /// Set only for `ManyToMany`: the join table that connects the two sides.
    pub through: Option<Through>,
    /// The `@behavior` of the table reached, then of the foreign key's constraint, with
    /// `@forwardBehavior` or `@backwardBehavior` for this direction.
    pub behavior: Behavior,
}

/// A join table. `owner_columns` reference the owner's `local_columns` and
/// `target_columns` reference the target's `target_columns`, index for index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Through {
    pub schema: String,
    pub table: String,
    /// The join table's columns that reference the owner.
    pub owner_columns: Vec<String>,
    /// The join table's columns that reference the target.
    pub target_columns: Vec<String>,
    /// The connection type of the field, e.g. `PostTagsByPostTagPostIdAndTagIdManyToManyConnection`.
    pub connection_name: String,
    /// The edge type of the connection, e.g. `PostTagsByPostTagPostIdAndTagIdManyToManyEdge`.
    pub edge_name: String,
    /// Whether several join rows can link the same owner and target, because no unique key of the
    /// join table covers exactly both sides' columns. Edges then list those rows under
    /// `edge_rows_field`; otherwise they carry the join row's other columns.
    pub allows_multiple_edges: bool,
    /// The edge field listing the join rows of an edge, e.g. `unionLogEntriesByPersonId`.
    pub edge_rows_field: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelationKind {
    /// The foreign key lives on this table; returns one row.
    Forward,
    /// Rows of another table reference this one; returns a list.
    BackwardMany,
    /// Rows of another table reference this one through a unique key; returns one row.
    BackwardOne,
    /// Rows of another table are linked to this one through a join table; returns a list.
    ManyToMany,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelEnum {
    pub oid: Oid,
    pub pg_name: String,
    pub type_name: String,
    pub values: Vec<EnumValue>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnumValue {
    pub name: String,
    pub pg_value: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelFunction {
    pub schema: String,
    pub name: String,
    pub field_name: String,
    pub volatility: Volatility,
    pub returns_set: bool,
    pub returns_void: bool,
    pub args: Vec<ModelArg>,
    pub return_codec: Codec,
    /// The return type as a quoted, schema-qualified name, for casts in SQL.
    pub return_pg_type: String,
    pub description: Option<String>,
    pub behavior: Behavior,
    /// The table whose row the function takes, for computed columns. The row is `args[0]`; the
    /// other arguments are the computed field's GraphQL arguments.
    pub computed_on: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelArg {
    /// The GraphQL argument name.
    pub name: String,
    /// The SQL parameter name, when the function declares one.
    pub sql_name: Option<String>,
    pub codec: Codec,
    /// The argument type as a quoted, schema-qualified name, for casts in SQL.
    pub pg_type: String,
    /// The SQL function gives this argument a default.
    pub has_default: bool,
    /// The argument is a non-null GraphQL input: the function is `STRICT` and the argument has
    /// no default, as in PostGraphile.
    pub not_null: bool,
}

/// Which operations are enabled, as set by `@behavior`. Everything is enabled by default.
///
/// `@behavior -insert -update` disables those operations. `@behavior -all` disables all four.
/// `@behavior +filterBy` or `-filterBy` overrides whether a column or table can be filtered on.
/// `@behavior -manyToMany` keeps a table out of many-to-many relations.
///
/// Every word is also kept in [`Behavior::words`], so plugins can test scoped behaviors such as
/// `sum:resource:aggregates` with [`Behavior::matches`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Behavior {
    pub select: bool,
    pub insert: bool,
    pub update: bool,
    pub delete: bool,
    /// `filterBy` from `@behavior`. `None` keeps the default for the column's type.
    pub filter_by: Option<bool>,
    /// `manyToMany` from `@behavior`: whether a table takes part in many-to-many relations, as a
    /// join table or a target.
    pub many_to_many: bool,
    /// The `@behavior` words in the order they were written, each with its sign (`+` implied).
    pub words: Vec<String>,
}

impl Default for Behavior {
    fn default() -> Self {
        Behavior {
            select: true,
            insert: true,
            update: true,
            delete: true,
            filter_by: None,
            many_to_many: true,
            words: Vec::new(),
        }
    }
}

impl Behavior {
    pub fn from_tags(tags: &SmartTags) -> Self {
        Self::from_tags_on(Behavior::default(), tags)
    }

    /// Select only. Views and foreign tables default to this.
    pub fn read_only() -> Self {
        Behavior {
            select: true,
            insert: false,
            update: false,
            delete: false,
            filter_by: None,
            many_to_many: true,
            words: Vec::new(),
        }
    }

    /// Applies `@behavior` tags over `base`.
    pub fn from_tags_on(behavior: Behavior, tags: &SmartTags) -> Self {
        behavior.with_words(tags.get("behavior").unwrap_or_default())
    }

    /// Applies behavior words such as `-insert +filterBy`, in order, over `self`.
    pub fn with_words<S: AsRef<str>>(mut self, values: &[S]) -> Self {
        for word in values.iter().flat_map(|v| v.as_ref().split_whitespace()) {
            let (enabled, op) = match word.strip_prefix('-') {
                Some(op) => (false, op),
                None => (true, word.strip_prefix('+').unwrap_or(word)),
            };
            self.set(op, enabled);
            self.words.push(word.to_owned());
        }
        self
    }

    /// Whether the behavior words enable `filter`, a scoped behavior such as
    /// `sum:resource:aggregates`, or `None` when no word speaks to it. As in PostGraphile, a word
    /// matches when its scope is a suffix of the filter's (`aggregates` and `resource:aggregates`
    /// both match `sum:resource:aggregates`), `*` matches any part, and the last match wins.
    pub fn matches(&self, filter: &str) -> Option<bool> {
        if self.words.is_empty() {
            return None;
        }
        let filter: Vec<&str> = filter.split(':').collect();
        self.words.iter().rev().find_map(|word| {
            let (positive, scope) = match word.strip_prefix('-') {
                Some(scope) => (false, scope),
                None => (true, word.strip_prefix('+').unwrap_or(word)),
            };
            let scope: Vec<&str> = scope.split(':').collect();
            let matched = scope.len() <= filter.len()
                && scope
                    .iter()
                    .zip(&filter[filter.len() - scope.len()..])
                    .all(|(rule, part)| *rule == "*" || rule == part);
            matched.then_some(positive)
        })
    }

    /// Whether `filter` is enabled, by the words or else by default. See [`Behavior::matches`].
    pub fn allows(&self, filter: &str) -> bool {
        self.matches(filter).unwrap_or(true)
    }

    fn set(&mut self, op: &str, enabled: bool) {
        match op {
            "select" => self.select = enabled,
            "insert" => self.insert = enabled,
            "update" => self.update = enabled,
            "delete" => self.delete = enabled,
            "all" => {
                self.select = enabled;
                self.insert = enabled;
                self.update = enabled;
                self.delete = enabled;
            }
            "filterBy" | "attribute:filterBy" | "resource:filterBy" => {
                self.filter_by = Some(enabled);
            }
            "manyToMany" => self.many_to_many = enabled,
            _ => {}
        }
    }
}

/// How foreign keys and filter columns without a covering index are handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IndexPolicy {
    /// Omit relations over unindexed foreign keys, and filters on unindexed columns.
    #[default]
    Strict,
    /// Expose everything and report unindexed foreign keys as warnings.
    Warn,
    /// Expose everything without checks.
    Off,
}
