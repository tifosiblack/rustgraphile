# Known deviations from PostGraphile v5

Measured with `conformance/` against the same fixture database (`fixtures/schema.sql`), comparing
PostGraphile 5.3.0 (`PostGraphileAmberPreset`, default options) with Rustgraphile (`--index-policy strict`),
with the same plugins on both sides. `conformance/presets.mjs` maps each Rustgraphile plugin to its community
counterpart:

| Rustgraphile | PostGraphile v5 plugin |
|---|---|
| `filter` | `postgraphile-plugin-connection-filter` 4.0.1 |
| `many-to-many` | `@graphile-contrib/pg-many-to-many` 2.0.0-rc.2 |
| `simplify-inflection` | `@graphile/simplify-inflection` 9.0.1 (its preset) |
| `aggregates` | `@graphile/pg-aggregates` 0.2.0-rc.2 |
| `order-by-related` | `@graphile-contrib/pg-order-by-related` 2.0.0-rc.2 |
| `omit-archived` | `@graphile-contrib/pg-omit-archived` 4.0.0-rc.1, with `pgArchivedColumnName: "archived_at"` |

`fulltext-filter`, `fancy-mutations`, `reasonable-limits`, `rate-limits` and `postgis` have no v5 counterpart on npm
(only v4 versions, or none), so they are not compared. `postgis` follows the v4 `@graphile/postgis` README and its
`connection-filter-postgis` filters, but omits the computed `area`, `length` and `centroid` fields. `RG_PLUGINS` (comma-separated, default
`filter,many-to-many`, Rustgraphile's default) selects them for `dump-postgraphile.mjs` and for the
PostGraphile CLI through `conformance/graphile.config.mjs`.

Reproduce:

```sh
cd conformance && npm install
GRAPHILE_ENV=production node dump-postgraphile.mjs "$DATABASE_URL" public > /tmp/pg.graphql
cargo run -q -p rustgraphile -- schema > /tmp/rg.graphql
node compare.mjs /tmp/pg.graphql /tmp/rg.graphql
```

For another plugin set, pass the same list to both: `RG_PLUGINS=filter node dump-postgraphile.mjs ...`
and `rustgraphile --plugins filter schema` (`RG_PLUGINS=` and `--plugins ''` for none).

Last run, with the default plugins: 436 PostGraphile types, 436 Rustgraphile types, all shared. 2 fields missing (the `implements Node` of two interfaces), none extra, and 2 type
mismatches (`Application` nullability), all listed below. With no plugins (386 types each), `filter` only
(428) and `many-to-many` only (394), the differences are the same. They are also the same for each plugin with a
counterpart, alone and combined: `simplify-inflection`, `aggregates`, `omit-archived`, `order-by-related`,
`filter,aggregates`, `order-by-related,aggregates`, `filter,many-to-many,aggregates`,
`simplify-inflection,filter,many-to-many`, `simplify-inflection,omit-archived`,
`simplify-inflection,order-by-related`, and all six together (843 types each). The comparison covers types,
fields, arguments, their default values and the interfaces each type implements. Descriptions are not
compared; the filter and many-to-many ones match the plugins' wording.

## Matching v5 names

These follow PostGraphile v5: the global `id: ID!` and `node(id:)`, the `rowId` primary key, the
`query` root field, singular connections and edges (`UserConnection`, `UserEdge`), `…ByRowId` lookups
and mutations, `deleted<Type>Id` on deletes, `user(id: ID!)` node lookups for each table, `Query.id`,
`Cursor` for edge and page cursors, `[X]!` connection lists with nullable items, and `Node` as the interface for table types.
Primary-key columns named `id` become `rowId` in keys, lookups, order values and filters.

## Remaining differences

- **Filters and conditions.** `<Type>Filter` inputs follow postgraphile-plugin-connection-filter's default
  options: relation filters (`some`, `every`, `none`, `…Exist`, `…Exists`), computed-column filters, `filter` on
  set-returning functions, and `jsonb` and `hstore` only with `@behavior +filterBy`. `<Type>Condition` has
  equality on each indexed column, as PostGraphile's `condition` argument. A `null` condition value tests for
  `IS NULL`.
- **Polymorphic types.** As in PostGraphile, single-table and relational members implement `Node`,
  have node lookups (`polymorphicTopic(id:)`, `relationalTopic(id:)`) and IDs that name the concrete
  type (`["RelationalTopic", 1]`). Relational members carry the base table's columns and have no
  mutations or relation fields to their base row. Two differences remain:
  - A node ID of the wrong member type (`polymorphicTopic(id:)` given the ID of a post) returns
    `null`. PostGraphile returns the row.
  - Through the interface (`allRelationalItems { nodes { ... on RelationalTopic { ... } } }`), a
    relational member's own columns resolve, but its relations and computed fields do not. Query the
    member's own root field for those.
- **Interfaces implementing `Node`.** `PolymorphicItem` and `RelationalItem` implement `Node` in
  PostGraphile. async-graphql's dynamic schema does not emit `implements` on interfaces, so the SDL and
  introspection lack it. Their member types still implement both.
- **Union interfaces.** `allApplications` takes `only: [ApplicationType!]`, as PostGraphile does.
- **Connection arguments.** Root connections (`allX`) take `first`, `after`, `offset`, `filter`, `orderBy`,
  `last` and `before`, as PostGraphile does, and so do relation, computed and function connections. `last` reads
  the rows in reverse order. Without `before`, its cursors count from the end (`offset:-K`), so no count is
  needed. It counts the filtered rows with `before`, or when an `offset:-K` cursor is sent back. The count and
  the page are read in one statement.
  `pgArchivedColumnImpliesVisible` is not implemented, and nested
  connections show archived rows.
- **Payload edges.** Create, update and delete payloads have a `<type>Edge` field, whose `node` is the row and whose
  `cursor` is `offset:N`, where N is the row's position in primary-key order. Only the primary-key order is used.
- **Cursors.** Cursors are `offset:N` (N rows from the start) or `offset:-K` (K rows before the end, from
  `last`), opaque to clients. PostGraphile's cursors are not
  reproduced, so a cursor from one server is rejected by the other.
- **Global IDs.** IDs are base64 of `["Type", pk...]`, the same bytes PostGraphile produces, including
  for polymorphic members.
- **Interface nullability.** A union interface field is non-null when any member's field is, so
  `Application.rowId` and `Application.name` are non-null where PostGraphile makes them nullable.
  async-graphql 7's dynamic schema rejects a nullable interface field implemented by a non-null field.
- **Many-to-many.** Fields, connection and edge types follow pg-many-to-many, and take `filter`, `condition`, `orderBy`,
  `first`/`after`/`offset` and `last`/`before`. Its renaming smart tags (`@manyToManyFieldName`,
  `@manyToManySimpleFieldName`) are not supported. The schema has no filter on a parent row through a join table, and
  no writes through a join table, which the conformance comparison finds in neither schema.
- **`Upload` scalar.** With the `uploads` plugin (off by default), a schema with a writable `bytea` column
  declares `Upload`, so a multipart request can fill the column from a file (see `docs/uploads.md`). The column's input type stays
  `Base64EncodedBinary`, as in PostGraphile.
- **Read consistency.** The read root fields of one query (`allX`, by-key lookups, `node` and stable functions) run as
  one statement, so they share a snapshot, and identical root fields run once. A failing statement falls back to one
  statement per field, so errors stay on their own field. A read-only request with no role, claims or statement
  timeout skips the transaction, so reads that cannot be batched can still see different snapshots.
  Requests that set a role, claims or timeout run in one transaction, as before. Mutations always run in one
  transaction.
- **Payloads.** Mutation payloads have `query` and `clientMutationId` fields, as in PostGraphile. Bulk payloads
  have `query` only.
- **Aggregates.** The schema matches `@graphile/pg-aggregates` on the fixture, and so do the responses in
  `corpus-plugins.json`. The `@behavior` switches and the v4 `@aggregates` tag were compared on a schema that
  uses each of them on tables, columns, computed columns and foreign keys: the schemas match. So do the schema and
  the responses for computed columns with arguments, as fields, in aggregates and in `having`. Groups come back in
  key order, while PostGraphile does not sort them. Not implemented: custom aggregate and grouping specs, and
  grouping by any other derivative.
- **Dates and times.** PostGraphile writes `timestamp`, `timestamptz` and `time` values with six fractional
  digits (`2024-01-01T10:00:00.500000+00:00`). Rustgraphile uses PostgreSQL's JSON form
  (`2024-01-01T10:00:00.5+00:00`), which drops trailing zeros. Both name the same instant.
- **`BigInt` and `BigFloat` literals.** Rustgraphile accepts an integer or float literal for these scalars
  (`sum: { rowId: { greaterThan: 2 } }`). PostGraphile only accepts strings (`greaterThan: "2"`).
- **Order by related.** The schema and the responses match `@graphile-contrib/pg-order-by-related` at its
  defaults. `--order-by-related-column-aggregates` and `--order-by-related-depth` were not compared.
- **Bulk mutations.** `fancy-mutations` adds bulk create, update and delete. A bulk create writes has-many
  children (`postsByAuthorId` and similar) under each parent, one level deep. Each parent is written on its
  own so its key is known, which makes nested inserts slower than a single statement. Under `Replace`, a
  parent's has-many children not in the payload are deleted. Many-to-many children (`contactTags` through a
  join table), belongs-to children and nested upserts of existing related rows are not supported yet, so
  the junction rows of a many-to-many relation are not removed either. Matching a child to an existing row
  uses only its primary key, so a child upserted by a unique name such as `tag.name` is not matched. Bulk update and delete take
  no join conditions. `affected` counts parents only, and `items` are in no guaranteed order.
