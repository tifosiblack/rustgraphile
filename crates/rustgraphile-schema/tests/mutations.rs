//! Mutations executed through the GraphQL schema against the fixture database.
//! Each test runs inside a transaction that is rolled back.

mod common;

use std::sync::Arc;

use async_graphql::Request;
use async_graphql::dynamic::Schema;
use common::{TestDb, client, introspect_schemas};
use rustgraphile_model::{V5Inflector, build};
use rustgraphile_schema::{Database, SchemaOptions, build_schema};
use serde_json::{Value, json};

struct Env {
    schema: Schema,
    db: Arc<dyn Database>,
}

async fn begin() -> Env {
    begin_with(&SchemaOptions::default()).await
}

async fn begin_with(options: &SchemaOptions) -> Env {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let schema = build_schema(model, options).expect("schema");
    let client = client().await;
    client.batch_execute("BEGIN").await.expect("begin");
    Env {
        schema,
        db: Arc::new(TestDb(client)),
    }
}

async fn end(env: &Env) {
    let db = env.db.client();
    db.batch_execute("ROLLBACK").await.expect("rollback");
}

async fn execute(env: &Env, query: &str) -> async_graphql::Response {
    env.schema
        .execute(Request::new(query).data(env.db.clone()))
        .await
}

async fn run(env: &Env, query: &str) -> Value {
    let response = execute(env, query).await;
    assert!(response.errors.is_empty(), "errors: {:?}", response.errors);
    serde_json::to_value(&response.data).expect("json")
}

#[tokio::test]
async fn create_mutation_inserts_and_returns_the_user() {
    let env = begin().await;
    let data = run(
        &env,
        r#"mutation {
            createUser(input: { user: { username: "zoe", email: "zoe@example.com" } }) {
                user { username email id }
            }
        }"#,
    )
    .await;
    assert_eq!(data["createUser"]["user"]["username"], "zoe");
    assert!(data["createUser"]["user"]["id"].is_string());

    let count = run(&env, "{ allUsers { totalCount } }").await;
    assert_eq!(count["allUsers"]["totalCount"], 4);
    end(&env).await;
}

#[tokio::test]
async fn missing_required_inputs_fail_validation() {
    let env = begin().await;
    let response = execute(
        &env,
        r#"mutation { createUser(input: { user: { username: "zoe" } }) { user { username } } }"#,
    )
    .await;
    assert!(!response.errors.is_empty(), "email is required");
    end(&env).await;
}

#[tokio::test]
async fn update_by_unique_key_changes_only_the_patch() {
    let env = begin().await;
    let data = run(
        &env,
        r#"mutation {
            updateUserByRowId(input: { rowId: 2, userPatch: { username: "linus2" } }) {
                user { username email }
            }
        }"#,
    )
    .await;
    assert_eq!(data["updateUserByRowId"]["user"]["username"], "linus2");
    assert_eq!(
        data["updateUserByRowId"]["user"]["email"],
        "linus@example.com"
    );
    end(&env).await;
}

#[tokio::test]
async fn update_by_node_id_uses_the_id_from_a_query() {
    let env = begin().await;
    let first = run(&env, "{ userByRowId(rowId: 3) { id } }").await;
    let node_id = first["userByRowId"]["id"].as_str().unwrap().to_owned();

    let mutation = format!(
        r#"mutation {{ updateUser(input: {{ id: "{node_id}", userPatch: {{ username: "grace2" }} }}) {{ user {{ username }} }} }}"#
    );
    let data = run(&env, &mutation).await;
    assert_eq!(data["updateUser"]["user"]["username"], "grace2");
    end(&env).await;
}

#[tokio::test]
async fn delete_by_key_returns_the_removed_user_and_its_node_id() {
    let env = begin().await;
    let data = run(
        &env,
        r#"mutation {
            deleteUserByRowId(input: { rowId: 3 }) { deletedUserId user { username } }
        }"#,
    )
    .await;
    assert_eq!(data["deleteUserByRowId"]["user"]["username"], "grace");
    assert!(data["deleteUserByRowId"]["deletedUserId"].is_string());

    let after = run(&env, "{ allUsers { totalCount } }").await;
    assert_eq!(after["allUsers"]["totalCount"], 2);
    end(&env).await;
}

