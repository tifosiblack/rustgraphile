# Configuration reference

Every option is a flag on the `rustgraphile` command, and most can also be set as an environment
variable. A flag wins over its environment variable. For the options to set before going live, see
[production](production.md).

Two subcommands exist:

- `rustgraphile schema` prints the generated GraphQL schema and exits.
- `rustgraphile watch-sql` prints the SQL that `--watch` would run at startup, for review or for a
  manual install.

## Database and schema

| flag | environment | default | meaning |
|---|---|---|---|
| `--database-url` | `DATABASE_URL` | required | PostgreSQL connection string |
| `--schema` | | `public` | schemas to expose, comma-separated or repeated |
| `--pool-size` | `POOL_SIZE` | `10` | connections in the pool |
| `--statement-timeout-ms` | `STATEMENT_TIMEOUT_MS` | none | abort statements that run longer |
| `--request-timeout-ms` | `REQUEST_TIMEOUT_MS` | none | abort a whole request that runs longer, with 504 |
| `--max-upload-bytes` | `MAX_UPLOAD_BYTES` | 10 MiB | largest file a mutation accepts, with the `uploads` plugin. See [uploads](uploads.md) |
| `--upload-url` | `UPLOAD_URL` | none | where files for `@upload` columns are stored: `file:///dir`, `s3://bucket/prefix` or `az://container/prefix`. Turns the `uploads` plugin on. See [uploads](uploads.md) |

Only the schemas named by `--schema` are read. Tables outside them are not introspected, so their
foreign keys are skipped with the relations that would have used them.

## Listening

| flag | environment | default | meaning |
|---|---|---|---|
| `--host` | `HOST` | `127.0.0.1` | interface to bind |
| `--port` | `PORT` | `5678` | port to bind |
| `--explorer` | | off | serve the Explorer at `/`, and its login settings at `/auth-config`. It is Rustgraphile's own page. Ruru or GraphiQL can use `/graphql` instead, with the same token. `--graphiql` is accepted as an alias. The page fetches the schema again when the server rebuilds it (`--watch`), announced at `/schema/events` (Server-Sent Events). |

## Authentication and roles

| flag | environment | default | meaning |
|---|---|---|---|
| `--jwt-secret` | `JWT_SECRET` | none | verify HS256, HS384 and HS512 bearer tokens with this shared secret |
| `--jwks-url` | `JWKS_URL` | none | verify asymmetric bearer tokens with the keys of this JWKS. Refetched when a token names an unknown key, at most once a minute |
| `--jwks-file` | `JWKS_FILE` | none | the same, from a JWKS file. Cannot be combined with `--jwks-url` |
| `--jwt-algorithms` | `JWT_ALGORITHMS` | HS256 with a secret, every asymmetric algorithm with a JWKS | algorithms a token may use, comma-separated (e.g. `RS256,ES256`) |
| `--jwt-issuer` | `JWT_ISSUER` | none | required `iss` claim. Tokens with another issuer are rejected. Defaults to `--oidc-issuer` |
| `--jwt-audience` | `JWT_AUDIENCE` | none | accepted `aud` claims, comma-separated. Unset, tokens are accepted whatever their audience |
| `--oidc-issuer` | `OIDC_ISSUER` | none | OpenID Connect issuer. Its discovered JWKS verifies tokens unless `--jwks-url` or `--jwks-file` is given, and the Explorer logs in through it (with `--explorer`) |
| `--oidc-client-id` | `OIDC_CLIENT_ID` | none | client ID the GraphiQL page logs in with. Required with `--oidc-issuer` |
| `--oidc-scope` | `OIDC_SCOPE` | `openid profile email` | scopes requested at login |
| `--oidc-token` | `OIDC_TOKEN` | `access` | token GraphiQL sends after login: `access` or `id` |
| `--default-role` | `DEFAULT_ROLE` | none | role for requests without a `role` claim |
| `--allowed-roles` | `ALLOWED_ROLES` | none | roles a request may run as, comma-separated. Other roles get 403 |

### Logging in from GraphiQL

With `--explorer` and `--oidc-issuer`, the Explorer shows a **Log in** button. It runs the OpenID Connect
authorization code flow with PKCE, in the browser, against the endpoints the server read from the issuer's discovery
document. After login the token is written to the Headers panel as `Authorization: Bearer <token>`, so every
request sends it, until it expires or the user clicks **Log out**, which removes it again. The token is kept in `sessionStorage`, so it is gone when the browser tab closes.

Register these with the identity provider:

- a **public** client (no secret) that allows the PKCE `S256` method, with `--oidc-client-id` as its ID;
- the GraphiQL page URL as a redirect URI, for example `http://localhost:5678/`.

The token exchange happens in the browser, so the provider's token endpoint must allow cross-origin requests from
the GraphiQL origin. The server verifies the resulting token like any other bearer token, with the same rules for
algorithms, keys and issuer.

