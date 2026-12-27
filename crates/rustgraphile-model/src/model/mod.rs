//! Builds the GraphQL-facing model from an introspection snapshot.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use rustgraphile_introspect::tags::SmartTags;
use rustgraphile_introspect::{
    Attribute, Constraint, Introspection, Oid, PgType, Resource, ResourceKind, TableGrants,
    TypeKind, Volatility,
};

use crate::codec::{Codec, codec_for, parse_spatial_type};
use crate::inflect::{Inflector, camel_case};
use crate::plugin::{ArchiveColumn, ManyToMany, ModelPlugin, RelationNaming};

mod codecs;
mod fields;
mod interfaces;
mod names;
mod relations;
mod types;

use codecs::*;
use fields::*;
use interfaces::*;
use names::*;
use relations::*;
pub use types::*;

/// Builds the model with the default [`IndexPolicy`]. Fails when two generated names collide.
pub fn build(intro: &Introspection, inflector: &dyn Inflector) -> Result<Model, ModelError> {
    build_with_policy(intro, inflector, IndexPolicy::default())
}

/// Builds the model. Fails when two generated names collide.
pub fn build_with_policy(
    intro: &Introspection,
    inflector: &dyn Inflector,
    policy: IndexPolicy,
) -> Result<Model, ModelError> {
    build_with_plugins(intro, inflector, policy, &[Arc::new(ManyToMany)])
}

