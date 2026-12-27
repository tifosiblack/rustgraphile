//! Executes GraphQL against the schema built from the fixture database.

mod common;

use std::sync::Arc;

use async_graphql::Request;
use async_graphql::dynamic::Schema;
use base64::Engine;
use common::{TestDb, client, introspect_schemas};
use rustgraphile_introspect::tags::parse_comment;
use rustgraphile_model::{IndexPolicy, V5Inflector, build, build_with_policy};
use rustgraphile_schema::filter::{ComparisonPlugin, FilterConfig};
use rustgraphile_schema::{Database, SchemaOptions, build_schema};
use serde_json::{Value, json};

struct Env {
    schema: Schema,
    db: Arc<dyn Database>,
}

async fn env() -> Env {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let schema = build_schema(model, &SchemaOptions::default()).expect("schema");
    Env {
        schema,
        db: Arc::new(TestDb(client().await)),
    }
}

async fn run(env: &Env, query: &str) -> Value {
    let response = env
        .schema
        .execute(Request::new(query).data(env.db.clone()))
        .await;
    assert!(response.errors.is_empty(), "errors: {:?}", response.errors);
    serde_json::to_value(&response.data).expect("json")
}

#[tokio::test]
async fn all_rows_connection_pages_with_first_and_after() {
    let env = env().await;
    let data = run(
        &env,
        r#"{ allUsers(first: 2) {
                totalCount
                nodes { username }
                pageInfo { hasNextPage endCursor }
            } }"#,
    )
    .await;
    let conn = &data["allUsers"];
    assert_eq!(conn["totalCount"], 3);
    assert_eq!(
        conn["nodes"],
        json!([{ "username": "ada" }, { "username": "linus" }])
    );
    assert_eq!(conn["pageInfo"]["hasNextPage"], true);
    assert_eq!(conn["pageInfo"]["endCursor"], "offset:1");

    let next = run(
        &env,
        r#"{ allUsers(first: 2, after: "offset:1") { nodes { username } pageInfo { hasPreviousPage } } }"#,
    )
    .await;
    assert_eq!(next["allUsers"]["nodes"], json!([{ "username": "grace" }]));
    assert_eq!(next["allUsers"]["pageInfo"]["hasPreviousPage"], true);
}

#[tokio::test]
async fn edges_and_typename_are_resolved() {
    let env = env().await;
    let data = run(
        &env,
        r#"{ allUsers(first: 1) { __typename edges { __typename cursor node { username } } } }"#,
    )
    .await;
    assert_eq!(data["allUsers"]["__typename"], "UserConnection");
    assert_eq!(data["allUsers"]["edges"][0]["cursor"], "offset:0");
    assert_eq!(data["allUsers"]["edges"][0]["node"]["username"], "ada");
}

#[tokio::test]
async fn backward_and_forward_relations_resolve_through_the_schema() {
    let env = env().await;
    let data = run(
        &env,
        r#"{ allPosts(first: 1) { nodes {
                headline
                userByAuthorId { username postsByAuthorId { totalCount } }
            } } }"#,
    )
    .await;
    let post = &data["allPosts"]["nodes"][0];
    assert_eq!(post["headline"], "Analytical engines");
    assert_eq!(post["userByAuthorId"]["username"], "ada");
    assert_eq!(post["userByAuthorId"]["postsByAuthorId"]["totalCount"], 2);
}

#[tokio::test]
async fn enums_are_returned_as_graphql_enum_values() {
    let env = env().await;
    let data = run(&env, "{ allPosts(first: 1) { nodes { status } } }").await;
    assert_eq!(data["allPosts"]["nodes"][0]["status"], "PUBLISHED");
}

#[tokio::test]
async fn unique_key_lookups_return_rows_or_null() {
    let env = env().await;
    let data = run(
        &env,
        r#"{ userByRowId(rowId: 2) { username } userByUsername(username: "grace") { rowId } missing: userByRowId(rowId: 99) { username } }"#,
    )
    .await;
    assert_eq!(data["userByRowId"]["username"], "linus");
    assert_eq!(data["userByUsername"]["rowId"], 3);
    assert!(data["missing"].is_null());
}

