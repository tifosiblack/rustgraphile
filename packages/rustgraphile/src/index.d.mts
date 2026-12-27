/** Starts the server. Options left out fall back to the same environment variables and defaults as the binary. */
export function createServer(options?: ServerOptions): Promise<Server>;

/** Returns the generated schema in SDL, without starting a server. */
export function printSchema(options?: ServerOptions): Promise<string>;

/** Returns `plugin` unchanged, checked against {@link Plugin}. */
export function definePlugin<const P extends Plugin>(plugin: P): P;

/**
 * Returns `field` unchanged. The arguments and the result of `resolve` are typed from `type` and `args`, and the
 * row has the columns in `requires`.
 */
export function defineField<
    const Type extends string,
    const Args extends Record<string, string> = {},
    const Columns extends string = never,
>(field: TypedField<Type, Args, Columns>): FieldDefinition;

/** Like {@link defineField}, for a field of `subscriptionFields`. */
export function defineSubscription<const Type extends string, const Args extends Record<string, string> = {}>(
    field: TypedSubscription<Type, Args>,
): SubscriptionDefinition;

/** The plugins that are on when `plugins` is left out. */
export const defaultPlugins: readonly ["filter", "many-to-many"];

/** The path of the `rustgraphile` binary for this platform. */
export function resolveBinaryPath(): string;

/** An error of a query run with {@link Context.query}. */
export class DatabaseError extends Error {
    /** The SQLSTATE, such as `42501`. */
    readonly code?: string;
    readonly hint?: string;
    readonly constraint?: string;
}

export interface Server {
    /** The bound address, such as `127.0.0.1:5678`. */
    readonly address: string;
    /** The GraphQL endpoint. */
    readonly url: string;
    /** Stops accepting requests and waits for those in flight, for up to five seconds. */
    close(): Promise<void>;
}

export type BuiltinPlugin =
    | "simplify-inflection"
    | "omit-archived"
    | "many-to-many"
    | "postgis"
    | "filter"
    | "aggregates"
    | "fulltext-filter"
    | "fancy-mutations"
    | "reasonable-limits"
    | "rate-limits"
    | "uploads"
    | "order-by-related";

/** The options of the `rustgraphile` binary, in camel case. */
export interface ServerOptions {
    /** PostgreSQL connection string. Defaults to `DATABASE_URL`. */
    databaseUrl?: string;
    /** Schemas to expose. Default: `["public"]`. */
    schema?: readonly string[];
    /** Default: `127.0.0.1`. */
    host?: string;
    /** Default: 5678. With 0, the system picks a free port, which {@link Server.address} gives. */
    port?: number;
    /**
     * Built-in plugins by name, and plugins of your own, applied in order. The list replaces
     * {@link defaultPlugins}, so add them to keep them: `[...defaultPlugins, myPlugin]`.
     */
    plugins?: readonly (BuiltinPlugin | Plugin)[];

    /** Role for requests without a `role` claim. Without it, they run as the database user, which may bypass RLS. */
    defaultRole?: string;
    /** Roles a request may run as. */
    allowedRoles?: readonly string[];
    /** Secret for HS256, HS384 and HS512 bearer tokens. */
    jwtSecret?: string;
    jwksUrl?: string;
    jwksFile?: string;
    jwtAlgorithms?: readonly string[];
    jwtIssuer?: string;
    jwtAudience?: readonly string[];
    oidcIssuer?: string;
    oidcClientId?: string;
    oidcScope?: string;
    oidcToken?: "access" | "id";

    /** Serve the Explorer at `/`. */
    explorer?: boolean;
    /** Rebuild the schema after DDL. The model hooks run again. */
    watch?: boolean;
    /**
     * Turn subscriptions on, over WebSocket at `/graphql/ws`. Needed for {@link Plugin.subscriptionFields}. Installs a
     * trigger on every exposed table with a primary key, which reports its changes.
     */
    subscriptions?: boolean;
    maxDepth?: number;
    maxComplexity?: number;
    disableIntrospection?: boolean;
    /** Path of a JSON file that maps SHA-256 digests to queries. */
    persistedQueries?: string;
    indexPolicy?: "strict" | "warn" | "off";
    poolSize?: number;
    statementTimeoutMs?: number;
    /** Limits a whole request, resolvers included. */
    requestTimeoutMs?: number;