A bearer token's algorithm decides where its key comes from. HMAC tokens are checked only against
`--jwt-secret`, and asymmetric tokens only against the JWKS, so a public key can never verify an HMAC token. A token
whose key ID (`kid`) is not in the JWKS is rejected; the JWKS is refetched first, at most once a minute. A token
with no `kid` is accepted only when the JWKS has a single key. The `exp` claim is checked when present.

A request's `role` claim is set as the PostgreSQL role for its transaction, and every other claim is
readable in SQL with `current_setting('jwt.claims.<name>', true)`, and all of them together as JSON in `current_setting('jwt.claims', true)`. The `me` function in the fixture returns that object, so `{ me }` shows the claims of the current request. Row-level security policies apply
to the role.

Without `--default-role`, a request with no role claim runs as the database user. The server prints a
warning at startup, because that user may bypass RLS.

## Limits

| flag | environment | default | meaning |
|---|---|---|---|
| `--max-depth` | `MAX_DEPTH` | none | reject queries nested deeper than this |
| `--max-complexity` | `MAX_COMPLEXITY` | none | reject queries whose estimated cost exceeds this |
| `--disable-introspection` | | off | reject introspection queries |
| `--persisted-queries` | `PERSISTED_QUERIES` | none | JSON object mapping SHA-256 digests to query text. When set, only these queries run |

Persisted queries are sent as `extensions.persistedQuery.sha256Hash` with no query text.

## Timeouts

`--statement-timeout-ms` (`STATEMENT_TIMEOUT_MS`, none by default) sets PostgreSQL's `statement_timeout` for each
request. It is a limit per SQL statement, not per request: a request that runs several statements can take longer
than the value, as long as each one finishes in time.

- The setting is applied with `SET LOCAL` inside the request's transaction, so it ends with the request and does not
  leak into the pool.
- When a timeout is set, every request runs in a transaction, including reads that would otherwise skip one. That
  adds a round trip per request, so set the timeout only if you need it.
- A cancelled statement fails the request with `database error`. The server hides the SQLSTATE of a timeout, so
  clients see the same message as for any other failure that is not a constraint, data or syntax error.

