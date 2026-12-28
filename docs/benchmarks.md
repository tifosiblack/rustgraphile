# Benchmarks: Rustgraphile vs PostGraphile v5

`conformance/bench.mjs` sends each query in `conformance/corpus.json` to PostGraphile 5.3.0 and to
Rustgraphile, against the same fixture database. For each query it reports:

- **Conformance:** whether both servers return the same `data`.
- **Latency:** p50, p95 and p99 over the timed requests.
- **Throughput:** requests per second with `--concurrency` requests in flight.
- **Failures:** responses with GraphQL errors. These count against the side that returned them.

The timing uses a warm-up of 10 requests per side. Each side is then measured in turn, not in
parallel.

## Running it

```sh
cd conformance && npm install
export DATABASE_URL=postgres://postgres:postgres@localhost:55432/rustgraphile
GRAPHILE_ENV=production ./node_modules/.bin/postgraphile -c "$DATABASE_URL" -s public -p 5679 \
  --preset postgraphile/presets/amber &
cargo run -q -p rustgraphile -- --port 8099 &
node bench.mjs http://localhost:5679/graphql http://localhost:8099/graphql \
  --iterations 200 --concurrency 8 --out results.json
```

`--preset postgraphile/presets/amber` matters for the same reason as in `docs/deviations.md`: it
is the v5 default that the schema and response comparisons use. The PostGraphile server must be
on a port of its own, because the CLI default (5678) is also the rustgraphile default.

## Last run

Fixture database, release builds of the current code, `--iterations 200 --concurrency 8`, both servers on one macOS
machine, client in Node.js. The corpus has 19 queries, including two that put several root connections in one request.

| | p50 | p95 | p99 | requests/s | failures |
|---|---|---|---|---|---|
| PostGraphile 5.3.0 | 1.09 ms | 2.10 ms | 3.67 ms | 7587 | 200 |
| Rustgraphile | 0.62 ms | 1.34 ms | 2.32 ms | 11344 | 0 |

The values are the mean of the per-query percentiles. 17 of 19 queries return the same data. The two that differ
are the documented deviations: polymorphic relational type names and the cursor format. PostGraphile's 200
failures all come from the cursor query, because it rejects the cursor format Rustgraphile issues.

This corpus sends no role or claims, so requests skip the transaction. Requests with a role or claims now send
`BEGIN` and their settings in one batch, one round trip fewer than before; this run does not measure that path.

The multi-root entries (`two-root-connections`, `three-root-connections`) are where batching applies. An A/B run
of the same build with batching switched off, 300 iterations and 8 concurrent requests, found no latency gain on
this machine:

| | two-root p50 | three-root p50 |
|---|---|---|
| batched | 0.93 ms | 0.84 ms |
| unbatched | 0.96 ms | 0.68 ms |

The database runs on localhost, so a statement round trip costs very little, and the difference is within run-to-run
noise. Batching's benefit is fewer round trips and one shared snapshot, which matter over a network link with real
latency. That link was not available for this run, so the latency gain is not measured.

An earlier table in this file (1.87 ms p50 for Rustgraphile) came from a debug build and is no longer valid.

## Large dataset

The fixture data is too small to show much, and the test suite asserts its exact row counts. So the
large runs use their own database, `rustgraphile_bench`, built from the same schema:

```sh
createdb rustgraphile_bench && psql rustgraphile_bench -f fixtures/schema.sql
psql rustgraphile_bench -v ON_ERROR_STOP=1 -f conformance/seed-bench.sql
```

`seed-bench.sql` loads 200,000 users, 100,000 profiles, 1,000 tags, 1,000,000 posts and 2,000,000
post links. Run the benchmark with `--corpus corpus-bench.json`. That corpus has only queries both
servers accept, so filters and many-to-many are left out.

```sh
node bench.mjs http://localhost:5679/graphql http://localhost:8099/graphql \
  --corpus corpus-bench.json --iterations 100 --concurrency 8
```

Last run: 13 of 13 queries return the same data.