#[tokio::test]
async fn constraint_violations_return_sqlstate_extensions() {
    let env = begin().await;
    let response = execute(
        &env,
        r#"mutation {
            createUser(input: { user: { username: "ada", email: "dup@example.com" } }) {
                user { username }
            }
        }"#,
    )
    .await;
    let error = response.errors.first().expect("unique violation");
    let extensions = error.extensions.as_ref().expect("extensions");
    let as_json = serde_json::to_value(extensions).unwrap();
    assert_eq!(as_json["code"], json!("23505"));
    assert_eq!(as_json["constraint"], json!("users_username_key"));
    end(&env).await;
}

#[tokio::test]
async fn mutation_names_and_payloads_follow_v5_conventions() {
    let env = begin().await;
    let sdl = env.schema.sdl();
    assert!(sdl.contains("type Mutation"));
    let sdl = common::compact(&sdl);
    assert!(sdl.contains("createUser(input: CreateUserInput!): CreateUserPayload"));
    assert!(sdl.contains("updateUserByRowId(input: UpdateUserByRowIdInput!): UpdateUserPayload"));
    assert!(sdl.contains("deleteUserByRowId(input: DeleteUserByRowIdInput!): DeleteUserPayload"));
    assert!(sdl.contains("userPatch: UserPatch!"));
    end(&env).await;
}

/// An uploaded file whose content the test wrote to a temporary file.
fn upload(name: &str, bytes: &[u8]) -> async_graphql::UploadValue {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "rustgraphile-test-{name}-{}-{nanos}",
        std::process::id()
    ));
    std::fs::write(&path, bytes).expect("write upload");
    let content = std::fs::File::open(&path).expect("open upload");
    std::fs::remove_file(&path).expect("remove upload");
    async_graphql::UploadValue {
        filename: name.to_owned(),
        content_type: None,
        content,
    }
}

const CREATE_ATTACHMENT: &str = "mutation ($file: Upload) { createAttachment(input: { attachment: { name: \"logo\", content: $file } }) { attachment { name } } }";

/// A schema with the `uploads` plugin's option on.
async fn begin_with_uploads() -> Env {
    begin_with(&SchemaOptions {
        uploads: true,
        ..SchemaOptions::default()
    })
    .await
}

#[tokio::test]
async fn without_the_uploads_plugin_bytea_columns_take_base64_only() {
    let env = begin().await;
    assert!(!env.schema.sdl().contains("scalar Upload"));
    let mut request = Request::new(CREATE_ATTACHMENT)
        .variables(async_graphql::Variables::from_json(json!({ "file": null })))
        .data(env.db.clone())
        .data(rustgraphile_schema::UploadCount(1));
    request.set_upload("variables.file", upload("logo.png", b"png"));
    let response = env.schema.execute(request).await;
    assert!(
        response.errors.iter().any(|e| e.message.contains("Upload")),
        "{:?}",
        response.errors
    );
    let response = execute(
        &env,
        r#"mutation { createAttachment(input: { attachment: { name: "logo", content: "cG5n" } }) { attachment { content } } }"#,
    )
    .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = response.data.into_json().expect("json");
    assert_eq!(data["createAttachment"]["attachment"]["content"], "cG5n");
    end(&env).await;
}

#[tokio::test]
async fn uploaded_files_are_stored_in_bytea_columns() {
    let env = begin_with_uploads().await;
    let bytes = b"\x89PNG\r\n\x1a\n\x00binary\xff";
    let mut request = Request::new(CREATE_ATTACHMENT)
        .variables(async_graphql::Variables::from_json(json!({ "file": null })))
        .data(env.db.clone())
        .data(rustgraphile_schema::UploadCount(1));
    request.set_upload("variables.file", upload("logo.png", bytes));
    let response = env.schema.execute(request).await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);

    let stored: Vec<u8> = env
        .db
        .client()
        .query_one("SELECT content FROM attachments WHERE name = 'logo'", &[])
        .await
        .expect("row")
        .get(0);
    assert_eq!(stored, bytes);
    end(&env).await;
}

