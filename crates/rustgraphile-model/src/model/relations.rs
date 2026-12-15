//! Relations from foreign keys, and many-to-many relations through junction tables.

use super::*;

/// Returns `(index of the table that owns the field, relation)` for each foreign key
/// in both directions. Foreign keys pointing outside the model are skipped.
pub(super) fn relations(
    intro: &Introspection,
    resources: &[ModelResource],
    index: &HashMap<(String, String), usize>,
    inflector: &dyn Inflector,
    policy: IndexPolicy,
    plugins: &[Arc<dyn ModelPlugin>],
) -> Vec<(usize, Relation)> {
    let mut out = Vec::new();
    let rename = |naming: RelationNaming<'_>, default: &str| {
        plugins.iter().fold(default.to_owned(), |name, plugin| {
            plugin.relation_field_name(&naming, name)
        })
    };
    for (i, r) in intro.resources.iter().enumerate() {
        for c in &r.constraints {
            let Constraint::ForeignKey {
                columns,
                ref_schema,
                ref_table,
                ref_columns,
                tags,
                ..
            } = c
            else {
                continue;
            };
            // As in PostGraphile, a relation behaves as the table it reaches, then as the foreign
            // key's `@behavior` and its `@forwardBehavior` or `@backwardBehavior`.
            let relation_behavior = |remote: &ModelResource, direction: &str| {
                Behavior::default()
                    .with_words(&remote.behavior.words)
                    .with_words(tags.get("behavior").unwrap_or_default())
                    .with_words(tags.get(direction).unwrap_or_default())
            };
            let Some(&j) = index.get(&key(ref_schema, ref_table)) else {
                continue;
            };
            // Reading the referencing rows of a parent needs an index on the foreign key. The
            // forward relation looks the parent up by its key, so it is always exposed, as in
            // PostGraphile.
            let backward =
                policy != IndexPolicy::Strict || resources[i].has_index_covering(columns);
            let source = &resources[i];
            let target = &resources[j];
            let one = is_unique(&source.unique_keys, columns);
            // Relations are named after the columns' exposed names, so `id` reads `rowId`.
            let names: Vec<String> = columns.iter().map(|c| exposed_column_name(r, c)).collect();

            let inflected_name = inflector.forward_relation_field(&target.type_name, &names);
            let forward_naming = RelationNaming {
                kind: RelationKind::Forward,
                owner: r,
                owner_type: &source.type_name,
                owner_columns: columns,
                remote: &intro.resources[j],
                remote_type: &target.type_name,
                remote_columns: ref_columns,
            };
            out.push((
                i,
                Relation {
                    field_name: rename(forward_naming, &inflected_name),
                    inflected_name,
                    kind: RelationKind::Forward,
                    local_columns: columns.clone(),
                    target_schema: ref_schema.clone(),
                    target_table: ref_table.clone(),
                    target_columns: ref_columns.clone(),
                    through: None,
                    behavior: relation_behavior(&resources[j], "forwardBehavior"),
                },
            ));
            if !backward {
                continue;
            }
            let kind = if one {
                RelationKind::BackwardOne
            } else {
                RelationKind::BackwardMany
            };
            let inflected_name = inflector.backward_relation_field(&source.type_name, &names, one);
            let backward_naming = RelationNaming {
                kind,
                owner: &intro.resources[j],
                owner_type: &target.type_name,
                owner_columns: ref_columns,
                remote: r,
                remote_type: &source.type_name,
                remote_columns: columns,
            };
            out.push((
                j,
                Relation {
                    field_name: rename(backward_naming, &inflected_name),
                    inflected_name,
                    kind,
                    local_columns: ref_columns.clone(),
                    target_schema: source.schema.clone(),
                    target_table: source.table.clone(),
                    target_columns: columns.clone(),
                    through: None,
                    behavior: relation_behavior(&resources[i], "backwardBehavior"),
                },
            ));
        }
    }
    out
}

