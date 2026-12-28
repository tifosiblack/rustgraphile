//! Backward paging on root connections: `last` and `before`.

mod common;

use std::sync::Arc;

use async_graphql::Request;
use common::{TestDb, client, introspect_schemas};
use rustgraphile_model::{V5Inflector, build};
use rustgraphile_schema::{Database, SchemaOptions, build_schema};
use serde_json::Value;

async fn run(query: &str) -> Value {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let schema = build_schema(model, &SchemaOptions::default()).expect("schema");
    let db: Arc<dyn Database> = Arc::new(TestDb(client().await));
    let response = schema.execute(Request::new(query).data(db)).await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    response.data.into_json().expect("json")
}

fn row_ids(nodes: &Value) -> Vec<i64> {
    nodes
        .as_array()
        .expect("nodes")
        .iter()
        .map(|n| n["rowId"].as_i64().expect("rowId"))
        .collect()
}

#[tokio::test]
async fn last_keeps_the_end_of_the_rows_and_before_bounds_them() {
    let all = run("{ allUsers { nodes { rowId } edges { cursor } } }").await;
    let ids = row_ids(&all["allUsers"]["nodes"]);
    let cursors: Vec<String> = all["allUsers"]["edges"]
        .as_array()
        .expect("edges")
        .iter()
        .map(|e| e["cursor"].as_str().expect("cursor").to_owned())
        .collect();
    assert!(ids.len() >= 3, "the fixture has at least three users");

    let last = run("{ allUsers(last: 2) { nodes { rowId } } }").await;
    assert_eq!(row_ids(&last["allUsers"]["nodes"]), ids[ids.len() - 2..]);

    let first_then_last = run("{ allUsers(first: 2, last: 1) { nodes { rowId } } }").await;
    assert_eq!(row_ids(&first_then_last["allUsers"]["nodes"]), ids[1..2]);

    // `before` the third row leaves the first two; `last: 5` takes all of them.
    let query = format!(
        r#"{{ allUsers(before: "{}", last: 5) {{ nodes {{ rowId }} pageInfo {{ hasPreviousPage }} }} }}"#,
        cursors[2]
    );
    let before = run(&query).await;
    assert_eq!(row_ids(&before["allUsers"]["nodes"]), ids[..2]);
    assert_eq!(before["allUsers"]["pageInfo"]["hasPreviousPage"], false);

    let none = run("{ allUsers(last: 0) { nodes { rowId } } }").await;
    assert!(row_ids(&none["allUsers"]["nodes"]).is_empty());
}

#[tokio::test]
async fn negative_last_is_rejected() {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let schema = build_schema(model, &SchemaOptions::default()).expect("schema");
    let db: Arc<dyn Database> = Arc::new(TestDb(client().await));
    let response = schema
        .execute(Request::new("{ allUsers(last: -1) { totalCount } }").data(db))
        .await;
    assert_eq!(response.errors.len(), 1, "{:?}", response.errors);
    assert_eq!(response.errors[0].message, "`last` must not be negative");
}

