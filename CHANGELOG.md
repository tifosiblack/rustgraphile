# Changelog

All notable changes to Rustgraphile are listed here. The project follows [semantic versioning](https://semver.org/)
from 1.0.0. Before 1.0, a minor version may change behaviour that the changelog describes.

## Unreleased

## 0.1.0

### Highlights
- **Added:** a schema-aware Explorer with query error checking, full-text filters and file pickers for uploads; database
  TLS; request timeouts; node lookups; `condition` and `orderBy` extensions; file uploads through a plugin; and an
  Explorer that reloads after DDL under `--watch`.
- **PostGraphile v5 conformance:** naming, nullability, computed columns, relation filters, many-to-many fields, and
  the community plugins (`simplify-inflection`, `aggregates`, `omit-archived`, `order-by-related`) now match v5.
  Several of these are breaking for clients and library users, and are marked as such below.
- **Performance:** on the concurrent benchmark, mean p50 fell from 10.72 ms to 4.07 ms, and p99 from 21.35 ms to 8.36 ms.
- **Fixed:** list coercion of single values, unused `JSON` scalars, merged duplicate field selections, savepoints for
  batched reads, and row order for set-returning functions.

### Project
- The minimum supported Rust version is 1.89. The workspace declared 1.85, which the dependency tree does not build on.
- Releases: pushing a `vX.Y.Z` tag builds Linux, macOS and Windows binaries with checksums, publishes the container image to
  GHCR, and creates a GitHub release from this changelog.

### Added
- The built-in query runner underlines problems in the query against the schema (unknown fields, arguments, types
  and fragments, missing required arguments, and selections that are missing or not allowed). Hover to see the message.
- Database TLS through the connection string's `sslmode`: `prefer` (default), `require` and `disable`, with
  certificates checked against the system roots.
- `--request-timeout-ms` (env `REQUEST_TIMEOUT_MS`): a whole request is cancelled after the limit, its transaction
  rolled back, and the response is 504.
- `--explorer` replaces `--graphiql` for the built-in page. `--graphiql` is still accepted as an alias.
- `rustgraphile_schema::types_from_sdl` declares plugin types in SDL. `Plugin` gained `types` and
  `subscription_fields` hooks.
- `simplify-inflection` drops the `all` prefix from root connections (`allApplications` becomes `applications`).
- Full-text filters and an input-object completion in the Explorer.
- Per-table node lookups (`user(id: ID!)`), `Query.id`, and a `Cursor` scalar for cursors, as PostGraphile v5 names them.
- The Explorer reloads its schema when `--watch` rebuilds it after DDL, through the `/schema/events` stream.
- `inet` and `hstore` columns are typed `InternetAddress` and `KeyValueHash`, as in PostGraphile. Their values are still text.
- Keyed update and delete mutations share the table's payload (`UpdateUserPayload` for `updateUserByUsername`).
- Volatile functions are mutations with an `input` object and a `<Name>Payload` holding `result` (omitted for void functions), `clientMutationId` and `query`, as PostGraphile v5 exposes them.
- Range values are `{ empty, start, end }`, and each bound is `{ value, inclusive }`, as PostGraphile v5 uses them.
  This changes range filters and writes: `{ start: 1, end: 5, startInclusive: true }` becomes
  `{ start: { value: 1, inclusive: true }, end: { value: 5, inclusive: false } }`.
- `bytea` columns take base64 strings, as in PostGraphile. With the `uploads` plugin, a multipart request can still
  fill one from an `Upload` variable, and a schema with a writable `bytea` column declares the `Upload` scalar.
- Identity columns that are `GENERATED ALWAYS` are left out of create and patch inputs.
- `condition` argument on connections: `<Type>Condition` with an equality field per indexed column. `null` tests for `IS NULL`, and fields are combined with `and`.
- `orderBy` values `NATURAL` and `PRIMARY_KEY_ASC`/`DESC` (sorting by every primary key column), as in PostGraphile v5.
- Views expose their `id` column as `rowId`, and all their columns take part in `orderBy` and `condition`, as in PostGraphile v5.
- Create, update and delete payloads have a `<type>Edge` field. Its `node` is the row, and its `cursor` is the row's position in primary-key order, as `offset:N`.
- Descriptions on connections, edges, `PageInfo`, pagination arguments, `orderBy`, the node `id`, and mutation inputs and payloads, worded as PostGraphile v5 words them, so GraphiQL shows them.

### Changed (conformance with PostGraphile v5)
- A function whose first argument is a table row and that takes more arguments is a computed field with those
  arguments (`Item.scaled(factor: Int): Int`, or a connection for a set of rows), as in PostGraphile. It was a root
  query field taking the row as JSON. Filters only offer computed columns whose other arguments all have defaults.
- The arguments of a `STRICT` function that have no default are required (`Int!`) in root fields, mutation inputs
  and computed fields, as in PostGraphile.
- Breaking for library users: `Selection` has `call` (a computed column's arguments), `Having::Compare` has
  `args`, `ModelArg` has `not_null` and `rustgraphile_introspect::Function` has `strict`.
- Connection `nodes` and `edges` have nullable items, and edge `node` is nullable. Payload `query` is nullable.
- Delete payloads name the ID `deleted<Type>Id`, and the ID is nullable.
- `condition` and `orderBy` follow PostGraphile's index rules, and connections default to `orderBy: [PRIMARY_KEY_ASC]`.
- `tsvector` columns are hidden, as in PostGraphile.
- Smart comments are parsed as PostGraphile parses them.
- A computed column keeps its table prefix unless the function starts with the table's plural name (`userPostCount`).
- Relation and function connections take `last` and `before`. Set-returning function connections take `offset`.
- A list argument accepts a single value, as GraphQL's input coercion requires.
- Functions with `OUT` parameters return a `<Function>Record` type (`userStats`).
- Domains are custom scalars named after the domain (`EmailAddress`). The schema declares only the scalars it uses.
- Generated columns are left out of create and patch inputs. Auto-updatable views take create mutations.
- Composite types are objects (`Address`) with an input (`AddressInput`).
- Single-table and relational polymorphic members implement `Node`, have node lookups (`polymorphicTopic(id:)`)
  and IDs that name the concrete type. Relational members are named after their table (`RelationalTopic`), carry
  the base table's columns, and have no mutations. Polymorphic tables have no `…ByRowId` lookups.
- `Query` implements `Node`. Union interfaces have a `<Interface>Type` enum and an `only` argument on their root
  connection (`allApplications(only: [AwsApplication])`).

### Changed (conformance with postgraphile-plugin-connection-filter and pg-many-to-many)
- Filters reach relations by default: `<Type>ToMany<Target>Filter` with `some`, `every` and `none`, plus
  `<field>Exist` and `<field>Exists` booleans. `--filter-no-relations` turns them off, and `--filter-relations` is
  accepted and ignored.
- Computed columns that return a scalar are filterable, and set-returning function connections take `filter`.
- Filter input and operator names follow the plugin: `InternetAddressFilter` (values are `InternetAddress`),
  `TSVectorFilter`, and ranges take `in` and `notIn`. `jsonb` and `hstore` columns need `@behavior +filterBy`.
  Filter scalars nobody uses are left out, and every filter type and operator has the plugin's description.
- Many-to-many fields are named as pg-many-to-many names them (`tagsByPostTagPostIdAndTagId`, was
  `tagsViaPostTags`) and return a `…ManyToManyConnection`. Edges carry the join row's columns when the pair is
  unique, and otherwise a connection of the join rows. Every pair of foreign keys on a join table is considered,
  with the plugin's rules; `@behavior -manyToMany` opts a table out.
- Relation field names use the exposed column names, so a key column `id` names `…ByRowId` relations.
- Breaking for library users: `Inflector::many_to_many_field` takes the target type, join type and columns, and
  `plan_function_connection` takes a `filter`.

### Changed (conformance with the community plugins)
Each plugin with a v5 counterpart was compared with it, schema and responses (`conformance/corpus-plugins.json`,
29 queries). See `docs/deviations.md`.
- `simplify-inflection` follows `@graphile/simplify-inflection`'s preset: column fields keep their names
  (`authorId`, was `author`), relations are named after their foreign key (`Post.author`, `User.authoredPosts`,
  `User.profile`, `Tag.postTags`), primary-key lookups and mutations take the short names (`user(rowId:)`,
  `updateUser`), node-ID ones the `ById` names (`userById(id:)`, `updateUserById`), and the patch field is `patch`.
  Breaking for clients using the plugin.
- `ModelPlugin` gained `relation_field_name`, `unique_key_names`, `node_mutation_names` and `node_lookup_field`.
  `all_rows_field_name` takes the type name. Breaking for library users implementing it.
- `aggregates` follows `@graphile/pg-aggregates`. Breaking for clients using the plugin:
  - `count` is gone from `aggregates` (use `totalCount` or `distinctCount`). `groupedAggregates` returns
    `<Type>Aggregates` (was `<Type>GroupedAggregate`), whose `keys` is null outside grouping.
  - `distinctCount` and integer `sum` are `BigInt`, averages, deviations and variances of integers are `BigFloat`,
    and a sum over no rows is `0`.
  - `having` is `<Type>HavingInput` with `AND`, `OR` and `<Type>Having<Function>Input` fields compared with
    `HavingIntFilter`, `HavingBigintFilter` and the like (were `<Type>Having`, `HavingInt`). It has no `count`.
  - `groupBy` offers indexed columns that are not unique on their own. Aggregate `orderBy` values are named after
    the relation field (`AUTHORED_POSTS_COUNT_DESC` under `simplify-inflection`).
  - With `filter`, to-many relation filters take `aggregates: <Target>AggregatesFilter` (a `filter` plus one
    condition object per function), and many-to-many connections have `aggregates` and `groupedAggregates`.
  - Breaking for library users: `FilterSchema::with_aggregate_order` is now `with_aggregates`.
  - `@behavior` switches the plugin's parts on or off as in PostGraphile (`-aggregates`,
    `-sum:resource:aggregates`, `-groupBy`, `-having`, `-aggregates:filterBy`, `-relatedAggregates:orderBy`,
    `-manyRelation:aggregates:orderBy` on a foreign key, …), and the v4 `@aggregates on|off` tag is read.
    Without `having`, `groupedAggregates` has no `having` argument.
  - Computed columns that take arguments besides their row have `having` fields
    (`having: { sum: { scaled: { args: { factor: 2 }, filter: { greaterThan: 30 } } } }`), which
    `@behavior -havingBy` removes. Their aggregates take the function's arguments (`sum { scaled(factor: 3) }`).
- `@behavior` keeps every entry so plugins can test scoped behaviors (`Behavior::matches`, `Behavior::allows`).
  Foreign key constraint comments are read: `@behavior`, `@forwardBehavior` and `@backwardBehavior` give each
  `Relation` a `behavior`, after the related table's. `Behavior` is no longer `Copy`, and
  `Constraint::ForeignKey` has `tags`. Breaking for library users.
- `@behavior +orderBy` on an unindexed column adds its `orderBy` values, and `-orderBy` removes them, as in
  PostGraphile.
- `omit-archived`: `includeArchived` is an `IncludeArchivedOption` (`NO`, `YES`, `EXCLUSIVELY`, `INHERIT`) with
  default `NO`, as the plugin names it (was `IncludeArchived`).
- `order-by-related`: a to-one relation's prefix is singular (`USER_BY_AUTHOR_ID__USERNAME_ASC`, was
  `USERS_BY_…`).

