// Checked by `tsc`: each `@ts-expect-error` fails the type check when the line below it is accepted.
import { test } from "node:test";
import { createServer, defaultPlugins, defineField, definePlugin, defineSubscription } from "../../../packages/rustgraphile/src/index.mjs";
import type { Plugin } from "../../../packages/rustgraphile/src/index.mjs";

type Equal<A, B> = (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2 ? true : false;
function same<A, B>(_: Equal<A, B>): void {}

test("the declarations type plugins", () => {
    defineField({
        type: "String!",
        args: { name: "String!", limit: "Int = 10", tags: "[String!]", since: "Datetime" },
        requires: ["id", "username"],
        resolve(row, args, context) {
            same<typeof args.name, string>(true);
            same<typeof args.limit, number | null>(true);
            same<typeof args.tags, string[] | null | undefined>(true);
            same<typeof args.since, string | null | undefined>(true);
            same<keyof typeof row, "id" | "username">(true);
            same<typeof context.role, string | undefined>(true);
            // @ts-expect-error `email` is not in `requires`.
            void row.email;
            return args.name;
        },
    });

    // @ts-expect-error A `String!` field cannot return a number.
    defineField({ type: "String!", resolve: () => 1 });
    // @ts-expect-error A non-null field cannot return null.
    defineField({ type: "Int!", resolve: () => null });
    defineField({ type: "[Int!]!", resolve: async () => [1, 2] });
    defineField({ type: "Stats", resolve: async () => ({ any: "object" }) });

    defineSubscription({
        type: "Int!",
        args: { to: "Int!" },
        async *subscribe({ to }, { rowChanges, signal }) {
            same<typeof to, number>(true);
            same<typeof signal, AbortSignal>(true);
            for await (const change of rowChanges("users")) {
                same<typeof change.operation, "INSERT" | "UPDATE" | "DELETE">(true);
                yield to;
            }
        },
    });
    defineSubscription({
        type: "Int!",
        // @ts-expect-error An `Int!` subscription cannot send text.
        async *subscribe() {
            yield "text";
        },
    });
    // @ts-expect-error `Json` is not a filterable scalar.
    ({ name: "f", filterOperators: { x: { types: ["Json"], sql: "{column}" } } }) satisfies Plugin;

    definePlugin({
        name: "names",
        fieldName: ({ column, default: name }) => (column.notNull ? name : undefined),
        tableBehavior: () => ({ select: false }),
        // @ts-expect-error A renaming hook returns a string.
        allRowsFieldName: () => 1,
    });

    // @ts-expect-error Hooks are synchronous.
    ({ name: "async", fieldName: async () => "x" }) satisfies Plugin;
    // @ts-expect-error A plugin has a name.
    ({ fieldName: () => "x" }) satisfies Plugin;

    void (() => createServer({ plugins: [...defaultPlugins, "aggregates", { name: "mine" }] }));
    // @ts-expect-error `no-such-plugin` is not built in.
    void (() => createServer({ plugins: ["no-such-plugin"] }));
    // @ts-expect-error `databaseURL` is not an option.
    void (() => createServer({ databaseURL: "" }));
});
