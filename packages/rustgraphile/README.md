# rustgraphile

Le serveur GraphQL [Rustgraphile](https://github.com/tifosiblack/rustgraphile) pour Node.js et Bun : le binaire, sans
configuration, et une API avec des plugins en TypeScript.

## Le binaire

```bash
npx rustgraphile --help
# ou avec Bun
bunx rustgraphile --help
```

## L'API

```ts
import { createServer, defaultPlugins, defineField, definePlugin } from "rustgraphile";

const plugin = definePlugin({
  name: "hello",
  queryFields: {
    hello: defineField({ type: "String!", resolve: () => "world" }),
  },
});

const server = await createServer({
  databaseUrl: process.env.DATABASE_URL,
  plugins: [...defaultPlugins, plugin],
});
console.log(server.url);
```

Les types TypeScript sont inclus. Voir la
[documentation des plugins TypeScript](https://github.com/tifosiblack/rustgraphile/blob/main/docs/typescript-plugins.md).