### Performance
Concurrent bench (`conformance/corpus-bench.json`, 21 queries, concurrency 8): mean p50 10.72 ms → 4.07 ms,
p99 21.35 ms → 8.36 ms, 5143 → 7793 req/s. See `docs/benchmarks.md`.
- `hasNextPage` and `hasPreviousPage` read one row past the page (`LIMIT n + 1`) instead of counting the rows
  (`posts-has-next-page` 27 ms → 0.5 ms).
- `last` reads the rows in reverse order, and a count used more than once is read once in the same statement
  (`posts-last-10` 75 ms → 0.5 ms, `posts-last-10-cursors` 305 ms → 26 ms).
- Row values are decoded straight from JSON into GraphQL values and read by reference. Column fields resolve
  synchronously, without a boxed future.
- The read-only check reuses the parsed query, batched duplicate queries are answered without copies, the model
  looks resources up by index and filter inputs are computed once (schema build −8 % on 300 tables).
- Lists of rows skip async-graphql's per-field resolvers: a schema extension completes each row from its JSON
  object when the selection has no directives, and falls back otherwise (off under rate limits). Sequential
  `posts-page-1000` 3.0 ms → 2.0 ms (PostGraphile 2.1 ms).
- `last` without `before` emits cursors counted from the end (`offset:-K`), so it no longer counts the rows
  (`posts-last-10-cursors` 13.7 ms → 1.4 ms, PostGraphile 1.7 ms).
