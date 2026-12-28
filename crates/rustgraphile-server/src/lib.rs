//! HTTP server: GraphQL over POST, a GraphiQL page, and health checks.
//!
//! A GraphQL request runs in a transaction on a pooled connection, unless it is a read-only query
//! with no role, claims or timeout to set. The JWT role and claims are applied with
//! `set_config(..., true)`, so they are local to that transaction and RLS policies see them.

mod auth;
mod oidc;
mod persisted;
mod watch;

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use arc_swap::ArcSwap;
use async_graphql::dynamic::Schema;
use async_graphql::http::ALL_WEBSOCKET_PROTOCOLS;
use async_graphql::parser::types::OperationType;
use async_graphql::{Data, Variables};
use async_graphql_axum::{GraphQLProtocol, GraphQLRequest, GraphQLWebSocket};
use axum::body::{Body, to_bytes};
use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{ConnectInfo, FromRequest, Request as HttpRequest, State};
use axum::http::header::AUTHORIZATION;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use deadpool_postgres::{Manager, Object, Pool};
use rustgraphile_schema::{ClientInfo, Database, QueryBatch, RequestAuth, UploadCount};
use serde::Deserialize;
use tokio::sync::broadcast;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::BroadcastStream;

pub use auth::{AuthError, Claims, JwksSource, JwtConfig, parse_algorithms};
pub use oidc::{Discovered, OidcPublic, OidcSettings, discover};
pub use persisted::{PersistedQueries, digest as query_digest};
pub use watch::{
    WATCH_SQL, listen_row_changes, row_trigger_drop_sql, row_trigger_sql, watch_schema,
};

/// The schema requests run against. The watcher swaps in rebuilt schemas.
pub type SharedSchema = Arc<SchemaCell>;

/// The current schema, replaceable while requests run. Each replacement is announced to the
/// subscribers of [`SchemaCell::subscribe`].
pub struct SchemaCell {
    current: ArcSwap<Schema>,
    reloads: broadcast::Sender<()>,
}

impl SchemaCell {
    pub fn load_full(&self) -> Arc<Schema> {
        self.current.load_full()
    }

    pub fn store(&self, schema: Arc<Schema>) {
        self.current.store(schema);
        // Sending fails only when nobody subscribes, which is fine.
        let _ = self.reloads.send(());
    }

    /// Yields one item per replacement. A subscriber that falls behind still gets an item.
    pub fn subscribe(&self) -> broadcast::Receiver<()> {
        self.reloads.subscribe()
    }
}

/// Wraps `schema` so the watcher can replace it while requests run.
pub fn shared_schema(schema: Schema) -> SharedSchema {
    Arc::new(SchemaCell {
        current: ArcSwap::from_pointee(schema),
        reloads: broadcast::channel(16).0,
    })
}

/// The GraphiQL page, built by rsbuild into one self-contained HTML document
/// (`graphiql/dist/index.html`). Rebuild it with `npm run build` in `graphiql/`.
pub const GRAPHIQL_HTML: &str = include_str!("../graphiql/dist/index.html");

#[derive(Clone)]
pub struct AppState {
    pub schema: SharedSchema,
    pub pool: Pool,
    /// How bearer tokens are verified: an HMAC secret, a JWKS, or both.
    pub jwt: Arc<JwtConfig>,
    /// When set, the GraphiQL page can log in through OpenID Connect with these endpoints.
    pub oidc: Option<OidcPublic>,
    pub default_role: Option<String>,
    /// When set, a request's role (from its token or the default) must be in this list.
    pub allowed_roles: Option<Vec<String>>,
    pub statement_timeout_ms: Option<u64>,
    /// Limits a whole request, planning and execution included. On expiry the running statement
    /// is cancelled, the request's transaction rolled back, and the response is 504.
    pub request_timeout_ms: Option<u64>,
    pub graphiql: bool,
    /// When set, only allow-listed queries run; requests must name one by digest.
    pub persisted: Option<persisted::PersistedQueries>,
    /// The largest uploaded file, in bytes. Request bodies are capped a little above it.
    pub max_upload_bytes: usize,
    /// Accept multipart requests, which carry uploaded files. Set when the schema has the `uploads`
    /// plugin; otherwise a multipart body is refused.
    pub uploads: bool,
}

impl AppState {
    /// The largest request body the server reads: an upload plus room for the query and the
    /// multipart framing.
    fn body_limit(&self) -> usize {
        self.max_upload_bytes + 64 * 1024
    }
}

