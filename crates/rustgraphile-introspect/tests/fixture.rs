//! Introspects the Phase 0 fixture database. Requires `DATABASE_URL`
//! (see docker-compose.yml) with `fixtures/schema.sql` loaded.

use rustgraphile_introspect::{
    Constraint, Introspection, PolicyCommand, ResourceKind, TypeKind, Volatility,
};

mod common;
use common::introspect_schemas;

async fn fixture() -> Introspection {
    introspect_schemas(&["public"]).await
}

#[tokio::test]
async fn resources_have_kinds_columns_and_comments() {
    let intro = fixture().await;

    let users = intro.resource("public", "users").expect("users table");
    assert_eq!(users.kind, ResourceKind::Table);
    assert_eq!(users.description.as_deref(), Some("Application users."));
    assert!(users.attribute("username").unwrap().not_null);
    assert_eq!(users.attribute("tags").unwrap().type_name, "text[]");
    assert_eq!(users.attribute("email").unwrap().type_name, "email_address");
    assert_eq!(
        users.attribute("email").unwrap().tags.get("behavior"),
        Some(&["-update".to_owned()][..])
    );
    assert!(users.attribute("id").unwrap().has_default);

    let posts = intro.resource("public", "posts").expect("posts table");
    assert_eq!(
        posts.attribute("title").unwrap().tags.get("name"),
        Some(&["headline".to_owned()][..])
    );

    let view = intro
        .resource("public", "published_posts")
        .expect("view is introspected");
    assert_eq!(view.kind, ResourceKind::View);
}

#[tokio::test]
async fn constraints_cover_pk_unique_and_foreign_keys() {
    let intro = fixture().await;

    let post_tags = intro.resource("public", "post_tags").unwrap();
    assert!(post_tags.constraints.contains(&Constraint::PrimaryKey {
        name: "post_tags_pkey".into(),
        columns: vec!["post_id".into(), "tag_id".into()],
    }));

    let posts = intro.resource("public", "posts").unwrap();
    assert!(posts.constraints.contains(&Constraint::ForeignKey {
        name: "posts_author_id_fkey".into(),
        columns: vec!["author_id".into()],
        ref_schema: "public".into(),
        ref_table: "users".into(),
        ref_columns: vec!["id".into()],
        tags: rustgraphile_introspect::tags::SmartTags::default(),
    }));

    let users = intro.resource("public", "users").unwrap();
    assert!(
        users
            .constraints
            .iter()
            .any(|c| matches!(c, Constraint::Unique { columns, .. } if columns == &["username"]))
    );
}

#[tokio::test]
async fn policies_are_introspected() {
    let intro = fixture().await;
    let posts = intro.resource("public", "posts").unwrap();
    let policy = posts
        .policies
        .iter()
        .find(|p| p.name == "posts_own")
        .expect("posts_own policy");
    assert_eq!(policy.command, PolicyCommand::All);
    assert!(policy.permissive);
    assert!(
        policy
            .using
            .as_deref()
            .unwrap()
            .contains("jwt.claims.user_id")
    );
    assert!(policy.with_check.is_some());
}

#[tokio::test]
async fn types_functions_and_enums_are_resolved() {
    let intro = fixture().await;

    let status_type = intro
        .resource("public", "posts")
        .unwrap()
        .attribute("status")
        .unwrap()
        .type_oid;
    match &intro.pg_type(status_type).expect("enum type").kind {
        TypeKind::Enum { labels } => {
            assert_eq!(labels, &["DRAFT", "PUBLISHED", "ARCHIVED"]);
        }
        other => panic!("expected enum, got {other:?}"),
    }

    let count = intro
        .function("public", "user_post_count")
        .expect("computed column fn");
    assert_eq!(count.volatility, Volatility::Stable);
    assert!(!count.returns_set);
    assert_eq!(count.args.len(), 1);
    assert_eq!(count.args[0].name.as_deref(), Some("u"));

    let search = intro
        .function("public", "search_posts")
        .expect("set-returning fn");
    assert!(search.returns_set);
}

#[tokio::test]
async fn indexes_list_plain_key_columns_in_order() {
    let intro = fixture().await;
    let keys = |table: &str| -> Vec<Vec<String>> {
        intro
            .resource("public", table)
            .unwrap()
            .indexes
            .iter()
            .map(|i| i.columns.clone())
            .collect()
    };
    assert!(keys("profiles").contains(&vec!["user_id".to_string()]));
    assert!(keys("post_tags").contains(&vec!["post_id".to_string(), "tag_id".to_string()]));
    assert!(keys("posts").contains(&vec!["author_id".to_string()]));
}

#[tokio::test]
async fn sslmode_prefer_falls_back_to_plain_and_require_is_refused_without_tls() {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let separator = if url.contains('?') { "&" } else { "?" };
    rustgraphile_introspect::connect(&format!("{url}{separator}sslmode=prefer"))
        .await
        .expect("the default-style prefer connects to a server without TLS");
    let refused =
        rustgraphile_introspect::connect(&format!("{url}{separator}sslmode=require")).await;
    assert!(
        refused.is_err(),
        "require must fail against a server without TLS"
    );
}
