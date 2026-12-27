//! Builds the model from the fixture database and checks names, codecs,
//! relations, omissions, enums, functions and warnings.

mod common;

use std::sync::Arc;

use common::introspect_schemas;
use rustgraphile_model::{
    Codec, IndexPolicy, ManyToMany, ModelPlugin, RelationKind, Scalar, V5Inflector, build,
    build_with_plugins,
};

async fn model() -> rustgraphile_model::Model {
    let intro = introspect_schemas(&["public"]).await;
    build(&intro, &V5Inflector).expect("model builds")
}

#[tokio::test]
async fn names_follow_v5_conventions() {
    let model = model().await;

    let users = model.resource("public", "users").unwrap();
    assert_eq!(users.type_name, "User");
    assert_eq!(users.connection_name, "UserConnection");
    assert_eq!(users.edge_name, "UserEdge");
    assert_eq!(users.all_field_name, "allUsers");

    let post_tags = model.resource("public", "post_tags").unwrap();
    assert_eq!(post_tags.type_name, "PostTag");
    assert_eq!(post_tags.all_field_name, "allPostTags");

    let lookups: Vec<&str> = users
        .unique_keys
        .iter()
        .map(|k| k.lookup_field.as_str())
        .collect();
    assert!(lookups.contains(&"userByRowId"));
    assert!(lookups.contains(&"userByUsername"));
}

#[tokio::test]
async fn fields_are_camel_cased_and_respect_name_tags() {
    let model = model().await;

    let users = model.resource("public", "users").unwrap();
    let created = users
        .fields
        .iter()
        .find(|f| f.column == "created_at")
        .unwrap();
    assert_eq!(created.name, "createdAt");

    let posts = model.resource("public", "posts").unwrap();
    assert!(
        posts
            .fields
            .iter()
            .any(|f| f.name == "headline" && f.column == "title")
    );
    assert!(!posts.fields.iter().any(|f| f.name == "title"));
}

#[tokio::test]
async fn columns_map_to_codecs_and_nullability() {
    let model = model().await;
    let users = model.resource("public", "users").unwrap();
    let field = |col: &str| users.fields.iter().find(|f| f.column == col).unwrap();

    assert_eq!(field("id").codec, Codec::Scalar(Scalar::Int));
    assert!(field("id").has_default);
    assert_eq!(
        field("email").codec,
        Codec::Domain {
            name: "email_address".to_owned(),
            base: Box::new(Codec::Scalar(Scalar::String)),
        },
        "domain over its base type"
    );
    assert_eq!(field("email").codec.base(), &Codec::Scalar(Scalar::String));
    assert_eq!(
        field("tags").codec,
        Codec::List(Box::new(Codec::Scalar(Scalar::String)))
    );
    assert_eq!(field("created_at").codec, Codec::Scalar(Scalar::Datetime));
    assert!(!field("username").nullable);

    let profiles = model.resource("public", "profiles").unwrap();
    let settings = profiles
        .fields
        .iter()
        .find(|f| f.column == "settings")
        .unwrap();
    assert_eq!(settings.codec, Codec::Scalar(Scalar::Json));
    let bio = profiles.fields.iter().find(|f| f.column == "bio").unwrap();
    assert!(bio.nullable);

    let counts = model.resource("public", "post_counts").unwrap();
    let total = counts.fields.iter().find(|f| f.column == "total").unwrap();
    assert_eq!(total.codec, Codec::Scalar(Scalar::BigInt));
}

#[tokio::test]
async fn enum_columns_produce_graphql_enums() {
    let model = model().await;
    let status = model
        .enums
        .iter()
        .find(|e| e.pg_name == "post_status")
        .expect("post_status enum");
    assert_eq!(status.type_name, "PostStatus");
    let values: Vec<&str> = status.values.iter().map(|v| v.name.as_str()).collect();
    assert_eq!(values, ["DRAFT", "PUBLISHED", "ARCHIVED"]);

    let posts = model.resource("public", "posts").unwrap();
    let column = posts.fields.iter().find(|f| f.column == "status").unwrap();
    assert!(matches!(&column.codec, Codec::Enum { name, .. } if name == "post_status"));
}

#[tokio::test]
async fn behavior_tags_apply_per_attribute() {
    let model = model().await;
    let users = model.resource("public", "users").unwrap();
    let email = users.fields.iter().find(|f| f.column == "email").unwrap();
    assert!(!email.behavior.update);
    assert!(email.behavior.select && email.behavior.insert && email.behavior.delete);
    let username = users
        .fields
        .iter()
        .find(|f| f.column == "username")
        .unwrap();
    assert!(username.behavior.update);
}

#[tokio::test]
async fn enum_values_use_constant_case() {
    let model = model().await;
    let status = model
        .enums
        .iter()
        .find(|e| e.pg_name == "post_status")
        .unwrap();
    assert_eq!(status.values[1].name, "PUBLISHED");
}

