//! Declares GraphQL types in SDL for `Plugin::types`. Object fields read their value from the parent
//! object, as the `Heartbeat` example does, so a field that takes arguments or needs a resolver must
//! be written in Rust instead. Only type definitions are read; `Query` and `Subscription` fields are not.

use async_graphql::dynamic::{
    Enum, EnumItem, Field, FieldFuture, InputObject, InputValue, Interface, InterfaceField, Object,
    ResolverContext, Scalar, SubscriptionField, SubscriptionFieldFuture, Type, TypeRef, Union,
};
use async_graphql::parser::types::{
    BaseType, FieldDefinition, InputValueDefinition, Type as SdlType, TypeDefinition, TypeKind,
    TypeSystemDefinition,
};
use async_graphql::{Name, Value};
use rustgraphile_model::Model;

use crate::resolve::database_of;
use crate::rows::{GeneratedRows, row_resource};
use crate::types::parent_json;

/// Parses SDL and returns its type definitions as dynamic types, ready for `Plugin::types`.
pub fn types_from_sdl(sdl: &str) -> Result<Vec<Type>, String> {
    declared_types(sdl, None)
}

/// Like [`types_from_sdl`], where a field may also have the generated type of a table with a primary
/// key, or a list of it. The parent object holds the primary key of such a row (see [`GeneratedRows`]).
pub fn types_from_sdl_with_rows(sdl: &str, model: &Model) -> Result<Vec<Type>, String> {
    declared_types(sdl, Some(model))
}

fn declared_types(sdl: &str, model: Option<&Model>) -> Result<Vec<Type>, String> {
    let document = async_graphql::parser::parse_schema(sdl).map_err(|err| err.to_string())?;
    let mut types = Vec::new();
    for definition in &document.definitions {
        if let TypeSystemDefinition::Type(definition) = definition {
            types.push(convert(&definition.node, model)?);
        }
    }
    Ok(types)
}

/// Declares one field in SDL, such as `greeting(name: String = "you"): String!`, with its own resolver.
pub fn field_from_sdl<F>(definition: &str, resolver: F) -> Result<Field, String>
where
    F: for<'a> Fn(ResolverContext<'a>) -> FieldFuture<'a> + Send + Sync + 'static,
{
    let field = field_definition(definition)?;
    let ty = type_ref(&field.ty.node);
    let mut out = Field::new(field.name.node.to_string(), ty, resolver);
    for argument in &field.arguments {
        out = out.argument(input_field(&argument.node));
    }
    if let Some(d) = &field.description {
        out = out.description(d.node.clone());
    }
    Ok(out)
}

/// Like [`field_from_sdl`], for a field of the `Subscription` root.
pub fn subscription_field_from_sdl<F>(
    definition: &str,
    resolver: F,
) -> Result<SubscriptionField, String>
where
    F: for<'a> Fn(ResolverContext<'a>) -> SubscriptionFieldFuture<'a> + Send + Sync + 'static,
{
    let field = field_definition(definition)?;
    let ty = type_ref(&field.ty.node);
    let mut out = SubscriptionField::new(field.name.node.to_string(), ty, resolver);
    for argument in &field.arguments {
        out = out.argument(input_field(&argument.node));
    }
    if let Some(d) = &field.description {
        out = out.description(d.node.clone());
    }
    Ok(out)
}

/// Parses the definition of exactly one field.
fn field_definition(definition: &str) -> Result<FieldDefinition, String> {
    let document = async_graphql::parser::parse_schema(format!("type Query {{ {definition} }}"))
        .map_err(|err| err.to_string())?;
    if let [TypeSystemDefinition::Type(ty)] = document.definitions.as_slice()
        && let TypeKind::Object(object) = &ty.node.kind
        && let [field] = object.fields.as_slice()
    {
        return Ok(field.node.clone());
    }
    Err("expected one field definition".to_owned())
}

