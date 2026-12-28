//! HTTP-level tests against the fixture database, including RLS through JWT claims.

use std::sync::Arc;
use std::task::Poll;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use jsonwebtoken::{EncodingKey, Header, encode};
use rustgraphile_introspect::{connect, introspect};
use rustgraphile_model::{V5Inflector, build};
use rustgraphile_schema::{Database, SchemaOptions, build_schema};
use rustgraphile_server::{
    AppState, PersistedQueries, create_pool, query_digest, router, shared_schema, subscriber_data,
};
use serde_json::{Value, json};
use tower::ServiceExt;

const SECRET: &str = "test-secret";

async fn app(graphiql: bool) -> axum::Router {
    app_with(graphiql, None).await
}

async fn app_with(graphiql: bool, allowed_roles: Option<Vec<String>>) -> axum::Router {
    app_full(graphiql, allowed_roles, None).await
}

async fn app_full(
    graphiql: bool,
    allowed_roles: Option<Vec<String>>,
    persisted: Option<PersistedQueries>,
) -> axum::Router {
    router(state(graphiql, allowed_roles, persisted).await)
}

async fn state(
    graphiql: bool,
    allowed_roles: Option<Vec<String>>,
    persisted: Option<PersistedQueries>,
) -> AppState {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let mut client = connect(&url).await.expect("connect");
    let intro = introspect(&mut client, &["public".to_owned()])
        .await
        .expect("introspect");
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let schema = build_schema(model, &SchemaOptions::default()).expect("schema");
    AppState {
        schema: shared_schema(schema),
        pool: create_pool(&url, 4).expect("pool"),
        jwt: std::sync::Arc::new(rustgraphile_server::JwtConfig {
            secret: Some(SECRET.to_owned()),
            ..Default::default()
        }),
        oidc: None,
        default_role: Some("rustgraphile_anon".to_owned()),
        allowed_roles,
        statement_timeout_ms: Some(5_000),
        request_timeout_ms: None,
        graphiql,
        persisted,
        max_upload_bytes: 10 * 1024 * 1024,
        uploads: false,
    }
}

fn token(claims: Value) -> String {
    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(SECRET.as_bytes()).expect("key"),
    )
    .expect("encode")
}

async fn graphql(app: &axum::Router, query: &str, bearer: Option<&str>) -> (StatusCode, Value) {
    graphql_body(app, json!({ "query": query }), bearer).await
}

