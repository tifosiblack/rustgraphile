//! Object fields of plugins read the columns they require, and plugins read through the request's
//! connection without writing.

#[allow(dead_code)]
mod common;

use std::sync::Arc;

use async_graphql::dynamic::{Field, FieldFuture, FieldValue};
use async_graphql::{Request, Value};
use common::{TestDb, client, introspect_schemas};
use rustgraphile_model::{Model, ModelResource, V5Inflector, build};
use rustgraphile_schema::{
    Database, Plugin, SchemaOptions, build_schema, execute_json, field_from_sdl, query_json,
    required_row,
};
use serde_json::json;

/// `User.badge(prefix:)`, computed from the columns in the first field.
#[derive(Debug)]
struct Badge(&'static [&'static str]);

impl Plugin for Badge {
    fn name(&self) -> &'static str {
        "badge"
    }

    fn object_fields(&self, _: &Model, resource: &ModelResource) -> Vec<(String, Field)> {
        if resource.table != "users" {
            return Vec::new();
        }
        let field = field_from_sdl(r#"badge(prefix: String! = "@"): String!"#, |ctx| {
            FieldFuture::new(async move {
                let prefix = ctx.args.try_get("prefix")?.string()?.to_owned();
                let row = required_row(&ctx).cloned().unwrap_or(Value::Null);
                Ok(Some(FieldValue::value(format!("{prefix}{row}"))))
            })
        });
        vec![("badge".to_owned(), field.expect("valid SDL"))]
    }

    fn required_columns(&self, _: &Model, _: &ModelResource, _: &str) -> Vec<String> {
        self.0.iter().map(|column| (*column).to_owned()).collect()
    }
}

async fn schema(plugin: Badge) -> Result<async_graphql::dynamic::Schema, String> {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let mut options = SchemaOptions::default();
    options.apply(Arc::new(plugin));
    build_schema(model, &options).map_err(|err| err.to_string())
}

async fn data(schema: &async_graphql::dynamic::Schema, query: &str) -> serde_json::Value {
    let db: Arc<dyn Database> = Arc::new(TestDb(client().await));
    let response = schema.execute(Request::new(query).data(db)).await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    response.data.into_json().expect("json")
}

#[tokio::test]
async fn object_fields_get_their_columns_under_every_alias() {
    let schema = schema(Badge(&["id", "username"])).await.expect("schema");
    assert_eq!(
        data(
            &schema,
            r#"{ allUsers(first: 1) { nodes { a: badge b: badge(prefix: "") } } }"#
        )
        .await,
        json!({ "allUsers": { "nodes": [{
            "a": r#"@{id: 1, username: "ada"}"#,
            "b": r#"{id: 1, username: "ada"}"#,
        }] } })
    );
}

#[tokio::test]
async fn object_fields_without_columns_resolve_too() {
    let schema = schema(Badge(&[])).await.expect("schema");
    assert_eq!(
        data(&schema, "{ userByRowId(rowId: 1) { badge } }").await,
        json!({ "userByRowId": { "badge": "@{}" } })
    );
}

#[tokio::test]
async fn a_required_column_must_exist() {
    let err = schema(Badge(&["nope"])).await.expect_err("unknown column");
    assert!(err.contains("reads column `nope`"), "{err}");
}

#[tokio::test]
async fn reads_leave_a_transaction_usable_and_unchanged() {
    let db = TestDb(client().await);
    db.client().batch_execute("BEGIN").await.expect("begin");
    let ids = [json!([1, 2])];
    let (rows, failed, written) = tokio::join!(
        query_json(&db, "SELECT $1::int[] AS ids", &ids),
        query_json(&db, "SELECT 1 / 0", &[]),
        query_json(&db, "SELECT nextval('tags_id_seq')", &[]),
    );
    assert_eq!(rows.expect("rows"), json!([{ "ids": [1, 2] }]));
    assert_eq!(failed.expect_err("fails").code.as_deref(), Some("22012"));
    // read_only_sql_transaction
    assert_eq!(written.expect_err("fails").code.as_deref(), Some("25006"));
    let row = db
        .client()
        .query_one("SELECT current_setting('transaction_read_only')", &[])
        .await
        .expect("the transaction is usable");
    assert_eq!(row.get::<_, &str>(0), "off");
}

/// A connection without a transaction, as a WebSocket has.
struct Session(tokio_postgres::Client);

impl Database for Session {
    fn client(&self) -> &tokio_postgres::Client {
        &self.0
    }

    fn in_transaction(&self) -> bool {
        false
    }
}

#[tokio::test]
async fn writes_need_a_transaction_and_survive_a_failed_statement() {
    let refused = execute_json(&Session(client().await), "DELETE FROM tags", &[]).await;
    let message = refused.expect_err("no transaction").to_string();
    assert!(message.contains("no transaction to write in"), "{message}");

    let db = TestDb(client().await);
    db.client().batch_execute("BEGIN").await.expect("begin");
    let insert = "INSERT INTO tags (name) VALUES ($1) RETURNING name;";
    let name = [json!("execute-json")];
    let added = execute_json(&db, insert, &name).await.expect("insert");
    assert_eq!(added, json!([{ "name": "execute-json" }]));
    // unique_violation
    let failed = execute_json(&db, insert, &name).await;
    assert_eq!(failed.expect_err("fails").code.as_deref(), Some("23505"));
    let removed = execute_json(&db, "DELETE FROM tags WHERE name = $1", &name).await;
    assert_eq!(removed.expect("delete"), json!([]));
    db.client()
        .batch_execute("ROLLBACK")
        .await
        .expect("rollback");
}