/// True for a multipart body, which carries uploaded files.
fn is_multipart(headers: &HeaderMap) -> bool {
    headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with("multipart/form-data"))
}

/// Builds a connection pool for `url`.
pub fn create_pool(url: &str, max_size: usize) -> Result<Pool, Box<dyn std::error::Error>> {
    let config: tokio_postgres::Config = url.parse()?;
    let manager = Manager::new(config, rustgraphile_introspect::tls_connector());
    Ok(Pool::builder(manager).max_size(max_size).build()?)
}

pub fn router(state: AppState) -> Router {
    let graphiql = state.graphiql;
    let mut app = Router::new()
        .route("/graphql", post(graphql))
        .route("/health", get(health))
        .route("/graphql/ws", get(graphql_ws));
    if graphiql {
        app = app
            .route("/", get(graphiql_page))
            .route("/auth-config", get(auth_config))
            .route("/schema/events", get(schema_events));
    }
    app.with_state(Arc::new(state))
}

/// Serves until Ctrl-C, then finishes in-flight requests.
pub async fn serve(state: AppState, addr: SocketAddr) -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind(addr).await?;
    serve_on(state, listener, async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await
}

/// Ends when the server shuts down. axum waits for requests, and neither waits for WebSockets nor
/// closes them.
#[derive(Clone)]
struct Closing(tokio::sync::watch::Receiver<bool>);

/// Serves on `listener` until `shutdown` completes, then finishes in-flight requests and closes the
/// WebSockets.
pub async fn serve_on(
    state: AppState,
    listener: tokio::net::TcpListener,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let (close, closing) = tokio::sync::watch::channel(false);
    let app = router(state).layer(Extension(Closing(closing)));
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown.await;
        let _ = close.send(true);
    })
    .await
}

#[derive(Deserialize)]
struct GraphqlBody {
    query: String,
    variables: Option<serde_json::Value>,
    #[serde(rename = "operationName")]
    operation_name: Option<String>,
    extensions: Option<serde_json::Value>,
}

/// How the request left its connection, which decides what happens to it afterwards.
#[derive(Clone, Copy, PartialEq)]
enum Release {
    /// The request did not finish, for example because the client disconnected. Its transaction, with
    /// its role and claims, may still be open.
    Unfinished,
    /// The request finished and left nothing open.
    Clean,
    /// The connection must not be used again.
    Discard,
}

/// The pooled connection of one request. It goes back to the pool only once no transaction is open on
/// it, however the request ends: axum drops the request's future when the client disconnects, so code
/// after an `await` may never run.
struct PooledConnection {
    /// Present until the connection is dropped.
    client: Option<Object>,
    /// The request runs in a transaction, opened before its execution starts.
    transactional: bool,
    release: Mutex<Release>,
}

impl PooledConnection {
    fn new(client: Object, transactional: bool) -> Self {
        Self {
            client: Some(client),
            transactional,
            release: Mutex::new(Release::Unfinished),
        }
    }

    fn pooled(&self) -> &Object {
        self.client.as_ref().expect("present until drop")
    }

    fn release_as(&self, release: Release) {
        *self.release.lock().unwrap_or_else(|err| err.into_inner()) = release;
    }
}

impl Drop for PooledConnection {
    fn drop(&mut self) {
        let Some(client) = self.client.take() else {
            return;
        };
        let release = *self
            .release
            .get_mut()
            .unwrap_or_else(|err| err.into_inner());
        match (release, tokio::runtime::Handle::try_current()) {
            (Release::Clean, _) => {}
            // The task keeps the connection out of the pool until the rollback is done. A statement
            // that is still running finishes first.
            (Release::Unfinished, Ok(runtime)) => {
                runtime.spawn(async move {
                    if let Err(err) = client.batch_execute("ROLLBACK").await {
                        tracing::warn!("closing the connection of an unfinished request: {err}");
                        drop(Object::take(client));
                    }
                });
            }
            // Closing the connection rolls its transaction back.
            _ => drop(Object::take(client)),
        }
    }
}

impl Database for PooledConnection {
    fn client(&self) -> &tokio_postgres::Client {
        self.pooled()
    }

    /// Reuses statements prepared earlier on the same pooled connection.
    fn prepare<'a>(
        &'a self,
        sql: &'a str,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<
                    Output = Result<tokio_postgres::Statement, tokio_postgres::Error>,
                > + Send
                + 'a,
        >,
    > {
        Box::pin(self.pooled().prepare_cached(sql))
    }

    fn in_transaction(&self) -> bool {
        self.transactional
    }
}

