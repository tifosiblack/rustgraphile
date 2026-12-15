//! Root reads of one request run in one statement, with the same results as separate statements.

mod common;

use std::sync::Arc;

use async_graphql::Request;
use common::{TestDb, client, introspect_schemas};
use rustgraphile_model::{V5Inflector, build};
use rustgraphile_schema::{Database, QueryBatch, SchemaOptions, build_schema};

const QUERY: &str = r#"{
    users: allUsers(first: 2) { nodes { rowId username } }
    posts: allPosts(first: 2) { totalCount }
    again: allUsers { totalCount }
}"#;

#[tokio::test]
async fn batched_root_reads_return_what_separate_reads_return() {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let schema = build_schema(model, &SchemaOptions::default()).expect("schema");
    let db: Arc<dyn Database> = Arc::new(TestDb(client().await));

    let separate = schema.execute(Request::new(QUERY).data(db.clone())).await;
    let batched = schema
        .execute(Request::new(QUERY).data(db.clone()).data(QueryBatch::new()))
        .await;
    assert!(separate.errors.is_empty(), "{:?}", separate.errors);
    assert!(batched.errors.is_empty(), "{:?}", batched.errors);
    assert_eq!(
        batched.data.into_json().expect("json"),
        separate.data.into_json().expect("json")
    );
}
