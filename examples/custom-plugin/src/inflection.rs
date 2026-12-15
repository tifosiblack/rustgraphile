//! A custom naming scheme, written as a model plugin that overrides the inflector's choices.

use rustgraphile_introspect::Resource;
use rustgraphile_model::{
    ModelPlugin, RelationKind, RelationNaming, camel_case, pascal_case, pluralize,
};

/// Renames generated fields:
///
/// - root connections end in `List`: `allUsers` becomes `userList`;
/// - a single-column foreign key ending in `_id` names its relations after the column:
///   `Post.userByAuthorId` becomes `Post.author`, `User.postsByAuthorId` becomes
///   `User.postsAsAuthor`, and `User.profileByUserId` becomes `User.profileAsUser`;
/// - node-ID lookups end in `ByNodeId`: `user(id:)` becomes `userByNodeId(id:)`.
///
/// Other names keep the inflector's choice, which every hook receives as `default`.
#[derive(Debug)]
pub struct ListInflection;

impl ModelPlugin for ListInflection {
    fn name(&self) -> &'static str {
        "list-inflection"
    }

    fn all_rows_field_name(
        &self,
        _resource: &Resource,
        type_name: &str,
        _default: String,
    ) -> String {
        format!("{}List", camel_case(type_name))
    }

    fn relation_field_name(&self, relation: &RelationNaming<'_>, default: String) -> String {
        let column = match relation.kind {
            RelationKind::Forward => relation.owner_columns,
            _ => relation.remote_columns,
        };
        let [column] = column else {
            return default;
        };
        let Some(stem) = column.strip_suffix("_id") else {
            return default;
        };
        match relation.kind {
            RelationKind::Forward => camel_case(stem),
            RelationKind::BackwardOne => {
                format!(
                    "{}As{}",
                    camel_case(relation.remote_type),
                    pascal_case(stem)
                )
            }
            RelationKind::BackwardMany => format!(
                "{}As{}",
                camel_case(&pluralize(relation.remote_type)),
                pascal_case(stem)
            ),
            _ => default,
        }
    }

    fn node_lookup_field(&self, type_name: &str, _default: String) -> String {
        format!("{}ByNodeId", camel_case(type_name))
    }
}
