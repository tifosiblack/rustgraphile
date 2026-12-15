//! Write planners against the fixture database. Each test runs in a transaction
//! that is rolled back, so the fixture data is left unchanged.

mod common;

use common::introspect_schemas;
use rustgraphile_model::{V5Inflector, build};
use rustgraphile_sql::{
    Assignment, ExecError, Param, PlanError, Selection, execute, plan_create, plan_delete,
    plan_update,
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

fn text(column: &str, pg_type: &str, value: &str) -> Assignment {
    Assignment {
        column: column.to_owned(),
        pg_type: pg_type.to_owned(),
        value: Param::Text(value.to_owned()),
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
    client.batch_execute("BEGIN").await.expect("begin");
    (model, client)
}

async fn rollback(client: &tokio_postgres::Client) {
    client.batch_execute("ROLLBACK").await.expect("rollback");
}

fn user_payload(children: Vec<Selection>) -> Vec<Selection> {
    vec![sel("user", children)]
}

#[tokio::test]
async fn create_inserts_the_row_and_returns_it_in_the_payload() {
    let (model, client) = setup().await;
    let query = plan_create(
        &model,
        "public",
        "users",
        "user",
        &[
            text("username", "text", "zoe"),
            text("email", "email_address", "zoe@example.com"),
        ],
        &user_payload(vec![sel("username", vec![]), sel("id", vec![])]),
    )
    .unwrap();
    let data: Value = execute(&client, &query).await.unwrap().unwrap();
    assert_eq!(data["user"]["username"], "zoe");
    assert!(data["user"]["id"].is_string());

    let count: i64 = client
        .query_one("SELECT count(*) FROM users", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(count, 4, "the insert is visible inside the transaction");
    rollback(&client).await;
}

#[tokio::test]
async fn array_and_default_columns_are_bound_with_casts() {
    let (model, client) = setup().await;
    let query = plan_create(
        &model,
        "public",
        "users",
        "user",
        &[
            text("username", "text", "arr"),
            text("email", "email_address", "arr@example.com"),
            text("tags", "text[]", "{admin,\"quoted\"}"),
        ],
        &user_payload(vec![sel("tags", vec![])]),
    )
    .unwrap();
    let data = execute(&client, &query).await.unwrap().unwrap();
    assert_eq!(data["user"]["tags"], json!(["admin", "quoted"]));
    rollback(&client).await;
}

#[tokio::test]
async fn update_changes_only_the_assigned_columns() {
    let (model, client) = setup().await;
    let query = plan_update(
        &model,
        "public",
        "users",
        "user",
        &[text("id", "integer", "2")],
        &[text("username", "text", "linus2")],
        &user_payload(vec![sel("username", vec![]), sel("email", vec![])]),
    )
    .unwrap();
    let data = execute(&client, &query).await.unwrap().unwrap();
    assert_eq!(data["user"]["username"], "linus2");
    assert_eq!(data["user"]["email"], "linus@example.com");
    rollback(&client).await;
}

#[tokio::test]
async fn null_assignments_set_nullable_columns() {
    let (model, client) = setup().await;
    let query = plan_update(
        &model,
        "public",
        "profiles",
        "profile",
        &[text("user_id", "integer", "1")],
        &[Assignment {
            column: "bio".into(),
            pg_type: "text".into(),
            value: Param::Null,
        }],
        &[sel("profile", vec![sel("bio", vec![])])],
    )
    .unwrap();
    let data = execute(&client, &query).await.unwrap().unwrap();
    assert!(data["profile"]["bio"].is_null());
    rollback(&client).await;
}

#[tokio::test]
async fn update_without_assignments_returns_the_row_unchanged() {
    let (model, client) = setup().await;
    let query = plan_update(
        &model,
        "public",
        "users",
        "user",
        &[text("id", "integer", "3")],
        &[],
        &user_payload(vec![sel("username", vec![])]),
    )
    .unwrap();
    let data = execute(&client, &query).await.unwrap().unwrap();
    assert_eq!(data["user"]["username"], "grace");
    rollback(&client).await;
}

#[tokio::test]
async fn update_of_a_missing_row_returns_null() {
    let (model, client) = setup().await;
    let query = plan_update(
        &model,
        "public",
        "users",
        "user",
        &[text("id", "integer", "99")],
        &[text("username", "text", "nobody")],
        &user_payload(vec![sel("username", vec![])]),
    )
    .unwrap();
    assert_eq!(execute(&client, &query).await.unwrap(), None);
    rollback(&client).await;
}

#[tokio::test]
async fn delete_returns_the_removed_row_and_its_node_id() {
    let (model, client) = setup().await;
    let query = plan_delete(
        &model,
        "public",
        "users",
        "user",
        "deletedUserId",
        &[text("id", "integer", "3")],
        &[
            sel("deletedUserId", vec![]),
            sel("user", vec![sel("username", vec![])]),
        ],
    )
    .unwrap();
    let data = execute(&client, &query).await.unwrap().unwrap();
    assert_eq!(data["user"]["username"], "grace");
    assert!(data["deletedUserId"].is_string());

    let remaining: i64 = client
        .query_one("SELECT count(*) FROM users", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(remaining, 2);
    rollback(&client).await;
}

#[tokio::test]
async fn constraint_violations_carry_sqlstate_and_constraint_name() {
    let (model, client) = setup().await;
    let query = plan_create(
        &model,
        "public",
        "users",
        "user",
        &[
            text("username", "text", "ada"),
            text("email", "email_address", "dup@example.com"),
        ],
        &user_payload(vec![sel("username", vec![])]),
    )
    .unwrap();
    let err = execute(&client, &query).await.unwrap_err();
    let ExecError::Db(db) = err;
    assert_eq!(db.code.as_deref(), Some("23505"));
    assert_eq!(db.constraint.as_deref(), Some("users_username_key"));
    rollback(&client).await;
}

#[tokio::test]
async fn unknown_payload_fields_are_plan_errors() {
    let (model, _client) = setup().await;
    let err = plan_create(
        &model,
        "public",
        "users",
        "user",
        &[],
        &[sel("nope", vec![])],
    )
    .unwrap_err();
    assert!(matches!(err, PlanError::UnknownField { ref field, .. } if field == "nope"));
}