async fn graphql(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    request: HttpRequest,
) -> Response {
    let ip = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(addr)| addr.ip().to_string());
    let claims = match state.jwt.authenticate(&headers).await {
        Ok(claims) => claims,
        Err(err) => return error(StatusCode::UNAUTHORIZED, &err.to_string()),
    };
    let role = match claims.get("role").and_then(|r| r.as_str()) {
        Some(role) => Some(role.to_owned()),
        None => state.default_role.clone(),
    };
    if let Some(allowed) = &state.allowed_roles {
        // Without a role, the request would run as the database user, so it is refused too.
        let permitted = role
            .as_deref()
            .is_some_and(|r| allowed.iter().any(|a| a == r));
        if !permitted {
            return error(StatusCode::FORBIDDEN, "this role is not allowed");
        }
    }
    let (parts, body) = request.into_parts();
    let bytes = match to_bytes(body, state.body_limit()).await {
        Ok(bytes) => bytes,
        Err(_) => return error(StatusCode::PAYLOAD_TOO_LARGE, "request body is too large"),
    };
    // A multipart request carries uploaded files next to the query (GraphQL multipart request
    // spec). Persisted queries are sent as JSON, so a multipart body is refused when they are on.
    let mut incoming = if is_multipart(&headers) {
        if !state.uploads {
            return error(
                StatusCode::BAD_REQUEST,
                "file uploads are off; enable the `uploads` plugin to send multipart requests",
            );
        }
        if state.persisted.is_some() {
            return error(
                StatusCode::BAD_REQUEST,
                "persisted queries are sent as JSON, not multipart",
            );
        }
        let rebuilt = HttpRequest::from_parts(parts, Body::from(bytes));
        match GraphQLRequest::<async_graphql_axum::rejection::GraphQLRejection>::from_request(
            rebuilt,
            &(),
        )
        .await
        {
            Ok(request) => request.into_inner(),
            Err(rejection) => return rejection.into_response(),
        }
    } else {
        let body: GraphqlBody = match serde_json::from_slice(&bytes) {
            Ok(body) => body,
            Err(err) => {
                return error(
                    StatusCode::BAD_REQUEST,
                    &format!("invalid JSON body: {err}"),
                );
            }
        };
        let query = match &state.persisted {
            None => body.query,
            Some(store) => {
                match persisted_hash(body.extensions.as_ref()).and_then(|h| store.get(h)) {
                    Some(text) => text.to_owned(),
                    None => {
                        return error(
                            StatusCode::BAD_REQUEST,
                            "only allow-listed persisted queries can run",
                        );
                    }
                }
            }
        };
        let mut incoming = async_graphql::Request::new(query);
        if let Some(variables) = body.variables {
            incoming = incoming.variables(Variables::from_json(variables));
        }
        if let Some(operation) = body.operation_name {
            incoming = incoming.operation_name(operation);
        }
        incoming
    };
    // A read-only request that sets no role, claims or timeout runs as plain statements, without
    // the round trips of a transaction. Every other request runs in one transaction.
    let transactional = !(is_read_only(&mut incoming)
        && role.is_none()
        && claims.is_empty()
        && state.statement_timeout_ms.is_none());
    let connection = match state.pool.get().await {
        Ok(client) => Arc::new(PooledConnection::new(client, transactional)),
        Err(err) => {
            tracing::error!("pool error: {err}");
            return error(StatusCode::SERVICE_UNAVAILABLE, "database unavailable");
        }
    };

    if transactional
        && let Err(err) = begin(
            connection.client(),
            role.as_deref(),
            &claims,
            state.statement_timeout_ms,
        )
        .await
    {
        tracing::error!("could not open request transaction: {err}");
        return error(StatusCode::INTERNAL_SERVER_ERROR, "internal error");
    }

    let db: Arc<dyn Database> = connection.clone();
    let uploads = incoming.uploads.len();
    let user_id = claims.get("sub").and_then(|sub| match sub {
        serde_json::Value::String(id) => Some(id.clone()),
        serde_json::Value::Number(id) => Some(id.to_string()),
        _ => None,
    });
    let request = incoming
        .data(db)
        .data(UploadCount(uploads))
        .data(ClientInfo::new(ip, user_id))
        .data(RequestAuth { role, claims })
        .data(QueryBatch::new());
    let schema = state.schema.load_full();
    let execution = schema.execute(request);
    let response = match state.request_timeout_ms {
        Some(ms) => {
            match tokio::time::timeout(std::time::Duration::from_millis(ms), execution).await {
                Ok(response) => response,
                Err(_) => {
                    // A cancel can arrive after the statement has finished and hit the next request on this
                    // connection, so the connection leaves the pool instead of being reused.
                    connection.release_as(Release::Discard);
                    let _ = connection
                        .client()
                        .cancel_token()
                        .cancel_query(rustgraphile_introspect::tls_connector())
                        .await;
                    return error(StatusCode::GATEWAY_TIMEOUT, "request timed out");
                }
            }
        }
        None => execution.await,
    };

    if transactional {
        let end = connection
            .client()
            .batch_execute(if response.errors.is_empty() {
                "COMMIT"
            } else {
                "ROLLBACK"
            })
            .await;
        if let Err(err) = end {
            tracing::error!("could not finish request transaction: {err}");
            return error(StatusCode::INTERNAL_SERVER_ERROR, "internal error");
        }
    }
    connection.release_as(Release::Clean);
    Json(response).into_response()
}

