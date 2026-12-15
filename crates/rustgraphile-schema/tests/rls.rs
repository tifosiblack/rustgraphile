//! Row-level security on writes. Each test sets the role and JWT claims the way
//! the server does, runs a mutation, and rolls the transaction back.

mod common;

use std::sync::Arc;

use async_graphql::Request;
use async_graphql::dynamic::Schema;
use common::{TestDb, client, introspect_schemas};
use rustgraphile_model::{V5Inflector, build};
use rustgraphile_schema::{Database, SchemaOptions, build_schema};
use serde_json::{Value, json};

struct Session {
    schema: Schema,
    db: Arc<dyn Database>,
}

/// Opens a transaction as `role`, with `jwt.claims.user_id` set to `user_id`.
async fn as_user(role: &str, user_id: i64) -> Session {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let schema = build_schema(model, &SchemaOptions::default()).expect("schema");
    let client = client().await;
    client.batch_execute("BEGIN").await.expect("begin");
    client
        .execute("SELECT set_config('role', $1, true)", &[&role])
        .await
        .expect("set role");
    let user_id = user_id.to_string();
    client
        .execute(
            "SELECT set_config('jwt.claims.user_id', $1, true)",
            &[&user_id],
        )
        .await
        .expect("set claims");
    Session {
        schema,
        db: Arc::new(TestDb(client)),
    }
}

async fn finish(session: &Session) {
    session
        .db
        .client()
        .batch_execute("ROLLBACK")
        .await
        .expect("rollback");
}

async fn execute(session: &Session, query: &str) -> async_graphql::Response {
    session
        .schema
        .execute(Request::new(query).data(session.db.clone()))
        .await
}

#[tokio::test]
async fn users_can_insert_posts_for_themselves() {
    let session = as_user("rustgraphile_user", 2).await;
    let data = execute(
        &session,
        r#"mutation {
            createPost(input: { post: { authorId: 2, headline: "Mine", status: DRAFT } }) {
                post { headline authorId }
            }
        }"#,
    )
    .await;
    assert!(data.errors.is_empty(), "{:?}", data.errors);
    let json: Value = serde_json::to_value(&data.data).unwrap();
    assert_eq!(json["createPost"]["post"]["headline"], "Mine");
    finish(&session).await;
}

#[tokio::test]
async fn inserting_a_post_for_someone_else_violates_the_policy() {
    let session = as_user("rustgraphile_user", 2).await;
    let response = execute(
        &session,
        r#"mutation {
            createPost(input: { post: { authorId: 1, headline: "Forged", status: DRAFT } }) {
                post { headline }
            }
        }"#,
    )
    .await;
    let error = response.errors.first().expect("policy violation");
    let extensions = serde_json::to_value(error.extensions.as_ref().unwrap()).unwrap();
    assert_eq!(extensions["code"], json!("42501"));
    finish(&session).await;
}

#[tokio::test]
async fn users_can_update_their_own_posts() {
    let session = as_user("rustgraphile_user", 2).await;
    let response = execute(
        &session,
        r#"mutation {
            updatePostByRowId(input: { rowId: 3, postPatch: { headline: "Edited" } }) {
                post { headline }
            }
        }"#,
    )
    .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let json: Value = serde_json::to_value(&response.data).unwrap();
    assert_eq!(json["updatePostByRowId"]["post"]["headline"], "Edited");
    finish(&session).await;
}

#[tokio::test]
async fn posts_owned_by_others_are_invisible_to_writes() {
    let session = as_user("rustgraphile_user", 2).await;
    let response = execute(
        &session,
        r#"mutation {
            updatePostByRowId(input: { rowId: 1, postPatch: { headline: "Stolen" } }) {
                post { headline }
            }
        }"#,
    )
    .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let json: Value = serde_json::to_value(&response.data).unwrap();
    assert!(
        json["updatePostByRowId"].is_null(),
        "no row matches under RLS"
    );
    finish(&session).await;
}

#[tokio::test]
async fn the_restrictive_policy_blocks_updates_to_archived_posts() {
    // Post 4 belongs to user 3 and is ARCHIVED; posts_not_archived forbids updating it.
    let session = as_user("rustgraphile_user", 3).await;
    let response = execute(
        &session,
        r#"mutation {
            updatePostByRowId(input: { rowId: 4, postPatch: { headline: "Too late" } }) {
                post { headline }
            }
        }"#,
    )
    .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let json: Value = serde_json::to_value(&response.data).unwrap();
    assert!(json["updatePostByRowId"].is_null());
    finish(&session).await;
}

#[tokio::test]
async fn deletes_are_limited_to_visible_rows() {
    let session = as_user("rustgraphile_user", 1).await;
    let response = execute(
        &session,
        r#"mutation { deletePostByRowId(input: { rowId: 3 }) { deletedPostId post { headline } } }"#,
    )
    .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let json: Value = serde_json::to_value(&response.data).unwrap();
    assert!(
        json["deletePostByRowId"].is_null(),
        "post 3 belongs to user 2"
    );
    finish(&session).await;
}
