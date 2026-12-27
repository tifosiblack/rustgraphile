// Runs the native module against the fixture database, in Node (`npm test`) and Bun (`bun test`).
import assert from "node:assert/strict";
import { createHmac } from "node:crypto";
import { test } from "node:test";
import {
    createServer,
    defaultPlugins,
    defineField,
    definePlugin,
    printSchema,
} from "../../../packages/rustgraphile/src/index.mjs";
import type { Plugin, Server, ServerOptions } from "../../../packages/rustgraphile/src/index.mjs";

const databaseUrl = process.env.DATABASE_URL;
if (!databaseUrl) throw new Error("DATABASE_URL must be set; see docker-compose.yml");
const jwtSecret = "test-secret";

type Result = { data?: any; errors?: { message: string; extensions?: Record<string, unknown> }[] };

async function query(server: Server, text: string, token?: string): Promise<Result> {
    const response = await fetch(server.url, {
        method: "POST",
        headers: { "content-type": "application/json", ...(token && { authorization: `Bearer ${token}` }) },
        body: JSON.stringify({ query: text }),
        signal: AbortSignal.timeout(10_000),
    });
    return (await response.json()) as Result;
}

function sign(claims: Record<string, unknown>): string {
    const encode = (value: unknown) => Buffer.from(JSON.stringify(value)).toString("base64url");
    const body = `${encode({ alg: "HS256", typ: "JWT" })}.${encode(claims)}`;
    return `${body}.${createHmac("sha256", jwtSecret).update(body).digest("base64url")}`;
}

async function serving(options: ServerOptions, run: (server: Server) => Promise<void>): Promise<void> {
    const server = await createServer({ databaseUrl, port: 0, defaultRole: "rustgraphile_anon", ...options });
    try {
        await run(server);
    } finally {
        await server.close();
    }
}

const withPlugin = (plugin: Plugin): ServerOptions => ({ plugins: [...defaultPlugins, plugin] });

