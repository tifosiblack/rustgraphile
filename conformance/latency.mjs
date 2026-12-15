// Measures the sequential latency of each corpus query on one or more GraphQL endpoints, one
// request at a time over a kept-alive connection, so the numbers show the server's own cost per
// request rather than queueing under load.
// Usage: node latency.mjs <url> [url ...] [--corpus file] [--runs N] [--only name,name]
import { readFile } from "node:fs/promises";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const args = process.argv.slice(2);
const option = (name, fallback) => {
  const i = args.indexOf(`--${name}`);
  return i === -1 ? fallback : args.splice(i, 2)[1];
};
const corpusFile = option("corpus", join(here, "corpus-bench.json"));
const runs = Number(option("runs", "200"));
const only = option("only", null)?.split(",");
const urls = args;
if (urls.length === 0) {
  console.error("usage: node latency.mjs <url> [url ...] [--corpus file] [--runs N] [--only name,name]");
  process.exit(2);
}

const corpus = JSON.parse(await readFile(corpusFile, "utf8")).filter(
  (entry) => !only || only.includes(entry.name)
);

const send = async (url, entry) => {
  const response = await fetch(url, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ query: entry.query, variables: entry.variables ?? {} }),
  });
  await response.arrayBuffer();
};

const percentile = (sorted, p) => sorted[Math.min(sorted.length - 1, Math.floor(sorted.length * p))];

console.log(`${"query".padEnd(32)} ${urls.map((u) => new URL(u).port.padStart(18)).join(" ")}`);
for (const entry of corpus) {
  for (let i = 0; i < 20; i += 1) for (const url of urls) await send(url, entry);
  // The endpoints take turns, so drift in the machine's load affects each of them alike.
  const times = urls.map(() => []);
  for (let i = 0; i < runs; i += 1) {
    for (const [j, url] of urls.entries()) {
      const start = process.hrtime.bigint();
      await send(url, entry);
      times[j].push(Number(process.hrtime.bigint() - start) / 1e6);
    }
  }
  const cells = times.map((t) => {
    t.sort((a, b) => a - b);
    return `${percentile(t, 0.5).toFixed(3)} / ${percentile(t, 0.9).toFixed(3)}`;
  });
  console.log(`${entry.name.padEnd(32)} ${cells.map((c) => c.padStart(18)).join(" ")}`);
}
console.log("(p50 / p90 in ms)");
