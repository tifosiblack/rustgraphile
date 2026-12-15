//! `order-by-related` with a depth above 1 sorts by rows reached through more than one relation.

mod common;

use std::sync::Arc;

use async_graphql::Request;
use common::{TestDb, client, introspect_schemas};
use rustgraphile_model::{V5Inflector, build};
use rustgraphile_schema::{Database, SchemaOptions, build_schema};

#[tokio::test]
async fn a_two_hop_related_sort_orders_by_the_rows_it_reaches() {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let options = SchemaOptions {
        order_by_related: true,
        order_by_related_depth: 2,
        ..SchemaOptions::default()
    };
    let schema = build_schema(model, &options).expect("schema");
    let client = client().await;
    let db: Arc<dyn Database> = Arc::new(TestDb(client));

    let response = schema
        .execute(
            Request::new(
                "{ allUsers(orderBy: [POSTS_BY_AUTHOR_ID_THEN_POST_TAGS_BY_POST_ID__COUNT_DESC]) \
                 { nodes { rowId } } }",
            )
            .data(db.clone()),
        )
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = response.data.into_json().expect("json");
    let ids: Vec<i64> = data["allUsers"]["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .map(|n| n["rowId"].as_i64().expect("rowId"))
        .collect();

    let rows = db
        .client()
        .query(
            "SELECT u.id::bigint FROM users u ORDER BY (\
                 SELECT count(*) FROM posts p JOIN post_tags pt ON pt.post_id = p.id \
                 WHERE p.author_id = u.id) DESC, u.id ASC",
            &[],
        )
        .await
        .expect("expected order");
    let expected: Vec<i64> = rows.iter().map(|r| r.get::<_, i64>(0)).collect();
    assert_eq!(ids, expected);
}

#[tokio::test]
async fn the_default_depth_leaves_two_hop_sorts_out() {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let options = SchemaOptions {
        order_by_related: true,
        ..SchemaOptions::default()
    };
    let schema = build_schema(model, &options).expect("schema");
    let db: Arc<dyn Database> = Arc::new(TestDb(client().await));
    let response = schema
        .execute(
            Request::new(
                "{ allUsers(orderBy: [POSTS_BY_AUTHOR_ID_THEN_POST_TAGS_BY_POST_ID__COUNT_DESC]) \
                 { nodes { rowId } } }",
            )
            .data(db),
        )
        .await;
    assert!(!response.errors.is_empty(), "a two-hop sort needs depth 2");
}
