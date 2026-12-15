//! Name generation following PostGraphile v5 default inflection.
//!
//! Naming sits behind the [`Inflector`] trait so plugins can override it.
//! [`V5Inflector`] is the default.

const IRREGULARS: &[(&str, &str)] = &[
    ("person", "people"),
    ("child", "children"),
    ("man", "men"),
    ("woman", "women"),
];

/// Pluralizes the last word of a snake_case or PascalCase name.
pub fn pluralize(name: &str) -> String {
    map_last_word(name, pluralize_word)
}

/// Singularizes the last word of a snake_case or PascalCase name.
///
/// Known limitation: words ending in `uses` (e.g. `statuses`) are not
/// singularized correctly. Add an irregular or override if that matters.
pub fn singularize(name: &str) -> String {
    map_last_word(name, singularize_word)
}

pub fn pascal_case(name: &str) -> String {
    split_words(name).map(capitalize).collect()
}

pub fn camel_case(name: &str) -> String {
    let mut words = split_words(name);
    let mut out = String::new();
    if let Some(first) = words.next() {
        out.push_str(&lowercase_first(first));
    }
    for word in words {
        out.push_str(&capitalize(word));
    }
    out
}

/// `CONSTANT_CASE`, splitting on separators and on lower-to-upper boundaries.
pub fn constant_case(name: &str) -> String {
    let mut words: Vec<String> = Vec::new();
    for raw in split_words(name) {
        let mut current = String::new();
        let mut prev_lower = false;
        for c in raw.chars() {
            if c.is_ascii_uppercase() && prev_lower {
                words.push(std::mem::take(&mut current));
            }
            prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
            current.push(c.to_ascii_uppercase());
        }
        words.push(current);
    }
    words.join("_")
}

pub trait Inflector {
    /// GraphQL object type for a table, e.g. `users` -> `User`.
    fn type_name(&self, table: &str) -> String;
    fn connection_name(&self, type_name: &str) -> String;
    fn edge_name(&self, type_name: &str) -> String;
    /// Root connection field listing all rows, e.g. `allUsers`.
    fn all_rows_field(&self, type_name: &str) -> String;
    /// Root lookup field for a unique key, e.g. `userByUsername`.
    fn unique_lookup_field(&self, type_name: &str, columns: &[String]) -> String;
    /// Field for a column or smart name, e.g. `created_at` -> `createdAt`.
    fn field_name(&self, name: &str) -> String;
    /// Field on the referencing type, e.g. `userByAuthorId`.
    fn forward_relation_field(&self, target_type: &str, columns: &[String]) -> String;
    /// Field on the referenced type, e.g. `postsByAuthorId`, or `profileByUserId` when unique.
    fn backward_relation_field(&self, type_name: &str, columns: &[String], unique: bool) -> String;
    /// Field for a many-to-many relation through a join table, named after the target, the join
    /// table's type and its key columns, e.g. `tagsByPostTagPostIdAndTagId`. `columns` are the join
    /// table's columns referencing the owner, then those referencing the target.
    fn many_to_many_field(
        &self,
        target_type: &str,
        junction_type: &str,
        columns: &[String],
    ) -> String;
    /// Connection type of a many-to-many field on `owner_type`, e.g.
    /// `PostTagsByPostTagPostIdAndTagIdManyToManyConnection`.
    fn many_to_many_connection_name(&self, owner_type: &str, field: &str) -> String {
        format!(
            "{}{}ManyToManyConnection",
            pascal_case(owner_type),
            pascal_case(field)
        )
    }
    /// Edge type of a many-to-many field on `owner_type`, e.g.
    /// `PostTagsByPostTagPostIdAndTagIdManyToManyEdge`.
    fn many_to_many_edge_name(&self, owner_type: &str, field: &str) -> String {
        format!(
            "{}{}ManyToManyEdge",
            pascal_case(owner_type),
            pascal_case(field)
        )
    }
    /// Field on a many-to-many edge listing the join rows that link the owner to the edge's node,
    /// e.g. `unionLogEntriesByPersonId`. `columns` are the join table's columns referencing the
    /// target.
    fn many_to_many_edge_rows_field(&self, junction_type: &str, columns: &[String]) -> String {
        by_columns(&camel_case(&pluralize(junction_type)), columns)
    }
    fn create_mutation(&self, type_name: &str) -> String;
    fn update_node_mutation(&self, type_name: &str) -> String;
    fn update_by_keys_mutation(&self, type_name: &str, columns: &[String]) -> String;
    fn delete_node_mutation(&self, type_name: &str) -> String;
    fn delete_by_keys_mutation(&self, type_name: &str, columns: &[String]) -> String;
    fn patch_type_name(&self, type_name: &str) -> String;
    fn input_type_name(&self, type_name: &str) -> String;
    fn create_input_type_name(&self, type_name: &str) -> String;
    fn create_payload_type_name(&self, type_name: &str) -> String;
    fn update_node_input_type_name(&self, type_name: &str) -> String;
    fn update_node_payload_type_name(&self, type_name: &str) -> String;
    fn update_by_keys_input_type_name(&self, type_name: &str, columns: &[String]) -> String;
    fn update_by_keys_payload_type_name(&self, type_name: &str, columns: &[String]) -> String;
    fn delete_node_input_type_name(&self, type_name: &str) -> String;
    fn delete_node_payload_type_name(&self, type_name: &str) -> String;
    fn delete_by_keys_input_type_name(&self, type_name: &str, columns: &[String]) -> String;
    fn delete_by_keys_payload_type_name(&self, type_name: &str, columns: &[String]) -> String;
    /// Payload field holding the deleted row's node ID, e.g. `deletedUserId`.
    fn deleted_node_id_field(&self, type_name: &str) -> String;
    fn enum_type_name(&self, pg_name: &str) -> String;
    fn enum_value_name(&self, label: &str) -> String;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct V5Inflector;

impl Inflector for V5Inflector {
    fn type_name(&self, table: &str) -> String {
        pascal_case(&singularize(table))
    }

