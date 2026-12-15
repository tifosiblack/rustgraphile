# File uploads

Rustgraphile accepts uploaded files for `bytea` columns. A create or update mutation takes the file
as an `Upload` argument, and the server stores its bytes in the column.

The request follows the [GraphQL multipart request spec](https://github.com/jaydenseric/graphql-multipart-request-spec),
so any client that implements the spec can send a file.

## Turning uploads on

Uploads are a plugin, `uploads`, and they are off by default, as in PostGraphile. List it with the other plugins:

```sh
rustgraphile --database-url ... --plugins filter,many-to-many,uploads
```

`--upload-url` turns it on too. Without the plugin, the schema has no `Upload` scalar, `bytea` columns take
base64 strings only, and a multipart request gets `400 Bad Request`.

In Rust, apply the plugin to the options:

```rust
let mut options = SchemaOptions::default();
options.apply(Arc::new(rustgraphile_plugins::Uploads));
```

A server built by hand also sets `AppState::uploads` to `true`, so it accepts multipart requests.

## Model

With the plugin, a `bytea` column in the create and update inputs of its table takes an `Upload` variable. Its input
type is `Base64EncodedBinary`, as in PostGraphile, and the schema declares the `Upload` scalar for the
variable. Reading the column is unchanged: the `content` field returns the bytes base64-encoded.

```graphql
mutation ($file: Upload) {
  createAttachment(input: { attachment: { name: "logo", content: $file } }) {
    attachment { name }
  }
}
```

Uploads are not accepted in filters, lookups, function arguments or `orderBy`. Only the `Upload` type
of a mutation input takes a file.

## Sending a file

A multipart request has three parts:

- `operations`, a JSON object with the `query` and `variables`. The file variable is `null`.
- `map`, a JSON object that maps each file part to the variable it fills.
- One part per file, named after its key in `map`.

```sh
curl -X POST http://localhost:5678/graphql \
  -H "authorization: Bearer $TOKEN" \
  -F 'operations={"query":"mutation ($file: Upload) { createAttachment(input: { attachment: { name: \"logo\", content: $file } }) { attachment { name } } }","variables":{"file":null}};type=application/json' \
  -F 'map={"0":["variables.file"]}' \
  -F '0=@logo.png'
```

A plain JSON request still works for every other query and mutation.

## In GraphiQL

The Explorer at `/` (started with `--explorer`) handles uploads without curl, when the server has the
`uploads` plugin. The Variables tab shows a file picker for:

- each variable of type `Upload`, such as `$file` in the mutation above. Running is refused until it has a file;
- each `bytea` field of a mutation input variable, such as `$input.attachment.content` for the
  `mutation ($input: CreateAttachmentInput!)` the Explorer tree writes. The file is optional: without one,
  the field takes the base64 text of the JSON.

Choose the file, then run the query: the page sends the multipart request above, with the chosen fields set
to `null` in `variables` and named in `map`. Other variables are still read from the JSON in the Variables tab.

Introspection lists only the types a field reaches, and no field uses `Upload`, so the page asks the server
whether it knows the type with a `mutation ($file: Upload) { __typename }` request when it loads the schema.

## Files in object storage

To keep the bytes out of the database, upload them to S3 or Azure Blob Storage and store only the key.
The GraphQL API needs no change for this: a `text` column holds the key, and a mutation writes it.

1. The app asks its backend for a presigned URL. The backend signs a PUT (S3) or a write SAS (Azure Blob)
   for a new object key, such as `uploads/2026/<uuid>.png`.
2. The client uploads the file straight to the bucket or container, so the bytes never reach rustgraphile.
3. The client calls a mutation with the key, and the row stores it:

```graphql
mutation {
  createStoredFile(input: {
    storedFile: { name: "logo", storageKey: "uploads/2026/logo.png", contentType: "image/png", sizeBytes: 5 }
  }) {
    storedFile { rowId storageKey }
  }
}
```

The table behind this example is:

```sql
CREATE TABLE stored_files (
    id           int GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    name         text NOT NULL,
    storage_key  text NOT NULL,
    content_type text,
    size_bytes   bigint
);
```

Check the upload before it is recorded. Presigned S3 PUT URLs cannot cap the size, so use an S3 POST policy
with a `content-length-range` condition when the limit matters. Azure write SAS tokens limit the permissions and
expiry, not the size. Check the blob's size in the backend, or in a trigger on the bucket, before the key is
saved. Row-level security on `stored_files` applies to the key as to any other column.

## Writing files to storage on the server

Rustgraphile can write the file itself, to a local directory, Amazon S3 or Azure Blob Storage. Tag the
column with `@upload` and start the server with `--upload-url`, which turns the `uploads` plugin on. The column then takes an `Upload`, the
file goes to the location, and the row keeps the key the location returns. The bytes never reach the database.

```sql
CREATE TABLE stored_documents (
    id        int GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    title     text NOT NULL,
    file_key  text
);
COMMENT ON COLUMN stored_documents.file_key IS E'@upload';
```

```sh
rustgraphile --database-url ... --upload-url file:///var/lib/rustgraphile/files
rustgraphile --database-url ... --upload-url s3://my-bucket/uploads      # AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY, AWS_REGION
rustgraphile --database-url ... --upload-url az://my-container/uploads   # AZURE_STORAGE_ACCOUNT_NAME, AZURE_STORAGE_ACCESS_KEY
```

```graphql
mutation ($file: Upload) {
  createStoredDocument(input: { storedDocument: { title: "logo", fileKey: $file } }) {
    storedDocument { title fileKey }
  }
}
```

The key is `<prefix>/<time>-<counter>-<file name>`, with the file name cleaned to letters, digits, `.`, `-` and `_`.
The request is sent as in [File uploads](#file-uploads) above. Without `--upload-url`, an `@upload` column takes
text only. Files are still capped by `--max-upload-bytes`.

In Rust, the same store is a plugin: `rustgraphile_plugins::ObjectStoreUploads::from_url` opens the location,
and `UploadStorage` installs it on `SchemaOptions` and turns uploads on. A custom store implements `rustgraphile_schema::UploadStore`.

## Limits

| setting | default | effect |
|---|---|---|
| `--max-upload-bytes` (`MAX_UPLOAD_BYTES`) | 10 MiB | the largest file a mutation accepts. A larger file is refused with an error |

The request body is capped a little above the file limit, at the file limit plus 64 KiB for the query
and the multipart framing. A larger body gets `413 Payload Too Large`, whatever it contains.

## Notes

- **Memory.** The server reads the whole request body into memory. The file is then copied into
  hex text, which is twice its size, and PostgreSQL decodes that as `bytea`. A request with a file
  near the limit therefore holds several times the file's size at its peak. Keep the limit small
  enough for your instance.
- **Persisted queries.** A multipart request cannot name a persisted query. With
  `--persisted-queries` set, uploads are refused and the query must be sent as JSON.
- **Forged placeholders.** A client cannot reference a file the request did not send. A variable
  that names an unknown file fails with `unknown file upload`.
- **Row-level security.** The upload is written in the same transaction as the mutation, so RLS
  policies on the table apply to it like any other insert or update.