#[tokio::test]
async fn node_ids_round_trip_through_the_node_field() {
    let env = env().await;
    let first = run(&env, r#"{ userByRowId(rowId: 3) { id } }"#).await;
    let node_id = first["userByRowId"]["id"].as_str().unwrap().to_owned();

    let query = format!(r#"{{ node(id: "{node_id}") {{ ... on User {{ username }} }} }}"#);
    let data = run(&env, &query).await;
    assert_eq!(data["node"]["username"], "grace");
}

#[tokio::test]
async fn per_table_node_lookups_take_a_node_id_of_their_own_table() {
    let env = env().await;
    let first = run(&env, r#"{ userByRowId(rowId: 3) { id } }"#).await;
    let node_id = first["userByRowId"]["id"].as_str().unwrap().to_owned();

    let data = run(
        &env,
        &format!(r#"{{ user(id: "{node_id}") {{ username }} }}"#),
    )
    .await;
    assert_eq!(data["user"]["username"], "grace");

    // A post's ID is not a user's, so the user lookup returns null for it.
    let post = run(&env, r#"{ postByRowId(rowId: 1) { id } }"#).await;
    let post_id = post["postByRowId"]["id"].as_str().unwrap().to_owned();
    let data = run(
        &env,
        &format!(r#"{{ user(id: "{post_id}") {{ username }} }}"#),
    )
    .await;
    assert!(data["user"].is_null());
}

#[tokio::test]
async fn query_root_has_its_own_node_id_and_connections_follow_v5_nullability() {
    let env = env().await;
    let data = run(&env, "{ id }").await;
    assert_eq!(data["id"], "WyJxdWVyeSJd");

    let sdl = env.schema.sdl();
    assert!(
        sdl.contains("nodes: [User]!"),
        "connection nodes are nullable items"
    );
    assert!(
        sdl.contains("cursor: Cursor"),
        "edge cursors use the Cursor scalar"
    );
    assert!(sdl.contains("scalar Cursor"));
}

#[tokio::test]
async fn conditions_test_indexed_columns_for_equality_and_null() {
    let env = env().await;
    let data = run(
        &env,
        r#"{ allUsers(condition: { username: "grace" }) { nodes { username } } }"#,
    )
    .await;
    assert_eq!(data["allUsers"]["nodes"], json!([{ "username": "grace" }]));

    // Only indexed columns take part in conditions. User 1 wrote two posts; `rowId` is never null.
    let data = run(
        &env,
        "{ allPosts(condition: { authorId: 1 }) { totalCount } }",
    )
    .await;
    assert_eq!(data["allPosts"]["totalCount"], json!(2));
    let data = run(
        &env,
        "{ allPosts(condition: { rowId: null }) { totalCount } }",
    )
    .await;
    assert_eq!(data["allPosts"]["totalCount"], json!(0));
}

#[tokio::test]
async fn primary_key_order_values_sort_both_ways() {
    let env = env().await;
    let asc = run(
        &env,
        "{ allUsers(orderBy: [PRIMARY_KEY_ASC], first: 1) { nodes { rowId } } }",
    )
    .await;
    let desc = run(
        &env,
        "{ allUsers(orderBy: [PRIMARY_KEY_DESC], first: 1) { nodes { rowId } } }",
    )
    .await;
    let lowest = asc["allUsers"]["nodes"][0]["rowId"].as_i64().unwrap();
    let highest = desc["allUsers"]["nodes"][0]["rowId"].as_i64().unwrap();
    assert!(highest > lowest, "{highest} should come after {lowest}");
}

#[tokio::test]
async fn invalid_node_ids_are_reported_as_errors() {
    let env = env().await;
    let response = env
        .schema
        .execute(
            Request::new(r#"{ node(id: "bm90LWpzb24=") { ... on User { username } } }"#)
                .data(env.db.clone()),
        )
        .await;
    assert!(!response.errors.is_empty());
}

#[tokio::test]
async fn schema_sdl_exposes_v5_names() {
    let env = env().await;
    let sdl = env.schema.sdl();
    assert!(sdl.contains("type User"));
    assert!(sdl.contains("type UserConnection"));
    // Arguments carry descriptions, so the SDL puts each one on its own line.
    assert!(sdl.contains("allUsers(\n"));
    assert!(sdl.contains("first: Int,"));
    assert!(sdl.contains("after: Cursor,"));
    assert!(sdl.contains("filter: UserFilter,"));
    assert!(sdl.contains("orderBy: [UserOrderBy!]"));
    assert!(sdl.contains("enum UserOrderBy"));
    assert!(sdl.contains("input UserFilter"));
    assert!(sdl.contains("): UserConnection"));
    assert!(sdl.contains("PostConnection!"));
    assert!(common::compact(&sdl).contains("userByRowId(rowId: Int!): User"));
    assert!(sdl.contains("enum PostStatus"));
    assert!(sdl.contains("postsByAuthorId"));
    assert!(
        sdl.contains("Application users."),
        "table comments become descriptions"
    );
}

#[tokio::test]
async fn depth_limit_and_disabled_introspection_are_enforced() {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));

    let shallow = build_schema(
        model.clone(),
        &SchemaOptions {
            max_depth: Some(2),
            max_complexity: None,
            disable_introspection: false,
            filter: Default::default(),
            subscriptions: None,
            plugins: Vec::new(),
            uploads: false,
            max_upload_bytes: None,
            upload_store: None,
            aggregates: false,
            bulk_mutations: false,
            order_by_related: false,
            order_by_related_column_aggregates: false,
            order_by_related_depth: 1,
            order_by: Vec::new(),
            reasonable_limits: false,
            rate_limits: None,
        },
    )
    .expect("schema");
    let response = shallow
        .execute(
            Request::new("{ allUsers { nodes { postsByAuthorId { nodes { headline } } } } }")
                .data(Arc::new(TestDb(client().await)) as Arc<dyn Database>),
        )
        .await;
    assert!(
        !response.errors.is_empty(),
        "depth 4 must exceed the limit of 2"
    );

    let closed = build_schema(
        model,
        &SchemaOptions {
            max_depth: None,
            max_complexity: None,
            disable_introspection: true,
            filter: Default::default(),
            subscriptions: None,
            plugins: Vec::new(),
            uploads: false,
            max_upload_bytes: None,
            upload_store: None,
            aggregates: false,
            bulk_mutations: false,
            order_by_related: false,
            order_by_related_column_aggregates: false,
            order_by_related_depth: 1,
            order_by: Vec::new(),
            reasonable_limits: false,
            rate_limits: None,
        },
    )
    .expect("schema");
    let response = closed
        .execute(
            Request::new("{ __schema { queryType { name } } }")
                .data(Arc::new(TestDb(client().await)) as Arc<dyn Database>),
        )
        .await;
    assert!(
        !response.errors.is_empty(),
        "introspection must be disabled"
    );
}

#[tokio::test]
async fn connection_filter_and_order_by_arguments_apply() {
    let env = env().await;
    let data = run(
        &env,
        r#"{ allUsers(
                filter: { username: { in: ["ada", "grace", "linus"] }, not: { username: { equalTo: "linus" } } },
                orderBy: [USERNAME_DESC]
            ) { totalCount nodes { username } } }"#,
    )
    .await;
    assert_eq!(data["allUsers"]["totalCount"], 2);
    assert_eq!(
        data["allUsers"]["nodes"],
        json!([{ "username": "grace" }, { "username": "ada" }])
    );

    let either = run(
        &env,
        r#"{ allUsers(
                filter: { or: [{ username: { equalTo: "linus" } }, { username: { isNull: true } }] }
                orderBy: [USERNAME_ASC]
            ) { nodes { username } } }"#,
    )
    .await;
    assert_eq!(
        either["allUsers"]["nodes"],
        json!([{ "username": "linus" }])
    );
}

#[tokio::test]
async fn unknown_order_by_value_is_a_validation_error() {
    let env = env().await;
    let response = env
        .schema
        .execute(
            Request::new(r#"{ allUsers(orderBy: [NOPE_ASC]) { totalCount } }"#)
                .data(env.db.clone()),
        )
        .await;
    assert!(!response.errors.is_empty());
}

async fn schema_with_filter(filter: FilterConfig) -> Env {
    let intro = introspect_schemas(&["public"]).await;
    // Warn keeps unindexed relations and columns filterable, so these tests cover filter
    // behaviour rather than the index policy (see `unindexed_columns_are_not_filterable_by_default`).
    let model =
        Arc::new(build_with_policy(&intro, &V5Inflector, IndexPolicy::Warn).expect("model"));
    let options = SchemaOptions {
        filter,
        ..SchemaOptions::default()
    };
    let schema = build_schema(model, &options).expect("schema");
    Env {
        schema,
        db: Arc::new(TestDb(client().await)),
    }
}

#[tokio::test]
async fn disabling_filter_removes_filter_arguments() {
    let disabled = schema_with_filter(FilterConfig {
        enabled: false,
        ..FilterConfig::default()
    })
    .await;
    assert!(
        !disabled.schema.sdl().contains("Filter\n") && !disabled.schema.sdl().contains("filter:")
    );
    let response = disabled
        .schema
        .execute(
            Request::new(r#"{ allUsers(filter: { id: { equalTo: 1 } }) { totalCount } }"#)
                .data(disabled.db.clone()),
        )
        .await;
    assert!(!response.errors.is_empty());
}

#[tokio::test]
async fn filter_plugins_and_allowed_operators_shape_the_schema() {
    let restricted = schema_with_filter(FilterConfig {
        allowed_operators: Some(vec!["equalTo".into()]),
        logical_operators: false,
        ..FilterConfig::default()
    })
    .await;
    let sdl = restricted.schema.sdl();
    assert!(sdl.contains("input StringFilter"));
    assert!(!sdl.contains("like: String"));
    assert!(!sdl.contains("and: [UserFilter"));

    let comparison_only = schema_with_filter(FilterConfig {
        plugins: vec![Arc::new(ComparisonPlugin)],
        ..FilterConfig::default()
    })
    .await;
    assert!(!comparison_only.schema.sdl().contains("isNull"));
}

#[tokio::test]
async fn renamed_operators_are_accepted_under_their_exposed_name() {
    let env = schema_with_filter(FilterConfig {
        operator_names: [("equalTo".to_owned(), "eq".to_owned())].into(),
        ..FilterConfig::default()
    })
    .await;
    let data = run(
        &env,
        r#"{ allUsers(filter: { username: { eq: "ada" } }) { totalCount } }"#,
    )
    .await;
    assert_eq!(data["allUsers"]["totalCount"], 1);
    let rejected = env
        .schema
        .execute(
            Request::new(
                r#"{ allUsers(filter: { username: { equalTo: "ada" } }) { totalCount } }"#,
            )
            .data(env.db.clone()),
        )
        .await;
    assert!(!rejected.errors.is_empty());
}

#[tokio::test]
async fn null_and_empty_filter_inputs_follow_the_configuration() {
    let strict = schema_with_filter(FilterConfig::default()).await;
    let null_operand = r#"{ allUsers(filter: { username: { equalTo: null } }) { totalCount } }"#;
    let empty = r#"{ allUsers(filter: {}) { totalCount } }"#;
    for query in [null_operand, empty] {
        let response = strict
            .schema
            .execute(Request::new(query).data(strict.db.clone()))
            .await;
        assert!(!response.errors.is_empty(), "expected an error for {query}");
    }

    let lenient = schema_with_filter(FilterConfig {
        allow_null_input: true,
        allow_empty_object_input: true,
        ..FilterConfig::default()
    })
    .await;
    assert_eq!(
        run(&lenient, null_operand).await["allUsers"]["totalCount"],
        3
    );
    assert_eq!(run(&lenient, empty).await["allUsers"]["totalCount"], 3);
}

#[tokio::test]
async fn unindexed_columns_are_not_filterable_by_default() {
    let env = env().await;
    let response = env
        .schema
        .execute(
            Request::new(
                r#"{ allPosts(filter: { headline: { likeInsensitive: "%git%" } }) { totalCount } }"#,
            )
            .data(env.db.clone()),
        )
        .await;
    assert!(
        response
            .errors
            .iter()
            .any(|e| e.message.contains("headline")),
        "headline is not indexed, so it must not be a filter field"
    );
    let indexed = run(
        &env,
        r#"{ allPosts(filter: { rowId: { equalTo: 1 } }) { totalCount } }"#,
    )
    .await;
    assert_eq!(indexed["allPosts"]["totalCount"], 1);
}

#[tokio::test]
async fn unindexed_columns_are_not_orderable_by_default() {
    let env = env().await;
    let response = env
        .schema
        .execute(
            Request::new("{ allPosts(orderBy: [HEADLINE_ASC]) { totalCount } }")
                .data(env.db.clone()),
        )
        .await;
    assert!(!response.errors.is_empty(), "HEADLINE_ASC must not exist");
    let indexed = run(
        &env,
        "{ allPosts(orderBy: [ROW_ID_DESC]) { nodes { id } } }",
    )
    .await;
    assert!(indexed["allPosts"]["nodes"].is_array());
}

#[tokio::test]
async fn single_table_interfaces_resolve_each_type() {
    let env = env().await;
    let sdl = env.schema.sdl();
    assert!(sdl.contains("interface PolymorphicItem {"));
    assert!(sdl.contains("type PolymorphicPost implements PolymorphicItem & Node {"));
    assert!(
        !sdl.contains("polymorphicItemByRowId"),
        "polymorphic tables are looked up by node ID only"
    );
    let interface = sdl.split("interface PolymorphicItem {").nth(1).unwrap();
    let interface = interface.split('}').next().unwrap();
    assert!(
        !interface.contains("title"),
        "claimed columns stay off the interface"
    );

    let data = run(
        &env,
        r#"{ allPolymorphicItems(orderBy: [ROW_ID_ASC]) { nodes {
                __typename
                position
                ... on PolymorphicTopic { title }
                ... on PolymorphicPost { title description }
                ... on PolymorphicDivider { color }
            } } }"#,
    )
    .await;
    assert_eq!(
        data["allPolymorphicItems"]["nodes"],
        json!([
            { "__typename": "PolymorphicTopic", "position": 1, "title": "Intro" },
            { "__typename": "PolymorphicPost", "position": 2, "title": "Hello", "description": "body" },
            { "__typename": "PolymorphicDivider", "position": 3, "color": "red" }
        ])
    );

    // Each row's ID names its own type, and the lookup for that type finds only rows of it.
    let post = node_id(r#"["PolymorphicPost",2]"#);
    let topic = node_id(r#"["PolymorphicTopic",2]"#);
    let data = run(
        &env,
        &format!(
            r#"{{ allPolymorphicItems(condition: {{ rowId: 2 }}) {{ nodes {{ id }} }}
                post: polymorphicPost(id: "{post}") {{ title description }}
                node: node(id: "{post}") {{ __typename }}
                wrongType: polymorphicTopic(id: "{topic}") {{ title }}
                wrongNode: node(id: "{topic}") {{ id }} }}"#
        ),
    )
    .await;
    assert_eq!(data["allPolymorphicItems"]["nodes"][0]["id"], json!(post));
    assert_eq!(
        data["post"],
        json!({ "title": "Hello", "description": "body" })
    );
    assert_eq!(data["node"], json!({ "__typename": "PolymorphicPost" }));
    assert_eq!(data["wrongType"], json!(null));
    assert_eq!(data["wrongNode"], json!(null));
}