async fn graphql_body(
    app: &axum::Router,
    body: Value,
    bearer: Option<&str>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method("POST")
        .uri("/graphql")
        .header("content-type", "application/json");
    if let Some(bearer) = bearer {
        builder = builder.header("authorization", format!("Bearer {bearer}"));
    }
    let request = builder.body(Body::from(body.to_string())).unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn get(app: &axum::Router, path: &str) -> (StatusCode, String) {
    let request = Request::builder().uri(path).body(Body::empty()).unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

const TITLES: &str = "{ allPosts { totalCount nodes { headline status } } }";

#[tokio::test]
async fn anonymous_requests_use_the_default_role_and_its_policies() {
    let app = app(false).await;
    let (status, body) = graphql(&app, TITLES, None).await;
    assert_eq!(status, StatusCode::OK);
    // rustgraphile_anon may only read published posts (posts_public_read).
    assert_eq!(body["data"]["allPosts"]["totalCount"], 2);
    for node in body["data"]["allPosts"]["nodes"].as_array().unwrap() {
        assert_eq!(node["status"], "PUBLISHED");
    }
}

#[tokio::test]
async fn jwt_role_and_claims_drive_row_level_security() {
    let app = app(false).await;
    let jwt = token(json!({ "role": "rustgraphile_user", "user_id": 2 }));
    let (status, body) = graphql(&app, TITLES, Some(&jwt)).await;
    assert_eq!(status, StatusCode::OK);
    // posts_own: user 2 sees only their own post, "Hello Git".
    assert_eq!(body["data"]["allPosts"]["totalCount"], 1);
    assert_eq!(
        body["data"]["allPosts"]["nodes"][0]["headline"],
        "Hello Git"
    );

    let other = token(json!({ "role": "rustgraphile_user", "user_id": 3 }));
    let (_, body) = graphql(&app, TITLES, Some(&other)).await;
    assert_eq!(body["data"]["allPosts"]["nodes"][0]["status"], "ARCHIVED");
}

#[tokio::test]
async fn settings_do_not_leak_between_requests() {
    let app = app(false).await;
    let jwt = token(json!({ "role": "rustgraphile_user", "user_id": 1 }));
    let _ = graphql(&app, TITLES, Some(&jwt)).await;
    let (_, body) = graphql(&app, TITLES, None).await;
    assert_eq!(
        body["data"]["allPosts"]["totalCount"], 2,
        "back to anon after a user request"
    );
}

#[tokio::test]
async fn invalid_tokens_are_rejected_before_touching_the_database() {
    let app = app(false).await;
    let forged = encode(
        &Header::default(),
        &json!({ "role": "rustgraphile_user" }),
        &EncodingKey::from_secret(b"wrong").expect("key"),
    )
    .unwrap();
    let (status, body) = graphql(&app, TITLES, Some(&forged)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(
        body["errors"][0]["message"]
            .as_str()
            .unwrap()
            .contains("invalid token")
    );
}

#[tokio::test]
async fn graphql_errors_are_returned_with_ok_status() {
    let app = app(false).await;
    let (status, body) = graphql(&app, "{ doesNotExist }", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!body["errors"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn graphiql_is_served_only_when_enabled() {
    let enabled = app(true).await;
    let (status, html) = get(&enabled, "/").await;
    assert_eq!(status, StatusCode::OK);
    assert!(html.contains("\"/graphql\""));
    assert!(!html.contains("src=\"http"), "no external assets");

    let disabled = app(false).await;
    let (status, _) = get(&disabled, "/").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn graphiql_page_has_explorer_completion_and_both_panels() {
    let app = app(true).await;
    let (_, html) = get(&app, "/").await;
    // The minifier may drop the quotes around attribute values, so accept both forms.
    for id in [
        "fields",
        "suggest",
        "variables",
        "headers",
        "history",
        "docs",
        "highlight",
    ] {
        assert!(
            html.contains(&format!("id=\"{id}\"")) || html.contains(&format!("id={id}")),
            "missing element id {id}"
        );
    }
    for marker in ["__schema", "section-title", "tok-keyword"] {
        assert!(html.contains(marker), "missing {marker}");
    }
}

#[tokio::test]
async fn graphiql_script_runs_after_the_markup_it_uses() {
    // Inline scripts ignore `defer`, so the bundled script must follow the page markup.
    let app = app(true).await;
    let (_, html) = get(&app, "/").await;
    let script = html.find("<script").expect("inline script");
    let results = html
        .find("id=\"results\"")
        .or_else(|| html.find("id=results"))
        .expect("results pane");
    assert!(script > results, "script must come after the markup");
}

#[tokio::test]
async fn introspection_exposes_types_for_the_editor() {
    let app = app(false).await;
    let (status, body) = graphql(
        &app,
        "{ __schema { queryType { name } types { name } } }",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["__schema"]["queryType"]["name"], "Query");
    let names: Vec<&str> = body["data"]["__schema"]["types"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names.contains(&"User") && names.contains(&"PostStatus"));
}

#[tokio::test]
async fn roles_outside_the_allow_list_are_forbidden() {
    let app = app_with(false, Some(vec!["rustgraphile_anon".to_owned()])).await;
    let jwt = token(json!({ "role": "rustgraphile_user", "user_id": 2 }));
    let (status, body) = graphql(&app, TITLES, Some(&jwt)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["errors"][0]["message"], "this role is not allowed");

    let (status, _) = graphql(&app, TITLES, None).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "the listed default role still works"
    );
}

#[tokio::test]
async fn multipart_requests_are_refused_without_the_uploads_plugin() {
    let app = app(false).await;
    let boundary = "rustgraphile-boundary";
    let body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"operations\"\r\n\r\n{{\"query\":\"{{ __typename }}\"}}\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"map\"\r\n\r\n{{}}\r\n--{boundary}--\r\n"
    );
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/graphql")
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={boundary}"),
                )
                .body(Body::from(body))
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    assert!(String::from_utf8_lossy(&bytes).contains("`uploads` plugin"));
}

#[tokio::test]
async fn subscriptions_run_as_the_role_of_their_token() {
    let state = state(false, None, None).await;
    let bearer = format!(
        "Bearer {}",
        token(json!({ "role": "rustgraphile_user", "user_id": 1 }))
    );
    let data = subscriber_data(&state, json!({ "Authorization": bearer }))
        .await
        .expect("authenticated");
    let db = data
        .get(&std::any::TypeId::of::<Arc<dyn Database>>())
        .and_then(|value| value.downcast_ref::<Arc<dyn Database>>())
        .expect("a connection");
    let row = db
        .client()
        .query_one("SELECT current_user::text", &[])
        .await
        .expect("query");
    assert_eq!(row.get::<_, String>(0), "rustgraphile_user");
}

#[tokio::test]
async fn subscriptions_with_a_bad_token_or_a_disallowed_role_are_refused() {
    let state = state(false, Some(vec!["rustgraphile_user".to_owned()]), None).await;
    let bad_token = subscriber_data(&state, json!({ "Authorization": "Bearer nonsense" })).await;
    assert!(bad_token.is_err());
    // Without a token the role is the default one, which the allow-list refuses.
    let anonymous = subscriber_data(&state, json!({})).await;
    assert!(anonymous.is_err());
}

#[tokio::test]
async fn health_endpoint_reports_ok() {
    let app = app(false).await;
    let (status, body) = get(&app, "/health").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "ok");
}

#[tokio::test]
async fn only_allow_listed_queries_run_when_persisted_queries_are_configured() {
    let query = "{ allUsers(first: 1) { totalCount } }";
    let store = PersistedQueries::from_json(&json!({ query_digest(query): query }).to_string())
        .expect("store");
    let app = app_full(false, None, Some(store)).await;

    let (status, body) = graphql(&app, query, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["errors"][0]["message"],
        "only allow-listed persisted queries can run"
    );

    let by_hash = json!({
        "query": "",
        "extensions": { "persistedQuery": { "sha256Hash": query_digest(query) } }
    });
    let (status, body) = graphql_body(&app, by_hash, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["allUsers"]["totalCount"], 3);

    let unknown = json!({
        "query": "",
        "extensions": { "persistedQuery": { "sha256Hash": "00" } }
    });
    let (status, _) = graphql_body(&app, unknown, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

/// A zero-millisecond budget always expires, because a query needs at least one database round trip.
/// The request must then fail with 504, and the server must still answer afterwards.
#[tokio::test]
async fn a_request_over_its_timeout_is_cancelled_with_504() {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let mut client = connect(&url).await.expect("connect");
    let intro = introspect(&mut client, &["public".to_owned()])
        .await
        .expect("introspect");
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let schema = build_schema(model, &SchemaOptions::default()).expect("schema");
    let state = AppState {
        schema: shared_schema(schema),
        pool: create_pool(&url, 1).expect("pool"),
        jwt: std::sync::Arc::new(rustgraphile_server::JwtConfig {
            secret: Some(SECRET.to_owned()),
            ..Default::default()
        }),
        oidc: None,
        default_role: Some("rustgraphile_anon".to_owned()),
        allowed_roles: None,
        statement_timeout_ms: None,
        request_timeout_ms: Some(0),
        graphiql: false,
        persisted: None,
        max_upload_bytes: 10 * 1024 * 1024,
        uploads: false,
    };
    let app = router(state);
    let (status, body) = graphql(&app, "{ allUsers { totalCount } }", None).await;
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT, "{body}");
    // No database work, so it completes within the budget: the server still answers after a cancel.
    let (status, _) = graphql(&app, "{ __typename }", None).await;
    assert_eq!(status, StatusCode::OK);
}

/// Sends a multipart request whose `operations` part is `operations`.
async fn multipart(app: &axum::Router, operations: &str) -> (StatusCode, Value) {
    let body = format!(
        "--b\r\ncontent-disposition: form-data; name=\"operations\"\r\n\r\n{operations}\r\n\
         --b\r\ncontent-disposition: form-data; name=\"map\"\r\n\r\n{{}}\r\n--b--\r\n"
    );
    let request = Request::builder()
        .method("POST")
        .uri("/graphql")
        .header("content-type", "multipart/form-data; boundary=b")
        .body(Body::from(body))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn multipart_requests_run_with_the_uploads_plugin() {
    let mut on = state(false, None, None).await;
    on.uploads = true;
    let app = router(on.clone());
    let query = r#"{ "query": "{ allTags { totalCount } }" }"#;
    let (status, body) = multipart(&app, query).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["data"]["allTags"]["totalCount"], 2);
    let (status, _) = multipart(&app, "not json").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // The allow-list cannot be bypassed by sending the query as multipart.
    on.persisted = Some(PersistedQueries::default());
    let (status, body) = multipart(&router(on), query).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let message = body["errors"][0]["message"].as_str().unwrap();
    assert!(message.contains("not multipart"), "{message}");
}

#[tokio::test]
async fn malformed_and_oversized_bodies_are_refused() {
    let mut small = state(false, None, None).await;
    small.max_upload_bytes = 0;
    let app = router(small);
    let (status, body) = graphql_body(&app, json!({ "variables": {} }), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let message = body["errors"][0]["message"].as_str().unwrap();
    assert!(message.contains("invalid JSON body"), "{message}");

    let query = format!("{{ allTags {{ totalCount }} }} #{}", "x".repeat(64 * 1024));
    let (status, _) = graphql(&app, &query, None).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn variables_and_the_operation_name_select_what_runs() {
    let app = app(false).await;
    let body = json!({
        "query": "query A($n: Int) { allTags(first: $n) { nodes { name } } } query B { __typename }",
        "variables": { "n": 1 },
        "operationName": "A",
    });
    let (status, body) = graphql_body(&app, body, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["data"]["allTags"]["nodes"].as_array().unwrap().len(),
        1
    );
}

#[tokio::test]
async fn an_unreachable_database_is_reported_as_unavailable() {
    let mut down = state(false, None, None).await;
    // Port 1 refuses connections.
    down.pool = create_pool("postgres://postgres@127.0.0.1:1/none", 1).expect("pool");
    let (status, body) = graphql(&router(down.clone()), TITLES, None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["errors"][0]["message"], "database unavailable");

    let err = subscriber_data(&down, json!({}))
        .await
        .expect_err("no connection");
    assert_eq!(err.message, "database unavailable");
}

#[tokio::test]
async fn a_failing_root_field_leaves_its_siblings_their_results() {
    let query = "{ allTags { totalCount } addOne(arg0: 2147483647) toSlug(title: \"A B\") }";
    // With a role the fields run in one transaction, and without one as plain statements.
    let with_role = state(false, None, None).await;
    let mut plain = with_role.clone();
    plain.default_role = None;
    plain.statement_timeout_ms = None;
    for state in [with_role, plain] {
        let (status, body) = graphql(&router(state), query, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body["data"]["allTags"]["totalCount"], 2, "{body}");
        assert_eq!(body["data"]["toSlug"], "a-b");
        assert_eq!(body["data"]["addOne"], Value::Null);
        assert_eq!(body["errors"].as_array().unwrap().len(), 1, "{body}");
        assert_eq!(body["errors"][0]["message"], "integer out of range");
    }
}

#[tokio::test]
async fn the_login_settings_are_served_only_when_configured() {
    let mut state = state(true, None, None).await;
    let (status, _) = get(&router(state.clone()), "/auth-config").await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    state.oidc = Some(rustgraphile_server::OidcPublic {
        client_id: "explorer".to_owned(),
        authorization_endpoint: "https://issuer.example/authorize".to_owned(),
        token_endpoint: "https://issuer.example/token".to_owned(),
        scope: "openid".to_owned(),
        token: "access_token".to_owned(),
    });
    let (status, body) = get(&router(state), "/auth-config").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains("https://issuer.example/authorize"), "{body}");
}

/// Polls `future` until it completes or has been polled `polls` times, then drops it, as axum drops a
/// request whose client disconnects. True when it completed.
async fn abandon_after<T>(future: impl Future<Output = T>, polls: usize) -> bool {
    let mut future = std::pin::pin!(future);
    let mut done = 0;
    std::future::poll_fn(|cx| {
        done += 1;
        match future.as_mut().poll(cx) {
            Poll::Ready(_) => Poll::Ready(true),
            Poll::Pending if done >= polls => Poll::Ready(false),
            Poll::Pending => Poll::Pending,
        }
    })
    .await
}

/// A client can disconnect at any point of its request. Whatever the point, the next request on the
/// same connection must not run with its role and claims, nor see its uncommitted writes.
#[tokio::test]
async fn an_abandoned_request_leaves_nothing_on_its_connection() {
    let mut state = state(false, None, None).await;
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    state.pool = create_pool(&url, 1).expect("pool");
    state.default_role = None;
    state.statement_timeout_ms = None;
    let app = router(state);
    let bearer = token(json!({ "role": "rustgraphile_user", "user_id": 1, "exp": 4102444800_u64 }));
    // The duplicate name fails the request, so it commits nothing even when it completes.
    let write = r#"mutation {
        a: createTag(input: { tag: { name: "abandoned" } }) { clientMutationId }
        b: createTag(input: { tag: { name: "abandoned" } }) { clientMutationId }
    }"#;
    for query in ["{ me }", write] {
        let mut abandoned = 0;
        while !abandon_after(graphql(&app, query, Some(&bearer)), abandoned + 1).await {
            abandoned += 1;
            let next = r#"{ me tagByName(name: "abandoned") { name } }"#;
            let (_, body) = graphql(&app, next, None).await;
            assert_eq!(
                body,
                json!({ "data": { "me": {}, "tagByName": null } }),
                "after {query} was dropped at poll {abandoned}"
            );
        }
        assert!(abandoned > 1, "{query} was never dropped midway");
    }
}
