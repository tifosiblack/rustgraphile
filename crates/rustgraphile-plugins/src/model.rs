//! Model plugins: they change the model before the schema is built.

use rustgraphile_model::introspect::{Constraint, Resource};
use rustgraphile_model::{
    ArchiveColumn, ArchiveKind, ModelPlugin, NodeMutations, RelationKind, RelationNaming,
    UniqueKey, camel_case, pluralize, singularize,
};

/// Types `geometry` and `geography` columns by their PostGIS subtype and SRID, with GeoJSON input and
/// output, as `@graphile/postgis` does. Without it they are text.
#[derive(Debug)]
pub struct PostGis;

impl ModelPlugin for PostGis {
    fn name(&self) -> &'static str {
        "postgis"
    }

    fn spatial_types(&self) -> bool {
        true
    }
}

/// Hides archived rows from root connections, as `@graphile-contrib/pg-omit-archived` does. A
/// table is archived by `is_archived` or `is_deleted` (boolean) or `archived_at` or `deleted_at`
/// (timestamp).
#[derive(Debug)]
pub struct PgOmitArchived;

impl ModelPlugin for PgOmitArchived {
    fn name(&self) -> &'static str {
        "omit-archived"
    }

    fn archive_column(&self, resource: &Resource) -> Option<ArchiveColumn> {
        resource.attributes.iter().find_map(|attr| {
            let kind = match (attr.name.as_str(), attr.type_name.as_str()) {
                ("is_archived" | "is_deleted", "boolean") => ArchiveKind::Flag,
                ("archived_at" | "deleted_at", t) if t.starts_with("timestamp") => {
                    ArchiveKind::Timestamp
                }
                _ => return None,
            };
            Some(ArchiveColumn {
                column: attr.name.clone(),
                kind,
            })
        })
    }
}

/// Shorter names, as `@graphile/simplify-inflection` v5 gives them with its preset options
/// (`pgSimplifyPatch`, `pgSimplifyAllRows`, `pgShortPk`, `pgSimplifyMultikeyRelations`):
///
/// - relations are named after their foreign key's columns without the `_id` suffix
///   (`Post.author`, `User.authoredPosts`), or after the related table (`User.profile`);
/// - root connections drop `all` (`users`);
/// - primary keys get the short names (`user(rowId:)`, `updateUser`, `deleteUser`), and node IDs
///   the `ById` ones (`userById(id:)`, `updateUserById`, `deleteUserById`);
/// - update inputs take their changes in `patch`.
///
/// Column fields keep their names.
#[derive(Debug)]
pub struct SimplifyInflection;

impl ModelPlugin for SimplifyInflection {
    fn name(&self) -> &'static str {
        "simplify-inflection"
    }

    fn all_rows_field_name(
        &self,
        _resource: &Resource,
        type_name: &str,
        _default: String,
    ) -> String {
        camel_case(&distinct_pluralize(type_name))
    }

    fn relation_field_name(&self, relation: &RelationNaming<'_>, default: String) -> String {
        simplified_relation(relation).unwrap_or(default)
    }

    fn unique_key_names(&self, _resource: &Resource, type_name: &str, key: &mut UniqueKey) {
        if !key.is_primary {
            return;
        }
        key.lookup_field = camel_case(type_name);
        key.update_field = format!("update{type_name}");
        key.update_input = format!("Update{type_name}Input");
        key.delete_field = format!("delete{type_name}");
        key.delete_input = format!("Delete{type_name}Input");
    }

    fn node_mutation_names(
        &self,
        _resource: &Resource,
        type_name: &str,
        names: &mut NodeMutations,
    ) {
        names.update_field = format!("update{type_name}ById");
        names.update_input = format!("Update{type_name}ByIdInput");
        names.delete_field = format!("delete{type_name}ById");
        names.delete_input = format!("Delete{type_name}ByIdInput");
        names.patch_field = "patch".to_owned();
    }

    fn node_lookup_field(&self, type_name: &str, _default: String) -> String {
        format!("{}ById", camel_case(type_name))
    }
}