#[tokio::test]
async fn set_returning_connections_page_from_the_end_too() {
    let all = run(r#"{ allUsers(first: 1) { nodes { recentPosts { nodes { rowId } } } } }"#).await;
    let recent = row_ids(&all["allUsers"]["nodes"][0]["recentPosts"]["nodes"]);
    assert!(recent.len() >= 2, "{recent:?}");

    let last =
        run(r#"{ allUsers(first: 1) { nodes { recentPosts(last: 1) { nodes { rowId } } } } }"#)
            .await;
    assert_eq!(
        row_ids(&last["allUsers"]["nodes"][0]["recentPosts"]["nodes"]),
        recent[recent.len() - 1..]
    );

    let before = run(
        r#"{ allUsers(first: 1) { nodes { recentPosts(before: "offset:1", last: 5) { nodes { rowId } } } } }"#,
    )
    .await;
    assert_eq!(
        row_ids(&before["allUsers"]["nodes"][0]["recentPosts"]["nodes"]),
        recent[..1]
    );
}

#[tokio::test]
async fn function_connections_page_from_the_end() {
    let all = run(r#"{ searchPosts(term: "a") { nodes { rowId } } }"#).await;
    let found = row_ids(&all["searchPosts"]["nodes"]);
    assert!(!found.is_empty(), "{found:?}");

    let last = run(r#"{ searchPosts(term: "a", last: 1) { nodes { rowId } } }"#).await;
    assert_eq!(
        row_ids(&last["searchPosts"]["nodes"]),
        found[found.len() - 1..]
    );

    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let schema = build_schema(model, &SchemaOptions::default()).expect("schema");
    let db: Arc<dyn Database> = Arc::new(TestDb(client().await));
    let response = schema
        .execute(Request::new(r#"{ searchPosts(term: "a", last: -1) { totalCount } }"#).data(db))
        .await;
    assert_eq!(response.errors[0].message, "`last` must not be negative");
}

#[tokio::test]
async fn page_info_reads_past_the_page_without_keeping_the_extra_row() {
    let all = run("{ allUsers { nodes { rowId } edges { cursor } } }").await;
    let ids = row_ids(&all["allUsers"]["nodes"]);
    let cursor = |i: usize| all["allUsers"]["edges"][i]["cursor"].clone();
    let n = ids.len();

    let short = run(&format!(
        "{{ allUsers(first: {}) {{ nodes {{ rowId }} pageInfo {{ hasNextPage endCursor }} }} }}",
        n - 1
    ))
    .await;
    assert_eq!(row_ids(&short["allUsers"]["nodes"]), ids[..n - 1]);
    assert_eq!(short["allUsers"]["pageInfo"]["hasNextPage"], true);
    assert_eq!(short["allUsers"]["pageInfo"]["endCursor"], cursor(n - 2));

    let exact = run(&format!(
        "{{ allUsers(first: {n}) {{ nodes {{ rowId }} pageInfo {{ hasNextPage }} }} }}"
    ))
    .await;
    assert_eq!(row_ids(&exact["allUsers"]["nodes"]), ids);
    assert_eq!(exact["allUsers"]["pageInfo"]["hasNextPage"], false);

    // `last` reads the rows in reverse without counting them.
    let last =
        run("{ allUsers(last: 2) { nodes { rowId } pageInfo { hasPreviousPage hasNextPage } } }")
            .await;
    assert_eq!(row_ids(&last["allUsers"]["nodes"]), ids[n - 2..]);
    assert_eq!(last["allUsers"]["pageInfo"]["hasPreviousPage"], true);
    assert_eq!(last["allUsers"]["pageInfo"]["hasNextPage"], false);
    // Its cursors count back from the end, unless the count is selected anyway.
    let from_end = run(
        "{ allUsers(last: 2) { edges { cursor } pageInfo { startCursor endCursor hasPreviousPage } } }",
    )
    .await;
    assert_eq!(from_end["allUsers"]["edges"][0]["cursor"], "offset:-2");
    assert_eq!(from_end["allUsers"]["edges"][1]["cursor"], "offset:-1");
    assert_eq!(from_end["allUsers"]["pageInfo"]["startCursor"], "offset:-2");
    assert_eq!(from_end["allUsers"]["pageInfo"]["endCursor"], "offset:-1");
    assert_eq!(from_end["allUsers"]["pageInfo"]["hasPreviousPage"], true);
    // Those cursors page like the others.
    let after = run(
        r#"{ allUsers(after: "offset:-2", first: 5) { nodes { rowId } pageInfo { hasPreviousPage hasNextPage startCursor } } }"#,
    )
    .await;
    assert_eq!(row_ids(&after["allUsers"]["nodes"]), ids[n - 1..]);
    assert_eq!(after["allUsers"]["pageInfo"]["hasPreviousPage"], true);
    assert_eq!(after["allUsers"]["pageInfo"]["hasNextPage"], false);
    assert_eq!(after["allUsers"]["pageInfo"]["startCursor"], cursor(n - 1));
    let before = run(
        r#"{ allUsers(before: "offset:-2", last: 1) { nodes { rowId } edges { cursor } pageInfo { hasNextPage } } }"#,
    )
    .await;
    assert_eq!(row_ids(&before["allUsers"]["nodes"]), ids[n - 3..n - 2]);
    assert_eq!(before["allUsers"]["edges"][0]["cursor"], cursor(n - 3));
    assert_eq!(before["allUsers"]["pageInfo"]["hasNextPage"], true);
    let past_start = run(r#"{ allUsers(after: "offset:-100") { nodes { rowId } } }"#).await;
    assert_eq!(row_ids(&past_start["allUsers"]["nodes"]), ids);
    let skipped = run(r#"{ allUsers(after: "offset:-3", offset: 1) { nodes { rowId } } }"#).await;
    assert_eq!(row_ids(&skipped["allUsers"]["nodes"]), ids[n - 1..]);
    let counted =
        run("{ allUsers(last: 2) { totalCount edges { cursor } pageInfo { hasPreviousPage } } }")
            .await;
    assert_eq!(counted["allUsers"]["totalCount"], n);
    assert_eq!(counted["allUsers"]["edges"][1]["cursor"], cursor(n - 1));
    assert_eq!(counted["allUsers"]["pageInfo"]["hasPreviousPage"], true);
    let bounded = run(&format!(
        r#"{{ allUsers(before: {}, last: 1) {{ totalCount edges {{ cursor }} pageInfo {{ hasPreviousPage hasNextPage }} }} }}"#,
        cursor(n - 1)
    ))
    .await;
    assert_eq!(bounded["allUsers"]["totalCount"], n);
    assert_eq!(bounded["allUsers"]["edges"][0]["cursor"], cursor(n - 2));
    assert_eq!(bounded["allUsers"]["pageInfo"]["hasPreviousPage"], true);
    assert_eq!(bounded["allUsers"]["pageInfo"]["hasNextPage"], true);
    let everything = run(&format!(
        "{{ allUsers(last: {}) {{ nodes {{ rowId }} pageInfo {{ hasPreviousPage }} }} }}",
        n + 1
    ))
    .await;
    assert_eq!(row_ids(&everything["allUsers"]["nodes"]), ids);
    assert_eq!(everything["allUsers"]["pageInfo"]["hasPreviousPage"], false);

    let descending = run("{ allUsers(last: 2, orderBy: [ROW_ID_DESC]) { nodes { rowId } } }").await;
    let mut reversed = ids.clone();
    reversed.sort_unstable_by(|a, b| b.cmp(a));
    assert_eq!(row_ids(&descending["allUsers"]["nodes"]), reversed[n - 2..]);
}

/// A page read without cursors or page info skips the row numbering, and its size may be written into
/// the statement. Its rows must be those of the numbered page, in the same order.
#[tokio::test]
async fn plain_pages_return_the_rows_of_numbered_pages() {
    for (args, nested) in [
        ("first: 2", "first: 2"),
        ("first: 101", "first: 101"),
        ("first: 0", "first: 0"),
        ("first: 2, offset: 1", "first: 2, offset: 1"),
        (
            "first: 3, orderBy: [USERNAME_DESC]",
            "first: 3, orderBy: [ROW_ID_DESC]",
        ),
        ("offset: 1, orderBy: [USERNAME_ASC]", "offset: 1"),
    ] {
        let query = format!(
            "{{ plain: allUsers({args}) {{
                    nodes {{ rowId username postsByAuthorId({nested}) {{ nodes {{ rowId }} }} }}
                }}
                numbered: allUsers({args}) {{
                    edges {{ cursor node {{ rowId username
                        postsByAuthorId({nested}) {{ edges {{ cursor node {{ rowId }} }} }} }} }}
                }} }}"
        );
        let data = run(&query).await;
        let numbered: Vec<Value> = data["numbered"]["edges"]
            .as_array()
            .expect("edges")
            .iter()
            .map(|edge| {
                let mut node = edge["node"].clone();
                let posts: Vec<Value> = node["postsByAuthorId"]["edges"]
                    .as_array()
                    .expect("edges")
                    .iter()
                    .map(|edge| edge["node"].clone())
                    .collect();
                node["postsByAuthorId"] = serde_json::json!({ "nodes": posts });
                node
            })
            .collect();
        assert_eq!(data["plain"]["nodes"], Value::Array(numbered), "{args}");
    }
}
