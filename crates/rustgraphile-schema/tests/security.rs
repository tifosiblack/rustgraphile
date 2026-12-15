//! Hostile input and limits: values are stored as data, malformed cursors and
//! node IDs are rejected, and query cost is capped.

mod common;

use std::sync::Arc;

use async_graphql::Request;
use common::{TestDb, client, introspect_schemas};
use rustgraphile_model::{V5Inflector, build};
use rustgraphile_schema::{Database, SchemaOptions, build_schema};
use serde_json::Value;

async fn schema_with(options: SchemaOptions) -> async_graphql::dynamic::Schema {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    build_schema(model, &options).expect("schema")
}

#[tokio::test]
async fn quotes_in_values_are_stored_as_data() {
    let schema = schema_with(SchemaOptions::default()).await;
    let db: Arc<dyn Database> = Arc::new(TestDb(client().await));
    db.client().batch_execute("BEGIN").await.unwrap();

    let hostile = "x'); DROP TABLE users; --";
    let mutation = format!(
        r#"mutation {{ createUser(input: {{ user: {{ username: "{}", email: "h@example.com" }} }}) {{ user {{ username }} }} }}"#,
        hostile.replace('\\', "\\\\").replace('"', "\\\"")
    );
    let response = schema
        .execute(Request::new(mutation).data(db.clone()))
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let json: Value = serde_json::to_value(&response.data).unwrap();
    assert_eq!(json["createUser"]["user"]["username"], hostile);

    let count: i64 = db
        .client()
        .query_one("SELECT count(*) FROM users", &[])
        .await
        .expect("users table still exists")
        .get(0);
    assert_eq!(count, 4);
    db.client().batch_execute("ROLLBACK").await.unwrap();
}

#[tokio::test]
async fn malformed_cursors_are_rejected() {
    let schema = schema_with(SchemaOptions::default()).await;
    let db: Arc<dyn Database> = Arc::new(TestDb(client().await));
    let response = schema
        .execute(
            Request::new(r#"{ allUsers(first: 1, after: "offset:0' OR '1'='1") { totalCount } }"#)
                .data(db),
        )
        .await;
    assert!(!response.errors.is_empty());
    assert_eq!(response.errors[0].message, "invalid cursor");
}

#[tokio::test]
async fn node_ids_are_decoded_strictly() {
    let schema = schema_with(SchemaOptions::default()).await;
    let db: Arc<dyn Database> = Arc::new(TestDb(client().await));
    let response = schema
        .execute(
            Request::new(r#"{ node(id: "') OR 1=1 --") { ... on User { username } } }"#).data(db),
        )
        .await;
    assert!(!response.errors.is_empty());
}

#[tokio::test]
async fn queries_above_the_complexity_limit_are_rejected() {
    let schema = schema_with(SchemaOptions {
        max_complexity: Some(3),
        ..SchemaOptions::default()
    })
    .await;
    let db: Arc<dyn Database> = Arc::new(TestDb(client().await));
    let response = schema
        .execute(
            Request::new(
                "{ allUsers { nodes { username postsByAuthorId { nodes { headline } } } } }",
            )
            .data(db),
        )
        .await;
    assert!(
        response
            .errors
            .iter()
            .any(|e| e.message.contains("too complex")),
        "{:?}",
        response.errors
    );
}

/// Strings that try to break out of a literal or inject SQL. They reach the database only as bound
/// parameters, so each one either matches no row or fails as data, and the table stays intact.
const HOSTILE: &[&str] = &[
    "' OR '1'='1",
    "x'); DROP TABLE tags; --",
    "\"; DELETE FROM tags; --",
    "\\' OR 1=1 --",
    "$1 OR 1=1",
    "$$ ; SELECT pg_sleep(0) $$",
    "E'\\x41'",
    "a\0b",
];

#[tokio::test]
async fn hostile_strings_in_variables_are_bound_as_data() {
    let schema = schema_with(SchemaOptions::default()).await;
    let db: Arc<dyn Database> = Arc::new(TestDb(client().await));
    let count = |db: Arc<dyn Database>| async move {
        let row = db
            .client()
            .query_one("SELECT count(*) FROM tags", &[])
            .await
            .expect("tags table still exists");
        row.get::<_, i64>(0)
    };
    let before = count(db.clone()).await;

    for hostile in HOSTILE {
        let request = Request::new("query ($name: String!) { tagByName(name: $name) { name } }")
            .variables(async_graphql::Variables::from_json(
                serde_json::json!({ "name": hostile }),
            ))
            .data(db.clone());
        let response = schema.execute(request).await;
        if response.errors.is_empty() {
            let json: Value = serde_json::to_value(&response.data).unwrap();
            assert!(
                json["tagByName"].is_null(),
                "{hostile:?} matched a tag: {json}"
            );
        }
    }
    assert_eq!(count(db).await, before);
}
