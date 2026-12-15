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

