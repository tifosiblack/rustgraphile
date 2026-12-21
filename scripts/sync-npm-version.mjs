import fs from "node:fs";
import path from "node:path";

const cargoToml = fs.readFileSync("Cargo.toml", "utf8");
const match = cargoToml.match(/^version\s*=\s*"([^"]+)"/m);

if (!match) {
    throw new Error("Impossible de lire la version dans Cargo.toml");
}

const version = match[1];
const packagesDir = "packages";

for (const entry of fs.readdirSync(packagesDir, { withFileTypes: true })) {
    if (!entry.isDirectory()) continue;
    const pkgPath = path.join(packagesDir, entry.name, "package.json");
    if (!fs.existsSync(pkgPath)) continue;

    const pkg = JSON.parse(fs.readFileSync(pkgPath, "utf8"));
    pkg.version = version;

    if (pkg.optionalDependencies) {
        for (const dep of Object.keys(pkg.optionalDependencies)) {
            pkg.optionalDependencies[dep] = version;
        }
    }

    fs.writeFileSync(pkgPath, JSON.stringify(pkg, null, 2) + "\n");
    console.log(`Synchronisé ${pkg.name} -> ${version}`);
}