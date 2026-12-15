# Contributing to Rustgraphile

Thanks for taking the time to contribute. This guide covers how to build, test and send a change.

## Set up

You need a stable Rust toolchain (the version is pinned in `rust-toolchain.toml`) and Docker for the
fixture database. Node.js 24 is needed only for the GraphiQL page and the documentation site.

```sh
docker compose up -d                       # PostgreSQL 16 with fixtures/schema.sql on port 55432
export DATABASE_URL=postgres://postgres:postgres@localhost:55432/rustgraphile
cargo test --workspace
```

The `postgis` tests need the PostGIS fixture on a second database. Start it and point `POSTGIS_DATABASE_URL` at it;
without that variable they are skipped:

```sh
docker compose up -d postgis               # PostGIS 3.4 with fixtures/postgis.sql on port 55433
export POSTGIS_DATABASE_URL=postgres://postgres:postgres@localhost:55433/rustgraphile
cargo test -p rustgraphile-schema --test postgis
```

## Before you open a pull request

CI runs these checks, so run them locally first:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

Two more checks apply when you touch the matching files:

- **GraphiQL page** (`crates/rustgraphile-server/graphiql`): run `npm ci`, `npm run typecheck`,
  `npm test` and `npm run build`. The build writes `dist/index.html`, which is embedded in the
  binary, so commit the rebuilt file with your source change. CI fails if it is stale.
- **Documentation** (`README.md`, `docs/`, `website/`): run `npm ci && npm run build` in `website/`.
  It fails on broken internal links, so link other docs as `docs/<page>.md`.

## Behaviour and compatibility

Rustgraphile targets PostGraphile v5 naming and behaviour. If a change departs from PostGraphile,
record it in `docs/deviations.md` with the reason. Add a regression test for each bug fix, preferably
next to the existing test that covers the same area.

## Changelog

Add a line under **Unreleased** in `CHANGELOG.md` for any user-visible change. Mark breaking changes
for library users explicitly, as the existing entries do.

## Releases

Maintainers release by bumping `version` in the `[workspace.package]` table of `Cargo.toml`, moving
the *Unreleased* entries under a new version heading, and pushing a tag `vX.Y.Z` that matches. The
release workflow checks the tag against `Cargo.toml`, builds the binaries and container image, and
creates the GitHub release.

## Reporting security issues

Do not open a public issue. See [SECURITY.md](https://github.com/tifosiblack/rustgraphile/blob/main/SECURITY.md).

## License

By contributing you agree that your contribution is licensed under the MIT and Apache-2.0 licenses
of this project, as described in [LICENSE-MIT](https://github.com/tifosiblack/rustgraphile/blob/main/LICENSE-MIT)
and [LICENSE-APACHE](https://github.com/tifosiblack/rustgraphile/blob/main/LICENSE-APACHE).
