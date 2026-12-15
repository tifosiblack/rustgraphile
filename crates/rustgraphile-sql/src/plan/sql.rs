//! Small SQL builders shared by the planner.

use super::*;

pub(super) fn scope_condition(scope: &Scope<'_>, alias: &str) -> String {
    let condition = match (&scope.correlation, &scope.through) {
        (None, _) => "TRUE".to_owned(),
        (Some((parent, pairs)), None) => correlate_sql(alias, parent, pairs),
        (Some((parent, _)), Some(junction)) => through_sql(alias, parent, junction),
    };
    match &scope.also {
        Some((other, pairs)) => format!("{condition} AND {}", correlate_sql(alias, other, pairs)),
        None => condition,
    }
}

/// `EXISTS` over the join table: a join row links the parent's key to the child's key.
/// The join alias derives from the child alias, which is unique within a statement.
pub(super) fn through_sql(child_alias: &str, parent_alias: &str, junction: &Junction) -> String {
    let join = format!("{child_alias}_j");
    format!(
        "EXISTS (SELECT 1 FROM {}.{} AS {join} WHERE {})",
        quote(&junction.through.schema),
        quote(&junction.through.table),
        junction_conditions(&join, parent_alias, child_alias, junction)
    )
}

/// The join row `join` links the parent row to the child row.
pub(super) fn junction_conditions(
    join: &str,
    parent: &str,
    child: &str,
    junction: &Junction,
) -> String {
    let owner = correlate_sql(join, parent, &junction.owner);
    let target = junction
        .target
        .iter()
        .map(|(column, child_column)| {
            format!("{join}.{} = {child}.{}", quote(column), quote(child_column))
        })
        .collect::<Vec<_>>()
        .join(" AND ");
    format!("{owner} AND {target}")
}

/// `child.target = parent.local AND ...` for `(local, target)` column pairs.
pub(super) fn correlate_sql(
    child_alias: &str,
    parent_alias: &str,
    pairs: &[(String, String)],
) -> String {
    pairs
        .iter()
        .map(|(local, target)| {
            format!(
                "{child_alias}.{} = {parent_alias}.{}",
                quote(target),
                quote(local)
            )
        })
        .collect::<Vec<_>>()
        .join(" AND ")
}

pub(super) fn column_expr(alias: &str, field: &ModelField) -> String {
    let column = format!("{alias}.{}", quote(&field.column));
    match field.codec.base() {
        codec if text_output(codec) => format!("({column})::text"),
        Codec::Scalar(Scalar::Bytes) => format!("encode({column}, 'base64')"),
        Codec::Range { element, .. } => range_expr(&column, element),
        Codec::Spatial(spatial) => spatial_expr(&column, spatial),
        _ => column,
    }
}

/// A spatial value as `{srid, zmflag, geojson}`: the SRID, PostGIS's dimension flag (0 XY, 1 XYM, 2 XYZ
/// and 3 XYZM) and the GeoJSON. Functions take the type's schema prefix, as the type does.
pub(super) fn spatial_expr(column: &str, spatial: &Spatial) -> String {
    let schema = schema_prefix(spatial);
    let geometry = format!("({column})::{schema}geometry");
    format!(
        "CASE WHEN {column} IS NULL THEN NULL ELSE json_build_object('srid', {schema}ST_SRID({geometry}), 'zmflag', {schema}ST_Zmflag({geometry}), 'geojson', {schema}ST_AsGeoJSON({geometry})::json) END"
    )
}

/// The spatial value of GeoJSON bound as `placeholder`, for a column of `spatial`: a geometry is
/// transformed to the column's SRID, as GeoJSON is WGS 84, and a geography takes SRID 4326 as GeoJSON
/// gives it. No type modifier is applied, so the value may be a different shape from the column's.
pub(super) fn geojson_value(spatial: &Spatial, placeholder: &str) -> String {
    let schema = schema_prefix(spatial);
    let geojson = format!("{schema}ST_GeomFromGeoJSON({placeholder}::text)");
    match spatial.kind {
        SpatialKind::Geometry if spatial.srid > 0 => {
            format!("{schema}ST_Transform({geojson}, {})", spatial.srid)
        }
        SpatialKind::Geometry => geojson,
        SpatialKind::Geography => format!("({geojson})::{schema}geography"),
    }
}

/// `gis.` for a type written as `gis.geometry`, and nothing for one on the search path.
pub(super) fn schema_prefix(spatial: &Spatial) -> String {
    spatial
        .schema
        .as_deref()
        .map(|schema| format!("{schema}."))
        .unwrap_or_default()
}

