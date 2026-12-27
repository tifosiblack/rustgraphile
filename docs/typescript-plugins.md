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

A field on a table's type is resolved once per row. A resolver that runs SQL therefore runs one statement per row; prefer
a [computed column](smart-tags.md) in SQL for long lists.

### The request

The third argument of a resolver has:

- `query(sql, params)`, which runs a `SELECT` with the connection, role and claims of the request. Row-level security
  applies as it does to generated fields. The statement cannot write, and a failed one leaves the request usable.
- `role`, `claims` and `ip`: the PostgreSQL role, the verified claims of the token, and the client's address.

`$1`, `$2` and so on stand for the parameters. Arrays are sent as PostgreSQL arrays and objects as JSON. Rows come back as
`to_json` writes them: dates are strings, and a `bigint` above 2^53 loses precision unless you cast it to `text`.

Await every query before the resolver returns: the connection goes back to the request then, and a later `query` fails.

### Errors

The message of an error that a resolver throws is sent to the client, with its `extensions` if it has any. Catch the
errors whose message should stay private. A failed `query` throws a `DatabaseError` with the SQLSTATE in `code`.

## Limits

- TypeScript runs on the main thread, so a resolver that computes for long delays the others, and the schema builds.
- A resolver that never ends holds its database connection. Set `requestTimeoutMs` to bound it.
- Mutations, subscriptions, filter operators and `orderBy` values cannot be added from TypeScript yet. Write them
  [in Rust](plugins.md#writing-a-plugin).
- Graphile and PostGraphile plugins do not run, since they rely on Graphile's internals.
- Prebuilt modules exist for Linux x64 (glibc and musl), Linux arm64 (glibc), macOS and Windows x64. On another platform,
  build `rustgraphile-node` and set `RUSTGRAPHILE_NATIVE` to the path of the library, renamed to end in `.node`.
