// Runs the native module against the fixture database, in Node (`npm test`) and Bun (`bun test`).
import assert from "node:assert/strict";
import { createHmac } from "node:crypto";
import { test } from "node:test";
import {
    createServer,
    defaultPlugins,
    defineField,
    definePlugin,
    defineSubscription,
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

const writer = definePlugin({
    name: "writer",
    typeDefs: `
        input TagInput { name: String! }
        type TagPayload { id: Int! name: String! }
    `,
    mutationFields: {
        addTag: defineField({
            type: "TagPayload!",
            args: { input: "TagInput!", fail: "Boolean = false" },
            async resolve(_row, { input, fail }, { query }) {
                const [tag] = await query("insert into tags (name) values ($1) returning id, name", [input.name]);
                if (fail) throw new Error("changed my mind");
                return tag;
            },
        }),
        juggleTags: defineField({
            type: "JSON!",
            async resolve(_row, _args, { query }) {
                await Promise.all(["x1", "x2", "x3"].map((name) => query("insert into tags (name) values ($1)", [name])));
                const duplicate = await query("insert into tags (name) values ('x1')").catch((error) => error);
                const updated = await query("update tags set name = name || '!' where name like 'x_' returning name");
                const none = await query("delete from tags where name like 'x_!'");
                return { constraint: duplicate.constraint, updated: updated.length, none };
            },
        }),
        removeTag: defineField({
            type: "Int!",
            args: { name: "String!" },
            resolve: async (_row, { name }, { query }) =>
                (await query("delete from tags where name = $1 returning id", [name])).length,
        }),
    },
});

test("mutations write in the transaction of the request", async () => {
    await serving({ ...withPlugin(writer), defaultRole: undefined }, async (server) => {
        const names = async () =>
            (await query(server, "{ allTags { nodes { name } } }")).data.allTags.nodes.map((tag: any) => tag.name);
        const before = await names();
        const failed = await query(server, `mutation { addTag(input: { name: "ts" }, fail: true) { id } }`);
        assert.equal(failed.errors?.[0]?.message, "changed my mind");
        assert.deepEqual(await names(), before);
        // One failed field undoes the others.
        await query(server, `mutation { a: addTag(input: { name: "ts" }) { id } b: addTag(input: { name: "tt" }, fail: true) { id } }`);
        assert.deepEqual(await names(), before);

        const added = await query(server, `mutation { addTag(input: { name: "ts" }) { name } }`);
        assert.deepEqual(added, { data: { addTag: { name: "ts" } } });
        assert.deepEqual(await names(), [...before, "ts"]);
        assert.deepEqual(await query(server, `mutation { removeTag(name: "ts") }`), { data: { removeTag: 1 } });
        assert.deepEqual(await query(server, "mutation { juggleTags }"), {
            data: { juggleTags: { constraint: "tags_name_key", updated: 3, none: [] } },
        });
        assert.deepEqual(await names(), before);
    });
    await serving(withPlugin(writer), async (server) => {
        const denied = await query(server, `mutation { addTag(input: { name: "ts" }) { name } }`);
        assert.match(denied.errors?.[0]?.message ?? "", /permission denied/);
    });
});

const rows = definePlugin({
    name: "rows",
    typeDefs: "type Pair { first: User others: [User!]! }",
    queryFields: {
        firstUser: defineField({ type: "User", resolve: () => ({ id: 1, username: "ignored" }) }),
        usersByIds: defineField({
            type: "[User]!",
            args: { ids: "[Int]!" },
            resolve: (_row, { ids }) => ids.map((id) => (id == null ? null : { id })),
        }),
        postsByIds: defineField({
            type: "[Post]!",
            args: { ids: "[Int!]!" },
            resolve: (_row, { ids }) => ids.map((id) => ({ id })),
        }),
        pair: defineField({ type: "Pair!", resolve: () => ({ first: { id: 1 }, others: [{ id: 3 }, { id: 2 }] }) }),
        anyPostTag: defineField({
            type: "PostTag",
            resolve: async (_row, _args, { query }) =>
                (await query("select * from post_tags order by post_id, tag_id limit 1"))[0],
        }),
        hiddenPost: defineField({ type: "Post", resolve: () => ({ id: 2 }) }),
        noKey: defineField({ type: "User", resolve: () => ({ rowId: 1 }) }),
    },
    objectFields: {
        users: {
            self: defineField({ type: "User!", requires: ["id"], resolve: (row) => row }),
        },
    },
    mutationFields: {
        retitle: defineField({
            type: "Post",
            args: { id: "Int!", title: "String!" },
            resolve: async (_row, { id, title }, { query }) =>
                (await query("update posts set title = $2 where id = $1 returning id", [id, title]))[0],
        }),
    },
});

test("fields return rows of generated types", async () => {
    await serving(withPlugin(rows), async (server) => {
        const data = async (text: string) => {
            const response = await query(server, text);
            assert.equal(response.errors, undefined, JSON.stringify(response.errors));
            return response.data;
        };
        assert.deepEqual(
            await data(`{
                firstUser { __typename name: username posts: postsByAuthorId(first: 1) { nodes { headline } } }
            }`),
            { firstUser: { __typename: "User", name: "ada", posts: { nodes: [{ headline: "Analytical engines" }] } } },
        );
        // In the order returned, with duplicates, and without null and rows that do not exist.
        assert.deepEqual(await data("{ usersByIds(ids: [3, 1, null, 99999, 3]) { username } }"), {
            usersByIds: [{ username: "grace" }, { username: "ada" }, { username: "grace" }],
        });
        assert.deepEqual(await data("{ usersByIds(ids: []) { username } }"), { usersByIds: [] });
        // Post 2 is a draft, which the anonymous role cannot see.
        assert.deepEqual(await data("{ postsByIds(ids: [2, 1]) { headline } }"), {
            postsByIds: [{ headline: "Analytical engines" }],
        });
        assert.deepEqual(await data("{ pair { first { username } others { username self { username } } } }"), {
            pair: {
                first: { username: "ada" },
                others: [
                    { username: "grace", self: { username: "grace" } },
                    { username: "linus", self: { username: "linus" } },
                ],
            },
        });
        // Fields with arguments below a plugin's field, for each row of a list.
        const nested = await data(`{
            allUsers(first: 2) {
                nodes { self { username postsByAuthorId(first: 1) { nodes { rowId } } self { rowId } } }
            }
        }`);
        assert.deepEqual(
            nested.allUsers.nodes.map((user: any) => [user.self.username, user.self.self.rowId]),
            [
                ["ada", 1],
                ["linus", 2],
            ],
        );
        assert.deepEqual(await data("{ firstUser { username } hiddenPost { headline } }"), {
            firstUser: { username: "ada" },
            hiddenPost: null,
        });
        // A primary key of two columns.
        assert.equal((await data("{ anyPostTag { postId tagId } }")).anyPostTag.postId, 1);
        const failed = await query(server, "{ noKey { username } }");
        assert.match(
            failed.errors?.[0]?.message ?? "",
            /a `User` must be returned as an object with its primary key: `id`/,
        );
    });
    await serving({ ...withPlugin(rows), defaultRole: undefined }, async (server) => {
        const retitle = (title: string) =>
            query(server, `mutation { retitle(id: 1, title: "${title}") { headline userByAuthorId { username } } }`);
        const changed = await retitle("Changed");
        await retitle("Analytical engines");
        assert.deepEqual(changed, {
            data: { retitle: { headline: "Changed", userByAuthorId: { username: "ada" } } },
        });
    });
});

test("filter operators and orderBy values", async () => {
    const plugin = definePlugin({
        name: "lists",
        filterOperators: {
            matchesRegex: { types: ["String"], sql: "{column} ~ {value}", value: "text" },
            divisibleBy: { types: ["Int", "BigInt"], sql: "{column} % nullif({value}, 0) = 0" },
        },
        orderBy: {
            users: { USERNAME_BACKWARDS: [{ column: "username", descending: true }, "id"] },
        },
    });
    for (const plugins of [
        [...defaultPlugins, plugin],
        [plugin, ...defaultPlugins],
    ]) {
        await serving({ plugins }, async (server) => {
            const names = async (args: string) =>
                (await query(server, `{ allUsers(${args}) { nodes { username } } }`)).data.allUsers.nodes.map(
                    (user: any) => user.username,
                );
            assert.deepEqual(await names(`filter: { username: { matchesRegex: "^[ag]" } }`), ["ada", "grace"]);
            assert.deepEqual(await names("filter: { rowId: { divisibleBy: 2, lessThan: 4 } }"), ["linus"]);
            assert.deepEqual(
                await names("orderBy: USERNAME_BACKWARDS, filter: { rowId: { lessThan: 4 } }"),
                ["linus", "grace", "ada"],
            );
        });
    }
});

/** A `graphql-transport-ws` client. */
async function connect(server: Server, token?: string) {
    const socket = new WebSocket(server.url.replace("http", "ws") + "/ws", "graphql-transport-ws");
    const received: any[] = [];
    let wake = () => {};
    socket.onmessage = ({ data }) => {
        received.push(JSON.parse(String(data)));
        wake();
    };
    await new Promise((done, failed) => {
        socket.onopen = done;
        socket.onerror = failed;
    });
    const send = (message: unknown) => socket.send(JSON.stringify(message));
    const next = async (): Promise<any> => {
        const deadline = Date.now() + 5_000;
        while (received.length === 0) {
            assert.ok(Date.now() < deadline, "no message in time");
            await new Promise<void>((done) => {
                wake = done;
                setTimeout(done, 100);
            });
        }
        return received.shift();
    };
    send({ type: "connection_init", payload: token ? { Authorization: `Bearer ${token}` } : {} });
    assert.equal((await next()).type, "connection_ack");
    return {
        subscribe: (id: string, text: string) => send({ id, type: "subscribe", payload: { query: text } }),
        complete: (id: string) => send({ id, type: "complete" }),
        next,
        received,
        close: () => socket.close(),
        closed: new Promise<void>((done) => {
            socket.onclose = () => done();
        }),
    };
}

async function eventually(check: () => boolean): Promise<void> {
    for (let i = 0; i < 100 && !check(); i++) await new Promise((done) => setTimeout(done, 20));
    assert.ok(check(), "did not happen in time");
}

test("subscriptions send items, errors and row changes", async () => {
    const ended: string[] = [];
    let last: Awaited<ReturnType<typeof connect>> | undefined;
    const plugin = definePlugin({
        name: "live",
        typeDefs: "type PostEvent { operation: String! title: String! }",
        subscriptionFields: {
            countTo: defineSubscription({
                type: "Int",
                args: { n: "Int!" },
                async *subscribe({ n }, { query }) {
                    for (let i = 1; i <= n; i++) {
                        const [row] = await query<{ i: number }>("select $1::int as i", [i]);
                        yield row?.i;
                    }
                    yield null;
                },
            }),
            failing: defineSubscription({
                type: "Int!",
                async *subscribe() {
                    yield 1;
                    throw new Error("no more");
                },
            }),
            postChanged: defineSubscription({
                type: "PostEvent!",
                async *subscribe(_args, { rowChanges, query, signal }) {
                    signal.addEventListener("abort", () => ended.push("signal"));
                    try {
                        for await (const { operation, primaryKey } of rowChanges("posts")) {
                            const [post] = await query("select title from posts where id = $1", [primaryKey.id]);
                            yield { operation, ...post };
                        }
                    } finally {
                        ended.push("finally");
                    }
                },
            }),
            postRow: defineSubscription({
                type: "Post",
                async *subscribe(_args, { rowChanges }) {
                    for await (const { primaryKey } of rowChanges("posts")) {
                        yield { id: 99999 }; // Skipped: there is no such row.
                        yield primaryKey;
                    }
                },
            }),
            tagDeleted: defineSubscription({
                type: "JSON!",
                async *subscribe(_args, { rowChanges }) {
                    for await (const { operation, primaryKey } of rowChanges("tags")) {
                        if (operation === "DELETE") yield Object.keys(primaryKey);
                    }
                },
            }),
            postDeleted: defineSubscription({
                type: "JSON!",
                args: { unchecked: "Boolean!" },
                async *subscribe({ unchecked }, { rowChanges }) {
                    for await (const change of rowChanges("posts", { uncheckedDeletes: unchecked })) {
                        if (change.operation === "DELETE") yield change;
                    }
                },
            }),
            wrongTable: defineSubscription({ type: "Int", subscribe: (_args, { rowChanges }) => rowChanges("nope") as any }),
        },
    });
    const admin = definePlugin({
        name: "admin",
        mutationFields: {
            touch: defineField({
                type: "Int!",
                args: { id: "Int!" },
                resolve: async (_row, { id }, { query }) =>
                    (await query("update posts set title = title where id = $1 returning id", [id])).length,
            }),
            addAndDelete: defineField({
                type: "Int!",
                async resolve(_row, _args, { query }) {
                    const [tag] = await query("insert into tags (name) values ('gone') returning id");
                    await query("delete from tags where id = $1", [tag?.id]);
                    const [post] = await query<{ id: number }>(
                        "insert into posts (author_id, title) values (1, 'gone') returning id",
                    );
                    await query("delete from posts where id = $1", [post?.id]);
                    return post!.id;
                },
            }),
        },
    });
    const options = { plugins: [...defaultPlugins, plugin, admin], subscriptions: true, jwtSecret, defaultRole: undefined };
    await serving(options, async (server) => {
        const client = await connect(server, sign({ role: "rustgraphile_user", user_id: 1 }));
        client.subscribe("a", "subscription { countTo(n: 2) }");
        for (const value of [1, 2, null]) {
            assert.deepEqual(await client.next(), { type: "next", id: "a", payload: { data: { countTo: value } } });
        }
        assert.deepEqual(await client.next(), { type: "complete", id: "a" });

        client.subscribe("b", "subscription { failing }");
        assert.deepEqual((await client.next()).payload.data, { failing: 1 });
        assert.match(JSON.stringify(await client.next()), /no more/);
        assert.equal((await client.next()).type, "complete");

        client.subscribe("c", "subscription { wrongTable }");
        assert.match(JSON.stringify(await client.next()), /`nope` is not a table/);
        assert.equal((await client.next()).type, "complete");

        client.subscribe("d", "subscription { postChanged { operation title } }");
        await new Promise((done) => setTimeout(done, 300));
        // Post 3 belongs to someone else, so Ada's subscription must not report it.
        for (const id of [3, 1]) {
            assert.deepEqual(await query(server, `mutation { touch(id: ${id}) }`), { data: { touch: 1 } });
        }
        assert.deepEqual(await client.next(), {
            type: "next",
            id: "d",
            payload: { data: { postChanged: { operation: "UPDATE", title: "Analytical engines" } } },
        });
        client.complete("d");
        await eventually(() => ended.length === 2);
        assert.deepEqual(await client.next(), { type: "complete", id: "d" });

        client.subscribe("row", "subscription { postRow { headline userByAuthorId { username } } }");
        await new Promise((done) => setTimeout(done, 200));
        await query(server, "mutation { touch(id: 1) }");
        assert.deepEqual((await client.next()).payload.data, {
            postRow: { headline: "Analytical engines", userByAuthorId: { username: "ada" } },
        });
        client.complete("row");
        assert.equal((await client.next()).type, "complete");

        // Row-level security applies to posts and not to tags, so only the deleted tag is reported.
        client.subscribe("tags", "subscription { tagDeleted }");
        client.subscribe("checked", "subscription { postDeleted(unchecked: false) }");
        await new Promise((done) => setTimeout(done, 300));
        await query(server, "mutation { addAndDelete }");
        const deleted = await client.next();
        assert.deepEqual([deleted.id, deleted.payload.data], ["tags", { tagDeleted: ["id"] }]);
        await new Promise((done) => setTimeout(done, 200));
        assert.deepEqual(client.received, []);
        client.complete("tags");
        client.complete("checked");
        for (let i = 0; i < 2; i++) assert.equal((await client.next()).type, "complete");
        client.subscribe("all", "subscription { postDeleted(unchecked: true) }");
        await new Promise((done) => setTimeout(done, 200));
        const { addAndDelete: id } = (await query(server, "mutation { addAndDelete }")).data;
        assert.deepEqual((await client.next()).payload.data.postDeleted, {
            table: "public.posts",
            operation: "DELETE",
            primaryKey: { id },
        });
        client.complete("all");

        // A client that leaves, and a server that closes, end the subscriptions too.
        ended.length = 0;
        client.subscribe("e", "subscription { postChanged { title } }");
        await new Promise((done) => setTimeout(done, 200));
        client.close();
        await eventually(() => ended.length === 2);
        ended.length = 0;
        last = await connect(server);
        last.subscribe("f", "subscription { postChanged { title } }");
        await new Promise((done) => setTimeout(done, 200));
    });
    await last?.closed;
    // Without `complete`, a client knows that it can reconnect and subscribe again.
    assert.deepEqual(last?.received, []);
    await eventually(() => ended.length === 2);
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
        [
            withPlugin({ name: "p", queryFields: { x: { ...field, type: "UserConnection" } } }),
            /returns the generated type `UserConnection`, but/,
        ],
        [
            withPlugin({
                name: "p",
                typeDefs: "union Found = User | Post",
                queryFields: { x: { ...field, type: "Found" } },
            }),
            /generated type `User` in a union/,
        ],
        [withPlugin({ name: "p", queryFields: { x: { ...field, type: "Nope" } } }), /Nope/],
        [withPlugin({ name: "p", typeDefs: "type User { id: Int }" }), /declares type `User`/],
        [withPlugin({ name: "p", queryFields: { allUsers: field } }), /Field `allUsers` already exists/],
        [withPlugin({ name: "p", objectFields: { nope: { x: field } } }), /extends `nope`/],
        [withPlugin({ name: "p", objectFields: { users: { username: field } } }), /adds field `username` to `User`/],
        [
            withPlugin({ name: "p", objectFields: { users: { x: { ...field, requires: ["nope"] } } } }),
            /reads column `nope`/,
        ],
        [withPlugin({ name: "p", mutationFields: { createUser: field } }), /Field `createUser` already exists/],
        [
            withPlugin({ name: "p", subscriptionFields: { x: { type: "Int", subscribe: async function* () {} } } }),
            /need the option `subscriptions: true`/,
        ],
        [withPlugin({ name: "p", subscriptionFields: { x: field as any } }), /field `x` has no `subscribe`/],
        [
            withPlugin({ name: "p", filterOperators: { equalTo: { types: ["Int"], sql: "{column} = {value}" } } }),
            /`equalTo` already exists for `Int`/,
        ],
        [withPlugin({ name: "p", filterOperators: { x: { types: ["Int"], sql: "true" } } }), /does not use `{column}`/],
        [withPlugin({ name: "p", filterOperators: { x: { types: ["Nope" as any], sql: "{column}" } } }), /`Nope` is not a/],
        [{ plugins: [{ name: "p", filterOperators: { x: { types: ["Int"], sql: "{column} = 1" } } }] }, /need the plugin `filter`/],
        [withPlugin({ name: "p", orderBy: { nope: { X: ["id"] } } }), /extends `nope`/],
        [withPlugin({ name: "p", orderBy: { users: { X: ["nope"] } } }), /sorts `UserOrderBy.X` by `nope`/],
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