/// A range as `{empty, start, end}`. Unbounded sides and the sides of an empty range are `null`, which
/// is why the bound values are only read when the side is finite.
pub(super) fn range_expr(column: &str, element: &Codec) -> String {
    let big = matches!(element, Codec::Scalar(Scalar::BigInt | Scalar::BigFloat));
    let value = |function: &str| {
        if big {
            format!("{function}({column})::text")
        } else {
            format!("{function}({column})")
        }
    };
    let bound = |infinite: &str, function: &str, inclusive: &str| {
        format!(
            "CASE WHEN {infinite}({column}) THEN NULL ELSE json_build_object('value', {}, 'inclusive', {inclusive}({column})) END",
            value(function)
        )
    };
    format!(
        "CASE WHEN {column} IS NULL THEN NULL ELSE json_build_object('empty', isempty({column}), 'start', CASE WHEN isempty({column}) THEN NULL ELSE {} END, 'end', CASE WHEN isempty({column}) THEN NULL ELSE {} END) END",
        bound("lower_inf", "lower", "lower_inc"),
        bound("upper_inf", "upper", "upper_inc")
    )
}

/// `base64(json_build_array(table, pk...))`, the node ID format used by v5.
pub(super) fn node_id_expr(resource: &ModelResource, alias: &str) -> String {
    let Some(pk) = resource.unique_keys.iter().find(|k| k.is_primary) else {
        return "NULL".to_owned();
    };
    node_id_sql(&lit(&resource.type_name), &pk.columns, alias)
}

/// The node ID of a row of `resource`. A polymorphic row's ID names its own type, as in
/// PostGraphile: the type its type column selects, or for a union interface, the member it came
/// from, keyed by that member's primary key.
pub(super) fn row_node_id(model: &Model, resource: &ModelResource, alias: &str) -> String {
    let Some(polymorphic) = &resource.polymorphic else {
        return node_id_expr(resource, alias);
    };
    if polymorphic.mode == PolymorphicMode::Union {
        let mut arms = String::new();
        for ty in &polymorphic.types {
            let member = ty
                .references
                .as_deref()
                .and_then(|table| model.resource(&resource.schema, table));
            let Some(pk) = member.and_then(|m| m.unique_keys.iter().find(|k| k.is_primary)) else {
                continue;
            };
            arms.push_str(&format!(
                " WHEN {} THEN {}",
                lit(&ty.name),
                node_id_sql(&lit(&ty.name), &pk.columns, alias)
            ));
        }
        if arms.is_empty() {
            return "NULL".to_owned();
        }
        return format!("CASE {alias}.{}{arms} END", quote("__typename"));
    }
    let Some(pk) = resource.unique_keys.iter().find(|k| k.is_primary) else {
        return "NULL".to_owned();
    };
    let mut name = format!("CASE {alias}.{}", quote(&polymorphic.type_column));
    for ty in &polymorphic.types {
        name.push_str(&format!(" WHEN {} THEN {}", lit(&ty.value), lit(&ty.name)));
    }
    name.push_str(" END");
    node_id_sql(&format!("({name})"), &pk.columns, alias)
}

/// The node ID for the type name `type_name` (an SQL text expression) and the key `columns` of
/// the row at `alias`.
pub(super) fn node_id_sql(type_name: &str, columns: &[String], alias: &str) -> String {
    let mut parts = vec![format!("to_json({type_name}::text)::text")];
    parts.extend(
        columns
            .iter()
            .map(|c| format!("to_json({alias}.{})::text", quote(c))),
    );
    format!(
        "encode(convert_to('[' || array_to_string(ARRAY[{}], ',') || ']', 'UTF8'), 'base64')",
        parts.join(", ")
    )
}

pub(super) fn combine_conditions(base: String, extra: Option<String>) -> String {
    match extra {
        Some(extra) => format!("({base}) AND ({extra})"),
        None => base,
    }
}

pub(super) fn order_columns(resource: &ModelResource) -> Vec<String> {
    resource
        .unique_keys
        .iter()
        .find(|k| k.is_primary)
        .or_else(|| resource.unique_keys.first())
        .map(|k| k.columns.clone())
        .unwrap_or_default()
}

/// Whether `name` is a field, relation or computed field of `resource`, the node ID or `__typename`.
pub(super) fn has_field(resource: &ModelResource, name: &str) -> bool {
    name == "id"
        || name == "__typename"
        || resource.fields.iter().any(|f| f.name == name)
        || resource.relations.iter().any(|r| r.field_name == name)
        || resource.computed.iter().any(|f| f.field_name == name)
}

pub(super) fn table_ref(resource: &ModelResource) -> String {
    format!("{}.{}", quote(&resource.schema), quote(&resource.table))
}

pub(super) fn quote(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

pub(super) fn lit(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

pub(super) fn check_field(resource: &ModelResource, column: &str) -> Result<(), PlanError> {
    if resource.fields.iter().any(|f| f.column == column) {
        Ok(())
    } else {
        Err(PlanError::UnknownColumn {
            table: resource.table.clone(),
            column: column.to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_identifiers_and_literals() {
        assert_eq!(quote("we\"ird"), "\"we\"\"ird\"");
        assert_eq!(lit("it's"), "'it''s'");
    }
}