#[tokio::test]
async fn uploads_larger_than_the_limit_are_refused() {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let options = SchemaOptions {
        uploads: true,
        max_upload_bytes: Some(4),
        ..SchemaOptions::default()
    };
    let schema = build_schema(model, &options).expect("schema");
    let env = begin().await;
    let mut request = Request::new(CREATE_ATTACHMENT)
        .variables(async_graphql::Variables::from_json(json!({ "file": null })))
        .data(env.db.clone())
        .data(rustgraphile_schema::UploadCount(1));
    request.set_upload("variables.file", upload("big.bin", b"more than four bytes"));
    let response = schema.execute(request).await;
    assert!(
        response
            .errors
            .iter()
            .any(|e| e.message.contains("upload limit")),
        "{:?}",
        response.errors
    );
    end(&env).await;
}

#[tokio::test]
async fn placeholders_without_a_file_are_refused() {
    let env = begin_with_uploads().await;
    // A forged placeholder names a file the request never sent. It must fail as an error, not panic.
    let request = Request::new(CREATE_ATTACHMENT)
        .variables(async_graphql::Variables::from_json(
            json!({ "file": "#__graphql_file__:7" }),
        ))
        .data(env.db.clone());
    let response = env.schema.execute(request).await;
    assert!(
        response
            .errors
            .iter()
            .any(|e| e.message.contains("unknown file upload")),
        "{:?}",
        response.errors
    );
    end(&env).await;
}

/// Keeps uploads in memory and returns a key for them, as an upload store does.
#[derive(Debug, Default)]
struct MemoryStore(std::sync::Mutex<Vec<rustgraphile_schema::UploadedFile>>);

impl rustgraphile_schema::UploadStore for MemoryStore {
    fn store(
        &self,
        file: rustgraphile_schema::UploadedFile,
    ) -> rustgraphile_schema::StoreFuture<'_> {
        Box::pin(async move {
            let key = format!("memory/{}", file.filename);
            self.0.lock().expect("lock").push(file);
            Ok(key)
        })
    }
}

#[tokio::test]
async fn upload_columns_keep_the_key_their_store_returns() {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let store = Arc::new(MemoryStore::default());
    let options = SchemaOptions {
        upload_store: Some(store.clone()),
        ..SchemaOptions::default()
    };
    let schema = build_schema(model, &options).expect("schema");
    let client = client().await;
    client.batch_execute("BEGIN").await.expect("begin");
    let db: Arc<dyn Database> = Arc::new(TestDb(client));

    let mut request = Request::new(
        "mutation ($file: Upload) { createStoredDocument(input: { storedDocument: { title: \"logo\", fileKey: $file } }) { storedDocument { title fileKey } } }",
    )
    .variables(async_graphql::Variables::from_json(json!({ "file": null })))
    .data(db.clone())
    .data(rustgraphile_schema::UploadCount(1));
    request.set_upload("variables.file", upload("logo.png", b"hello"));
    let response = schema.execute(request).await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = response.data.into_json().expect("json");
    assert_eq!(
        data["createStoredDocument"]["storedDocument"]["fileKey"],
        "memory/logo.png"
    );

    let stored: Vec<(String, Vec<u8>)> = store
        .0
        .lock()
        .expect("lock")
        .iter()
        .map(|file| (file.filename.clone(), file.bytes.clone()))
        .collect();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].0, "logo.png");
    assert_eq!(stored[0].1, b"hello");
    db.client()
        .batch_execute("ROLLBACK")
        .await
        .expect("rollback");
}

