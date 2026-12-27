# Plugins

Plugins change the generated schema. Rustgraphile has two kinds, and the two can be combined.

- **Model plugins** change what the model contains: names, which operations are allowed, and which
  rows count as archived. They run before the schema is built.
- **Schema plugins** add GraphQL fields to the finished schema.

## Built-in plugins

Select built-in plugins on the command line with `--plugins`, a comma-separated list applied in
order. The default is `filter,many-to-many`.

| name | kind | effect |
|---|---|---|
| `simplify-inflection` | model | shorter names, as `@graphile/simplify-inflection` with its preset: relations named after their foreign key without `_id` (`Post.author`, `User.authoredPosts`, `User.profile`), root connections without `all` (`users`), primary keys with the short names (`user(rowId:)`, `updateUser`, `deleteUser`) and node IDs with the `ById` ones (`userById(id:)`, `updateUserById`), and `patch` as the patch field. Column fields keep their names |
| `omit-archived` | model | hides archived rows from root connections. Adds `includeArchived: IncludeArchivedOption` (`NO`, the default, `YES`, `EXCLUSIVELY` or `INHERIT`, which acts as `NO` on root connections) |
| `many-to-many` | model | adds join-table relations, as `@graphile-contrib/pg-many-to-many` does, such as `tagsByPostTagPostIdAndTagId` on `Post`. See [many-to-many](#many-to-many) |
| `filter` | switch | exposes `filter` arguments and their input types. Not a model plugin: it is switched on or off with `--plugins` and tuned with the `--filter-*` flags |
| `aggregates` | switch | as `@graphile/pg-aggregates`: adds `aggregates` to every connection (`sum`, `distinctCount`, `min`, `max`, `average`, the standard deviations and variances), `groupedAggregates` with `groupBy` and `having`, `orderBy` values that sort by a to-many relation's aggregates and, with `filter`, an `aggregates` filter on to-many relations. Computed over every row the connection's filter keeps, not the page. Off unless listed |
| `fulltext-filter` | switch | adds the `matches` operator to `tsvector` columns, searching with `websearch_to_tsquery` (see [full-text search](#full-text-search)). Needs a `filter` switch and a GIN index on the column. Off unless listed |
| `fancy-mutations` | switch | adds bulk mutations per table: `createUsers(input: { onConflict, items })`, `updateUsers(condition, patch)` and `deleteUsers(condition)`, each returning `{ affected, items }`. See [bulk mutations](#bulk-mutations). Off unless listed |
| `reasonable-limits` | switch | caps `first` on root connections (100 by default, `@maxRecordsPerPage`) and sets their default page size (10, `@defaultRecordsPerPage`). See [reasonable limits](#reasonable-limits). Off unless listed |
| `rate-limits` | switch | rate limits root fields per client IP (60 a minute unauthenticated by default), and tables and columns through `@rateLimits` tags. See [rate limits](#rate-limits). Off unless listed |
| `uploads` | switch | accepts files from multipart requests in writable `bytea` columns and declares the `Upload` scalar. See [file uploads](uploads.md). `--upload-url` turns it on. Off unless listed |
| `postgis` | model | types `geometry` and `geography` columns by subtype and SRID, with GeoJSON input and output, as `@graphile/postgis` does. With `filter`, they also get the spatial filter operators. See [PostGIS](#postgis). Without it they are text |
| `order-by-related` | switch | adds `orderBy` values that sort by a related row: `TABLE_BY_KEY__COUNT_ASC/DESC` for to-many relations, `TABLE_BY_KEY__COLUMN_ASC/DESC` for to-one relations, and `TABLE_BY_KEY__MIN_COLUMN` / `__MAX_COLUMN` with `--order-by-related-column-aggregates`. Off unless listed |

```sh
rustgraphile --database-url ... --plugins simplify-inflection,omit-archived,filter
```

Unknown names are rejected at startup. `filter` and `many-to-many` must be listed to keep them, so
`--plugins simplify-inflection` turns both off.

The switches `filter`, `aggregates` and `order-by-related` are schema plugins. Each one sets
its options in `Plugin::configure`, so a library user adds one the same way:

```rust
let mut options = SchemaOptions::default();
options.apply(Arc::new(PgAggregates));
options.apply(Arc::new(ConnectionFilter::default()));
```

Model plugins (`simplify-inflection`, `omit-archived`, `many-to-many`) change the model before the
schema is built, and are passed to `build_with_plugins`.

### Rate limits

`rate-limits` counts requests in a fixed window, in a Postgres table, and fails a request with a 429 once its client
has used the budget. It works in two layers:

- **Defaults.** Every root field (queries, mutations and `node`) of an unauthenticated request is limited to 60 a minute
  per client IP. Authenticated requests get no default limit unless the library sets
  `RateLimitsOptions { authenticated: Some(..) }`.
- **Tags.** A table's comment and a column's comment can add limits on top:

```sql
COMMENT ON TABLE app.books IS $$
@rateLimits connection:authenticated:10/60s connection:unauthenticated:2/60s create:authenticated:5/60s
$$;

COMMENT ON COLUMN app.books.name IS $$
@rateLimits field:authenticated:5/60s
$$;
```

`connection` limits `allX` queries, `create`, `update` and `delete` limit the single-row mutations, and `field` limits
every request that selects the column, at any depth. The scope (`authenticated` or `unauthenticated`) says which
requests the limit applies to. `<max>/<seconds>s` is the budget: `10/60s` allows ten requests a minute.

A request counts once per rule, however many times the rule's field appears in it, so an aliased query
spends one point per root field.

**Identity.** An authenticated request has a JWT `sub` claim, and its limits are counted per that user. Any other
request is counted per client IP, taken from the TCP peer address. Behind a reverse proxy every client then shares the
proxy's address, so these limits need the proxy to be the only client, or the proxy to rate limit instead.

**Setup.** At startup the server creates the counter table, `rate_limits` by default, as an unlogged table, if it is
missing. The role that serves requests needs access to it:

```sql
GRANT SELECT, INSERT, UPDATE ON rate_limits TO app_user;
```

A rejected request gets an error with `extensions.statusCode` 429 and `extensions.retryAfter`, the seconds until the
window resets.

### Reasonable limits

`reasonable-limits` keeps a root connection from returning an unbounded page. Each table can set its own limits with
smart tags in its comment:

```sql
COMMENT ON TABLE app.books IS $$
@maxRecordsPerPage 200
@defaultRecordsPerPage 50
$$;
```

- `first` above the maximum (100 unless `@maxRecordsPerPage` is set) is an error, and so is `first: null`.
- An absent `first` uses the default page size (10 unless `@defaultRecordsPerPage` is set).
- Both tags must be positive integers. A table with an invalid tag fails the schema build.

The maximum shows in the description of `first`. Only root connections (`allX` and set-returning functions) are
limited, not the connections on related rows.

### Bulk mutations

`fancy-mutations` adds three mutations per table, named after the plural of the type:

```graphql
mutation {
  createUsers(input: {
    onConflict: Replace,
    items: [{ username: "ada", displayName: "Ada" }, { username: "grace" }]
  }) { affected items { rowId username } }
}

mutation {
  updateUsers(condition: { username: { startsWith: "a" } }, patch: { displayName: "A." }) {
    affected items { rowId displayName }
  }
}

mutation { deleteUsers(condition: { rowId: { greaterThan: 99 } }) { affected items { rowId } } }
```

Each inserts, updates or deletes every matching row in one statement, and `affected` counts them.
`condition` uses the same filter input as connections, and is required, so a delete never removes every row
unless the filter says so. `onConflict` decides what a bulk create does with a row whose primary key exists:
`Error` (the default) fails the statement, `DoNothing` skips the row, and `Replace` updates it. `affected`
counts the rows written, so a skipped row is not counted. The fields of an item are its columns, as in a
single create. The `items` of a bulk payload are the rows written, in no guaranteed order.

### Nested inserts

A bulk create also writes the rows of a has-many relation under each item. The field is named after the
relation, and its rows take the parent's key:

```graphql
mutation {
  createUsers(input: { onConflict: Error, items: [
    { username: "ada", email: "ada@example.com", postsByAuthorId: [{ headline: "Notes" }] }
  ] }) { affected items { rowId postsByAuthorId { nodes { headline } } } }
}
```

The parent is written first, its key is read back, and its rows follow in the same transaction. The key
columns of a row are not part of the nested input, because the parent supplies them. `affected` counts the
parents written.

Under `onConflict: Replace` the children of each parent are replaced too: a child whose primary key matches
an existing row updates it, and a child that is new is inserted. Every child of the parent that is not in the
list is then deleted, so the list is the full set of children the parent keeps. An empty list (`postsByAuthorId: []`)
deletes all of them. Under `Error` or `DoNothing` nothing is deleted. Nesting goes one level deep, and only has-many relations are supported. Many-to-many
and nested upserts are not yet supported; see [deviations](deviations.md).

### Full-text search

`fulltext-filter` adds `matches` to every `tsvector` column of a table. The search runs with
`websearch_to_tsquery`, so `rust -java` finds rows with `rust` and without `java`, `"exact phrase"` finds a
phrase, and no input raises an error. Index the column, as the default index policy requires:

```sql
CREATE TABLE documents (
    id      int PRIMARY KEY,
    title   text NOT NULL,
    body    text NOT NULL,
    search  tsvector GENERATED ALWAYS AS (to_tsvector('english', title || ' ' || body)) STORED
);
CREATE INDEX documents_search_idx ON documents USING gin (search);
```

```graphql
{ allDocuments(filter: { search: { matches: "rust -systems" } }) { nodes { title } } }
```

The `fulltext-filter` switch only needs to be listed; it can come before or after `filter`.

`fixtures/schema.sql` has a worked example in `kb_articles`: a weighted `tsvector` built from three columns,
and a second `simple`-configuration column for code that matches exact tokens.

### Adding comparison operators

`CompareFilterPlugin` adds comparison operators without writing a `FilterPlugin` by hand. Each pair maps an
exposed name to a SQL comparison, for the scalars given:

```rust
options.filter.plugins.push(Arc::new(CompareFilterPlugin::new(
    "different-from",
    &[Scalar::String, Scalar::Int],
    &[("differentFrom", Op::NotEqual)],
)));
```

For operators that need more than a comparison, implement `FilterPlugin` with `operators` (scalar types) or
`kind_operators` (arrays, ranges, `tsvector` and the other non-scalar kinds).

### Adding SQL operators

`SqlFilterPlugin` adds operators written as SQL templates, for conditions no comparison covers. `{column}` is the
filtered column and `{value}` the operator's value, which is always sent as a bound parameter, never spliced into the
SQL. Each placeholder may appear more than once:

```rust
options.filter.plugins.push(Arc::new(
    SqlFilterPlugin::new("regex", &[Scalar::String])
        .text_operator("matchesRegex", "{column} ~ {value}"),
));
options.filter.plugins.push(Arc::new(
    SqlFilterPlugin::new("divisible-by", &[Scalar::Int, Scalar::BigInt])
        .operator("divisibleBy", "{column} % NULLIF({value}, 0) = 0"),
));
```

```graphql
{ allUsers(filter: { username: { matchesRegex: "^a" } }) { nodes { username } } }
```

`operator` takes a value of the column's type, cast to the column's SQL type. `text_operator` takes a `String`,
sent as `text` whatever the column's type. The template itself is trusted SQL: write it in code, never from
user input. A template that cannot use an index, such as a regular expression, scans the rows the other
conditions keep.

### Adding `orderBy` values

`CustomOrderBy` adds values to a table's `<Type>OrderBy` enum without implementing `OrderByPlugin` by hand.
Tables are named `table` or `schema.table`, and columns by their SQL names. `value` adds one value with its
own keys and directions, and `columns` adds an `_ASC` and a `_DESC` value:

```rust
use rustgraphile_schema::sql::OrderKey;

options.order_by.push(Arc::new(
    CustomOrderBy::new("custom-sorts")
        .value("users", "NEWEST_FIRST", [OrderKey::desc("created_at"), OrderKey::asc("username")])
        .columns("posts", "STATUS_THEN_TITLE", &["status", "title"]),
));
```

```graphql
{ allPosts(orderBy: [STATUS_THEN_TITLE_DESC]) { nodes { headline } } }
```

The primary key is appended as a tie-breaker, as for the generated values. Custom values skip the index
check, so they can sort by any column; sorting by an unindexed column scans the table. A value whose name the
enum already has, that is not a valid enum value, that has no keys, or that names a column the table does
not have fails the schema build with the plugin's name.

For values computed from the model, such as one per column, implement `OrderByPlugin`: its `order_values`
returns the `OrderValue`s for each table, and runs after the generated values and earlier plugins.

### `aggregates`

Follows `@graphile/pg-aggregates` (v5). Adds an `aggregates` field to every table connection, root,
relation and many-to-many. The field is only added when `aggregates` is listed:

```graphql
{ allPosts(first: 10, filter: { authorId: { equalTo: 1 } }) {
    nodes { headline }
    aggregates { distinctCount { rowId } sum { rowId } average { rowId } min { rowId } max { rowId } }
} }
```

The aggregates cover every row the connection's filter and archive rules keep, so `first` and
`offset` do not change them. A nested connection aggregates the rows of its parent. There is no
`count`: use the connection's `totalCount`, or `distinctCount`.

`<Type>Aggregates` has `keys` (null outside `groupedAggregates`) and one `<Type><Function>Aggregates`
object per function, with one field per column it applies to and per computed column (a function of the
row that returns a scalar; its other arguments are the field's, as in `sum { scaled(factor: 3) }`). The result
types are the plugin's:

- `distinctCount`: every scalar and enum column except `json`. Returns `BigInt`.
- `sum`: numeric columns. `BigInt` for integers, `BigFloat` for `numeric`, `Float` for floats. A sum
  over no rows is `0`, so the field is non-null.
- `min` and `max`: numeric columns, typed as the column (`Int`, `BigInt`, `BigFloat`, `Float`).
- `average`, `stddevSample`, `stddevPopulation`, `varianceSample` and `variancePopulation`: numeric
  columns. `BigFloat` for integers and `numeric`, `Float` for floats.

`BigInt` and `BigFloat` are strings in responses (`"sum": { "rowId": "3" }`, `"average": "2.0000000000000000"`).

#### Grouped aggregates

`groupedAggregates(groupBy: [...], having: {...})` returns one `<Type>Aggregates` per group of rows that
share the `groupBy` values. `keys` holds the group's values, as strings:

```graphql
{ allPosts {
    groupedAggregates(groupBy: [AUTHOR_ID], having: { sum: { rowId: { greaterThan: 1 } } }) {
      keys distinctCount { rowId } sum { rowId }
    }
} }
```

`<Type>GroupBy` has each column the table can be ordered by (an indexed one, unless indexes are ignored or
`@behavior` says otherwise) that is not unique on its own, by its constant-cased name such as `AUTHOR_ID`. A timestamp column also
takes `…_TRUNCATED_TO_HOUR` and `…_TRUNCATED_TO_DAY`, which group by the start of the UTC hour or day.
A table with no such column has no `groupedAggregates`.

`having: <Type>HavingInput` keeps the groups whose aggregates meet its conditions. It has `AND`, `OR` and one
`<Type>Having<Function>Input` per function, with one comparison per column (`HavingIntFilter`,
`HavingBigintFilter`, `HavingFloatFilter`, `HavingDatetimeFilter` and the like):
`having: { average: { points: { greaterThan: 200 } } }`. Groups are returned in key order.

A computed column that takes arguments besides its row, and returns a scalar the function applies to, adds a
field to the function's input, typed `<Type>Having<Fn><SqlFunction>Input` (`ItemHavingSumItemScaledInput` for
`item_scaled`): `args` holds the extra arguments
(required when one of them has no default) and `filter` the comparison, such as
`having: { sum: { scaled: { args: { factor: 2 }, filter: { greaterThan: 30 } } } }`. Leaving `args` out calls
the function with the row alone. As in the plugin, computed columns that take only the row have no `having`
field, and text ones have none either.

#### Ordering by aggregates

`orderBy` gains the aggregates of each to-many relation, named after the relation's field:
`<RELATION>_COUNT_ASC/DESC`, and `<RELATION>_<FUNCTION>_<COLUMN>_ASC/DESC` for every function over a
column it applies to, such as `POSTS_BY_AUTHOR_ID_SUM_ROW_ID_DESC` (`AUTHORED_POSTS_SUM_ROW_ID_DESC` under
`simplify-inflection`).

#### Filtering by aggregates

With `filter`, a to-many relation filter gains `aggregates: <Target>AggregatesFilter`. It keeps the rows whose
related rows, narrowed by its own `filter`, have aggregates that meet its conditions:

```graphql
{ allUsers(filter: { postsByAuthorId: { aggregates: {
    filter: { rowId: { greaterThan: 1 } }
    sum: { rowId: { greaterThan: "2" } }
} } }) { nodes { username } } }
```

Each function's `<Target><Function>AggregateFilter` has one field per filterable column (indexed, or with
`@behavior +filterBy`) and computed column, typed with the filter for the aggregate's result type:
`sum` and `distinctCount` of an `Int` column take `BigIntFilter`, `min` and `max` take `IntFilter`, and the
averages, deviations and variances take `BigFloatFilter`. `null` and `{}` are ignored, as in the plugin.

#### Behaviors

As in `@graphile/pg-aggregates`, `@behavior` turns parts of the aggregates off (or on). `<fn>` is a function
name, such as `sum` or `distinctCount`, and an entry turns off every behavior its scope ends
([matching rules](smart-tags.md#behaviour)): `-aggregates` turns off `resource:aggregates` and every
`<fn>:resource:aggregates`.

| on | behavior | controls |
|---|---|---|
| table | `resource:aggregates` | the `aggregates` and `groupedAggregates` fields of its connections |
| table | `<fn>:resource:aggregates` | the `<fn>` field of `<Type>Aggregates` |
| table | `resource:groupedAggregates` | `groupedAggregates` (also needs `order`) |
| table | `resource:groupedAggregates:having` | the `having` argument (also needs `order`) |
| table | `<fn>:resource:groupedAggregates:having` | the `<fn>` field of `<Type>HavingInput` |
| table | `resource:aggregates:filterBy` | `aggregates` in to-many relation filters reaching the table |
| table | `<fn>:resource:aggregates:filterBy` | the `<fn>` field of `<Type>AggregatesFilter` |
| table | `resource:relatedAggregates:orderBy` | the aggregate `orderBy` values of the table |
| column | `<fn>:attribute:aggregate` | the column in `<Type><Fn>Aggregates` |
| column | `orderBy`, `attribute:groupBy` | the column in `<Type>GroupBy` (`orderBy` defaults to indexed) |
| column | `attribute:havingBy` | the column in `<Type>Having<Fn>Input` |
| column | `<fn>:attribute:aggregate:filterBy` | the column in `<Type><Fn>AggregateFilter` (defaults to indexed) |
| column | `<fn>:attribute:aggregate:orderBy` | the column's `<RELATION>_<FN>_<COLUMN>` sorts (defaults to indexed) |
| computed column | `<fn>:resource:aggregate` | the computed column in `<Type><Fn>Aggregates` |
| computed column | `resource:havingBy` | the computed column in `<Type>Having<Fn>Input` |
| foreign key | `manyRelation:aggregates:orderBy` | the relation's aggregate sorts, `_COUNT` included |
| foreign key | `<fn>:manyRelation:aggregates:orderBy` | the relation's `<FN>` sorts |

A foreign key's behaviors come from the referencing table's tags, then the constraint's `@behavior` and
`@backwardBehavior`, so `@aggregates off` or `-aggregates:orderBy` on `posts` also drops `POSTS_BY_…` from
`UserOrderBy`. PostGraphile v4's `@aggregates on|off` table tag adds `±aggregates ±aggregates:filterBy
±aggregates:orderBy ±aggregate ±aggregate:filterBy ±aggregate:orderBy`.

```sql
COMMENT ON TABLE posts IS E'@behavior -min:resource:aggregates -having';
COMMENT ON COLUMN posts.title IS E'@behavior +orderBy';               -- groupable without an index
COMMENT ON CONSTRAINT posts_author_id_fkey ON posts IS
  E'@backwardBehavior -sum:manyRelation:aggregates:orderBy';
```

### `order-by-related`

Adds `orderBy` values that sort by a row reached through a relation, following the naming of
`@graphile-contrib/pg-order-by-related`. The prefix is the relation's default field name in
`CONSTANT_CASE`, `<TABLE>_BY_<KEY>`, where `TABLE` is the related table (singular for to-one relations) and
`KEY` the foreign key column(s) that link the tables, with `__` before the sort. Plugins that rename
relations, such as `simplify-inflection`, do not change the prefix, as in PostGraphile:

- **To-one** (`Forward` and `BackwardOne`): `<TABLE>_BY_<KEY>__<COLUMN>_ASC/DESC`, sorting by a column of
  the related row. Example: `USER_BY_AUTHOR_ID__ROW_ID_DESC` on `allPosts`.
- **To-many** (`BackwardMany`): `<TABLE>_BY_<KEY>__COUNT_ASC/DESC`, sorting by the number of related rows.
  Example: `POSTS_BY_AUTHOR_ID__COUNT_DESC` on `allUsers`.
- With `--order-by-related-column-aggregates`, to-many relations also get `<TABLE>_BY_<KEY>__MIN_<COLUMN>`
  and `__MAX_<COLUMN>` (ASC/DESC), sorting by the smallest or largest value of a column over the related rows.
  Example: `POSTS_BY_AUTHOR_ID__MAX_ROW_ID_ASC`.

```graphql
{ allPosts(orderBy: [USER_BY_AUTHOR_ID__ROW_ID_DESC]) { nodes { authorId } } }
```

With `--order-by-related-depth N` (N above 1), a sort can follow a path of relations. The names of the hops
join with `_THEN_`, and the sort reads the rows the path reaches. For example, with depth 2 `allUsers` gets
`POSTS_BY_AUTHOR_ID_THEN_POST_TAGS_BY_POST_ID__COUNT_DESC`, which sorts users by the number of post tags on their
posts. A column sort needs every hop to be to-one, and a count or aggregate needs at least one to-many hop. A path
never returns to a table it already passed. Each level adds sort values, so keep the depth small.

Each value is a correlated subquery in the same statement as the page, so nothing is added to the row
count. Ties fall back to the primary key, as with other sort keys. Through (join-table) relations are not
included. The values are only added when `order-by-related` is listed.

### `omit-archived`

A table is archivable when it has one of these column pairs:

- `is_archived` or `is_deleted`, a boolean that is true for archived rows
- `archived_at` or `deleted_at`, a timestamp that is set for archived rows

Root connections hide archived rows unless the caller passes `includeArchived`:

```graphql
{ allArticles(includeArchived: EXCLUSIVELY) { nodes { rowId } } }
```

Nested and computed connections show every row their parent reaches. This is a known difference
from PostGraphile's plugin (see [deviations](deviations.md)).

### `postgis`

Follows `@graphile/postgis`, the PostGraphile v4 plugin, for the columns it types. A `geometry` or `geography` column
takes its type from its type modifier:

- `geometry(Point, 4326)` is `GeometryPoint`, and `geography(PointZ, 4326)` is `GeographyPointZ`. The name is the
  PostGIS type and the GeoJSON subtype, with `Z` and `M` for the dimensions.
- A column without a subtype, such as `geometry`, is typed by the `GeometryInterface`. Its value resolves to the object
  type of its GeoJSON `type`.
- Every type has `geojson` (the `GeoJSON` scalar) and `srid`. A point has `x` and `y`, and `z` with a Z dimension. A
  `geography` point has `longitude`, `latitude` and `height` instead. A line string has `points`, a polygon has
  `exterior` and `interiors`, multi types have `points`, `lineStrings` or `polygons`, and a collection has `geometries`.

```graphql
{ allPlaces { nodes { name location { srid x y } route { geojson ... on GeometryLineString { points { x y } } } } } }
```

Writes take GeoJSON, which is WGS 84, and a geometry is transformed into the SRID of its column:

```graphql
mutation { createPlace(input: { place: { name: "Cafe", location: { type: "Point", coordinates: [8.5, 47.5] } } }) {
  place { location { srid } }
} }
```

PostGIS functions are qualified with the schema the column's type is written with (`gis.ST_AsGeoJSON` for `gis.geometry`),
so PostGIS can live in any schema. Spatial columns are not orderable, and PostGIS functions are not exposed as fields.
The fixture in `fixtures/postgis.sql` has a worked example.

#### Spatial filters

With `filter`, a `geometry` column gets a `GeometryFilter` and a `geography` column a `GeographyFilter`. They follow
`postgraphile-plugin-connection-filter-postgis`, and each takes a GeoJSON value that is read in the column's SRID:

```graphql
{ allPlaces(filter: { location: { intersects: { type: "Polygon", coordinates: [[[0, 0], [10, 0], [10, 50], [0, 50], [0, 0]]] } } }) {
    nodes { name }
} }
```

- `ST_*` relations: `intersects` and `coveredBy` (both types), `intersects3D`, `contains`, `containsProperly`, `covers`,
  `crosses`, `disjoint`, `equals`, `orderingEquals`, `overlaps`, `touches` and `within` (geometry only).
- Operators: `exactlyEquals` (`=`) and `bboxIntersects2D` (`&&`) on both types. On geometry only, `bboxIntersectsND`
  (`&&&`), `bboxOverlapsOrLeftOf` (`&<`), `bboxOverlapsOrBelow` (`&<|`), `bboxOverlapsOrRightOf` (`&>`), `bboxOverlapsOrAbove`
  (`|&>`), `bboxLeftOf` (`<<`), `bboxBelow` (`<<|`), `bboxRightOf` (`>>`), `bboxAbove` (`|>>`), `bboxContains` (`~`) and
  `bboxEquals` (`~=`).
- `isNull` as for any column.

As with every filter, a column is filterable only when it is indexed under the default index policy, so give spatial
columns a GiST index (`CREATE INDEX ... USING gist (location)`).

### Many-to-many

`many-to-many` follows `@graphile-contrib/pg-many-to-many`. Every ordered pair of distinct foreign keys on a
join table links the table the first key references (the owner) to the table the second references (the
target). A pair is skipped when either key's columns form a unique key of the join table, when the target is
not selectable, when either table has `@behavior -manyToMany`, or, under `--index-policy strict`, when the
owner's key is not indexed.

The field is named `<targets>By<JoinType><OwnerColumns>And<TargetColumns>`, for example
`tagsByPostTagPostIdAndTagId` on `Post`, and returns a `<Owner><Field>ManyToManyConnection` with `nodes`,
`edges`, `pageInfo` and `totalCount`. Each target row appears once. The edge carries more than `cursor` and
`node`:

- When the owner and target columns form a unique key, the join row is unique, and its other columns are
  edge fields (`grade` on an enrollment edge).
- Otherwise the edge has a connection of the join rows that link the pair, such as
  `unionLogEntriesByPersonId`, with the usual connection arguments.

The plugin's smart tags for renaming (`@manyToManyFieldName`, `@manyToManySimpleFieldName`) are not
supported.

## Writing a plugin

Custom plugins are written in Rust, as described here, or in TypeScript for a server that runs in Node.js or
Bun: see [TypeScript plugins](typescript-plugins.md). The CLI loads only the built-in names, so a Rust plugin needs a
small binary or a library that calls the builder itself.

Built-in plugins live in `rustgraphile-plugins`: `simplify-inflection`, `omit-archived`, and the
`filter`, `aggregates`, `order-by-related` and `uploads` switches. The `upload-storage` plugin
(`ObjectStoreUploads`, `UploadStorage`) is there too, and the CLI installs it from `--upload-url`. `many-to-many` stays in
`rustgraphile-model`, because the model builds join-table relations. The filter operators stay in
`rustgraphile-schema`, because the default filter configuration needs them.

### A model plugin

Implement `ModelPlugin` from `rustgraphile-model`. Every method has a default, so override only what
the plugin needs:

```rust
use std::sync::Arc;
use rustgraphile_introspect::Resource;
use rustgraphile_model::{Behavior, IndexPolicy, ModelPlugin, V5Inflector, build_with_plugins};

#[derive(Debug)]
struct HideTemporaryTables;

impl ModelPlugin for HideTemporaryTables {
    fn name(&self) -> &'static str {
        "hide-temporary-tables"
    }

    fn resource_behavior(&self, resource: &Resource, behavior: &mut Behavior) {
        if resource.name.starts_with("tmp_") {
            behavior.select = false;
        }
    }
}

let plugins: Vec<Arc<dyn ModelPlugin>> = vec![Arc::new(HideTemporaryTables)];
let model = build_with_plugins(&intro, &V5Inflector, IndexPolicy::Strict, &plugins)?;
```

`intro` is the introspection snapshot, as the server builds it. The hooks run in this order:

| hook | when | use it for |
|---|---|---|
| `on_introspected` | after introspection, before the model is built | editing the introspection snapshot |
| `field_name` | for every column | renaming a field. `default` is the name the inflector chose |
| `all_rows_field_name` | for every table | renaming the root connection, such as `allUsers` |
| `unique_key_names` | for every unique key | renaming its lookup field, mutations and input types |
| `node_mutation_names` | for every table | renaming the node-ID mutations, their input types and the patch field |
| `relation_field_name` | for every foreign-key relation, both directions | renaming the relation field |
| `node_lookup_field` | for every type with node IDs | renaming the root field that fetches a row by node ID |
| `resource_behavior` | for every table | turning operations on or off for a table |
| `attribute_behavior` | for every column | turning operations on or off for a column |
| `archive_column` | for every table | naming the column that marks archived rows |

### A schema plugin

Implement `Plugin` from `rustgraphile-schema`. It can add root query fields, or fields to an object
type. The sketch below leaves out the imports for `Model`, `Field`, `FieldFuture`, `FieldValue` and
`TypeRef`:

```rust
use rustgraphile_schema::{Plugin, SchemaOptions, build_schema};

#[derive(Debug)]
struct ServerTime;

impl Plugin for ServerTime {
    fn name(&self) -> &'static str { "server-time" }
    fn query_fields(&self, _model: &Model) -> Vec<Field> {
        vec![Field::new("serverTime", TypeRef::named(TypeRef::STRING), |_| {
            FieldFuture::new(async { Ok(Some(FieldValue::value("now"))) })
        })]
    }
}

let options = SchemaOptions { plugins: vec![Arc::new(ServerTime)], ..SchemaOptions::default() };
let schema = build_schema(model, &options)?;
```

`object_fields` adds fields to one object type. It returns `(name, field)` pairs, so the schema can
check the name against the fields the type already has. Name the columns a field's resolver reads in
`required_columns`, and read them with `rustgraphile_schema::required_row`:

```rust
fn required_columns(&self, _model: &Model, _resource: &ModelResource, _field: &str) -> Vec<String> {
    vec!["username".into()]
}
```

`rustgraphile_schema::field_from_sdl` declares a field in SDL, with its arguments, and takes its resolver.
`rustgraphile_schema::query_json` runs a `SELECT` with the role and claims of the request.

`mutation_fields` adds root `Mutation` fields. Their resolvers write with `rustgraphile_schema::execute_json`, in the
transaction of the request, which is rolled back when a field fails.

`types` registers new GraphQL types, such as an object that a plugin's fields return. To declare them in
SDL, use `rustgraphile_schema::types_from_sdl`. It returns the type definitions as dynamic types, and object
fields read from the parent object. Fields that take arguments need a Rust resolver, and the helper rejects them:

```rust
fn types(&self, _model: &Model) -> Vec<Type> {
    types_from_sdl("type Heartbeat { sequence: Int! atMillis: Int! }").expect("valid SDL")
}
```

To return rows of a table from a plugin's field, give the field the table's type and resolve it with
`rustgraphile_schema::GeneratedRows`, which takes primary keys and reads what the request selects.
`types_from_sdl_with_rows` lets the fields of your own types do the same.

`subscription_fields` adds fields to the `Subscription` root. The root exists only when
`SchemaOptions::subscriptions` is set and some plugin adds a field, so these fields are ignored otherwise.
`rustgraphile_schema::subscription_field_from_sdl` declares one in SDL.

### Rules

- A plugin's `name` must be unique. A duplicate fails the build and names the plugin.
- A plugin field that reuses an existing field name of its type fails the build, and the error names
  the plugin.
- A generated name that collides, such as two tables that inflect to the same type name, fails in
  the model.
- Plugins run in the order given. Later plugins see the changes of earlier ones.

Resolver wrapping is not supported yet, because the dynamic resolvers in async-graphql cannot be
wrapped generically.

## Writing your own plugin

A plugin is a Rust type in your own crate. Depend on the library crates and implement one of four traits:

- `rustgraphile_model::ModelPlugin` changes the model before the schema is built: rename fields, change
  a table's behavior, or name the archive column.
- `rustgraphile_schema::Plugin` adds root `Query` and `Mutation` fields, object fields, new types, and `Subscription`
  fields (`query_fields`, `mutation_fields`, `object_fields`, `types`, `subscription_fields`), or sets schema options
  before generation (`configure`).
- `rustgraphile_schema::filter::FilterPlugin` adds operators to the filter inputs. Push it onto
  `FilterConfig::plugins`, or use the `CompareFilterPlugin` and `SqlFilterPlugin` helpers.
- `rustgraphile_schema::OrderByPlugin` adds `orderBy` values. Push it onto `SchemaOptions::order_by`, or use
  the `CustomOrderBy` helper.

The plugin crates are re-exported (`rustgraphile_schema::async_graphql`, `rustgraphile_schema::model`,
`rustgraphile_schema::sql`, `rustgraphile_model::introspect`), so you can use the same versions. A complete
example is in `examples/custom-plugin`. It depends only on the public API and is tested against the fixture
database:

| example | kind | shows |
|---|---|---|
| `HideTable` | model | turning a table off |
| `ListInflection` | model | a naming scheme: `userList`, `Post.author`, `User.postsAsAuthor`, `userByNodeId` |
| `ServerVersion` | schema | a root field |
| `Heartbeat` | schema | a new type and a subscription |
| `RowChanges` | schema | streaming one table's row changes as `rowChanged(table:)`, only for rows the subscriber's role can see |
| `ImageUploads`, `ImageStore` | schema, upload store | an upload store that accepts images only, checked by their bytes, and writes them to a directory under a content hash |
| `DifferentFrom` | filter | an operator, written by hand |
| `regex_filter`, `divisible_by_filter` | filter | SQL-template operators with `SqlFilterPlugin` |
| `custom_sorts` | order by | sorts declared with `CustomOrderBy` |
| `UnindexedColumnsOrder` | order by | an `OrderByPlugin` that sorts by every unindexed column |

```rust
let mut options = SchemaOptions::default();
options.apply(Arc::new(ServerVersion("1.0.0")));          // a root field
options.filter.plugins.push(Arc::new(DifferentFrom));      // a filter operator
options.filter.plugins.push(Arc::new(regex_filter()));     // a SQL-template filter operator
options.order_by.push(Arc::new(custom_sorts()));           // custom orderBy values
options.apply(Arc::new(ImageUploads(Arc::new(ImageStore {  // a custom upload store
    dir: "/var/uploads/images".into(),
    max_bytes: 5 * 1024 * 1024,
}))));
let model_plugins: Vec<Arc<dyn ModelPlugin>> = vec![Arc::new(ListInflection)];
let model = build_with_plugins(&intro, &V5Inflector, IndexPolicy::Strict, &model_plugins)?;
let schema = build_schema(Arc::new(model), &options)?;
```

A custom upload store implements `UploadStore`: `store` receives the file's name, client content type and
bytes, and returns the key the `@upload` column keeps, or an error message for the client. A schema plugin
installs it in `configure` by setting `SchemaOptions::upload_store`, as `ImageUploads` does. See
[file uploads](uploads.md).

A custom naming scheme is a `ModelPlugin` that overrides the hooks in the table above, such as
`all_rows_field_name` and `relation_field_name`; each hook receives the inflector's choice as `default`. To
rename everything, implement `rustgraphile_model::Inflector` instead and pass it to `build_with_plugins` in
place of `V5Inflector`.

Plugin names are not registered with the CLI. Library users build the schema themselves, as above.
