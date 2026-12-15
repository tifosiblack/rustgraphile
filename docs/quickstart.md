# Quickstart

This walks through running Rustgraphile against the fixture database that ships with the repository.

## 1. Start PostgreSQL

The repository's `docker-compose.yml` starts PostgreSQL 16 with the fixture schema, on port 55432:

```sh
docker compose up -d
```

The fixture creates the tables used by the tests, including `users`, `posts`, `tags`, `post_tags`
and `profiles`.

## 2. Start the server

```sh
cargo run -p rustgraphile -- \
  --database-url postgres://postgres:postgres@localhost:55432/rustgraphile \
  --schema public --explorer
```

Rustgraphile listens on `127.0.0.1:5678` by default. It prints the endpoints it serves:

- `POST /graphql` for queries and mutations
- `GET /` for the Explorer (with `--explorer`)
- `GET /health` for liveness checks
- `GET /graphql/ws` for WebSocket subscriptions. Events are produced only with `--subscriptions`, and subscription fields come from plugins.

## 3. Run a query

```sh
curl -s -X POST localhost:5678/graphql -H 'content-type: application/json' \
  -d '{"query":"{ allUsers(first: 2, orderBy: [ROW_ID_ASC]) { totalCount nodes { rowId username postsByAuthorId(first: 1) { nodes { headline } } } } }"}'
```

Output has the shape `{"data": {...}}`. Errors come back as `{"errors": [...]}` with the usual
GraphQL status code.

The fields follow PostGraphile v5 naming:

- `allUsers` is the connection of all users, with `first`, `after`, `offset`, `filter` and `orderBy`.
- `rowId` is the primary key, and `id` is the global node ID.
- `userByRowId(rowId: 1)` looks one row up by a unique key.
- `postsByAuthorId` is the connection of posts whose `author_id` points at the user.

Print the whole schema without starting the server:

```sh
cargo run -p rustgraphile -- --database-url ... schema > schema.graphql
```

## 4. Use the query runner

Open <http://127.0.0.1:5678/>. It offers completion from the schema, underlines unknown fields, arguments and types
as you type (hover for the message), query history, variables, headers, and documentation from the schema.

## 5. Add authentication

Requests carry a JWT signed with HS256. The `role` claim becomes the PostgreSQL role for the request,
so row-level security policies apply to it. Other claims are readable in SQL as
`current_setting('jwt.claims.<name>', true)`.

```sh
cargo run -p rustgraphile -- --database-url ... --jwt-secret change-me --allowed-roles rustgraphile_anon,rustgraphile_user
```

```sh
curl -s -X POST localhost:5678/graphql \
  -H 'content-type: application/json' -H "authorization: Bearer $TOKEN" \
  -d '{"query":"{ allPosts { totalCount } }"}'
```

Without a `role` claim the request uses `--default-role` if set. Otherwise it runs as the database
user, and the server warns at startup because that user may bypass RLS.

## 6. Next steps

- [Configuration](configuration.md) lists every option, including limits and index policy.
- [Smart tags](smart-tags.md) rename or hide schema objects.
- [Migrating from PostGraphile](migration.md) covers moving an existing API.
