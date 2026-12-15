//! Where uploaded files go when the column is tagged `@upload`. The bytes never reach the row; the
//! row keeps the key that [`UploadStore::store`] returns.

use std::fmt::Debug;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

/// A file a mutation received.
#[derive(Debug, Clone)]
pub struct UploadedFile {
    /// The file name the client sent. It may be empty.
    pub filename: String,
    pub content_type: Option<String>,
    pub bytes: Vec<u8>,
}

/// A boxed future, so that [`UploadStore`] is object safe.
pub type StoreFuture<'a> = Pin<Box<dyn Future<Output = Result<String, String>> + Send + 'a>>;

/// Stores uploaded files outside the database.
pub trait UploadStore: Send + Sync + Debug {
    /// Stores `file` and returns the key the row keeps. An error is shown to the client.
    fn store(&self, file: UploadedFile) -> StoreFuture<'_>;
}

/// The upload store of a schema, as schema data for the mutation resolvers.
#[derive(Clone)]
pub(crate) struct UploadStoreData(pub Arc<dyn UploadStore>);
