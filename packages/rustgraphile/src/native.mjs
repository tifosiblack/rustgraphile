import { createRequire } from "node:module";
import { platformPackage } from "./resolve-binary.mjs";

const require = createRequire(import.meta.url);
let native;

/** Loads the native module on first use, so that `npx rustgraphile` never does. */
export function loadNative() {
    native ??= require(process.env.RUSTGRAPHILE_NATIVE ?? resolveNativePath());
    return native;
}

function resolveNativePath() {
    const module = `${platformPackage()}/rustgraphile.node`;
    try {
        return require.resolve(module);
    } catch {
        throw new Error(
            `Cannot find '${module}'. Check that optional dependencies are installed (no --no-optional), or set RUSTGRAPHILE_NATIVE to a local build.`,
        );
    }
}
