//! File uploads. [`Uploads`] accepts files from multipart requests in `bytea` columns, and
//! [`UploadStorage`] says where the files of `@upload` columns go. [`ObjectStoreUploads`] writes to
//! any location the `object_store` crate opens: a local directory, Amazon S3, or Azure Blob Storage.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use object_store::path::Path;
use object_store::{ObjectStore, ObjectStoreExt, PutPayload, parse_url_opts};
use rustgraphile_schema::{Plugin, SchemaOptions, StoreFuture, UploadStore, UploadedFile};
use url::Url;

/// Stores files in an `object_store` location, under a prefix. Each file gets a key of the form
/// `<prefix>/<time>-<counter>-<file name>`, and the row keeps that key.
#[derive(Debug)]
pub struct ObjectStoreUploads {
    store: Arc<dyn ObjectStore>,
    prefix: Path,
}

impl ObjectStoreUploads {
    /// Opens the location `url` names: `file:///var/uploads`, `s3://bucket/uploads`, or
    /// `az://container/uploads`. Credentials come from the environment, as `object_store` reads them,
    /// such as `AWS_ACCESS_KEY_ID` or `AZURE_STORAGE_ACCOUNT_NAME`.
    pub fn from_url(url: &str) -> Result<Self, String> {
        let parsed = Url::parse(url).map_err(|err| format!("invalid upload url `{url}`: {err}"))?;
        let (store, prefix) = parse_url_opts(&parsed, std::env::vars())
            .map_err(|err| format!("cannot open upload location `{url}`: {err}"))?;
        Ok(Self {
            store: Arc::from(store),
            prefix,
        })
    }
}

impl UploadStore for ObjectStoreUploads {
    fn store(&self, file: UploadedFile) -> StoreFuture<'_> {
        Box::pin(async move {
            let key =
                self.prefix
                    .clone()
                    .join(format!("{}-{}", unique_id(), safe_name(&file.filename)));
            self.store
                .put(&key, PutPayload::from(file.bytes))
                .await
                .map_err(|err| format!("cannot store upload: {err}"))?;
            Ok(key.to_string())
        })
    }
}

/// Accepts files sent with the GraphQL multipart request spec: a writable `bytea` column takes an
/// `Upload` variable, and the schema declares the `Upload` scalar.
#[derive(Debug, Clone, Copy, Default)]
pub struct Uploads;

impl Plugin for Uploads {
    fn name(&self) -> &'static str {
        "uploads"
    }

    fn configure(&self, options: &mut SchemaOptions) {
        options.uploads = true;
    }
}

/// Stores the files of `@upload` columns in `store`. The schema keeps the key each store returns.
/// Turns uploads on, as [`Uploads`] does.
#[derive(Debug)]
pub struct UploadStorage(pub Arc<dyn UploadStore>);

impl Plugin for UploadStorage {
    fn name(&self) -> &'static str {
        "upload-storage"
    }

    fn configure(&self, options: &mut SchemaOptions) {
        options.uploads = true;
        options.upload_store = Some(self.0.clone());
    }
}

/// A time-ordered id, unique within the process even for files stored in the same nanosecond.
fn unique_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{nanos:x}-{:x}", COUNTER.fetch_add(1, Ordering::Relaxed))
}

/// The client's file name with every character but letters, digits, `.`, `-` and `_` replaced, so it
/// is a valid key segment.
fn safe_name(filename: &str) -> String {
    let cleaned: String = filename
        .chars()
        .take(100)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned.chars().all(|c| c == '.') {
        "file".to_owned()
    } else {
        cleaned
    }
}