- Row objects are built with `row_to_json` over a one-row subquery instead of `json_build_object`
  (SQL of `posts-page-1000` −14 %).

### Changed
- The Explorer shows a file picker for the `bytea` fields of mutation input variables
  (`$input.attachment.content`), so the mutations the tree writes take a file. A `$file: Upload` variable without
  a file is refused before the request is sent, pickers come back after a reload or from the history, and the
  editor underlines a variable of unknown type.
- File uploads are a plugin, `uploads`, off by default as in PostGraphile, so the default schema no longer declares
  `Upload` and multipart requests get `400`. Add `uploads` to `--plugins` to keep them; `--upload-url` turns it on.
  In Rust: `options.apply(Arc::new(rustgraphile_plugins::Uploads))` (or `SchemaOptions::uploads`), and
  `AppState::uploads` lets the server accept multipart requests.
- Logging goes through `tracing`, filtered by `RUST_LOG` (default `info`). `RUST_LOG=rustgraphile_sql=debug`
  logs every SQL statement, and `trace` also logs its parameters.
- Internal: the planner (`plan/`), schema (`resolve`, `root`, `functions`, `node`, `mutations/`) and model
  (`model/`) are split into modules. Each crate enables only the tokio features it uses.
  `conformance/latency.mjs` measures sequential latency of two servers, interleaved.