| query | PostGraphile p50 | Rustgraphile p50 |
|---|---|---|
| `users-first-50` | 2.28 ms | 2.87 ms |
| `users-deep-offset-100k` | 9.19 ms | 17.28 ms |
| `users-total-count-200k` | 10.79 ms | 8.43 ms |
| `users-order-by-username` | 2.00 ms | 3.13 ms |
| `posts-latest-with-author` | 2.03 ms | 3.31 ms |
| `posts-total-count-1m` | 27.23 ms | 27.14 ms |
| `users-with-recent-posts-nested` | 2.49 ms | 4.52 ms |
| `users-computed-recent-posts` | 1.22 ms | 2.60 ms |
| `user-by-row-id` | 0.90 ms | 1.67 ms |
| `profile-by-user-id` | 0.87 ms | 1.63 ms |
| `node-lookup-user` | 1.50 ms | 2.57 ms |
| `tag-by-name` | 0.73 ms | 1.81 ms |
| `tags-order-by-name` | 1.85 ms | 2.80 ms |

Throughput over all 13 queries: PostGraphile 4097 req/s, Rustgraphile 2373 req/s.

The deep offset and the nested connection are where the gap is widest. Lookups that do no more
than one indexed read are about 0.8 ms slower on Rustgraphile.

## Where the time goes

Profiled on the bench database with a timing probe that measures each stage in-process (debug
build, one connection, 3000 iterations per stage):

| stage | time |
|---|---|
| GraphQL parse | 43 µs |
| `BEGIN` + `COMMIT` | 310 µs |
| one `SELECT` round trip, unprepared | 360 µs |
| one `SELECT` round trip, prepared | 164 µs |
| execute the lookup, no transaction | 462 µs |
| execute the lookup, inside a transaction | 732 µs |
| JSON encode the response | 1.5 µs |

Every round trip on this setup costs about 160 µs, because the database runs in Docker on macOS.
The cause of the gap is round trips, not GraphQL work:

1. `sql::execute` calls `query_one(&sql, …)` on a plain `tokio_postgres::Client`. Each call sends
   `Parse` and waits, then sends `Bind` and `Execute`. That is two round trips per query. Caching
   the prepared statement per connection removes one of them.
2. Each request opens a transaction with `BEGIN` and closes it with `COMMIT`: two more round
   trips, about 300 µs in total. The transaction is needed for the role and JWT claims set with
   `set_config`, and for consistent reads across root fields.

So a lookup makes four round trips, and PostGraphile's measured gap of about 0.8 ms matches the two
removable ones. The GraphQL parse (43 µs) and the JSON encoding are small.

The sampling profile (`sample`) was too noisy to attribute time reliably: async frames nest, and
most threads are parked. The stage timings above are the measurement that counts.

Possible fixes:

- **Applied: prepared statements cached per pooled connection.** `Database::prepare` returns the
  pooled connection's cached statement (`prepare_cached`), so a request no longer pays the
  `Parse` round trip for a statement it has already prepared on that connection.
- **Not applied: skip the transaction for read-only requests** that set no role, claims or
  timeout. This removes two round trips, but reads of several root fields are no longer one
  snapshot. That is a behaviour change, so it needs a decision.

### After the statement cache

Same corpus and settings, same machine. PostGraphile's numbers also moved between runs, so compare
the two sides within a run.

| query | before: Rustgraphile p50 | after: Rustgraphile p50 | after: PostGraphile p50 |
|---|---|---|---|
| `user-by-row-id` | 1.67 ms | 1.52 ms | 1.01 ms |
| `node-lookup-user` | 2.57 ms | 1.51 ms | 1.08 ms |
| `profile-by-user-id` | 1.63 ms | 1.41 ms | 1.22 ms |
| `tag-by-name` | 1.81 ms | 1.39 ms | 1.14 ms |
| `users-computed-recent-posts` | 2.60 ms | 2.71 ms | 1.14 ms |

Mean over the 13 queries: Rustgraphile p50 6.13 ms → 5.80 ms, throughput 2373 → 2961 req/s.
PostGraphile in the same run: 4.48 ms p50, 3938 req/s. The lookup gap is about 0.3–0.5 ms, down
from about 0.8 ms. Some of the remaining gap is the transaction described above.

### After skipping the transaction