#[tokio::test]
async fn bulk_mutations_create_update_and_delete_many_rows() {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let options = SchemaOptions {
        bulk_mutations: true,
        ..SchemaOptions::default()
    };
    let schema = build_schema(model, &options).expect("schema");
    let client = client().await;
    client.batch_execute("BEGIN").await.expect("begin");
    let db: Arc<dyn Database> = Arc::new(TestDb(client));
    let run = |query: &'static str| {
        let (schema, db) = (schema.clone(), db.clone());
        async move { schema.execute(Request::new(query).data(db)).await }
    };
    let ids = |data: &Value, field: &str| -> Vec<i64> {
        let mut ids: Vec<i64> = data[field]["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|n| n["rowId"].as_i64().expect("rowId"))
            .collect();
        ids.sort();
        ids
    };

    // Two new rows; the second takes every column's default.
    let created = run(
        r#"mutation { createCatalogItems(input: { items: [{ rowId: 100, address: "10.1.1.1" }, { rowId: 101 }] }) { affected items { rowId address } } }"#,
    )
    .await;
    assert!(created.errors.is_empty(), "{:?}", created.errors);
    let created = created.data.into_json().expect("json");
    assert_eq!(created["createCatalogItems"]["affected"], 2);
    assert_eq!(ids(&created, "createCatalogItems"), [100, 101]);

    // DoNothing skips the row that exists (1) and inserts the new one (102).
    let skipped = run(
        r#"mutation { createCatalogItems(input: { onConflict: DoNothing, items: [{ rowId: 1 }, { rowId: 102 }] }) { affected items { rowId } } }"#,
    )
    .await;
    assert!(skipped.errors.is_empty(), "{:?}", skipped.errors);
    let skipped = skipped.data.into_json().expect("json");
    assert_eq!(skipped["createCatalogItems"]["affected"], 1);
    assert_eq!(ids(&skipped, "createCatalogItems"), [102]);

    // Replace updates the existing row 3 in place.
    let replaced = run(
        r#"mutation { createCatalogItems(input: { onConflict: Replace, items: [{ rowId: 3, address: "10.9.9.9" }] }) { affected items { rowId address } } }"#,
    )
    .await;
    assert!(replaced.errors.is_empty(), "{:?}", replaced.errors);
    let replaced = replaced.data.into_json().expect("json");
    assert_eq!(replaced["createCatalogItems"]["affected"], 1);
    // PostgreSQL reads back an inet with its netmask.
    assert_eq!(
        replaced["createCatalogItems"]["items"][0]["address"],
        "10.9.9.9/32"
    );

    // Update every row with an id above 99: 100, 101 and 102.
    let updated = run(
        r#"mutation { updateCatalogItems(condition: { rowId: { greaterThan: 99 } }, patch: { address: "10.2.2.2" }) { affected items { rowId address } } }"#,
    )
    .await;
    assert!(updated.errors.is_empty(), "{:?}", updated.errors);
    let updated = updated.data.into_json().expect("json");
    assert_eq!(updated["updateCatalogItems"]["affected"], 3);
    assert_eq!(ids(&updated, "updateCatalogItems"), [100, 101, 102]);
    assert!(
        updated["updateCatalogItems"]["items"]
            .as_array()
            .expect("items")
            .iter()
            .all(|n| n["address"] == "10.2.2.2/32")
    );

    // Delete the same rows; the deleted rows come back as items.
    let deleted = run(
        r#"mutation { deleteCatalogItems(condition: { rowId: { greaterThan: 99 } }) { affected items { rowId } } }"#,
    )
    .await;
    assert!(deleted.errors.is_empty(), "{:?}", deleted.errors);
    let deleted = deleted.data.into_json().expect("json");
    assert_eq!(deleted["deleteCatalogItems"]["affected"], 3);
    assert_eq!(ids(&deleted, "deleteCatalogItems"), [100, 101, 102]);

    // Plain insert: an existing primary key is an error. This runs last because it aborts the transaction.
    let conflicting =
        run(r#"mutation { createCatalogItems(input: { items: [{ rowId: 1 }] }) { affected } }"#)
            .await;
    assert!(!conflicting.errors.is_empty());

    db.client()
        .batch_execute("ROLLBACK")
        .await
        .expect("rollback");
}

#[tokio::test]
async fn bulk_create_writes_nested_children_under_their_parent() {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let options = SchemaOptions {
        bulk_mutations: true,
        ..SchemaOptions::default()
    };
    let schema = build_schema(model, &options).expect("schema");
    let client = client().await;
    client.batch_execute("BEGIN").await.expect("begin");
    let db: Arc<dyn Database> = Arc::new(TestDb(client));

    let response = schema
        .execute(
            Request::new(
                r#"mutation {
                    createUsers(input: { onConflict: Error, items: [
                        { username: "nested", email: "nested@example.com", postsByAuthorId: [
                            { headline: "first", body: "hi" },
                            { headline: "second" }
                        ] },
                        { username: "plain", email: "plain@example.com" }
                    ] }) {
                        affected
                        items { username postsByAuthorId { nodes { headline } } }
                    }
                }"#,
            )
            .data(db.clone()),
        )
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = response.data.into_json().expect("json");
    assert_eq!(data["createUsers"]["affected"], 2);

    let items = data["createUsers"]["items"].as_array().expect("items");
    let headlines = |username: &str| -> Vec<String> {
        let item = items
            .iter()
            .find(|i| i["username"] == username)
            .expect("written user");
        let mut headlines: Vec<String> = item["postsByAuthorId"]["nodes"]
            .as_array()
            .expect("nodes")
            .iter()
            .map(|n| n["headline"].as_str().expect("headline").to_owned())
            .collect();
        headlines.sort();
        headlines
    };
    assert_eq!(headlines("nested"), ["first", "second"]);
    assert!(headlines("plain").is_empty());

    db.client()
        .batch_execute("ROLLBACK")
        .await
        .expect("rollback");
}