fn node_id(json: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(json)
}

#[tokio::test]
async fn relational_interfaces_read_the_referenced_row() {
    let env = env().await;
    let sdl = env.schema.sdl();
    // As in PostGraphile, each type is its table's own type, which carries the interface's
    // columns, and the tables take no mutations.
    assert!(sdl.contains("type RelationalPost implements Node & RelationalItem {"));
    assert!(!sdl.contains("RelationalPostItem"));
    assert!(!sdl.contains("relationalItemById") && !sdl.contains("relationalPostById"));
    assert!(
        !sdl.contains("createRelationalPost")
            && !sdl.contains("relationalItemByRowId: RelationalItem\n")
    );
    let data = run(
        &env,
        r#"{ allRelationalItems(orderBy: [ROW_ID_ASC]) { nodes {
                __typename
                position
                ... on RelationalTopic { title }
                ... on RelationalPost { title description }
            } }
            allRelationalPosts { nodes { id rowId type position title } } }"#,
    )
    .await;
    assert_eq!(
        data["allRelationalItems"]["nodes"],
        json!([
            { "__typename": "RelationalTopic", "position": 1, "title": "Intro" },
            { "__typename": "RelationalPost", "position": 2, "title": "Hello", "description": "body" }
        ])
    );
    let post = node_id(r#"["RelationalPost",2]"#);
    assert_eq!(
        data["allRelationalPosts"]["nodes"],
        json!([{ "id": post, "rowId": 2, "type": "POST", "position": 2, "title": "Hello" }])
    );
    let data = run(
        &env,
        &format!(
            r#"{{ node(id: "{post}") {{ __typename ... on RelationalItem {{ position }} }} }}"#
        ),
    )
    .await;
    assert_eq!(
        data["node"],
        json!({ "__typename": "RelationalPost", "position": 2 })
    );
}

