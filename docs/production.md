# Production

This page lists what to set before exposing a Rustgraphile server to clients. Each option is described in
[configuration](configuration.md); this page explains how they fit together.

## Checklist

- Set `--jwt-secret` for HMAC tokens, or `--jwks-url` / `--jwks-file` for asymmetric ones, and restrict them with `--jwt-algorithms` and `--jwt-issuer`. Without either, every bearer token is rejected.
- Set `--default-role` and `--allowed-roles`. A request without a `role` claim otherwise runs as the database user,
  which may bypass row-level security. The server warns about this at startup.
- Leave `--explorer` off, and `--disable-introspection` on, unless clients need them.
- Serve over TLS at the proxy. The server speaks plain HTTP. Identity providers require HTTPS redirect URIs outside localhost, so GraphiQL login needs it too.
- Use `--persisted-queries` for public APIs, so that only queries you have reviewed can run.
- Set `--statement-timeout-ms`, `--request-timeout-ms`, `--max-depth` and `--max-complexity`.
- Enable `reasonable-limits` and `rate-limits`, and create the grants described below.
- Size `--pool-size` to what the database can take, and count one connection per concurrent request.

## Database access

The database is where an exposed API does its damage, so limit who can reach it and what it can do.

- **Transport.** The server and the introspection step connect to PostgreSQL without TLS. Connection strings with
  `sslmode=require` are not honoured. Keep the database on a private network reachable only from the server, or
  carry the traffic through a TLS tunnel. Adding TLS to the server is not done yet; see [deviations](deviations.md).
- **Network.** Allow connections only from the server's address, and use a database port and host name that are
  not guessable. Do not expose the database to the public internet.
