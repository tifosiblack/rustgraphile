## Summary

<!-- What changes, and why. -->

## Checks

- [ ] `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets -- -D warnings` pass
- [ ] `cargo test --workspace` passes against the fixture database (`docker compose up -d`)
- [ ] If the GraphiQL source changed: `npm run build` was run and `dist/index.html` is committed
- [ ] If behaviour changed: `CHANGELOG.md` has an entry under *Unreleased*, and the docs are updated
- [ ] If the change diverges from PostGraphile v5: `docs/deviations.md` is updated
