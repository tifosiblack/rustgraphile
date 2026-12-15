//! SQL functions as fields: stable/immutable functions are queries, volatile ones are mutations,
//! `<table>_<field>(row)` functions are computed fields, and views are read-only.

#[allow(dead_code)]
mod common;

use std::sync::Arc;

use async_graphql::Request;
use async_graphql::dynamic::Schema;
use common::{TestDb, client, introspect_schemas};
use rustgraphile_model::{V5Inflector, build};
use rustgraphile_schema::{Database, SchemaOptions, build_schema};
use serde_json::{Value, json};

async fn schema_and_db() -> (Schema, Arc<dyn Database>) {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let schema = build_schema(model, &SchemaOptions::default()).expect("schema");
    (schema, Arc::new(TestDb(client().await)))
}

async fn run(schema: &Schema, db: &Arc<dyn Database>, query: &str) -> Value {
    let response = schema.execute(Request::new(query).data(db.clone())).await;
    assert!(response.errors.is_empty(), "errors: {:?}", response.errors);
    serde_json::to_value(&response.data).expect("json")
}

#[tokio::test]
async fn omitted_arguments_keep_their_sql_default() {
    let (schema, db) = schema_and_db().await;
    assert_eq!(
        run(&schema, &db, "{ greeting }").await,
        json!({ "greeting": "hello world" })
    );
    assert_eq!(
        run(&schema, &db, r#"{ greeting(name: "ada") }"#).await,
        json!({ "greeting": "hello ada" })
    );
}

#[tokio::test]
async fn set_returning_computed_fields_are_connections() {
    let (schema, db) = schema_and_db().await;
    let data = run(
        &schema,
        &db,
        "{ allUsers { nodes { username recentPosts { totalCount nodes { headline } } } } }",
    )
    .await;
    let ada = data["allUsers"]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["username"] == "ada")
        .unwrap();
    assert_eq!(ada["recentPosts"]["totalCount"], 2);
}

