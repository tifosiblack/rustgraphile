//! Checks that generated GraphQL names do not clash.

use super::*;

pub(super) fn check_names(
    resources: &[ModelResource],
    enums: &[ModelEnum],
    functions: &[ModelFunction],
    composites: &[ModelComposite],
) -> Result<(), ModelError> {
    let types = resources
        .iter()
        .flat_map(|r| {
            [
                r.type_name.clone(),
                r.connection_name.clone(),
                r.edge_name.clone(),
            ]
        })
        .chain(enums.iter().map(|e| e.type_name.clone()))
        .chain(
            composites
                .iter()
                .flat_map(|c| [c.type_name.clone(), c.input_name.clone()]),
        )
        .chain(
            resources
                .iter()
                .filter_map(|r| r.polymorphic.as_ref())
                .filter(|p| p.mode == PolymorphicMode::Single)
                .flat_map(|p| p.types.iter().map(|t| t.name.clone())),
        )
        .chain(
            resources
                .iter()
                .filter(|r| matches!(&r.polymorphic, Some(p) if p.mode == PolymorphicMode::Union))
                .map(|r| format!("{}Type", r.type_name)),
        );
    ensure_unique("type", types)?;

    for r in resources {
        let fields = r
            .fields
            .iter()
            .map(|f| f.name.clone())
            .chain(r.relations.iter().map(|rel| rel.field_name.clone()))
            .chain(r.union_refs.iter().map(|u| u.field_name.clone()));
        ensure_unique("field", fields)?;
    }

    let root = resources
        .iter()
        .map(|r| r.all_field_name.clone())
        .chain(functions.iter().map(|f| f.field_name.clone()));
    ensure_unique("query field", root)
}

pub(super) fn ensure_unique<I: IntoIterator<Item = String>>(
    kind: &'static str,
    names: I,
) -> Result<(), ModelError> {
    let mut seen = HashSet::new();
    for name in names {
        if !seen.insert(name.clone()) {
            return Err(ModelError::DuplicateName { kind, name });
        }
    }
    Ok(())
}