/// Builds the model with plugin hooks applied to resource behavior, column behavior and field
/// names. `on_introspected` runs earlier, through [`prepare_introspection`](crate::prepare_introspection).
pub fn build_with_plugins(
    intro: &Introspection,
    inflector: &dyn Inflector,
    policy: IndexPolicy,
    plugins: &[Arc<dyn ModelPlugin>],
) -> Result<Model, ModelError> {
    let mut warnings = Vec::new();

    let mut type_names: HashMap<(String, String), String> = HashMap::new();
    for r in &intro.resources {
        let base = tag_value(&r.tags, "name").unwrap_or(&r.name);
        type_names.insert(key(&r.schema, &r.name), inflector.type_name(base));
    }

    let mut resources = Vec::with_capacity(intro.resources.len());
    let unions = unions(intro);
    for r in &intro.resources {
        let type_name = type_names[&key(&r.schema, &r.name)].clone();
        let index_keys: Vec<Vec<String>> = r
            .indexes
            .iter()
            .filter(|i| !i.partial)
            .map(|i| i.columns.clone())
            .collect();
        let mut fields: Vec<ModelField> = r
            .attributes
            .iter()
            .map(|a| build_field(intro, r, a, inflector, &mut warnings, plugins))
            .collect();
        // As in PostGraphile, a column counts as indexed when any index has it as a key, in any
        // position. Relations that cannot have indexes (views, partitioned tables, composite types)
        // get the benefit of the doubt.
        for field in &mut fields {
            field.indexed = policy != IndexPolicy::Strict
                || !can_have_indexes(r.kind)
                || index_keys.iter().any(|keys| keys.contains(&field.column));
        }
        let union_refs = union_refs(r, &unions, &index_keys, policy, &mut warnings);
        let mut behavior = resource_behavior(r, intro.grants.get(&r.oid));
        for plugin in plugins {
            plugin.resource_behavior(r, &mut behavior);
        }
        let mut all_field_name = inflector.all_rows_field(&type_name);
        let mut unique_keys = unique_keys(r, &type_name, inflector);
        let mut mutations = node_mutations(&type_name, inflector);
        for plugin in plugins {
            all_field_name = plugin.all_rows_field_name(r, &type_name, all_field_name);
            for key in &mut unique_keys {
                plugin.unique_key_names(r, &type_name, key);
            }
            plugin.node_mutation_names(r, &type_name, &mut mutations);
        }
        resources.push(ModelResource {
            schema: r.schema.clone(),
            table: r.name.clone(),
            kind: r.kind,
            connection_name: inflector.connection_name(&type_name),
            edge_name: inflector.edge_name(&type_name),
            all_field_name,
            type_name: type_name.clone(),
            description: r.description.clone(),
            behavior,
            fields,
            unique_keys,
            mutations,
            relations: Vec::new(),
            index_keys,
            polymorphic: polymorphic(r, inflector, &mut warnings),
            union_refs,
            implements: implements(r),
            archive: plugins.iter().find_map(|plugin| plugin.archive_column(r)),
            computed: Vec::new(),
            max_records_per_page: tag_value(&r.tags, "maxRecordsPerPage").map(str::to_owned),
            default_records_per_page: tag_value(&r.tags, "defaultRecordsPerPage")
                .map(str::to_owned),
            rate_limits: rate_limit_words(&r.tags),
            relational_base: None,
            filter_relations: Vec::new(),
            plugin_fields: Vec::new(),
        });
    }

    attach_union_interfaces(intro, &mut resources);
    let index: HashMap<(String, String), usize> = intro
        .resources
        .iter()
        .enumerate()
        .map(|(i, r)| (key(&r.schema, &r.name), i))
        .collect();
    for (target, relation) in relations(intro, &resources, &index, inflector, policy, plugins) {
        resources[target].relations.push(relation);
    }
    // Join-table relations exist only when the `many-to-many` plugin is applied.
    let many_to_many = plugins.iter().any(|plugin| plugin.name() == "many-to-many");
    for (target, relation) in many_to_many_relations(intro, &resources, &index, inflector, policy)
        .into_iter()
        .filter(|_| many_to_many)
    {
        resources[target].relations.push(relation);
    }
    attach_relational_members(&mut resources);

    let mut functions: Vec<ModelFunction> = intro
        .functions
        .iter()
        .map(|f| {
            let field_name = tag_value(&f.tags, "name")
                .map(|n| inflector.field_name(n))
                .unwrap_or_else(|| inflector.field_name(&f.name));
            ModelFunction {
                schema: f.schema.clone(),
                name: f.name.clone(),
                field_name,
                volatility: f.volatility,
                returns_set: f.returns_set,
                returns_void: intro
                    .types
                    .get(&f.return_type)
                    .is_some_and(|t| t.schema == "pg_catalog" && t.name == "void"),
                args: f
                    .args
                    .iter()
                    .enumerate()
                    .map(|(i, a)| ModelArg {
                        name: a
                            .name
                            .as_deref()
                            .map(|n| inflector.field_name(n))
                            .unwrap_or_else(|| format!("arg{i}")),
                        codec: codec_for(&intro.types, a.type_oid),
                        pg_type: qualified_type(&intro.types, a.type_oid),
                        sql_name: a.name.clone(),
                        has_default: a.has_default,
                        not_null: f.strict && !a.has_default,
                    })
                    .collect(),
                return_codec: codec_for(&intro.types, f.return_type),
                return_pg_type: qualified_type(&intro.types, f.return_type),
                description: f.description.clone(),
                behavior: Behavior::from_tags(&f.tags),
                computed_on: None,
            }
        })
        .collect();

    // A function taking a table row first becomes a field on the table, named without the
    // `<table>_` prefix when it has one, as in PostGraphile. Its other arguments are the field's
    // arguments. Volatile and void functions are not computed fields: they are mutations.
    for function in functions.iter_mut() {
        if function.volatility == Volatility::Volatile || function.returns_void {
            continue;
        }
        let Some(first) = function.args.first() else {
            continue;
        };
        let Codec::Composite(row) = &first.codec else {
            continue;
        };
        let Some(index) = resources
            .iter()
            .position(|r| r.schema == function.schema && &r.table == row)
        else {
            continue;
        };
        let table = resources[index].table.clone();
        let rest = function
            .name
            .strip_prefix(&format!("{table}_"))
            .unwrap_or(&function.name);
        let mut computed = function.clone();
        computed.field_name = inflector.field_name(rest);
        computed.computed_on = Some(table);
        function.computed_on = computed.computed_on.clone();
        resources[index].computed.push(computed);
    }

    let composites = build_composites(intro, &resources, &functions, inflector);
    let enums = build_enums(intro, &resources, &functions, &composites, inflector);

    if policy != IndexPolicy::Off {
        for (i, r) in intro.resources.iter().enumerate() {
            for constraint in &r.constraints {
                let Constraint::ForeignKey {
                    columns,
                    ref_schema,
                    ref_table,
                    ..
                } = constraint
                else {
                    continue;
                };
                if resources[i].has_index_covering(columns)
                    || intro.resource(ref_schema, ref_table).is_none()
                {
                    continue;
                }
                let columns = columns.join(", ");
                warnings.push(match policy {
                    IndexPolicy::Strict => format!(
                        "foreign key {}.{}({columns}) has no index, so the relation from {ref_table} to it is omitted (index policy: strict)",
                        r.schema, r.name
                    ),
                    _ => format!(
                        "foreign key {}.{}({columns}) has no index, so the relation from {ref_table} to it scans the table",
                        r.schema, r.name
                    ),
                });
            }
        }
    }

    check_names(&resources, &enums, &functions, &composites)?;

    let mut node_lookups = HashMap::new();
    let node_types = resources.iter().flat_map(|r| {
        std::iter::once(&r.type_name).chain(
            r.polymorphic
                .iter()
                .flat_map(|p| p.types.iter().map(|t| &t.name)),
        )
    });
    for type_name in node_types {
        let default = camel_case(type_name);
        let name = plugins.iter().fold(default.clone(), |name, plugin| {
            plugin.node_lookup_field(type_name, name)
        });
        if name != default {
            node_lookups.insert(type_name.clone(), name);
        }
    }

    let mut resource_index: HashMap<String, HashMap<String, usize>> = HashMap::new();
    for (i, r) in resources.iter().enumerate() {
        resource_index
            .entry(r.schema.clone())
            .or_default()
            .entry(r.table.clone())
            .or_insert(i);
    }
    Ok(Model {
        resource_index,
        node_lookups,
        resources,
        enums,
        functions,
        unions,
        composites,
        warnings,
    })
}

