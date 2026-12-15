//! Columns as fields, unique keys, node mutation names and table behaviors.

use super::*;

pub(super) fn build_field(
    intro: &Introspection,
    resource: &Resource,
    attr: &Attribute,
    inflector: &dyn Inflector,
    warnings: &mut Vec<String>,
    plugins: &[Arc<dyn ModelPlugin>],
) -> ModelField {
    let spatial = plugins.iter().any(|p| p.spatial_types());
    let codec = match spatial
        .then(|| parse_spatial_type(&attr.type_name))
        .flatten()
    {
        Some(spatial) => Codec::Spatial(spatial),
        None => codec_for(&intro.types, attr.type_oid),
    };
    if let Some(pg) = unsupported_name(&codec).filter(|pg| !is_string_exposed(pg)) {
        warnings.push(format!(
            "{}.{}.{} uses unsupported type `{pg}`; exposed as String",
            resource.schema, resource.name, attr.name
        ));
    }
    let mut field_name = match tag_value(&attr.tags, "name") {
        Some(tag) => inflector.field_name(tag),
        None => inflector.field_name(&exposed_column_name(resource, &attr.name)),
    };
    for plugin in plugins {
        field_name = plugin.field_name(resource, attr, field_name);
    }
    let mut base = Behavior::default();
    // As in PostGraphile, search vectors and queries are hidden by default: they are usually
    // cache columns. Filters can still use them.
    if matches!(&codec, Codec::Unsupported(name) if name == "tsvector" || name == "tsquery") {
        base.select = false;
        base.insert = false;
        base.update = false;
    }
    if let Some(column) = intro
        .grants
        .get(&resource.oid)
        .and_then(|grants| grants.columns.get(&attr.name))
    {
        base.select &= column.select;
        base.insert &= column.insert;
        base.update &= column.update;
    }
    let mut behavior = Behavior::from_tags_on(base, &attr.tags);
    for plugin in plugins {
        plugin.attribute_behavior(resource, attr, &mut behavior);
    }
    ModelField {
        name: field_name,
        column: attr.name.clone(),
        codec,
        nullable: !attr.not_null,
        has_default: attr.has_default,
        is_generated: attr.is_generated,
        is_identity: attr.is_identity,
        description: attr.description.clone(),
        behavior,
        pg_type: attr.type_name.clone(),
        indexed: true,
        upload: attr.tags.has("upload"),
        rate_limits: rate_limit_words(&attr.tags),
    }
}

pub(super) fn node_mutations(type_name: &str, inflector: &dyn Inflector) -> NodeMutations {
    NodeMutations {
        create_field: inflector.create_mutation(type_name),
        create_input: inflector.create_input_type_name(type_name),
        create_payload: inflector.create_payload_type_name(type_name),
        update_field: inflector.update_node_mutation(type_name),
        update_input: inflector.update_node_input_type_name(type_name),
        update_payload: inflector.update_node_payload_type_name(type_name),
        delete_field: inflector.delete_node_mutation(type_name),
        delete_input: inflector.delete_node_input_type_name(type_name),
        delete_payload: inflector.delete_node_payload_type_name(type_name),
        input_type: inflector.input_type_name(type_name),
        patch_type: inflector.patch_type_name(type_name),
        patch_field: camel_case(&inflector.patch_type_name(type_name)),
        deleted_id_field: inflector.deleted_node_id_field(type_name),
    }
}

