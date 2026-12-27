// Prepares a release from the "Unreleased" section of CHANGELOG.md.
//
//   node scripts/release.mjs [auto|patch|minor|major|X.Y.Z] [--dry-run]
//
// Moves the unreleased entries under the new version and bumps Cargo.toml, the path dependencies
// between crates, and Cargo.lock. Prints the version and the notes; does not commit, tag or push.
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { pathToFileURL } from "node:url";

const SEMVER = /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/;

function parse(version) {
    const match = SEMVER.exec(version);
    if (!match) throw new Error(`"${version}" is not a version of the form X.Y.Z`);
    return match.slice(1).map(Number);
}

/** Splits the changelog around the body of its "Unreleased" section. */
function splitUnreleased(changelog) {
    const heading = /^## Unreleased[ \t]*\r?\n/m.exec(changelog);
    if (!heading) throw new Error('CHANGELOG.md has no "## Unreleased" section');
    const start = heading.index + heading[0].length;
    const next = changelog.slice(start).search(/^## /m);
    const end = next === -1 ? changelog.length : start + next;
    return {
        before: changelog.slice(0, heading.index),
        notes: changelog.slice(start, end).trim(),
        after: changelog.slice(end),
    };
}

export function unreleasedNotes(changelog) {
    const { notes } = splitUnreleased(changelog);
    if (!/^\s*[-*] /m.test(notes)) {
        throw new Error('The "Unreleased" section of CHANGELOG.md has no entries: nothing to release');
    }
    return notes;
}

/** Only fixes: patch. Breaking entries from 1.0 on: major. Anything else: minor. */
export function bumpFromNotes(notes, current) {
    const entries = notes.split("\n").filter((line) => /^[-*] /.test(line));
    if (parse(current)[0] > 0 && entries.some((line) => /^[-*] \*\*Breaking/i.test(line))) return "major";
    return entries.every((line) => /^[-*] \*\*Fixed/i.test(line)) ? "patch" : "minor";
}

export function nextVersion(current, request, notes) {
    const [major, minor, patch] = parse(current);
    const bump = request === "auto" ? bumpFromNotes(notes, current) : request;
    if (bump === "major") return `${major + 1}.0.0`;
    if (bump === "minor") return `${major}.${minor + 1}.0`;
    if (bump === "patch") return `${major}.${minor}.${patch + 1}`;

    const wanted = parse(bump);
    const diff = wanted.map((part, i) => part - [major, minor, patch][i]).find((d) => d !== 0) ?? 0;
    if (diff <= 0) throw new Error(`${bump} is not newer than the current version ${current}`);
    return bump;
}

/** Puts the unreleased entries under `version` and leaves an empty "Unreleased" section above. */
export function releaseChangelog(changelog, version) {
    const notes = unreleasedNotes(changelog);
    const { before, after } = splitUnreleased(changelog);
    return `${before}## Unreleased\n\n## ${version}\n\n${notes}\n${after ? `\n${after}` : ""}`;
}

const WORKSPACE_VERSION = /(^\[workspace\.package\]\r?\n(?:(?!\[).*\r?\n)*?version\s*=\s*")([^"]+)(")/m;

export function workspaceVersion(cargoToml) {
    const match = WORKSPACE_VERSION.exec(cargoToml);
    if (!match) throw new Error("Cargo.toml has no version in [workspace.package]");
    return match[2];
}

export function setWorkspaceVersion(cargoToml, version) {
    return cargoToml.replace(WORKSPACE_VERSION, (_, head, _old, tail) => head + version + tail);
}

/** Updates the version of dependencies on other crates of this workspace. */
export function setPathDependencyVersions(manifest, version) {
    return manifest.replace(
        /^(rustgraphile[\w-]*\s*=\s*\{[^}\n]*\bversion\s*=\s*")[^"]+(")/gm,
        (_, head, tail) => head + version + tail,
    );
}

function main(args) {
    const dryRun = args.includes("--dry-run");
    const [request = "auto", ...extra] = args.filter((arg) => arg !== "--dry-run");
    if (extra.length > 0) throw new Error(`Unexpected argument: ${extra[0]}`);

    const root = path.resolve(import.meta.dirname, "..");
    const file = (...parts) => path.join(root, ...parts);
    const cargoToml = fs.readFileSync(file("Cargo.toml"), "utf8");
    const changelog = fs.readFileSync(file("CHANGELOG.md"), "utf8");

    const notes = unreleasedNotes(changelog);
    const version = nextVersion(workspaceVersion(cargoToml), request, notes);

    if (!dryRun) {
        fs.writeFileSync(file("CHANGELOG.md"), releaseChangelog(changelog, version));
        fs.writeFileSync(file("Cargo.toml"), setWorkspaceVersion(cargoToml, version));
        for (const crate of fs.readdirSync(file("crates"))) {
            const manifest = file("crates", crate, "Cargo.toml");
            if (!fs.existsSync(manifest)) continue;
            const text = fs.readFileSync(manifest, "utf8");
            fs.writeFileSync(manifest, setPathDependencyVersions(text, version));
        }
        // Only the workspace's own entries change in Cargo.lock.
        execFileSync("cargo", ["update", "--workspace"], { cwd: root, stdio: ["ignore", "ignore", "inherit"] });
    }

    console.log(`## ${version}\n\n${notes}`);
    if (process.env.GITHUB_OUTPUT) fs.appendFileSync(process.env.GITHUB_OUTPUT, `version=${version}\n`);
}

if (process.argv[1] && import.meta.url === pathToFileURL(fs.realpathSync(process.argv[1])).href) {
    try {
        main(process.argv.slice(2));
    } catch (error) {
        console.error(`${process.env.GITHUB_ACTIONS ? "::error::" : "error: "}${error.message}`);
        process.exit(1);
    }
}