    filterAllowedOperators?: readonly string[];
    filterNoLogicalOperators?: boolean;
    filterNoRelations?: boolean;
    filterAllowNullInput?: boolean;
    filterAllowEmptyObjectInput?: boolean;
    orderByRelatedColumnAggregates?: boolean;
    orderByRelatedDepth?: number;
    uploadUrl?: string;
    maxUploadBytes?: number;
}

/**
 * Changes the generated schema.
 *
 * The hooks run while the schema is built, and must be synchronous. A hook that returns nothing keeps the default. The
 * resolvers of the fields run with each request, and may be async.
 */
export interface Plugin {
    /** Unique among the plugins of a server. */
    readonly name: string;

    /** Renames the field of a column. */
    fieldName?(info: ColumnInfo & Default): string | void;
    /** Renames the root connection of a table, such as `allUsers`. */
    allRowsFieldName?(info: TableInfo & Default & { typeName: string }): string | void;
    /** Renames the field of a foreign-key relation, such as `postsByAuthorId`. Called for both directions. */
    relationFieldName?(info: RelationInfo & Default): string | void;
    /** Renames the root field that fetches a row by its node ID, such as `user`. */
    nodeLookupFieldName?(info: { typeName: string } & Default): string | void;
    /** Changes what a table exposes. `{ select: false }` hides it. */
    tableBehavior?(info: TableInfo & { behavior: Behavior }): Partial<Behavior> | void;
    /** Changes what a column exposes. `{ select: false }` hides it. */
    columnBehavior?(info: ColumnInfo & { behavior: Behavior }): Partial<Behavior> | void;

    /** GraphQL types in SDL, for the fields below to return or take. Their fields read the returned object. */
    readonly typeDefs?: string;
    /** Fields of the root `Query` type, by name. */
    readonly queryFields?: Readonly<Record<string, FieldDefinition>>;
    /**
     * Fields of the root `Mutation` type, by name. Their {@link Context.query} can write. The request is one transaction,
     * which is rolled back when any of its fields fails.
     */
    readonly mutationFields?: Readonly<Record<string, FieldDefinition>>;
    /** Fields of the root `Subscription` type, by name. They need {@link ServerOptions.subscriptions}. */
    readonly subscriptionFields?: Readonly<Record<string, SubscriptionDefinition>>;
    /** Fields of a table's type, by table (`users` or `app.users`, its SQL name) and field name. */
    readonly objectFields?: Readonly<Record<string, Readonly<Record<string, FieldDefinition>>>>;

    /** Operators of the filter inputs, by name. They need the built-in plugin `filter`. */
    readonly filterOperators?: Readonly<Record<string, FilterOperator>>;
    /**
     * Values of a table's `orderBy`, by table (`users` or `app.users`) and value name, such as `NEWEST_FIRST`. Each one
     * lists the columns (SQL names) to sort by.
     */
    readonly orderBy?: Readonly<Record<string, Readonly<Record<string, readonly OrderKey[]>>>>;
}

export interface FilterOperator {
    /** The scalars of the columns it applies to. */
    readonly types: readonly FilterableScalar[];
    /**
     * The condition, such as `{column} ~ {value}`. The value is sent as a parameter. The rest is trusted SQL, so never
     * build it from user input.
     */
    readonly sql: string;
    /** What the operator takes: a value of the column's type (`column`, the default), or a `String` (`text`). */
    readonly value?: "column" | "text";
}

export type FilterableScalar =
    | "Int"
    | "BigInt"
    | "BigFloat"
    | "Float"
    | "Boolean"
    | "String"
    | "UUID"
    | "Datetime"
    | "Date"
    | "Time"
    | "Interval";