/// True when every operation in the request is a query, so the request writes nothing. A document
/// that does not parse is not read-only; the transaction then wraps the parse error response. The
/// parsed document stays in the request, so execution does not parse it again.
fn is_read_only(request: &mut async_graphql::Request) -> bool {
    match request.parsed_query() {
        Ok(document) => document
            .operations
            .iter()
            .all(|(_, operation)| operation.node.ty == OperationType::Query),
        Err(_) => false,
    }
}

/// Opens the request transaction and applies role, claims and timeout to it.
async fn begin(
    client: &tokio_postgres::Client,
    role: Option<&str>,
    claims: &Claims,
    statement_timeout_ms: Option<u64>,
) -> Result<(), tokio_postgres::Error> {
    // One batch sends BEGIN and the settings together.
    let settings = session_settings(role, claims, statement_timeout_ms);
    let mut sql = String::from("BEGIN;");
    if !settings.is_empty() {
        sql.push(' ');
        sql.push_str(&set_config_sql(&settings, true));
    }
    client.batch_execute(&sql).await
}

/// The settings a connection applies for `role`, the JWT `claims` and the statement timeout.
fn session_settings(
    role: Option<&str>,
    claims: &Claims,
    statement_timeout_ms: Option<u64>,
) -> Vec<(String, String)> {
    let mut settings: Vec<(String, String)> = Vec::new();
    if let Some(role) = role {
        settings.push(("role".to_owned(), role.to_owned()));
    }
    for (key, value) in claims {
        // Only keys that form valid setting names are applied.
        if !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let text = match value {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        settings.push((format!("jwt.claims.{key}"), text));
    }
    if !claims.is_empty() {
        // All the claims as one JSON object, for SQL that needs them together (the `me` function).
        settings.push((
            "jwt.claims".to_owned(),
            serde_json::Value::Object(claims.clone()).to_string(),
        ));
    }
    if let Some(ms) = statement_timeout_ms {
        settings.push(("statement_timeout".to_owned(), format!("{ms}ms")));
    }
    settings
}

/// One `set_config` call per setting, local to the current transaction when `local` is set. Values are
/// quoted as SQL literals, which is safe with standard_conforming_strings (the default), where only `'`
/// needs doubling.
fn set_config_sql(settings: &[(String, String)], local: bool) -> String {
    let calls: Vec<String> = settings
        .iter()
        .map(|(name, value)| {
            format!(
                "set_config({}, {}, {local})",
                quote_literal(name),
                quote_literal(value)
            )
        })
        .collect();
    format!("SELECT {};", calls.join(", "))
}

fn quote_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// The WebSocket route. A connection authenticates in its `connection_init` payload, since a browser
/// cannot set headers on a WebSocket, and its subscriptions run as the connection's role.
async fn graphql_ws(
    State(state): State<Arc<AppState>>,
    closing: Option<Extension<Closing>>,
    protocol: GraphQLProtocol,
    upgrade: WebSocketUpgrade,
) -> Response {
    let schema = state.schema.load_full().as_ref().clone();
    upgrade
        .protocols(ALL_WEBSOCKET_PROTOCOLS)
        .on_upgrade(move |stream| async move {
            let serving = GraphQLWebSocket::new(stream, schema, protocol)
                .on_connection_init(move |payload| {
                    let state = state.clone();
                    async move { subscriber_data(&state, payload).await }
                })
                .serve();
            let closed = async {
                match closing {
                    // An error means that the server is gone, which is a shutdown too.
                    Some(Extension(Closing(mut closing))) => {
                        let _ = closing.wait_for(|closing| *closing).await;
                    }
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                () = serving => {}
                () = closed => {}
            }
        })
}

/// Authenticates a WebSocket connection from its `connection_init` payload, and returns the data its
/// subscriptions run with. The connection gets a database connection of its own, with the role and
/// claims of its token set for the whole session, so row-level security applies to what it receives.
pub async fn subscriber_data(
    state: &AppState,
    payload: serde_json::Value,
) -> Result<Data, async_graphql::Error> {
    let mut headers = HeaderMap::new();
    let token = payload
        .get("Authorization")
        .or_else(|| payload.get("authorization"))
        .and_then(serde_json::Value::as_str);
    if let Some(token) = token {
        let value = HeaderValue::from_str(token)
            .map_err(|_| async_graphql::Error::new("invalid Authorization"))?;
        headers.insert(AUTHORIZATION, value);
    }
    let claims = state
        .jwt
        .authenticate(&headers)
        .await
        .map_err(|err| async_graphql::Error::new(err.to_string()))?;
    let role = match claims.get("role").and_then(|r| r.as_str()) {
        Some(role) => Some(role.to_owned()),
        None => state.default_role.clone(),
    };
    if let Some(allowed) = &state.allowed_roles {
        let permitted = role
            .as_deref()
            .is_some_and(|r| allowed.iter().any(|a| a == r));
        if !permitted {
            return Err(async_graphql::Error::new("this role is not allowed"));
        }
    }
    let connection = state.pool.get().await.map_err(|err| {
        tracing::error!("pool error: {err}");
        async_graphql::Error::new("database unavailable")
    })?;
    // Taken out of the pool: the session settings below stay with this connection, which closes
    // when the WebSocket does, so they never reach another request.
    let client = Object::take(connection);
    let settings = session_settings(role.as_deref(), &claims, state.statement_timeout_ms);
    if !settings.is_empty() {
        client
            .batch_execute(&set_config_sql(&settings, false))
            .await
            .map_err(|err| {
                tracing::error!("could not set the subscription session: {err}");
                async_graphql::Error::new("internal error")
            })?;
    }
    let mut data = Data::default();
    data.insert(Arc::new(SubscriberConnection(client)) as Arc<dyn Database>);
    data.insert(RequestAuth { role, claims });
    Ok(data)
}

/// A connection of one WebSocket, taken out of the pool, with its session settings applied.
struct SubscriberConnection(deadpool_postgres::ClientWrapper);

impl Database for SubscriberConnection {
    fn client(&self) -> &tokio_postgres::Client {
        &self.0
    }

    /// The role and claims are set for the session, not in a transaction.
    fn in_transaction(&self) -> bool {
        false
    }
}

async fn health() -> &'static str {
    "ok"
}

async fn graphiql_page() -> Html<&'static str> {
    Html(GRAPHIQL_HTML)
}

