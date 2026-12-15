//! Polymorphism: `@interface` types, `@unionMember` unions and `@ref` union references.

use super::*;

/// The interface named by a table's `@implements` tag.
pub(super) fn implements(r: &Resource) -> Option<String> {
    r.tags
        .get("implements")?
        .first()?
        .split_whitespace()
        .next()
        .map(str::to_owned)
}

/// Wires each `@interface mode:union` composite type to the tables that `@implements` it. The
/// composite gains every member column, so its node JSON can carry any member's fields, and each
/// member contributes its own columns as a type.
pub(super) fn attach_union_interfaces(intro: &Introspection, resources: &mut [ModelResource]) {
    for (i, r) in intro.resources.iter().enumerate() {
        let is_union = r
            .tags
            .get("interface")
            .and_then(|values| values.first())
            .is_some_and(|value| {
                tag_params(value).get("mode").map(String::as_str) == Some("union")
            });
        if !is_union {
            continue;
        }
        let interface = resources[i].type_name.clone();
        let own: Vec<String> = resources[i]
            .fields
            .iter()
            .map(|f| f.column.clone())
            .collect();
        let members: Vec<usize> = (0..resources.len())
            .filter(|&j| resources[j].implements.as_deref() == Some(interface.as_str()))
            .collect();
        let mut types = Vec::new();
        for j in members {
            let mut columns = Vec::new();
            for field in resources[j].fields.clone() {
                columns.push(field.column.clone());
                match resources[i]
                    .fields
                    .iter_mut()
                    .find(|f| f.column == field.column)
                {
                    // async-graphql requires an interface field to be non-null whenever a
                    // member's field is, so a shared column is nullable only if every member's is.
                    Some(shared) => shared.nullable &= field.nullable,
                    None => resources[i].fields.push(field),
                }
            }
            let attributes = columns
                .iter()
                .filter(|c| !own.contains(c))
                .cloned()
                .collect();
            types.push(PolymorphicType {
                value: resources[j].table.clone(),
                name: resources[j].type_name.clone(),
                attributes,
                references: Some(resources[j].table.clone()),
                columns,
            });
        }
        if types.is_empty() {
            resources[i].behavior.select = false;
            continue;
        }
        resources[i].polymorphic = Some(Polymorphic {
            mode: PolymorphicMode::Union,
            type_column: "__typename".to_owned(),
            types,
        });
    }
}

/// Merges each `@interface mode:relational` table into the tables its `@type` tags reference, as
/// PostGraphile does. A referenced table's type is the polymorphic type: it gains the interface
/// table's columns, loses the relations to and from the interface table through the shared key,
/// and takes no mutations.
pub(super) fn attach_relational_members(resources: &mut [ModelResource]) {
    fn primary_key(resource: &ModelResource) -> Option<Vec<String>> {
        resource
            .unique_keys
            .iter()
            .find(|k| k.is_primary)
            .map(|k| k.columns.clone())
    }
    for i in 0..resources.len() {
        let Some(mut polymorphic) = resources[i]
            .polymorphic
            .clone()
            .filter(|p| p.mode == PolymorphicMode::Relational)
        else {
            continue;
        };
        let Some(base_key) = primary_key(&resources[i]) else {
            continue;
        };
        // A type is kept only when its table can be merged: it then has a GraphQL type.
        let mut merged = Vec::new();
        for mut ty in polymorphic.types {
            let Some(j) = resources.iter().position(|r| {
                r.schema == resources[i].schema
                    && Some(&r.table) == ty.references.as_ref()
                    && r.polymorphic.is_none()
            }) else {
                continue;
            };
            let Some(member_key) = primary_key(&resources[j]) else {
                continue;
            };
            if j == i || member_key.len() != base_key.len() {
                continue;
            }
            let (base_table, base_schema) =
                (resources[i].table.clone(), resources[i].schema.clone());
            let member_table = resources[j].table.clone();
            ty.name = resources[j].type_name.clone();
            let (hidden, kept): (Vec<Relation>, Vec<Relation>) =
                std::mem::take(&mut resources[j].relations)
                    .into_iter()
                    .partition(|r| {
                        r.kind == RelationKind::Forward
                            && r.target_schema == base_schema
                            && r.target_table == base_table
                            && r.local_columns == member_key
                            && r.target_columns == base_key
                    });
            resources[j].relations = kept;
            resources[j].filter_relations.extend(hidden);
            let (hidden, kept): (Vec<Relation>, Vec<Relation>) =
                std::mem::take(&mut resources[i].relations)
                    .into_iter()
                    .partition(|r| {
                        r.kind == RelationKind::BackwardOne
                            && r.target_schema == base_schema
                            && r.target_table == member_table
                            && r.local_columns == base_key
                            && r.target_columns == member_key
                    });
            resources[i].relations = kept;
            resources[i].filter_relations.extend(hidden);
            let inherited: Vec<ModelField> = resources[i]
                .fields
                .iter()
                .filter(|f| resources[j].fields.iter().all(|m| m.column != f.column))
                .cloned()
                .collect();
            let interface = resources[i].type_name.clone();
            let member = &mut resources[j];
            member.relational_base = Some(RelationalBase {
                table: base_table,
                interface,
                key: member_key
                    .into_iter()
                    .zip(base_key.iter().cloned())
                    .collect(),
                inherited: inherited.iter().map(|f| f.column.clone()).collect(),
            });
            member.fields.extend(inherited);
            member.behavior.insert = false;
            member.behavior.update = false;
            member.behavior.delete = false;
            merged.push(ty);
        }
        polymorphic.types = merged;
        resources[i].polymorphic = Some(polymorphic);
    }
}

