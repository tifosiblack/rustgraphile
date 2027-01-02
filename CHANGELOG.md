# Changelog

All notable changes to Rustgraphile are listed here. The project follows [semantic versioning](https://semver.org/)
from 1.0.0. Before 1.0, a minor version may change behaviour that the changelog describes.

## Unreleased

## 0.8.0

- **Changed:** the minimum supported Rust version is 1.101, up from 1.95. It applies to building from source and to Rust
  plugins; the released binaries, the container image and the npm package are not affected.

## 0.7.0

- **Changed:** the minimum supported Rust version is 1.95, up from 1.89. It applies to building from source and to Rust
  plugins; the released binaries, the container image and the npm package are not affected.

## 0.6.0

- **Changed:** lists cost PostgreSQL less: rows are numbered only when cursors or `hasNextPage` need it, and the usual page
  sizes (up to 100, and multiples of 50 up to 1,000) are part of the prepared statement, so its plan is reused.
- **Changed:** the server takes less CPU per request: release builds are optimized across crates (link-time
  optimization, so building from source takes longer), and rows of plain columns are copied whole into the response.

## 0.5.2

- **Fixed:** a request that a client abandons, by disconnecting before the response, no longer leaves its transaction open
  on the pooled connection. The next request on that connection could run with the abandoned request's role and claims, or
  see its uncommitted writes. The transaction is now rolled back before the connection is reused. All earlier versions,
  including the npm package, are affected.

## 0.5.1

- **Changed:** the npm packages are published with trusted publishing: a short-lived credential, tied to the release
  workflow, replaces the long-lived token.

## 0.5.0

- **Added:** plugins written in TypeScript. The `rustgraphile` npm package now starts the server inside Node.js or Bun
  (`createServer`), with typed plugins that rename and hide parts of the schema and add queries, mutations,
  subscriptions, table fields, filter operators and `orderBy` values. Resolvers use the database with the role and claims
  of the request. See [TypeScript plugins](docs/typescript-plugins.md). The platform packages also carry the native
  module, so they are about twice as large.
- **Added:** a field of a TypeScript plugin can return the generated type of a table, such as `User`, by returning primary
  keys. `rowChanges` reports deletes, by default only where no row-level security applies to the subscriber.
- **Added:** for library users, the `rustgraphile` crate is also a library that starts the server from its options
  (`Server`, `CustomPlugins`), `serve_on` serves on a bound listener until a future completes, and plugin resolvers can
  use `RequestAuth`, `query_json`, `execute_json`, `field_from_sdl` and `subscription_field_from_sdl`.
  `Plugin::mutation_fields` adds root mutations. `GeneratedRows` and `types_from_sdl_with_rows` return rows of generated
  types, and `deletion_is_visible` checks a deleted row.
- **Fixed:** selecting a field that a Rust plugin adds with `object_fields` no longer fails with an unknown field error, and
  such a field can take arguments. `Plugin::required_columns` names the columns its resolver reads.
- **Fixed:** a server that shuts down through `serve` or `serve_on` closes its WebSockets. They stayed open as long as the
  process ran.
- **Fixed:** the npm binary for Linux x64 (glibc) and the Linux archives of the GitHub releases now start on Debian 12,
  the base of the `node:22` Docker image. They needed glibc 2.39.

## 0.4.0

- **Fixed:** a request with several root fields and no role, claims or timeout no longer sends a `SAVEPOINT` that
  PostgreSQL refuses, which cost a round trip and logged an error on every such request. In a transaction, the savepoint
  is sent together with the statement it protects.
- **Changed:** large lists take less CPU: rows share their keys when they are decoded, and a list's selection is resolved
  once instead of once per row.
- **Changed:** the binary allocates memory with mimalloc, which takes less CPU per request and keeps more memory resident
  (54 MB instead of 24 MB after a load of 1,000-row pages in one test). Building it compiles a C library.
- **Added:** for library users, `Database::in_transaction`, which a connection without an open transaction can override
  to skip that savepoint. The default keeps the previous behaviour.

## 0.3.0

- **Fixed:** a bulk `Replace` (`onConflict: Replace`) no longer resets the columns that an item leaves out. The row
  keeps its existing value, as the `fancy-mutations` plugin does. Two items with the same primary key in one `Replace`
  request are an error.
- **Added:** `last` and `before` on computed set-returning and set-returning function connections, as on the other connections.
- **Changed:** WebSocket subscriptions authenticate. `/graphql/ws` reads the bearer token from the `connection_init`
  payload (`Authorization`) and applies the token's role and claims to its own database connection, so a token with
  no role or a role outside `--allowed-roles` is refused. `change_is_visible` checks each change under that role, and
  the `RowChanges` example plugin sends only visible rows. It no longer sends deletes, since the row is gone.
- **Added:** the Explorer expands an argument of an input object type into its fields, and a list of input objects into
  items that can be added and removed. A `$name` inside them is declared with the type of its field.
- **Added:** the binary is published to npm as `rustgraphile`, with prebuilt packages for macOS, Linux (glibc and musl)
  and Windows.

## 0.2.0

- **Added:** the `postgis` plugin, as `@graphile/postgis` does for PostGraphile v4. `geometry` and `geography` columns
  are typed by subtype and SRID (`GeometryPoint`, `GeographyPointZ`, `GeometryInterface`), read with `geojson`, `srid`,
  `x`/`y` and nested coordinates, and written as GeoJSON. With `filter`, spatial columns also get the
  `postgraphile-plugin-connection-filter-postgis` operators (`intersects`, `within`, `bboxIntersects2D`, ...). See
  [PostGIS](docs/plugins.md#postgis).
- **Added:** custom `orderBy` values through `OrderByPlugin` and `SchemaOptions::order_by`, with the `CustomOrderBy`
  helper and `OrderKey::asc`/`OrderKey::desc`. A taken or invalid value, or a key naming an unknown column, fails the
  schema build.
- **Added:** `SqlFilterPlugin`, for filter operators written as SQL templates (`{column} ~ {value}`), with the value
  always bound as a parameter (`Op::Template`).
- **Added:** more plugins in `examples/custom-plugin`: SQL-template filters, custom sorts, a custom naming scheme and an
  image-only upload store.
- **Breaking for library users:** `SchemaOptions` has a new `order_by` field, so struct literals without
  `..SchemaOptions::default()` must set it; `Op` has a new `Template` variant.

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

