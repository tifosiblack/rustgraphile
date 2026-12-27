# TypeScript plugins

The `rustgraphile` npm package runs the server inside Node.js or Bun, with plugins written in TypeScript. Rust still
serves the requests: TypeScript runs only while the schema is built, and for the fields whose resolver you write.

The `rustgraphile` binary and the container image do not load TypeScript plugins.

## Quick start

```sh
npm install rustgraphile
```

```ts
// server.ts
import { createServer, defaultPlugins, defineField, definePlugin } from "rustgraphile";

const shop = definePlugin({
  name: "shop",

  // Runs while the schema is built.
  tableBehavior: ({ table }) => (table.name.startsWith("tmp_") ? { select: false } : undefined),

  // Runs with each request that selects the field.
  queryFields: {
    greeting: defineField({
      type: "String!",
      args: { name: 'String = "you"' },
      resolve: (_row, { name }) => `Hello ${name}`,
    }),
  },
});

const server = await createServer({
  databaseUrl: process.env.DATABASE_URL,
  defaultRole: "app_anonymous",
  plugins: [...defaultPlugins, shop],
});
console.log(server.url);

process.once("SIGINT", () => server.close());
```

Run it with `node server.ts` (Node.js 22.18 or newer runs TypeScript files) or `bun server.ts`. Neither checks types, so
run `tsc --noEmit` as well, in your editor or in CI.

`createServer` takes the options of the binary in camel case (`--jwt-secret` is `jwtSecret`), with the same defaults and
environment variables. See the [configuration reference](configuration.md). `printSchema` takes the same options and
returns the schema in SDL.

`plugins` mixes built-in plugins, by name, with yours, and applies them in order. The list replaces the default one, so
keep `...defaultPlugins` unless you want to turn `filter` and `many-to-many` off.

## Changing the schema

These hooks run while the schema is built, and again after each change with `watch: true`. They must be synchronous. A
hook that returns nothing keeps the default.

| hook | returns |
|---|---|
| `fieldName` | the name of a column's field |
| `allRowsFieldName` | the name of a table's root connection, such as `allUsers` |
| `relationFieldName` | the name of a foreign-key relation's field, in either direction |
| `nodeLookupFieldName` | the name of the root field that fetches a row by node ID |
| `tableBehavior` | what a table exposes: any of `select`, `insert`, `update`, `delete`, `filterBy` and `manyToMany` |
| `columnBehavior` | the same for a column |

Each hook receives one object. The naming hooks get the name chosen so far as `default`, and the behavior hooks get the
current `behavior`. `table` and `column` describe the SQL side, with comments and [smart tags](smart-tags.md):

```ts
const names = definePlugin({
  name: "names",
  fieldName: ({ column, default: name }) => (column.type === "boolean" ? `is_${name}` : name),
  columnBehavior: ({ column }) => (column.tags.internal ? { select: false } : undefined),
});
```

## Adding fields

`queryFields` adds fields to `Query`, and `objectFields` adds fields to the type of a table, named by its SQL name
(`users` or `app.users`):

