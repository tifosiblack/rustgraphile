//! Row-change triggers: a committed change reaches the listener as table, operation and
//! primary key, and never carries row data.

use std::time::Duration;

use rustgraphile_introspect::{connect, introspect};
use rustgraphile_model::{V5Inflector, build};
use rustgraphile_server::{listen_row_changes, row_trigger_drop_sql, row_trigger_sql};
use tokio::sync::broadcast;

#[tokio::test]
async fn committed_updates_publish_primary_keys_only() {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let mut client = connect(&url).await.expect("connect");
    let intro = introspect(&mut client, &["public".to_owned()])
        .await
        .expect("introspect");
    let model = build(&intro, &V5Inflector).expect("model");
    let install = row_trigger_sql(&model);
    let remove = row_trigger_drop_sql(&model);

    // Leftovers from an interrupted run would make the trigger check below pass before this
    // listener has subscribed, so they are removed first.
    client
        .batch_execute(&remove)
        .await
        .expect("clear leftover triggers");

    let (events, mut received) = broadcast::channel(64);
    let listen_url = url.clone();
    let listener =
        tokio::spawn(async move { listen_row_changes(&listen_url, events, &install).await });

    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let installed = client
            .query_opt(
                "SELECT 1 FROM pg_trigger WHERE tgname = 'rustgraphile_rows' \
                 AND tgrelid = 'public.users'::regclass",
                &[],
            )
            .await
            .expect("query triggers");
        if installed.is_some() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "trigger never installed"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // A no-op update still counts as a change.
    client
        .batch_execute("UPDATE users SET tags = tags WHERE username = 'linus'")
        .await
        .expect("update");

    let change = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            match received.recv().await {
                Ok(change) if change.table == "public.users" => return change,
                Ok(_) => {}
                Err(err) => panic!("channel closed: {err}"),
            }
        }
    })
    .await;

    listener.abort();
    client
        .batch_execute(&remove)
        .await
        .expect("remove triggers");
    let change = change.expect("a change event");

    assert_eq!(change.operation, "UPDATE");
    let key = change.primary_key.as_object().expect("primary key object");
    assert_eq!(key.keys().map(String::as_str).collect::<Vec<_>>(), ["id"]);
    assert!(change.primary_key["id"].is_number());
}
