//! Calls of the asynchronous resolvers, and the SQL they run.

use std::sync::Arc;

use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use napi::bindgen_prelude::{FnArgs, Promise};
use napi::threadsafe_function::ThreadsafeFunction;
use napi::{Error, Status};
use napi_derive::napi;
use rustgraphile_model::Model;
use rustgraphile_schema::async_graphql::dynamic::{FieldValue, ResolverContext};
use rustgraphile_schema::async_graphql::{Error as FieldError, ErrorExtensions, Value as GqlValue};
use rustgraphile_schema::{
    ClientInfo, Database, GeneratedRows, RequestAuth, RowChange, change_is_visible,
    deletion_is_visible, execute_json, json_result, query_json, required_row,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::sync::{Mutex, broadcast, mpsc, oneshot};

use crate::plugin::names_table;

type ResolveArgs = FnArgs<(String, Option<Request>)>;

/// Takes a call as JSON, with the [`Request`] when the call may use it, and resolves to a [`Reply`] as
/// JSON. It does not keep the process alive.
pub type ResolveFunction =
    ThreadsafeFunction<ResolveArgs, Promise<String>, ResolveArgs, Status, false, true>;

/// What JavaScript answers: a resolver that throws answers with `error`.
#[derive(Deserialize)]
pub struct Reply {
    #[serde(default)]
    pub value: Value,
    error: Option<String>,
    #[serde(default)]
    extensions: Map<String, Value>,
    /// A subscription has ended.
    #[serde(default)]
    pub done: bool,
}

impl Reply {
    /// The answer, or the error it carries.
    fn checked(self) -> Result<Self, FieldError> {
        let Some(message) = self.error else {
            return Ok(self);
        };
        Err(FieldError::new(message).extend_with(|_, extensions| {
            for (name, value) in self.extensions {
                if let Ok(value) = GqlValue::from_json(value) {
                    extensions.set(name, value);
                }
            }
        }))
    }
}

/// Whether the queries of a resolver may write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
}

/// Work on the request's connection, which the resolver that waits for JavaScript does.
pub enum Work {
    Query {
        sql: String,
        params: Vec<Value>,
        reply: oneshot::Sender<String>,
    },
    /// Whether the request may see the row that changed.
    Visible {
        change: RowChange,
        reply: oneshot::Sender<bool>,
    },
}

/// What JavaScript can do with a request. The connection stays with the resolver, so a query that
/// outlives it fails instead of running as another request.
#[napi]
pub struct Request {
    work: mpsc::UnboundedSender<Work>,
    /// Set for subscriptions.
    changes: Option<RowChanges>,
}

#[derive(Clone)]
pub struct RowChanges {
    pub model: Arc<Model>,
    pub sender: broadcast::Sender<RowChange>,
}

impl Request {
    pub fn new(changes: Option<RowChanges>) -> (Self, mpsc::UnboundedReceiver<Work>) {
        let (work, receiver) = mpsc::unbounded_channel();
        (Self { work, changes }, receiver)
    }
}

#[napi]
impl Request {
    /// Runs one statement. `params` is a JSON array. Returns `{"rows": [...]}` or `{"error": {...}}` as JSON.
    #[napi]
    pub async fn query(&self, sql: String, params: String) -> napi::Result<String> {
        let params =
            serde_json::from_str(&params).map_err(|err| Error::from_reason(err.to_string()))?;
        let (reply, received) = oneshot::channel();
        let ended = || Error::from_reason("the resolver has ended, so it cannot run queries");
        self.work
            .send(Work::Query { sql, params, reply })
            .map_err(|_| ended())?;
        received.await.map_err(|_| ended())
    }

    /// The changes of `table`, named `table` or `schema.table`, from now on. `unchecked_deletes` adds the
    /// deletes that the subscriber's role may not be allowed to know about.
    #[napi]
    pub fn row_changes(
        &self,
        table: String,
        unchecked_deletes: bool,
    ) -> napi::Result<ChangeStream> {
        let changes = self
            .changes
            .as_ref()
            .ok_or_else(|| Error::from_reason("only a subscription can follow row changes"))?;
        let resource = changes
            .model
            .resources
            .iter()
            .find(|r| names_table(&table, r))
            .ok_or_else(|| Error::from_reason(format!("`{table}` is not a table in the schema")))?;
        if !resource.unique_keys.iter().any(|key| key.is_primary) {
            return Err(Error::from_reason(format!(
                "`{table}` has no primary key, so its changes are not reported"
            )));
        }
        Ok(ChangeStream {
            table: format!("{}.{}", resource.schema, resource.table),
            unchecked_deletes,
            receiver: Mutex::new(changes.sender.subscribe()),
            work: self.work.clone(),
        })
    }
}

/// The changes of one table that the subscriber may see.
#[napi]
pub struct ChangeStream {
    table: String,
    unchecked_deletes: bool,
    receiver: Mutex<broadcast::Receiver<RowChange>>,
    work: mpsc::UnboundedSender<Work>,
}