#[tokio::test]
async fn stable_and_immutable_functions_are_query_fields() {
    let (schema, db) = schema_and_db().await;
    let sdl = schema.sdl();
    assert!(common::compact(&sdl).contains("toSlug(title: String): String"));
    assert!(sdl.contains("term: String,"));
    assert!(sdl.contains("first: Int,"));
    assert!(sdl.contains("after: Cursor,"));
    assert!(sdl.contains("): PostConnection"));
    assert!(
        !sdl.contains("type Query {\n\tbumpUser"),
        "volatile functions are not queries"
    );

    assert_eq!(
        run(&schema, &db, r#"{ toSlug(title: "Hello World") }"#).await,
        json!({ "toSlug": "hello-world" })
    );
    assert_eq!(
        run(
            &schema,
            &db,
            r#"{ searchPosts(term: "git") { totalCount nodes { headline } } }"#
        )
        .await,
        json!({ "searchPosts": { "totalCount": 1, "nodes": [{ "headline": "Hello Git" }] } })
    );
    assert_eq!(
        run(&schema, &db, "{ addOne(arg0: 41) }").await,
        json!({ "addOne": 42 })
    );
}

#[tokio::test]
async fn table_prefixed_functions_are_computed_fields() {
    let (schema, db) = schema_and_db().await;
    // As in PostGraphile, the prefix is kept for a function on a table named in the singular.
    assert!(schema.sdl().contains("userPostCount: BigInt"));
    let data = run(
        &schema,
        &db,
        r#"{ allUsers(first: 1, filter: { username: { equalTo: "ada" } }) { nodes { username userPostCount } } }"#,
    )
    .await;
    assert_eq!(
        data["allUsers"]["nodes"],
        json!([{ "username": "ada", "userPostCount": "2" }])
    );
}

#[tokio::test]
async fn volatile_functions_are_mutations() {
    let (schema, db) = schema_and_db().await;
    let sdl = common::compact(&schema.sdl());
    assert!(sdl.contains("bumpUser(input: BumpUserInput!): BumpUserPayload"));
    // A void function has no `result` in its payload.
    assert_eq!(
        run(
            &schema,
            &db,
            "mutation { bumpUser(input: { uid: 2 }) { clientMutationId } }"
        )
        .await,
        json!({ "bumpUser": { "clientMutationId": null } })
    );
}

#[tokio::test]
async fn views_follow_their_updatability_and_trigger_functions_are_absent() {
    let (schema, _) = schema_and_db().await;
    let sdl = schema.sdl();
    assert!(sdl.contains("type PublishedPost"));
    // An auto-updatable view takes inserts. Updates and deletes need a unique key, which a view lacks.
    assert!(sdl.contains("createPublishedPost"));
    assert!(!sdl.contains("updatePublishedPost") && !sdl.contains("deletePublishedPost"));
    // A materialized view is not updatable.
    assert!(sdl.contains("type PostCount") && !sdl.contains("createPostCount"));
    assert!(!sdl.contains("postsTouch"));
}

#[tokio::test]
async fn plural_table_prefixed_function_is_a_computed_field() {
    let (schema, db) = schema_and_db().await;
    assert!(schema.sdl().contains("displayName: String"));
    let data = run(
        &schema,
        &db,
        r#"{ allUsers(first: 1, filter: { username: { equalTo: "ada" } }) { nodes { displayName } } }"#,
    )
    .await;
    assert_eq!(
        data["allUsers"]["nodes"],
        json!([{ "displayName": "@ada" }])
    );
}

#[tokio::test]
async fn row_returning_query_function_returns_an_object() {
    let (schema, db) = schema_and_db().await;
    assert!(schema.sdl().contains("latestPost(author: Int): Post"));
    let data = run(&schema, &db, "{ latestPost(author: 1) { headline } }").await;
    assert_eq!(
        data,
        json!({ "latestPost": { "headline": "Draft thoughts" } })
    );
}

#[tokio::test]
async fn row_returning_mutation_function_returns_the_row() {
    let (schema, db) = schema_and_db().await;
    let sdl = common::compact(&schema.sdl());
    assert!(sdl.contains("publishPost(input: PublishPostInput!): PublishPostPayload"));
    let data = run(
        &schema,
        &db,
        r#"mutation { publishPost(input: { pid: 1, clientMutationId: "m1" }) { clientMutationId result { headline status } } }"#,
    )
    .await;
    assert_eq!(
        data,
        json!({ "publishPost": { "clientMutationId": "m1", "result": { "headline": "Analytical engines", "status": "PUBLISHED" } } })
    );
}

#[tokio::test]
async fn view_is_queryable_with_its_computed_columns() {
    let (schema, db) = schema_and_db().await;
    let data = run(
        &schema,
        &db,
        "{ allUserSummaries(first: 5) { nodes { username postTotal } } }",
    )
    .await;
    // The view has no primary key, so its row order is not guaranteed; compare sorted.
    let mut rows = data["allUserSummaries"]["nodes"]
        .as_array()
        .expect("rows")
        .clone();
    rows.sort_by(|a, b| a["username"].as_str().cmp(&b["username"].as_str()));
    assert_eq!(
        rows,
        vec![
            json!({ "username": "ada", "postTotal": "2" }),
            json!({ "username": "grace", "postTotal": "1" }),
            json!({ "username": "linus", "postTotal": "1" }),
        ]
    );
}

#[tokio::test]
async fn set_returning_computed_fields_keep_the_function_order() {
    let (schema, db) = schema_and_db().await;
    let data = run(
        &schema,
        &db,
        r#"{ allUsers(orderBy: [ROW_ID_ASC]) { nodes { rowId recentPosts { nodes { rowId } } } } }"#,
    )
    .await;
    let ada = &data["allUsers"]["nodes"][0];
    assert_eq!(ada["rowId"], 1);
    // `users_recent_posts` orders by `id DESC`.
    assert_eq!(
        ada["recentPosts"]["nodes"],
        json!([{ "rowId": 2 }, { "rowId": 1 }])
    );
}

#[tokio::test]
async fn relation_connections_page_each_parent_row() {
    let (schema, db) = schema_and_db().await;
    let data = run(
        &schema,
        &db,
        r#"{ allUsers(orderBy: [ROW_ID_ASC]) { nodes { rowId postsByAuthorId(first: 1, offset: 1, orderBy: [ROW_ID_DESC]) { totalCount nodes { rowId } } } } }"#,
    )
    .await;
    let nodes = &data["allUsers"]["nodes"];
    // Ada has posts 1 and 2; the second of them in descending order is post 1.
    assert_eq!(nodes[0]["postsByAuthorId"]["totalCount"], 2);
    assert_eq!(
        nodes[0]["postsByAuthorId"]["nodes"],
        json!([{ "rowId": 1 }])
    );
    // Linus has one post, so an offset of 1 leaves nothing.
    assert_eq!(nodes[1]["postsByAuthorId"]["nodes"], json!([]));
}

#[tokio::test]
async fn node_ids_name_the_type_as_postgraphile_does() {
    let (schema, db) = schema_and_db().await;
    let data = run(
        &schema,
        &db,
        "{ allUsers(first: 1, orderBy: [ROW_ID_ASC]) { nodes { id } } }",
    )
    .await;
    let id = data["allUsers"]["nodes"][0]["id"].as_str().unwrap();
    assert_eq!(id, "WyJVc2VyIiwxXQ==");
}

#[tokio::test]
async fn totals_count_every_row_even_on_an_empty_page() {
    let (schema, db) = schema_and_db().await;
    let total = run(&schema, &db, "{ allUsers { totalCount } }").await["allUsers"]["totalCount"]
        .as_i64()
        .unwrap();
    let data = run(
        &schema,
        &db,
        "{ allUsers(first: 1) { totalCount pageInfo { hasNextPage } nodes { rowId } } \
          past: allUsers(offset: 1000) { totalCount pageInfo { hasNextPage } nodes { rowId } } }",
    )
    .await;
    assert_eq!(data["allUsers"]["totalCount"], total);
    assert_eq!(data["allUsers"]["pageInfo"]["hasNextPage"], true);
    assert_eq!(data["past"]["totalCount"], total);
    assert_eq!(data["past"]["pageInfo"]["hasNextPage"], false);
    assert_eq!(data["past"]["nodes"], json!([]));
}

#[tokio::test]
async fn aggregates_cover_every_row_and_need_the_switch() {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let options = SchemaOptions {
        aggregates: true,
        order_by_related: false,
        order_by_related_column_aggregates: false,
        order_by_related_depth: 1,
        reasonable_limits: false,
        rate_limits: None,
        ..SchemaOptions::default()
    };
    let schema = build_schema(model, &options).expect("schema");
    let db: Arc<dyn Database> = Arc::new(TestDb(client().await));
    // The page holds one row, but the aggregates still see all of them.
    let data = run(
        &schema,
        &db,
        "{ allUsers(first: 1) { nodes { rowId } aggregates { keys distinctCount { rowId } sum { rowId } average { rowId } min { rowId } max { rowId } } } }",
    )
    .await;
    // As in `@graphile/pg-aggregates`, `bigint` and `numeric` results are strings.
    let aggregates = &data["allUsers"]["aggregates"];
    assert_eq!(aggregates["keys"], Value::Null);
    assert_eq!(aggregates["distinctCount"]["rowId"], "3");
    assert_eq!(aggregates["sum"]["rowId"], "6");
    assert_eq!(aggregates["average"]["rowId"], "2.0000000000000000");
    assert_eq!(aggregates["min"]["rowId"], 1);
    assert_eq!(aggregates["max"]["rowId"], 3);

    let (plain, plain_db) = schema_and_db().await;
    assert!(!plain.sdl().contains("aggregates"));
    let response = plain
        .execute(
            Request::new("{ allUsers { aggregates { distinctCount { rowId } } } }")
                .data(plain_db.clone()),
        )
        .await;
    assert!(!response.errors.is_empty());
}

#[tokio::test]
async fn order_by_related_count_needs_the_switch() {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let options = SchemaOptions {
        order_by_related: true,
        ..SchemaOptions::default()
    };
    let schema = build_schema(model, &options).expect("schema");
    let db: Arc<dyn Database> = Arc::new(TestDb(client().await));
    let row_ids = |data: &serde_json::Value| -> Vec<i64> {
        data["allUsers"]["nodes"]
            .as_array()
            .expect("nodes")
            .iter()
            .map(|n| n["rowId"].as_i64().expect("rowId"))
            .collect()
    };
    let desc = run(
        &schema,
        &db,
        "{ allUsers(orderBy: [POSTS_BY_AUTHOR_ID__COUNT_DESC]) { nodes { rowId } } }",
    )
    .await;
    assert_eq!(row_ids(&desc), vec![1, 2, 3]);
    let asc = run(
        &schema,
        &db,
        "{ allUsers(orderBy: [POSTS_BY_AUTHOR_ID__COUNT_ASC]) { nodes { rowId } } }",
    )
    .await;
    assert_eq!(row_ids(&asc), vec![2, 3, 1]);

    let (plain, plain_db) = schema_and_db().await;
    assert!(!plain.sdl().contains("POSTS_BY_AUTHOR_ID__COUNT"));
    let response = plain
        .execute(
            Request::new(
                "{ allUsers(orderBy: [POSTS_BY_AUTHOR_ID__COUNT_DESC]) { nodes { rowId } } }",
            )
            .data(plain_db.clone()),
        )
        .await;
    assert!(!response.errors.is_empty());
}

#[tokio::test]
async fn order_by_related_to_one_and_column_aggregates() {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let options = SchemaOptions {
        order_by_related: true,
        order_by_related_column_aggregates: true,
        order_by_related_depth: 1,
        reasonable_limits: false,
        rate_limits: None,
        ..SchemaOptions::default()
    };
    let schema = build_schema(model, &options).expect("schema");
    let db: Arc<dyn Database> = Arc::new(TestDb(client().await));

    // A post sorted by its author's row id: the author ids must not increase.
    let data = run(
        &schema,
        &db,
        "{ allPosts(orderBy: [USER_BY_AUTHOR_ID__ROW_ID_DESC]) { nodes { authorId } } }",
    )
    .await;
    let ids: Vec<i64> = data["allPosts"]["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .map(|n| n["authorId"].as_i64().expect("authorId"))
        .collect();
    assert!(!ids.is_empty());
    assert!(
        ids.windows(2).all(|w| w[0] >= w[1]),
        "not descending: {ids:?}"
    );

    // MIN and MAX over a to-many relation are accepted with the option on.
    run(
        &schema,
        &db,
        "{ allUsers(orderBy: [POSTS_BY_AUTHOR_ID__MAX_ROW_ID_ASC]) { nodes { rowId } } }",
    )
    .await;

    let (plain, _) = schema_and_db().await;
    assert!(!plain.sdl().contains("USER_BY_AUTHOR_ID"));
}

#[tokio::test]
async fn grouped_aggregates_partition_the_rows_and_having_filters_groups() {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let options = SchemaOptions {
        aggregates: true,
        ..SchemaOptions::default()
    };
    let schema = build_schema(model, &options).expect("schema");
    let db: Arc<dyn Database> = Arc::new(TestDb(client().await));

    let data = run(
        &schema,
        &db,
        "{ allPosts { totalCount groupedAggregates(groupBy: [AUTHOR_ID]) { keys distinctCount { rowId } sum { rowId } } \
         all: aggregates { distinctCount { authorId } sum { rowId } } } }",
    )
    .await;
    let number = |v: &Value| v.as_str().expect("string").parse::<i64>().expect("number");
    let groups = data["allPosts"]["groupedAggregates"]
        .as_array()
        .expect("groups");
    let rows: i64 = groups
        .iter()
        .map(|g| number(&g["distinctCount"]["rowId"]))
        .sum();
    assert_eq!(
        rows,
        data["allPosts"]["totalCount"].as_i64().expect("total")
    );
    let sums: i64 = groups.iter().map(|g| number(&g["sum"]["rowId"])).sum();
    assert_eq!(sums, number(&data["allPosts"]["all"]["sum"]["rowId"]));
    assert_eq!(
        groups.len() as i64,
        number(&data["allPosts"]["all"]["distinctCount"]["authorId"])
    );
    assert!(groups.iter().all(|g| g["keys"][0].is_string()));

    let none = run(
        &schema,
        &db,
        "{ allPosts { groupedAggregates(groupBy: [AUTHOR_ID], having: { sum: { rowId: { greaterThan: 1000000 } } }) { keys } } }",
    )
    .await;
    assert_eq!(none["allPosts"]["groupedAggregates"], json!([]));

    // Authors 1 (posts 1 and 2) and 3 (post 4): an average under 2, or a maximum of 4.
    let either = run(
        &schema,
        &db,
        "{ allPosts { groupedAggregates(groupBy: [AUTHOR_ID], having: { OR: [{ average: { rowId: { lessThan: 2 } } }, { max: { rowId: { equalTo: 4 } } }] }) { keys } } }",
    )
    .await;
    assert_eq!(
        either["allPosts"]["groupedAggregates"],
        json!([{ "keys": ["1"] }, { "keys": ["3"] }])
    );

    let deviations = run(
        &schema,
        &db,
        "{ allPosts { aggregates { stddevPopulation { rowId } varianceSample { rowId } } } }",
    )
    .await;
    assert!(deviations["allPosts"]["aggregates"]["stddevPopulation"]["rowId"].is_string());
    assert!(deviations["allPosts"]["aggregates"]["varianceSample"]["rowId"].is_string());
}

#[tokio::test]
async fn grouping_by_a_truncated_timestamp_counts_every_row() {
    let intro = introspect_schemas(&["public"]).await;
    // `archived_at` has no index, so only ignoring indexes makes it a grouping key.
    let model = Arc::new(
        rustgraphile_model::build_with_policy(
            &intro,
            &V5Inflector,
            rustgraphile_model::IndexPolicy::Off,
        )
        .expect("model"),
    );
    let options = SchemaOptions {
        aggregates: true,
        ..SchemaOptions::default()
    };
    let schema = build_schema(model, &options).expect("schema");
    let db: Arc<dyn Database> = Arc::new(TestDb(client().await));
    let data = run(
        &schema,
        &db,
        "{ allArticles { totalCount groupedAggregates(groupBy: [ARCHIVED_AT_TRUNCATED_TO_DAY]) { distinctCount { rowId } } } }",
    )
    .await;
    let rows: i64 = data["allArticles"]["groupedAggregates"]
        .as_array()
        .expect("groups")
        .iter()
        .map(|g| {
            g["distinctCount"]["rowId"]
                .as_str()
                .expect("count")
                .parse::<i64>()
                .expect("number")
        })
        .sum();
    assert_eq!(
        rows,
        data["allArticles"]["totalCount"].as_i64().expect("total")
    );
}

#[tokio::test]
async fn aggregates_order_relations_by_their_aggregates() {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let options = SchemaOptions {
        aggregates: true,
        ..SchemaOptions::default()
    };
    let schema = build_schema(model, &options).expect("schema");
    let db: Arc<dyn Database> = Arc::new(TestDb(client().await));
    let ids = |data: &serde_json::Value| -> Vec<i64> {
        data["allUsers"]["nodes"]
            .as_array()
            .expect("nodes")
            .iter()
            .map(|n| n["rowId"].as_i64().expect("rowId"))
            .collect()
    };
    let desc = run(
        &schema,
        &db,
        "{ allUsers(orderBy: [POSTS_BY_AUTHOR_ID_COUNT_DESC]) { nodes { rowId } } }",
    )
    .await;
    assert_eq!(ids(&desc), vec![1, 2, 3]);
    let asc = run(
        &schema,
        &db,
        "{ allUsers(orderBy: [POSTS_BY_AUTHOR_ID_COUNT_ASC]) { nodes { rowId } } }",
    )
    .await;
    assert_eq!(ids(&asc), vec![2, 3, 1]);
    run(
        &schema,
        &db,
        "{ allUsers(orderBy: [POSTS_BY_AUTHOR_ID_SUM_ROW_ID_DESC]) { nodes { rowId } } }",
    )
    .await;
}

#[tokio::test]
async fn a_composite_function_that_returns_no_row_is_null() {
    let (schema, db) = schema_and_db().await;
    // Without `author`, `latest_post` finds no row and returns a null record.
    let data = run(
        &schema,
        &db,
        "{ latestPost { id headline userByAuthorId { id } } }",
    )
    .await;
    assert_eq!(data, json!({ "latestPost": null }));
}