    fn connection_name(&self, type_name: &str) -> String {
        format!("{}Connection", type_name)
    }

    fn edge_name(&self, type_name: &str) -> String {
        format!("{}Edge", type_name)
    }

    fn all_rows_field(&self, type_name: &str) -> String {
        format!("all{}", pluralize(type_name))
    }

    fn unique_lookup_field(&self, type_name: &str, columns: &[String]) -> String {
        by_columns(&camel_case(type_name), columns)
    }

    fn field_name(&self, name: &str) -> String {
        camel_case(name)
    }

    fn forward_relation_field(&self, target_type: &str, columns: &[String]) -> String {
        by_columns(&camel_case(target_type), columns)
    }

    fn backward_relation_field(&self, type_name: &str, columns: &[String], unique: bool) -> String {
        let prefix = if unique {
            camel_case(type_name)
        } else {
            camel_case(&pluralize(type_name))
        };
        by_columns(&prefix, columns)
    }

    fn many_to_many_field(
        &self,
        target_type: &str,
        junction_type: &str,
        columns: &[String],
    ) -> String {
        format!(
            "{}By{}{}",
            camel_case(&pluralize(target_type)),
            pascal_case(junction_type),
            columns_suffix(columns)
        )
    }

    fn create_mutation(&self, type_name: &str) -> String {
        format!("create{}", pascal_case(type_name))
    }

    fn update_node_mutation(&self, type_name: &str) -> String {
        format!("update{}", pascal_case(type_name))
    }

    fn update_by_keys_mutation(&self, type_name: &str, columns: &[String]) -> String {
        format!("update{}", pascal_by_columns(type_name, columns))
    }

    fn delete_node_mutation(&self, type_name: &str) -> String {
        format!("delete{}", pascal_case(type_name))
    }

    fn delete_by_keys_mutation(&self, type_name: &str, columns: &[String]) -> String {
        format!("delete{}", pascal_by_columns(type_name, columns))
    }

    fn patch_type_name(&self, type_name: &str) -> String {
        format!("{}Patch", pascal_case(type_name))
    }

    fn input_type_name(&self, type_name: &str) -> String {
        format!("{}Input", pascal_case(type_name))
    }

    fn create_input_type_name(&self, type_name: &str) -> String {
        format!("Create{}Input", pascal_case(type_name))
    }

    fn create_payload_type_name(&self, type_name: &str) -> String {
        format!("Create{}Payload", pascal_case(type_name))
    }

    fn update_node_input_type_name(&self, type_name: &str) -> String {
        format!("Update{}Input", pascal_case(type_name))
    }