pub(super) fn unique_keys(
    resource: &Resource,
    type_name: &str,
    inflector: &dyn Inflector,
) -> Vec<UniqueKey> {
    resource
        .constraints
        .iter()
        .filter_map(|c| match c {
            Constraint::PrimaryKey { columns, .. } => Some((columns, true)),
            Constraint::Unique { columns, .. } => Some((columns, false)),
            Constraint::ForeignKey { .. } => None,
        })
        .map(|(columns, is_primary)| {
            // Names are built from the exposed column names, so the `id` primary key reads `RowId`.
            let names: Vec<String> = columns
                .iter()
                .map(|c| exposed_column_name(resource, c))
                .collect();
            // Primary-key mutations return the node payload, as in PostGraphile.
            let (update_payload, delete_payload) = if is_primary {
                (
                    inflector.update_node_payload_type_name(type_name),
                    inflector.delete_node_payload_type_name(type_name),
                )
            } else {
                (
                    inflector.update_by_keys_payload_type_name(type_name, &names),
                    inflector.delete_by_keys_payload_type_name(type_name, &names),
                )
            };
            UniqueKey {
                columns: columns.clone(),
                is_primary,
                lookup_field: inflector.unique_lookup_field(type_name, &names),
                update_field: inflector.update_by_keys_mutation(type_name, &names),
                update_input: inflector.update_by_keys_input_type_name(type_name, &names),
                update_payload,
                delete_field: inflector.delete_by_keys_mutation(type_name, &names),
                delete_input: inflector.delete_by_keys_input_type_name(type_name, &names),
                delete_payload,
            }
        })
        .collect()
}

/// The name a column is exposed under. A primary-key column named `id` is `rowId`, as in
/// PostGraphile, because `id` is the global node ID.
pub(super) fn exposed_column_name(resource: &Resource, column: &str) -> String {
    let primary = resource.constraints.iter().any(|c| {
        matches!(c, Constraint::PrimaryKey { columns, .. } if columns.iter().any(|k| k == column))
    });
    // A composite interface has no key, but its members' `id` keys are `rowId`, so it matches them.
    // A view has no key either, and its `id` column is exposed as `rowId`, as PostGraphile does.
    let composite = resource.kind == ResourceKind::CompositeType;
    let view = matches!(
        resource.kind,
        ResourceKind::View | ResourceKind::MaterializedView
    );
    if column == "id" && (primary || composite || view) {
        "rowId".to_owned()
    } else {
        column.to_owned()
    }
}

/// Operations the relation allows, narrowed to the grants of the connecting role. Tags then apply
/// on top. As in PostGraphile, a relation takes the writes `pg_relation_is_updatable` reports, so
/// simple views and writable foreign tables accept them and materialized views do not.
pub(super) fn resource_behavior(resource: &Resource, grants: Option<&TableGrants>) -> Behavior {
    let mut base = match resource.kind {
        ResourceKind::CompositeType => Behavior::read_only(),
        _ => Behavior::default(),
    };
    base.insert &= resource.writable.insert;
    base.update &= resource.writable.update;
    base.delete &= resource.writable.delete;
    if let Some(grants) = grants {
        base.select &= grants.select;
        base.insert &= grants.insert;
        base.update &= grants.update;
        base.delete &= grants.delete;
    }
    let behavior = Behavior::from_tags_on(base, &resource.tags);
    // `@graphile/pg-aggregates` reads PostGraphile v4's `@aggregates on|off` as behaviors.
    match resource.tags.get("aggregates").and_then(|v| v.last()).map(String::as_str) {
        Some("on") => behavior.with_words(&[
            "+aggregates +aggregates:filterBy +aggregates:orderBy +aggregate +aggregate:filterBy +aggregate:orderBy",
        ]),
        Some("off") => behavior.with_words(&[
            "-aggregates -aggregates:filterBy -aggregates:orderBy -aggregate -aggregate:filterBy -aggregate:orderBy",
        ]),
        _ => behavior,
    }
}

/// `"schema"."name"` for a type, usable as a cast target in SQL.
pub(super) fn qualified_type(types: &BTreeMap<Oid, PgType>, oid: Oid) -> String {
    match types.get(&oid) {
        Some(t) => format!(
            "\"{}\".\"{}\"",
            t.schema.replace('"', "\"\""),
            t.name.replace('"', "\"\"")
        ),
        None => "text".to_owned(),
    }
}