#[tokio::test]
async fn union_references_resolve_to_the_member_that_is_set() {
    let env = env().await;
    assert!(
        env.schema
            .sdl()
            .contains("union PersonOrOrganization = UnionOrganization | UnionPerson")
    );
    let data = run(
        &env,
        r#"{ allUnionLogEntries(orderBy: [ROW_ID_ASC]) { nodes {
                text
                author {
                    __typename
                    ... on UnionPerson { username }
                    ... on UnionOrganization { name }
                }
            } } }"#,
    )
    .await;
    assert_eq!(
        data["allUnionLogEntries"]["nodes"],
        json!([
            { "text": "hello", "author": { "__typename": "UnionPerson", "username": "ada" } },
            { "text": "org note", "author": { "__typename": "UnionOrganization", "name": "Analytical" } }
        ])
    );
}

#[tokio::test]
async fn union_interfaces_read_every_member() {
    let env = env().await;
    let sdl = env.schema.sdl();
    assert!(sdl.contains("interface Application {"));
    assert!(sdl.contains("type AwsApplication implements Application & Node {"));
    assert!(sdl.contains("enum ApplicationType {"));
    let data = run(
        &env,
        r#"{ allApplications { nodes {
                __typename
                name
                ... on AwsApplication { awsId }
                ... on GcpApplication { gcpId }
            } } }"#,
    )
    .await;
    let mut nodes = data["allApplications"]["nodes"].as_array().unwrap().clone();
    nodes.sort_by_key(|n| n["name"].as_str().unwrap().to_owned());
    assert_eq!(
        nodes,
        vec![
            json!({ "__typename": "AwsApplication", "name": "Billing", "awsId": "aws-1" }),
            json!({ "__typename": "GcpApplication", "name": "Search", "gcpId": "gcp-2" }),
        ]
    );

    // `only` limits the members; IDs name the member type.
    let gcp = node_id(r#"["GcpApplication",2]"#);
    let data = run(
        &env,
        &format!(
            r#"{{ only: allApplications(only: [GcpApplication]) {{ totalCount nodes {{ ... on GcpApplication {{ id }} }} }}
                none: allApplications(only: []) {{ totalCount }}
                lookup: gcpApplication(id: "{gcp}") {{ name }} }}"#
        ),
    )
    .await;
    assert_eq!(
        data["only"],
        json!({ "totalCount": 1, "nodes": [{ "id": gcp }] })
    );
    assert_eq!(data["none"]["totalCount"], json!(0));
    assert_eq!(data["lookup"], json!({ "name": "Search" }));
}

#[tokio::test]
async fn range_columns_are_read_as_bounds() {
    let env = env().await;
    let data = run(
        &env,
        r#"{ allSchedules(orderBy: [ROW_ID_ASC]) { nodes {
                slot { start { value inclusive } end { value inclusive } }
            } } }"#,
    )
    .await;
    assert_eq!(
        data["allSchedules"]["nodes"],
        json!([
            {
                "slot": {
                    "start": { "value": 1, "inclusive": true },
                    "end": { "value": 5, "inclusive": false }
                }
            },
            {
                "slot": {
                    "start": { "value": 4, "inclusive": true },
                    "end": null
                }
            }
        ])
    );
}