    fn update_node_payload_type_name(&self, type_name: &str) -> String {
        format!("Update{}Payload", pascal_case(type_name))
    }

    fn update_by_keys_input_type_name(&self, type_name: &str, columns: &[String]) -> String {
        format!("Update{}Input", pascal_by_columns(type_name, columns))
    }

    /// Keyed updates share the table's update payload, as in PostGraphile.
    fn update_by_keys_payload_type_name(&self, type_name: &str, _columns: &[String]) -> String {
        format!("Update{}Payload", pascal_case(type_name))
    }

    fn delete_node_input_type_name(&self, type_name: &str) -> String {
        format!("Delete{}Input", pascal_case(type_name))
    }

    fn delete_node_payload_type_name(&self, type_name: &str) -> String {
        format!("Delete{}Payload", pascal_case(type_name))
    }

    fn delete_by_keys_input_type_name(&self, type_name: &str, columns: &[String]) -> String {
        format!("Delete{}Input", pascal_by_columns(type_name, columns))
    }

    /// Keyed deletes share the table's delete payload, as in PostGraphile.
    fn delete_by_keys_payload_type_name(&self, type_name: &str, _columns: &[String]) -> String {
        format!("Delete{}Payload", pascal_case(type_name))
    }

    fn deleted_node_id_field(&self, type_name: &str) -> String {
        format!("deleted{}Id", pascal_case(type_name))
    }

    fn enum_type_name(&self, pg_name: &str) -> String {
        pascal_case(pg_name)
    }

    fn enum_value_name(&self, label: &str) -> String {
        let mut name = constant_case(label);
        if name.starts_with(|c: char| c.is_ascii_digit()) {
            name.insert(0, '_');
        }
        name
    }
}

fn by_columns(prefix: &str, columns: &[String]) -> String {
    format!("{prefix}By{}", columns_suffix(columns))
}

fn pascal_by_columns(type_name: &str, columns: &[String]) -> String {
    format!("{}By{}", pascal_case(type_name), columns_suffix(columns))
}

fn columns_suffix(columns: &[String]) -> String {
    let parts: Vec<String> = columns.iter().map(|c| pascal_case(c)).collect();
    parts.join("And")
}

fn pluralize_word(word: &str) -> String {
    let lower = word.to_lowercase();
    let plural = if let Some((_, p)) = IRREGULARS.iter().find(|(s, _)| *s == lower) {
        (*p).to_owned()
    } else if let Some(stem) = lower.strip_suffix('y') {
        if stem.is_empty() || stem.ends_with(|c: char| "aeiou".contains(c)) {
            format!("{lower}s")
        } else {
            format!("{stem}ies")
        }
    } else if ["s", "x", "z", "ch", "sh"]
        .iter()
        .any(|suffix| lower.ends_with(suffix))
    {
        format!("{lower}es")
    } else {
        format!("{lower}s")
    };
    match_case(word, plural)
}

fn singularize_word(word: &str) -> String {
    let lower = word.to_lowercase();
    let singular = if let Some((s, _)) = IRREGULARS.iter().find(|(_, p)| *p == lower) {
        (*s).to_owned()
    } else if lower.len() > 3 && lower.ends_with("ies") {
        format!("{}y", &lower[..lower.len() - 3])
    } else if ["sses", "xes", "zes", "ches", "shes"]
        .iter()
        .any(|suffix| lower.ends_with(suffix))
    {
        lower[..lower.len() - 2].to_owned()
    } else if ["ss", "us", "is"]
        .iter()
        .any(|suffix| lower.ends_with(suffix))
    {
        lower
    } else if lower.len() > 1 && lower.ends_with('s') {
        lower[..lower.len() - 1].to_owned()
    } else {
        lower
    };
    match_case(word, singular)
}

/// Applies `f` to the last word: the segment after the final `_`, or the
/// last capitalized segment of a PascalCase name.
fn map_last_word(name: &str, f: impl Fn(&str) -> String) -> String {
    if let Some(idx) = name.rfind('_') {
        return format!("{}{}", &name[..=idx], f(&name[idx + 1..]));
    }
    let boundary = name
        .char_indices()
        .skip(1)
        .filter(|(_, c)| c.is_ascii_uppercase())
        .map(|(i, _)| i)
        .last();
    match boundary {
        Some(idx) => format!("{}{}", &name[..idx], f(&name[idx..])),
        None => f(name),
    }
}

fn match_case(original: &str, lower_result: String) -> String {
    if original.starts_with(|c: char| c.is_ascii_uppercase()) {
        capitalize(&lower_result)
    } else {
        lower_result
    }
}

fn split_words(name: &str) -> impl Iterator<Item = &str> {
    name.split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_ascii_uppercase().to_string() + chars.as_str(),
        None => String::new(),
    }
}