/// Collects `@unionMember <Union>` tags into one union per name, in table order.
pub(super) fn unions(intro: &Introspection) -> Vec<ModelUnion> {
    let mut by_name: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for r in &intro.resources {
        for value in r.tags.get("unionMember").unwrap_or_default() {
            if let Some(name) = value.split_whitespace().next() {
                by_name
                    .entry(name.to_owned())
                    .or_default()
                    .push((r.schema.clone(), r.name.clone()));
            }
        }
    }
    by_name
        .into_iter()
        .map(|(name, members)| ModelUnion { name, members })
        .collect()
}

/// Reads `@ref <field> to:<Union> singular` and its `@refVia <field> via:...` tags. A list
/// reference, an unknown union or a reference with no usable path is reported and skipped.
pub(super) fn union_refs(
    r: &Resource,
    unions: &[ModelUnion],
    index_keys: &[Vec<String>],
    policy: IndexPolicy,
    warnings: &mut Vec<String>,
) -> Vec<UnionRef> {
    let location = format!("{}.{}", r.schema, r.name);
    let vias = r.tags.get("refVia").unwrap_or_default();
    r.tags
        .get("ref")
        .unwrap_or_default()
        .iter()
        .filter_map(|spec| {
            let mut words = spec.split_whitespace();
            let field_name = words.next()?.to_owned();
            let rest: Vec<&str> = words.collect();
            let params = tag_params(&rest.join(" "));
            if !rest.contains(&"singular") {
                warnings.push(format!(
                    "{location}: @ref {field_name} is a list; only singular references are supported"
                ));
                return None;
            }
            let Some(union) = params.get("to") else {
                warnings.push(format!("{location}: @ref {field_name} needs to:<Union>"));
                return None;
            };
            if !unions.iter().any(|u| &u.name == union) {
                warnings.push(format!(
                    "{location}: @ref {field_name} targets unknown union `{union}`"
                ));
                return None;
            }
            let via: Vec<UnionVia> = vias
                .iter()
                .filter_map(|value| {
                    let (name, rest) = value.split_once(' ')?;
                    if name != field_name {
                        return None;
                    }
                    let path = tag_params(rest).remove("via")?;
                    union_via(r, &path, &location, warnings)
                })
                .collect();
            let via: Vec<UnionVia> = via
                .into_iter()
                .filter(|v| {
                    policy != IndexPolicy::Strict
                        || index_keys
                            .iter()
                            .any(|keys| keys.starts_with(&v.local_columns))
                })
                .collect();
            if via.is_empty() {
                warnings.push(format!("{location}: @ref {field_name} has no usable @refVia"));
                return None;
            }
            Some(UnionRef {
                field_name,
                union: union.clone(),
                via,
            })
        })
        .collect()
}