#[tokio::test]
async fn replace_deletes_nested_children_missing_from_the_payload() {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let options = SchemaOptions {
        bulk_mutations: true,
        ..SchemaOptions::default()
    };
    let schema = build_schema(model, &options).expect("schema");
    let client = client().await;
    client.batch_execute("BEGIN").await.expect("begin");
    let db: Arc<dyn Database> = Arc::new(TestDb(client));
    let run = |query: String| {
        let (schema, db) = (schema.clone(), db.clone());
        async move { schema.execute(Request::new(query).data(db)).await }
    };

    let created = run(r#"mutation {
        createUsers(input: { onConflict: Error, items: [
            { username: "keeper", email: "keeper@example.com", postsByAuthorId: [
                { headline: "a" }, { headline: "b" }
            ] }
        ] }) { items { rowId postsByAuthorId { nodes { rowId headline } } } }
    }"#
    .to_owned())
    .await;
    assert!(created.errors.is_empty(), "{:?}", created.errors);
    let created = created.data.into_json().expect("json");
    let user = &created["createUsers"]["items"][0];
    let user_id = user["rowId"].as_i64().expect("user rowId");
    let posts = user["postsByAuthorId"]["nodes"].as_array().expect("nodes");
    let kept_id = posts.iter().find(|p| p["headline"] == "a").expect("post a")["rowId"]
        .as_i64()
        .expect("post rowId");

    let replaced = run(format!(
        r#"mutation {{
            createUsers(input: {{ onConflict: Replace, items: [
                {{ rowId: {user_id}, username: "keeper", email: "keeper@example.com",
                   postsByAuthorId: [{{ rowId: {kept_id}, headline: "a2" }}] }}
            ] }}) {{ items {{ postsByAuthorId {{ nodes {{ headline }} }} }} }}
        }}"#
    ))
    .await;
    assert!(replaced.errors.is_empty(), "{:?}", replaced.errors);
    let replaced = replaced.data.into_json().expect("json");
    let headlines: Vec<&str> = replaced["createUsers"]["items"][0]["postsByAuthorId"]["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .map(|n| n["headline"].as_str().expect("headline"))
        .collect();
    assert_eq!(headlines, ["a2"]);

    db.client()
        .batch_execute("ROLLBACK")
        .await
        .expect("rollback");
}