/** A column name, ascending, or a column with its direction. */
export type OrderKey = string | { readonly column: string; readonly descending?: boolean };

export interface Default {
    /** The name the field has without this plugin. */
    default: string;
}

export interface TableInfo {
    table: Table;
}

export interface ColumnInfo extends TableInfo {
    column: Column;
}

export interface RelationInfo extends TableInfo {
    /** `forward`: the foreign key is on `table`. The others start from the referenced table. */
    kind: "forward" | "backwardOne" | "backwardMany";
    typeName: string;
    /** The columns of `table`. Each one matches the entry of `remoteColumns` at the same index. */
    columns: string[];
    remoteTable: Table;
    remoteTypeName: string;
    remoteColumns: string[];
}

/** A table or view, as PostgreSQL describes it. */
export interface Table {
    schema: string;
    name: string;
    kind: "table" | "view" | "materializedView" | "foreignTable" | "partitionedTable" | "compositeType";
    description: string | null;
    /** Smart tags of the comment. A tag without a value has one empty string. */
    tags: Record<string, string[]>;
    columns: Column[];
}

export interface Column {
    name: string;
    /** The SQL type, such as `text[]` or `character varying(20)`. */
    type: string;
    notNull: boolean;
    hasDefault: boolean;
    description: string | null;
    tags: Record<string, string[]>;
}

/** What a table or column exposes, as the `@behavior` smart tag sets it. */
export interface Behavior {
    select: boolean;
    insert: boolean;
    update: boolean;
    delete: boolean;
    /** `null` keeps the default for the column's type. */
    filterBy: boolean | null;
    manyToMany: boolean;
}

/** A field with a resolver. Use {@link defineField} to have the resolver typed from the rest. */
export interface FieldDefinition {
    /**
     * The GraphQL type, such as `String!` or `[Stats!]`. For the generated type of a table with a primary key, such as
     * `User`, the resolver returns an object with the primary key, by SQL name: `{ id: 1 }`. The server reads the rest of
     * the row with the role of the request. A row that it cannot see is null, and is left out of a list.
     */
    readonly type: string;
    /** The arguments, by name, with their GraphQL type and default: `{ limit: "Int = 10" }`. */
    readonly args?: Readonly<Record<string, string>>;
    readonly description?: string;
    /** On a table's type, the columns (SQL names) that the resolver reads from its row. */
    readonly requires?: readonly string[];
    resolve(row: any, args: any, context: Context): unknown;
}

export interface Context {
    /**
     * Runs one statement with the connection, role and claims of the request, so row-level security applies. Only the
     * resolvers of {@link Plugin.mutationFields} can write, and get the rows of the `RETURNING` clause. Use `$1`, `$2` and so on for `params`: arrays are sent as PostgreSQL arrays, and objects as JSON.
     *
     * Rows have the form of `to_json`: dates are strings, and a `bigint` above 2^53 loses precision unless the query
     * casts it to `text`.
     *
     * @throws {DatabaseError}
     */
    query<Row = Record<string, unknown>>(sql: string, params?: readonly unknown[]): Promise<Row[]>;
    /** The PostgreSQL role of the request, if it has one. */
    readonly role: string | undefined;
    /** The verified claims of the bearer token. Empty without a token. */
    readonly claims: Readonly<Record<string, unknown>>;
    /** The address of the client, or of the proxy in front of the server. */
    readonly ip: string | undefined;
}

/** A subscription field. Use {@link defineSubscription} to have `subscribe` typed from the rest. */
export interface SubscriptionDefinition {
    readonly type: string;
    readonly args?: Readonly<Record<string, string>>;
    readonly description?: string;
    /** Returns the items to send, most simply as an async generator. */
    subscribe(
        args: any,
        context: SubscriptionContext,
    ): AsyncIterable<unknown> | Iterable<unknown> | Promise<AsyncIterable<unknown> | Iterable<unknown>>;
}

