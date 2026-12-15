//! A custom upload store: images only, checked by their content, written to a local directory under
//! a content-derived name.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::PathBuf;
use std::sync::Arc;

use rustgraphile_schema::{Plugin, SchemaOptions, StoreFuture, UploadStore, UploadedFile};

/// Stores the files of `@upload` columns in `dir`, as `<hash>.<extension>`, and gives the row the
/// key `images/<hash>.<extension>`. It accepts PNG, JPEG, GIF and WebP files up to `max_bytes`,
/// recognized by their first bytes: the content type and file name the client sends are not
/// trusted. The same image uploaded twice is stored once.
///
/// The hash names files, it does not authenticate them: use a cryptographic hash, such as SHA-256,
/// where users must not be able to make two files share a key.
#[derive(Debug)]
pub struct ImageStore {
    pub dir: PathBuf,
    pub max_bytes: usize,
}

impl UploadStore for ImageStore {
    fn store(&self, file: UploadedFile) -> StoreFuture<'_> {
        Box::pin(async move {
            if file.bytes.len() > self.max_bytes {
                return Err(format!(
                    "`{}` is larger than {} bytes",
                    file.filename, self.max_bytes
                ));
            }
            let extension = image_extension(&file.bytes).ok_or_else(|| {
                format!("`{}` is not a PNG, JPEG, GIF or WebP image", file.filename)
            })?;
            let mut hasher = DefaultHasher::new();
            file.bytes.hash(&mut hasher);
            let name = format!("{:016x}.{extension}", hasher.finish());
            tokio::fs::create_dir_all(&self.dir)
                .await
                .map_err(|err| format!("cannot store upload: {err}"))?;
            tokio::fs::write(self.dir.join(&name), &file.bytes)
                .await
                .map_err(|err| format!("cannot store upload: {err}"))?;
            Ok(format!("images/{name}"))
        })
    }
}

/// The extension for an image's first bytes, its "magic number".
fn image_extension(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, ..] => Some("png"),
        [0xFF, 0xD8, 0xFF, ..] => Some("jpg"),
        [b'G', b'I', b'F', b'8', b'7' | b'9', b'a', ..] => Some("gif"),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => Some("webp"),
        _ => None,
    }
}

/// Installs an [`ImageStore`] as the schema's upload store, which turns uploads on: `@upload`
/// columns take an `Upload` and keep the key the store returns.
#[derive(Debug)]
pub struct ImageUploads(pub Arc<ImageStore>);

impl Plugin for ImageUploads {
    fn name(&self) -> &'static str {
        "image-uploads"
    }

    fn configure(&self, options: &mut SchemaOptions) {
        options.uploads = true;
        options.upload_store = Some(self.0.clone());
    }
}