#[napi]
impl ChangeStream {
    /// The next change as JSON, or null once the subscription has ended.
    #[napi]
    pub async fn next(&self) -> Option<String> {
        let mut receiver = self.receiver.lock().await;
        loop {
            let received = tokio::select! {
                () = self.work.closed() => return None,
                received = receiver.recv() => received,
            };
            let change = match received {
                Ok(change) if change.table == self.table => change,
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return None,
            };
            let text = json!({
                "table": change.table,
                "operation": change.operation,
                "primaryKey": change.primary_key,
            })
            .to_string();
            if self.unchecked_deletes && change.operation == "DELETE" {
                return Some(text);
            }
            let (reply, visible) = oneshot::channel();
            self.work.send(Work::Visible { change, reply }).ok()?;
            if visible.await.ok()? {
                return Some(text);
            }
        }
    }
}

/// What JavaScript learns about a request, added to `call`.
pub fn describe(
    ctx: &ResolverContext<'_>,
    call: &mut Map<String, Value>,
) -> Result<(), FieldError> {
    let mut args = Map::new();
    for (name, value) in ctx.args.iter() {
        args.insert(name.to_string(), value.deserialize()?);
    }
    call.insert("args".to_owned(), Value::Object(args));
    if let Ok(auth) = ctx.data::<RequestAuth>() {
        call.insert("role".to_owned(), json!(auth.role));
        call.insert("claims".to_owned(), Value::Object(auth.claims.clone()));
    }
    if let Ok(client) = ctx.data::<ClientInfo>() {
        call.insert("ip".to_owned(), json!(client.ip));
    }
    Ok(())
}

async fn run(db: &dyn Database, model: &Model, access: Access, work: Work) {
    match work {
        Work::Query { sql, params, reply } => {
            let result = match access {
                Access::Read => query_json(db, &sql, &params).await,
                Access::Write => execute_json(db, &sql, &params).await,
            };
            let text = match result {
                Ok(rows) => json!({ "rows": rows }),
                Err(err) => json!({ "error": {
                    "message": err.message,
                    "code": err.code,
                    "hint": err.hint,
                    "constraint": err.constraint,
                }}),
            };
            let _ = reply.send(text.to_string());
        }
        Work::Visible { change, reply } => {
            let visible = match change.operation.as_str() {
                "DELETE" => deletion_is_visible(db, model, &change).await,
                _ => change_is_visible(db, model, &change).await,
            };
            // A check that fails withholds the change.
            let _ = reply.send(visible.unwrap_or(false));
        }
    }
}

/// Calls JavaScript, and does the work it asks for until it answers.
pub async fn call(
    function: &ResolveFunction,
    call: Map<String, Value>,
    request: Option<Request>,
    work: &mut mpsc::UnboundedReceiver<Work>,
    db: &dyn Database,
    model: &Model,
    access: Access,
) -> Result<Reply, FieldError> {
    // Writes run one at a time: their savepoints must not overlap.
    let limit = match access {
        Access::Read => usize::MAX,
        Access::Write => 1,
    };
    let args = FnArgs::from((Value::Object(call).to_string(), request));
    let promise = function
        .call_async(args)
        .await
        .map_err(|err| FieldError::new(err.to_string()))?;
    tokio::pin!(promise);
    let mut running = FuturesUnordered::new();
    let reply = loop {
        tokio::select! {
            biased;
            reply = &mut promise => break reply,
            Some(work) = work.recv(), if running.len() < limit => {
                running.push(run(db, model, access, work));
            }
            Some(()) = running.next() => {}
        }
    };
    if access == Access::Write {
        // A write that nobody waited for still has to close its savepoint.
        while running.next().await.is_some() {}
    }
    let reply = reply.map_err(|err| FieldError::new(err.to_string()))?;
    serde_json::from_str::<Reply>(&reply)?.checked()
}

/// Resolves a field with the resolver that `target` names. `row_type` is the generated type of the
/// field, if it has one: the resolver then returns primary keys.
pub async fn resolve<'a>(
    ctx: ResolverContext<'a>,
    function: Arc<ResolveFunction>,
    target: Arc<Map<String, Value>>,
    access: Access,
    row_type: Option<&str>,
) -> Result<Option<FieldValue<'a>>, FieldError> {
    let mut description = (*target).clone();
    describe(&ctx, &mut description)?;
    if let Some(row) = required_row(&ctx) {
        description.insert("row".to_owned(), GqlValue::into_json(row.clone())?);
    }
    let rows = row_type.map(|ty| GeneratedRows::of(&ctx, ty)).transpose()?;
    let db = ctx.data::<Arc<dyn Database>>()?.as_ref();
    let (request, mut work) = Request::new(None);
    let reply = call(
        &function,
        description,
        Some(request),
        &mut work,
        db,
        ctx.data::<Arc<Model>>()?,
        access,
    )
    .await?;
    match rows {
        Some(rows) => rows.load(db, reply.value).await,
        None => Ok(json_result(reply.value)),
    }
}