Read-only requests with no role, claims or timeout now run without `BEGIN`/`COMMIT`. Same corpus,
same settings, both servers restarted, so the numbers are from one run:

| query | Rustgraphile p50 | PostGraphile p50 |
|---|---|---|
| `user-by-row-id` | 0.84 ms | 0.74 ms |
| `node-lookup-user` | 0.75 ms | 0.82 ms |
| `profile-by-user-id` | 0.79 ms | 0.74 ms |
| `tag-by-name` | 0.83 ms | 0.76 ms |
| `users-computed-recent-posts` | 1.67 ms | 1.09 ms |
| `users-deep-offset-100k` | 15.46 ms | 9.97 ms |

Mean over the 13 queries: Rustgraphile 4.83 ms p50, 4464 req/s; PostGraphile 4.18 ms, 4894 req/s.
The lookups are now level with PostGraphile. The remaining gaps are the deep offset, nested
connections and computed connections, which are planner work rather than per-request overhead.
This also changes read consistency, as described in `docs/deviations.md`.

## Planner changes

Two planner changes, measured on the large dataset with the same corpus and settings:

- **Row numbers after OFFSET.** `row_number()` used to number every row before `OFFSET` skipped
  it, so a deep page paid for all the rows before it. The numbering now runs on the page only,
  with the offset added back, so the cursor keeps the same absolute position. The deep offset
  (`offset: 100000`) went from 15.5 ms to 12.0 ms (PostGraphile 10.9 ms, same run). Totals are
  unchanged.
- **Tried and reverted: total from a window count.** Computing the total with `count(*) OVER ()`
  in the page scan made every total slower. On 1M posts `totalCount` went from 25 ms to 154 ms,
  because the window is evaluated for every row. The count subquery is back.

Last run after the row-number change: mean p50 4.85 ms vs PostGraphile's 4.80 ms, 4265 req/s vs
4256 req/s. Nested connections (3.5 ms vs 2.3 ms) and computed connections (1.8 ms vs 1.4 ms) still
trail by about 1.3–1.5×. The absolute numbers move between runs, so compare within one run.

## Memory

`bench.mjs` samples the resident memory (RSS) of both server processes every 200 ms while the
benchmark runs. Pass the process IDs with `--pids`, PostGraphile first:

```sh
node bench.mjs http://localhost:5679/graphql http://localhost:8099/graphql \
  --corpus corpus-bench.json --iterations 2000 --concurrency 8 --pids <postgraphile-pid>,<rustgraphile-pid>
```

Last run, 2000 iterations per query (126 samples per server):

| server | idle | peak | average |
|---|---|---|---|
| PostGraphile 5.3.0 (Node.js) | 180.7 MB | 358.5 MB | 274.4 MB |
| Rustgraphile | 22.6 MB | 25.6 MB | 23.4 MB |

Rustgraphile's memory barely moves under load. PostGraphile's grows as it serves, and its idle
figure was 87 MB in an earlier short run, so it depends on how long the process has been running.
RSS covers only the server process, not PostgreSQL. In the same run, the mean p50 was 3.78 ms for
PostGraphile and 4.16 ms for Rustgraphile.

## Build profile

Earlier runs in this document used the **debug** build of Rustgraphile (`cargo build`), which is
much slower than a release build. The figures below use `cargo build --release` (default release
profile). Treat the debug-build numbers above as a pessimistic baseline, not a fair comparison.

Release run, 2000 iterations per query, concurrency 8, same corpus and machine:

| query | PostGraphile p50 | Rustgraphile p50 | PostGraphile req/s | Rustgraphile req/s |
|---|---|---|---|---|
| `users-first-50` | 1.24 ms | 0.71 ms | 5252 | 9768 |
| `users-deep-offset-100k` | 9.13 ms | 6.84 ms | 852 | 1100 |
| `users-total-count-200k` | 5.65 ms | 5.36 ms | 1338 | 1415 |
| `users-order-by-username` | 0.99 ms | 0.66 ms | 7192 | 11148 |
| `posts-latest-with-author` | 1.00 ms | 0.67 ms | 7282 | 10859 |
| `posts-total-count-1m` | 29.63 ms | 27.86 ms | 254 | 273 |
| `users-with-recent-posts-nested` | 1.77 ms | 1.14 ms | 4240 | 6496 |
| `users-computed-recent-posts` | 0.89 ms | 0.74 ms | 8080 | 10082 |
| `user-by-row-id` | 0.55 ms | 0.41 ms | 12386 | 17768 |
| `profile-by-user-id` | 0.54 ms | 0.42 ms | 12761 | 17370 |
| `node-lookup-user` | 0.64 ms | 0.43 ms | 10852 | 16627 |
| `tag-by-name` | 0.53 ms | 0.42 ms | 12903 | 17134 |
| `tags-order-by-name` | 1.33 ms | 0.69 ms | 5483 | 10562 |
| **mean** | 4.15 ms | 3.57 ms | 6837 | 10046 |