/// One path: `(cols)->table(cols)`, or `table` for the single foreign key from this table to it.
pub(super) fn union_via(
    r: &Resource,
    path: &str,
    location: &str,
    warnings: &mut Vec<String>,
) -> Option<UnionVia> {
    if let Some((locals, target)) = path.split_once("->") {
        let (table, columns) = target.split_once('(')?;
        return Some(UnionVia {
            target_schema: r.schema.clone(),
            target_table: table.to_owned(),
            local_columns: column_list(locals),
            target_columns: column_list(columns),
        });
    }
    let matching: Vec<&Constraint> = r
        .constraints
        .iter()
        .filter(|c| matches!(c, Constraint::ForeignKey { ref_table, .. } if ref_table == path))
        .collect();
    match matching.as_slice() {
        [
            Constraint::ForeignKey {
                columns,
                ref_schema,
                ref_table,
                ref_columns,
                ..
            },
        ] => Some(UnionVia {
            target_schema: ref_schema.clone(),
            target_table: ref_table.clone(),
            local_columns: columns.clone(),
            target_columns: ref_columns.clone(),
        }),
        _ => {
            warnings.push(format!(
                "{location}: @refVia via:{path} needs exactly one foreign key to {path}"
            ));
            None
        }
    }
}

/// Reads `@interface mode:single type:<column>` and the `@type <value> name:<Name>
/// attributes:<a,b>` tags. Other interface modes are reported and the table stays a plain type.
pub(super) fn polymorphic(
    r: &Resource,
    inflector: &dyn Inflector,
    warnings: &mut Vec<String>,
) -> Option<Polymorphic> {
    let interface = r.tags.get("interface")?.first()?;
    let location = format!("{}.{}", r.schema, r.name);
    let params = tag_params(interface);
    let mode = match params.get("mode").map(String::as_str) {
        Some("single") => PolymorphicMode::Single,
        Some("relational") => PolymorphicMode::Relational,
        // Union interfaces are composite types; `attach_union_interfaces` builds them.
        Some("union") => return None,
        mode => {
            warnings.push(format!(
                "{location}: @interface mode `{}` is not supported; exposed as a plain type",
                mode.unwrap_or("(none)")
            ));
            return None;
        }
    };
    let Some(type_column) = params.get("type").cloned() else {
        warnings.push(format!("{location}: @interface needs type:<column>"));
        return None;
    };
    if r.attribute(&type_column).is_none() {
        warnings.push(format!(
            "{location}: @interface type column `{type_column}` does not exist"
        ));
        return None;
    }
    let types: Vec<PolymorphicType> = r
        .tags
        .get("type")
        .unwrap_or_default()
        .iter()
        .filter_map(|spec| {
            let mut words = spec.split_whitespace();
            let value = words.next()?.to_owned();
            let rest: Vec<&str> = words.collect();
            let params = tag_params(&rest.join(" "));
            let name = params
                .get("name")
                .cloned()
                .unwrap_or_else(|| inflector.type_name(&value));
            let attributes = params
                .get("attributes")
                .map(|list| {
                    list.split(',')
                        .map(|c| c.trim().to_owned())
                        .filter(|c| !c.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            let references = params.get("references").cloned();
            if mode == PolymorphicMode::Relational && references.is_none() {
                warnings.push(format!(
                    "{location}: @type {value} needs references:<table> in relational mode"
                ));
                return None;
            }
            Some(PolymorphicType {
                value,
                name,
                attributes,
                references,
                columns: Vec::new(),
            })
        })
        .collect();
    if types.is_empty() {
        warnings.push(format!("{location}: @interface has no usable @type tags"));
        return None;
    }
    Some(Polymorphic {
        mode,
        type_column,
        types,
    })
}