fn convert(definition: &TypeDefinition, model: Option<&Model>) -> Result<Type, String> {
    if definition.extend {
        return Err(format!(
            "`extend type {}` is not supported",
            definition.name.node
        ));
    }
    let name = definition.name.node.to_string();
    let description = definition.description.as_ref().map(|d| d.node.clone());
    Ok(match &definition.kind {
        TypeKind::Scalar => {
            let mut scalar = Scalar::new(name);
            if let Some(d) = description {
                scalar = scalar.description(d);
            }
            Type::Scalar(scalar)
        }
        TypeKind::Object(object) => {
            let mut out = Object::new(name);
            if let Some(d) = description {
                out = out.description(d);
            }
            for interface in &object.implements {
                out = out.implement(interface.node.to_string());
            }
            for field in &object.fields {
                out = out.field(object_field(&field.node, model)?);
            }
            Type::Object(out)
        }
        TypeKind::Interface(interface) => {
            let mut out = Interface::new(name);
            if let Some(d) = description {
                out = out.description(d);
            }
            for field in &interface.fields {
                if !field.node.arguments.is_empty() {
                    return Err(arguments_error(&field.node));
                }
                out = out.field(InterfaceField::new(
                    field.node.name.node.to_string(),
                    type_ref(&field.node.ty.node),
                ));
            }
            Type::Interface(out)
        }
        TypeKind::Union(union) => {
            let mut out = Union::new(name);
            if let Some(d) = description {
                out = out.description(d);
            }
            for member in &union.members {
                out = out.possible_type(member.node.to_string());
            }
            Type::Union(out)
        }
        TypeKind::Enum(values) => {
            let mut out = Enum::new(name);
            if let Some(d) = description {
                out = out.description(d);
            }
            for value in &values.values {
                out = out.item(EnumItem::new(value.node.value.node.to_string()));
            }
            Type::Enum(out)
        }
        TypeKind::InputObject(input) => {
            let mut out = InputObject::new(name);
            if let Some(d) = description {
                out = out.description(d);
            }
            for field in &input.fields {
                out = out.field(input_field(&field.node));
            }
            Type::InputObject(out)
        }
    })
}

fn object_field(definition: &FieldDefinition, model: Option<&Model>) -> Result<Field, String> {
    if !definition.arguments.is_empty() {
        return Err(arguments_error(definition));
    }
    let name = definition.name.node.to_string();
    let ty = type_ref(&definition.ty.node);
    let mut field = match model.and_then(|model| row_resource(model, ty.type_name())) {
        Some(resource) => {
            let type_name = resource.type_name.clone();
            Field::new(name.clone(), ty, read_parent_rows(name, type_name))
        }
        None => Field::new(name.clone(), ty, read_parent_field(name)),
    };
    if let Some(d) = &definition.description {
        field = field.description(d.node.clone());
    }
    Ok(field)
}

fn arguments_error(definition: &FieldDefinition) -> String {
    format!(
        "field `{}` takes arguments, so it needs a resolver written in Rust",
        definition.name.node
    )
}

fn input_field(definition: &InputValueDefinition) -> InputValue {
    let mut field = InputValue::new(
        definition.name.node.to_string(),
        type_ref(&definition.ty.node),
    );
    if let Some(default) = &definition.default_value {
        field = field.default_value(default.node.clone());
    }
    if let Some(d) = &definition.description {
        field = field.description(d.node.clone());
    }
    field
}

fn type_ref(ty: &SdlType) -> TypeRef {
    let base = match &ty.base {
        BaseType::Named(name) => TypeRef::named(name.to_string()),
        BaseType::List(inner) => TypeRef::List(Box::new(type_ref(inner))),
    };
    if ty.nullable {
        base
    } else {
        TypeRef::NonNull(Box::new(base))
    }
}

/// A resolver that reads the rows whose primary keys the parent JSON object holds under `name`.
fn read_parent_rows(
    name: String,
    type_name: String,
) -> impl Fn(ResolverContext<'_>) -> FieldFuture<'_> + Send + Sync + 'static {
    let name = Name::new(name);
    move |ctx| {
        let (name, type_name) = (name.clone(), type_name.clone());
        FieldFuture::new(async move {
            let value = match parent_json(ctx.parent_value) {
                Some(Value::Object(parent)) => parent.get(&name).cloned().unwrap_or_default(),
                _ => Value::Null,
            };
            let rows = GeneratedRows::of(&ctx, &type_name)?;
            rows.load(database_of(&ctx)?.as_ref(), value.into_json()?)
                .await
        })
    }
}

/// A resolver that reads `name` from the parent JSON object.
fn read_parent_field(
    name: String,
) -> impl Fn(ResolverContext<'_>) -> FieldFuture<'_> + Send + Sync + 'static {
    move |ctx| {
        FieldFuture::Value(crate::types::read_parent(
            &ctx,
            &name,
            crate::types::EnumShape::None,
        ))
    }
}