Memory in the same run (RSS, 124 samples per server): PostGraphile idle 89.1 MB, peak 317.2 MB,
average 243.2 MB. Rustgraphile idle 12.6 MB, peak 18.6 MB, average 15.4 MB.

All 13 queries return the same data as PostGraphile. The 13-query mean is lower for Rustgraphile
in this run, but this is still one run on one machine with a Node.js client, so the margins are
indicative only.

## Paging and runtime optimizations

The corpus gained eleven queries for paging and nesting (`posts-has-next-page`, `posts-last-10`,
`users-nested-100x5` and others). Release build, 2000 iterations per query, concurrency 8, against
the same PostGraphile in the same run. "Before" is the build before these changes. The means cover the 21 queries both runs share; the
three `last` queries added later are left out:

| query | before | after | PostGraphile |
|---|---|---|---|
| `posts-has-next-page` | 27.13 ms | 0.53 ms | 0.73 ms |
| `posts-last-10` | 74.67 ms | 0.51 ms | 0.70 ms |
| `posts-count-and-has-next` | 55.38 ms | 26.10 ms | 26.80 ms |
| `users-nested-100x5` | 5.51 ms | 2.25 ms | 4.15 ms |
| `users-nested-3-levels` | 4.44 ms | 3.17 ms | 6.15 ms |
| `posts-tags-many-to-many` | 3.45 ms | 2.40 ms | 5.13 ms |
| **mean p50 (21 queries)** | 10.72 ms | 4.07 ms | 5.14 ms |
| **mean p99** | 21.35 ms | 8.36 ms | 10.05 ms |
| **mean req/s** | 5143 | 7793 | 4773 |

`hasNextPage` reads one row past the page instead of counting, `last` reads the rows in reverse
order, and a count needed twice is read once. Row values are decoded from JSON straight into
GraphQL values, and column fields resolve synchronously by reference. Memory in the same run:
Rustgraphile average 31.9 MB, PostGraphile 254.1 MB.

`conformance/latency.mjs` measures sequential latency of two servers, interleaving their requests so
both see the same machine state. It is steadier than the concurrent benchmark for small changes:

```sh
node latency.mjs http://localhost:5679/graphql http://localhost:8099/graphql --runs 300
```

Sequential latency, 300 runs per query, p50, against the same PostGraphile in the same run. "Before"
is the build that trailed on these queries:

| query | before | after | PostGraphile |
|---|---|---|---|
| `posts-page-1000` | 3.04 ms | 2.00 ms | 2.07 ms |
| `users-nested-3-levels` | 2.80 ms | 2.33 ms | 1.98 ms |
| `users-nested-100x5` | 2.50 ms | 1.95 ms | 1.97 ms |
| `posts-last-10-cursors` | 13.74 ms | 1.37 ms | 1.68 ms |
| `posts-tags-many-to-many` | 2.32 ms | 2.02 ms | 2.75 ms |

- **Executor fast path.** async-graphql's dynamic executor resolved every field of every row through a
  boxed resolver, about two thirds of the server's CPU on a page of 1000 rows. A schema extension now
  completes each row of a list from its JSON object, keeping aliases, fragments and `__typename`.
  Selections with directives, and schemas with rate limits, take the normal path.
- **End-relative cursors.** `last` without `before` emits `offset:-K` cursors (K rows before the end), so
  it reads the last rows in reverse without counting. A count runs only when such a cursor is sent back.
