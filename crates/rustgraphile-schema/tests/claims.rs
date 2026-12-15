//! The `me` root field returns the request's JWT claims.

mod common;

use std::sync::Arc;

use async_graphql::Request;
use common::{TestDb, client, introspect_schemas};
use rustgraphile_model::{V5Inflector, build};
use rustgraphile_schema::{Database, SchemaOptions, build_schema};
use serde_json::json;

#[tokio::test]
async fn me_returns_the_claims_of_the_transaction() {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let schema = build_schema(model, &SchemaOptions::default()).expect("schema");
    let client = client().await;
    client.batch_execute("BEGIN").await.expect("begin");
    client
        .execute(
            "SELECT set_config('jwt.claims', $1, true)",
            &[&r#"{"role":"rustgraphile_anon","sub":"7"}"#],
        )
        .await
        .expect("claims");
    let db: Arc<dyn Database> = Arc::new(TestDb(client));

    let response = schema
        .execute(Request::new("{ me }").data(db.clone()))
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = response.data.into_json().expect("json");
    assert_eq!(
        data["me"],
        json!({ "role": "rustgraphile_anon", "sub": "7" })
    );

    db.client()
        .batch_execute("ROLLBACK")
        .await
        .expect("rollback");
}
