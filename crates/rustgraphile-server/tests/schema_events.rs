//! The GraphiQL page's event stream announces each schema reload. Needs no database: the pool is
//! created lazily and this route never uses it.

use std::sync::Arc;
use std::time::Duration;

use async_graphql::dynamic::{Field, FieldFuture, FieldValue, Object, Schema, TypeRef};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use rustgraphile_server::{AppState, JwtConfig, create_pool, router, shared_schema};
use tower::ServiceExt;

fn schema() -> Schema {
    let query = Object::new("Query").field(Field::new(
        "ok",
        TypeRef::named_nn(TypeRef::BOOLEAN),
        |_| FieldFuture::new(async { Ok(Some(FieldValue::value(true))) }),
    ));
    Schema::build("Query", None, None)
        .register(query)
        .finish()
        .expect("schema")
}

#[tokio::test]
async fn a_schema_reload_is_announced_on_the_event_stream() {
    let shared = shared_schema(schema());
    let state = AppState {
        schema: shared.clone(),
        pool: create_pool("postgres://127.0.0.1:1/unused", 1).expect("pool"),
        jwt: Arc::new(JwtConfig::default()),
        oidc: None,
        default_role: None,
        allowed_roles: None,
        statement_timeout_ms: None,
        request_timeout_ms: None,
        graphiql: true,
        persisted: None,
        max_upload_bytes: 1024,
        uploads: false,
    };
    let response = router(state)
        .oneshot(
            Request::get("/schema/events")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::OK);

    shared.store(Arc::new(schema()));

    let mut body = response.into_body();
    let mut seen = String::new();
    while !seen.contains("event: schema") {
        let frame = tokio::time::timeout(Duration::from_secs(5), body.frame())
            .await
            .expect("the reload event arrives")
            .expect("the stream stays open")
            .expect("frame");
        if let Ok(data) = frame.into_data() {
            seen.push_str(std::str::from_utf8(&data).expect("utf-8"));
        }
    }
    assert!(seen.contains("data: reloaded"), "event has no data: {seen}");
}