- **`row_to_json`.** Row objects are `row_to_json` of a one-row subquery, cheaper than `json_build_object`
  in PostgreSQL. Keys longer than 63 bytes, which PostgreSQL would truncate, keep `json_build_object`.

Tried and dropped, as measured:

- A cache of parsed documents: +1 to 2 % sequential, +0.6 % throughput.
- LIMIT and OFFSET as literals: at most −0.08 ms in this sequential test. Later adopted for usual page sizes, see
  [below](#simpler-list-statements).
- Generic plans (`plan_cache_mode = force_generic_plan`): `users-nested-3-levels` 18.7 ms.
- `jsonb` instead of `json`: slower to build and to send.
- To-one relations of a page as `LEFT JOIN LATERAL`, which lets PostgreSQL memoize repeated lookups:
  −0.07 ms on `users-nested-3-levels`, +0.02 to 0.05 ms on the other nested queries.

`users-nested-3-levels` still trails by about 0.3 ms. A profile puts most of the server's time in decoding
the JSON (21 %), completing the values (20 %), parsing the query (15 %) and serializing the response (9 %).

## Simpler list statements

Measured on a 4-core Linux virtual machine with the large dataset, PostgreSQL 16 on the same machine and `wrk` with 32
connections. The order of the servers rotates between runs, and each value is the median of three.

Requests per second before (0.5.2) and after, with all cores shared:

| query | before | after | change |
|---|---|---|---|
| `lookup-by-id` | 15,233 | 18,331 | +20 % |
| `list-50` | 7,690 | 11,613 | +51 % |
| `list-20-with-author` | 6,013 | 9,229 | +53 % |
| `page-1000` | 976 | 1,050 | +8 % |
| `nested-100x5` | 1,324 | 1,761 | +33 % |
| `nested-3-levels` | 736 | 896 | +22 % |
| `many-to-many` | 865 | 1,181 | +37 % |
| `three-roots` | 5,350 | 9,500 | +78 % |
| `update-post` | 6,566 | 6,975 | +6 % |

- **No row numbers unless they are read.** Only cursors and `hasNextPage` need `row_number()`. Other pages aggregate the
  ordered rows as they come, without sorting them again.
- **Usual page sizes as literals.** With `LIMIT $1`, PostgreSQL cannot tell that a page is small, prefers a plan for the
  actual value and plans the statement again on every run. Sizes up to 100, and multiples of 50 up to 1,000, are now part
  of the statement. Other sizes stay parameters, so that clients cannot fill the statement cache.
- **Link-time optimization**, and rows of plain columns copied whole into the response, which saves hashing their keys.

Against PostGraphile 5.3.0, with one core for each server, two for PostgreSQL and one for the client:

| query | PostGraphile | Rustgraphile | ratio |
|---|---|---|---|
| `lookup-by-id` | 2,589 | 8,690 | 3.4× |
| `list-50` | 1,803 | 4,885 | 2.7× |
| `list-20-with-author` | 1,998 | 5,587 | 2.8× |
| `page-1000` | 222 | 894 | 4.0× |
| `nested-100x5` | 428 | 1,528 | 3.6× |
| `nested-3-levels` | 238 | 803 | 3.4× |
| `many-to-many` | 278 | 1,250 | 4.5× |
| `three-roots` | 1,014 | 4,120 | 4.1× |
| `total-count-1m` | 28 | 24 | 0.8× |
| `role-lookup` | 1,354 | 6,625 | 4.9× |
| `role-rls-list-20` | 980 | 3,936 | 4.0× |
| `update-post` | 1,901 | 3,197 | 1.7× |
| `create-post` | 3,172 | 4,611 | 1.5× |

The exact count of 1,000,000 rows takes PostgreSQL the same work on both sides; its runs overlap.

## Caveats

- **Client-bound numbers.** The client is one Node.js process, so at these latencies it can be the
  bottleneck. Compare the two sides with each other, not the absolute throughput.
- **One run.** The results are not averaged over runs, so small differences are noise.
- **Single-query workloads.** Each query is repeated on its own. Mixed traffic and writes are not
  measured.
- **Planner benchmarks.** `criterion` benchmarks of the SQL planner are not written yet.