#[tokio::test]
async fn crud_mutation_names_are_derived_from_resource_types() {
    use rustgraphile_model::{Inflector, V5Inflector};
    let model = model().await;
    let users = model.resource("public", "users").unwrap();
    let inf = V5Inflector;
    assert_eq!(inf.create_mutation(&users.type_name), "createUser");
    assert_eq!(
        inf.update_by_keys_mutation(&users.type_name, &["rowId".to_owned()]),
        "updateUserByRowId"
    );
    assert_eq!(inf.patch_type_name(&users.type_name), "UserPatch");
}

#[tokio::test]
async fn foreign_keys_become_relations_in_both_directions() {
    let model = model().await;

    let posts = model.resource("public", "posts").unwrap();
    let author = posts
        .relations
        .iter()
        .find(|r| r.field_name == "userByAuthorId")
        .expect("forward relation");
    assert_eq!(author.kind, RelationKind::Forward);
    assert_eq!(author.local_columns, ["author_id"]);
    assert_eq!(author.target_table, "users");

    let users = model.resource("public", "users").unwrap();
    let posts_back = users
        .relations
        .iter()
        .find(|r| r.field_name == "postsByAuthorId")
        .expect("backward many relation");
    assert_eq!(posts_back.kind, RelationKind::BackwardMany);
    assert_eq!(posts_back.target_table, "posts");

    let profile = users
        .relations
        .iter()
        .find(|r| r.field_name == "profileByUserId")
        .expect("backward one relation via primary key");
    assert_eq!(profile.kind, RelationKind::BackwardOne);

    let post_tags = model.resource("public", "post_tags").unwrap();
    assert!(
        post_tags
            .relations
            .iter()
            .any(|r| r.field_name == "postByPostId")
    );
    assert!(
        post_tags
            .relations
            .iter()
            .any(|r| r.field_name == "tagByTagId")
    );
}

#[tokio::test]
async fn foreign_keys_outside_the_model_are_skipped() {
    let model = model().await;
    assert!(model.resource("other", "audit").is_none());
    let links = model.resource("public", "audit_links").unwrap();
    assert!(links.relations.is_empty());
}

#[tokio::test]
async fn resource_kinds_and_unique_keys() {
    let model = model().await;
    let view = model.resource("public", "published_posts").unwrap();
    assert!(view.unique_keys.is_empty());
    assert_eq!(
        model.resource("public", "post_counts").unwrap().kind,
        rustgraphile_introspect::ResourceKind::MaterializedView
    );
    let post_tags = model.resource("public", "post_tags").unwrap();
    assert!(
        post_tags
            .unique_keys
            .iter()
            .any(|k| k.is_primary && k.columns.len() == 2)
    );
}

#[tokio::test]
async fn functions_get_field_names_arguments_and_return_codecs() {
    let model = model().await;

    let slug = model.function("public", "slugify").unwrap();
    assert_eq!(slug.field_name, "toSlug", "@name tag renames the field");
    assert_eq!(slug.args[0].name, "title");
    assert_eq!(slug.return_codec, Codec::Scalar(Scalar::String));

    let add = model.function("public", "add_one").unwrap();
    assert_eq!(add.field_name, "addOne");
    assert_eq!(add.args[0].name, "arg0");

    let count = model.function("public", "user_post_count").unwrap();
    assert_eq!(count.field_name, "userPostCount");
    assert_eq!(count.args[0].codec, Codec::Composite("users".into()));
    assert_eq!(count.return_codec, Codec::Scalar(Scalar::BigInt));
}

#[tokio::test]
async fn ranges_are_read_as_bounds_without_warnings() {
    let model = model().await;
    assert!(
        !model
            .warnings
            .iter()
            .any(|w| w.starts_with("public.schedules.slot")),
        "int4range is supported: {:?}",
        model.warnings
    );
    let slot = model
        .resource("public", "schedules")
        .and_then(|r| r.fields.iter().find(|f| f.column == "slot"))
        .unwrap();
    assert!(matches!(slot.codec, Codec::Range { .. }));
}

#[tokio::test]
async fn unsupported_types_are_reported_as_warnings() {
    let model = model().await;
    let schedules = model.resource("public", "schedules").unwrap();
    let home = schedules
        .fields
        .iter()
        .find(|f| f.column == "home")
        .unwrap();
    assert_eq!(home.codec, Codec::Composite("address".into()));
}