/// Many-to-many relations, as `@graphile-contrib/pg-many-to-many` finds them: for every pair of
/// distinct foreign keys of a join table, the table the first references (the owner) reaches the
/// table the second references (the target) through the join rows. Neither key may be unique in
/// the join table, which would make the relation one-to-one. Like any backward relation, the
/// owner's side needs an index under the strict index policy.
pub(super) fn many_to_many_relations(
    intro: &Introspection,
    resources: &[ModelResource],
    index: &HashMap<(String, String), usize>,
    inflector: &dyn Inflector,
    policy: IndexPolicy,
) -> Vec<(usize, Relation)> {
    let mut out = Vec::new();
    for (junction_index, junction) in intro.resources.iter().enumerate() {
        let fks: Vec<(&Vec<String>, &String, &String, &Vec<String>)> = junction
            .constraints
            .iter()
            .filter_map(|c| match c {
                Constraint::ForeignKey {
                    columns,
                    ref_schema,
                    ref_table,
                    ref_columns,
                    ..
                } => Some((columns, ref_schema, ref_table, ref_columns)),
                _ => None,
            })
            .collect();
        let junction_resource = &resources[junction_index];
        if !junction_resource.behavior.many_to_many {
            continue;
        }
        let unique = |columns: &[String]| {
            junction_resource
                .unique_keys
                .iter()
                .any(|k| k.columns.as_slice() == columns)
        };
        let names = |columns: &[String]| -> Vec<String> {
            columns
                .iter()
                .map(|c| exposed_column_name(junction, c))
                .collect()
        };
        for &(owner_cols, owner_schema, owner_table, owner_refs) in &fks {
            let Some(&owner) = index.get(&key(owner_schema, owner_table)) else {
                continue;
            };
            if unique(owner_cols)
                || (policy == IndexPolicy::Strict
                    && !junction_resource.has_index_covering(owner_cols))
            {
                continue;
            }
            for &(target_cols, target_schema, target_table, target_refs) in &fks {
                if target_schema == owner_schema
                    && target_table == owner_table
                    && target_cols == owner_cols
                {
                    continue;
                }
                let Some(&target) = index.get(&key(target_schema, target_table)) else {
                    continue;
                };
                let target_resource = &resources[target];
                if unique(target_cols)
                    || !target_resource.behavior.select
                    || !target_resource.behavior.many_to_many
                {
                    continue;
                }
                let mut both: Vec<&String> = owner_cols.iter().chain(target_cols).collect();
                both.sort();
                let allows_multiple_edges = !junction_resource.unique_keys.iter().any(|k| {
                    let mut columns: Vec<&String> = k.columns.iter().collect();
                    columns.sort();
                    columns == both
                });
                let mut columns = names(owner_cols);
                columns.extend(names(target_cols));
                let field_name = inflector.many_to_many_field(
                    &target_resource.type_name,
                    &junction_resource.type_name,
                    &columns,
                );
                let owner_type = &resources[owner].type_name;
                out.push((
                    owner,
                    Relation {
                        kind: RelationKind::ManyToMany,
                        local_columns: owner_refs.to_vec(),
                        target_schema: target_resource.schema.clone(),
                        target_table: target_resource.table.clone(),
                        target_columns: target_refs.to_vec(),
                        through: Some(Through {
                            schema: junction_resource.schema.clone(),
                            table: junction_resource.table.clone(),
                            owner_columns: owner_cols.to_vec(),
                            target_columns: target_cols.to_vec(),
                            connection_name: inflector
                                .many_to_many_connection_name(owner_type, &field_name),
                            edge_name: inflector.many_to_many_edge_name(owner_type, &field_name),
                            allows_multiple_edges,
                            edge_rows_field: inflector.many_to_many_edge_rows_field(
                                &junction_resource.type_name,
                                &names(target_cols),
                            ),
                        }),
                        inflected_name: field_name.clone(),
                        field_name,
                        behavior: Behavior::default(),
                    },
                ));
            }
        }
    }
    out
}

pub(super) fn is_unique(keys: &[UniqueKey], columns: &[String]) -> bool {
    keys.iter()
        .any(|k| k.columns.len() == columns.len() && k.columns.iter().all(|c| columns.contains(c)))
}