#[tokio::test]
async fn replace_keeps_the_columns_an_item_leaves_out() {
    let options = SchemaOptions {
        bulk_mutations: true,
        ..SchemaOptions::default()
    };
    let env = begin_with(&options).await;
    let created = run(
        &env,
        r#"mutation {
            createUsers(input: { items: [
                { username: "left", email: "left@example.com", tags: ["a"] },
                { username: "kept", email: "kept@example.com", tags: ["a"] }
            ] }) { items { rowId } }
        }"#,
    )
    .await;
    let rows = created["createUsers"]["items"].as_array().expect("items");
    let (left, kept) = (rows[0]["rowId"].as_i64(), rows[1]["rowId"].as_i64());
    let (left, kept) = (left.expect("left"), kept.expect("kept"));

    // The second item leaves `tags` out, so its row must keep `["a"]`.
    let replaced = run(
        &env,
        &format!(
            r#"mutation {{
                createUsers(input: {{ onConflict: Replace, items: [
                    {{ rowId: {left}, username: "left", email: "left@example.com", tags: ["b"] }},
                    {{ rowId: {kept}, username: "kept2", email: "kept@example.com" }}
                ] }}) {{ items {{ rowId username tags }} }}
            }}"#
        ),
    )
    .await;
    let rows = replaced["createUsers"]["items"].as_array().expect("items");
    let kept_row = rows.iter().find(|r| r["rowId"] == kept).expect("kept row");
    assert_eq!(kept_row["username"], "kept2");
    assert_eq!(kept_row["tags"], json!(["a"]));
    let left_row = rows.iter().find(|r| r["rowId"] == left).expect("left row");
    assert_eq!(left_row["tags"], json!(["b"]));
    end(&env).await;
}

#[tokio::test]
async fn replace_rejects_two_items_with_the_same_key() {
    let options = SchemaOptions {
        bulk_mutations: true,
        ..SchemaOptions::default()
    };
    let env = begin_with(&options).await;
    let response = execute(
        &env,
        r#"mutation {
            createCatalogItems(input: { onConflict: Replace, items: [
                { rowId: 1, address: "10.1.1.1" }, { rowId: 1 }
            ] }) { affected }
        }"#,
    )
    .await;
    assert!(!response.errors.is_empty());
    end(&env).await;
}

#[tokio::test]
async fn mutation_payload_query_field_sees_the_written_row() {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let schema = build_schema(model, &SchemaOptions::default()).expect("schema");
    let client = client().await;
    client.batch_execute("BEGIN").await.expect("begin");
    let db: Arc<dyn Database> = Arc::new(TestDb(client));

    let response = schema
        .execute(
            Request::new(
                r#"mutation {
                    createUser(input: { user: { username: "payload", email: "payload@example.com" } }) {
                        user { rowId }
                        query { allUsers { totalCount } }
                    }
                }"#,
            )
            .data(db.clone()),
        )
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = response.data.into_json().expect("json");
    // The fixture has three users; the mutation's row is visible to the payload's query.
    assert_eq!(data["createUser"]["query"]["allUsers"]["totalCount"], 4);

    db.client()
        .batch_execute("ROLLBACK")
        .await
        .expect("rollback");
}

#[tokio::test]
async fn client_mutation_id_is_echoed_on_the_payload() {
    let intro = introspect_schemas(&["public"]).await;
    let model = Arc::new(build(&intro, &V5Inflector).expect("model"));
    let schema = build_schema(model, &SchemaOptions::default()).expect("schema");
    let client = client().await;
    client.batch_execute("BEGIN").await.expect("begin");
    let db: Arc<dyn Database> = Arc::new(TestDb(client));

    let response = schema
        .execute(
            Request::new(
                r#"mutation {
                    echoed: createUser(input: { clientMutationId: "req-1",
                        user: { username: "echo", email: "echo@example.com" } }) {
                        clientMutationId user { rowId }
                    }
                    omitted: createUser(input: {
                        user: { username: "omitted", email: "omitted@example.com" } }) {
                        clientMutationId user { rowId }
                    }
                }"#,
            )
            .data(db.clone()),
        )
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let data = response.data.into_json().expect("json");
    assert_eq!(data["echoed"]["clientMutationId"], "req-1");
    assert!(data["omitted"]["clientMutationId"].is_null());

    db.client()
        .batch_execute("ROLLBACK")
        .await
        .expect("rollback");
}

