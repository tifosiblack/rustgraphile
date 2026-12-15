//! Committed DDL notifies the watcher, which rebuilds and swaps the shared schema.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rustgraphile_introspect::{connect, introspect};
use rustgraphile_model::{V5Inflector, build};
use rustgraphile_schema::{SchemaOptions, build_schema};
use rustgraphile_server::{shared_schema, watch_schema};

#[tokio::test]
async fn committed_ddl_rebuilds_the_shared_schema() {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let mut client = connect(&url).await.expect("connect");
    let intro = introspect(&mut client, &["public".to_owned()])
        .await
        .expect("introspect");
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let schema = build_schema(model, &SchemaOptions::default()).expect("schema");
    let template = schema.clone();

    let shared = shared_schema(schema);
    let before = shared.load_full();
    let rebuilds = Arc::new(AtomicUsize::new(0));
    let counter = rebuilds.clone();
    let watched = shared.clone();
    let listen_url = url.clone();
    let watcher = tokio::spawn(async move {
        watch_schema(&listen_url, watched, move || {
            counter.fetch_add(1, Ordering::SeqCst);
            let template = template.clone();
            async move { Ok::<_, String>(template) }
        })
        .await
    });

    // Wait for the watcher to install the trigger; LISTEN is issued before that, so no DDL is missed.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let installed = client
            .query_opt(
                "SELECT 1 FROM pg_event_trigger WHERE evtname = 'rustgraphile_schema_change'",
                &[],
            )
            .await
            .expect("query event triggers");
        if installed.is_some() || tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    client
        .batch_execute("CREATE TABLE watch_probe (id int); DROP TABLE watch_probe;")
        .await
        .expect("ddl");

    while rebuilds.load(Ordering::SeqCst) == 0 && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    watcher.abort();
    client
        .batch_execute(
            "DROP EVENT TRIGGER IF EXISTS rustgraphile_schema_change; \
             DROP FUNCTION IF EXISTS rustgraphile_notify_schema_change();",
        )
        .await
        .expect("remove trigger");

    assert!(
        rebuilds.load(Ordering::SeqCst) >= 1,
        "committed DDL did not trigger a rebuild"
    );
    assert!(
        !Arc::ptr_eq(&before, &shared.load_full()),
        "the rebuilt schema was not swapped in"
    );
}
