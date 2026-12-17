use std::sync::Arc;
use std::time::Duration;

use custom_plugin::{DifferentFrom, Heartbeat, HideTable, RowChanges, ServerVersion};
use rustgraphile_introspect::{connect, introspect};
use rustgraphile_model::{
    IndexPolicy, ModelPlugin, V5Inflector, build_with_plugins, prepare_introspection,
};
use rustgraphile_schema::async_graphql::Request;
use rustgraphile_schema::async_graphql::futures_util::StreamExt;
use rustgraphile_schema::filter::FilterConfig;
use rustgraphile_schema::{Database, RowChange, SchemaOptions, build_schema};
use serde_json::json;

fn database_url() -> String {
    std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://postgres:postgres@localhost:55432/rustgraphile".to_owned())
}

/// A connection for subscription resolvers, as the server gives each WebSocket.
struct Db(tokio_postgres::Client);

impl Database for Db {
    fn client(&self) -> &tokio_postgres::Client {
        &self.0
    }
}

#[tokio::test]
async fn external_plugins_reach_the_model_the_schema_and_the_filters() {
    let mut client = connect(&database_url()).await.expect("connect");
    let mut intro = introspect(&mut client, &["public".to_owned()])
        .await
        .expect("introspect");

    let model_plugins: Vec<Arc<dyn ModelPlugin>> = vec![Arc::new(HideTable("articles"))];
    prepare_introspection(&mut intro, &model_plugins);
    let model = build_with_plugins(&intro, &V5Inflector, IndexPolicy::Strict, &model_plugins)
        .expect("model");

    let mut filter = FilterConfig::default();
    filter.plugins.push(Arc::new(DifferentFrom));
    let mut options = SchemaOptions {
        filter,
        ..SchemaOptions::default()
    };
    options.apply(Arc::new(ServerVersion("1.0.0")));

    let schema = build_schema(Arc::new(model), &options).expect("schema");
    let sdl = schema.sdl();
    assert!(
        !sdl.contains("allArticles"),
        "the hidden table is still exposed"
    );
    assert!(sdl.contains("allUsers"));
    assert!(sdl.contains("differentFrom"));

    let response = schema.execute(Request::new("{ serverVersion }")).await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    assert_eq!(
        response.data.into_json().expect("json")["serverVersion"],
        "1.0.0"
    );
}

#[tokio::test]
async fn heartbeat_plugin_adds_a_type_and_a_subscription() {
    let mut client = connect(&database_url()).await.expect("connect");
    let mut intro = introspect(&mut client, &["public".to_owned()])
        .await
        .expect("introspect");
    prepare_introspection(&mut intro, &[]);
    let model = build_with_plugins(&intro, &V5Inflector, IndexPolicy::Strict, &[]).expect("model");

    let (events, _) = tokio::sync::broadcast::channel(16);
    let mut options = SchemaOptions {
        subscriptions: Some(events),
        ..SchemaOptions::default()
    };
    options.apply(Arc::new(Heartbeat));

    let schema = build_schema(Arc::new(model), &options).expect("schema");
    let sdl = schema.sdl();
    assert!(
        sdl.contains("type Heartbeat"),
        "the plugin's type is missing"
    );
    assert!(sdl.contains("heartbeat(intervalSeconds: Int = 5)"));

    let mut ticks = schema.execute_stream(Request::new(
        "subscription { heartbeat(intervalSeconds: 1) { sequence atMillis } }",
    ));
    let first = ticks.next().await.expect("one tick");
    assert!(first.errors.is_empty(), "{:?}", first.errors);
    assert_eq!(
        first.data.into_json().expect("json")["heartbeat"]["sequence"],
        1
    );
}

#[tokio::test]
async fn row_changes_plugin_streams_only_the_named_table() {
    let mut client = connect(&database_url()).await.expect("connect");
    let mut intro = introspect(&mut client, &["public".to_owned()])
        .await
        .expect("introspect");
    prepare_introspection(&mut intro, &[]);
    let model = build_with_plugins(&intro, &V5Inflector, IndexPolicy::Strict, &[]).expect("model");

    let (events, _) = tokio::sync::broadcast::channel(16);
    let mut options = SchemaOptions {
        subscriptions: Some(events.clone()),
        ..SchemaOptions::default()
    };
    options.apply(Arc::new(RowChanges));
    let schema = build_schema(Arc::new(model), &options).expect("schema");
    assert!(schema.sdl().contains("rowChanged(table: String!)"));
    let db: Arc<dyn Database> = Arc::new(Db(connect(&database_url()).await.expect("connect")));

    let mut changes = schema.execute_stream(
        Request::new(
            r#"subscription { rowChanged(table: "public.posts") { table operation primaryKey } }"#,
        )
        .data(db),
    );
    // The subscriber registers when the stream is first polled, so the events are sent meanwhile.
    // Only the last one names a row that exists and is visible, so it is the only one delivered.
    let send = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        let change = |table: &str, operation: &str, id: i64| RowChange {
            table: table.to_owned(),
            operation: operation.to_owned(),
            primary_key: json!({ "id": id }),
        };
        for event in [
            change("public.users", "UPDATE", 1),
            change("public.posts", "INSERT", 999_999),
            change("public.posts", "DELETE", 1),
            change("public.posts", "UPDATE", 1),
        ] {
            events.send(event).expect("a subscriber");
        }
    };
    let (_, first) = tokio::join!(
        send,
        tokio::time::timeout(Duration::from_secs(5), changes.next())
    );
    let first = first
        .expect("an event within 5 seconds")
        .expect("one event");
    assert!(first.errors.is_empty(), "{:?}", first.errors);
    assert_eq!(
        first.data.into_json().expect("json")["rowChanged"],
        json!({ "table": "public.posts", "operation": "UPDATE", "primaryKey": { "id": 1 } })
    );
}
