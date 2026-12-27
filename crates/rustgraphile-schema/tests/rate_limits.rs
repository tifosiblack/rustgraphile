//! Rate limits on root fields. Each test runs in a transaction that is rolled back.

mod common;

use std::sync::Arc;

use async_graphql::Request;
use common::{TestDb, client, introspect_schemas};
use rustgraphile_model::{Model, V5Inflector, build};
use rustgraphile_schema::{
    ClientInfo, Database, Limit, RateLimitsOptions, SchemaOptions, build_schema, ensure_table,
};
use serde_json::Value;

async fn schema_and_db() -> (async_graphql::dynamic::Schema, Arc<dyn Database>) {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let options = SchemaOptions {
        rate_limits: Some(RateLimitsOptions {
            unauthenticated: Some(Limit {
                max: 2,
                duration_s: 60,
            }),
            ..RateLimitsOptions::default()
        }),
        ..SchemaOptions::default()
    };
    let schema = build_schema(model, &options).expect("schema");
    let client = client().await;
    client.batch_execute("BEGIN").await.expect("begin");
    ensure_table(&client, "rate_limits").await.expect("table");
    (schema, Arc::new(TestDb(client)))
}

/// Runs `query` as a request from `ip`, with its own client info, as the server does.
async fn request(
    schema: &async_graphql::dynamic::Schema,
    db: &Arc<dyn Database>,
    ip: &str,
    query: &str,
) -> async_graphql::Response {
    let info = ClientInfo::new(Some(ip.to_owned()), None);
    schema
        .execute(Request::new(query).data(db.clone()).data(info))
        .await
}

#[tokio::test]
async fn requests_beyond_the_window_budget_fail_with_429_per_client() {
    let (schema, db) = schema_and_db().await;
    let query = "{ allUsers { totalCount } }";

    assert!(
        request(&schema, &db, "10.0.0.1", query)
            .await
            .errors
            .is_empty()
    );
    assert!(
        request(&schema, &db, "10.0.0.1", query)
            .await
            .errors
            .is_empty()
    );

    let blocked = request(&schema, &db, "10.0.0.1", query).await;
    assert_eq!(blocked.errors.len(), 1, "{:?}", blocked.errors);
    assert!(
        blocked.errors[0]
            .message
            .contains("exceeded the \"unauthenticated\" rate limit for \"Query.allUsers\""),
        "{}",
        blocked.errors[0].message
    );
    let error: Value = serde_json::to_value(&blocked.errors[0]).expect("json");
    assert_eq!(error["extensions"]["statusCode"], 429);

    // Another client has its own budget.
    assert!(
        request(&schema, &db, "10.0.0.2", query)
            .await
            .errors
            .is_empty()
    );

    db.client()
        .batch_execute("ROLLBACK")
        .await
        .expect("rollback");
}

#[tokio::test]
async fn a_rule_counts_once_per_request_however_many_times_its_field_appears() {
    let (schema, db) = schema_and_db().await;
    let query = "{ a: allUsers { totalCount } b: allUsers { totalCount } }";

    // The two aliases are one root field, so the first request spends one point, not two.
    assert!(
        request(&schema, &db, "10.0.0.3", query)
            .await
            .errors
            .is_empty()
    );
    assert!(
        request(&schema, &db, "10.0.0.3", query)
            .await
            .errors
            .is_empty()
    );
    assert_eq!(
        request(&schema, &db, "10.0.0.3", query).await.errors.len(),
        1
    );

    db.client()
        .batch_execute("ROLLBACK")
        .await
        .expect("rollback");
}

/// The fixture model with one rate limit tag on the `posts` table and one on its title.
async fn tagged_model(table: &str, column: &str) -> Model {
    let intro = introspect_schemas(&["public"]).await;
    let mut model = build(&intro, &V5Inflector).expect("model");
    let posts = model
        .resources
        .iter_mut()
        .find(|r| r.table == "posts")
        .expect("posts");
    posts.rate_limits = vec![table.to_owned()];
    posts
        .fields
        .iter_mut()
        .find(|f| f.column == "title")
        .expect("title")
        .rate_limits = vec![column.to_owned()];
    model
}

#[tokio::test]
async fn tagged_limits_count_authenticated_requests_per_user() {
    let model = tagged_model(
        "connection:authenticated:2/60s",
        "field:authenticated:1/60s",
    )
    .await;
    let options = SchemaOptions {
        rate_limits: Some(RateLimitsOptions::default()),
        ..SchemaOptions::default()
    };
    let schema = build_schema(Arc::new(model), &options).expect("schema");
    let client = client().await;
    client.batch_execute("BEGIN").await.expect("begin");
    ensure_table(&client, "rate_limits").await.expect("table");
    let db: Arc<dyn Database> = Arc::new(TestDb(client));
    let send = |user: &'static str, query: &'static str| {
        let (schema, db) = (schema.clone(), db.clone());
        async move {
            let info = ClientInfo::new(Some("10.0.0.1".to_owned()), Some(user.to_owned()));
            let response = schema
                .execute(Request::new(query).data(db).data(info))
                .await;
            response
                .errors
                .first()
                .map(|e| e.message.clone())
                .unwrap_or_default()
        }
    };

    // The column allows one request, although its field is read for several rows.
    let titles = "{ allPosts { nodes { headline } } }";
    assert_eq!(send("1", titles).await, "");
    let blocked = send("1", titles).await;
    assert!(
        blocked.contains("You (1)") && blocked.contains("\"Post.headline\""),
        "{blocked}"
    );
    // Those two requests spent the budget of the connection.
    let blocked = send("1", "{ allPosts { totalCount } }").await;
    assert!(blocked.contains("\"Query.allPosts\""), "{blocked}");
    // Another user behind the same address has a budget of its own.
    assert_eq!(send("2", titles).await, "");

    db.client()
        .batch_execute("ROLLBACK")
        .await
        .expect("rollback");
}

#[tokio::test]
async fn misplaced_limits_and_bad_table_names_fail_the_schema_build() {
    let limits = |table_name: &str| SchemaOptions {
        rate_limits: Some(RateLimitsOptions {
            table_name: table_name.to_owned(),
            ..RateLimitsOptions::default()
        }),
        ..SchemaOptions::default()
    };
    let field = "field:authenticated:1/60s";
    let create = "create:authenticated:1/60s";
    for (table, column, name, message) in [
        (
            field,
            field,
            "rate_limits",
            "`field` limits belong on columns",
        ),
        (create, create, "rate_limits", "only `field` limits belong"),
        (create, field, "rate limits", "may only contain letters"),
    ] {
        let model = Arc::new(tagged_model(table, column).await);
        let Err(err) = build_schema(model, &limits(name)) else {
            panic!("expected an error: {message}");
        };
        assert!(err.to_string().contains(message), "{err}");
    }
}
