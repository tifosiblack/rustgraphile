// Prints the GraphQL schema PostGraphile v5 generates for the given database.
// Usage: node dump-postgraphile.mjs <database-url> [schema ...] > postgraphile.graphql
//
// `RG_PLUGINS` names the Rustgraphile plugins to match, comma-separated (default
// `filter,many-to-many`, Rustgraphile's default). Each adds its community plugin's preset.

import { printSchema } from "graphql";
import { makeSchema } from "postgraphile";
import { makePgService } from "postgraphile/adaptors/pg";
import { pluginsFromEnv, presetFor } from "./presets.mjs";

const [databaseUrl, ...schemas] = process.argv.slice(2);
if (!databaseUrl) {
  console.error("usage: node dump-postgraphile.mjs <database-url> [schema ...]");
  process.exit(2);
}

const preset = {
  extends: [presetFor(pluginsFromEnv())],
  pgServices: [
    makePgService({
      connectionString: databaseUrl,
      schemas: schemas.length ? schemas : ["public"],
    }),
  ],
};
const { schema } = await makeSchema(preset);
// Exit once the schema is flushed: a pipe takes the write asynchronously, and exiting at once cuts it.
process.stdout.write(printSchema(schema), () => process.exit(0));