- **Role.** Serve requests as a dedicated role with only the grants the API needs. Do not serve as a superuser or
  as the owner of the tables, because those bypass row-level security. Use row-level security policies to scope
  rows per user, as described in [configuration](configuration.md#authentication-and-roles).
- **Schema and grants.** The schema follows the grants of the connecting role: a table without `SELECT` is left out,
  and a column without `SELECT` is hidden. Insert, update and delete mutations appear only where the role has the
  matching grant. The grants are read when the server starts, so a `GRANT` or `REVOKE` takes effect after a restart.
  Use `@behavior` in comments to hide more; see [smart tags](smart-tags.md).
- **Latency.** Each database round trip adds latency, and a request can take several. Run the server in the same
  region, ideally the same data centre, as the database.

## Limits on query shape

A GraphQL query can ask for a lot of data with little text. Three options bound it:

- `--max-depth` rejects queries nested deeper than the given number of fields. Start around 12. It stops
  recursive relations from growing without bound.
- `--max-complexity` rejects queries whose estimated cost is above the given value. The estimate counts the fields
  a query can return, so a list of lists costs more than a single row. Measure a few real queries with
  `--max-complexity` unset before choosing a value.
- `--disable-introspection` rejects introspection queries. Schema tools need introspection, so turn it off only
  for APIs that clients use through fixed queries.

## Limits on page size

`reasonable-limits` caps `first` on root connections (100 rows by default) and gives an absent `first` a default page
of 10 rows. Set `@maxRecordsPerPage` and `@defaultRecordsPerPage` on tables that hold large data. See
[plugins](plugins.md#reasonable-limits).

The filter options bound what a client can ask of a filter. `--filter-allowed-operators` lists the operators that
may be used, and `--filter-no-logical-operators` removes `and`, `or` and `not`. These prevent expensive
combinations of conditions.

## Limits on requests

`rate-limits` counts root fields per client IP for unauthenticated requests (60 a minute by default), and per user
for authenticated requests when tags or library options set limits. See [plugins](plugins.md#rate-limits).

Before it can count anything, the counter table must exist and the serving role must be allowed to use it. The
server creates `rate_limits` at startup as an unlogged table, so the role that serves requests must be granted
access:

```sql
GRANT SELECT, INSERT, UPDATE ON rate_limits TO app_user;
```

Keep these in mind when you deploy the counters:

- An unlogged table is emptied by a crash, so a restart resets every budget. This is acceptable for abuse
  protection, but not for quotas that must survive restarts.
- Behind a reverse proxy, the client IP is the proxy's address, so unauthenticated clients share one budget. Rate
  limit at the proxy as well, or give the proxy's clients their own limits through authentication.
- Failed mutations roll back their own count, so a client can retry a failing mutation without spending its budget.

`rate-limits` counts requests against a budget. It does not count execution time per client, and it does not count
unique queries per client. A client that sends a few expensive requests within its budget is not stopped, so keep
`--max-complexity` and persisted queries on as well.

Uploads have their own bound. `--max-upload-bytes` (10 MiB by default) rejects larger files before they reach the
database. Choose a value no larger than your proxy's request body limit, or the proxy rejects them first. See
[uploads](uploads.md).

## Timeouts

- `--statement-timeout-ms` aborts any SQL statement that runs longer than the given milliseconds. A request with a
  timeout runs in a transaction, so the timeout applies to every statement it runs.
- `--request-timeout-ms` bounds a whole request. On expiry the server cancels the running statement, rolls back, and
  returns 504. Set it longer than `--statement-timeout-ms`, so the database error reaches the client first. Set a
  proxy timeout as well, so that a slow client cannot hold a connection open.
- On the database, set `idle_in_transaction_session_timeout` for the serving role. A transaction left open by a
  crashed request then releases its connection and locks.

## Timeouts compared

Other GraphQL servers expose two timeouts: a planning timeout, and an execution timeout for each request. Rustgraphile
has neither. Its equivalents are:

| Concern | Rustgraphile |
|---|---|
| Stop one slow SQL statement | `--statement-timeout-ms`, applied per statement in the request's transaction |
| Stop a whole request | `--request-timeout-ms`, longer than the statement timeout, plus a proxy timeout |
| Bound the work before SQL runs | `--max-depth`, `--max-complexity`, `reasonable-limits` |
| Stop an abusive client | `rate-limits` (per window, per client) |

A request timeout is not implemented, because cancelling a request in the middle of a transaction can leave a pooled
connection in an unknown state. Until it is, the proxy timeout is the outer limit. See
[configuration](configuration.md#timeouts) for the statement timeout.

## Persisted queries

`--persisted-queries <file>` loads a JSON object that maps the SHA-256 digest of each query text to that query.
When the file is set, only these queries run. A client sends `extensions.persistedQuery.sha256Hash` with no query
text, and any other query is rejected.

Persisted queries are a strong defence, but they only hold if the variables are safe. Check each operation for
variables in places that set a size or a range:

- `allUsers(first: $n)` lets a client choose the page size. With `reasonable-limits` on, `first` above the table's
  maximum (100 by default) is rejected, so a variable cannot ask for more than that. Without it, the variable can
  ask for every row.
- Prefer fixed values, or a range enforced by the schema, for any argument that controls how much data is read.

The digest is the SHA-256 of the query text exactly as the client sends it, including whitespace. The server
checks every digest against its text at startup, so a stale entry stops the server rather than failing a request.
Generate the file from the query files your client ships, and regenerate it whenever a client query changes:

```python
import hashlib, json, pathlib

queries = [p.read_text() for p in pathlib.Path("queries").glob("*.graphql")]
store = {hashlib.sha256(q.encode()).hexdigest(): q for q in queries}
pathlib.Path("persisted.json").write_text(json.dumps(store, indent=2))
```

Read the query text the same way the client does. If the client sends a file with a trailing newline, keep it in the
text that is hashed.

Persisted queries also keep the request small, and they let a proxy cache responses to the same query. They do
not limit what a query costs. Keep `--max-depth` and `--max-complexity` on for the queries you allow.

## Operations

- Run `rustgraphile watch-sql` and review the statements before you use `--watch` in production. `--watch` installs
  an event trigger, which needs a database role allowed to create one.
- Watch the 429 and statement-timeout errors in your logs. A rise in either means a limit is too tight, or a client
  needs a better query.