```ts
const profiles = definePlugin({
  name: "profiles",
  typeDefs: `
    type PostStats { total: Int! published: Int! }
  `,
  objectFields: {
    users: {
      avatarUrl: defineField({
        type: "String!",
        args: { size: "Int = 80" },
        requires: ["email"],
        resolve: (row, { size }) => `https://avatars.example/${encodeURIComponent(row.email)}?s=${size}`,
      }),
      postStats: defineField({
        type: "PostStats!",
        requires: ["id"],
        async resolve(row, _args, { query }) {
          const [stats] = await query(
            "select count(*) as total, count(*) filter (where status = 'PUBLISHED') as published from posts where author_id = $1",
            [row.id],
          );
          return stats;
        },
      }),
    },
  },
});
```

- `type` and `args` are written in SDL. `defineField` derives the TypeScript types of the arguments and of the result
  from them.
- `requires` lists the columns the resolver reads. They come with the row, in the same statement, and are the only ones in
  `row`. Values have the form they have in responses, so a `bigint` is a string.
- `typeDefs` declares types for your fields. Their fields read the object that the resolver returns.
- A field cannot return a generated type, such as `User`.

`mutationFields` and `subscriptionFields` add fields to the other two root types. See [Mutations](#mutations) and
[Subscriptions](#subscriptions).

A field on a table's type is resolved once per row. A resolver that runs SQL therefore runs one statement per row; prefer
a [computed column](smart-tags.md) in SQL for long lists.

### The request

The third argument of a resolver has:

- `query(sql, params)`, which runs a `SELECT` with the connection, role and claims of the request. Row-level security
  applies as it does to generated fields. Only [mutations](#mutations) can write. A failed statement leaves the request
  usable.
- `role`, `claims` and `ip`: the PostgreSQL role, the verified claims of the token, and the client's address.

`$1`, `$2` and so on stand for the parameters. Arrays are sent as PostgreSQL arrays and objects as JSON. Rows come back as
`to_json` writes them: dates are strings, and a `bigint` above 2^53 loses precision unless you cast it to `text`.

Await every query before the resolver returns: the connection goes back to the request then, and a later `query` fails.

### Errors

The message of an error that a resolver throws is sent to the client, with its `extensions` if it has any. Catch the
errors whose message should stay private. A failed `query` throws a `DatabaseError` with the SQLSTATE in `code`.

## Mutations

`mutationFields` adds fields to `Mutation`. They are declared like the others, and their `query` can write:

```ts
const tags = definePlugin({
  name: "tags",
  typeDefs: `
    input AddTagInput { name: String! }
    type AddTagPayload { id: Int! name: String! }
  `,
  mutationFields: {
    addTag: defineField({
      type: "AddTagPayload!",
      args: { input: "AddTagInput!" },
      async resolve(_row, { input }, { query }) {
        const [tag] = await query("insert into tags (name) values ($1) returning id, name", [input.name]);
        return tag;
      },
    }),
  },
});
```

- `query` returns the rows of the `RETURNING` clause, or an empty array without one. Row-level security and the
  privileges of the role apply.
- The request is one transaction. When a resolver throws, or any other field of the mutation fails, everything the request
  wrote is rolled back. A failed statement whose error you catch undoes only itself.
- What a resolver does outside the database, such as sending an email, is not rolled back, and happens before the commit.
- A statement cannot start with a `WITH` that itself contains an `INSERT`, `UPDATE` or `DELETE`. Run the statements one
  after the other instead.
- Mutations go over HTTP. One sent over the WebSocket has no transaction, so its writes are refused.

## Subscriptions

`subscriptionFields` adds fields to `Subscription`, served over WebSocket at `/graphql/ws`. They need the option
`subscriptions: true`, which also installs a trigger on every exposed table with a primary key, to report its changes. In place of
`resolve`, a field has `subscribe`, which returns the items to send. An async generator is the simplest:

```ts
import { createServer, defaultPlugins, definePlugin, defineSubscription } from "rustgraphile";

const live = definePlugin({
  name: "live",
  typeDefs: "type PostEvent { operation: String! title: String! }",
  subscriptionFields: {
    postChanged: defineSubscription({
      type: "PostEvent!",
      async *subscribe(_args, { rowChanges, query }) {
        for await (const { operation, primaryKey } of rowChanges("posts")) {
          const [post] = await query<{ title: string }>("select title from posts where id = $1", [primaryKey.id]);
          if (post) yield { operation, title: post.title };
        }
      },
    }),
  },
});

await createServer({ subscriptions: true, plugins: [...defaultPlugins, live] });
```

The context has `query`, which cannot write, `role`, `claims` and `ip`, and also:

- `rowChanges(table)`, which follows the inserts and updates of a table. It gives only rows that the subscriber's role can
  see, and therefore never reports a delete.
- `signal`, an `AbortSignal` that is aborted when the subscription ends. Use it to stop a timer or another source.

When the client unsubscribes or leaves, or the server closes, the generator's `finally` blocks run. An error that
`subscribe` throws is sent to the client and ends the subscription.

## Filters and sorting

`filterOperators` adds operators to the [filter](plugins.md) inputs, and `orderBy` adds values to the `orderBy` of a table:

```ts
const lists = definePlugin({
  name: "lists",
  filterOperators: {
    matchesRegex: { types: ["String"], sql: "{column} ~ {value}", value: "text" },
    divisibleBy: { types: ["Int", "BigInt"], sql: "{column} % nullif({value}, 0) = 0" },
  },
  orderBy: {
    users: { NEWEST_FIRST: [{ column: "created_at", descending: true }, "id"] },
  },
});
```

They are used as `allUsers(filter: { username: { matchesRegex: "^a" } }, orderBy: NEWEST_FIRST)`, and PostgreSQL does the
work: no TypeScript runs with the request.

- `types` lists the GraphQL scalars whose columns get the operator.
- In `sql`, `{column}` stands for the column and `{value}` for the client's value, which is sent as a parameter. The rest is
  trusted SQL, so never build it from user input.
- `value: "text"` makes the operator take a `String`. By default it takes a value of the column's type.
- The keys of an `orderBy` value are SQL column names, ascending unless `descending` is set.

## Limits

- TypeScript runs on the main thread, so a resolver that computes for long delays the others, and the schema builds.
- A resolver that never ends holds its database connection. Set `requestTimeoutMs` to bound it.
- Graphile and PostGraphile plugins do not run, since they rely on Graphile's internals.
- Prebuilt modules exist for Linux x64 (glibc and musl), Linux arm64 (glibc), macOS and Windows x64. On another platform,
  build `rustgraphile-node` and set `RUSTGRAPHILE_NATIVE` to the path of the library, renamed to end in `.node`.
