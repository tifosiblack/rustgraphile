use std::sync::Arc;

use custom_plugin::{
    ImageStore, ImageUploads, ListInflection, UnindexedColumnsOrder, custom_sorts,
    divisible_by_filter, regex_filter,
};
use rustgraphile_introspect::{connect, introspect};
use rustgraphile_model::{
    IndexPolicy, Model, ModelPlugin, V5Inflector, build_with_plugins, prepare_introspection,
};
use rustgraphile_schema::async_graphql::dynamic::Schema;
use rustgraphile_schema::async_graphql::{Request, UploadValue, Variables};
use rustgraphile_schema::sql::OrderKey;
use rustgraphile_schema::{
    CustomOrderBy, Database, SchemaOptions, UploadCount, UploadStore, UploadedFile, build_schema,
};
use serde_json::{Value, json};

fn database_url() -> String {
    std::env::var("DATABASE_URL")
        .unwrap_or_else(|_| "postgres://postgres:postgres@localhost:55432/rustgraphile".to_owned())
}

struct Db(tokio_postgres::Client);

impl Database for Db {
    fn client(&self) -> &tokio_postgres::Client {
        &self.0
    }
}

async fn db() -> Arc<Db> {
    Arc::new(Db(connect(&database_url()).await.expect("connect")))
}

async fn model(plugins: &[Arc<dyn ModelPlugin>]) -> Arc<Model> {
    let mut client = connect(&database_url()).await.expect("connect");
    let mut intro = introspect(&mut client, &["public".to_owned()])
        .await
        .expect("introspect");
    prepare_introspection(&mut intro, plugins);
    Arc::new(build_with_plugins(&intro, &V5Inflector, IndexPolicy::Strict, plugins).expect("model"))
}

/// Runs `query` and returns its data, failing on any error.
async fn run(schema: &Schema, db: &Arc<Db>, query: &str) -> Value {
    let response = schema
        .execute(Request::new(query).data(db.clone() as Arc<dyn Database>))
        .await;
    assert!(response.errors.is_empty(), "{query}: {:?}", response.errors);
    response.data.into_json().expect("json")
}

/// The first column of every row `sql` returns, as text.
async fn column(db: &Db, sql: &str) -> Vec<String> {
    db.0.query(sql, &[])
        .await
        .expect("query")
        .iter()
        .map(|row| row.get::<_, String>(0))
        .collect()
}