/// `(a, b)` or `a, b` as a list of column names.
fn column_list(text: &str) -> Vec<String> {
    text.trim_start_matches('(')
        .trim_end_matches(')')
        .split(',')
        .map(|c| c.trim().to_owned())
        .filter(|c| !c.is_empty())
        .collect()
}

/// `key:value` words in a tag, e.g. `mode:single type:type`.
fn tag_params(text: &str) -> HashMap<String, String> {
    text.split_whitespace()
        .filter_map(|word| word.split_once(':'))
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

/// The words of every `@rateLimits` tag.
fn rate_limit_words(tags: &SmartTags) -> Vec<String> {
    tags.get("rateLimits")
        .map(|values| {
            values
                .iter()
                .flat_map(|value| value.split_whitespace().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

fn tag_value<'a>(tags: &'a SmartTags, name: &str) -> Option<&'a str> {
    tags.get(name)
        .and_then(|values| values.first())
        .map(String::as_str)
        .filter(|v| !v.is_empty())
}

fn key(schema: &str, table: &str) -> (String, String) {
    (schema.to_owned(), table.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inflect::V5Inflector;
    use rustgraphile_introspect::tags::parse_comment;
    use rustgraphile_introspect::{Attribute, Index, Resource};

    fn table(name: &str, attributes: Vec<Attribute>) -> Resource {
        Resource {
            oid: 0,
            schema: "public".into(),
            name: name.into(),
            kind: ResourceKind::Table,
            description: None,
            tags: SmartTags::default(),
            attributes,
            constraints: Vec::new(),
            indexes: Vec::new(),
            policies: Vec::new(),
            writable: Default::default(),
        }
    }

    fn fk_table(name: &str, fk_column: &str, target: &str, indexes: Vec<Index>) -> Resource {
        let mut resource = table(
            name,
            vec![Attribute {
                name: fk_column.into(),
                type_oid: 23,
                type_name: "integer".into(),
                not_null: true,
                has_default: false,
                is_generated: false,
                is_identity: false,
                description: None,
                tags: SmartTags::default(),
            }],
        );
        resource.constraints = vec![Constraint::ForeignKey {
            name: format!("{name}_{fk_column}_fkey"),
            columns: vec![fk_column.into()],
            ref_schema: "public".into(),
            ref_table: target.into(),
            ref_columns: vec!["id".into()],
            tags: SmartTags::default(),
        }];
        resource.indexes = indexes;
        resource
    }

    #[test]
    fn foreign_keys_without_an_index_produce_warnings() {
        let fk_index = |columns: &[&str], partial: bool| Index {
            name: "idx".into(),
            columns: columns.iter().map(|c| c.to_string()).collect(),
            unique: false,
            partial,
        };
        let build_with = |indexes: Vec<Index>| {
            let intro = Introspection {
                grants: Default::default(),
                resources: vec![
                    table("users", vec![]),
                    fk_table("posts", "user_id", "users", indexes),
                ],
                functions: vec![],
                types: BTreeMap::new(),
            };
            build(&intro, &V5Inflector)
                .unwrap()
                .warnings
                .into_iter()
                .filter(|w| w.contains("has no index"))
                .collect::<Vec<_>>()
        };

        let warnings = build_with(vec![]);
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("public.posts(user_id)"));

        assert!(build_with(vec![fk_index(&["user_id"], false)]).is_empty());
        assert!(build_with(vec![fk_index(&["user_id", "id"], false)]).is_empty());
        assert_eq!(build_with(vec![fk_index(&["user_id"], true)]).len(), 1);
        // As in PostGraphile, a key column in any position of an index counts.
        assert!(build_with(vec![fk_index(&["id", "user_id"], false)]).is_empty());
    }

    #[test]
    fn behavior_tags_disable_operations() {
        let all = Behavior::from_tags(&parse_comment(Some("@behavior -all")).tags);
        assert!(!all.select && !all.insert && !all.update && !all.delete);

        let update = Behavior::from_tags(&parse_comment(Some("@behavior -update")).tags);
        assert!(update.select && update.insert && !update.update && update.delete);

        let combined =
            Behavior::from_tags(&parse_comment(Some("@behavior -insert -delete +insert")).tags);
        assert!(combined.insert && !combined.delete && combined.select);

        assert_eq!(
            Behavior::from_tags(&SmartTags::default()),
            Behavior::default()
        );
    }

    #[test]
    fn scoped_behaviors_match_by_suffix_and_last_word_wins() {
        let tags = parse_comment(Some(
            "@behavior -aggregates +sum:resource:aggregates -attribute:orderBy -*:filterBy",
        ))
        .tags;
        let behavior = Behavior::from_tags(&tags);
        assert_eq!(behavior.matches("resource:aggregates"), Some(false));
        assert_eq!(behavior.matches("min:resource:aggregates"), Some(false));
        assert_eq!(behavior.matches("sum:resource:aggregates"), Some(true));
        assert_eq!(behavior.matches("resource:aggregates:having"), None);
        assert_eq!(behavior.matches("orderBy"), None);
        assert_eq!(behavior.matches("sum:attribute:aggregate:orderBy"), None);
        assert_eq!(behavior.matches("attribute:orderBy"), Some(false));
        assert_eq!(behavior.matches("aggregate:filterBy"), Some(false));
        assert!(behavior.allows("resource:groupedAggregates"));
    }

    #[test]
    fn omit_is_no_longer_recognized() {
        let behavior = Behavior::from_tags(&parse_comment(Some("@omit update")).tags);
        assert_eq!(behavior, Behavior::default());
    }

    #[test]
    fn names_that_collide_are_rejected() {
        let intro = Introspection {
            grants: Default::default(),
            resources: vec![table("user", vec![]), table("users", vec![])],
            functions: vec![],
            types: BTreeMap::new(),
        };
        let err = build(&intro, &V5Inflector).unwrap_err();
        assert_eq!(
            err,
            ModelError::DuplicateName {
                kind: "type",
                name: "User".into()
            }
        );
    }

    #[test]
    fn unique_lookup_fields_use_the_renamed_type() {
        let mut renamed = table("accounts", vec![]);
        renamed.tags = parse_comment(Some("@name person")).tags;
        renamed.constraints = vec![Constraint::PrimaryKey {
            name: "accounts_pkey".into(),
            columns: vec!["id".into()],
        }];
        let intro = Introspection {
            grants: Default::default(),
            resources: vec![renamed],
            functions: vec![],
            types: BTreeMap::new(),
        };
        let model = build(&intro, &V5Inflector).unwrap();
        let resource = &model.resources[0];
        assert_eq!(resource.type_name, "Person");
        assert_eq!(resource.unique_keys[0].lookup_field, "personByRowId");
    }

    #[test]
    fn unsupported_columns_produce_warnings() {
        let attr = Attribute {
            name: "span".into(),
            type_oid: 999,
            type_name: "int4range".into(),
            not_null: false,
            has_default: false,
            is_generated: false,
            is_identity: false,
            description: None,
            tags: SmartTags::default(),
        };
        let intro = Introspection {
            grants: Default::default(),
            resources: vec![table("bookings", vec![attr])],
            functions: vec![],
            types: BTreeMap::new(),
        };
        let model = build(&intro, &V5Inflector).unwrap();
        assert_eq!(model.warnings.len(), 1);
        assert!(model.warnings[0].contains("public.bookings.span"));
    }
}

#[cfg(test)]
mod plugin_tests {
    use super::*;
    use crate::inflect::V5Inflector;
    use rustgraphile_introspect::Attribute;

    /// Drops the `Id` suffix of `*_id` fields, as a rename plugin does.
    #[derive(Debug)]
    struct DropIdSuffix;

    impl ModelPlugin for DropIdSuffix {
        fn name(&self) -> &'static str {
            "drop-id-suffix"
        }

        fn field_name(
            &self,
            _resource: &Resource,
            attribute: &Attribute,
            default: String,
        ) -> String {
            let stem = default
                .strip_suffix("Id")
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            match stem {
                Some(stem) if attribute.name.ends_with("_id") => stem,
                _ => default,
            }
        }
    }

    #[test]
    fn plugins_rename_generated_fields() {
        let attr = Attribute {
            name: "author_id".into(),
            type_oid: 23,
            type_name: "integer".into(),
            not_null: true,
            has_default: false,
            is_generated: false,
            is_identity: false,
            description: None,
            tags: SmartTags::default(),
        };
        let resource = Resource {
            oid: 0,
            schema: "public".into(),
            name: "posts".into(),
            kind: ResourceKind::Table,
            description: None,
            tags: SmartTags::default(),
            attributes: vec![attr],
            constraints: Vec::new(),
            indexes: Vec::new(),
            policies: Vec::new(),
            writable: Default::default(),
        };
        let intro = Introspection {
            grants: Default::default(),
            resources: vec![resource],
            functions: vec![],
            types: BTreeMap::new(),
        };
        let plugins: Vec<Arc<dyn ModelPlugin>> = vec![Arc::new(DropIdSuffix)];
        let model =
            build_with_plugins(&intro, &V5Inflector, IndexPolicy::Off, &plugins).expect("model");
        let names: Vec<&str> = model.resources[0]
            .fields
            .iter()
            .map(|f| f.name.as_str())
            .collect();
        assert_eq!(names, vec!["author"]);
    }
}