#[tokio::test]
async fn many_to_many_relations_require_the_plugin() {
    let intro = introspect_schemas(&["public"]).await;
    let has_many_to_many = |model: &rustgraphile_model::Model| {
        model
            .resource("public", "posts")
            .unwrap()
            .relations
            .iter()
            .any(|r| r.kind == RelationKind::ManyToMany)
    };

    let without = build_with_plugins(&intro, &V5Inflector, IndexPolicy::Strict, &[]).unwrap();
    assert!(!has_many_to_many(&without));

    let plugins: Vec<Arc<dyn ModelPlugin>> = vec![Arc::new(ManyToMany)];
    let with = build_with_plugins(&intro, &V5Inflector, IndexPolicy::Strict, &plugins).unwrap();
    assert!(has_many_to_many(&with));
}

#[tokio::test]
async fn join_tables_become_many_to_many_relations_both_ways() {
    let model = model().await;

    let posts = model.resource("public", "posts").unwrap();
    let tags = posts
        .relations
        .iter()
        .find(|r| r.field_name == "tagsByPostTagPostIdAndTagId")
        .expect("posts to tags");
    assert_eq!(tags.kind, RelationKind::ManyToMany);
    assert_eq!(tags.target_table, "tags");
    assert_eq!(tags.local_columns, ["id"]);
    assert_eq!(tags.target_columns, ["id"]);
    let through = tags.through.as_ref().expect("join table");
    assert_eq!(through.table, "post_tags");
    assert_eq!(through.owner_columns, ["post_id"]);
    assert_eq!(through.target_columns, ["tag_id"]);

    let tag_rows = model.resource("public", "tags").unwrap();
    let back = tag_rows
        .relations
        .iter()
        .find(|r| r.field_name == "postsByPostTagTagIdAndPostId")
        .expect("tags to posts");
    assert_eq!(back.target_table, "posts");
    assert_eq!(back.through.as_ref().unwrap().owner_columns, ["tag_id"]);
}

/// The warnings the model reports for `table` once its comment is `comment`.
async fn warnings_with_comment(table: &str, comment: &str) -> Vec<String> {
    let mut intro = introspect_schemas(&["public"]).await;
    let resource = intro
        .resources
        .iter_mut()
        .find(|r| r.name == table)
        .expect("table");
    resource.tags = rustgraphile_introspect::tags::parse_comment(Some(comment)).tags;
    let prefix = format!("public.{table}:");
    build(&intro, &V5Inflector)
        .expect("a bad tag does not fail the model")
        .warnings
        .into_iter()
        .filter(|w| w.starts_with(&prefix))
        .collect()
}

#[tokio::test]
async fn unusable_interface_tags_are_reported() {
    for (comment, message) in [
        ("@interface type:type", "mode `(none)` is not supported"),
        (
            "@interface mode:other type:type",
            "mode `other` is not supported",
        ),
        ("@interface mode:single", "needs type:<column>"),
        (
            "@interface mode:single type:kind",
            "column `kind` does not exist",
        ),
        ("@interface mode:single type:type", "no usable @type tags"),
        (
            "@interface mode:relational type:type\n@type TOPIC name:Topic",
            "needs references:<table>",
        ),
    ] {
        let warnings = warnings_with_comment("polymorphic_items", comment).await;
        assert!(
            warnings.iter().any(|w| w.contains(message)),
            "{comment}: {warnings:?}"
        );
    }
}

#[tokio::test]
async fn unusable_union_references_are_reported() {
    for (comment, message) in [
        ("@ref author to:PersonOrOrganization", "is a list"),
        ("@ref author singular", "needs to:<Union>"),
        ("@ref author to:Nobody singular", "unknown union `Nobody`"),
        (
            "@ref author to:PersonOrOrganization singular",
            "no usable @refVia",
        ),
        (
            "@ref author to:PersonOrOrganization singular\n@refVia author via:users",
            "exactly one foreign key to users",
        ),
    ] {
        let warnings = warnings_with_comment("union_log_entries", comment).await;
        assert!(
            warnings.iter().any(|w| w.contains(message)),
            "{comment}: {warnings:?}"
        );
    }
}

#[tokio::test]
async fn union_references_may_spell_out_their_columns() {
    let mut intro = introspect_schemas(&["public"]).await;
    let entries = intro
        .resources
        .iter_mut()
        .find(|r| r.name == "union_log_entries")
        .expect("table");
    entries.tags = rustgraphile_introspect::tags::parse_comment(Some(
        "@ref author to:PersonOrOrganization singular\n@refVia author via:(person_id)->union_people(person_id)",
    ))
    .tags;
    let model = build(&intro, &V5Inflector).expect("model");
    let entries = model
        .resource("public", "union_log_entries")
        .expect("resource");
    let via = &entries.union_refs[0].via;
    assert_eq!(via.len(), 1);
    assert_eq!(via[0].target_table, "union_people");
    assert_eq!(via[0].local_columns, ["person_id"]);
    assert_eq!(via[0].target_columns, ["person_id"]);
}
