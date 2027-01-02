# Rustgraphile

[![CI](https://github.com/tifosiblack/rustgraphile/actions/workflows/ci.yml/badge.svg)](https://github.com/tifosiblack/rustgraphile/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/tifosiblack/rustgraphile?include_prereleases&sort=semver)](https://github.com/tifosiblack/rustgraphile/releases)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

Rustgraphile generates a GraphQL API from a PostgreSQL schema. It is a Rust reimplementation of
[PostGraphile](https://www.graphile.org/postgraphile/) v5, with the same naming, the same Relay
connections and the same global node IDs, so most existing clients and schemas carry over.

- One SQL statement per root field. Relations are correlated subqueries, not N+1 queries.
- Relay connections with cursors, `first`, `after`, `offset`, `filter` and `orderBy`.
- CRUD mutations, computed columns, SQL functions as fields, polymorphic types, and enums.
- Row-level security through a role per request, from a JWT `role` claim.
- Index-aware: relations and filters over unindexed columns are omitted by default.
- Watch mode that rebuilds the schema after DDL, and WebSocket subscriptions through plugins.
- Persisted queries, depth and cost limits, and a GraphiQL query runner.
- File uploads into `bytea` columns through the GraphQL multipart request spec (the `uploads` plugin).

## Documentation

| document | for |
|---|---|
| [Quickstart](docs/quickstart.md) | running the server against a database in five minutes |
| [Configuration](docs/configuration.md) | every flag, environment variable and endpoint |
| [Smart tags](docs/smart-tags.md) | renaming, hiding and reshaping tables, columns and functions |
| [Plugins](docs/plugins.md) | the built-in plugins, and writing your own |
| [TypeScript plugins](docs/typescript-plugins.md) | running the server in Node.js or Bun, with plugins in TypeScript |
| [File uploads](docs/uploads.md) | storing uploaded files in `bytea` columns |
| [Migrating from PostGraphile](docs/migration.md) | moving an existing PostGraphile v5 API |
| [Deviations](docs/deviations.md) | measured differences from PostGraphile v5, with reasons |
| [Benchmarks](docs/benchmarks.md) | performance and memory against PostGraphile |
| [Docker](docs/docker.md) | building and running the container image |

## Quick start

Start the fixture database (PostgreSQL 16 with a sample schema) and run the server with the Explorer:

```sh
docker compose up -d
cargo run -p rustgraphile -- \
  --database-url postgres://postgres:postgres@localhost:55432/rustgraphile \
  --explorer
```

Open <http://127.0.0.1:5678> for the Explorer, or send queries to `POST /graphql`. The
[quickstart](docs/quickstart.md) walks through the rest.

## Install

- **Binaries.** Download the archive for your platform from the
  [Releases](https://github.com/tifosiblack/rustgraphile/releases) page. Linux (x86_64, arm64), macOS
  (Apple silicon, Intel) and Windows (x86_64) are published. Each archive has a `.sha256` file next to it.
- **Container.** Each release publishes `ghcr.io/tifosiblack/rustgraphile`:

  ```sh
  docker run --rm -p 5678:5678 -e DATABASE_URL=postgres://... ghcr.io/tifosiblack/rustgraphile
  ```

  To build the image yourself, see [docs/docker.md](docs/docker.md).
- **From source.** Requires Rust 1.101 or newer. The GraphiQL page is embedded as built HTML, so Node.js is not needed:

  ```sh
  cargo install --git https://github.com/tifosiblack/rustgraphile rustgraphile
  ```

## File uploads

With the `uploads` plugin (`--plugins filter,many-to-many,uploads`), a `bytea` column accepts a file in its create
and update mutations through the [GraphQL multipart request spec](https://github.com/jaydenseric/graphql-multipart-request-spec).
Files are capped at 10 MiB by default (`--max-upload-bytes`). To store files outside the database, tag the column
with `@upload` and pass `--upload-url file:///dir`, `s3://bucket/prefix` or `az://container/prefix`. The full rules,
including memory use and persisted queries, are in [docs/uploads.md](docs/uploads.md).

## Status

Rustgraphile targets PostGraphile v5 behaviour and is pre-1.0, so minor versions may change behaviour. The schema
and responses are compared against PostGraphile on a fixture database in `conformance/`, and the known differences
are listed in [docs/deviations.md](docs/deviations.md). Releases are tagged `vX.Y.Z` and listed in
[CHANGELOG.md](https://github.com/tifosiblack/rustgraphile/blob/main/CHANGELOG.md).

## Development

```sh
docker compose up -d                       # fixture database on port 55432
export DATABASE_URL=postgres://postgres:postgres@localhost:55432/rustgraphile
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

The GraphiQL page is built from `crates/rustgraphile-server/graphiql` with `npm run build`, and the
result (`dist/index.html`) is embedded in the binary, so commit it with any change to its source.

The documentation site is generated from this README and `docs/*.md`:

```sh
cd website && npm install && npm run build   # writes website/dist, fails on broken internal links
```

## GitHub Pages

The documentation is also available at [https://tifosiblack.github.io/rustgraphile/](https://tifosiblack.github.io/rustgraphile/)

The site is automatically built and deployed using GitHub Actions from the root directory.

## Contributing

Bug reports, feature requests and pull requests are welcome. Read
[CONTRIBUTING.md](https://github.com/tifosiblack/rustgraphile/blob/main/CONTRIBUTING.md) first. To report a
security issue, follow [SECURITY.md](https://github.com/tifosiblack/rustgraphile/blob/main/SECURITY.md) instead
of opening a public issue.

## License

Rustgraphile is dual-licensed under the [MIT license](https://github.com/tifosiblack/rustgraphile/blob/main/LICENSE-MIT)
and the [Apache License 2.0](https://github.com/tifosiblack/rustgraphile/blob/main/LICENSE-APACHE), at your option.
