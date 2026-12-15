# Security policy

## Supported versions

Rustgraphile is pre-1.0. Security fixes go into the latest `0.x` release. Older releases are not patched.

## Reporting a vulnerability

Please report vulnerabilities privately through GitHub's
[private vulnerability reporting](https://github.com/tifosiblack/rustgraphile/security/advisories/new)
rather than a public issue. Include the affected version, a description of the impact, and steps or a
query that reproduce it.

The fix is developed in the private advisory, released, and the reporter is credited unless they prefer otherwise.

## Scope

Rustgraphile exposes a database through GraphQL, so issues such as role or row-level security bypasses,
authentication or JWT verification flaws, SQL injection, and unintended data exposure are in scope.
Misconfiguration documented in `docs/production.md` is not a vulnerability.