#[tokio::test]
async fn relation_filters_apply_only_when_enabled() {
    let env = schema_with_filter(FilterConfig {
        relations: true,
        ..FilterConfig::default()
    })
    .await;
    let some = run(
        &env,
        r#"{ allUsers(filter: { postsByAuthorId: { some: { headline: { likeInsensitive: "%git%" } } } }) { nodes { username } } }"#,
    )
    .await;
    assert_eq!(some["allUsers"]["nodes"], json!([{ "username": "linus" }]));

    let none = run(
        &env,
        r#"{ allUsers(filter: { postsByAuthorId: { none: { headline: { likeInsensitive: "%git%" } } } }) { nodes { username } } }"#,
    )
    .await;
    assert_eq!(
        none["allUsers"]["nodes"],
        json!([{ "username": "ada" }, { "username": "grace" }])
    );

    let owner = run(
        &env,
        r#"{ allPosts(filter: { userByAuthorId: { username: { equalTo: "ada" } } }) { totalCount } }"#,
    )
    .await;
    assert_eq!(owner["allPosts"]["totalCount"], 2);

    let disabled = schema_with_filter(FilterConfig::default()).await;
    let response = disabled
        .schema
        .execute(
            Request::new(
                r#"{ allUsers(filter: { postsByAuthorId: { some: {} } }) { totalCount } }"#,
            )
            .data(disabled.db.clone()),
        )
        .await;
    assert!(!response.errors.is_empty());
}

#[tokio::test]
async fn many_to_many_connections_resolve_through_the_join_table() {
    let env = env().await;
    let data = run(
        &env,
        r#"{ allPosts(first: 4) { nodes { headline tagsByPostTagPostIdAndTagId { totalCount nodes { name } } } } }"#,
    )
    .await;
    let nodes = data["allPosts"]["nodes"].as_array().expect("nodes");
    let counts: Vec<i64> = nodes
        .iter()
        .map(|n| {
            n["tagsByPostTagPostIdAndTagId"]["totalCount"]
                .as_i64()
                .expect("count")
        })
        .collect();
    assert_eq!(counts, vec![2, 0, 1, 0]);
    assert_eq!(
        nodes[0]["tagsByPostTagPostIdAndTagId"]["nodes"],
        json!([{ "name": "history" }, { "name": "tooling" }])
    );

    let back = run(
        &env,
        r#"{ allTags { nodes { name postsByPostTagTagIdAndPostId { totalCount } } } }"#,
    )
    .await;
    assert_eq!(
        back["allTags"]["nodes"],
        json!([
            { "name": "history", "postsByPostTagTagIdAndPostId": { "totalCount": 1 } },
            { "name": "tooling", "postsByPostTagTagIdAndPostId": { "totalCount": 2 } }
        ])
    );
}

#[tokio::test]
async fn many_to_many_edges_carry_join_columns_or_join_rows() {
    let setup = client().await;
    setup
        .batch_execute(
            "DROP SCHEMA IF EXISTS m2m_edges CASCADE;
             CREATE SCHEMA m2m_edges;
             SET search_path = m2m_edges;
             CREATE TABLE students (id serial PRIMARY KEY, name text NOT NULL);
             CREATE TABLE courses (id serial PRIMARY KEY, title text NOT NULL);
             CREATE TABLE enrollments (
                 student_id int NOT NULL REFERENCES students,
                 course_id int NOT NULL REFERENCES courses,
                 grade text,
                 PRIMARY KEY (student_id, course_id));
             CREATE INDEX ON enrollments (course_id);
             CREATE TABLE visits (
                 id serial PRIMARY KEY,
                 student_id int NOT NULL REFERENCES students,
                 course_id int NOT NULL REFERENCES courses,
                 note text);
             CREATE INDEX ON visits (student_id);
             CREATE INDEX ON visits (course_id);
             INSERT INTO students (name) VALUES ('ann'), ('bob');
             INSERT INTO courses (title) VALUES ('math'), ('art');
             INSERT INTO enrollments VALUES (1, 1, 'A'), (1, 2, NULL), (2, 1, 'B');
             INSERT INTO visits (student_id, course_id, note)
                 VALUES (1, 1, 'x'), (1, 1, 'y'), (1, 2, 'z'), (2, 1, 'w');",
        )
        .await
        .expect("create m2m_edges");
    let intro = introspect_schemas(&["m2m_edges"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let env = Env {
        schema: build_schema(model, &SchemaOptions::default()).expect("schema"),
        db: Arc::new(TestDb(client().await)),
    };

    // A unique join table puts its other columns on the edge.
    let unique = run(
        &env,
        r#"{ studentByRowId(rowId: 1) { coursesByEnrollmentStudentIdAndCourseId(orderBy: PRIMARY_KEY_DESC) {
                totalCount edges { grade node { title } } } } }"#,
    )
    .await;
    // A join table that may link the same pair twice lists the node once, with its join rows.
    let repeated = run(
        &env,
        r#"{ studentByRowId(rowId: 1) { coursesByVisitStudentIdAndCourseId(orderBy: PRIMARY_KEY_ASC) {
                totalCount edges { node { title }
                    visitsByCourseId(orderBy: PRIMARY_KEY_DESC) { totalCount nodes { note } } } } } }"#,
    )
    .await;
    setup
        .batch_execute("DROP SCHEMA m2m_edges CASCADE")
        .await
        .expect("drop m2m_edges");

    assert_eq!(
        unique["studentByRowId"]["coursesByEnrollmentStudentIdAndCourseId"],
        json!({ "totalCount": 2, "edges": [
            { "grade": null, "node": { "title": "art" } },
            { "grade": "A", "node": { "title": "math" } }
        ] })
    );
    assert_eq!(
        repeated["studentByRowId"]["coursesByVisitStudentIdAndCourseId"],
        json!({ "totalCount": 2, "edges": [
            { "node": { "title": "math" },
              "visitsByCourseId": { "totalCount": 2, "nodes": [{ "note": "y" }, { "note": "x" }] } },
            { "node": { "title": "art" },
              "visitsByCourseId": { "totalCount": 1, "nodes": [{ "note": "z" }] } }
        ] })
    );
}

