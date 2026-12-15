//! Enums and standalone composite types that columns and functions use.

use super::*;

/// Every codec that columns and functions use, at the top level.
pub(super) fn used_codecs<'a>(
    resources: &'a [ModelResource],
    functions: &'a [ModelFunction],
) -> impl Iterator<Item = &'a Codec> {
    resources
        .iter()
        .flat_map(|r| r.fields.iter().map(|f| &f.codec))
        .chain(functions.iter().flat_map(|f| {
            f.args
                .iter()
                .map(|a| &a.codec)
                .chain(std::iter::once(&f.return_codec))
        }))
}

pub(super) fn build_composites(
    intro: &Introspection,
    resources: &[ModelResource],
    functions: &[ModelFunction],
    inflector: &dyn Inflector,
) -> Vec<ModelComposite> {
    let mut pending: Vec<Codec> = used_codecs(resources, functions).cloned().collect();
    let mut out: Vec<ModelComposite> = Vec::new();
    while let Some(codec) = pending.pop() {
        let name = match codec {
            Codec::Composite(name) => name,
            Codec::List(inner) => {
                pending.push(*inner);
                continue;
            }
            _ => continue,
        };
        if out.iter().any(|c| c.pg_name == name) || resources.iter().any(|r| r.table == name) {
            continue;
        }
        let Some(attributes) = intro.types.values().find_map(|t| match &t.kind {
            TypeKind::Composite { attributes } if t.name == name && !attributes.is_empty() => {
                Some(attributes)
            }
            _ => None,
        }) else {
            continue;
        };
        let fields: Vec<CompositeField> = attributes
            .iter()
            .map(|(attribute, oid)| CompositeField {
                name: inflector.field_name(attribute),
                attribute: attribute.clone(),
                codec: codec_for(&intro.types, *oid),
            })
            .collect();
        pending.extend(fields.iter().map(|f| f.codec.clone()));
        let type_name = inflector.type_name(&name);
        out.push(ModelComposite {
            input_name: inflector.input_type_name(&type_name),
            type_name,
            pg_name: name,
            fields,
        });
    }
    out.sort_by(|a, b| a.pg_name.cmp(&b.pg_name));
    out
}

pub(super) fn build_enums(
    intro: &Introspection,
    resources: &[ModelResource],
    functions: &[ModelFunction],
    composites: &[ModelComposite],
    inflector: &dyn Inflector,
) -> Vec<ModelEnum> {
    let mut used: BTreeMap<Oid, String> = BTreeMap::new();
    let codecs = used_codecs(resources, functions).chain(
        composites
            .iter()
            .flat_map(|c| c.fields.iter().map(|f| &f.codec)),
    );
    for codec in codecs {
        collect_enums(codec, &mut used);
    }

    used.into_iter()
        .map(|(oid, pg_name)| {
            let labels = match intro.pg_type(oid).map(|t| &t.kind) {
                Some(TypeKind::Enum { labels }) => labels.as_slice(),
                _ => &[],
            };
            ModelEnum {
                oid,
                type_name: inflector.enum_type_name(&pg_name),
                pg_name,
                values: labels
                    .iter()
                    .map(|label| EnumValue {
                        name: inflector.enum_value_name(label),
                        pg_value: label.clone(),
                    })
                    .collect(),
            }
        })
        .collect()
}

pub(super) fn collect_enums(codec: &Codec, out: &mut BTreeMap<Oid, String>) {
    match codec {
        Codec::Enum { oid, name } => {
            out.insert(*oid, name.clone());
        }
        Codec::List(inner) => collect_enums(inner, out),
        Codec::Scalar(_)
        | Codec::Composite(_)
        | Codec::Range { .. }
        | Codec::Unsupported(_)
        | Codec::Spatial(_)
        | Codec::Domain { .. } => {}
    }
}

/// Types with no scalar of their own. They are exposed as `String` on purpose, so they get no warning.
pub(super) fn is_string_exposed(pg: &str) -> bool {
    matches!(
        pg,
        "cidr"
            | "macaddr"
            | "macaddr8"
            | "tsvector"
            | "tsquery"
            | "xml"
            | "money"
            | "bit"
            | "varbit"
    )
}

pub(super) fn unsupported_name(codec: &Codec) -> Option<&str> {
    match codec {
        Codec::Unsupported(name) => Some(name),
        Codec::List(inner) => unsupported_name(inner),
        _ => None,
    }
}
