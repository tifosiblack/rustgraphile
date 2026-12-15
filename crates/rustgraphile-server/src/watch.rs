//! Database notifications: the schema-change trigger that triggers rebuilds, and the row-change
//! triggers that feed the change channel that row-change plugins read.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use async_graphql::dynamic::Schema;
use rustgraphile_model::{Model, ModelResource};
use rustgraphile_schema::RowChange;
use tokio::sync::{broadcast, mpsc};
use tokio_postgres::{AsyncMessage, Client};

use crate::SharedSchema;

const SCHEMA_CHANNEL: &str = "rustgraphile_schema_change";
const ROW_CHANNEL: &str = "rustgraphile_rows";

/// Installs the event trigger that notifies after each DDL command. Idempotent.
pub const WATCH_SQL: &str = "
CREATE OR REPLACE FUNCTION rustgraphile_notify_schema_change() RETURNS event_trigger
LANGUAGE plpgsql AS $$
BEGIN
  PERFORM pg_notify('rustgraphile_schema_change', TG_TAG);
END
$$;
DROP EVENT TRIGGER IF EXISTS rustgraphile_schema_change;
CREATE EVENT TRIGGER rustgraphile_schema_change ON ddl_command_end
  EXECUTE FUNCTION rustgraphile_notify_schema_change();
";

/// The row-change function. Triggers pass the primary-key column names as arguments, and the
/// notification carries only those keys, never row data.
const ROW_FUNCTION_SQL: &str = "
CREATE OR REPLACE FUNCTION rustgraphile_notify_row_change() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
  row_data jsonb;
  key jsonb := '{}';
  column_name text;
BEGIN
  row_data := CASE WHEN TG_OP = 'DELETE' THEN to_jsonb(OLD) ELSE to_jsonb(NEW) END;
  FOREACH column_name IN ARRAY TG_ARGV LOOP
    key := key || jsonb_build_object(column_name, row_data -> column_name);
  END LOOP;
  PERFORM pg_notify('rustgraphile_rows', jsonb_build_object(
    'table', TG_TABLE_SCHEMA || '.' || TG_TABLE_NAME,
    'operation', TG_OP,
    'primaryKey', key
  )::text);
  RETURN NULL;
END
$$;
";

/// SQL that installs a row-change trigger on every exposed table that has a primary key.
pub fn row_trigger_sql(model: &Model) -> String {
    let mut sql = String::from(ROW_FUNCTION_SQL);
    for (resource, columns) in primary_keys(model) {
        let args: Vec<String> = columns.iter().map(|c| quote_literal(c)).collect();
        sql.push_str(&format!(
            "DROP TRIGGER IF EXISTS rustgraphile_rows ON {table};\n\
             CREATE TRIGGER rustgraphile_rows AFTER INSERT OR UPDATE OR DELETE ON {table} \
             FOR EACH ROW EXECUTE FUNCTION rustgraphile_notify_row_change({args});\n",
            table = table_name(resource),
            args = args.join(", "),
        ));
    }
    sql
}

/// SQL that removes what [`row_trigger_sql`] installed.
pub fn row_trigger_drop_sql(model: &Model) -> String {
    let mut sql = String::new();
    for (resource, _) in primary_keys(model) {
        sql.push_str(&format!(
            "DROP TRIGGER IF EXISTS rustgraphile_rows ON {};\n",
            table_name(resource)
        ));
    }
    sql.push_str("DROP FUNCTION IF EXISTS rustgraphile_notify_row_change();\n");
    sql
}

/// Listens for schema changes and swaps in each rebuilt schema.
///
/// Installs the schema-change trigger first, so DDL committed after this call is seen. Bursts
/// are coalesced into one rebuild (200 ms debounce). A failed rebuild is logged and the current
/// schema stays in place. Returns when the listening connection closes.
pub async fn watch_schema<F, Fut>(
    database_url: &str,
    shared: SharedSchema,
    rebuild: F,
) -> Result<(), tokio_postgres::Error>
where
    F: Fn() -> Fut + Send + 'static,
    Fut: Future<Output = Result<Schema, String>> + Send,
{
    let (client, mut payloads) = open_listener(database_url, SCHEMA_CHANNEL).await?;
    client.batch_execute(WATCH_SQL).await?;

    while payloads.recv().await.is_some() {
        tokio::time::sleep(Duration::from_millis(200)).await;
        while payloads.try_recv().is_ok() {}
        match rebuild().await {
            Ok(schema) => {
                shared.store(Arc::new(schema));
                tracing::info!("schema reloaded");
            }
            Err(err) => tracing::error!("schema reload failed, keeping the old one: {err}"),
        }
    }
    tracing::warn!("schema watch stopped");
    Ok(())
}

/// Installs `install_sql` (see [`row_trigger_sql`]) and forwards each row-change notification to
/// `events`. Subscribers filter by table. Returns when the listening connection closes.
pub async fn listen_row_changes(
    database_url: &str,
    events: broadcast::Sender<RowChange>,
    install_sql: &str,
) -> Result<(), tokio_postgres::Error> {
    let (client, mut payloads) = open_listener(database_url, ROW_CHANNEL).await?;
    client.batch_execute(install_sql).await?;

    while let Some(payload) = payloads.recv().await {
        match parse_row_change(&payload) {
            // Sending fails only when nobody subscribes, which is fine.
            Some(change) => {
                let _ = events.send(change);
            }
            None => tracing::warn!("ignoring malformed row notification"),
        }
    }
    tracing::warn!("row change listener stopped");
    Ok(())
}

/// Connects, starts draining notifications on a background task, and issues `LISTEN` for
/// `channel`. The returned client must stay alive for the notifications to keep coming.
async fn open_listener(
    database_url: &str,
    channel: &str,
) -> Result<(Client, mpsc::UnboundedReceiver<String>), tokio_postgres::Error> {
    let (client, mut connection) =
        tokio_postgres::connect(database_url, rustgraphile_introspect::tls_connector()).await?;
    let (forward, payloads) = mpsc::unbounded_channel::<String>();
    tokio::spawn(async move {
        loop {
            match std::future::poll_fn(|cx| connection.poll_message(cx)).await {
                Some(Ok(AsyncMessage::Notification(note))) => {
                    if forward.send(note.payload().to_owned()).is_err() {
                        break;
                    }
                }
                Some(Ok(_)) => {}
                Some(Err(err)) => {
                    tracing::error!("notification connection failed: {err}");
                    break;
                }
                None => break,
            }
        }
    });
    client.batch_execute(&format!("LISTEN {channel}")).await?;
    Ok((client, payloads))
}

fn parse_row_change(payload: &str) -> Option<RowChange> {
    let value: serde_json::Value = serde_json::from_str(payload).ok()?;
    Some(RowChange {
        table: value.get("table")?.as_str()?.to_owned(),
        operation: value.get("operation")?.as_str()?.to_owned(),
        primary_key: value.get("primaryKey")?.clone(),
    })
}

/// Resources with a primary key, paired with its physical column names.
fn primary_keys(model: &Model) -> Vec<(&ModelResource, Vec<String>)> {
    model
        .resources
        .iter()
        .filter_map(|resource| {
            let key = resource.unique_keys.iter().find(|k| k.is_primary)?;
            Some((resource, key.columns.clone()))
        })
        .collect()
}

fn table_name(resource: &ModelResource) -> String {
    format!(
        "{}.{}",
        quote_ident(&resource.schema),
        quote_ident(&resource.table)
    )
}

fn quote_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn quote_literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}