#[cfg(test)]
mod tests {
    use async_graphql::dynamic::{Field, FieldFuture, FieldValue, Object, Schema, TypeRef};
    use async_graphql::{Request, Value};
    use serde_json::json;

    use super::{field_from_sdl, types_from_sdl};

    const SDL: &str = r#"
        enum PostStatus { DRAFT PUBLISHED }
        "A post."
        type Post { title: String! status: PostStatus tags: [String!] }
        input PostFilter { status: PostStatus = DRAFT }
    "#;

    #[tokio::test]
    async fn sdl_types_read_the_parent_object() {
        let query = Object::new("Query").field(Field::new("post", TypeRef::named("Post"), |_| {
            FieldFuture::new(async {
                let post = Value::from_json(json!({
                    "title": "Hello",
                    "status": "PUBLISHED",
                    "tags": ["a", "b"],
                }))
                .expect("json");
                Ok(Some(FieldValue::value(post)))
            })
        }));
        let mut builder = Schema::build("Query", None, None).register(query);
        for ty in types_from_sdl(SDL).expect("valid SDL") {
            builder = builder.register(ty);
        }
        let schema = builder.finish().expect("schema");

        let sdl = schema.sdl();
        assert!(sdl.contains("input PostFilter"));
        assert!(sdl.contains("title: String!"));

        let response = schema
            .execute(Request::new("{ post { title status tags } }"))
            .await;
        assert!(response.errors.is_empty(), "{:?}", response.errors);
        assert_eq!(
            serde_json::to_value(&response.data).expect("json"),
            json!({ "post": { "title": "Hello", "status": "PUBLISHED", "tags": ["a", "b"] } })
        );
    }

    #[test]
    fn fields_with_arguments_are_rejected() {
        let error = types_from_sdl("type Post { search(term: String): String }").unwrap_err();
        assert!(error.contains("takes arguments"), "{error}");
    }

    #[test]
    fn every_kind_of_type_is_declared_with_its_description() {
        let types = types_from_sdl(
            r#"
            "A moment."
            scalar Moment
            "Has a title."
            interface Titled { title: String! }
            "A page."
            type Page implements Titled { "Shown first." title: String! at: Moment }
            "A note."
            type Note implements Titled { title: String! }
            "What a search finds."
            union Hit = Page | Note
            "Narrows a search."
            input HitFilter { "Exact title." title: String = "home" }
            "#,
        )
        .expect("valid SDL");
        let query = ["Hit", "Titled"]
            .into_iter()
            .fold(Object::new("Query"), |query, ty| {
                query.field(
                    Field::new(ty.to_lowercase(), TypeRef::named(ty), |_| {
                        FieldFuture::from_value(None)
                    })
                    .argument(async_graphql::dynamic::InputValue::new(
                        "filter",
                        TypeRef::named("HitFilter"),
                    )),
                )
            });
        let sdl = types
            .into_iter()
            .fold(
                Schema::build("Query", None, None).register(query),
                |builder, ty| builder.register(ty),
            )
            .finish()
            .expect("schema")
            .sdl();
        for part in [
            "scalar Moment",
            "interface Titled",
            "type Page implements Titled",
            "union Hit = Page | Note",
            "title: String = \"home\"",
            "A moment.",
            "Has a title.",
            "A page.",
            "Shown first.",
            "What a search finds.",
            "Narrows a search.",
            "Exact title.",
        ] {
            assert!(sdl.contains(part), "`{part}` is missing from {sdl}");
        }
    }

    #[test]
    fn unsupported_definitions_are_rejected() {
        for (sdl, message) in [
            ("extend type Post { title: String }", "extend type Post"),
            ("interface A { b(c: Int): Int }", "takes arguments"),
        ] {
            let error = types_from_sdl(sdl).unwrap_err();
            assert!(error.contains(message), "{error}");
        }
        assert!(types_from_sdl("type {").is_err());
    }

    #[test]
    fn a_field_definition_declares_exactly_one_field() {
        let field =
            |sdl| field_from_sdl(sdl, |_| FieldFuture::new(async { Ok(None::<FieldValue>) }));
        assert!(field("greeting(name: String = \"you\"): String!").is_ok());
        assert!(field("a: Int b: Int").is_err());
        assert!(field("a: Int } type B { b: Int").is_err());
        assert!(field("a").is_err());
    }
}
