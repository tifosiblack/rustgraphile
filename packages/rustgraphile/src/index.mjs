import { loadNative } from "./native.mjs";

export { resolveBinaryPath } from "./resolve-binary.mjs";

/** The plugins that are on when `plugins` is left out. */
export const defaultPlugins = Object.freeze(["filter", "many-to-many"]);

const NAME = /^[_A-Za-z][_0-9A-Za-z]*$/;
const PLUGIN_NAME = /^[\w@/.:-]+$/;
const RENAMING_HOOKS = ["fieldName", "allRowsFieldName", "relationFieldName", "nodeLookupFieldName"];
const BEHAVIOR_HOOKS = ["tableBehavior", "columnBehavior"];
const HOOKS = [...RENAMING_HOOKS, ...BEHAVIOR_HOOKS];

/** An error of a query run with `ctx.query`. */
export class DatabaseError extends Error {
    name = "DatabaseError";

    constructor({ message, code, hint, constraint }) {
        super(message);
        this.code = code ?? undefined;
        this.hint = hint ?? undefined;
        this.constraint = constraint ?? undefined;
    }
}

/** Returns `plugin`, typed. */
export function definePlugin(plugin) {
    return plugin;
}

/** Returns `field`, with the types of `resolve` derived from `type`, `args` and `requires`. */
export function defineField(field) {
    return field;
}

/** Builds the schema and serves it. Resolves once the server accepts requests. */
export async function createServer(options = {}) {
    const input = nativeInput(options);
    // The native module does not keep the process running, so that a closed server lets it exit.
    const alive = setInterval(() => {}, 2 ** 30);
    try {
        const server = await loadNative().start(...input);
        const address = server.address;
        let closed;
        return {
            address,
            url: `http://${address}/graphql`,
            close() {
                closed ??= server.close().finally(() => clearInterval(alive));
                return closed;
            },
        };
    } catch (error) {
        clearInterval(alive);
        throw error;
    }
}

/** The generated schema in SDL, without starting a server. */
export async function printSchema(options = {}) {
    const input = nativeInput(options);
    const alive = setInterval(() => {}, 2 ** 30);
    try {
        return await loadNative().printSchema(...input);
    } finally {
        clearInterval(alive);
    }
}

function nativeInput({ plugins, ...options }) {
    const custom = new Map();
    const names = plugins?.map((plugin) => {
        if (typeof plugin === "string") return plugin;
        if (!PLUGIN_NAME.test(plugin?.name ?? "")) {
            throw new TypeError(`invalid plugin name: ${JSON.stringify(plugin?.name)}`);
        }
        if (custom.has(plugin.name)) throw new TypeError(`plugin \`${plugin.name}\` is listed twice`);
        custom.set(plugin.name, plugin);
        return plugin.name;
    });
    return [
        ["rustgraphile", ...commandLine({ ...options, plugins: names })],
        JSON.stringify([...custom.values()].map(describe)),
        hookCaller(custom),
        resolverCaller(custom),
    ];
}

/** `{ databaseUrl: "…", watch: true }` as `["--database-url=…", "--watch"]`. */
function commandLine(options) {
    const args = [];
    for (const [name, value] of Object.entries(options)) {
        if (value === undefined || value === null || value === false) continue;
        const flag = `--${name.replace(/[A-Z]/g, (letter) => `-${letter.toLowerCase()}`)}`;
        if (value === true) args.push(flag);
        else args.push(`${flag}=${Array.isArray(value) ? value.join(",") : value}`);
    }
    return args;
}

