//! GraphQL over a real WebSocket: the connection authenticates in `connection_init`, and what it runs
//! is subject to the row-level security of its token's role.

use std::sync::Arc;

use async_graphql::dynamic::{FieldValue, SubscriptionField, SubscriptionFieldFuture, TypeRef};
use futures_util::{SinkExt, StreamExt};
use jsonwebtoken::{EncodingKey, Header, encode};
use rustgraphile_introspect::{connect, introspect};
use rustgraphile_model::{Model, V5Inflector, build};
use rustgraphile_schema::{Database, Plugin, SchemaOptions, build_schema};
use rustgraphile_server::{AppState, JwtConfig, create_pool, router, shared_schema};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const SECRET: &str = "test-secret";

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// Adds `Subscription.visiblePosts`, which yields the number of posts the connection's role can see.
#[derive(Debug)]
struct VisiblePosts;

impl Plugin for VisiblePosts {
    fn name(&self) -> &'static str {
        "visible-posts"
    }

    fn subscription_fields(&self, _model: &Model) -> Vec<SubscriptionField> {
        vec![SubscriptionField::new(
            "visiblePosts",
            TypeRef::named_nn(TypeRef::INT),
            |ctx| {
                SubscriptionFieldFuture::new(async move {
                    let db = ctx.data::<Arc<dyn Database>>()?;
                    let row = db
                        .client()
                        .query_one("SELECT count(*) FROM posts", &[])
                        .await?;
                    let count = Value::from(row.get::<_, i64>(0));
                    Ok(futures_util::stream::iter([Ok(FieldValue::value(
                        async_graphql::Value::from_json(count)?,
                    ))]))
                })
            },
        )]
    }
}

/// Serves the fixture schema on a local port, and opens a WebSocket to it.
async fn open() -> Socket {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let mut client = connect(&url).await.expect("connect");
    let intro = introspect(&mut client, &["public".to_owned()])
        .await
        .expect("introspect");
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let schema = build_schema(
        model,
        &SchemaOptions {
            subscriptions: Some(tokio::sync::broadcast::channel(1).0),
            plugins: vec![Arc::new(VisiblePosts)],
            ..SchemaOptions::default()
        },
    )
    .expect("schema");
    let app = router(AppState {
        schema: shared_schema(schema),
        pool: create_pool(&url, 2).expect("pool"),
        jwt: Arc::new(JwtConfig {
            secret: Some(SECRET.to_owned()),
            ..JwtConfig::default()
        }),
        oidc: None,
        default_role: Some("rustgraphile_anon".to_owned()),
        allowed_roles: None,
        statement_timeout_ms: None,
        request_timeout_ms: None,
        graphiql: false,
        persisted: None,
        max_upload_bytes: 1024,
        uploads: false,
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("address");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let mut request = format!("ws://{addr}/graphql/ws")
        .into_client_request()
        .expect("request");
    request.headers_mut().insert(
        "sec-websocket-protocol",
        "graphql-transport-ws".parse().expect("header"),
    );
    let (socket, _) = tokio_tungstenite::connect_async(request)
        .await
        .expect("upgrade");
    socket
}

async fn send(socket: &mut Socket, message: Value) {
    socket
        .send(Message::text(message.to_string()))
        .await
        .expect("send");
}

/// The next JSON message, or `None` when the server closes the connection.
async fn receive(socket: &mut Socket) -> Option<Value> {
    loop {
        match socket.next().await?.ok()? {
            Message::Text(text) => return serde_json::from_str(text.as_str()).ok(),
            Message::Close(_) => return None,
            _ => {}
        }
    }
}

#[tokio::test]
async fn a_connection_runs_as_the_role_of_its_token() {
    let token = encode(
        &Header::default(),
        &json!({ "role": "rustgraphile_user", "user_id": 2 }),
        &EncodingKey::from_secret(SECRET.as_bytes()).expect("key"),
    )
    .expect("token");
    let mut socket = open().await;
    send(
        &mut socket,
        json!({ "type": "connection_init", "payload": { "Authorization": format!("Bearer {token}") } }),
    )
    .await;
    let ack = receive(&mut socket).await.expect("ack");
    assert_eq!(ack["type"], "connection_ack");

    send(
        &mut socket,
        json!({
            "id": "1",
            "type": "subscribe",
            "payload": { "query": "subscription { visiblePosts }" },
        }),
    )
    .await;
    let next = receive(&mut socket).await.expect("result");
    assert_eq!(next["type"], "next", "{next}");
    // User 2 sees only their own post, out of four.
    assert_eq!(
        next["payload"]["data"],
        json!({ "visiblePosts": 1 }),
        "{next}"
    );
}

#[tokio::test]
async fn a_connection_with_a_bad_token_is_closed_without_an_ack() {
    let mut socket = open().await;
    send(
        &mut socket,
        json!({ "type": "connection_init", "payload": { "Authorization": "Bearer forged" } }),
    )
    .await;
    while let Some(message) = receive(&mut socket).await {
        assert_ne!(message["type"], "connection_ack");
    }
}
