#!/usr/bin/env node
import { spawnSync } from "node:child_process";
import { resolveBinaryPath } from "../src/resolve-binary.mjs";

const binPath = resolveBinaryPath();
const result = spawnSync(binPath, process.argv.slice(2), {
    stdio: "inherit",
    env: process.env,
});

if (result.error) {
    console.error(result.error.message);
    process.exit(1);
}

process.exit(result.status ?? 1);