- Built-in `<type>Changed` subscriptions are gone. The row-change channel stays, and a plugin adds subscription
  fields, as `examples/custom-plugin` does with `rowChanged`.
- Plugin names: `order-by-related`, `aggregates` and `omit-archived` replace the `pg-` prefixed names.

### Fixed
- A single value given where a list is expected stands for a list of one, as GraphQL input coercion requires:
  `groupBy: CATEGORY` was ignored, and `in: 2` in filters, `AND`/`OR` in `having` and array function
  arguments were rejected.
- A function returning a row of an exposed table no longer adds an unused `JSON` scalar.
- A computed column no longer adds an unused `JSON` scalar to the schema (its table-row argument was counted as
  an input).
- Functions returning `event_trigger` are skipped, as PostGraphile skips them, instead of adding a field.
- A field repeated under the same response key with different sub-selections (`posts { nodes { id } }` and
  `posts { nodes { title } }`, or through a fragment) merges them, as GraphQL requires. Only one of them was read
  before, and the other failed with "non-null types require a return value".
- Root connections over set-returning functions keep the function's row order (`WITH ORDINALITY`).
- A failing statement in a batched read no longer aborts the request's transaction. Each batch statement and each
  fallback field runs in a savepoint.
- Default `SELECT` privileges on `public` cover tables created after the grant (the fixture).