/// The simplified name of a foreign-key relation, or `None` to keep the default.
fn simplified_relation(relation: &RelationNaming<'_>) -> Option<String> {
    let remote = camel_case(relation.remote_type);
    if relation.kind == RelationKind::Forward {
        if let Some(base) = key_base_name(relation.owner, relation.owner_columns) {
            return Some(camel_case(&base));
        }
        return (primary_key(relation.remote) == Some(relation.owner_columns)).then_some(remote);
    }
    let many = relation.kind == RelationKind::BackwardMany;
    let remote = if many {
        camel_case(&distinct_pluralize(&remote))
    } else {
        remote
    };
    if let Some(base) = key_base_name(relation.remote, relation.remote_columns) {
        if let Some(opposite) = opposite_base_name(&base) {
            return Some(camel_case(&format!("{opposite}-{remote}")));
        }
        if camel_case(&base) == camel_case(&singularize(&relation.owner.name)) {
            return Some(remote);
        }
    }
    // A single backward relation compares this table's primary key, a list the related table's.
    let key_table = if many {
        relation.remote
    } else {
        relation.owner
    };
    (primary_key(key_table) == Some(relation.remote_columns)).then_some(remote)
}

/// The columns' name without their key suffix, such as `author` for `author_id`. Several columns
/// join their base names with `-`, and have none if any column has none.
fn key_base_name(resource: &Resource, columns: &[String]) -> Option<String> {
    let names = columns
        .iter()
        .map(|column| {
            let name = resource
                .attribute(column)
                .and_then(|a| a.tags.get("name"))
                .and_then(|values| values.first())
                .map_or(column.as_str(), String::as_str);
            base_name(name).map(str::to_owned)
        })
        .collect::<Option<Vec<_>>>()?;
    (!names.is_empty()).then(|| names.join("-"))
}

/// `name` without a key suffix such as `_id` or `Uuid`, matched as
/// `^(.+?)(_row_id|_id|_uuid|_fk|_pk|RowId|Id|Uuid|UUID|Fk|Pk)$`.
fn base_name(name: &str) -> Option<&str> {
    const SUFFIXES: [&str; 11] = [
        "_row_id", "_id", "_uuid", "_fk", "_pk", "RowId", "Id", "Uuid", "UUID", "Fk", "Pk",
    ];
    name.char_indices()
        .skip(1)
        .map(|(i, _)| i)
        .find(|&i| SUFFIXES.contains(&&name[i..]))
        .map(|i| &name[..i])
}

fn opposite_base_name(base: &str) -> Option<&'static str> {
    Some(match base {
        "parent" => "child",
        "child" => "parent",
        "author" => "authored",
        "editor" => "edited",
        "reviewer" => "reviewed",
        _ => return None,
    })
}

fn primary_key(resource: &Resource) -> Option<&[String]> {
    resource.constraints.iter().find_map(|c| match c {
        Constraint::PrimaryKey { columns, .. } => Some(columns.as_slice()),
        _ => None,
    })
}

/// A plural that differs from the singular: `people`, but `fishes` for `fish`.
fn distinct_pluralize(name: &str) -> String {
    let singular = singularize(name);
    let plural = pluralize(&singular);
    if singular != plural {
        plural
    } else if ["ch", "s", "sh", "x", "z"]
        .iter()
        .any(|s| plural.ends_with(s))
    {
        format!("{plural}es")
    } else if let Some(stem) = plural.strip_suffix('y') {
        format!("{stem}ies")
    } else {
        format!("{plural}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base_names_drop_the_shortest_key_suffix() {
        assert_eq!(base_name("author_id"), Some("author"));
        assert_eq!(base_name("owner_row_id"), Some("owner"));
        assert_eq!(base_name("personUuid"), Some("person"));
        assert_eq!(base_name("id"), None);
        assert_eq!(base_name("title"), None);
    }

    #[test]
    fn distinct_plurals_differ_from_the_singular() {
        assert_eq!(distinct_pluralize("PostTag"), "PostTags");
        assert_eq!(distinct_pluralize("person"), "people");
        assert_eq!(distinct_pluralize("fish"), "fishes");
    }
}
