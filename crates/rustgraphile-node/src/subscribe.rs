//! Subscriptions, as streams that ask JavaScript for one item at a time.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use futures_util::Stream;
use napi::bindgen_prelude::FnArgs;
use napi::threadsafe_function::ThreadsafeFunctionCallMode;
use rustgraphile_model::Model;
use rustgraphile_schema::async_graphql::Error as FieldError;
use rustgraphile_schema::async_graphql::dynamic::{FieldValue, ResolverContext};
use rustgraphile_schema::{Database, GeneratedRows, RowChange, json_result};
use serde_json::{Map, Value, json};
use tokio::sync::{broadcast, mpsc};

use crate::resolve::{Access, Request, ResolveFunction, RowChanges, Work, call, describe};

/// A running subscription. JavaScript keeps its iterator under `id`, and lets go of it when this drops.
struct Subscription {
    id: u64,
    function: Arc<ResolveFunction>,
    work: mpsc::UnboundedReceiver<Work>,
    db: Arc<dyn Database>,
    model: Arc<Model>,
    /// Set when the items are primary keys of rows of a generated type.
    rows: Option<GeneratedRows>,
}

fn step(name: &str, id: u64) -> Map<String, Value> {
    Map::from_iter([
        ("step".to_owned(), json!(name)),
        ("id".to_owned(), json!(id)),
    ])
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let args = FnArgs::from((Value::Object(step("return", self.id)).to_string(), None));
        self.function
            .call(args, ThreadsafeFunctionCallMode::NonBlocking);
    }
}

impl Subscription {
    async fn next(&mut self) -> Result<Option<FieldValue<'static>>, FieldError> {
        loop {
            let reply = call(
                &self.function,
                step("next", self.id),
                None,
                &mut self.work,
                self.db.as_ref(),
                &self.model,
                Access::Read,
            )
            .await?;
            if reply.done {
                return Ok(None);
            }
            let Some(rows) = &self.rows else {
                // A null item is still an item.
                return Ok(Some(json_result(reply.value).unwrap_or(FieldValue::NULL)));
            };
            // The subscriber learns nothing about a row that is gone or that they cannot see.
            if let Some(row) = rows.load(self.db.as_ref(), reply.value).await? {
                return Ok(Some(row));
            }
        }
    }
}

/// Starts the subscription that `target` names. `row_type` is the generated type of the field, if it
/// has one.
pub async fn subscribe<'a>(
    ctx: ResolverContext<'a>,
    function: Arc<ResolveFunction>,
    target: Arc<Map<String, Value>>,
    row_type: Option<Arc<str>>,
) -> Result<impl Stream<Item = Result<FieldValue<'a>, FieldError>> + 'a, FieldError> {
    static NEXT_ID: AtomicU64 = AtomicU64::new(0);
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let mut description = (*target).clone();
    description.extend(step("subscribe", id));
    describe(&ctx, &mut description)?;
    let rows = row_type
        .map(|ty| GeneratedRows::of(&ctx, &ty))
        .transpose()?;
    let model = ctx.data::<Arc<Model>>()?.clone();
    let (request, work) = Request::new(Some(RowChanges {
        model: model.clone(),
        sender: ctx.data::<broadcast::Sender<RowChange>>()?.clone(),
    }));
    let mut subscription = Subscription {
        id,
        function,
        work,
        db: ctx.data::<Arc<dyn Database>>()?.clone(),
        model,
        rows,
    };
    call(
        &subscription.function,
        description,
        Some(request),
        &mut subscription.work,
        subscription.db.as_ref(),
        &subscription.model,
        Access::Read,
    )
    .await?;
    // An error is the last item.
    Ok(futures_util::stream::unfold(
        Some(subscription),
        |subscription| async move {
            let mut subscription = subscription?;
            match subscription.next().await {
                Ok(Some(item)) => Some((Ok(item), Some(subscription))),
                Ok(None) => None,
                Err(err) => Some((Err(err), None)),
            }
        },
    ))
}
