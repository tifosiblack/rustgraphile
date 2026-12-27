//! The schema itself has no row-change subscriptions: a `Subscription` root appears only when a
//! plugin adds fields. Streaming examples live in `examples/custom-plugin`.

#[allow(dead_code)]
mod common;

use std::sync::Arc;

use async_graphql::Request;
use common::{TestDb, client, introspect_schemas};
use rustgraphile_model::{V5Inflector, build};
use rustgraphile_schema::{
    Database, RowChange, SchemaOptions, build_schema, change_is_visible, deletion_is_visible,
};
use serde_json::json;
use tokio::sync::broadcast;

#[tokio::test]
async fn change_is_visible_applies_row_level_security_to_the_session() {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let client = client().await;
    client.batch_execute("BEGIN").await.expect("begin");
    let db = TestDb(client);
    let change = |operation: &str, id: i64| RowChange {
        table: "public.posts".to_owned(),
        operation: operation.to_owned(),
        primary_key: json!({ "id": id }),
    };
    // Post 2 is a draft. The database owner sees it, and the anonymous role does not.
    assert!(
        change_is_visible(&db, &model, &change("UPDATE", 2))
            .await
            .expect("check")
    );
    db.client()
        .batch_execute("SELECT set_config('role', 'rustgraphile_anon', true)")
        .await
        .expect("role");
    assert!(
        change_is_visible(&db, &model, &change("UPDATE", 1))
            .await
            .expect("check")
    );
    assert!(
        !change_is_visible(&db, &model, &change("UPDATE", 2))
            .await
            .expect("check")
    );
    assert!(
        !change_is_visible(&db, &model, &change("UPDATE", 999_999))
            .await
            .expect("check")
    );
    assert!(
        !change_is_visible(&db, &model, &change("DELETE", 1))
            .await
            .expect("check")
    );
    db.client()
        .batch_execute("ROLLBACK")
        .await
        .expect("rollback");
}

#[tokio::test]
async fn deletions_are_visible_only_without_row_level_security() {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let db = TestDb(client().await);
    let visible = async |table: &str| {
        let change = RowChange {
            table: format!("public.{table}"),
            operation: "DELETE".to_owned(),
            primary_key: json!({ "id": 1 }),
        };
        deletion_is_visible(&db, &model, &change)
            .await
            .expect("check")
    };
    // The owner of the table bypasses its policies.
    assert!(visible("posts").await);
    db.client()
        .batch_execute("BEGIN; SELECT set_config('role', 'rustgraphile_anon', true)")
        .await
        .expect("role");
    assert!(!visible("posts").await);
    assert!(visible("tags").await);
    db.client()
        .batch_execute(
            "RESET ROLE; REVOKE SELECT ON tags FROM rustgraphile_anon; \
             SELECT set_config('role', 'rustgraphile_anon', true)",
        )
        .await
        .expect("revoke");
    assert!(!visible("tags").await);
    db.client()
        .batch_execute("ROLLBACK")
        .await
        .expect("rollback");
}

#[tokio::test]
async fn a_channel_without_a_plugin_adds_no_subscription_root() {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let (events, _) = broadcast::channel(16);
    let options = SchemaOptions {
        subscriptions: Some(events),
        ..SchemaOptions::default()
    };
    let schema = build_schema(model, &options).expect("schema");
    assert!(!schema.sdl().contains("type Subscription"));
    assert!(!schema.sdl().contains("Changed"));
}

#[tokio::test]
async fn subscriptions_are_absent_unless_configured() {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let schema = build_schema(model, &SchemaOptions::default()).expect("schema");
    assert!(!schema.sdl().contains("type Subscription"));
}

#[tokio::test]
async fn queries_without_a_database_in_context_fail_before_any_sql() {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let (events, _) = broadcast::channel(16);
    let options = SchemaOptions {
        subscriptions: Some(events),
        ..SchemaOptions::default()
    };
    let schema = build_schema(model, &options).expect("schema");
    let response = schema
        .execute(Request::new("{ allUsers { totalCount } }"))
        .await;
    assert!(!response.errors.is_empty());
    assert_eq!(
        serde_json::to_value(&response.data).expect("json")["allUsers"],
        json!(null)
    );
}