/// Server-Sent Events: one `schema` event after each schema reload, so the page fetches the schema
/// again. The stream stays open until the client disconnects.
async fn schema_events(
    State(state): State<Arc<AppState>>,
) -> Sse<impl tokio_stream::Stream<Item = Result<Event, Infallible>>> {
    // A lagged subscriber gets the same event: one refresh covers all the missed reloads.
    let events = BroadcastStream::new(state.schema.subscribe())
        .map(|_| Ok(Event::default().event("schema").data("reloaded")));
    Sse::new(events).keep_alive(KeepAlive::default())
}

/// The login settings of the GraphiQL page. Absent unless `--oidc-issuer` is set.
async fn auth_config(State(state): State<Arc<AppState>>) -> Response {
    match &state.oidc {
        Some(oidc) => Json(oidc.clone()).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

fn error(status: StatusCode, message: &str) -> Response {
    let body = serde_json::json!({ "errors": [{ "message": message }] });
    (status, Json(body)).into_response()
}

/// The digest a client names in `extensions.persistedQuery.sha256Hash`.
fn persisted_hash(extensions: Option<&serde_json::Value>) -> Option<&str> {
    extensions?
        .get("persistedQuery")?
        .get("sha256Hash")?
        .as_str()
}

#[cfg(test)]
mod tests {
    fn is_read_only(query: &str) -> bool {
        super::is_read_only(&mut async_graphql::Request::new(query))
    }

    #[test]
    fn only_documents_of_queries_are_read_only() {
        assert!(is_read_only("{ allUsers { totalCount } }"));
        assert!(is_read_only("query A { a } query B { b }"));
        assert!(!is_read_only(
            "mutation { createUser(input: {}) { clientMutationId } }"
        ));
        assert!(!is_read_only("query { a } mutation { b }"));
        assert!(!is_read_only("{ allUsers { "));
    }
}
