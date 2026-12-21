// Tests for the explorer tree: checkbox selection and the operation text it writes to the editor.
import { test } from "node:test";
import assert from "node:assert/strict";
import { argumentKey, buildDocument, enumArgument, listItems, listLiteral, objectFields, objectLiteral, scanFields, toggleSelection } from "../src/tree.ts";
import type { Roots, SchemaType, TypeKind, TypeRef } from "../src/schema.ts";

const named = (kind: TypeKind, name: string): TypeRef => ({ kind, name, ofType: null });
const nonNull = (ofType: TypeRef): TypeRef => ({ kind: "NON_NULL", name: null, ofType });
const list = (ofType: TypeRef): TypeRef => ({ kind: "LIST", name: null, ofType });

const types = new Map<string, SchemaType>([
  ["Query", {
    kind: "OBJECT",
    name: "Query",
    fields: [
      { name: "allUsers", args: [{ name: "first", type: named("SCALAR", "Int"), defaultValue: "10" }], type: named("OBJECT", "UsersConnection") },
      { name: "userByEmail", args: [{ name: "email", type: nonNull(named("SCALAR", "String")), defaultValue: null }], type: named("OBJECT", "User") },
      { name: "ping", args: [], type: named("SCALAR", "Boolean") },
    ],
  }],
  ["UsersConnection", { kind: "OBJECT", name: "UsersConnection", fields: [
    { name: "nodes", args: [], type: list(named("OBJECT", "User")) },
  ] }],
  ["User", { kind: "OBJECT", name: "User", fields: [
    { name: "username", args: [], type: named("SCALAR", "String") },
    { name: "id", args: [], type: nonNull(named("SCALAR", "ID")) },
  ] }],
  ["Mutation", { kind: "OBJECT", name: "Mutation", fields: [
    { name: "deleteUser", args: [{ name: "email", type: nonNull(named("SCALAR", "String")), defaultValue: null }], type: named("SCALAR", "Boolean") },
  ] }],
]);
const roots: Roots = { query: "Query", mutation: "Mutation", subscription: null };

test("checking a field checks its ancestors, unchecking clears its descendants", () => {
  let selected = toggleSelection(new Set(), "allUsers/nodes/username", true);
  assert.deepEqual([...selected].sort(), ["allUsers", "allUsers/nodes", "allUsers/nodes/username"]);
  selected = toggleSelection(selected, "allUsers/nodes", false);
  assert.deepEqual([...selected], ["allUsers"]);
});

test("a selected __typename is written into the operation and read back as a tree key", () => {
  const selected = new Set(["allUsers", "allUsers/nodes", "allUsers/nodes/__typename"]);
  assert.equal(
    buildDocument(types, roots, selected).text,
    "query {\n  allUsers {\n    nodes {\n      __typename\n    }\n  }\n}",
  );
  assert.deepEqual(scanFields("query { allUsers { nodes { __typename } } }").keys.sort(), [
    "allUsers",
    "allUsers/nodes",
    "allUsers/nodes/__typename",
  ]);
});

test("an argument value is written inline; a required argument without one stays a variable", () => {
  const inline = buildDocument(types, roots, new Set(["allUsers"]), new Map([[argumentKey("allUsers", "first"), "5"]]));
  assert.equal(inline.text, "query {\n  allUsers(first: 5) {\n    __typename\n  }\n}");
  assert.deepEqual(inline.variables, []);

  const required = buildDocument(types, roots, new Set(["deleteUser"]));
  assert.match(required.text, /deleteUser\(email: \$email\)/);
  assert.deepEqual(required.variables, [{ name: "email", type: "String!" }]);
});

test("a $variable argument value declares the variable in the operation, typed as the argument", () => {
  const { text, variables } = buildDocument(types, roots, new Set(["allUsers"]), new Map([[argumentKey("allUsers", "first"), "$limit"]]));
  assert.equal(text, "query($limit: Int) {\n  allUsers(first: $limit) {\n    __typename\n  }\n}");
  assert.deepEqual(variables, [{ name: "limit", type: "Int" }]);
});

test("argument values are read from the editor, whole when they hold commas, objects or variables", () => {
  const text = 'query { allUsers(first: 5, after: "a, b(c)", filter: { username: "x" }) { nodes(first: $n) { username } } }';
  assert.deepEqual([...scanFields(text).values], [
    ["allUsers(first)", "5"],
    ["allUsers(after)", '"a, b(c)"'],
    ["allUsers(filter)", '{ username: "x" }'],
    ["allUsers/nodes(first)", "$n"],
  ]);
});