fn field(data: &Value, connection: &str, name: &str) -> Vec<String> {
    data[connection]["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .map(|node| node[name].as_str().expect("a string").to_owned())
        .collect()
}

#[tokio::test]
async fn custom_order_by_values_sort_the_rows() {
    let mut options = SchemaOptions::default();
    options.order_by.push(Arc::new(custom_sorts()));
    options.order_by.push(Arc::new(UnindexedColumnsOrder));
    let schema = build_schema(model(&[]).await, &options).expect("schema");
    let sdl = schema.sdl();
    for value in [
        "NEWEST_FIRST",
        "STATUS_THEN_TITLE_ASC",
        "STATUS_THEN_TITLE_DESC",
        "BODY_DESC",
    ] {
        assert!(sdl.contains(value), "`{value}` is missing");
    }
    let db = db().await;

    let data = run(
        &schema,
        &db,
        "{ allPosts(orderBy: [STATUS_THEN_TITLE_DESC]) { nodes { headline } } }",
    )
    .await;
    let expected = column(
        &db,
        "SELECT title FROM posts ORDER BY status DESC, title DESC, id",
    )
    .await;
    assert_eq!(field(&data, "allPosts", "headline"), expected);

    let data = run(
        &schema,
        &db,
        "{ allUsers(orderBy: NEWEST_FIRST) { nodes { username } } }",
    )
    .await;
    let expected = column(
        &db,
        "SELECT username FROM users ORDER BY created_at DESC, username, id",
    )
    .await;
    assert_eq!(field(&data, "allUsers", "username"), expected);

    let data = run(
        &schema,
        &db,
        "{ allPosts(orderBy: BODY_DESC) { nodes { headline } } }",
    )
    .await;
    let expected = column(&db, "SELECT title FROM posts ORDER BY body DESC, id").await;
    assert_eq!(field(&data, "allPosts", "headline"), expected);
}

#[tokio::test]
async fn custom_order_by_values_are_checked_when_the_schema_is_built() {
    let model = model(&[]).await;
    let build = |plugin: CustomOrderBy| {
        let mut options = SchemaOptions::default();
        options.order_by.push(Arc::new(plugin));
        build_schema(model.clone(), &options)
            .map(|_| ())
            .unwrap_err()
            .0
    };

    let unknown =
        build(CustomOrderBy::new("typo").value("users", "BY_AGE", [OrderKey::asc("age")]));
    assert!(
        unknown.contains("`typo`") && unknown.contains("`age`"),
        "{unknown}"
    );

    let taken = build(CustomOrderBy::new("taken").value(
        "public.users",
        "PRIMARY_KEY_ASC",
        [OrderKey::asc("id")],
    ));
    assert!(taken.contains("already has it"), "{taken}");

    let invalid =
        build(CustomOrderBy::new("invalid").value("users", "by name", [OrderKey::asc("username")]));
    assert!(invalid.contains("not a valid enum value"), "{invalid}");
}

#[tokio::test]
async fn sql_template_filters_bind_their_values() {
    let mut options = SchemaOptions::default();
    options.filter.plugins.push(Arc::new(regex_filter()));
    options.filter.plugins.push(Arc::new(divisible_by_filter()));
    let schema = build_schema(model(&[]).await, &options).expect("schema");
    let sdl = schema.sdl();
    assert!(sdl.contains("matchesRegex: String"));
    assert!(sdl.contains("divisibleBy: Int"));
    let db = db().await;

    let data = run(
        &schema,
        &db,
        r#"{ allUsers(filter: { username: { matchesRegexInsensitive: "^(ADA|GRACE)$" } }) { nodes { username } } }"#,
    )
    .await;
    let expected = column(
        &db,
        "SELECT username FROM users WHERE username ~* '^(ADA|GRACE)$' ORDER BY id",
    )
    .await;
    assert_eq!(field(&data, "allUsers", "username"), expected);
    assert!(!expected.is_empty());

    let data = run(
        &schema,
        &db,
        "{ allPosts(filter: { rowId: { divisibleBy: 2 } }) { nodes { headline } } }",
    )
    .await;
    let expected = column(&db, "SELECT title FROM posts WHERE id % 2 = 0 ORDER BY id").await;
    assert_eq!(field(&data, "allPosts", "headline"), expected);

    let data = run(
        &schema,
        &db,
        "{ allPosts(filter: { rowId: { divisibleBy: 0 } }) { totalCount } }",
    )
    .await;
    assert_eq!(data["allPosts"]["totalCount"], 0);

    // The value is a parameter, so SQL in it is only text to match.
    let data = run(
        &schema,
        &db,
        r#"{ allUsers(filter: { username: { matchesRegex: "x' OR '1'='1" } }) { totalCount } }"#,
    )
    .await;
    assert_eq!(data["allUsers"]["totalCount"], 0);
}

#[tokio::test]
async fn list_inflection_renames_the_generated_fields() {
    let plugins: Vec<Arc<dyn ModelPlugin>> = vec![Arc::new(ListInflection)];
    let schema = build_schema(model(&plugins).await, &SchemaOptions::default()).expect("schema");
    let sdl = schema.sdl();
    assert!(!sdl.contains("allUsers"));
    for name in [
        "userList(",
        "postsAsAuthor(",
        "author: User",
        "profileAsUser: Profile",
        "userByNodeId(id: ID!)",
    ] {
        assert!(sdl.contains(name), "`{name}` is missing");
    }

    let db = db().await;
    let data = run(
        &schema,
        &db,
        "{ postList(orderBy: PRIMARY_KEY_ASC) { nodes { author { username } } } }",
    )
    .await;
    let expected = column(
        &db,
        "SELECT u.username FROM posts p JOIN users u ON u.id = p.author_id ORDER BY p.id",
    )
    .await;
    let authors: Vec<String> = data["postList"]["nodes"]
        .as_array()
        .expect("nodes")
        .iter()
        .map(|node| {
            node["author"]["username"]
                .as_str()
                .expect("a username")
                .to_owned()
        })
        .collect();
    assert_eq!(authors, expected);
}

const PNG: &[u8] = &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 1, 2, 3];

