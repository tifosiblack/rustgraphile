# Migrating from PostGraphile

Rustgraphile aims to serve the same GraphQL API as PostGraphile v5 from the same database. Most
clients keep working unchanged. This guide covers what to change, what stays the same, and what to
check before switching.

Measured differences are listed in [deviations](deviations.md). The notes below are the ones that
affect a migration.

## 1. Map the command line

| PostGraphile v5 | Rustgraphile | note |
|---|---|---|
| `-c`, `--connection` | `--database-url` (or `DATABASE_URL`) | |
| `-s`, `--schema` | `--schema` | comma-separated or repeated |
| `-p`, `--port` | `--port` (or `PORT`) | default `5678` in both |
| `-n`, `--host` | `--host` (or `HOST`) | default `127.0.0.1` |
| `-w`, `--watch` | `--watch` | install the event trigger with `watch-sql` if your role cannot |
| `--subscriptions` | `--subscriptions` | row triggers and the change channel. Built-in `<type>Changed` subscriptions are not generated; add them with a plugin, see [plugins](plugins.md) |
| `-S`, `--superuser-connection` | not needed | |
| `-e`, `--allow-explain` | not supported | |
| `-C`, `--config`, `-P`, `--preset` | not supported | set options with flags or environment variables |
| `pgDefaultRole` | `--default-role` | |
| `jwtSecret` | `--jwt-secret` | HS256 only |
| `pgSettings` with `role` | the `role` claim | other claims are readable with `current_setting('jwt.claims.<name>', true)` |

Rustgraphile takes no configuration file. Put the options in your deployment's environment. See
[configuration](configuration.md) for the full list.

## 2. Check the index policy first

This is the change most likely to remove fields from your API. PostGraphile exposes every relation.
Rustgraphile's default, `--index-policy strict`, omits:

- a relation over a foreign key with no index on it
- a filter on a column with no index
- an `orderBy` on a column with no index

The reason is that a query over an unindexed column scans the table. To list what would be left out,
run the server with `--index-policy warn`, which keeps every field and prints one warning per
unindexed column. Then add the indexes, or keep `strict` if you want the omission.

## 3. Check the names

Rustgraphile follows v5 naming, so these match PostGraphile's output:

- `id: ID!` is the global node ID, and `node(id:)` fetches any node
- `rowId` is the primary key, and `userByRowId(rowId:)` looks one up
- connections such as `UserConnection`, with `nodes`, `edges`, `pageInfo` and `totalCount`
- `deleted<Type>Id` on deletes, and `…ByRowId` mutations
- computed columns, SQL functions as fields, and `simplify-inflection` (`Post.author`, `User.authoredPosts`)

Node IDs encode the same bytes as PostGraphile's, so an ID from one server works on the other.

Field names that differ need a smart tag, not a client change. Check your clients' field names with
`rustgraphile schema` before switching. A table name that PostGraphile renames with
`@name` keeps the same tag here (see [smart tags](smart-tags.md)).

## 4. Check the arguments clients send

| area | PostGraphile v5 | Rustgraphile |
|---|---|---|
| filters | `condition: {...}` with equality | `filter: {...}` with operators such as `equalTo`, `in`, `isNull` |
| pagination | `first`, `last`, `offset`, `before`, `after` | `first`, `after`, `offset`. `last` and `before` are not supported |
| archived rows | `omit-archived` adds `includeArchived` | same argument, through `--plugins omit-archived` |
| many-to-many | needs a separate plugin, not in PostGraphile's default preset | on by default (`--plugins filter,many-to-many`) |

Clients that send `condition` or `last`/`before` must change. Filters are the largest change, since
the input types have a different shape.

## 5. Cursors

Cursors are opaque. Rustgraphile's cursors are `offset:N` and PostGraphile's are not reproduced, so a
cursor from one server is rejected by the other. Clients that stored cursors should restart
pagination after the switch.

## 6. Subscriptions

With `--subscriptions`, row triggers feed a change channel. The events carry primary keys only. A WebSocket at
`/graphql/ws` authenticates in its `connection_init` payload (`Authorization`, as the GraphiQL page sends it), and its
subscriptions run as the token's role. A plugin that checks each change with `change_is_visible` sends only rows that
role can see, so `RowChanges` never sends deletes. Rustgraphile does not generate `<type>Changed` fields, so PostGraphile's subscription
fields need a plugin, as in `examples/custom-plugin` (`rowChanged`). A client that relies on PostGraphile's subscription
payloads needs to fetch the rows after receiving an event.

## 7. Permissions and roles

Rustgraphile applies a request's `role` claim the same way PostGraphile does: the role is set for the
request's transaction, and row-level security policies apply to it.

Two changes to check:

- Set `--default-role` and `--allowed-roles`. Without a default role, requests with no `role` claim
  run as the database user, which may bypass RLS. The server warns about this at startup.
- Read-only requests with no role, claims or statement timeout run without a transaction. Their root
  fields are separate statements, so they can see different snapshots. Requests with settings keep
  a single snapshot. See [deviations](deviations.md).

## 8. Smart tags

Smart tags are read the same way, but not every tag works the same:

- `@behavior` replaces `@omit`. Rustgraphile ignores `@omit`, so a table or column tagged with it is
  still exposed. Rewrite those tags before switching (`@omit update` becomes `@behavior -update`).
- Polymorphic tags (`@interface`, `@type`, `@unionMember`, `@ref`, `@refVia`) are supported. The
  member type names of relational interfaces differ from PostGraphile's, so clients that name those
  types need updating (see [deviations](deviations.md)).

## 9. Errors

Error messages are not identical. Clients should rely on the error code and the `errors` array shape,
not on the message text.

## 10. Verify before switching

Run both servers against a copy of the production schema and compare responses. The conformance
harness does this for the fixture: `conformance/compare-responses.mjs` runs a query corpus against
both servers and reports where the `data` differs. Copy `conformance/corpus.json` and replace its
queries with your clients' queries. Then run `conformance/bench.mjs` to check latency and memory with
your own data. See [benchmarks](benchmarks.md).
