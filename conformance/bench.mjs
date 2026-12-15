// Benchmarks PostGraphile v5 and Rustgraphile on the same query corpus. For each query it
// measures latency and throughput on both servers, and whether both return the same `data`.
// Usage: node bench.mjs <postgraphile-url> <rustgraphile-url> [--iterations N] [--concurrency N]
//                       [--corpus file.json] [--out results.json]
//                       [--pids postgraphilePid,rustgraphilePid]   sample resident memory (RSS)

import { readFile, writeFile } from "node:fs/promises";
import { execFile } from "node:child_process";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";
import { isDeepStrictEqual } from "node:util";
import { performance } from "node:perf_hooks";

const here = dirname(fileURLToPath(import.meta.url));
const args = process.argv.slice(2);
const positional = args.filter((arg, i) => !arg.startsWith("--") && !args[i - 1]?.startsWith("--"));
const option = (name, fallback) => {
  const i = args.indexOf(`--${name}`);
  return i === -1 ? fallback : args[i + 1];
};
const [pgUrl, rgUrl] = positional;
if (!pgUrl || !rgUrl) {
  console.error("usage: node bench.mjs <postgraphile-url> <rustgraphile-url> [--iterations N] [--concurrency N] [--corpus file] [--out file]");
  process.exit(2);
}
const iterations = Number(option("iterations", 200));
const concurrency = Number(option("concurrency", 8));
const corpus = JSON.parse(await readFile(option("corpus", join(here, "corpus.json")), "utf8"));
const outFile = option("out", null);
const pids = option("pids", null)?.split(",").map(Number) ?? null;

// Resident memory in MB of a process, or null when it is gone.
function rssMb(pid) {
  return new Promise((resolve) =>
    execFile("ps", ["-o", "rss=", "-p", String(pid)], (err, out) =>
      resolve(err || !out.trim() ? null : Number(out.trim()) / 1024)
    )
  );
}

// Samples RSS of each pid every 200 ms until stopped.
function startMemorySampler(ids) {
  const samples = ids.map(() => []);
  let running = true;
  const loop = (async () => {
    while (running) {
      await Promise.all(
        ids.map(async (pid, i) => {
          const mb = await rssMb(pid);
          if (mb !== null) samples[i].push(mb);
        })
      );
      await new Promise((resolve) => setTimeout(resolve, 200));
    }
  })();
  return async () => {
    running = false;
    await loop;
    return samples;
  };
}

const memoryIdle = pids ? await Promise.all(pids.map(rssMb)) : null;
const stopSampler = pids ? startMemorySampler(pids) : null;

async function send(url, { query, variables }) {
  const response = await fetch(url, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ query, variables: variables ?? null }),
  });
  const body = await response.json();
  return { data: body.data ?? null, failed: Array.isArray(body.errors) && body.errors.length > 0 };
}

// Sends `iterations` copies of the request, `concurrency` at a time, and times each one.
async function measure(url, entry) {
  const latencies = [];
  let failures = 0;
  let next = 0;
  const started = performance.now();
  async function worker() {
    while (next < iterations) {
      next += 1;
      const begin = performance.now();
      const result = await send(url, entry);
      latencies.push(performance.now() - begin);
      if (result.failed) failures += 1;
    }
  }
  await Promise.all(Array.from({ length: concurrency }, worker));
  const seconds = (performance.now() - started) / 1000;
  latencies.sort((a, b) => a - b);
  const pick = (p) => latencies[Math.min(latencies.length - 1, Math.floor((p / 100) * latencies.length))];
  return {
    p50: pick(50),
    p95: pick(95),
    p99: pick(99),
    mean: latencies.reduce((sum, v) => sum + v, 0) / latencies.length,
    rps: iterations / seconds,
    failures,
  };
}

const rows = [];
for (const entry of corpus) {
  const [expected, actual] = await Promise.all([send(pgUrl, entry), send(rgUrl, entry)]);
  const conforms =
    !expected.failed && !actual.failed && isDeepStrictEqual(expected.data, actual.data);
  // Warm both servers up before timing, so the first request does not skew the percentiles.
  for (let i = 0; i < 10; i += 1) {
    await send(pgUrl, entry);
    await send(rgUrl, entry);
  }
  const pg = await measure(pgUrl, entry);
  const rg = await measure(rgUrl, entry);
  rows.push({ name: entry.name, conforms, knownDeviation: entry.knownDeviation ?? null, postgraphile: pg, rustgraphile: rg });
  console.log(
    `${entry.name.padEnd(36)} ${conforms ? "same " : "DIFF "} ` +
      `pg p50 ${pg.p50.toFixed(2)}ms ${pg.rps.toFixed(0)} rps | ` +
      `rg p50 ${rg.p50.toFixed(2)}ms ${rg.rps.toFixed(0)} rps`
  );
}

const summary = (side) => {
  const values = rows.map((r) => r[side]);
  const avg = (key) => values.reduce((sum, v) => sum + v[key], 0) / values.length;
  return { p50: avg("p50"), p95: avg("p95"), p99: avg("p99"), rps: avg("rps"), failures: values.reduce((s, v) => s + v.failures, 0) };
};
const memorySamples = stopSampler ? await stopSampler() : null;
const memorySummary = memorySamples
  ? pids.map((pid, i) => {
      const values = memorySamples[i];
      const avg = values.reduce((sum, v) => sum + v, 0) / Math.max(values.length, 1);
      return { pid, idleMb: memoryIdle[i], peakMb: Math.max(...values), avgMb: avg, samples: values.length };
    })
  : null;
const conforming = rows.filter((r) => r.conforms).length;
const report = {
  iterations,
  concurrency,
  memory: memorySummary,
  queries: rows.length,
  conforming,
  postgraphile: summary("postgraphile"),
  rustgraphile: summary("rustgraphile"),
  rows,
};

console.log(`\n${conforming}/${rows.length} queries return the same data.`);
for (const side of ["postgraphile", "rustgraphile"]) {
  const s = report[side];
  console.log(`${side.padEnd(13)} mean p50 ${s.p50.toFixed(2)}ms  p95 ${s.p95.toFixed(2)}ms  p99 ${s.p99.toFixed(2)}ms  ${s.rps.toFixed(0)} rps  failures ${s.failures}`);
}
if (memorySummary) {
  const names = ["postgraphile", "rustgraphile"];
  memorySummary.forEach((m, i) => {
    console.log(
      `${names[i].padEnd(13)} memory (MB) idle ${m.idleMb?.toFixed(1) ?? "n/a"}  peak ${m.peakMb.toFixed(1)}  avg ${m.avgMb.toFixed(1)}  (${m.samples} samples)`
    );
  });
}
if (outFile) {
  await writeFile(outFile, JSON.stringify(report, null, 2));
  console.log(`wrote ${outFile}`);
}
