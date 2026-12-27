import { createRequire } from "node:module";
import fs from "node:fs";

const require = createRequire(import.meta.url);

const TARGET_MAP = {
    "darwin-arm64": "rustgraphile-darwin-arm64/rustgraphile",
    "darwin-x64": "rustgraphile-darwin-x64/rustgraphile",
    "win32-x64": "rustgraphile-win32-x64-msvc/rustgraphile.exe",
    "linux-x64-gnu": "rustgraphile-linux-x64-gnu/rustgraphile",
    "linux-x64-musl": "rustgraphile-linux-x64-musl/rustgraphile",
    "linux-arm64-gnu": "rustgraphile-linux-arm64-gnu/rustgraphile",
};

function detectLibc() {
    if (process.platform !== "linux") return null;
    const report = process.report?.getReport?.();
    if (report?.header?.glibcVersionRuntime) return "gnu";
    if (
        fs.existsSync("/lib/ld-musl-x86_64.so.1") ||
        fs.existsSync("/lib/ld-musl-aarch64.so.1")
    ) {
        return "musl";
    }
    return "gnu";
}

function targetPath() {
    const { platform, arch } = process;
    const libc = detectLibc();
    const key =
        platform === "linux" ? `${platform}-${arch}-${libc}` : `${platform}-${arch}`;

    const pkgSubpath = TARGET_MAP[key];
    if (!pkgSubpath) {
        throw new Error(
            `Plateforme non supportée pour rustgraphile : ${key}. Définissez RUSTGRAPHILE_BIN si vous disposez d'un binaire local.`
        );
    }
    return pkgSubpath;
}

/** The package that holds the native files of this platform. */
export function platformPackage() {
    return targetPath().split("/")[0];
}

export function resolveBinaryPath() {
    if (process.env.RUSTGRAPHILE_BIN) {
        return process.env.RUSTGRAPHILE_BIN;
    }
    const pkgSubpath = targetPath();

    try {
        return require.resolve(pkgSubpath);
    } catch {
        throw new Error(
            `Impossible de résoudre le paquet binaire '${pkgSubpath}'. Vérifiez que optionalDependencies n'est pas désactivé (--no-optional).`
        );
    }
}