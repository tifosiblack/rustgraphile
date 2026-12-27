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

Three more checks apply when you touch the matching files:

- **GraphiQL page** (`crates/rustgraphile-server/graphiql`): run `npm ci`, `npm run typecheck`,
  `npm test` and `npm run build`. The build writes `dist/index.html`, which is embedded in the
  binary, so commit the rebuilt file with your source change. CI fails if it is stale.
- **Node module** (`crates/rustgraphile-node`, `packages/rustgraphile`): build it with
  `cargo build -p rustgraphile-node`, copy `target/debug/librustgraphile_node.so` (`.dylib` on macOS) to a file ending in
  `.node`, and set `RUSTGRAPHILE_NATIVE` to its path. Then run `npm ci`, `npm run typecheck`, `npm test` and `bun test` in
  `crates/rustgraphile-node/tests`.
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

Maintainers release from GitHub: **Actions > Create release > Run workflow**, on `main`. The workflow

1. checks that CI passed on the last commit of `main`;
2. picks the version from the *Unreleased* entries of `CHANGELOG.md`: a patch if they are all **Fixed**, otherwise a
   minor (a major for a **Breaking** entry, from 1.0.0 on). Choose a bump or type a version to override it;
3. moves those entries under the new version, bumps the crates, and pushes the commit and the tag `vX.Y.Z`;
4. starts the workflows that publish the binaries, the container image, the GitHub release and the npm packages.

Tick *dry run* to see only the version and the notes. If a publishing workflow does not start, run *Release* or
*Release npm packages* by hand on the tag.

Publishing to npm uses [trusted publishing](https://docs.npmjs.com/trusted-publishers), not a token: in its settings on
npmjs.com, each package trusts the workflow `release-npm.yml` of this repository. A new package has to be published by
hand once before it can be set up the same way.

To release by hand, run `node scripts/release.mjs [auto|patch|minor|major|X.Y.Z]`, commit the result, and push a
matching `vX.Y.Z` tag.

## Reporting security issues

Do not open a public issue. See [SECURITY.md](https://github.com/tifosiblack/rustgraphile/blob/main/SECURITY.md).

## License

By contributing you agree that your contribution is licensed under the MIT and Apache-2.0 licenses
of this project, as described in [LICENSE-MIT](https://github.com/tifosiblack/rustgraphile/blob/main/LICENSE-MIT)
and [LICENSE-APACHE](https://github.com/tifosiblack/rustgraphile/blob/main/LICENSE-APACHE).
