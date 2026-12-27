//! Calls of the asynchronous resolvers, and the SQL they run.

use std::sync::Arc;

use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use napi::bindgen_prelude::{FnArgs, Promise};
use napi::threadsafe_function::ThreadsafeFunction;
use napi::{Error, Result, Status};
use napi_derive::napi;
use rustgraphile_schema::async_graphql::dynamic::{FieldValue, ResolverContext};
use rustgraphile_schema::async_graphql::{Error as FieldError, ErrorExtensions, Value as GqlValue};
use rustgraphile_schema::{
    ClientInfo, Database, RequestAuth, json_result, query_json, required_row,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot};

type ResolveArgs = FnArgs<(String, Queries)>;

/// Takes a resolver call as JSON with the request's [`Queries`], and resolves to a [`Reply`] as JSON.
/// It does not keep the process alive.
pub type ResolveFunction =
    ThreadsafeFunction<ResolveArgs, Promise<String>, ResolveArgs, Status, false, true>;

/// What JavaScript answers: a resolver that throws answers with `error`.
#[derive(Deserialize)]
struct Reply {
    #[serde(default)]
    value: Value,
    error: Option<String>,
    #[serde(default)]
    extensions: Map<String, Value>,
}

struct Query {
    sql: String,
    params: Vec<Value>,
    reply: oneshot::Sender<String>,
}

/// Sends SQL to the resolver that waits for JavaScript, which runs it. The connection stays with the
/// request, so a query that outlives its resolver fails instead of running as another request.
#[napi]
pub struct Queries(mpsc::UnboundedSender<Query>);

#[napi]
impl Queries {
    /// Runs a `SELECT`. `params` is a JSON array. Returns `{"rows": [...]}` or `{"error": {...}}` as JSON.
    #[napi]
    pub async fn run(&self, sql: String, params: String) -> Result<String> {
        let params =
            serde_json::from_str(&params).map_err(|err| Error::from_reason(err.to_string()))?;
        let (reply, received) = oneshot::channel();
        let ended = || Error::from_reason("the resolver has ended, so it cannot run queries");
        self.0
            .send(Query { sql, params, reply })
            .map_err(|_| ended())?;
        received.await.map_err(|_| ended())
    }
}

async fn run(db: &dyn Database, query: Query) {
    let reply = match query_json(db, &query.sql, &query.params).await {
        Ok(rows) => json!({ "rows": rows }),
        Err(err) => json!({ "error": {
            "message": err.message,
            "code": err.code,
            "hint": err.hint,
            "constraint": err.constraint,
        }}),
    };
    let _ = query.reply.send(reply.to_string());
}

/// Resolves a field with the resolver that `target` names.
pub async fn resolve<'a>(
    ctx: ResolverContext<'a>,
    function: Arc<ResolveFunction>,
    target: Arc<Map<String, Value>>,
) -> std::result::Result<Option<FieldValue<'a>>, FieldError> {
    let db = ctx.data::<Arc<dyn Database>>()?.as_ref();
    let mut call = (*target).clone();
    let mut args = Map::new();
    for (name, value) in ctx.args.iter() {
        args.insert(name.to_string(), value.deserialize()?);
    }
    call.insert("args".to_owned(), Value::Object(args));
    if let Some(row) = required_row(&ctx) {
        call.insert("row".to_owned(), GqlValue::into_json(row.clone())?);
    }
    if let Ok(auth) = ctx.data::<RequestAuth>() {
        call.insert("role".to_owned(), json!(auth.role));
        call.insert("claims".to_owned(), Value::Object(auth.claims.clone()));
    }
    if let Ok(client) = ctx.data::<ClientInfo>() {
        call.insert("ip".to_owned(), json!(client.ip));
    }

    let (send, mut queries) = mpsc::unbounded_channel();
    let call = Value::Object(call).to_string();
    let promise = function
        .call_async(FnArgs::from((call, Queries(send))))
        .await
        .map_err(|err| FieldError::new(err.to_string()))?;
    tokio::pin!(promise);
    let mut running = FuturesUnordered::new();
    let reply = loop {
        tokio::select! {
            biased;
            reply = &mut promise => break reply,
            Some(query) = queries.recv() => running.push(run(db, query)),
            Some(()) = running.next() => {}
        }
    };
    let reply = reply.map_err(|err| FieldError::new(err.to_string()))?;
    let reply: Reply = serde_json::from_str(&reply)?;
    match reply.error {
        None => Ok(json_result(reply.value)),
        Some(message) => Err(FieldError::new(message).extend_with(|_, extensions| {
            for (name, value) in reply.extensions {
                if let Ok(value) = GqlValue::from_json(value) {
                    extensions.set(name, value);
                }
            }
        })),
    }
}