- **Reasonable limits.** `reasonable-limits` limits only `first`, because connections have no `last` argument.
  The default page size is applied by the resolver, so the schema shows `first` without a default value.
  Connections on related rows are not limited, as in the plugin.
- **Rate limits.** Counters live in Postgres, in a fixed window, not in memory or a sliding window. A mutation
  counts inside its request transaction, so a mutation that fails rolls its count back. Limits use only the
  `authenticated` and `unauthenticated` scopes, and there are no custom limit names, no `getRateLimit` or
  `getRateLimitingKey` callbacks, and no in-memory block list. Bulk mutations (`createUsers` and the like) are
  limited by the root defaults, but not by `create`/`update`/`delete` tags. The client IP is the TCP peer address,
  and `X-Forwarded-For` is not trusted.
- **Database TLS.** The connection string's `sslmode` is honoured: `prefer` (the default) tries TLS and falls back
  to plain TCP, `require` needs it, `disable` skips it. Certificates are checked against the system roots. Client
  certificates and a custom CA file are not supported.
- **Request timeout.** `--request-timeout-ms` bounds a whole request, planning included. On expiry the running
  statement is cancelled, the transaction rolled back, and the response is 504. Planning is not timed separately.
- **Table grants per request.** The schema is built from the grants of the connecting role, the union over every
  role it can become, as PgRBAC does. A `role` claim that switches to a role with fewer grants still gets the
  schema built for the connecting role, and fails at query time with a permission error.