Set `--request-timeout-ms` to bound a whole request, longer than `--statement-timeout-ms`, so the database error
reaches the client first. A proxy timeout is still useful, so that a slow client cannot hold a connection open. For transactions left open
by a crashed client, set `idle_in_transaction_session_timeout` on the serving role at the database. See
[production](production.md#timeouts) for the full list.

## Schema generation

| flag | environment | default | meaning |
|---|---|---|---|
| `--index-policy` | `INDEX_POLICY` | `strict` | what to do with foreign keys and filter columns that have no index |
| `--plugins` | `PLUGINS` | `filter,many-to-many` | built-in plugins to apply, in order |

`--index-policy` takes three values:

- `strict` omits a relation over an unindexed foreign key, and omits filters and `orderBy` on
  unindexed columns. This keeps every exposed query on an index.
- `warn` exposes them and prints a warning for each one.
- `off` skips the check.

`--plugins` takes the built-in names listed in [plugins](plugins.md). `filter` switches the filter
inputs on or off, `many-to-many` switches the join-table relations on or off, `aggregates`
adds the `aggregates` field to connections, and `order-by-related` adds related sort values to `orderBy`.
`--order-by-related-depth` (`ORDER_BY_RELATED_DEPTH`, default `1`) sets how many relations those sort values may
follow. `--order-by-related-column-aggregates` adds the `MIN` and `MAX` sort values.
`fulltext-filter` adds the `matches` operator to `tsvector` columns.
`fancy-mutations` adds bulk create, update and delete mutations.
`reasonable-limits` caps `first` on root connections and sets their default page size.
`rate-limits` counts requests per client IP and per user, and fails them with a 429 past the budget. It creates the `rate_limits` counter table at startup.

## Filters

These apply to the `filter` argument of every connection.

| flag | meaning |
|---|---|
| `--filter-allowed-operators` | operators to expose, e.g. `equalTo,in,isNull`. Default: all |
| `--filter-no-logical-operators` | do not expose `and`, `or` and `not` |
| `--filter-no-relations` | do not filter through relations. By default a filter has a field per relation: a `<Type>Filter` for a single row, `<field>Exists` when that row can be missing, and a `<Type>ToMany<Target>Filter` with `some`, `every` and `none` plus `<field>Exist` for a to-many relation. `--filter-relations` is still accepted and does nothing |
| `--filter-allow-null-input` | accept and ignore `null` inside filter inputs. It never means SQL `NULL` |
| `--filter-allow-empty-object-input` | accept and ignore `{}` inside filter inputs |

A column gets a filter field when it is indexed (under `--index-policy strict`) and its type is filterable.
`@behavior +filterBy` on a column or computed column forces the field, and `-filterBy` removes it; on a table,
`-filterBy` removes the table's filter input. Computed columns that return a scalar are filterable too when
their arguments after the row all have defaults (the filter calls them with the row alone), and
functions that return a set of rows (`searchPosts`, `User.recentPosts`) take a `filter` argument.

Operators follow [postgraphile-plugin-connection-filter](https://github.com/graphile-contrib/postgraphile-plugin-connection-filter)'s names:

- All filterable scalars: `equalTo`, `notEqualTo`, `distinctFrom`, `notDistinctFrom`, `lessThan`,
  `lessThanOrEqualTo`, `greaterThan`, `greaterThanOrEqualTo`, `in`, `notIn`, `isNull`.
- `String`: `equalToInsensitive`, `notEqualToInsensitive`, `distinctFromInsensitive`,
  `notDistinctFromInsensitive`, `lessThanInsensitive`, `lessThanOrEqualToInsensitive`,
  `greaterThanInsensitive`, `greaterThanOrEqualToInsensitive`, `inInsensitive`, `notInInsensitive`. These
  compare `lower(column)` with `lower(value)`, except on `citext` columns, which compare directly.
- `String`: `like`, `notLike`, `likeInsensitive`, `notLikeInsensitive`, and `includes`, `startsWith`,
  `endsWith` with `not` and `Insensitive` forms (for example `notStartsWithInsensitive`). The affixed forms
  escape `%`, `_` and `\` in the text, so they match it literally. `like` takes the pattern as written.
- Arrays (`IntListFilter`, for `int[]`): `equalTo`, `notEqualTo`, `distinctFrom`, `notDistinctFrom`, `lessThan`,
  `lessThanOrEqualTo`, `greaterThan`, `greaterThanOrEqualTo`, `contains`, `containedBy`, `overlaps` take a list;
  `anyEqualTo`, `anyNotEqualTo`, `anyLessThan`, `anyLessThanOrEqualTo`, `anyGreaterThan`,
  `anyGreaterThanOrEqualTo` take one element and compare it with some element of the array.
- Ranges (`IntRangeFilter`, for `int4range`): the comparisons above, `in` and `notIn` take a range object
  `{ empty, start: { value, inclusive }, end: { value, inclusive } }` (`IntRangeInput`). An omitted bound is
  unbounded. `contains`, `containedBy`, `overlaps`,
  `strictlyLeftOf`, `strictlyRightOf`, `notExtendsRightOf`, `notExtendsLeftOf` and `adjacentTo` take a range;
  `containsElement` takes one element.
- `inet` and `cidr` (`InternetAddressFilter`): the comparisons take `InternetAddress` values. `contains`, `containsOrEqualTo`,
  `containedBy`, `containedByOrEqualTo` and `containsOrContainedBy` use the network operators.
- `jsonb` (`JSONFilter`) and `hstore` are only filterable on columns tagged `@behavior +filterBy`, as in the
  plugin. `jsonb`: `equalTo`, `notEqualTo`, `distinctFrom`, `notDistinctFrom`, `contains` and
  `containedBy` take any JSON value. `containsKey` takes a string, and `containsAllKeys` and `containsAnyKeys`
  take a list of strings. `json` (not `jsonb`) is not filterable, since it has no equality or containment.
- `hstore` (`KeyValueHashFilter`, needs the `hstore` extension): the same operators as `jsonb`, with a JSON
  object of strings for values.
- `tsvector` (`TSVectorFilter`): the comparisons, plus `matches` with the `fulltext-filter` plugin.

## Watch mode and subscriptions

| flag | meaning |
|---|---|
| `--watch` | rebuild the schema after DDL. Installs an event trigger at startup, so the role needs permission to create event triggers. Run `watch-sql` to review the statements first |
| `--subscriptions` | row triggers and the change channel for plugins, served over `/graphql/ws`. Built-in subscriptions are not generated, so a `Subscription` root exists only with a plugin. Events carry primary keys only. The WebSocket authenticates in its `connection_init` payload, and a plugin that checks rows with `change_is_visible` sends only what the token's role can see |

## Endpoints

| path | method | purpose |
|---|---|---|
| `/graphql` | POST | queries and mutations |
| `/` | GET | Explorer, with `--explorer` |
| `/auth-config` | GET | Explorer login settings, with `--explorer` and `--oidc-issuer` |
| `/graphql/ws` | WebSocket | subscriptions |
| `/health` | GET | liveness check |

## Logging

Logs go to stderr and are filtered by `RUST_LOG`, which uses the `tracing` filter syntax and defaults to
`info`. `RUST_LOG=info,rustgraphile_sql=debug` also logs every SQL statement, and
`rustgraphile_sql=trace` adds the statement parameters. Parameters can hold personal data, so keep
`trace` out of production.

## Example

```sh
rustgraphile \
  --database-url "$DATABASE_URL" \
  --schema public,billing \
  --jwt-secret "$JWT_SECRET" \
  --default-role anon \
  --allowed-roles anon,app_user,admin \
  --max-depth 12 --max-complexity 5000 \
  --statement-timeout-ms 5000 \
  --plugins filter,many-to-many,simplify-inflection
```
