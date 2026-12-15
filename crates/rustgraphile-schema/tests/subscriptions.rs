//! The schema itself has no row-change subscriptions: a `Subscription` root appears only when a
//! plugin adds fields. Streaming examples live in `examples/custom-plugin`.

#[allow(dead_code)]
mod common;

use std::sync::Arc;

use async_graphql::Request;
use common::introspect_schemas;
use rustgraphile_model::{V5Inflector, build};
use rustgraphile_schema::{SchemaOptions, build_schema};
use serde_json::json;
use tokio::sync::broadcast;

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