test("an enum argument lists its values; a list of enums is multiple; listItems reads a list literal", () => {
  const enums = new Map<string, SchemaType>([
    ["PostStatus", { kind: "ENUM", name: "PostStatus", enumValues: [{ name: "DRAFT" }, { name: "PUBLISHED" }] }],
  ]);
  const argOf = (type: TypeRef) => ({ name: "status", type });
  assert.deepEqual(enumArgument(enums, argOf(named("ENUM", "PostStatus"))), { values: ["DRAFT", "PUBLISHED"], multiple: false });
  assert.deepEqual(enumArgument(enums, argOf(nonNull(list(named("ENUM", "PostStatus"))))), {
    values: ["DRAFT", "PUBLISHED"],
    multiple: true,
  });
  assert.equal(enumArgument(types, argOf(named("SCALAR", "Int"))), null);
  assert.deepEqual(listItems("[DRAFT, PUBLISHED]"), ["DRAFT", "PUBLISHED"]);
  assert.deepEqual(listItems("DRAFT"), ["DRAFT"]);
  assert.deepEqual(listItems(""), []);
});

test("the document nests selected fields, writes a typename for bare objects, and skips optional args", () => {
  const selected = new Set(["allUsers", "allUsers/nodes", "allUsers/nodes/username", "ping"]);
  assert.equal(
    buildDocument(types, roots, selected).text,
    "query {\n  allUsers {\n    nodes {\n      username\n    }\n  }\n  ping\n}",
  );
  const bare = new Set(["allUsers", "allUsers/nodes"]);
  assert.match(buildDocument(types, roots, bare).text, /nodes \{\n\s+__typename\n\s+}/);
});

test("required arguments become declared variables, and kinds with selections get named operations", () => {
  const selected = new Set(["userByEmail", "userByEmail/username", "deleteUser"]);
  const { text, variables } = buildDocument(types, roots, selected);
  assert.equal(
    text,
    "query Queries($email: String!) {\n  userByEmail(email: $email) {\n    username\n  }\n}\n\n" +
      "mutation Mutations($email: String!) {\n  deleteUser(email: $email)\n}",
  );
  assert.deepEqual(variables, [{ name: "email", type: "String!" }]);
});

test("the editor's fields are read as tree keys, skipping arguments, aliases and fragments", () => {
  const text = "fragment F on User { email }\n{ u: allUsers(first: 5) { nodes { username ...F } } }";
  assert.deepEqual(scanFields(text).keys.sort(), ["allUsers", "allUsers/nodes", "allUsers/nodes/username"]);
});

test("the caret's field is the one under it, or the enclosing field between its braces", () => {
  const text = "{ allUsers { nodes { username } } }";
  assert.equal(scanFields(text, text.indexOf("username") + 2).caretKey, "allUsers/nodes/username");
  assert.equal(scanFields(text, text.indexOf("nodes {") + 7).caretKey, "allUsers/nodes");
});

test("list items and input object fields keep nested objects, lists and strings whole", () => {
  assert.deepEqual(listItems('[{a: 1, b: "x, y"}, {a: 2}]'), ['{a: 1, b: "x, y"}', "{a: 2}"]);
  const fields = objectFields('{ name: "x, y", tags: [1, 2], nested: { a: 1 } }');
  assert.deepEqual([...fields!], [
    ["name", '"x, y"'],
    ["tags", "[1, 2]"],
    ["nested", "{ a: 1 }"],
  ]);
  assert.equal(objectLiteral(fields!), '{name: "x, y", tags: [1, 2], nested: { a: 1 }}');
  assert.equal(objectLiteral(new Map([["a", ""]])), "{}");
  assert.equal(listLiteral(["{a: 1}", "", "{}"]), "[{a: 1}, {}]");
  assert.equal(objectFields("$filter"), null);
  assert.equal(objectFields("")?.size, 0);
});

test("an input object argument and a list of input objects are written as values, with their nested variables declared", () => {
  const inputTypes = new Map<string, SchemaType>([
    ...types,
    ["SearchFilter", { kind: "INPUT_OBJECT", name: "SearchFilter", inputFields: [
      { name: "username", type: named("SCALAR", "String"), defaultValue: null },
      { name: "age", type: nonNull(named("SCALAR", "Int")), defaultValue: null },
    ] }],
    ["SearchItem", { kind: "INPUT_OBJECT", name: "SearchItem", inputFields: [
      { name: "username", type: named("SCALAR", "String"), defaultValue: null },
    ] }],
    ["Query", { kind: "OBJECT", name: "Query", fields: [
      { name: "search", args: [
        { name: "filter", type: named("INPUT_OBJECT", "SearchFilter"), defaultValue: null },
        { name: "items", type: nonNull(list(nonNull(named("INPUT_OBJECT", "SearchItem")))), defaultValue: null },
      ], type: named("SCALAR", "Boolean") },
    ] }],
  ]);
  const values = new Map([
    [argumentKey("search", "filter"), '{username: "ann", age: $age}'],
    [argumentKey("search", "items"), '[{username: $name}, {}]'],
  ]);
  const { text, variables } = buildDocument(inputTypes, roots, new Set(["search"]), values);
  assert.equal(
    text,
    'query($age: Int!, $name: String) {\n  search(filter: {username: "ann", age: $age}, items: [{username: $name}, {}])\n}',
  );
  assert.deepEqual(variables, [
    { name: "age", type: "Int!" },
    { name: "name", type: "String" },
  ]);
});
