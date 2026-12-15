//! The `reasonable-limits` plugin: root connections cap `first` and default to a page size.

mod common;

use std::sync::Arc;

use async_graphql::Request;
use common::{TestDb, client, introspect_schemas};
use rustgraphile_model::{V5Inflector, build};
use rustgraphile_schema::{Database, SchemaOptions, build_schema};
use serde_json::Value;

async fn run(query: &str) -> async_graphql::Response {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let options = SchemaOptions {
        reasonable_limits: true,
        ..SchemaOptions::default()
    };
    let schema = build_schema(model, &options).expect("schema");
    let client = client().await;
    client.batch_execute("BEGIN").await.expect("begin");
    let db: Arc<dyn Database> = Arc::new(TestDb(client));
    let response = schema.execute(Request::new(query).data(db.clone())).await;
    db.client()
        .batch_execute("ROLLBACK")
        .await
        .expect("rollback");
    response
}

#[tokio::test]
async fn first_above_the_default_maximum_is_rejected() {
    let response = run("{ allUsers(first: 101) { totalCount } }").await;
    assert_eq!(response.errors.len(), 1, "{:?}", response.errors);
    assert_eq!(
        response.errors[0].message,
        "Maximum of 100 first records can be requested per page"
    );
}

#[tokio::test]
async fn null_first_is_rejected() {
    let response = run("{ allUsers(first: null) { totalCount } }").await;
    assert_eq!(response.errors.len(), 1, "{:?}", response.errors);
    assert_eq!(response.errors[0].message, "\"first\" cannot be null");
}

#[tokio::test]
async fn first_within_the_maximum_is_accepted_and_absent_first_uses_the_default_page() {
    let response = run("{ allUsers(first: 2) { nodes { rowId } } }").await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = response.data.into_json().expect("json");
    assert_eq!(
        data["allUsers"]["nodes"].as_array().expect("nodes").len(),
        2
    );

    // The fixture has fewer users than the default page of 10, so every one comes back.
    let response = run("{ allUsers { totalCount nodes { rowId } } }").await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data: Value = response.data.into_json().expect("json");
    let total = data["allUsers"]["totalCount"].as_i64().expect("totalCount");
    assert_eq!(
        data["allUsers"]["nodes"].as_array().expect("nodes").len() as i64,
        total.min(10)
    );
}