test("model hooks rename and hide", async () => {
    const seen: string[] = [];
    const plugin = definePlugin({
        name: "names",
        fieldName({ table, column, default: name }) {
            if (table.name === "users" && column.name === "username") {
                assert.equal(column.type, "text");
                assert.equal(column.notNull, true);
                assert.equal(table.description, "Application users.");
                return "loginName";
            }
            if (column.tags.name) seen.push(`${table.name}.${column.name}:${column.tags.name}:${name}`);
        },
        allRowsFieldName: ({ typeName, default: name }) => (typeName === "User" ? "people" : name),
        relationFieldName: ({ kind, table, remoteTable, columns, remoteColumns }) =>
            kind === "forward" && table.name === "posts" && remoteTable.name === "users"
                ? `writer_${columns}_${remoteColumns}`
                : undefined,
        nodeLookupFieldName: ({ typeName }) => (typeName === "User" ? "personByNodeId" : undefined),
        tableBehavior: ({ table, behavior }) =>
            table.name === "tags" && behavior.select ? { select: false } : undefined,
        columnBehavior: ({ table, column }) =>
            table.name === "users" && column.name === "created_at" ? { select: false } : undefined,
    });
    const sdl = await printSchema({ databaseUrl, ...withPlugin(plugin) });
    const user = /^type User [^]*?^}/m.exec(sdl)?.[0] ?? "";
    assert.match(user, /loginName: String!/);
    assert.doesNotMatch(user, /createdAt/);
    assert.match(sdl, /^\tpeople\(/m);
    assert.match(sdl, /^\twriter_author_id_id: User/m);
    assert.match(sdl, /^\tpersonByNodeId\(/m);
    assert.doesNotMatch(sdl, /^type Tag /m);
    assert.deepEqual(seen, ["posts.title:headline:headline"]);

    await serving(withPlugin(plugin), async (server) => {
        const result = await query(server, "{ people(first: 1) { nodes { loginName } } }");
        assert.deepEqual(result, { data: { people: { nodes: [{ loginName: "ada" }] } } });
    });
});

test("query fields take arguments and return declared types", async () => {
    const plugin = definePlugin({
        name: "fields",
        typeDefs: `
            enum Mood { HAPPY SAD }
            type Stats { total: Int! big: BigInt mood: Mood parts: [Part!]! }
            type Part { name: String }
        `,
        queryFields: {
            salutation: defineField({
                type: "String!",
                description: "Says hello.",
                args: { name: 'String = "you"', times: "Int!" },
                resolve: (_row, { name, times }) => `hello ${name} `.repeat(times).trim(),
            }),
            stats: defineField({
                type: "Stats!",
                resolve: async () => ({ total: 3, big: 2n ** 60n, mood: "HAPPY", parts: [{ name: "a" }, {}] }),
            }),
            nothing: defineField({ type: "Stats", resolve: () => undefined }),
        },
    });
    await serving(withPlugin(plugin), async (server) => {
        assert.deepEqual(
            await query(
                server,
                `{ a: salutation(times: 1) b: salutation(name: "Ada", times: 2)
                   stats { total big mood parts { name } } nothing { total } }`,
            ),
            {
                data: {
                    a: "hello you",
                    b: "hello Ada hello Ada",
                    stats: { total: 3, big: "1152921504606846976", mood: "HAPPY", parts: [{ name: "a" }, { name: null }] },
                    nothing: null,
                },
            },
        );
    });
});

test("object fields read the columns they require", async () => {
    const plugin = definePlugin({
        name: "objects",
        objectFields: {
            users: {
                badge: defineField({
                    type: "String!",
                    args: { prefix: 'String! = "@"' },
                    requires: ["id", "username"],
                    resolve: (row, { prefix }) => `${prefix}${row.username}#${row.id}`,
                }),
            },
            "public.posts": {
                commentsUrl: defineField({ type: "String!", requires: ["id"], resolve: (row) => `/posts/${row.id}` }),
            },
        },
    });
    await serving({ ...withPlugin(plugin), jwtSecret }, async (server) => {
        const result = await query(
            server,
            `{ allUsers(first: 2) { nodes { x: badge badge(prefix: "") postsByAuthorId(first: 1) { nodes { commentsUrl } } } }
               userByRowId(rowId: 1) { ...B } }
             fragment B on User { badge }`,
        );
        assert.deepEqual(result, {
            data: {
                allUsers: {
                    nodes: [
                        { x: "@ada#1", badge: "ada#1", postsByAuthorId: { nodes: [{ commentsUrl: "/posts/1" }] } },
                        { x: "@linus#2", badge: "linus#2", postsByAuthorId: { nodes: [{ commentsUrl: "/posts/3" }] } },
                    ],
                },
                userByRowId: { badge: "@ada#1" },
            },
        });
        const updated = await query(
            server,
            `mutation { updatePostByRowId(input: { rowId: 1, postPatch: { headline: "Analytical engines" } }) {
                post { commentsUrl } } }`,
            sign({ role: "rustgraphile_user", user_id: 1 }),
        );
        assert.deepEqual(updated, { data: { updatePostByRowId: { post: { commentsUrl: "/posts/1" } } } });
    });
});

const sql = definePlugin({
    name: "sql",
    queryFields: {
        visiblePosts: defineField({
            type: "[String!]!",
            resolve: async (_row, _args, { query }) =>
                (await query<{ title: string }>("select title from posts order by id -- all")).map((post) => post.title),
        }),
        caller: defineField({
            type: "JSON",
            resolve: async (_row, _args, { query, role, claims, ip }) => {
                const [row] = await query("select current_user as name, nullif(current_setting('jwt.claims.user_id', true), '') as id");
                return { ...row, role, user: claims.user_id, ip };
            },
        }),
        parameters: defineField({
            type: "JSON",
            resolve: async (_row, _args, { query }) =>
                (
                    await query(
                        `select $1::int + 1 as int, $2::text as text, $3::int[] as ints, $4::jsonb -> 'a' as json,
                                $5::text is null as missing, $6::boolean as flag, $7::text[] as texts`,
                        [41, "it's", [1, 2], { a: [1] }, null, true, ['a"b', "c\\d", null]],
                    )
                )[0],
        }),
        write: defineField({
            type: "JSON",
            args: { sql: "String!" },
            resolve: (_row, { sql }, { query }) => query(sql),
        }),
        recovered: defineField({
            type: "String!",
            async resolve(_row, _args, { query }) {
                const failure = await query("select 1 / 0").catch((error) => error);
                const [row] = await query<{ ok: string }>("select 'still works' as ok");
                return `${failure.name} ${failure.code}, ${row?.ok}`;
            },
        }),
        slow: defineField({
            type: "Int!",
            async resolve(_row, _args, { query }) {
                const rows = await Promise.all([1, 2, 3].map((n) => query<{ n: number }>("select $1::int as n", [n])));
                await new Promise((done) => setTimeout(done, 5));
                return rows.flat().reduce((sum, { n }) => sum + n, 0);
            },
        }),
    },
});

test("queries run with the role and claims of the request", async () => {
    await serving({ ...withPlugin(sql), jwtSecret }, async (server) => {
        const text = "{ visiblePosts caller }";
        const anonymous = await query(server, text);
        assert.deepEqual(anonymous.data.visiblePosts, ["Analytical engines", "Hello Git"]);
        assert.deepEqual(anonymous.data.caller, { name: "rustgraphile_anon", id: null, role: "rustgraphile_anon", ip: "127.0.0.1" });

        const token = sign({ role: "rustgraphile_user", user_id: 1 });
        const ada = await query(server, text, token);
        assert.deepEqual(ada.data.visiblePosts, ["Analytical engines", "Draft thoughts"]);
        assert.deepEqual(ada.data.caller, { name: "rustgraphile_user", id: "1", role: "rustgraphile_user", user: 1, ip: "127.0.0.1" });
    });
});

// Without a role, a read-only request has no transaction, so queries open their own scope.
for (const defaultRole of ["rustgraphile_anon", undefined]) {
    const mode = defaultRole ? "in a transaction" : "without a transaction";

    test(`queries bind parameters and recover from errors ${mode}`, async () => {
        await serving({ ...withPlugin(sql), defaultRole }, async (server) => {
            const result = await query(server, "{ parameters recovered allUsers(first: 1) { totalCount } }");
            assert.deepEqual(result, {
                data: {
                    parameters: {
                        int: 42,
                        text: "it's",
                        ints: [1, 2],
                        json: [1],
                        missing: true,
                        flag: true,
                        texts: ['a"b', "c\\d", null],
                    },
                    recovered: "DatabaseError 22012, still works",
                    allUsers: { totalCount: result.data.allUsers.totalCount },
                },
            });
        });
    });

    test(`queries cannot write ${mode}`, async () => {
        await serving({ ...withPlugin(sql), defaultRole }, async (server) => {
            const writes = [
                "delete from tags returning id",
                "with d as (delete from tags returning id) select * from d",
                "select nextval('tags_id_seq')",
                "select 1) t; reset role; select (1",
            ];
            for (const text of writes) {
                const result = await query(server, `{ write(sql: ${JSON.stringify(text)}) }`);
                assert.equal(result.data, null, text);
                assert.equal(result.errors?.length, 1, text);
            }
        });
    });
}

test("connections return to the pool", async () => {
    await serving({ ...withPlugin(sql), poolSize: 2 }, async (server) => {
        const results = await Promise.all(Array.from({ length: 40 }, () => query(server, "{ a: slow b: slow }")));
        for (const result of results) assert.deepEqual(result, { data: { a: 6, b: 6 } });
    });
});

test("a query that outlives its resolver never runs as another request", async () => {
    let late: Promise<unknown> | undefined;
    const plugin = definePlugin({
        name: "late",
        queryFields: {
            leak: defineField({
                type: "Int",
                resolve(_row, _args, { query }) {
                    void query("select pg_sleep(0.01)");
                    late = new Promise((done) => setTimeout(done, 50)).then(() => query("select 1"));
                    late.catch(() => {});
                    return 1;
                },
            }),
        },
    });
    await serving({ ...withPlugin(plugin), poolSize: 1 }, async (server) => {
        assert.deepEqual(await query(server, "{ leak }"), { data: { leak: 1 } });
        await assert.rejects(late!, /the resolver has ended/);
        assert.deepEqual(await query(server, "{ leak }"), { data: { leak: 1 } });
    });
});

test("errors reach the client with their extensions", async () => {
    const plugin = definePlugin({
        name: "errors",
        queryFields: {
            broken: defineField({
                type: "Int",
                resolve() {
                    throw Object.assign(new Error("no luck"), { extensions: { code: "UNLUCKY" } });
                },
            }),
            rejected: defineField({ type: "Int", resolve: () => Promise.reject("just text") }),
        },
    });
    await serving(withPlugin(plugin), async (server) => {
        const { data, errors } = await query(server, "{ broken rejected }");
        assert.equal(data, null);
        const found = errors?.map(({ message, extensions }) => ({ message, code: extensions?.code }));
        assert.deepEqual(
            found?.sort((a, b) => a.message.localeCompare(b.message)),
            [
                { message: "just text", code: undefined },
                { message: "no luck", code: "UNLUCKY" },
            ],
        );
    });
});

test("a resolver that never ends stops at the request timeout", async () => {
    const plugin = definePlugin({
        name: "endless",
        queryFields: {
            endless: defineField({ type: "Int", resolve: () => new Promise<number>(() => {}) }),
            fine: defineField({ type: "Int", resolve: () => 1 }),
        },
    });
    await serving({ ...withPlugin(plugin), requestTimeoutMs: 100, poolSize: 1 }, async (server) => {
        assert.match((await query(server, "{ endless }")).errors?.[0]?.message ?? "", /timed out/);
        assert.deepEqual(await query(server, "{ fine }"), { data: { fine: 1 } });
    });
});

test("mistakes fail the start with their reason", async () => {
    const field = defineField({ type: "Int", resolve: () => 1 });
    const cases: [ServerOptions, RegExp][] = [
        [withPlugin({ name: "p", fieldName: () => "not a name" }), /plugin `p`, fieldName: "not a name" is not a valid/],
        [
            withPlugin({
                name: "p",
                tableBehavior() {
                    throw new Error("boom");
                },
            }),
            /plugin `p`, tableBehavior: boom/,
        ],
        [withPlugin({ name: "p", fieldName: (async () => "x") as any }), /must not be async/],
        [withPlugin({ name: "p", fieldNames: () => "x" } as any), /unknown property `fieldNames`/],
        [withPlugin({ name: "p", queryFields: { x: { type: "Int" } as any } }), /field `x` has no `resolve`/],
        [withPlugin({ name: "p", queryFields: { x: { ...field, type: "Int Int" } } }), /plugin `p`: field `x`/],
        [withPlugin({ name: "p", queryFields: { x: { ...field, type: "User" } } }), /returns the generated type `User`/],
        [withPlugin({ name: "p", queryFields: { x: { ...field, type: "Nope" } } }), /Nope/],
        [withPlugin({ name: "p", typeDefs: "type User { id: Int }" }), /declares type `User`/],
        [withPlugin({ name: "p", queryFields: { allUsers: field } }), /Field `allUsers` already exists/],
        [withPlugin({ name: "p", objectFields: { nope: { x: field } } }), /adds fields to `nope`/],
        [withPlugin({ name: "p", objectFields: { users: { username: field } } }), /adds field `username` to `User`/],
        [
            withPlugin({ name: "p", objectFields: { users: { x: { ...field, requires: ["nope"] } } } }),
            /reads column `nope`/,
        ],
        [withPlugin({ name: "filter" }), /name of a built-in plugin/],
        [{ plugins: [{ name: "p" }, { name: "p" }] }, /listed twice/],
        [{ plugins: ["nope" as any] }, /unknown plugin `nope`/],
        [{ databaseURL: "x" } as any, /--database-u-r-l/],
        [{ databaseUrl: "postgres://127.0.0.1:1/none" }, /error connecting/],
    ];
    for (const [options, message] of cases) {
        await assert.rejects(createServer({ databaseUrl, port: 0, ...options }), message);
    }
});

test("a closed server refuses requests, and closing again is harmless", async () => {
    const server = await createServer({ databaseUrl, port: 0 });
    await server.close();
    await server.close();
    await assert.rejects(query(server, "{ __typename }"));
});
