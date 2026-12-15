// Sends each query in corpus.json to PostGraphile and Rustgraphile and compares the `data`
// payloads. Error messages are not compared, only whether each side reported errors.
// Usage: node compare-responses.mjs <postgraphile-url> <rustgraphile-url> [corpus.json]

import { readFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";
import { isDeepStrictEqual } from "node:util";

const [pgUrl, rgUrl, corpusArg] = process.argv.slice(2);
if (!pgUrl || !rgUrl) {
  console.error("usage: node compare-responses.mjs <postgraphile-url> <rustgraphile-url> [corpus.json]");
  process.exit(2);
}
const here = dirname(fileURLToPath(import.meta.url));
const corpus = JSON.parse(await readFile(corpusArg ?? join(here, "corpus.json"), "utf8"));

async function run(url, { query, variables }) {
  const response = await fetch(url, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ query, variables: variables ?? null }),
  });
  const body = await response.json();
  const errors = Array.isArray(body.errors) ? body.errors : [];
  return { data: body.data ?? null, hasErrors: errors.length > 0, error: errors[0]?.message };
}

let mismatches = 0;
let known = 0;
for (const entry of corpus) {
  const [expected, actual] = await Promise.all([run(pgUrl, entry), run(rgUrl, entry)]);
  // An entry with `expectError` must fail on both sides; any other error counts as a mismatch so
  // that two identical failures cannot pass silently.
  const same = entry.expectError
    ? expected.hasErrors && actual.hasErrors
    : !expected.hasErrors && !actual.hasErrors && isDeepStrictEqual(expected.data, actual.data);
  if (entry.knownDeviation) {
    // Differences that are intended, documented in docs/deviations.md. They are reported but do
    // not fail the run.
    known += 1;
    console.log(`known    ${entry.name}: ${entry.knownDeviation}`);
  } else if (same) {
    console.log(`ok       ${entry.name}`);
  } else {
    mismatches += 1;
    console.log(`MISMATCH ${entry.name}`);
    console.log(`  postgraphile: errors=${expected.hasErrors} ${expected.error ?? ""} ${JSON.stringify(expected.data)}`);
    console.log(`  rustgraphile: errors=${actual.hasErrors} ${actual.error ?? ""} ${JSON.stringify(actual.data)}`);
  }
}
console.log(`\n${corpus.length - mismatches - known}/${corpus.length} match, ${known} known deviation(s)`);
process.exit(mismatches === 0 ? 0 : 1);
