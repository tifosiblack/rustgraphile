//! The model follows the privileges of the connecting role, as PostGraphile's PgRBAC plugin does.

use rustgraphile_introspect::{connect, introspect};
use rustgraphile_model::{V5Inflector, build};

#[tokio::test]
async fn the_model_follows_the_grants_of_the_connecting_role() {
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    let mut client = connect(&url).await.expect("connect");
    let role = format!("grants_test_{}", std::process::id());
    client
        .batch_execute(&format!(
            "CREATE ROLE {role} NOLOGIN; \
             GRANT USAGE ON SCHEMA public TO {role}; \
             GRANT SELECT ON users TO {role}; \
             GRANT INSERT (username, email) ON users TO {role}; \
             GRANT SELECT (id, title) ON posts TO {role};"
        ))
        .await
        .expect("grants");

    client
        .batch_execute(&format!("SET ROLE {role}"))
        .await
        .expect("set role");
    let intro = introspect(&mut client, &["public".to_owned()])
        .await
        .expect("introspect");
    client
        .batch_execute(&format!(
            "RESET ROLE; REVOKE ALL ON ALL TABLES IN SCHEMA public FROM {role}; \
             REVOKE USAGE ON SCHEMA public FROM {role}; DROP ROLE {role};"
        ))
        .await
        .expect("cleanup");

    let model = build(&intro, &V5Inflector).expect("model");
    let users = model.resource("public", "users").expect("users");
    assert!(users.behavior.select);
    assert!(users.behavior.insert, "column insert grants enable inserts");
    assert!(!users.behavior.update);
    assert!(!users.behavior.delete);
    let tags = users
        .fields
        .iter()
        .find(|f| f.column == "tags")
        .expect("tags");
    assert!(!tags.behavior.insert, "no insert grant on tags");

    let posts = model.resource("public", "posts").expect("posts");
    assert!(
        posts.behavior.select,
        "a selectable column makes the table selectable"
    );
    let title = posts
        .fields
        .iter()
        .find(|f| f.column == "title")
        .expect("title");
    let body = posts
        .fields
        .iter()
        .find(|f| f.column == "body")
        .expect("body");
    assert!(title.behavior.select);
    assert!(!body.behavior.select, "body is not granted");
    assert!(!posts.behavior.insert);

    let profiles = model.resource("public", "profiles").expect("profiles");
    assert!(!profiles.behavior.select, "no grant on profiles");
}
