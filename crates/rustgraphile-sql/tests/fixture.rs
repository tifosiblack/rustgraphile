//! Plans and executes read queries against the fixture database.

mod common;

use common::introspect_schemas;
use rustgraphile_model::{V5Inflector, build};
use rustgraphile_sql::{
    ConnectionArgs, Filter, Op, OrderKey, Page, Param, PlanError, Position, Quantifier, Selection,
    execute, plan_by_key, plan_connection, plan_connection_with,
};
use serde_json::{Value, json};

fn sel(field: &str, children: Vec<Selection>) -> Selection {
    Selection {
        response_key: field.to_owned(),
        field: field.to_owned(),
        children,
        args: None,
        call: Vec::new(),
    }
}

async fn setup() -> (rustgraphile_model::Model, tokio_postgres::Client) {
    let intro = introspect_schemas(&["public"]).await;
    let model = build(&intro, &V5Inflector).expect("model");
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL");
    let (client, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .expect("connect");
    tokio::spawn(async move {
        let _ = connection.await;
    });
    (model, client)
}

fn page_info() -> Selection {
    sel(
        "pageInfo",
        vec![
            sel("hasNextPage", vec![]),
            sel("hasPreviousPage", vec![]),
            sel("startCursor", vec![]),
            sel("endCursor", vec![]),
        ],
    )
}

#[tokio::test]
async fn connection_pages_with_cursors_and_page_info() {
    let (model, client) = setup().await;
    let selection = vec![
        sel("totalCount", vec![]),
        sel(
            "nodes",
            vec![sel("username", vec![]), sel("createdAt", vec![])],
        ),
        sel(
            "edges",
            vec![
                sel("cursor", vec![]),
                sel("node", vec![sel("username", vec![])]),
            ],
        ),
        page_info(),
    ];

    let query = plan_connection(
        &model,
        "public",
        "users",
        Page {
            limit: Some(2),
            offset: Position::Start(0),
            ..Default::default()
        },
        &selection,
    )
    .expect("plan");
    let data = execute(&client, &query).await.expect("run").expect("row");

    assert_eq!(data["totalCount"], 3);
    assert_eq!(data["nodes"][0]["username"], "ada");
    assert_eq!(data["nodes"][1]["username"], "linus");
    assert!(data["nodes"][0]["createdAt"].is_string());
    assert_eq!(data["edges"][1]["cursor"], "offset:1");
    assert_eq!(data["edges"][1]["node"]["username"], "linus");
    assert_eq!(data["pageInfo"]["hasNextPage"], true);
    assert_eq!(data["pageInfo"]["hasPreviousPage"], false);
    assert_eq!(data["pageInfo"]["startCursor"], "offset:0");
    assert_eq!(data["pageInfo"]["endCursor"], "offset:1");
}

#[tokio::test]
async fn offset_pages_report_previous_and_no_next() {
    let (model, client) = setup().await;
    let selection = vec![sel("nodes", vec![sel("username", vec![])]), page_info()];
    let query = plan_connection(
        &model,
        "public",
        "users",
        Page {
            limit: Some(5),
            offset: Position::Start(2),
            ..Default::default()
        },
        &selection,
    )
    .expect("plan");
    let data = execute(&client, &query).await.unwrap().unwrap();

    assert_eq!(data["nodes"], json!([{ "username": "grace" }]));
    assert_eq!(data["pageInfo"]["hasNextPage"], false);
    assert_eq!(data["pageInfo"]["hasPreviousPage"], true);
    assert_eq!(data["pageInfo"]["startCursor"], "offset:2");
}

#[tokio::test]
async fn forward_and_backward_relations_are_nested_in_one_statement() {
    let (model, client) = setup().await;
    let selection = vec![sel(
        "nodes",
        vec![
            sel("username", vec![]),
            sel(
                "postsByAuthorId",
                vec![
                    sel("totalCount", vec![]),
                    sel("nodes", vec![sel("headline", vec![])]),
                ],
            ),
            sel("profileByUserId", vec![sel("bio", vec![])]),
        ],
    )];
    let query = plan_connection(&model, "public", "users", Page::default(), &selection).unwrap();
    let data = execute(&client, &query).await.unwrap().unwrap();

    assert_eq!(data["nodes"][0]["username"], "ada");
    assert_eq!(data["nodes"][0]["postsByAuthorId"]["totalCount"], 2);
    assert_eq!(
        data["nodes"][2]["postsByAuthorId"]["nodes"][0]["headline"],
        "Compilers"
    );
    assert_eq!(
        data["nodes"][0]["profileByUserId"]["bio"],
        "First programmer"
    );
    assert!(data["nodes"][2]["profileByUserId"].is_null());
}

#[tokio::test]
async fn forward_relation_resolves_the_parent_row() {
    let (model, client) = setup().await;
    let selection = vec![sel(
        "nodes",
        vec![
            sel("headline", vec![]),
            sel("userByAuthorId", vec![sel("username", vec![])]),
        ],
    )];
    let query = plan_connection(&model, "public", "posts", Page::default(), &selection).unwrap();
    let data = execute(&client, &query).await.unwrap().unwrap();
    assert_eq!(data["nodes"][0]["userByAuthorId"]["username"], "ada");
    assert_eq!(data["nodes"][2]["userByAuthorId"]["username"], "linus");
}

#[tokio::test]
async fn lookup_by_key_returns_the_row_or_null() {
    let (model, client) = setup().await;
    let selection = vec![sel("username", vec![]), sel("id", vec![])];

    let found = plan_by_key(
        &model,
        "public",
        "users",
        &["id".to_owned()],
        vec![Param::Int(2)],
        &selection,
    )
    .unwrap();
    let row = execute(&client, &found).await.unwrap().unwrap();
    assert_eq!(row["username"], "linus");
    assert_eq!(
        base64_decode(row["id"].as_str().unwrap()),
        json!(["User", 2])
    );

    let by_name = plan_by_key(
        &model,
        "public",
        "users",
        &["username".to_owned()],
        vec![Param::Text("grace".into())],
        &selection,
    )
    .unwrap();
    assert_eq!(
        execute(&client, &by_name).await.unwrap().unwrap()["username"],
        "grace"
    );

    let missing = plan_by_key(
        &model,
        "public",
        "users",
        &["id".to_owned()],
        vec![Param::Int(99)],
        &selection,
    )
    .unwrap();
    assert_eq!(execute(&client, &missing).await.unwrap(), None);
}

#[tokio::test]
async fn enums_and_bigints_are_serialized() {
    let (model, client) = setup().await;
    let posts = plan_connection(
        &model,
        "public",
        "posts",
        Page {
            limit: Some(1),
            offset: Position::Start(0),
            ..Default::default()
        },
        &[sel(
            "nodes",
            vec![sel("headline", vec![]), sel("status", vec![])],
        )],
    )
    .unwrap();
    let data = execute(&client, &posts).await.unwrap().unwrap();
    assert_eq!(data["nodes"][0]["status"], "PUBLISHED");

    let counts = plan_connection(
        &model,
        "public",
        "post_counts",
        Page::default(),
        &[sel("nodes", vec![sel("total", vec![])])],
    )
    .unwrap();
    let data = execute(&client, &counts).await.unwrap().unwrap();
    // A materialized view has no primary key, so row order is unspecified.
    let totals: Vec<&Value> = data["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| &n["total"])
        .collect();
    assert!(
        totals.contains(&&json!("2")),
        "bigint is returned as a string"
    );
}

#[tokio::test]
async fn unknown_fields_and_resources_are_plan_errors() {
    let (model, _client) = setup().await;
    let err = plan_connection(
        &model,
        "public",
        "users",
        Page::default(),
        &[sel("nodes", vec![sel("doesNotExist", vec![])])],
    )
    .unwrap_err();
    assert!(matches!(err, PlanError::UnknownField { ref field, .. } if field == "doesNotExist"));

    let err = plan_connection(&model, "public", "nope", Page::default(), &[]).unwrap_err();
    assert!(matches!(err, PlanError::UnknownResource { .. }));
}

#[tokio::test]
async fn out_of_range_pages_produce_empty_connections() {
    let (model, client) = setup().await;
    let query = plan_connection(
        &model,
        "public",
        "users",
        Page {
            limit: Some(10),
            offset: Position::Start(50),
            ..Default::default()
        },
        &[
            sel("nodes", vec![sel("username", vec![])]),
            sel("totalCount", vec![]),
            page_info(),
        ],
    )
    .unwrap();
    let data: Value = execute(&client, &query).await.unwrap().unwrap();
    assert_eq!(data["nodes"], json!([]));
    assert_eq!(data["totalCount"], 3);
    assert!(data["pageInfo"]["startCursor"].is_null());
}

fn base64_decode(text: &str) -> Value {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(text)
        .expect("base64");
    serde_json::from_slice(&bytes).expect("json")
}

fn usernames(data: &Value) -> Vec<&str> {
    data["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .map(|n| n["username"].as_str().expect("username"))
        .collect()
}

fn username_connection() -> Vec<Selection> {
    vec![
        sel("totalCount", vec![]),
        sel("nodes", vec![sel("username", vec![])]),
    ]
}

#[tokio::test]
async fn connection_filters_orders_and_counts_consistently() {
    let (model, client) = setup().await;
    let args = ConnectionArgs {
        page: Page::default(),
        grouping: None,
        include_archived: Default::default(),
        filter: Some(Filter::Compare {
            column: "username".into(),
            pg_type: "text".into(),
            op: Op::In,
            values: vec![Param::Text("ada".into()), Param::Text("grace".into())],
        }),
        order: vec![OrderKey {
            column: "username".into(),
            descending: true,
            related: None,
        }],
    };
    let query = plan_connection_with(&model, "public", "users", &args, &username_connection())
        .expect("plan");
    let data = execute(&client, &query).await.expect("run").expect("row");

    assert_eq!(data["totalCount"], 2);
    assert_eq!(usernames(&data), vec!["grace", "ada"]);
}

#[tokio::test]
async fn connection_supports_negated_case_insensitive_patterns() {
    let (model, client) = setup().await;
    let args = ConnectionArgs {
        filter: Some(Filter::Not(Box::new(Filter::Compare {
            column: "username".into(),
            pg_type: "text".into(),
            op: Op::ILike,
            values: vec![Param::Text("L%".into())],
        }))),
        ..ConnectionArgs::default()
    };
    let query = plan_connection_with(&model, "public", "users", &args, &username_connection())
        .expect("plan");
    let data = execute(&client, &query).await.expect("run").expect("row");

    assert_eq!(data["totalCount"], 2);
    assert_eq!(usernames(&data), vec!["ada", "grace"]);
}

#[tokio::test]
async fn connection_rejects_unknown_columns_and_bad_arity() {
    let (model, _client) = setup().await;
    let bad_order = ConnectionArgs {
        order: vec![OrderKey {
            column: "nope".into(),
            descending: false,
            related: None,
        }],
        ..ConnectionArgs::default()
    };
    assert!(matches!(
        plan_connection_with(&model, "public", "users", &bad_order, &[]),
        Err(PlanError::UnknownColumn { .. })
    ));

    let bad_filter = ConnectionArgs {
        filter: Some(Filter::Compare {
            column: "username".into(),
            pg_type: "text".into(),
            op: Op::Equal,
            values: vec![],
        }),
        ..ConnectionArgs::default()
    };
    assert!(matches!(
        plan_connection_with(&model, "public", "users", &bad_filter, &[]),
        Err(PlanError::InvalidFilter(_))
    ));
}

#[tokio::test]
async fn related_filters_match_by_quantifier() {
    let (model, client) = setup().await;
    let users = model.resource("public", "users").expect("users");
    let relation = users
        .relations
        .iter()
        .find(|r| r.field_name == "postsByAuthorId")
        .expect("postsByAuthorId");
    let pairs: Vec<(String, String)> = relation
        .local_columns
        .iter()
        .cloned()
        .zip(relation.target_columns.iter().cloned())
        .collect();
    let git_title = Filter::Compare {
        column: "title".into(),
        pg_type: "text".into(),
        op: Op::ILike,
        values: vec![Param::Text("%git%".into())],
    };
    let related = |quantifier, inner| Filter::Related {
        schema: "public".into(),
        table: "posts".into(),
        pairs: pairs.clone(),
        quantifier,
        inner: Box::new(inner),
    };

    let cases = [
        (Quantifier::Any, vec!["linus"]),
        (Quantifier::NoneOf, vec!["ada", "grace"]),
        (Quantifier::Every, vec!["linus"]),
    ];
    for (quantifier, expected) in cases {
        let args = ConnectionArgs {
            filter: Some(related(quantifier, git_title.clone())),
            ..ConnectionArgs::default()
        };
        let query = plan_connection_with(&model, "public", "users", &args, &username_connection())
            .expect("plan");
        let data = execute(&client, &query).await.expect("run").expect("row");
        assert_eq!(usernames(&data), expected, "{quantifier:?}");
    }
}

/// Usual page sizes are part of the statement, so PostgreSQL can reuse its plan. Any other size is a
/// parameter: otherwise a client could prepare one statement per size.
#[tokio::test]
async fn only_usual_page_sizes_are_written_into_the_statement() {
    let (model, _client) = setup().await;
    let selection = vec![sel("nodes", vec![sel("username", vec![])])];
    let plan = |limit: i64, offset: i64| {
        let page = Page {
            limit: Some(limit),
            offset: Position::Start(offset),
            ..Default::default()
        };
        plan_connection(&model, "public", "users", page, &selection).expect("plan")
    };
    for (limit, offset, params) in [
        (50, 0, vec![]),
        (1000, 0, vec![]),
        (101, 0, vec![Param::Int(101)]),
        (1050, 0, vec![Param::Int(1050)]),
        (50, 7, vec![Param::Int(7)]),
    ] {
        assert_eq!(plan(limit, offset).params, params, "{limit} from {offset}");
    }
    assert!(!plan(50, 0).sql.contains("row_number"));
}
