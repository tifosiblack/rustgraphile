// Prints a printed GraphQL schema with types, fields and arguments in lexicographic order, so two
// schemas can be compared with a plain diff.
// Usage: node sort-schema.mjs <schema.graphql> [--no-descriptions]
import { readFileSync } from "node:fs";
import { buildASTSchema, lexicographicSortSchema, parse, printSchema } from "graphql";

const [path, ...flags] = process.argv.slice(2);
const schema = buildASTSchema(parse(readFileSync(path, "utf8")), { assumeValidSDL: true });
let out = printSchema(lexicographicSortSchema(schema));
if (flags.includes("--no-descriptions")) {
  out = out
    .replace(/^[ \t]*"""[\s\S]*?"""[ \t]*\n/gm, "")
    .replace(/\n{3,}/g, "\n\n");
}
process.stdout.write(out);