function describe(plugin) {
    const known = ["name", "typeDefs", "queryFields", "objectFields", ...HOOKS];
    const unknown = Object.keys(plugin).find((key) => !known.includes(key));
    if (unknown) throw new TypeError(`plugin \`${plugin.name}\` has an unknown property \`${unknown}\``);
    const fields = (definitions) =>
        Object.entries(definitions ?? {}).map(([name, field]) => describeField(plugin, name, field));
    return {
        name: plugin.name,
        hooks: HOOKS.filter((hook) => plugin[hook]),
        typeDefs: plugin.typeDefs,
        queryFields: fields(plugin.queryFields),
        objectFields: Object.fromEntries(
            Object.entries(plugin.objectFields ?? {}).map(([table, definitions]) => [table, fields(definitions)]),
        ),
    };
}

function describeField(plugin, name, field) {
    if (typeof field?.resolve !== "function") {
        throw new TypeError(`plugin \`${plugin.name}\`: field \`${name}\` has no \`resolve\` function`);
    }
    const args = Object.entries(field.args ?? {}).map(([arg, type]) => `${arg}: ${type}`);
    return {
        name,
        sdl: `${name}${args.length > 0 ? `(${args.join(", ")})` : ""}: ${field.type}`,
        description: field.description,
        requires: field.requires,
    };
}

/** Runs one model hook. Errors are returned, because Rust waits for the answer. */
function hookCaller(plugins) {
    /** The tables each plugin sees, by `schema.name`. */
    const tables = new Map();
    return (json) => {
        const call = JSON.parse(json);
        try {
            if (call.tables) {
                tables.set(call.plugin, call.tables);
                return "{}";
            }
            const { hook, args } = call;
            const tableOf = (key) => tables.get(call.plugin)[key];
            if (args.remoteTable) args.remoteTable = tableOf(args.remoteTable);
            if (args.table) args.table = tableOf(args.table);
            if (args.column) args.column = args.table.columns.find((column) => column.name === args.column);
            const value = plugins.get(call.plugin)[hook](args);
            checkHookResult(hook, value);
            return JSON.stringify({ value });
        } catch (error) {
            return JSON.stringify({ error: `plugin \`${call.plugin}\`, ${call.hook}: ${messageOf(error)}` });
        }
    };
}

function checkHookResult(hook, value) {
    if (value === undefined || value === null) return;
    if (typeof value.then === "function") throw new TypeError("a model hook must not be async");
    if (RENAMING_HOOKS.includes(hook)) {
        if (typeof value !== "string" || !NAME.test(value)) {
            throw new TypeError(`${JSON.stringify(value)} is not a valid GraphQL name`);
        }
    } else if (typeof value !== "object") {
        throw new TypeError(`expected an object, got ${JSON.stringify(value)}`);
    }
}

/** Runs one resolver. Errors are returned, to keep their `extensions`. */
function resolverCaller(plugins) {
    return async (json, queries) => {
        try {
            const { plugin: name, table, field, row, args, role, claims, ip } = JSON.parse(json);
            const plugin = plugins.get(name);
            const fields = table === null ? plugin.queryFields : plugin.objectFields[table];
            const context = {
                role: role ?? undefined,
                claims: claims ?? {},
                ip: ip ?? undefined,
                query: (sql, params = []) => {
                    const rows = runQuery(queries, sql, params);
                    // A query that nobody waits for fails when its resolver ends. That must not stop the process.
                    rows.catch(() => {});
                    return rows;
                },
            };
            const value = await fields[field].resolve(row ?? {}, args, context);
            return stringify({ value });
        } catch (error) {
            const extensions = error?.extensions;
            return stringify({
                error: messageOf(error),
                extensions: typeof extensions === "object" && extensions !== null ? extensions : {},
            });
        }
    };
}

async function runQuery(queries, sql, params) {
    const { rows, error } = JSON.parse(await queries.run(sql, stringify(params)));
    if (error) throw new DatabaseError(error);
    return rows;
}

/** JSON, with a `bigint` as a string: the form of the `BigInt` scalar. */
function stringify(value) {
    return JSON.stringify(value, (_, item) => (typeof item === "bigint" ? item.toString() : item));
}

function messageOf(error) {
    return error instanceof Error ? error.message : String(error);
}
