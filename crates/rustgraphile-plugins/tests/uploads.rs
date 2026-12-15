use rustgraphile_plugins::ObjectStoreUploads;
use rustgraphile_schema::{UploadStore, UploadedFile};

#[tokio::test]
async fn object_store_uploads_write_the_file_and_return_its_key() {
    let dir = std::env::temp_dir().join(format!("rustgraphile-uploads-{}", std::process::id()));
    let url = format!("file://{}/files", dir.display());
    let store = ObjectStoreUploads::from_url(&url).expect("open store");

    let key = store
        .store(UploadedFile {
            filename: "my logo.png".to_owned(),
            content_type: Some("image/png".to_owned()),
            bytes: b"hello".to_vec(),
        })
        .await
        .expect("store");

    assert!(key.ends_with("-my_logo.png"), "{key}");
    assert!(!key.starts_with('/'), "{key}");
    let written = std::fs::read(format!("/{key}")).expect("read stored file");
    assert_eq!(written, b"hello");
    std::fs::remove_dir_all(&dir).expect("clean up");
}