- **Full-text search.** `matches` uses `websearch_to_tsquery`, not `pg-tsquery`. The syntax is the same
  for the common cases (`foo -bar`, quoted phrases), but the operators differ in edge cases. The
  `…Rank` field and the rank ordering of `postgraphile-plugin-fulltext-filter` are not implemented.
- **Filter options.** The plugin's options that Rustgraphile has flags for (`--filter-allowed-operators`,
  `--filter-no-logical-operators`, `--filter-no-relations`, `--filter-allow-null-input`,
  `--filter-allow-empty-object-input`) were compared at their defaults only. `connectionFilterAllowedFieldTypes`,
  `connectionFilterArrays`, `connectionFilterComputedColumns`, `connectionFilterSetofFunctions` and
  `connectionFilterOperatorNames` have no flag.
- **Extension functions.** Functions owned by an extension (for example `hstore`'s `delete`) are not exposed,
  so an extension installed in an exposed schema cannot add fields to the API.

## Response conformance

`conformance/compare-responses.mjs` sends each query in `conformance/corpus.json` to both servers and
compares the `data` payloads. It fails when either side reports errors, unless an entry sets
`expectError`. An entry with `knownDeviation` is reported and does not fail the run. Error messages
are not compared.

```sh
cd conformance && npm install
# graphile.config.mjs adds the plugins named by RG_PLUGINS (default: Rustgraphile's defaults)
GRAPHILE_ENV=development ./node_modules/.bin/postgraphile -c "$DATABASE_URL" -s public -p 5678 &
cargo run -q -p rustgraphile -- --port 8099 &
node compare-responses.mjs http://localhost:5678/graphql http://localhost:8099/graphql
```

The corpus includes filter and many-to-many queries, so it expects the default plugins on both sides.
Last run: 32 of 33 match, and the other is the known cursor deviation.

`conformance/corpus-plugins.json` covers the other plugins: simplified names, aggregates, grouped aggregates
with `having`, aggregate ordering and filters, many-to-many aggregates, related ordering and `includeArchived`.
It expects all six plugins on both sides:

```sh
P=simplify-inflection,filter,many-to-many,order-by-related,omit-archived,aggregates
RG_PLUGINS=$P GRAPHILE_ENV=production ./node_modules/.bin/postgraphile -c "$DATABASE_URL" -s public -p 5678 &
cargo run -q -p rustgraphile -- --plugins $P --port 8099 &
node compare-responses.mjs http://localhost:5678/graphql http://localhost:8099/graphql corpus-plugins.json
```

Last run: 29 of 29 match.

## Not yet compared

Error messages, mutation responses, plugin options other than the defaults, and the plugins without a v5
counterpart (`fulltext-filter`, `fancy-mutations`, `reasonable-limits`, `rate-limits`, `postgis`).
