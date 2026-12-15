//! Coverage for resource kinds, type kinds, attribute flags, functions,
//! policies, FK resolution, schema filtering and connection errors.

mod common;

use common::introspect_schemas;
use rustgraphile_introspect::{
    Constraint, IntrospectError, PolicyCommand, ResourceKind, TypeKind, Volatility, connect,
};

#[tokio::test]
async fn resource_kinds_cover_materialized_partitioned_and_foreign() {
    let intro = introspect_schemas(&["public"]).await;

    let kind = |name: &str| intro.resource("public", name).unwrap().kind;
    assert_eq!(kind("post_counts"), ResourceKind::MaterializedView);
    assert_eq!(kind("events"), ResourceKind::PartitionedTable);
    assert_eq!(kind("csv_import"), ResourceKind::ForeignTable);
}

#[tokio::test]
async fn type_kinds_cover_domain_array_composite_and_range() {
    let intro = introspect_schemas(&["public"]).await;
    let users = intro.resource("public", "users").unwrap();
    let schedules = intro.resource("public", "schedules").unwrap();

    let email_oid = users.attribute("email").unwrap().type_oid;
    match &intro.pg_type(email_oid).unwrap().kind {
        TypeKind::Domain { base } => assert_eq!(intro.pg_type(*base).unwrap().name, "text"),
        other => panic!("expected domain, got {other:?}"),
    }

    let tags_oid = users.attribute("tags").unwrap().type_oid;
    match &intro.pg_type(tags_oid).unwrap().kind {
        TypeKind::Array { element } => assert_eq!(intro.pg_type(*element).unwrap().name, "text"),
        other => panic!("expected array, got {other:?}"),
    }

    let slot_oid = schedules.attribute("slot").unwrap().type_oid;
    let int4 = intro.pg_type(slot_oid).unwrap();
    let TypeKind::Range { subtype } = int4.kind else {
        panic!("expected range, got {:?}", int4.kind);
    };
    assert_eq!(intro.pg_type(subtype).unwrap().name, "int4");

    let home_oid = schedules.attribute("home").unwrap().type_oid;
    let TypeKind::Composite { attributes } = &intro.pg_type(home_oid).unwrap().kind else {
        panic!("expected a composite type");
    };
    let names: Vec<&str> = attributes.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["street", "zip"]);
}

#[tokio::test]
async fn attribute_flags_and_descriptions() {
    let intro = introspect_schemas(&["public"]).await;
    let schedules = intro.resource("public", "schedules").unwrap();

    let id = schedules.attribute("id").unwrap();
    assert!(id.is_identity);
    // GENERATED ALWAYS identity columns cannot be written, so they count as generated.
    assert!(id.is_generated);

    // A stored generated column is not flagged: PostGraphile offers it in inputs too.
    let doubled = schedules.attribute("doubled").unwrap();
    assert!(!doubled.is_generated);
    assert!(!doubled.is_identity);

    let base = schedules.attribute("base").unwrap();
    assert!(!base.is_generated && !base.is_identity);
    assert!(base.description.is_none());

    let users = intro.resource("public", "users").unwrap();
    assert!(users.attribute("username").unwrap().description.is_none());
    assert!(users.attribute("created_at").unwrap().not_null);
}

#[tokio::test]
async fn foreign_keys_resolve_targets_outside_the_filter() {
    let intro = introspect_schemas(&["public"]).await;
    let links = intro.resource("public", "audit_links").unwrap();
    assert!(links.constraints.contains(&Constraint::ForeignKey {
        name: "audit_links_audit_id_fkey".into(),
        columns: vec!["audit_id".into()],
        ref_schema: "other".into(),
        ref_table: "audit".into(),
        ref_columns: vec!["id".into()],
        tags: rustgraphile_introspect::tags::SmartTags::default(),
    }));
}

#[tokio::test]
async fn schema_filter_limits_resources_and_functions() {
    let other = introspect_schemas(&["other"]).await;
    assert!(other.resource("other", "audit").is_some());
    assert!(other.resource("public", "users").is_none());
    assert!(other.functions.is_empty());

    let none = introspect_schemas(&[]).await;
    assert!(none.resources.is_empty());
    assert!(none.functions.is_empty());
}

#[tokio::test]
async fn functions_cover_volatility_names_comments_and_exclusions() {
    let intro = introspect_schemas(&["public"]).await;

    let slug = intro.function("public", "slugify").expect("slugify");
    assert_eq!(slug.volatility, Volatility::Immutable);
    assert_eq!(slug.args[0].name.as_deref(), Some("title"));
    assert_eq!(slug.description.as_deref(), Some("Makes a URL slug."));
    assert_eq!(slug.tags.get("name"), Some(&["toSlug".to_owned()][..]));

    let add = intro.function("public", "add_one").expect("add_one");
    assert_eq!(add.args.len(), 1);
    assert!(add.args[0].name.is_none());

    let bump = intro.function("public", "bump_user").expect("bump_user");
    assert_eq!(bump.volatility, Volatility::Volatile);
    assert!(!bump.returns_set);

    let stats = intro.function("public", "user_stats").expect("user_stats");
    assert!(stats.args.is_empty(), "OUT parameters are not arguments");
    assert!(
        intro.function("public", "posts_touch").is_none(),
        "trigger functions are excluded"
    );
}

#[tokio::test]
async fn policies_cover_commands_and_restrictive_flag() {
    let intro = introspect_schemas(&["public"]).await;
    let posts = intro.resource("public", "posts").unwrap();

    let read = posts
        .policies
        .iter()
        .find(|p| p.name == "posts_public_read")
        .expect("read policy");
    assert_eq!(read.command, PolicyCommand::Select);
    assert!(read.permissive);
    assert!(read.using.as_deref().unwrap().contains("PUBLISHED"));
    assert!(read.with_check.is_none());
    assert_eq!(read.roles.len(), 1);
    assert_ne!(read.roles[0], 0, "targeted at a named role, not PUBLIC");

    let restrictive = posts
        .policies
        .iter()
        .find(|p| p.name == "posts_not_archived")
        .expect("restrictive policy");
    assert_eq!(restrictive.command, PolicyCommand::Update);
    assert!(!restrictive.permissive);
}

#[tokio::test]
async fn unreachable_database_returns_db_error() {
    let err = connect("postgres://postgres@127.0.0.1:1/none")
        .await
        .expect_err("connection must fail");
    assert!(matches!(err, IntrospectError::Db(_)));
}