fn temp_dir(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("custom-plugin-{name}-{}", std::process::id()))
}

#[tokio::test]
async fn image_store_accepts_images_only() {
    let dir = temp_dir("store");
    let store = ImageStore {
        dir: dir.clone(),
        max_bytes: 16,
    };
    let file = |name: &str, bytes: &[u8]| UploadedFile {
        filename: name.to_owned(),
        // Ignored: the store reads the bytes.
        content_type: Some("image/png".to_owned()),
        bytes: bytes.to_vec(),
    };

    let key = store.store(file("logo.png", PNG)).await.expect("a PNG");
    assert!(key.starts_with("images/") && key.ends_with(".png"), "{key}");
    let name = key.trim_start_matches("images/");
    assert_eq!(std::fs::read(dir.join(name)).expect("stored"), PNG);
    assert_eq!(
        store.store(file("copy.png", PNG)).await.expect("a PNG"),
        key
    );

    let text = store
        .store(file("fake.png", b"not an image"))
        .await
        .unwrap_err();
    assert!(text.contains("not a PNG"), "{text}");
    let large = store
        .store(file("big.png", &[PNG, &[0; 16]].concat()))
        .await
        .unwrap_err();
    assert!(large.contains("larger than 16 bytes"), "{large}");
    std::fs::remove_dir_all(&dir).expect("clean up");
}

/// A file for `set_upload`, which reads the content from an open file.
fn upload(name: &str, bytes: &[u8]) -> UploadValue {
    let path = temp_dir(&format!("upload-{name}"));
    std::fs::write(&path, bytes).expect("write upload");
    let content = std::fs::File::open(&path).expect("open upload");
    std::fs::remove_file(&path).expect("remove upload");
    UploadValue {
        filename: name.to_owned(),
        content_type: None,
        content,
    }
}

#[tokio::test]
async fn image_uploads_plugin_stores_upload_columns() {
    let dir = temp_dir("plugin");
    let mut options = SchemaOptions::default();
    options.apply(Arc::new(ImageUploads(Arc::new(ImageStore {
        dir: dir.clone(),
        max_bytes: 1024,
    }))));
    let schema = build_schema(model(&[]).await, &options).expect("schema");
    let db = db().await;
    db.0.batch_execute("BEGIN").await.expect("begin");

    let create = |name: &str, bytes: &[u8]| {
        let mut request = Request::new(
            "mutation ($file: Upload) { createStoredDocument(input: { storedDocument: { title: \"logo\", fileKey: $file } }) { storedDocument { fileKey } } }",
        )
        .variables(Variables::from_json(json!({ "file": null })))
        .data(db.clone() as Arc<dyn Database>)
        .data(UploadCount(1));
        request.set_upload("variables.file", upload(name, bytes));
        request
    };

    let response = schema.execute(create("logo.png", PNG)).await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
    let key = response.data.into_json().expect("json")["createStoredDocument"]["storedDocument"]
        ["fileKey"]
        .as_str()
        .expect("a key")
        .to_owned();
    assert!(key.starts_with("images/") && key.ends_with(".png"), "{key}");
    assert!(dir.join(key.trim_start_matches("images/")).exists());

    let response = schema.execute(create("notes.txt", b"plain text")).await;
    assert!(
        response
            .errors
            .iter()
            .any(|e| e.message.contains("not a PNG")),
        "{:?}",
        response.errors
    );

    db.0.batch_execute("ROLLBACK").await.expect("rollback");
    std::fs::remove_dir_all(&dir).expect("clean up");
}