#[tokio::test]
async fn payload_edges_carry_the_row_and_its_position_in_primary_key_order() {
    let env = begin().await;
    // The fixture has three users, so a new one comes after three rows.
    let data = run(
        &env,
        r#"mutation {
            createUser(input: { user: { username: "zoe", email: "zoe@example.com" } }) {
                userEdge { cursor node { username } }
            }
        }"#,
    )
    .await;
    assert_eq!(data["createUser"]["userEdge"]["cursor"], "offset:3");
    assert_eq!(data["createUser"]["userEdge"]["node"]["username"], "zoe");
    end(&env).await;
}

#[tokio::test]
async fn deleted_rows_keep_the_position_they_had() {
    let env = begin().await;
    // Grace is the third user, and two rows come before her.
    let data = run(
        &env,
        r#"mutation {
            deleteUserByRowId(input: { rowId: 3 }) { userEdge { cursor node { username } } }
        }"#,
    )
    .await;
    assert_eq!(data["deleteUserByRowId"]["userEdge"]["cursor"], "offset:2");
    assert_eq!(
        data["deleteUserByRowId"]["userEdge"]["node"]["username"],
        "grace"
    );
    end(&env).await;
}

#[tokio::test]
async fn payload_edges_count_their_position_in_the_order_they_ask_for() {
    let env = begin().await;
    // Usernames in order: ada, bob, grace, linus.
    let data = run(
        &env,
        r#"mutation {
            createUser(input: { user: { username: "bob", email: "bob@example.com" } }) {
                user { username }
                up: userEdge(orderBy: [USERNAME_ASC]) { cursor node { username } }
                down: userEdge(orderBy: USERNAME_DESC) { cursor node { email } }
                userEdge { cursor }
            }
        }"#,
    )
    .await;
    let payload = &data["createUser"];
    assert_eq!(payload["user"], json!({ "username": "bob" }));
    assert_eq!(
        payload["up"],
        json!({ "cursor": "offset:1", "node": { "username": "bob" } })
    );
    assert_eq!(
        payload["down"],
        json!({ "cursor": "offset:2", "node": { "email": "bob@example.com" } })
    );
    assert_eq!(payload["userEdge"], json!({ "cursor": "offset:3" }));
    end(&env).await;
}

#[tokio::test]
async fn deletes_that_name_no_row_remove_nothing() {
    use base64::Engine;
    let id = |json: &str| base64::engine::general_purpose::STANDARD.encode(json);
    let env = begin().await;
    for (query, message) in [
        (
            format!(
                r#"mutation {{ deleteUser(input: {{ id: "{}" }}) {{ user {{ username }} }} }}"#,
                id(r#"["Post",1]"#)
            ),
            "node ID belongs to another type",
        ),
        (
            r#"mutation { deleteUser(input: { id: "???" }) { user { username } } }"#.to_owned(),
            "invalid node ID",
        ),
    ] {
        let response = execute(&env, &query).await;
        assert_eq!(response.errors.len(), 1, "{query}");
        let error = &response.errors[0].message;
        assert!(error.contains(message), "{error}");
    }
    let missing = run(
        &env,
        "mutation { deleteUserByRowId(input: { rowId: 999 }) { user { username } } }",
    )
    .await;
    assert_eq!(missing["deleteUserByRowId"], json!(null));
    let left = run(&env, "{ allUsers { totalCount } }").await;
    assert_eq!(left["allUsers"]["totalCount"], 3);
    end(&env).await;
}