#[tokio::test]
async fn filters_reach_related_rows_and_function_connections() {
    let env = env().await;
    let users = |data: &Value| -> Vec<String> {
        data["allUsers"]["nodes"]
            .as_array()
            .expect("nodes")
            .iter()
            .map(|n| n["username"].as_str().expect("username").to_owned())
            .collect()
    };
    let with_posts = run(
        &env,
        r#"{ allUsers(filter: { postsByAuthorIdExist: true, postsByAuthorId: { some: { rowId: { greaterThan: 2 } } } }) { nodes { username } } }"#,
    )
    .await;
    assert_eq!(users(&with_posts), ["linus", "grace"]);
    let without = run(
        &env,
        r#"{ allUsers(filter: { postsByAuthorIdExist: false }) { nodes { username } } }"#,
    )
    .await;
    assert!(users(&without).is_empty());

    let searched = run(
        &env,
        r#"{ searchPosts(term: "", filter: { authorId: { equalTo: 1 } }) { nodes { rowId } } }"#,
    )
    .await;
    // The rows keep the function's own order, which `search_posts` leaves unspecified.
    let mut searched: Vec<i64> = searched["searchPosts"]["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .map(|n| n["rowId"].as_i64().expect("rowId"))
        .collect();
    searched.sort_unstable();
    assert_eq!(searched, [1, 2]);
    let recent = run(
        &env,
        r#"{ userByUsername(username: "ada") { recentPosts(filter: { rowId: { greaterThan: 1 } }) { nodes { rowId } } } }"#,
    )
    .await;
    assert_eq!(
        recent["userByUsername"]["recentPosts"]["nodes"],
        json!([{ "rowId": 2 }])
    );
}

#[tokio::test]
async fn string_patterns_escape_their_text_and_distinct_from_compares_nulls() {
    let env = env().await;
    // `%` in the text is literal in the affixed forms, so no username contains it.
    let none = run(
        &env,
        r#"{ allUsers(filter: { username: { includes: "%" } }) { totalCount } }"#,
    )
    .await;
    assert_eq!(none["allUsers"]["totalCount"], 0);
    let all = run(&env, "{ allUsers { totalCount } }").await;
    let kept = run(
        &env,
        r#"{ allUsers(filter: { username: { notIncludes: "%" } }) { totalCount } }"#,
    )
    .await;
    assert_eq!(
        kept["allUsers"]["totalCount"],
        all["allUsers"]["totalCount"]
    );

    let prefix = run(
        &env,
        r#"{ allUsers(filter: { username: { startsWith: "ad" } }) { nodes { username } } }"#,
    )
    .await;
    let names: Vec<&str> = prefix["allUsers"]["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .map(|n| n["username"].as_str().expect("username"))
        .collect();
    assert!(names.contains(&"ada"));
    assert!(names.iter().all(|n| n.starts_with("ad")), "{names:?}");

    let distinct = run(
        &env,
        r#"{ allUsers(filter: { username: { distinctFrom: "ada" } }) { totalCount } }"#,
    )
    .await;
    assert_eq!(
        distinct["allUsers"]["totalCount"].as_i64().expect("count"),
        all["allUsers"]["totalCount"].as_i64().expect("count") - 1
    );
}

#[tokio::test]
async fn case_insensitive_comparisons_fold_both_sides() {
    let env = env().await;
    let exact = run(
        &env,
        r#"{ allUsers(filter: { username: { equalTo: "ADA" } }) { totalCount } }"#,
    )
    .await;
    assert_eq!(exact["allUsers"]["totalCount"], 0);
    let folded = run(
        &env,
        r#"{ allUsers(filter: { username: { equalToInsensitive: "ADA" } }) { nodes { username } } }"#,
    )
    .await;
    assert_eq!(folded["allUsers"]["nodes"][0]["username"], "ada");
    let listed = run(
        &env,
        r#"{ allUsers(filter: { username: { inInsensitive: ["ADA", "Grace"] } }) { totalCount } }"#,
    )
    .await;
    assert_eq!(listed["allUsers"]["totalCount"], 2);
    let others = run(
        &env,
        r#"{ allUsers(filter: { username: { notEqualToInsensitive: "ADA" } }) { nodes { username } } }"#,
    )
    .await;
    assert!(
        others["allUsers"]["nodes"]
            .as_array()
            .expect("nodes")
            .iter()
            .all(|n| n["username"] != "ada")
    );
}

/// Row ids of `allCatalogItems` matching `filter`, sorted.
async fn catalog_ids(env: &Env, filter: &str) -> Vec<i64> {
    let data = run(
        env,
        &format!("{{ allCatalogItems(filter: {filter}) {{ nodes {{ rowId }} }} }}"),
    )
    .await;
    let mut ids: Vec<i64> = data["allCatalogItems"]["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .map(|n| n["rowId"].as_i64().expect("rowId"))
        .collect();
    ids.sort();
    ids
}

#[tokio::test]
async fn array_operators_compare_whole_arrays_and_elements() {
    let env = env().await;
    assert_eq!(
        catalog_ids(&env, r#"{ tags: { contains: ["red"] } }"#).await,
        [1]
    );
    assert_eq!(
        catalog_ids(&env, r#"{ tags: { overlaps: ["green", "x"] } }"#).await,
        [2]
    );
    assert_eq!(
        catalog_ids(&env, r#"{ tags: { anyEqualTo: "green" } }"#).await,
        [2]
    );
    assert_eq!(
        catalog_ids(&env, r#"{ scores: { equalTo: [1, 2] } }"#).await,
        [1]
    );
    // `anyLessThan` is `2 > ANY(scores)`: some score is below 2.
    assert_eq!(
        catalog_ids(&env, r#"{ scores: { anyLessThan: 2 } }"#).await,
        [1]
    );
    // The empty array is contained by every array.
    assert_eq!(
        catalog_ids(&env, r#"{ scores: { containedBy: [1, 2] } }"#).await,
        [1, 3]
    );
}

#[tokio::test]
async fn range_operators_compare_ranges_and_elements() {
    let env = env().await;
    assert_eq!(
        catalog_ids(&env, r#"{ span: { containsElement: 3 } }"#).await,
        [1]
    );
    assert_eq!(
        catalog_ids(&env, r#"{ span: { overlaps: { start: { value: 4, inclusive: true }, end: { value: 12, inclusive: false } } } }"#).await,
        [1, 2]
    );
    assert_eq!(
        catalog_ids(&env, r#"{ span: { contains: { start: { value: 2, inclusive: true }, end: { value: 4, inclusive: false } } } }"#).await,
        [1]
    );
    assert_eq!(
        catalog_ids(
            &env,
            r#"{ span: { strictlyLeftOf: { start: { value: 6, inclusive: true }, end: { value: 9, inclusive: false } } } }"#
        )
        .await,
        [1]
    );
    assert_eq!(
        catalog_ids(&env, r#"{ span: { equalTo: { start: { value: 10, inclusive: true }, end: { value: 20, inclusive: false } } } }"#).await,
        [2]
    );
}

#[tokio::test]
async fn inet_operators_compare_networks() {
    let env = env().await;
    assert_eq!(
        catalog_ids(&env, r#"{ address: { equalTo: "10.0.0.1" } }"#).await,
        [1]
    );
    // Only the /8 network contains this address.
    assert_eq!(
        catalog_ids(&env, r#"{ address: { contains: "10.1.2.3" } }"#).await,
        [3]
    );
}

#[tokio::test]
async fn jsonb_and_hstore_operators_look_up_keys_and_containment() {
    // As in postgraphile-plugin-connection-filter, jsonb and hstore columns are only filterable
    // once they opt in with `@behavior +filterBy`.
    let mut intro = introspect_schemas(&["public"]).await;
    let items = intro
        .resources
        .iter_mut()
        .find(|r| r.name == "catalog_items")
        .expect("catalog_items");
    for attr in items
        .attributes
        .iter_mut()
        .filter(|a| a.name == "attributes" || a.name == "options")
    {
        attr.tags = parse_comment(Some("@behavior +filterBy")).tags;
    }
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let env = Env {
        schema: build_schema(model, &SchemaOptions::default()).expect("schema"),
        db: Arc::new(TestDb(client().await)),
    };
    assert_eq!(
        catalog_ids(&env, r#"{ attributes: { contains: { color: "red" } } }"#).await,
        [1]
    );
    assert_eq!(
        catalog_ids(&env, r#"{ attributes: { containsKey: "size" } }"#).await,
        [1]
    );
    assert_eq!(
        catalog_ids(
            &env,
            r#"{ attributes: { containsAllKeys: ["color", "size"] } }"#
        )
        .await,
        [1]
    );
    assert_eq!(
        catalog_ids(
            &env,
            r#"{ attributes: { containsAnyKeys: ["size", "nope"] } }"#
        )
        .await,
        [1]
    );
    assert_eq!(
        catalog_ids(&env, r#"{ options: { containsKey: "k2" } }"#).await,
        [1]
    );
    assert_eq!(
        catalog_ids(&env, r#"{ options: { contains: { k1: "v1" } } }"#).await,
        [1, 2]
    );
    assert_eq!(
        catalog_ids(&env, r#"{ options: { containsAllKeys: ["k1", "k2"] } }"#).await,
        [1]
    );
}

#[tokio::test]
async fn list_completion_keeps_aliases_fragments_and_merged_selections() {
    let env = env().await;
    let data = run(
        &env,
        r#"query {
            allUsers(first: 2) {
                list: nodes {
                    __typename
                    name: username
                    ...UserName
                    ... on User { postsByAuthorId(first: 1) { nodes { headline t: __typename } } }
                }
                edges { cursor node { ... on Node { id } username } }
                skipped: nodes { username @skip(if: false) }
            }
        }
        fragment UserName on User { username }"#,
    )
    .await;
    let conn = &data["allUsers"];
    assert_eq!(
        conn["list"],
        json!([
            {
                "__typename": "User",
                "name": "ada",
                "username": "ada",
                "postsByAuthorId": { "nodes": [{ "headline": "Analytical engines", "t": "Post" }] }
            },
            {
                "__typename": "User",
                "name": "linus",
                "username": "linus",
                "postsByAuthorId": { "nodes": [{ "headline": "Hello Git", "t": "Post" }] }
            }
        ])
    );
    assert_eq!(conn["edges"][0]["cursor"], "offset:0");
    assert_eq!(conn["edges"][0]["node"]["username"], "ada");
    assert!(conn["edges"][0]["node"]["id"].is_string());
    assert_eq!(
        conn["skipped"],
        json!([{ "username": "ada" }, { "username": "linus" }])
    );
    // Key order follows the selection, as in the regular executor.
    let response = env
        .schema
        .execute(
            Request::new("{ allUsers(first: 1) { nodes { username ...F __typename } } } fragment F on User { username isAdmin: username }")
                .data(env.db.clone()),
        )
        .await;
    assert_eq!(
        response.data.to_string(),
        r#"{allUsers: {nodes: [{username: "ada", isAdmin: "ada", __typename: "User"}]}}"#
    );
}

#[tokio::test]
async fn repeated_fields_merge_their_selections() {
    let env = env().await;
    let data = run(
        &env,
        r#"query {
            allUsers(first: 1) {
                nodes {
                    postsByAuthorId(first: 1) { nodes { headline } }
                    ...Posts
                    postsByAuthorId(first: 1) { totalCount edges { node { headline } } }
                    postsByAuthorId(first: 1) { edges { cursor node { author: userByAuthorId { username } } } }
                }
                nodes { username }
            }
            allPosts(first: 1) { nodes { userByAuthorId { username } userByAuthorId { rowId } } }
        }
        fragment Posts on User { postsByAuthorId(first: 1) { nodes { rowId } } }"#,
    )
    .await;
    assert_eq!(
        data["allUsers"]["nodes"],
        json!([{
            "postsByAuthorId": {
                "nodes": [{ "headline": "Analytical engines", "rowId": 1 }],
                "totalCount": 2,
                "edges": [{
                    "node": { "headline": "Analytical engines", "author": { "username": "ada" } },
                    "cursor": "offset:0"
                }]
            },
            "username": "ada"
        }])
    );
    assert_eq!(
        data["allPosts"]["nodes"][0]["userByAuthorId"]["username"],
        "ada"
    );
}

#[tokio::test]
async fn aliases_longer_than_an_identifier_are_kept_whole() {
    let env = env().await;
    let alias = format!("a{}", "b".repeat(70));
    let data = run(
        &env,
        &format!("{{ allUsers(first: 1) {{ nodes {{ {alias}: username short: username }} }} }}"),
    )
    .await;
    assert_eq!(
        data["allUsers"]["nodes"],
        json!([{ alias.as_str(): "ada", "short": "ada" }])
    );
}

#[tokio::test]
async fn relation_filters_quantify_over_every_row_and_existence() {
    let env = schema_with_filter(FilterConfig {
        relations: true,
        ..FilterConfig::default()
    })
    .await;
    // Ada wrote posts 1 and 2, Linus post 3 and Grace post 4. Grace has no profile.
    for (filter, expected) in [
        (
            "{ postsByAuthorId: { every: { rowId: { greaterThan: 2 } } } }",
            vec!["linus", "grace"],
        ),
        (
            "{ postsByAuthorId: { some: { rowId: { lessThan: 4 } }, none: { rowId: { equalTo: 2 } } } }",
            vec!["linus"],
        ),
        ("{ profileByUserIdExists: false }", vec!["grace"]),
        ("{ profileByUserIdExists: true }", vec!["ada", "linus"]),
        (
            r#"{ or: [{ username: { equalTo: "ada" } }, { not: { profileByUserIdExists: true } }] }"#,
            vec!["ada", "grace"],
        ),
    ] {
        let data = run(
            &env,
            &format!(
                "{{ allUsers(orderBy: [ROW_ID_ASC], filter: {filter}) {{ nodes {{ username }} }} }}"
            ),
        )
        .await;
        let names: Vec<&str> = data["allUsers"]["nodes"]
            .as_array()
            .expect("nodes")
            .iter()
            .filter_map(|n| n["username"].as_str())
            .collect();
        assert_eq!(names, expected, "{filter}");
    }
}

#[tokio::test]
async fn nulls_at_every_level_of_a_filter_are_refused_or_ignored() {
    let filters = [
        "{ username: null }",
        "{ and: null }",
        "{ or: [null] }",
        "{ not: null }",
        "{ postsByAuthorId: null }",
        "{ postsByAuthorId: { some: null } }",
        "{ profileByUserIdExists: null }",
    ];
    let config = FilterConfig {
        relations: true,
        ..FilterConfig::default()
    };
    let strict = schema_with_filter(config.clone()).await;
    let lenient = schema_with_filter(FilterConfig {
        allow_null_input: true,
        allow_empty_object_input: true,
        ..config
    })
    .await;
    for filter in filters {
        let query = format!("{{ allUsers(filter: {filter}) {{ totalCount }} }}");
        let refused = strict
            .schema
            .execute(Request::new(&query).data(strict.db.clone()))
            .await;
        assert!(!refused.errors.is_empty(), "expected an error for {filter}");
        // `or: [null]` is not valid GraphQL for a list of non-null filters, whatever the options.
        if filter != "{ or: [null] }" {
            let data = run(&lenient, &query).await;
            assert_eq!(data["allUsers"]["totalCount"], 3, "{filter}");
        }
    }
}

#[tokio::test]
async fn comparisons_cover_every_operator() {
    let env = env().await;
    for (filter, expected) in [
        ("{ rowId: { notEqualTo: 2 } }", vec![1, 3]),
        ("{ rowId: { in: [1, 3] } }", vec![1, 3]),
        ("{ rowId: { notIn: [1, 3] } }", vec![2]),
        ("{ rowId: { in: [] } }", vec![]),
        ("{ rowId: { notIn: [] } }", vec![1, 2, 3]),
        ("{ rowId: { lessThan: 2 } }", vec![1]),
        ("{ rowId: { lessThanOrEqualTo: 2 } }", vec![1, 2]),
        ("{ rowId: { greaterThanOrEqualTo: 2 } }", vec![2, 3]),
        ("{ address: { isNull: false } }", vec![1, 2, 3]),
        ("{ span: { isNull: true } }", vec![3]),
        (
            "{ span: { notDistinctFrom: { start: { value: 1, inclusive: true }, end: { value: 5, inclusive: false } } } }",
            vec![1],
        ),
        ("{ or: [] }", vec![]),
        ("{ and: [] }", vec![1, 2, 3]),
    ] {
        assert_eq!(catalog_ids(&env, filter).await, expected, "{filter}");
    }
}

#[tokio::test]
async fn list_completion_leaves_what_it_does_not_handle_to_the_executor() {
    let env = env().await;
    // Directives and conditions on an interface make the executor resolve the list. Both paths must
    // give the same rows, so each query is compared with its plain form.
    let plain = run(
        &env,
        "{ allUsers { nodes { username profileByUserId { bio } } } }",
    )
    .await;
    // Grace has no profile, so a null object is completed too.
    assert_eq!(
        plain["allUsers"]["nodes"][2]["profileByUserId"],
        json!(null)
    );
    for selection in [
        "username @include(if: true) profileByUserId { bio }",
        "username profileByUserId { bio @skip(if: false) }",
        "... on Node { ... on User { username } } profileByUserId { bio }",
        "... @include(if: true) { username } profileByUserId { bio }",
        "... { username } ...F",
        "username ...F @include(if: true)",
        "username ...N",
    ] {
        let query = format!(
            "query {{ allUsers {{ nodes {{ {selection} }} }} }} {}",
            match selection {
                s if s.contains("...F") => "fragment F on User { profileByUserId { bio } }",
                s if s.contains("...N") =>
                    "fragment N on Node { ... on User { profileByUserId { bio } } }",
                _ => "",
            }
        );
        assert_eq!(run(&env, &query).await, plain, "{selection}");
    }
}