export interface SubscriptionContext extends Context {
    /**
     * Follows the changes of `table` (`users` or `app.users`), from this call on. Only changes to rows that the role of
     * the subscriber can see are given. A deleted row can no longer be checked, so deletes are given only when no
     * row-level security applies to the role on this table, unless `uncheckedDeletes` is set.
     */
    rowChanges(table: string, options?: RowChangesOptions): AsyncIterable<RowChange>;
    /** Aborted when the subscription ends, to stop timers and other work. */
    readonly signal: AbortSignal;
}

export interface RowChangesOptions {
    /**
     * Also give the deletes in a table with row-level security, whoever could see the row. Decide yourself what the
     * subscriber may learn before sending anything about them. Default: false.
     */
    readonly uncheckedDeletes?: boolean;
}

export interface RowChange {
    /** The table, as `schema.table`. */
    table: string;
    operation: "INSERT" | "UPDATE" | "DELETE";
    /**
     * The primary key columns of the row, by SQL name. Read the rest with {@link Context.query}, or return the key from
     * a field of the generated type.
     */
    primaryKey: Record<string, any>;
}

export interface TypedSubscription<Type extends string, Args extends Record<string, string>> {
    readonly type: Type;
    readonly args?: Args;
    readonly description?: string;
    subscribe(
        args: ArgumentsOf<Args>,
        context: SubscriptionContext,
    ): Items<OutputOf<Type>> | Promise<Items<OutputOf<Type>>>;
}

type Items<T> = AsyncIterable<T> | Iterable<T>;

export interface TypedField<
    Type extends string,
    Args extends Record<string, string>,
    Columns extends string,
> {
    readonly type: Type;
    readonly args?: Args;
    readonly description?: string;
    readonly requires?: readonly Columns[];
    resolve(
        row: { [Column in Columns]: any },
        args: ArgumentsOf<Args>,
        context: Context,
    ): OutputOf<Type> | Promise<OutputOf<Type>>;
}

/** The scalars as resolvers receive them. */
interface InputScalars {
    Int: number;
    Float: number;
    String: string;
    Boolean: boolean;
    ID: string;
    BigInt: string;
    BigFloat: string;
    Datetime: string;
    Date: string;
    Time: string;
    UUID: string;
    JSON: any;
}

/** The scalars as resolvers may return them. */
interface OutputScalars {
    Int: number;
    Float: number;
    String: string;
    Boolean: boolean;
    ID: string | number;
    BigInt: string | number | bigint;
    BigFloat: string | number;
    Datetime: string | Date;
    Date: string;
    Time: string;
    UUID: string;
}

/** The TypeScript type of an argument of GraphQL type `T`. A type that is not a known scalar is `any`. */
export type InputOf<T extends string> = T extends `${infer Inner}!`
    ? NonNullable<InputOf<Inner>>
    : T extends `[${infer Item}]`
      ? InputOf<Item>[] | null
      : T extends keyof InputScalars
        ? InputScalars[T] | null
        : any;

/** What a resolver of GraphQL type `T` returns. A type that is not a known scalar is `any`. */
export type OutputOf<T extends string> = T extends `${infer Inner}!`
    ? NonNullable<OutputOf<Inner>>
    : T extends `[${infer Item}]`
      ? readonly OutputOf<Item>[] | null | undefined
      : T extends keyof OutputScalars
        ? OutputScalars[T] | null | undefined
        : any;

type TrimEnd<T extends string> = T extends `${infer Rest} ` ? TrimEnd<Rest> : T;

/** An argument that may be left out, and has no default, is optional. */
export type ArgumentsOf<Args extends Record<string, string>> = {
    [Name in keyof Args as Args[Name] extends `${string}!` | `${string}=${string}` ? Name : never]: ArgumentOf<
        Args[Name]
    >;
} & {
    [Name in keyof Args as Args[Name] extends `${string}!` | `${string}=${string}` ? never : Name]?: ArgumentOf<
        Args[Name]
    >;
};

type ArgumentOf<T extends string> = T extends `${infer Type}=${string}` ? InputOf<TrimEnd<Type>> : InputOf<T>;