fn lowercase_first(word: &str) -> String {
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_ascii_lowercase().to_string() + chars.as_str(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pluralizes_common_shapes() {
        assert_eq!(pluralize("user"), "users");
        assert_eq!(pluralize("category"), "categories");
        assert_eq!(pluralize("day"), "days");
        assert_eq!(pluralize("box"), "boxes");
        assert_eq!(pluralize("status"), "statuses");
        assert_eq!(pluralize("person"), "people");
        assert_eq!(pluralize("post_tag"), "post_tags");
        assert_eq!(pluralize("PostTag"), "PostTags");
        assert_eq!(pluralize("User"), "Users");
    }

    #[test]
    fn singularizes_table_names() {
        assert_eq!(singularize("users"), "user");
        assert_eq!(singularize("categories"), "category");
        assert_eq!(singularize("boxes"), "box");
        assert_eq!(singularize("addresses"), "address");
        assert_eq!(singularize("class"), "class");
        assert_eq!(singularize("post_tags"), "post_tag");
        assert_eq!(singularize("people"), "person");
    }

    #[test]
    fn converts_case() {
        assert_eq!(pascal_case("post_tags"), "PostTags");
        assert_eq!(camel_case("created_at"), "createdAt");
        assert_eq!(camel_case("PostTag"), "postTag");
        assert_eq!(camel_case("author-id"), "authorId");
        assert_eq!(constant_case("in-progress"), "IN_PROGRESS");
        assert_eq!(constant_case("inProgress"), "IN_PROGRESS");
        assert_eq!(constant_case("DRAFT"), "DRAFT");
    }

    #[test]
    fn v5_names_for_a_table() {
        let inf = V5Inflector;
        let ty = inf.type_name("users");
        assert_eq!(ty, "User");
        assert_eq!(inf.connection_name(&ty), "UserConnection");
        assert_eq!(inf.edge_name(&ty), "UserEdge");
        assert_eq!(inf.all_rows_field(&ty), "allUsers");
        assert_eq!(inf.unique_lookup_field(&ty, &["id".to_owned()]), "userById");
        assert_eq!(inf.type_name("post_tags"), "PostTag");
    }

    #[test]
    fn v5_relation_fields_distinguish_one_and_many() {
        let inf = V5Inflector;
        let cols = ["author_id".to_owned()];
        assert_eq!(inf.forward_relation_field("User", &cols), "userByAuthorId");
        assert_eq!(
            inf.backward_relation_field("Post", &cols, false),
            "postsByAuthorId"
        );
        assert_eq!(
            inf.backward_relation_field("Profile", &["user_id".to_owned()], true),
            "profileByUserId"
        );
    }

    #[test]
    fn v5_crud_mutation_names() {
        let inf = V5Inflector;
        let id = ["id".to_owned()];
        let username = ["username".to_owned()];
        assert_eq!(inf.create_mutation("User"), "createUser");
        assert_eq!(inf.update_node_mutation("User"), "updateUser");
        assert_eq!(inf.update_by_keys_mutation("User", &id), "updateUserById");
        assert_eq!(
            inf.update_by_keys_mutation("User", &username),
            "updateUserByUsername"
        );
        assert_eq!(inf.delete_node_mutation("User"), "deleteUser");
        assert_eq!(inf.delete_by_keys_mutation("User", &id), "deleteUserById");
        assert_eq!(inf.patch_type_name("User"), "UserPatch");
    }

    #[test]
    fn enum_names_follow_constant_case_values() {
        let inf = V5Inflector;
        assert_eq!(inf.enum_type_name("post_status"), "PostStatus");
        assert_eq!(inf.enum_value_name("DRAFT"), "DRAFT");
        assert_eq!(inf.enum_value_name("in-progress"), "IN_PROGRESS");
        assert_eq!(inf.enum_value_name("2fa"), "_2FA");
    }
}
