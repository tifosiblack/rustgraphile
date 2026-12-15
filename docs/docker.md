# Running Rustgraphile in Docker

The `Dockerfile` builds a static musl release binary with the pinned Rust toolchain on `rust:1-alpine`,
and copies it into `alpine:3`. The final image is about 28 MB. The container runs as the unprivileged
`nobody` user and listens on port 5678.

## Build

```sh
docker build -t rustgraphile:local .
```

The build context excludes `target/` and `node_modules/` (see `.dockerignore`), so the first build
compiles every dependency and later builds reuse the cache.

## Run

Point `DATABASE_URL` at the database. From a container on macOS or Windows, `host.docker.internal`
reaches a database published on the host port:

```sh
docker run --rm -p 5678:5678 \
  -e DATABASE_URL=postgres://postgres:postgres@host.docker.internal:55432/rustgraphile \
  rustgraphile:local
```

Check that it is up and query it:

```sh
curl localhost:5678/health
curl -X POST localhost:5678/graphql -H 'content-type: application/json' \
  -d '{"query":"{ allUsers(first: 5) { nodes { username } } }"}'
```

Arguments after the image name go to the CLI, so the same flags work:

```sh
docker run --rm -p 5678:5678 -e DATABASE_URL=... rustgraphile:local --schema public --explorer
```

## Configuration

The image sets `HOST=0.0.0.0` and `PORT=5678`. Most CLI options can also be set as an environment
variable, for example:

| variable | default | purpose |
|---|---|---|
| **Server** | | |
| `HOST` | `0.0.0.0` in the image | interface to bind |
| `PORT` | `5678` in the image | port to bind |
| `POOL_SIZE` | `10` | connections in the pool |
| **Database** | | |
| `DATABASE_URL` | required | PostgreSQL connection string |
| `STATEMENT_TIMEOUT_MS` | none | abort SQL statements that run longer than this, in milliseconds |
| `REQUEST_TIMEOUT_MS` | none | abort a whole request that runs longer than this, in milliseconds, with 504 |
| **Schema** | | |
| `PLUGINS` | `filter,many-to-many` | model plugins to apply, in order, e.g. `filter,many-to-many,fancy-mutations` |
| `ORDER_BY_RELATED_DEPTH` | `1` | how many relations `order-by-related` may follow when sorting by related rows |
| `INDEX_POLICY` | `strict` | what to do with foreign keys and filter columns that have no index: `strict`, `warn` or `off` |
| `UPLOAD_URL` | none | where files for `@upload` columns are stored: `file:///dir`, `s3://bucket/prefix` or `az://container/prefix`. Turns the `uploads` plugin on |
| `MAX_UPLOAD_BYTES` | 10 MiB | largest file a mutation accepts |
| **Limits** | | |
| `MAX_DEPTH` | none | reject queries nested deeper than this |
| `MAX_COMPLEXITY` | none | reject queries whose estimated cost exceeds this |
| `PERSISTED_QUERIES` | none | path to a JSON file mapping SHA-256 digests to query text. When set, only these queries run |
| **Roles** | | |
| `DEFAULT_ROLE` | none | role for requests without a `role` claim |
| `ALLOWED_ROLES` | none | comma-separated roles requests may use. Other roles get 403 |
| **JWT** | | |
| `JWT_SECRET` | none | shared secret for HS256, HS384 and HS512 bearer tokens |
| `JWKS_URL` | none | JWKS whose keys verify asymmetric bearer tokens |
| `JWKS_FILE` | none | the same, from a file. Cannot be combined with `JWKS_URL` |
| `JWT_ALGORITHMS` | HS256 with a secret, every asymmetric algorithm with a JWKS | algorithms a token may use, comma-separated, e.g. `RS256,ES256` |
| `JWT_ISSUER` | `OIDC_ISSUER` | required `iss` claim |
| `JWT_AUDIENCE` | none | accepted `aud` claims, comma-separated. Unset, any audience is accepted |
| **GraphiQL login (OpenID Connect)** | | |
| `OIDC_ISSUER` | none | issuer whose discovery document supplies the endpoints and JWKS. Used with `--explorer` |
| `OIDC_CLIENT_ID` | none | public PKCE client the GraphiQL page logs in with. Required with `OIDC_ISSUER` |
| `OIDC_SCOPE` | `openid profile email` | scopes requested at login |
| `OIDC_TOKEN` | `access` | token GraphiQL sends after login: `access` or `id` |

Flags without a variable, such as `--schema`, `--explorer`, `--watch`, `--subscriptions`,
`--disable-introspection` and the `--filter-*` and `--order-by-related-column-aggregates` options, are set
as arguments to `docker run`, for example `docker run ... rustgraphile:local --schema public --explorer`.

The schemas to expose are set with the `--schema` flag, which can be repeated or comma-separated.

Without `DEFAULT_ROLE`, the server warns that requests run as the database user, which may bypass
row-level security. Set `DEFAULT_ROLE` or `ALLOWED_ROLES` for any deployment.
